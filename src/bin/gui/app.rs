//! The eframe application: state, scan pipeline and the whole UI.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use eframe::egui;

use crate::compare_view::{ThumbFrame, ThumbMessage, ThumbRequest};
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
use videoduplicate::settings::{GuiSettings, SETTINGS_FILE_NAME};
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

/// Starts the thumbnail worker: it opens its own cache connection and decodes
/// frames with ffmpeg, so the UI thread never blocks on either.
fn spawn_thumb_worker(db: PathBuf, requests: Receiver<ThumbRequest>, out: Sender<ThumbMessage>) {
    thread::spawn(move || crate::compare_view::run_thumb_worker(db, requests, out));
}

pub struct GuiApp {
    root: PathBuf,
    root_input: String,
    reference_input: String,
    db: PathBuf,
    settings_path: PathBuf,
    config: Config,
    profile: Profile,
    entries: Vec<ScannedEntry>,
    groups: Vec<NearDuplicateGroup>,
    partial_groups: Vec<PartialClipGroup>,
    selected: HashSet<PathBuf>,
    /// Explicit keeper per group index; groups without an entry use the
    /// best-quality member (or the first path when nothing is known).
    keepers: HashMap<usize, PathBuf>,
    status: String,
    settings_warning: Option<String>,
    scanning: bool,
    scan_rx: Option<Receiver<Result<ScanPayload, String>>>,
    confirm_move: bool,
    pub(crate) last_moves: Vec<MoveRecord>,
    pending_hardlink: Option<(PathBuf, PathBuf)>,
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
        let (settings, warning) = GuiSettings::load(&settings_path);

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
            keepers: HashMap::new(),
            status: "Ready".to_string(),
            settings_warning: warning,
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
        app.persist_settings();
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
        // A save problem becomes a warning: the scan status line stays intact.
        if let Err(err) = self.settings.save(&self.settings_path) {
            self.settings_warning = Some(format!("Cannot save settings: {err}"));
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
                // A rescan may reorder or drop groups: keeper overrides only
                // survive while their path is still a member of their group.
                self.keepers.retain(|index, path| {
                    self.groups
                        .get(*index)
                        .is_some_and(|group| group.paths.contains(path))
                });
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
        self.thumb_failed.clear();
        self.diff_cache.clear();
    }

