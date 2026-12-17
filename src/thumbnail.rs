//! Thumbnail geometry, amplified RGB diff previews and cache keys.
//!
//! Pure core logic only: no GUI types live here.

/// Width of a thumbnail frame in pixels.
pub const THUMB_WIDTH: usize = 320;
/// Height of a thumbnail frame in pixels.
pub const THUMB_HEIGHT: usize = 180;

/// Timestamp of the thumbnail inside a clip of `duration` seconds at `position_percent`.
pub fn thumbnail_time(duration: f64, position_percent: f32) -> f64 {
    if !duration.is_finite() || duration <= 0.0 {
        return 0.0;
    }
    let target = duration * f64::from(position_percent) / 100.0;
    target.clamp(0.0, (duration - 0.05).max(0.0))
}

/// RGBA preview where each pixel's largest RGB change is amplified into red.
pub fn diff_rgb(a: &[u8], b: &[u8], amplify: u8) -> Vec<u8> {
    let pixels = a.len().min(b.len()) / 3;
    let mut out = Vec::with_capacity(pixels * 4);
    for pixel in 0..pixels {
        let start = pixel * 3;
        let delta = (0..3)
            .map(|channel| a[start + channel].abs_diff(b[start + channel]))
            .max()
            .unwrap_or(0);
        let red = (u16::from(delta) * u16::from(amplify)).min(255) as u8;
        out.extend_from_slice(&[red, 0, 0, 255]);
    }
    out
}

/// UV rectangle of a `zoom`ed view around `pan`; both are clamped to the frame.
pub fn zoomed_uv(zoom: f32, pan: (f32, f32)) -> (f32, f32, f32, f32) {
    let zoom = zoom.max(1.0);
    let half = 0.5 / zoom;
    let limit = 0.5 - half;
    let u = pan.0.clamp(-limit, limit);
    let v = pan.1.clamp(-limit, limit);
    (0.5 + u - half, 0.5 + v - half, 0.5 + u + half, 0.5 + v + half)
}

/// Identity of a cached thumbnail: file, its metadata and the sampled timestamp.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ThumbKey {
    pub path: String,
    pub mtime: i64,
    pub size: u64,
    pub at_seconds_millis: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumbnail_time_stays_inside_the_clip() {
        assert!((thumbnail_time(100.0, 50.0) - 50.0).abs() < 1e-6);
        assert!(thumbnail_time(100.0, 100.0) < 100.0);
        assert_eq!(thumbnail_time(0.0, 50.0), 0.0);
        assert_eq!(thumbnail_time(100.0, -5.0), 0.0);
        assert_eq!(thumbnail_time(600.0, 10.0), 60.0);
        assert_eq!(thumbnail_time(0.01, 50.0), 0.0);
        assert_eq!(thumbnail_time(f64::NAN, 50.0), 0.0);
    }

    #[test]
    fn diff_of_identical_frames_is_black() {
        let frame = vec![10u8; 3 * 2];
        let diff = diff_rgb(&frame, &frame, 4);
        assert!(diff.chunks_exact(4).all(|px| px[0] == 0 && px[3] == 255));
    }

    #[test]
    fn diff_marks_changed_pixels_red_and_amplifies() {
        let a = vec![0u8, 0, 0, 0, 0, 0];
        let b = vec![40u8, 0, 0, 0, 0, 0];
        let diff = diff_rgb(&a, &b, 4);
        assert_eq!(diff[0], 160); // 40 * 4
        assert_eq!(diff[3], 255);
        assert_eq!(diff[4], 0); // unchanged pixel
    }

    #[test]
    fn zoom_is_clamped_to_the_frame() {
        let (u0, _, u1, _) = zoomed_uv(2.0, (0.0, 0.0));
        assert!((u1 - u0 - 0.5).abs() < 1e-6);
        let (u0, _, u1, _) = zoomed_uv(1.0, (0.9, 0.0));
        assert_eq!((u0, u1), (0.0, 1.0)); // pan clamped at zoom 1
    }
}
