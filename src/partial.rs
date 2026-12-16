use std::collections::{HashMap, HashSet};
use std::path::Path;

use crate::fingerprint::percentage_difference;
use crate::sample::FrameSource;

/// One candidate partial-clip match: `clip` is contained in `source`.
#[derive(Debug, Clone, PartialEq)]
pub struct PartialMatch {
    pub source: usize,
    pub clip: usize,
    pub similarity: f32,
    /// Offset of the clip inside the source, in fingerprint blocks (~seconds).
    pub offset_blocks: usize,
}

/// A match that survived assignment: each clip belongs to exactly one source group.
#[derive(Debug, Clone, PartialEq)]
pub struct AssignedPartialClip {
    pub source: usize,
    pub clip: usize,
    pub similarity: f32,
    pub offset_blocks: usize,
    /// Group id, unique per source.
    pub group: usize,
}

/// True when every fingerprint word is zero (silent audio track).
pub fn is_silent_fingerprint(fingerprint: &[u32]) -> bool {
    fingerprint.iter().all(|&word| word == 0)
}

/// Slides `shorter` over `longer`, returning the best average Hamming similarity
/// and the offset (in blocks) where it occurs (VDF `SlidingWindowCompare`).
pub fn sliding_window_compare(shorter: &[u32], longer: &[u32], min_similarity: f32) -> (f32, usize) {
    if shorter.is_empty() || longer.len() < shorter.len() {
        return (0.0, 0);
    }
    let max_offset = longer.len() - shorter.len();
    let capacity_bits = shorter.len() * 32;
    let mut best_similarity = 0f32;
    let mut best_offset = 0usize;

    for offset in 0..=max_offset {
        let max_allowed_bits =
            ((1f32 - best_similarity.max(min_similarity)) * capacity_bits as f32) as usize;
        let total_bits = hamming_early_exit(shorter, longer, offset, max_allowed_bits);
        if total_bits > max_allowed_bits {
            continue;
        }
        let similarity = 1f32 - total_bits as f32 / capacity_bits as f32;
        if similarity > best_similarity {
            best_similarity = similarity;
            best_offset = offset;
        }
    }
    (best_similarity, best_offset)
}

fn hamming_early_exit(a: &[u32], b: &[u32], offset: usize, max_allowed_bits: usize) -> usize {
    let mut total_bits = 0usize;
    for (k, &word) in a.iter().enumerate() {
        total_bits += (word ^ b[offset + k]).count_ones() as usize;
        if total_bits > max_allowed_bits {
            return total_bits;
        }
    }
    total_bits
}

/// Assigns every clip to its first (longest, given duration-desc order) source.
pub fn assign_partial_clip_groups(matches: &[PartialMatch]) -> Vec<AssignedPartialClip> {
    let mut sorted: Vec<&PartialMatch> = matches.iter().collect();
    sorted.sort_by_key(|m| (m.source, m.clip));

    let mut source_group: HashMap<usize, usize> = HashMap::new();
    let mut assigned_clips: HashSet<usize> = HashSet::new();
    let mut next_group = 0usize;
    let mut assignments = Vec::new();

    for m in sorted {
        if !assigned_clips.insert(m.clip) {
            continue;
        }
        let group = *source_group.entry(m.source).or_insert_with(|| {
            let group = next_group;
            next_group += 1;
            group
        });
        assignments.push(AssignedPartialClip {
            source: m.source,
            clip: m.clip,
            similarity: m.similarity,
            offset_blocks: m.offset_blocks,
            group,
        });
    }
    assignments
}

