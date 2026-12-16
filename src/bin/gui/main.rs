//! Desktop GUI (egui/eframe): scan a folder, review near-duplicate groups and
//! move unwanted copies into `<folder>/.duplicates/`.
//!
//! Build/run with: `cargo run --features gui --bin videoduplicate-gui -- <folder>`

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::Duration;

use eframe::{egui, egui_wgpu};

use videoduplicate::cache::Cache;
use videoduplicate::config::Config;
use videoduplicate::quarantine::{
    append_move_log, move_to_quarantine_if_unchanged, replace_with_hardlink, undo_move,
    MoveRecord,
};
use videoduplicate::sample::CliFfmpeg;
use videoduplicate::scan::{
    compare_entries_with, find_partial_clips, scan, NearDuplicateGroup, PartialClipGroup,
    ScannedEntry,
};
use videoduplicate::selection::{
    movable_paths, pair_allowed_by_reference, select_all_but_keeper,
};
use videoduplicate::text::{count_noun, files};
use videoduplicate::session::SessionData;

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

fn human_size(bytes: u64) -> String {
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

/// The app draws into the root UI, which has no panel background of its
/// own: the window background comes from `App::clear_color`. Returning the
/// panel fill keeps the background in sync with the active theme, so text
/// stays readable in both themes (the default clear color is dark, which
/// made light-theme text nearly invisible).
fn clear_color_for(visuals: &egui::Visuals) -> [f32; 4] {
    visuals.panel_fill.to_normalized_gamma_f32()
}

fn apply_style(ctx: &egui::Context) {
    ctx.all_styles_mut(|style| {
        style.spacing.item_spacing = egui::vec2(8.0, 6.0);
        style.spacing.button_padding = egui::vec2(10.0, 4.0);
        style.text_styles = [
            (
                egui::TextStyle::Heading,
                egui::FontId::new(20.0, egui::FontFamily::Proportional),
            ),
            (
                egui::TextStyle::Body,
                egui::FontId::new(14.0, egui::FontFamily::Proportional),
            ),
            (
                egui::TextStyle::Button,
                egui::FontId::new(14.0, egui::FontFamily::Proportional),
            ),
            (
                egui::TextStyle::Small,
                egui::FontId::new(12.0, egui::FontFamily::Proportional),
            ),
            (
                egui::TextStyle::Monospace,
                egui::FontId::new(13.0, egui::FontFamily::Monospace),
            ),
        ]
        .into();
    });
    // Theme-specific fills: light mode gets a soft panel and white inputs.
    ctx.style_mut_of(egui::Theme::Light, |style| {
        style.visuals.panel_fill = egui::Color32::from_gray(245);
        style.visuals.window_fill = egui::Color32::WHITE;
        style.visuals.extreme_bg_color = egui::Color32::WHITE;
    });
}

fn main() -> eframe::Result {
    let root = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));

    // The default adapter selection crashes on some Windows GPUs (Vulkan path);
    // DX12 is the reliable backend there.
    let mut wgpu_options = egui_wgpu::WgpuConfiguration::default();
    #[cfg(target_os = "windows")]
    if let egui_wgpu::WgpuSetup::CreateNew(setup) = &mut wgpu_options.wgpu_setup {
        setup.instance_descriptor.backends = eframe::wgpu::Backends::DX12;
    }

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([920.0, 620.0])
            .with_min_inner_size([640.0, 400.0]),
        renderer: eframe::Renderer::Glow,
        wgpu_options,
        ..Default::default()
    };
    eframe::run_native(
        "VideoDuplicate",
        options,
        Box::new(move |cc| {
            apply_style(&cc.egui_ctx);
            Ok(Box::new(GuiApp::new(root)) as Box<dyn eframe::App>)
        }),
    )
}

struct GuiApp {
    root: PathBuf,
    root_input: String,
    reference_input: String,
    db: PathBuf,
    config: Config,
    profile: Profile,
    entries: Vec<ScannedEntry>,
    groups: Vec<NearDuplicateGroup>,
    partial_groups: Vec<PartialClipGroup>,
    selected: HashSet<PathBuf>,
    status: String,
    scanning: bool,
    scan_rx: Option<Receiver<Result<ScanPayload, String>>>,
    confirm_move: bool,
    last_moves: Vec<MoveRecord>,
    pending_hardlink: Option<(PathBuf, PathBuf)>,
    session_path: String,
    dark_mode: bool,
}

