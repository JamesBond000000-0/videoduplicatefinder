//! Searchable settings window, opened from the toolbar's "Settings" button.

use std::sync::atomic::{AtomicBool, Ordering};

use eframe::egui;

use videoduplicate::config::{parse_date_millis, FingerprintKind, FolderState, TolerancePreset};
#[cfg(feature = "onnx")]
use videoduplicate::config::AiModelSpec;
use videoduplicate::quality::{move_criterion, set_criterion_enabled};
use videoduplicate::selection::KeepStrategy;
use videoduplicate::settings::{
    add_folder_state_entry, draft_text, format_date_millis, parse_csv_list,
    remove_folder_state_entry, ShortcutAction,
};
#[cfg(feature = "onnx")]
use videoduplicate::settings::parse_triplet;
use videoduplicate::text::Lang;

use crate::app::GuiApp;
use crate::i18n::tr;
#[cfg(feature = "onnx")]
use crate::i18n::fill;

/// Whether a settings row labelled `label` should be shown for `query`.
/// Matching is case-insensitive and ignores surrounding spaces.
pub fn matches_search(label: &str, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty() || label.to_lowercase().contains(&query)
}

/// Whether a row is shown for `query`: both the English catalog key and its
/// translation match, so searching in either language finds the row.
fn row_matches(label: &'static str, lang: Lang, query: &str) -> bool {
    matches_search(label, query) || matches_search(tr(lang, label), query)
}

/// One settings row: the widget draws the row and returns whether it changed
/// a persisted setting.
type RowFn = fn(&mut egui::Ui, &mut GuiApp, &egui::Context) -> bool;

/// Set by rows whose change invalidates the current grouping. The window
/// starts the scan once, with the pointer up, so dragging a slider does not
/// restart the scan every frame.
static PENDING_RESCAN: AtomicBool = AtomicBool::new(false);

fn request_rescan() {
    PENDING_RESCAN.store(true, Ordering::Relaxed);
}

/// A pending rescan starts only with the pointer up: mid-drag the value is
/// still changing, and scanning each intermediate value would be wasted work.
fn should_start_pending_scan(pointer_down: bool, pending: bool) -> bool {
    pending && !pointer_down
}

struct Section {
    title: &'static str,
    rows: &'static [(&'static str, RowFn)],
}

/// Every row the window can show. A section is skipped entirely when the
/// search hides all of its rows.
const SECTIONS: &[Section] = &[
    Section {
        title: "General",
        rows: &[
            ("Language", language_row),
            ("Dark mode", dark_mode_row),
            ("Compact rows", compact_rows_row),
            ("Show delta", show_delta_row),
        ],
    },
    Section {
        title: "Comparison",
        rows: &[
            ("Visual fingerprint", fingerprint_row),
            ("Comparison side", comparison_side_row),
            ("Hash side", hash_side_row),
            ("Tolerance preset", tolerance_preset_row),
            ("Similarity percent", similarity_percent_row),
            ("pHash quorum", phash_quorum_row),
            ("Duration tolerance", duration_tolerance_row),
            ("Min duration difference", min_duration_difference_row),
            ("Max duration difference", max_duration_difference_row),
            ("Ignore black pixels", ignore_black_pixels_row),
            ("Ignore white pixels", ignore_white_pixels_row),
            ("Max sampling duration", max_sampling_duration_row),
            ("Rotated compare", rotated_compare_row),
            ("Mirror compare", mirror_compare_row),
            ("SSIM confirmation", ssim_confirmation_row),
            ("Partial clip detection", partial_clip_detection_row),
            ("Partial clip min ratio", partial_clip_min_ratio_row),
            ("Partial clip similarity", partial_clip_similarity_row),
            ("Partial clip requires visual match", partial_clip_visual_match_row),
            ("Partial clip visual threshold", partial_clip_visual_threshold_row),
            #[cfg(feature = "onnx")]
            ("AI similarity", ai_similarity_row),
            #[cfg(feature = "onnx")]
            ("AI similarity threshold", ai_similarity_threshold_row),
            #[cfg(feature = "onnx")]
            ("AI partial detection", ai_partial_detection_row),
            #[cfg(feature = "onnx")]
            ("AI partial hit percent", ai_partial_hit_row),
        ],
    },
    Section {
        title: "Filters",
        rows: &[
            ("Minimum file size", min_file_size_row),
            ("Maximum file size", max_file_size_row),
            ("Include extensions", include_extensions_row),
            ("Exclude extensions", exclude_extensions_row),
            ("Include images", include_images_row),
            ("Modified after", modified_after_row),
            ("Modified before", modified_before_row),
            ("Excluded folders", excluded_folders_row),
            ("Excluded patterns", excluded_patterns_row),
            ("Included patterns", included_patterns_row),
            ("Maximum depth", max_depth_row),
            ("Include hidden folders", include_hidden_folders_row),
            ("Follow symlinks", follow_symlinks_row),
            ("Include symlinked files", include_symlinks_row),
            ("Isolate roots", isolate_roots_row),
            ("One file system", one_file_system_row),
            ("Skip unreadable", skip_unreadable_row),
            ("Skip read-only", skip_readonly_row),
            ("Allowed UIDs", allowed_uids_row),
            ("Allowed GIDs", allowed_gids_row),
        ],
    },
    Section {
        title: "Scan",
        rows: &[
            ("Thumbnails per video", thumbnails_per_video_row),
            ("Scan threads", scan_threads_row),
            ("Treat hardlinks as one", treat_hardlinks_as_one_row),
            ("Check broken media", check_broken_media_row),
            ("Exact all files", exact_all_files_row),
            ("Music tag threshold", music_tag_threshold_row),
            ("Music content threshold", music_content_threshold_row),
            ("Music compare content", music_compare_content_row),
            ("Music duration tolerance", music_duration_tolerance_row),
            ("Name similarity threshold", name_similarity_threshold_row),
            ("Name size tolerance", name_size_tolerance_row),
            ("Thumbnail position", thumbnail_position_row),
            ("Thumbnail cache limit", thumbnail_cache_row),
        ],
    },
    Section {
        title: "Folders",
        rows: &[
            ("Folder states", folder_states_row),
            ("Originals folders", originals_folders_hint_row),
            ("Reference folders", reference_folders_hint_row),
        ],
    },
    Section {
        title: "Advanced",
        rows: &[
            #[cfg(feature = "onnx")]
            ("AI model input name", ai_input_name_row),
            #[cfg(feature = "onnx")]
            ("AI model output name", ai_output_name_row),
            #[cfg(feature = "onnx")]
            ("AI model input size", ai_input_size_row),
            #[cfg(feature = "onnx")]
            ("AI model mean", ai_mean_row),
            #[cfg(feature = "onnx")]
            ("AI model std", ai_std_row),
            ("Force hardlink", force_hardlink_row),
            ("Ignored groups", ignored_groups_row),
            ("Database", database_row),
            ("Use pHash", use_phashing_row),
            ("Combine grayscale and pHash", combine_grayscale_and_phash_row),
        ],
    },
    Section {
        title: "Results",
        rows: &[
            ("Dupes only", dupes_only_row),
            ("Filter: path contains", path_contains_row),
            ("Filter: path excludes", path_excludes_row),
            ("Filter: minimum size", min_size_row),
            ("Filter: maximum size", max_size_row),
        ],
    },
    Section {
        title: "Quality",
        rows: &[
            ("Quality order", quality_order_row),
            ("Keep strategy", keep_strategy_setting_row),
        ],
    },
    Section {
        title: "Actions",
        rows: &[
            ("Rescan", rescan_row),
            ("Undo last move", undo_move_row),
            ("Clear results filter", clear_filter_row),
            ("Close settings", close_row),
        ],
    },
];