    /// Queues a thumbnail for `path` unless one is cached, in flight or failed.
    pub(crate) fn ensure_thumbnail(&mut self, path: &Path) {
        let Some((size, mtime, duration)) = self
            .entries
            .iter()
            .find(|entry| entry.path == path)
            .map(|entry| (entry.size, entry.mtime, entry.duration))
        else {
            return;
        };
        let at_seconds = thumbnail_time(duration, self.settings.thumbnail_position_percent);
        // A cached frame from another sample position is stale after a
        // settings change: request the new position instead.
        if let Some(frame) = self.thumb_frames.get(path) {
            if (frame.at_seconds - at_seconds).abs() < 1e-3 {
                return;
            }
            self.thumb_frames.remove(path);
            self.thumb_cache.remove(path);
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
                    path,
                    ThumbFrame {
                        at_seconds,
                        width,
                        height,
                        rgba,
                    },
                );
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
        let movable = movable_paths_for(&self.groups, &self.selected, &self.effective_keepers());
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

    fn ignore_group(&mut self, index: usize) {
        let Some(group) = self.groups.get(index) else {
            return;
        };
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
    fn quality_criteria(&self) -> QualityCriteria {
        QualityCriteria {
            order: self.settings.quality_order.clone(),
            disabled: self.settings.quality_disabled.clone(),
        }
    }

    /// Quality facts for one scanned path; unknown files rank as missing.
    fn facts_for(&self, path: &Path) -> MediaFacts {
        self.entries
            .iter()
            .find(|entry| entry.path == path)
            .map(media_facts)
            .unwrap_or_default()
    }

    /// Effective keeper of every group: the explicit choice when set, else the
    /// best-quality member, else the first path.
    fn effective_keepers(&self) -> Vec<Option<PathBuf>> {
        let criteria = self.quality_criteria();
        self.groups
            .iter()
            .enumerate()
            .map(|(index, group)| {
                let facts: Vec<MediaFacts> =
                    group.paths.iter().map(|path| self.facts_for(path)).collect();
                effective_keeper(
                    &group.paths,
                    &facts,
                    &criteria,
                    self.keepers.get(&index).map(PathBuf::as_path),
                )
            })
            .collect()
    }

    fn duplicates_section(&mut self, ui: &mut egui::Ui) {
        let mut ignore_group: Option<usize> = None;
        // Deferred hardlink request: the list closures only borrow self fields,
        // so the file operation runs after those borrows end.
        let mut hardlink: Option<(PathBuf, PathBuf)> = None;
        let mut preview_group: Option<usize> = None;
        let mut metadata_group: Option<usize> = None;
        let scanning = self.scanning;
        let criteria = self.quality_criteria();
        // Effective keeper and best-quality member per group, computed once per
        // frame: the row widgets only mutate the explicit overrides.
        let effective = self.effective_keepers();
        let best_members: Vec<Option<usize>> = self
            .groups
            .iter()
            .map(|group| {
                let facts: Vec<MediaFacts> =
                    group.paths.iter().map(|path| self.facts_for(path)).collect();
                criteria.best_index(&facts)
            })
            .collect();
        egui::CollapsingHeader::new(format!("Duplicates ({})", self.groups.len()))
            .default_open(true)
            .show(ui, |ui| {
                if self.groups.is_empty() && !self.scanning {
                    ui.label("No near-duplicates found.");
                    ui.label("Try another folder, or enable Partial clips.");
                }
                // Disjoint field borrows so the row closures can mutate the
                // selection and the keeper overrides.
                let groups = &self.groups;
                let selected = &mut self.selected;
                let entries = &self.entries;
                let keepers = &mut self.keepers;
                for (index, group) in groups.iter().enumerate() {
                    let keeper = effective[index].as_deref();
                    let best = best_members[index];
                    ui.group(|ui| {
                        ui.horizontal(|ui| {
                            ui.strong(format!(
                                "Group {} - best difference {:.2}%",
                                index + 1,
                                group.difference * 100.0
                            ));
                            if ui
                                .button("Not a duplicate")
                                .on_hover_text("Never report this group again")
                                .clicked()
                            {
                                ignore_group = Some(index);
                            }
                            if ui
                                .button("Preview")
                                .on_hover_text("Compare the members' thumbnails side by side")
                                .clicked()
                            {
                                preview_group = Some(index);
                            }
                            if ui
                                .button("Metadata")
                                .on_hover_text(
                                    "Compare duration, size, codec and other file properties",
                                )
                                .clicked()
                            {
                                metadata_group = Some(index);
                            }
                        });
                        for (member_index, path) in group.paths.iter().enumerate() {
                            let mut checked = selected.contains(path);
                            let name = path
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
                            ui.horizontal(|ui| {
                                // One keeper per group: the radio picks the copy
                                // that is never moved.
                                if ui
                                    .radio(keeper == Some(path.as_path()), "Keep")
                                    .on_hover_text("Keep this copy; never move it")
                                    .clicked()
                                {
                                    keepers.insert(index, path.clone());
                                }
                                if ui
                                    .checkbox(&mut checked, name)
                                    .on_hover_text(path.display().to_string())
                                    .changed()
                                {
                                    if checked {
                                        selected.insert(path.clone());
                                    } else {
                                        selected.remove(path);
                                    }
                                }
                                if best == Some(member_index) {
                                    ui.label(
                                        egui::RichText::new("BEST")
                                            .small()
                                            .strong()
                                            .color(egui::Color32::from_rgb(46, 160, 67)),
                                    )
                                    .on_hover_text("Best quality with the current quality order");
                                }
                            });
                        }
                        ui.collapsing("Details", |ui| {
                            for path in &group.paths {
                                if let Some(entry) = entries.iter().find(|entry| &entry.path == path) {
                                    ui.monospace(format!(
                                        "{:.1}s  {}  {} sample(s)",
                                        entry.duration,
                                        human_size(entry.size),
                                        entry.samples.len()
                                    ));
                                }
                            }
                            for x in 0..group.paths.len() {
                                for y in x + 1..group.paths.len() {
                                    let (Some(a), Some(b)) = (
                                        entries.iter().find(|entry| entry.path == group.paths[x]),
                                        entries.iter().find(|entry| entry.path == group.paths[y]),
                                    ) else {
                                        continue;
                                    };
                                    if let (Some(fa), Some(fb)) =
                                        (a.samples.first(), b.samples.first())
                                    {
                                        ui.monospace(format!(
                                            "pair {}-{}: gray diff {:.2}%, pHash hamming {}",
                                            x + 1,
                                            y + 1,
                                            videoduplicate::fingerprint::percentage_difference(
                                                &fa.gray, &fb.gray
                                            ) * 100.0,
                                            (fa.phash ^ fb.phash).count_ones()
                                        ));
                                    }
                                }
                            }
                            // The effective keeper is never replaced.
                            if let Some(keeper) = keeper {
                                ui.separator();
                                for member in &group.paths {
                                    if member.as_path() == keeper {
                                        continue;
                                    }
                                    ui.horizontal(|ui| {
                                        ui.label(
                                            member
                                                .file_name()
                                                .map(|name| name.to_string_lossy().into_owned())
                                                .unwrap_or_else(|| member.display().to_string()),
                                        );
                                        let button = ui.add_enabled(
                                            !scanning,
                                            egui::Button::new("Replace with hardlink to keeper"),
                                        );
                                        let button = if scanning {
                                            button.on_disabled_hover_text(
                                                "Wait for the scan to finish",
                                            )
                                        } else {
                                            button.on_hover_text(format!(
                                                "{} becomes a hardlink to {}",
                                                member.display(),
                                                keeper.display()
                                            ))
                                        };
                                        if button.clicked() {
                                            hardlink =
                                                Some((keeper.to_path_buf(), member.clone()));
                                        }
                                    });
                                }
                            }
                        });
                    });
                }
            });
        if let Some(pair) = hardlink {
            self.pending_hardlink = Some(pair);
        }
        if let Some(index) = ignore_group {
            self.ignore_group(index);
        }
        if let Some(index) = preview_group {
            // Fresh comparison state for the newly opened group.
            self.compare_group = Some(index);
            self.compare_zoom = 1.0;
            self.compare_pan.clear();
            self.diff_cache.clear();
        }
        if let Some(index) = metadata_group {
            self.metadata_group = Some(index);
        }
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
                let keepers = self.effective_keepers();
                self.selected = select_all_but(&self.groups, &keepers);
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
            let movable = movable_paths_for(&self.groups, &self.selected, &self.effective_keepers());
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
            self.duplicates_section(ui);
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
