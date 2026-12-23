//! Metadata comparison window: one column per duplicate-group member and one
//! row per scanned property (duration, size, resolution, codec, ...).
//!
//! Opened from a duplicate group's "Metadata" button; properties the scan did
//! not collect are shown as "-".

use eframe::egui;

use videoduplicate::probe::EntryKind;
use videoduplicate::scan::ScannedEntry;
use videoduplicate::text::Lang;

use crate::app::{format_bitrate, format_timestamp, human_size, GuiApp};
use crate::i18n::{fill, tr};

/// One row of the comparison table: the label and one value per member.
type MetadataRow = (String, Vec<String>);

fn kind_label(kind: EntryKind, lang: Lang) -> &'static str {
    match kind {
        EntryKind::Video => tr(lang, "Video"),
        EntryKind::Image => tr(lang, "Image"),
    }
}

/// Builds one row: the label and each member's value, in `entries` order.
fn row(
    label: &str,
    entries: &[&ScannedEntry],
    mut value: impl FnMut(&ScannedEntry) -> String,
) -> MetadataRow {
    (
        label.to_string(),
        entries.iter().map(|entry| value(entry)).collect(),
    )
}

/// Comparison table rows: the label and each member's formatted value, in
/// the same order as `entries`.
pub fn metadata_rows(entries: &[&ScannedEntry], lang: Lang) -> Vec<MetadataRow> {
    vec![
        row(tr(lang, "Kind"), entries, |entry| {
            kind_label(entry.kind, lang).to_string()
        }),
        row(tr(lang, "Duration"), entries, |entry| {
            format!("{:.1}s", entry.duration)
        }),
        row(tr(lang, "Size"), entries, |entry| human_size(entry.size)),
        row(tr(lang, "Resolution"), entries, |entry| match (entry.width, entry.height) {
            (Some(width), Some(height)) => format!("{width}x{height}"),
            _ => "-".to_string(),
        }),
        row(tr(lang, "Codec"), entries, |entry| {
            entry.codec.clone().unwrap_or_else(|| "-".to_string())
        }),
        row(tr(lang, "Bitrate"), entries, |entry| {
            entry
                .bitrate
                .map(format_bitrate)
                .unwrap_or_else(|| "-".to_string())
        }),
        row(tr(lang, "FPS"), entries, |entry| {
            entry
                .fps
                .map(|fps| format!("{fps:.2}"))
                .unwrap_or_else(|| "-".to_string())
        }),
        // 0 is the scan's sentinel for a missing modification time.
        row(tr(lang, "Modified"), entries, |entry| {
            if entry.mtime == 0 {
                "-".to_string()
            } else {
                format_timestamp(entry.mtime)
            }
        }),
        row(tr(lang, "Samples"), entries, |entry| {
            entry.samples.len().to_string()
        }),
        row(tr(lang, "Too dark"), entries, |entry| {
            tr(lang, if entry.too_dark { "Yes" } else { "No" }).to_string()
        }),
        row(tr(lang, "Audio fingerprint"), entries, |entry| {
            entry
                .audio_fingerprint
                .as_ref()
                .map(|fingerprint| {
                    fill(tr(lang, "{} values"), &[&fingerprint.len().to_string()])
                })
                .unwrap_or_else(|| "-".to_string())
        }),
    ]
}

/// Draws the metadata comparison window for `group_index`.
pub fn metadata_window(app: &mut GuiApp, ui: &mut egui::Ui, group_index: usize) {
    let lang = app.settings.language;
    let Some(paths) = app.group_paths(group_index) else {
        // The group vanished (rescan): close the window instead of showing
        // stale members.
        app.metadata_group = None;
        return;
    };
    // Owned strings only: the window closure must not hold a borrow of the
    // app while the open flag writes back to it afterwards.
    let (members, rows): (Vec<String>, Vec<MetadataRow>) = {
        let entries: Vec<&ScannedEntry> = paths
            .iter()
            .filter_map(|path| app.entry_for(path))
            .collect();
        let members = entries
            .iter()
            .map(|entry| {
                entry
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| entry.path.display().to_string())
            })
            .collect();
        (members, metadata_rows(&entries, lang))
    };
    let mut open = true;
    egui::Window::new(fill(
        tr(lang, "Metadata group {}"),
        &[&(group_index + 1).to_string()],
    ))
    .open(&mut open)
    .default_width(560.0)
    .show(ui.ctx(), |ui| {
        if members.is_empty() {
            ui.label(tr(
                lang,
                "Metadata is not available for this group. Rescan the folder to reload it.",
            ));
            return;
        }
        egui::Grid::new("metadata_grid")
            .num_columns(members.len() + 1)
            .striped(true)
            .show(ui, |ui| {
                ui.strong(tr(lang, "Property"));
                for member in &members {
                    ui.strong(member);
                }
                ui.end_row();
                for (label, values) in &rows {
                    ui.label(label);
                    for value in values {
                        ui.monospace(value);
                    }
                    ui.end_row();
                }
            });
    });
    if !open {
        app.metadata_group = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_cover_every_compared_field() {
        let entry = ScannedEntry { path: "a.mp4".into(), kind: EntryKind::Video, duration: 12.5, samples: vec![], too_dark: false, audio_fingerprint: None, size: 1000, mtime: 0, width: Some(1920), height: Some(1080), bitrate: Some(4_000_000), codec: Some("h264".into()), fps: Some(30.0), captured_millis: None };
        let rows = metadata_rows(&[&entry], Lang::English);
        let labels: Vec<&str> = rows.iter().map(|(label, _)| label.as_str()).collect();
        for expected in ["Duration", "Size", "Resolution", "Codec", "Bitrate", "FPS", "Modified", "Samples"] {
            assert!(labels.contains(&expected), "missing {expected}");
        }
        assert!(rows.iter().find(|(l, _)| l == "Resolution").unwrap().1[0].contains("1920"));
    }

    #[test]
    fn timestamps_handle_epoch_leap_day_and_pre_epoch() {
        assert_eq!(format_timestamp(0), "1970-01-01 00:00:00");
        // 2000-02-29T00:00:00Z: a leap day in a century leap year.
        assert_eq!(format_timestamp(951_782_400_000), "2000-02-29 00:00:00");
        assert_eq!(format_timestamp(-1000), "1969-12-31 23:59:59");
    }
}
