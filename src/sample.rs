use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::{Command, Stdio};

use crate::fingerprint::GRAY_LEN;
use crate::probe::{parse_ffprobe_json, MediaInfo};
use crate::thumbnail::{THUMB_HEIGHT, THUMB_WIDTH};

/// Where sampled frames and media info come from (FFmpeg CLI by default).
/// Scans share one source between worker threads, so it must be `Send + Sync`.
pub trait FrameSource: Send + Sync {
    fn probe(&self, path: &Path) -> anyhow::Result<MediaInfo>;
    /// One 32x32 gray frame at `timestamp_seconds`, or None when nothing decodes.
    fn gray_frame(&self, path: &Path, timestamp_seconds: f64) -> anyhow::Result<Option<Vec<u8>>>;
    /// Mono 16-bit PCM at 11025 Hz for audio fingerprinting.
    fn audio_pcm(&self, path: &Path) -> anyhow::Result<Vec<i16>>;

    /// Dense keyframes as 224x224 RGB24 frames for AI matching.
    fn rgb_frames(
        &self,
        _path: &Path,
        _interval_seconds: f64,
        _max_frames: usize,
    ) -> anyhow::Result<Vec<Vec<u8>>> {
        anyhow::bail!("dense RGB sampling is not supported by this source")
    }

    /// One `size` x `size` RGB24 frame at `timestamp_seconds`, for AI matching.
    fn ai_frame(
        &self,
        _path: &Path,
        _timestamp_seconds: f64,
        _size: usize,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        anyhow::bail!("AI frame sampling is not supported by this source")
    }

    /// One 512x512 gray frame at `timestamp_seconds`, for PDQ.
    fn gray_frame_512(
        &self,
        _path: &Path,
        _timestamp_seconds: f64,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        anyhow::bail!("512x512 sampling is not supported by this source")
    }

    /// One THUMB_WIDTH x THUMB_HEIGHT RGB24 frame at `timestamp_seconds`, for thumbnails.
    fn rgb_frame_at(
        &self,
        _path: &Path,
        _timestamp_seconds: f64,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        anyhow::bail!("RGB thumbnail sampling is not supported by this source")
    }

    /// Full-decode verification: `true` when every frame decodes cleanly.
    fn verify_decodes(&self, _path: &Path) -> anyhow::Result<bool> {
        anyhow::bail!("full decode verification is not supported by this source")
    }

    /// Reason a full decode failed: `None` when the file decodes, `Some` when
    /// it is broken. The default derives a generic reason from
    /// [`FrameSource::verify_decodes`]; the ffmpeg source returns its stderr.
    fn verify_decode_reason(&self, path: &Path) -> anyhow::Result<Option<String>> {
        Ok(if self.verify_decodes(path)? {
            None
        } else {
            Some("full decode failed".to_string())
        })
    }
}

/// FFmpeg/ffprobe subprocess backend.
#[derive(Debug, Clone)]
pub struct CliFfmpeg {
    pub ffmpeg: OsString,
    pub ffprobe: OsString,
}

impl Default for CliFfmpeg {
    fn default() -> Self {
        Self {
            ffmpeg: "ffmpeg".into(),
            ffprobe: "ffprobe".into(),
        }
    }
}

/// Formats a timestamp for ffmpeg's `-ss`: up to 3 decimals, trailing zeros trimmed.
pub fn format_timestamp(timestamp: f64) -> String {
    let text = format!("{:.3}", timestamp.max(0.0));
    let text = text.trim_end_matches('0').trim_end_matches('.');
    if text.is_empty() { "0".to_string() } else { text.to_string() }
}

