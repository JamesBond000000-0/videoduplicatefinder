//! The eframe application: state, scan pipeline and the whole UI.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use eframe::egui;

use crate::compare_view::{ThumbFrame, ThumbMessage, ThumbRequest};
use crate::results_view::{next_group_index, SortColumn};
use crate::state::SelectionUndoStack;
use videoduplicate::cache::Cache;
use videoduplicate::config::Config;
use videoduplicate::quality::{MediaFacts, QualityCriteria};
use videoduplicate::quarantine::{
    append_move_log, move_to_quarantine_if_unchanged, replace_with_hardlink, undo_move, MoveRecord,
};
use videoduplicate::sample::CliFfmpeg;
use videoduplicate::scan::{
    compare_entries_with, find_partial_clips, media_facts, scan, NearDuplicateGroup,
    PartialClipGroup, ScannedEntry,
};
use videoduplicate::selection::{
    effective_keeper, movable_paths_for, pair_allowed_by_reference, select_all_but,
};
use videoduplicate::session::SessionData;
use videoduplicate::settings::{GuiSettings, LoadedSettings, SETTINGS_FILE_NAME};
use videoduplicate::text::{count_noun, files};
use videoduplicate::thumbnail::{thumbnail_time, ThumbKey};

type ScanPayload = (Vec<ScannedEntry>, Vec<NearDuplicateGroup>, Vec<PartialClipGroup>);

/// Intent-based scan presets, mirroring VDF's profile cards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Profile {
    Default,
    PHash,
    Combined,
    PartialClips,
}

impl Profile {
    fn label(self) -> &'static str {
        match self {
            Profile::Default => "Exact and near",
            Profile::PHash => "Perceptual hash",
            Profile::Combined => "Combined",
            Profile::PartialClips => "With partial clips",
        }
    }

    /// Stable key used in the settings file.
    fn key(self) -> &'static str {
        match self {
            Profile::Default => "default",
            Profile::PHash => "phash",
            Profile::Combined => "combined",
            Profile::PartialClips => "partial_clips",
        }
    }

    fn from_key(key: &str) -> Option<Self> {
        match key {
            "default" => Some(Profile::Default),
            "phash" => Some(Profile::PHash),
            "combined" => Some(Profile::Combined),
            "partial_clips" => Some(Profile::PartialClips),
            _ => None,
        }
    }

    fn apply(self, config: &mut Config) {
        // Reference folders are an orthogonal filter, not a scan preset:
        // keep them when the profile resets the rest of the config.
        let reference_folders = std::mem::take(&mut config.reference_folders);
        *config = Config {
            use_phashing: matches!(self, Profile::PHash | Profile::Combined),
            combine_grayscale_and_phash: self == Profile::Combined,
            enable_partial_clip_detection: self == Profile::PartialClips,
            ..Config::default()
        };
        config.reference_folders = reference_folders;
    }
}

pub(crate) fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// Civil date from days since the Unix epoch (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097); // Day of era: [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365; // Year of era: [0, 399]
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // Day of year: [0, 365]
    let mp = (5 * doy + 2) / 153; // Month index with March = 0: [0, 11]
    let day = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let month = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    (if month <= 2 { year + 1 } else { year }, month, day)
}

/// Formats milliseconds since the Unix epoch as `YYYY-MM-DD HH:MM:SS` (UTC).
pub(crate) fn format_timestamp(millis: i64) -> String {
    let seconds = millis.div_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3_600;
    let minute = (seconds_of_day % 3_600) / 60;
    let second = seconds_of_day % 60;
    format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}")
}

/// Bitrate with a unit that keeps the number readable.
pub(crate) fn format_bitrate(bits_per_second: u64) -> String {
    if bits_per_second >= 1_000_000 {
        format!("{:.1} Mbps", bits_per_second as f64 / 1_000_000.0)
    } else if bits_per_second >= 1_000 {
        format!("{:.0} kbps", bits_per_second as f64 / 1_000.0)
    } else {
        format!("{bits_per_second} bps")
    }
}

/// Starts the thumbnail worker: it opens its own cache connection and decodes
/// frames with ffmpeg, so the UI thread never blocks on either.
fn spawn_thumb_worker(db: PathBuf, requests: Receiver<ThumbRequest>, out: Sender<ThumbMessage>) {
    thread::spawn(move || crate::compare_view::run_thumb_worker(db, requests, out));
}

/// The scanned entries indexed by path, so per-frame lookups of group members
/// are O(1) instead of a scan of the whole result list.
pub(crate) fn entries_by_path(entries: &[ScannedEntry]) -> HashMap<&Path, &ScannedEntry> {
    entries
        .iter()
        .map(|entry| (entry.path.as_path(), entry))
        .collect()
}

/// Why a preview cannot be produced when the file is not in the results.
pub const MISSING_ENTRY_REASON: &str = "Not in the scan results - rescan to preview";

/// The scanned entry a thumbnail is decoded from. A loaded session clears the
/// entries, so previews of its groups have nothing to decode: report that
/// instead of leaving the column on "Loading…".
fn thumbnail_entry<'a>(
    entries: &'a [ScannedEntry],
    path: &Path,
) -> Result<&'a ScannedEntry, &'static str> {
    entries
        .iter()
        .find(|entry| entry.path == path)
        .ok_or(MISSING_ENTRY_REASON)
}

/// Memoized keeper/best-member resolution for the results table. The values
/// are reused while the generation is unchanged and the quality criteria are
/// the ones they were computed with; [`Self::invalidate`] is called whenever
/// groups, keepers or entries change.
#[derive(Default)]
pub(crate) struct KeeperMemo {
    generation: u64,
    cached: Option<CachedKeeperResolution>,
}

struct CachedKeeperResolution {
    generation: u64,
    criteria: QualityCriteria,
    effective: Vec<Option<PathBuf>>,
    best: Vec<Option<usize>>,
}

