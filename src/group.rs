use std::collections::VecDeque;
use std::path::PathBuf;

use crate::scan::NearDuplicateGroup;

/// Outcome of validating one duplicate group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitResult {
    /// The group was too large for its pair matrix and was left exactly as found.
    pub skipped: bool,
    /// The validation pruned at least one member.
    pub changed: bool,
    /// Groups to keep, each with at least two members.
    pub groups: Vec<Vec<usize>>,
    /// Members that fit in no group.
    pub removed: Vec<usize>,
}

/// Connected components of the similarity graph, seeds in ascending order.
pub fn connected_components(
    n: usize,
    is_similar: impl Fn(usize, usize) -> bool,
) -> Vec<Vec<usize>> {
    let mut visited = vec![false; n];
    let mut components = Vec::new();
    for seed in 0..n {
        if visited[seed] {
            continue;
        }
        let mut component = Vec::new();
        let mut queue = VecDeque::new();
        queue.push_back(seed);
        visited[seed] = true;
        while let Some(current) = queue.pop_front() {
            component.push(current);
            for other in 0..n {
                if !visited[other] && is_similar(current, other) {
                    visited[other] = true;
                    queue.push_back(other);
                }
            }
        }
        components.push(component);
    }
    components
}

/// Upper-triangle similarity matrix, one row per 64-bit word boundary.
struct PairMatrix {
    n: usize,
    row_start: Vec<usize>,
    words: Vec<u64>,
}

impl PairMatrix {
    fn words_for_row(n: usize, i: usize) -> usize {
        (n - 1 - i).div_ceil(64)
    }

    fn word_count(n: usize) -> u64 {
        (0..n.saturating_sub(1))
            .map(|i| Self::words_for_row(n, i) as u64)
            .sum()
    }

    fn estimate_bytes(n: usize) -> u64 {
        Self::word_count(n) * size_of::<u64>() as u64
    }

    fn new(n: usize, is_similar: impl Fn(usize, usize) -> bool) -> Self {
        let mut row_start = vec![0usize; n.saturating_sub(1)];
        let mut total = 0usize;
        for (i, start) in row_start.iter_mut().enumerate() {
            *start = total;
            total += Self::words_for_row(n, i);
        }
        let mut words = vec![0u64; total];
        for i in 0..n.saturating_sub(1) {
            for j in i + 1..n {
                if is_similar(i, j) {
                    let bit = j - i - 1;
                    words[row_start[i] + (bit >> 6)] |= 1u64 << (bit & 63);
                }
            }
        }
        Self {
            n,
            row_start,
            words,
        }
    }

    fn get(&self, a: usize, b: usize) -> bool {
        if a == b {
            return false;
        }
        let (a, b) = if a > b { (b, a) } else { (a, b) };
        debug_assert!(b < self.n);
        let bit = b - a - 1;
        self.words[self.row_start[a] + (bit >> 6)] & (1u64 << (bit & 63)) != 0
    }

    /// Number of similar partners per member.
    fn degrees(&self) -> Vec<i32> {
        let mut degree = vec![0i32; self.n];
        for i in 0..self.n {
            for j in i + 1..self.n {
                if self.get(i, j) {
                    degree[i] += 1;
                    degree[j] += 1;
                }
            }
        }
        degree
    }
}

/// Repeatedly removes the least-connected member while it is similar to fewer
/// than half of the other remaining members. `degrees` is updated in place.
fn prune_by_majority(
    nodes: &[usize],
    degrees: &mut [i32],
    matrix: &PairMatrix,
) -> (Vec<usize>, Vec<usize>) {
    let count = nodes.len();
    let mut alive = vec![true; count];
    let mut alive_count = count;
    let mut pruned = Vec::new();

    while alive_count >= 2 {
        let mut worst = usize::MAX;
        let mut worst_degree = i32::MAX;
        for k in 0..count {
            if alive[k] && degrees[k] < worst_degree {
                worst_degree = degrees[k];
                worst = k;
            }
        }
        // Required: similar to at least half of the OTHER remaining members.
        let required = (alive_count / 2) as i32;
        if worst_degree >= required {
            break;
        }
        alive[worst] = false;
        alive_count -= 1;
        pruned.push(nodes[worst]);
        let removed = nodes[worst];
        for k in 0..count {
            if alive[k] && matrix.get(removed, nodes[k]) {
                degrees[k] -= 1;
            }
        }
    }

    let kept = (0..count)
        .filter(|&k| alive[k])
        .map(|k| nodes[k])
        .collect();
    (kept, pruned)
}

