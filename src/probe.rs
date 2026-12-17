use std::collections::{BTreeMap, HashMap};

use serde::Deserialize;

/// Whether an entry is a video or a still image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryKind {
    Video,
    Image,
}

impl EntryKind {
    pub fn as_i64(self) -> i64 {
        match self {
            EntryKind::Video => 0,
            EntryKind::Image => 1,
        }
    }

    pub fn from_i64(value: i64) -> Self {
        if value == 1 { EntryKind::Image } else { EntryKind::Video }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct StreamInfo {
    pub index: i64,
    pub codec_type: String,
    pub codec_name: Option<String>,
    pub width: Option<i64>,
    pub height: Option<i64>,
    pub r_frame_rate: Option<f64>,
    pub attached_pic: bool,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct MediaInfo {
    pub duration_seconds: f64,
    /// Container bitrate in bits per second, when ffprobe reports it.
    pub bitrate_bps: Option<u64>,
    pub streams: Vec<StreamInfo>,
    /// Format tags merged with the first audio stream's tags, keys lowercased.
    pub tags: BTreeMap<String, String>,
}

impl MediaInfo {
    pub fn has_video(&self) -> bool {
        self.streams.iter().any(|s| s.codec_type == "video")
    }

    pub fn has_audio(&self) -> bool {
        self.streams.iter().any(|s| s.codec_type == "audio")
    }
}

#[derive(Deserialize)]
struct RawFfprobe {
    format: Option<RawFormat>,
    #[serde(default)]
    streams: Vec<RawStream>,
}

#[derive(Deserialize)]
struct RawFormat {
    duration: Option<String>,
    bit_rate: Option<String>,
    #[serde(default)]
    tags: HashMap<String, String>,
}

#[derive(Deserialize)]
struct RawStream {
    #[serde(default)]
    index: i64,
    codec_type: Option<String>,
    codec_name: Option<String>,
    width: Option<i64>,
    height: Option<i64>,
    r_frame_rate: Option<String>,
    disposition: Option<RawDisposition>,
    #[serde(default)]
    tags: HashMap<String, String>,
}

#[derive(Deserialize)]
struct RawDisposition {
    #[serde(default)]
    attached_pic: i64,
}

/// Parses one stream's `r_frame_rate` fraction ("30000/1001").
fn parse_frame_rate(raw: &str) -> Option<f64> {
    if let Some((num, den)) = raw.split_once('/') {
        let num: f64 = num.parse().ok()?;
        let den: f64 = den.parse().ok()?;
        if den == 0.0 || num < 0.0 {
            return None;
        }
        Some(num / den)
    } else {
        let value: f64 = raw.parse().ok()?;
        (value > 0.0).then_some(value)
    }
}

/// Parses `format.duration`: plain seconds, or a "HH:MM:SS.fff" timecode.
fn parse_duration(raw: &str) -> f64 {
    if let Ok(seconds) = raw.trim().parse::<f64>() {
        return seconds.max(0.0);
    }
    // TimeSpan-style fallback.
    let parts: Vec<&str> = raw.trim().split(':').collect();
    if parts.len() == 3 {
        let hours: f64 = parts[0].parse().unwrap_or(0.0);
        let minutes: f64 = parts[1].parse().unwrap_or(0.0);
        let seconds: f64 = parts[2].parse().unwrap_or(0.0);
        return (hours * 3600.0 + minutes * 60.0 + seconds).max(0.0);
    }
    0.0
}

/// Parses an RFC 3339 timestamp into milliseconds since the Unix epoch (UTC).
///
/// Accepts a `T`, `t` or space separator, an optional fraction and `Z`, `z`,
/// `+HH:MM`/`-HH:MM` or `+HHMM`/`-HHMM` offsets; a missing offset means UTC.
pub fn parse_rfc3339_millis(text: &str) -> Option<i64> {
    let text = text.trim();
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let slice = bytes.get(range)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse().ok()
    };
    if bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let year = digits(0..4)?;
    let month = digits(5..7)?;
    let day = digits(8..10)?;
    if !matches!(bytes.get(10), Some(b'T' | b't' | b' ')) {
        return None;
    }
    if bytes.get(13) != Some(&b':') || bytes.get(16) != Some(&b':') {
        return None;
    }
    let hour = digits(11..13)?;
    let minute = digits(14..16)?;
    let second = digits(17..19)?;

    let mut pos = 19usize;
    let mut millis = 0i64;
    if bytes.get(pos) == Some(&b'.') {
        pos += 1;
        let start = pos;
        while bytes.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        if pos == start {
            return None;
        }
        let mut three: String = text[start..pos].chars().take(3).collect();
        while three.len() < 3 {
            three.push('0');
        }
        millis = three.parse().ok()?;
    }

    let offset_seconds = match bytes.get(pos) {
        None => 0,
        Some(b'Z' | b'z') => {
            pos += 1;
            0
        }
        Some(&sign @ (b'+' | b'-')) => {
            let hours = digits(pos + 1..pos + 3)?;
            let minutes = match bytes.get(pos + 3) {
                Some(b':') => digits(pos + 4..pos + 6)?,
                Some(_) => digits(pos + 3..pos + 5)?,
                None => 0,
            };
            if hours > 23 || minutes > 59 {
                return None;
            }
            pos += if bytes.get(pos + 3) == Some(&b':') { 6 } else { 5 };
            let sign = if sign == b'-' { -1 } else { 1 };
            sign * (hours * 3600 + minutes * 60)
        }
        Some(_) => return None,
    };
    if pos != bytes.len() {
        return None;
    }

    let utc = crate::exif::civil_to_millis(year, month, day, hour, minute, second, millis)?;
    utc.checked_sub(offset_seconds * 1000)
}

/// Capture time of a probed file from its container tags, when ffprobe
/// reports a `creation_time`.
pub fn creation_time_millis(info: &MediaInfo) -> Option<i64> {
    info.tags
        .get("creation_time")
        .and_then(|text| parse_rfc3339_millis(text))
}

/// Merges `source` tags into `target` with lowercased keys; later calls win.
/// Keys are visited in sorted order so case-insensitive collisions resolve
/// deterministically despite the source being a `HashMap`.
fn merge_tags(target: &mut BTreeMap<String, String>, source: &HashMap<String, String>) {
    let mut entries: Vec<(&String, &String)> = source.iter().collect();
    entries.sort();
    for (key, value) in entries {
        target.insert(key.to_lowercase(), value.clone());
    }
}

/// Turns `ffprobe -print_format json -show_format -show_streams` output into [`MediaInfo`].
pub fn parse_ffprobe_json(json: &str) -> Result<MediaInfo, serde_json::Error> {
    let raw: RawFfprobe = serde_json::from_str(json)?;
    let duration_seconds = raw
        .format
        .as_ref()
        .and_then(|format| format.duration.as_deref())
        .map(parse_duration)
        .unwrap_or(0.0);
    let bitrate_bps = raw
        .format
        .as_ref()
        .and_then(|format| format.bit_rate.as_deref())
        .and_then(|text| text.trim().parse::<u64>().ok());
    // Format tags first, then the first audio stream's tags override them.
    let mut tags = BTreeMap::new();
    if let Some(format) = &raw.format {
        merge_tags(&mut tags, &format.tags);
    }
    if let Some(stream) = raw
        .streams
        .iter()
        .find(|stream| stream.codec_type.as_deref() == Some("audio"))
    {
        merge_tags(&mut tags, &stream.tags);
    }
    let streams = raw
        .streams
        .into_iter()
        .map(|stream| StreamInfo {
            index: stream.index,
            codec_type: stream.codec_type.unwrap_or_default(),
            codec_name: stream.codec_name,
            width: stream.width,
            height: stream.height,
            r_frame_rate: stream.r_frame_rate.as_deref().and_then(parse_frame_rate),
            attached_pic: stream
                .disposition
                .map(|disposition| disposition.attached_pic != 0)
                .unwrap_or(false),
        })
        .collect();
    Ok(MediaInfo {
        duration_seconds,
        bitrate_bps,
        streams,
        tags,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"{
      "streams": [
        {
          "index": 0,
          "codec_name": "h264",
          "codec_type": "video",
          "width": 320,
          "height": 240,
          "r_frame_rate": "30/1",
          "disposition": { "attached_pic": 0 }
        },
        {
          "index": 1,
          "codec_name": "aac",
          "codec_type": "audio",
          "r_frame_rate": "0/0",
          "disposition": { "attached_pic": 0 }
        }
      ],
      "format": { "duration": "10.021000" }
    }"#;

    #[test]
    fn parses_duration_and_streams() {
        let info = parse_ffprobe_json(FULL).unwrap();
        assert_eq!(info.duration_seconds, 10.021);
        assert_eq!(info.streams.len(), 2);
        assert_eq!(info.streams[0].codec_type, "video");
        assert_eq!(info.streams[0].width, Some(320));
        assert_eq!(info.streams[0].height, Some(240));
        assert_eq!(info.streams[0].r_frame_rate, Some(30.0));
        assert!(info.has_video());
        assert!(info.has_audio());
    }

    #[test]
    fn parses_ntsc_frame_rate_fraction() {
        let json = r#"{ "streams": [ { "index": 0, "codec_type": "video", "r_frame_rate": "30000/1001" } ] }"#;
        let info = parse_ffprobe_json(json).unwrap();
        let rate = info.streams[0].r_frame_rate.unwrap();
        assert!((rate - 29.97002997).abs() < 1e-6);
    }

    #[test]
    fn degenerate_frame_rate_is_none() {
        let json = r#"{ "streams": [ { "index": 0, "codec_type": "video", "r_frame_rate": "0/0" } ] }"#;
        let info = parse_ffprobe_json(json).unwrap();
        assert_eq!(info.streams[0].r_frame_rate, None);
    }

    #[test]
    fn parses_format_bitrate() {
        let json = r#"{ "streams": [], "format": { "duration": "10", "bit_rate": "1500000" } }"#;
        assert_eq!(parse_ffprobe_json(json).unwrap().bitrate_bps, Some(1_500_000));
    }

    #[test]
    fn missing_duration_is_zero() {
        let json = r#"{ "streams": [], "format": {} }"#;
        let info = parse_ffprobe_json(json).unwrap();
        assert_eq!(info.duration_seconds, 0.0);
    }

    #[test]
    fn timecode_duration_fallback() {
        let json = r#"{ "streams": [], "format": { "duration": "00:01:30.500" } }"#;
        let info = parse_ffprobe_json(json).unwrap();
        assert_eq!(info.duration_seconds, 90.5);
    }

    #[test]
    fn attached_pic_is_flagged() {
        let json = r#"{ "streams": [ { "index": 0, "codec_type": "video", "disposition": { "attached_pic": 1 } } ] }"#;
        let info = parse_ffprobe_json(json).unwrap();
        assert!(info.streams[0].attached_pic);
    }

    #[test]
    fn invalid_json_is_an_error() {
        assert!(parse_ffprobe_json("not json").is_err());
    }

    #[test]
    fn tags_are_lowercased_and_merged_from_format_and_first_audio_stream() {
        let json = r#"{
          "streams": [
            { "index": 0, "codec_type": "video", "tags": { "GENRE": "VideoGenre" } },
            { "index": 1, "codec_type": "audio", "tags": { "TITLE": "StreamTitle", "ARTIST": "FirstArtist" } },
            { "index": 2, "codec_type": "audio", "tags": { "artist": "SecondArtist" } }
          ],
          "format": { "duration": "3", "tags": { "Title": "FormatTitle", "Album": "FormatAlbum" } }
        }"#;
        let info = parse_ffprobe_json(json).unwrap();
        assert_eq!(info.tags.get("title").map(String::as_str), Some("StreamTitle"));
        assert_eq!(info.tags.get("artist").map(String::as_str), Some("FirstArtist"));
        assert_eq!(info.tags.get("album").map(String::as_str), Some("FormatAlbum"));
        assert!(!info.tags.contains_key("genre"), "video stream tags are not merged");
        assert_eq!(info.tags.len(), 3);
    }

    #[test]
    fn missing_tags_are_an_empty_map() {
        let info = parse_ffprobe_json(r#"{ "streams": [], "format": {} }"#).unwrap();
        assert!(info.tags.is_empty());
    }

    #[test]
    fn parses_creation_time_tag() {
        let json = r#"{ "streams": [], "format": { "tags": { "creation_time": "2020-05-06T07:08:09Z" } } }"#;
        let info = parse_ffprobe_json(json).unwrap();
        assert_eq!(creation_time_millis(&info), Some(1_588_748_889_000));
    }

    #[test]
    fn creation_time_accepts_fractions_and_offsets() {
        assert_eq!(parse_rfc3339_millis("2020-05-06T07:08:09.250Z"), Some(1_588_748_889_250));
        assert_eq!(parse_rfc3339_millis("2020-05-06T08:08:09+01:00"), Some(1_588_748_889_000));
        assert_eq!(parse_rfc3339_millis("2020-05-06T06:08:09-0100"), Some(1_588_748_889_000));
        assert_eq!(parse_rfc3339_millis("2020-05-06 07:08:09"), Some(1_588_748_889_000));
    }

    #[test]
    fn invalid_creation_time_is_none() {
        assert_eq!(parse_rfc3339_millis("not a date"), None);
        assert_eq!(parse_rfc3339_millis("2020-13-06T07:08:09Z"), None);
        assert_eq!(parse_rfc3339_millis("2020-05-06T07:08:09Z trailing"), None);
        let info = parse_ffprobe_json(r#"{ "streams": [], "format": { "tags": {} } }"#).unwrap();
        assert_eq!(creation_time_millis(&info), None);
    }
}
