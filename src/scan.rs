use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Mutex};

use walkdir::WalkDir;

use crate::audio::fingerprint_from_pcm;
use crate::cache::{decide, Cache, CacheDecision, CachedFile, CachedSample};
use crate::compare::{compare_with_confirmation, derived_hash_words, duration_matches, SampleSet};
use crate::config::{Config, FingerprintKind, FolderState};
use crate::fingerprint::{phash, sample_positions_in_range, sample_timestamp, verify_gray_scale};
use crate::group::{connected_components, daisy_chain_split};
use crate::partial::{
    assign_partial_clip_groups, is_silent_fingerprint, sliding_window_compare,
    verify_partial_clip_visually, PartialMatch,
};
use crate::pattern::PatternSet;
use crate::probe::{EntryKind, MediaInfo};
use crate::sample::FrameSource;
use crate::selection::{folder_state_of, is_under};

pub const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "bmp", "tiff", "webp", "heic", "heif",
];

pub const TOO_DARK: u32 = 1;

const DEFAULT_MATRIX_BUDGET_BYTES: u64 = 1 << 30;

#[derive(Debug, Clone)]
pub struct ScannedEntry {
    pub path: PathBuf,
    pub kind: EntryKind,
    pub duration: f64,
    pub samples: Vec<CachedSample>,
    pub too_dark: bool,
    /// Chromaprint-style audio fingerprint, when partial-clip detection ran.
    pub audio_fingerprint: Option<Vec<u32>>,
    /// Size and modification time the entry was scanned at (TOCTTOU guard).
    pub size: u64,
    pub mtime: i64,
    /// Width of the first real video stream, when known.
    pub width: Option<u32>,
    /// Height of the first real video stream, when known.
    pub height: Option<u32>,
    /// Container bitrate in bits per second.
    pub bitrate: Option<u64>,
    /// Codec name of the first real video stream (e.g. "h264").
    pub codec: Option<String>,
    /// Frames per second of the first real video stream.
    pub fps: Option<f64>,
    /// Capture time from EXIF (images) or the container's creation_time
    /// (videos), in milliseconds since the Unix epoch.
    pub captured_millis: Option<i64>,
}

#[derive(Debug, Default)]
pub struct ScanOutcome {
    pub entries: Vec<ScannedEntry>,
    pub errors: Vec<(PathBuf, String)>,
    /// Files that sampled fine but failed full-decode verification.
    pub broken: Vec<BrokenMedia>,
    /// Extra paths that are hard links of a scanned entry, keyed by representative.
    pub aliases: BTreeMap<PathBuf, Vec<PathBuf>>,
    /// True when the scan stopped early because its cancellation token was set.
    pub cancelled: bool,
}

/// Which pass of the pipeline a progress report belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScanStage {
    Sampling,
    Pdq,
    Ai,
    Partial,
    Comparing,
}

/// Progress of one scan root: files finished so far out of the files under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RootProgress {
    pub index: usize,
    pub done: usize,
    pub total: usize,
}

/// One progress report: files finished so far out of the total, and the pass
/// they were finished in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanProgress {
    pub done: usize,
    pub total: usize,
    pub stage: ScanStage,
    /// Per-root progress of the sampling pass; `None` for other stages and for
    /// paths outside every root.
    pub root: Option<RootProgress>,
}

impl ScanStage {
    /// Human-readable label of the pass, shown in progress output.
    pub fn label(self) -> &'static str {
        match self {
            Self::Sampling => "Scanning",
            Self::Pdq => "PDQ",
            Self::Ai => "AI matching",
            Self::Partial => "Partial matching",
            Self::Comparing => "Comparing",
        }
    }
}

/// One progress line: `done/total label eta Ns`. The ETA extrapolates from the
/// average time per finished file; it is 0 before any file finishes and once
/// everything is done.
pub fn progress_line(progress: ScanProgress, elapsed: std::time::Duration) -> String {
    let eta = if progress.done == 0 || progress.done >= progress.total {
        0
    } else {
        let per_file = elapsed.as_secs_f64() / progress.done as f64;
        (per_file * (progress.total - progress.done) as f64).round() as u64
    };
    format!(
        "{}/{} {} eta {}s",
        progress.done,
        progress.total,
        progress.stage.label(),
        eta
    )
}

/// Writes progress lines to stderr while a scan runs, when it is a terminal.
/// One line is overwritten in place (`\r`) and a final newline ends the last
/// one; a disabled instance writes nothing.
pub struct TerminalProgress {
    start: std::time::Instant,
    enabled: bool,
}

impl TerminalProgress {
    pub fn new(enabled: bool) -> Self {
        Self {
            start: std::time::Instant::now(),
            enabled,
        }
    }

    pub fn update(&mut self, progress: ScanProgress) {
        if !self.enabled {
            return;
        }
        eprint!("\r{}", progress_line(progress, self.start.elapsed()));
        if progress.done == progress.total {
            eprintln!();
        }
    }
}

/// Optional hooks for a scan: a cancellation token, a pause token and a
/// progress callback. All are shared with the worker threads, so the callback
/// must be `Sync`.
pub struct ScanControl<'a> {
    pub cancel: Option<&'a AtomicBool>,
    /// While this token is set, workers wait instead of taking new work.
    pub pause: Option<&'a AtomicBool>,
    pub on_progress: Option<&'a (dyn Fn(ScanProgress) + Sync)>,
}

impl Default for ScanControl<'_> {
    fn default() -> Self {
        Self {
            cancel: None,
            pause: None,
            on_progress: None,
        }
    }
}

/// True when the token is set; `None` means nothing can cancel.
fn cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|token| token.load(Ordering::SeqCst))
}

/// Blocks while `pause` is set, checking `cancel` every 50 ms. Returns `true`
/// once resumed (or when there is nothing to pause on), `false` when cancelled.
pub fn wait_while_paused(cancel: Option<&AtomicBool>, pause: Option<&AtomicBool>) -> bool {
    while pause.is_some_and(|token| token.load(Ordering::SeqCst)) {
        if cancelled(cancel) {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    !cancelled(cancel)
}

/// Shared progress bookkeeping for one scan. The lock covers the increment and
/// the callback together, so reports are observed in increasing `done` order.
struct ProgressReporter<'a> {
    roots: &'a [PathBuf],
    total: usize,
    /// Files under each root, counted once after the walk.
    root_totals: Vec<usize>,
    state: Mutex<ProgressState>,
    on_progress: Option<&'a (dyn Fn(ScanProgress) + Sync)>,
}

#[derive(Default)]
struct ProgressState {
    done: usize,
    root_done: Vec<usize>,
}

impl ProgressReporter<'_> {
    fn file_finished(&self, path: &Path) {
        let mut state = self.state.lock().unwrap();
        state.done += 1;
        let root = path_root_index(path, self.roots).map(|index| {
            let done = &mut state.root_done[index];
            *done += 1;
            RootProgress {
                index,
                done: *done,
                total: self.root_totals[index],
            }
        });
        if let Some(on_progress) = self.on_progress {
            on_progress(ScanProgress {
                done: state.done,
                total: self.total,
                stage: ScanStage::Sampling,
                root,
            });
        }
    }
}

/// One media file that samples fine but does not decode end to end.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BrokenMedia {
    pub path: PathBuf,
    /// ffmpeg's stderr, or a generic message when the source cannot explain it.
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct NearDuplicateGroup {
    pub paths: Vec<PathBuf>,
    pub difference: f32,
}

/// One source video with the clips contained in it.
#[derive(Debug, Clone, PartialEq)]
pub struct PartialClipGroup {
    pub source: PathBuf,
    pub clips: Vec<PartialClipMatch>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PartialClipMatch {
    pub path: PathBuf,
    pub similarity: f32,
    pub offset_seconds: f64,
}

/// Per-file AI frame embeddings aligned with the sampled positions: `None`
/// slots are dark or undecodable frames.
pub type AiEmbeddings = HashMap<PathBuf, Vec<Option<Vec<i8>>>>;

/// Video or image classification by extension.
pub fn file_kind(path: &Path, include_images: bool) -> Option<EntryKind> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if crate::exact::VIDEO_EXTENSIONS.contains(&extension.as_str()) {
        Some(EntryKind::Video)
    } else if include_images && IMAGE_EXTENSIONS.contains(&extension.as_str()) {
        Some(EntryKind::Image)
    } else {
        None
    }
}

/// Result of a walk over one or more roots: the files and directories kept by
/// the filters, plus the entries the walk could not read.
#[derive(Debug, Default)]
pub struct WalkOutcome {
    pub files: Vec<PathBuf>,
    /// Every kept directory with its depth below its root (the root is depth 0).
    pub dirs: Vec<(PathBuf, usize)>,
    /// Paths the walk could not read, with the reason; never fatal.
    pub skipped: Vec<(PathBuf, String)>,
}

/// Enumerates the files and directories kept by the walk filters under every
/// root.
///
/// Directories are pruned when hidden (unless `include_hidden_dirs`), when
/// they are the `.duplicates` quarantine folder, deeper than `max_depth`, when
/// matching `excluded_dirs` or `excluded_patterns`, when their inherited folder
/// state is `Excluded`, or when on another file system and `one_file_system` is
/// set. Files outside the size, extension or date range, files not matching
/// `included_patterns` (when set), hidden dot-files when `exclude_hidden_files`
/// is set, read-only files when
/// `skip_readonly` is set, and files whose owner or group is outside the
/// allowed lists (Unix) are dropped, and file symlinks are only kept when
/// `include_symlinks` is set. Unreadable files
/// (`skip_unreadable`) and walk errors (permission denied, symlink loops) are
/// collected in `skipped` instead of aborting.
pub fn walk_roots(roots: &[PathBuf], config: &Config) -> WalkOutcome {
    let patterns = PatternSet::parse(&config.excluded_patterns);
    let included = PatternSet::parse(&config.included_patterns);
    let include_extensions: Vec<String> = config
        .include_extensions
        .iter()
        .map(|extension| normalize_extension(extension))
        .collect();
    let exclude_extensions: Vec<String> = config
        .exclude_extensions
        .iter()
        .map(|extension| normalize_extension(extension))
        .collect();
    let mut outcome = WalkOutcome::default();

    for root in roots {
        // A file named directly is kept as-is: the user chose it, so it
        // bypasses the selection filters; only an explicit exclude drops it,
        // anchored at its parent directory.
        if root.is_file() {
            let relative = Path::new(root.file_name().unwrap_or_default());
            if !patterns.is_excluded(relative, false) {
                outcome.files.push(root.clone());
            }
            continue;
        }
        let walker = WalkDir::new(root)
            .follow_links(config.follow_symlinks)
            .into_iter()
            .filter_entry(|entry| {
                if entry.depth() == 0 || !entry.file_type().is_dir() {
                    return true;
                }
                let name = entry.file_name().to_string_lossy();
                // The quarantine folder is never scanned, hidden or not.
                if name == ".duplicates" {
                    return false;
                }
                if name.starts_with('.') && !config.include_hidden_dirs {
                    return false;
                }
                if config.max_depth.is_some_and(|max| entry.depth() >= max) {
                    return false;
                }
                let path = entry.path().to_string_lossy();
                if config
                    .excluded_dirs
                    .iter()
                    .any(|pattern| dir_matches_pattern(&path, pattern))
                {
                    return false;
                }
                let relative = entry.path().strip_prefix(root).unwrap_or(entry.path());
                if patterns.is_excluded(relative, true) {
                    return false;
                }
                if folder_state_of(
                    entry.path(),
                    &config.folder_states,
                    &config.reference_folders,
                ) == FolderState::Excluded
                {
                    return false;
                }
                !config.one_file_system || same_file_system(root, entry.path())
            });

        for entry in walker {
            let entry = match entry {
                Ok(entry) => entry,
                Err(err) => {
                    let path = err.path().map(Path::to_path_buf).unwrap_or_default();
                    outcome.skipped.push((path, err.to_string()));
                    continue;
                }
            };
            if entry.file_type().is_dir() {
                let depth = entry.depth();
                outcome.dirs.push((entry.into_path(), depth));
                continue;
            }
            let file_type = entry.file_type();
            if !file_type.is_file() && !file_type.is_symlink() {
                continue;
            }
            let path = entry.path().to_path_buf();
            if config.exclude_hidden_files && entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            if patterns.is_excluded(path.strip_prefix(root).unwrap_or(&path), false) {
                continue;
            }
            // A file symlink is kept only when asked for, and its size and
            // timestamps come from the target. Directory links stay governed
            // by `follow_symlinks`; a link whose target cannot be read is
            // reported as skipped, never fatal.
            let metadata = if file_type.is_symlink() {
                if !config.include_symlinks {
                    continue;
                }
                match std::fs::metadata(&path) {
                    Ok(metadata) if metadata.is_file() => metadata,
                    Ok(_) => continue,
                    Err(err) => {
                        outcome.skipped.push((path, err.to_string()));
                        continue;
                    }
                }
            } else {
                match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(err) => {
                        outcome.skipped.push((path, err.to_string()));
                        continue;
                    }
                }
            };
            let size = metadata.len();
            if config.min_file_size.is_some_and(|min| size < min) {
                continue;
            }
            if config.max_file_size.is_some_and(|max| size > max) {
                continue;
            }
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .map(|extension| extension.to_ascii_lowercase());
            if !include_extensions.is_empty()
                && !extension
                    .as_ref()
                    .is_some_and(|extension| include_extensions.contains(extension))
            {
                continue;
            }
            if extension
                .as_ref()
                .is_some_and(|extension| exclude_extensions.contains(extension))
            {
                continue;
            }
            let mtime = mtime_millis(&metadata);
            if config
                .modified_after_millis
                .is_some_and(|after| mtime < after)
            {
                continue;
            }
            if config
                .modified_before_millis
                .is_some_and(|before| mtime > before)
            {
                continue;
            }
            // Inclusion only filters files, never directories: a matching file
            // may live under a directory whose own name does not match.
            if !included.is_empty()
                && !included.is_excluded(path.strip_prefix(root).unwrap_or(&path), false)
            {
                continue;
            }
            if permission_filtered(&metadata, config) {
                continue;
            }
            if config.skip_unreadable {
                if let Err(err) = File::open(&path) {
                    outcome.skipped.push((path, err.to_string()));
                    continue;
                }
            }
            outcome.files.push(path);
        }
    }

    outcome.files.sort();
    outcome.files.dedup();
    outcome.dirs.sort();
    outcome.dirs.dedup();
    outcome
}

