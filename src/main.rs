use std::collections::{HashMap, HashSet};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use videoduplicate::actions::{
    execute, execute_in_roots, plan, plan_from_report, prune_selection, FileAction, PlannedAction,
};
use videoduplicate::cache::Cache;
use videoduplicate::config::{parse_date_millis, Config, FingerprintKind, HashKind, ScaleFilter};
use videoduplicate::exact::{find_duplicates_with, full_hash, full_hash_with, range_hash};
use videoduplicate::group::{filter_ignored_groups, group_ignored};
use videoduplicate::lint::{lint, LintConfig, LintKind};
use videoduplicate::replication::replication_report;
use videoduplicate::report::{ReportData, ReportFormat};
use videoduplicate::sample::CliFfmpeg;
use videoduplicate::scan::{
    against_db_groups_with_stats, compare_entries_with_ai, find_partial_clips, mtime_millis,
    pair_matches_constraints, read_path_list, scan_roots_with_control, AiEmbeddings,
    NearDuplicateGroup, RootIndexer, ScanControl, ScanProgress, ScannedEntry, TerminalProgress,
};
use videoduplicate::selection::{is_under, pair_allowed_by_folder_state, select_all_but_keeper};
use videoduplicate::session::SessionData;

/// Note printed before a PDQ scan: PDQ groups on its own hashes, so the AI
/// similarity pass cannot run alongside it.
fn ai_not_used_note(config: &Config) -> Option<&'static str> {
    if config.fingerprint == FingerprintKind::PDQ && config.enable_ai_similarity {
        Some("AI similarity is not used with the PDQ fingerprint")
    } else {
        None
    }
}

/// Parses a comma-separated list of u32 values; blank items are ignored.
fn parse_u32_list(value: &str) -> Result<Vec<u32>, String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            part.parse::<u32>()
                .map_err(|_| format!("invalid number: {part}"))
        })
        .collect()
}

/// Comparison-grid sides the CLI accepts: the same 8/16/32 grid the GUI
/// offers and [`Config::effective_comparison_side`] clamps to.
fn parse_comparison_side(value: &str) -> Option<usize> {
    match value {
        "8" => Some(8),
        "16" => Some(16),
        "32" => Some(32),
        _ => None,
    }
}

/// Parses an action word: `quarantine`, `trash`, `delete`, `rename`,
/// `move-to:<dir>` or `copy-to:<dir>`. `--action` and the `apply` subcommand
/// share it.
fn parse_action(value: &str) -> Option<FileAction> {
    match value {
        "quarantine" => Some(FileAction::MoveToQuarantine),
        "trash" => Some(FileAction::Trash),
        "delete" => Some(FileAction::Delete),
        "rename" => Some(FileAction::Rename),
        _ => value
            .strip_prefix("move-to:")
            .filter(|dir| !dir.is_empty())
            .map(|dir| FileAction::MoveTo(PathBuf::from(dir)))
            .or_else(|| {
                value
                    .strip_prefix("copy-to:")
                    .filter(|dir| !dir.is_empty())
                    .map(|dir| FileAction::CopyTo(PathBuf::from(dir)))
            }),
    }
}

fn action_label(action: &FileAction) -> &'static str {
    match action {
        FileAction::MoveToQuarantine => "quarantine",
        FileAction::MoveTo(_) => "move-to",
        FileAction::CopyTo(_) => "copy-to",
        FileAction::Rename => "rename",
        FileAction::Trash => "trash",
        FileAction::Delete => "delete",
    }
}

/// One line of the planned-action listing; a move or copy also shows its
/// destination.
fn planned_action_line(planned: &PlannedAction) -> String {
    match &planned.action {
        FileAction::MoveTo(destination) | FileAction::CopyTo(destination) => format!(
            "  {:<10} {} -> {}  ({})",
            action_label(&planned.action),
            planned.path.display(),
            destination.display(),
            format_bytes(planned.size)
        ),
        _ => format!(
            "  {:<10} {}  ({})",
            action_label(&planned.action),
            planned.path.display(),
            format_bytes(planned.size)
        ),
    }
}

/// Ignored groups from the `--db` cache. A missing database file means none;
/// it is not created here. An existing database that cannot be read is an
/// error, so `apply` never silently ignores its ignore list.
fn load_ignored_groups(db: &std::path::Path) -> Result<Vec<Vec<String>>, String> {
    if !db.exists() {
        return Ok(Vec::new());
    }
    let cache = Cache::open(db).map_err(|err| format!("cannot open cache: {err}"))?;
    cache
        .ignored_groups()
        .map_err(|err| format!("cannot read ignored groups: {err}"))
}

/// Order of the near-duplicate group listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GroupSort {
    Group,
    Size,
    Time,
    Name,
}

/// Windows paths compare case-insensitively; elsewhere keep the exact text.
fn path_sort_key(path: &std::path::Path) -> String {
    #[cfg(windows)]
    {
        path.to_string_lossy().to_lowercase()
    }
    #[cfg(not(windows))]
    {
        path.to_string_lossy().into_owned()
    }
}

/// Sorts groups for display: by total size, latest mtime, first path, or the
/// original order. `reverse` flips the comparison (and the original order for
/// the default sort); paths missing from `facts` count as `(0, 0)`.
fn ordered_groups(
    groups: &mut [NearDuplicateGroup],
    sort: GroupSort,
    reverse: bool,
    facts: &HashMap<PathBuf, (u64, i64)>,
) {
    let fact = |path: &PathBuf| facts.get(path).copied().unwrap_or((0, 0));
    groups.sort_by(|a, b| {
        let order = match sort {
            GroupSort::Group => std::cmp::Ordering::Equal,
            GroupSort::Size => {
                let total = |group: &NearDuplicateGroup| {
                    group.paths.iter().map(|path| fact(path).0).sum::<u64>()
                };
                total(a).cmp(&total(b))
            }
            GroupSort::Time => {
                let latest = |group: &NearDuplicateGroup| {
                    group.paths.iter().map(|path| fact(path).1).max().unwrap_or(0)
                };
                latest(a).cmp(&latest(b))
            }
            GroupSort::Name => a
                .paths
                .first()
                .map(|path| path_sort_key(path))
                .cmp(&b.paths.first().map(|path| path_sort_key(path))),
        };
        if reverse { order.reverse() } else { order }
    });
    // The Group comparator is always Equal, so reverse the original order.
    if sort == GroupSort::Group && reverse {
        groups.reverse();
    }
}

/// Lines for one group's files; the caller prints the group header. The lines
/// carry no indent so `one_line` stays a clean tab-separated record.
/// `omit_first` hides the first member; `one_line` joins the rest on one line,
/// escaping tabs, newlines and backslashes.
fn group_lines(
    group: &NearDuplicateGroup,
    _index: usize,
    omit_first: bool,
    one_line: bool,
) -> Vec<String> {
    let skip = if omit_first { 1.min(group.paths.len()) } else { 0 };
    let paths = &group.paths[skip..];
    if one_line {
        if paths.is_empty() {
            return Vec::new();
        }
        let line = paths
            .iter()
            .map(|path| {
                path.display()
                    .to_string()
                    .replace('\\', "\\\\")
                    .replace('\t', "\\t")
                    .replace('\n', "\\n")
            })
            .collect::<Vec<_>>()
            .join("\t");
        vec![line]
    } else {
        paths.iter().map(|path| path.display().to_string()).collect()
    }
}

/// Human-readable byte size, e.g. `1.5 MiB`.
fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "KiB", "MiB", "GiB", "TiB"];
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

/// Progress writer for a scanning pass: draws on stderr only when it is a
/// terminal, so piped output stays clean. Shared through a mutex because the
/// scan callback must be `Sync` and runs on worker threads.
fn terminal_progress() -> std::sync::Mutex<TerminalProgress> {
    std::sync::Mutex::new(TerminalProgress::new(std::io::stderr().is_terminal()))
}

/// Loads the ONNX embedder shared by both AI passes, honoring
/// `Config.ai_model_spec`. A load failure is printed once and returns `None`.
#[cfg(feature = "onnx")]
fn load_ai_embedder(
    ai_model: &std::path::Path,
    config: &Config,
) -> Option<videoduplicate::ai_onnx::OnnxEmbedder> {
    match videoduplicate::ai_onnx::OnnxEmbedder::with_spec(ai_model, &config.ai_model_spec) {
        Ok(embedder) => Some(embedder),
        Err(err) => {
            eprintln!("Cannot load AI model {}: {err:#}", ai_model.display());
            None
        }
    }
}

/// Runs the whole-video AI embedding pass, reusing cached embeddings.
/// Prints (but does not fail on) per-file errors; `None` means no AI pairs.
#[cfg(feature = "onnx")]
fn embed_ai_embeddings(
    embedder: &mut videoduplicate::ai_onnx::OnnxEmbedder,
    entries: &[ScannedEntry],
    config: &Config,
    cache: &mut Cache,
    source: &CliFfmpeg,
) -> Option<AiEmbeddings> {
    match videoduplicate::scan::embed_ai_frames(entries, config, cache, source, embedder) {
        Ok((embeddings, errors)) => {
            for (path, error) in &errors {
                eprintln!(
                    "warning: AI embedding skipped {}: {error}",
                    path.display()
                );
            }
            Some(embeddings)
        }
        Err(err) => {
            eprintln!("AI embedding pass failed: {err:#}");
            None
        }
    }
}

