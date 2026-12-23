//! Persistent GUI settings, stored as JSON next to the cache database.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::{Config, FolderState, FolderStateEntry};
use crate::quality::{QualityCriteria, QualityCriterion};
use crate::selection::KeepStrategy;
use crate::text::Lang;

/// File name of the GUI settings file, next to `videoduplicate.db`.
pub const SETTINGS_FILE_NAME: &str = "videoduplicate_gui.json";
/// Schema version written by this build.
pub const SETTINGS_VERSION: u32 = 1;

/// Which result-table columns are visible.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnVisibility {
    pub path: bool,
    pub size: bool,
    pub duration: bool,
    pub resolution: bool,
    pub codec: bool,
    pub bitrate: bool,
    pub fps: bool,
    pub similarity: bool,
    pub modified: bool,
}

impl Default for ColumnVisibility {
    fn default() -> Self {
        Self {
            path: true,
            size: true,
            duration: true,
            resolution: true,
            codec: true,
            bitrate: true,
            fps: true,
            similarity: true,
            modified: true,
        }
    }
}

/// Layout of the comparison window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum CompareMode {
    /// One column per member, wrapped side by side.
    #[default]
    SideBySide,
    /// One member at a time, with previous/next buttons.
    Single,
    /// The first member under the second, split by a slider.
    Swipe,
    /// One member per row.
    Stacked,
}

/// User filter applied to the results list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResultsFilter {
    /// A path must contain every substring to pass.
    pub path_contains: Vec<String>,
    /// A path containing any of these substrings is hidden.
    pub path_not_contains: Vec<String>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
}

impl ResultsFilter {
    /// Whether `path`/`size` passes the filter. On Windows the path
    /// comparison is case-insensitive.
    pub fn matches(&self, path: &Path, size: u64) -> bool {
        if self.min_size.is_some_and(|min| size < min) {
            return false;
        }
        if self.max_size.is_some_and(|max| size > max) {
            return false;
        }
        let path = normalized(&path.to_string_lossy());
        self.path_contains
            .iter()
            .all(|needle| path.contains(normalized(needle).as_str()))
            && !self
                .path_not_contains
                .iter()
                .any(|needle| path.contains(normalized(needle).as_str()))
    }
}

/// Windows paths compare case-insensitively; elsewhere keep the exact text.
fn normalized(text: &str) -> String {
    #[cfg(windows)]
    {
        text.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        text.to_string()
    }
}

/// Unparsed text of the free-form settings rows. A draft is `None` while the
/// row shows the Config value, `Some("")` when the user cleared it and
/// `Some(text)` for typed input; a successful parse writes the Config and
/// resets the draft to `None`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SettingsDrafts {
    pub modified_after: Option<String>,
    pub modified_before: Option<String>,
    pub ai_mean: Option<String>,
    pub ai_std: Option<String>,
    /// Text of the AI model name rows while the fields are being edited.
    pub ai_input_name: Option<String>,
    pub ai_output_name: Option<String>,
    /// CSV text of the extension lists while the field is being edited.
    pub include_extensions: Option<String>,
    pub exclude_extensions: Option<String>,
    pub folder_state_path: String,
}

/// A named snapshot of the keeper strategy and quality criteria, saved from
/// the toolbar and re-applied with one click.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SelectionPreset {
    pub name: String,
    pub strategy: KeepStrategy,
    pub quality_order: Vec<QualityCriterion>,
    pub quality_disabled: Vec<QualityCriterion>,
}

/// One remappable shortcut of the results screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShortcutAction {
    PreviousGroup,
    NextGroup,
    KeepGroup,
    RequestDelete,
    UndoSelection,
}

impl ShortcutAction {
    /// Every action, in the order the settings screen lists them.
    pub const ALL: [ShortcutAction; 5] = [
        ShortcutAction::PreviousGroup,
        ShortcutAction::NextGroup,
        ShortcutAction::KeepGroup,
        ShortcutAction::RequestDelete,
        ShortcutAction::UndoSelection,
    ];

    /// English label of the action; also its i18n catalog key.
    pub fn label(self) -> &'static str {
        match self {
            ShortcutAction::PreviousGroup => "Previous group",
            ShortcutAction::NextGroup => "Next group",
            ShortcutAction::KeepGroup => "Keep group",
            ShortcutAction::RequestDelete => "Request delete",
            ShortcutAction::UndoSelection => "Undo selection",
        }
    }
}

