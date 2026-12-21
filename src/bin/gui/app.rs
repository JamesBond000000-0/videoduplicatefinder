//! The eframe application: state, scan pipeline and the whole UI.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use eframe::egui;

use crate::compare_view::{ThumbFrame, ThumbMessage, ThumbRequest};
use crate::i18n::{fill, tr};
use crate::results_view::{next_group_index, SortColumn};
use crate::state::SelectionUndoStack;
use videoduplicate::actions::{self, ActionPlan, FileAction};
use videoduplicate::cache::{Cache, CachedFile};
use videoduplicate::config::{Config, FingerprintKind, FolderState, FolderStateEntry};
use videoduplicate::group::filter_ignored_groups;
use videoduplicate::pdq_scan::{compare_pdq_entries_with, scan_pdq_collect_with_control};
use videoduplicate::quality::{MediaFacts, QualityCriteria};
use videoduplicate::quarantine::{
    append_move_log, reflink_replace, replace_with_hardlink, replace_with_hardlink_force,
    replace_with_symlink, undo_move, MoveRecord, QUARANTINE_DIR_NAME,
};
use videoduplicate::report::ReportData;
use videoduplicate::sample::CliFfmpeg;
use videoduplicate::scan::{
    find_partial_clips, media_facts, mtime_millis, pair_matches_constraints,
    scan_roots_with_control, wait_while_paused, RootIndexer, RootProgress, BrokenMedia,
    NearDuplicateGroup, PartialClipGroup, ScanControl, ScanProgress, ScanStage, ScannedEntry,
};
#[cfg(feature = "onnx")]
use videoduplicate::scan::compare_entries_with_ai;
#[cfg(not(feature = "onnx"))]
use videoduplicate::scan::compare_entries_with;
use videoduplicate::selection::{
    auto_keepers, effective_keeper_protected, folder_state_of, is_under_any,
    movable_paths_protected, pair_allowed_by_folder_state, select_all_but, KeepStrategy,
    MemberInfo,
};
use videoduplicate::session::SessionData;
use videoduplicate::settings::{
    GuiSettings, KeyBinding, LoadedSettings, SelectionPreset, ShortcutAction, SETTINGS_FILE_NAME,
};
use videoduplicate::text::{count_noun, Lang};
use videoduplicate::thumbnail::{thumbnail_time, ThumbKey};

/// Everything one scan sends back to the UI thread.
struct ScanPayload {
    entries: Vec<ScannedEntry>,
    groups: Vec<NearDuplicateGroup>,
    partial_groups: Vec<PartialClipGroup>,
    /// Files that sampled fine but failed full-decode verification.
    broken: Vec<BrokenMedia>,
    /// Hard-link aliases folded away by the scan, keyed by representative.
    aliases: BTreeMap<PathBuf, Vec<PathBuf>>,
    /// PDQ skips, collapsed into one status-line suffix.
    note: Option<String>,
    /// True when the scan stopped early because Cancel was pressed: the
    /// results are partial and must not replace the previous ones.
    cancelled: bool,
}

/// One message from the scan worker to the UI thread.
enum ScanMessage {
    Progress {
        done: usize,
        total: usize,
        stage: &'static str,
        /// Per-root progress, filled by the sampling pass only.
        root: Option<RootProgress>,
    },
    Finished(Result<ScanPayload, String>),
}

/// Human-readable label of a scan pass, shown in the progress bar.
pub fn stage_label(stage: ScanStage) -> &'static str {
    stage.label()
}

/// Progress bar fill for `done` out of `total`, clamped to `0..=1`; an empty
/// pass is 0, not a division by zero.
pub fn progress_fraction(done: usize, total: usize) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (done as f32 / total as f32).clamp(0.0, 1.0)
}

/// One row per root that has reported progress: its folder name, the
/// finished/total count and a small bar.
pub(crate) fn root_progress_rows(
    ui: &mut egui::Ui,
    roots: &[PathBuf],
    progress: &BTreeMap<usize, RootProgress>,
) {
    for (index, root) in roots.iter().enumerate() {
        let Some(root_progress) = progress.get(&index) else {
            continue;
        };
        let name = root
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| root.display().to_string());
        ui.horizontal(|ui| {
            ui.label(format!(
                "{name} {}/{}",
                root_progress.done, root_progress.total
            ));
            ui.add(
                egui::ProgressBar::new(progress_fraction(
                    root_progress.done,
                    root_progress.total,
                ))
                .desired_width(60.0),
            );
        });
    }
}

/// Whether a finished scan may replace the shown results: a cancelled scan is
/// partial, so the previous results stay.
pub fn should_replace_results(outcome_cancelled: bool) -> bool {
    !outcome_cancelled
}

/// Sends one stage boundary to the UI thread; a closed channel is ignored
/// because the worker is about to stop anyway.
fn send_stage(tx: &Sender<ScanMessage>, stage: ScanStage, done: usize, total: usize) {
    let _ = tx.send(ScanMessage::Progress {
        done,
        total,
        stage: stage_label(stage),
        root: None,
    });
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|token| token.load(Ordering::SeqCst))
}

/// The cancelled flag of a finished scan: true when a phase stopped early or
/// when the token was set while a phase that cannot observe it was running
/// (PDQ grouping, partial matching). Such a scan is partial and is discarded.
fn final_cancelled(cancelled: bool, cancel: Option<&AtomicBool>) -> bool {
    cancelled || is_cancelled(cancel)
}

/// Whether the partial-clip phase should start: it is skipped when the user
/// already cancelled, including a Cancel pressed during AI or PDQ grouping,
/// which cannot observe the token.
fn should_run_partial(enabled: bool, cancelled: bool, cancel: Option<&AtomicBool>) -> bool {
    enabled && !final_cancelled(cancelled, cancel)
}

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
        // A profile only describes comparison options: every other setting
        // (folder filters, size limits, depth, threading, AI, tolerance
        // display, ...) is orthogonal and stays exactly as the user set it.
        config.use_phashing = matches!(self, Profile::PHash | Profile::Combined);
        config.combine_grayscale_and_phash = self == Profile::Combined;
        config.enable_partial_clip_detection = self == Profile::PartialClips;
        // The profile owns the visual fingerprint too: PHash selects the
        // pHash comparator (and its BK-tree reduction), the others the
        // legacy grayscale path.
        config.fingerprint = if self == Profile::PHash {
            FingerprintKind::PHash
        } else {
            FingerprintKind::Gray
        };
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

/// What the ignored-group manager asked for this frame; the caller applies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum IgnoredGroupsCommand {
    None,
    Clear,
    Prune,
}

/// What the keeper-strategy row asked for this frame; the caller applies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeepRowResponse {
    None,
    Apply,
}

/// Keeper strategy picker, the auto-apply toggle and the Apply button. The row
/// has no side effects: the caller applies the strategy, so it can be tested
/// headlessly.
pub(crate) fn keep_strategy_row(
    ui: &mut egui::Ui,
    strategy: &mut KeepStrategy,
    auto_apply: &mut bool,
    lang: Lang,
) -> KeepRowResponse {
    egui::ComboBox::from_label(tr(lang, "Keep"))
        .selected_text(tr(lang, strategy.label()))
        .show_ui(ui, |ui| {
            for option in [
                KeepStrategy::Best,
                KeepStrategy::Smallest,
                KeepStrategy::Oldest,
                KeepStrategy::Newest,
            ] {
                ui.selectable_value(strategy, option, tr(lang, option.label()));
            }
        });
    ui.checkbox(auto_apply, tr(lang, "Auto-apply"));
    if ui.button(tr(lang, "Apply")).clicked() {
        KeepRowResponse::Apply
    } else {
        KeepRowResponse::None
    }
}

/// What the selection-preset row asked for this frame; the caller applies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PresetCommand {
    None,
    Apply,
    Save,
    Delete,
}

/// Named selection presets: the preset picker, the name field and the
/// apply/save/delete buttons. The row has no side effects; the caller applies
/// the command, so it can be tested headlessly.
pub(crate) fn presets_row(
    ui: &mut egui::Ui,
    presets: &[SelectionPreset],
    active: &mut Option<String>,
    name: &mut String,
    lang: Lang,
) -> PresetCommand {
    egui::ComboBox::from_label(tr(lang, "Preset"))
        .selected_text(active.as_deref().unwrap_or(tr(lang, "(none)")))
        .show_ui(ui, |ui| {
            for preset in presets {
                ui.selectable_value(active, Some(preset.name.clone()), preset.name.as_str());
            }
        });
    ui.add(egui::TextEdit::singleline(name).hint_text(tr(lang, "Preset name")));
    let mut command = PresetCommand::None;
    if ui.button(tr(lang, "Apply preset")).clicked() {
        command = PresetCommand::Apply;
    }
    if ui.button(tr(lang, "Save preset")).clicked() {
        command = PresetCommand::Save;
    }
    if ui.button(tr(lang, "Delete preset")).clicked() {
        command = PresetCommand::Delete;
    }
    command
}

/// One ignore entry as a single line: the first two files, then how many more
/// the entry holds.
pub(crate) fn ignored_group_summary(entry: &[String]) -> String {
    let shown: Vec<&str> = entry.iter().take(2).map(String::as_str).collect();
    let mut summary = shown.join(", ");
    if entry.len() > 2 {
        summary.push_str(&format!(", +{} more", entry.len() - 2));
    }
    summary
}

/// The ignored-group manager: one summary line per entry plus the bulk
/// actions. Returns the action clicked this frame; it has no side effects, so
/// it can be tested headlessly.
pub(crate) fn ignored_groups_section(
    ui: &mut egui::Ui,
    entries: &[Vec<String>],
    lang: Lang,
) -> IgnoredGroupsCommand {
    let mut command = IgnoredGroupsCommand::None;
    ui.vertical(|ui| {
        if entries.is_empty() {
            ui.weak(tr(lang, "No ignored groups."));
        }
        for entry in entries {
            ui.label(ignored_group_summary(entry));
        }
        ui.horizontal(|ui| {
            if ui.button(tr(lang, "Clear all")).clicked() {
                command = IgnoredGroupsCommand::Clear;
            }
            if ui.button(tr(lang, "Prune missing")).clicked() {
                command = IgnoredGroupsCommand::Prune;
            }
        });
    });
    command
}

/// What the database viewer asked for this frame; the caller applies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DbViewerCommand {
    None,
    Refresh,
    Delete(usize),
    Relink(usize),
    PruneMissing,
}

/// egui temporary-data key holding the UI language for sections that take no
/// language argument (the database viewer's signature is fixed by its brief).
const DB_VIEWER_LANG_ID: &str = "db_viewer_lang";

/// Stores the current UI language where [`db_viewer_section`] reads it.
fn set_db_viewer_lang(ctx: &egui::Context, lang: Lang) {
    ctx.data_mut(|data| data.insert_temp(egui::Id::unique(DB_VIEWER_LANG_ID), lang));
}

fn db_viewer_lang(ui: &egui::Ui) -> Lang {
    ui.ctx()
        .data(|data| data.get_temp::<Lang>(egui::Id::unique(DB_VIEWER_LANG_ID)))
        .unwrap_or(Lang::English)
}

/// The cache database viewer: a path filter, refresh/prune actions, one row
/// per cached file and per-row delete/relink buttons. It has no side effects;
/// the caller applies the returned command to the cache.
pub fn db_viewer_section(
    ui: &mut egui::Ui,
    rows: &[CachedFile],
    search: &mut String,
    edit_path: &mut String,
) -> DbViewerCommand {
    let lang = db_viewer_lang(ui);
    let mut command = DbViewerCommand::None;
    ui.vertical(|ui| {
        ui.weak(tr(lang, "Editing the cache does not move files on disk."));
        ui.horizontal(|ui| {
            if ui
                .add(
                    egui::TextEdit::singleline(search)
                        .hint_text(tr(lang, "Filter paths"))
                        .desired_width(240.0),
                )
                .changed()
            {
                command = DbViewerCommand::Refresh;
            }
            if ui.button(tr(lang, "Refresh")).clicked() {
                command = DbViewerCommand::Refresh;
            }
            if ui.button(tr(lang, "Prune missing")).clicked() {
                command = DbViewerCommand::PruneMissing;
            }
        });
        ui.horizontal(|ui| {
            ui.label(tr(lang, "Relink to:"));
            ui.add(
                egui::TextEdit::singleline(edit_path)
                    .hint_text(tr(lang, "New path"))
                    .desired_width(360.0),
            );
        });
        ui.separator();
        if rows.is_empty() {
            ui.weak(tr(lang, "No cached files."));
        }
        egui::ScrollArea::vertical()
            .max_height(360.0)
            .show(ui, |ui| {
                for (index, row) in rows.iter().enumerate() {
                    ui.horizontal(|ui| {
                        ui.monospace(&row.path);
                        ui.weak(human_size(row.size));
                        ui.weak(format_timestamp(row.mtime));
                        if ui.button(tr(lang, "Delete")).clicked() {
                            command = DbViewerCommand::Delete(index);
                        }
                        if ui
                            .button(fill(tr(lang, "Relink to {}"), &[edit_path]))
                            .clicked()
                        {
                            command = DbViewerCommand::Relink(index);
                        }
                    });
                }
            });
    });
    command
}

/// One status-line note for the files the PDQ pass had to skip: the count
/// plus the first message, so a long error list cannot flood the toolbar.
fn pdq_note(errors: &[(PathBuf, String)], lang: Lang) -> Option<String> {
    let (path, message) = errors.first()?;
    Some(fill(
        tr(lang, "PDQ skipped {} (first: {}: {})"),
        &[
            &count_noun(errors.len(), tr(lang, "file"), tr(lang, "files")),
            &path.display().to_string(),
            message,
        ],
    ))
}

/// Note for the AI similarity setting: why the pass cannot run (PDQ groups on
/// its own hashes, or a load/embedding failure), or `None` when it is off or
/// ran cleanly.
fn ai_status_note(config: &Config, failure: Option<&str>, lang: Lang) -> Option<String> {
    if !config.enable_ai_similarity {
        return None;
    }
    if config.fingerprint == FingerprintKind::PDQ {
        return Some(tr(lang, "AI similarity is not used with the PDQ fingerprint").to_string());
    }
    failure.map(|reason| fill(tr(lang, "AI similarity skipped: {}"), &[reason]))
}

/// The ONNX model the AI similarity pass loads, relative to the working
/// directory (the CLI's default).
#[cfg(feature = "onnx")]
pub(crate) const AI_MODEL_PATH: &str = "models/dinov2-small-int8.onnx";