/// Without the `onnx` feature `--ai-similarity` is warned about and ignored,
/// so the pass is never requested.
#[cfg(not(feature = "onnx"))]
fn embed_ai_embeddings(
    _ai_model: &std::path::Path,
    _entries: &[ScannedEntry],
    _config: &Config,
    _cache: &mut Cache,
    _source: &CliFfmpeg,
) -> Option<AiEmbeddings> {
    None
}

/// Minimal static completion script for a shell; `None` for unknown shells.
fn completion_script(shell: &str) -> Option<&'static str> {
    match shell {
        "bash" => Some(
            "complete -W \"exact scan compare find prune music names dirs lint pdq cache apply eval show-session equal hash complete\" videoduplicate",
        ),
        "zsh" => Some(
            "_videoduplicate() { compadd exact scan compare find prune music names dirs lint pdq cache apply eval show-session equal hash complete; }\ncompdef _videoduplicate videoduplicate",
        ),
        "powershell" => Some(
            "Register-ArgumentCompleter -Native -CommandName videoduplicate -ScriptBlock {\n    param($wordToComplete)\n    'exact','scan','compare','find','prune','music','names','dirs','lint','pdq','cache','apply','eval','show-session','equal','hash','complete' | Where-Object { $_ -like \"$wordToComplete*\" }\n}",
        ),
        _ => None,
    }
}

/// Exit code for `equal`: 0 when both files are byte-identical, 1 when they
/// differ or either cannot be read. Different sizes short-circuit the hash.
fn equal_code(a: &Path, b: &Path) -> u8 {
    match (std::fs::metadata(a), std::fs::metadata(b)) {
        (Ok(a_meta), Ok(b_meta)) if a_meta.len() != b_meta.len() => return 1,
        (Ok(_), Ok(_)) => {}
        _ => return 1,
    }
    match (full_hash(a), full_hash(b)) {
        (Ok(a_hash), Ok(b_hash)) if a_hash == b_hash => 0,
        _ => 1,
    }
}

/// Epoch milliseconds of a file's last modification; `None` when the file
/// (or its mtime) cannot be read.
fn stamp_millis(path: &Path) -> Option<i64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|elapsed| elapsed.as_millis() as i64)
}

/// Creates the stamp file, moving its mtime to now. Truncating an already
/// empty file does not move its mtime on Windows, so an existing stamp is
/// removed and recreated instead.
fn touch_stamp(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(err),
        _ => {}
    }
    std::fs::write(path, b"")
}

/// Moves the stamp forward after a pass. A pass that skipped files or a root
/// keeps the old stamp (with a warning), so the next run rescans them. A
/// failed touch is a warning, not a scan failure: the next run just rescans
/// more files.
fn advance_stamp(stamp: Option<&Path>, complete: bool) {
    let Some(path) = stamp else { return };
    if !complete {
        eprintln!(
            "warning: scan skipped files or roots; keeping the stamp {}",
            path.display()
        );
        return;
    }
    if let Err(err) = touch_stamp(path) {
        eprintln!("warning: cannot update stamp {}: {err}", path.display());
    }
}

/// A stamp only moves after a pass that saw every root and skipped nothing:
/// otherwise files under a temporarily missing root would be filtered out of
/// every later run. A permanently unreadable file forces a full rescan next
/// time, which fails safe.
fn pass_was_complete(roots: &[PathBuf], errors: &[(PathBuf, String)]) -> bool {
    roots.iter().all(|root| root.exists()) && errors.is_empty()
}

fn usage() -> ! {
    eprintln!(
        "usage: videoduplicate <exact|scan|compare|find|prune|music|names|dirs|lint|eval> <folder> [more folders: find, scan, prune] [options]\n\
         \n\
         commands:\n\
           exact    byte-identical duplicates only\n\
           scan     probe + sample media and fill the cache\n\
           compare  group cached entries by similarity\n\
           find     scan, then compare\n\
           prune    scan, compare, then pick group by group what to quarantine\n\
           music    duplicate detection for music files (tags, optional audio content)\n\
           names    fuzzy file-name duplicates (name similarity + size tolerance)\n\
           dirs     duplicate folder trees (bottom-up digest of every file)\n\
           lint     filesystem hygiene: broken symlinks, empty files/dirs, non-stripped binaries, bad uid/gid\n\
           eval     score a saved JSON report against ground-truth groups\n\
           equal    byte-compare two files (exit 0 when identical, 1 otherwise)\n\
           hash     print the full content hash of one file, or a byte range with --offset/--length\n\
           complete print a shell completion script (bash, zsh or powershell)\n\
         \n\
         options:\n\
           --all-files        exact mode: compare every file, not only videos\n\
           --paranoid         byte-compare files that share a hash before grouping\n\
           --same-permissions exact mode: only group files with equal permissions\n\
           --hash <name>      hash algorithm for exact mode and the hash command: blake3 or sha256 (default: blake3)\n\
           --prehash-bytes <n>  exact mode: bytes hashed from each end by the first stage (default: 4096)\n\
           --midhash-bytes <n>  exact mode: bytes hashed from the start by the middle stage (default: 65536)\n\
           --skip-content-hash  exact mode: trust the staged hashes and skip the full content hash (dangerous)\n\
           --progressive      exact mode: hash 1 MiB then 16 MiB prefixes before the full hash\n\
           --db <path>        cache database (default: videoduplicate.db)\n\
           --percent <n>      similarity threshold (default: 96; music: tag threshold, default 85)\n\
           --thumbnails <n>   samples per video (default: 1)\n\
           --sample-start <0..1>  first relative position sampled per video (default: 0)\n\
           --sample-end <0..1>    last relative position sampled per video (default: 1)\n\
           --phash            compare by perceptual hash instead of grayscale\n\
           --combined         accept grayscale OR perceptual hash matches\n\
           --scale-filter <name>  downscale filter for grayscale comparison: box, nearest or triangle (default: box)\n\
           --comparison-side <n>  side of the square grayscale comparison grid: 8, 16 or 32 (default: 32)\n\
           --crop-borders     crop uniform borders before the grayscale comparison\n\
           --no-images        skip image files\n\
           --partial          enable partial-clip detection (audio fingerprint)\n\
           --check-broken     fully decode every file and report broken media\n\
           --no-visual-confirm  skip visual confirmation of partial clips\n\
           --against-db       match the scanned files against every cached entry\n\
           --ai-partial       enable AI dense partial detection (needs --features onnx)\n\
           --ai-similarity    add whole-video AI similarity to grouping (needs --features onnx)\n\
           --ai-model <path>  ONNX model (default: models/dinov2-small-int8.onnx)\n\
           --content          music mode: compare audio content as well as tags\n\
           --save-session <path>  write the results as a restorable JSON session\n\
           --keep <n>         report over/under-replicated groups at n copies\n\
           --action <kind>    act on exact duplicates: quarantine, trash, delete, move-to:<dir>, copy-to:<dir> or rename\n\
           --apply            run the planned actions (default: dry run)\n\
           --report-json <path>  write the results as a JSON report\n\
           --report-csv <path>   write the near-duplicate groups as a CSV report\n\
           --report <path>       write the results as a report\n\
           --truth <path>        eval: ground-truth groups (JSON array of path arrays)\n\
           --k <n>               eval: nDCG cutoff (default: 10)\n\
           --format <name>       report format: text, json, csv, fdupes, summary (default: text)\n\
           --sort <key>          order near-duplicate groups: group, size, time, name (default: group)\n\
           --reverse             reverse the group order\n\
           --omit-first          hide the first file of each group\n\
           --one-line            print each group as one tab-separated line\n\
           --exclude <pattern>   drop matching paths (gitignore-style, repeatable)\n\
           --include <pattern>   keep only matching files (gitignore-style, repeatable)\n\
           --min-size <bytes>  drop files smaller than this\n\
           --max-size <bytes>  drop files larger than this\n\
           --max-depth <n>     do not descend deeper than n levels\n\
           --follow-links     follow symbolic links during the walk\n\
           --include-symlinks keep symlinked files (directory links need --follow-links)\n\
           --exclude-hidden-files  drop hidden dot-files from the walk\n\
           --isolate-roots    only group files under the same scan root\n\
           --same-name        only group pairs with the same file name\n\
           --different-name   only group pairs with different file names\n\
           --same-dirname     only group pairs from the same folder\n\
           --name-fuzzy       names mode: match plural and typo token forms\n\
           --name-ordered     names mode: also score token order\n\
           --mtime-window <seconds>  only group pairs modified within this many seconds\n\
           --require-same-dimensions  only group pairs with the same width and height\n\
           --same-capture-date  only group pairs captured on the same day\n\
           --one-file-system  stay on the root's file system\n\
           --stamp <file>     incremental scan: keep files newer than the stamp file, then update it\n\
           --modified-after <YYYY-MM-DD>   keep files modified on or after that UTC date\n\
           --modified-before <YYYY-MM-DD>  keep files modified on or before that UTC date\n\
           --extensions <a,b>  only keep these extensions\n\
           --exclude-extensions <a,b>  drop these extensions\n\
           --skip-unreadable  report unreadable files instead of failing on them\n\
           --skip-readonly    drop read-only files\n\
           --allowed-uids <a,b>  keep only files owned by these user ids (Unix)\n\
           --allowed-gids <a,b>  keep only files owned by these group ids (Unix)\n\
           --files-from <path|->  add the listed files/folders as roots (- reads stdin)\n\
           --originals <folder>  folder of original copies to protect (repeatable)\n\
         \n\
         videoduplicate show-session <file.json>   print a saved session\n\
         videoduplicate eval <report.json> --truth <truth.json> [--k <n>]   score a report\n\
         videoduplicate apply <report.json> <quarantine|trash|delete|move-to:<dir>|copy-to:<dir>|rename> [--apply] [--originals <folder>]   act on a saved report (default: dry run; groups ignored in --db are skipped)\n\
         videoduplicate prune <folder> [more folders] [--partial] [--apply]   pick near-duplicates to quarantine (default: show the plan)\n\
         videoduplicate pdq <folder>               near-duplicates via 256-bit PDQ hashes (not cached)\n\
         videoduplicate music <folder> [--content] [--percent N]   duplicates among music files\n\
         videoduplicate equal <a> <b>              exit 0 when the files are identical, 1 otherwise\n\
         videoduplicate hash <file> [--offset <n>] [--length <n>]   print the full hash, or the hash of a byte range, of one file\n\
         videoduplicate complete <bash|zsh|powershell>   print a shell completion script\n\
         videoduplicate cache <prune|clear|vacuum|tombstone|list|search|ignored|ignored-groups> [--db <path>]   maintain the cache database\n\
          \n\
          cache tombstone [--clear]        mark cache rows whose file is gone, or clear the marks\n\
          cache list [--json] [--limit N]  list cached files\n\
          cache search <text>             cached files whose path contains text\n\
          cache ignored <list|clear>      show or clear the ignored duplicate pairs\n\
          cache ignored-groups <list|clear|prune>  show, clear or prune ignored duplicate groups"
    );
    std::process::exit(2);
}