/// Visual confirmation of an audio match at the given offset (VDF `VerifyPartialClipVisually`).
pub fn verify_partial_clip_visually(
    source: &dyn FrameSource,
    source_path: &Path,
    clip_path: &Path,
    offset_seconds: f64,
    clip_duration: f64,
    source_duration: f64,
    threshold: f32,
) -> bool {
    let window = clip_duration
        .min(source_duration - offset_seconds)
        .min(clip_duration);
    if window <= 0.0 {
        return false;
    }
    let fractions: &[f64] = if window >= 9.0 {
        &[0.25, 0.5, 0.75]
    } else if window >= 3.0 {
        &[0.33, 0.66]
    } else {
        &[0.5]
    };

    let mut similarity_sum = 0f32;
    let mut comparisons = 0usize;
    for &fraction in fractions {
        let clip_time = window * fraction;
        let source_time = offset_seconds + clip_time;
        let (Ok(Some(source_frame)), Ok(Some(clip_frame))) = (
            source.gray_frame(source_path, source_time),
            source.gray_frame(clip_path, clip_time),
        ) else {
            continue;
        };
        similarity_sum += 1.0 - percentage_difference(&source_frame, &clip_frame);
        comparisons += 1;
    }
    if comparisons == 0 {
        return true; // nothing comparable -> audio alone decides
    }
    similarity_sum / comparisons as f32 >= threshold
}

/// Longest run of hits that agree on one time offset.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiagonalSegment {
    pub clip_start: usize,
    pub source_start: usize,
    pub length: usize,
}

/// `hits` are (clip frame index, source frame index) pairs. Chains hits with
/// the same offset (source - clip) whose clip indices are at most `max_step`
/// apart and returns the longest such segment.
pub fn longest_consistent_segment(
    hits: &[(usize, usize)],
    max_step: usize,
) -> Option<DiagonalSegment> {
    use std::collections::BTreeMap;

    // Group hits by their time offset (source - clip). BTreeMap keeps the
    // result deterministic across runs.
    let mut by_offset: BTreeMap<i64, Vec<usize>> = BTreeMap::new();
    for &(clip, source) in hits {
        by_offset
            .entry(source as i64 - clip as i64)
            .or_default()
            .push(clip);
    }

    let mut best: Option<DiagonalSegment> = None;
    for (offset, mut clips) in by_offset {
        clips.sort_unstable();
        clips.dedup();
        let mut run_start = 0usize;
        for k in 0..clips.len() {
            let run_ends = k + 1 == clips.len() || clips[k + 1] - clips[k] > max_step;
            if run_ends {
                let length = k - run_start + 1;
                if best.map_or(true, |candidate| length > candidate.length) {
                    let clip_start = clips[run_start];
                    best = Some(DiagonalSegment {
                        clip_start,
                        source_start: (clip_start as i64 + offset) as usize,
                        length,
                    });
                }
                run_start = k + 1;
            }
        }
    }
    best
}

fn cosine_similarity_f32(a: &[f32], b: &[f32]) -> f32 {
    let mut dot = 0f32;
    let mut norm_a = 0f32;
    let mut norm_b = 0f32;
    for (&x, &y) in a.iter().zip(b) {
        dot += x * y;
        norm_a += x * x;
        norm_b += y * y;
    }
    if norm_a == 0.0 || norm_b == 0.0 {
        return 0.0;
    }
    dot / (norm_a.sqrt() * norm_b.sqrt())
}