/// Single-root compatibility wrapper over [`walk_roots`]: the kept files,
/// sorted.
pub fn walk_files(root: &Path, config: &Config) -> Vec<PathBuf> {
    walk_roots(&[root.to_path_buf()], config).files
}

/// Index of the longest root containing `path`, or `None` when it is under no
/// root. The longest root wins so a nested root is not shadowed by its parent.
pub fn path_root_index(path: &Path, roots: &[PathBuf]) -> Option<usize> {
    let mut best: Option<(usize, usize)> = None;
    for (index, root) in roots.iter().enumerate() {
        if is_under(path, root) {
            let depth = root.components().count();
            if best.is_none_or(|(_, best_depth)| depth > best_depth) {
                best = Some((index, depth));
            }
        }
    }
    best.map(|(index, _)| index)
}

/// Whether a pair may group while roots are isolated: both files must resolve
/// to the same root. A file outside every root is not restricted.
pub fn pair_allowed_by_root(a: &Path, b: &Path, roots: &[PathBuf]) -> bool {
    match (path_root_index(a, roots), path_root_index(b, roots)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Whether a pair satisfies the configured pair constraints: same or
/// different file name, same parent folder, and a modification-time window.
/// Unreadable files impose no mtime constraint.
pub fn pair_matches_constraints(a: &Path, b: &Path, config: &Config) -> bool {
    let same_name = match (a.file_name(), b.file_name()) {
        (Some(a_name), Some(b_name)) => same_path_text(Path::new(a_name), Path::new(b_name)),
        (a_name, b_name) => a_name.is_none() && b_name.is_none(),
    };
    if config.pair_same_name && !same_name {
        return false;
    }
    if config.pair_different_name && same_name {
        return false;
    }
    if config.pair_same_dirname {
        let same_dir = match (a.parent(), b.parent()) {
            (Some(a_dir), Some(b_dir)) => same_path_text(a_dir, b_dir),
            (a_dir, b_dir) => a_dir.is_none() && b_dir.is_none(),
        };
        if !same_dir {
            return false;
        }
    }
    if let Some(window) = config.pair_mtime_window_millis {
        if let (Some(a_time), Some(b_time)) = (modified_millis(a), modified_millis(b)) {
            if (a_time - b_time).abs() > window {
                return false;
            }
        }
    }
    true
}

/// Entry-level companion of [`pair_matches_constraints`]: whether a pair of
/// scanned entries satisfies the configured resolution and capture-date
/// constraints. Each check only applies when both entries know the value, so
/// unknown metadata never excludes a pair.
///
/// The PDQ pipeline does not use this: [`PdqEntry`](crate::pdq_scan::PdqEntry)
/// carries no resolution or capture date.
pub fn entry_pair_matches(a: &ScannedEntry, b: &ScannedEntry, config: &Config) -> bool {
    if config.pair_same_dimensions {
        if let (Some(a_width), Some(a_height), Some(b_width), Some(b_height)) =
            (a.width, a.height, b.width, b.height)
        {
            if (a_width, a_height) != (b_width, b_height) {
                return false;
            }
        }
    }
    if config.pair_same_capture_date {
        if let (Some(a_time), Some(b_time)) = (a.captured_millis, b.captured_millis) {
            if a_time.div_euclid(86_400_000) != b_time.div_euclid(86_400_000) {
                return false;
            }
        }
    }
    true
}

/// Case-insensitive path comparison on Windows, exact elsewhere.
fn same_path_text(a: &Path, b: &Path) -> bool {
    #[cfg(windows)]
    {
        a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

/// Modification time in milliseconds since the Unix epoch, when readable.
fn modified_millis(path: &Path) -> Option<i64> {
    path.metadata()
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|duration| duration.as_millis() as i64)
}

/// Memoizing [`path_root_index`] for pair loops: a path's root index is
/// resolved once instead of once per pair (pairs are O(n²)).
pub struct RootIndexer<'a> {
    roots: &'a [PathBuf],
    cache: RefCell<HashMap<PathBuf, Option<usize>>>,
}

impl<'a> RootIndexer<'a> {
    pub fn new(roots: &'a [PathBuf]) -> Self {
        Self {
            roots,
            cache: RefCell::new(HashMap::new()),
        }
    }

    /// Same result as [`path_root_index`], computed once per path.
    pub fn index_of(&self, path: &Path) -> Option<usize> {
        if let Some(&index) = self.cache.borrow().get(path) {
            return index;
        }
        let index = path_root_index(path, self.roots);
        self.cache.borrow_mut().insert(path.to_path_buf(), index);
        index
    }

    /// Same result as [`pair_allowed_by_root`], with both indexes cached.
    pub fn pair_allowed(&self, a: &Path, b: &Path) -> bool {
        match (self.index_of(a), self.index_of(b)) {
            (Some(a), Some(b)) => a == b,
            _ => true,
        }
    }
}

/// Reads a path list: NUL-separated when the input contains a NUL byte
/// (find-style output), newline-separated otherwise. Blank entries are dropped.
pub fn read_path_list(mut reader: impl std::io::BufRead) -> Vec<PathBuf> {
    let mut bytes = Vec::new();
    if reader.read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    let separator = if bytes.contains(&0) { 0 } else { b'\n' };
    bytes
        .split(|byte| *byte == separator)
        .filter_map(|entry| {
            let text = String::from_utf8_lossy(entry);
            let text = text.trim_end_matches('\r');
            if text.trim().is_empty() {
                None
            } else {
                Some(PathBuf::from(text))
            }
        })
        .collect()
}

/// Normalizes a configured extension: lowercase, without the leading dot.
fn normalize_extension(extension: &str) -> String {
    extension.trim_start_matches('.').to_ascii_lowercase()
}

/// True when `path` lives on the same file system as `root`: the same device
/// on Unix, the same drive prefix on Windows.
fn same_file_system(root: &Path, path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (root.metadata(), path.metadata()) {
            (Ok(root), Ok(metadata)) => root.dev() == metadata.dev(),
            _ => true,
        }
    }
    #[cfg(windows)]
    {
        fn drive_prefix(path: &Path) -> Option<String> {
            match path.components().next()? {
                std::path::Component::Prefix(prefix) => {
                    Some(prefix.as_os_str().to_string_lossy().into_owned())
                }
                _ => None,
            }
        }
        match (drive_prefix(root), drive_prefix(path)) {
            (Some(root), Some(path)) => root.eq_ignore_ascii_case(&path),
            _ => true,
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (root, path);
        true
    }
}

/// True when the permission filters drop this file: read-only files when
/// `skip_readonly` is set, or an owner/group outside the allowed lists. The
/// uid/gid lists are only evaluated on Unix, where they exist; an empty list
/// allows every value.
fn permission_filtered(metadata: &std::fs::Metadata, config: &Config) -> bool {
    let readonly = config.skip_readonly && metadata.permissions().readonly();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        readonly
            || (!config.allowed_uids.is_empty() && !config.allowed_uids.contains(&metadata.uid()))
            || (!config.allowed_gids.is_empty() && !config.allowed_gids.contains(&metadata.gid()))
    }
    #[cfg(not(unix))]
    {
        readonly
    }
}

/// Simple wildcard match of a directory path against an exclude pattern:
/// `*` matches any string and the pattern is tried against every path
/// component. Case-insensitive on Windows.
pub fn dir_matches_pattern(path: &str, pattern: &str) -> bool {
    #[cfg(windows)]
    let (path, pattern) = (path.to_lowercase(), pattern.to_lowercase());
    #[cfg(not(windows))]
    let (path, pattern) = (path.to_string(), pattern.to_string());
    path.split(['/', '\\'])
        .any(|component| wildcard_match(component, &pattern))
}

/// Anchored glob match where `*` matches any (possibly empty) string.
fn wildcard_match(text: &str, pattern: &str) -> bool {
    let (text, pattern) = (text.as_bytes(), pattern.as_bytes());
    let (mut t, mut p) = (0, 0);
    // Pattern position after the last star and the text position it was
    // first tried at, for backtracking.
    let mut backtrack: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            backtrack = Some((p + 1, t));
            p += 1;
        } else if p < pattern.len() && pattern[p] == text[t] {
            t += 1;
            p += 1;
        } else if let Some((star_p, star_t)) = backtrack {
            p = star_p;
            t = star_t + 1;
            backtrack = Some((star_p, star_t + 1));
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

/// Collapses hard links (different paths, one file on disk) to a single
/// representative. Returns the representatives and, per representative, the
/// alias paths that were folded into it.
pub fn fold_hardlinks(paths: Vec<PathBuf>) -> (Vec<PathBuf>, BTreeMap<PathBuf, Vec<PathBuf>>) {
    let mut by_identity: HashMap<same_file::Handle, Vec<PathBuf>> = HashMap::new();
    let mut representatives = Vec::new();
    for path in paths {
        match same_file::Handle::from_path(&path) {
            Ok(handle) => by_identity.entry(handle).or_default().push(path),
            // No identity (e.g. a broken link): keep the path on its own.
            Err(_) => representatives.push(path),
        }
    }
    let mut aliases = BTreeMap::new();
    for (_, mut group) in by_identity {
        group.sort();
        group.dedup();
        let representative = group.remove(0);
        if !group.is_empty() {
            aliases.insert(representative.clone(), group);
        }
        representatives.push(representative);
    }
    representatives.sort();
    (representatives, aliases)
}

/// Modification time in milliseconds since the Unix epoch.
pub fn mtime_millis(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct FileTime {
    low: u32,
    high: u32,
}

#[cfg(windows)]
#[repr(C)]
#[derive(Default)]
struct ByHandleFileInformation {
    file_attributes: u32,
    creation_time: FileTime,
    last_access_time: FileTime,
    last_write_time: FileTime,
    volume_serial_number: u32,
    file_size_high: u32,
    file_size_low: u32,
    number_of_links: u32,
    file_index_high: u32,
    file_index_low: u32,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    #[link_name = "GetFileInformationByHandle"]
    fn get_file_information_by_handle(
        file: *mut std::ffi::c_void,
        information: *mut ByHandleFileInformation,
    ) -> i32;
}

/// Stable identity of one file on disk: `dev:ino` on Unix, `volume:index` on
/// Windows. Two paths that are the same file (a rename, a hard link) share it,
/// so the cache can follow a file across renames. `None` when it cannot be read.
pub fn file_identity(path: &Path) -> Option<String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let metadata = std::fs::metadata(path).ok()?;
        Some(format!("{}:{}", metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        let file = File::open(path).ok()?;
        let mut information = ByHandleFileInformation::default();
        // SAFETY: the handle is valid for the open file and the out-pointer
        // points at a correctly sized, initialized struct.
        let ok = unsafe {
            get_file_information_by_handle(
                file.as_raw_handle() as *mut std::ffi::c_void,
                &mut information,
            )
        };
        if ok == 0 {
            return None;
        }
        let index =
            ((information.file_index_high as u64) << 32) | information.file_index_low as u64;
        Some(format!("{}:{}", information.volume_serial_number, index))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = path;
        None
    }
}

/// Cheap content identity: blake3 over the size plus head and tail 64 KiB.
pub fn content_hash(path: &Path) -> std::io::Result<String> {
    const CHUNK: u64 = 64 * 1024;
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    let mut hasher = blake3::Hasher::new();
    hasher.update(&size.to_le_bytes());
    if size <= 2 * CHUNK {
        let mut buffer = Vec::new();
        file.read_to_end(&mut buffer)?;
        hasher.update(&buffer);
    } else {
        let mut head = vec![0u8; CHUNK as usize];
        file.read_exact(&mut head)?;
        hasher.update(&head);
        file.seek(SeekFrom::End(-(CHUNK as i64)))?;
        let mut tail = vec![0u8; CHUNK as usize];
        file.read_exact(&mut tail)?;
        hasher.update(&tail);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

/// Like [`content_hash`], but reuses a hash stored in the file's xattr when
/// the stored size and mtime still match. Off Unix nothing is stored, so it
/// is exactly [`content_hash`].
pub fn content_hash_cached(path: &Path) -> std::io::Result<String> {
    let metadata = std::fs::metadata(path)?;
    let (size, mtime) = (metadata.len(), mtime_millis(&metadata));
    if let Some((stored_size, stored_mtime, hash)) = crate::checksum::read_checksum(path) {
        if stored_size == size && stored_mtime == mtime {
            return Ok(hash);
        }
    }
    let hash = content_hash(path)?;
    crate::checksum::write_checksum(path, size, mtime, &hash);
    Ok(hash)
}

fn expected_positions(kind: EntryKind, positions: &[f32]) -> Vec<f64> {
    match kind {
        EntryKind::Image => vec![0.0],
        EntryKind::Video => positions.iter().map(|&p| p as f64).collect(),
    }
}

/// Resolution, codec, bitrate and fps of one file: filled from a probe or
/// copied back out of the cache.
#[derive(Debug, Clone, Default)]
struct MediaAttributes {
    width: Option<u32>,
    height: Option<u32>,
    bitrate: Option<u64>,
    codec: Option<String>,
    fps: Option<f64>,
}

impl MediaAttributes {
    /// Takes the first real video stream (attached pictures excluded) plus the
    /// container bitrate.
    fn from_media_info(info: &MediaInfo) -> Self {
        let stream = info
            .streams
            .iter()
            .find(|stream| stream.codec_type == "video" && !stream.attached_pic);
        Self {
            width: stream
                .and_then(|stream| stream.width)
                .and_then(|width| u32::try_from(width).ok()),
            height: stream
                .and_then(|stream| stream.height)
                .and_then(|height| u32::try_from(height).ok()),
            bitrate: info.bitrate_bps,
            codec: stream.and_then(|stream| stream.codec_name.clone()),
            fps: stream.and_then(|stream| stream.r_frame_rate),
        }
    }

    fn from_cached(cached: &CachedFile) -> Self {
        Self {
            width: cached.width,
            height: cached.height,
            bitrate: cached.bitrate,
            codec: cached.codec.clone(),
            fps: cached.fps,
        }
    }

    /// True when nothing is known: rows migrated from an older database have
    /// no media attributes yet.
    fn is_empty(&self) -> bool {
        self.width.is_none()
            && self.height.is_none()
            && self.bitrate.is_none()
            && self.codec.is_none()
            && self.fps.is_none()
    }
}

/// Samples one path: probe video metadata, reuse or refresh the cache entry,
/// and decode the configured sample positions. Returns `None` when the cache
/// says the file can be skipped.
fn sample_one(
    path: &Path,
    kind: EntryKind,
    positions: &[f32],
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
) -> anyhow::Result<Option<ScannedEntry>> {
    let metadata = std::fs::metadata(path)?;
    let size = metadata.len();
    let mtime = mtime_millis(&metadata);
    let path_key = path.to_string_lossy().to_string();
    let expected = expected_positions(kind, positions);

    // Cache lookup: the path first, then a rename-aware relink by file
    // identity, then the older content-hash relink.
    let mut cached = cache.get_file(&path_key)?;
    let identity = file_identity(path);
    if cached.is_none() {
        if let Some(identity) = &identity {
            if let Some(candidate) = cache.get_file_by_identity(identity)? {
                if !Path::new(&candidate.path).exists() {
                    match cache.relink(&candidate.path, &path_key) {
                        Ok(()) => cached = cache.get_file(&path_key)?,
                        // Another worker linked the same identity first.
                        Err(rusqlite::Error::SqliteFailure(err, _))
                            if err.code == rusqlite::ErrorCode::ConstraintViolation => {}
                        Err(err) => return Err(err.into()),
                    }
                }
            }
        }
    }
    if cached.is_none() {
        if let Ok(hash) = content_hash_cached(path) {
            for candidate in cache.find_by_hash(size, &hash)? {
                if !Path::new(&candidate.path).exists() {
                    cache.relink(&candidate.path, &path_key)?;
                    cached = cache.get_file(&path_key)?;
                    break;
                }
            }
        }
    }
    // A cache hit backfills the identity column (rows from older databases).
    if let (Some(identity), Some(entry)) = (&identity, cached.as_mut()) {
        if entry.identity.as_deref() != Some(identity.as_str()) {
            cache.set_identity(&path_key, identity)?;
            entry.identity = Some(identity.clone());
        }
    }
    // The path exists (metadata succeeded above), so a tombstone written while
    // it was gone no longer applies; a relink can carry one over from the old
    // path.
    if let Some(entry) = cached.as_mut() {
        if entry.missing {
            cache.clear_tombstone(&path_key)?;
            entry.missing = false;
        }
    }

    let decision = decide(cached.as_ref(), size, mtime, || content_hash_cached(path).ok());
    let samples_compatible = match &cached {
        Some(entry) => {
            let samples = cache.get_samples(&path_key)?;
            entry.is_compatible(
                crate::fingerprint::FINGERPRINT_ALGORITHM_GRAY_PHASH,
                crate::fingerprint::FINGERPRINT_VERSION,
                expected.len(),
            ) && samples.len() == expected.len()
                && samples
                    .iter()
                    .zip(&expected)
                    .all(|(sample, &position)| sample.position == position)
        }
        None => false,
    };

    match decision {
        CacheDecision::Reuse | CacheDecision::KeepAnalysis if samples_compatible => {
            if decision == CacheDecision::KeepAnalysis {
                cache.touch_mtime(&path_key, mtime)?;
            }
            let cached = cached.expect("checked above");
            let mut attributes = MediaAttributes::from_cached(&cached);
            let mut captured_millis = cached.captured_millis;
            // Rows migrated from an older database keep the attributes unset:
            // probe once, store the result and reuse it from then on.
            if kind == EntryKind::Video && attributes.is_empty() {
                let info = source.probe(path)?;
                attributes = MediaAttributes::from_media_info(&info);
                captured_millis =
                    captured_millis.or_else(|| crate::probe::creation_time_millis(&info));
                cache.upsert_file(&CachedFile {
                    mtime,
                    width: attributes.width,
                    height: attributes.height,
                    bitrate: attributes.bitrate,
                    codec: attributes.codec.clone(),
                    fps: attributes.fps,
                    captured_millis,
                    ..cached.clone()
                })?;
            }
            let audio_fingerprint =
                if config.enable_partial_clip_detection && kind == EntryKind::Video {
                    match cached.audio_fingerprint {
                        Some(fingerprint) => Some(fingerprint),
                        None => {
                            let fingerprint =
                                fingerprint_from_pcm(&source.audio_pcm(path)?);
                            cache.set_audio_fingerprint(&path_key, Some(&fingerprint))?;
                            Some(fingerprint)
                        }
                    }
                } else {
                    None
                };
            Ok(Some(ScannedEntry {
                path: path.to_path_buf(),
                kind,
                duration: cached.duration,
                samples: cache.get_samples(&path_key)?,
                too_dark: cached.flags & TOO_DARK != 0,
                audio_fingerprint,
                size,
                mtime,
                width: attributes.width,
                height: attributes.height,
                bitrate: attributes.bitrate,
                codec: attributes.codec,
                fps: attributes.fps,
                captured_millis,
            }))
        }
        _ => {
            let media = match kind {
                EntryKind::Video => Some(source.probe(path)?),
                EntryKind::Image => None,
            };
            let duration = media
                .as_ref()
                .map(|media| media.duration_seconds)
                .unwrap_or(0.0);
            let attributes = media
                .as_ref()
                .map(MediaAttributes::from_media_info)
                .unwrap_or_default();
            let captured_millis = match kind {
                EntryKind::Video => media
                    .as_ref()
                    .and_then(crate::probe::creation_time_millis),
                EntryKind::Image => crate::exif::exif_timestamp_millis(path),
            };
            let mut samples = Vec::new();
            for &position in &expected {
                let timestamp = match kind {
                    EntryKind::Video => sample_timestamp(
                        duration,
                        position as f32,
                        config.max_sampling_duration_seconds,
                    ),
                    EntryKind::Image => 0.0,
                };
                if let Some(gray) = source.gray_frame(path, timestamp)? {
                    let phash = phash(&gray);
                    samples.push(CachedSample {
                        position,
                        gray,
                        phash,
                    });
                }
            }
            if samples.is_empty() {
                anyhow::bail!("no frames could be sampled");
            }
            let too_dark = samples
                .iter()
                .all(|sample| !verify_gray_scale(&sample.gray, 80.0));
            let flags = if too_dark { TOO_DARK } else { 0 };
            cache.upsert_file(&CachedFile {
                path: path_key.clone(),
                size,
                mtime,
                content_hash: content_hash_cached(path).ok(),
                duration,
                kind,
                flags,
                audio_fingerprint: None,
                fp_algorithm: crate::fingerprint::FINGERPRINT_ALGORITHM_GRAY_PHASH,
                fp_version: crate::fingerprint::FINGERPRINT_VERSION,
                thumbnail_count: expected.len() as u32,
                width: attributes.width,
                height: attributes.height,
                bitrate: attributes.bitrate,
                codec: attributes.codec.clone(),
                fps: attributes.fps,
                captured_millis,
                identity: identity.clone(),
                missing: false,
            })?;
            cache.put_samples(&path_key, &samples)?;
            let audio_fingerprint =
                if config.enable_partial_clip_detection && kind == EntryKind::Video {
                    let fingerprint = fingerprint_from_pcm(&source.audio_pcm(path)?);
                    cache.set_audio_fingerprint(&path_key, Some(&fingerprint))?;
                    Some(fingerprint)
                } else {
                    None
                };
            Ok(Some(ScannedEntry {
                path: path.to_path_buf(),
                kind,
                duration,
                samples,
                too_dark,
                audio_fingerprint,
                size,
                mtime,
                width: attributes.width,
                height: attributes.height,
                bitrate: attributes.bitrate,
                codec: attributes.codec,
                fps: attributes.fps,
                captured_millis,
            }))
        }
    }
}

/// One path's scan result: the sampled entry (when one was produced) and,
/// when full-decode verification ran and failed, the broken-media record.
type ScannedPath = (Option<ScannedEntry>, Option<BrokenMedia>);

/// Samples one path and, when `verify_media_decode` is set, fully decodes it.
/// A file can be sampled successfully and still be broken; the two lists stay
/// separate. A verification that cannot run is a normal scan error.
fn scan_one(
    path: &Path,
    kind: EntryKind,
    positions: &[f32],
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
) -> anyhow::Result<ScannedPath> {
    let entry = sample_one(path, kind, positions, config, cache, source)?;
    let mut broken = None;
    if let (true, Some(entry)) = (config.verify_media_decode, &entry) {
        broken = source
            .verify_decode_reason(&entry.path)?
            .map(|reason| BrokenMedia {
                path: entry.path.clone(),
                reason,
            });
    }
    Ok((entry, broken))
}

/// Merges one path's result into the outcome: entries, broken media and errors
/// each land in their own list.
fn push_scan_result(outcome: &mut ScanOutcome, path: PathBuf, result: Result<ScannedPath, String>) {
    match result {
        Ok((entry, broken)) => {
            if let Some(entry) = entry {
                outcome.entries.push(entry);
            }
            if let Some(broken) = broken {
                outcome.broken.push(broken);
            }
        }
        Err(message) => outcome.errors.push((path, message)),
    }
}

/// Walks `root`, reuses or refreshes cache entries, samples missing ones.
pub fn scan(
    root: &Path,
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
) -> anyhow::Result<ScanOutcome> {
    scan_with_control(root, config, cache, source, &ScanControl::default())
}

/// Like [`scan`], with a cancellation token and a progress callback. Progress
/// fires once per finished file (errors included) and `done` only grows; the
/// cancellation token is checked before each file is taken, so in-flight files
/// finish. [`ScanOutcome::cancelled`] records whether the token was set.
pub fn scan_with_control(
    root: &Path,
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
    control: &ScanControl<'_>,
) -> anyhow::Result<ScanOutcome> {
    scan_roots_with_control(&[root.to_path_buf()], config, cache, source, control)
}

/// Like [`scan`], over several roots: the walk covers every root and the
/// per-file work is merged into one outcome.
///
/// The walk and hard-link folding run on the calling thread. When the device
/// and `scan_threads` allow it, the per-file work runs on worker threads, each
/// with its own cache connection; results are merged in path order, so any
/// thread count produces the same outcome.
pub fn scan_roots(
    roots: &[PathBuf],
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
) -> anyhow::Result<ScanOutcome> {
    scan_roots_with_control(roots, config, cache, source, &ScanControl::default())
}

/// [`scan_roots`] with a cancellation token and a progress callback.
pub fn scan_roots_with_control(
    roots: &[PathBuf],
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
    control: &ScanControl<'_>,
) -> anyhow::Result<ScanOutcome> {
    let mut outcome = ScanOutcome::default();
    let positions = sample_positions_in_range(
        config.thumbnail_count,
        config.sample_position_start,
        config.sample_position_end,
    );

    let walk = walk_roots(roots, config);
    outcome.errors.extend(walk.skipped);
    let mut paths = walk.files;
    paths.retain(|path| file_kind(path, config.include_images).is_some());
    if config.treat_hardlinks_as_one {
        let (folded, aliases) = fold_hardlinks(paths);
        paths = folded;
        outcome.aliases = aliases;
    }

    let device_root = roots.first().map_or(Path::new("."), PathBuf::as_path);
    let threads =
        crate::device::effective_parallelism(device_root, config.scan_threads).min(paths.len());
    // Count per root once: the progress reports only carry running counters.
    let mut root_totals = vec![0usize; roots.len()];
    for path in &paths {
        if let Some(index) = path_root_index(path, roots) {
            root_totals[index] += 1;
        }
    }
    let reporter = ProgressReporter {
        roots,
        total: paths.len(),
        root_totals,
        state: Mutex::new(ProgressState {
            done: 0,
            root_done: vec![0; roots.len()],
        }),
        on_progress: control.on_progress,
    };
    if threads <= 1 {
        for path in paths {
            if cancelled(control.cancel) {
                break;
            }
            if !wait_while_paused(control.cancel, control.pause) {
                break;
            }
            let Some(kind) = file_kind(&path, config.include_images) else {
                continue;
            };
            let result = scan_one(&path, kind, &positions, config, cache, source)
                .map_err(|err| format!("{err:#}"));
            reporter.file_finished(&path);
            push_scan_result(&mut outcome, path, result);
        }
    } else {
        for (path, result) in scan_paths_parallel(
            &paths,
            &positions,
            config,
            cache.path(),
            source,
            threads,
            control,
            &reporter,
        ) {
            push_scan_result(&mut outcome, path, result);
        }
    }
    outcome.cancelled = cancelled(control.cancel);
    outcome.entries.sort_by(|a, b| a.path.cmp(&b.path));
    outcome.broken.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(outcome)
}

/// One path's scan result, tagged with its path so the merge is order-independent.
type PathScanResult = (PathBuf, Result<ScannedPath, String>);

/// Scans `paths` with `threads` workers that share the job queue but each own
/// a cache connection. Workers stop taking jobs once `control.cancel` is set
/// and report every finished file to the progress reporter. Returns the
/// results sorted by path.
#[allow(clippy::too_many_arguments)]
fn scan_paths_parallel(
    paths: &[PathBuf],
    positions: &[f32],
    config: &Config,
    cache_path: &Path,
    source: &dyn FrameSource,
    threads: usize,
    control: &ScanControl<'_>,
    reporter: &ProgressReporter<'_>,
) -> Vec<PathScanResult> {
    let (job_tx, job_rx) = mpsc::channel::<PathBuf>();
    let job_rx = Mutex::new(job_rx);
    let (result_tx, result_rx) = mpsc::channel::<PathScanResult>();
    // Fill the queue before starting: the sender is gone when workers run, so
    // receiving a job never blocks while holding the queue lock.
    for path in paths {
        job_tx.send(path.clone()).expect("the job receiver lives here");
    }
    drop(job_tx);

    std::thread::scope(|scope| {
        let job_rx = &job_rx;
        for _ in 0..threads {
            let result_tx = result_tx.clone();
            scope.spawn(move || {
                let next_job = || job_rx.lock().unwrap().recv().ok();
                let mut cache = Cache::open(cache_path)
                    .map_err(|err| format!("could not open the cache: {err}"));
                loop {
                    if cancelled(control.cancel) {
                        break;
                    }
                    if !wait_while_paused(control.cancel, control.pause) {
                        break;
                    }
                    let Some(path) = next_job() else {
                        break;
                    };
                    let result = match &mut cache {
                        Ok(cache) => match file_kind(&path, config.include_images) {
                            Some(kind) => {
                                scan_one(&path, kind, positions, config, cache, source)
                                    .map_err(|err| format!("{err:#}"))
                            }
                            None => continue,
                        },
                        Err(message) => Err(message.clone()),
                    };
                    reporter.file_finished(&path);
                    let _ = result_tx.send((path, result));
                }
            });
        }
    });
    drop(result_tx);

    let mut results: Vec<PathScanResult> = result_rx.iter().collect();
    results.sort_by(|a, b| a.0.cmp(&b.0));
    results
}

/// Quality-relevant facts of one scanned entry, for the quality criteria.
pub fn media_facts(entry: &ScannedEntry) -> crate::quality::MediaFacts {
    crate::quality::MediaFacts {
        width: entry.width,
        height: entry.height,
        bitrate: entry.bitrate,
        codec: entry.codec.clone(),
        fps: entry.fps,
        duration: entry.duration,
        modified_millis: Some(entry.mtime),
        captured_millis: entry.captured_millis,
    }
}

/// BK-tree neighborhood union over every sample position: a superset of the
/// pairs that can pass the pHash quorum.
fn phash_candidate_pairs(
    phashes: &[Vec<u64>],
    max_bits: u32,
) -> std::collections::HashSet<(usize, usize)> {
    use crate::search::BkTree;

    let mut candidates = std::collections::HashSet::new();
    let position_count = phashes.iter().map(Vec::len).min().unwrap_or(0);
    for position in 0..position_count {
        let mut tree = BkTree::new();
        let mut by_hash: HashMap<u64, Vec<usize>> = HashMap::new();
        for (index, entry_hashes) in phashes.iter().enumerate() {
            let hash = entry_hashes[position];
            tree.insert(hash);
            by_hash.entry(hash).or_default().push(index);
        }
        for (index, entry_hashes) in phashes.iter().enumerate() {
            for neighbor in tree.search(entry_hashes[position], max_bits) {
                if let Some(indices) = by_hash.get(&neighbor) {
                    for &other in indices {
                        if other != index {
                            candidates.insert((index.min(other), index.max(other)));
                        }
                    }
                }
            }
        }
    }
    candidates
}

/// Groups scanned entries into near-duplicate groups.
pub fn compare_entries(entries: &[ScannedEntry], config: &Config) -> Vec<NearDuplicateGroup> {
    compare_entries_with(entries, config, |_, _| true)
}

/// Like [`compare_entries`], but `pair_allowed` can exclude candidate pairs
/// (ignore lists, reference folders).
pub fn compare_entries_with(
    entries: &[ScannedEntry],
    config: &Config,
    pair_allowed: impl Fn(&Path, &Path) -> bool,
) -> Vec<NearDuplicateGroup> {
    compare_entries_with_ai(entries, config, pair_allowed, None)
}

/// Like [`compare_entries_with`], but AI whole-video similarity can add pairs
/// on top of the visual comparison when `enable_ai_similarity` is set and both
/// entries have embeddings in `ai`.
pub fn compare_entries_with_ai(
    entries: &[ScannedEntry],
    config: &Config,
    pair_allowed: impl Fn(&Path, &Path) -> bool,
    ai: Option<&AiEmbeddings>,
) -> Vec<NearDuplicateGroup> {
    let expected = sample_positions_in_range(
        config.thumbnail_count,
        config.sample_position_start,
        config.sample_position_end,
    ).len();
    let usable: Vec<&ScannedEntry> = entries
        .iter()
        .filter(|entry| !entry.too_dark)
        .filter(|entry| match entry.kind {
            EntryKind::Video => entry.samples.len() == expected,
            EntryKind::Image => entry.samples.len() == 1,
        })
        .collect();

    // Snapshot each entry once; pairs then only borrow.
    let prepared: Vec<SampleSet> = usable
        .iter()
        .map(|entry| SampleSet {
            gray: entry.samples.iter().map(|s| s.gray.clone()).collect(),
            phashes: entry.samples.iter().map(|s| s.phash).collect(),
        })
        .collect();

    let mut pairs: HashMap<(usize, usize), f32> = HashMap::new();

    // Recall-safe candidate reduction: only while the active fingerprint is a
    // 64-bit hash the pair comparator actually uses, and orientation-tolerant
    // matching (rotation or mirroring) is off. Grayscale/combined comparison can
    // accept pairs whose pHash disagrees, a rotated or mirrored match would be
    // pruned by the tree, wider hashes are not indexed, and PDQ is grouped
    // elsewhere, so those get no tree.
    let orientation_comparison_enabled =
        config.compare_rotated || config.compare_horizontally_flipped;
    let hash_side = config.effective_hash_side();
    let reduction_bit_len = match config.fingerprint {
        FingerprintKind::PHash => 64,
        FingerprintKind::AHash | FingerprintKind::DHash | FingerprintKind::WHash => {
            crate::fingerprint::bit_len(hash_side)
        }
        FingerprintKind::Gray | FingerprintKind::PDQ => 0,
    };
    let candidate_pairs: Option<std::collections::HashSet<(usize, usize)>> =
        if reduction_bit_len == 64 && !orientation_comparison_enabled {
            let kind = config.fingerprint;
            let max_bits = crate::compare::max_hash_bits(config);
            let hashes: Vec<Vec<u64>> = prepared
                .iter()
                .map(|set| {
                    if kind == FingerprintKind::PHash {
                        set.phashes.clone()
                    } else {
                        derived_hash_words(set, kind, hash_side)
                            .into_iter()
                            .map(|words| words.first().copied().unwrap_or(0))
                            .collect()
                    }
                })
                .collect();
            Some(phash_candidate_pairs(&hashes, max_bits))
        } else {
            None
        };

    for i in 0..usable.len() {
        for j in i + 1..usable.len() {
            if let Some(candidates) = &candidate_pairs {
                if !candidates.contains(&(i, j)) {
                    continue;
                }
            }
            let (a, b) = (usable[i], usable[j]);
            if a.kind != b.kind {
                continue;
            }
            if !pair_allowed(&a.path, &b.path) {
                continue;
            }
            if !entry_pair_matches(a, b, config) {
                continue;
            }
            if a.kind == EntryKind::Video && !duration_matches(a.duration, b.duration, config) {
                continue;
            }
            if let Some(difference) =
                compare_with_confirmation(&prepared[i], &prepared[j], config)
            {
                pairs.insert((i, j), difference);
            }
        }
    }

    // Whole-video AI similarity: an extra pair source on top of the visual
    // comparison. Dark frames are `None` embeddings, so they drop out of the
    // mean naturally; every position counts as valid.
    if config.enable_ai_similarity {
        if let Some(ai) = ai {
            for i in 0..usable.len() {
                for j in i + 1..usable.len() {
                    let (a, b) = (usable[i], usable[j]);
                    if a.kind != b.kind || !pair_allowed(&a.path, &b.path) {
                        continue;
                    }
                    if !entry_pair_matches(a, b, config) {
                        continue;
                    }
                    let (Some(embeddings_a), Some(embeddings_b)) =
                        (ai.get(&a.path), ai.get(&b.path))
                    else {
                        continue;
                    };
                    let valid = vec![true; embeddings_a.len().min(embeddings_b.len())];
                    let Some(similarity) =
                        crate::ai::compute_ai_similarity(embeddings_a, embeddings_b, &valid)
                    else {
                        continue;
                    };
                    if similarity < config.ai_similarity_threshold {
                        continue;
                    }
                    let difference = 1.0 - similarity;
                    pairs
                        .entry((i, j))
                        .and_modify(|existing| *existing = existing.min(difference))
                        .or_insert(difference);
                }
            }
        }
    }

    let components = connected_components(usable.len(), |a, b| {
        let key = if a < b { (a, b) } else { (b, a) };
        pairs.contains_key(&key)
    });

    let mut groups = Vec::new();
    for component in components {
        if component.len() < 2 {
            continue;
        }
        let split = daisy_chain_split(
            component.len(),
            |a, b| {
                let (ga, gb) = (component[a], component[b]);
                let key = if ga < gb { (ga, gb) } else { (gb, ga) };
                pairs.contains_key(&key)
            },
            DEFAULT_MATRIX_BUDGET_BYTES,
        );
        for group in split.groups {
            if group.len() < 2 {
                continue;
            }
            let mut indices: Vec<usize> = group.iter().map(|&local| component[local]).collect();
            indices.sort_unstable();
            let mut difference = f32::MAX;
            for x in 0..indices.len() {
                for y in x + 1..indices.len() {
                    if let Some(&d) = pairs.get(&(indices[x], indices[y])) {
                        difference = difference.min(d);
                    }
                }
            }
            let mut paths: Vec<PathBuf> = indices.iter().map(|&i| usable[i].path.clone()).collect();
            paths.sort();
            groups.push(NearDuplicateGroup {
                paths,
                difference: if difference == f32::MAX { 0.0 } else { difference },
            });
        }
    }
    groups.sort_by(|a, b| a.paths.cmp(&b.paths));
    groups
}

/// Cached entries a fresh scan can be matched against, plus how many rows
/// were dropped because their fingerprint no longer matches the pipeline.
#[derive(Debug, Default)]
pub struct DbEntries {
    pub entries: Vec<ScannedEntry>,
    pub skipped_incompatible: usize,
}

/// Memory guard for database-wide matching: each cached entry holds every
/// sampled frame, so only this many are loaded and the rest are left out.
const DB_ENTRY_LIMIT: usize = 200_000;

/// One compatible cache row, with the identity it was stored under so a file
/// is never matched against itself through a second path (hard link, rename).
struct DbCandidate {
    entry: ScannedEntry,
    identity: Option<String>,
}

/// Reads every untombstoned cache row whose samples still match the current
/// pipeline, rebuilding the entry the scan would have produced.
fn db_candidates(cache: &Cache, config: &Config) -> rusqlite::Result<(Vec<DbCandidate>, usize)> {
    let positions = sample_positions_in_range(
        config.thumbnail_count,
        config.sample_position_start,
        config.sample_position_end,
    );
    let mut candidates = Vec::new();
    let mut skipped_incompatible = 0usize;
    for file in cache.list_files(None)? {
        if file.missing {
            continue;
        }
        if candidates.len() >= DB_ENTRY_LIMIT {
            eprintln!(
                "warning: database matching is capped at {DB_ENTRY_LIMIT} cached entries"
            );
            break;
        }
        let expected = expected_positions(file.kind, &positions);
        let samples = cache.get_samples(&file.path)?;
        let compatible = file.is_compatible(
            crate::fingerprint::FINGERPRINT_ALGORITHM_GRAY_PHASH,
            crate::fingerprint::FINGERPRINT_VERSION,
            expected.len(),
        ) && samples.len() == expected.len()
            && samples
                .iter()
                .zip(&expected)
                .all(|(sample, &position)| sample.position == position);
        if !compatible {
            skipped_incompatible += 1;
            continue;
        }
        candidates.push(DbCandidate {
            entry: ScannedEntry {
                path: PathBuf::from(&file.path),
                kind: file.kind,
                duration: file.duration,
                samples,
                too_dark: file.flags & TOO_DARK != 0,
                audio_fingerprint: file.audio_fingerprint,
                size: file.size,
                mtime: file.mtime,
                width: file.width,
                height: file.height,
                bitrate: file.bitrate,
                codec: file.codec,
                fps: file.fps,
                captured_millis: file.captured_millis,
            },
            identity: file.identity,
        });
    }
    Ok((candidates, skipped_incompatible))
}

/// Every cached entry that can be matched against a fresh scan, plus the
/// count of rows dropped as incompatible with the current fingerprint
/// pipeline. Tombstoned rows are not returned.
pub fn entries_from_cache(cache: &Cache, config: &Config) -> rusqlite::Result<DbEntries> {
    let (candidates, skipped_incompatible) = db_candidates(cache, config)?;
    Ok(DbEntries {
        entries: candidates
            .into_iter()
            .map(|candidate| candidate.entry)
            .collect(),
        skipped_incompatible,
    })
}

/// Groups freshly scanned entries against the rest of the cache: only pairs
/// with at least one new side are compared, and only groups with at least one
/// new path are returned. Cached rows that are the same file as a new entry
/// (same path or identity) never take part, so a file is never grouped with
/// itself.
pub fn against_db_groups(
    new_entries: &[ScannedEntry],
    config: &Config,
    cache: &Cache,
    pair_allowed: impl Fn(&Path, &Path) -> bool,
) -> rusqlite::Result<Vec<NearDuplicateGroup>> {
    Ok(against_db_groups_with_stats(new_entries, config, cache, pair_allowed)?.0)
}

/// [`against_db_groups`], also returning how many cached rows were dropped
/// because their fingerprint no longer matches the pipeline (the CLI warns).
pub fn against_db_groups_with_stats(
    new_entries: &[ScannedEntry],
    config: &Config,
    cache: &Cache,
    pair_allowed: impl Fn(&Path, &Path) -> bool,
) -> rusqlite::Result<(Vec<NearDuplicateGroup>, usize)> {
    let (candidates, skipped_incompatible) = db_candidates(cache, config)?;
    let new_paths: HashSet<&Path> = new_entries.iter().map(|entry| entry.path.as_path()).collect();
    let new_identities: HashSet<String> = new_entries
        .iter()
        .filter_map(|entry| file_identity(&entry.path))
        .collect();

    let mut combined = new_entries.to_vec();
    for candidate in candidates {
        if new_paths.contains(candidate.entry.path.as_path()) {
            continue;
        }
        if candidate
            .identity
            .as_ref()
            .is_some_and(|identity| new_identities.contains(identity))
        {
            continue;
        }
        combined.push(candidate.entry);
    }

    let entry_by_path: HashMap<&Path, &ScannedEntry> =
        combined.iter().map(|entry| (entry.path.as_path(), entry)).collect();
    let groups = compare_entries_with(&combined, config, |a, b| {
        (new_paths.contains(a) || new_paths.contains(b))
            && pair_allowed(a, b)
            && match (entry_by_path.get(a), entry_by_path.get(b)) {
                (Some(a), Some(b)) => entry_pair_matches(a, b, config),
                _ => true,
            }
    });
    let groups = groups
        .into_iter()
        .filter(|group| group.paths.iter().any(|path| new_paths.contains(path.as_path())))
        .collect();
    Ok((groups, skipped_incompatible))
}

/// Finds partial clips: a shorter video whose audio fingerprint matches a
/// window of a longer video (VDF `ScanForPartialDuplicates`).
pub fn find_partial_clips(
    entries: &[ScannedEntry],
    config: &Config,
    source: &dyn FrameSource,
) -> Vec<PartialClipGroup> {
    let mut candidates: Vec<&ScannedEntry> = entries
        .iter()
        .filter(|entry| entry.kind == EntryKind::Video)
        .filter(|entry| {
            entry
                .audio_fingerprint
                .as_ref()
                .map(|fp| fp.len() >= 2 && !is_silent_fingerprint(fp))
                .unwrap_or(false)
        })
        .collect();
    candidates.sort_by(|a, b| {
        b.duration
            .partial_cmp(&a.duration)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut matches: Vec<PartialMatch> = Vec::new();
    for i in 0..candidates.len() {
        let source_entry = candidates[i];
        let source_fp = source_entry.audio_fingerprint.as_ref().unwrap();
        for j in (i + 1)..candidates.len() {
            let clip_entry = candidates[j];
            if clip_entry.duration < 1.0 {
                continue;
            }
            let ratio = clip_entry.duration / source_entry.duration;
            if ratio >= 0.95 {
                continue;
            }
            if ratio < config.partial_clip_min_ratio {
                break; // sorted by duration desc: the ratio only shrinks from here
            }
            let clip_fp = clip_entry.audio_fingerprint.as_ref().unwrap();
            if clip_fp.len() >= source_fp.len() {
                continue;
            }
            let (similarity, offset) = sliding_window_compare(
                clip_fp,
                source_fp,
                config.partial_clip_similarity_threshold,
            );
            if similarity < config.partial_clip_similarity_threshold {
                continue;
            }
            matches.push(PartialMatch {
                source: i,
                clip: j,
                similarity,
                offset_blocks: offset,
            });
        }
    }

    if config.partial_clip_require_visual_match {
        matches.retain(|m| {
            verify_partial_clip_visually(
                source,
                &candidates[m.source].path,
                &candidates[m.clip].path,
                m.offset_blocks as f64,
                candidates[m.clip].duration,
                candidates[m.source].duration,
                config.partial_clip_visual_threshold,
            )
        });
    }

    let assignments = assign_partial_clip_groups(&matches);
    let mut groups: HashMap<usize, PartialClipGroup> = HashMap::new();
    for assignment in assignments {
        let group = groups.entry(assignment.group).or_insert_with(|| PartialClipGroup {
            source: candidates[assignment.source].path.clone(),
            clips: Vec::new(),
        });
        group.clips.push(PartialClipMatch {
            path: candidates[assignment.clip].path.clone(),
            similarity: assignment.similarity,
            offset_seconds: assignment.offset_blocks as f64,
        });
    }
    let mut groups: Vec<PartialClipGroup> = groups.into_values().collect();
    groups.sort_by(|a, b| a.source.cmp(&b.source));
    groups
}

/// Embeds one RGB frame per sampled position of every video, reusing cached
/// embeddings for the same model. Returns the per-path embeddings (aligned with
/// the sampled positions) and the per-path failures; a failed frame stays
/// `None` and its file is retried on the next run.
#[cfg(feature = "onnx")]
pub fn embed_ai_frames(
    entries: &[ScannedEntry],
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
    embedder: &mut crate::ai_onnx::OnnxEmbedder,
) -> anyhow::Result<(AiEmbeddings, Vec<(PathBuf, String)>)> {
    embed_ai_frames_with_control(entries, config, cache, source, embedder, None)
}

/// Like [`embed_ai_frames`], but stops before the next entry once `cancel` is
/// set (the entry in flight finishes). Entries embedded so far are returned.
#[cfg(feature = "onnx")]
pub fn embed_ai_frames_with_control(
    entries: &[ScannedEntry],
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
    embedder: &mut crate::ai_onnx::OnnxEmbedder,
    cancel: Option<&AtomicBool>,
) -> anyhow::Result<(AiEmbeddings, Vec<(PathBuf, String)>)> {
    let positions = sample_positions_in_range(
        config.thumbnail_count,
        config.sample_position_start,
        config.sample_position_end,
    );
    let size = embedder.input_side();
    let model_id = embedder.model_id().to_string();
    let mut embeddings = AiEmbeddings::new();
    let mut errors: Vec<(PathBuf, String)> = Vec::new();

    for entry in entries {
        if cancelled(cancel) {
            break;
        }
        if entry.kind != EntryKind::Video || entry.too_dark {
            continue;
        }
        let expected = expected_positions(entry.kind, &positions);
        if expected.is_empty() {
            continue;
        }
        let path_key = entry.path.to_string_lossy().to_string();
        let cached = cache.get_ai_embeddings(&path_key, &model_id, entry.size, entry.mtime)?;
        let cache_is_current = cached.len() == expected.len()
            && cached
                .iter()
                .all(|(position, _)| expected.iter().any(|expected| expected == position));

        let mut values: Vec<Option<Vec<i8>>> = Vec::with_capacity(expected.len());
        if cache_is_current {
            for position in &expected {
                let embedding = cached
                    .iter()
                    .find(|(cached_position, _)| cached_position == position)
                    .map(|(_, embedding)| embedding.clone())
                    .unwrap_or_default();
                values.push(if embedding.is_empty() { None } else { Some(embedding) });
            }
            embeddings.insert(entry.path.clone(), values);
            continue;
        }

        // An empty embedding marks a position that stays `None` (dark or
        // missing frame), so a later run can tell a cached `None` from a
        // position that was never cached.
        let mut fresh: Vec<(f64, Vec<i8>)> = Vec::with_capacity(expected.len());
        let mut failed = false;
        for &position in &expected {
            let timestamp = sample_timestamp(
                entry.duration,
                position as f32,
                config.max_sampling_duration_seconds,
            );
            let rgb = match source.ai_frame(&entry.path, timestamp, size) {
                Ok(rgb) => rgb,
                Err(err) => {
                    errors.push((entry.path.clone(), format!("{err:#}")));
                    failed = true;
                    break;
                }
            };
            let embedding = match rgb {
                Some(rgb) if crate::fingerprint::verify_rgb_frame_values(&rgb, 80.0) => {
                    match embedder.embed_rgb(&rgb, size) {
                        Ok(embedding) => Some(embedding),
                        Err(err) => {
                            errors.push((entry.path.clone(), format!("{err:#}")));
                            failed = true;
                            break;
                        }
                    }
                }
                _ => None,
            };
            fresh.push((position, embedding.clone().unwrap_or_default()));
            values.push(embedding);
        }
        if failed {
            values.resize(expected.len(), None);
        } else {
            cache.put_ai_embeddings(&path_key, &model_id, entry.size, entry.mtime, &fresh)?;
        }
        embeddings.insert(entry.path.clone(), values);
    }

    Ok((embeddings, errors))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{FolderState, FolderStateEntry};
    use crate::fingerprint::GRAY_LEN;
    use crate::probe::MediaInfo;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakeSource {
        duration: f64,
        frame: Vec<u8>,
        fail_path: Option<PathBuf>,
        broken_path: Option<PathBuf>,
        creation_time: Option<String>,
        probe_calls: AtomicUsize,
        frame_calls: AtomicUsize,
    }

    impl FakeSource {
        fn new(frame_byte: u8) -> Self {
            Self {
                duration: 10.0,
                frame: vec![frame_byte; GRAY_LEN],
                fail_path: None,
                broken_path: None,
                creation_time: None,
                probe_calls: AtomicUsize::new(0),
                frame_calls: AtomicUsize::new(0),
            }
        }
    }

    impl FrameSource for FakeSource {
        fn probe(&self, path: &Path) -> anyhow::Result<MediaInfo> {
            self.probe_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_path.as_deref() == Some(path) {
                anyhow::bail!("probe failed");
            }
            let mut tags = std::collections::BTreeMap::new();
            if let Some(creation_time) = &self.creation_time {
                tags.insert("creation_time".to_string(), creation_time.clone());
            }
            Ok(MediaInfo {
                duration_seconds: self.duration,
                bitrate_bps: Some(1_500_000),
                tags,
                streams: vec![crate::probe::StreamInfo {
                    index: 0,
                    codec_type: "video".to_string(),
                    codec_name: Some("h264".to_string()),
                    width: Some(320),
                    height: Some(240),
                    r_frame_rate: Some(30.0),
                    attached_pic: false,
                }],
            })
        }

        fn gray_frame(&self, path: &Path, _timestamp: f64) -> anyhow::Result<Option<Vec<u8>>> {
            self.frame_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_path.as_deref() == Some(path) {
                anyhow::bail!("decode failed");
            }
            Ok(Some(self.frame.clone()))
        }

        fn audio_pcm(&self, _path: &Path) -> anyhow::Result<Vec<i16>> {
            Ok(vec![0i16; 11025])
        }

        fn verify_decodes(&self, path: &Path) -> anyhow::Result<bool> {
            Ok(self.broken_path.as_deref() != Some(path))
        }
    }

    fn temp_cache() -> (tempfile::TempDir, Cache) {
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::open(&dir.path().join("cache.db")).unwrap();
        (dir, cache)
    }

    fn write_file(path: &Path, contents: &[u8]) {
        fs::write(path, contents).unwrap();
    }

    fn set_mtime(path: &Path, seconds: u64) {
        let file = fs::OpenOptions::new().write(true).open(path).unwrap();
        let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        file.set_times(fs::FileTimes::new().set_modified(time))
            .unwrap();
    }

    fn cached_file(path: &str) -> CachedFile {
        CachedFile {
            path: path.to_string(),
            size: 0,
            mtime: 0,
            content_hash: None,
            duration: 10.0,
            kind: EntryKind::Video,
            flags: 0,
            audio_fingerprint: None,
            fp_algorithm: crate::fingerprint::FINGERPRINT_ALGORITHM_GRAY_PHASH,
            fp_version: crate::fingerprint::FINGERPRINT_VERSION,
            thumbnail_count: 1,
            width: None,
            height: None,
            bitrate: None,
            codec: None,
            fps: None,
            captured_millis: None,
            identity: None,
            missing: false,
        }
    }

    #[test]
    fn classifies_video_and_image_extensions() {
        assert_eq!(file_kind(Path::new("a.MP4"), true), Some(EntryKind::Video));
        assert_eq!(file_kind(Path::new("a.png"), true), Some(EntryKind::Image));
        assert_eq!(file_kind(Path::new("a.png"), false), None);
        assert_eq!(file_kind(Path::new("a.txt"), true), None);
    }

    #[test]
    fn scans_and_caches_entries() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        write_file(&media.join("a.mp4"), b"video-a");
        write_file(&media.join("b.mp4"), b"video-b");
        write_file(&media.join("notes.txt"), b"ignored");

        let source = FakeSource::new(128);
        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();

        assert_eq!(outcome.entries.len(), 2);
        assert!(outcome.errors.is_empty());
        assert_eq!(source.probe_calls.load(Ordering::SeqCst), 2);
        assert_eq!(source.frame_calls.load(Ordering::SeqCst), 2);
        for entry in &outcome.entries {
            assert_eq!(entry.samples.len(), 1);
            assert_eq!(entry.samples[0].gray.len(), GRAY_LEN);
            assert_eq!(entry.samples[0].phash, phash(&entry.samples[0].gray));
            assert_eq!(entry.width, Some(320));
            assert_eq!(entry.height, Some(240));
            assert_eq!(entry.bitrate, Some(1_500_000));
            assert_eq!(entry.codec.as_deref(), Some("h264"));
            assert_eq!(entry.fps, Some(30.0));
        }
    }

    #[test]
    fn degenerate_sample_range_still_scans() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        write_file(&media.join("a.mp4"), b"video-a");

        // start == end collapses every sample position onto one value; the
        // scan must sample it once instead of colliding on the cache key.
        let config = Config {
            thumbnail_count: 2,
            sample_position_start: 0.6,
            sample_position_end: 0.6,
            ..Config::default()
        };
        let source = FakeSource::new(128);
        let outcome = scan(&media, &config, &mut cache, &source).unwrap();

        assert!(outcome.errors.is_empty(), "{:?}", outcome.errors);
        assert_eq!(outcome.entries.len(), 1);
        assert_eq!(outcome.entries[0].samples.len(), 1);
    }

    #[test]
    fn rescan_reuses_cache_without_calling_ffmpeg() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        write_file(&media.join("a.mp4"), b"video-a");

        let source = FakeSource::new(128);
        scan(&media, &Config::default(), &mut cache, &source).unwrap();
        let (probes, frames) = (source.probe_calls.load(Ordering::SeqCst), source.frame_calls.load(Ordering::SeqCst));

        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();
        assert_eq!(outcome.entries.len(), 1);
        assert_eq!(source.probe_calls.load(Ordering::SeqCst), probes, "probe must not rerun");
        assert_eq!(source.frame_calls.load(Ordering::SeqCst), frames, "sampling must not rerun");
        assert_eq!(outcome.entries[0].width, Some(320), "cached width");
        assert_eq!(outcome.entries[0].height, Some(240), "cached height");
        assert_eq!(outcome.entries[0].bitrate, Some(1_500_000), "cached bitrate");
        assert_eq!(outcome.entries[0].codec.as_deref(), Some("h264"), "cached codec");
        assert_eq!(outcome.entries[0].fps, Some(30.0), "cached fps");
    }

    #[test]
    fn creation_time_fills_captured_millis_and_is_cached() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        write_file(&media.join("a.mp4"), b"video-a");
        let path_key = media.join("a.mp4").to_string_lossy().to_string();

        let mut source = FakeSource::new(128);
        source.creation_time = Some("2020-05-06T07:08:09Z".to_string());
        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();
        assert_eq!(outcome.entries[0].captured_millis, Some(1_588_748_889_000));
        assert_eq!(
            cache.get_file(&path_key).unwrap().unwrap().captured_millis,
            Some(1_588_748_889_000)
        );

        // A second scan takes the capture time from the cache, without probing.
        source.probe_calls.store(0, Ordering::SeqCst);
        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();
        assert_eq!(outcome.entries[0].captured_millis, Some(1_588_748_889_000));
        assert_eq!(source.probe_calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn cache_hit_without_media_attributes_probes_once_and_stores_them() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        write_file(&media.join("a.mp4"), b"video-a");
        let path_key = media.join("a.mp4").to_string_lossy().to_string();

        let source = FakeSource::new(128);
        scan(&media, &Config::default(), &mut cache, &source).unwrap();

        // Simulate a row migrated from an older database: no media attributes.
        let mut migrated = cache.get_file(&path_key).unwrap().unwrap();
        migrated.width = None;
        migrated.height = None;
        migrated.bitrate = None;
        migrated.codec = None;
        migrated.fps = None;
        cache.upsert_file(&migrated).unwrap();
        source.probe_calls.store(0, Ordering::SeqCst);

        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();
        assert_eq!(
            source.probe_calls.load(Ordering::SeqCst),
            1,
            "a cache hit without attributes must probe once"
        );
        assert_eq!(outcome.entries[0].width, Some(320));
        let stored = cache.get_file(&path_key).unwrap().unwrap();
        assert_eq!(stored.width, Some(320));
        assert_eq!(stored.height, Some(240));
        assert_eq!(stored.bitrate, Some(1_500_000));
        assert_eq!(stored.codec.as_deref(), Some("h264"));
        assert_eq!(stored.fps, Some(30.0));

        // The attributes are stored now: the next scan reuses them.
        scan(&media, &Config::default(), &mut cache, &source).unwrap();
        assert_eq!(
            source.probe_calls.load(Ordering::SeqCst),
            1,
            "a filled cache row must not be probed again"
        );
    }

    #[test]
    fn changed_thumbnail_count_invalidates_cache() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        write_file(&media.join("a.mp4"), b"video-a");

        let source = FakeSource::new(128);
        scan(&media, &Config::default(), &mut cache, &source).unwrap();
        let frames = source.frame_calls.load(Ordering::SeqCst);

        let config = Config {
            thumbnail_count: 3,
            ..Config::default()
        };
        let outcome = scan(&media, &config, &mut cache, &source).unwrap();
        assert_eq!(outcome.entries[0].samples.len(), 3);
        assert!(
            source.frame_calls.load(Ordering::SeqCst) > frames,
            "changed thumbnail count must resample"
        );
    }

    #[test]
    fn mtime_change_with_same_content_keeps_analysis() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        let file = media.join("a.mp4");
        write_file(&file, b"video-a");

        let source = FakeSource::new(128);
        scan(&media, &Config::default(), &mut cache, &source).unwrap();
        let frames = source.frame_calls.load(Ordering::SeqCst);

        set_mtime(&file, 1_600_000_000);
        scan(&media, &Config::default(), &mut cache, &source).unwrap();
        assert_eq!(source.frame_calls.load(Ordering::SeqCst), frames, "same content must keep analysis");
    }

    #[test]
    fn changed_content_resamples() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        let file = media.join("a.mp4");
        write_file(&file, b"video-a");

        let source = FakeSource::new(128);
        scan(&media, &Config::default(), &mut cache, &source).unwrap();
        let frames = source.frame_calls.load(Ordering::SeqCst);

        write_file(&file, b"video-CHANGED");
        scan(&media, &Config::default(), &mut cache, &source).unwrap();
        assert!(source.frame_calls.load(Ordering::SeqCst) > frames, "changed content must resample");
    }

    #[test]
    fn content_hash_cached_matches_content_hash() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.mp4");
        write_file(&file, b"video-a");
        assert_eq!(
            content_hash_cached(&file).unwrap(),
            content_hash(&file).unwrap()
        );
    }

    #[cfg(unix)]
    #[test]
    fn checksum_xattr_short_circuits_content_hashing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.mp4");
        write_file(&file, b"video-a");
        let meta = fs::metadata(&file).unwrap();
        let hash = content_hash(&file).unwrap();
        crate::checksum::write_checksum(&file, meta.len(), mtime_millis(&meta), &hash);
        assert_eq!(content_hash_cached(&file).unwrap(), hash);
    }

    #[cfg(unix)]
    #[test]
    fn checksum_xattr_is_written_on_a_miss_and_trusted_on_a_hit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.mp4");
        write_file(&file, b"video-a");
        let meta = fs::metadata(&file).unwrap();
        let (size, mtime) = (meta.len(), mtime_millis(&meta));

        let hash = content_hash_cached(&file).unwrap();
        assert_eq!(hash, content_hash(&file).unwrap());
        assert_eq!(
            crate::checksum::read_checksum(&file),
            Some((size, mtime, hash))
        );

        // A stored value matching size and mtime is trusted without hashing.
        crate::checksum::write_checksum(&file, size, mtime, "deadbeef");
        assert_eq!(content_hash_cached(&file).unwrap(), "deadbeef");
    }

    #[test]
    fn moved_file_is_relinked() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        let file = media.join("a.mp4");
        write_file(&file, b"video-a");

        let source = FakeSource::new(128);
        scan(&media, &Config::default(), &mut cache, &source).unwrap();
        let frames = source.frame_calls.load(Ordering::SeqCst);

        let moved = media.join("moved.mp4");
        fs::rename(&file, &moved).unwrap();
        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();

        assert_eq!(outcome.entries.len(), 1);
        assert_eq!(outcome.entries[0].path, moved);
        assert_eq!(source.frame_calls.load(Ordering::SeqCst), frames, "relinked entry must keep analysis");
        assert!(cache.get_file(&moved.to_string_lossy()).unwrap().is_some());
        assert!(cache.get_file(&file.to_string_lossy()).unwrap().is_none());
    }

    #[test]
    fn renamed_file_reuses_its_cache_through_identity() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        let file = media.join("a.mp4");
        write_file(&file, b"video-a");

        let source = FakeSource::new(128);
        scan(&media, &Config::default(), &mut cache, &source).unwrap();
        let frames = source.frame_calls.load(Ordering::SeqCst);

        let moved = media.join("renamed.mp4");
        fs::rename(&file, &moved).unwrap();
        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();

        assert_eq!(outcome.entries.len(), 1);
        assert_eq!(outcome.entries[0].path, moved);
        assert_eq!(source.frame_calls.load(Ordering::SeqCst), frames, "identity must reuse the cached analysis");
    }

    #[test]
    fn file_identity_is_stable_for_one_file_and_differs_for_another() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mp4");
        let b = dir.path().join("b.mp4");
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        assert_eq!(file_identity(&a), file_identity(&a));
        assert_ne!(file_identity(&a), file_identity(&b));
    }

    #[test]
    fn image_entries_get_one_sample_at_zero_without_probing() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        write_file(&media.join("photo.png"), b"not really a png");

        let source = FakeSource::new(200);
        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();

        assert_eq!(outcome.entries.len(), 1);
        assert_eq!(outcome.entries[0].kind, EntryKind::Image);
        assert_eq!(outcome.entries[0].samples[0].position, 0.0);
        assert_eq!(source.probe_calls.load(Ordering::SeqCst), 0);
        assert_eq!(source.frame_calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn hidden_dot_directories_are_not_scanned() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir_all(media.join(".duplicates")).unwrap();
        write_file(&media.join("a.mp4"), b"video-a");
        write_file(&media.join(".duplicates/moved.mp4"), b"moved");

        let outcome = scan(
            &media,
            &Config::default(),
            &mut cache,
            &FakeSource::new(128),
        )
        .unwrap();

        assert_eq!(outcome.entries.len(), 1);
        assert!(outcome.entries[0].path.ends_with("a.mp4"));
    }

    #[test]
    fn file_errors_are_recorded_not_fatal() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        let bad = media.join("bad.mp4");
        write_file(&bad, b"bad");
        write_file(&media.join("good.mp4"), b"good");

        let mut source = FakeSource::new(128);
        source.fail_path = Some(bad.clone());
        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();

        assert_eq!(outcome.entries.len(), 1);
        assert_eq!(outcome.errors.len(), 1);
        assert_eq!(outcome.errors[0].0, bad);
    }

    #[test]
    fn undecodable_files_are_reported_as_broken() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        write_file(&media.join("bad.mp4"), b"bad");
        write_file(&media.join("good.mp4"), b"good");
        let mut source = FakeSource::new(128);
        source.broken_path = Some(media.join("bad.mp4"));

        let config = Config { verify_media_decode: true, ..Config::default() };
        let outcome = scan(&media, &config, &mut cache, &source).unwrap();
        assert_eq!(outcome.broken.len(), 1);
        assert_eq!(outcome.broken[0].path, media.join("bad.mp4"));
    }

    fn entry(path: &str, duration: f64, frame_value: u8) -> ScannedEntry {
        let gray = vec![frame_value; GRAY_LEN];
        ScannedEntry {
            path: PathBuf::from(path),
            kind: EntryKind::Video,
            duration,
            samples: vec![CachedSample {
                position: 0.5,
                phash: phash(&gray),
                gray,
            }],
            too_dark: false,
            audio_fingerprint: None,
            size: 0,
            mtime: 0,
            width: None,
            height: None,
            bitrate: None,
            codec: None,
            fps: None,
            captured_millis: None,
        }
    }

    #[test]
    fn media_facts_carry_entry_attributes() {
        let mut video = entry("a.mp4", 10.0, 128);
        video.width = Some(1920);
        video.height = Some(1080);
        video.bitrate = Some(4_000_000);
        video.codec = Some("h264".to_string());
        video.fps = Some(29.97);
        video.mtime = 42;
        video.captured_millis = Some(7);

        let facts = media_facts(&video);
        assert_eq!(facts.width, Some(1920));
        assert_eq!(facts.height, Some(1080));
        assert_eq!(facts.bitrate, Some(4_000_000));
        assert_eq!(facts.codec.as_deref(), Some("h264"));
        assert_eq!(facts.fps, Some(29.97));
        assert_eq!(facts.duration, 10.0);
        assert_eq!(facts.modified_millis, Some(42));
        assert_eq!(facts.captured_millis, Some(7));
    }

    #[test]
    fn compare_groups_identical_entries() {
        let entries = vec![
            entry("a.mp4", 10.0, 128),
            entry("b.mp4", 10.0, 128),
            entry("c.mp4", 10.0, 0),
        ];
        let groups = compare_entries(&entries, &Config::default());
        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0].paths,
            vec![PathBuf::from("a.mp4"), PathBuf::from("b.mp4")]
        );
    }

    #[test]
    fn compare_duration_gate_excludes_far_durations() {
        let entries = vec![entry("a.mp4", 10.0, 128), entry("b.mp4", 100.0, 128)];
        assert!(compare_entries(&entries, &Config::default()).is_empty());
    }

    #[test]
    fn compare_skips_too_dark_entries() {
        let mut dark = entry("dark.mp4", 10.0, 128);
        dark.too_dark = true;
        let entries = vec![entry("a.mp4", 10.0, 128), dark];
        assert!(compare_entries(&entries, &Config::default()).is_empty());
    }

    #[test]
    fn bk_candidates_are_a_superset_of_quorum_pairs() {
        use crate::compare::compare_phash;

        let mut state = 42u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        // A base entry plus 6 near copies (small bit flips) and 6 random ones.
        let base: Vec<u64> = (0..3).map(|_| next()).collect();
        let mut phashes: Vec<Vec<u64>> = vec![base.clone()];
        for flip in 0..6u32 {
            let mut variant = base.clone();
            for (k, word) in variant.iter_mut().enumerate() {
                *word ^= 1 << (flip + k as u32);
            }
            phashes.push(variant);
        }
        for _ in 0..6 {
            phashes.push((0..3).map(|_| next()).collect());
        }

        let max_bits = 2u32;
        let candidates = phash_candidate_pairs(&phashes, max_bits);
        let config = Config {
            use_phashing: true,
            ..Config::default()
        };
        let mut quorum_pairs = 0;
        for i in 0..phashes.len() {
            for j in i + 1..phashes.len() {
                if compare_phash(&phashes[i], &phashes[j], &config).is_some() {
                    quorum_pairs += 1;
                    assert!(
                        candidates.contains(&(i, j)),
                        "pair ({i},{j}) passes the quorum but was pruned"
                    );
                }
            }
        }
        assert!(quorum_pairs > 0, "test data must contain quorum matches");
    }

    #[test]
    fn bk_candidate_reduction_follows_the_active_fingerprint() {
        // Identical gray frames but opposite pHashes: in AHash mode the pair
        // must survive the candidate reduction, whose tree is built from the
        // active fingerprint's hashes, not from the stored pHashes.
        let mut a = entry("a.mp4", 10.0, 128);
        let mut b = entry("b.mp4", 10.0, 128);
        a.samples[0].phash = 0;
        b.samples[0].phash = u64::MAX;
        let config = Config {
            fingerprint: crate::config::FingerprintKind::AHash,
            ..Config::default()
        };
        assert_eq!(compare_entries(&[a, b], &config).len(), 1);
    }

    #[test]
    fn ssim_confirmation_keeps_identical_entries() {
        let entries = vec![entry("a.mp4", 10.0, 128), entry("b.mp4", 10.0, 128)];
        let config = Config {
            use_ssim_confirmation: true,
            ..Config::default()
        };
        assert_eq!(compare_entries(&entries, &config).len(), 1);
    }

    #[test]
    fn compare_pair_filter_can_exclude_pairs() {
        let entries = vec![entry("a.mp4", 10.0, 128), entry("b.mp4", 10.0, 128)];
        assert_eq!(
            compare_entries_with(&entries, &Config::default(), |_, _| false).len(),
            0
        );
        assert_eq!(
            compare_entries_with(&entries, &Config::default(), |_, _| true).len(),
            1
        );
    }

    #[test]
    fn compare_dimension_constraint_excludes_pairs() {
        let hd = ScannedEntry { width: Some(1920), height: Some(1080), ..entry("a.mp4", 10.0, 128) };
        let sd = ScannedEntry { width: Some(1280), height: Some(720), ..entry("b.mp4", 10.0, 128) };
        let config = Config { pair_same_dimensions: true, ..Config::default() };
        assert!(compare_entries(&[hd.clone(), sd.clone()], &config).is_empty());
        assert_eq!(compare_entries(&[hd, sd], &Config::default()).len(), 1);
    }

    #[test]
    fn against_db_groups_a_new_file_with_a_cached_twin() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        let old = media.join("old.mp4");
        write_file(&old, b"video-a");

        // Seed the cache as a previous scan of `old` would.
        let source = FakeSource::new(128);
        scan(&media, &Config::default(), &mut cache, &source).unwrap();

        // Same content at a new path, scanned into a fresh in-memory entry set.
        let new_dir = dir.path().join("incoming");
        fs::create_dir(&new_dir).unwrap();
        let new_file = new_dir.join("new.mp4");
        write_file(&new_file, b"video-a");
        let incoming = scan(&new_dir, &Config::default(), &mut cache, &source).unwrap();

        let groups = against_db_groups(&incoming.entries, &Config::default(), &cache, |_, _| true).unwrap();
        let members: Vec<PathBuf> = groups.iter().flat_map(|g| g.paths.clone()).collect();
        assert!(members.contains(&old));
        assert!(members.contains(&new_file));
    }

    #[test]
    fn against_db_skips_incompatible_cached_rows() {
        let (_dir, cache) = temp_cache();
        cache.upsert_file(&CachedFile { fp_algorithm: 99, fp_version: 99, ..cached_file("a.mp4") }).unwrap();
        let db = entries_from_cache(&cache, &Config::default()).unwrap();
        assert!(db.entries.is_empty());
        assert_eq!(db.skipped_incompatible, 1);
    }

    #[test]
    fn against_db_never_groups_a_scanned_file_with_itself() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        write_file(&media.join("a.mp4"), b"video-a");

        let source = FakeSource::new(128);
        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();
        let groups = against_db_groups(&outcome.entries, &Config::default(), &cache, |_, _| true).unwrap();
        assert!(groups.is_empty(), "a scanned file must not match itself: {groups:?}");
    }

    #[test]
    fn entries_from_cache_skips_tombstoned_rows() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        write_file(&media.join("a.mp4"), b"video-a");
        scan(&media, &Config::default(), &mut cache, &FakeSource::new(128)).unwrap();

        let gone = dir.path().join("gone.mp4");
        cache
            .upsert_file(&CachedFile {
                path: gone.to_string_lossy().to_string(),
                ..cached_file("gone.mp4")
            })
            .unwrap();
        cache.mark_missing().unwrap();

        let db = entries_from_cache(&cache, &Config::default()).unwrap();
        assert_eq!(db.entries.len(), 1);
        assert_eq!(db.entries[0].path, media.join("a.mp4"));
        assert_eq!(db.skipped_incompatible, 0);
    }

    #[test]
    fn rescan_clears_the_tombstone_of_a_reappeared_file() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        let path = media.join("a.mp4");
        write_file(&path, b"video-a");
        set_mtime(&path, 1_000);
        let key = path.to_string_lossy().to_string();

        let source = FakeSource::new(128);
        scan(&media, &Config::default(), &mut cache, &source).unwrap();

        // The file disappears, is tombstoned, then reappears unchanged.
        fs::remove_file(&path).unwrap();
        cache.mark_missing().unwrap();
        assert!(cache.get_file(&key).unwrap().unwrap().missing);
        write_file(&path, b"video-a");
        set_mtime(&path, 1_000);
        let probes = source.probe_calls.load(Ordering::SeqCst);

        let outcome = scan(&media, &Config::default(), &mut cache, &source).unwrap();
        assert_eq!(outcome.entries.len(), 1);
        assert_eq!(
            source.probe_calls.load(Ordering::SeqCst),
            probes,
            "the cached row must be reused, not resampled"
        );
        assert!(!cache.get_file(&key).unwrap().unwrap().missing);
    }

    #[test]
    fn against_db_groups_with_stats_reports_incompatible_rows() {
        let (_dir, cache) = temp_cache();
        cache
            .upsert_file(&CachedFile {
                fp_algorithm: 99,
                fp_version: 99,
                ..cached_file("a.mp4")
            })
            .unwrap();

        let (groups, skipped) = against_db_groups_with_stats(
            &[entry("new.mp4", 10.0, 128)],
            &Config::default(),
            &cache,
            |_, _| true,
        )
        .unwrap();
        assert!(groups.is_empty());
        assert_eq!(skipped, 1);
    }

    #[test]
    fn ai_pairs_extend_the_visual_groups() {
        let mut a = entry("a.mp4", 10.0, 0);
        let mut b = entry("b.mp4", 10.0, 255); // visually different
        let config = Config { enable_ai_similarity: true, ..Config::default() };
        assert!(compare_entries_with_ai(&[a.clone(), b.clone()], &config, |_, _| true, None).is_empty());

        let mut ai = AiEmbeddings::new();
        ai.insert(a.path.clone(), vec![Some(vec![127, 0])]);
        ai.insert(b.path.clone(), vec![Some(vec![127, 0])]);
        let groups = compare_entries_with_ai(&[a, b], &config, |_, _| true, Some(&ai));
        assert_eq!(groups.len(), 1);
    }

    #[test]
    fn images_only_compare_against_images() {
        let mut video = entry("a.mp4", 0.0, 128);
        video.kind = EntryKind::Video;
        let mut image = entry("b.png", 0.0, 128);
        image.kind = EntryKind::Image;
        image.samples[0].position = 0.0;
        assert!(compare_entries(&[video, image], &Config::default()).is_empty());
    }

    #[test]
    fn finds_partial_clips_from_audio_fingerprints() {
        let mut source_entry = entry("source.mp4", 10.0, 128);
        source_entry.audio_fingerprint = Some(vec![1, 2, 3, 4, 5]);
        let mut clip_entry = entry("clip.mp4", 4.0, 128);
        clip_entry.audio_fingerprint = Some(vec![3, 4, 5]);

        let config = Config {
            enable_partial_clip_detection: true,
            partial_clip_require_visual_match: false,
            ..Config::default()
        };
        let groups = find_partial_clips(
            &[source_entry, clip_entry],
            &config,
            &FakeSource::new(128),
        );

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].source, PathBuf::from("source.mp4"));
        assert_eq!(groups[0].clips.len(), 1);
        assert_eq!(groups[0].clips[0].path, PathBuf::from("clip.mp4"));
        assert_eq!(groups[0].clips[0].offset_seconds, 2.0);
        assert_eq!(groups[0].clips[0].similarity, 1.0);
    }

    #[test]
    fn partial_clip_respects_min_ratio() {
        let mut source_entry = entry("source.mp4", 10.0, 128);
        source_entry.audio_fingerprint = Some(vec![1, 2, 3, 4, 5]);
        let mut clip_entry = entry("clip.mp4", 0.5, 128); // 5% < 10%
        clip_entry.audio_fingerprint = Some(vec![3, 4, 5]);

        let config = Config {
            enable_partial_clip_detection: true,
            partial_clip_require_visual_match: false,
            ..Config::default()
        };
        assert!(
            find_partial_clips(&[source_entry, clip_entry], &config, &FakeSource::new(128))
                .is_empty()
        );
    }

    #[test]
    fn silent_audio_fingerprint_is_not_a_candidate() {
        let mut source_entry = entry("source.mp4", 10.0, 128);
        source_entry.audio_fingerprint = Some(vec![1, 2, 3, 4, 5]);
        let mut clip_entry = entry("clip.mp4", 4.0, 128);
        clip_entry.audio_fingerprint = Some(vec![0, 0, 0]);

        let config = Config {
            enable_partial_clip_detection: true,
            partial_clip_require_visual_match: false,
            ..Config::default()
        };
        assert!(
            find_partial_clips(&[source_entry, clip_entry], &config, &FakeSource::new(128))
                .is_empty()
        );
    }

    #[test]
    fn walk_applies_size_depth_hidden_and_exclude_filters() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        std::fs::create_dir_all(root.join("sub/deep")).unwrap();
        std::fs::create_dir_all(root.join(".cache")).unwrap();
        std::fs::create_dir_all(root.join("exports")).unwrap();
        std::fs::create_dir_all(root.join(".duplicates")).unwrap();
        std::fs::write(root.join("small.mp4"), b"x").unwrap();
        std::fs::write(root.join("big.mp4"), vec![0u8; 2048]).unwrap();
        std::fs::write(root.join("sub/mid.mp4"), vec![0u8; 1024]).unwrap();
        std::fs::write(root.join("sub/deep/deep.mp4"), vec![0u8; 1024]).unwrap();
        std::fs::write(root.join(".cache/hidden.mp4"), vec![0u8; 1024]).unwrap();
        std::fs::write(root.join("exports/exported.mp4"), vec![0u8; 1024]).unwrap();
        std::fs::write(root.join(".duplicates/moved.mp4"), vec![0u8; 1024]).unwrap();

        let config = Config {
            min_file_size: Some(512),
            max_file_size: Some(4096),
            excluded_dirs: vec!["exports".into()],
            max_depth: Some(2),
            ..Config::default()
        };
        let found = walk_files(&root, &config);
        let sep = std::path::MAIN_SEPARATOR;
        let expected: Vec<PathBuf> =
            vec![root.join("big.mp4"), root.join(format!("sub{sep}mid.mp4"))];
        assert_eq!(found, expected);
    }

    #[test]
    fn quarantine_dir_stays_excluded_even_when_hidden_dirs_are_included() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        std::fs::create_dir_all(root.join(".duplicates")).unwrap();
        std::fs::create_dir_all(root.join(".cache")).unwrap();
        std::fs::write(root.join(".duplicates/a.mp4"), b"a").unwrap();
        std::fs::write(root.join(".cache/b.mp4"), b"b").unwrap();

        let config = Config { include_hidden_dirs: true, ..Config::default() };
        let found = walk_files(&root, &config);
        assert_eq!(found, vec![root.join(".cache/b.mp4")]);
    }

    #[test]
    fn hidden_files_are_dropped_only_when_asked() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".hidden.mp4"), b"x").unwrap();
        std::fs::write(dir.path().join("shown.mp4"), b"x").unwrap();
        let kept = walk_files(dir.path(), &Config::default());
        assert!(kept.iter().any(|path| path.ends_with(".hidden.mp4")));
        let config = Config { exclude_hidden_files: true, ..Config::default() };
        let dropped = walk_files(dir.path(), &config);
        assert!(!dropped.iter().any(|path| path.ends_with(".hidden.mp4")));
        assert!(dropped.iter().any(|path| path.ends_with("shown.mp4")));
    }

    #[test]
    fn path_lists_read_newlines_and_nul() {
        let lines = b"C:/a.mp4\nC:/b.mp4\n";
        assert_eq!(read_path_list(&lines[..]), vec![PathBuf::from("C:/a.mp4"), PathBuf::from("C:/b.mp4")]);
        let nul = b"C:/a.mp4\0C:/b.mp4\0";
        assert_eq!(read_path_list(&nul[..]), vec![PathBuf::from("C:/a.mp4"), PathBuf::from("C:/b.mp4")]);
    }

    #[test]
    fn explicit_file_roots_bypass_walk_filters_but_not_excludes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        fs::create_dir_all(&root).unwrap();
        let clip = root.join("clip.mp4");
        write_file(&clip, b"x");
        set_mtime(&clip, 1_600_000_000);
        let note = root.join("notes.txt");
        write_file(&note, b"y");

        // A named file skips the extension, size and date filters.
        let config = Config {
            include_extensions: vec!["mkv".into()],
            min_file_size: Some(1024),
            modified_after_millis: Some(1_700_000_000_000),
            ..Config::default()
        };
        assert_eq!(
            walk_roots(&[clip.clone(), note.clone()], &config).files,
            vec![clip.clone(), note.clone()]
        );

        // An explicit exclude still drops it.
        let config = Config {
            excluded_patterns: vec!["clip.mp4".into()],
            ..Config::default()
        };
        assert_eq!(walk_roots(&[clip], &config).files, Vec::<PathBuf>::new());
    }

    #[test]
    fn walk_roots_collects_multiple_roots_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::create_dir_all(&a).unwrap();
        fs::create_dir_all(&b).unwrap();
        write_file(&a.join("one.mp4"), b"1");
        write_file(&b.join("two.mp4"), b"2");

        let files = walk_roots(&[a.clone(), b.clone()], &Config::default()).files;
        assert_eq!(files, vec![a.join("one.mp4"), b.join("two.mp4")]);
    }

    #[test]
    fn walk_applies_date_extension_and_unreadable_filters() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        fs::create_dir_all(&root).unwrap();
        write_file(&root.join("old.mp4"), b"x");
        write_file(&root.join("new.mp4"), b"y");
        write_file(&root.join("note.txt"), b"z");
        set_mtime(&root.join("old.mp4"), 1_600_000_000);
        set_mtime(&root.join("new.mp4"), 1_700_000_000);

        let config = Config {
            include_extensions: vec!["mp4".into()],
            modified_after_millis: Some(1_650_000_000_000),
            ..Config::default()
        };
        let files = walk_files(&root, &config);
        assert_eq!(files, vec![root.join("new.mp4")]);
    }

    #[test]
    fn readonly_files_are_skipped_when_configured() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        let writable = media.join("w.mp4");
        let readonly = media.join("r.mp4");
        write_file(&writable, b"w");
        write_file(&readonly, b"r");
        let mut permissions = fs::metadata(&readonly).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&readonly, permissions.clone()).unwrap();

        let files = walk_files(&media, &Config { skip_readonly: true, ..Config::default() });
        let _ = fs::set_permissions(&readonly, permissions);
        assert_eq!(files, vec![writable]);
    }

    #[cfg(unix)]
    #[test]
    fn uid_filter_keeps_only_allowed_owners() {
        // The current user's uid passes; an impossible one does not.
        let uid = std::os::unix::fs::MetadataExt::uid(&std::fs::metadata(".").unwrap());
        let config = Config { allowed_uids: vec![uid], ..Config::default() };
        assert!(walk_files(Path::new("."), &config).len() > 0);
        let config = Config { allowed_uids: vec![u32::MAX - 1], ..Config::default() };
        assert!(walk_files(Path::new("."), &config).is_empty());
    }

    #[test]
    fn walk_reports_directories_with_depth() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        fs::create_dir_all(root.join("sub")).unwrap();
        write_file(&root.join("sub/a.mp4"), b"a");

        let outcome = walk_roots(&[root.clone()], &Config::default());
        assert!(outcome.dirs.contains(&(root.join("sub"), 1)));
        assert!(outcome.files.contains(&root.join("sub/a.mp4")));
    }

    #[test]
    fn included_patterns_keep_only_matching_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        fs::create_dir_all(root.join("keep")).unwrap();
        fs::create_dir_all(root.join("drop")).unwrap();
        write_file(&root.join("keep/a.mp4"), b"a");
        write_file(&root.join("keep/b.txt"), b"b");
        write_file(&root.join("drop/c.mp4"), b"c");

        let config = Config {
            included_patterns: vec!["*.mp4".into()],
            ..Config::default()
        };
        let files = walk_files(&root, &config);
        assert_eq!(files, vec![root.join("drop/c.mp4"), root.join("keep/a.mp4")]);

        // An explicitly named file root bypasses the selection filters.
        let note = root.join("keep/b.txt");
        assert_eq!(walk_roots(&[note.clone()], &config).files, vec![note]);
    }

    #[test]
    fn excluded_patterns_prune_directories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        fs::create_dir_all(root.join("cache")).unwrap();
        write_file(&root.join("cache/a.mp4"), b"a");
        write_file(&root.join("b.mp4"), b"b");

        let config = Config { excluded_patterns: vec!["cache".into()], ..Config::default() };
        assert_eq!(walk_files(&root, &config), vec![root.join("b.mp4")]);
    }

    #[test]
    fn excluded_folder_states_prune_the_walk() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("media");
        fs::create_dir_all(root.join("private")).unwrap();
        write_file(&root.join("private/a.mp4"), b"a");
        write_file(&root.join("b.mp4"), b"b");
        let config = Config {
            folder_states: vec![FolderStateEntry { path: root.join("private"), state: FolderState::Excluded }],
            ..Config::default()
        };
        assert_eq!(walk_files(&root, &config), vec![root.join("b.mp4")]);
    }

    #[test]
    fn walk_collects_errors_instead_of_aborting() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing");
        let root = dir.path().join("media");
        fs::create_dir_all(&root).unwrap();
        write_file(&root.join("a.mp4"), b"a");

        let outcome = walk_roots(&[missing.clone(), root.clone()], &Config::default());
        assert_eq!(outcome.files, vec![root.join("a.mp4")]);
        assert_eq!(outcome.skipped.len(), 1);
        assert_eq!(outcome.skipped[0].0, missing);
    }

    #[test]
    fn symlinked_files_are_included_only_when_enabled() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        let target = media.join("target.mp4");
        write_file(&target, b"data");
        let link = media.join("link.mp4");
        #[cfg(unix)]
        let created = std::os::unix::fs::symlink(&target, &link).is_ok();
        #[cfg(windows)]
        let created = std::os::windows::fs::symlink_file(&target, &link).is_ok();
        if !created {
            eprintln!("cannot create symlinks here - skipping");
            return;
        }

        let default_files = walk_files(&media, &Config::default());
        assert_eq!(default_files, vec![target.clone()]);

        let config = Config { include_symlinks: true, ..Config::default() };
        let with_links = walk_files(&media, &config);
        assert!(with_links.contains(&link));
    }

    #[test]
    fn isolate_roots_keeps_pairs_within_one_root() {
        let roots = vec![PathBuf::from("C:/a"), PathBuf::from("C:/b")];
        assert!(!pair_allowed_by_root(Path::new("C:/a/x.mp4"), Path::new("C:/b/y.mp4"), &roots));
        assert!(pair_allowed_by_root(Path::new("C:/a/x.mp4"), Path::new("C:/a/y.mp4"), &roots));
        assert_eq!(path_root_index(Path::new("C:/a/sub/x.mp4"), &roots), Some(0));
        assert_eq!(path_root_index(Path::new("C:/c/x.mp4"), &roots), None);
    }

    #[test]
    fn root_index_uses_the_longest_root_and_unknown_paths_do_not_isolate() {
        let roots = vec![PathBuf::from("C:/a"), PathBuf::from("C:/a/sub")];
        assert_eq!(path_root_index(Path::new("C:/a/sub/x.mp4"), &roots), Some(1));
        assert!(pair_allowed_by_root(Path::new("C:/a/x.mp4"), Path::new("C:/c/y.mp4"), &roots));
    }

    #[test]
    fn root_indexer_memoizes_and_matches_the_uncached_semantics() {
        let roots = vec![
            PathBuf::from("C:/a"),
            PathBuf::from("C:/a/sub"),
            PathBuf::from("C:/b"),
        ];
        let indexer = RootIndexer::new(&roots);
        let paths = [
            PathBuf::from("C:/a/x.mp4"),
            PathBuf::from("C:/a/sub/deep/y.mp4"),
            PathBuf::from("C:/b/z.mp4"),
            PathBuf::from("C:/c/outside.mp4"),
        ];
        for path in &paths {
            let index = indexer.index_of(path);
            assert_eq!(index, path_root_index(path, &roots));
            // Repeated lookups return the same answer from the cache.
            assert_eq!(indexer.index_of(path), index);
            assert_eq!(indexer.index_of(path), index);
        }
        // One cache entry per distinct path: the nested root was not re-walked.
        assert_eq!(indexer.cache.borrow().len(), paths.len());
        assert_eq!(indexer.index_of(Path::new("C:/a/sub/deep/y.mp4")), Some(1));
        assert_eq!(indexer.index_of(Path::new("C:/c/outside.mp4")), None);
        for a in &paths {
            for b in &paths {
                assert_eq!(
                    indexer.pair_allowed(a, b),
                    pair_allowed_by_root(a, b, &roots),
                    "pair {a:?} / {b:?}"
                );
            }
        }
    }

    #[test]
    fn pair_constraints_check_names_folders_and_mtime() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("x/clip.mp4");
        let b = dir.path().join("y/clip.mp4");
        let c = dir.path().join("x/other.mp4");
        for path in [&a, &b, &c] { std::fs::create_dir_all(path.parent().unwrap()).unwrap(); std::fs::write(path, b"x").unwrap(); }
        assert!(pair_matches_constraints(&a, &b, &Config { pair_same_name: true, ..Config::default() }));
        assert!(!pair_matches_constraints(&a, &c, &Config { pair_same_name: true, ..Config::default() }));
        assert!(pair_matches_constraints(&a, &c, &Config { pair_different_name: true, ..Config::default() }));
        assert!(pair_matches_constraints(&a, &b, &Config { pair_same_dirname: true, ..Config::default() }) == false);
        assert!(pair_matches_constraints(&a, &c, &Config { pair_same_dirname: true, ..Config::default() }));
        assert!(pair_matches_constraints(&a, &b, &Config { pair_mtime_window_millis: Some(60_000), ..Config::default() }));
        // The window rejects files modified too far apart...
        set_mtime(&a, 1_600_000_000);
        set_mtime(&b, 1_600_000_120);
        assert!(!pair_matches_constraints(&a, &b, &Config { pair_mtime_window_millis: Some(60_000), ..Config::default() }));
        // ...and unreadable files impose no mtime constraint.
        assert!(pair_matches_constraints(&a, &dir.path().join("missing.mp4"), &Config { pair_mtime_window_millis: Some(0), ..Config::default() }));
    }

    #[test]
    fn entry_pair_constraints_skip_known_mismatches_only() {
        let base = entry("a.mp4", 10.0, 0);
        let hd = ScannedEntry { width: Some(1920), height: Some(1080), ..base.clone() };
        let sd = ScannedEntry { width: Some(1280), height: Some(720), ..base.clone() };
        let unknown = ScannedEntry { width: None, height: None, ..base.clone() };
        let config = Config { pair_same_dimensions: true, ..Config::default() };
        assert!(entry_pair_matches(&hd, &hd, &config));
        assert!(!entry_pair_matches(&hd, &sd, &config));
        assert!(entry_pair_matches(&hd, &unknown, &config), "unknown dimensions impose no constraint");
        assert!(entry_pair_matches(&hd, &sd, &Config::default()), "off by default");

        let day = 86_400_000i64;
        let monday = ScannedEntry { captured_millis: Some(2 * day + 1000), ..base.clone() };
        let monday_later = ScannedEntry { captured_millis: Some(2 * day + 5000), ..base.clone() };
        let tuesday = ScannedEntry { captured_millis: Some(3 * day + 1000), ..base.clone() };
        let dated = Config { pair_same_capture_date: true, ..Config::default() };
        assert!(entry_pair_matches(&monday, &monday_later, &dated));
        assert!(!entry_pair_matches(&monday, &tuesday, &dated));
        assert!(entry_pair_matches(&monday, &unknown, &dated));
    }

    #[test]
    #[cfg(windows)]
    fn wildcard_patterns_match_full_paths_case_insensitively() {
        assert!(dir_matches_pattern("C:/media/Exports/clip", "exports*"));
        assert!(dir_matches_pattern("C:/media/sub/temp_x", "*temp*"));
        assert!(!dir_matches_pattern("C:/media/sub/clip", "exports"));
    }

    #[test]
    fn parallel_scan_matches_the_sequential_result() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        for i in 0..6 {
            write_file(&media.join(format!("v{i}.mp4")), format!("video-{i}").as_bytes());
        }

        let source = FakeSource::new(128);
        let sequential = scan(&media, &Config { scan_threads: 1, ..Config::default() }, &mut cache, &source).unwrap();
        let parallel = scan(&media, &Config { scan_threads: 4, ..Config::default() }, &mut cache, &source).unwrap();

        let paths = |o: &ScanOutcome| o.entries.iter().map(|e| e.path.clone()).collect::<Vec<_>>();
        assert_eq!(paths(&sequential), paths(&parallel));
        assert_eq!(parallel.entries.len(), 6);
    }

    #[test]
    fn progress_reports_every_file_once() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        for i in 0..5 {
            write_file(&media.join(format!("v{i}.mp4")), b"x");
        }
        let seen = std::sync::Mutex::new(Vec::new());
        let on_progress = |progress| seen.lock().unwrap().push(progress);
        let control = ScanControl { cancel: None, pause: None, on_progress: Some(&on_progress) };

        let outcome = scan_with_control(&media, &Config::default(), &mut cache, &FakeSource::new(128), &control).unwrap();

        assert!(!outcome.cancelled);
        let seen = seen.into_inner().unwrap();
        assert_eq!(seen.len(), 5);
        assert!(seen.windows(2).all(|w| w[0].done < w[1].done), "done must increase");
        assert_eq!(seen.last().unwrap().done, 5);
        assert!(seen.iter().all(|p| p.total == 5 && p.stage == ScanStage::Sampling));
    }

    #[test]
    fn progress_line_shows_counts_stage_and_eta() {
        let line = progress_line(
            ScanProgress { done: 50, total: 100, stage: ScanStage::Sampling, root: None },
            std::time::Duration::from_secs(10),
        );
        assert!(line.contains("50/100"));
        assert!(line.contains("Scanning"));
        assert!(line.contains("eta 10s"), "{line}");
        let empty = progress_line(ScanProgress { done: 0, total: 0, stage: ScanStage::Pdq, root: None }, std::time::Duration::ZERO);
        assert!(empty.contains("0/0"));
    }

    #[test]
    fn root_progress_counts_each_root_separately() {
        let (dir, mut cache) = temp_cache();
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        write_file(&first.join("a.mp4"), b"a");
        write_file(&first.join("b.mp4"), b"b");
        write_file(&second.join("c.mp4"), b"c");

        let seen = std::sync::Mutex::new(Vec::new());
        let on_progress = |progress| seen.lock().unwrap().push(progress);
        let control = ScanControl { cancel: None, pause: None, on_progress: Some(&on_progress) };

        scan_roots_with_control(
            &[first, second],
            &Config::default(),
            &mut cache,
            &FakeSource::new(128),
            &control,
        )
        .unwrap();

        let seen: Vec<ScanProgress> = seen.into_inner().unwrap();
        let final_root = |index: usize| {
            seen.iter()
                .filter_map(|progress| progress.root)
                .filter(|root| root.index == index)
                .last()
        };
        let first = final_root(0).expect("first root reported");
        assert_eq!((first.done, first.total), (2, 2));
        let second = final_root(1).expect("second root reported");
        assert_eq!((second.done, second.total), (1, 1));
    }

    #[test]
    fn cancel_stops_the_scan_and_marks_it() {
        let (dir, mut cache) = temp_cache();
        let media = dir.path().join("media");
        fs::create_dir(&media).unwrap();
        for i in 0..5 {
            write_file(&media.join(format!("v{i}.mp4")), b"x");
        }
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let on_progress = |_| cancel.store(true, std::sync::atomic::Ordering::SeqCst);
        let control = ScanControl { cancel: Some(&cancel), pause: None, on_progress: Some(&on_progress) };
        let config = Config { scan_threads: 1, ..Config::default() };

        let outcome = scan_with_control(&media, &config, &mut cache, &FakeSource::new(128), &control).unwrap();

        assert!(outcome.cancelled);
        assert!(outcome.entries.len() < 5, "cancel must stop before everything is done");
    }

    #[test]
    fn wait_while_paused_blocks_until_resumed() {
        let pause = AtomicBool::new(true);
        let cancel = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(std::time::Duration::from_millis(80));
                pause.store(false, Ordering::SeqCst);
            });
            let start = std::time::Instant::now();
            assert!(wait_while_paused(Some(&cancel), Some(&pause)));
            assert!(start.elapsed() >= std::time::Duration::from_millis(50));
        });
    }

    #[test]
    fn wait_while_paused_returns_false_when_cancelled() {
        let pause = AtomicBool::new(true);
        let cancel = AtomicBool::new(true);
        assert!(!wait_while_paused(Some(&cancel), Some(&pause)));
    }

    #[test]
    fn hardlinks_fold_to_one_representative_with_aliases() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("a.mp4");
        let link = dir.path().join("b.mp4");
        std::fs::write(&original, b"same").unwrap();
        std::fs::hard_link(&original, &link).unwrap();

        let (representatives, aliases) = fold_hardlinks(vec![link.clone(), original.clone()]);
        assert_eq!(representatives, vec![original.clone()]);
        assert_eq!(aliases.get(&original).unwrap(), &vec![link]);
    }
}
