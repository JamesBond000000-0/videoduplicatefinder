use crate::scan::NearDuplicateGroup;

/// Marks which files may be moved out of a group without emptying it.
///
/// Given the current selection, returns the selected paths that are safe to
/// move: every affected group keeps at least one member. When every member of
/// a group is selected, the first one (groups are path-sorted) is protected.
pub fn movable_paths(
    groups: &[NearDuplicateGroup],
    selected: &std::collections::HashSet<std::path::PathBuf>,
) -> Vec<std::path::PathBuf> {
    let mut movable = Vec::new();
    for group in groups {
        let selected_count = group
            .paths
            .iter()
            .filter(|path| selected.contains(*path))
            .count();
        let protected = if selected_count >= group.paths.len() {
            group.paths.first()
        } else {
            None
        };
        for path in &group.paths {
            if selected.contains(path) && Some(path) != protected {
                movable.push(path.clone());
            }
        }
    }
    movable.sort();
    movable
}

/// Selects every member except the keeper (the first path) of each group.
pub fn select_all_but_keeper(
    groups: &[NearDuplicateGroup],
) -> std::collections::HashSet<std::path::PathBuf> {
    let mut selected = std::collections::HashSet::new();
    for group in groups {
        for path in group.paths.iter().skip(1) {
            selected.insert(path.clone());
        }
    }
    selected
}

/// The keeper actually used for one group: the explicit choice when it is
/// still a member, otherwise the first path.
fn group_keeper<'a>(
    paths: &'a [std::path::PathBuf],
    keeper: Option<&'a std::path::Path>,
) -> Option<&'a std::path::Path> {
    keeper
        .filter(|keeper| paths.iter().any(|path| path.as_path() == *keeper))
        .or_else(|| paths.first().map(|path| path.as_path()))
}

/// Picks the keeper of one group: an explicit choice that is still a member
/// wins, otherwise the best-quality member, otherwise the first path.
pub fn effective_keeper(
    paths: &[std::path::PathBuf],
    facts: &[crate::quality::MediaFacts],
    criteria: &crate::quality::QualityCriteria,
    explicit: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    if let Some(explicit) = explicit {
        if paths.iter().any(|path| path == explicit) {
            return Some(explicit.to_path_buf());
        }
    }
    if let Some(index) = criteria.best_index(facts) {
        if let Some(path) = paths.get(index) {
            return Some(path.clone());
        }
    }
    paths.first().cloned()
}

/// Selected paths that may be moved while every group keeps its keeper.
///
/// A group without an explicit keeper protects its first member, so a full
/// selection never empties a group.
pub fn movable_paths_for(
    groups: &[NearDuplicateGroup],
    selected: &std::collections::HashSet<std::path::PathBuf>,
    keepers: &[Option<std::path::PathBuf>],
) -> Vec<std::path::PathBuf> {
    let mut movable = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        let keeper = group_keeper(
            &group.paths,
            keepers.get(index).and_then(|keeper| keeper.as_deref()),
        );
        for path in &group.paths {
            if selected.contains(path) && Some(path.as_path()) != keeper {
                movable.push(path.clone());
            }
        }
    }
    movable.sort();
    movable
}

/// Selects every member except the keeper of each group (explicit keeper,
/// else the first path).
pub fn select_all_but(
    groups: &[NearDuplicateGroup],
    keepers: &[Option<std::path::PathBuf>],
) -> std::collections::HashSet<std::path::PathBuf> {
    let mut selected = std::collections::HashSet::new();
    for (index, group) in groups.iter().enumerate() {
        let keeper = group_keeper(
            &group.paths,
            keepers.get(index).and_then(|keeper| keeper.as_deref()),
        );
        for path in &group.paths {
            if Some(path.as_path()) != keeper {
                selected.insert(path.clone());
            }
        }
    }
    selected
}