/// One keyboard shortcut: a key by `egui::Key::name()` plus the modifiers it
/// requires. Matching is exact: a binding without Shift does not fire with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyBinding {
    pub key: String,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl KeyBinding {
    /// Display text, e.g. "Ctrl+Alt+K".
    pub fn label(&self) -> String {
        let mut parts: Vec<&str> = Vec::new();
        if self.ctrl {
            parts.push("Ctrl");
        }
        if self.alt {
            parts.push("Alt");
        }
        if self.shift {
            parts.push("Shift");
        }
        parts.push(self.key.as_str());
        parts.join("+")
    }
}

/// Remappable shortcuts of the results screen, saved with the GUI settings.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shortcuts {
    pub previous_group: KeyBinding,
    pub next_group: KeyBinding,
    pub keep_group: KeyBinding,
    pub request_delete: KeyBinding,
    pub undo_selection: KeyBinding,
}

impl Default for Shortcuts {
    fn default() -> Self {
        // The keys the results screen hardcoded before they could be remapped.
        Self {
            previous_group: KeyBinding {
                key: "Up".into(),
                ctrl: true,
                alt: false,
                shift: false,
            },
            next_group: KeyBinding {
                key: "Down".into(),
                ctrl: true,
                alt: false,
                shift: false,
            },
            keep_group: KeyBinding {
                key: "K".into(),
                ctrl: false,
                alt: true,
                shift: false,
            },
            request_delete: KeyBinding {
                key: "Delete".into(),
                ctrl: false,
                alt: false,
                shift: false,
            },
            undo_selection: KeyBinding {
                key: "Z".into(),
                ctrl: true,
                alt: false,
                shift: false,
            },
        }
    }
}

impl Shortcuts {
    /// Binding of one action.
    pub fn get(&self, action: ShortcutAction) -> &KeyBinding {
        match action {
            ShortcutAction::PreviousGroup => &self.previous_group,
            ShortcutAction::NextGroup => &self.next_group,
            ShortcutAction::KeepGroup => &self.keep_group,
            ShortcutAction::RequestDelete => &self.request_delete,
            ShortcutAction::UndoSelection => &self.undo_selection,
        }
    }

    /// Mutable slot of one action.
    fn slot(&mut self, action: ShortcutAction) -> &mut KeyBinding {
        match action {
            ShortcutAction::PreviousGroup => &mut self.previous_group,
            ShortcutAction::NextGroup => &mut self.next_group,
            ShortcutAction::KeepGroup => &mut self.keep_group,
            ShortcutAction::RequestDelete => &mut self.request_delete,
            ShortcutAction::UndoSelection => &mut self.undo_selection,
        }
    }

    /// Gives `action` the new binding; the action that had it gets the
    /// previous binding of `action`, so no two actions share a key.
    pub fn assign(&mut self, action: ShortcutAction, binding: KeyBinding) {
        let previous = self.get(action).clone();
        let taken = ShortcutAction::ALL
            .into_iter()
            .find(|other| *other != action && *self.get(*other) == binding);
        if let Some(other) = taken {
            *self.slot(other) = previous;
        }
        *self.slot(action) = binding;
    }
}

/// Everything the GUI remembers between runs. Unknown keys are ignored and
/// missing keys fall back to the defaults.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GuiSettings {
    pub version: u32,
    pub config: Config,
    pub profile: Option<String>,
    pub dark_mode: Option<bool>,
    pub root_input: String,
    pub reference_input: String,
    pub session_path: String,
    pub export_path: String,
    pub columns: ColumnVisibility,
    /// Result-table column order, by column key; empty means the default order.
    pub column_order: Vec<String>,
    /// Result-table column widths, by column key.
    pub column_widths: Vec<(String, f32)>,
    pub filter: ResultsFilter,
    pub drafts: SettingsDrafts,
    pub quality_order: Vec<QualityCriterion>,
    pub quality_disabled: Vec<QualityCriterion>,
    pub compact_rows: bool,
    pub show_delta: bool,
    pub dupes_only: bool,
    pub thumbnail_position_percent: f32,
    pub thumbnail_cache_limit: usize,
    /// Layout of the comparison window.
    pub compare_mode: CompareMode,
    /// Thumbnails per row in side-by-side compare; 0 puts them all in one row.
    pub compare_columns: usize,
    /// Diff amplification; clamped to 1..=16 where it is applied.
    pub diff_amplify: u8,
    /// Keeper strategy picked in the toolbar; `None` until the user picks one.
    pub keep_strategy: Option<KeepStrategy>,
    /// Re-apply the keeper strategy after every scan.
    pub auto_apply_keep: bool,
    /// Named keeper/quality presets saved from the toolbar.
    pub selection_presets: Vec<SelectionPreset>,
    /// Preset picked in the toolbar; `None` until the user picks one.
    pub active_preset: Option<String>,
    /// Remappable keyboard shortcuts of the results screen.
    pub shortcuts: Shortcuts,
    /// UI language; English strings are the translation keys.
    #[serde(default)]
    pub language: Lang,
}

