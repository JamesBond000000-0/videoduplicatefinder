//! Ranking and set metrics for evaluating duplicate detection against ground truth.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::scan::NearDuplicateGroup;

/// Average precision of a ranked relevance list.
///
/// Every relevant item contributes the precision at its rank, and the sum is
/// divided by the number of relevant items. Returns `0.0` when the list is
/// empty or contains no relevant item.
pub fn average_precision(ranked_relevant: &[bool]) -> f32 {
    let (precision_sum, relevant) = precision_sum(ranked_relevant);
    if relevant == 0 {
        0.0
    } else {
        (precision_sum / relevant as f64) as f32
    }
}

/// Average precision when the number of relevant items is known up front.
///
/// Like [`average_precision`], but the precision sum is divided by
/// `total_relevant` instead of the number of relevant items found, so truth
/// groups that were never detected lower the score. Returns `0.0` when
/// `total_relevant` is zero.
pub fn average_precision_at(ranked_relevant: &[bool], total_relevant: usize) -> f32 {
    let (precision_sum, _) = precision_sum(ranked_relevant);
    if total_relevant == 0 {
        0.0
    } else {
        (precision_sum / total_relevant as f64) as f32
    }
}

/// Sum of the precision at each relevant rank, plus the relevant count.
fn precision_sum(ranked_relevant: &[bool]) -> (f64, usize) {
    let mut relevant = 0usize;
    let mut precision_sum = 0.0f64;
    for (index, is_relevant) in ranked_relevant.iter().enumerate() {
        if *is_relevant {
            relevant += 1;
            precision_sum += relevant as f64 / (index + 1) as f64;
        }
    }
    (precision_sum, relevant)
}

/// Normalized discounted cumulative gain of a graded relevance ranking at `k`.
///
/// Gain is `2^rel - 1` and the discount of rank `i` (0-based) is `log2(i + 2)`.
/// The ideal ranking sorts every relevance grade descending and is truncated at
/// `k` as well. Returns `0.0` when the ideal gain is zero.
pub fn ndcg_at_k(ranked_relevance: &[u32], k: usize) -> f32 {
    let dcg = discounted_gain(ranked_relevance.iter().copied(), k);
    let mut ideal: Vec<u32> = ranked_relevance.to_vec();
    ideal.sort_unstable_by(|a, b| b.cmp(a));
    let idcg = discounted_gain(ideal.iter().copied(), k);
    if idcg == 0.0 {
        0.0
    } else {
        (dcg / idcg) as f32
    }
}

fn discounted_gain(relevance: impl Iterator<Item = u32>, k: usize) -> f64 {
    relevance
        .take(k)
        .enumerate()
        .map(|(index, grade)| (2f64.powi(grade as i32) - 1.0) / ((index + 2) as f64).log2())
        .sum()
}

/// Normalized discounted cumulative gain at `k` against the full truth.
///
/// The ideal ranking is the `min(k, total_relevant)` best possible items, each
/// with grade 1. Returns `0.0` when the ideal gain is zero.
pub fn ndcg_at_k_ideal(ranked_relevance: &[u32], k: usize, total_relevant: usize) -> f32 {
    let dcg = discounted_gain(ranked_relevance.iter().copied(), k);
    let idcg = discounted_gain(std::iter::repeat_n(1, k.min(total_relevant)), k);
    if idcg == 0.0 {
        0.0
    } else {
        (dcg / idcg) as f32
    }
}

/// One comparable form of a path: `/` separators on every platform and, on
/// Windows, lowercase - paths there compare case-insensitively.
fn normalize_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    let text = text.to_lowercase();
    PathBuf::from(text)
}

/// A group as a set of normalized paths.
fn normalize_group(paths: &[PathBuf]) -> BTreeSet<PathBuf> {
    paths.iter().map(|path| normalize_path(path)).collect()
}

/// Jaccard similarity of two sets of duplicate groups.
///
/// Only groups that are exactly equal count as intersecting. Returns `0.0`
/// when the union is empty.
pub fn jaccard(detected: &BTreeSet<BTreeSet<PathBuf>>, truth: &BTreeSet<BTreeSet<PathBuf>>) -> f32 {
    let intersection = detected.intersection(truth).count();
    let union = detected.union(truth).count();
    if union == 0 {
        0.0
    } else {
        (intersection as f64 / union as f64) as f32
    }
}

/// Converts near-duplicate groups into a set of normalized path sets.
pub fn group_set(groups: &[NearDuplicateGroup]) -> BTreeSet<BTreeSet<PathBuf>> {
    groups
        .iter()
        .map(|group| normalize_group(&group.paths))
        .collect()
}

/// Pairwise confusion counts over all unordered pairs inside each group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PairMetrics {
    pub true_positives: usize,
    pub false_positives: usize,
    pub false_negatives: usize,
}

impl PairMetrics {
    pub fn precision(&self) -> f32 {
        ratio(self.true_positives, self.true_positives + self.false_positives)
    }

    pub fn recall(&self) -> f32 {
        ratio(self.true_positives, self.true_positives + self.false_negatives)
    }