/// Breaks apart daisy chains: iteratively prunes members similar to fewer than half
/// of the other remaining members, then re-clusters the pruned members among
/// themselves (VDF `DaisyChainSplitter.Split`).
pub fn daisy_chain_split(
    n: usize,
    is_similar: impl Fn(usize, usize) -> bool,
    matrix_budget_bytes: u64,
) -> SplitResult {
    let bytes = PairMatrix::estimate_bytes(n);
    if bytes > matrix_budget_bytes {
        return SplitResult {
            skipped: true,
            changed: false,
            groups: vec![(0..n).collect()],
            removed: Vec::new(),
        };
    }

    let matrix = PairMatrix::new(n, is_similar);
    let mut degrees = matrix.degrees();
    let all: Vec<usize> = (0..n).collect();
    let (core, pruned) = prune_by_majority(&all, &mut degrees, &matrix);

    if pruned.is_empty() {
        return SplitResult {
            skipped: false,
            changed: false,
            groups: vec![all],
            removed: Vec::new(),
        };
    }

    let mut result = SplitResult {
        skipped: false,
        changed: true,
        groups: Vec::new(),
        removed: Vec::new(),
    };
    if core.len() >= 2 {
        result.groups.push(core);
    } else {
        result.removed.extend(core);
    }

    // Re-cluster the pruned members among themselves and validate each component.
    let mut visited = vec![false; n];
    for &seed in &pruned {
        if visited[seed] {
            continue;
        }
        let mut component = Vec::new();
        let mut queue = VecDeque::new();
        queue.push_back(seed);
        visited[seed] = true;
        while let Some(current) = queue.pop_front() {
            component.push(current);
            for &other in &pruned {
                if !visited[other] && matrix.get(current, other) {
                    visited[other] = true;
                    queue.push_back(other);
                }
            }
        }

        if component.len() < 2 {
            result.removed.push(component[0]);
            continue;
        }

        let mut sub_degrees = vec![0i32; component.len()];
        for a in 0..component.len() {
            for b in a + 1..component.len() {
                if matrix.get(component[a], component[b]) {
                    sub_degrees[a] += 1;
                    sub_degrees[b] += 1;
                }
            }
        }
        let (kept, dropped) = prune_by_majority(&component, &mut sub_degrees, &matrix);
        result.removed.extend(dropped);
        if kept.len() >= 2 {
            result.groups.push(kept);
        } else {
            result.removed.extend(kept);
        }
    }
    result
}

/// Windows paths compare case-insensitively; elsewhere keep the exact text.
fn normalized(text: &str) -> String {
    #[cfg(windows)]
    {
        text.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        text.to_string()
    }
}

/// True when one ignore entry contains every path of the group: ignoring a
/// group also hides the groups that later shrink out of it.
pub fn group_ignored(paths: &[PathBuf], ignored: &[Vec<String>]) -> bool {
    let group: Vec<String> = paths
        .iter()
        .map(|path| normalized(&path.to_string_lossy()))
        .collect();
    ignored.iter().any(|entry| {
        let entry: Vec<String> = entry.iter().map(|path| normalized(path)).collect();
        group.iter().all(|path| entry.contains(path))
    })
}