/// Draws the settings window. `GuiApp::settings_open` decides whether it is
/// visible; closing it (X or the Close row) clears that flag.
pub fn settings_window(app: &mut GuiApp) {
    // The window is drawn from the root UI; the context handle is a cheap clone.
    let ctx = app.ctx.clone();
    let lang = app.settings.language;
    let mut open = app.settings_open;
    let mut changed = false;
    egui::Window::new(tr(lang, "Settings"))
        .open(&mut open)
        .resizable(true)
        .default_width(460.0)
        .show(&ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(tr(lang, "Search:"));
                ui.add(
                    egui::TextEdit::singleline(&mut app.settings_search)
                        .hint_text(tr(lang, "Filter settings"))
                        .desired_width(260.0),
                );
                if ui.button(tr(lang, "Clear")).clicked() {
                    app.settings_search.clear();
                }
            });
            ui.separator();
            let query = app.settings_search.clone();
            egui::ScrollArea::vertical()
                .max_height(440.0)
                .show(ui, |ui| {
                    for section in SECTIONS {
                        changed |= section_ui(ui, section, &query, app, &ctx);
                    }
                    shortcuts_section(ui, app, &query);
                });
        });
    if !open {
        app.settings_open = false;
    }
    // Persist once per frame at most, even while a slider is dragged.
    if changed {
        app.persist_settings();
    }
    // One rescan per frame at most, and never mid-drag: grouping rows only
    // raise the pending flag. While a scan runs the flag is kept, so the
    // latest value is scanned once the running scan finishes.
    if !app.scanning
        && should_start_pending_scan(
            ctx.input(|input| input.pointer.any_down()),
            PENDING_RESCAN.load(Ordering::Relaxed),
        )
    {
        PENDING_RESCAN.store(false, Ordering::Relaxed);
        app.start_scan();
    }
}

fn section_ui(
    ui: &mut egui::Ui,
    section: &Section,
    query: &str,
    app: &mut GuiApp,
    ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    if !section
        .rows
        .iter()
        .any(|(label, _)| row_matches(label, lang, query))
    {
        return false;
    }
    ui.add_space(4.0);
    ui.heading(tr(lang, section.title));
    let mut changed = false;
    for &(label, draw) in section.rows {
        if row_matches(label, lang, query) {
            ui.horizontal(|ui| changed |= draw(ui, app, ctx));
        }
    }
    changed
}

/// Shortcuts editor: one row per action with its current key and a Change
/// button. Change arms the capture; [`GuiApp::poll_shortcut_capture`] applies
/// the next key press.
fn shortcuts_section(ui: &mut egui::Ui, app: &mut GuiApp, query: &str) {
    let lang = app.settings.language;
    let all = matches_search(tr(lang, "Shortcuts"), query);
    let actions: Vec<ShortcutAction> = ShortcutAction::ALL
        .into_iter()
        .filter(|action| all || row_matches(action.label(), lang, query))
        .collect();
    if actions.is_empty() {
        return;
    }
    ui.add_space(4.0);
    ui.heading(tr(lang, "Shortcuts"));
    for action in actions {
        shortcut_row(ui, app, action);
    }
}

fn shortcut_row(ui: &mut egui::Ui, app: &mut GuiApp, action: ShortcutAction) {
    let lang = app.settings.language;
    let capturing = app.capturing_shortcut == Some(action);
    ui.horizontal(|ui| {
        ui.label(tr(lang, action.label()));
        ui.monospace(app.settings.shortcuts.get(action).label());
        let button = if capturing {
            tr(lang, "Press a key…")
        } else {
            tr(lang, "Change")
        };
        if ui.button(button).clicked() {
            app.capturing_shortcut = if capturing { None } else { Some(action) };
        }
        if capturing {
            ui.weak(tr(lang, "Escape cancels"));
        }
    });
}

/// Runs a row's widgets disabled while a scan is running, with a hint
/// explaining why. Returns what the widgets reported.
fn enabled_unless_scanning(
    ui: &mut egui::Ui,
    scanning: bool,
    lang: Lang,
    add: impl FnOnce(&mut egui::Ui) -> bool,
) -> bool {
    let egui::InnerResponse { inner, response } = ui.add_enabled_ui(!scanning, add);
    response.on_disabled_hover_text(tr(lang, "Wait for the scan to finish"));
    inner
}

/// `enabled_unless_scanning` for rows whose change invalidates the current
/// grouping: any change asks for one rescan.
fn rescan_on_change(
    ui: &mut egui::Ui,
    scanning: bool,
    lang: Lang,
    add: impl FnOnce(&mut egui::Ui) -> bool,
) -> bool {
    let changed = enabled_unless_scanning(ui, scanning, lang, add);
    if changed {
        request_rescan();
    }
    changed
}

/// A labelled drag value for a numeric Config field; changing it rescans.
fn numeric_row<T: egui::emath::Numeric>(
    ui: &mut egui::Ui,
    scanning: bool,
    lang: Lang,
    label: &'static str,
    value: &mut T,
    range: std::ops::RangeInclusive<T>,
    speed: f64,
    suffix: &str,
) -> bool {
    ui.label(tr(lang, label));
    rescan_on_change(ui, scanning, lang, |ui| {
        ui.add(
            egui::DragValue::new(value)
                .range(range)
                .speed(speed)
                .suffix(suffix),
        )
        .changed()
    })
}

/// A checkbox for a boolean Config field; toggling it rescans.
fn bool_row(
    ui: &mut egui::Ui,
    scanning: bool,
    lang: Lang,
    label: &'static str,
    value: &mut bool,
) -> bool {
    rescan_on_change(ui, scanning, lang, |ui| {
        ui.checkbox(value, tr(lang, label)).changed()
    })
}

/// Applies a picked language: true (and the new value stored) only when it
/// differs, so a repeated pick neither rescans the window nor persists again.
fn apply_language(current: &mut Lang, picked: Option<Lang>) -> bool {
    match picked {
        Some(lang) if lang != *current => {
            *current = lang;
            true
        }
        _ => false,
    }
}

/// The language picker: returns the newly chosen language, if changed. Each
/// option is labelled with the language's own name, so those labels are never
/// translated.
fn language_picker(ui: &mut egui::Ui, current: Lang, label: &str) -> Option<Lang> {
    let mut chosen = current;
    egui::ComboBox::from_label(label)
        .selected_text(chosen.label())
        .show_ui(ui, |ui| {
            for option in [Lang::English, Lang::Japanese] {
                ui.selectable_value(&mut chosen, option, option.label());
            }
        });
    (chosen != current).then_some(chosen)
}

/// The language row: a change is persisted by the caller and takes effect on
/// the next frame, since the window reads the language once per frame.
fn language_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    let picked = language_picker(ui, lang, tr(lang, "Language"));
    apply_language(&mut app.settings.language, picked)
}

