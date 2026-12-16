/// Quality score of one copy (0-100), modeled on viddupe: resolution 70%,
/// bitrate 30%. Higher is better.
pub fn quality_score(width: u32, height: u32, bitrate: u64) -> f32 {
    let pixels = width as f32 * height as f32;
    let resolution = (pixels / (3840.0 * 2160.0)).min(1.0);
    let bitrate_score = (bitrate as f32 / 20_000_000.0).min(1.0);
    ((0.7 * resolution + 0.3 * bitrate_score) * 100.0).clamp(0.0, 100.0)
}

/// Index of the best (highest score) copy, first one on ties.
pub fn best_index(scores: &[f32]) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (index, &score) in scores.iter().enumerate() {
        if best.map_or(true, |(_, current)| score > current) {
            best = Some((index, score));
        }
    }
    best.map(|(index, _)| index)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn higher_resolution_wins() {
        let full_hd = quality_score(1920, 1080, 5_000_000);
        let sd = quality_score(640, 480, 5_000_000);
        assert!(full_hd > sd, "{full_hd} vs {sd}");
    }

    #[test]
    fn higher_bitrate_wins_at_same_resolution() {
        let high = quality_score(1280, 720, 8_000_000);
        let low = quality_score(1280, 720, 1_000_000);
        assert!(high > low);
    }

    #[test]
    fn score_is_clamped_to_100() {
        assert!(quality_score(7680, 4320, 100_000_000) <= 100.0);
        assert!(quality_score(0, 0, 0) >= 0.0);
    }

    #[test]
    fn best_index_picks_the_maximum() {
        assert_eq!(best_index(&[10.0, 30.0, 20.0]), Some(1));
        assert_eq!(best_index(&[50.0, 50.0]), Some(0), "first on ties");
        assert_eq!(best_index(&[]), None);
    }
}