impl Default for GuiSettings {
    fn default() -> Self {
        Self {
            version: SETTINGS_VERSION,
            config: Config::default(),
            profile: None,
            dark_mode: None,
            root_input: String::new(),
            reference_input: String::new(),
            session_path: "session.json".to_string(),
            export_path: "report.json".to_string(),
            columns: ColumnVisibility::default(),
            column_order: Vec::new(),
            column_widths: Vec::new(),
            filter: ResultsFilter::default(),
            drafts: SettingsDrafts::default(),
            quality_order: QualityCriteria::default().order,
            quality_disabled: Vec::new(),
            compact_rows: false,
            show_delta: true,
            dupes_only: false,
            thumbnail_position_percent: 0.0,
            thumbnail_cache_limit: 256,
            compare_mode: CompareMode::SideBySide,
            compare_columns: 0,
            diff_amplify: 4,
            keep_strategy: None,
            auto_apply_keep: false,
            selection_presets: Vec::new(),
            active_preset: None,
            shortcuts: Shortcuts::default(),
            language: Lang::default(),
        }
    }
}

/// Result of reading the settings file.
pub struct LoadedSettings {
    pub settings: GuiSettings,
    /// Human-readable problem with the file, shown in the toolbar.
    pub warning: Option<String>,
    /// True when the file must not be overwritten silently: it was written by
    /// a newer schema version or could not be read/parsed, so it may hold
    /// fields this build would drop.
    pub preserve_file: bool,
}

impl GuiSettings {
    /// Reads the settings file. A missing file is not an error; an unreadable
    /// file or a newer schema version is reported through the warning string
    /// and marks the file as one to preserve.
    pub fn load(path: &Path) -> LoadedSettings {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return LoadedSettings {
                    settings: Self::default(),
                    warning: None,
                    preserve_file: false,
                };
            }
            Err(err) => {
                return LoadedSettings {
                    settings: Self::default(),
                    warning: Some(format!("Cannot read the settings file: {err}")),
                    preserve_file: true,
                };
            }
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(settings) if settings.version > SETTINGS_VERSION => {
                let warning = format!(
                    "The settings file was written by a newer version ({}); some settings may be ignored.",
                    settings.version
                );
                LoadedSettings {
                    settings,
                    warning: Some(warning),
                    preserve_file: true,
                }
            }
            Ok(settings) => LoadedSettings {
                settings,
                warning: None,
                preserve_file: false,
            },
            Err(err) => LoadedSettings {
                settings: Self::default(),
                warning: Some(format!("Cannot read the settings file: {err}")),
                preserve_file: true,
            },
        }
    }

    /// Copies the settings file to `<name>.bak` before it is overwritten.
    /// Returns the backup path, or `None` when there was no file to keep.
    pub fn backup(path: &Path) -> std::io::Result<Option<std::path::PathBuf>> {
        if !path.exists() {
            return Ok(None);
        }
        let backup = path.with_extension("json.bak");
        std::fs::copy(path, &backup)?;
        Ok(Some(backup))
    }

    /// Writes the settings with this build's schema version stamped on them,
    /// after backing the existing file up when `preserve` says it holds
    /// content this build must not silently overwrite (a newer schema or an
    /// unparsable file).
    pub fn save_preserving(
        &self,
        path: &Path,
        preserve: bool,
    ) -> std::io::Result<Option<std::path::PathBuf>> {
        let backup = if preserve { Self::backup(path)? } else { None };
        self.save(path)?;
        Ok(backup)
    }

    /// Writes the settings atomically: a temporary file is renamed over the
    /// target so a crash never leaves a half-written file. The written file
    /// always carries this build's schema version.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let mut settings = self.clone();
        settings.version = SETTINGS_VERSION;
        let json = serde_json::to_string_pretty(&settings).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }
}