fn dark_mode_row(ui: &mut egui::Ui, app: &mut GuiApp, ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    let mut changed = false;
    if ui.checkbox(&mut app.dark_mode, tr(lang, "Dark mode")).changed() {
        app.dark_mode_preference = Some(app.dark_mode);
        ctx.set_theme(egui::Theme::from_dark_mode(app.dark_mode));
        changed = true;
    }
    if app.dark_mode_preference.is_none() {
        ui.weak(tr(lang, "(following the system theme)"));
    }
    changed
}

fn compact_rows_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.checkbox(&mut app.settings.compact_rows, tr(lang, "Compact rows"))
        .changed()
}

fn show_delta_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.checkbox(&mut app.settings.show_delta, tr(lang, "Show delta"))
        .changed()
}

fn dupes_only_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.checkbox(&mut app.settings.dupes_only, tr(lang, "Dupes only"))
        .changed()
}

/// Every fingerprint the comparison can use, in menu order.
const FINGERPRINTS: [FingerprintKind; 6] = [
    FingerprintKind::Gray,
    FingerprintKind::PHash,
    FingerprintKind::PDQ,
    FingerprintKind::AHash,
    FingerprintKind::DHash,
    FingerprintKind::WHash,
];

fn fingerprint_label(kind: FingerprintKind) -> &'static str {
    match kind {
        FingerprintKind::Gray => "Grayscale",
        FingerprintKind::PHash => "Perceptual hash (pHash)",
        FingerprintKind::PDQ => "PDQ",
        FingerprintKind::AHash => "Average hash (aHash)",
        FingerprintKind::DHash => "Difference hash (dHash)",
        FingerprintKind::WHash => "Wavelet hash (wHash)",
    }
}

fn fingerprint_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Visual fingerprint"));
    let mut chosen = app.config.fingerprint;
    // The running scan already grouped with the old fingerprint: a change
    // now would silently disagree with the results on screen.
    ui.add_enabled_ui(!app.scanning, |ui| {
        egui::ComboBox::from_id_salt("fingerprint_kind")
            .selected_text(tr(lang, fingerprint_label(chosen)))
            .show_ui(ui, |ui| {
                for kind in FINGERPRINTS {
                    ui.selectable_value(
                        &mut chosen,
                        kind,
                        tr(lang, fingerprint_label(kind)),
                    );
                }
            });
    })
    .response
    .on_disabled_hover_text(tr(lang, "Wait for the scan to finish"));
    if chosen == app.config.fingerprint {
        return false;
    }
    app.config.fingerprint = chosen;
    // The grouping changes with the fingerprint: rescan once the pointer is up.
    request_rescan();
    true
}

/// Comparison-grid sides offered by the settings row (the same 8/16/32 grid
/// the config clamps to).
const COMPARISON_SIDES: [usize; 3] = [8, 16, 32];

fn comparison_side_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Comparison side"));
    let mut chosen = app.config.effective_comparison_side();
    ui.add_enabled_ui(!app.scanning, |ui| {
        egui::ComboBox::from_id_salt("comparison_side")
            .selected_text(chosen.to_string())
            .show_ui(ui, |ui| {
                for side in COMPARISON_SIDES {
                    ui.selectable_value(&mut chosen, side, side.to_string());
                }
            });
    })
    .response
    .on_disabled_hover_text(tr(lang, "Wait for the scan to finish"));
    if chosen == app.config.effective_comparison_side() {
        return false;
    }
    app.config.comparison_side = chosen;
    // The grid changes every sampled comparison: rescan once the pointer is up.
    request_rescan();
    true
}

fn tolerance_preset_label(preset: Option<TolerancePreset>) -> &'static str {
    match preset {
        None => "None",
        Some(TolerancePreset::Strict) => "Strict",
        Some(TolerancePreset::Balanced) => "Balanced",
        Some(TolerancePreset::Loose) => "Loose",
    }
}

/// Every tolerance preset the row offers, plus "None" to clear the label.
const TOLERANCE_PRESETS: [Option<TolerancePreset>; 4] = [
    None,
    Some(TolerancePreset::Strict),
    Some(TolerancePreset::Balanced),
    Some(TolerancePreset::Loose),
];

fn tolerance_preset_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Tolerance preset"));
    let mut chosen = app.config.tolerance_preset;
    ui.add_enabled_ui(!app.scanning, |ui| {
        egui::ComboBox::from_id_salt("tolerance_preset")
            .selected_text(tr(lang, tolerance_preset_label(chosen)))
            .show_ui(ui, |ui| {
                for preset in TOLERANCE_PRESETS {
                    ui.selectable_value(
                        &mut chosen,
                        preset,
                        tr(lang, tolerance_preset_label(preset)),
                    );
                }
            });
    })
    .response
    .on_disabled_hover_text(tr(lang, "Wait for the scan to finish"));
    if chosen == app.config.tolerance_preset {
        return false;
    }
    app.config.tolerance_preset = chosen;
    // One-shot: the preset writes its values now, then manual edits win. It
    // only touches comparison tolerances, so orthogonal settings survive.
    if let Some(preset) = chosen {
        preset.apply(&mut app.config);
    }
    request_rescan();
    true
}

fn hash_side_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Hash side"));
    let mut chosen = app.config.effective_hash_side();
    enabled_unless_scanning(ui, app.scanning, lang, |ui| {
        egui::ComboBox::from_id_salt("hash_side")
            .selected_text(chosen.to_string())
            .show_ui(ui, |ui| {
                // The hash grid clamps to the same 8/16/32 choices as the
                // comparison grid.
                for side in COMPARISON_SIDES {
                    ui.selectable_value(&mut chosen, side, side.to_string());
                }
            });
        false
    });
    if chosen == app.config.effective_hash_side() {
        return false;
    }
    app.config.hash_side = chosen;
    request_rescan();
    true
}

fn similarity_percent_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Similarity percent"));
    rescan_on_change(ui, app.scanning, lang, |ui| {
        ui.add(
            egui::Slider::new(&mut app.config.percent, 0.0..=100.0)
                .suffix("%")
                .max_decimals(1),
        )
        .changed()
    })
}

fn phash_quorum_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "pHash quorum"));
    rescan_on_change(ui, app.scanning, lang, |ui| {
        ui.add(
            egui::DragValue::new(&mut app.config.phash_required_matching_sample_ratio)
                .range(0.01..=1.0)
                .speed(0.01)
                .max_decimals(2),
        )
        .on_hover_text(tr(
            lang,
            "Share of sampled positions that must pass in pHash mode",
        ))
        .changed()
    })
}

fn duration_tolerance_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Duration tolerance",
        &mut app.config.percent_duration_difference,
        0.0..=100.0,
        0.5,
        "%",
    )
}

fn min_duration_difference_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Min duration difference",
        &mut app.config.duration_difference_min_seconds,
        0.0..=86_400.0,
        0.5,
        " s",
    )
}

fn max_duration_difference_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Max duration difference",
        &mut app.config.duration_difference_max_seconds,
        0.0..=86_400.0,
        0.5,
        " s",
    )
}

fn ignore_black_pixels_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Ignore black pixels",
        &mut app.config.ignore_black_pixels,
    )
}

fn ignore_white_pixels_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Ignore white pixels",
        &mut app.config.ignore_white_pixels,
    )
}

fn max_sampling_duration_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Max sampling duration",
        &mut app.config.max_sampling_duration_seconds,
        0.0..=86_400.0,
        1.0,
        " s",
    )
}

