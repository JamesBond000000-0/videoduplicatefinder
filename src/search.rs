use std::collections::BTreeMap;

/// BK-tree over 64-bit perceptual hashes with Hamming distance.
#[derive(Default)]
pub struct BkTree {
    root: Option<Box<Node>>,
    size: usize,
}

struct Node {
    hash: u64,
    children: BTreeMap<u32, Box<Node>>,
}

impl BkTree {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, hash: u64) {
        self.size += 1;
        let Some(root) = &mut self.root else {
            self.root = Some(Box::new(Node {
                hash,
                children: BTreeMap::new(),
            }));
            return;
        };
        let mut node = root;
        loop {
            let distance = (node.hash ^ hash).count_ones();
            match node.children.entry(distance) {
                std::collections::btree_map::Entry::Occupied(entry) => node = entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    entry.insert(Box::new(Node {
                        hash,
                        children: BTreeMap::new(),
                    }));
                    return;
                }
            }
        }
    }

    /// Every stored hash within Hamming distance `max_distance` of `hash`.
    pub fn search(&self, hash: u64, max_distance: u32) -> Vec<u64> {
        let mut results = Vec::new();
        if let Some(root) = &self.root {
            Self::search_node(root, hash, max_distance, &mut results);
        }
        results
    }

    fn search_node(node: &Node, hash: u64, max_distance: u32, out: &mut Vec<u64>) {
        let distance = (node.hash ^ hash).count_ones();
        if distance <= max_distance {
            out.push(node.hash);
        }
        let low = distance.saturating_sub(max_distance);
        let high = distance + max_distance;
        for (&child_distance, child) in &node.children {
            if child_distance >= low && child_distance <= high {
                Self::search_node(child, hash, max_distance, out);
            }
        }
    }

    pub fn len(&self) -> usize {
        self.size
    }

    pub fn is_empty(&self) -> bool {
        self.size == 0
    }
}

/// Top-k base indices by int8 cosine similarity, best first (index order on ties).
pub fn top_k_neighbors(query: &[i8], base: &[Vec<i8>], k: usize) -> Vec<(usize, f32)> {
    if k == 0 || base.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(usize, f32)> = base
        .iter()
        .enumerate()
        .map(|(index, vector)| (index, crate::ai::cosine_similarity(query, vector)))
        .collect();
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.0.cmp(&b.0))
    });
    scored.truncate(k);
    scored
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus() -> Vec<u64> {
        (0..200u64)
            .map(|i| i.wrapping_mul(0x9E37_79B9_7F4A_7C15))
            .collect()
    }

    #[test]
    fn new_tree_is_empty() {
        let tree = BkTree::new();
        assert!(tree.is_empty());
        assert!(tree.search(0, 8).is_empty());
    }

    #[test]
    fn search_matches_brute_force() {
        let values = corpus();
        let mut tree = BkTree::new();
        for &value in &values {
            tree.insert(value);
        }
        assert_eq!(tree.len(), values.len());

        for &query in &values {
            for max in [0u32, 2, 8, 16] {
                let mut expected: Vec<u64> = values
                    .iter()
                    .copied()
                    .filter(|&value| (value ^ query).count_ones() <= max)
                    .collect();
                let mut actual = tree.search(query, max);
                expected.sort_unstable();
                actual.sort_unstable();
                assert_eq!(actual, expected, "query {query:#x} max {max}");
            }
        }
    }

    // ---- top-k embedding search ----

    fn unit(index: usize) -> Vec<i8> {
        let mut vector = vec![0i8; 384];
        vector[index] = 127;
        vector
    }

    #[test]
    fn top_k_ranks_by_similarity() {
        let base = vec![unit(0), unit(1), unit(2)];
        let neighbors = top_k_neighbors(&unit(1), &base, 2);
        assert_eq!(neighbors.len(), 2);
        assert_eq!(neighbors[0].0, 1);
        assert!((neighbors[0].1 - 1.0).abs() < 1e-6);
    }

    #[test]
    fn top_k_handles_edges() {
        let base = vec![unit(0)];
        assert_eq!(top_k_neighbors(&unit(0), &base, 0), vec![]);
        assert_eq!(top_k_neighbors(&unit(0), &[], 3), vec![]);
        assert_eq!(top_k_neighbors(&unit(0), &base, 10).len(), 1);
    }
}
