//! Persistent GUI settings, stored as JSON next to the cache database.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::quality::{QualityCriteria, QualityCriterion};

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
    pub columns: ColumnVisibility,
    pub filter: ResultsFilter,
    pub quality_order: Vec<QualityCriterion>,
    pub quality_disabled: Vec<QualityCriterion>,
    pub compact_rows: bool,
    pub show_delta: bool,
    pub dupes_only: bool,
    pub thumbnail_position_percent: f32,
    pub thumbnail_cache_limit: usize,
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
            columns: ColumnVisibility::default(),
            filter: ResultsFilter::default(),
            quality_order: QualityCriteria::default().order,
            quality_disabled: Vec::new(),
            compact_rows: false,
            show_delta: true,
            dupes_only: false,
            thumbnail_position_percent: 0.0,
            thumbnail_cache_limit: 256,
        }
    }
}

impl GuiSettings {
    /// Reads the settings file. A missing file is not an error; an unreadable
    /// file or a newer schema version is reported through the warning string.
    pub fn load(path: &Path) -> (Self, Option<String>) {
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return (Self::default(), None);
            }
            Err(err) => {
                return (
                    Self::default(),
                    Some(format!("Cannot read the settings file: {err}")),
                );
            }
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(settings) if settings.version > SETTINGS_VERSION => {
                let warning = format!(
                    "The settings file was written by a newer version ({}); some settings may be ignored.",
                    settings.version
                );
                (settings, Some(warning))
            }
            Ok(settings) => (settings, None),
            Err(err) => (
                Self::default(),
                Some(format!("Cannot read the settings file: {err}")),
            ),
        }
    }

    /// Writes the settings atomically: a temporary file is renamed over the
    /// target so a crash never leaves a half-written file.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::config::Config;

    #[test]
    fn missing_settings_file_gives_defaults_without_warning() {
        let dir = tempfile::tempdir().unwrap();
        let (settings, warning) = GuiSettings::load(&dir.path().join(SETTINGS_FILE_NAME));
        assert_eq!(settings, GuiSettings::default());
        assert!(warning.is_none());
    }

    #[test]
    fn broken_settings_file_gives_defaults_and_a_warning() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        std::fs::write(&path, "{ not json").unwrap();
        let (settings, warning) = GuiSettings::load(&path);
        assert_eq!(settings, GuiSettings::default());
        assert!(warning.is_some());
    }

    #[test]
    fn newer_settings_version_is_reported_but_still_readable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(SETTINGS_FILE_NAME);
        let mut settings = GuiSettings::default();
        settings.version = SETTINGS_VERSION + 1;
        settings.save(&path).unwrap();
        let (loaded, warning) = GuiSettings::load(&path);
        assert!(warning.unwrap().contains("version"));
        assert_eq!(loaded.config, Config::default());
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
        let (loaded, warning) = GuiSettings::load(&path);
        assert!(warning.is_none());
        assert_eq!(loaded, settings);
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
        let (settings, warning) = GuiSettings::load(&path);
        assert!(warning.is_none());
        assert!(settings.compact_rows);
        assert_eq!(settings.version, SETTINGS_VERSION);
        assert_eq!(settings.config, Config::default());
    }

    #[test]
    fn columns_are_all_visible_by_default() {
        let columns = ColumnVisibility::default();
        assert!(columns.path && columns.size && columns.duration);
        assert!(columns.resolution && columns.codec && columns.bitrate);
        assert!(columns.fps && columns.similarity && columns.modified);
    }
}
