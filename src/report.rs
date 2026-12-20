//! Reports of a finished scan: JSON is the round-trippable snapshot (it
//! carries the version, the matching [`Config`] and the timestamp), CSV is a
//! flat, display-only table of the near-duplicate groups.
//!
//! Both formats reuse the session types for entries, groups and partial
//! clips, so a report and a saved session agree on path and metadata
//! encoding (paths are stored lossily as strings).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::config::Config;
use crate::scan::{BrokenMedia, NearDuplicateGroup, PartialClipGroup, ScannedEntry};
use crate::session::{SessionData, SessionEntry, SessionGroup, SessionPartialGroup};

/// Version of the JSON report format written by [`ReportData::write_json`].
pub const REPORT_VERSION: u32 = 1;

const CSV_HEADER: &str = "group,difference,keeper,path,size,duration";

/// Output format for [`ReportData::write_format`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportFormat {
    /// Human-readable group listing.
    Text,
    /// Round-trippable snapshot, see [`ReportData::write_json`].
    Json,
    /// Flat table, see [`ReportData::write_csv`].
    Csv,
    /// Plain path lists in fdupes' format, see [`ReportData::write_fdupes`].
    Fdupes,
    /// Count lines only, see [`ReportData::write_summary`].
    Summary,
}

impl ReportFormat {
    /// Parses a CLI format name, case-insensitively.
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "text" => Some(Self::Text),
            "json" => Some(Self::Json),
            "csv" => Some(Self::Csv),
            "fdupes" => Some(Self::Fdupes),
            "summary" => Some(Self::Summary),
            _ => None,
        }
    }

    /// The name used on the command line and in the saved message.
    pub fn label(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Json => "json",
            Self::Csv => "csv",
            Self::Fdupes => "fdupes",
            Self::Summary => "summary",
        }
    }
}

/// Creates the parent directory of `path` when it has one.
fn ensure_parent(path: &Path) -> std::io::Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    Ok(())
}

/// One finished scan plus everything needed to interpret it later.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ReportData {
    pub version: u32,
    pub root: String,
    /// Every root the scan covered; `root` is the first one. Reports from
    /// before this field existed have an empty list.
    #[serde(default)]
    pub roots: Vec<String>,
    /// Unix timestamp in seconds when the report was captured.
    pub generated_at: u64,
    pub config: Config,
    pub entries: Vec<SessionEntry>,
    pub groups: Vec<SessionGroup>,
    pub partial_clips: Vec<SessionPartialGroup>,
    /// Files that sampled but failed full-decode verification. Reports from
    /// before this field existed simply have an empty list.
    #[serde(default)]
    pub broken: Vec<BrokenMedia>,
}

fn now_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

/// Quotes a CSV field when it contains a comma, a quote or a line break;
/// inner quotes are doubled.
fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// Whether `path` is the keeper shown for `group`: the explicit choice when
/// it is still a member, otherwise the first path (the member
/// [`crate::selection::select_all_but_keeper`] protects).
fn is_keeper(group: &SessionGroup, path: &str) -> bool {
    let keeper = group
        .keeper
        .as_deref()
        .filter(|keeper| group.paths.iter().any(|member| member == keeper))
        .or_else(|| group.paths.first().map(String::as_str));
    keeper == Some(path)
}

impl ReportData {
    /// Snapshots a finished scan. Paths are converted lossily to strings by
    /// [`SessionData::capture`].
    pub fn capture(
        root: &Path,
        config: &Config,
        entries: &[ScannedEntry],
        groups: &[NearDuplicateGroup],
        partial_clips: &[PartialClipGroup],
    ) -> Self {
        Self::capture_with_broken(&[root.to_path_buf()], config, entries, groups, partial_clips, &[])
    }

    /// Like [`ReportData::capture`], also recording the broken-media list of
    /// the scan (`--check-broken`) and every root it covered.
    pub fn capture_with_broken(
        roots: &[PathBuf],
        config: &Config,
        entries: &[ScannedEntry],
        groups: &[NearDuplicateGroup],
        partial_clips: &[PartialClipGroup],
        broken: &[BrokenMedia],
    ) -> Self {
        let root = roots.first().cloned().unwrap_or_default();
        let session = SessionData::capture(&root, entries, groups, partial_clips);
        ReportData {
            version: REPORT_VERSION,
            root: session.root,
            roots: roots
                .iter()
                .map(|root| root.to_string_lossy().into_owned())
                .collect(),
            generated_at: now_seconds(),
            config: config.clone(),
            entries: session.entries,
            groups: session.groups,
            partial_clips: session.partial_clips,
            broken: broken.to_vec(),
        }
    }

