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
    use std::collections::HashSet;
    use std::path::PathBuf;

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