fn ssim_confirmation_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    rescan_on_change(ui, app.scanning, lang, |ui| {
        let mut changed = ui
            .checkbox(
                &mut app.config.use_ssim_confirmation,
                tr(lang, "SSIM confirmation"),
            )
            .changed();
        changed |= ui
            .add_enabled(
                app.config.use_ssim_confirmation,
                egui::DragValue::new(&mut app.config.ssim_threshold)
                    .range(0.0..=1.0)
                    .speed(0.001),
            )
            .changed();
        changed
    })
}

/// The profiles write these legacy flags, so a manual edit is only shown with
/// a note: the next profile switch overwrites it.
fn use_phashing_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    let changed = bool_row(ui, app.scanning, lang, "Use pHash", &mut app.config.use_phashing);
    ui.weak(tr(lang, "(set by Profile)"));
    changed
}

fn combine_grayscale_and_phash_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    let changed = bool_row(
        ui,
        app.scanning,
        lang,
        "Combine grayscale and pHash",
        &mut app.config.combine_grayscale_and_phash,
    );
    ui.weak(tr(lang, "(set by Profile)"));
    changed
}

fn partial_clip_detection_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Partial clip detection",
        &mut app.config.enable_partial_clip_detection,
    )
}

fn partial_clip_min_ratio_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Partial clip min ratio",
        &mut app.config.partial_clip_min_ratio,
        0.0..=1.0,
        0.01,
        "",
    )
}

fn partial_clip_similarity_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Partial clip similarity",
        &mut app.config.partial_clip_similarity_threshold,
        0.0..=1.0,
        0.01,
        "",
    )
}

fn partial_clip_visual_match_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Partial clip requires visual match",
        &mut app.config.partial_clip_require_visual_match,
    )
}

fn partial_clip_visual_threshold_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Partial clip visual threshold",
        &mut app.config.partial_clip_visual_threshold,
        0.0..=1.0,
        0.01,
        "",
    )
}

/// Whole-video AI similarity: an extra pair source that needs the ONNX runtime,
/// so the row only exists in a build with the `onnx` feature.
#[cfg(feature = "onnx")]
fn ai_similarity_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    rescan_on_change(ui, app.scanning, lang, |ui| {
        ui.checkbox(&mut app.config.enable_ai_similarity, tr(lang, "AI similarity"))
            .on_hover_text(fill(
                tr(
                    lang,
                    "Compare whole videos with the AI embedding model ({}) as an extra pair source",
                ),
                &[crate::app::AI_MODEL_PATH],
            ))
            .changed()
    })
}

#[cfg(feature = "onnx")]
fn ai_similarity_threshold_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "AI similarity threshold",
        &mut app.config.ai_similarity_threshold,
        0.0..=1.0,
        0.01,
        "",
    )
}

#[cfg(feature = "onnx")]
fn ai_partial_detection_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    rescan_on_change(ui, app.scanning, lang, |ui| {
        ui.checkbox(
            &mut app.config.enable_ai_partial_detection,
            tr(lang, "AI partial detection"),
        )
        .changed()
    })
}

#[cfg(feature = "onnx")]
fn ai_partial_hit_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "AI partial hit percent",
        &mut app.config.ai_partial_hit_percent,
        0.0..=100.0,
        0.5,
        "%",
    )
}

fn check_broken_media_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    rescan_on_change(ui, app.scanning, lang, |ui| {
        ui.checkbox(
            &mut app.config.verify_media_decode,
            tr(lang, "Check broken media"),
        )
        .on_hover_text(tr(
            lang,
            "Fully decode every file to report broken media (slower)",
        ))
        .changed()
    })
}

fn rotated_compare_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Rotated compare",
        &mut app.config.compare_rotated,
    )
}

fn mirror_compare_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Mirror compare",
        &mut app.config.compare_horizontally_flipped,
    )
}

fn min_file_size_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    rescan_on_change(ui, app.scanning, lang, |ui| {
        option_size(ui, lang, "Minimum file size", &mut app.config.min_file_size, 0)
    })
}

fn max_file_size_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    // A newly enabled maximum must not start at 0 B, which would exclude every file.
    let lang = app.settings.language;
    rescan_on_change(ui, app.scanning, lang, |ui| {
        option_size(
            ui,
            lang,
            "Maximum file size",
            &mut app.config.max_file_size,
            1 << 30,
        )
    })
}

fn include_extensions_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    csv_list_row(
        ui,
        lang,
        "Include extensions",
        app.scanning,
        &mut app.settings.drafts.include_extensions,
        &mut app.config.include_extensions,
    )
}

fn exclude_extensions_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    csv_list_row(
        ui,
        lang,
        "Exclude extensions",
        app.scanning,
        &mut app.settings.drafts.exclude_extensions,
        &mut app.config.exclude_extensions,
    )
}

fn modified_after_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    date_row(
        ui,
        lang,
        "Modified after",
        app.scanning,
        &mut app.settings.drafts.modified_after,
        &mut app.config.modified_after_millis,
    )
}

fn modified_before_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    date_row(
        ui,
        lang,
        "Modified before",
        app.scanning,
        &mut app.settings.drafts.modified_before,
        &mut app.config.modified_before_millis,
    )
}

fn excluded_folders_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Excluded folders"));
    rescan_on_change(ui, app.scanning, lang, |ui| {
        string_list(ui, lang, &mut app.config.excluded_dirs)
    })
}

fn excluded_patterns_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Excluded patterns"));
    rescan_on_change(ui, app.scanning, lang, |ui| {
        string_list(ui, lang, &mut app.config.excluded_patterns)
    })
}

fn included_patterns_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Included patterns"));
    rescan_on_change(ui, app.scanning, lang, |ui| {
        string_list(ui, lang, &mut app.config.included_patterns)
    })
}

fn max_depth_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    rescan_on_change(ui, app.scanning, lang, |ui| {
        option_depth(ui, lang, "Maximum depth", &mut app.config.max_depth)
    })
}

fn include_hidden_folders_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Include hidden folders",
        &mut app.config.include_hidden_dirs,
    )
}

fn follow_symlinks_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Follow symlinks",
        &mut app.config.follow_symlinks,
    )
}

fn include_symlinks_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Include symlinked files",
        &mut app.config.include_symlinks,
    )
}

fn isolate_roots_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(ui, app.scanning, lang, "Isolate roots", &mut app.config.isolate_roots)
}

fn one_file_system_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "One file system",
        &mut app.config.one_file_system,
    )
}

fn skip_unreadable_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Skip unreadable",
        &mut app.config.skip_unreadable,
    )
}

fn skip_readonly_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Skip read-only",
        &mut app.config.skip_readonly,
    )
}

fn allowed_uids_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    csv_u32_row(ui, lang, "Allowed UIDs", app.scanning, &mut app.config.allowed_uids)
}

fn allowed_gids_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    csv_u32_row(ui, lang, "Allowed GIDs", app.scanning, &mut app.config.allowed_gids)
}

fn include_images_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Include images",
        &mut app.config.include_images,
    )
}

