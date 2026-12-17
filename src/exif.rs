//! Minimal, dependency-free EXIF reader for capture times.
//!
//! Supports JPEG files (APP1 segment starting with `Exif\0\0`) and TIFF files
//! (the TIFF header directly). Every read is bounds-checked: malformed input
//! returns `None` instead of panicking.

use std::path::Path;

/// Capture time of `path` as milliseconds since the Unix epoch (UTC), read
/// from EXIF `DateTimeOriginal`. `None` when the file has no usable EXIF.
pub fn exif_timestamp_millis(path: &Path) -> Option<i64> {
    let data = std::fs::read(path).ok()?;
    timestamp_from_bytes(&data)
}

fn timestamp_from_bytes(data: &[u8]) -> Option<i64> {
    let tiff = tiff_block(data)?;
    let text = datetime_original(tiff)?;
    parse_exif_datetime(text)
}

/// The TIFF block of a JPEG's APP1(Exif) segment, or the whole file when it
/// already starts with a TIFF header.
fn tiff_block(data: &[u8]) -> Option<&[u8]> {
    if data.starts_with(b"II*\0") || data.starts_with(b"MM\0*") {
        return Some(data);
    }
    if data.first() != Some(&0xFF) || data.get(1) != Some(&0xD8) {
        return None; // not a JPEG
    }
    let mut pos = 2usize;
    while pos < data.len() {
        // Every marker starts with 0xFF; fill bytes repeat it.
        if *data.get(pos)? != 0xFF {
            return None;
        }
        while data.get(pos) == Some(&0xFF) {
            pos += 1;
        }
        let marker = *data.get(pos)?;
        pos += 1;
        match marker {
            // Start of scan / end of image: no metadata segment ahead.
            0xDA | 0xD9 => return None,
            // Standalone markers without a payload.
            0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        let length = u16::from_be_bytes([*data.get(pos)?, *data.get(pos.checked_add(1)?)?]) as usize;
        if length < 2 {
            return None;
        }
        let payload_start = pos.checked_add(2)?;
        let segment_end = pos.checked_add(length)?;
        let payload = data.get(payload_start..segment_end)?;
        if marker == 0xE1
            && let Some(tiff) = payload.strip_prefix(b"Exif\0\0")
        {
            return Some(tiff);
        }
        pos = segment_end;
    }
    None
}

/// Bounds-checked view over one TIFF block (little- or big-endian).
struct Tiff<'a> {
    data: &'a [u8],
    little_endian: bool,
}

