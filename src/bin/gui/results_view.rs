//! Results table for the duplicate groups: configurable columns, sorting and
//! compact rows, drawn with `egui_extras::TableBuilder`.
//!
//! Every member of every group is one flat row. The group column carries the
//! group number and its best difference (a separator line opens each group),
//! the keeper radio and the quality badges live in their own column, and the
//! group actions (preview, metadata, ignore, details, link) are in the
//! menu at the start of each group.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use eframe::egui;
use egui_extras::{Column as TableColumn, TableBuilder};

use videoduplicate::scan::{NearDuplicateGroup, ScannedEntry};
use videoduplicate::settings::{ColumnVisibility, KeyBinding, ResultsFilter};
use videoduplicate::text::Lang;

use crate::app::{
    binding_matches, entries_by_path, format_bitrate, format_timestamp, human_size, resolve_keepers,
    GuiApp, LinkKind, LinkRequest,
};
use crate::i18n::{fill, tr};
use crate::widgets;

/// Green of the BEST badge, readable on both themes.
const BEST_COLOR: egui::Color32 = egui::Color32::from_rgb(46, 160, 67);

/// Inner height of the table header row.
const TABLE_HEADER_HEIGHT: f32 = 20.0;

/// Geometry of the results table, used to compute where a body row lands so
/// keyboard navigation can scroll to it even when the row is off-screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RowMetrics {
    pub row_height: f32,
    pub cell_margin_y: f32,
    pub row_line: f32,
    pub header_height: f32,
    pub header_line: f32,
}

impl RowMetrics {
    /// Reads the metrics from the egui visuals for a table with `row_height`
    /// inner body rows and a [`TABLE_HEADER_HEIGHT`] header.
    pub fn from_visuals(visuals: &egui::Visuals, row_height: f32) -> Self {
        Self {
            row_height,
            cell_margin_y: visuals.table.cell_margin.sum().y,
            row_line: visuals.table.row_stroke.width,
            header_height: TABLE_HEADER_HEIGHT,
            header_line: visuals.table.header_stroke.width,
        }
    }

    /// Outer stride of one body row: inner height, margins and the row line.
    pub fn stride(&self) -> f32 {
        self.row_height + self.cell_margin_y + self.row_line
    }

    /// Screen-space rect of body row `index` when the table starts at
    /// `top_left`: the header block comes first, then uniform rows.
    pub fn row_rect(&self, top_left: egui::Pos2, width: f32, index: usize) -> egui::Rect {
        let y = top_left.y
            + self.header_height
            + self.cell_margin_y
            + self.header_line
            + index as f32 * self.stride();
        egui::Rect::from_min_size(egui::pos2(top_left.x, y), egui::vec2(width, self.stride()))
    }
}

/// One configurable column of the results table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Column {
    Path,
    Size,
    Duration,
    Resolution,
    Codec,
    Bitrate,
    Fps,
    Similarity,
    Modified,
}

impl Column {
    /// Every column, in display order.
    pub const ALL: [Column; 9] = [
        Column::Path,
        Column::Size,
        Column::Duration,
        Column::Resolution,
        Column::Codec,
        Column::Bitrate,
        Column::Fps,
        Column::Similarity,
        Column::Modified,
    ];

    /// Stable key of the column in the saved settings.
    pub fn key(self) -> &'static str {
        match self {
            Column::Path => "path",
            Column::Size => "size",
            Column::Duration => "duration",
            Column::Resolution => "resolution",
            Column::Codec => "codec",
            Column::Bitrate => "bitrate",
            Column::Fps => "fps",
            Column::Similarity => "similarity",
            Column::Modified => "modified",
        }
    }

    /// Column for a saved key; `None` for a key this build does not know.
    pub fn from_key(key: &str) -> Option<Column> {
        Column::ALL.into_iter().find(|column| column.key() == key)
    }

    /// Header text of the column.
    pub fn label(self, lang: Lang) -> &'static str {
        match self {
            Column::Path => tr(lang, "Path"),
            Column::Size => tr(lang, "Size"),
            Column::Duration => tr(lang, "Duration"),
            Column::Resolution => tr(lang, "Resolution"),
            Column::Codec => tr(lang, "Codec"),
            Column::Bitrate => tr(lang, "Bitrate"),
            Column::Fps => tr(lang, "FPS"),
            Column::Similarity => tr(lang, "Similarity"),
            Column::Modified => tr(lang, "Modified"),
        }
    }

    /// Whether the column is enabled in the saved settings.
    pub fn visible(self, columns: &ColumnVisibility) -> bool {
        match self {
            Column::Path => columns.path,
            Column::Size => columns.size,
            Column::Duration => columns.duration,
            Column::Resolution => columns.resolution,
            Column::Codec => columns.codec,
            Column::Bitrate => columns.bitrate,
            Column::Fps => columns.fps,
            Column::Similarity => columns.similarity,
            Column::Modified => columns.modified,
        }
    }

    /// The visibility flag itself, for the column menu.
    fn flag(self, columns: &mut ColumnVisibility) -> &mut bool {
        match self {
            Column::Path => &mut columns.path,
            Column::Size => &mut columns.size,
            Column::Duration => &mut columns.duration,
            Column::Resolution => &mut columns.resolution,
            Column::Codec => &mut columns.codec,
            Column::Bitrate => &mut columns.bitrate,
            Column::Fps => &mut columns.fps,
            Column::Similarity => &mut columns.similarity,
            Column::Modified => &mut columns.modified,
        }
    }

    /// Sort key this column maps to; `None` for columns without an order.
    fn sort_column(self) -> Option<SortColumn> {
        match self {
            Column::Path => Some(SortColumn::Path),
            Column::Size => Some(SortColumn::Size),
            Column::Duration => Some(SortColumn::Duration),
            Column::Similarity => Some(SortColumn::Similarity),
            Column::Modified => Some(SortColumn::Modified),
            Column::Resolution | Column::Codec | Column::Bitrate | Column::Fps => None,
        }
    }

    /// Width policy of the column in the table: the saved width when there is
    /// one, the built-in default otherwise.
    fn table_column(self, saved: Option<f32>) -> TableColumn {
        let at_least = match self {
            Column::Path => 90.0,
            Column::Modified => 70.0,
            Column::Size | Column::Bitrate => 56.0,
            _ => 44.0,
        };
        if let Some(width) = saved {
            return TableColumn::initial(width).at_least(at_least).clip(true);
        }
        match self {
            Column::Path => TableColumn::remainder().at_least(at_least).clip(true),
            Column::Modified => TableColumn::initial(130.0).at_least(at_least).clip(true),
            _ => TableColumn::auto().at_least(at_least).clip(true),
        }
    }
}