/// A CSV text field for one extension list. The raw text stays in `draft`
/// while typing; Enter or leaving the field parses it with `parse_csv_list`.
fn csv_list_row(
    ui: &mut egui::Ui,
    lang: Lang,
    label: &'static str,
    scanning: bool,
    draft: &mut Option<String>,
    list: &mut Vec<String>,
) -> bool {
    ui.label(tr(lang, label));
    let current = list.join(", ");
    rescan_on_change(ui, scanning, lang, |ui| {
        let mut text = draft_text(draft, &current).to_string();
        let response = ui.add(
            egui::TextEdit::singleline(&mut text)
                .hint_text("mp4, mkv")
                .desired_width(200.0),
        );
        if response.changed() {
            *draft = Some(text);
        }
        if response.lost_focus() {
            if let Some(text) = draft.take() {
                let parsed = parse_csv_list(&text);
                if parsed != *list {
                    *list = parsed;
                    return true;
                }
            }
        }
        false
    })
}

/// A CSV text field for a list of numeric ids (UIDs/GIDs). The raw text stays
/// in egui's temporary data while typing; leaving the field parses it with
/// `parse_csv_list`, dropping entries that are not `u32` numbers.
fn csv_u32_row(
    ui: &mut egui::Ui,
    lang: Lang,
    label: &'static str,
    scanning: bool,
    list: &mut Vec<u32>,
) -> bool {
    ui.label(tr(lang, label));
    let id = egui::Id::new(("csv_u32_row", label));
    let current = list
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    rescan_on_change(ui, scanning, lang, |ui| {
        let draft = ui.ctx().data(|data| data.get_temp::<String>(id));
        let mut text = draft.unwrap_or_else(|| current.clone());
        let response = ui.add(
            egui::TextEdit::singleline(&mut text)
                .hint_text("1000, 1001")
                .desired_width(200.0),
        );
        if response.changed() {
            ui.ctx().data_mut(|data| data.insert_temp(id, text));
        }
        if response.lost_focus() {
            if let Some(text) = ui.ctx().data_mut(|data| data.remove_temp::<String>(id)) {
                let parsed: Vec<u32> = parse_csv_list(&text)
                    .iter()
                    .filter_map(|part| part.parse::<u32>().ok())
                    .collect();
                if parsed != *list {
                    *list = parsed;
                    return true;
                }
            }
        }
        false
    })
}

/// Applies typed date text to the bound value: empty clears it, a valid date
/// sets it, an invalid one leaves it untouched.
fn apply_date_text(text: &str, value: &mut Option<i64>) -> bool {
    if text.trim().is_empty() {
        value.take().is_some()
    } else if let Some(millis) = parse_date_millis(text.trim()) {
        let changed = *value != Some(millis);
        *value = Some(millis);
        changed
    } else {
        false
    }
}

/// A UTC date bound to `value`, edited as text: `draft` keeps the typed text
/// until it parses or is cleared.
fn date_row(
    ui: &mut egui::Ui,
    lang: Lang,
    label: &'static str,
    scanning: bool,
    draft: &mut Option<String>,
    value: &mut Option<i64>,
) -> bool {
    ui.label(tr(lang, label));
    let current = value.map(format_date_millis).unwrap_or_default();
    rescan_on_change(ui, scanning, lang, |ui| {
        let mut text = draft_text(draft, &current).to_string();
        let response = ui.add(
            egui::TextEdit::singleline(&mut text)
                .hint_text("YYYY-MM-DD")
                .desired_width(100.0),
        );
        let mut changed = false;
        if response.changed() {
            changed = apply_date_text(&text, value);
            *draft = if text.trim().is_empty() {
                Some(text)
            } else if parse_date_millis(text.trim()).is_some() {
                None
            } else {
                Some(text)
            };
        }
        if draft.as_deref().is_some_and(|text| {
            !text.trim().is_empty() && parse_date_millis(text.trim()).is_none()
        }) {
            ui.colored_label(ui.visuals().error_fg_color, tr(lang, "Use YYYY-MM-DD"));
        }
        changed
    })
}

#[cfg(feature = "onnx")]
fn format_triplet(values: [f32; 3]) -> String {
    format!("{}, {}, {}", values[0], values[1], values[2])
}

/// Applies typed triplet text: empty resets to `default`, a valid triplet
/// sets it, anything else leaves it untouched.
#[cfg(feature = "onnx")]
fn apply_triplet_text(text: &str, values: &mut [f32; 3], default: [f32; 3]) -> bool {
    if text.trim().is_empty() {
        let changed = *values != default;
        *values = default;
        changed
    } else if let Some(parsed) = parse_triplet(text) {
        let changed = *values != parsed;
        *values = parsed;
        changed
    } else {
        false
    }
}

/// Three normalized floats bound to `values`, edited as text: `draft` keeps
/// the typed text until it parses or is cleared (which restores `default`).
#[cfg(feature = "onnx")]
fn triplet_row(
    ui: &mut egui::Ui,
    lang: Lang,
    label: &'static str,
    scanning: bool,
    draft: &mut Option<String>,
    values: &mut [f32; 3],
    default: [f32; 3],
) -> bool {
    ui.label(tr(lang, label));
    let current = format_triplet(*values);
    rescan_on_change(ui, scanning, lang, |ui| {
        let mut text = draft_text(draft, &current).to_string();
        let response = ui.add(
            egui::TextEdit::singleline(&mut text)
                .hint_text("0.485, 0.456, 0.406")
                .desired_width(160.0),
        );
        let mut changed = false;
        if response.changed() {
            changed = apply_triplet_text(&text, values, default);
            *draft = if text.trim().is_empty() || parse_triplet(&text).is_some() {
                None
            } else {
                Some(text)
            };
        }
        if draft.as_deref().is_some_and(|text| parse_triplet(text).is_none()) {
            ui.colored_label(ui.visuals().error_fg_color, tr(lang, "Use three numbers"));
        }
        changed
    })
}

/// Every folder state the editor offers.
const FOLDER_STATES: [FolderState; 3] = [
    FolderState::Normal,
    FolderState::Reference,
    FolderState::Excluded,
];

fn folder_state_label(state: FolderState) -> &'static str {
    match state {
        FolderState::Normal => "Normal",
        FolderState::Reference => "Reference",
        FolderState::Excluded => "Excluded",
    }
}

/// State picked for the next added folder; transient UI state, kept across
/// frames in egui's temporary data instead of the settings file.
fn folder_state_add_choice(ui: &mut egui::Ui, lang: Lang) -> FolderState {
    let id = egui::Id::unique("folder_state_add_choice");
    let mut state = ui
        .ctx()
        .data(|data| data.get_temp::<FolderState>(id))
        .unwrap_or_default();
    egui::ComboBox::from_id_salt("folder_state_add")
        .selected_text(tr(lang, folder_state_label(state)))
        .show_ui(ui, |ui| {
            for option in FOLDER_STATES {
                ui.selectable_value(
                    &mut state,
                    option,
                    tr(lang, folder_state_label(option)),
                );
            }
        });
    ui.ctx().data_mut(|data| data.insert_temp(id, state));
    state
}