impl GuiApp {
    fn new(root: PathBuf) -> Self {
        let db = std::env::current_dir()
            .unwrap_or_default()
            .join("videoduplicate.db");
        let mut app = Self {
            root_input: root.display().to_string(),
            root,
            reference_input: String::new(),
            db,
            config: Config::default(),
            profile: Profile::Default,
            entries: Vec::new(),
            groups: Vec::new(),
            partial_groups: Vec::new(),
            selected: HashSet::new(),
            status: "Ready".to_string(),
            scanning: false,
            scan_rx: None,
            confirm_move: false,
            last_moves: Vec::new(),
            pending_hardlink: None,
            session_path: "session.json".to_string(),
            dark_mode: true,
        };
        app.start_scan();
        app
    }

    /// Runs the scan pipeline on a worker thread so the UI stays responsive.
    fn start_scan(&mut self) {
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
                self.selected
                    .retain(|path| self.entries.iter().any(|entry| &entry.path == path));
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

    /// Moves the selected files after re-checking that each one is unchanged
    /// since it was scanned, keeps at least one file per group, writes an audit
    /// log and remembers the moves for undo.
    fn execute_move(&mut self) {
        self.confirm_move = false;
        let movable = movable_paths(&self.groups, &self.selected);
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

    fn undo_last_move(&mut self) {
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
        let session = SessionData::capture(
            &self.root,
            &self.entries,
            &self.groups,
            &self.partial_groups,
        );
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
    /// them is never reported. Kept in memory only (no settings file yet).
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
        }
    }

    fn duplicates_section(&mut self, ui: &mut egui::Ui) {
        let mut ignore_group: Option<usize> = None;
        // Deferred hardlink request: the list closures only borrow self fields,
        // so the file operation runs after those borrows end.
        let mut hardlink: Option<(PathBuf, PathBuf)> = None;
        let scanning = self.scanning;
        egui::CollapsingHeader::new(format!("Duplicates ({})", self.groups.len()))
            .default_open(true)
            .show(ui, |ui| {
                if self.groups.is_empty() && !self.scanning {
                    ui.label("No near-duplicates found.");
                    ui.label("Try another folder, or enable Partial clips.");
                }
                // Disjoint field borrows so the checkbox closure can mutate the selection.
                let groups = &self.groups;
                let selected = &mut self.selected;
                let entries = &self.entries;
                for (index, group) in groups.iter().enumerate() {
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
                        });
                        for path in &group.paths {
                            let mut checked = selected.contains(path);
                            let name = path
                                .file_name()
                                .map(|name| name.to_string_lossy().into_owned())
                                .unwrap_or_else(|| path.display().to_string());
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
                            // The keeper (first path) is never replaced.
                            if let Some(keeper) = group.paths.first() {
                                ui.separator();
                                for member in group.paths.iter().skip(1) {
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
                                            hardlink = Some((keeper.clone(), member.clone()));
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
        if self.scanning {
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
            }
            if ui.checkbox(&mut self.dark_mode, "Dark mode").changed() {
                ui.ctx().set_theme(if self.dark_mode {
                    egui::Theme::Dark
                } else {
                    egui::Theme::Light
                });
            }
        });
        self.reference_section(ui);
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
                .on_hover_text("Select every copy except the first file of each group")
                .clicked()
            {
                self.selected = select_all_but_keeper(&self.groups);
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
        });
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
            let movable = movable_paths(&self.groups, &self.selected);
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

        egui::ScrollArea::vertical().show(ui, |ui| {
            self.duplicates_section(ui);
            if self.config.enable_partial_clip_detection {
                self.partial_section(ui);
            }
        });
    }

    fn clear_color(&self, visuals: &egui::Visuals) -> [f32; 4] {
        clear_color_for(visuals)
    }
}