impl KeeperMemo {
    /// Marks the resolution stale after groups, keepers or entries changed.
    pub(crate) fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }

    /// Whether the cached values match the current generation and criteria.
    pub(crate) fn is_valid(&self, criteria: &QualityCriteria) -> bool {
        self.cached.as_ref().is_some_and(|cached| {
            cached.generation == self.generation && &cached.criteria == criteria
        })
    }

    pub(crate) fn store(
        &mut self,
        criteria: QualityCriteria,
        effective: Vec<Option<PathBuf>>,
        best: Vec<Option<usize>>,
    ) {
        self.cached = Some(CachedKeeperResolution {
            generation: self.generation,
            criteria,
            effective,
            best,
        });
    }

    pub(crate) fn effective(&self) -> &[Option<PathBuf>] {
        self.cached
            .as_ref()
            .map_or(&[], |cached| cached.effective.as_slice())
    }

    pub(crate) fn best(&self) -> &[Option<usize>] {
        self.cached
            .as_ref()
            .map_or(&[], |cached| cached.best.as_slice())
    }
}

/// Effective keeper and best-quality member of every group. Facts come from
/// `entries_by_path` (a missing entry ranks as unknown), never from a scan of
/// the whole entry list per member.
pub(crate) fn resolve_keepers(
    groups: &[NearDuplicateGroup],
    keepers: &HashMap<usize, PathBuf>,
    entries_by_path: &HashMap<&Path, &ScannedEntry>,
    criteria: &QualityCriteria,
) -> (Vec<Option<PathBuf>>, Vec<Option<usize>>) {
    let mut effective = Vec::with_capacity(groups.len());
    let mut best = Vec::with_capacity(groups.len());
    for (index, group) in groups.iter().enumerate() {
        let facts: Vec<MediaFacts> = group
            .paths
            .iter()
            .map(|path| {
                entries_by_path
                    .get(path.as_path())
                    .map(|entry| media_facts(entry))
                    .unwrap_or_default()
            })
            .collect();
        effective.push(effective_keeper(
            &group.paths,
            &facts,
            criteria,
            keepers.get(&index).map(PathBuf::as_path),
        ));
        best.push(criteria.best_index(&facts));
    }
    (effective, best)
}

/// LRU bookkeeping for the in-memory thumbnail cache: `order` lists paths
/// from least to most recently used. Marks `path` as most recently used and
/// returns the paths that no longer fit in `limit`, oldest first.
pub(crate) fn touch_thumbnail_lru(
    order: &mut Vec<PathBuf>,
    path: &Path,
    limit: usize,
) -> Vec<PathBuf> {
    if let Some(index) = order.iter().position(|cached| cached == path) {
        order.remove(index);
    }
    order.push(path.to_path_buf());
    let excess = order.len().saturating_sub(limit);
    order.drain(..excess).collect()
}

pub struct GuiApp {
    root: PathBuf,
    root_input: String,
    reference_input: String,
    db: PathBuf,
    settings_path: PathBuf,
    config: Config,
    profile: Profile,
    pub(crate) entries: Vec<ScannedEntry>,
    pub(crate) groups: Vec<NearDuplicateGroup>,
    partial_groups: Vec<PartialClipGroup>,
    pub(crate) selected: HashSet<PathBuf>,
    /// Selection as it was before each bulk change; Ctrl+Z pops it.
    selection_undo: SelectionUndoStack,
    /// Explicit keeper per group index; groups without an entry use the
    /// best-quality member (or the first path when nothing is known).
    pub(crate) keepers: HashMap<usize, PathBuf>,
    /// Keeper/best resolution of the results table, recomputed when stale.
    pub(crate) keeper_memo: KeeperMemo,
    /// Results-table sort key and direction.
    pub(crate) sort_column: SortColumn,
    pub(crate) sort_descending: bool,
    /// Group the results keyboard shortcuts act on; clamped to the group list.
    pub(crate) focused_group: Option<usize>,
    status: String,
    settings_warning: Option<String>,
    /// The settings file held a newer schema or could not be parsed: back it
    /// up before the first save overwrites it.
    preserve_settings_file: bool,
    pub(crate) scanning: bool,
    scan_rx: Option<Receiver<Result<ScanPayload, String>>>,
    confirm_move: bool,
    pub(crate) last_moves: Vec<MoveRecord>,
    pub(crate) pending_hardlink: Option<(PathBuf, PathBuf)>,
    session_path: String,
    pub(crate) dark_mode: bool,
    pub(crate) dark_mode_preference: Option<bool>,
    pub(crate) settings: GuiSettings,
    pub(crate) settings_open: bool,
    pub(crate) settings_search: String,
    pub(crate) ctx: egui::Context,
    /// Background thumbnail worker channels, spawned on first use.
    pub(crate) thumb_tx: Option<Sender<ThumbRequest>>,
    pub(crate) thumb_rx: Option<Receiver<ThumbMessage>>,
    /// Decoded thumbnails keyed by source path, for the comparison window.
    pub(crate) thumb_cache: HashMap<PathBuf, egui::TextureHandle>,
    /// Raw pixels behind `thumb_cache`, kept for the diff view.
    pub(crate) thumb_frames: HashMap<PathBuf, ThumbFrame>,
    /// Thumbnail paths from least to most recently used, for LRU eviction
    /// down to `settings.thumbnail_cache_limit`.
    pub(crate) thumb_order: Vec<PathBuf>,
    /// Paths with an in-flight thumbnail request.
    pub(crate) thumb_pending: HashSet<PathBuf>,
    /// Last worker error per path, shown instead of an endless "Loading…".
    pub(crate) thumb_failed: HashMap<PathBuf, String>,
    /// Diff previews against the first member of the open group.
    pub(crate) diff_cache: HashMap<PathBuf, egui::TextureHandle>,
    /// Group whose comparison window is open.
    pub(crate) compare_group: Option<usize>,
    /// Group whose metadata window is open.
    pub(crate) metadata_group: Option<usize>,
    pub(crate) compare_zoom: f32,
    /// Per-member pan in UV units, clamped by `clamp_pan`.
    pub(crate) compare_pan: HashMap<PathBuf, egui::Vec2>,
    pub(crate) compare_show_diff: bool,
}

