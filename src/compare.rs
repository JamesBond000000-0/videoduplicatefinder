use std::borrow::Cow;

use crate::config::{Config, FingerprintKind, ScaleFilter};
use crate::fingerprint::{
    bit_len, crop_uniform_borders, downscale_gray_with, percentage_difference,
    percentage_difference_masked, resize_region_nearest,
};

/// Per-entry sampled data used by the comparison functions.
#[derive(Debug, Clone, Default)]
pub struct SampleSet {
    /// 32x32 gray frames, one per sampled position.
    pub gray: Vec<Vec<u8>>,
    /// 64-bit pHashes, one per sampled position.
    pub phashes: Vec<u64>,
}

/// Duration prefilter: true when the durations are close enough to compare.
pub fn duration_matches(a: f64, b: f64, config: &Config) -> bool {
    let allowed = config
        .duration_tolerance_seconds(a)
        .min(config.duration_tolerance_seconds(b));
    (a - b).abs() <= allowed
}

/// Grayscale comparison (VDF `TryCompareGrayVideos`).
/// Returns the mean difference when the pair is a duplicate.
///
/// With [`Config::crop_borders`] each frame is first cropped to its uniform
/// border and resampled back to the comparison side. The pHash comparison is
/// not affected: it reads hashes cached at scan time.
pub fn compare_gray(a: &[Vec<u8>], b: &[Vec<u8>], config: &Config) -> Option<f32> {
    assert_eq!(a.len(), b.len(), "sample count mismatch");
    if a.is_empty() {
        return None;
    }
    let side = config.effective_comparison_side();
    let difference_limit = (1.0 - config.percent / 100.0) * a.len() as f32;
    let mut diff_sum = 0.0f32;
    for (frame_a, frame_b) in a.iter().zip(b) {
        let frame_a = comparison_frame(frame_a, side, config);
        let frame_b = comparison_frame(frame_b, side, config);
        diff_sum += if config.ignore_black_pixels || config.ignore_white_pixels {
            percentage_difference_masked(
                &frame_a,
                &frame_b,
                config.ignore_black_pixels,
                config.ignore_white_pixels,
            )
        } else {
            percentage_difference(&frame_a, &frame_b)
        };
        if diff_sum > difference_limit {
            return None; // already exceeding the tolerated difference
        }
    }
    let difference = diff_sum / a.len() as f32;
    if difference.is_nan() { None } else { Some(difference) }
}

/// Pixel spread a border row/column may have and still count as uniform.
const CROP_TOLERANCE: u8 = 8;

/// Frame prepared for the grayscale comparison: with [`Config::crop_borders`]
/// the uniform borders are cropped and the kept region is nearest-resampled to
/// `side`; otherwise the frame is downscaled with the configured filter.
fn comparison_frame<'a>(frame: &'a [u8], side: usize, config: &Config) -> Cow<'a, [u8]> {
    let from = (frame.len() as f64).sqrt() as usize;
    if config.crop_borders && from > 0 && from * from == frame.len() {
        let rect = crop_uniform_borders(frame, from, CROP_TOLERANCE);
        if rect != (0, 0, from, from) {
            return Cow::Owned(resize_region_nearest(frame, from, rect, side));
        }
    }
    downscale_to(frame, side, config.scale_filter)
}

/// Downsamples a square gray frame to `side` when it is larger; frames of
/// another size are compared as they are.
fn downscale_to(frame: &[u8], side: usize, filter: ScaleFilter) -> Cow<'_, [u8]> {
    let from = (frame.len() as f64).sqrt() as usize;
    if from * from == frame.len() && from > side && from % side == 0 {
        Cow::Owned(downscale_gray_with(frame, from, side, filter))
    } else {
        Cow::Borrowed(frame)
    }
}

/// Maximum Hamming distance between two 64-bit hashes that still counts as a
/// matching sample at the configured similarity threshold.
pub fn max_hash_bits(config: &Config) -> u32 {
    ((1.0 - config.percent as f64 / 100.0) * 64.0).floor() as u32
}

/// Hamming distance between two word sequences, counting only the first
/// `bit_len` bits.
fn word_distance(a: &[u64], b: &[u64], bit_len: u32) -> u32 {
    let mut distance = 0u32;
    let mut remaining = bit_len;
    for (x, y) in a.iter().zip(b) {
        if remaining == 0 {
            break;
        }
        let mut xor = x ^ y;
        if remaining < 64 {
            xor &= (1u64 << remaining) - 1;
        }
        distance += xor.count_ones();
        remaining = remaining.saturating_sub(64);
    }
    distance
}

