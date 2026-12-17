use std::path::{Path, PathBuf};
use std::process::Command;

use videoduplicate::cache::Cache;
use videoduplicate::config::Config;
use videoduplicate::sample::CliFfmpeg;
use videoduplicate::scan::{compare_entries, find_partial_clips, scan};

fn samples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("samples")
}

fn ffmpeg_available() -> bool {
    ["ffmpeg", "ffprobe"].iter().all(|tool| {
        Command::new(tool)
            .arg("-version")
            .output()
            .map(|output| output.status.success())
            .unwrap_or(false)
    })
}

/// End-to-end on the synthetic corpus only (never on the user's videos):
/// the re-encoded, resized and copied variants group together; the unrelated
/// video and the sub-clip (duration gate) stay out.
#[test]
fn near_duplicate_pipeline_on_samples() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg/ffprobe not available - skipping");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
    let source = CliFfmpeg::default();
    let config = Config::default();

    let outcome = scan(&samples_dir(), &config, &mut cache, &source).unwrap();
    assert_eq!(outcome.entries.len(), 8, "errors: {:?}", outcome.errors);
    assert!(outcome.errors.is_empty());

    let groups = compare_entries(&outcome.entries, &config);
    assert_eq!(groups.len(), 1, "unexpected groups: {groups:?}");
    assert_eq!(
        groups[0].paths,
        vec![
            samples_dir().join("exact_copy.mp4"),
            samples_dir().join("original.mp4"),
            samples_dir().join("reencoded.mp4"),
            samples_dir().join("resized.mp4"),
        ]
    );

    // A rescan reuses the cache and produces the same grouping.
    let outcome2 = scan(&samples_dir(), &config, &mut cache, &source).unwrap();
    assert_eq!(outcome.entries.len(), outcome2.entries.len());
    assert_eq!(groups, compare_entries(&outcome2.entries, &config));
}

/// The 4-second sub-clip (cut from second 3 of the original) must be found as a
/// partial clip of a longer video via audio fingerprinting.
#[test]
fn partial_clip_detection_on_samples() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg/ffprobe not available - skipping");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
    let source = CliFfmpeg::default();
    let config = Config {
        enable_partial_clip_detection: true,
        ..Config::default()
    };

    let outcome = scan(&samples_dir(), &config, &mut cache, &source).unwrap();
    let groups = find_partial_clips(&outcome.entries, &config, &source);

    let subclip_group = groups
        .iter()
        .find(|group| group.clips.iter().any(|clip| clip.path.ends_with("subclip.mp4")))
        .unwrap_or_else(|| panic!("subclip not found in {groups:?}"));
    let offset = subclip_group.clips[0].offset_seconds;
    assert!((3.0..=5.0).contains(&offset), "offset {offset}");
    assert!(subclip_group.clips[0].similarity >= 0.8);

    assert!(
        groups.iter().any(|group| group
            .clips
            .iter()
            .any(|clip| clip.path.ends_with("long_clip.mp4"))),
        "long_clip not found in {groups:?}"
    );
}