impl GuiApp {
    pub fn new(root: Option<PathBuf>, ctx: &egui::Context) -> Self {
        let db = std::env::current_dir()
            .unwrap_or_default()
            .join("videoduplicate.db");
        let settings_path = db.with_file_name(SETTINGS_FILE_NAME);
        let LoadedSettings {
            settings,
            warning,
            preserve_file,
        } = GuiSettings::load(&settings_path);

        // An explicit folder argument wins; otherwise reopen the last folder.
        let root_input = match root {
            Some(root) => root.display().to_string(),
            None if !settings.root_input.trim().is_empty() => settings.root_input.clone(),
            None => ".".to_string(),
        };
        let dark_mode_preference = settings.dark_mode;
        if let Some(dark) = dark_mode_preference {
            ctx.set_theme(if dark {
                egui::Theme::Dark
            } else {
                egui::Theme::Light
            });
        }
        let mut app = Self {
            root: PathBuf::from(root_input.trim()),
            root_input,
            reference_input: settings.reference_input.clone(),
            db,
            settings_path,
            config: settings.config.clone(),
            profile: settings
                .profile
                .as_deref()
                .and_then(Profile::from_key)
                .unwrap_or(Profile::Default),
            entries: Vec::new(),
            groups: Vec::new(),
            partial_groups: Vec::new(),
            selected: HashSet::new(),
            selection_undo: SelectionUndoStack::new(50),
            keepers: HashMap::new(),
            keeper_memo: KeeperMemo::default(),
            sort_column: SortColumn::Group,
            sort_descending: false,
            focused_group: None,
            status: "Ready".to_string(),
            settings_warning: warning,
            preserve_settings_file: preserve_file,
            scanning: false,
            scan_rx: None,
            confirm_move: false,
            last_moves: Vec::new(),
            pending_hardlink: None,
            session_path: settings.session_path.clone(),
            dark_mode: dark_mode_preference.unwrap_or_else(|| ctx.theme() == egui::Theme::Dark),
            dark_mode_preference,
            settings,
            settings_open: false,
            settings_search: String::new(),
            ctx: ctx.clone(),
            thumb_tx: None,
            thumb_rx: None,
            thumb_cache: HashMap::new(),
            thumb_frames: HashMap::new(),
            thumb_order: Vec::new(),
            thumb_pending: HashSet::new(),
            thumb_failed: HashMap::new(),
            diff_cache: HashMap::new(),
            compare_group: None,
            metadata_group: None,
            compare_zoom: 1.0,
            compare_pan: HashMap::new(),
            compare_show_diff: false,
        };
        app.start_scan();
        app
    }

    /// Copies the live UI state back into the settings file, keeping the
    /// fields this screen does not edit (they were loaded as-is).
    pub(crate) fn persist_settings(&mut self) {
        self.settings.config = self.config.clone();
        self.settings.profile = Some(self.profile.key().to_string());
        self.settings.dark_mode = self.dark_mode_preference;
        self.settings.root_input = self.root_input.clone();
        self.settings.reference_input = self.reference_input.clone();
        self.settings.session_path = self.session_path.clone();
        // A file from a newer build or one that failed to parse is backed up
        // before the first save overwrites it, so its fields are not lost.
        let preserve = std::mem::take(&mut self.preserve_settings_file);
        // A save problem becomes a warning: the scan status line stays intact.
        match self.settings.save_preserving(&self.settings_path, preserve) {
            Ok(Some(backup)) => {
                let note = format!("Previous settings backed up to {}", backup.display());
                self.settings_warning = Some(match self.settings_warning.take() {
                    Some(warning) => format!("{warning} {note}"),
                    None => note,
                });
            }
            Ok(None) => {}
            Err(err) => {
                self.settings_warning = Some(format!("Cannot save settings: {err}"));
            }
        }
    }

    /// Draws the settings window when it is open.
    fn show_settings_window(&mut self) {
        if self.settings_open {
            crate::settings_ui::settings_window(self);
        }
    }

    /// Runs the scan pipeline on a worker thread so the UI stays responsive.
    pub(crate) fn start_scan(&mut self) {
        if self.scanning {
            return;
        }
        let root = PathBuf::from(self.root_input.trim());
        if !root.is_dir() {
            self.status = format!(
                "Not a folder: {}. Choose a folder that exists.",
                root.display()
            );
            return;
        }
        self.root = root.clone();
        let config = self.config.clone();
        let db = self.db.clone();
        let (tx, rx) = mpsc::channel();
        self.scan_rx = Some(rx);
        self.scanning = true;
        self.status = "Scanning...".to_string();

        thread::spawn(move || {
            let result = (|| -> Result<ScanPayload, String> {
                let source = CliFfmpeg::default();
                let mut cache = Cache::open(&db).map_err(|err| {
                    format!(
                        "Cannot open the cache database: {err}. Check that the file is writable."
                    )
                })?;
                let outcome = scan(&root, &config, &mut cache, &source)
                    .map_err(|err| format!("Scan failed: {err:#}. Check the folder and try again."))?;
                // Thumbnails of vanished or changed files can never be reused:
                // drop them so the SQLite cache does not grow without bound.
                let _ = cache.prune_thumbnails();
                // Pairs the user marked as "not a duplicate" never group again.
                let ignored: std::collections::HashSet<(String, String)> = cache
                    .ignored_pairs()
                    .map(|pairs| pairs.into_iter().collect())
                    .unwrap_or_default();
                let reference_folders = config.reference_folders.clone();
                let groups = compare_entries_with(&outcome.entries, &config, |a, b| {
                    let a_key = a.to_string_lossy().to_string();
                    let b_key = b.to_string_lossy().to_string();
                    let key = if a_key <= b_key {
                        (a_key, b_key)
                    } else {
                        (b_key, a_key)
                    };
                    // Compose both pair filters: keep the pair only when it is
                    // not ignored and not a pair of two reference (master) files.
                    !ignored.contains(&key)
                        && pair_allowed_by_reference(a, b, &reference_folders)
                });
                let partial_groups = if config.enable_partial_clip_detection {
                    find_partial_clips(&outcome.entries, &config, &source)
                } else {
                    Vec::new()
                };
                Ok((outcome.entries, groups, partial_groups))
            })();
            let _ = tx.send(result);
        });
    }

