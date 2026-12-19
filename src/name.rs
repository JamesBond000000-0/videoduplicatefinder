//! Fuzzy file-name matching: normalize names, split them into tokens and
//! compare token sets.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::config::Config;
use crate::group::{connected_components, daisy_chain_split};
use crate::scan::walk_roots;

/// Pair-matrix budget of the daisy-chain split (mirrors the visual pass).
const DEFAULT_MATRIX_BUDGET_BYTES: u64 = 1 << 30;

/// A set of files whose names are similar and whose sizes match.
#[derive(Debug, Clone, PartialEq)]
pub struct NameGroup {
    pub paths: Vec<PathBuf>,
    /// Highest pair similarity inside the group (0..=1).
    pub similarity: f32,
}

/// Lowercases a file name, drops its extension and turns punctuation into
/// single spaces: `My.Movie_2020-final.mkv` -> `my movie 2020 final`.
pub fn normalize_name(name: &str) -> String {
    let stem = Path::new(name)
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string());
    let mut normalized = String::with_capacity(stem.len());
    for ch in stem.chars().flat_map(char::to_lowercase) {
        if ch.is_alphanumeric() {
            normalized.push(ch);
        } else if !normalized.ends_with(' ') {
            normalized.push(' ');
        }
    }
    normalized.trim().to_string()
}

/// Splits a name into comparison tokens.
///
/// Whitespace-separated runs: numeric tokens stay whole, other ASCII tokens
/// are dropped when shorter than two characters, and a non-ASCII run becomes
/// character bigrams (a lone character stays itself).
pub fn tokens(name: &str) -> Vec<String> {
    let mut result = Vec::new();
    for token in name.split_whitespace() {
        let mut run = String::new();
        let mut run_ascii: Option<bool> = None;
        for ch in token.chars() {
            let ascii = ch.is_ascii();
            if run_ascii.is_some_and(|current| current != ascii) {
                push_run(&mut result, &run, run_ascii.unwrap());
                run.clear();
            }
            run_ascii = Some(ascii);
            run.push(ch);
        }
        if !run.is_empty() {
            push_run(&mut result, &run, run_ascii.unwrap());
        }
    }
    result
}

/// One ASCII or non-ASCII run of a token: numbers and words of two or more
/// characters stay whole, CJK-like runs become character bigrams.
fn push_run(result: &mut Vec<String>, run: &str, ascii: bool) {
    if ascii {
        let numeric = run.chars().all(|ch| ch.is_ascii_digit());
        if numeric || run.len() >= 2 {
            result.push(run.to_string());
        }
    } else {
        let chars: Vec<char> = run.chars().collect();
        if chars.len() == 1 {
            result.push(chars[0].to_string());
        } else {
            for pair in chars.windows(2) {
                result.push(pair.iter().collect());
            }
        }
    }
}

/// Token set of a name with each token's weight: numeric tokens weigh 2,
/// everything else 1.
fn token_weights(tokens: Vec<String>) -> HashMap<String, u32> {
    let mut weights = HashMap::new();
    for token in tokens {
        let weight = if token.chars().all(|ch| ch.is_ascii_digit()) {
            2
        } else {
            1
        };
        weights.entry(token).or_insert(weight);
    }
    weights
}

/// Weighted Jaccard similarity of two names' token sets (0..=1), insensitive
/// to token order. Numeric tokens weigh twice as much as words.
pub fn name_similarity(a: &str, b: &str) -> f32 {
    weighted_similarity(
        &token_weights(tokens(&normalize_name(a))),
        &token_weights(tokens(&normalize_name(b))),
    )
}

/// Weighted Jaccard similarity of two precomputed token-weight sets.
fn weighted_similarity(weights_a: &HashMap<String, u32>, weights_b: &HashMap<String, u32>) -> f32 {
    if weights_a.is_empty() && weights_b.is_empty() {
        return 1.0;
    }
    let mut intersection = 0u32;
    let mut union = 0u32;
    for (token, &weight) in weights_a {
        union += weight;
        if let Some(&other) = weights_b.get(token) {
            intersection += weight.min(other);
        }
    }
    for (token, &weight) in weights_b {
        if !weights_a.contains_key(token) {
            union += weight;
        }
    }
    if union == 0 {
        1.0
    } else {
        intersection as f32 / union as f32
    }
}

/// True when two sizes differ by at most `percent` of the larger one.
fn size_within_tolerance(a: u64, b: u64, percent: f32) -> bool {
    let larger = a.max(b);
    if larger == 0 {
        return true;
    }
    let difference = larger - a.min(b);
    (difference as f64 / larger as f64 * 100.0) <= percent.max(0.0) as f64
}