    /// Writes pretty JSON, creating the parent directory when needed.
    pub fn write_json(&self, path: &Path) -> std::io::Result<()> {
        ensure_parent(path)?;
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, json)
    }

    /// Reads a report written by [`ReportData::write_json`]. Reports from a
    /// newer format version are rejected with [`std::io::ErrorKind::InvalidData`].
    pub fn read_json(path: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let report: ReportData = serde_json::from_str(&text)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))?;
        if report.version > REPORT_VERSION {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!(
                    "report version {} is newer than supported version {REPORT_VERSION}",
                    report.version
                ),
            ));
        }
        Ok(report)
    }

    /// Runtime near-duplicate groups for this report: each group's paths are
    /// sorted ascending and its `difference` is preserved. The saved keepers
    /// stay on [`ReportData::groups`] (`SessionGroup::keeper`).
    pub fn near_groups(&self) -> Vec<NearDuplicateGroup> {
        self.groups
            .iter()
            .map(|group| {
                let mut paths: Vec<PathBuf> =
                    group.paths.iter().map(PathBuf::from).collect();
                paths.sort();
                NearDuplicateGroup {
                    paths,
                    difference: group.difference,
                }
            })
            .collect()
    }

    /// Writes the near-duplicate groups as CSV, one row per member. The
    /// `group` column is 1-based; `keeper` marks the member kept for that
    /// group; `size` and `duration` are filled from the matching entry when
    /// the path is known and left empty otherwise. Partial clips have no
    /// columns here and are only in the JSON report.
    pub fn write_csv(&self, path: &Path) -> std::io::Result<()> {
        let entries: HashMap<&str, &SessionEntry> = self
            .entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect();
        let mut text = String::from(CSV_HEADER);
        text.push('\n');
        for (index, group) in self.groups.iter().enumerate() {
            for member in &group.paths {
                let entry = entries.get(member.as_str());
                let fields = [
                    (index + 1).to_string(),
                    group.difference.to_string(),
                    is_keeper(group, member).to_string(),
                    member.clone(),
                    entry
                        .map(|entry| entry.size.to_string())
                        .unwrap_or_default(),
                    entry
                        .map(|entry| entry.duration.to_string())
                        .unwrap_or_default(),
                ];
                let line: Vec<String> = fields.iter().map(|field| csv_field(field)).collect();
                text.push_str(&line.join(","));
                text.push('\n');
            }
        }
        std::fs::write(path, text)
    }

    /// Writes the report in `format`, creating the parent directory when needed.
    pub fn write_format(&self, path: &Path, format: ReportFormat) -> std::io::Result<()> {
        ensure_parent(path)?;
        match format {
            ReportFormat::Text => self.write_text(path),
            ReportFormat::Json => self.write_json(path),
            ReportFormat::Csv => self.write_csv(path),
            ReportFormat::Fdupes => self.write_fdupes(path),
            ReportFormat::Summary => self.write_summary(path),
        }
    }

    /// Total members across every group.
    fn file_count(&self) -> usize {
        self.groups.iter().map(|group| group.paths.len()).sum()
    }

    /// Writes a human-readable listing: one block per group with the keeper
    /// marked, then the counts of [`ReportData::write_summary`] on one line.
    pub fn write_text(&self, path: &Path) -> std::io::Result<()> {
        let mut text = String::new();
        for (index, group) in self.groups.iter().enumerate() {
            text.push_str(&format!(
                "[group {}] best difference {:.2}%\n",
                index + 1,
                group.difference * 100.0
            ));
            for member in &group.paths {
                text.push_str("  ");
                text.push_str(member);
                if is_keeper(group, member) {
                    text.push_str(" (keeper)");
                }
                text.push('\n');
            }
        }
        text.push_str(&format!(
            "groups: {}, files: {}, partial_clips: {}, broken: {}\n",
            self.groups.len(),
            self.file_count(),
            self.partial_clips.len(),
            self.broken.len()
        ));
        std::fs::write(path, text)
    }

    /// Writes the groups in fdupes' plain format: one path per line, a blank
    /// line between groups.
    pub fn write_fdupes(&self, path: &Path) -> std::io::Result<()> {
        let mut text = String::new();
        for (index, group) in self.groups.iter().enumerate() {
            if index > 0 {
                text.push('\n');
            }
            for member in &group.paths {
                text.push_str(member);
                text.push('\n');
            }
        }
        std::fs::write(path, text)
    }

    /// Writes four count lines: groups, members, partial-clip groups and
    /// broken media.
    pub fn write_summary(&self, path: &Path) -> std::io::Result<()> {
        let text = format!(
            "groups: {}\nfiles: {}\npartial_clips: {}\nbroken: {}\n",
            self.groups.len(),
            self.file_count(),
            self.partial_clips.len(),
            self.broken.len()
        );
        std::fs::write(path, text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::CachedSample;
    use crate::probe::EntryKind;
    use crate::scan::PartialClipMatch;
    use std::path::PathBuf;

    fn sample(position: f64, phash: u64) -> CachedSample {
        CachedSample {
            position,
            gray: vec![128; 1024],
            phash,
        }
    }

    fn entry(path: &str, kind: EntryKind, samples: Vec<CachedSample>) -> ScannedEntry {
        ScannedEntry {
            path: PathBuf::from(path),
            kind,
            duration: 12.5,
            samples,
            too_dark: false,
            audio_fingerprint: None,
            size: 1_234_567,
            mtime: 1_700_000_000_000,
            width: None,
            height: None,
            bitrate: None,
            codec: None,
            fps: None,
            captured_millis: None,
        }
    }

    fn captured() -> ReportData {
        let entries = vec![entry(
            "C:/media/a,b.mp4",
            EntryKind::Video,
            vec![sample(0.0, 0x1111), sample(0.5, 0x2222)],
        )];
        let groups = vec![NearDuplicateGroup {
            paths: vec![
                PathBuf::from("C:/media/a,b.mp4"),
                PathBuf::from("C:/media/b.png"),
            ],
            difference: 0.25,
        }];
        let partial_clips = vec![PartialClipGroup {
            source: PathBuf::from("C:/media/a,b.mp4"),
            clips: vec![PartialClipMatch {
                path: PathBuf::from("C:/media/b.png"),
                similarity: 0.9,
                offset_seconds: 3.5,
            }],
        }];
        ReportData::capture(
            Path::new("C:/media"),
            &Config::default(),
            &entries,
            &groups,
            &partial_clips,
        )
    }

    #[test]
    fn json_roundtrips_with_config_and_version() {
        let report = captured();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.json");
        report.write_json(&path).unwrap();
        assert_eq!(ReportData::read_json(&path).unwrap(), report);
        assert_eq!(report.version, REPORT_VERSION);
        assert_eq!(report.root, "C:/media");
        assert!(report.generated_at > 0);
    }

    #[test]
    fn csv_quotes_commas_and_marks_the_keeper() {
        let mut report = captured();
        report.groups[0].keeper = Some("C:/media/a,b.mp4".into());
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.csv");
        report.write_csv(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("group,difference,keeper,path,size,duration\n"));
        assert!(text.contains("\"C:/media/a,b.mp4\""));
        assert!(text.lines().any(|line| line.contains(",true,")));
    }

    #[test]
    fn broken_media_roundtrips_and_old_reports_still_load() {
        let mut report = captured();
        report.broken = vec![BrokenMedia {
            path: PathBuf::from("C:/media/bad.mp4"),
            reason: "invalid data".to_string(),
        }];
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.json");
        report.write_json(&path).unwrap();
        assert_eq!(ReportData::read_json(&path).unwrap().broken, report.broken);

        // A report written before the field existed still loads.
        let old = r#"{"version":1,"root":"x","generated_at":0,"config":{},"entries":[],"groups":[],"partial_clips":[]}"#;
        let parsed: ReportData = serde_json::from_str(old).unwrap();
        assert!(parsed.broken.is_empty());
    }

    #[test]
    fn multi_root_capture_records_every_root_and_old_reports_still_load() {
        let roots = vec![PathBuf::from("C:/a"), PathBuf::from("D:/b")];
        let report =
            ReportData::capture_with_broken(&roots, &Config::default(), &[], &[], &[], &[]);
        assert_eq!(report.root, "C:/a");
        assert_eq!(report.roots, vec!["C:/a".to_string(), "D:/b".to_string()]);

        // A report written before the field existed still loads.
        let old = r#"{"version":1,"root":"x","generated_at":0,"config":{},"entries":[],"groups":[],"partial_clips":[]}"#;
        let parsed: ReportData = serde_json::from_str(old).unwrap();
        assert!(parsed.roots.is_empty());
    }

    #[test]
    fn future_versions_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.json");
        std::fs::write(&path, r#"{"version":99,"root":"x","generated_at":0,"config":{},"entries":[],"groups":[],"partial_clips":[]}"#).unwrap();
        let err = ReportData::read_json(&path).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn fdupes_lists_members_one_per_line_with_blank_line_between_groups() {
        let mut report = captured();
        report.groups.push(SessionGroup {
            paths: vec!["C:/media/c.mp4".into(), "C:/media/d.mp4".into()],
            difference: 0.0,
            keeper: None,
        });
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.fdupes");
        report.write_fdupes(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "C:/media/a,b.mp4\nC:/media/b.png\n\nC:/media/c.mp4\nC:/media/d.mp4\n"
        );
    }

    #[test]
    fn summary_counts_groups_files_partials_and_broken() {
        let report = captured();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("summary.txt");
        report.write_summary(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text, "groups: 1\nfiles: 2\npartial_clips: 1\nbroken: 0\n");
    }

    #[test]
    fn text_format_marks_keeper_and_ends_with_counts() {
        let report = captured();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.txt");
        report.write_format(&path, ReportFormat::Text).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "[group 1] best difference 25.00%\n  \
             C:/media/a,b.mp4 (keeper)\n  \
             C:/media/b.png\n\
             groups: 1, files: 2, partial_clips: 1, broken: 0\n"
        );
    }

    #[test]
    fn write_format_json_matches_write_json_and_creates_parent_dirs() {
        let report = captured();
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("a.json");
        let nested = dir.path().join("nested/b.json");
        report.write_json(&plain).unwrap();
        report.write_format(&nested, ReportFormat::Json).unwrap();
        assert_eq!(
            std::fs::read_to_string(&plain).unwrap(),
            std::fs::read_to_string(&nested).unwrap()
        );
    }

    #[test]
    fn near_groups_sorts_paths_and_keeps_differences() {
        let mut report = captured();
        report.groups[0].paths = vec!["C:/media/b.png".into(), "C:/media/a,b.mp4".into()];
        report.groups.push(SessionGroup {
            paths: vec!["C:/media/z.mp4".into(), "C:/media/y.mp4".into()],
            difference: 0.5,
            keeper: Some("C:/media/z.mp4".into()),
        });

        let groups = report.near_groups();

        assert_eq!(groups.len(), 2);
        assert_eq!(
            groups[0].paths,
            vec![PathBuf::from("C:/media/a,b.mp4"), PathBuf::from("C:/media/b.png")]
        );
        assert_eq!(groups[0].difference, 0.25);
        assert_eq!(
            groups[1].paths,
            vec![PathBuf::from("C:/media/y.mp4"), PathBuf::from("C:/media/z.mp4")]
        );
        assert_eq!(groups[1].difference, 0.5);
    }

    #[test]
    fn report_format_parses_known_names() {
        assert_eq!(ReportFormat::parse("fdupes"), Some(ReportFormat::Fdupes));
        assert_eq!(ReportFormat::parse("json"), Some(ReportFormat::Json));
        assert_eq!(ReportFormat::parse("xml"), None);
        assert_eq!(ReportFormat::Fdupes.label(), "fdupes");
    }

    #[test]
    fn csv_escapes_quotes_and_newlines() {
        let mut report = captured();
        report.groups[0].paths = vec!["C:/media/we\"ird\nname.mp4".into()];
        report.groups[0].keeper = None;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("report.csv");
        report.write_csv(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("\"C:/media/we\"\"ird\nname.mp4\""));
    }
}
