//! Small widgets shared by the GUI views.

use std::path::Path;

use eframe::egui;

/// Ellipsis inserted between the two kept ends of an elided string.
const ELLIPSIS: char = '\u{2026}';

/// Shortens `text` to at most `max_chars` characters by keeping both ends and
/// joining them with `…`: the start of a path (drive, root) and its end (file
/// name) are what identify it.
///
/// Counts characters, never bytes, so multi-byte text is never split in the
/// middle of a code point.
pub fn middle_ellipsis(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars == 0 {
        return String::new();
    }
    // One character goes to the ellipsis; the rest is split evenly between
    // the two ends, the head taking the odd one.
    let keep = max_chars - 1;
    let head = keep.div_ceil(2);
    let tail = keep - head;
    let mut out: String = text.chars().take(head).collect();
    out.push(ELLIPSIS);
    out.extend(text.chars().skip(count - tail));
    out
}

/// Draws a path in the small monospace font, elided in the middle when the
/// available width cannot show all of it, with the full path as the hover
/// tooltip. `extra_tooltip` is appended on a second line (hard-link aliases).
pub fn path_label(ui: &mut egui::Ui, path: &Path, extra_tooltip: Option<&str>) {
    let full = path.display().to_string();
    let font = egui::FontId::new(
        egui::TextStyle::Small.resolve(ui.style()).size,
        egui::FontFamily::Monospace,
    );
    // How many characters fit in the cell: summed from the real glyph
    // advances, so wide (CJK) fallback glyphs count at their own width. A
    // little slack keeps the label off the cell edge.
    let usable = (ui.available_width() - 4.0).max(0.0);
    let max_chars = ui.fonts_mut(|fonts| {
        let mut width = 0.0;
        let mut fits = 0;
        for c in full.chars() {
            let advance = fonts.glyph_width(&font, c);
            if width + advance > usable {
                break;
            }
            width += advance;
            fits += 1;
        }
        fits
    });
    ui.add(
        egui::Label::new(
            egui::RichText::new(middle_ellipsis(&full, max_chars.max(1)))
                .small()
                .monospace(),
        )
        .truncate()
        .sense(egui::Sense::hover()),
    )
    .on_hover_text(match extra_tooltip {
        Some(extra) => format!("{full}\n{extra}"),
        None => full,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_unchanged() {
        assert_eq!(middle_ellipsis("a.mp4", 10), "a.mp4");
    }

    #[test]
    fn long_text_keeps_both_ends() {
        let text = "C:\\very\\long\\folder\\name\\video.mp4";
        let out = middle_ellipsis(text, 20);
        assert!(out.starts_with("C:\\very"));
        assert!(out.ends_with("video.mp4"));
        assert!(out.contains('\u{2026}'));
        assert!(out.chars().count() <= 20);
    }

    #[test]
    fn multibyte_text_is_safe() {
        let out = middle_ellipsis("日本語パス/とても長い/ファイル名.mp4", 12);
        assert!(out.chars().count() <= 12);
    }

    #[test]
    fn exact_length_is_unchanged() {
        assert_eq!(middle_ellipsis("abcde", 5), "abcde");
    }

    #[test]
    fn zero_budget_is_empty_and_tiny_budget_keeps_the_ellipsis() {
        assert_eq!(middle_ellipsis("abc", 0), "");
        assert_eq!(middle_ellipsis("abc", 1), "\u{2026}");
    }

    #[test]
    fn path_label_draws_without_panicking() {
        egui::__run_test_ui(|ui| {
            ui.set_max_width(60.0);
            path_label(ui, Path::new(r"C:\very\long\folder\name\video.mp4"), None);
            path_label(
                ui,
                Path::new(r"C:\very\long\folder\name\video.mp4"),
                Some("2 hardlink alias(es)"),
            );
        });
    }

    #[test]
    fn kittest_reads_the_rendered_path_label() {
        use egui_kittest::kittest::Queryable;

        let mut harness = egui_kittest::Harness::new_ui(|ui| {
            ui.set_max_width(400.0);
            path_label(ui, Path::new("a.mp4"), None);
        });
        harness.run();
        assert!(harness.query_by_label("a.mp4").is_some());
    }
}