/// Every column in the saved order: unknown and duplicate keys are dropped
/// and columns missing from the saved order are appended in [`Column::ALL`]
/// order.
fn full_column_order(order: &[String]) -> Vec<Column> {
    let mut columns: Vec<Column> = Vec::new();
    for key in order {
        if let Some(column) = Column::from_key(key) {
            if !columns.contains(&column) {
                columns.push(column);
            }
        }
    }
    for column in Column::ALL {
        if !columns.contains(&column) {
            columns.push(column);
        }
    }
    columns
}

/// The visible columns in the saved order, with the same cleanup as
/// [`full_column_order`].
pub fn ordered_columns(columns: &ColumnVisibility, order: &[String]) -> Vec<Column> {
    full_column_order(order)
        .into_iter()
        .filter(|column| column.visible(columns))
        .collect()
}

/// Column widths paired with their column keys, for the saved settings.
/// Widths beyond the column list are ignored.
pub fn capture_widths(columns: &[Column], widths: &[f32]) -> Vec<(String, f32)> {
    columns
        .iter()
        .zip(widths)
        .map(|(column, width)| (column.key().to_string(), *width))
        .collect()
}

/// Saved width of one column, if any.
fn saved_width(widths: &[(String, f32)], column: Column) -> Option<f32> {
    widths
        .iter()
        .find(|(key, _)| key == column.key())
        .map(|(_, width)| *width)
}

/// Whether the table layout changed since the last frame, remembering the
/// current one under `id`. The table keeps its column widths by position, so
/// a changed layout has to drop that state or widths stay with the position
/// instead of the column and get saved under the wrong key.
fn layout_changed(ctx: &egui::Context, id: egui::Id, columns: &[Column]) -> bool {
    let signature: Vec<&'static str> = columns.iter().map(|column| column.key()).collect();
    let previous = ctx.data_mut(|data| data.get_temp::<Vec<&'static str>>(id));
    let changed = previous.as_deref() != Some(signature.as_slice());
    if changed {
        ctx.data_mut(|data| data.insert_temp(id, signature));
    }
    changed
}

/// Column the results are sorted by.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortColumn {
    #[default]
    Group,
    Path,
    Size,
    Duration,
    Similarity,
    Modified,
}

/// One table row: a member of a duplicate group.
#[derive(Clone, Debug)]
pub struct Row {
    pub group_index: usize,
    /// Index of the member inside its group, in the group's path order.
    pub entry_index: usize,
    pub path: PathBuf,
    pub entry_size: u64,
    /// Best difference of the group (0..1), for the similarity sort and cell.
    pub similarity: f32,
    /// Duration of the member in seconds.
    pub duration: f64,
    /// Modification time in milliseconds since the Unix epoch.
    pub modified_millis: i64,
}

impl Row {
    /// Test constructor: only the fields the sorting tests need.
    #[cfg(test)]
    pub fn test(group_index: usize, path: impl Into<PathBuf>, entry_size: u64) -> Self {
        Self {
            group_index,
            entry_index: 0,
            path: path.into(),
            entry_size,
            similarity: 0.0,
            duration: 0.0,
            modified_millis: 0,
        }
    }
}

/// Sorts rows in place; `descending` flips the chosen column's order.
pub fn sort_rows(rows: &mut [Row], sort: SortColumn, descending: bool) {
    rows.sort_by(|a, b| {
        let ordering = match sort {
            SortColumn::Group => a
                .group_index
                .cmp(&b.group_index)
                .then(a.entry_index.cmp(&b.entry_index)),
            SortColumn::Path => a.path.cmp(&b.path),
            SortColumn::Size => a.entry_size.cmp(&b.entry_size),
            SortColumn::Duration => cmp_f64(a.duration, b.duration),
            SortColumn::Similarity => cmp_f64(f64::from(a.similarity), f64::from(b.similarity)),
            SortColumn::Modified => a.modified_millis.cmp(&b.modified_millis),
        };
        let ordering = if descending {
            ordering.reverse()
        } else {
            ordering
        };
        // Equal keys keep the table's natural group/member order.
        ordering.then_with(|| {
            a.group_index
                .cmp(&b.group_index)
                .then(a.entry_index.cmp(&b.entry_index))
        })
    });
}

/// Total order on floats: NaN counts as equal.
fn cmp_f64(a: f64, b: f64) -> Ordering {
    a.partial_cmp(&b).unwrap_or(Ordering::Equal)
}

/// Rows to show: all of them, or with `dupes_only` every group's keeper row
/// removed. A group without a keeper keeps all of its rows. Takes the rows by
/// value: they are built fresh every frame, so filtering happens in place
/// instead of cloning them.
pub fn visible_rows(mut rows: Vec<Row>, dupes_only: bool, keepers: &[Option<PathBuf>]) -> Vec<Row> {
    if dupes_only {
        rows.retain(|row| {
            keepers.get(row.group_index).and_then(Option::as_deref) != Some(row.path.as_path())
        });
    }
    rows
}

/// Moves the focused group index by one, wrapping around the ends. `None`
/// starts at the first group going forward and the last going backward; an
/// empty group list has nothing to focus.
pub fn next_group_index(
    current: Option<usize>,
    group_count: usize,
    forward: bool,
) -> Option<usize> {
    if group_count == 0 {
        return None;
    }
    Some(match current {
        None if forward => 0,
        None => group_count - 1,
        Some(index) if forward => (index + 1) % group_count,
        Some(index) => (index + group_count - 1) % group_count,
    })
}