/// One line per configured folder (path, state picker, Remove) plus a line
/// adding a folder from the path draft. Any change rescans.
fn folder_states_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Folder states"));
    rescan_on_change(ui, app.scanning, lang, |ui| {
        let mut changed = false;
        let mut remove = None;
        let mut add = None;
        ui.vertical(|ui| {
            for (index, entry) in app.config.folder_states.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(entry.path.display().to_string());
                    let mut state = entry.state;
                    egui::ComboBox::from_id_salt(("folder_state", index))
                        .selected_text(tr(lang, folder_state_label(state)))
                        .show_ui(ui, |ui| {
                            for option in FOLDER_STATES {
                                ui.selectable_value(
                                    &mut state,
                                    option,
                                    tr(lang, folder_state_label(option)),
                                );
                            }
                        });
                    if state != entry.state {
                        entry.state = state;
                        changed = true;
                    }
                    if ui.small_button(tr(lang, "Remove")).clicked() {
                        remove = Some(index);
                    }
                });
            }
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut app.settings.drafts.folder_state_path)
                        .hint_text(tr(lang, "Folder path"))
                        .desired_width(180.0),
                );
                let state = folder_state_add_choice(ui, lang);
                if ui.button(tr(lang, "Add")).clicked() {
                    add = Some(state);
                }
            });
        });
        if let Some(state) = add {
            let path = app.settings.drafts.folder_state_path.clone();
            if !path.trim().is_empty() {
                add_folder_state_entry(&mut app.config, &path, state);
                app.settings.drafts.folder_state_path.clear();
                changed = true;
            }
        }
        if let Some(index) = remove {
            remove_folder_state_entry(&mut app.config, index);
            changed = true;
        }
        changed
    })
}

/// Pointer rows: originals and reference folders are edited from the toolbar
/// chips in the main window, so settings only says where to find them.
fn originals_folders_hint_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.weak(tr(
        lang,
        "Set originals folders from the toolbar in the main window.",
    ));
    false
}

fn reference_folders_hint_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.weak(tr(
        lang,
        "Set reference folders from the toolbar in the main window.",
    ));
    false
}

/// Applies committed output-name text: empty clears the name, anything else
/// is stored trimmed.
#[cfg_attr(not(feature = "onnx"), allow(dead_code))]
fn apply_output_name_text(text: &str, value: &mut Option<String>) -> bool {
    let name = (!text.trim().is_empty()).then(|| text.trim().to_string());
    let changed = *value != name;
    *value = name;
    changed
}

#[cfg(feature = "onnx")]
fn ai_input_name_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "AI model input name"));
    let current = app.config.ai_model_spec.input_name.clone();
    rescan_on_change(ui, app.scanning, lang, |ui| {
        // The field edits a draft and commits when it is left, so the scan
        // does not restart for every typed character.
        let mut text = draft_text(&app.settings.drafts.ai_input_name, &current).to_string();
        let response = ui.add(
            egui::TextEdit::singleline(&mut text)
                .hint_text("input")
                .desired_width(150.0),
        );
        if response.changed() {
            app.settings.drafts.ai_input_name = Some(text);
        }
        if response.lost_focus() {
            if let Some(text) = app.settings.drafts.ai_input_name.take() {
                let name = text.trim().to_string();
                if name != app.config.ai_model_spec.input_name {
                    app.config.ai_model_spec.input_name = name;
                    return true;
                }
            }
        }
        false
    })
}

#[cfg(feature = "onnx")]
fn ai_output_name_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "AI model output name"));
    let current = app
        .config
        .ai_model_spec
        .output_name
        .clone()
        .unwrap_or_default();
    rescan_on_change(ui, app.scanning, lang, |ui| {
        let mut text = draft_text(&app.settings.drafts.ai_output_name, &current).to_string();
        let response = ui.add(
            egui::TextEdit::singleline(&mut text)
                .hint_text("auto")
                .desired_width(150.0),
        );
        if response.changed() {
            app.settings.drafts.ai_output_name = Some(text);
        }
        if response.lost_focus() {
            if let Some(text) = app.settings.drafts.ai_output_name.take() {
                return apply_output_name_text(&text, &mut app.config.ai_model_spec.output_name);
            }
        }
        false
    })
}

#[cfg(feature = "onnx")]
fn ai_input_size_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "AI model input size",
        &mut app.config.ai_model_spec.input_size,
        8..=4096,
        1.0,
        " px",
    )
}

#[cfg(feature = "onnx")]
fn ai_mean_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    triplet_row(
        ui,
        lang,
        "AI model mean",
        app.scanning,
        &mut app.settings.drafts.ai_mean,
        &mut app.config.ai_model_spec.mean,
        AiModelSpec::default().mean,
    )
}

#[cfg(feature = "onnx")]
fn ai_std_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    triplet_row(
        ui,
        lang,
        "AI model std",
        app.scanning,
        &mut app.settings.drafts.ai_std,
        &mut app.config.ai_model_spec.std,
        AiModelSpec::default().std,
    )
}

fn force_hardlink_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.checkbox(&mut app.config.force_hardlink, tr(lang, "Force hardlink"))
        .changed()
}

/// Ignored duplicate groups kept in the cache: the list loads on first
/// display, and each command applies to the cache then rescans.
fn ignored_groups_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Ignored groups"));
    if app.ignored_groups_view.is_none() {
        app.refresh_ignored_groups();
    }
    let command = {
        let entries = app.ignored_groups_view.as_deref().unwrap_or(&[]);
        crate::app::ignored_groups_section(ui, entries, lang)
    };
    app.handle_ignored_groups_command(command);
    false
}

/// Opens (or closes) the cache database viewer. Its rows load when it opens,
/// then reload after every operation applied from the viewer.
fn database_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    if ui.button(tr(lang, "Database")).clicked() {
        app.db_viewer_open = !app.db_viewer_open;
        if app.db_viewer_open {
            app.refresh_db_rows();
        }
    }
    false
}

fn scan_threads_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Scan threads"));
    ui.add(egui::DragValue::new(&mut app.config.scan_threads).range(1..=256))
        .on_hover_text(tr(
            lang,
            "Worker threads for scanning; the storage device can lower it",
        ))
        .changed()
}

fn treat_hardlinks_as_one_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    rescan_on_change(ui, app.scanning, lang, |ui| {
        ui.checkbox(
            &mut app.config.treat_hardlinks_as_one,
            tr(lang, "Treat hardlinks as one"),
        )
        .on_hover_text(tr(
            lang,
            "Report hard links to the same file as one file instead of duplicates",
        ))
        .changed()
    })
}

fn thumbnails_per_video_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Thumbnails per video",
        &mut app.config.thumbnail_count,
        1..=100,
        1.0,
        "",
    )
}

fn exact_all_files_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    rescan_on_change(ui, app.scanning, lang, |ui| {
        ui.checkbox(
            &mut app.config.exact_include_all_files,
            tr(lang, "Exact all files"),
        )
        .on_hover_text(tr(
            lang,
            "In exact mode compare every file, not only video extensions",
        ))
        .changed()
    })
}

fn music_tag_threshold_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Music tag threshold",
        &mut app.config.music_tag_threshold,
        0.0..=1.0,
        0.01,
        "",
    )
}

fn music_content_threshold_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Music content threshold",
        &mut app.config.music_content_threshold,
        0.0..=1.0,
        0.01,
        "",
    )
}

fn music_compare_content_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    bool_row(
        ui,
        app.scanning,
        lang,
        "Music compare content",
        &mut app.config.music_compare_content,
    )
}

fn music_duration_tolerance_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Music duration tolerance",
        &mut app.config.music_duration_tolerance_percent,
        0.0..=100.0,
        0.5,
        "%",
    )
}

fn name_similarity_threshold_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Name similarity threshold",
        &mut app.config.name_similarity_threshold,
        0.0..=1.0,
        0.01,
        "",
    )
}