/// Text a draft row displays: the draft once edited, the current Config value
/// otherwise.
pub fn draft_text<'a>(draft: &'a Option<String>, current: &'a str) -> &'a str {
    draft.as_deref().unwrap_or(current)
}

/// Splits a comma/whitespace separated list into lowercase entries, dropping
/// empty ones (the form Config extension lists use).
pub fn parse_csv_list(text: &str) -> Vec<String> {
    text.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|part| !part.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Parses exactly three finite floats, separated by commas or whitespace
/// (the AI model normalization triplets).
pub fn parse_triplet(text: &str) -> Option<[f32; 3]> {
    let mut parts = text
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|part| !part.is_empty());
    let mut triplet = [0.0_f32; 3];
    for slot in &mut triplet {
        *slot = parts.next()?.parse().ok()?;
    }
    if parts.next().is_some() || !triplet.iter().all(|value| value.is_finite()) {
        return None;
    }
    Some(triplet)
}

/// Adds `path` (trimmed) to the folder states with `state`; empty input is
/// ignored and an already listed path gets its state replaced instead of a
/// second entry.
pub fn add_folder_state_entry(config: &mut Config, path: &str, state: FolderState) {
    let path = path.trim();
    if path.is_empty() {
        return;
    }
    if let Some(entry) = config
        .folder_states
        .iter_mut()
        .find(|entry| entry.path == Path::new(path))
    {
        entry.state = state;
        return;
    }
    config.folder_states.push(FolderStateEntry {
        path: path.into(),
        state,
    });
}

/// Removes the folder state at `index`; an out-of-range index is ignored.
pub fn remove_folder_state_entry(config: &mut Config, index: usize) {
    if index < config.folder_states.len() {
        config.folder_states.remove(index);
    }
}

/// Formats milliseconds since the Unix epoch as `YYYY-MM-DD` (UTC), the text
/// `crate::config::parse_date_millis` accepts.
pub fn format_date_millis(millis: i64) -> String {
    let (year, month, day) = civil_from_days(millis.div_euclid(86_400_000));
    format!("{year:04}-{month:02}-{day:02}")
}