/// Finds media files whose names are similar and whose sizes are within
/// tolerance, grouping transitively and splitting daisy chains like the
/// visual pass.
pub fn find_name_duplicates(root: &Path, config: &Config) -> Vec<NameGroup> {
    let entries: Vec<(PathBuf, u64, String)> = walk_roots(&[root.to_path_buf()], config)
        .files
        .into_iter()
        .filter(|path| crate::scan::file_kind(path, config.include_images).is_some())
        .filter_map(|path| {
            let size = path.metadata().ok()?.len();
            let name = path.file_name()?.to_str()?.to_string();
            Some((path, size, name))
        })
        .collect();

    // Normalized token weights per file, computed once for the pair loop.
    let weights: Vec<HashMap<String, u32>> = entries
        .iter()
        .map(|(_, _, name)| token_weights(tokens(&normalize_name(name))))
        .collect();

    // Pair-score memo: `None` is a compared pair below the threshold. Pairs
    // rejected by the size gate are never scored, so a missing key is no
    // candidate either.
    let mut pair_scores: HashMap<(usize, usize), Option<f32>> = HashMap::new();
    for i in 0..entries.len() {
        for j in (i + 1)..entries.len() {
            let (a, b) = (&entries[i], &entries[j]);
            if !size_within_tolerance(a.1, b.1, config.name_size_tolerance_percent) {
                continue;
            }
            let similarity = weighted_similarity(&weights[i], &weights[j]);
            let score = (similarity >= config.name_similarity_threshold).then_some(similarity);
            pair_scores.insert((i, j), score);
        }
    }

    let components = connected_components(entries.len(), |a, b| {
        pair_score(&pair_scores, a, b).is_some()
    });

    let mut groups = Vec::new();
    for component in components {
        if component.len() < 2 {
            continue;
        }
        let split = daisy_chain_split(
            component.len(),
            |a, b| pair_score(&pair_scores, component[a], component[b]).is_some(),
            DEFAULT_MATRIX_BUDGET_BYTES,
        );
        for group in split.groups {
            if group.len() < 2 {
                continue;
            }
            let mut indices: Vec<usize> = group.iter().map(|&local| component[local]).collect();
            indices.sort_unstable();
            let mut similarity = 0.0f32;
            for x in 0..indices.len() {
                for y in (x + 1)..indices.len() {
                    if let Some(pair) = pair_score(&pair_scores, indices[x], indices[y]) {
                        similarity = similarity.max(pair);
                    }
                }
            }
            let mut paths: Vec<PathBuf> = indices.iter().map(|&i| entries[i].0.clone()).collect();
            paths.sort();
            groups.push(NameGroup { paths, similarity });
        }
    }
    groups.sort_by(|a, b| a.paths.cmp(&b.paths));
    groups
}

/// Memoized similarity of a pair: `Some(score)` when it matches, `None` when
/// it was compared and did not or was never a candidate.
fn pair_score(scores: &HashMap<(usize, usize), Option<f32>>, a: usize, b: usize) -> Option<f32> {
    let key = if a < b { (a, b) } else { (b, a) };
    scores.get(&key).copied().flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalization_lowercases_and_splits() {
        assert_eq!(normalize_name("My.Movie_2020-final.mkv"), "my movie 2020 final");
        assert_eq!(normalize_name("A  B"), "a b");
    }

    #[test]
    fn tokenization_gives_cjk_bigrams() {
        let t = tokens("東京旅行2024");
        assert!(t.contains(&"東京".to_string()));
        assert!(t.contains(&"京旅".to_string()));
        assert!(t.contains(&"旅行".to_string()));
        assert!(t.contains(&"2024".to_string()));
    }

    #[test]
    fn similarity_is_order_insensitive() {
        let one = name_similarity("Movie 2020 Final", "Final Movie 2020");
        let other = name_similarity("Movie 2020 Final", "Totally Different");
        assert!(one > 0.9);
        assert!(other < 0.3);
    }

    #[test]
    fn size_tolerance_gates_name_matches() {
        assert!(size_within_tolerance(1000, 1100, 25.0));
        assert!(!size_within_tolerance(1000, 2000, 25.0));
    }

    #[test]
    fn duplicate_scan_is_unchanged_by_precomputation() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("My Movie 2020.mp4"), vec![0u8; 100]).unwrap();
        std::fs::write(dir.path().join("2020 My Movie.mp4"), vec![0u8; 100]).unwrap();
        std::fs::write(dir.path().join("Other.mp4"), vec![0u8; 100]).unwrap();
        let groups = find_name_duplicates(dir.path(), &Config::default());
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].paths.len(), 2);
    }
}