/// A pair may be reported unless both files live under reference folders.
pub fn pair_allowed_by_reference(
    a: &std::path::Path,
    b: &std::path::Path,
    reference_folders: &[std::path::PathBuf],
) -> bool {
    let in_reference =
        |path: &std::path::Path| reference_folders.iter().any(|folder| path.starts_with(folder));
    !(in_reference(a) && in_reference(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality::{MediaFacts, QualityCriteria};
    use std::collections::HashSet;
    use std::path::{Path, PathBuf};

    fn group(paths: &[&str]) -> NearDuplicateGroup {
        NearDuplicateGroup {
            paths: paths.iter().map(PathBuf::from).collect(),
            difference: 0.0,
        }
    }

    fn selected(paths: &[&str]) -> HashSet<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn nothing_selected_means_nothing_movable() {
        let groups = [group(&["a.mp4", "b.mp4"])];
        assert!(movable_paths(&groups, &HashSet::new()).is_empty());
    }

    #[test]
    fn one_of_two_selected_is_movable() {
        let groups = [group(&["a.mp4", "b.mp4"])];
        assert_eq!(
            movable_paths(&groups, &selected(&["a.mp4"])),
            vec![PathBuf::from("a.mp4")]
        );
    }

    #[test]
    fn all_selected_protects_the_first_member() {
        let groups = [group(&["a.mp4", "b.mp4"])];
        assert_eq!(
            movable_paths(&groups, &selected(&["a.mp4", "b.mp4"])),
            vec![PathBuf::from("b.mp4")]
        );
    }

    #[test]
    fn selection_outside_groups_is_not_movable() {
        let groups = [group(&["a.mp4", "b.mp4"])];
        assert!(movable_paths(&groups, &selected(&["x.mp4"])).is_empty());
    }

    #[test]
    fn multiple_groups_are_merged_and_sorted() {
        let groups = [group(&["a.mp4", "b.mp4"]), group(&["c.mp4", "d.mp4"])];
        assert_eq!(
            movable_paths(&groups, &selected(&["b.mp4", "d.mp4", "a.mp4", "c.mp4"])),
            vec![
                PathBuf::from("b.mp4"),
                PathBuf::from("d.mp4")
            ]
        );
    }

    #[test]
    fn select_all_but_keeper_marks_every_non_keeper() {
        let groups = [group(&["a.mp4", "b.mp4", "c.mp4"]), group(&["d.mp4", "e.mp4"])];
        let auto = select_all_but_keeper(&groups);
        assert_eq!(
            auto,
            selected(&["b.mp4", "c.mp4", "e.mp4"]),
            "first path of each group is the keeper"
        );
        // With the auto selection, the keeper is never movable away.
        assert_eq!(
            movable_paths(&groups, &auto),
            vec![
                PathBuf::from("b.mp4"),
                PathBuf::from("c.mp4"),
                PathBuf::from("e.mp4")
            ]
        );
    }

    #[test]
    fn explicit_keeper_wins_over_quality() {
        let paths = vec![PathBuf::from("a.mp4"), PathBuf::from("b.mp4")];
        let facts = vec![
            MediaFacts {
                width: Some(1920),
                height: Some(1080),
                ..MediaFacts::default()
            },
            MediaFacts::default(),
        ];
        let criteria = QualityCriteria::default();
        assert_eq!(
            effective_keeper(&paths, &facts, &criteria, Some(Path::new("b.mp4"))),
            Some(PathBuf::from("b.mp4"))
        );
        assert_eq!(
            effective_keeper(&paths, &facts, &criteria, None),
            Some(PathBuf::from("a.mp4"))
        );
    }

    #[test]
    fn stale_explicit_keeper_falls_back_to_best() {
        let paths = vec![PathBuf::from("a.mp4")];
        let facts = vec![MediaFacts::default()];
        assert_eq!(
            effective_keeper(
                &paths,
                &facts,
                &QualityCriteria::default(),
                Some(Path::new("gone.mp4"))
            ),
            Some(PathBuf::from("a.mp4"))
        );
    }

    #[test]
    fn movable_paths_never_include_the_keeper() {
        let groups = vec![NearDuplicateGroup {
            paths: vec!["a".into(), "b".into()],
            difference: 1.0,
        }];
        let selected: HashSet<PathBuf> = groups[0].paths.iter().cloned().collect();
        let keepers = vec![Some(PathBuf::from("b"))];
        assert_eq!(
            movable_paths_for(&groups, &selected, &keepers),
            vec![PathBuf::from("a")]
        );
        assert_eq!(
            select_all_but(&groups, &keepers),
            HashSet::from([PathBuf::from("a")])
        );
    }

    #[test]
    fn no_keeper_entry_protects_the_first_member() {
        let groups = [group(&["a.mp4", "b.mp4"])];
        let keepers = vec![None];
        assert_eq!(select_all_but(&groups, &keepers), selected(&["b.mp4"]));
        assert_eq!(
            movable_paths_for(&groups, &selected(&["a.mp4", "b.mp4"]), &keepers),
            vec![PathBuf::from("b.mp4")]
        );
    }

    #[test]
    fn reference_folders_protect_their_contents() {
        let reference = [PathBuf::from("C:/library")];
        // Both under the reference folder: no comparison.
        assert!(!pair_allowed_by_reference(
            std::path::Path::new("C:/library/a.mp4"),
            std::path::Path::new("C:/library/sub/b.mp4"),
            &reference
        ));
        // One outside: compared.
        assert!(pair_allowed_by_reference(
            std::path::Path::new("C:/library/a.mp4"),
            std::path::Path::new("C:/downloads/b.mp4"),
            &reference
        ));
        // No reference folders: everything allowed.
        assert!(pair_allowed_by_reference(
            std::path::Path::new("C:/x/a.mp4"),
            std::path::Path::new("C:/x/b.mp4"),
            &[]
        ));
    }
}
