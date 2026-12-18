//! Searchable settings window, opened from the toolbar's "Settings" button.

use eframe::egui;

use videoduplicate::config::{FingerprintKind, TolerancePreset};
use videoduplicate::quality::{move_criterion, set_criterion_enabled};

use crate::app::GuiApp;

/// Whether a settings row labelled `label` should be shown for `query`.
/// Matching is case-insensitive and ignores surrounding spaces.
pub fn matches_search(label: &str, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty() || label.to_lowercase().contains(&query)
}

/// One settings row: the widget draws the row and returns whether it changed
/// a persisted setting.
type RowFn = fn(&mut egui::Ui, &mut GuiApp, &egui::Context) -> bool;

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
            ("Dark mode", dark_mode_row),
            ("Compact rows", compact_rows_row),
            ("Show delta", show_delta_row),
        ],
    },
    Section {
        title: "Scan",
        rows: &[
            ("Visual fingerprint", fingerprint_row),
            ("Comparison side", comparison_side_row),
            ("Tolerance preset", tolerance_preset_row),
            #[cfg(feature = "onnx")]
            ("AI similarity", ai_similarity_row),
            ("Rotated compare", rotated_compare_row),
            ("Minimum file size", min_file_size_row),
            ("Maximum file size", max_file_size_row),
            ("Excluded folders", excluded_folders_row),
            ("Maximum depth", max_depth_row),
            ("Include hidden folders", include_hidden_folders_row),
            ("Scan threads", scan_threads_row),
            ("Treat hardlinks as one", treat_hardlinks_as_one_row),
            ("Check broken media", check_broken_media_row),
            ("Thumbnail position", thumbnail_position_row),
            ("Thumbnail cache limit", thumbnail_cache_row),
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
        rows: &[("Quality order", quality_order_row)],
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
    let mut open = app.settings_open;
    let mut changed = false;
    egui::Window::new("Settings")
        .open(&mut open)
        .resizable(true)
        .default_width(460.0)
        .show(&ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label("Search:");
                ui.add(
                    egui::TextEdit::singleline(&mut app.settings_search)
                        .hint_text("Filter settings")
                        .desired_width(260.0),
                );
                if ui.button("Clear").clicked() {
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
                });
        });
    if !open {
        app.settings_open = false;
    }
    // Persist once per frame at most, even while a slider is dragged.
    if changed {
        app.persist_settings();
    }
}

fn section_ui(
    ui: &mut egui::Ui,
    section: &Section,
    query: &str,
    app: &mut GuiApp,
    ctx: &egui::Context,
) -> bool {
    if !section
        .rows
        .iter()
        .any(|(label, _)| matches_search(label, query))
    {
        return false;
    }
    ui.add_space(4.0);
    ui.heading(section.title);
    let mut changed = false;
    for &(label, draw) in section.rows {
        if matches_search(label, query) {
            ui.horizontal(|ui| changed |= draw(ui, app, ctx));
        }
    }
    changed
}

fn dark_mode_row(ui: &mut egui::Ui, app: &mut GuiApp, ctx: &egui::Context) -> bool {
    let mut changed = false;
    if ui.checkbox(&mut app.dark_mode, "Dark mode").changed() {
        app.dark_mode_preference = Some(app.dark_mode);
        ctx.set_theme(egui::Theme::from_dark_mode(app.dark_mode));
        changed = true;
    }
    if app.dark_mode_preference.is_none() {
        ui.weak("(following the system theme)");
    }
    changed
}

fn compact_rows_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.checkbox(&mut app.settings.compact_rows, "Compact rows")
        .changed()
}

fn show_delta_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.checkbox(&mut app.settings.show_delta, "Show delta")
        .changed()
}

