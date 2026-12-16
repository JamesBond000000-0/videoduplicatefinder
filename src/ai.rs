/// DINOv2-small embedding width.
pub const DIMENSIONS: usize = 384;
pub const SIGNATURE_WORDS: usize = DIMENSIONS / 64;
const QUANT_SCALE: f32 = 127.0;

pub const AI_PARTIAL_MIN_CONSISTENT_HITS: usize = 4;
pub const AI_PARTIAL_OFFSET_TOLERANCE_SECONDS: f64 = 30.0;
pub const AI_PARTIAL_MAX_FRAMES_PER_FILE: usize = 400;

/// Quantizes an L2-normalized float vector to int8 (value = round(x*127)).
pub fn quantize_unit_vector(vector: &[f32]) -> Vec<i8> {
    vector
        .iter()
        .map(|&value| {
            ((value * QUANT_SCALE).round_ties_even() as i32).clamp(-127, 127) as i8
        })
        .collect()
}

/// Cosine similarity of two int8-quantized unit vectors, clamped to [-1, 1].
pub fn cosine_similarity(a: &[i8], b: &[i8]) -> f32 {
    let len = a.len().min(b.len());
    let dot: i32 = a[..len]
        .iter()
        .zip(&b[..len])
        .map(|(&x, &y)| x as i32 * y as i32)
        .sum();
    (dot as f32 / (QUANT_SCALE * QUANT_SCALE)).clamp(-1.0, 1.0)
}

/// Sign bitmask: bit i set when component i is negative.
pub fn sign_signature(quantized: &[i8]) -> [u64; SIGNATURE_WORDS] {
    let mut signature = [0u64; SIGNATURE_WORDS];
    for (i, &value) in quantized.iter().take(DIMENSIONS).enumerate() {
        if value < 0 {
            signature[i >> 6] |= 1u64 << (i & 63);
        }
    }
    signature
}

pub fn signature_hamming_distance(a: &[u64], b: &[u64]) -> u32 {
    a.iter()
        .zip(b)
        .map(|(&x, &y)| (x ^ y).count_ones())
        .sum()
}

/// Sign-LSH prefilter bound: vectors with cosine >= threshold differ in at most
/// this many sign bits with overwhelming probability.
pub fn signature_hamming_bound(cosine_threshold: f32) -> u32 {
    let p = (cosine_threshold.clamp(-1.0, 1.0) as f64).acos() / std::f64::consts::PI;
    let expected = DIMENSIONS as f64 * p;
    let sigma = (DIMENSIONS as f64 * p * (1.0 - p)).sqrt();
    (expected + 4.6 * sigma).ceil() as u32
}

/// Dense keyframe embedding timeline; `None` slots are invalid frames (dark or
/// duplicated) that keep the index-to-time mapping intact.
#[derive(Debug, Clone, Default)]
pub struct DenseRecord {
    pub interval_seconds: f64,
    pub frames: Vec<Option<Vec<i8>>>,
}

/// Sampling interval for the dense pass.
pub fn ai_partial_interval_seconds(duration_seconds: f64) -> f64 {
    (duration_seconds / 60.0)
        .clamp(5.0, 15.0)
        .max(duration_seconds / AI_PARTIAL_MAX_FRAMES_PER_FILE as f64)
}

/// Offset-consistent frame matching (VDF `TryMatchDenseFrames`).
/// Returns (mean cosine of consistent hits, offset seconds).
pub fn match_dense_frames(
    source: &DenseRecord,
    clip: &DenseRecord,
    hit_threshold: f32,
) -> Option<(f32, i64)> {
    let source_signatures: Vec<Option<[u64; SIGNATURE_WORDS]>> = source
        .frames
        .iter()
        .map(|frame| frame.as_ref().map(|embedding| sign_signature(embedding)))
        .collect();
    let clip_signatures: Vec<Option<[u64; SIGNATURE_WORDS]>> = clip
        .frames
        .iter()
        .map(|frame| frame.as_ref().map(|embedding| sign_signature(embedding)))
        .collect();
    let hamming_bound = signature_hamming_bound(hit_threshold);

    let mut hits: Vec<(f64, f32)> = Vec::new();
    for (c, clip_frame) in clip.frames.iter().enumerate() {
        let Some(clip_frame) = clip_frame else {
            continue;
        };
        let clip_signature = clip_signatures[c].expect("valid frame has a signature");
        let clip_time = c as f64 * clip.interval_seconds;
        for (s, source_frame) in source.frames.iter().enumerate() {
            let Some(source_frame) = source_frame else {
                continue;
            };
            let source_signature = source_signatures[s].expect("valid frame has a signature");
            if signature_hamming_distance(&clip_signature, &source_signature) > hamming_bound {
                continue;
            }
            let cos = cosine_similarity(clip_frame, source_frame);
            if cos < hit_threshold {
                continue;
            }
            hits.push((s as f64 * source.interval_seconds - clip_time, cos));
        }
    }

    if hits.len() < AI_PARTIAL_MIN_CONSISTENT_HITS {
        return None;
    }
    hits.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let median = hits[hits.len() / 2].0;

    let mut sum = 0f32;
    let mut consistent = 0usize;
    for (offset, cos) in &hits {
        if (offset - median).abs() > AI_PARTIAL_OFFSET_TOLERANCE_SECONDS {
            continue;
        }
        sum += cos;
        consistent += 1;
    }
    if consistent < AI_PARTIAL_MIN_CONSISTENT_HITS {
        return None;
    }
    Some((
        sum / consistent as f32,
        median.max(0.0).round() as i64,
    ))
}