/// Text of one column for one scanned entry; unknown values are "-".
pub fn cell_text(column: Column, entry: &ScannedEntry) -> String {
    match column {
        Column::Path => entry.path.display().to_string(),
        Column::Size => human_size(entry.size),
        Column::Duration => format!("{:.1}s", entry.duration),
        Column::Resolution => match (entry.width, entry.height) {
            (Some(width), Some(height)) => format!("{width}x{height}"),
            _ => "-".to_string(),
        },
        Column::Codec => entry.codec.clone().unwrap_or_else(|| "-".to_string()),
        Column::Bitrate => entry
            .bitrate
            .map(format_bitrate)
            .unwrap_or_else(|| "-".to_string()),
        Column::Fps => entry
            .fps
            .map(|fps| format!("{fps:.2}"))
            .unwrap_or_else(|| "-".to_string()),
        // Similarity is a property of the group, not of one file: the table
        // renders it from the row.
        Column::Similarity => "-".to_string(),
        // 0 is the scan's sentinel for a missing modification time.
        Column::Modified => {
            if entry.mtime == 0 {
                "-".to_string()
            } else {
                format_timestamp(entry.mtime)
            }
        }
    }
}

/// Signed difference between a row's entry and its group's keeper, for the
/// numeric columns only; `None` for text columns or values that are unknown
/// on either side.
pub fn delta_text(column: Column, entry: &ScannedEntry, keeper: &ScannedEntry) -> Option<String> {
    match column {
        Column::Size => Some(signed_delta(
            i128::from(entry.size) - i128::from(keeper.size),
            human_size,
        )),
        Column::Duration => Some(format!("{:+.1}s", entry.duration - keeper.duration)),
        // Resolution compares the pixel area, so a wider but shorter frame
        // still shows a negative delta.
        Column::Resolution => {
            let area = |entry: &ScannedEntry| {
                entry
                    .width
                    .zip(entry.height)
                    .map(|(width, height)| u64::from(width) * u64::from(height))
            };
            match (area(entry), area(keeper)) {
                (Some(entry_area), Some(keeper_area)) => Some(signed_delta(
                    i128::from(entry_area) - i128::from(keeper_area),
                    |value| format!("{value} px²"),
                )),
                _ => None,
            }
        }
        Column::Bitrate => match (entry.bitrate, keeper.bitrate) {
            (Some(entry_bitrate), Some(keeper_bitrate)) => Some(signed_delta(
                i128::from(entry_bitrate) - i128::from(keeper_bitrate),
                format_bitrate,
            )),
            _ => None,
        },
        Column::Fps => match (entry.fps, keeper.fps) {
            (Some(entry_fps), Some(keeper_fps)) => Some(format!("{:+.2}", entry_fps - keeper_fps)),
            _ => None,
        },
        // Similarity is a property of the group, not of one entry, so there is
        // nothing to subtract here; the table renders it from the row.
        Column::Similarity => None,
        Column::Path | Column::Codec | Column::Modified => None,
    }
}

/// `+rendered` for a positive difference, `-rendered` for a negative one.
fn signed_delta(delta: i128, render: impl Fn(u64) -> String) -> String {
    let sign = if delta < 0 { '-' } else { '+' };
    format!("{sign}{}", render(delta.unsigned_abs() as u64))
}

/// Cell text of a row: entry columns come from [`cell_text`], the similarity
/// column from the group's difference.
fn row_cell_text(row: &Row, column: Column, entry: Option<&ScannedEntry>) -> String {
    match column {
        Column::Similarity => format!("{:.2}%", f64::from(row.similarity) * 100.0),
        _ => entry.map_or_else(|| "-".to_string(), |entry| cell_text(column, entry)),
    }
}

/// Whether a scanned entry passes the results filter bar.
pub fn visible_entry(filter: &ResultsFilter, entry: &ScannedEntry) -> bool {
    filter.matches(&entry.path, entry.size)
}

/// Flat rows of the current results that pass the filter, in group/member
/// order. `entries_by_path` is shared with the keeper resolution so the entry
/// index is built once per frame.
fn build_rows(app: &GuiApp, entries_by_path: &HashMap<&Path, &ScannedEntry>) -> Vec<Row> {
    let filter = &app.settings.filter;
    let mut rows = Vec::new();
    for (group_index, group) in app.groups.iter().enumerate() {
        for (entry_index, path) in group.paths.iter().enumerate() {
            let entry = entries_by_path.get(path.as_path()).copied();
            let passes = match entry {
                Some(entry) => visible_entry(filter, entry),
                // A path without entry data (a loaded session) is filtered on
                // the path alone; its size is unknown, so bounds see 0.
                None => filter.matches(path, 0),
            };
            if !passes {
                continue;
            }
            rows.push(Row {
                group_index,
                entry_index,
                path: path.clone(),
                entry_size: entry.map_or(0, |entry| entry.size),
                similarity: group.difference,
                duration: entry.map_or(0.0, |entry| entry.duration),
                modified_millis: entry.map_or(0, |entry| entry.mtime),
            });
        }
    }
    rows
}

/// Draws the duplicates section: column toolbar and results table.
pub fn results_section(app: &mut GuiApp, ui: &mut egui::Ui) {
    let lang = app.settings.language;
    egui::CollapsingHeader::new(fill(
        tr(lang, "Duplicates ({})"),
        &[&app.groups.len().to_string()],
    ))
    .default_open(true)
    .show(ui, |ui| results_body(app, ui));
}