fn dupes_only_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.checkbox(&mut app.settings.dupes_only, "Dupes only")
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
    ui.label("Visual fingerprint");
    let mut chosen = app.config.fingerprint;
    // The running scan already grouped with the old fingerprint: a change
    // now would silently disagree with the results on screen.
    ui.add_enabled_ui(!app.scanning, |ui| {
        egui::ComboBox::from_id_salt("fingerprint_kind")
            .selected_text(fingerprint_label(chosen))
            .show_ui(ui, |ui| {
                for kind in FINGERPRINTS {
                    ui.selectable_value(&mut chosen, kind, fingerprint_label(kind));
                }
            });
    })
    .response
    .on_disabled_hover_text("Wait for the scan to finish");
    if chosen == app.config.fingerprint {
        return false;
    }
    app.config.fingerprint = chosen;
    // The grouping changes with the fingerprint: rescan right away.
    app.start_scan();
    true
}

/// Comparison-grid sides offered by the settings row (the same 8/16/32 grid
/// the config clamps to).
const COMPARISON_SIDES: [usize; 3] = [8, 16, 32];

fn comparison_side_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.label("Comparison side");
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
    .on_disabled_hover_text("Wait for the scan to finish");
    if chosen == app.config.effective_comparison_side() {
        return false;
    }
    app.config.comparison_side = chosen;
    // The grid changes every sampled comparison: rescan right away.
    app.start_scan();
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
    ui.label("Tolerance preset");
    let mut chosen = app.config.tolerance_preset;
    ui.add_enabled_ui(!app.scanning, |ui| {
        egui::ComboBox::from_id_salt("tolerance_preset")
            .selected_text(tolerance_preset_label(chosen))
            .show_ui(ui, |ui| {
                for preset in TOLERANCE_PRESETS {
                    ui.selectable_value(&mut chosen, preset, tolerance_preset_label(preset));
                }
            });
    })
    .response
    .on_disabled_hover_text("Wait for the scan to finish");
    if chosen == app.config.tolerance_preset {
        return false;
    }
    app.config.tolerance_preset = chosen;
    // One-shot: the preset writes its values now, then manual edits win. It
    // only touches comparison tolerances, so orthogonal settings survive.
    if let Some(preset) = chosen {
        preset.apply(&mut app.config);
    }
    app.start_scan();
    true
}

/// Whole-video AI similarity: an extra pair source that needs the ONNX runtime,
/// so the row only exists in a build with the `onnx` feature.
#[cfg(feature = "onnx")]
fn ai_similarity_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let changed = ui
        .add_enabled(
            !app.scanning,
            egui::Checkbox::new(&mut app.config.enable_ai_similarity, "AI similarity"),
        )
        .on_hover_text(format!(
            "Compare whole videos with the AI embedding model ({}) as an extra pair source",
            crate::app::AI_MODEL_PATH
        ))
        .on_disabled_hover_text("Wait for the scan to finish")
        .changed();
    if changed {
        app.start_scan();
    }
    changed
}

fn check_broken_media_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let changed = ui
        .add_enabled(
            !app.scanning,
            egui::Checkbox::new(&mut app.config.verify_media_decode, "Check broken media"),
        )
        .on_hover_text("Fully decode every file to report broken media (slower)")
        .on_disabled_hover_text("Wait for the scan to finish")
        .changed();
    if changed {
        app.start_scan();
    }
    changed
}

fn rotated_compare_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.checkbox(&mut app.config.compare_rotated, "Rotated compare")
        .changed()
}

fn min_file_size_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    option_size(ui, "Minimum file size", &mut app.config.min_file_size, 0)
}

fn max_file_size_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    // A newly enabled maximum must not start at 0 B, which would exclude every file.
    option_size(ui, "Maximum file size", &mut app.config.max_file_size, 1 << 30)
}

fn excluded_folders_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.label("Excluded folders");
    string_list(ui, &mut app.config.excluded_dirs)
}

fn max_depth_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    option_depth(ui, "Maximum depth", &mut app.config.max_depth)
}

fn include_hidden_folders_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.checkbox(&mut app.config.include_hidden_dirs, "Include hidden folders")
        .changed()
}

fn scan_threads_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.label("Scan threads");
    ui.add(egui::DragValue::new(&mut app.config.scan_threads).range(1..=256))
        .on_hover_text("Worker threads for scanning; the storage device can lower it")
        .changed()
}