fn name_size_tolerance_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    numeric_row(
        ui,
        app.scanning,
        lang,
        "Name size tolerance",
        &mut app.config.name_size_tolerance_percent,
        0.0..=100.0,
        0.5,
        "%",
    )
}

/// An optional depth limit: a checkbox enables it, a drag value edits it.
fn option_depth(
    ui: &mut egui::Ui,
    lang: Lang,
    label: &'static str,
    value: &mut Option<usize>,
) -> bool {
    let mut changed = false;
    let mut enabled = value.is_some();
    if ui.checkbox(&mut enabled, tr(lang, label)).changed() {
        *value = enabled.then_some(1);
        changed = true;
    }
    if let Some(depth) = value {
        changed |= ui
            .add(egui::DragValue::new(depth).range(1..=1024))
            .changed();
    }
    changed
}

fn thumbnail_position_row(
    ui: &mut egui::Ui,
    app: &mut GuiApp,
    _ctx: &egui::Context,
) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Thumbnail position"));
    ui.add(
        egui::Slider::new(&mut app.settings.thumbnail_position_percent, 0.0..=100.0)
            .suffix("%")
            .max_decimals(0),
    )
    .changed()
}

fn thumbnail_cache_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Thumbnail cache limit"));
    ui.add(
        egui::DragValue::new(&mut app.settings.thumbnail_cache_limit)
            .range(1..=100_000)
            .speed(1.0),
    )
    .changed()
}

fn path_contains_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Path contains"));
    string_list(ui, lang, &mut app.settings.filter.path_contains)
}

fn path_excludes_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    ui.label(tr(lang, "Path excludes"));
    string_list(ui, lang, &mut app.settings.filter.path_not_contains)
}

/// Edits a list of substrings: one text field per entry, plus add/remove.
/// Returns whether the list changed.
fn string_list(ui: &mut egui::Ui, lang: Lang, list: &mut Vec<String>) -> bool {
    let mut changed = false;
    let mut remove = None;
    ui.vertical(|ui| {
        for (index, entry) in list.iter_mut().enumerate() {
            ui.horizontal(|ui| {
                let response = ui.add(egui::TextEdit::singleline(entry).desired_width(180.0));
                changed |= response.changed();
                // An empty exclude entry would hide every file: drop it once
                // the user leaves the field.
                if response.lost_focus() && entry.trim().is_empty() {
                    remove = Some(index);
                }
                if ui.small_button(tr(lang, "Remove")).clicked() {
                    remove = Some(index);
                }
            });
        }
        if ui.small_button(tr(lang, "Add entry")).clicked() {
            list.push(String::new());
        }
    });
    if let Some(index) = remove {
        list.remove(index);
        changed = true;
    }
    changed
}

fn min_size_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    option_size(ui, lang, "Minimum size", &mut app.settings.filter.min_size, 0)
}

fn max_size_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    option_size(
        ui,
        lang,
        "Maximum size",
        &mut app.settings.filter.max_size,
        1 << 30,
    )
}

/// The value a byte bound gets when its checkbox is toggled: the row's
/// default while enabled, no bound at all while disabled.
fn enabled_value(enabled: bool, default: u64) -> Option<u64> {
    enabled.then_some(default)
}

/// An optional byte count: a checkbox enables the limit, a drag value edits it.
fn option_size(
    ui: &mut egui::Ui,
    lang: Lang,
    label: &'static str,
    value: &mut Option<u64>,
    default: u64,
) -> bool {
    let mut changed = false;
    let mut enabled = value.is_some();
    if ui.checkbox(&mut enabled, tr(lang, label)).changed() {
        *value = enabled_value(enabled, default);
        changed = true;
    }
    if let Some(bytes) = value {
        changed |= ui
            .add(egui::DragValue::new(bytes).speed(1.0).suffix(" B"))
            .changed();
    }
    changed
}

/// One line per quality criterion: an enabled checkbox plus Up/Down buttons.
/// Any change invalidates the keeper memo so the BEST badge and recommended
/// keeper follow on the next frame.
fn quality_order_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    let mut moved = None;
    let mut toggled = None;
    let len = app.settings.quality_order.len();
    ui.vertical(|ui| {
        for (index, &criterion) in app.settings.quality_order.iter().enumerate() {
            ui.horizontal(|ui| {
                let mut enabled = !app.settings.quality_disabled.contains(&criterion);
                if ui
                    .checkbox(&mut enabled, tr(lang, criterion.label()))
                    .changed()
                {
                    toggled = Some((criterion, enabled));
                }
                if ui
                    .add_enabled(index > 0, egui::Button::new(tr(lang, "Up")))
                    .clicked()
                {
                    moved = Some((index, true));
                }
                if ui
                    .add_enabled(index + 1 < len, egui::Button::new(tr(lang, "Down")))
                    .clicked()
                {
                    moved = Some((index, false));
                }
            });
        }
    });
    let mut changed = false;
    if let Some((criterion, enabled)) = toggled {
        let mut criteria = app.quality_criteria();
        set_criterion_enabled(&mut criteria, criterion, enabled);
        app.settings.quality_order = criteria.order;
        app.settings.quality_disabled = criteria.disabled;
        changed = true;
    }
    if let Some((index, up)) = moved {
        changed |= move_criterion(&mut app.settings.quality_order, index, up);
    }
    if changed {
        app.keeper_memo.invalidate();
    }
    changed
}

/// Keeper strategy and auto-apply, mirrored from the toolbar row: a change is
/// persisted by the caller, Apply re-picks the keepers and selection.
fn keep_strategy_setting_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let current = app.settings.keep_strategy.unwrap_or(KeepStrategy::Best);
    let mut strategy = current;
    let mut auto_apply = app.settings.auto_apply_keep;
    let response =
        crate::app::keep_strategy_row(ui, &mut strategy, &mut auto_apply, app.settings.language);
    let changed = strategy != current || auto_apply != app.settings.auto_apply_keep;
    if changed {
        app.settings.keep_strategy = Some(strategy);
        app.settings.auto_apply_keep = auto_apply;
    }
    let apply = response == crate::app::KeepRowResponse::Apply;
    if apply {
        app.settings.keep_strategy = Some(strategy);
        app.apply_keep_strategy(strategy);
    }
    changed || apply
}

fn rescan_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    if ui.button(tr(lang, "Rescan")).clicked() {
        app.start_scan();
    }
    false
}

fn undo_move_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    let can_undo = !app.last_moves.is_empty();
    if ui
        .add_enabled(can_undo, egui::Button::new(tr(lang, "Undo last move")))
        .clicked()
    {
        app.undo_last_move();
    }
    false
}

fn clear_filter_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    if ui.button(tr(lang, "Clear results filter")).clicked() {
        app.settings.filter = Default::default();
        return true;
    }
    false
}