impl<'a> Tiff<'a> {
    fn parse(data: &'a [u8]) -> Option<Self> {
        let little_endian = match data.get(0..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let tiff = Self { data, little_endian };
        (tiff.read_u16(2)? == 42).then_some(tiff)
    }

    fn read_u16(&self, offset: usize) -> Option<u16> {
        let bytes = self.data.get(offset..offset.checked_add(2)?)?;
        let bytes = [bytes[0], bytes[1]];
        Some(if self.little_endian {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    }

    fn read_u32(&self, offset: usize) -> Option<u32> {
        let bytes = self.data.get(offset..offset.checked_add(4)?)?;
        let bytes = [bytes[0], bytes[1], bytes[2], bytes[3]];
        Some(if self.little_endian {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }

    /// `(type, count, position of the raw value field)` of `tag` in one IFD.
    fn entry(&self, ifd_offset: usize, tag: u16) -> Option<(u16, u32, usize)> {
        let count = self.read_u16(ifd_offset)? as usize;
        for index in 0..count {
            let entry = ifd_offset
                .checked_add(2)?
                .checked_add(index.checked_mul(12)?)?;
            if self.read_u16(entry)? == tag {
                return Some((
                    self.read_u16(entry.checked_add(2)?)?,
                    self.read_u32(entry.checked_add(4)?)?,
                    entry.checked_add(8)?,
                ));
            }
        }
        None
    }

    /// ASCII value of `tag`, up to the first NUL.
    fn ascii(&self, ifd_offset: usize, tag: u16) -> Option<&'a str> {
        let (field_type, count, value_pos) = self.entry(ifd_offset, tag)?;
        if field_type != 2 {
            return None; // not ASCII
        }
        let count = usize::try_from(count).ok()?;
        let bytes = if count <= 4 {
            self.data.get(value_pos..value_pos.checked_add(count)?)?
        } else {
            let offset = usize::try_from(self.read_u32(value_pos)?).ok()?;
            self.data.get(offset..offset.checked_add(count)?)?
        };
        let end = bytes
            .iter()
            .position(|&byte| byte == 0)
            .unwrap_or(bytes.len());
        std::str::from_utf8(bytes.get(..end)?).ok()
    }

    /// `LONG` value of `tag`.
    fn long(&self, ifd_offset: usize, tag: u16) -> Option<u32> {
        let (field_type, count, value_pos) = self.entry(ifd_offset, tag)?;
        if field_type != 4 || count != 1 {
            return None;
        }
        self.read_u32(value_pos)
    }
}

/// `DateTimeOriginal` (0x9003) from the Exif IFD (0x8769) of IFD0.
fn datetime_original(tiff_data: &[u8]) -> Option<&str> {
    let tiff = Tiff::parse(tiff_data)?;
    let ifd0 = usize::try_from(tiff.read_u32(4)?).ok()?;
    let exif_ifd = usize::try_from(tiff.long(ifd0, 0x8769)?).ok()?;
    tiff.ascii(exif_ifd, 0x9003)
}

/// Parses the EXIF ASCII format `"YYYY:MM:DD HH:MM:SS"` as UTC.
fn parse_exif_datetime(text: &str) -> Option<i64> {
    let bytes = text.as_bytes();
    let digits = |range: std::ops::Range<usize>| -> Option<i64> {
        let slice = bytes.get(range)?;
        if !slice.iter().all(u8::is_ascii_digit) {
            return None;
        }
        std::str::from_utf8(slice).ok()?.parse().ok()
    };
    if bytes.get(4) != Some(&b':')
        || bytes.get(7) != Some(&b':')
        || bytes.get(10) != Some(&b' ')
        || bytes.get(13) != Some(&b':')
        || bytes.get(16) != Some(&b':')
    {
        return None;
    }
    civil_to_millis(
        digits(0..4)?,
        digits(5..7)?,
        digits(8..10)?,
        digits(11..13)?,
        digits(14..16)?,
        digits(17..19)?,
        0,
    )
}

/// Milliseconds since the Unix epoch for a UTC civil date-time, or `None`
/// when any component is out of range.
pub(crate) fn civil_to_millis(
    year: i64,
    month: i64,
    day: i64,
    hour: i64,
    minute: i64,
    second: i64,
    millis: i64,
) -> Option<i64> {
    if !(1..=12).contains(&month)
        || !(1..=days_in_month(year, month)).contains(&day)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=59).contains(&second)
        || !(0..=999).contains(&millis)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days
        .checked_mul(86_400)?
        .checked_add(hour * 3600 + minute * 60 + second)?;
    seconds.checked_mul(1000)?.checked_add(millis)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Days since 1970-01-01 of a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400; // [0, 399]
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Minimal JPEG: SOI + APP1(Exif, TIFF little-endian, one IFD0 entry pointing
    /// to an Exif IFD with DateTimeOriginal) + EOI.
    fn jpeg_with_datetime_original(value: &str) -> Vec<u8> {
        let tiff = tiff_with_datetime_original(true, value);
        let mut jpeg = vec![0xFF, 0xD8];
        jpeg.extend_from_slice(&[0xFF, 0xE1]);
        let length = (2 + 6 + tiff.len()) as u16;
        jpeg.extend_from_slice(&length.to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    /// TIFF block: header, IFD0 with one Exif-IFD pointer entry, and an Exif
    /// IFD with one DateTimeOriginal ASCII entry.
    fn tiff_with_datetime_original(little: bool, value: &str) -> Vec<u8> {
        let text = format!("{value}\0");
        let ifd0 = 8usize;
        let exif_ifd = ifd0 + 2 + 12 + 4;
        let data = exif_ifd + 2 + 12 + 4;
        let u16_bytes = |v: u16| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let u32_bytes = |v: u32| {
            if little {
                v.to_le_bytes()
            } else {
                v.to_be_bytes()
            }
        };
        let mut tiff = Vec::new();
        tiff.extend_from_slice(if little { b"II" } else { b"MM" });
        tiff.extend_from_slice(&u16_bytes(42));
        tiff.extend_from_slice(&u32_bytes(ifd0 as u32));
        // IFD0: tag 0x8769 (Exif IFD pointer), type LONG, count 1.
        tiff.extend_from_slice(&u16_bytes(1));
        tiff.extend_from_slice(&u16_bytes(0x8769));
        tiff.extend_from_slice(&u16_bytes(4));
        tiff.extend_from_slice(&u32_bytes(1));
        tiff.extend_from_slice(&u32_bytes(exif_ifd as u32));
        tiff.extend_from_slice(&u32_bytes(0));
        // Exif IFD: tag 0x9003 (DateTimeOriginal), type ASCII, count includes NUL.
        tiff.extend_from_slice(&u16_bytes(1));
        tiff.extend_from_slice(&u16_bytes(0x9003));
        tiff.extend_from_slice(&u16_bytes(2));
        tiff.extend_from_slice(&u32_bytes(text.len() as u32));
        tiff.extend_from_slice(&u32_bytes(data as u32));
        tiff.extend_from_slice(&u32_bytes(0));
        tiff.extend_from_slice(text.as_bytes());
        tiff
    }

    #[test]
    fn reads_datetime_original() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, jpeg_with_datetime_original("2020:05:06 07:08:09")).unwrap();
        let millis = exif_timestamp_millis(&path).unwrap();
        // 2020-05-06T07:08:09Z. The brief printed 1_588_743_489_000, which is
        // 05:38:09Z; the correct UTC value is used here.
        assert_eq!(millis, 1_588_748_889_000);
    }

    #[test]
    fn reads_big_endian_tiff_file_directly() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.tiff");
        std::fs::write(&path, tiff_with_datetime_original(false, "2020:05:06 07:08:09")).unwrap();
        assert_eq!(exif_timestamp_millis(&path), Some(1_588_748_889_000));
    }

    #[test]
    fn garbage_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, b"not a jpeg").unwrap();
        assert_eq!(exif_timestamp_millis(&path), None);
    }

    #[test]
    fn invalid_datetime_returns_none() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("photo.jpg");
        std::fs::write(&path, jpeg_with_datetime_original("2020:13:40 99:99:99")).unwrap();
        assert_eq!(exif_timestamp_millis(&path), None);
    }

    #[test]
    fn truncated_input_never_panics() {
        let jpeg = jpeg_with_datetime_original("2020:05:06 07:08:09");
        for end in 0..jpeg.len() {
            let _ = timestamp_from_bytes(&jpeg[..end]);
        }
    }

    #[test]
    fn civil_conversion_matches_the_epoch() {
        assert_eq!(civil_to_millis(1970, 1, 1, 0, 0, 0, 0), Some(0));
        assert_eq!(civil_to_millis(2000, 2, 29, 12, 0, 0, 0), Some(951_825_600_000));
        assert_eq!(civil_to_millis(2020, 5, 6, 7, 8, 9, 0), Some(1_588_748_889_000));
        assert_eq!(civil_to_millis(2020, 2, 30, 0, 0, 0, 0), None, "invalid day");
        assert_eq!(civil_to_millis(2020, 13, 1, 0, 0, 0, 0), None, "invalid month");
    }
}
