//! Serializable session snapshots: a finished scan plus its groups, saved as
//! JSON so a long review can be reopened later without rescanning.
//!
//! Paths are stored as plain strings via [`Path::to_string_lossy`]; on the
//! platforms this tool targets that is lossless, but a path containing invalid
//! Unicode would come back with replacement characters. Gray sample frames are
//! intentionally not saved: they are the bulky part and can be re-sampled.

use std::path::{Path, PathBuf};

use crate::probe::EntryKind;
use crate::scan::{NearDuplicateGroup, PartialClipGroup, ScannedEntry};

/// Serializable snapshot of one finished scan, so a long review can be
/// saved and reopened without rescanning.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SessionData {
    pub root: String,
    pub entries: Vec<SessionEntry>,
    pub groups: Vec<SessionGroup>,
    pub partial_clips: Vec<SessionPartialGroup>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SessionEntry {
    pub path: String,
    /// `"video"` or `"image"`; unknown values are read back as videos.
    pub kind: String,
    pub duration: f64,
    pub size: u64,
    /// Modification time in milliseconds since the Unix epoch.
    pub mtime: i64,
    pub too_dark: bool,
    pub samples: Vec<SessionSample>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub bitrate: Option<u64>,
    #[serde(default)]
    pub codec: Option<String>,
    #[serde(default)]
    pub fps: Option<f64>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SessionSample {
    /// Sample position as a fraction of the duration.
    pub position: f64,
    pub phash: u64,
    // gray frames are intentionally not saved: they are the bulky part
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SessionGroup {
    pub paths: Vec<String>,
    pub difference: f32,
    /// Explicit keeper chosen in the GUI; `None` means the quality default.
    #[serde(default)]
    pub keeper: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SessionPartialGroup {
    pub source: String,
    pub clips: Vec<SessionClip>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct SessionClip {
    pub path: String,
    pub similarity: f32,
    pub offset_seconds: f64,
}

fn kind_name(kind: EntryKind) -> &'static str {
    match kind {
        EntryKind::Video => "video",
        EntryKind::Image => "image",
    }
}

/// Maps a stored kind string back to [`EntryKind`]; unknown values are videos.
#[cfg_attr(not(test), allow(dead_code))]
fn kind_from_name(name: &str) -> EntryKind {
    match name {
        "image" => EntryKind::Image,
        _ => EntryKind::Video,
    }
}

fn entry_from_runtime(entry: &ScannedEntry) -> SessionEntry {
    SessionEntry {
        path: entry.path.to_string_lossy().into_owned(),
        kind: kind_name(entry.kind).to_string(),
        duration: entry.duration,
        size: entry.size,
        mtime: entry.mtime,
        too_dark: entry.too_dark,
        samples: entry
            .samples
            .iter()
            .map(|sample| SessionSample {
                position: sample.position,
                phash: sample.phash,
            })
            .collect(),
        width: entry.width,
        height: entry.height,
        bitrate: entry.bitrate,
        codec: entry.codec.clone(),
        fps: entry.fps,
    }
}

fn group_from_runtime(group: &NearDuplicateGroup) -> SessionGroup {
    SessionGroup {
        paths: group
            .paths
            .iter()
            .map(|path| path.to_string_lossy().into_owned())
            .collect(),
        difference: group.difference,
        keeper: None,
    }
}

fn partial_group_from_runtime(group: &PartialClipGroup) -> SessionPartialGroup {
    SessionPartialGroup {
        source: group.source.to_string_lossy().into_owned(),
        clips: group
            .clips
            .iter()
            .map(|clip| SessionClip {
                path: clip.path.to_string_lossy().into_owned(),
                similarity: clip.similarity,
                offset_seconds: clip.offset_seconds,
            })
            .collect(),
    }
}

impl SessionData {
    /// Snapshots a finished scan. Paths are converted lossily to strings.
    pub fn capture(
        root: &Path,
        entries: &[ScannedEntry],
        groups: &[NearDuplicateGroup],
        partial_clips: &[PartialClipGroup],
    ) -> Self {
        SessionData {
            root: root.to_string_lossy().into_owned(),
            entries: entries.iter().map(entry_from_runtime).collect(),
            groups: groups.iter().map(group_from_runtime).collect(),
            partial_clips: partial_clips
                .iter()
                .map(partial_group_from_runtime)
                .collect(),
        }
    }

    /// Writes pretty JSON, creating the parent directory when needed.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(path, json)
    }

    /// Reads a snapshot written by [`SessionData::save`].
    pub fn load(path: &Path) -> std::io::Result<Self> {
        let text = std::fs::read_to_string(path)?;
        serde_json::from_str(&text)
            .map_err(|err| std::io::Error::new(std::io::ErrorKind::InvalidData, err))
    }

    /// Explicit keepers stored in the session, one entry per group.
    pub fn keepers(&self) -> Vec<Option<PathBuf>> {
        self.groups
            .iter()
            .map(|group| group.keeper.as_ref().map(PathBuf::from))
            .collect()
    }

    /// Runtime groups for display (gray frames are empty).
    pub fn groups(&self) -> Vec<NearDuplicateGroup> {
        self.groups
            .iter()
            .map(|group| NearDuplicateGroup {
                paths: group.paths.iter().map(PathBuf::from).collect(),
                difference: group.difference,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cache::CachedSample;
    use crate::scan::PartialClipMatch;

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

    fn runtime_set() -> (
        Vec<ScannedEntry>,
        Vec<NearDuplicateGroup>,
        Vec<PartialClipGroup>,
    ) {
        let mut entries = vec![
            entry(
                "C:/media/a.mp4",
                EntryKind::Video,
                vec![sample(0.0, 0x1111), sample(0.5, 0x2222)],
            ),
            entry(
                "C:/media/b.png",
                EntryKind::Image,
                vec![sample(0.0, 0x3333)],
            ),
        ];
        entries[0].width = Some(1920);
        entries[0].height = Some(1080);
        entries[0].bitrate = Some(4_000_000);
        entries[0].codec = Some("h264".to_string());
        entries[0].fps = Some(29.97);
        let groups = vec![NearDuplicateGroup {
            paths: vec![
                PathBuf::from("C:/media/a.mp4"),
                PathBuf::from("C:/media/b.png"),
            ],
            difference: 0.25,
        }];
        let partial_clips = vec![PartialClipGroup {
            source: PathBuf::from("C:/media/a.mp4"),
            clips: vec![PartialClipMatch {
                path: PathBuf::from("C:/media/b.png"),
                similarity: 0.9,
                offset_seconds: 3.5,
            }],
        }];
        (entries, groups, partial_clips)
    }

    #[test]
    fn snapshot_roundtrips_through_disk() {
        let (entries, groups, partial_clips) = runtime_set();
        let captured =
            SessionData::capture(Path::new("C:/media"), &entries, &groups, &partial_clips);

        let dir = tempfile::tempdir().unwrap();
        // A nested path exercises parent-directory creation in `save`.
        let file = dir.path().join("nested/review.session.json");
        captured.save(&file).unwrap();

        let loaded = SessionData::load(&file).unwrap();
        assert_eq!(loaded, captured);
        assert_eq!(loaded.root, "C:/media");
        assert_eq!(loaded.entries.len(), 2);
        assert_eq!(loaded.entries[0].samples.len(), 2);
        assert_eq!(loaded.entries[0].width, Some(1920));
        assert_eq!(loaded.entries[0].height, Some(1080));
        assert_eq!(loaded.entries[0].bitrate, Some(4_000_000));
        assert_eq!(loaded.entries[0].codec.as_deref(), Some("h264"));
        assert_eq!(loaded.entries[0].fps, Some(29.97));
    }

    #[test]
    fn groups_rebuilds_runtime_groups() {
        let (_, groups, _) = runtime_set();
        let captured = SessionData::capture(Path::new("C:/media"), &[], &groups, &[]);
        assert_eq!(captured.groups(), groups);
    }

    #[test]
    fn kind_mapping_roundtrips_video_and_image() {
        let entries = vec![
            entry("a.mp4", EntryKind::Video, vec![sample(0.0, 1)]),
            entry("b.png", EntryKind::Image, vec![sample(0.0, 2)]),
        ];
        let captured = SessionData::capture(Path::new("root"), &entries, &[], &[]);
        assert_eq!(captured.entries[0].kind, "video");
        assert_eq!(captured.entries[1].kind, "image");

        assert_eq!(kind_from_name(&captured.entries[0].kind), EntryKind::Video);
        assert_eq!(kind_from_name(&captured.entries[1].kind), EntryKind::Image);
        // Unknown kind strings fall back to video.
        assert_eq!(kind_from_name("audio"), EntryKind::Video);
        assert_eq!(kind_from_name(""), EntryKind::Video);
    }

    #[test]
    fn old_sessions_without_media_attributes_still_load() {
        let json = r#"{"root":"C:/v","entries":[{"path":"C:/v/a.mp4","kind":"video","duration":1.0,"size":1,"mtime":1,"too_dark":false,"samples":[]}],"groups":[],"partial_clips":[]}"#;
        let session: SessionData = serde_json::from_str(json).unwrap();
        assert_eq!(session.entries[0].width, None);
    }

    #[test]
    fn session_keepers_roundtrip_and_old_sessions_default_to_none() {
        let group = SessionGroup {
            paths: vec!["a".into(), "b".into()],
            difference: 1.0,
            keeper: Some("b".into()),
        };
        let text = serde_json::to_string(&group).unwrap();
        let back: SessionGroup = serde_json::from_str(&text).unwrap();
        assert_eq!(back.keeper.as_deref(), Some("b"));
        let old: SessionGroup =
            serde_json::from_str(r#"{"paths":["a","b"],"difference":1.0}"#).unwrap();
        assert_eq!(old.keeper, None);
    }

    #[test]
    fn keepers_reads_explicit_entries_per_group() {
        let session = SessionData {
            root: String::new(),
            entries: Vec::new(),
            groups: vec![
                SessionGroup {
                    paths: vec!["a".into()],
                    difference: 0.0,
                    keeper: Some("a".into()),
                },
                SessionGroup {
                    paths: vec!["b".into()],
                    difference: 0.0,
                    keeper: None,
                },
            ],
            partial_clips: Vec::new(),
        };
        assert_eq!(session.keepers(), vec![Some(PathBuf::from("a")), None]);
    }

    #[test]
    fn load_of_invalid_json_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("broken.json");
        std::fs::write(&file, "{ not valid json").unwrap();

        let err = SessionData::load(&file).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);
    }
}