fn results_body(app: &mut GuiApp, ui: &mut egui::Ui) {
    let lang = app.settings.language;
    if app.groups.is_empty() && !app.scanning {
        ui.label(tr(lang, "No near-duplicates found."));
        ui.label(tr(lang, "Try another folder, or enable Partial clips."));
    }

    column_toolbar(app, ui);

    if app.groups.is_empty() {
        return;
    }

    filter_bar(app, ui);

    let focus_moved = handle_shortcuts(app, ui.ctx());

    // One entry index per frame feeds both the row builder and the keeper
    // resolution; the resolution itself is memoized across frames.
    let entries_by_path = entries_by_path(&app.entries);
    let criteria = app.quality_criteria();
    if !app.keeper_memo.is_valid(&criteria) {
        let (effective, best) = resolve_keepers(
            &app.groups,
            &app.keepers,
            &entries_by_path,
            &criteria,
            &app.config.originals_folders,
        );
        app.keeper_memo.store(criteria, effective, best);
    }
    let mut rows = build_rows(app, &entries_by_path);
    sort_rows(&mut rows, app.sort_column, app.sort_descending);
    rows = visible_rows(rows, app.settings.dupes_only, app.keeper_memo.effective());
    if rows.is_empty() {
        if app.settings.dupes_only {
            ui.label(tr(lang, "No duplicates to show."));
        } else {
            ui.label(tr(lang, "No files match the filter."));
        }
        return;
    }

    // Scroll once to the group the shortcut moved the focus to; the user keeps
    // free scrolling afterwards.
    let scroll_to_row = if focus_moved {
        app.focused_group
            .and_then(|focused| rows.iter().position(|row| row.group_index == focused))
    } else {
        None
    };

    let effective = app.keeper_memo.effective();
    let best_members = app.keeper_memo.best();
    let visible_columns = ordered_columns(&app.settings.columns, &app.settings.column_order);
    // Column widths are stored by position: drop them when the columns or
    // their order change, before this frame's widths are captured.
    let layout_changed = layout_changed(
        ui.ctx(),
        egui::Id::unique("results_table_layout"),
        &visible_columns,
    );
    let saved_widths = app.settings.column_widths.clone();
    let compact = app.settings.compact_rows;
    let show_delta = app.settings.show_delta;
    let scanning = app.scanning;
    let focused_group = app.focused_group;
    let selected = &app.selected;
    let groups = &app.groups;
    let aliases = &app.aliases;
    let active_sort = app.sort_column;
    let descending = app.sort_descending;
    // Cloned before the table borrows `ui`, for the pointer state read while
    // capturing widths.
    let ctx = ui.ctx().clone();
    // Column widths read from the table body this frame, if it was drawn.
    let mut captured_widths: Option<Vec<(String, f32)>> = None;

    // Clicks are collected while the table borrows the app and applied once
    // it is done, so no closure has to hold a mutable borrow of the app.
    let mut sort_click: Option<SortColumn> = None;
    let mut selection_toggles: Vec<(PathBuf, bool)> = Vec::new();
    let mut keeper_picks: Vec<(usize, PathBuf)> = Vec::new();
    let mut actions = GroupActions::default();

    let row_height = if compact { 18.0 } else { 26.0 };
    let row_metrics = RowMetrics::from_visuals(ui.visuals(), row_height);
    let table_top_left = ui.cursor().min;
    let table_width = ui.available_width();
    let mut table = TableBuilder::new(ui)
        .id_salt("results_table")
        .striped(true)
        .resizable(true)
        .vscroll(false)
        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
        // Select and keeper/badges.
        .column(TableColumn::exact(18.0))
        .column(TableColumn::exact(104.0))
        // Group label, actions and the separator between groups.
        .column(TableColumn::initial(180.0).at_least(120.0).clip(true));
    for column in &visible_columns {
        table = table.column(column.table_column(saved_width(&saved_widths, *column)));
    }
    if layout_changed {
        table.reset();
    }
    table
        .header(TABLE_HEADER_HEIGHT, |mut header| {
            header.col(|_ui| {});
            header.col(|ui| {
                ui.small(tr(lang, "Keep"));
            });
            header.col(|ui| {
                if sort_header(
                    ui,
                    lang,
                    tr(lang, "Group"),
                    SortColumn::Group,
                    active_sort,
                    descending,
                ) {
                    sort_click = Some(SortColumn::Group);
                }
            });
            for column in &visible_columns {
                let column = *column;
                header.col(|ui| match column.sort_column() {
                    Some(sort) => {
                        if sort_header(
                            ui,
                            lang,
                            column.label(lang),
                            sort,
                            active_sort,
                            descending,
                        ) {
                            sort_click = Some(sort);
                        }
                    }
                    None => {
                        ui.small(column.label(lang));
                    }
                });
            }
        })
        .body(|body| {
            // Widths are only stable once a resize drag is over; the three
            // fixed columns come first, then the visible ones.
            if !ctx.input(|input| input.pointer.any_down()) {
                if let Some(widths) = body.widths().get(3..) {
                    captured_widths = Some(capture_widths(&visible_columns, widths));
                }
            }
            let mut previous_group: Option<usize> = None;
            body.rows(row_height, rows.len(), |mut row| {
                let data = &rows[row.index()];
                let group_changed =
                    previous_group.is_some_and(|group| group != data.group_index);
                let first_of_group = previous_group != Some(data.group_index);
                previous_group = Some(data.group_index);
                // A line opens every group but the first.
                row.set_overline(group_changed);
                // The group the keyboard focus is on stays visibly marked.
                row.set_selected(focused_group == Some(data.group_index));

                let keeper = effective
                    .get(data.group_index)
                    .and_then(|keeper| keeper.as_deref());
                let is_keeper = keeper == Some(data.path.as_path());
                let keeper_entry = keeper.and_then(|path| entries_by_path.get(path).copied());
                let is_best = best_members.get(data.group_index).copied().flatten()
                    == Some(data.entry_index);

                row.col(|ui| {
                    let mut checked = selected.contains(&data.path);
                    if ui.checkbox(&mut checked, "").changed() {
                        selection_toggles.push((data.path.clone(), checked));
                    }
                });
                row.col(|ui| {
                    if ui
                        .radio(is_keeper, "")
                        .on_hover_text(tr(lang, "Keep this copy; never move it"))
                        .clicked()
                    {
                        keeper_picks.push((data.group_index, data.path.clone()));
                    }
                    if is_keeper {
                        ui.small(tr(lang, "KEEP"));
                    }
                    if is_best {
                        ui.label(
                            egui::RichText::new(tr(lang, "BEST"))
                                .small()
                                .strong()
                                .color(BEST_COLOR),
                        )
                        .on_hover_text(tr(
                            lang,
                            "Best quality with the current quality order",
                        ));
                    }
                });
                row.col(|ui| {
                    ui.small(fill(
                        tr(lang, "Group {}"),
                        &[&(data.group_index + 1).to_string()],
                    ));
                    ui.small(format!("· {:.2}%", f64::from(data.similarity) * 100.0));
                    if first_of_group {
                        group_menu(
                            ui,
                            lang,
                            data.group_index,
                            groups,
                            &entries_by_path,
                            keeper,
                            scanning,
                            &mut actions,
                        );
                    }
                });
                for column in &visible_columns {
                    let column = *column;
                    row.col(|ui| {
                        let entry = entries_by_path.get(data.path.as_path()).copied();
                        match column {
                            Column::Path => {
                                let alias_note = aliases.get(&data.path).map(|paths| {
                                    fill(
                                        tr(lang, "{} hardlink alias(es)"),
                                        &[&paths.len().to_string()],
                                    )
                                });
                                widgets::path_label(ui, &data.path, alias_note.as_deref());
                            }
                            _ => {
                                // The keeper is the baseline: it has no delta.
                                let delta = match (show_delta, is_keeper, entry, keeper_entry) {
                                    (true, false, Some(entry), Some(keeper_entry)) => {
                                        delta_text(column, entry, keeper_entry)
                                    }
                                    _ => None,
                                };
                                delta_cell(ui, row_cell_text(data, column, entry), delta);
                            }
                        }
                    });
                }
            });
        });

    // The table disables its own vertical scrolling (the whole section lives in
    // an outer scroll area), so its scroll_to_row would be dropped: scroll the
    // outer area to the row's computed position instead.
    if let Some(index) = scroll_to_row {
        ui.scroll_to_rect(
            row_metrics.row_rect(table_top_left, table_width, index),
            Some(egui::Align::Center),
        );
    }

    // A width change is saved only once it differs from the file, so a drag
    // that ends on the same width writes nothing.
    if let Some(widths) = captured_widths {
        if widths != saved_widths {
            app.settings.column_widths = widths;
            app.persist_settings();
        }
    }

    if let Some(clicked) = sort_click {
        if app.sort_column == clicked {
            app.sort_descending = !app.sort_descending;
        } else {
            app.sort_column = clicked;
            app.sort_descending = false;
        }
    }
    if !selection_toggles.is_empty() {
        app.snapshot_selection();
    }
    for (path, checked) in selection_toggles {
        if checked {
            app.selected.insert(path);
        } else {
            app.selected.remove(&path);
        }
    }
    if !keeper_picks.is_empty() {
        for (group_index, path) in keeper_picks {
            app.keepers.insert(group_index, path);
        }
        // The keeper changed: the memoized resolution is stale.
        app.keeper_memo.invalidate();
    }
    if let Some((kind, keeper, member)) = actions.link {
        app.pending_link = Some(LinkRequest {
            kind,
            keeper,
            member,
        });
    }
    if let Some(index) = actions.ignore {
        app.ignore_group(index);
    }
    if let Some(index) = actions.preview {
        // Fresh comparison state for the newly opened group.
        app.compare_group = Some(index);
        app.compare_zoom = 1.0;
        app.compare_pan.clear();
        app.diff_cache.clear();
    }
    if let Some(index) = actions.metadata {
        app.metadata_group = Some(index);
    }
}