/// Variable-bit-length hash comparison with the quorum of [`compare_phash`]:
/// a sample matches when its Hamming distance is at most
/// `floor((1 - percent/100) * bit_len)`. Returns the mean dissimilarity.
pub fn compare_words(
    a: &[Vec<u64>],
    b: &[Vec<u64>],
    bit_len: u32,
    config: &Config,
) -> Option<f32> {
    let sample_count = a.len().min(b.len());
    if sample_count == 0 || bit_len == 0 {
        return None;
    }
    let required_matches = config.required_phash_matches(sample_count);
    let max_bits = ((1.0 - config.percent as f64 / 100.0) * bit_len as f64).floor() as u32;

    let mut matches = 0usize;
    let mut diff_sum = 0.0f32;
    for j in 0..sample_count {
        let distance = word_distance(&a[j], &b[j], bit_len);
        let similarity = 1.0 - distance as f32 / bit_len as f32;
        diff_sum += 1.0 - similarity;
        if distance <= max_bits {
            matches += 1;
        } else if matches + (sample_count - j - 1) < required_matches {
            return None; // quorum unreachable
        }
    }
    if matches < required_matches {
        return None;
    }
    let difference = diff_sum / sample_count as f32;
    if difference.is_nan() { None } else { Some(difference) }
}

/// pHash comparison with quorum (VDF `TryComparePHashes`).
/// Returns the mean dissimilarity when the pair is a duplicate.
pub fn compare_phash(a: &[u64], b: &[u64], config: &Config) -> Option<f32> {
    let sample_count = a.len().min(b.len());
    if sample_count == 0 {
        return None;
    }
    let required_matches = config.required_phash_matches(sample_count);
    let max_bits = max_hash_bits(config);

    let mut matches = 0usize;
    let mut diff_sum = 0.0f32;
    for j in 0..sample_count {
        let distance = (a[j] ^ b[j]).count_ones();
        let similarity = 1.0 - distance as f32 / 64.0;
        diff_sum += 1.0 - similarity;
        if distance <= max_bits {
            matches += 1;
        } else if matches + (sample_count - j - 1) < required_matches {
            return None; // quorum unreachable
        }
    }
    if matches < required_matches {
        return None;
    }
    let difference = diff_sum / sample_count as f32;
    if difference.is_nan() { None } else { Some(difference) }
}

/// Per-position hashes of a sample set under the selected fingerprint kind.
pub fn derived_hashes(set: &SampleSet, kind: FingerprintKind) -> Vec<u64> {
    if kind == FingerprintKind::PHash {
        return set.phashes.clone();
    }
    set.gray
        .iter()
        .enumerate()
        .map(|(i, frame)| {
            crate::fingerprint::hash_for(kind, frame, set.phashes.get(i).copied().unwrap_or(0))
        })
        .collect()
}

/// Per-position hash word sequences of a sample set under a bit-producing
/// fingerprint kind (`AHash`/`DHash`/`WHash`).
pub fn derived_hash_words(
    set: &SampleSet,
    kind: FingerprintKind,
    side: usize,
) -> Vec<Vec<u64>> {
    set.gray
        .iter()
        .map(|frame| crate::fingerprint::hash_words(frame, kind, side))
        .collect()
}

/// Pair verdict: dispatches to grayscale, pHash or combined mode.
pub fn compare(a: &SampleSet, b: &SampleSet, config: &Config) -> Option<f32> {
    if !orientation_search_enabled(config) {
        return compare_direction(a, b, config);
    }
    let orientations = orientations(a, config);
    best_direction(&orientations, b, config).map(|(difference, _)| difference)
}

/// Like [`compare`], but when SSIM confirmation is enabled the SSIM is
/// evaluated on the frame pair of the winning orientation.
pub fn compare_with_confirmation(a: &SampleSet, b: &SampleSet, config: &Config) -> Option<f32> {
    if !orientation_search_enabled(config) {
        let difference = compare_direction(a, b, config)?;
        return confirm_ssim(a, b, difference, config);
    }
    let orientations = orientations(a, config);
    let (difference, winning) = best_direction(&orientations, b, config)?;
    confirm_ssim(&orientations[winning], b, difference, config)
}

