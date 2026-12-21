//! Side-by-side thumbnail comparison: zoom, pan, diff overlay and the
//! background worker that decodes and caches the frames.
//!
//! The window is opened from a duplicate group's "Preview" button and shows
//! one column per member. Frames are produced off the UI thread by
//! [`run_thumb_worker`], which consults the thumbnail cache before running
//! ffmpeg, so opening the same group twice is instant.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};

use eframe::egui;

use videoduplicate::cache::{Cache, CachedThumbnail};
use videoduplicate::sample::{CliFfmpeg, FrameSource};
use videoduplicate::settings::CompareMode;
use videoduplicate::text::Lang;
use videoduplicate::thumbnail::{
    diff_rgb, zoomed_uv, ThumbKey, THUMB_HEIGHT, THUMB_WIDTH,
};

use crate::app::GuiApp;
use crate::i18n::{fill, tr};

/// Display size of one preview, in points (the frame's 16:9 shape).
const PREVIEW_SIZE: egui::Vec2 = egui::vec2(320.0, 180.0);
/// Selectable compare modes, in menu order.
const COMPARE_MODES: [CompareMode; 4] = [
    CompareMode::SideBySide,
    CompareMode::Single,
    CompareMode::Swipe,
    CompareMode::Stacked,
];

/// A request for one thumbnail frame from the background worker.
pub struct ThumbRequest {
    /// Source file the frame is decoded from.
    pub path: PathBuf,
    /// Cache identity (file metadata plus sampled timestamp).
    pub key: ThumbKey,
    /// Timestamp passed to ffmpeg, kept for the reply.
    pub at_seconds: f64,
}

/// What the thumbnail worker sends back to the UI.
pub enum ThumbMessage {
    Done {
        path: PathBuf,
        at_seconds: f64,
        /// RGBA pixels, `width * height * 4` bytes.
        rgba: Vec<u8>,
        width: usize,
        height: usize,
    },
    Failed {
        path: PathBuf,
        reason: String,
    },
}

/// Raw RGBA pixels of a decoded thumbnail, kept for the diff view.
pub struct ThumbFrame {
    pub at_seconds: f64,
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// Keeps the pan inside the part of the frame visible at `zoom`.
///
/// Pan is measured in UV units: 0 is the frame centre and the limit is
/// `0.5 - 0.5 / zoom`, i.e. half the hidden margin on each side. At zoom 1
/// nothing is hidden, so the pan is always zero.
pub fn clamp_pan(pan: egui::Vec2, zoom: f32) -> egui::Vec2 {
    let limit = 0.5 - 0.5 / zoom.max(1.0);
    egui::vec2(pan.x.clamp(-limit, limit), pan.y.clamp(-limit, limit))
}

/// Splits `full` into the left `fraction` and the right remainder. The
/// fraction is clamped to 0..=1; a non-finite one counts as 0.
pub fn swipe_rects(full: egui::Rect, fraction: f32) -> (egui::Rect, egui::Rect) {
    let fraction = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let split = full.left() + full.width() * fraction;
    (
        egui::Rect::from_min_max(full.min, egui::pos2(split, full.max.y)),
        egui::Rect::from_min_max(egui::pos2(split, full.min.y), full.max),
    )
}

/// Splits the group members into rows of at most `columns` thumbnails; 0
/// means every member goes in one row. Empty input gives no rows.
pub fn member_rows(paths: &[PathBuf], columns: usize) -> Vec<Vec<PathBuf>> {
    if columns == 0 {
        return if paths.is_empty() {
            Vec::new()
        } else {
            vec![paths.to_vec()]
        };
    }
    paths.chunks(columns).map(<[PathBuf]>::to_vec).collect()
}

/// Menu text of a compare mode.
fn mode_label(lang: Lang, mode: CompareMode) -> &'static str {
    tr(
        lang,
        match mode {
            CompareMode::SideBySide => "Side by side",
            CompareMode::Single => "Single",
            CompareMode::Swipe => "Swipe",
            CompareMode::Stacked => "Stacked",
        },
    )
}

/// Pin state after the window draws `group`: a pin that belongs to another
/// group is dropped so it never leaks into a different group's previews.
fn pinned_in_group(
    pinned: bool,
    pinned_group: Option<usize>,
    group: usize,
) -> (bool, Option<usize>) {
    if pinned_group == Some(group) {
        (pinned, pinned_group)
    } else {
        (false, Some(group))
    }
}

/// Expands RGB24 into the RGBA layout egui textures use.
fn rgb_to_rgba(rgb: &[u8]) -> Vec<u8> {
    let (pixels, _) = rgb.as_chunks::<3>();
    pixels
        .iter()
        .flat_map(|px| [px[0], px[1], px[2], 255])
        .collect()
}