/// Drops the groups covered by an ignore entry.
pub fn filter_ignored_groups(
    mut groups: Vec<NearDuplicateGroup>,
    ignored: &[Vec<String>],
) -> Vec<NearDuplicateGroup> {
    groups.retain(|group| !group_ignored(&group.paths, ignored));
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- oracle: the pre-#901 VDF algorithm on a bool matrix ----

    fn reference_split(similar: &[Vec<bool>]) -> (Vec<Vec<usize>>, Vec<usize>, bool) {
        let n = similar.len();
        let mut groups: Vec<Vec<usize>> = Vec::new();
        let mut removed: Vec<usize> = Vec::new();
        let mut active: Vec<usize> = (0..n).collect();
        let mut pruned: Vec<usize> = Vec::new();
        let mut changed = true;
        while changed && active.len() >= 2 {
            changed = false;
            let mut worst_idx = 0usize;
            let mut worst_connections = usize::MAX;
            for ai in 0..active.len() {
                let idx = active[ai];
                let mut connections = 0usize;
                for (aj, &other) in active.iter().enumerate() {
                    if ai != aj && similar[idx][other] {
                        connections += 1;
                    }
                }
                if connections < worst_connections {
                    worst_connections = connections;
                    worst_idx = ai;
                }
            }
            let required_connections = active.len() / 2;
            if worst_connections < required_connections {
                pruned.push(active[worst_idx]);
                active.remove(worst_idx);
                changed = true;
            }
        }
        if pruned.is_empty() {
            return (vec![(0..n).collect()], removed, false);
        }
        if active.len() >= 2 {
            groups.push(active.clone());
        } else {
            removed.extend(active.iter());
        }

        let mut visited = vec![false; n];
        for &seed in &pruned {
            if visited[seed] {
                continue;
            }
            let mut component: Vec<usize> = Vec::new();
            let mut queue = VecDeque::new();
            queue.push_back(seed);
            visited[seed] = true;
            while let Some(cur) = queue.pop_front() {
                component.push(cur);
                for &other in &pruned {
                    if !visited[other] && similar[cur][other] {
                        visited[other] = true;
                        queue.push_back(other);
                    }
                }
            }
            if component.len() >= 2 {
                let mut sub_active = component;
                let mut sub_changed = true;
                while sub_changed && sub_active.len() >= 2 {
                    sub_changed = false;
                    let mut sub_worst_idx = 0usize;
                    let mut sub_worst_conn = usize::MAX;
                    for ai in 0..sub_active.len() {
                        let idx = sub_active[ai];
                        let mut conn = 0usize;
                        for (aj, &other) in sub_active.iter().enumerate() {
                            if ai != aj && similar[idx][other] {
                                conn += 1;
                            }
                        }
                        if conn < sub_worst_conn {
                            sub_worst_conn = conn;
                            sub_worst_idx = ai;
                        }
                    }
                    let sub_required = sub_active.len() / 2;
                    if sub_worst_conn < sub_required {
                        removed.push(sub_active[sub_worst_idx]);
                        sub_active.remove(sub_worst_idx);
                        sub_changed = true;
                    }
                }
                if sub_active.len() >= 2 {
                    groups.push(sub_active);
                } else {
                    removed.extend(sub_active.iter());
                }
            } else {
                removed.push(component[0]);
            }
        }
        (groups, removed, true)
    }

    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    fn random_graph(seed: u64, n: usize, density: f64) -> Vec<Vec<bool>> {
        let mut state = seed | 1;
        let mut m = vec![vec![false; n]; n];
        for i in 0..n {
            m[i][i] = true;
            for j in i + 1..n {
                let value = (xorshift(&mut state) % 1000) as f64 / 1000.0;
                m[i][j] = value < density;
                m[j][i] = m[i][j];
            }
        }
        m
    }

    fn assert_same_outcome(similar: &[Vec<bool>]) {
        let n = similar.len();
        let (ref_groups, ref_removed, ref_changed) = reference_split(similar);
        let result = daisy_chain_split(n, |i, j| similar[i][j], u64::MAX);

        assert!(!result.skipped);
        assert_eq!(ref_changed, result.changed);
        let mut removed = result.removed.clone();
        removed.sort_unstable();
        let mut expected_removed = ref_removed.clone();
        expected_removed.sort_unstable();
        assert_eq!(expected_removed, removed);

        let mut actual_groups: Vec<Vec<usize>> = result
            .groups
            .iter()
            .map(|g| {
                let mut g = g.clone();
                g.sort_unstable();
                g
            })
            .collect();
        actual_groups.sort();
        let mut expected_groups: Vec<Vec<usize>> = ref_groups
            .iter()
            .map(|g| {
                let mut g = g.clone();
                g.sort_unstable();
                g
            })
            .collect();
        expected_groups.sort();
        assert_eq!(expected_groups, actual_groups);

        // Every member lands in exactly one place.
        let all: Vec<usize> = result
            .groups
            .iter()
            .flatten()
            .chain(result.removed.iter())
            .copied()
            .collect();
        assert_eq!(n, all.len(), "members missing or duplicated");
        let mut distinct = all.clone();
        distinct.sort_unstable();
        distinct.dedup();
        assert_eq!(n, distinct.len());
    }

    #[test]
    fn matches_reference_algorithm_on_random_graphs() {
        let densities = [0.1, 0.3, 0.5, 0.7, 0.9];
        for (base, density) in densities.iter().enumerate() {
            for seed in 0..25u64 {
                let seed_value = base as u64 * 1000 + seed;
                let mut state = seed_value | 1;
                let n = 3 + (xorshift(&mut state) % 45) as usize;
                assert_same_outcome(&random_graph(seed_value, n, *density));
            }
        }
    }

    #[test]
    fn matches_reference_across_word_boundaries() {
        for seed in 0..10u64 {
            let mut state = 9000 + seed;
            let n = 64 + (xorshift(&mut state) % 80) as usize;
            assert_same_outcome(&random_graph(9000 + seed, n, 0.5));
        }
    }

    #[test]
    fn star_prunes_leaves_and_keeps_core_of_three() {
        // Hub 0 similar to everyone; leaves similar to nothing else.
        const N: usize = 4;
        let mut m = vec![vec![false; N]; N];
        for i in 0..N {
            m[i][i] = true;
            m[0][i] = true;
            m[i][0] = true;
        }
        let result = daisy_chain_split(N, |i, j| m[i][j], u64::MAX);
        assert!(result.changed);
        assert_eq!(result.groups.len(), 1);
        assert_eq!(result.groups[0], vec![0, 2, 3]);
        assert_eq!(result.removed, vec![1]);
    }

    #[test]
    fn skips_groups_over_the_matrix_budget() {
        let result = daisy_chain_split(4, |_, _| true, 0);
        assert!(result.skipped);
        assert_eq!(result.groups, vec![vec![0, 1, 2, 3]]);
        assert!(result.removed.is_empty());
    }

    #[test]
    fn single_member_is_returned_unchanged() {
        let result = daisy_chain_split(1, |_, _| true, u64::MAX);
        assert!(!result.skipped);
        assert!(!result.changed);
        assert_eq!(result.groups, vec![vec![0]]);
    }

    // ---- ignored groups ----

    #[test]
    fn a_group_is_ignored_only_when_one_entry_contains_all_its_paths() {
        let ignored = vec![vec!["a".to_string(), "b".to_string()]];
        assert!(group_ignored(&[PathBuf::from("a"), PathBuf::from("b")], &ignored));
        assert!(group_ignored(&[PathBuf::from("a")], &ignored));
        assert!(!group_ignored(&[PathBuf::from("a"), PathBuf::from("c")], &ignored));
        assert!(!group_ignored(&[PathBuf::from("a")], &[]));
    }

    // ---- connected components ----

    #[test]
    fn connected_components_groups_transitively() {
        // 0-1, 1-2 form a chain; 3 stands alone.
        let edges = [(0usize, 1usize), (1, 2)];
        let is_similar = |a: usize, b: usize| edges.contains(&(a.min(b), a.max(b)));
        let components = connected_components(4, is_similar);
        assert_eq!(components, vec![vec![0, 1, 2], vec![3]]);
    }

    #[test]
    fn connected_components_empty() {
        assert!(connected_components(0, |_, _| false).is_empty());
    }
}