/// Mean embedding cosine over positions where both entries have an embedding
/// and both frames are non-dark; None when fewer than ceil(n/2) positions qualify.
pub fn compute_ai_similarity(
    a: &[Option<Vec<i8>>],
    b: &[Option<Vec<i8>>],
    valid_positions: &[bool],
) -> Option<f32> {
    let n = a.len().min(b.len()).min(valid_positions.len());
    if n == 0 {
        return None;
    }
    let required = n.div_ceil(2).max(1);

    let mut sum = 0f32;
    let mut count = 0usize;
    for i in 0..n {
        if !valid_positions[i] {
            continue;
        }
        if let (Some(embedding_a), Some(embedding_b)) = (&a[i], &b[i]) {
            sum += cosine_similarity(embedding_a, embedding_b);
            count += 1;
        }
    }
    if count < required {
        None
    } else {
        Some(sum / count as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(index: usize) -> Vec<i8> {
        let mut v = vec![0i8; DIMENSIONS];
        v[index] = 127;
        v
    }

    // ---- quantization ----

    #[test]
    fn quantizes_with_round_ties_even() {
        assert_eq!(quantize_unit_vector(&[0.0]), vec![0]);
        assert_eq!(quantize_unit_vector(&[1.0]), vec![127]);
        assert_eq!(quantize_unit_vector(&[-1.0]), vec![-127]);
        assert_eq!(quantize_unit_vector(&[0.5]), vec![64]); // 63.5 -> 64 (even)
        assert_eq!(quantize_unit_vector(&[2.0]), vec![127]); // clamped
        assert_eq!(quantize_unit_vector(&[-2.0]), vec![-127]); // clamped
    }

    // ---- cosine ----

    #[test]
    fn cosine_of_identical_unit_vectors_is_one() {
        let a = unit(0);
        assert!((cosine_similarity(&a, &a) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_of_orthogonal_is_zero() {
        assert_eq!(cosine_similarity(&unit(0), &unit(1)), 0.0);
    }

    #[test]
    fn cosine_of_opposite_is_minus_one() {
        let a = unit(0);
        let b = unit(0).iter().map(|&v| -v).collect::<Vec<_>>();
        assert!((cosine_similarity(&a, &b) + 1.0).abs() < 1e-6);
    }

    #[test]
    fn cosine_is_clamped() {
        let a = vec![127i8; DIMENSIONS];
        assert!(cosine_similarity(&a, &a) <= 1.0);
    }

    // ---- signatures ----

    #[test]
    fn signature_marks_negative_components() {
        let mut v = vec![0i8; DIMENSIONS];
        v[0] = -5;
        v[63] = -1;
        v[64] = -1;
        v[65] = 3;
        let sig = sign_signature(&v);
        assert_eq!(sig[0] & 1, 1, "bit 0");
        assert_eq!((sig[0] >> 63) & 1, 1, "bit 63");
        assert_eq!(sig[1] & 1, 1, "bit 64");
        assert_eq!((sig[1] >> 1) & 1, 0, "bit 65");
        assert_eq!(sig[5], 0);
    }

    #[test]
    fn hamming_distance_counts_differing_bits() {
        assert_eq!(signature_hamming_distance(&[0b1011], &[0b0010]), 2);
    }

    #[test]
    fn hamming_bound_is_tighter_for_higher_thresholds() {
        let high = signature_hamming_bound(0.95);
        let mid = signature_hamming_bound(0.89);
        let low = signature_hamming_bound(0.5);
        assert!(high < mid && mid < low);
        assert!(high > 0);
        assert!(low < DIMENSIONS as u32);
    }

    // ---- dense interval ----

    #[test]
    fn dense_interval_clamps_and_caps() {
        assert_eq!(ai_partial_interval_seconds(60.0), 5.0); // clamp(1, 5..15)
        assert_eq!(ai_partial_interval_seconds(600.0), 10.0); // 600/60 = 10
        assert_eq!(ai_partial_interval_seconds(6000.0), 15.0); // clamped to 15
        assert_eq!(ai_partial_interval_seconds(8000.0), 20.0); // 8000/400 = 20 > 15
    }

    // ---- dense matching ----

    fn record(interval: f64, frames: Vec<Option<Vec<i8>>>) -> DenseRecord {
        DenseRecord {
            interval_seconds: interval,
            frames,
        }
    }

    #[test]
    fn dense_matching_finds_consistent_offset() {
        // Source has frames at 1s intervals; the clip is source[10..15].
        let source_frames: Vec<Option<Vec<i8>>> =
            (0..20).map(|i| Some(unit(i % DIMENSIONS))).collect();
        let source = record(1.0, source_frames.clone());
        let clip = record(1.0, source_frames[10..15].to_vec());

        let (similarity, offset) = match_dense_frames(&source, &clip, 0.89).unwrap();
        assert!((similarity - 1.0).abs() < 1e-6);
        assert_eq!(offset, 10);
    }

    #[test]
    fn dense_matching_requires_min_hits() {
        let source = record(1.0, (0..20).map(|i| Some(unit(i % DIMENSIONS))).collect());
        // Only 3 frames match.
        let clip = record(1.0, (0..3).map(|i| Some(unit((10 + i) % DIMENSIONS))).collect());
        assert_eq!(match_dense_frames(&source, &clip, 0.89), None);
    }

    #[test]
    fn dense_matching_ignores_invalid_slots() {
        let mut source_frames: Vec<Option<Vec<i8>>> =
            (0..20).map(|i| Some(unit(i % DIMENSIONS))).collect();
        source_frames[10] = None; // invalid source slot
        let source = record(1.0, source_frames.clone());

        let mut clip_frames: Vec<Option<Vec<i8>>> = vec![None; 5];
        clip_frames[0] = Some(unit(10 % DIMENSIONS)); // would match the invalid slot
        clip_frames[1] = Some(unit(11 % DIMENSIONS));
        clip_frames[2] = Some(unit(12 % DIMENSIONS));
        clip_frames[3] = Some(unit(13 % DIMENSIONS));
        clip_frames[4] = Some(unit(14 % DIMENSIONS));
        let clip = record(1.0, clip_frames);

        let (similarity, offset) = match_dense_frames(&source, &clip, 0.89).unwrap();
        assert_eq!(offset, 10);
        assert!((similarity - 1.0).abs() < 1e-6);
    }

    #[test]
    fn dense_matching_rejects_inconsistent_offsets() {
        // Four hits, but offsets far apart (each clip frame matches a different source region).
        let source = record(1.0, (0..100).map(|i| Some(unit(i % DIMENSIONS))).collect());
        let clip = record(
            1.0,
            vec![
                Some(unit(0)),
                Some(unit(40)),
                Some(unit(80)),
                Some(unit(99)),
            ],
        );
        assert_eq!(match_dense_frames(&source, &clip, 0.89), None);
    }

    // ---- union similarity ----

    #[test]
    fn ai_similarity_averages_over_valid_positions() {
        let a = vec![Some(unit(0)), Some(unit(1)), Some(unit(2))];
        let b = vec![Some(unit(0)), Some(unit(1)), Some(unit(2))];
        let valid = [true, true, true];
        let similarity = compute_ai_similarity(&a, &b, &valid).unwrap();
        assert!((similarity - 1.0).abs() < 1e-6);
    }

    #[test]
    fn ai_similarity_skips_dark_positions() {
        let a = vec![Some(unit(0)), Some(unit(1))];
        let b = vec![Some(unit(0)), Some(unit(2))];
        // Second position dark -> excluded -> only the identical first counts.
        let similarity = compute_ai_similarity(&a, &b, &[true, false]).unwrap();
        assert!((similarity - 1.0).abs() < 1e-6);
    }

    #[test]
    fn ai_similarity_requires_half_the_positions() {
        let a = vec![Some(unit(0)), Some(unit(1)), None];
        let b = vec![Some(unit(0)), Some(unit(1)), Some(unit(2))];
        assert!(compute_ai_similarity(&a, &b, &[true, true, true]).is_some());

        let a = vec![Some(unit(0)), None, None];
        assert!(compute_ai_similarity(&a, &b, &[true, true, true]).is_none());
    }
}