    fn poll_scan(&mut self) {
        let Some(rx) = &self.scan_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(Ok((entries, groups, partial_groups))) => {
                self.status = format!(
                    "{}, {}, {}",
                    files(entries.len()),
                    count_noun(groups.len(), "duplicate group", "duplicate groups"),
                    count_noun(
                        partial_groups.len(),
                        "partial clip group",
                        "partial clip groups"
                    )
                );
                self.entries = entries;
                self.groups = groups;
                self.partial_groups = partial_groups;
                self.forget_thumbnails();
                self.selected
                    .retain(|path| self.entries.iter().any(|entry| &entry.path == path));
                // The selection was reset wholesale: old snapshots would
                // restore paths from a previous scan.
                self.selection_undo.clear();
                // A rescan may reorder or drop groups: keeper overrides only
                // survive while their path is still a member of their group.
                self.keepers.retain(|index, path| {
                    self.groups
                        .get(*index)
                        .is_some_and(|group| group.paths.contains(path))
                });
                self.clamp_focused_group();
                self.keeper_memo.invalidate();
                self.scanning = false;
                self.scan_rx = None;
            }
            Ok(Err(err)) => {
                self.status = err;
                self.scanning = false;
                self.scan_rx = None;
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.status = "Scan worker stopped unexpectedly. Press Scan to retry.".to_string();
                self.scanning = false;
                self.scan_rx = None;
            }
        }
    }

    /// Starts the thumbnail worker on first use; one thread serves the app
    /// until a rescan resets it.
    fn ensure_thumb_worker(&mut self) {
        if self.thumb_tx.is_some() {
            return;
        }
        let (request_tx, request_rx) = mpsc::channel();
        let (message_tx, message_rx) = mpsc::channel();
        spawn_thumb_worker(self.db.clone(), request_rx, message_tx);
        self.thumb_tx = Some(request_tx);
        self.thumb_rx = Some(message_rx);
    }

    /// Drops thumbnail state after a rescan: cached frames may describe files
    /// that changed on disk, and dropping the channels discards in-flight
    /// replies so they cannot resurrect stale textures.
    fn forget_thumbnails(&mut self) {
        self.thumb_tx = None;
        self.thumb_rx = None;
        self.thumb_pending.clear();
        self.thumb_cache.clear();
        self.thumb_frames.clear();
        self.thumb_order.clear();
        self.thumb_failed.clear();
        self.diff_cache.clear();
    }

    /// Drops the given thumbnails and the diff textures derived from them;
    /// both are rebuilt lazily.
    fn evict_thumbnails(&mut self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        for path in paths {
            self.thumb_cache.remove(&path);
            self.thumb_frames.remove(&path);
        }
        self.diff_cache.clear();
    }

    /// Queues a thumbnail for `path` unless one is cached, in flight or failed.
    pub(crate) fn ensure_thumbnail(&mut self, path: &Path) {
        let entry = match thumbnail_entry(&self.entries, path) {
            Ok(entry) => entry,
            Err(reason) => {
                // Without an entry nothing can be decoded or shown: record the
                // failure so the preview says why instead of "Loading…" forever.
                self.thumb_failed.insert(path.to_path_buf(), reason.to_string());
                return;
            }
        };
        let (size, mtime, duration) = (entry.size, entry.mtime, entry.duration);
        let at_seconds = thumbnail_time(duration, self.settings.thumbnail_position_percent);
        // A cached frame from another sample position is stale after a
        // settings change: request the new position instead.
        let cached_at = self.thumb_frames.get(path).map(|frame| frame.at_seconds);
        if let Some(cached_at) = cached_at {
            if (cached_at - at_seconds).abs() < 1e-3 {
                // Still used: keep it at the recently-used end of the LRU.
                let limit = self.settings.thumbnail_cache_limit;
                let evicted = touch_thumbnail_lru(&mut self.thumb_order, path, limit);
                self.evict_thumbnails(evicted);
                return;
            }
            self.thumb_frames.remove(path);
            self.thumb_cache.remove(path);
            self.thumb_order.retain(|cached| cached != path);
            self.diff_cache.clear();
        }
        if self.thumb_pending.contains(path) || self.thumb_failed.contains_key(path) {
            return;
        }
        let key = ThumbKey {
            path: path.to_string_lossy().into_owned(),
            mtime,
            size,
            at_seconds_millis: (at_seconds * 1000.0).round() as i64,
        };
        self.ensure_thumb_worker();
        let sent = self.thumb_tx.as_ref().is_some_and(|tx| {
            tx.send(ThumbRequest {
                path: path.to_path_buf(),
                key,
                at_seconds,
            })
            .is_ok()
        });
        if sent {
            self.thumb_pending.insert(path.to_path_buf());
        }
    }

    /// Drains worker replies and turns them into textures.
    pub(crate) fn poll_thumbs(&mut self) {
        let mut messages = Vec::new();
        let mut disconnected = false;
        if let Some(rx) = &self.thumb_rx {
            loop {
                match rx.try_recv() {
                    Ok(message) => messages.push(message),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        for message in messages {
            self.handle_thumb_message(message);
        }
        if disconnected {
            self.thumb_rx = None;
            self.thumb_tx = None;
            for path in std::mem::take(&mut self.thumb_pending) {
                self.thumb_failed.insert(
                    path,
                    "The thumbnail worker stopped unexpectedly".to_string(),
                );
            }
        }
    }

    fn handle_thumb_message(&mut self, message: ThumbMessage) {
        match message {
            ThumbMessage::Done {
                path,
                at_seconds,
                rgba,
                width,
                height,
            } => {
                self.thumb_pending.remove(&path);
                if width == 0 || height == 0 || rgba.len() != width * height * 4 {
                    self.thumb_failed
                        .insert(path, format!("Unexpected frame size: {width}x{height}"));
                    return;
                }
                let image = egui::ColorImage::from_rgba_unmultiplied([width, height], &rgba);
                let texture = self.ctx.load_texture(
                    format!("thumb {} at {at_seconds:.1}s", path.display()),
                    image,
                    egui::TextureOptions::LINEAR,
                );
                self.thumb_cache.insert(path.clone(), texture);
                self.thumb_frames.insert(
                    path.clone(),
                    ThumbFrame {
                        at_seconds,
                        width,
                        height,
                        rgba,
                    },
                );
                // Keep the in-memory textures bounded by the settings limit.
                let limit = self.settings.thumbnail_cache_limit;
                let evicted = touch_thumbnail_lru(&mut self.thumb_order, &path, limit);
                self.evict_thumbnails(evicted);
                self.diff_cache.clear();
            }
            ThumbMessage::Failed { path, reason } => {
                self.thumb_pending.remove(&path);
                self.thumb_failed.insert(path, reason);
            }
        }
    }

    /// Paths of a duplicate group, for the comparison window.
    pub(crate) fn group_paths(&self, index: usize) -> Option<Vec<PathBuf>> {
        self.groups.get(index).map(|group| group.paths.clone())
    }

    /// The scanned entry for `path`, when it is part of the current results.
    pub(crate) fn entry_for(&self, path: &Path) -> Option<&ScannedEntry> {
        self.entries.iter().find(|entry| entry.path == path)
    }

    /// Moves the selected files after re-checking that each one is unchanged
    /// since it was scanned, keeps at least one file per group, writes an audit
    /// log and remembers the moves for undo.
    fn execute_move(&mut self) {
        self.confirm_move = false;
        self.refresh_keeper_memo();
        let movable =
            movable_paths_for(&self.groups, &self.selected, self.keeper_memo.effective());
        if movable.is_empty() {
            self.status = "Nothing to move: every group keeps at least one file.".to_string();
            return;
        }

        let mut records: Vec<MoveRecord> = Vec::new();
        let mut errors: Vec<String> = Vec::new();
        for path in movable {
            let Some(entry) = self.entries.iter().find(|entry| entry.path == path) else {
                errors.push(format!("{}: not in the scan results", path.display()));
                continue;
            };
            match move_to_quarantine_if_unchanged(&self.root, &path, entry.size, entry.mtime) {
                Ok(moved) => {
                    self.selected.remove(&path);
                    records.push(MoveRecord {
                        original: path,
                        moved,
                    });
                }
                Err(err) => errors.push(format!(
                    "{}: {err}. Close any app using it and retry.",
                    path.display()
                )),
            }
        }

        if !records.is_empty() {
            let log = self
                .db
                .parent()
                .map(|parent| parent.join("videoduplicate_moves.csv"))
                .unwrap_or_else(|| PathBuf::from("videoduplicate_moves.csv"));
            if let Err(err) = append_move_log(&log, &records) {
                errors.push(format!("audit log: {err}"));
            }
        }

        self.status = if errors.is_empty() {
            format!("Moved {} to .duplicates", files(records.len()))
        } else {
            format!(
                "Moved {}; problems: {}",
                files(records.len()),
                errors.join("; ")
            )
        };
        self.last_moves = records;
        if !self.last_moves.is_empty() {
            self.start_scan();
        }
    }

    pub(crate) fn undo_last_move(&mut self) {
        let records = std::mem::take(&mut self.last_moves);
        let mut errors: Vec<String> = Vec::new();
        for record in records.iter().rev() {
            if let Err(err) = undo_move(record) {
                errors.push(format!("{}: {err}", record.original.display()));
            }
        }
        self.status = if errors.is_empty() {
            "Move undone".to_string()
        } else {
            format!("Undo problems: {}", errors.join("; "))
        };
        self.start_scan();
    }

    fn save_session(&mut self) {
        let mut session = SessionData::capture(
            &self.root,
            &self.entries,
            &self.groups,
            &self.partial_groups,
        );
        for (index, keeper) in &self.keepers {
            if let Some(group) = session.groups.get_mut(*index) {
                group.keeper = Some(keeper.to_string_lossy().into_owned());
            }
        }
        match session.save(std::path::Path::new(&self.session_path)) {
            Ok(()) => self.status = format!("Session saved to {}", self.session_path),
            Err(err) => {
                self.status = format!(
                    "Cannot save session: {err}. Check that the folder exists and is writable."
                )
            }
        }
    }

    fn load_session(&mut self) {
        match SessionData::load(std::path::Path::new(&self.session_path)) {
            Ok(session) => {
                self.groups = session.groups();
                self.keepers = session
                    .keepers()
                    .into_iter()
                    .enumerate()
                    .filter_map(|(index, keeper)| keeper.map(|path| (index, path)))
                    .collect();
                self.entries.clear();
                self.selected.clear();
                self.selection_undo.clear();
                self.keeper_memo.invalidate();
                self.clamp_focused_group();
                self.status = format!(
                    "Loaded {} from {}",
                    count_noun(self.groups.len(), "group", "groups"),
                    self.session_path
                );
            }
            Err(err) => {
                self.status = format!(
                    "Cannot load session: {err}. Check the path and that the file is valid JSON."
                )
            }
        }
    }

    fn execute_hardlink(&mut self, keeper: &Path, member: &Path) {
        self.pending_hardlink = None;
        match replace_with_hardlink(keeper, member) {
            Ok(()) => {
                self.start_scan();
                let suffix = if self.scanning { "; rescanning..." } else { "" };
                self.status = format!(
                    "{} is now a hardlink to {}{suffix}",
                    member.display(),
                    keeper.display()
                );
            }
            Err(err) => {
                self.status = format!(
                    "Hardlink replace failed for {}: {err}. Nothing was changed.",
                    member.display()
                );
            }
        }
    }

    pub(crate) fn ignore_group(&mut self, index: usize) {
        let Some(group) = self.groups.get(index) else {
            return;
        };
        // Ignoring reshuffles the results, so the selection may change with
        // the next scan: keep its current state undoable first.
        self.selection_undo.push(&self.selected);
        let paths: Vec<String> = group
            .paths
            .iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect();
        let mut pairs = Vec::new();
        for i in 0..paths.len() {
            for j in i + 1..paths.len() {
                pairs.push((paths[i].clone(), paths[j].clone()));
            }
        }
        match Cache::open(&self.db) {
            Ok(cache) => {
                for (a, b) in &pairs {
                    let _ = cache.ignore_pair(a, b);
                }
                self.status = format!("Ignored {}", count_noun(pairs.len(), "pair", "pairs"));
                self.start_scan();
            }
            Err(err) => {
                self.status = format!("Cannot open cache: {err}. Check the database path.")
            }
        }
    }

    /// Reference folders hold master copies: a pair with both files inside
    /// them is never reported. They are saved with the other settings.
    fn reference_section(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Reference folder:");
            ui.add(
                egui::TextEdit::singleline(&mut self.reference_input)
                    .desired_width(380.0)
                    .hint_text("Folder with master copies"),
            );
            let can_add = !self.scanning && !self.reference_input.trim().is_empty();
            if ui
                .add_enabled(can_add, egui::Button::new("Add reference folder"))
                .on_disabled_hover_text("Enter a folder path first, and wait for the scan to finish")
                .clicked()
            {
                let path = PathBuf::from(self.reference_input.trim());
                if self.config.reference_folders.contains(&path) {
                    self.status = format!("Already a reference folder: {}", path.display());
                } else {
                    self.config.reference_folders.push(path);
                    self.reference_input.clear();
                    self.start_scan();
                    self.persist_settings();
                }
            }
        });
        if self.config.reference_folders.is_empty() {
            ui.label("No reference folders: every pair is compared.");
            return;
        }
        // Snapshot the flag and defer the removal: the list closure only
        // borrows `config.reference_folders`, so it must not call `&mut self`.
        let scanning = self.scanning;
        let mut remove: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            ui.label("Reference folders:");
            for (index, folder) in self.config.reference_folders.iter().enumerate() {
                ui.group(|ui| {
                    ui.label(folder.display().to_string());
                    if ui
                        .add_enabled(!scanning, egui::Button::new("Remove"))
                        .on_disabled_hover_text("Wait for the scan to finish")
                        .clicked()
                    {
                        remove = Some(index);
                    }
                });
            }
        });
        if let Some(index) = remove {
            self.config.reference_folders.remove(index);
            self.start_scan();
            self.persist_settings();
        }
    }

    /// Quality criteria configured in the settings window.
    pub(crate) fn quality_criteria(&self) -> QualityCriteria {
        QualityCriteria {
            order: self.settings.quality_order.clone(),
            disabled: self.settings.quality_disabled.clone(),
        }
    }

    /// Recomputes the keeper/best resolution when it went stale. The memo is
    /// invalidated on group, keeper and entry changes; a changed quality
    /// criteria is detected by comparing it.
    pub(crate) fn refresh_keeper_memo(&mut self) {
        let criteria = self.quality_criteria();
        if self.keeper_memo.is_valid(&criteria) {
            return;
        }
        let entries_by_path = entries_by_path(&self.entries);
        let (effective, best) =
            resolve_keepers(&self.groups, &self.keepers, &entries_by_path, &criteria);
        self.keeper_memo.store(criteria, effective, best);
    }

    /// Records the current selection so a later Ctrl+Z can restore it. Called
    /// right before the results table applies manual checkbox toggles.
    pub(crate) fn snapshot_selection(&mut self) {
        self.selection_undo.push(&self.selected);
    }

    /// Restores the selection from before the last bulk change. Text fields
    /// keep Ctrl+Z for their own editing history.
    fn undo_selection_shortcut(&mut self, ctx: &egui::Context) {
        // Only text edits consume Ctrl+Z: a focused checkbox or button must
        // not block the selection undo.
        if ctx.text_edit_focused() {
            return;
        }
        let pressed = ctx.input(|i| i.key_pressed(egui::Key::Z) && i.modifiers.command);
        if pressed {
            self.selection_undo.undo(&mut self.selected);
        }
    }

    /// Moves the results focus to the previous or next group, wrapping around.
    pub(crate) fn move_group_focus(&mut self, forward: bool) {
        self.focused_group = next_group_index(self.focused_group, self.groups.len(), forward);
    }

    /// Keeps the focused group's keeper and unchecks its other members, then
    /// focuses the next group. The selection change is undoable with Ctrl+Z.
    pub(crate) fn keep_focused_group_and_advance(&mut self) {
        let group_count = self.groups.len();
        if group_count == 0 {
            self.focused_group = None;
            return;
        }
        let index = self.focused_group.unwrap_or(0).min(group_count - 1);
        self.refresh_keeper_memo();
        let keeper = self.keeper_memo.effective().get(index).cloned().flatten();
        let to_uncheck: Vec<PathBuf> = self.groups[index]
            .paths
            .iter()
            .filter(|path| keeper.as_deref() != Some(path.as_path()))
            .filter(|path| self.selected.contains(*path))
            .cloned()
            .collect();
        if !to_uncheck.is_empty() {
            self.snapshot_selection();
            for path in to_uncheck {
                self.selected.remove(&path);
            }
        }
        self.focused_group = next_group_index(Some(index), group_count, true);
    }

    /// Opens the move confirmation for the current selection, like the
    /// toolbar button; nothing to confirm without a selection or mid-scan.
    pub(crate) fn request_move_confirmation(&mut self) {
        if !self.selected.is_empty() && !self.scanning {
            self.confirm_move = true;
        }
    }

    /// Keeps the focused group inside the group list after it changed.
    fn clamp_focused_group(&mut self) {
        let Some(index) = self.focused_group else {
            return;
        };
        self.focused_group = if self.groups.is_empty() {
            None
        } else {
            Some(index.min(self.groups.len() - 1))
        };
    }

    fn partial_section(&self, ui: &mut egui::Ui) {
        egui::CollapsingHeader::new(format!("Partial clips ({})", self.partial_groups.len()))
            .show(ui, |ui| {
                if self.partial_groups.is_empty() {
                    ui.label("No partial clips found in this folder.");
                }
                for group in &self.partial_groups {
                    ui.group(|ui| {
                        ui.label(format!("Source: {}", group.source.display()));
                        for clip in &group.clips {
                            ui.label(format!(
                                "  {}  offset {:.0}s  similarity {:.1}%",
                                clip.path.display(),
                                clip.offset_seconds,
                                clip.similarity * 100.0
                            ));
                        }
                    });
                }
            });
    }
}

