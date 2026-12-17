//! Shared helpers for integration tests that need real media files.
//!
//! Everything is generated with ffmpeg into a fresh temporary directory so
//! tests never depend on (or touch) `samples/` or user files.

#![allow(dead_code)] // Not every test crate uses every helper.

use std::path::{Path, PathBuf};
use std::process::Command;

/// Creates an isolated temporary directory containing an empty `media/` folder.
///
/// The returned [`tempfile::TempDir`] removes the whole tree when dropped.
pub fn media_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("failed to create a temporary directory");
    std::fs::create_dir_all(dir.path().join("media")).expect("failed to create media directory");
    dir
}

/// Generates a short video from an ffmpeg lavfi source filter.
pub fn generate_video(dir: &Path, name: &str, source_filter: &str, seconds: f64) -> PathBuf {
    let out = dir.join(name);
    let mut cmd = ffmpeg();
    cmd.args(["-f", "lavfi", "-i", source_filter])
        .arg("-t")
        .arg(seconds.to_string())
        .args(["-vf", "scale=160:120", "-pix_fmt", "yuv420p"])
        .arg(&out);
    finish(&mut cmd);
    out
}

/// Generates a 3-second MP3 sine tone carrying the given metadata tags.
pub fn generate_audio_with_tags(
    dir: &Path,
    name: &str,
    frequency: u32,
    tags: &[(&str, &str)],
) -> PathBuf {
    let out = dir.join(name);
    let mut cmd = ffmpeg();
    cmd.args([
        "-f",
        "lavfi",
        "-i",
        &format!("sine=frequency={frequency}:duration=3"),
    ]);
    for (key, value) in tags {
        cmd.arg("-metadata").arg(format!("{key}={value}"));
    }
    cmd.args(["-c:a", "libmp3lame"]).arg(&out);
    finish(&mut cmd);
    out
}

/// Generates a single-frame image from an ffmpeg lavfi source filter.
pub fn generate_image(dir: &Path, name: &str, source_filter: &str) -> PathBuf {
    let out = dir.join(name);
    let mut cmd = ffmpeg();
    cmd.args(["-f", "lavfi", "-i", source_filter])
        .args(["-frames:v", "1"])
        .arg(&out);
    finish(&mut cmd);
    out
}

/// Runs ffmpeg with the given arguments, panicking when it fails.
pub fn run_ffmpeg(args: &[&str]) {
    let mut cmd = ffmpeg();
    cmd.args(args);
    finish(&mut cmd);
}

fn ffmpeg() -> Command {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-y", "-hide_banner", "-loglevel", "error"]);
    cmd
}

fn finish(cmd: &mut Command) {
    let status = cmd
        .status()
        .expect("ffmpeg must be installed and available on PATH");
    assert!(
        status.success(),
        "ffmpeg must be installed and able to generate the test corpus, but it exited with {status}"
    );
}