    pub fn f1(&self) -> f32 {
        let (precision, recall) = (self.precision(), self.recall());
        if precision + recall == 0.0 {
            0.0
        } else {
            2.0 * precision * recall / (precision + recall)
        }
    }
}

fn ratio(numerator: usize, denominator: usize) -> f32 {
    if denominator == 0 {
        0.0
    } else {
        numerator as f32 / denominator as f32
    }
}

/// Every unordered pair of paths that appear together in some group, as an
/// ascending `(first, second)` tuple. Duplicate pairs across groups collapse.
fn group_pairs(groups: &BTreeSet<BTreeSet<PathBuf>>) -> BTreeSet<(PathBuf, PathBuf)> {
    let mut pairs = BTreeSet::new();
    for group in groups {
        let paths: Vec<&PathBuf> = group.iter().collect();
        for (index, first) in paths.iter().enumerate() {
            for second in &paths[index + 1..] {
                pairs.insert(((*first).clone(), (*second).clone()));
            }
        }
    }
    pairs
}

/// Pair-level precision, recall and F1 inputs: a detected pair is a true
/// positive when the truth also groups it, a false positive otherwise, and a
/// truth pair no detected group contains is a false negative.
pub fn pair_metrics(
    detected: &BTreeSet<BTreeSet<PathBuf>>,
    truth: &BTreeSet<BTreeSet<PathBuf>>,
) -> PairMetrics {
    let detected_pairs = group_pairs(detected);
    let truth_pairs = group_pairs(truth);
    PairMetrics {
        true_positives: detected_pairs.intersection(&truth_pairs).count(),
        false_positives: detected_pairs.difference(&truth_pairs).count(),
        false_negatives: truth_pairs.difference(&detected_pairs).count(),
    }
}

/// Every metric of one evaluation run.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EvalScores {
    pub jaccard: f32,
    pub average_precision: f32,
    pub ndcg_at_k: f32,
    pub pairs: PairMetrics,
    pub detected_groups: usize,
    pub truth_groups: usize,
}

/// Scores detected groups against truth groups.
///
/// Detected groups are ranked by `difference` ascending (ties by paths). A
/// detected group is relevant only when it exactly equals a truth group; its
/// grade is 1 or 0. `k` is the nDCG cutoff.
pub fn evaluate(
    detected: &[NearDuplicateGroup],
    truth: &BTreeSet<BTreeSet<PathBuf>>,
    k: usize,
) -> EvalScores {
    let mut ranked: Vec<&NearDuplicateGroup> = detected.iter().collect();
    ranked.sort_by(|a, b| {
        a.difference
            .total_cmp(&b.difference)
            .then_with(|| a.paths.cmp(&b.paths))
    });
    let relevances: Vec<bool> = ranked
        .iter()
        .map(|group| truth.contains(&normalize_group(&group.paths)))
        .collect();
    let grades: Vec<u32> = relevances
        .iter()
        .map(|relevant| u32::from(*relevant))
        .collect();
    let detected_groups = group_set(detected);
    EvalScores {
        jaccard: jaccard(&detected_groups, truth),
        average_precision: average_precision_at(&relevances, truth.len()),
        ndcg_at_k: ndcg_at_k_ideal(&grades, k, truth.len()),
        pairs: pair_metrics(&detected_groups, truth),
        detected_groups: detected.len(),
        truth_groups: truth.len(),
    }
}

