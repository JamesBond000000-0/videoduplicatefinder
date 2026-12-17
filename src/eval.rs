//! Ranking and set metrics for evaluating duplicate detection against ground truth.

use std::collections::BTreeSet;
use std::path::PathBuf;

use crate::scan::NearDuplicateGroup;

/// Average precision of a ranked relevance list.
///
/// Every relevant item contributes the precision at its rank, and the sum is
/// divided by the number of relevant items. Returns `0.0` when the list is
/// empty or contains no relevant item.
pub fn average_precision(ranked_relevant: &[bool]) -> f32 {
    let mut relevant = 0usize;
    let mut precision_sum = 0.0f64;
    for (index, is_relevant) in ranked_relevant.iter().enumerate() {
        if *is_relevant {
            relevant += 1;
            precision_sum += relevant as f64 / (index + 1) as f64;
        }
    }
    if relevant == 0 {
        0.0
    } else {
        (precision_sum / relevant as f64) as f32
    }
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

/// Converts near-duplicate groups into a set of path sets for comparison.
pub fn group_set(groups: &[NearDuplicateGroup]) -> BTreeSet<BTreeSet<PathBuf>> {
    groups
        .iter()
        .map(|group| group.paths.iter().cloned().collect())
        .collect()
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