impl eframe::App for GuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_scan();
        self.poll_thumbs();
        self.undo_selection_shortcut(ui.ctx());
        if self.scanning || !self.thumb_pending.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        // The active theme follows the OS until the user picks one: read it
        // back every frame so the checkbox always shows what is displayed.
        self.dark_mode = ui.ctx().theme() == egui::Theme::Dark;

        ui.horizontal(|ui| {
            ui.label("Folder:");
            ui.add(egui::TextEdit::singleline(&mut self.root_input).desired_width(380.0));
            if ui
                .add_enabled(!self.scanning, egui::Button::new("Scan"))
                .clicked()
            {
                self.start_scan();
            }
            let mut chosen = self.profile;
            egui::ComboBox::from_label("Profile")
                .selected_text(self.profile.label())
                .show_ui(ui, |ui| {
                    for profile in [
                        Profile::Default,
                        Profile::PHash,
                        Profile::Combined,
                        Profile::PartialClips,
                    ] {
                        ui.selectable_value(&mut chosen, profile, profile.label());
                    }
                });
            if chosen != self.profile {
                self.profile = chosen;
                self.profile.apply(&mut self.config);
                self.start_scan();
                self.persist_settings();
            }
            if ui.checkbox(&mut self.dark_mode, "Dark mode").changed() {
                self.dark_mode_preference = Some(self.dark_mode);
                ui.ctx().set_theme(if self.dark_mode {
                    egui::Theme::Dark
                } else {
                    egui::Theme::Light
                });
                self.persist_settings();
            }
            if ui.button("Settings").clicked() {
                self.settings_open = !self.settings_open;
            }
        });
        self.reference_section(ui);
        let mut dismiss_warning = false;
        ui.horizontal(|ui| {
            let can_move = !self.selected.is_empty() && !self.scanning;
            if ui
                .add_enabled(can_move, egui::Button::new("Move selected to .duplicates"))
                .on_disabled_hover_text("Select at least one file, and wait for the scan to finish")
                .clicked()
            {
                self.confirm_move = true;
            }
            if ui
                .add_enabled(
                    !self.groups.is_empty() && !self.scanning,
                    egui::Button::new("Select all but keeper"),
                )
                .on_hover_text("Select every copy except the keeper of each group")
                .clicked()
            {
                self.refresh_keeper_memo();
                let selection = select_all_but(&self.groups, self.keeper_memo.effective());
                if selection != self.selected {
                    self.selection_undo.push(&self.selected);
                    self.selected = selection;
                }
            }
            if !self.last_moves.is_empty()
                && ui.add_enabled(!self.scanning, egui::Button::new("Undo")).clicked()
            {
                self.undo_last_move();
            }
            // The status label is always mounted, never conditionally removed.
            // egui has no live-region support, so screen readers are not
            // notified when it changes; keeping it persistent lets them read
            // the current status when navigating to it. No request_repaint is
            // needed: a changed label is painted on the next frame anyway.
            ui.label(&self.status);
            if let Some(warning) = &self.settings_warning {
                ui.separator();
                ui.colored_label(egui::Color32::from_rgb(230, 170, 60), warning);
                if ui.small_button("Dismiss").clicked() {
                    dismiss_warning = true;
                }
            }
        });
        if dismiss_warning {
            self.settings_warning = None;
        }
        ui.horizontal(|ui| {
            ui.label("Session:");
            ui.add(egui::TextEdit::singleline(&mut self.session_path).desired_width(240.0));
            if ui.button("Save session").clicked() {
                self.save_session();
            }
            if ui.button("Load session").clicked() {
                self.load_session();
            }
        });
        ui.separator();

        if self.confirm_move {
            self.refresh_keeper_memo();
            let movable =
                movable_paths_for(&self.groups, &self.selected, self.keeper_memo.effective());
            let mut open = true;
            egui::Window::new("Move to quarantine?")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    let quarantine_dir = videoduplicate::quarantine::QUARANTINE_DIR_NAME;
                    ui.label(format!(
                        "Move {} to {}\\{quarantine_dir}?",
                        files(movable.len()),
                        self.root.display()
                    ));
                    ui.label("The files are kept on disk and this can be undone.");
                    ui.horizontal(|ui| {
                        if ui.button("Move files").clicked() {
                            self.execute_move();
                        }
                        if ui.button("Cancel").clicked() {
                            self.confirm_move = false;
                        }
                    });
                });
            if !open {
                self.confirm_move = false;
            }
        }

        if let Some((keeper, member)) = self.pending_hardlink.clone() {
            let mut open = true;
            egui::Window::new("Replace with hardlink?")
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    ui.label(format!(
                        "{} will be replaced by a hardlink to {}.",
                        member.display(),
                        keeper.display()
                    ));
                    ui.label("The duplicate's own copy of the data is removed. This cannot be undone here.");
                    ui.horizontal(|ui| {
                        if ui.button("Replace file").clicked() {
                            self.execute_hardlink(&keeper, &member);
                        }
                        if ui.button("Cancel").clicked() {
                            self.pending_hardlink = None;
                        }
                    });
                });
            if !open {
                self.pending_hardlink = None;
            }
        }

        self.show_settings_window();

        egui::ScrollArea::vertical().show(ui, |ui| {
            crate::results_view::results_section(self, ui);
            if self.config.enable_partial_clip_detection {
                self.partial_section(ui);
            }
        });

        if let Some(index) = self.compare_group {
            crate::compare_view::compare_window(self, ui, index);
        }
        if let Some(index) = self.metadata_group {
            crate::metadata_view::metadata_window(self, ui, index);
        }
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        crate::clear_color_for(visuals)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use videoduplicate::probe::EntryKind;
    use videoduplicate::quality::QualityCriterion;

    fn entry(path: &str, size: u64) -> ScannedEntry {
        ScannedEntry {
            path: PathBuf::from(path),
            kind: EntryKind::Video,
            duration: 10.0,
            samples: Vec::new(),
            too_dark: false,
            audio_fingerprint: None,
            size,
            mtime: 1,
            width: None,
            height: None,
            bitrate: None,
            codec: None,
            fps: None,
        }
    }

    #[test]
    fn keeper_memo_reuses_until_invalidated_or_criteria_change() {
        let criteria = QualityCriteria::default();
        let mut memo = KeeperMemo::default();
        assert!(!memo.is_valid(&criteria), "nothing cached yet");
        assert!(memo.effective().is_empty());

        memo.store(
            criteria.clone(),
            vec![Some(PathBuf::from("a"))],
            vec![Some(0)],
        );
        assert!(memo.is_valid(&criteria));
        // Same generation and criteria: the stored values are reused.
        assert_eq!(memo.effective(), &[Some(PathBuf::from("a"))]);
        assert_eq!(memo.best(), &[Some(0)]);

        // A keeper/group/entry change invalidates through the generation.
        memo.invalidate();
        assert!(!memo.is_valid(&criteria));

        memo.store(criteria.clone(), vec![None], vec![None]);
        // A quality settings change invalidates without an explicit bump.
        let changed = QualityCriteria {
            disabled: vec![QualityCriterion::Resolution],
            ..criteria.clone()
        };
        assert!(!memo.is_valid(&changed));
        assert!(memo.is_valid(&criteria));
    }

    #[test]
    fn resolve_keepers_uses_entry_facts_and_explicit_keepers() {
        let mut low = entry("low.mp4", 10);
        low.width = Some(640);
        low.height = Some(480);
        let mut high = entry("high.mp4", 20);
        high.width = Some(1920);
        high.height = Some(1080);
        let entries = vec![low, high];
        let by_path = entries_by_path(&entries);
        let groups = vec![NearDuplicateGroup {
            paths: vec![PathBuf::from("low.mp4"), PathBuf::from("high.mp4")],
            difference: 0.1,
        }];
        let criteria = QualityCriteria::default();

        let (effective, best) =
            resolve_keepers(&groups, &HashMap::new(), &by_path, &criteria);
        assert_eq!(effective, vec![Some(PathBuf::from("high.mp4"))]);
        assert_eq!(best, vec![Some(1)]);

        // An explicit keeper overrides the quality pick.
        let keepers = HashMap::from([(0, PathBuf::from("low.mp4"))]);
        let (effective, _) = resolve_keepers(&groups, &keepers, &by_path, &criteria);
        assert_eq!(effective, vec![Some(PathBuf::from("low.mp4"))]);
    }

    #[test]
    fn thumbnail_lru_keeps_the_most_recent_paths() {
        let mut order = Vec::new();
        assert!(touch_thumbnail_lru(&mut order, Path::new("a"), 2).is_empty());
        assert!(touch_thumbnail_lru(&mut order, Path::new("b"), 2).is_empty());
        // Touching a makes it newer than b.
        assert!(touch_thumbnail_lru(&mut order, Path::new("a"), 2).is_empty());
        assert_eq!(order, vec![PathBuf::from("b"), PathBuf::from("a")]);
        // A third path evicts the least recently used one.
        assert_eq!(
            touch_thumbnail_lru(&mut order, Path::new("c"), 2),
            vec![PathBuf::from("b")]
        );
        assert_eq!(order, vec![PathBuf::from("a"), PathBuf::from("c")]);
    }

    #[test]
    fn thumbnail_lru_of_zero_limit_evicts_the_new_path_too() {
        let mut order = vec![PathBuf::from("a")];
        assert_eq!(
            touch_thumbnail_lru(&mut order, Path::new("b"), 0),
            vec![PathBuf::from("a"), PathBuf::from("b")]
        );
        assert!(order.is_empty());
    }

    #[test]
    fn missing_entry_reports_a_preview_failure_reason() {
        let entries = vec![entry("a.mp4", 7)];
        assert_eq!(
            thumbnail_entry(&entries, Path::new("a.mp4")).map(|entry| entry.size),
            Ok(7)
        );
        assert_eq!(
            thumbnail_entry(&entries, Path::new("gone.mp4")).unwrap_err(),
            MISSING_ENTRY_REASON
        );
        assert!(MISSING_ENTRY_REASON.contains("rescan"));
    }
}