fn os_args(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

impl CliFfmpeg {
    /// Arguments VDF uses for a 32x32 gray sample.
    pub fn gray_ffmpeg_args(path: &Path, timestamp: f64) -> Vec<OsString> {
        let mut args = os_args(&[
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-ss",
            &format_timestamp(timestamp),
            "-i",
        ]);
        args.push(path.into());
        args.extend(os_args(&[
            "-vf",
            "scale=32:32:flags=bicubic,format=gray",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
            "pipe:1",
        ]));
        args
    }

    pub fn ffprobe_args(path: &Path) -> Vec<OsString> {
        let mut args = os_args(&[
            "-hide_banner",
            "-loglevel",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
        ]);
        args.push(path.into());
        args
    }

    /// Arguments VDF uses to decode audio for fingerprinting (mono 11025 Hz s16le).
    pub fn audio_ffmpeg_args(path: &Path) -> Vec<OsString> {
        let mut args = os_args(&["-hide_banner", "-loglevel", "error", "-nostdin", "-i"]);
        args.push(path.into());
        args.extend(os_args(&[
            "-vn", "-ac", "1", "-ar", "11025", "-f", "s16le", "pipe:1",
        ]));
        args
    }

    /// Arguments VDF uses for dense AI keyframe sampling (224x224 RGB24).
    pub fn dense_rgb_args(path: &Path, interval_seconds: f64, max_frames: usize) -> Vec<OsString> {
        let filter = format!(
            "fps=1/{}:round=up,scale=224:224:flags=bicubic,format=rgb24",
            format_timestamp(interval_seconds)
        );
        let mut args = os_args(&[
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-skip_frame",
            "nokey",
            "-an",
            "-sn",
            "-dn",
            "-i",
        ]);
        args.push(path.into());
        args.push("-vf".into());
        args.push(filter.into());
        args.extend(os_args(&[
            "-frames:v",
            &max_frames.to_string(),
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ]));
        args
    }

    /// Arguments for a 512x512 gray frame (PDQ input).
    pub fn pdq_ffmpeg_args(path: &Path, timestamp: f64) -> Vec<OsString> {
        let mut args = os_args(&[
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-ss",
            &format_timestamp(timestamp),
            "-i",
        ]);
        args.push(path.into());
        args.extend(os_args(&[
            "-vf",
            "scale=512:512:flags=bicubic,format=gray",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
            "pipe:1",
        ]));
        args
    }

    /// Arguments for one RGB24 frame scaled to `width` x `height` (thumbnail input).
    pub fn rgb_frame_args(
        path: &Path,
        timestamp: f64,
        width: usize,
        height: usize,
    ) -> Vec<OsString> {
        let mut args = os_args(&[
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-ss",
            &format_timestamp(timestamp),
            "-i",
        ]);
        args.push(path.into());
        let filter = format!("scale={width}:{height}:flags=bicubic,format=rgb24");
        args.extend(os_args(&[
            "-vf",
            &filter,
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ]));
        args
    }

    /// Arguments for a full decode into the null muxer (`--check-broken`).
    pub fn verify_ffmpeg_args(path: &Path) -> Vec<OsString> {
        let mut args = os_args(&["-v", "error", "-i"]);
        args.push(path.into());
        args.extend(os_args(&["-f", "null", "-"]));
        args
    }

    /// Full decode into the null muxer: `None` when every frame decodes,
    /// otherwise ffmpeg's stderr as the failure reason.
    pub fn decode_failure(&self, path: &Path) -> anyhow::Result<Option<String>> {
        let output = Command::new(&self.ffmpeg)
            .args(Self::verify_ffmpeg_args(path))
            .stdin(Stdio::null())
            .output()?;
        if output.status.success() {
            return Ok(None);
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = stderr.trim();
        Ok(Some(if stderr.is_empty() {
            format!("ffmpeg exited with {}", output.status)
        } else {
            stderr.to_string()
        }))
    }
}

fn run_capture(program: &OsStr, args: &[OsString]) -> anyhow::Result<Vec<u8>> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()?;
    if !output.status.success() {
        anyhow::bail!(
            "{} failed ({}): {}",
            program.to_string_lossy(),
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

impl FrameSource for CliFfmpeg {
    fn probe(&self, path: &Path) -> anyhow::Result<MediaInfo> {
        let bytes = run_capture(&self.ffprobe, &Self::ffprobe_args(path))?;
        Ok(parse_ffprobe_json(&String::from_utf8_lossy(&bytes))?)
    }

    fn gray_frame(&self, path: &Path, timestamp_seconds: f64) -> anyhow::Result<Option<Vec<u8>>> {
        let bytes = run_capture(&self.ffmpeg, &Self::gray_ffmpeg_args(path, timestamp_seconds))?;
        match bytes.len() {
            0 => Ok(None),
            GRAY_LEN => Ok(Some(bytes)),
            other => anyhow::bail!("unexpected gray frame size: {other} bytes"),
        }
    }

    fn audio_pcm(&self, path: &Path) -> anyhow::Result<Vec<i16>> {
        let bytes = run_capture(&self.ffmpeg, &Self::audio_ffmpeg_args(path))?;
        Ok(bytes
            .chunks_exact(2)
            .map(|chunk| i16::from_le_bytes([chunk[0], chunk[1]]))
            .collect())
    }

    fn gray_frame_512(
        &self,
        path: &Path,
        timestamp_seconds: f64,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let bytes = run_capture(&self.ffmpeg, &Self::pdq_ffmpeg_args(path, timestamp_seconds))?;
        const PDQ_FRAME_LEN: usize = 512 * 512;
        match bytes.len() {
            0 => Ok(None),
            PDQ_FRAME_LEN => Ok(Some(bytes)),
            other => anyhow::bail!("unexpected 512x512 frame size: {other} bytes"),
        }
    }

    fn rgb_frame_at(
        &self,
        path: &Path,
        timestamp_seconds: f64,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        const FRAME_LEN: usize = THUMB_WIDTH * THUMB_HEIGHT * 3;
        let bytes = run_capture(
            &self.ffmpeg,
            &Self::rgb_frame_args(path, timestamp_seconds, THUMB_WIDTH, THUMB_HEIGHT),
        )?;
        match bytes.len() {
            0 => Ok(None),
            FRAME_LEN => Ok(Some(bytes)),
            other => anyhow::bail!("unexpected thumbnail frame size: {other} bytes"),
        }
    }

    fn rgb_frames(
        &self,
        path: &Path,
        interval_seconds: f64,
        max_frames: usize,
    ) -> anyhow::Result<Vec<Vec<u8>>> {
        const FRAME_BYTES: usize = 224 * 224 * 3;
        let bytes = run_capture(
            &self.ffmpeg,
            &Self::dense_rgb_args(path, interval_seconds, max_frames),
        )?;
        Ok(bytes
            .chunks_exact(FRAME_BYTES)
            .map(|frame| frame.to_vec())
            .collect())
    }

    fn ai_frame(
        &self,
        path: &Path,
        timestamp_seconds: f64,
        size: usize,
    ) -> anyhow::Result<Option<Vec<u8>>> {
        let bytes = run_capture(
            &self.ffmpeg,
            &Self::rgb_frame_args(path, timestamp_seconds, size, size),
        )?;
        match bytes.len() {
            0 => Ok(None),
            len if len == size * size * 3 => Ok(Some(bytes)),
            other => anyhow::bail!("unexpected AI frame size: {other} bytes"),
        }
    }

    fn verify_decodes(&self, path: &Path) -> anyhow::Result<bool> {
        Ok(self.decode_failure(path)?.is_none())
    }

    fn verify_decode_reason(&self, path: &Path) -> anyhow::Result<Option<String>> {
        self.decode_failure(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_timestamps_for_ffmpeg() {
        assert_eq!(format_timestamp(0.0), "0");
        assert_eq!(format_timestamp(5.0), "5");
        assert_eq!(format_timestamp(5.5), "5.5");
        assert_eq!(format_timestamp(1.0 / 3.0), "0.333");
        assert_eq!(format_timestamp(10.25), "10.25");
    }

    #[test]
    fn gray_args_match_vdf() {
        let args = CliFfmpeg::gray_ffmpeg_args(Path::new("in.mp4"), 5.0);
        let expected: Vec<OsString> = [
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-ss",
            "5",
            "-i",
            "in.mp4",
            "-vf",
            "scale=32:32:flags=bicubic,format=gray",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
            "pipe:1",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
    }

    #[test]
    fn ffprobe_args_match_vdf() {
        let args = CliFfmpeg::ffprobe_args(Path::new("in.mp4"));
        let expected: Vec<OsString> = [
            "-hide_banner",
            "-loglevel",
            "error",
            "-print_format",
            "json",
            "-show_format",
            "-show_streams",
            "in.mp4",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
    }

    #[test]
    fn audio_args_match_vdf() {
        let args = CliFfmpeg::audio_ffmpeg_args(Path::new("in.mp4"));
        let expected: Vec<OsString> = [
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-i",
            "in.mp4",
            "-vn",
            "-ac",
            "1",
            "-ar",
            "11025",
            "-f",
            "s16le",
            "pipe:1",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
    }

    #[test]
    fn verify_args_decode_to_the_null_muxer() {
        let args = CliFfmpeg::verify_ffmpeg_args(Path::new("in.mp4"));
        let expected: Vec<OsString> = ["-v", "error", "-i", "in.mp4", "-f", "null", "-"]
            .iter()
            .map(OsString::from)
            .collect();
        assert_eq!(args, expected);
    }

    #[test]
    fn dense_rgb_args_match_vdf() {
        let args = CliFfmpeg::dense_rgb_args(Path::new("in.mp4"), 5.0, 400);
        let expected: Vec<OsString> = [
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-skip_frame",
            "nokey",
            "-an",
            "-sn",
            "-dn",
            "-i",
            "in.mp4",
            "-vf",
            "fps=1/5:round=up,scale=224:224:flags=bicubic,format=rgb24",
            "-frames:v",
            "400",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
    }

    #[test]
    fn sources_without_ai_sampling_report_it() {
        struct BareSource;
        impl FrameSource for BareSource {
            fn probe(&self, _path: &Path) -> anyhow::Result<MediaInfo> {
                unimplemented!()
            }
            fn gray_frame(
                &self,
                _path: &Path,
                _timestamp_seconds: f64,
            ) -> anyhow::Result<Option<Vec<u8>>> {
                unimplemented!()
            }
            fn audio_pcm(&self, _path: &Path) -> anyhow::Result<Vec<i16>> {
                unimplemented!()
            }
        }
        let err = BareSource
            .ai_frame(Path::new("in.mp4"), 0.0, 224)
            .unwrap_err();
        assert!(err.to_string().contains("AI frame sampling"));
    }

    #[test]
    fn rgb_frame_args_match_vdf() {
        let args = CliFfmpeg::rgb_frame_args(Path::new("in.mp4"), 2.5, 320, 180);
        let expected: Vec<OsString> = [
            "-hide_banner",
            "-loglevel",
            "error",
            "-nostdin",
            "-ss",
            "2.5",
            "-i",
            "in.mp4",
            "-vf",
            "scale=320:180:flags=bicubic,format=rgb24",
            "-frames:v",
            "1",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "pipe:1",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(args, expected);
    }
}