/// Applies the results shortcuts for this frame: the previous/next group keys
/// move the focused group, the keep key keeps it and advances, the delete key
/// asks to move the selection and the undo key is handled by the app's
/// selection undo. All are remappable in the settings. Reports whether the
/// focus moved, so the table can scroll to it.
fn handle_shortcuts(app: &mut GuiApp, ctx: &egui::Context) -> bool {
    // A focused text field keeps every key for its own editing: arrows,
    // Delete and the undo key must not double as results shortcuts there.
    if ctx.text_edit_focused() {
        return false;
    }
    let pressed = |binding: &KeyBinding| {
        egui::Key::from_name(&binding.key).is_some_and(|key| {
            ctx.input(|input| {
                input.key_pressed(key) && binding_matches(binding, key, input.modifiers)
            })
        })
    };
    let shortcuts = &app.settings.shortcuts;
    let previous = pressed(&shortcuts.previous_group);
    let next = pressed(&shortcuts.next_group);
    let keep = pressed(&shortcuts.keep_group);
    let delete = pressed(&shortcuts.request_delete);
    let mut focus_moved = false;
    if previous {
        app.move_group_focus(false);
        focus_moved = true;
    }
    if next {
        app.move_group_focus(true);
        focus_moved = true;
    }
    if keep {
        app.keep_focused_group_and_advance();
        focus_moved = true;
    }
    if delete {
        app.request_move_confirmation();
    }
    focus_moved
}

/// Toolbar above the table: the column menu, plus the delta and dupes-only
/// toggles. Everything is saved with the settings when it changes.
fn column_toolbar(app: &mut GuiApp, ui: &mut egui::Ui) {
    let lang = app.settings.language;
    let mut columns = app.settings.columns.clone();
    let mut order = full_column_order(&app.settings.column_order);
    let mut compact = app.settings.compact_rows;
    let mut show_delta = app.settings.show_delta;
    let mut dupes_only = app.settings.dupes_only;
    let mut changed = false;
    let mut reordered = false;
    ui.horizontal(|ui| {
        ui.menu_button(tr(lang, "⚙ Columns"), |ui| {
            ui.set_min_width(180.0);
            let mut swap: Option<(usize, usize)> = None;
            for (index, column) in order.iter().copied().enumerate() {
                ui.horizontal(|ui| {
                    changed |= ui
                        .checkbox(column.flag(&mut columns), column.label(lang))
                        .changed();
                    if ui
                        .add_enabled(index > 0, egui::Button::new("↑").small())
                        .on_hover_text(tr(lang, "Move up"))
                        .clicked()
                    {
                        swap = Some((index, index - 1));
                    }
                    if ui
                        .add_enabled(index + 1 < order.len(), egui::Button::new("↓").small())
                        .on_hover_text(tr(lang, "Move down"))
                        .clicked()
                    {
                        swap = Some((index, index + 1));
                    }
                });
            }
            if let Some((a, b)) = swap {
                order.swap(a, b);
                reordered = true;
            }
            ui.separator();
            changed |= ui.checkbox(&mut compact, tr(lang, "Compact rows")).changed();
        });
        changed |= ui
            .checkbox(&mut show_delta, tr(lang, "Show delta"))
            .on_hover_text(tr(
                lang,
                "Show the difference to the keeper next to each value",
            ))
            .changed();
        changed |= ui
            .checkbox(&mut dupes_only, tr(lang, "Dupes only"))
            .on_hover_text(tr(lang, "Hide each group's keeper row"))
            .changed();
    });
    if changed || reordered {
        app.settings.columns = columns;
        app.settings.compact_rows = compact;
        app.settings.show_delta = show_delta;
        app.settings.dupes_only = dupes_only;
        if reordered {
            app.settings.column_order = order
                .iter()
                .map(|column| column.key().to_string())
                .collect();
        }
        app.persist_settings();
    }
}