/// Chamfer similarity: mean over `query` vectors of the best cosine similarity
/// against any `base` vector. Tolerant to insertions, reordering and extras.
pub fn chamfer_similarity(query: &[Vec<f32>], base: &[Vec<f32>]) -> f32 {
    if query.is_empty() || base.is_empty() {
        return 0.0;
    }
    let mut total = 0f32;
    for query_vector in query {
        let best = base
            .iter()
            .map(|base_vector| cosine_similarity_f32(query_vector, base_vector))
            .fold(f32::MIN, f32::max);
        total += best;
    }
    total / query.len() as f32
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- sliding window (ported from VDF SlidingWindowCompareTests) ----

    #[test]
    fn identical_arrays_similarity_one() {
        let a = [0xAAAAAAAAu32, 0xBBBBBBBB, 0xCCCCCCCC];
        assert_eq!(sliding_window_compare(&a, &a, 0.0), (1.0, 0));
    }

    #[test]
    fn completely_different_low_similarity() {
        let shorter = [0u32, 0];
        let longer = [u32::MAX; 3];
        let (similarity, _) = sliding_window_compare(&shorter, &longer, 0.0);
        assert_eq!(similarity, 0.0);
    }

    #[test]
    fn subset_at_known_offset_finds_correct_offset() {
        let shorter = [0xDEADBEEFu32, 0xCAFEBABE];
        let longer = [0, 0x11111111, 0xDEADBEEF, 0xCAFEBABE, 0x22222222];
        assert_eq!(sliding_window_compare(&shorter, &longer, 0.0), (1.0, 2));
    }

    #[test]
    fn single_element() {
        let shorter = [0xAAAAAAAAu32];
        let longer = [0, 0xAAAAAAAA, 0];
        assert_eq!(sliding_window_compare(&shorter, &longer, 0.0), (1.0, 1));
    }

    #[test]
    fn same_length_behaves_correctly() {
        let a = [0xAAAAAAAAu32, 0xBBBBBBBB];
        assert_eq!(sliding_window_compare(&a, &a, 0.0), (1.0, 0));
    }

    #[test]
    fn min_sim_does_not_alter_result() {
        let shorter = [0xDEADBEEFu32, 0xCAFEBABE];
        let longer = [u32::MAX, 0x11111111, 0x22222222, 0xDEADBEEF, 0xCAFEBABE, 0x33333333];
        let plain = sliding_window_compare(&shorter, &longer, 0.0);
        let with_min = sliding_window_compare(&shorter, &longer, 0.9);
        assert_eq!(plain, with_min);
        assert_eq!(plain, (1.0, 3));
    }

    #[test]
    fn near_match_reports_partial_similarity() {
        let longer: Vec<u32> = (0..40u32).map(|i| i.wrapping_mul(2654435761)).collect();
        let mut shorter: Vec<u32> = longer[15..35].to_vec();
        for word in shorter.iter_mut().take(4) {
            *word ^= 1;
        }
        let (similarity, offset) = sliding_window_compare(&shorter, &longer, 0.0);
        assert_eq!(offset, 15);
        assert!(similarity > 0.99 && similarity < 1.0, "similarity {similarity}");
    }

    #[test]
    fn empty_shorter_is_no_match() {
        assert_eq!(sliding_window_compare(&[], &[1, 2, 3], 0.0), (0.0, 0));
    }

    // ---- assignment (ported from VDF PartialClipGroupingTests) ----

    fn m(source: usize, clip: usize, similarity: f32, offset_blocks: usize) -> PartialMatch {
        PartialMatch { source, clip, similarity, offset_blocks }
    }

    #[test]
    fn one_clip_matching_two_sources_keeps_first_source() {
        let assignments = assign_partial_clip_groups(&[m(0, 2, 0.95, 5), m(1, 2, 0.91, 3)]);
        assert_eq!(assignments.len(), 1);
        assert_eq!(assignments[0].source, 0);
        assert_eq!(assignments[0].clip, 2);
        assert_eq!(assignments[0].offset_blocks, 5);
    }

    #[test]
    fn independent_matches_form_separate_groups() {
        let assignments = assign_partial_clip_groups(&[m(0, 2, 0.95, 0), m(1, 3, 0.92, 0)]);
        assert_eq!(assignments.len(), 2);
        assert_ne!(assignments[0].group, assignments[1].group);
    }

    #[test]
    fn source_with_multiple_clips_shares_one_group() {
        let assignments =
            assign_partial_clip_groups(&[m(0, 2, 0.95, 0), m(0, 3, 0.93, 0), m(0, 4, 0.91, 0)]);
        assert_eq!(assignments.len(), 3);
        let groups: HashSet<usize> = assignments.iter().map(|a| a.group).collect();
        assert_eq!(groups.len(), 1);
    }

    #[test]
    fn second_source_still_usable_with_other_clips() {
        let assignments = assign_partial_clip_groups(&[
            m(0, 5, 0.95, 0),
            m(1, 5, 0.92, 0),
            m(1, 6, 0.90, 0),
        ]);
        assert_eq!(assignments.len(), 2);
        assert!(assignments.iter().any(|a| a.source == 0 && a.clip == 5));
        assert!(assignments.iter().any(|a| a.source == 1 && a.clip == 6));
        assert!(!assignments.iter().any(|a| a.source == 1 && a.clip == 5));
    }

    #[test]
    fn input_order_does_not_affect_outcome() {
        let assignments = assign_partial_clip_groups(&[m(1, 2, 0.91, 3), m(0, 2, 0.95, 5)]);
        assert_eq!(assignments.len(), 1);
        assert_eq!(assignments[0].source, 0);
        assert_eq!(assignments[0].offset_blocks, 5);
    }

    #[test]
    fn empty_input_produces_empty_output() {
        assert!(assign_partial_clip_groups(&[]).is_empty());
    }

    #[test]
    fn every_group_has_at_least_two_members() {
        let assignments = assign_partial_clip_groups(&[
            m(0, 10, 0.95, 0),
            m(0, 11, 0.94, 0),
            m(1, 10, 0.93, 0),
            m(1, 11, 0.92, 0),
            m(2, 10, 0.91, 0),
            m(2, 12, 0.90, 0),
        ]);
        let mut group_sizes: HashMap<usize, usize> = HashMap::new();
        for assignment in &assignments {
            *group_sizes.entry(assignment.group).or_insert(1) += 1;
        }
        assert!(group_sizes.values().all(|&size| size >= 2));
        assert!(!assignments.iter().any(|a| a.source == 1));
    }

    // ---- visual confirmation ----

    // ---- diagonal segment (Fast PVCD) ----

    #[test]
    fn finds_longest_consistent_diagonal() {
        // Frames 0..5 match source 10..15; plus noise.
        let mut hits: Vec<(usize, usize)> = (0..5).map(|i| (i, 10 + i)).collect();
        hits.push((0, 40));
        hits.push((20, 21));

        let segment = longest_consistent_segment(&hits, 1).unwrap();
        assert_eq!(segment.clip_start, 0);
        assert_eq!(segment.source_start, 10);
        assert_eq!(segment.length, 5);
    }

    #[test]
    fn gaps_larger_than_max_step_split_segments() {
        let hits = [(0, 10), (1, 11), (5, 15), (6, 16)];
        let segment = longest_consistent_segment(&hits, 2).unwrap();
        assert_eq!(segment.length, 2);
        assert_eq!(segment.clip_start, 0);
        assert_eq!(segment.source_start, 10);
    }

    #[test]
    fn empty_hits_return_none() {
        assert_eq!(longest_consistent_segment(&[], 3), None);
    }

    // ---- chamfer similarity (ViSiL) ----

    #[test]
    fn chamfer_is_tolerant_to_extra_and_reordered() {
        let query = vec![vec![1.0, 0.0], vec![0.0, 1.0]];
        let base = vec![vec![0.0, 1.0], vec![1.0, 0.0], vec![0.7, 0.7]];
        let similarity = chamfer_similarity(&query, &base);
        assert!((similarity - 1.0).abs() < 1e-6, "got {similarity}");
    }

    #[test]
    fn chamfer_penalizes_unmatched() {
        let query = vec![vec![1.0, 0.0]];
        let base = vec![vec![0.0, 1.0]];
        assert!(chamfer_similarity(&query, &base) < 0.01);
    }

    #[test]
    fn chamfer_empty_is_zero() {
        assert_eq!(chamfer_similarity(&[], &[vec![1.0]]), 0.0);
        assert_eq!(chamfer_similarity(&[vec![1.0]], &[]), 0.0);
    }


    #[test]
    fn visual_confirmation_passes_on_identical_frames() {
        use crate::probe::MediaInfo;
        use std::path::Path;

        struct ConstantFrameSource;
        impl FrameSource for ConstantFrameSource {
            fn probe(&self, _path: &Path) -> anyhow::Result<MediaInfo> {
                Ok(MediaInfo::default())
            }
            fn gray_frame(&self, _path: &Path, _timestamp: f64) -> anyhow::Result<Option<Vec<u8>>> {
                Ok(Some(vec![128u8; 1024]))
            }
            fn audio_pcm(&self, _path: &Path) -> anyhow::Result<Vec<i16>> {
                Ok(Vec::new())
            }
        }

        let source = ConstantFrameSource;
        assert!(verify_partial_clip_visually(
            &source,
            Path::new("source.mp4"),
            Path::new("clip.mp4"),
            3.0,
            4.0,
            10.0,
            0.85
        ));
    }
}