fn close_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let lang = app.settings.language;
    if ui.button(tr(lang, "Close")).clicked() {
        app.settings_open = false;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picking_a_new_language_changes_the_setting_once() {
        let mut lang = Lang::English;
        assert!(!apply_language(&mut lang, None));
        assert!(!apply_language(&mut lang, Some(Lang::English)));
        assert!(apply_language(&mut lang, Some(Lang::Japanese)));
        assert_eq!(lang, Lang::Japanese);
        assert!(!apply_language(&mut lang, Some(Lang::Japanese)));
    }

    #[test]
    fn rows_match_in_either_language() {
        assert!(row_matches("Scan threads", Lang::English, "threads"));
        assert!(row_matches("Scan threads", Lang::Japanese, "スレッド"));
        // The English key stays searchable after the UI switches language.
        assert!(row_matches("Scan threads", Lang::Japanese, "threads"));
        assert!(!row_matches("Scan threads", Lang::Japanese, "存在しない"));
    }

    #[test]
    fn every_row_title_is_in_the_catalog() {
        for &(label, _) in SECTIONS.iter().flat_map(|section| section.rows.iter()) {
            assert!(
                crate::i18n::KEYS.contains(&label),
                "row title {label:?} is missing from KEYS"
            );
        }
    }

    #[test]
    fn search_is_case_insensitive_and_matches_substrings() {
        assert!(matches_search("Thumbnail position", "thumb"));
        assert!(matches_search("Thumbnail position", "THUMB"));
        assert!(!matches_search("Thumbnail position", "codec"));
    }

    #[test]
    fn enabling_a_size_bound_starts_at_its_default() {
        assert_eq!(enabled_value(true, 1 << 30), Some(1 << 30));
        assert_eq!(enabled_value(true, 0), Some(0));
        assert_eq!(enabled_value(false, 1 << 30), None);
        assert_eq!(enabled_value(false, 0), None);
    }

    #[test]
    fn empty_query_matches_everything() {
        assert!(matches_search("anything", ""));
    }

    #[test]
    fn surrounding_spaces_in_the_query_are_ignored() {
        assert!(matches_search("Thumbnail position", " thumb "));
    }

    #[test]
    fn sections_use_the_required_headings() {
        let titles: Vec<&str> = SECTIONS.iter().map(|section| section.title).collect();
        assert_eq!(
            titles,
            [
                "General",
                "Comparison",
                "Filters",
                "Scan",
                "Folders",
                "Advanced",
                "Results",
                "Quality",
                "Actions",
            ]
        );
    }

    #[test]
    fn pending_rescan_waits_for_the_pointer() {
        assert!(should_start_pending_scan(false, true));
        assert!(!should_start_pending_scan(true, true));
        assert!(!should_start_pending_scan(false, false));
    }

    #[test]
    fn quality_rows_are_searchable() {
        assert!(matches_search("Quality order", "quality"));
        let labels: Vec<&str> = SECTIONS
            .iter()
            .flat_map(|section| section.rows.iter())
            .map(|(label, _)| *label)
            .collect();
        assert!(
            labels.contains(&"Quality order"),
            "missing Quality order row"
        );
    }

    #[test]
    fn link_rows_are_searchable() {
        let labels: Vec<&str> = SECTIONS.iter().flat_map(|s| s.rows.iter()).map(|(l, _)| *l).collect();
        for expected in ["Include symlinked files", "Isolate roots"] {
            assert!(labels.contains(&expected), "missing {expected}");
        }
    }

    #[test]
    fn new_rows_are_searchable() {
        let labels: Vec<&str> = SECTIONS.iter().flat_map(|s| s.rows.iter()).map(|(l, _)| *l).collect();
        for expected in ["Comparison side", "Tolerance preset", "Check broken media"] {
            assert!(labels.contains(&expected), "missing {expected}");
        }
        assert!(matches_search("Comparison side", "side"));
    }

    #[test]
    fn fingerprint_and_filter_rows_are_searchable() {
        let labels: Vec<&str> = SECTIONS.iter().flat_map(|s| s.rows.iter()).map(|(l, _)| *l).collect();
        for expected in ["Visual fingerprint", "Rotated compare", "Excluded folders", "Scan threads"] {
            assert!(labels.contains(&expected), "missing {expected}");
        }
        assert!(matches_search("Visual fingerprint", "finger"));
    }

    #[test]
    fn comparison_and_scan_rows_are_searchable() {
        let labels: Vec<&str> = SECTIONS.iter().flat_map(|s| s.rows.iter()).map(|(l, _)| *l).collect();
        for expected in ["Hash side", "Similarity percent", "Duration tolerance", "Scan threads", "Thumbnails per video"] {
            assert!(labels.contains(&expected), "missing {expected}");
        }
        assert!(matches_search("Hash side", "hash"));
    }

    #[test]
    fn search_narrows_the_row_table() {
        let visible: Vec<&str> = SECTIONS
            .iter()
            .flat_map(|section| section.rows.iter())
            .filter(|(label, _)| matches_search(label, "thumb"))
            .map(|(label, _)| *label)
            .collect();
        assert_eq!(
            visible,
            [
                "Thumbnails per video",
                "Thumbnail position",
                "Thumbnail cache limit"
            ]
        );
    }

    #[test]
    fn filters_folders_and_advanced_rows_are_searchable() {
        let labels: Vec<&str> = SECTIONS.iter().flat_map(|s| s.rows.iter()).map(|(l, _)| *l).collect();
        for expected in ["Excluded patterns", "Folder states", "Force hardlink"] {
            assert!(labels.contains(&expected), "missing {expected}");
        }
    }

    #[test]
    fn every_config_field_has_a_reachable_row() {
        let labels: Vec<&str> = SECTIONS.iter().flat_map(|s| s.rows.iter()).map(|(l, _)| *l).collect();
        for expected in [
            "Include images",
            "Partial clip detection",
            "Partial clip requires visual match",
            "Music compare content",
            "Music duration tolerance",
            "Originals folders",
            "Reference folders",
        ] {
            assert!(labels.contains(&expected), "missing {expected}");
        }
        // AI controls (including the model spec rows) exist only in an ONNX build.
        for expected in [
            "AI partial detection",
            "AI model input name",
            "AI model output name",
            "AI model input size",
            "AI model mean",
            "AI model std",
        ] {
            assert_eq!(
                labels.contains(&expected),
                cfg!(feature = "onnx"),
                "{expected}"
            );
        }
    }

    #[test]
    fn an_invalid_date_leaves_the_value_untouched() {
        let mut value = Some(1);
        assert!(!apply_date_text("not a date", &mut value));
        assert_eq!(value, Some(1));
        assert!(apply_date_text("", &mut value));
        assert_eq!(value, None);
        assert!(apply_date_text("1970-01-02", &mut value));
        assert_eq!(value, Some(86_400_000));
    }

    #[test]
    #[cfg(feature = "onnx")]
    fn a_triplet_applies_only_when_it_parses() {
        let mut values = [0.1, 0.2, 0.3];
        assert!(!apply_triplet_text("1,2", &mut values, [0.0; 3]));
        assert_eq!(values, [0.1, 0.2, 0.3]);
        assert!(apply_triplet_text("0.5, 0.5, 0.5", &mut values, [0.0; 3]));
        assert_eq!(values, [0.5, 0.5, 0.5]);
        assert!(apply_triplet_text("", &mut values, [0.0; 3]));
        assert_eq!(values, [0.0; 3]);
    }

    #[test]
    fn an_output_name_is_stored_trimmed_or_cleared() {
        let mut value = None;
        assert!(apply_output_name_text("  logits  ", &mut value));
        assert_eq!(value.as_deref(), Some("logits"));
        // Leaving the field without a net change does not rescan.
        assert!(!apply_output_name_text("logits", &mut value));
        assert!(apply_output_name_text("   ", &mut value));
        assert_eq!(value, None);
    }
}