fn confirm_ssim(a: &SampleSet, b: &SampleSet, difference: f32, config: &Config) -> Option<f32> {
    if config.use_ssim_confirmation && mean_ssim(&a.gray, &b.gray) < config.ssim_threshold {
        None
    } else {
        Some(difference)
    }
}

fn orientation_search_enabled(config: &Config) -> bool {
    config.compare_rotated || config.compare_horizontally_flipped
}

/// Every orientation of `a` the comparator tries: the identity, the configured
/// quarter turns and, when enabled, their horizontal mirrors. Rotated frames
/// get a pHash recomputed from the rotated gray (hash bits are never rotated).
fn orientations(set: &SampleSet, config: &Config) -> Vec<SampleSet> {
    use crate::fingerprint::{flip_gray, phash, rotate_gray, GRAY_SIDE};

    let turn_count: u8 = if config.compare_rotated { 4 } else { 1 };
    let mirror_count: usize = if config.compare_horizontally_flipped { 2 } else { 1 };
    // Only the grayscale and pHash modes read `phashes` from a SampleSet.
    let needs_phashes = matches!(
        config.fingerprint,
        FingerprintKind::Gray | FingerprintKind::PHash
    );
    let mut result: Vec<SampleSet> = Vec::with_capacity(turn_count as usize * mirror_count);
    for turn in 0..turn_count {
        for mirror in 0..mirror_count {
            let gray: Vec<Vec<u8>> = set
                .gray
                .iter()
                .map(|frame| {
                    let rotated = rotate_gray(frame, GRAY_SIDE, turn);
                    if mirror == 0 {
                        rotated
                    } else {
                        flip_gray(&rotated, GRAY_SIDE)
                    }
                })
                .collect();
            let phashes = if needs_phashes {
                gray.iter().map(|frame| phash(frame)).collect()
            } else {
                Vec::new()
            };
            let candidate = SampleSet { gray, phashes };
            // Symmetric frames repeat the same orientation: compare it once.
            let duplicate = result.iter().any(|existing| {
                existing.gray == candidate.gray && existing.phashes == candidate.phashes
            });
            if !duplicate {
                result.push(candidate);
            }
        }
    }
    result
}

/// Minimum difference over all orientations, with the index that produced it.
fn best_direction(
    orientations: &[SampleSet],
    b: &SampleSet,
    config: &Config,
) -> Option<(f32, usize)> {
    let mut best: Option<(f32, usize)> = None;
    for (index, oriented) in orientations.iter().enumerate() {
        let Some(difference) = compare_direction(oriented, b, config) else {
            continue;
        };
        if best.is_none_or(|(current, _)| difference < current) {
            best = Some((difference, index));
        }
    }
    best
}

/// Mean SSIM over paired frames (0..1).
pub fn mean_ssim(a: &[Vec<u8>], b: &[Vec<u8>]) -> f32 {
    use crate::fingerprint::{ssim, GRAY_SIDE};

    assert_eq!(a.len(), b.len(), "sample count mismatch");
    if a.is_empty() {
        return 0.0;
    }
    let total: f32 = a
        .iter()
        .zip(b)
        .map(|(frame_a, frame_b)| ssim(frame_a, frame_b, GRAY_SIDE, GRAY_SIDE))
        .sum();
    total / a.len() as f32
}