/// Drops the alpha channel so `diff_rgb` sees aligned RGB channels.
fn rgba_to_rgb(rgba: &[u8]) -> Vec<u8> {
    let (pixels, _) = rgba.as_chunks::<4>();
    pixels.iter().flat_map(|px| [px[0], px[1], px[2]]).collect()
}

/// Body of the thumbnail worker thread: serves requests until the UI drops
/// its end of the channel, consulting the cache before decoding.
pub fn run_thumb_worker(db: PathBuf, requests: Receiver<ThumbRequest>, out: Sender<ThumbMessage>) {
    let cache = Cache::open(&db);
    let source = CliFfmpeg::default();
    for request in requests {
        let message = match &cache {
            Ok(cache) => thumbnail_for(cache, &source, &request),
            Err(err) => ThumbMessage::Failed {
                path: request.path,
                reason: format!("Cannot open the thumbnail cache: {err}"),
            },
        };
        if out.send(message).is_err() {
            break;
        }
    }
}

/// Cache hit, else decode with ffmpeg, store the result and report it.
fn thumbnail_for(cache: &Cache, source: &CliFfmpeg, request: &ThumbRequest) -> ThumbMessage {
    let path = request.path.clone();
    let at_seconds = request.at_seconds;
    match cache.get_thumbnail(&request.key) {
        Ok(Some(thumb)) => ThumbMessage::Done {
            path,
            at_seconds,
            width: thumb.width as usize,
            height: thumb.height as usize,
            rgba: thumb.rgba,
        },
        Ok(None) => match source.rgb_frame_at(&request.path, at_seconds) {
            Ok(Some(rgb)) => {
                let rgba = rgb_to_rgba(&rgb);
                let thumb = CachedThumbnail {
                    width: THUMB_WIDTH as u32,
                    height: THUMB_HEIGHT as u32,
                    rgba: rgba.clone(),
                };
                // A cache write failure only costs a re-decode next time:
                // the frame itself is still shown.
                let _ = cache.put_thumbnail(&request.key, &thumb);
                ThumbMessage::Done {
                    path,
                    at_seconds,
                    rgba,
                    width: THUMB_WIDTH,
                    height: THUMB_HEIGHT,
                }
            }
            Ok(None) => ThumbMessage::Failed {
                path,
                reason: format!("No frame at {at_seconds:.1}s"),
            },
            Err(err) => ThumbMessage::Failed {
                path,
                reason: format!("{err:#}"),
            },
        },
        Err(err) => ThumbMessage::Failed {
            path,
            reason: format!("Cache read failed: {err}"),
        },
    }
}