fn treat_hardlinks_as_one_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.checkbox(&mut app.config.treat_hardlinks_as_one, "Treat hardlinks as one")
        .on_hover_text("Report hard links to the same file as one file instead of duplicates")
        .changed()
}

/// An optional depth limit: a checkbox enables it, a drag value edits it.
fn option_depth(ui: &mut egui::Ui, label: &str, value: &mut Option<usize>) -> bool {
    let mut changed = false;
    let mut enabled = value.is_some();
    if ui.checkbox(&mut enabled, label).changed() {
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
    ui.label("Thumbnail position");
    ui.add(
        egui::Slider::new(&mut app.settings.thumbnail_position_percent, 0.0..=100.0)
            .suffix("%")
            .max_decimals(0),
    )
    .changed()
}

fn thumbnail_cache_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.label("Thumbnail cache limit");
    ui.add(
        egui::DragValue::new(&mut app.settings.thumbnail_cache_limit)
            .range(1..=100_000)
            .speed(1.0),
    )
    .changed()
}

fn path_contains_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.label("Path contains");
    string_list(ui, &mut app.settings.filter.path_contains)
}

fn path_excludes_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    ui.label("Path excludes");
    string_list(ui, &mut app.settings.filter.path_not_contains)
}

/// Edits a list of substrings: one text field per entry, plus add/remove.
/// Returns whether the list changed.
fn string_list(ui: &mut egui::Ui, list: &mut Vec<String>) -> bool {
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
                if ui.small_button("Remove").clicked() {
                    remove = Some(index);
                }
            });
        }
        if ui.small_button("Add entry").clicked() {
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
    option_size(ui, "Minimum size", &mut app.settings.filter.min_size, 0)
}

fn max_size_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    option_size(ui, "Maximum size", &mut app.settings.filter.max_size, 1 << 30)
}

/// The value a byte bound gets when its checkbox is toggled: the row's
/// default while enabled, no bound at all while disabled.
fn enabled_value(enabled: bool, default: u64) -> Option<u64> {
    enabled.then_some(default)
}

/// An optional byte count: a checkbox enables the limit, a drag value edits it.
fn option_size(ui: &mut egui::Ui, label: &str, value: &mut Option<u64>, default: u64) -> bool {
    let mut changed = false;
    let mut enabled = value.is_some();
    if ui.checkbox(&mut enabled, label).changed() {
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
    let mut moved = None;
    let mut toggled = None;
    let len = app.settings.quality_order.len();
    ui.vertical(|ui| {
        for (index, &criterion) in app.settings.quality_order.iter().enumerate() {
            ui.horizontal(|ui| {
                let mut enabled = !app.settings.quality_disabled.contains(&criterion);
                if ui.checkbox(&mut enabled, criterion.label()).changed() {
                    toggled = Some((criterion, enabled));
                }
                if ui.add_enabled(index > 0, egui::Button::new("Up")).clicked() {
                    moved = Some((index, true));
                }
                if ui
                    .add_enabled(index + 1 < len, egui::Button::new("Down"))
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

fn rescan_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    if ui.button("Rescan").clicked() {
        app.start_scan();
    }
    false
}

fn undo_move_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    let can_undo = !app.last_moves.is_empty();
    if ui
        .add_enabled(can_undo, egui::Button::new("Undo last move"))
        .clicked()
    {
        app.undo_last_move();
    }
    false
}

fn clear_filter_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    if ui.button("Clear results filter").clicked() {
        app.settings.filter = Default::default();
        return true;
    }
    false
}

fn close_row(ui: &mut egui::Ui, app: &mut GuiApp, _ctx: &egui::Context) -> bool {
    if ui.button("Close").clicked() {
        app.settings_open = false;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(titles, ["General", "Scan", "Results", "Quality", "Actions"]);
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
    fn search_narrows_the_row_table() {
        let visible: Vec<&str> = SECTIONS
            .iter()
            .flat_map(|section| section.rows.iter())
            .filter(|(label, _)| matches_search(label, "thumb"))
            .map(|(label, _)| *label)
            .collect();
        assert_eq!(visible, ["Thumbnail position", "Thumbnail cache limit"]);
    }
}