/// Filter row above the table: path terms and size bounds. The filter is
/// applied while building the rows and saved with the settings.
fn filter_bar(app: &mut GuiApp, ui: &mut egui::Ui) {
    let lang = app.settings.language;
    let mut changed = false;
    ui.horizontal_wrapped(|ui| {
        ui.label(tr(lang, "Filter:"));
        changed |= term_list(ui, lang, "Contains", &mut app.settings.filter.path_contains);
        changed |= term_list(ui, lang, "Not", &mut app.settings.filter.path_not_contains);
        changed |= size_bound(ui, lang, "Min", &mut app.settings.filter.min_size);
        changed |= size_bound(ui, lang, "Max", &mut app.settings.filter.max_size);
        if ui
            .small_button(tr(lang, "Clear"))
            .on_hover_text(tr(lang, "Remove every filter"))
            .clicked()
        {
            app.settings.filter = ResultsFilter::default();
            changed = true;
        }
    });
    if changed {
        app.persist_settings();
    }
}

/// Edits one list of path terms: a text field per term, a × button to drop
/// it and a + button to add one. An empty term is dropped when its field
/// loses focus (an empty exclude term would hide every file).
fn term_list(ui: &mut egui::Ui, lang: Lang, label: &'static str, terms: &mut Vec<String>) -> bool {
    let mut changed = false;
    ui.label(tr(lang, label));
    let mut remove = None;
    for (index, term) in terms.iter_mut().enumerate() {
        let response = ui.add(
            egui::TextEdit::singleline(term)
                .desired_width(80.0)
                .hint_text(tr(lang, "text")),
        );
        changed |= response.changed();
        if response.lost_focus() && term.trim().is_empty() {
            remove = Some(index);
        }
        if ui
            .small_button("×")
            .on_hover_text(tr(lang, "Remove this term"))
            .clicked()
        {
            remove = Some(index);
        }
    }
    if ui
        .small_button("+")
        .on_hover_text(fill(tr(lang, "Add a path {} term"), &[tr(lang, label)]))
        .clicked()
    {
        terms.push(String::new());
        changed = true;
    }
    if let Some(index) = remove {
        terms.remove(index);
        changed = true;
    }
    changed
}

/// An optional byte limit: a checkbox enables it, a drag value edits it.
fn size_bound(
    ui: &mut egui::Ui,
    lang: Lang,
    label: &'static str,
    value: &mut Option<u64>,
) -> bool {
    let mut changed = false;
    let mut enabled = value.is_some();
    if ui
        .checkbox(&mut enabled, tr(lang, label))
        .on_hover_text(tr(lang, "Limit by file size"))
        .changed()
    {
        *value = enabled.then_some(0);
        changed = true;
    }
    if let Some(bytes) = value {
        changed |= ui
            .add(egui::DragValue::new(bytes).speed(1.0).suffix(" B"))
            .on_hover_text(human_size(*bytes))
            .changed();
    }
    changed
}

/// Clickable header cell: shows the sort arrow of the active column and
/// reports whether it was clicked.
fn sort_header(
    ui: &mut egui::Ui,
    lang: Lang,
    label: &str,
    sort: SortColumn,
    active: SortColumn,
    descending: bool,
) -> bool {
    let is_active = active == sort;
    let arrow = if is_active {
        if descending { " ▼" } else { " ▲" }
    } else {
        ""
    };
    let response = ui.add(
        egui::Button::new(egui::RichText::new(format!("{label}{arrow}")).small()).frame(false),
    );
    response
        .on_hover_text(tr(lang, "Sort by this column; click again to reverse"))
        .clicked()
}

/// One text cell: small font, truncated instead of wrapping, with the full
/// text as a tooltip when it does not fit.
fn text_cell(ui: &mut egui::Ui, text: String) {
    ui.add(
        egui::Label::new(egui::RichText::new(text).small())
            .truncate()
            .show_tooltip_when_elided(true),
    );
}

/// A text cell followed by an optional signed difference to the keeper, drawn
/// in the weaker text color.
fn delta_cell(ui: &mut egui::Ui, text: String, delta: Option<String>) {
    text_cell(ui, text);
    if let Some(delta) = delta {
        let color = ui.visuals().weak_text_color();
        ui.add(egui::Label::new(egui::RichText::new(delta).small().color(color)).truncate());
    }
}

/// Group actions chosen in a row menu, applied after the table is drawn.
#[derive(Default)]
struct GroupActions {
    ignore: Option<usize>,
    preview: Option<usize>,
    metadata: Option<usize>,
    link: Option<(LinkKind, PathBuf, PathBuf)>,
}