/// Draws the comparison window for `group_index` and loads what it needs.
pub fn compare_window(app: &mut GuiApp, ui: &mut egui::Ui, group_index: usize) {
    let lang = app.settings.language;
    let Some(paths) = app.group_paths(group_index) else {
        // The group vanished (rescan): close the window instead of showing
        // stale members.
        app.compare_group = None;
        return;
    };
    let mut open = true;
    // A pin belongs to the group it was set in: never show it on another.
    (app.compare_pinned, app.compare_pinned_group) = pinned_in_group(
        app.compare_pinned,
        app.compare_pinned_group,
        group_index,
    );
    egui::Window::new(fill(
        tr(lang, "Compare group {}"),
        &[&(group_index + 1).to_string()],
    ))
    .open(&mut open)
    .default_width(720.0)
    .show(ui.ctx(), |ui| {
        ui.horizontal_wrapped(|ui| {
            let mode_before = app.settings.compare_mode;
            egui::ComboBox::from_id_salt("compare_mode")
                .selected_text(mode_label(lang, app.settings.compare_mode))
                .show_ui(ui, |ui| {
                    for mode in COMPARE_MODES {
                        ui.selectable_value(
                            &mut app.settings.compare_mode,
                            mode,
                            mode_label(lang, mode),
                        );
                    }
                });
            let sensitivity = ui.add(
                egui::Slider::new(&mut app.settings.diff_amplify, 1..=16)
                    .text(tr(lang, "Diff sensitivity")),
            );
            if sensitivity.changed() {
                // Cached diffs were built with the old amplification.
                app.diff_cache.clear();
            }
            if mode_before != app.settings.compare_mode || sensitivity.changed() {
                app.persist_settings();
            }
            ui.checkbox(&mut app.compare_show_diff, tr(lang, "Show diff"));
            if app.settings.compare_mode != CompareMode::Swipe {
                let zoom = ui.add(
                    egui::Slider::new(&mut app.compare_zoom, 1.0..=4.0).text(tr(lang, "Zoom")),
                );
                if zoom.changed() {
                    let zoom = app.compare_zoom;
                    for pan in app.compare_pan.values_mut() {
                        *pan = clamp_pan(*pan, zoom);
                    }
                }
            }
            if app.settings.compare_mode == CompareMode::SideBySide {
                ui.label(tr(lang, "Columns"));
                if ui
                    .add(egui::DragValue::new(&mut app.settings.compare_columns).range(0..=8))
                    .changed()
                {
                    app.persist_settings();
                }
            }
            ui.label(tr(
                lang,
                "The diff is against the first file; hover a preview to peek.",
            ));
        });
        let first = paths.first().cloned();
        match app.settings.compare_mode {
            CompareMode::SideBySide => {
                for row in member_rows(&paths, app.settings.compare_columns) {
                    ui.horizontal_wrapped(|ui| {
                        for path in &row {
                            let is_first = first.as_deref() == Some(path.as_path());
                            member_column(app, ui, path, first.as_deref(), is_first);
                        }
                    });
                }
            }
            CompareMode::Stacked => {
                egui::ScrollArea::vertical()
                    .max_height(480.0)
                    .show(ui, |ui| {
                        for path in &paths {
                            let is_first = first.as_deref() == Some(path.as_path());
                            member_column(app, ui, path, first.as_deref(), is_first);
                        }
                    });
            }
            CompareMode::Single => {
                let count = paths.len();
                if count > 0 {
                    app.compare_focus = app.compare_focus.min(count - 1);
                    ui.horizontal(|ui| {
                        if ui.button(tr(lang, "Previous")).clicked() {
                            app.compare_focus = (app.compare_focus + count - 1) % count;
                        }
                        ui.label(format!("{} / {}", app.compare_focus + 1, count));
                        if ui.button(tr(lang, "Next")).clicked() {
                            app.compare_focus = (app.compare_focus + 1) % count;
                        }
                    });
                    let path = &paths[app.compare_focus];
                    let is_first = first.as_deref() == Some(path.as_path());
                    member_column(app, ui, path, first.as_deref(), is_first);
                }
            }
            CompareMode::Swipe => swipe_view(app, ui, lang, &paths),
        }
    });
    if !open {
        app.compare_group = None;
    }
}

/// One group member: its thumbnail with zoom/pan and its diff against the
/// first member (always when "Show diff" or the pin is on, on hover otherwise).
fn member_column(
    app: &mut GuiApp,
    ui: &mut egui::Ui,
    path: &Path,
    first: Option<&Path>,
    is_first: bool,
) {
    let lang = app.settings.language;
    ui.vertical(|ui| {
        ui.set_width(PREVIEW_SIZE.x);
        ui.strong(file_label(path))
            .on_hover_text(path.display().to_string());

        app.ensure_thumbnail(path);
        let texture = app.thumb_cache.get(path).cloned();
        let Some(texture) = texture else {
            let failure = app.thumb_failed.get(path).cloned();
            let mut retry = false;
            ui.allocate_ui(PREVIEW_SIZE, |ui| {
                if let Some(reason) = failure {
                    ui.colored_label(
                        egui::Color32::from_rgb(220, 90, 90),
                        tr(lang, "Preview failed"),
                    );
                    ui.label(reason);
                    retry = ui.small_button(tr(lang, "Retry")).clicked();
                } else {
                    ui.label(tr(lang, "Loading…"));
                }
            });
            if retry {
                app.thumb_failed.remove(path);
            }
            return;
        };

        let zoom = app.compare_zoom;
        let pan = clamp_pan(app.compare_pan.get(path).copied().unwrap_or_default(), zoom);
        let (u0, v0, u1, v1) = zoomed_uv(zoom, (pan.x, pan.y));
        let uv = egui::Rect::from_min_max(egui::pos2(u0, v0), egui::pos2(u1, v1));
        let response = ui.add(
            egui::Image::new((texture.id(), PREVIEW_SIZE))
                .uv(uv)
                .sense(egui::Sense::click_and_drag()),
        );
        if response.dragged() {
            // Grab-and-drag: the picture follows the pointer, so the view
            // moves against the drag delta.
            let delta = response.drag_delta();
            let next = egui::vec2(
                pan.x - delta.x / PREVIEW_SIZE.x,
                pan.y - delta.y / PREVIEW_SIZE.y,
            );
            app.compare_pan
                .insert(path.to_path_buf(), clamp_pan(next, zoom));
        }
        if response.clicked() {
            // A click pins the diff so it stays visible without hovering.
            app.compare_pinned = !app.compare_pinned;
        }
        if !is_first
            && let Some(first) = first
            && (app.compare_show_diff || response.hovered() || app.compare_pinned)
            && let Some(diff) = ensure_diff(app, first, path)
        {
            ui.painter()
                .image(diff.id(), response.rect, uv, egui::Color32::WHITE);
        }
    });
}