/// Roots a command runs on: the positional folders plus the `--files-from`
/// entries. `find`, `scan` and `prune` take more than one positional folder;
/// `cache` takes subcommand words and `apply` a report plus an action as extra
/// positionals. Files-from roots join them for every command.
fn build_roots(
    positionals: &[PathBuf],
    files_from: Vec<PathBuf>,
    command: &str,
) -> Result<Vec<PathBuf>, String> {
    if !matches!(command, "find" | "scan" | "prune" | "cache" | "apply" | "equal")
        && positionals.len() > 1
    {
        return Err(
            "only find, scan, prune, cache, apply and equal accept more than one root".to_string(),
        );
    }
    Ok(positionals.iter().cloned().chain(files_from).collect())
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_else(|| usage());

    let mut db = PathBuf::from("videoduplicate.db");
    let mut ai_model = PathBuf::from("models/dinov2-small-int8.onnx");
    let mut save_session: Option<PathBuf> = None;
    let mut keep: Option<usize> = None;
    let mut action: Option<FileAction> = None;
    let mut apply = false;
    let mut report_json: Option<PathBuf> = None;
    let mut report_csv: Option<PathBuf> = None;
    let mut report: Option<PathBuf> = None;
    let mut truth: Option<PathBuf> = None;
    let mut ndcg_k: Option<usize> = None;
    let mut report_format = ReportFormat::Text;
    let mut sort = GroupSort::Group;
    let mut reverse = false;
    let mut omit_first = false;
    let mut one_line = false;
    let mut json = false;
    let mut limit: Option<usize> = None;
    let mut clear = false;
    let mut against_db = false;
    let mut stamp: Option<PathBuf> = None;
    let mut hash_offset: Option<u64> = None;
    let mut hash_length: Option<u64> = None;
    let mut positionals: Vec<PathBuf> = Vec::new();
    let mut files_from_roots: Vec<PathBuf> = Vec::new();
    let mut config = Config::default();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--db" => db = args.next().unwrap_or_else(|| usage()).into(),
            "--percent" => {
                let value: f32 = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or_else(|| usage());
                if command == "music" {
                    // `--percent` in music mode overrides the tag threshold only.
                    config.music_tag_threshold = value / 100.0;
                } else {
                    config.percent = value;
                }
            }
            "--thumbnails" => {
                config.thumbnail_count = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--sample-start" => {
                config.sample_position_start = args
                    .next()
                    .and_then(|value| value.parse::<f32>().ok())
                    .filter(|value| value.is_finite())
                    .unwrap_or_else(|| usage())
            }
            "--sample-end" => {
                config.sample_position_end = args
                    .next()
                    .and_then(|value| value.parse::<f32>().ok())
                    .filter(|value| value.is_finite())
                    .unwrap_or_else(|| usage())
            }
            "--phash" => config.use_phashing = true,
            "--combined" => config.combine_grayscale_and_phash = true,
            "--scale-filter" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.scale_filter = match value.as_str() {
                    "box" => ScaleFilter::Box,
                    "nearest" => ScaleFilter::Nearest,
                    "triangle" => ScaleFilter::Triangle,
                    _ => {
                        eprintln!("unknown scale filter: {value}");
                        usage()
                    }
                };
            }
            "--comparison-side" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.comparison_side = parse_comparison_side(&value).unwrap_or_else(|| {
                    eprintln!("unsupported comparison side: {value} (use 8, 16 or 32)");
                    usage()
                });
            }
            "--crop-borders" => config.crop_borders = true,
            "--no-images" => config.include_images = false,
            "--partial" => config.enable_partial_clip_detection = true,
            "--check-broken" => config.verify_media_decode = true,
            "--no-visual-confirm" => config.partial_clip_require_visual_match = false,
            "--ai-partial" => config.enable_ai_partial_detection = true,
            "--ai-similarity" => config.enable_ai_similarity = true,
            "--content" => config.music_compare_content = true,
            "--ai-model" => ai_model = args.next().unwrap_or_else(|| usage()).into(),
            "--save-session" => save_session = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--keep" => {
                keep = Some(
                    args.next()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or_else(|| usage()),
                )
            }
            "--action" => {
                let value = args.next().unwrap_or_else(|| usage());
                action = Some(parse_action(&value).unwrap_or_else(|| {
                    eprintln!("unknown action: {value}");
                    usage()
                }));
            }
            "--apply" => apply = true,
            "--all-files" => config.exact_include_all_files = true,
            "--paranoid" => config.paranoid = true,
            "--same-permissions" => config.same_permissions = true,
            "--hash" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.exact_hash = match value.as_str() {
                    "blake3" => HashKind::Blake3,
                    "sha256" => HashKind::Sha256,
                    _ => {
                        eprintln!("unknown hash: {value}");
                        usage()
                    }
                };
            }
            "--prehash-bytes" => {
                config.prehash_bytes = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--midhash-bytes" => {
                config.midhash_bytes = args
                    .next()
                    .and_then(|value| value.parse().ok())
                    .unwrap_or_else(|| usage())
            }
            "--skip-content-hash" => config.skip_content_hash = true,
            "--progressive" => config.progressive_hash = true,
            "--offset" => {
                hash_offset = Some(
                    args.next()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or_else(|| usage()),
                )
            }
            "--length" => {
                hash_length = Some(
                    args.next()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or_else(|| usage()),
                )
            }
            "--report-json" => report_json = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--report-csv" => report_csv = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--report" => report = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--truth" => truth = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--k" => {
                ndcg_k = Some(
                    args.next()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or_else(|| usage()),
                )
            }
            "--format" => {
                let value = args.next().unwrap_or_else(|| usage());
                report_format = ReportFormat::parse(&value).unwrap_or_else(|| {
                    eprintln!("unknown report format: {value}");
                    usage()
                });
            }
            "--sort" => {
                let value = args.next().unwrap_or_else(|| usage());
                sort = match value.as_str() {
                    "group" => GroupSort::Group,
                    "size" => GroupSort::Size,
                    "time" => GroupSort::Time,
                    "name" => GroupSort::Name,
                    _ => {
                        eprintln!("unknown sort key: {value}");
                        usage()
                    }
                };
            }
            "--reverse" => reverse = true,
            "--omit-first" => omit_first = true,
            "--one-line" => one_line = true,
            "--json" => json = true,
            "--limit" => {
                limit = Some(
                    args.next()
                        .and_then(|value| value.parse().ok())
                        .unwrap_or_else(|| usage()),
                )
            }
            "--clear" => clear = true,
            "--against-db" => against_db = true,
            "--exclude" => config
                .excluded_patterns
                .push(args.next().unwrap_or_else(|| usage())),
            "--include" => config
                .included_patterns
                .push(args.next().unwrap_or_else(|| usage())),
            "--min-size" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.min_file_size = Some(value.parse::<u64>().unwrap_or_else(|_| {
                    eprintln!("invalid size: {value}");
                    usage()
                }));
            }
            "--max-size" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.max_file_size = Some(value.parse::<u64>().unwrap_or_else(|_| {
                    eprintln!("invalid size: {value}");
                    usage()
                }));
            }
            "--max-depth" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.max_depth = Some(value.parse::<usize>().unwrap_or_else(|_| {
                    eprintln!("invalid depth: {value}");
                    usage()
                }));
            }
            "--follow-links" => config.follow_symlinks = true,
            "--include-symlinks" => config.include_symlinks = true,
            "--exclude-hidden-files" => config.exclude_hidden_files = true,
            "--isolate-roots" => config.isolate_roots = true,
            "--same-name" => config.pair_same_name = true,
            "--different-name" => config.pair_different_name = true,
            "--name-fuzzy" => config.name_fuzzy_tokens = true,
            "--name-ordered" => config.name_ordered = true,
            "--same-dirname" => config.pair_same_dirname = true,
            "--mtime-window" => {
                let value = args.next().unwrap_or_else(|| usage());
                let seconds = value.parse::<i64>().unwrap_or_else(|_| {
                    eprintln!("invalid seconds: {value}");
                    usage()
                });
                config.pair_mtime_window_millis = Some(seconds.max(0).saturating_mul(1000));
            }
            "--require-same-dimensions" => config.pair_same_dimensions = true,
            "--same-capture-date" => config.pair_same_capture_date = true,
            "--one-file-system" => config.one_file_system = true,
            "--skip-readonly" => config.skip_readonly = true,
            "--allowed-uids" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.allowed_uids = parse_u32_list(&value).unwrap_or_else(|err| {
                    eprintln!("invalid uid list: {err}");
                    usage()
                });
            }
            "--allowed-gids" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.allowed_gids = parse_u32_list(&value).unwrap_or_else(|err| {
                    eprintln!("invalid gid list: {err}");
                    usage()
                });
            }
            "--modified-after" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.modified_after_millis = Some(parse_date_millis(&value).unwrap_or_else(|| {
                    eprintln!("invalid date: {value} (expected YYYY-MM-DD)");
                    usage()
                }));
            }
            "--stamp" => stamp = Some(args.next().unwrap_or_else(|| usage()).into()),
            "--modified-before" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.modified_before_millis = Some(parse_date_millis(&value).unwrap_or_else(|| {
                    eprintln!("invalid date: {value} (expected YYYY-MM-DD)");
                    usage()
                }));
            }
            "--extensions" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.include_extensions.extend(
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|part| !part.is_empty())
                        .map(str::to_string),
                );
            }
            "--exclude-extensions" => {
                let value = args.next().unwrap_or_else(|| usage());
                config.exclude_extensions.extend(
                    value
                        .split(',')
                        .map(str::trim)
                        .filter(|part| !part.is_empty())
                        .map(str::to_string),
                );
            }
            "--skip-unreadable" => config.skip_unreadable = true,
            "--files-from" => {
                let value = args.next().unwrap_or_else(|| usage());
                let list = if value == "-" {
                    read_path_list(std::io::stdin().lock())
                } else {
                    match std::fs::File::open(&value) {
                        Ok(file) => read_path_list(std::io::BufReader::new(file)),
                        Err(err) => {
                            eprintln!("cannot read {value}: {err}");
                            usage();
                        }
                    }
                };
                files_from_roots.extend(list);
            }
            "--originals" => config
                .originals_folders
                .push(args.next().unwrap_or_else(|| usage()).into()),
            other if other.starts_with("--") => {
                eprintln!("unknown option: {other}");
                usage();
            }
            other => positionals.push(PathBuf::from(other)),
        }
    }

    let roots = match build_roots(&positionals, files_from_roots, &command) {
        Ok(roots) => roots,
        Err(message) => {
            eprintln!("{message}");
            usage();
        }
    };
    let root = roots.first().cloned().unwrap_or_else(|| usage());

    if apply && action.is_none() && command != "apply" && command != "prune" {
        eprintln!("--apply needs --action");
        usage();
    }

    // Without the ONNX runtime the flag can do nothing: warn and ignore it.
    #[cfg(not(feature = "onnx"))]
    if config.enable_ai_similarity {
        eprintln!(
            "warning: --ai-similarity needs a build with --features onnx; ignoring it"
        );
        config.enable_ai_similarity = false;
    }

    // An incremental-scan stamp is a modified-after bound; an explicit
    // --modified-after still applies while the stamp does not exist.
    if let Some(path) = &stamp {
        config.modified_after_millis = stamp_millis(path).or(config.modified_after_millis);
    }

    match command.as_str() {
        "complete" => {
            let shell = root.to_string_lossy();
            match completion_script(&shell) {
                Some(script) => println!("{script}"),
                None => {
                    eprintln!("complete needs a shell: bash, zsh or powershell");
                    usage();
                }
            }
            ExitCode::SUCCESS
        }
        "hash" => {
            let result = match (hash_offset, hash_length) {
                (Some(offset), Some(length)) => {
                    range_hash(&root, offset, length, config.exact_hash)
                }
                (None, None) => full_hash_with(&root, config.exact_hash),
                _ => {
                    eprintln!("hash needs both --offset and --length");
                    usage();
                }
            };
            match result {
                Ok(hash) => {
                    println!("{hash}");
                    ExitCode::SUCCESS
                }
                Err(err) => {
                    eprintln!("Cannot hash {}: {err}", root.display());
                    ExitCode::FAILURE
                }
            }
        }
        "equal" => {
            let other = match positionals.get(1) {
                Some(path) => path.clone(),
                None => {
                    eprintln!("equal needs two files");
                    usage();
                }
            };
            ExitCode::from(equal_code(&root, &other))
        }
        "exact" => {
            if config.skip_content_hash {
                eprintln!(
                    "warning: --skip-content-hash trusts the staged hashes; groups may not be byte-identical"
                );
            }
            let groups = match find_duplicates_with(&root, &config) {
                Ok(groups) => groups,
                Err(err) => {
                    eprintln!("Error scanning {}: {err}", root.display());
                    return ExitCode::FAILURE;
                }
            };
            if groups.is_empty() {
                println!("No exact duplicates found in {}", root.display());
            } else if action.is_none() {
                println!("{} exact duplicate group(s) in {}:", groups.len(), root.display());
                for group in &groups {
                    println!("\n[{}]", &group.hash[..12]);
                    for file in &group.files {
                        println!("  {}", file.display());
                    }
                }
            }
            if let Some(action) = action {
                // Exact groups have no keeper: `plan` protects each group's
                // first (sorted) path, so the selection is every other member.
                let near_groups: Vec<NearDuplicateGroup> = groups
                    .iter()
                    .map(|group| {
                        let mut paths = group.files.clone();
                        paths.sort();
                        NearDuplicateGroup { paths, difference: 0.0 }
                    })
                    .collect();
                let selected = select_all_but_keeper(&near_groups);
                // The facts used to re-verify a destructive action come from
                // the files on disk right now.
                let mut facts: HashMap<PathBuf, (u64, i64)> = HashMap::new();
                for path in &selected {
                    match std::fs::metadata(path) {
                        Ok(meta) => {
                            facts.insert(path.clone(), (meta.len(), mtime_millis(&meta)));
                        }
                        Err(err) => eprintln!("warning: cannot read {}: {err}", path.display()),
                    }
                }
                let action_plan = plan(
                    &near_groups,
                    &[],
                    &selected,
                    action,
                    &facts,
                    &config.originals_folders,
                );
                if action_plan.actions.is_empty() {
                    println!("\nNothing to do.");
                    return ExitCode::SUCCESS;
                }
                if apply {
                    println!("\nRunning {} action(s):", action_plan.actions.len());
                } else {
                    println!("\nPlanned actions (dry run, use --apply to run):");
                }
                for planned in &action_plan.actions {
                    println!("{}", planned_action_line(planned));
                }
                let report = execute(&root, &action_plan, !apply);
                for (path, error) in &report.failed {
                    eprintln!("failed: {}: {error}", path.display());
                }
                if apply {
                    println!(
                        "\n{} action(s) done, {} failed, {} reclaimed",
                        report.done.len(),
                        report.failed.len(),
                        format_bytes(report.reclaimed_bytes)
                    );
                } else {
                    println!(
                        "\nWould reclaim {} across {} file(s)",
                        format_bytes(action_plan.reclaimed_bytes),
                        action_plan.actions.len()
                    );
                }
                if !report.failed.is_empty() {
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        "apply" => {
            let action = match positionals.get(1).and_then(|value| parse_action(&value.to_string_lossy())) {
                Some(action) => action,
                None => {
                    eprintln!(
                        "apply needs an action: quarantine, trash, delete, move-to:<dir>, copy-to:<dir> or rename"
                    );
                    usage();
                }
            };
            let mut saved = match ReportData::read_json(&root) {
                Ok(saved) => saved,
                Err(err) => {
                    eprintln!("Cannot read report {}: {err}", root.display());
                    return ExitCode::FAILURE;
                }
            };
            // Groups the user marked as "not a duplicate" never come back.
            let ignored = match load_ignored_groups(&db) {
                Ok(ignored) => ignored,
                Err(err) => {
                    eprintln!("Cannot read ignored groups from {}: {err}", db.display());
                    return ExitCode::FAILURE;
                }
            };
            saved.groups.retain(|group| {
                let paths: Vec<PathBuf> = group.paths.iter().map(PathBuf::from).collect();
                !group_ignored(&paths, &ignored)
            });
            // Re-verify against the files on disk right now; plan_from_report
            // compares them with the size and mtime saved in the report.
            let mut facts: HashMap<PathBuf, (u64, i64)> = HashMap::new();
            for path in saved.near_groups().iter().flat_map(|group| &group.paths) {
                match std::fs::metadata(path) {
                    Ok(meta) => {
                        facts.insert(path.clone(), (meta.len(), mtime_millis(&meta)));
                    }
                    Err(err) => eprintln!("warning: cannot read {}: {err}", path.display()),
                }
            }
            let action_plan =
                plan_from_report(&saved, action, &facts, &config.originals_folders);
            if action_plan.actions.is_empty() {
                println!("Nothing to do.");
                return ExitCode::SUCCESS;
            }
            // Quarantine needs a root per path: the report's roots, else its
            // single root, else the parent of the first planned path.
            let mut action_roots: Vec<PathBuf> = saved
                .roots
                .iter()
                .filter(|root| !root.is_empty())
                .map(PathBuf::from)
                .collect();
            if action_roots.is_empty() && !saved.root.is_empty() {
                action_roots.push(PathBuf::from(&saved.root));
            }
            if action_roots.is_empty() {
                if let Some(parent) = action_plan.actions[0].path.parent() {
                    if !parent.as_os_str().is_empty() {
                        action_roots.push(parent.to_path_buf());
                    }
                }
            }
            if apply {
                println!("\nRunning {} action(s):", action_plan.actions.len());
            } else {
                println!("\nPlanned actions (dry run, use --apply to run):");
            }
            for planned in &action_plan.actions {
                println!("{}", planned_action_line(planned));
            }
            let outcome = execute_in_roots(&action_roots, &action_plan, !apply);
            for (path, error) in &outcome.failed {
                eprintln!("failed: {}: {error}", path.display());
            }
            if apply {
                println!(
                    "\n{} action(s) done, {} failed, {} reclaimed",
                    outcome.done.len(),
                    outcome.failed.len(),
                    format_bytes(outcome.reclaimed_bytes)
                );
            } else {
                println!(
                    "\nWould reclaim {} across {} file(s)",
                    format_bytes(action_plan.reclaimed_bytes),
                    action_plan.actions.len()
                );
            }
            if !outcome.failed.is_empty() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        "eval" => {
            let truth_path = match truth {
                Some(path) => path,
                None => {
                    eprintln!("eval needs --truth <truth.json>");
                    usage();
                }
            };
            let saved = match ReportData::read_json(&root) {
                Ok(saved) => saved,
                Err(err) => {
                    eprintln!("Cannot read report {}: {err}", root.display());
                    return ExitCode::FAILURE;
                }
            };
            let truth_text = match std::fs::read_to_string(&truth_path) {
                Ok(text) => text,
                Err(err) => {
                    eprintln!("Cannot read truth {}: {err}", truth_path.display());
                    return ExitCode::FAILURE;
                }
            };
            let truth = match videoduplicate::eval::parse_truth(&truth_text) {
                Ok(truth) => truth,
                Err(err) => {
                    eprintln!("Cannot parse truth {}: {err}", truth_path.display());
                    return ExitCode::FAILURE;
                }
            };
            let k = ndcg_k.unwrap_or(10);
            let scores = videoduplicate::eval::evaluate(&saved.near_groups(), &truth, k);
            println!(
                "groups detected: {}, truth: {}",
                scores.detected_groups, scores.truth_groups
            );
            println!("Jaccard: {:.3}", scores.jaccard);
            println!("AP: {:.3}", scores.average_precision);
            println!("nDCG@{k}: {:.3}", scores.ndcg_at_k);
            println!("Precision: {:.3}", scores.pairs.precision());
            println!("Recall: {:.3}", scores.pairs.recall());
            println!("F1: {:.3}", scores.pairs.f1());
            ExitCode::SUCCESS
        }
        "show-session" => {
            match SessionData::load(&root) {
                Ok(session) => {
                    println!(
                        "Session for {} ({} entries, {} groups)",
                        session.root,
                        session.entries.len(),
                        session.groups.len()
                    );
                    for (index, group) in session.groups().iter().enumerate() {
                        println!(
                            "\n[group {}] difference {:.2}%",
                            index + 1,
                            group.difference * 100.0
                        );
                        for path in &group.paths {
                            println!("  {}", path.display());
                        }
                    }
                }
                Err(err) => {
                    eprintln!("Cannot load session {}: {err}", root.display());
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        "pdq" => {
            // The pdq command compares PDQ hashes, whatever the config says;
            // the note helper keys off the fingerprint.
            config.fingerprint = FingerprintKind::PDQ;
            if let Some(note) = ai_not_used_note(&config) {
                println!("{note}");
            }
            let source = CliFfmpeg::default();
            let mut cache = match Cache::open(&db) {
                Ok(cache) => cache,
                Err(err) => {
                    eprintln!("Cannot open cache {}: {err}", db.display());
                    return ExitCode::FAILURE;
                }
            };
            let progress = terminal_progress();
            let on_progress = |report: ScanProgress| progress.lock().unwrap().update(report);
            let control = ScanControl {
                cancel: None,
                pause: None,
                on_progress: Some(&on_progress),
            };
            let complete;
            match videoduplicate::pdq_scan::scan_pdq_collect_with_control(
                &root,
                &config,
                &mut cache,
                &source,
                &control,
            ) {
                Ok(outcome) => {
                    for (path, message) in &outcome.errors {
                        eprintln!("warning: PDQ scan skipped {}: {message}", path.display());
                    }
                    complete = pass_was_complete(std::slice::from_ref(&root), &outcome.errors);
                    let entries = outcome.entries;
                    let groups = videoduplicate::pdq_scan::compare_pdq_entries(&entries, &config);
                    println!("{} media file(s) analyzed with PDQ", entries.len());
                    if groups.is_empty() {
                        println!("No PDQ near-duplicates found in {}", root.display());
                    } else {
                        println!(
                            "{} PDQ near-duplicate group(s) in {}:",
                            groups.len(),
                            root.display()
                        );
                        for (index, group) in groups.iter().enumerate() {
                            println!(
                                "\n[group {}] best difference {:.2}%",
                                index + 1,
                                group.difference * 100.0
                            );
                            for path in &group.paths {
                                println!("  {}", path.display());
                            }
                        }
                    }
                }
                Err(err) => {
                    eprintln!("PDQ scan error: {err:#}");
                    return ExitCode::FAILURE;
                }
            }
            // Only a complete pass moves the stamp; failures return above.
            advance_stamp(stamp.as_deref(), complete);
            ExitCode::SUCCESS
        }
        "music" => {
            let mut cache = match Cache::open(&db) {
                Ok(cache) => cache,
                Err(err) => {
                    eprintln!("Cannot open cache {}: {err}", db.display());
                    return ExitCode::FAILURE;
                }
            };
            let source = CliFfmpeg::default();
            match videoduplicate::music::find_music_duplicates(&root, &config, &mut cache, &source)
            {
                Ok(groups) if groups.is_empty() => {
                    println!("No music duplicates found in {}", root.display());
                }
                Ok(groups) => {
                    println!(
                        "{} music duplicate group(s) in {}:",
                        groups.len(),
                        root.display()
                    );
                    for (index, group) in groups.iter().enumerate() {
                        println!("\n[group {}]", index + 1);
                        for path in &group.paths {
                            println!("  {}", path.display());
                        }
                    }
                }
                Err(err) => {
                    eprintln!("Music scan error: {err:#}");
                    return ExitCode::FAILURE;
                }
            }
            ExitCode::SUCCESS
        }
        "names" => {
            let groups = videoduplicate::name::find_name_duplicates(&root, &config);
            if groups.is_empty() {
                println!("No name-similar duplicates found in {}", root.display());
            } else {
                println!(
                    "{} name-similar group(s) in {}:",
                    groups.len(),
                    root.display()
                );
                for (index, group) in groups.iter().enumerate() {
                    println!(
                        "\n[group {}] best similarity {:.1}%",
                        index + 1,
                        group.similarity * 100.0
                    );
                    for path in &group.paths {
                        println!("  {}", path.display());
                    }
                }
            }
            ExitCode::SUCCESS
        }
        "dirs" => {
            let groups = videoduplicate::dirs::folder_digest(&root, &config);
            if groups.is_empty() {
                println!("No duplicate folder trees found in {}", root.display());
            } else {
                println!(
                    "{} duplicate folder group(s) in {}:",
                    groups.len(),
                    root.display()
                );
                for group in &groups {
                    println!("\n[{}]", &group.digest[..12.min(group.digest.len())]);
                    for path in &group.paths {
                        println!("  {}", path.display());
                    }
                }
            }
            ExitCode::SUCCESS
        }
        "lint" => {
            let config = LintConfig::default();
            let items = lint(&root, &config);
            if items.is_empty() {
                println!("No lint issues found in {}", root.display());
            } else {
                println!("{} lint issue(s) in {}:", items.len(), root.display());
                for kind in [
                    LintKind::BrokenSymlink,
                    LintKind::EmptyFile,
                    LintKind::EmptyDir,
                    LintKind::NonStrippedBinary,
                    LintKind::BadUidGid,
                ] {
                    let matching: Vec<_> = items.iter().filter(|item| item.kind == kind).collect();
                    if matching.is_empty() {
                        continue;
                    }
                    println!("\n{} ({}):", kind.label(), matching.len());
                    for item in matching {
                        println!(
                            "  {} - {} ({})",
                            item.path.display(),
                            item.detail,
                            kind.label()
                        );
                    }
                }
            }
            #[cfg(not(unix))]
            if config.non_stripped_binaries || config.bad_uid_gid {
                println!(
                    "\nnote: non-stripped binary and uid/gid checks are unavailable on this platform"
                );
            }
            ExitCode::SUCCESS
        }
        "cache" => {
            let cache = match Cache::open(&db) {
                Ok(cache) => cache,
                Err(err) => {
                    eprintln!("Cannot open cache {}: {err}", db.display());
                    return ExitCode::FAILURE;
                }
            };
            let action = root.to_string_lossy().into_owned();
            let sub = positionals.get(1).map(|arg| arg.to_string_lossy().into_owned());
            let print_entries = |files: &[videoduplicate::cache::CachedFile]| {
                for entry in files {
                    let state = if entry.missing { "missing" } else { "ok" };
                    println!("{state:7} {:>12} {}", entry.size, entry.path);
                }
                println!("{} file(s)", files.len());
            };
            let result = match action.as_str() {
                "prune" => cache.prune_missing().map(|removed| {
                    println!("Removed {removed} stale entries");
                }),
                "clear" => cache.clear().map(|()| println!("Cleared the cache")),
                "vacuum" => cache.vacuum().map(|()| println!("Vacuumed the cache")),
                "tombstone" => {
                    if clear {
                        cache
                            .clear_missing()
                            .map(|restored| println!("Restored {restored} tombstoned entries"))
                    } else {
                        cache.mark_missing().map(|report| {
                            println!(
                                "Marked {} missing, restored {}, {} unreachable",
                                report.marked, report.restored, report.unreachable
                            )
                        })
                    }
                }
                "list" => cache.list_files(limit).map(|files| {
                    if json {
                        let rows: Vec<serde_json::Value> = files
                            .iter()
                            .map(|entry| {
                                serde_json::json!({
                                    "path": entry.path,
                                    "size": entry.size,
                                    "mtime": entry.mtime,
                                    "kind": entry.kind.as_i64(),
                                    "missing": entry.missing,
                                })
                            })
                            .collect();
                        println!("{}", serde_json::Value::Array(rows));
                    } else {
                        print_entries(&files);
                    }
                }),
                "search" => match sub {
                    Some(needle) => cache.search_files(&needle).map(|files| print_entries(&files)),
                    None => {
                        eprintln!("cache search needs a text argument");
                        usage();
                    }
                },
                "ignored" => match sub.as_deref() {
                    Some("list") => cache.ignored_pairs().map(|pairs| {
                        for (a, b) in &pairs {
                            println!("{a}  <->  {b}");
                        }
                        println!("{} ignored pair(s)", pairs.len());
                    }),
                    Some("clear") => cache
                        .clear_ignored_pairs()
                        .map(|()| println!("Cleared the ignore list")),
                    _ => {
                        eprintln!("usage: cache ignored <list|clear>");
                        usage();
                    }
                },
                "ignored-groups" => match sub.as_deref() {
                    Some("list") => cache.ignored_groups().map(|groups| {
                        for paths in &groups {
                            println!("{}", paths.join("  <->  "));
                        }
                        println!("{} ignored group(s)", groups.len());
                    }),
                    Some("clear") => cache
                        .clear_ignored_groups()
                        .map(|()| println!("Cleared the ignored groups")),
                    Some("prune") => cache
                        .prune_ignored_groups()
                        .map(|removed| println!("Removed {removed} ignored group(s)")),
                    _ => {
                        eprintln!("usage: cache ignored-groups <list|clear|prune>");
                        usage();
                    }
                },
                other => {
                    eprintln!("unknown cache command: {other}");
                    usage();
                }
            };
            if let Err(err) = result {
                eprintln!("Cache {action} failed for {}: {err}", db.display());
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        "prune" => {
            let mut cache = match Cache::open(&db) {
                Ok(cache) => cache,
                Err(err) => {
                    eprintln!("Cannot open cache {}: {err}", db.display());
                    return ExitCode::FAILURE;
                }
            };
            let source = CliFfmpeg::default();
            let progress = terminal_progress();
            let on_progress = |report: ScanProgress| progress.lock().unwrap().update(report);
            let control = ScanControl {
                cancel: None,
                pause: None,
                on_progress: Some(&on_progress),
            };
            let outcome = match scan_roots_with_control(&roots, &config, &mut cache, &source, &control) {
                Ok(outcome) => outcome,
                Err(err) => {
                    eprintln!("Error scanning {}: {err:#}", root.display());
                    return ExitCode::FAILURE;
                }
            };
            for (path, error) in &outcome.errors {
                eprintln!("warning: skipped {}: {error}", path.display());
            }
            let ignored: HashSet<(String, String)> = cache
                .ignored_pairs()
                .map(|pairs| pairs.into_iter().collect())
                .unwrap_or_default();
            let root_indexer = RootIndexer::new(&roots);
            let pair_allowed = |a: &std::path::Path, b: &std::path::Path| {
                let a_key = a.to_string_lossy().to_string();
                let b_key = b.to_string_lossy().to_string();
                let key = if a_key <= b_key {
                    (a_key, b_key)
                } else {
                    (b_key, a_key)
                };
                !ignored.contains(&key)
                    && pair_allowed_by_folder_state(
                        a,
                        b,
                        &config.folder_states,
                        &config.reference_folders,
                    )
                    && (!config.isolate_roots || root_indexer.pair_allowed(a, b))
                    && pair_matches_constraints(a, b, &config)
            };
            let ignored_groups = cache.ignored_groups().unwrap_or_default();
            let mut groups = filter_ignored_groups(
                compare_entries_with_ai(&outcome.entries, &config, &pair_allowed, None),
                &ignored_groups,
            );
            if config.enable_partial_clip_detection {
                // A partial clip group is pruned like a near group: the source
                // is the keeper (first path), every clip a duplicate candidate.
                for partial in find_partial_clips(&outcome.entries, &config, &source) {
                    let mut paths = vec![partial.source.clone()];
                    paths.extend(partial.clips.iter().map(|clip| clip.path.clone()));
                    if paths.len() > 1 {
                        let similarity = partial
                            .clips
                            .iter()
                            .map(|clip| clip.similarity)
                            .fold(0.0_f32, f32::max);
                        groups.push(NearDuplicateGroup {
                            paths,
                            difference: 1.0 - similarity,
                        });
                    }
                }
            }
            let facts: HashMap<PathBuf, (u64, i64)> = outcome
                .entries
                .iter()
                .map(|entry| (entry.path.clone(), (entry.size, entry.mtime)))
                .collect();
            ordered_groups(&mut groups, sort, reverse, &facts);
            if groups.is_empty() {
                println!("No near-duplicates found in {}", root.display());
                return ExitCode::SUCCESS;
            }
            println!("{} near-duplicate group(s) in {}:", groups.len(), root.display());
            let chosen = {
                let stdin = std::io::stdin();
                let mut input = stdin.lock();
                match prune_selection(&groups, &mut input, &mut std::io::stderr()) {
                    Ok(chosen) => chosen,
                    Err(err) => {
                        eprintln!("Cannot read the prune answers: {err}");
                        return ExitCode::FAILURE;
                    }
                }
            };
            if chosen.is_empty() {
                println!("Nothing selected.");
                return ExitCode::SUCCESS;
            }
            let selected: HashSet<PathBuf> = chosen.into_iter().collect();
            // No keepers are passed: `plan` protects each group's first
            // member, so no group can be emptied.
            let action_plan = plan(
                &groups,
                &[],
                &selected,
                FileAction::MoveToQuarantine,
                &facts,
                &config.originals_folders,
            );
            if action_plan.actions.is_empty() {
                println!("Nothing to do.");
                return ExitCode::SUCCESS;
            }
            if apply {
                println!("\nActions:");
            } else {
                println!("\nPlanned actions (dry run, use --apply to run):");
            }
            for planned in &action_plan.actions {
                println!("{}", planned_action_line(planned));
            }
            if !apply {
                println!(
                    "\nWould reclaim {} across {} file(s)",
                    format_bytes(action_plan.reclaimed_bytes),
                    action_plan.actions.len()
                );
                return ExitCode::SUCCESS;
            }
            eprint!("Apply these {} action(s)? [y/N] ", action_plan.actions.len());
            let mut answer = String::new();
            if let Err(err) = std::io::stdin().read_line(&mut answer) {
                eprintln!("\nCannot read the confirmation: {err}");
                return ExitCode::FAILURE;
            }
            if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
                println!("Nothing done.");
                return ExitCode::SUCCESS;
            }
            let report = execute_in_roots(&roots, &action_plan, false);
            for (path, error) in &report.failed {
                eprintln!("failed: {}: {error}", path.display());
            }
            println!(
                "\n{} action(s) done, {} failed, {} reclaimed",
                report.done.len(),
                report.failed.len(),
                format_bytes(report.reclaimed_bytes)
            );
            if !report.failed.is_empty() {
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        "scan" | "compare" | "find" => {
            let mut cache = match Cache::open(&db) {
                Ok(cache) => cache,
                Err(err) => {
                    eprintln!("Cannot open cache {}: {err}", db.display());
                    return ExitCode::FAILURE;
                }
            };
            let source = CliFfmpeg::default();
            let scan_input: &[PathBuf] = if command == "compare" {
                std::slice::from_ref(&root)
            } else {
                &roots
            };
            let progress = terminal_progress();
            let on_progress = |report: ScanProgress| progress.lock().unwrap().update(report);
            let control = ScanControl {
                cancel: None,
                pause: None,
                on_progress: Some(&on_progress),
            };
            let outcome = match scan_roots_with_control(
                scan_input,
                &config,
                &mut cache,
                &source,
                &control,
            ) {
                Ok(outcome) => outcome,
                Err(err) => {
                    eprintln!("Error scanning {}: {err:#}", root.display());
                    return ExitCode::FAILURE;
                }
            };
            for (path, error) in &outcome.errors {
                eprintln!("warning: skipped {}: {error}", path.display());
            }
            println!(
                "{} media file(s) analyzed in {}",
                outcome.entries.len(),
                root.display()
            );
            if config.verify_media_decode {
                if outcome.broken.is_empty() {
                    println!("No broken media found in {}", root.display());
                } else {
                    println!(
                        "\n{} broken media file(s) in {}:",
                        outcome.broken.len(),
                        root.display()
                    );
                    for broken in &outcome.broken {
                        println!("  {}: {}", broken.path.display(), broken.reason);
                    }
                }
            }
            if command != "scan" {
                // One session serves both AI passes; the spec comes from config.
                #[cfg(feature = "onnx")]
                let mut ai_embedder =
                    if config.enable_ai_similarity || config.enable_ai_partial_detection {
                        load_ai_embedder(&ai_model, &config)
                    } else {
                        None
                    };
                #[cfg(feature = "onnx")]
                let ai_embeddings = if config.enable_ai_similarity {
                    ai_embedder.as_mut().and_then(|embedder| {
                        embed_ai_embeddings(
                            embedder,
                            &outcome.entries,
                            &config,
                            &mut cache,
                            &source,
                        )
                    })
                } else {
                    None
                };
                #[cfg(not(feature = "onnx"))]
                let ai_embeddings = if config.enable_ai_similarity {
                    embed_ai_embeddings(
                        &ai_model,
                        &outcome.entries,
                        &config,
                        &mut cache,
                        &source,
                    )
                } else {
                    None
                };
                // Ignored pairs (from the cache) and folder states filter
                // every comparison, not only the --against-db pass.
                let ignored: HashSet<(String, String)> = cache
                    .ignored_pairs()
                    .map(|pairs| pairs.into_iter().collect())
                    .unwrap_or_default();
                let root_indexer = RootIndexer::new(&roots);
                let pair_allowed = |a: &std::path::Path, b: &std::path::Path| {
                    let a_key = a.to_string_lossy().to_string();
                    let b_key = b.to_string_lossy().to_string();
                    let key = if a_key <= b_key {
                        (a_key, b_key)
                    } else {
                        (b_key, a_key)
                    };
                    !ignored.contains(&key)
                        && pair_allowed_by_folder_state(
                            a,
                            b,
                            &config.folder_states,
                            &config.reference_folders,
                        )
                        && (!config.isolate_roots || root_indexer.pair_allowed(a, b))
                        && pair_matches_constraints(a, b, &config)
                };
                // Groups the user marked as "not a duplicate" never come back;
                // an entry ignores every group whose paths it contains.
                let ignored_groups = cache.ignored_groups().unwrap_or_default();
                let mut groups = filter_ignored_groups(
                    compare_entries_with_ai(
                        &outcome.entries,
                        &config,
                        &pair_allowed,
                        ai_embeddings.as_ref(),
                    ),
                    &ignored_groups,
                );
                // --against-db: compare the scanned files with the rest of the
                // cache. The scan just stored its files, so cached rows that
                // are the same file are excluded by path and identity inside
                // `against_db_groups`; rows under a scanned root are excluded
                // by the pair filter here.
                let db_match = if against_db {
                    let new_paths: HashSet<PathBuf> =
                        outcome.entries.iter().map(|entry| entry.path.clone()).collect();
                    match against_db_groups_with_stats(&outcome.entries, &config, &cache, |a, b| {
                        let (a_new, b_new) = (new_paths.contains(a), new_paths.contains(b));
                        if a_new != b_new {
                            let cached_side = if a_new { b } else { a };
                            if roots.iter().any(|root| is_under(cached_side, root)) {
                                return false;
                            }
                        }
                        pair_allowed(a, b)
                    }) {
                        Ok((db_groups, skipped_incompatible)) => {
                            if skipped_incompatible > 0 {
                                eprintln!(
                                    "warning: {skipped_incompatible} cached entries were skipped (incompatible fingerprint)"
                                );
                            }
                            Some((filter_ignored_groups(db_groups, &ignored_groups), new_paths))
                        }
                        Err(err) => {
                            eprintln!("Database matching failed: {err}");
                            None
                        }
                    }
                } else {
                    None
                };
                let partial_groups = if config.enable_partial_clip_detection {
                    find_partial_clips(&outcome.entries, &config, &source)
                } else {
                    Vec::new()
                };
                let facts: HashMap<PathBuf, (u64, i64)> = outcome
                    .entries
                    .iter()
                    .map(|entry| (entry.path.clone(), (entry.size, entry.mtime)))
                    .collect();
                ordered_groups(&mut groups, sort, reverse, &facts);
                if groups.is_empty() {
                    println!("No near-duplicates found in {}", root.display());
                } else {
                    println!("{} near-duplicate group(s) in {}:", groups.len(), root.display());
                    for (index, group) in groups.iter().enumerate() {
                        println!(
                            "\n[group {}] best difference {:.2}%",
                            index + 1,
                            group.difference * 100.0
                        );
                        for line in group_lines(group, index, omit_first, one_line) {
                            if one_line {
                                println!("{line}");
                            } else {
                                println!("  {line}");
                            }
                        }
                    }
                }
                if let Some((db_groups, new_paths)) = &db_match {
                    // Groups already listed from the scan alone are not
                    // repeated: only cached-side additions are new here.
                    let extra: Vec<&NearDuplicateGroup> = db_groups
                        .iter()
                        .filter(|group| group.paths.iter().any(|path| !new_paths.contains(path)))
                        .collect();
                    if extra.is_empty() {
                        println!("\nNo database matches in {}", root.display());
                    } else {
                        println!("\n{} database match group(s):", extra.len());
                        for (index, group) in extra.iter().enumerate() {
                            println!(
                                "\n[db group {}] best difference {:.2}%",
                                index + 1,
                                group.difference * 100.0
                            );
                            for path in &group.paths {
                                let badge = if new_paths.contains(path) { "" } else { " [db]" };
                                println!("  {}{}", path.display(), badge);
                            }
                        }
                    }
                }
                if config.enable_partial_clip_detection {
                    if partial_groups.is_empty() {
                        println!("\nNo partial clips found in {}", root.display());
                    } else {
                        println!("\n{} partial clip group(s):", partial_groups.len());
                        for group in &partial_groups {
                            println!("\n[source] {}", group.source.display());
                            for clip in &group.clips {
                                println!(
                                    "  {}  offset {:.0}s  similarity {:.1}%",
                                    clip.path.display(),
                                    clip.offset_seconds,
                                    clip.similarity * 100.0
                                );
                            }
                        }
                    }
                }
                if config.enable_ai_partial_detection {
                    #[cfg(feature = "onnx")]
                    {
                        // Reuses the session loaded for the similarity pass; a
                        // load failure was already reported there.
                        if let Some(embedder) = ai_embedder.as_mut() {
                            match videoduplicate::ai_onnx::find_ai_partial_clips(
                                &outcome.entries,
                                &config,
                                &source,
                                embedder,
                            ) {
                                Ok(groups) if groups.is_empty() => {
                                    println!("\nNo AI partial clips found in {}", root.display())
                                }
                                Ok(groups) => {
                                    println!("\n{} AI partial clip group(s):", groups.len());
                                    for group in &groups {
                                        println!("\n[AI source] {}", group.source.display());
                                        for clip in &group.clips {
                                            println!(
                                                "  {}  offset {:.0}s  similarity {:.1}%",
                                                clip.path.display(),
                                                clip.offset_seconds,
                                                clip.similarity * 100.0
                                            );
                                        }
                                    }
                                }
                                Err(err) => eprintln!("AI partial detection failed: {err:#}"),
                            }
                        }
                    }
                    #[cfg(not(feature = "onnx"))]
                    eprintln!(
                        "AI partial detection requires building with --features onnx (model would be {})",
                        ai_model.display()
                    );
                }
                if let Some(path) = &save_session {
                    let session =
                        SessionData::capture(&root, &outcome.entries, &groups, &partial_groups);
                    match session.save(path) {
                        Ok(()) => println!("\nSession saved to {}", path.display()),
                        Err(err) => eprintln!("Cannot save session: {err}"),
                    }
                }
                if let Some(keep) = keep {
                    let entry_paths: Vec<PathBuf> =
                        outcome.entries.iter().map(|entry| entry.path.clone()).collect();
                    let report = replication_report(&entry_paths, &groups, keep);
                    println!(
                        "\nReplication (keep {keep}): {} extra copy(ies), {} under-replicated group(s), {} unique file(s)",
                        report.extra_copies.len(),
                        report.under_replicated.len(),
                        report.unique.len()
                    );
                    for path in &report.extra_copies {
                        println!("  extra: {}", path.display());
                    }
                }
                if report.is_some() || report_json.is_some() || report_csv.is_some() {
                    let report_data = ReportData::capture_with_broken(
                        &roots,
                        &config,
                        &outcome.entries,
                        &groups,
                        &partial_groups,
                        &outcome.broken,
                    );
                    if let Some(path) = &report {
                        match report_data.write_format(path, report_format) {
                            Ok(()) => println!(
                                "\n{} report saved to {}",
                                report_format.label(),
                                path.display()
                            ),
                            Err(err) => {
                                eprintln!(
                                    "Cannot write {} report {}: {err}",
                                    report_format.label(),
                                    path.display()
                                );
                                return ExitCode::FAILURE;
                            }
                        }
                    }
                    if let Some(path) = &report_json {
                        match report_data.write_json(path) {
                            Ok(()) => println!("\nJSON report saved to {}", path.display()),
                            Err(err) => {
                                eprintln!("Cannot write JSON report {}: {err}", path.display());
                                return ExitCode::FAILURE;
                            }
                        }
                    }
                    if let Some(path) = &report_csv {
                        match report_data.write_csv(path) {
                            Ok(()) => println!("CSV report saved to {}", path.display()),
                            Err(err) => {
                                eprintln!("Cannot write CSV report {}: {err}", path.display());
                                return ExitCode::FAILURE;
                            }
                        }
                    }
                }
            } else if report.is_some() || report_json.is_some() || report_csv.is_some() {
                eprintln!(
                    "warning: reports need the compare or find command; nothing written for scan"
                );
            }
            // Only a complete pass moves the stamp; failures returned above.
            // Compare shares this arm but is not in the stamp's contract.
            if command != "compare" {
                advance_stamp(stamp.as_deref(), pass_was_complete(&roots, &outcome.errors));
            }
            ExitCode::SUCCESS
        }
        _ => usage(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ai_note_is_shown_only_for_pdq_with_ai() {
        let pdq_ai = Config { fingerprint: FingerprintKind::PDQ, enable_ai_similarity: true, ..Config::default() };
        assert_eq!(ai_not_used_note(&pdq_ai), Some("AI similarity is not used with the PDQ fingerprint"));
        let pdq = Config { fingerprint: FingerprintKind::PDQ, ..Config::default() };
        assert_eq!(ai_not_used_note(&pdq), None);
        let ai = Config { enable_ai_similarity: true, ..Config::default() };
        assert_eq!(ai_not_used_note(&ai), None);
    }

    #[test]
    fn u32_lists_parse_from_csv() {
        assert_eq!(parse_u32_list("1000,1001").unwrap(), vec![1000, 1001]);
        assert_eq!(parse_u32_list(" 42 ,, 7 ").unwrap(), vec![42, 7]);
        assert_eq!(parse_u32_list("").unwrap(), Vec::<u32>::new());
        assert!(parse_u32_list("1000,x").is_err());
    }

    #[test]
    fn comparison_sides_parse_only_the_supported_grid() {
        assert_eq!(parse_comparison_side("8"), Some(8));
        assert_eq!(parse_comparison_side("16"), Some(16));
        assert_eq!(parse_comparison_side("32"), Some(32));
        assert_eq!(parse_comparison_side("12"), None);
        assert_eq!(parse_comparison_side("nope"), None);
    }

    #[test]
    fn action_words_parse_including_move_to() {
        assert_eq!(parse_action("quarantine"), Some(FileAction::MoveToQuarantine));
        assert_eq!(parse_action("trash"), Some(FileAction::Trash));
        assert_eq!(parse_action("delete"), Some(FileAction::Delete));
        assert_eq!(parse_action("rename"), Some(FileAction::Rename));
        assert_eq!(
            parse_action("move-to:C:/out"),
            Some(FileAction::MoveTo(PathBuf::from("C:/out")))
        );
        assert_eq!(
            parse_action("copy-to:C:/out"),
            Some(FileAction::CopyTo(PathBuf::from("C:/out")))
        );
        assert_eq!(parse_action("move-to:"), None);
        assert_eq!(parse_action("copy-to:"), None);
        assert_eq!(parse_action("nope"), None);
    }

    #[test]
    fn files_from_alone_supplies_the_roots() {
        let listed = vec![PathBuf::from("a.mp4")];
        assert_eq!(build_roots(&[], listed.clone(), "find"), Ok(listed.clone()));
        assert_eq!(build_roots(&[], listed, "exact"), Ok(vec![PathBuf::from("a.mp4")]));
    }

    #[test]
    fn ignored_groups_load_only_from_an_existing_cache() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cache.db");
        assert!(load_ignored_groups(&db).unwrap().is_empty());
        assert!(!db.exists(), "a missing cache must not be created");
        {
            let cache = Cache::open(&db).unwrap();
            cache
                .ignore_group(&["b".to_string(), "a".to_string()])
                .unwrap();
        }
        assert_eq!(
            load_ignored_groups(&db).unwrap(),
            vec![vec!["a".to_string(), "b".to_string()]]
        );
        let broken = dir.path().join("broken.db");
        std::fs::write(&broken, b"not a database").unwrap();
        assert!(load_ignored_groups(&broken).is_err());
    }

    #[test]
    fn planned_move_lines_show_the_destination() {
        let planned = PlannedAction {
            path: PathBuf::from("in/a.mp4"),
            action: FileAction::MoveTo(PathBuf::from("out/a.mp4")),
            size: 4,
            mtime: 0,
        };
        let line = planned_action_line(&planned);
        assert!(line.contains("in/a.mp4 -> out/a.mp4"), "{line}");
    }

    #[test]
    fn extra_positionals_are_rejected_outside_find_scan_and_cache() {
        let two = [PathBuf::from("a"), PathBuf::from("b")];
        assert!(build_roots(&two, Vec::new(), "exact").is_err());
        assert_eq!(build_roots(&two, Vec::new(), "find"), Ok(two.to_vec()));
        assert_eq!(build_roots(&two, Vec::new(), "cache"), Ok(two.to_vec()));
    }

    #[test]
    fn sort_orders_by_size_time_name_and_reverses() {
        let groups = vec![
            NearDuplicateGroup { paths: vec!["c".into()], difference: 0.0 },
            NearDuplicateGroup { paths: vec!["a".into()], difference: 0.0 },
            NearDuplicateGroup { paths: vec!["b".into()], difference: 0.0 },
        ];
        let facts: HashMap<PathBuf, (u64, i64)> = [
            (PathBuf::from("a"), (30, 1)),
            (PathBuf::from("b"), (10, 3)),
            (PathBuf::from("c"), (20, 2)),
        ].into();
        let mut by_size = groups.clone();
        ordered_groups(&mut by_size, GroupSort::Size, false, &facts);
        assert_eq!(by_size[0].paths[0], PathBuf::from("b"));
        let mut reversed = groups.clone();
        ordered_groups(&mut reversed, GroupSort::Name, true, &facts);
        assert_eq!(reversed[0].paths[0], PathBuf::from("c"));
    }

    #[test]
    fn reverse_reverses_the_default_group_order() {
        let groups = vec![
            NearDuplicateGroup { paths: vec!["a".into()], difference: 0.0 },
            NearDuplicateGroup { paths: vec!["b".into()], difference: 0.0 },
        ];
        let facts = HashMap::new();
        let mut plain = groups.clone();
        ordered_groups(&mut plain, GroupSort::Group, false, &facts);
        assert_eq!(plain[0].paths[0], PathBuf::from("a"));
        let mut reversed = groups;
        ordered_groups(&mut reversed, GroupSort::Group, true, &facts);
        assert_eq!(reversed[0].paths[0], PathBuf::from("b"));
    }

    #[test]
    fn completions_name_every_subcommand() {
        for shell in ["bash", "zsh", "powershell"] {
            let script = completion_script(shell).unwrap();
            for command in ["exact", "find", "scan", "music", "names", "dirs", "lint", "pdq", "cache", "apply", "eval", "prune", "equal", "hash", "complete"] {
                assert!(script.contains(command), "{shell} misses {command}");
            }
        }
        assert_eq!(completion_script("fish"), None);
    }

    #[test]
    fn equal_reports_identical_and_different_files() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mp4");
        let b = dir.path().join("b.mp4");
        let c = dir.path().join("c.mp4");
        std::fs::write(&a, b"same").unwrap();
        std::fs::write(&b, b"same").unwrap();
        std::fs::write(&c, b"diff").unwrap();
        assert_eq!(equal_code(&a, &b), 0);
        assert_eq!(equal_code(&a, &c), 1);
        assert_eq!(equal_code(&a, &dir.path().join("missing")), 1);
    }

    #[test]
    fn stamp_reads_its_mtime_and_touches_forward() {
        let dir = tempfile::tempdir().unwrap();
        let stamp = dir.path().join("last-scan.stamp");
        assert_eq!(stamp_millis(&stamp), None);
        touch_stamp(&stamp).unwrap();
        let first = stamp_millis(&stamp).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        touch_stamp(&stamp).unwrap();
        assert!(stamp_millis(&stamp).unwrap() >= first);
    }

    #[test]
    fn stamp_does_not_advance_after_an_incomplete_pass() {
        let dir = tempfile::tempdir().unwrap();
        let stamp = dir.path().join("last-scan.stamp");
        touch_stamp(&stamp).unwrap();
        let before = stamp_millis(&stamp).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        advance_stamp(Some(&stamp), false);
        assert_eq!(
            stamp_millis(&stamp).unwrap(),
            before,
            "a pass that skipped files or roots must keep the old stamp"
        );
        advance_stamp(Some(&stamp), true);
        assert!(stamp_millis(&stamp).unwrap() >= before);
    }

    #[test]
    fn a_pass_is_complete_only_with_every_root_present_and_no_errors() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("clip.mp4");
        std::fs::write(&present, b"x").unwrap();
        let missing = dir.path().join("gone");
        assert!(pass_was_complete(&[present.clone()], &[]));
        assert!(!pass_was_complete(&[present.clone(), missing], &[]));
        assert!(!pass_was_complete(
            &[present.clone()],
            &[(present, "unreadable".to_string())]
        ));
    }

    #[test]
    fn one_line_escapes_separators_and_omits_the_first_member() {
        let group = NearDuplicateGroup {
            paths: vec!["a.mp4".into(), "b\tc.mp4".into()],
            difference: 0.0,
        };
        assert_eq!(group_lines(&group, 0, false, true), vec!["a.mp4\tb\\tc.mp4"]);
        assert_eq!(group_lines(&group, 0, true, false), vec!["b\tc.mp4"]);
    }
}
