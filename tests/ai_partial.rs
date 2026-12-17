//! AI dense partial detection on the synthetic corpus.
//! Runs only with `--features onnx` and when the ONNX model is present.

#![cfg(feature = "onnx")]

use std::path::{Path, PathBuf};
use std::process::Command;

use videoduplicate::ai_onnx::{find_ai_partial_clips, OnnxEmbedder};
use videoduplicate::cache::Cache;
use videoduplicate::config::Config;
use videoduplicate::sample::CliFfmpeg;
use videoduplicate::scan::scan;

fn samples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("samples")
}

fn model_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("models/dinov2-small-int8.onnx")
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

#[test]
fn ai_partial_detects_the_embedded_long_clip() {
    if !ffmpeg_available() {
        eprintln!("ffmpeg/ffprobe not available - skipping");
        return;
    }
    if !model_path().exists() {
        eprintln!("ONNX model not present - skipping");
        return;
    }

    let dir = tempfile::tempdir().unwrap();
    let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
    let source = CliFfmpeg::default();
    let config = Config {
        enable_ai_partial_detection: true,
        ..Config::default()
    };

    let outcome = scan(&samples_dir(), &config, &mut cache, &source).unwrap();
    let mut embedder = OnnxEmbedder::new(&model_path()).unwrap();
    let groups =
        find_ai_partial_clips(&outcome.entries, &config, &source, &mut embedder).unwrap();

    assert!(
        groups.iter().any(|group| group.source.ends_with("long_original.mp4")
            && group
                .clips
                .iter()
                .any(|clip| clip.path.ends_with("long_clip.mp4"))),
        "expected long_clip inside long_original, got: {groups:?}"
    );
}