/// Parses ground truth from a JSON array of path arrays, one inner array per
/// duplicate group. Duplicate paths inside a group collapse into a set and
/// every path is normalized with [`normalize_path`].
pub fn parse_truth(json: &str) -> Result<BTreeSet<BTreeSet<PathBuf>>, serde_json::Error> {
    let groups: Vec<Vec<PathBuf>> = serde_json::from_str(json)?;
    Ok(groups
        .into_iter()
        .map(|group| group.iter().map(|path| normalize_path(path)).collect())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn average_precision_matches_the_definition() {
        // Relevant at ranks 1 and 3: AP = (1/1 + 2/3) / 2.
        let ap = average_precision(&[true, false, true]);
        assert!((ap - (1.0 + 2.0 / 3.0) / 2.0).abs() < 1e-6);
        assert_eq!(average_precision(&[]), 0.0);
    }

    #[test]
    fn ndcg_is_one_for_the_ideal_ranking() {
        assert!((ndcg_at_k(&[3, 2, 1], 3) - 1.0).abs() < 1e-6);
        assert!(ndcg_at_k(&[1, 2, 3], 3) < 1.0);
    }

    #[test]
    fn jaccard_compares_group_sets() {
        let a: BTreeSet<BTreeSet<PathBuf>> =
            [BTreeSet::from([PathBuf::from("x"), PathBuf::from("y")])].into();
        let b = a.clone();
        assert_eq!(jaccard(&a, &b), 1.0);
        assert_eq!(jaccard(&a, &BTreeSet::new()), 0.0);
    }

    #[test]
    fn ap_counts_truth_groups_that_were_never_detected() {
        assert!((average_precision_at(&[true], 2) - 0.5).abs() < 1e-6);
        assert_eq!(average_precision_at(&[], 0), 0.0);
    }

    #[test]
    fn ndcg_uses_the_full_truth_for_the_ideal_ranking() {
        assert!((ndcg_at_k_ideal(&[1], 10, 1) - 1.0).abs() < 1e-6);
        assert!(ndcg_at_k_ideal(&[1], 10, 2) < 0.7);
    }

    #[test]
    fn truth_parses_as_sets_of_paths() {
        let truth = parse_truth(r#"[["b.mp4","a.mp4"],["c.mp4"]]"#).unwrap();
        assert_eq!(truth.len(), 2);
        assert!(truth.contains(&BTreeSet::from([
            PathBuf::from("a.mp4"),
            PathBuf::from("b.mp4")
        ])));
        assert!(parse_truth("not json").is_err());
    }

    #[test]
    fn paths_match_across_separators_and_windows_case() {
        let truth = parse_truth(r#"[["C:\\Media\\A.mp4","C:/media/b.mp4"]]"#).unwrap();
        // Mixed case only matches on Windows, where paths compare
        // case-insensitively.
        let detected_paths = if cfg!(windows) {
            vec![PathBuf::from("c:/media/a.mp4"), PathBuf::from(r"C:\MEDIA\B.mp4")]
        } else {
            vec![PathBuf::from("C:/Media/A.mp4"), PathBuf::from("C:/media/b.mp4")]
        };
        let detected = [NearDuplicateGroup {
            paths: detected_paths,
            difference: 0.0,
        }];

        let scores = evaluate(&detected, &truth, 10);

        assert_eq!(scores.jaccard, 1.0);
        assert!((scores.average_precision - 1.0).abs() < 1e-6);
    }

    #[test]
    fn evaluate_counts_only_exact_group_matches_as_relevant() {
        let groups = [
            NearDuplicateGroup {
                paths: vec![PathBuf::from("c"), PathBuf::from("d")],
                difference: 0.5,
            },
            NearDuplicateGroup {
                paths: vec![PathBuf::from("b"), PathBuf::from("a")],
                difference: 0.1,
            },
            NearDuplicateGroup {
                paths: vec![PathBuf::from("e")],
                difference: 0.2,
            },
        ];
        let truth: BTreeSet<BTreeSet<PathBuf>> = [
            BTreeSet::from([PathBuf::from("a"), PathBuf::from("b")]),
            BTreeSet::from([PathBuf::from("x")]),
        ]
        .into();

        let scores = evaluate(&groups, &truth, 10);

        assert_eq!(scores.detected_groups, 3);
        assert_eq!(scores.truth_groups, 2);
        // Best-difference group {a,b} is the only exact match, at rank 1,
        // but the truth has 2 groups: AP = (1/1) / 2.
        assert!((scores.average_precision - 0.5).abs() < 1e-6);
        assert_eq!(scores.jaccard, jaccard(&group_set(&groups), &truth));
    }

    #[test]
    fn pair_metrics_counts_pairs_not_groups() {
        let group = |paths: &[&str]| -> BTreeSet<PathBuf> {
            paths.iter().map(PathBuf::from).collect()
        };
        let truth: BTreeSet<BTreeSet<PathBuf>> = [group(&["a", "b", "c"])].into();
        let detected = truth.clone();
        let same = pair_metrics(&detected, &truth);
        assert_eq!((same.true_positives, same.false_positives, same.false_negatives), (3, 0, 0));
        assert_eq!((same.precision(), same.recall(), same.f1()), (1.0, 1.0, 1.0));

        let partial: BTreeSet<BTreeSet<PathBuf>> = [group(&["a", "b"]), group(&["a", "x"])].into();
        let mixed = pair_metrics(&partial, &truth);
        // (a,b) matches; (a,x) is wrong; (a,c) and (b,c) were missed.
        assert_eq!((mixed.true_positives, mixed.false_positives, mixed.false_negatives), (1, 1, 2));
        assert!((mixed.precision() - 0.5).abs() < 1e-6);
        assert!((mixed.recall() - 1.0 / 3.0).abs() < 1e-6);
    }

    #[test]
    fn pair_metrics_is_zero_without_pairs() {
        let empty: BTreeSet<BTreeSet<PathBuf>> = BTreeSet::new();
        let metrics = pair_metrics(&empty, &empty);
        assert_eq!((metrics.precision(), metrics.recall(), metrics.f1()), (0.0, 0.0, 0.0));
    }

    #[test]
    fn group_set_collects_path_sets() {
        let groups = [
            NearDuplicateGroup {
                paths: vec![PathBuf::from("a"), PathBuf::from("b")],
                difference: 0.0,
            },
            NearDuplicateGroup {
                paths: vec![PathBuf::from("c")],
                difference: 1.0,
            },
        ];
        let set = group_set(&groups);
        assert_eq!(set.len(), 2);
        assert!(set.contains(&BTreeSet::from([PathBuf::from("a"), PathBuf::from("b")])));
        assert!(set.contains(&BTreeSet::from([PathBuf::from("c")])));
    }
}