/// Whole-video AI embeddings for a scan, or why they are unavailable. A
/// model-load or embedding failure never aborts the scan: it only becomes a
/// status note and the grouping falls back to the visual comparison. Per-file
/// embedding errors are not fatal either; those files just contribute no AI
/// pairs.
#[cfg(feature = "onnx")]
fn ai_embeddings_for(
    config: &Config,
    entries: &[ScannedEntry],
    cache: &mut Cache,
    source: &CliFfmpeg,
    cancel: Option<&AtomicBool>,
) -> (Option<videoduplicate::scan::AiEmbeddings>, Option<String>) {
    let model_path = Path::new(AI_MODEL_PATH);
    let mut embedder = match videoduplicate::ai_onnx::OnnxEmbedder::with_spec(
        model_path,
        &config.ai_model_spec,
    ) {
        Ok(embedder) => embedder,
        Err(err) => {
            return (
                None,
                Some(format!("cannot load {}: {err:#}", model_path.display())),
            )
        }
    };
    match videoduplicate::scan::embed_ai_frames_with_control(
        entries,
        config,
        cache,
        source,
        &mut embedder,
        cancel,
    ) {
        Ok((embeddings, _errors)) => (Some(embeddings), None),
        Err(err) => (None, Some(format!("{err:#}"))),
    }
}

/// Groups entries with the pair comparator, adding whole-video AI pairs when
/// this ONNX build has the pass enabled. Reports the AI and comparison stages
/// to the UI; returns no groups when the scan was cancelled during the AI
/// pass. The second value is an optional status note about the AI pass.
#[cfg_attr(not(feature = "onnx"), allow(unused_variables))]
fn compare_entries_for_gui(
    entries: &[ScannedEntry],
    config: &Config,
    pair_allowed: impl Fn(&Path, &Path) -> bool,
    cache: &mut Cache,
    source: &CliFfmpeg,
    progress: &Sender<ScanMessage>,
    cancel: Option<&AtomicBool>,
    pause: Option<&AtomicBool>,
    lang: Lang,
) -> (Vec<NearDuplicateGroup>, Option<String>) {
    #[cfg(feature = "onnx")]
    {
        let (ai, failure) = if config.enable_ai_similarity {
            if !wait_while_paused(cancel, pause) {
                return (Vec::new(), None);
            }
            send_stage(progress, ScanStage::Ai, 0, entries.len());
            let result = ai_embeddings_for(config, entries, cache, source, cancel);
            if !wait_while_paused(cancel, pause) {
                return (Vec::new(), None);
            }
            result
        } else {
            (None, None)
        };
        if is_cancelled(cancel) {
            return (Vec::new(), None);
        }
        send_stage(progress, ScanStage::Comparing, 0, entries.len());
        (
            compare_entries_with_ai(entries, config, pair_allowed, ai.as_ref()),
            ai_status_note(config, failure.as_deref(), lang),
        )
    }
    #[cfg(not(feature = "onnx"))]
    {
        send_stage(progress, ScanStage::Comparing, 0, entries.len());
        (compare_entries_with(entries, config, pair_allowed), None)
    }
}

/// Files currently in `dir`, or nothing when it does not exist yet.
fn quarantine_files(dir: &Path) -> BTreeSet<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_file())
        .collect()
}

/// Pairs each successfully moved original with the quarantine file it became,
/// so a batch move stays undoable. Candidates are matched by file name first
/// (a collision gets a " (n)" suffix, so the second same-named file falls
/// through), then by the scanned size and modification time a rename keeps.
fn pair_moved_files(
    done: &[PathBuf],
    fresh: &mut Vec<PathBuf>,
    facts: &HashMap<PathBuf, (u64, i64)>,
) -> Vec<MoveRecord> {
    let mut records = Vec::new();
    for path in done {
        let expected = facts.get(path).copied().unwrap_or((0, 0));
        let position = fresh
            .iter()
            .position(|moved| moved.file_name() == path.file_name())
            .or_else(|| {
                fresh.iter().position(|moved| {
                    std::fs::metadata(moved)
                        .map(|meta| (meta.len(), mtime_millis(&meta)) == expected)
                        .unwrap_or(false)
                })
            })
            .or_else(|| (!fresh.is_empty()).then_some(0));
        if let Some(index) = position {
            records.push(MoveRecord {
                original: path.clone(),
                moved: fresh.remove(index),
            });
        }
    }
    records
}

/// Pairs the files moved from each root with the quarantine copies that
/// appeared under that same root, so a batch move across roots stays undoable.
fn pair_moved_files_per_root(
    roots: &[PathBuf],
    before: &[(PathBuf, BTreeSet<PathBuf>)],
    done: &[PathBuf],
    facts: &HashMap<PathBuf, (u64, i64)>,
) -> Vec<MoveRecord> {
    let mut records = Vec::new();
    for (root, old) in before {
        let mut fresh: Vec<PathBuf> = quarantine_files(&root.join(QUARANTINE_DIR_NAME))
            .difference(old)
            .cloned()
            .collect();
        let moved_from_root: Vec<PathBuf> = done
            .iter()
            .filter(|path| actions::containing_root(roots, path) == Some(root.as_path()))
            .cloned()
            .collect();
        records.extend(pair_moved_files(&moved_from_root, &mut fresh, facts));
    }
    records
}

/// Report paths for the export field: JSON is the typed path (default
/// `report.json`) and CSV shares its stem.
fn report_paths(input: &str) -> (PathBuf, PathBuf) {
    let base = match input.trim() {
        "" => PathBuf::from("report.json"),
        typed => PathBuf::from(typed),
    };
    let csv = base.with_extension("csv");
    (base, csv)
}

/// Toolbar label of a cleanup action.
fn cleanup_label(action: &FileAction) -> &'static str {
    match action {
        FileAction::MoveToQuarantine => "Move to .duplicates",
        FileAction::Trash => "Recycle bin",
        FileAction::Delete => "Delete permanently",
        FileAction::MoveTo(_) => "Move to folder",
        FileAction::CopyTo(_) => "Copy to folder",
        FileAction::Rename => "Rename in place",
    }
}

/// Order-independent key of a pair, the way the ignore list stores it.
fn pair_key(a: &Path, b: &Path) -> (String, String) {
    let a_key = a.to_string_lossy().to_string();
    let b_key = b.to_string_lossy().to_string();
    if a_key <= b_key {
        (a_key, b_key)
    } else {
        (b_key, a_key)
    }
}

/// Pair filter of a scan: a pair may group only when it is not on the ignore
/// list, not a pair of two reference (master) files (following inherited
/// folder states), under the same root when roots are isolated, and matching
/// the configured pair constraints.
fn pair_filter<'a>(
    ignored: &'a HashSet<(String, String)>,
    folder_states: &'a [FolderStateEntry],
    reference_folders: &'a [PathBuf],
    roots: &'a [PathBuf],
    isolate_roots: bool,
    config: &'a Config,
) -> impl Fn(&Path, &Path) -> bool + 'a {
    let root_indexer = RootIndexer::new(roots);
    move |a, b| {
        !ignored.contains(&pair_key(a, b))
            && pair_allowed_by_folder_state(a, b, folder_states, reference_folders)
            && (!isolate_roots || root_indexer.pair_allowed(a, b))
            && pair_matches_constraints(a, b, config)
    }
}

/// Defense in depth for the cleanup planner: reference-folder members are
/// masters and never cleanup targets, even when a group slipped through.
fn without_reference_actions(
    plan: ActionPlan,
    folder_states: &[FolderStateEntry],
    reference_folders: &[PathBuf],
) -> ActionPlan {
    if folder_states.is_empty() && reference_folders.is_empty() {
        return plan;
    }
    let mut actions = plan.actions;
    actions.retain(|planned| {
        folder_state_of(&planned.path, folder_states, reference_folders) != FolderState::Reference
    });
    ActionPlan {
        reclaimed_bytes: actions.iter().map(|planned| planned.size).sum(),
        actions,
    }
}