/// The "⋯" menu of one group: window openers, ignore, member details and the
/// link replacement buttons.
fn group_menu(
    ui: &mut egui::Ui,
    lang: Lang,
    group_index: usize,
    groups: &[NearDuplicateGroup],
    entries_by_path: &HashMap<&Path, &ScannedEntry>,
    keeper: Option<&Path>,
    scanning: bool,
    actions: &mut GroupActions,
) {
    ui.menu_button("⋯", |ui| {
        ui.set_min_width(380.0);
        if ui.button(tr(lang, "Preview")).clicked() {
            actions.preview = Some(group_index);
            ui.close();
        }
        if ui.button(tr(lang, "Metadata")).clicked() {
            actions.metadata = Some(group_index);
            ui.close();
        }
        if ui.button(tr(lang, "Not a duplicate")).clicked() {
            actions.ignore = Some(group_index);
            ui.close();
        }
        let Some(group) = groups.get(group_index) else {
            return;
        };
        ui.separator();
        for path in &group.paths {
            match entries_by_path.get(path.as_path()) {
                Some(entry) => ui.monospace(format!(
                    "{:.1}s  {}  {} {}",
                    entry.duration,
                    human_size(entry.size),
                    entry.samples.len(),
                    tr(lang, "sample(s)")
                )),
                None => ui.monospace(format!(
                    "{}  {}",
                    path.display(),
                    tr(lang, "(not in the scan results)")
                )),
            };
        }
        for x in 0..group.paths.len() {
            for y in x + 1..group.paths.len() {
                let (Some(a), Some(b)) = (
                    entries_by_path.get(group.paths[x].as_path()),
                    entries_by_path.get(group.paths[y].as_path()),
                ) else {
                    continue;
                };
                if let (Some(fa), Some(fb)) = (a.samples.first(), b.samples.first()) {
                    ui.monospace(format!(
                        "{} {}-{}: {} {:.2}%, MSE {:.0}, pHash hamming {}",
                        tr(lang, "pair"),
                        x + 1,
                        y + 1,
                        tr(lang, "gray diff"),
                        videoduplicate::fingerprint::percentage_difference(&fa.gray, &fb.gray)
                            * 100.0,
                        videoduplicate::fingerprint::mean_squared_error(&fa.gray, &fb.gray),
                        (fa.phash ^ fb.phash).count_ones()
                    ));
                }
            }
        }
        // The effective keeper is never replaced.
        let Some(keeper) = keeper else {
            return;
        };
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
                for kind in [LinkKind::Hardlink, LinkKind::Symlink, LinkKind::Reflink] {
                    let button = ui.add_enabled(
                        !scanning,
                        egui::Button::new(fill(
                            tr(lang, "Replace with {} to keeper"),
                            &[tr(lang, kind.label())],
                        )),
                    );
                    let button = if scanning {
                        button.on_disabled_hover_text(tr(lang, "Wait for the scan to finish"))
                    } else {
                        button.on_hover_text(fill(
                            tr(lang, "{} becomes a {} to {}"),
                            &[
                                &member.display().to_string(),
                                tr(lang, kind.label()),
                                &keeper.display().to_string(),
                            ],
                        ))
                    };
                    if button.clicked() {
                        actions.link = Some((kind, keeper.to_path_buf(), member.clone()));
                        ui.close();
                    }
                }
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    use videoduplicate::probe::EntryKind;
    use videoduplicate::settings::ColumnVisibility;

    /// A scanned entry with every optional attribute unset.
    fn entry(path: &str) -> ScannedEntry {
        ScannedEntry {
            path: PathBuf::from(path),
            kind: EntryKind::Video,
            duration: 0.0,
            samples: Vec::new(),
            too_dark: false,
            audio_fingerprint: None,
            size: 0,
            mtime: 0,
            width: None,
            height: None,
            bitrate: None,
            codec: None,
            fps: None,
            captured_millis: None,
        }
    }

    #[test]
    fn sorting_by_size_is_numeric_not_lexical() {
        let mut rows = vec![
            Row::test(0, "a", 1000),
            Row::test(1, "b", 900),
            Row::test(2, "c", 100_000),
        ];
        sort_rows(&mut rows, SortColumn::Size, false);
        let sizes: Vec<u64> = rows.iter().map(|row| row.entry_size).collect();
        assert_eq!(sizes, vec![900, 1000, 100_000]);
    }

    #[test]
    fn sorting_descending_reverses() {
        let mut rows = vec![Row::test(0, "a", 1), Row::test(1, "b", 2)];
        sort_rows(&mut rows, SortColumn::Size, true);
        assert_eq!(rows[0].entry_size, 2);
    }

    #[test]
    fn missing_resolution_renders_as_dash() {
        let entry = entry("a.mp4");
        assert_eq!(cell_text(Column::Resolution, &entry), "-");
    }

    #[test]
    fn missing_attributes_render_as_dash() {
        let entry = entry("a.mp4");
        assert_eq!(cell_text(Column::Codec, &entry), "-");
        assert_eq!(cell_text(Column::Bitrate, &entry), "-");
        assert_eq!(cell_text(Column::Fps, &entry), "-");
        // 0 is the scan's sentinel for an unknown modification time.
        assert_eq!(cell_text(Column::Modified, &entry), "-");
        // Similarity is a group value, rendered from the row, not the entry.
        assert_eq!(cell_text(Column::Similarity, &entry), "-");
    }

    #[test]
    fn known_attributes_render_formatted() {
        let mut entry = entry("a.mp4");
        entry.size = 2048;
        entry.duration = 12.34;
        entry.width = Some(1920);
        entry.height = Some(1080);
        entry.codec = Some("h264".to_string());
        entry.bitrate = Some(4_000_000);
        entry.fps = Some(29.97);
        entry.mtime = 1_000;
        assert_eq!(cell_text(Column::Path, &entry), "a.mp4");
        assert_eq!(cell_text(Column::Size, &entry), "2.0 KB");
        assert_eq!(cell_text(Column::Duration, &entry), "12.3s");
        assert_eq!(cell_text(Column::Resolution, &entry), "1920x1080");
        assert_eq!(cell_text(Column::Codec, &entry), "h264");
        assert_eq!(cell_text(Column::Bitrate, &entry), "4.0 Mbps");
        assert_eq!(cell_text(Column::Fps, &entry), "29.97");
        assert_ne!(cell_text(Column::Modified, &entry), "-");
    }

    #[test]
    fn every_column_has_a_unique_label() {
        for lang in [Lang::English, Lang::Japanese] {
            let labels: Vec<&str> = Column::ALL.iter().map(|column| column.label(lang)).collect();
            let unique: std::collections::HashSet<&&str> = labels.iter().collect();
            assert_eq!(labels.len(), 9);
            assert_eq!(unique.len(), labels.len(), "duplicate label in {lang:?}");
        }
    }

    #[test]
    fn column_visibility_reads_the_settings() {
        let mut columns = ColumnVisibility::default();
        assert!(Column::Path.visible(&columns));
        assert!(Column::Codec.visible(&columns));
        columns.codec = false;
        assert!(!Column::Codec.visible(&columns));
        assert!(Column::Size.visible(&columns));
    }

    #[test]
    fn saved_order_is_honoured_and_stale_entries_are_ignored() {
        let columns = ColumnVisibility::default();
        let order = vec![
            "modified".to_string(),
            "path".to_string(),
            "gone".to_string(),
            "path".to_string(),
        ];
        let ordered = ordered_columns(&columns, &order);
        assert_eq!(ordered[0], Column::Modified);
        assert_eq!(ordered[1], Column::Path);
        // Unknown and duplicate keys are dropped; the rest keep their default order.
        assert_eq!(ordered.iter().filter(|c| **c == Column::Path).count(), 1);
        assert_eq!(ordered.len(), Column::ALL.len());
    }

    #[test]
    fn widths_are_captured_by_column_key() {
        let columns = [Column::Path, Column::Size];
        assert_eq!(
            capture_widths(&columns, &[321.0, 56.0]),
            vec![
                ("path".to_string(), 321.0),
                ("size".to_string(), 56.0)
            ]
        );
    }

    #[test]
    fn a_layout_change_is_detected_once() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("task4_layout_test");
        let layout = [Column::Path, Column::Size];
        assert!(layout_changed(&ctx, id, &layout), "first sight is a change");
        assert!(
            !layout_changed(&ctx, id, &layout),
            "an unchanged layout keeps the table state"
        );
        let reordered = [Column::Size, Column::Path];
        assert!(layout_changed(&ctx, id, &reordered), "a reorder is a change");
        assert!(!layout_changed(&ctx, id, &reordered));
        let hidden = [Column::Size];
        assert!(
            layout_changed(&ctx, id, &hidden),
            "hiding a column is a change"
        );
    }

    #[test]
    fn sorting_by_path_is_lexical() {
        let mut rows = vec![Row::test(0, "b.mp4", 1), Row::test(0, "a.mp4", 2)];
        sort_rows(&mut rows, SortColumn::Path, false);
        let paths: Vec<String> = rows
            .iter()
            .map(|row| row.path.display().to_string())
            .collect();
        assert_eq!(paths, vec!["a.mp4", "b.mp4"]);
    }

    #[test]
    fn sorting_by_group_orders_groups_then_members() {
        let mut rows = vec![
            Row {
                group_index: 1,
                entry_index: 1,
                ..Row::test(1, "c", 0)
            },
            Row {
                group_index: 0,
                entry_index: 0,
                ..Row::test(0, "a", 0)
            },
            Row {
                group_index: 1,
                entry_index: 0,
                ..Row::test(1, "b", 0)
            },
        ];
        sort_rows(&mut rows, SortColumn::Group, false);
        let keys: Vec<(usize, usize)> = rows
            .iter()
            .map(|row| (row.group_index, row.entry_index))
            .collect();
        assert_eq!(keys, vec![(0, 0), (1, 0), (1, 1)]);
    }

    /// A scanned entry of `size` bytes at `path`.
    fn entry_with_size(path: &str, size: u64) -> ScannedEntry {
        let mut entry = entry(path);
        entry.size = size;
        entry
    }

    #[test]
    fn empty_filter_shows_everything() {
        let filter = ResultsFilter::default();
        let entry = entry_with_size("clip.mp4", 100);
        assert!(visible_entry(&filter, &entry));
    }

    #[test]
    fn size_bounds_are_inclusive() {
        let filter = ResultsFilter {
            min_size: Some(100),
            max_size: Some(200),
            ..Default::default()
        };
        assert!(visible_entry(&filter, &entry_with_size("a.mp4", 100)));
        assert!(visible_entry(&filter, &entry_with_size("b.mp4", 200)));
        assert!(!visible_entry(&filter, &entry_with_size("c.mp4", 201)));
        assert!(!visible_entry(&filter, &entry_with_size("d.mp4", 99)));
    }

    #[test]
    fn path_terms_keep_and_hide_entries() {
        let filter = ResultsFilter {
            path_contains: vec!["clip".into()],
            path_not_contains: vec!["draft".into()],
            ..Default::default()
        };
        assert!(visible_entry(&filter, &entry_with_size("clip a.mp4", 1)));
        assert!(!visible_entry(&filter, &entry_with_size("other.mp4", 1)));
        assert!(!visible_entry(&filter, &entry_with_size("draft clip.mp4", 1)));
    }

    #[test]
    fn delta_is_signed_and_only_for_numeric_columns() {
        let small = entry_with_size("small.mp4", 1000);
        let big = entry_with_size("big.mp4", 1500);
        assert_eq!(
            delta_text(Column::Size, &big, &small).as_deref(),
            Some("+500 B")
        );
        assert_eq!(
            delta_text(Column::Size, &small, &big).as_deref(),
            Some("-500 B")
        );
        assert_eq!(delta_text(Column::Path, &big, &small), None);
    }

    #[test]
    fn dupes_only_hides_the_keeper_row() {
        let rows = vec![Row::test(0, "keep", 1), Row::test(0, "dupe", 2)];
        let keepers = vec![Some(PathBuf::from("keep"))];
        let visible = visible_rows(rows, true, &keepers);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].path, PathBuf::from("dupe"));
    }

    #[test]
    fn dupes_only_keeps_everything_when_group_has_no_keeper() {
        let rows = vec![Row::test(0, "a", 1)];
        assert_eq!(visible_rows(rows, true, &vec![None]).len(), 1);
    }

    #[test]
    fn row_rect_stacks_rows_below_the_header() {
        let metrics = RowMetrics {
            row_height: 20.0,
            cell_margin_y: 2.0,
            row_line: 1.0,
            header_height: 20.0,
            header_line: 1.0,
        };
        // Stride: 20 + 2 + 1 = 23; first row starts below header + margin + line.
        assert_eq!(metrics.stride(), 23.0);
        let top_left = egui::pos2(10.0, 100.0);
        let first = metrics.row_rect(top_left, 400.0, 0);
        assert_eq!(first.min, egui::pos2(10.0, 123.0));
        assert_eq!(first.size(), egui::vec2(400.0, 23.0));
        let third = metrics.row_rect(top_left, 400.0, 2);
        assert_eq!(third.top(), 123.0 + 2.0 * 23.0);
    }

    #[test]
    fn group_navigation_wraps_and_handles_empty() {
        assert_eq!(next_group_index(None, 3, true), Some(0));
        assert_eq!(next_group_index(Some(1), 3, true), Some(2));
        assert_eq!(next_group_index(Some(2), 3, true), Some(0));
        assert_eq!(next_group_index(Some(0), 3, false), Some(2));
        assert_eq!(next_group_index(Some(1), 0, true), None);
    }

    #[test]
    fn similarity_sort_uses_the_group_difference() {
        let mut rows = vec![
            Row {
                similarity: 0.9,
                ..Row::test(0, "a", 0)
            },
            Row {
                similarity: 0.1,
                ..Row::test(1, "b", 0)
            },
        ];
        sort_rows(&mut rows, SortColumn::Similarity, false);
        assert_eq!(rows[0].similarity, 0.1);
    }
}