fn compare_direction(a: &SampleSet, b: &SampleSet, config: &Config) -> Option<f32> {
    // A non-Gray fingerprint wins over the legacy pHash flags. PDQ pairs are
    // grouped by the PDQ pipeline, so the pair comparator never handles them.
    if config.fingerprint != FingerprintKind::Gray {
        return match config.fingerprint {
            FingerprintKind::PDQ => None,
            FingerprintKind::PHash => compare_phash(&a.phashes, &b.phashes, config),
            kind => {
                let side = config.effective_hash_side();
                compare_words(
                    &derived_hash_words(a, kind, side),
                    &derived_hash_words(b, kind, side),
                    bit_len(side),
                    config,
                )
            }
        };
    }
    if config.combine_grayscale_and_phash {
        let gray = compare_gray(&a.gray, &b.gray, config);
        let phash = compare_phash(&a.phashes, &b.phashes, config);
        match (gray, phash) {
            (Some(g), Some(p)) => Some(g.min(p)),
            (Some(g), None) => Some(g),
            (None, Some(p)) => Some(p),
            (None, None) => None,
        }
    } else if config.use_phashing {
        compare_phash(&a.phashes, &b.phashes, config)
    } else {
        compare_gray(&a.gray, &b.gray, config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(value: u8) -> Vec<u8> {
        vec![value; crate::fingerprint::GRAY_LEN]
    }

    // ---- duration prefilter ----

    #[test]
    fn duration_within_tolerance_matches() {
        let config = Config::default(); // 20%
        assert!(duration_matches(10.0, 11.0, &config));
        assert!(duration_matches(10.0, 12.0, &config));
        assert!(!duration_matches(10.0, 12.5, &config));
        // Tolerance = min of both sides' tolerance.
        assert!(duration_matches(1.0, 1.2, &config));
        assert!(!duration_matches(1.0, 1.3, &config));
    }

    // ---- grayscale comparison ----

    #[test]
    fn identical_frames_match_with_zero_difference() {
        let config = Config::default();
        let a = vec![frame(128)];
        let b = vec![frame(128)];
        assert_eq!(compare_gray(&a, &b, &config), Some(0.0));
    }

    #[test]
    fn very_different_frames_do_not_match() {
        let config = Config::default();
        let a = vec![frame(0)];
        let b = vec![frame(255)];
        assert_eq!(compare_gray(&a, &b, &config), None);
    }

    #[test]
    fn slightly_different_frames_match() {
        let config = Config::default();
        let a = vec![frame(128)];
        let b = vec![frame(130)];
        let difference = compare_gray(&a, &b, &config).unwrap();
        assert!(difference < 0.01, "difference {difference}");
    }

    #[test]
    fn grayscale_threshold_is_a_mean_over_positions() {
        // One position identical, one maximally different: mean ~0.498 > 0.04 -> no match.
        let config = Config::default();
        let a = vec![frame(0), frame(0)];
        let b = vec![frame(0), frame(255)];
        assert_eq!(compare_gray(&a, &b, &config), None);
    }

    #[test]
    fn crop_borders_recovers_the_inner_pattern() {
        use crate::fingerprint::{GRAY_LEN, GRAY_SIDE};

        // A 200-gray square inside an 8-pixel black border vs. a full 200 frame.
        let mut framed = vec![0u8; GRAY_LEN];
        for y in 8..GRAY_SIDE - 8 {
            for x in 8..GRAY_SIDE - 8 {
                framed[y * GRAY_SIDE + x] = 200;
            }
        }
        let full = frame(200);
        assert_eq!(compare_gray(&[framed.clone()], &[full.clone()], &Config::default()), None);
        let cropped = Config { crop_borders: true, ..Config::default() };
        assert_eq!(compare_gray(&[framed], &[full], &cropped), Some(0.0));
    }

    // ---- pHash comparison (ported from VDF PHashQuorumTests) ----

    #[test]
    fn phash_uses_all_samples_not_just_the_first() {
        let config = Config {
            use_phashing: true,
            percent: 90.0,
            phash_required_matching_sample_ratio: 1.0,
            ..Config::default()
        };
        let a = [0u64, 0];
        let b = [0u64, u64::MAX];
        assert_eq!(compare_phash(&a, &b, &config), None);
    }

    #[test]
    fn phash_quorum_catches_pairs_the_first_sample_misses() {
        let config = Config {
            use_phashing: true,
            percent: 90.0,
            ..Config::default() // ratio 0.6 -> ceil(4*0.6)=3 of 4
        };
        let a = [u64::MAX, 7, 7, 7];
        let b = [0u64, 7, 7, 7];
        let difference = compare_phash(&a, &b, &config).unwrap();
        assert_eq!(difference, 0.25);
    }

    #[test]
    fn phash_required_sample_ratio_is_honored() {
        let mut config = Config {
            use_phashing: true,
            percent: 75.0,
            ..Config::default()
        };
        let a = [0u64; 5];
        let b = [0u64, 0, 0xFFFFF, 0xFFFFF, 0xFFFFF];
        assert_eq!(compare_phash(&a, &b, &config), None);

        config.phash_required_matching_sample_ratio = 0.4;
        assert!(compare_phash(&a, &b, &config).is_some());
    }

    #[test]
    fn phash_difference_is_averaged_over_all_samples() {
        let config = Config {
            use_phashing: true,
            percent: 75.0,
            phash_required_matching_sample_ratio: 1.0,
            ..Config::default()
        };
        let a = [0u64, 0];
        let b = [0u64, 0xFFFF];
        let difference = compare_phash(&a, &b, &config).unwrap();
        assert!((0.124..=0.126).contains(&difference), "difference {difference}");
    }

    #[test]
    fn phash_full_and_partial_match_differences_are_comparable() {
        let config = Config {
            use_phashing: true,
            percent: 90.0,
            ..Config::default()
        };
        const SIX_BITS: u64 = 0x3F;
        let full = [0u64; 4];
        let full_near = [SIX_BITS; 4];
        let full_diff = compare_phash(&full, &full_near, &config).unwrap();

        let partial = [u64::MAX, 0, 0, 0];
        let partial_diff = compare_phash(&partial, &full, &config).unwrap();
        assert!(
            full_diff < partial_diff,
            "full {full_diff} must be lower than partial {partial_diff}"
        );
    }

    // ---- dispatch ----

    #[test]
    fn combined_mode_accepts_either_algorithm() {
        let config = Config {
            combine_grayscale_and_phash: true,
            ..Config::default()
        };
        // Frames far apart (gray fails) but identical hashes (pHash passes).
        let a = SampleSet {
            gray: vec![frame(0)],
            phashes: vec![7],
        };
        let b = SampleSet {
            gray: vec![frame(255)],
            phashes: vec![7],
        };
        assert!(compare(&a, &b, &config).is_some());

        // Gray passes, pHash fails.
        let a = SampleSet {
            gray: vec![frame(128)],
            phashes: vec![0],
        };
        let b = SampleSet {
            gray: vec![frame(128)],
            phashes: vec![u64::MAX],
        };
        assert!(compare(&a, &b, &config).is_some());
    }

    #[test]
    fn fingerprint_kind_selects_the_comparison() {
        let a = SampleSet { gray: vec![frame(128)], phashes: vec![0] };
        let b = SampleSet { gray: vec![frame(128)], phashes: vec![u64::MAX] };
        // pHash disagrees, gray agrees: the selected kind decides.
        assert_eq!(compare(&a, &b, &Config { fingerprint: FingerprintKind::PHash, ..Config::default() }), None);
        assert!(compare(&a, &b, &Config { fingerprint: FingerprintKind::Gray, ..Config::default() }).is_some());
    }

    #[test]
    fn pdq_kind_is_not_handled_by_the_pair_comparator() {
        let a = SampleSet { gray: vec![frame(1)], phashes: vec![1] };
        let config = Config { fingerprint: FingerprintKind::PDQ, ..Config::default() };
        assert_eq!(compare(&a, &a, &config), None);
    }

    #[test]
    fn ahash_mode_compares_ahash_not_phash() {
        let img = vec![128u8; crate::fingerprint::GRAY_LEN];
        let a = SampleSet { gray: vec![img.clone()], phashes: vec![0] };
        let b = SampleSet { gray: vec![img], phashes: vec![u64::MAX] };
        let config = Config { fingerprint: FingerprintKind::AHash, ..Config::default() };
        assert_eq!(compare(&a, &b, &config), Some(0.0));
    }

    #[test]
    fn default_mode_uses_grayscale_only() {
        let config = Config::default();
        let a = SampleSet {
            gray: vec![frame(0)],
            phashes: vec![7],
        };
        let b = SampleSet {
            gray: vec![frame(255)],
            phashes: vec![7],
        };
        assert_eq!(compare(&a, &b, &config), None);
    }

    #[test]
    fn mean_ssim_identical_frames_is_one() {
        let a = vec![frame(128), frame(0)];
        assert!((mean_ssim(&a, &a) - 1.0).abs() < 1e-5);
    }

    #[test]
    fn mean_ssim_different_frames_is_low() {
        assert!(mean_ssim(&[frame(0)], &[frame(255)]) < 0.01);
    }

    #[test]
    fn mean_ssim_averages_over_positions() {
        let a = vec![frame(0), frame(0)];
        let b = vec![frame(0), frame(255)];
        let value = mean_ssim(&a, &b);
        assert!(value > 0.4 && value < 0.6, "got {value}");
    }

    #[test]
    fn flip_mode_matches_mirrored_frames() {
        use crate::fingerprint::{flip_gray, phash, GRAY_LEN, GRAY_SIDE};

        let mut img = vec![0u8; GRAY_LEN];
        for y in 0..GRAY_SIDE {
            for x in GRAY_SIDE / 2..GRAY_SIDE {
                img[y * GRAY_SIDE + x] = 200;
            }
        }
        let mirrored = flip_gray(&img, GRAY_SIDE);
        let a = SampleSet {
            phashes: vec![phash(&img)],
            gray: vec![img],
        };
        let b = SampleSet {
            phashes: vec![phash(&mirrored)],
            gray: vec![mirrored],
        };

        assert_eq!(compare(&a, &b, &Config::default()), None);
        let flipped_config = Config {
            compare_horizontally_flipped: true,
            ..Config::default()
        };
        assert_eq!(compare(&a, &b, &flipped_config), Some(0.0));
    }

    #[test]
    fn rotated_frames_match_only_when_the_option_is_on() {
        use crate::fingerprint::{phash, rotate_gray};

        let img: Vec<u8> = (0..1024).map(|i| ((i * 13) % 251) as u8).collect();
        let rotated = rotate_gray(&img, 32, 1);
        let a = SampleSet {
            phashes: vec![phash(&img)],
            gray: vec![img],
        };
        let b = SampleSet {
            phashes: vec![phash(&rotated)],
            gray: vec![rotated],
        };

        assert_eq!(compare_with_confirmation(&a, &b, &Config::default()), None);
        let config = Config {
            compare_rotated: true,
            ..Config::default()
        };
        assert!(compare_with_confirmation(&a, &b, &config).is_some());
    }

    // ---- variable bit length / tolerance presets ----

    #[test]
    fn compare_words_honors_the_bit_length() {
        // One 128-bit hash: 8 bits differ -> similarity 120/128 = 0.9375.
        let a = vec![vec![0u64, 0u64]];
        let b = vec![vec![0xFFu64, 0u64]];
        let config = Config { percent: 90.0, phash_required_matching_sample_ratio: 1.0, ..Config::default() };
        let difference = compare_words(&a, &b, 128, &config).unwrap();
        assert!((difference - 8.0 / 128.0).abs() < 1e-6);
    }

    #[test]
    fn compare_words_at_64_bits_matches_compare_phash() {
        let config = Config { percent: 90.0, ..Config::default() };
        let a = [0u64, 7, u64::MAX, 0x0F];
        let b = [0u64, 0x3F ^ 7, u64::MAX, 0x0F ^ 0xFF];
        let words = |hashes: &[u64]| hashes.iter().map(|&hash| vec![hash]).collect::<Vec<_>>();
        assert_eq!(
            compare_words(&words(&a), &words(&b), 64, &config),
            compare_phash(&a, &b, &config)
        );
    }

    #[test]
    fn preset_values_apply_once() {
        use crate::config::TolerancePreset;

        let mut config = Config::default();
        TolerancePreset::Strict.apply(&mut config);
        assert_eq!(config.percent, 98.0);
        assert!(config.use_ssim_confirmation);
        TolerancePreset::Loose.apply(&mut config);
        assert_eq!(config.percent, 90.0);
        assert!(!config.use_ssim_confirmation);
    }

    #[test]
    fn ssim_is_confirmed_on_the_matching_orientation() {
        use crate::fingerprint::{phash, rotate_gray};

        // A rotated copy passes the hash compare but has low unrotated SSIM.
        let img: Vec<u8> = (0..1024).map(|i| ((i * 29) % 251) as u8).collect();
        let rotated = rotate_gray(&img, 32, 1);
        let a = SampleSet {
            phashes: vec![phash(&img)],
            gray: vec![img],
        };
        let b = SampleSet {
            phashes: vec![phash(&rotated)],
            gray: vec![rotated],
        };
        let config = Config {
            compare_rotated: true,
            use_ssim_confirmation: true,
            ssim_threshold: 0.9,
            ..Config::default()
        };
        assert!(
            compare_with_confirmation(&a, &b, &config).is_some(),
            "SSIM must be evaluated on the winning orientation"
        );
    }
}