/// Whether a stored cleanup preview still matches the plan derived from the
/// current keepers, selection and criteria.
fn preview_is_current(preview: &ActionPlan, fresh: &ActionPlan) -> bool {
    preview == fresh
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

/// Merges a strategy's keeper picks into the explicit keepers. A group the
/// strategy could not evaluate (`None`: no scanned member, e.g. after loading
/// a session) keeps its existing keeper.
fn merge_keepers(keepers: &mut HashMap<usize, PathBuf>, auto: Vec<Option<PathBuf>>) {
    for (index, keeper) in auto.into_iter().enumerate() {
        if let Some(keeper) = keeper {
            keepers.insert(index, keeper);
        }
    }
}

/// The scanned entries indexed by path, so per-frame lookups of group members
/// are O(1) instead of a scan of the whole result list.
pub(crate) fn entries_by_path(entries: &[ScannedEntry]) -> HashMap<&Path, &ScannedEntry> {
    entries
        .iter()
        .map(|entry| (entry.path.as_path(), entry))
        .collect()
}

/// What [`auto_keepers`] needs about every scanned entry, keyed by path.
fn member_infos(entries: &[ScannedEntry]) -> HashMap<PathBuf, MemberInfo> {
    entries
        .iter()
        .map(|entry| {
            (
                entry.path.clone(),
                MemberInfo {
                    size: entry.size,
                    media: media_facts(entry),
                },
            )
        })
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
/// the whole entry list per member. Members under `originals` win the keeper
/// choice.
pub(crate) fn resolve_keepers(
    groups: &[NearDuplicateGroup],
    keepers: &HashMap<usize, PathBuf>,
    entries_by_path: &HashMap<&Path, &ScannedEntry>,
    criteria: &QualityCriteria,
    originals: &[PathBuf],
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
        effective.push(effective_keeper_protected(
            &group.paths,
            &facts,
            criteria,
            keepers.get(&index).map(PathBuf::as_path),
            originals,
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
    /// Every root of the last scan (`;`-separated folder input).
    roots: Vec<PathBuf>,
    root_input: String,
    reference_input: String,
    originals_input: String,
    db: PathBuf,
    settings_path: PathBuf,
    pub(crate) config: Config,
    profile: Profile,
    pub(crate) entries: Vec<ScannedEntry>,
    pub(crate) groups: Vec<NearDuplicateGroup>,
    partial_groups: Vec<PartialClipGroup>,
    /// Files that sampled fine but failed full-decode verification, from the
    /// last scan (`Check broken media`).
    pub(crate) broken_media: Vec<BrokenMedia>,
    /// Hard-link aliases per representative path, from the last scan.
    pub(crate) aliases: BTreeMap<PathBuf, Vec<PathBuf>>,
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
    scan_rx: Option<Receiver<ScanMessage>>,
    /// Token the toolbar's Cancel button sets; the scan worker checks it.
    cancel_flag: Option<Arc<AtomicBool>>,
    /// Token the toolbar's Pause/Resume button toggles; workers wait while set.
    pause_flag: Option<Arc<AtomicBool>>,
    /// Whether the Pause button currently shows Resume.
    paused: bool,
    /// Latest progress report: done, total and stage label.
    scan_progress: Option<(usize, usize, &'static str)>,
    /// Per-root progress of the running scan, keyed by root index.
    root_progress: BTreeMap<usize, RootProgress>,
    confirm_move: bool,
    pub(crate) last_moves: Vec<MoveRecord>,
    pub(crate) pending_link: Option<LinkRequest>,
    /// Action the cleanup dropdown applies to the selection.
    cleanup_action: FileAction,
    /// Plan shown in the cleanup preview window, if any.
    action_preview: Option<ActionPlan>,
    /// The preview's Execute turned into a confirmation step.
    action_confirm: bool,
    /// Permanent deletion additionally needs this explicit check.
    delete_confirmed: bool,
    /// Where the report export writes; CSV shares its stem.
    export_path: String,
    session_path: String,
    pub(crate) dark_mode: bool,
    pub(crate) dark_mode_preference: Option<bool>,
    pub(crate) settings: GuiSettings,
    pub(crate) settings_open: bool,
    pub(crate) settings_search: String,
    /// Action whose shortcut is being captured from the next key press.
    pub(crate) capturing_shortcut: Option<ShortcutAction>,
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
    /// Member index shown by Single compare mode.
    pub(crate) compare_focus: usize,
    /// Swipe split position (0..=1) in Swipe compare mode.
    pub(crate) compare_swipe: f32,
    /// Keeps the diff overlay on without hovering.
    pub(crate) compare_pinned: bool,
    /// Group the pin belongs to; the pin is cleared when another group is drawn.
    pub(crate) compare_pinned_group: Option<usize>,
    /// Ignored-group entries shown by the settings manager; `None` until the
    /// section is first drawn, then reloaded after every command.
    pub(crate) ignored_groups_view: Option<Vec<Vec<String>>>,
    /// Whether the cache database viewer window is open.
    pub(crate) db_viewer_open: bool,
    /// Rows shown by the database viewer, reloaded from the cache.
    pub(crate) db_rows: Vec<CachedFile>,
    /// Path filter of the database viewer.
    pub(crate) db_search: String,
    /// Destination path typed into the database viewer's relink field.
    pub(crate) db_edit_path: String,
    /// Outcome of the last database viewer operation.
    pub(crate) db_status: String,
    /// Draft name typed into the toolbar's preset row.
    preset_name: String,
}

/// How a duplicate is replaced with a link to its keeper.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LinkKind {
    Hardlink,
    Symlink,
    Reflink,
}

impl LinkKind {
    /// Lowercase name used in status lines, buttons and window titles.
    pub(crate) fn label(self) -> &'static str {
        match self {
            LinkKind::Hardlink => "hardlink",
            LinkKind::Symlink => "symlink",
            LinkKind::Reflink => "reflink",
        }
    }
}

/// A link replacement waiting for the user's confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkRequest {
    pub(crate) kind: LinkKind,
    pub(crate) keeper: PathBuf,
    pub(crate) member: PathBuf,
}

/// Link replacement is refused when either side is an original, unless forced.
fn link_allowed(keeper: &Path, member: &Path, originals: &[PathBuf], force: bool) -> bool {
    force || !(is_under_any(keeper, originals) || is_under_any(member, originals))
}

/// A reflink only writes the member's data: the keeper is just the clone
/// source, so only the member's originals state is protected.
fn reflink_allowed(member: &Path, originals: &[PathBuf]) -> bool {
    !is_under_any(member, originals)
}

/// Roots typed into the folder field: `;`-separated, trimmed, empty parts
/// dropped.
pub(crate) fn split_roots(input: &str) -> Vec<PathBuf> {
    input
        .split(';')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// Ctrl on Windows/Linux is Command on macOS; a saved `ctrl` flag means
/// either, the way egui's `Modifiers::command` does.
fn ctrl_like(modifiers: egui::Modifiers) -> bool {
    modifiers.ctrl || modifiers.command
}

/// Whether `key` with `modifiers` is exactly `binding`: the key name must
/// parse back to `key` and every modifier flag must agree, so a binding
/// without Shift does not fire while Shift is held.
pub fn binding_matches(binding: &KeyBinding, key: egui::Key, modifiers: egui::Modifiers) -> bool {
    egui::Key::from_name(&binding.key) == Some(key)
        && binding.ctrl == ctrl_like(modifiers)
        && binding.alt == modifiers.alt
        && binding.shift == modifiers.shift
}

/// What a key press means while a shortcut is being captured.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Capture {
    /// The key becomes the new binding.
    Binding(KeyBinding),
    /// Escape: the old binding stays.
    Cancelled,
    /// Only a modifier went down: wait for the real key.
    Pending,
}

/// Keys that only modify other keys.
fn is_modifier_key(key: egui::Key) -> bool {
    matches!(
        key,
        egui::Key::ShiftLeft
            | egui::Key::ShiftRight
            | egui::Key::ControlLeft
            | egui::Key::ControlRight
            | egui::Key::AltLeft
            | egui::Key::AltRight
            | egui::Key::SuperLeft
            | egui::Key::SuperRight
    )
}

/// Interprets a key press during a shortcut capture: Escape cancels, a
/// modifier key alone waits and anything else becomes a binding carrying the
/// modifiers held at that moment.
pub fn captured_binding(key: egui::Key, modifiers: egui::Modifiers) -> Capture {
    if key == egui::Key::Escape {
        return Capture::Cancelled;
    }
    if is_modifier_key(key) {
        return Capture::Pending;
    }
    Capture::Binding(KeyBinding {
        key: key.name().to_string(),
        ctrl: ctrl_like(modifiers),
        alt: modifiers.alt,
        shift: modifiers.shift,
    })
}

/// Removes this frame's pressed keys from the input while a shortcut is being
/// captured and returns the first one that is a real binding key (a modifier
/// alone is skipped). Every pressed key is consumed so nothing leaks into the
/// results shortcuts.
fn take_capture_key(ctx: &egui::Context) -> Option<(egui::Key, egui::Modifiers)> {
    ctx.input_mut(|input| {
        let mut chosen = None;
        input.events.retain(|event| match event {
            egui::Event::Key {
                key,
                pressed: true,
                modifiers,
                ..
            } => {
                if chosen.is_none() && (*key == egui::Key::Escape || !is_modifier_key(*key)) {
                    chosen = Some((*key, *modifiers));
                }
                false
            }
            _ => true,
        });
        chosen
    })
}

impl GuiApp {
    pub fn new(root: Option<PathBuf>, ctx: &egui::Context) -> Self {
        let db = std::env::current_dir()
            .unwrap_or_default()
            .join("videoduplicate.db");
        let mut app = Self::new_with_db(root, db, ctx);
        app.start_scan();
        app
    }

    /// Test-only constructor: an explicit database path and no initial scan, so
    /// a harness can drive the whole app from a tempdir.
    #[cfg(test)]
    pub(crate) fn new_for_test(root: PathBuf, db: PathBuf, ctx: &egui::Context) -> Self {
        Self::new_with_db(Some(root), db, ctx)
    }

    fn new_with_db(root: Option<PathBuf>, db: PathBuf, ctx: &egui::Context) -> Self {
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
        let roots = split_roots(&root_input);
        let root = roots
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from(root_input.trim()));
        let dark_mode_preference = settings.dark_mode;
        if let Some(dark) = dark_mode_preference {
            ctx.set_theme(if dark {
                egui::Theme::Dark
            } else {
                egui::Theme::Light
            });
        }
        Self {
            root,
            roots,
            root_input,
            reference_input: settings.reference_input.clone(),
            originals_input: String::new(),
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
            broken_media: Vec::new(),
            aliases: BTreeMap::new(),
            selected: HashSet::new(),
            selection_undo: SelectionUndoStack::new(50),
            keepers: HashMap::new(),
            keeper_memo: KeeperMemo::default(),
            sort_column: SortColumn::Group,
            sort_descending: false,
            focused_group: None,
            status: tr(settings.language, "Ready").to_string(),
            settings_warning: warning,
            preserve_settings_file: preserve_file,
            scanning: false,
            scan_rx: None,
            cancel_flag: None,
            pause_flag: None,
            paused: false,
            scan_progress: None,
            root_progress: BTreeMap::new(),
            confirm_move: false,
            last_moves: Vec::new(),
            pending_link: None,
            cleanup_action: FileAction::MoveToQuarantine,
            action_preview: None,
            action_confirm: false,
            delete_confirmed: false,
            export_path: settings.export_path.clone(),
            session_path: settings.session_path.clone(),
            dark_mode: dark_mode_preference.unwrap_or_else(|| ctx.theme() == egui::Theme::Dark),
            dark_mode_preference,
            settings,
            settings_open: false,
            settings_search: String::new(),
            capturing_shortcut: None,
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
            compare_focus: 0,
            compare_swipe: 0.5,
            compare_pinned: false,
            compare_pinned_group: None,
            ignored_groups_view: None,
            db_viewer_open: false,
            db_rows: Vec::new(),
            db_search: String::new(),
            db_edit_path: String::new(),
            db_status: String::new(),
            preset_name: String::new(),
        }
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
        self.settings.export_path = self.export_path.clone();
        // A file from a newer build or one that failed to parse is backed up
        // before the first save overwrites it, so its fields are not lost.
        let preserve = std::mem::take(&mut self.preserve_settings_file);
        let lang = self.settings.language;
        // A save problem becomes a warning: the scan status line stays intact.
        match self.settings.save_preserving(&self.settings_path, preserve) {
            Ok(Some(backup)) => {
                let note = fill(
                    tr(lang, "Previous settings backed up to {}"),
                    &[&backup.display().to_string()],
                );
                self.settings_warning = Some(match self.settings_warning.take() {
                    Some(warning) => format!("{warning} {note}"),
                    None => note,
                });
            }
            Ok(None) => {}
            Err(err) => {
                self.settings_warning = Some(fill(
                    tr(lang, "Cannot save settings: {}"),
                    &[&err.to_string()],
                ));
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
        let roots = split_roots(&self.root_input);
        let lang = self.settings.language;
        let Some(root) = roots.first().cloned() else {
            self.status = tr(lang, "Enter at least one folder path.").to_string();
            return;
        };
        if let Some(missing) = roots.iter().find(|root| !root.is_dir()) {
            self.status = fill(
                tr(lang, "Not a folder: {}. Choose a folder that exists."),
                &[&missing.display().to_string()],
            );
            return;
        }
        self.root = root;
        self.roots = roots.clone();
        self.aliases.clear();
        // A plan drawn for the previous results must not survive a rescan:
        // its paths could act on files that are no longer duplicates.
        self.action_preview = None;
        self.action_confirm = false;
        self.delete_confirmed = false;
        let config = self.config.clone();
        let db = self.db.clone();
        let (tx, rx) = mpsc::channel();
        self.scan_rx = Some(rx);
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        let pause = Arc::new(AtomicBool::new(false));
        self.pause_flag = Some(pause.clone());
        self.paused = false;
        self.scan_progress = None;
        self.root_progress.clear();
        self.scanning = true;
        self.status = tr(lang, "Scanning...").to_string();

        thread::spawn(move || {
            let result = (|| -> Result<ScanPayload, String> {
                let source = CliFfmpeg::default();
                let mut cache = Cache::open(&db).map_err(|err| {
                    fill(
                        tr(lang, "Cannot open the cache database: {}. Check that the file is writable."),
                        &[&err.to_string()],
                    )
                })?;
                let progress_tx = tx.clone();
                let on_progress = move |progress: ScanProgress| {
                    let _ = progress_tx.send(ScanMessage::Progress {
                        done: progress.done,
                        total: progress.total,
                        stage: stage_label(progress.stage),
                        root: progress.root,
                    });
                };
                let control = ScanControl {
                    cancel: Some(cancel.as_ref()),
                    pause: Some(pause.as_ref()),
                    on_progress: Some(&on_progress),
                };
                let outcome = scan_roots_with_control(&roots, &config, &mut cache, &source, &control)
                    .map_err(|err| {
                        fill(
                            tr(lang, "Scan failed: {}. Check the folder and try again."),
                            &[&format!("{err:#}")],
                        )
                    })?;
                let mut cancelled = outcome.cancelled;
                let mut groups = Vec::new();
                let mut partial_groups = Vec::new();
                let mut note = None;
                if !cancelled {
                    // Thumbnails of vanished or changed files can never be reused:
                    // drop them so the SQLite cache does not grow without bound.
                    let _ = cache.prune_thumbnails();
                    // Pairs the user marked as "not a duplicate" never group again.
                    let ignored: std::collections::HashSet<(String, String)> = cache
                        .ignored_pairs()
                        .map(|pairs| pairs.into_iter().collect())
                        .unwrap_or_default();
                    let reference_folders = config.reference_folders.clone();
                    let folder_states = config.folder_states.clone();
                    let pair_allowed = pair_filter(
                        &ignored,
                        &folder_states,
                        &reference_folders,
                        &roots,
                        config.isolate_roots,
                        &config,
                    );
                    // PDQ has its own grouping pipeline: its groups replace the
                    // pair-comparison ones. The normal entries stay, so metadata and
                    // keeper lookups still work. Both pipelines share the pair
                    // filter, so ignored pairs and two-master pairs never group.
                    if config.fingerprint == FingerprintKind::PDQ {
                        let mut pdq_entries = Vec::new();
                        let mut pdq_errors = Vec::new();
                        for root in &roots {
                            if is_cancelled(Some(cancel.as_ref())) {
                                cancelled = true;
                                break;
                            }
                            if !wait_while_paused(
                                Some(cancel.as_ref()),
                                Some(pause.as_ref()),
                            ) {
                                cancelled = true;
                                break;
                            }
                            let pdq = scan_pdq_collect_with_control(
                                root, &config, &mut cache, &source, &control,
                            )
                            .map_err(|err| {
                                fill(tr(lang, "PDQ scan failed: {}"), &[&format!("{err:#}")])
                            })?;
                            pdq_entries.extend(pdq.entries);
                            pdq_errors.extend(pdq.errors);
                            if pdq.cancelled {
                                cancelled = true;
                                break;
                            }
                        }
                        if !cancelled {
                            groups = compare_pdq_entries_with(&pdq_entries, &config, pair_allowed);
                            note = pdq_note(&pdq_errors, lang);
                        }
                    } else {
                        (groups, note) = compare_entries_for_gui(
                            &outcome.entries,
                            &config,
                            pair_allowed,
                            &mut cache,
                            &source,
                            &tx,
                            Some(cancel.as_ref()),
                            Some(pause.as_ref()),
                            lang,
                        );
                    }
                    // Group-level ignores cover groups that shrank since they
                    // were ignored: drop any group inside one ignore entry.
                    groups =
                        filter_ignored_groups(groups, &cache.ignored_groups().unwrap_or_default());
                    if should_run_partial(
                        config.enable_partial_clip_detection,
                        cancelled,
                        Some(cancel.as_ref()),
                    ) && wait_while_paused(Some(cancel.as_ref()), Some(pause.as_ref()))
                    {
                        send_stage(&tx, ScanStage::Partial, 0, outcome.entries.len());
                        partial_groups = find_partial_clips(&outcome.entries, &config, &source);
                    }
                    // Grouping and partial matching cannot observe the token:
                    // a Cancel pressed during them is only seen here.
                    cancelled = final_cancelled(cancelled, Some(cancel.as_ref()));
                }
                Ok(ScanPayload {
                    entries: outcome.entries,
                    groups,
                    partial_groups,
                    broken: outcome.broken,
                    aliases: outcome.aliases,
                    note,
                    cancelled,
                })
            })();
            let _ = tx.send(ScanMessage::Finished(result));
        });
    }

    /// Resets the scan worker state after it finished or went away.
    fn finish_scan(&mut self) {
        self.scanning = false;
        self.scan_rx = None;
        self.cancel_flag = None;
        self.pause_flag = None;
        self.paused = false;
        self.scan_progress = None;
        self.root_progress.clear();
    }

    /// Drains the scan worker's messages: progress updates the bar, a finished
    /// scan either replaces the results or, when cancelled, keeps the previous
    /// ones and says so.
    fn poll_scan(&mut self) {
        let mut finished = None;
        let mut disconnected = false;
        if let Some(rx) = &self.scan_rx {
            loop {
                match rx.try_recv() {
                    Ok(ScanMessage::Progress {
                        done,
                        total,
                        stage,
                        root,
                    }) => {
                        self.scan_progress = Some((done, total, stage));
                        if let Some(root) = root {
                            self.root_progress.insert(root.index, root);
                        }
                    }
                    Ok(ScanMessage::Finished(result)) => {
                        finished = Some(result);
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        disconnected = true;
                        break;
                    }
                }
            }
        }
        if disconnected {
            let lang = self.settings.language;
            self.status = tr(lang, "Scan worker stopped unexpectedly. Press Scan to retry.")
                .to_string();
            self.finish_scan();
            return;
        }
        let Some(result) = finished else {
            return;
        };
        self.finish_scan();
        let payload = match result {
            Ok(payload) => payload,
            Err(err) => {
                self.status = err;
                return;
            }
        };
        let lang = self.settings.language;
        if !should_replace_results(payload.cancelled) {
            self.status = tr(lang, "Scan cancelled").to_string();
            return;
        }
        let ScanPayload {
            entries,
            groups,
            partial_groups,
            broken,
            aliases,
            note,
            ..
        } = payload;
        let mut status = fill(
            tr(lang, "{}, {}, {}"),
            &[
                &count_noun(entries.len(), tr(lang, "file"), tr(lang, "files")),
                &count_noun(
                    groups.len(),
                    tr(lang, "duplicate group"),
                    tr(lang, "duplicate groups"),
                ),
                &count_noun(
                    partial_groups.len(),
                    tr(lang, "partial clip group"),
                    tr(lang, "partial clip groups"),
                ),
            ],
        );
        if let Some(note) = note {
            status.push_str(if lang == Lang::Japanese { "。" } else { "; " });
            status.push_str(&note);
        }
        self.status = status;
        self.entries = entries;
        self.groups = groups;
        self.partial_groups = partial_groups;
        self.broken_media = broken;
        self.aliases = aliases;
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
        // Fresh results get the chosen keeper strategy applied right away when
        // auto-apply is on; this only re-selects, it never rescans.
        if self.settings.auto_apply_keep {
            if let Some(strategy) = self.settings.keep_strategy {
                self.apply_keep_strategy(strategy);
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

    /// Scanned `(size, mtime)` per path, the facts an action re-verifies
    /// before touching a file.
    fn entry_facts(&self) -> HashMap<PathBuf, (u64, i64)> {
        self.entries
            .iter()
            .map(|entry| (entry.path.clone(), (entry.size, entry.mtime)))
            .collect()
    }

    /// Moves the selected files after re-checking that each one is unchanged
    /// since it was scanned, keeps at least one file per group, writes an audit
    /// log and remembers the moves for undo.
    fn execute_move(&mut self) {
        self.confirm_move = false;
        self.refresh_keeper_memo();
        let facts = self.entry_facts();
        let plan = actions::plan(
            &self.groups,
            self.keeper_memo.effective(),
            &self.selected,
            FileAction::MoveToQuarantine,
            &facts,
            &self.config.originals_folders,
        );
        if plan.actions.is_empty() {
            let lang = self.settings.language;
            self.status = tr(lang, "Nothing to move: every group keeps at least one file.")
                .to_string();
            return;
        }

        // The plan knows the originals; each root's quarantine folder diff
        // tells where each one landed, so the batch stays undoable and
        // auditable even when the scan covered several roots.
        let quarantines: Vec<(PathBuf, BTreeSet<PathBuf>)> = self
            .roots
            .iter()
            .map(|root| {
                (
                    root.clone(),
                    quarantine_files(&root.join(QUARANTINE_DIR_NAME)),
                )
            })
            .collect();
        let report = actions::execute_in_roots(&self.roots, &plan, false);
        for path in &report.done {
            self.selected.remove(path);
        }
        let records = pair_moved_files_per_root(&self.roots, &quarantines, &report.done, &facts);

        let lang = self.settings.language;
        let mut errors: Vec<String> = report
            .failed
            .iter()
            .map(|(path, err)| format!("{}: {err}", path.display()))
            .collect();
        if records.len() < report.done.len() {
            errors.push(fill(
                tr(lang, "{} moved file(s) could not be recorded for undo"),
                &[&(report.done.len() - records.len()).to_string()],
            ));
        }
        if !records.is_empty() {
            let log = self
                .db
                .parent()
                .map(|parent| parent.join("videoduplicate_moves.csv"))
                .unwrap_or_else(|| PathBuf::from("videoduplicate_moves.csv"));
            if let Err(err) = append_move_log(&log, &records) {
                errors.push(fill(tr(lang, "audit log: {}"), &[&err.to_string()]));
            }
        }

        let moved = count_noun(records.len(), tr(lang, "file"), tr(lang, "files"));
        self.status = if errors.is_empty() {
            fill(tr(lang, "Moved {} to .duplicates"), &[&moved])
        } else {
            fill(
                tr(lang, "Moved {}; problems: {}"),
                &[&moved, &errors.join("; ")],
            )
        };
        self.last_moves = records;
        if !report.done.is_empty() {
            self.start_scan();
        }
    }

    /// Current cleanup plan for the selection: the same keeper protection as
    /// the move flow, with the action picked in the toolbar. Reference-folder
    /// members are never planned, even if a group slipped through.
    fn plan_cleanup(&mut self) -> ActionPlan {
        self.refresh_keeper_memo();
        let plan = actions::plan(
            &self.groups,
            self.keeper_memo.effective(),
            &self.selected,
            self.cleanup_action.clone(),
            &self.entry_facts(),
            &self.config.originals_folders,
        );
        without_reference_actions(
            plan,
            &self.config.folder_states,
            &self.config.reference_folders,
        )
    }

    /// Draws the cleanup preview window: the planned actions, their reclaimed
    /// bytes, and the confirmation step before anything runs.
    fn show_cleanup_window(&mut self, ctx: &egui::Context) {
        let Some(plan) = self.action_preview.clone() else {
            return;
        };
        let mut open = true;
        let mut execute = false;
        let mut back = false;
        let lang = self.settings.language;
        egui::Window::new(tr(lang, "Cleanup plan"))
            .collapsible(false)
            .resizable(true)
            .open(&mut open)
            .show(ctx, |ui| {
                if plan.actions.is_empty() {
                    ui.label(tr(lang, "Nothing to do: every group keeps at least one file."));
                    return;
                }
                ui.label(fill(
                    tr(lang, "{} file(s), {} reclaimable"),
                    &[
                        &plan.actions.len().to_string(),
                        &human_size(plan.reclaimed_bytes),
                    ],
                ));
                egui::ScrollArea::vertical()
                    .max_height(240.0)
                    .show(ui, |ui| {
                        for planned in &plan.actions {
                            ui.horizontal(|ui| {
                                ui.small(tr(lang, cleanup_label(&planned.action)));
                                ui.monospace(planned.path.display().to_string());
                                ui.weak(human_size(planned.size));
                            });
                        }
                    });
                ui.separator();
                let deleting = plan
                    .actions
                    .iter()
                    .any(|planned| planned.action == FileAction::Delete);
                if self.action_confirm {
                    ui.label(fill(
                        tr(lang, "Run these {} action(s)?"),
                        &[&plan.actions.len().to_string()],
                    ));
                    if deleting {
                        ui.checkbox(
                            &mut self.delete_confirmed,
                            tr(lang, "Permanently delete these files (cannot be undone)"),
                        );
                    }
                    let can_run = !deleting || self.delete_confirmed;
                    ui.horizontal(|ui| {
                        if ui
                            .add_enabled(can_run, egui::Button::new(tr(lang, "Confirm")))
                            .clicked()
                        {
                            execute = true;
                        }
                        if ui.button(tr(lang, "Back")).clicked() {
                            back = true;
                        }
                    });
                } else if ui.button(tr(lang, "Execute")).clicked() {
                    self.action_confirm = true;
                }
            });
        if execute {
            self.execute_cleanup_action();
        }
        if back {
            self.action_confirm = false;
        }
        if !open {
            self.action_preview = None;
            self.action_confirm = false;
            self.delete_confirmed = false;
        }
    }

    /// Runs the previewed plan. Permanent deletion must have been checked
    /// explicitly in the confirmation step.
    fn execute_cleanup_action(&mut self) {
        let Some(preview) = self.action_preview.take() else {
            return;
        };
        self.action_confirm = false;
        // Re-derive the plan from the current state: changing the keeper,
        // selection or criteria after the preview must never delete the newly
        // chosen keeper. Only the fresh plan is executed.
        let plan = self.plan_cleanup();
        let lang = self.settings.language;
        if !preview_is_current(&preview, &plan) {
            self.delete_confirmed = false;
            self.status =
                tr(lang, "The cleanup plan changed since the preview; preview again.").to_string();
            return;
        }
        let deleting = plan
            .actions
            .iter()
            .any(|planned| planned.action == FileAction::Delete);
        if deleting && !std::mem::take(&mut self.delete_confirmed) {
            self.action_preview = Some(plan);
            return;
        }
        let report = actions::execute_in_roots(&self.roots, &plan, false);
        let mut status = fill(
            tr(lang, "{} action(s) done, {} reclaimed"),
            &[
                &report.done.len().to_string(),
                &human_size(report.reclaimed_bytes),
            ],
        );
        if !report.failed.is_empty() {
            let failures: Vec<String> = report
                .failed
                .iter()
                .map(|(path, err)| format!("{}: {err}", path.display()))
                .collect();
            status.push_str(&fill(tr(lang, "; problems: {}"), &[&failures.join("; ")]));
        }
        self.status = status;
        if !report.done.is_empty() {
            self.start_scan();
        }
    }

    /// Writes the current results as a JSON or CSV report to the export path.
    fn export_report(&mut self, csv: bool) {
        self.refresh_keeper_memo();
        let mut report = ReportData::capture_with_broken(
            &self.roots,
            &self.config,
            &self.entries,
            &self.groups,
            &self.partial_groups,
            &self.broken_media,
        );
        // The CSV marks a keeper per group: write the same one the table shows.
        for (index, keeper) in self.keeper_memo.effective().iter().enumerate() {
            if let (Some(group), Some(keeper)) = (report.groups.get_mut(index), keeper) {
                group.keeper = Some(keeper.to_string_lossy().into_owned());
            }
        }
        let (json_path, csv_path) = report_paths(&self.export_path);
        let path = if csv { csv_path } else { json_path };
        let result = if csv {
            report.write_csv(&path)
        } else {
            report.write_json(&path)
        };
        match result {
            Ok(()) => {
                let lang = self.settings.language;
                self.status = fill(
                    tr(lang, "Report written to {}"),
                    &[&path.display().to_string()],
                );
                self.persist_settings();
            }
            Err(err) => {
                let lang = self.settings.language;
                self.status = fill(
                    tr(lang, "Cannot write {}: {}"),
                    &[&path.display().to_string(), &err.to_string()],
                )
            }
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
        let lang = self.settings.language;
        self.status = if errors.is_empty() {
            tr(lang, "Move undone").to_string()
        } else {
            fill(tr(lang, "Undo problems: {}"), &[&errors.join("; ")])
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
            Ok(()) => {
                let lang = self.settings.language;
                self.status = fill(tr(lang, "Session saved to {}"), &[&self.session_path]);
            }
            Err(err) => {
                let lang = self.settings.language;
                self.status = fill(
                    tr(
                        lang,
                        "Cannot save session: {}. Check that the folder exists and is writable.",
                    ),
                    &[&err.to_string()],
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
                self.aliases.clear();
                self.broken_media.clear();
                self.action_preview = None;
                self.keeper_memo.invalidate();
                self.clamp_focused_group();
                let lang = self.settings.language;
                self.status = fill(
                    tr(lang, "Loaded {} from {}"),
                    &[
                        &count_noun(self.groups.len(), tr(lang, "group"), tr(lang, "groups")),
                        &self.session_path,
                    ],
                );
            }
            Err(err) => {
                let lang = self.settings.language;
                self.status = fill(
                    tr(
                        lang,
                        "Cannot load session: {}. Check the path and that the file is valid JSON.",
                    ),
                    &[&err.to_string()],
                )
            }
        }
    }

    /// Runs a confirmed link replacement: a hardlink honors the
    /// `force_hardlink` setting, a symlink is never forced.
    fn execute_link(&mut self, request: LinkRequest) {
        self.pending_link = None;
        let LinkRequest {
            kind,
            keeper,
            member,
        } = request;
        let force = kind == LinkKind::Hardlink && self.config.force_hardlink;
        // A reflink only writes the member: the keeper side may be inside an
        // originals folder (it is only read), but the member must never lose
        // its original content.
        let allowed = if kind == LinkKind::Reflink {
            reflink_allowed(&member, &self.config.originals_folders)
        } else {
            link_allowed(&keeper, &member, &self.config.originals_folders, force)
        };
        if !allowed {
            let lang = self.settings.language;
            let hint = if kind == LinkKind::Hardlink {
                tr(lang, " Enable force hardlink to override.")
            } else {
                ""
            };
            self.status = fill(
                tr(
                    lang,
                    "Refusing to replace {} with a {}: it is inside an originals folder.{}",
                ),
                &[
                    &member.display().to_string(),
                    tr(lang, kind.label()),
                    hint,
                ],
            );
            return;
        }
        let result = match kind {
            LinkKind::Hardlink if force => replace_with_hardlink_force(&keeper, &member),
            LinkKind::Hardlink => replace_with_hardlink(&keeper, &member),
            LinkKind::Symlink => replace_with_symlink(&keeper, &member),
            LinkKind::Reflink => reflink_replace(&keeper, &member),
        };
        match result {
            Ok(()) => {
                self.start_scan();
                let lang = self.settings.language;
                let suffix = if self.scanning {
                    tr(lang, "; rescanning...")
                } else {
                    ""
                };
                self.status = fill(
                    tr(lang, "{} is now a {} to {}{}"),
                    &[
                        &member.display().to_string(),
                        tr(lang, kind.label()),
                        &keeper.display().to_string(),
                        suffix,
                    ],
                );
            }
            Err(err) => {
                // A reflink can fail after it already changed the duplicate
                // (a failed tail trim), so it must not claim nothing changed.
                let lang = self.settings.language;
                let suffix = if kind == LinkKind::Reflink {
                    ""
                } else {
                    tr(lang, " Nothing was changed.")
                };
                self.status = fill(
                    tr(lang, "Replace with {} failed for {}: {}.{}"),
                    &[
                        tr(lang, kind.label()),
                        &member.display().to_string(),
                        &err.to_string(),
                        suffix,
                    ],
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
        // The settings manager's list is now stale: reload it on next draw.
        self.ignored_groups_view = None;
        let paths: Vec<String> = group
            .paths
            .iter()
            .map(|path| path.to_string_lossy().to_string())
            .collect();
        match Cache::open(&self.db) {
            Ok(cache) => {
                let _ = cache.ignore_group(&paths);
                let lang = self.settings.language;
                self.status = fill(
                    tr(lang, "Ignored {}"),
                    &[&count_noun(paths.len(), tr(lang, "file"), tr(lang, "files"))],
                );
                self.start_scan();
            }
            Err(err) => {
                let lang = self.settings.language;
                self.status = fill(
                    tr(lang, "Cannot open cache: {}. Check the database path."),
                    &[&err.to_string()],
                )
            }
        }
    }

    /// Reloads the ignored-group list from the cache into `ignored_groups_view`.
    /// A cache that cannot be opened shows an empty list, like a fresh one.
    pub(crate) fn refresh_ignored_groups(&mut self) {
        self.ignored_groups_view = Some(
            Cache::open(&self.db)
                .and_then(|cache| cache.ignored_groups())
                .unwrap_or_default(),
        );
    }

    /// Applies a manager command to the cache, reloads the view and rescans:
    /// the ignore list changes which groups are reported.
    pub(crate) fn handle_ignored_groups_command(&mut self, command: IgnoredGroupsCommand) {
        if command == IgnoredGroupsCommand::None {
            return;
        }
        let outcome = Cache::open(&self.db).and_then(|cache| match command {
            IgnoredGroupsCommand::Clear => cache.clear_ignored_groups(),
            IgnoredGroupsCommand::Prune => cache.prune_ignored_groups().map(|_| ()),
            IgnoredGroupsCommand::None => Ok(()),
        });
        match outcome {
            Ok(()) => {
                self.refresh_ignored_groups();
                self.start_scan();
            }
            Err(err) => {
                let lang = self.settings.language;
                self.status = fill(
                    tr(lang, "Cannot update ignored groups: {}"),
                    &[&err.to_string()],
                )
            }
        }
    }

    /// Reloads the viewer rows from the cache, filtered by `db_search`.
    fn reload_db_rows(&mut self) -> rusqlite::Result<()> {
        let cache = Cache::open(&self.db)?;
        self.db_rows = if self.db_search.trim().is_empty() {
            cache.list_files(None)?
        } else {
            cache.search_files(&self.db_search)?
        };
        Ok(())
    }

    /// Reloads the database viewer rows from the cache: the search text
    /// filters by path, an empty search lists every cached file.
    pub(crate) fn refresh_db_rows(&mut self) {
        let lang = self.settings.language;
        match self.reload_db_rows() {
            Ok(()) => {
                self.db_status = count_noun(self.db_rows.len(), tr(lang, "file"), tr(lang, "files"))
            }
            Err(err) => self.db_read_error(err),
        }
    }

    /// Shows a cache read error in the database viewer's status line.
    fn db_read_error(&mut self, err: rusqlite::Error) {
        let lang = self.settings.language;
        self.db_rows.clear();
        self.db_status = fill(
            tr(lang, "Cannot read the cache database: {}"),
            &[&err.to_string()],
        );
    }

    /// Applies one database viewer command to the cache, then reloads the
    /// rows so indices always refer to what is shown.
    pub(crate) fn handle_db_viewer_command(&mut self, command: DbViewerCommand) {
        let lang = self.settings.language;
        match command {
            DbViewerCommand::None => return,
            DbViewerCommand::Refresh => {
                self.refresh_db_rows();
                return;
            }
            DbViewerCommand::PruneMissing => {
                match Cache::open(&self.db).and_then(|cache| cache.prune_missing()) {
                    Ok(removed) => {
                        self.db_status = fill(
                            tr(lang, "Pruned {} missing file(s)"),
                            &[&removed.to_string()],
                        )
                    }
                    Err(err) => self.db_error(err),
                }
            }
            DbViewerCommand::Delete(index) => {
                let Some(path) = self.db_rows.get(index).map(|row| row.path.clone()) else {
                    return;
                };
                match Cache::open(&self.db).and_then(|cache| cache.delete_file(&path)) {
                    Ok(()) => {
                        self.db_status = fill(tr(lang, "Removed {} from the cache"), &[&path])
                    }
                    Err(err) => self.db_error(err),
                }
            }
            DbViewerCommand::Relink(index) => {
                let Some(old) = self.db_rows.get(index).map(|row| row.path.clone()) else {
                    return;
                };
                let new = self.db_edit_path.trim().to_string();
                if new.is_empty() {
                    self.db_status = tr(lang, "Enter the new path first.").to_string();
                    return;
                }
                match Cache::open(&self.db) {
                    Ok(mut cache) => {
                        // Paths compare case-insensitively on Windows, so a
                        // differently-cased path is still the same cached file.
                        let clash = cache.list_files(None).map(|rows| {
                            rows.iter()
                                .any(|other| other.path.eq_ignore_ascii_case(&new))
                        });
                        match clash {
                            Ok(true) => {
                                self.db_status = fill(tr(lang, "Already in the cache: {}"), &[&new])
                            }
                            Ok(false) => match cache.relink(&old, &new) {
                                Ok(()) => {
                                    self.db_status =
                                        fill(tr(lang, "Relinked {} to {}"), &[&old, &new])
                                }
                                Err(err) => self.db_error(err),
                            },
                            Err(err) => self.db_error(err),
                        }
                    }
                    Err(err) => self.db_error(err),
                }
            }
        }
        // The list may have changed: reload it, but keep the operation's
        // message unless the reload itself fails.
        if let Err(err) = self.reload_db_rows() {
            self.db_read_error(err);
        }
    }

    /// Shows a cache error in the database viewer's status line.
    fn db_error(&mut self, err: rusqlite::Error) {
        let lang = self.settings.language;
        self.db_status = fill(
            tr(lang, "Cannot update the cache database: {}"),
            &[&err.to_string()],
        );
    }

    /// Draws the cache database viewer window when it is open, applying the
    /// command its section returned.
    fn show_db_viewer_window(&mut self) {
        if !self.db_viewer_open {
            return;
        }
        let ctx = self.ctx.clone();
        let lang = self.settings.language;
        let mut open = self.db_viewer_open;
        let mut command = DbViewerCommand::None;
        egui::Window::new(tr(lang, "Database"))
            .open(&mut open)
            .resizable(true)
            .default_width(780.0)
            .show(&ctx, |ui| {
                command = db_viewer_section(
                    ui,
                    &self.db_rows,
                    &mut self.db_search,
                    &mut self.db_edit_path,
                );
                if !self.db_status.is_empty() {
                    ui.separator();
                    ui.label(&self.db_status);
                }
            });
        self.db_viewer_open = open;
        self.handle_db_viewer_command(command);
    }

    /// Reference folders hold master copies: a pair with both files inside
    /// them is never reported. They are saved with the other settings.
    fn reference_section(&mut self, ui: &mut egui::Ui) {
        let lang = self.settings.language;
        ui.horizontal(|ui| {
            ui.label(tr(lang, "Reference folder:"));
            ui.add(
                egui::TextEdit::singleline(&mut self.reference_input)
                    .desired_width(380.0)
                    .hint_text(tr(lang, "Folder with master copies")),
            );
            let can_add = !self.scanning && !self.reference_input.trim().is_empty();
            if ui
                .add_enabled(can_add, egui::Button::new(tr(lang, "Add reference folder")))
                .on_disabled_hover_text(tr(
                    lang,
                    "Enter a folder path first, and wait for the scan to finish",
                ))
                .clicked()
            {
                let path = PathBuf::from(self.reference_input.trim());
                if self.config.reference_folders.contains(&path) {
                    self.status = fill(
                        tr(lang, "Already a reference folder: {}"),
                        &[&path.display().to_string()],
                    );
                } else {
                    self.config.reference_folders.push(path);
                    self.reference_input.clear();
                    self.start_scan();
                    self.persist_settings();
                }
            }
        });
        if self.config.reference_folders.is_empty() {
            ui.label(tr(lang, "No reference folders: every pair is compared."));
            return;
        }
        // Snapshot the flag and defer the removal: the list closure only
        // borrows `config.reference_folders`, so it must not call `&mut self`.
        let scanning = self.scanning;
        let mut remove: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(lang, "Reference folders:"));
            for (index, folder) in self.config.reference_folders.iter().enumerate() {
                ui.group(|ui| {
                    ui.label(folder.display().to_string());
                    if ui
                        .add_enabled(!scanning, egui::Button::new(tr(lang, "Remove")))
                        .on_disabled_hover_text(tr(lang, "Wait for the scan to finish"))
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

    /// Originals folders hold the only original copies: their members win the
    /// keeper choice and are never cleanup targets. Mirrors the reference
    /// section; changing the list invalidates the keeper memo.
    fn originals_section(&mut self, ui: &mut egui::Ui) {
        let lang = self.settings.language;
        ui.horizontal(|ui| {
            ui.label(tr(lang, "Originals folder:"));
            ui.add(
                egui::TextEdit::singleline(&mut self.originals_input)
                    .desired_width(380.0)
                    .hint_text(tr(lang, "Folder with the original copies")),
            );
            let can_add = !self.scanning && !self.originals_input.trim().is_empty();
            if ui
                .add_enabled(can_add, egui::Button::new(tr(lang, "Add originals folder")))
                .on_disabled_hover_text(tr(
                    lang,
                    "Enter a folder path first, and wait for the scan to finish",
                ))
                .clicked()
            {
                let path = PathBuf::from(self.originals_input.trim());
                if self.config.originals_folders.contains(&path) {
                    self.status = fill(
                        tr(lang, "Already an originals folder: {}"),
                        &[&path.display().to_string()],
                    );
                } else {
                    self.config.originals_folders.push(path);
                    self.originals_input.clear();
                    self.keeper_memo.invalidate();
                    self.start_scan();
                    self.persist_settings();
                }
            }
        });
        if self.config.originals_folders.is_empty() {
            ui.label(tr(
                lang,
                "No originals folders: the best-quality member is the keeper.",
            ));
            return;
        }
        // Snapshot the flag and defer the removal: the list closure borrows
        // `config.originals_folders`, so it must not call `&mut self`.
        let scanning = self.scanning;
        let mut remove: Option<usize> = None;
        ui.horizontal_wrapped(|ui| {
            ui.label(tr(lang, "Originals folders:"));
            for (index, folder) in self.config.originals_folders.iter().enumerate() {
                ui.group(|ui| {
                    ui.label(folder.display().to_string());
                    if ui
                        .add_enabled(!scanning, egui::Button::new(tr(lang, "Remove")))
                        .on_disabled_hover_text(tr(lang, "Wait for the scan to finish"))
                        .clicked()
                    {
                        remove = Some(index);
                    }
                });
            }
        });
        if let Some(index) = remove {
            self.config.originals_folders.remove(index);
            self.keeper_memo.invalidate();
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
        let (effective, best) = resolve_keepers(
            &self.groups,
            &self.keepers,
            &entries_by_path,
            &criteria,
            &self.config.originals_folders,
        );
        self.keeper_memo.store(criteria, effective, best);
    }

    /// Records the current selection so a later Ctrl+Z can restore it. Called
    /// right before the results table applies manual checkbox toggles.
    pub(crate) fn snapshot_selection(&mut self) {
        self.selection_undo.push(&self.selected);
    }

    /// Re-picks every group's keeper with `strategy` and selects everything
    /// else. The selection change is undoable with Ctrl+Z.
    pub(crate) fn apply_keep_strategy(&mut self, strategy: KeepStrategy) {
        self.refresh_keeper_memo();
        self.snapshot_selection();
        let criteria = self.quality_criteria();
        let infos = member_infos(&self.entries);
        let keepers = auto_keepers(&self.groups, &infos, &criteria, strategy);
        merge_keepers(&mut self.keepers, keepers);
        self.keeper_memo.invalidate();
        self.refresh_keeper_memo();
        self.selected = select_all_but(&self.groups, self.keeper_memo.effective());
    }

    /// Applies one named preset: its keeper strategy and quality criteria,
    /// then the same keeper re-pick as the strategy row's Apply.
    pub(crate) fn apply_selection_preset(&mut self, preset: &SelectionPreset) {
        self.settings.keep_strategy = Some(preset.strategy);
        self.settings.quality_order = preset.quality_order.clone();
        self.settings.quality_disabled = preset.quality_disabled.clone();
        self.apply_keep_strategy(preset.strategy);
    }

    /// Applies a key pressed while a shortcut is being captured: a full
    /// binding is assigned (swapping with the action that had it), Escape
    /// cancels and a modifier alone keeps waiting. The key event is consumed
    /// so the results shortcuts do not also act on it. Returns whether a
    /// binding changed and must be saved.
    pub(crate) fn poll_shortcut_capture(&mut self, ctx: &egui::Context) -> bool {
        if !self.settings_open {
            self.capturing_shortcut = None;
            return false;
        }
        let Some(action) = self.capturing_shortcut else {
            return false;
        };
        let Some((key, modifiers)) = take_capture_key(ctx) else {
            return false;
        };
        match captured_binding(key, modifiers) {
            Capture::Binding(binding) => {
                self.settings.shortcuts.assign(action, binding);
                self.capturing_shortcut = None;
                true
            }
            Capture::Cancelled => {
                self.capturing_shortcut = None;
                false
            }
            Capture::Pending => false,
        }
    }

    /// Restores the selection from before the last bulk change. Text fields
    /// keep the undo key for their own editing history.
    fn undo_selection_shortcut(&mut self, ctx: &egui::Context) {
        // Only text edits consume the undo key: a focused checkbox or button
        // must not block the selection undo.
        if ctx.text_edit_focused() {
            return;
        }
        let binding = &self.settings.shortcuts.undo_selection;
        let pressed = egui::Key::from_name(&binding.key).is_some_and(|key| {
            ctx.input(|input| {
                input.key_pressed(key) && binding_matches(binding, key, input.modifiers)
            })
        });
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
        let lang = self.settings.language;
        egui::CollapsingHeader::new(fill(
            tr(lang, "Partial clips ({})"),
            &[&self.partial_groups.len().to_string()],
        ))
        .show(ui, |ui| {
            if self.partial_groups.is_empty() {
                ui.label(tr(lang, "No partial clips found in this folder."));
            }
            for group in &self.partial_groups {
                ui.group(|ui| {
                    ui.label(fill(
                        tr(lang, "Source: {}"),
                        &[&group.source.display().to_string()],
                    ));
                    for clip in &group.clips {
                        ui.label(fill(
                            tr(lang, "  {}  offset {}s  similarity {}%"),
                            &[
                                &clip.path.display().to_string(),
                                &format!("{:.0}", clip.offset_seconds),
                                &format!("{:.1}", clip.similarity * 100.0),
                            ],
                        ));
                    }
                });
            }
        });
    }

    /// Files the last scan found broken, shown below the results. Hidden while
    /// verification is off and nothing was found, so the default screen stays
    /// quiet; the header always carries the count.
    fn broken_media_section(&self, ui: &mut egui::Ui) {
        if !self.config.verify_media_decode && self.broken_media.is_empty() {
            return;
        }
        let lang = self.settings.language;
        egui::CollapsingHeader::new(fill(
            tr(lang, "Broken media ({})"),
            &[&self.broken_media.len().to_string()],
        ))
        .show(ui, |ui| {
            if self.broken_media.is_empty() {
                ui.label(tr(lang, "No broken media found in this folder."));
            }
            for broken in &self.broken_media {
                ui.group(|ui| {
                    ui.monospace(broken.path.display().to_string());
                    ui.weak(&broken.reason);
                });
            }
        });
    }
}

impl eframe::App for GuiApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_scan();
        self.poll_thumbs();
        if self.poll_shortcut_capture(ui.ctx()) {
            self.persist_settings();
        }
        self.undo_selection_shortcut(ui.ctx());
        if self.scanning || !self.thumb_pending.is_empty() {
            ui.ctx().request_repaint_after(Duration::from_millis(250));
        }
        // The active theme follows the OS until the user picks one: read it
        // back every frame so the checkbox always shows what is displayed.
        self.dark_mode = ui.ctx().theme() == egui::Theme::Dark;
        let lang = self.settings.language;
        // Sections without a language argument (the database viewer) read it here.
        set_db_viewer_lang(ui.ctx(), lang);

        ui.horizontal_wrapped(|ui| {
            ui.label(tr(lang, "Folder:"));
            ui.add(egui::TextEdit::singleline(&mut self.root_input).desired_width(380.0));
            if ui
                .add_enabled(!self.scanning, egui::Button::new(tr(lang, "Scan")))
                .clicked()
            {
                self.start_scan();
            }
            if self.scanning {
                let (done, total, stage) = self.scan_progress.unwrap_or((0, 0, "Scanning"));
                ui.vertical(|ui| {
                    ui.add(
                        egui::ProgressBar::new(progress_fraction(done, total))
                            .desired_width(180.0)
                            .text(format!("{} {done}/{total}", tr(lang, stage))),
                    );
                    root_progress_rows(ui, &self.roots, &self.root_progress);
                });
                if ui.button(tr(lang, "Cancel")).clicked() {
                    if let Some(cancel) = &self.cancel_flag {
                        cancel.store(true, Ordering::SeqCst);
                    }
                }
                let pause_label = if self.paused {
                    tr(lang, "Resume")
                } else {
                    tr(lang, "Pause")
                };
                if ui.button(pause_label).clicked() {
                    self.paused = !self.paused;
                    if let Some(pause) = &self.pause_flag {
                        pause.store(self.paused, Ordering::SeqCst);
                    }
                }
            }
            let mut chosen = self.profile;
            egui::ComboBox::from_label(tr(lang, "Profile"))
                .selected_text(tr(lang, self.profile.label()))
                .show_ui(ui, |ui| {
                    for profile in [
                        Profile::Default,
                        Profile::PHash,
                        Profile::Combined,
                        Profile::PartialClips,
                    ] {
                        ui.selectable_value(&mut chosen, profile, tr(lang, profile.label()));
                    }
                });
            if chosen != self.profile {
                self.profile = chosen;
                self.profile.apply(&mut self.config);
                self.start_scan();
                self.persist_settings();
            }
            let current_strategy = self.settings.keep_strategy.unwrap_or(KeepStrategy::Best);
            let mut strategy = current_strategy;
            let mut auto_apply = self.settings.auto_apply_keep;
            let keep_response = keep_strategy_row(ui, &mut strategy, &mut auto_apply, lang);
            let keep_changed =
                strategy != current_strategy || auto_apply != self.settings.auto_apply_keep;
            if keep_changed {
                self.settings.keep_strategy = Some(strategy);
                self.settings.auto_apply_keep = auto_apply;
            }
            if keep_response == KeepRowResponse::Apply {
                self.settings.keep_strategy = Some(strategy);
                self.apply_keep_strategy(strategy);
            }
            if keep_changed || keep_response == KeepRowResponse::Apply {
                self.persist_settings();
            }
            let mut preset_active = self.settings.active_preset.clone();
            let preset_command = presets_row(
                ui,
                &self.settings.selection_presets,
                &mut preset_active,
                &mut self.preset_name,
                lang,
            );
            self.settings.active_preset = preset_active;
            match preset_command {
                PresetCommand::None => {}
                PresetCommand::Apply => {
                    let active = self.settings.active_preset.clone();
                    if let Some(preset) = self
                        .settings
                        .selection_presets
                        .iter()
                        .find(|preset| Some(&preset.name) == active.as_ref())
                        .cloned()
                    {
                        self.apply_selection_preset(&preset);
                        self.persist_settings();
                    }
                }
                PresetCommand::Save => {
                    // The name field wins when filled; otherwise the active
                    // preset is overwritten in place.
                    let name = if self.preset_name.trim().is_empty() {
                        self.settings.active_preset.clone().unwrap_or_default()
                    } else {
                        self.preset_name.trim().to_string()
                    };
                    if !name.is_empty() {
                        let preset = SelectionPreset {
                            name: name.clone(),
                            strategy: self.settings.keep_strategy.unwrap_or(KeepStrategy::Best),
                            quality_order: self.settings.quality_order.clone(),
                            quality_disabled: self.settings.quality_disabled.clone(),
                        };
                        match self
                            .settings
                            .selection_presets
                            .iter_mut()
                            .find(|existing| existing.name == name)
                        {
                            Some(existing) => *existing = preset,
                            None => self.settings.selection_presets.push(preset),
                        }
                        self.settings.active_preset = Some(name);
                        self.persist_settings();
                    }
                }
                PresetCommand::Delete => {
                    if let Some(active) = self.settings.active_preset.take() {
                        self.settings
                            .selection_presets
                            .retain(|preset| preset.name != active);
                        self.persist_settings();
                    }
                }
            }
            if ui
                .checkbox(&mut self.dark_mode, tr(lang, "Dark mode"))
                .changed()
            {
                self.dark_mode_preference = Some(self.dark_mode);
                ui.ctx().set_theme(if self.dark_mode {
                    egui::Theme::Dark
                } else {
                    egui::Theme::Light
                });
                self.persist_settings();
            }
            if ui.button(tr(lang, "Settings")).clicked() {
                self.settings_open = !self.settings_open;
            }
        });
        self.reference_section(ui);
        self.originals_section(ui);
        let mut dismiss_warning = false;
        ui.horizontal(|ui| {
            let can_move = !self.selected.is_empty() && !self.scanning;
            ui.label(tr(lang, "Cleanup:"));
            egui::ComboBox::from_id_salt("cleanup_action")
                .selected_text(tr(lang, cleanup_label(&self.cleanup_action)))
                .show_ui(ui, |ui| {
                    for action in [
                        FileAction::MoveToQuarantine,
                        FileAction::Trash,
                        FileAction::Delete,
                    ] {
                        let label = tr(lang, cleanup_label(&action));
                        ui.selectable_value(&mut self.cleanup_action, action, label);
                    }
                });
            if ui
                .add_enabled(can_move, egui::Button::new(tr(lang, "Preview plan")))
                .on_disabled_hover_text(tr(
                    lang,
                    "Select at least one file, and wait for the scan to finish",
                ))
                .on_hover_text(tr(
                    lang,
                    "Show what the cleanup would do to the selected files",
                ))
                .clicked()
            {
                let plan = self.plan_cleanup();
                self.action_preview = Some(plan);
                self.action_confirm = false;
                self.delete_confirmed = false;
            }
            if ui
                .add_enabled(
                    can_move,
                    egui::Button::new(tr(lang, "Move selected to .duplicates")),
                )
                .on_disabled_hover_text(tr(
                    lang,
                    "Select at least one file, and wait for the scan to finish",
                ))
                .clicked()
            {
                self.confirm_move = true;
            }
            if ui
                .add_enabled(
                    !self.groups.is_empty() && !self.scanning,
                    egui::Button::new(tr(lang, "Select all but keeper")),
                )
                .on_hover_text(tr(
                    lang,
                    "Select every copy except the keeper of each group",
                ))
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
                && ui
                    .add_enabled(!self.scanning, egui::Button::new(tr(lang, "Undo")))
                    .clicked()
            {
                self.undo_last_move();
            }
            // The status label is always mounted, never conditionally removed.
            // egui has no live-region support, so screen readers are not
            // notified when it changes; keeping it persistent lets them read
            // the current status when navigating to it. No request_repaint is
            // needed: a changed label is painted on the next frame anyway.
            ui.label(&self.status);
            if let Some(note) = ai_status_note(&self.config, None, lang) {
                ui.separator();
                ui.weak(note);
            }
            if let Some(warning) = &self.settings_warning {
                ui.separator();
                ui.colored_label(egui::Color32::from_rgb(230, 170, 60), warning);
                if ui.small_button(tr(lang, "Dismiss")).clicked() {
                    dismiss_warning = true;
                }
            }
        });
        if dismiss_warning {
            self.settings_warning = None;
        }
        ui.horizontal(|ui| {
            ui.label(tr(lang, "Session:"));
            ui.add(egui::TextEdit::singleline(&mut self.session_path).desired_width(240.0));
            if ui.button(tr(lang, "Save session")).clicked() {
                self.save_session();
            }
            if ui.button(tr(lang, "Load session")).clicked() {
                self.load_session();
            }
        });
        ui.horizontal(|ui| {
            ui.label(tr(lang, "Export:"));
            let response = ui.add(
                egui::TextEdit::singleline(&mut self.export_path)
                    .desired_width(240.0)
                    .hint_text("report.json"),
            );
            if response.lost_focus() {
                self.persist_settings();
            }
            let can_export = !self.groups.is_empty() || !self.partial_groups.is_empty();
            if ui
                .add_enabled(can_export, egui::Button::new(tr(lang, "Export JSON")))
                .on_disabled_hover_text(tr(lang, "Run a scan with results first"))
                .clicked()
            {
                self.export_report(false);
            }
            if ui
                .add_enabled(can_export, egui::Button::new(tr(lang, "Export CSV")))
                .on_disabled_hover_text(tr(lang, "Run a scan with results first"))
                .clicked()
            {
                self.export_report(true);
            }
        });
        ui.separator();

        if self.confirm_move {
            self.refresh_keeper_memo();
            let movable = movable_paths_protected(
                &self.groups,
                &self.selected,
                self.keeper_memo.effective(),
                &self.config.originals_folders,
            );
            let mut open = true;
            egui::Window::new(tr(lang, "Move to quarantine?"))
                .collapsible(false)
                .resizable(false)
                .open(&mut open)
                .show(ui.ctx(), |ui| {
                    let quarantine_dir = videoduplicate::quarantine::QUARANTINE_DIR_NAME;
                    let destination = if self.roots.len() > 1 {
                        fill(tr(lang, "the {} folder of each root"), &[quarantine_dir])
                    } else {
                        format!("{}\\{quarantine_dir}", self.root.display())
                    };
                    ui.label(fill(
                        tr(lang, "Move {} to {}?"),
                        &[
                            &count_noun(
                                movable.len(),
                                tr(lang, "file"),
                                tr(lang, "files"),
                            ),
                            &destination,
                        ],
                    ));
                    ui.label(tr(lang, "The files are kept on disk and this can be undone."));
                    ui.horizontal(|ui| {
                        if ui.button(tr(lang, "Move files")).clicked() {
                            self.execute_move();
                        }
                        if ui.button(tr(lang, "Cancel")).clicked() {
                            self.confirm_move = false;
                        }
                    });
                });
            if !open {
                self.confirm_move = false;
            }
        }

        if let Some(request) = self.pending_link.clone() {
            let mut open = true;
            egui::Window::new(fill(
                tr(lang, "Replace with {}?"),
                &[tr(lang, request.kind.label())],
            ))
            .collapsible(false)
            .resizable(false)
            .open(&mut open)
            .show(ui.ctx(), |ui| {
                ui.label(fill(
                    tr(lang, "{} will be replaced by a {} to {}."),
                    &[
                        &request.member.display().to_string(),
                        tr(lang, request.kind.label()),
                        &request.keeper.display().to_string(),
                    ],
                ));
                ui.label(tr(
                    lang,
                    "The duplicate's own copy of the data is removed. This cannot be undone here.",
                ));
                ui.horizontal(|ui| {
                    if ui.button(tr(lang, "Replace file")).clicked() {
                        self.execute_link(request.clone());
                    }
                    if ui.button(tr(lang, "Cancel")).clicked() {
                        self.pending_link = None;
                    }
                });
            });
            if !open {
                self.pending_link = None;
            }
        }

        self.show_settings_window();
        self.show_db_viewer_window();
        self.show_cleanup_window(ui.ctx());

        egui::ScrollArea::vertical().show(ui, |ui| {
            crate::results_view::results_section(self, ui);
            if self.config.enable_partial_clip_detection {
                self.partial_section(ui);
            }
            self.broken_media_section(ui);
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
    use egui_kittest::kittest::Queryable;
    use videoduplicate::config::TolerancePreset;
    use videoduplicate::pdq::PdqHash;
    use videoduplicate::pdq_scan::{compare_pdq_entries, PdqEntry};
    use videoduplicate::probe::EntryKind;
    use videoduplicate::quality::QualityCriterion;
    use videoduplicate::settings::Shortcuts;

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
            captured_millis: None,
        }
    }

    /// A cache row, shaped like the helper in cache.rs tests.
    fn file(path: &str, size: u64, mtime: i64, hash: Option<&str>) -> CachedFile {
        CachedFile {
            path: path.to_string(),
            size,
            mtime,
            content_hash: hash.map(str::to_string),
            duration: 10.0,
            kind: EntryKind::Video,
            flags: 0,
            audio_fingerprint: None,
            fp_algorithm: 0,
            fp_version: 0,
            thumbnail_count: 0,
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
    fn root_input_splits_on_semicolons() {
        assert_eq!(
            split_roots(" C:/a ; D:/b ;; "),
            vec![PathBuf::from("C:/a"), PathBuf::from("D:/b")]
        );
        assert_eq!(split_roots(""), Vec::<PathBuf>::new());
    }

    #[test]
    fn profile_switch_preserves_orthogonal_settings() {
        let mut config = Config {
            reference_folders: vec!["D:/masters".into()],
            excluded_dirs: vec!["exports".into()],
            min_file_size: Some(10),
            scan_threads: 1,
            treat_hardlinks_as_one: false,
            force_hardlink: true,
            ..Config::default()
        };
        Profile::PHash.apply(&mut config);
        assert!(config.use_phashing);
        assert_eq!(config.fingerprint, FingerprintKind::PHash);
        for profile in [Profile::Default, Profile::Combined, Profile::PartialClips] {
            let mut other = Config::default();
            profile.apply(&mut other);
            assert_eq!(other.fingerprint, FingerprintKind::Gray, "{profile:?}");
        }
        assert_eq!(config.excluded_dirs, vec!["exports".to_string()]);
        assert_eq!(config.min_file_size, Some(10));
        assert_eq!(config.scan_threads, 1);
        assert!(!config.treat_hardlinks_as_one);
        assert!(config.force_hardlink);
        assert_eq!(config.reference_folders, vec![PathBuf::from("D:/masters")]);
    }

    #[test]
    fn applying_a_preset_keeps_orthogonal_settings() {
        let mut config = Config {
            excluded_dirs: vec!["exports".into()],
            scan_threads: 1,
            ..Config::default()
        };
        videoduplicate::config::TolerancePreset::Strict.apply(&mut config);
        assert_eq!(config.percent, 98.0);
        assert_eq!(config.excluded_dirs, vec!["exports".to_string()]);
        assert_eq!(config.scan_threads, 1);
    }

    #[test]
    fn profile_switch_keeps_every_orthogonal_setting() {
        let mut config = Config {
            reference_folders: vec!["D:/masters".into()],
            excluded_dirs: vec!["exports".into()],
            min_file_size: Some(10),
            max_file_size: Some(20),
            max_depth: Some(3),
            include_hidden_dirs: true,
            scan_threads: 1,
            treat_hardlinks_as_one: false,
            force_hardlink: true,
            ..Config::default()
        };
        Profile::PartialClips.apply(&mut config);
        assert!(config.enable_partial_clip_detection);
        assert_eq!(config.max_file_size, Some(20));
        assert_eq!(config.max_depth, Some(3));
        assert!(config.include_hidden_dirs);
        assert!(config.force_hardlink);
    }

    #[test]
    fn profile_switch_keeps_non_comparison_settings() {
        let mut config = Config {
            verify_media_decode: true,
            enable_ai_similarity: true,
            comparison_side: 16,
            hash_side: 16,
            tolerance_preset: Some(TolerancePreset::Strict),
            ..Config::default()
        };
        Profile::PartialClips.apply(&mut config);
        assert!(config.enable_partial_clip_detection);
        assert!(config.verify_media_decode);
        assert!(config.enable_ai_similarity);
        assert_eq!(config.comparison_side, 16);
        assert_eq!(config.hash_side, 16);
        assert_eq!(config.tolerance_preset, Some(TolerancePreset::Strict));
    }

    #[test]
    fn ai_status_note_covers_pdq_and_failure_cases() {
        let config = Config {
            enable_ai_similarity: true,
            ..Config::default()
        };
        let english = Lang::English;
        assert_eq!(
            ai_status_note(&config, None, english),
            None,
            "the gray pipeline uses AI"
        );
        assert_eq!(
            ai_status_note(&config, Some("boom"), english).as_deref(),
            Some("AI similarity skipped: boom")
        );
        let config = Config {
            fingerprint: FingerprintKind::PDQ,
            ..config
        };
        assert_eq!(
            ai_status_note(&config, None, english).as_deref(),
            Some("AI similarity is not used with the PDQ fingerprint")
        );
        let config = Config {
            enable_ai_similarity: false,
            ..config
        };
        assert_eq!(
            ai_status_note(&config, Some("boom"), english),
            None,
            "off wins"
        );
    }

    #[test]
    fn pdq_errors_collapse_into_one_status_note() {
        assert_eq!(pdq_note(&[], Lang::English), None);
        let errors = vec![
            (PathBuf::from("a.mp4"), "boom".to_string()),
            (PathBuf::from("b.mp4"), "bang".to_string()),
        ];
        let note = pdq_note(&errors, Lang::English).unwrap();
        assert!(note.contains("2"), "count: {note}");
        assert!(note.contains("a.mp4"), "first path: {note}");
        assert!(note.contains("boom"), "first message: {note}");
        assert!(!note.contains("b.mp4"), "later errors are collapsed: {note}");
    }

    #[test]
    fn report_paths_share_the_stem() {
        assert_eq!(
            report_paths("report.json"),
            (PathBuf::from("report.json"), PathBuf::from("report.csv"))
        );
        assert_eq!(
            report_paths(""),
            (PathBuf::from("report.json"), PathBuf::from("report.csv"))
        );
        assert_eq!(
            report_paths("out/scan"),
            (PathBuf::from("out/scan"), PathBuf::from("out/scan.csv"))
        );
    }

    #[test]
    fn moved_files_are_paired_for_undo() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a.mp4");
        let second = dir.path().join("a (1).mp4");
        std::fs::write(&first, b"first").unwrap();
        std::fs::write(&second, b"second").unwrap();
        let mut fresh = vec![first.clone(), second.clone()];
        let done = vec![PathBuf::from("x/a.mp4"), PathBuf::from("y/a.mp4")];

        let records = pair_moved_files(&done, &mut fresh, &HashMap::new());

        assert_eq!(records.len(), 2);
        assert_eq!(records[0].moved, first);
        assert_eq!(records[1].moved, second);
        assert!(fresh.is_empty(), "each quarantine file is paired once");
    }

    #[test]
    fn moved_files_pair_by_size_and_mtime_when_names_differ() {
        let dir = tempfile::tempdir().unwrap();
        let moved = dir.path().join("renamed.mp4");
        std::fs::write(&moved, b"data").unwrap();
        let meta = std::fs::metadata(&moved).unwrap();
        let original = PathBuf::from("other/name.mp4");
        let facts = HashMap::from([(
            original.clone(),
            (meta.len(), mtime_millis(&meta)),
        )]);
        let mut fresh = vec![moved.clone()];

        let records = pair_moved_files(&[original], &mut fresh, &facts);

        assert_eq!(records.len(), 1);
        assert_eq!(records[0].moved, moved);
    }

    fn pdq_entry(path: &str, hash: u64) -> PdqEntry {
        PdqEntry {
            path: PathBuf::from(path),
            duration: 10.0,
            hashes: vec![PdqHash([hash; 4])],
            rotations: Vec::new(),
        }
    }

    #[test]
    fn ignored_pdq_pairs_are_not_grouped() {
        let entries = vec![pdq_entry("a.mp4", 7), pdq_entry("b.mp4", 7)];
        let ignored: HashSet<(String, String)> =
            HashSet::from([("a.mp4".to_string(), "b.mp4".to_string())]);
        let config = Config::default();
        let pair_allowed = pair_filter(&ignored, &[], &[], &[], false, &config);

        assert!(
            compare_pdq_entries_with(&entries, &Config::default(), pair_allowed).is_empty(),
            "an ignored pair must not group in PDQ mode"
        );
        // The unfiltered wrapper keeps the old behavior.
        assert_eq!(compare_pdq_entries(&entries, &Config::default()).len(), 1);
    }

    #[test]
    fn reference_folders_filter_pdq_pairs() {
        let masters = [PathBuf::from("C:/library")];
        let ignored = HashSet::new();
        let config = Config::default();
        let pair_allowed = pair_filter(&ignored, &[], &masters, &[], false, &config);

        assert!(!pair_allowed(
            Path::new("C:/library/a.mp4"),
            Path::new("C:/library/b.mp4")
        ));
        assert!(pair_allowed(
            Path::new("C:/library/a.mp4"),
            Path::new("C:/downloads/c.mp4")
        ));
    }

    #[test]
    fn isolated_roots_only_group_pairs_under_the_same_root() {
        let ignored = HashSet::new();
        let roots = [PathBuf::from("C:/a"), PathBuf::from("C:/b")];
        let config = Config::default();
        let isolated = pair_filter(&ignored, &[], &[], &roots, true, &config);
        assert!(!isolated(Path::new("C:/a/x.mp4"), Path::new("C:/b/y.mp4")));
        assert!(isolated(Path::new("C:/a/x.mp4"), Path::new("C:/a/y.mp4")));
        let open = pair_filter(&ignored, &[], &[], &roots, false, &config);
        assert!(open(Path::new("C:/a/x.mp4"), Path::new("C:/b/y.mp4")));
    }

    #[test]
    fn reference_folder_members_are_never_planned_for_cleanup() {
        let groups = vec![NearDuplicateGroup {
            paths: vec![
                PathBuf::from("C:/library/a.mp4"),
                PathBuf::from("C:/library/b.mp4"),
                PathBuf::from("C:/downloads/c.mp4"),
            ],
            difference: 0.1,
        }];
        let keepers = vec![Some(PathBuf::from("C:/library/a.mp4"))];
        let selected: HashSet<PathBuf> = groups[0].paths.iter().cloned().collect();
        let facts = HashMap::from([
            (PathBuf::from("C:/library/b.mp4"), (10, 1)),
            (PathBuf::from("C:/downloads/c.mp4"), (20, 1)),
        ]);
        let plan = actions::plan(&groups, &keepers, &selected, FileAction::Delete, &facts, &[]);
        assert!(
            plan.actions
                .iter()
                .any(|planned| planned.path == PathBuf::from("C:/library/b.mp4")),
            "without the guard the master is a cleanup target"
        );

        let plan = without_reference_actions(plan, &[], &[PathBuf::from("C:/library")]);

        assert_eq!(
            plan.actions
                .iter()
                .map(|planned| planned.path.clone())
                .collect::<Vec<_>>(),
            vec![PathBuf::from("C:/downloads/c.mp4")]
        );
        assert_eq!(plan.reclaimed_bytes, 20, "reclaimed bytes follow the kept actions");
    }

    #[test]
    fn preview_is_stale_after_a_keeper_change() {
        let groups = vec![NearDuplicateGroup {
            paths: vec![PathBuf::from("a.mp4"), PathBuf::from("b.mp4")],
            difference: 0.0,
        }];
        let selected: HashSet<PathBuf> = groups[0].paths.iter().cloned().collect();
        let facts = HashMap::new();
        let preview = actions::plan(
            &groups,
            &[Some(PathBuf::from("a.mp4"))],
            &selected,
            FileAction::MoveToQuarantine,
            &facts,
            &[],
        );
        let fresh = actions::plan(
            &groups,
            &[Some(PathBuf::from("b.mp4"))],
            &selected,
            FileAction::MoveToQuarantine,
            &facts,
            &[],
        );
        // The keeper move swapped which file is the cleanup target.
        assert_eq!(preview.actions[0].path, PathBuf::from("b.mp4"));
        assert_eq!(fresh.actions[0].path, PathBuf::from("a.mp4"));
        assert!(!preview_is_current(&preview, &fresh));
        assert!(preview_is_current(&preview, &preview.clone()));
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
            resolve_keepers(&groups, &HashMap::new(), &by_path, &criteria, &[]);
        assert_eq!(effective, vec![Some(PathBuf::from("high.mp4"))]);
        assert_eq!(best, vec![Some(1)]);

        // An explicit keeper overrides the quality pick.
        let keepers = HashMap::from([(0, PathBuf::from("low.mp4"))]);
        let (effective, _) = resolve_keepers(&groups, &keepers, &by_path, &criteria, &[]);
        assert_eq!(effective, vec![Some(PathBuf::from("low.mp4"))]);
    }

    #[test]
    fn link_replace_refuses_originals_unless_forced() {
        let originals = [PathBuf::from("backup")];
        assert!(!link_allowed(
            Path::new("backup/a.mp4"),
            Path::new("work/a.mp4"),
            &originals,
            false
        ));
        assert!(!link_allowed(
            Path::new("work/a.mp4"),
            Path::new("backup/a.mp4"),
            &originals,
            false
        ));
        assert!(link_allowed(
            Path::new("work/a.mp4"),
            Path::new("work/b.mp4"),
            &originals,
            false
        ));
        assert!(link_allowed(
            Path::new("backup/a.mp4"),
            Path::new("work/a.mp4"),
            &originals,
            true
        ));
    }

    #[test]
    fn reflink_guard_refuses_originals_members_only() {
        let originals = [PathBuf::from("backup")];
        // The member's own content is replaced: an originals member is refused.
        assert!(!reflink_allowed(Path::new("backup/a.mp4"), &originals));
        // The keeper is only the clone source, so its folder does not matter.
        assert!(reflink_allowed(Path::new("work/a.mp4"), &originals));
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

    #[test]
    fn move_records_pair_each_root_with_its_own_quarantine() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let roots = vec![first.path().to_path_buf(), second.path().to_path_buf()];
        // Before the move: the first root already quarantines a same-named file.
        std::fs::create_dir_all(first.path().join(".duplicates")).unwrap();
        std::fs::write(first.path().join(".duplicates/clip.mp4"), b"old").unwrap();
        let before: Vec<(PathBuf, BTreeSet<PathBuf>)> = roots
            .iter()
            .map(|root| (root.clone(), quarantine_files(&root.join(".duplicates"))))
            .collect();
        // The move: both roots quarantine a clip.mp4; the first one collides
        // and lands as "clip (1).mp4".
        std::fs::write(first.path().join(".duplicates/clip (1).mp4"), b"one").unwrap();
        std::fs::create_dir_all(second.path().join(".duplicates")).unwrap();
        std::fs::write(second.path().join(".duplicates/clip.mp4"), b"two").unwrap();
        let done = vec![
            first.path().join("clip.mp4"),
            second.path().join("clip.mp4"),
        ];

        let records = pair_moved_files_per_root(&roots, &before, &done, &HashMap::new());

        assert_eq!(records.len(), 2);
        for record in &records {
            assert!(
                record.moved.starts_with(record.original.parent().unwrap()),
                "{} was paired with {}",
                record.original.display(),
                record.moved.display()
            );
        }
    }

    #[test]
    fn progress_fraction_is_clamped() {
        assert_eq!(progress_fraction(0, 0), 0.0);
        assert_eq!(progress_fraction(5, 10), 0.5);
        assert_eq!(progress_fraction(20, 10), 1.0);
    }

    #[test]
    fn kittest_renders_one_row_per_root() {
        use egui_kittest::kittest::Queryable;

        let roots = vec![PathBuf::from("videos"), PathBuf::from("backup")];
        let progress = BTreeMap::from([
            (0, RootProgress { index: 0, done: 2, total: 2 }),
            (1, RootProgress { index: 1, done: 1, total: 3 }),
        ]);
        let mut harness = egui_kittest::Harness::new_ui(|ui| {
            root_progress_rows(ui, &roots, &progress);
        });
        harness.run();
        assert!(harness.query_by_label("videos 2/2").is_some());
        assert!(harness.query_by_label("backup 1/3").is_some());
    }

    #[test]
    fn cancelled_scans_keep_the_previous_results() {
        assert!(should_replace_results(false));
        assert!(!should_replace_results(true));
    }

    #[test]
    fn stage_labels_are_human_readable() {
        assert_eq!(stage_label(ScanStage::Sampling), "Scanning");
        assert_eq!(stage_label(ScanStage::Pdq), "PDQ");
        assert_eq!(stage_label(ScanStage::Ai), "AI matching");
    }

    #[test]
    fn a_cancel_during_pdq_grouping_discards_the_payload() {
        let cancel = AtomicBool::new(true);
        // PDQ grouping cannot see the token, so the worker still has
        // `cancelled = false` afterwards; the final check must catch it.
        assert!(final_cancelled(false, Some(&cancel)));
        assert!(!should_replace_results(final_cancelled(false, Some(&cancel))));
        // Nothing cancelled: the payload is applied.
        assert!(!final_cancelled(false, None));
        assert!(should_replace_results(final_cancelled(false, None)));
        // A phase that already stopped early stays cancelled.
        assert!(final_cancelled(true, None));
    }

    #[test]
    fn a_cancel_during_grouping_skips_the_partial_phase() {
        let cancel = AtomicBool::new(true);
        // AI/PDQ grouping cannot see the token, so `cancelled` is still false;
        // the partial phase must not start after a Cancel.
        assert!(!should_run_partial(true, false, Some(&cancel)));
        // Without a Cancel the enabled partial phase runs.
        assert!(should_run_partial(true, false, None));
        // Disabled stays disabled, and an already-cancelled scan never starts it.
        assert!(!should_run_partial(false, false, None));
        assert!(!should_run_partial(true, true, None));
    }

    #[test]
    fn ignored_group_summary_names_the_files() {
        assert_eq!(ignored_group_summary(&["a.mp4".into()]), "a.mp4");
        assert_eq!(
            ignored_group_summary(&["a.mp4".into(), "b.mp4".into()]),
            "a.mp4, b.mp4"
        );
        assert_eq!(
            ignored_group_summary(&["a.mp4".into(), "b.mp4".into(), "c.mp4".into()]),
            "a.mp4, b.mp4, +1 more"
        );
    }

    #[test]
    fn kittest_clicks_the_ignored_group_buttons() {
        use egui_kittest::kittest::Queryable;

        let entries = vec![vec!["a.mp4".to_string(), "b.mp4".to_string()]];
        let command = std::cell::Cell::new(IgnoredGroupsCommand::None);
        let mut harness = egui_kittest::Harness::new_ui(|ui| {
            command.set(ignored_groups_section(ui, &entries, Lang::English));
        });
        harness.run();
        assert!(harness.query_by_label("a.mp4, b.mp4").is_some());
        // One step processes the queued click events; a full run would settle
        // extra frames afterwards, each returning a fresh `None`.
        harness.get_by_label("Clear all").click();
        harness.step();
        assert_eq!(command.get(), IgnoredGroupsCommand::Clear);
        harness.get_by_label("Prune missing").click();
        harness.step();
        assert_eq!(command.get(), IgnoredGroupsCommand::Prune);
    }

    #[test]
    fn kittest_clicks_a_db_row_action() {
        use egui_kittest::kittest::Queryable;

        let rows = vec![file("C:/media/a.mp4", 10, 20, Some("h")), file("C:/media/b.mp4", 11, 21, None)];
        let mut search = String::new();
        let mut edit = String::from("C:/media/new.mp4");
        let command = std::cell::Cell::new(DbViewerCommand::None);
        let mut harness = egui_kittest::Harness::new_ui(|ui| {
            command.set(db_viewer_section(ui, &rows, &mut search, &mut edit));
        });
        harness.step();
        harness.get_all_by_label("Delete").next().unwrap().click();
        harness.step();
        assert_eq!(command.get(), DbViewerCommand::Delete(0));
    }

    #[test]
    fn db_viewer_relink_validates_the_target() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cache.db");
        {
            let cache = Cache::open(&db).unwrap();
            cache.upsert_file(&file("C:/media/a.mp4", 10, 20, Some("h"))).unwrap();
            cache.upsert_file(&file("C:/media/b.mp4", 11, 21, None)).unwrap();
        }
        let ctx = egui::Context::default();
        let mut app = GuiApp::new_for_test(dir.path().to_path_buf(), db.clone(), &ctx);
        app.refresh_db_rows();
        assert_eq!(app.db_rows.len(), 2);

        app.db_edit_path = "  ".into();
        app.handle_db_viewer_command(DbViewerCommand::Relink(0));
        assert!(app.db_status.contains("Enter the new path"), "{}", app.db_status);

        // Windows paths compare case-insensitively: b is already cached.
        app.db_edit_path = "c:/MEDIA/B.MP4".into();
        app.handle_db_viewer_command(DbViewerCommand::Relink(0));
        assert!(app.db_status.contains("Already in the cache"), "{}", app.db_status);
        assert!(Cache::open(&db).unwrap().get_file("C:/media/a.mp4").unwrap().is_some());

        app.db_edit_path = "C:/media/new.mp4".into();
        app.handle_db_viewer_command(DbViewerCommand::Relink(0));
        let cache = Cache::open(&db).unwrap();
        assert!(cache.get_file("C:/media/a.mp4").unwrap().is_none());
        assert!(cache.get_file("C:/media/new.mp4").unwrap().is_some());
    }

    #[test]
    fn db_viewer_prunes_missing_rows() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("cache.db");
        Cache::open(&db)
            .unwrap()
            .upsert_file(&file("C:/media/gone.mp4", 10, 20, None))
            .unwrap();
        let ctx = egui::Context::default();
        let mut app = GuiApp::new_for_test(dir.path().to_path_buf(), db, &ctx);
        app.refresh_db_rows();
        assert_eq!(app.db_rows.len(), 1);

        app.handle_db_viewer_command(DbViewerCommand::PruneMissing);

        assert!(app.db_rows.is_empty());
        assert!(app.db_status.contains('1'), "{}", app.db_status);
    }

    #[test]
    fn member_infos_collect_size_and_media_facts() {
        let mut high = entry("high.mp4", 20);
        high.width = Some(1920);
        high.height = Some(1080);
        let entries = vec![entry("low.mp4", 10), high];

        let infos = member_infos(&entries);

        assert_eq!(infos[Path::new("low.mp4")].size, 10);
        assert_eq!(infos[Path::new("high.mp4")].size, 20);
        assert_eq!(infos[Path::new("high.mp4")].media.width, Some(1920));
        assert_eq!(infos[Path::new("high.mp4")].media.modified_millis, Some(1));
    }

    #[test]
    fn kittest_clicks_apply_and_auto_apply() {
        use egui_kittest::kittest::Queryable;

        let mut strategy = KeepStrategy::Best;
        let mut auto_apply = false;
        let mut applied = false;
        let mut harness = egui_kittest::Harness::new_ui(|ui| {
            applied = keep_strategy_row(ui, &mut strategy, &mut auto_apply, Lang::English)
                == KeepRowResponse::Apply;
        });
        harness.run();
        // One step processes the queued click events; a full run would settle
        // extra frames afterwards, each returning a fresh `None`.
        harness.get_by_label("Auto-apply").click();
        harness.step();
        harness.get_by_label("Apply").click();
        harness.step();
        drop(harness);
        assert!(auto_apply);
        assert!(applied);
    }

    #[test]
    fn kittest_clicks_preset_apply_and_save() {
        use egui_kittest::kittest::Queryable;

        let presets = vec![SelectionPreset {
            name: "small".into(),
            strategy: KeepStrategy::Smallest,
            quality_order: QualityCriteria::default().order,
            quality_disabled: Vec::new(),
        }];
        let mut active = Some("small".to_string());
        let mut name = String::new();
        let command = std::cell::Cell::new(PresetCommand::None);
        let mut harness = egui_kittest::Harness::new_ui(|ui| {
            command.set(presets_row(
                ui,
                &presets,
                &mut active,
                &mut name,
                Lang::English,
            ));
        });
        harness.step();
        harness.get_by_label("Apply preset").click();
        harness.step();
        assert_eq!(command.get(), PresetCommand::Apply);
        harness.get_by_label("Save preset").click();
        harness.step();
        assert_eq!(command.get(), PresetCommand::Save);
    }

    #[test]
    fn applying_a_preset_sets_strategy_and_quality() {
        let dir = tempfile::tempdir().unwrap();
        let mut harness = gui_harness(dir.path().to_path_buf(), dir.path().join("cache.db"));
        let preset = SelectionPreset {
            name: "smallest".into(),
            strategy: KeepStrategy::Smallest,
            quality_order: vec![QualityCriterion::Bitrate],
            quality_disabled: vec![QualityCriterion::Codec],
        };
        harness.state_mut().apply_selection_preset(&preset);
        let app = harness.state();
        assert_eq!(app.settings.keep_strategy, Some(KeepStrategy::Smallest));
        assert_eq!(app.settings.quality_order, vec![QualityCriterion::Bitrate]);
        assert_eq!(app.settings.quality_disabled, vec![QualityCriterion::Codec]);
    }

    #[test]
    fn a_strategy_without_member_info_keeps_the_existing_keepers() {
        let groups = [NearDuplicateGroup {
            paths: vec![PathBuf::from("a.mp4"), PathBuf::from("b.mp4")],
            difference: 0.0,
        }];
        // A loaded session has keepers but no entries: the strategy cannot
        // evaluate any group.
        let mut keepers = HashMap::from([(0, PathBuf::from("b.mp4"))]);
        let auto = auto_keepers(
            &groups,
            &member_infos(&[]),
            &QualityCriteria::default(),
            KeepStrategy::Best,
        );
        assert_eq!(auto, vec![None]);

        merge_keepers(&mut keepers, auto);

        assert_eq!(keepers.get(&0), Some(&PathBuf::from("b.mp4")));
        // The selection is recomputed from the surviving keeper.
        assert_eq!(
            select_all_but(&groups, &[keepers.get(&0).cloned()]),
            HashSet::from([PathBuf::from("a.mp4")])
        );

        // A group the strategy can evaluate does get its keeper replaced.
        let infos = member_infos(&[entry("a.mp4", 10), entry("b.mp4", 20)]);
        merge_keepers(
            &mut keepers,
            auto_keepers(&groups, &infos, &QualityCriteria::default(), KeepStrategy::Smallest),
        );
        assert_eq!(keepers.get(&0), Some(&PathBuf::from("a.mp4")));
    }

    // ---- whole-app flows driven through egui_kittest ----

    /// Generates one short synthetic video with ffmpeg in `dir`.
    fn generated_video(dir: &Path, name: &str) -> PathBuf {
        let path = dir.join(name);
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-y", "-hide_banner", "-loglevel", "error", "-f", "lavfi", "-i",
                "testsrc=size=160x120:rate=10", "-t", "1",
            ])
            .arg(&path)
            .status()
            .expect("ffmpeg must be installed and on PATH");
        assert!(status.success(), "ffmpeg failed to generate {name}");
        path
    }

    /// The real GuiApp in a headless harness, backed by a tempdir database and
    /// no initial scan.
    fn gui_harness(root: PathBuf, db: PathBuf) -> egui_kittest::Harness<'static, GuiApp> {
        let mut harness = egui_kittest::Harness::builder()
            .with_size(egui::vec2(1280.0, 800.0))
            .allow_missing_glyphs()
            // The app still has unlabeled inputs (folder fields, some combos):
            // naming every widget is a separate accessibility pass, not this flow test.
            .with_accessibility_check(false)
            .build_eframe(|cc| GuiApp::new_for_test(root, db, &cc.egui_ctx));
        harness.run_steps(2);
        harness
    }

    /// Steps the app until `done`, sleeping so the scan worker can run.
    fn run_until(
        harness: &mut egui_kittest::Harness<GuiApp>,
        mut done: impl FnMut(&GuiApp) -> bool,
    ) -> bool {
        for _ in 0..600 {
            if done(harness.state()) {
                return true;
            }
            harness.step();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        done(harness.state())
    }

    /// Two byte-identical generated videos in a fresh tempdir.
    fn two_identical_videos() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir(&media).unwrap();
        generated_video(&media, "a.mp4");
        std::fs::copy(media.join("a.mp4"), media.join("b.mp4")).unwrap();
        (dir, media)
    }

    #[test]
    fn flow_scan_then_apply_keep_strategy_selects_all_but_the_keeper() {
        let (dir, media) = two_identical_videos();
        let mut harness = gui_harness(media, dir.path().join("cache.db"));

        harness.get_by_label("Scan").click();
        assert!(
            run_until(&mut harness, |app| !app.scanning && !app.groups.is_empty()),
            "the scan did not finish with one group"
        );
        harness.run_steps(2);

        harness.get_by_label("Apply").click();
        harness.run_steps(2);

        let app = harness.state();
        assert_eq!(app.groups.len(), 1);
        assert_eq!(app.selected.len(), 1, "all but the keeper is selected");
        assert!(app.keepers.contains_key(&0), "Apply records the chosen keeper");
    }

    #[test]
    fn flow_ignore_group_then_clear_it_from_the_manager() {
        let (dir, media) = two_identical_videos();
        let mut harness = gui_harness(media, dir.path().join("cache.db"));

        harness.get_by_label("Scan").click();
        assert!(
            run_until(&mut harness, |app| !app.scanning && !app.groups.is_empty()),
            "the scan did not finish with one group"
        );
        harness.run_steps(2);

        harness.get_by_label("⋯").click();
        harness.run_steps(2);
        harness.get_by_label("Not a duplicate").click();
        assert!(
            run_until(&mut harness, |app| !app.scanning && app.groups.is_empty()),
            "the ignored group must be filtered out after the rescan"
        );

        harness.get_by_label("Settings").click();
        harness.run_steps(2);
        // The manager sits below the 440px settings scroll area: filter the
        // settings to its row so the button is on screen, then click it.
        harness.state_mut().settings_search = "Ignored groups".to_string();
        harness.run_steps(2);
        harness.get_by_label("Clear all").click();
        let came_back =
            run_until(&mut harness, |app| !app.scanning && !app.groups.is_empty());
        assert!(
            came_back,
            "the group must come back after clearing the ignore list (status: {}, scanning: {}, groups: {}, manager: {:?})",
            harness.state().status,
            harness.state().scanning,
            harness.state().groups.len(),
            harness.state().ignored_groups_view,
        );
    }

    #[test]
    fn bindings_match_exact_modifiers() {
        let binding = KeyBinding {
            key: "K".into(),
            ctrl: false,
            alt: true,
            shift: false,
        };
        assert!(binding_matches(
            &binding,
            egui::Key::K,
            egui::Modifiers {
                alt: true,
                ..Default::default()
            }
        ));
        assert!(!binding_matches(
            &binding,
            egui::Key::K,
            egui::Modifiers {
                ctrl: true,
                alt: true,
                ..Default::default()
            }
        ));
        assert!(!binding_matches(
            &binding,
            egui::Key::L,
            egui::Modifiers {
                alt: true,
                ..Default::default()
            }
        ));
    }

    #[test]
    fn assigning_a_taken_binding_swaps_the_other_action() {
        let mut shortcuts = Shortcuts::default();
        let keep = shortcuts.keep_group.clone();
        shortcuts.assign(ShortcutAction::NextGroup, keep.clone());
        assert_eq!(shortcuts.get(ShortcutAction::NextGroup), &keep);
        assert_ne!(
            shortcuts.get(ShortcutAction::KeepGroup),
            &keep,
            "the old owner got the previous binding"
        );
    }

    #[test]
    fn escape_cancels_the_capture() {
        assert_eq!(
            captured_binding(egui::Key::Escape, egui::Modifiers::default()),
            Capture::Cancelled
        );
        assert!(matches!(
            captured_binding(egui::Key::J, egui::Modifiers::default()),
            Capture::Binding(_)
        ));
        // A modifier alone is not a binding yet.
        assert_eq!(
            captured_binding(egui::Key::ControlLeft, egui::Modifiers::CTRL),
            Capture::Pending
        );
    }

    #[test]
    fn default_bindings_keep_the_old_hardcoded_keys() {
        let shortcuts = Shortcuts::default();
        let ctrl = egui::Modifiers {
            ctrl: true,
            command: true,
            ..Default::default()
        };
        let get = |action| shortcuts.get(action);
        assert!(binding_matches(
            get(ShortcutAction::PreviousGroup),
            egui::Key::ArrowUp,
            ctrl
        ));
        assert!(binding_matches(
            get(ShortcutAction::NextGroup),
            egui::Key::ArrowDown,
            ctrl
        ));
        assert!(binding_matches(
            get(ShortcutAction::KeepGroup),
            egui::Key::K,
            egui::Modifiers::ALT
        ));
        assert!(binding_matches(
            get(ShortcutAction::RequestDelete),
            egui::Key::Delete,
            egui::Modifiers::NONE
        ));
        assert!(binding_matches(
            get(ShortcutAction::UndoSelection),
            egui::Key::Z,
            ctrl
        ));
    }

    #[test]
    fn capturing_a_key_reassigns_the_action() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut app =
            GuiApp::new_for_test(dir.path().to_path_buf(), dir.path().join("cache.db"), &ctx);
        app.settings_open = true;
        app.capturing_shortcut = Some(ShortcutAction::KeepGroup);
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key: egui::Key::J,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        });
        let output = ctx.run_ui(input, |_| {});
        output.drop_without_applying_deltas();

        assert!(app.poll_shortcut_capture(&ctx));
        let binding = app.settings.shortcuts.get(ShortcutAction::KeepGroup);
        assert_eq!(binding.key, "J");
        assert!(binding.ctrl);
        assert_eq!(app.capturing_shortcut, None);
        // The key was consumed: the results shortcuts must not also act on it.
        assert!(!ctx.input(|input| input.key_pressed(egui::Key::J)));
    }
}