/// Civil date for a day count since the Unix epoch (Howard Hinnant's
/// algorithm, the inverse of `days_from_civil` in `config.rs`).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 {
        month_index + 3
    } else {
        month_index - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::config::{parse_date_millis, Config};

    /// Writes a settings file carrying a newer schema version, by hand: the
    /// save path always stamps this build's version.
    fn write_newer_settings_file(path: &Path) {
        let mut value = serde_json::to_value(GuiSettings::default()).unwrap();
        value["version"] = serde_json::json!(SETTINGS_VERSION + 1);
        std::fs::write(path, serde_json::to_string_pretty(&value).unwrap()).unwrap();
    }

    #[test]
    fn missing_settings_file_gives_defaults_without_warning() {
        let dir = tempfile::tempdir().unwrap();
        let loaded = GuiSettings::load(&dir.path().join(SETTINGS_FILE_NAME));
        assert_eq!(loaded.settings, GuiSettings::default());
        assert!(loaded.warning.is_none());
        assert!(!loaded.preserve_file);
    }

    #[test]
    fn broken_settings_file_gives_defaults_and_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        std::fs::write(&path, "{ not json").unwrap();
        let loaded = GuiSettings::load(&path);
        assert_eq!(loaded.settings, GuiSettings::default());
        assert!(loaded.warning.is_some());
        assert!(
            loaded.preserve_file,
            "a file that cannot be parsed must not be overwritten silently"
        );
    }

    #[test]
    fn newer_settings_version_is_reported_but_still_readable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        write_newer_settings_file(&path);
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.unwrap().contains("version"));
        assert_eq!(loaded.settings.config, Config::default());
        assert!(loaded.preserve_file);
    }

    #[test]
    fn save_then_load_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        let settings = GuiSettings {
            compact_rows: true,
            filter: ResultsFilter {
                path_contains: vec!["movie".into()],
                ..Default::default()
            },
            ..GuiSettings::default()
        };
        settings.save(&path).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.settings, settings);
    }

    #[test]
    fn keep_strategy_fields_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        let settings = GuiSettings {
            keep_strategy: Some(KeepStrategy::Newest),
            auto_apply_keep: true,
            ..GuiSettings::default()
        };
        settings.save(&path).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.settings.keep_strategy, Some(KeepStrategy::Newest));
        assert!(loaded.settings.auto_apply_keep);
        assert_eq!(loaded.settings, settings);
    }

    #[test]
    fn selection_preset_fields_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        let settings = GuiSettings {
            selection_presets: vec![SelectionPreset {
                name: "small".into(),
                strategy: KeepStrategy::Smallest,
                quality_order: QualityCriteria::default().order,
                quality_disabled: vec![QualityCriterion::Duration],
            }],
            active_preset: Some("small".into()),
            ..GuiSettings::default()
        };
        settings.save(&path).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.settings.selection_presets, settings.selection_presets);
        assert_eq!(loaded.settings.active_preset, Some("small".to_string()));
        assert_eq!(loaded.settings, settings);
    }

    #[test]
    fn old_settings_without_presets_still_load() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        std::fs::write(&path, r#"{"keep_strategy": "Newest"}"#).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert!(loaded.settings.selection_presets.is_empty());
        assert_eq!(loaded.settings.active_preset, None);
        assert_eq!(loaded.settings.keep_strategy, Some(KeepStrategy::Newest));
    }

    #[test]
    fn language_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        let settings = GuiSettings {
            language: Lang::Japanese,
            ..GuiSettings::default()
        };
        settings.save(&path).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.settings.language, Lang::Japanese);
        assert_eq!(loaded.settings, settings);
    }

    #[test]
    fn column_layout_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        let settings = GuiSettings {
            column_order: vec!["modified".into(), "path".into()],
            column_widths: vec![("path".into(), 321.0), ("size".into(), 56.0)],
            ..GuiSettings::default()
        };
        settings.save(&path).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.settings.column_order, settings.column_order);
        assert_eq!(loaded.settings.column_widths, settings.column_widths);
        assert_eq!(loaded.settings, settings);
    }

    #[test]
    fn old_settings_without_language_default_to_english() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        std::fs::write(&path, r#"{"compact_rows": true}"#).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.settings.language, Lang::English);
        assert_eq!(Lang::default(), Lang::English);
    }

    #[test]
    fn save_stamps_the_current_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        let settings = GuiSettings {
            version: SETTINGS_VERSION + 5,
            ..GuiSettings::default()
        };
        settings.save(&path).unwrap();
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["version"], SETTINGS_VERSION);
    }

    #[test]
    fn save_preserving_backs_up_the_old_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        write_newer_settings_file(&path);
        let original = std::fs::read_to_string(&path).unwrap();

        let loaded = GuiSettings::load(&path);
        let backup = loaded
            .settings
            .save_preserving(&path, loaded.preserve_file)
            .unwrap()
            .expect("a newer-version file must be backed up");

        assert_eq!(backup, path.with_extension("json.bak"));
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), original);
        let written: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(written["version"], SETTINGS_VERSION);
    }

    #[test]
    fn save_preserving_leaves_no_backup_without_preserve() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        GuiSettings::default().save(&path).unwrap();
        assert_eq!(
            GuiSettings::default()
                .save_preserving(&path, false)
                .unwrap(),
            None
        );
        assert!(!path.with_extension("json.bak").exists());
    }

    #[test]
    fn compare_mode_and_diff_amplify_roundtrip() {
        assert_eq!(GuiSettings::default().compare_mode, CompareMode::SideBySide);
        assert_eq!(GuiSettings::default().compare_columns, 0);
        assert_eq!(GuiSettings::default().diff_amplify, 4);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        let settings = GuiSettings {
            compare_mode: CompareMode::Swipe,
            compare_columns: 3,
            diff_amplify: 9,
            ..GuiSettings::default()
        };
        settings.save(&path).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.settings.compare_mode, CompareMode::Swipe);
        assert_eq!(loaded.settings.compare_columns, 3);
        assert_eq!(loaded.settings.diff_amplify, 9);
        assert_eq!(loaded.settings, settings);
    }

    #[test]
    fn filter_matches_path_and_size() {
        let filter = ResultsFilter {
            path_contains: vec!["clip".into()],
            path_not_contains: vec!["draft".into()],
            min_size: Some(10),
            max_size: Some(100),
            ..Default::default()
        };
        assert!(filter.matches(Path::new("C:/v/clip a.mp4"), 50));
        assert!(!filter.matches(Path::new("C:/v/clip a.mp4"), 5));
        assert!(!filter.matches(Path::new("C:/v/draft clip.mp4"), 50));
        assert!(!filter.matches(Path::new("C:/v/other.mp4"), 50));
    }

    #[test]
    fn partial_settings_file_fills_missing_keys_with_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        std::fs::write(&path, r#"{"compact_rows": true, "unknown_key": 7}"#).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert!(!loaded.preserve_file);
        assert!(loaded.settings.compact_rows);
        assert_eq!(loaded.settings.version, SETTINGS_VERSION);
        assert_eq!(loaded.settings.config, Config::default());
        assert_eq!(loaded.settings.keep_strategy, None);
        assert!(!loaded.settings.auto_apply_keep);
    }

    #[test]
    fn columns_are_all_visible_by_default() {
        let columns = ColumnVisibility::default();
        assert!(columns.path && columns.size && columns.duration);
        assert!(columns.resolution && columns.codec && columns.bitrate);
        assert!(columns.fps && columns.similarity && columns.modified);
    }

    #[test]
    fn csv_lists_split_on_commas_and_spaces() {
        assert_eq!(parse_csv_list("mp4, MKV  mov"), vec!["mp4", "mkv", "mov"]);
        assert!(parse_csv_list(" , ").is_empty());
    }

    #[test]
    fn triplets_parse_three_floats() {
        assert_eq!(parse_triplet("0.485, 0.456,0.406"), Some([0.485, 0.456, 0.406]));
        assert_eq!(parse_triplet("1,2"), None);
        assert_eq!(parse_triplet("a,b,c"), None);
    }

    #[test]
    fn a_none_draft_shows_the_config_value() {
        assert_eq!(draft_text(&None, "96"), "96");
        assert_eq!(draft_text(&Some(String::new()), "96"), "");
        assert_eq!(draft_text(&Some("88".into()), "96"), "88");
    }

    #[test]
    fn folder_state_entries_can_be_added_and_removed() {
        let mut config = Config::default();
        add_folder_state_entry(&mut config, "C:/library", FolderState::Reference);
        add_folder_state_entry(&mut config, "C:/library/drafts", FolderState::Normal);
        assert_eq!(config.folder_states.len(), 2);
        remove_folder_state_entry(&mut config, 0);
        assert_eq!(config.folder_states.len(), 1);
        assert_eq!(config.folder_states[0].path, PathBuf::from("C:/library/drafts"));
    }

    #[test]
    fn empty_paths_are_not_added() {
        let mut config = Config::default();
        add_folder_state_entry(&mut config, "  ", FolderState::Excluded);
        assert!(config.folder_states.is_empty());
    }

    #[test]
    fn adding_an_existing_folder_replaces_its_state() {
        let mut config = Config::default();
        add_folder_state_entry(&mut config, "C:/library", FolderState::Reference);
        add_folder_state_entry(&mut config, " C:/library ", FolderState::Excluded);
        assert_eq!(config.folder_states.len(), 1);
        assert_eq!(config.folder_states[0].path, PathBuf::from("C:/library"));
        assert_eq!(config.folder_states[0].state, FolderState::Excluded);
    }

    #[test]
    fn removing_an_out_of_range_folder_state_is_ignored() {
        let mut config = Config::default();
        add_folder_state_entry(&mut config, "C:/library", FolderState::Normal);
        remove_folder_state_entry(&mut config, 7);
        assert_eq!(config.folder_states.len(), 1);
    }

    #[test]
    fn dates_format_back_to_their_text() {
        for date in ["1970-01-02", "2020-05-06", "2024-02-29", "9999-12-31"] {
            assert_eq!(format_date_millis(parse_date_millis(date).unwrap()), date);
        }
    }

    #[test]
    fn shortcuts_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        let settings = GuiSettings {
            shortcuts: Shortcuts {
                keep_group: KeyBinding {
                    key: "J".into(),
                    ctrl: true,
                    alt: false,
                    shift: true,
                },
                ..Shortcuts::default()
            },
            ..GuiSettings::default()
        };
        settings.save(&path).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.settings.shortcuts, settings.shortcuts);
        assert_eq!(loaded.settings, settings);
    }

    #[test]
    fn old_settings_without_shortcuts_use_the_current_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        std::fs::write(&path, r#"{"compact_rows": true}"#).unwrap();
        let loaded = GuiSettings::load(&path);
        assert!(loaded.warning.is_none());
        assert_eq!(loaded.settings.shortcuts, Shortcuts::default());
    }
}