/// Swipe compare: the first member underneath, the second clipped on top of
/// it at the slider position.
fn swipe_view(app: &mut GuiApp, ui: &mut egui::Ui, lang: Lang, paths: &[PathBuf]) {
    ui.add(egui::Slider::new(&mut app.compare_swipe, 0.0..=1.0).text(tr(lang, "Swipe")));
    let (Some(base), Some(other)) = (paths.first(), paths.get(1)) else {
        return;
    };
    ui.small(format!("{} / {}", file_label(base), file_label(other)));
    app.ensure_thumbnail(base);
    app.ensure_thumbnail(other);
    let (rect, response) = ui.allocate_exact_size(PREVIEW_SIZE, egui::Sense::click());
    let painter = ui.painter_at(rect);
    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
    if let Some(texture) = app.thumb_cache.get(base) {
        painter.image(texture.id(), rect, uv, egui::Color32::WHITE);
    } else {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            tr(lang, "Loading…"),
            egui::FontId::proportional(14.0),
            egui::Color32::GRAY,
        );
    }
    let (_, right) = swipe_rects(rect, app.compare_swipe);
    if let Some(texture) = app.thumb_cache.get(other) {
        painter
            .with_clip_rect(right)
            .image(texture.id(), rect, uv, egui::Color32::WHITE);
    }
    painter.line_segment(
        [right.left_top(), right.left_bottom()],
        egui::Stroke::new(2.0, egui::Color32::WHITE),
    );
    if response.clicked() {
        app.compare_pinned = !app.compare_pinned;
    }
    if (app.compare_show_diff || response.hovered() || app.compare_pinned)
        && let Some(diff) = ensure_diff(app, base, other)
    {
        painter.image(diff.id(), rect, uv, egui::Color32::WHITE);
    }
}

/// The file name shown above a preview, or the whole path when it has none.
fn file_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Builds (once per member) the amplified diff of `other` against `first`.
fn ensure_diff(app: &mut GuiApp, first: &Path, other: &Path) -> Option<egui::TextureHandle> {
    if let Some(texture) = app.diff_cache.get(other) {
        return Some(texture.clone());
    }
    let first_frame = app.thumb_frames.get(first)?;
    let other_frame = app.thumb_frames.get(other)?;
    if first_frame.width != other_frame.width
        || first_frame.height != other_frame.height
        || first_frame.width == 0
        || first_frame.height == 0
    {
        return None;
    }
    let diff = diff_rgb(
        &rgba_to_rgb(&first_frame.rgba),
        &rgba_to_rgb(&other_frame.rgba),
        app.settings.diff_amplify.clamp(1, 16),
    );
    let image =
        egui::ColorImage::from_rgba_unmultiplied([first_frame.width, first_frame.height], &diff);
    let texture = app.ctx.load_texture(
        format!("diff:{}", other.display()),
        image,
        egui::TextureOptions::LINEAR,
    );
    app.diff_cache.insert(other.to_path_buf(), texture.clone());
    Some(texture)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pan_is_limited_by_zoom() {
        assert_eq!(clamp_pan(egui::vec2(0.9, -0.9), 1.0), egui::Vec2::ZERO);
        assert_eq!(clamp_pan(egui::vec2(0.9, 0.0), 2.0), egui::vec2(0.25, 0.0));
    }

    #[test]
    fn swipe_rects_clamp_the_fraction() {
        let full = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(100.0, 50.0));
        let (left, right) = swipe_rects(full, 0.25);
        assert_eq!(left.width(), 25.0);
        assert_eq!(right.width(), 75.0);
        let (left, right) = swipe_rects(full, 2.0);
        assert_eq!(left.width(), 100.0);
        assert_eq!(right.width(), 0.0);
    }

    #[test]
    fn member_rows_chunk_by_column_count() {
        let paths: Vec<PathBuf> = ["a", "b", "c"].iter().map(PathBuf::from).collect();
        assert_eq!(member_rows(&paths, 0), vec![paths.clone()]);
        assert_eq!(
            member_rows(&paths, 2),
            vec![
                vec![PathBuf::from("a"), PathBuf::from("b")],
                vec![PathBuf::from("c")]
            ]
        );
        assert!(member_rows(&[], 3).is_empty());
        assert!(member_rows(&[], 0).is_empty());
    }

    #[test]
    fn a_pin_does_not_leak_into_another_group() {
        assert_eq!(pinned_in_group(true, Some(3), 3), (true, Some(3)));
        assert_eq!(pinned_in_group(true, Some(3), 4), (false, Some(4)));
        assert_eq!(pinned_in_group(false, None, 1), (false, Some(1)));
    }
}
