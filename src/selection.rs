use std::collections::HashMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::config::{FolderState, FolderStateEntry};
use crate::quality::{MediaFacts, QualityCriteria};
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

/// Whether `path` is inside `folder`, comparing normalized absolute paths.
///
/// Windows paths compare case-insensitively: a folder typed as
/// `D:/Originals` still matches `d:\originals\sub` from a scan.
pub fn is_under(path: &std::path::Path, folder: &std::path::Path) -> bool {
    // Absolute paths need no absolutization, which re-walks every component.
    if path.is_absolute() && folder.is_absolute() {
        return normalized_starts_with(path, folder);
    }
    match (std::path::absolute(path), std::path::absolute(folder)) {
        (Ok(path), Ok(folder)) => normalized_starts_with(&path, &folder),
        _ => normalized_starts_with(path, folder),
    }
}

#[cfg(windows)]
fn normalized_starts_with(path: &std::path::Path, folder: &std::path::Path) -> bool {
    let components = |path: &std::path::Path| {
        path.components()
            .map(|component| component.as_os_str().to_string_lossy().to_lowercase())
            .collect::<Vec<_>>()
    };
    components(path).starts_with(&components(folder))
}

#[cfg(not(windows))]
fn normalized_starts_with(path: &std::path::Path, folder: &std::path::Path) -> bool {
    path.starts_with(folder)
}

/// Whether `path` is inside one of the protected folders.
pub fn is_under_any(path: &std::path::Path, folders: &[std::path::PathBuf]) -> bool {
    folders.iter().any(|folder| is_under(path, folder))
}

/// Picks the keeper of one group: an explicit choice that is still a member
/// wins, then the first member under an originals folder (folders in order,
/// paths sorted), then the best-quality member, then the first path.
pub fn effective_keeper_protected(
    paths: &[std::path::PathBuf],
    facts: &[crate::quality::MediaFacts],
    criteria: &crate::quality::QualityCriteria,
    explicit: Option<&std::path::Path>,
    protected: &[std::path::PathBuf],
) -> Option<std::path::PathBuf> {
    if let Some(explicit) = explicit {
        if paths.iter().any(|path| path == explicit) {
            return Some(explicit.to_path_buf());
        }
    }
    for folder in protected {
        if let Some(path) = paths.iter().filter(|path| is_under(path, folder)).min() {
            return Some(path.clone());
        }
    }
    if let Some(index) = criteria.best_index(facts) {
        if let Some(path) = paths.get(index) {
            return Some(path.clone());
        }
    }
    paths.first().cloned()
}

/// Picks the keeper of one group: an explicit choice that is still a member
/// wins, otherwise the best-quality member, otherwise the first path.
pub fn effective_keeper(
    paths: &[std::path::PathBuf],
    facts: &[crate::quality::MediaFacts],
    criteria: &crate::quality::QualityCriteria,
    explicit: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    effective_keeper_protected(paths, facts, criteria, explicit, &[])
}

/// Selected paths that may be moved while every group keeps its keeper.
///
/// A group without an explicit keeper protects its first member, so a full
/// selection never empties a group. Paths under `protected` folders are never
/// movable.
pub fn movable_paths_protected(
    groups: &[NearDuplicateGroup],
    selected: &std::collections::HashSet<std::path::PathBuf>,
    keepers: &[Option<std::path::PathBuf>],
    protected: &[std::path::PathBuf],
) -> Vec<std::path::PathBuf> {
    let mut movable = Vec::new();
    for (index, group) in groups.iter().enumerate() {
        let keeper = group_keeper(
            &group.paths,
            keepers.get(index).and_then(|keeper| keeper.as_deref()),
        );
        for path in &group.paths {
            if selected.contains(path)
                && Some(path.as_path()) != keeper
                && !is_under_any(path, protected)
            {
                movable.push(path.clone());
            }
        }
    }
    movable.sort();
    movable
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
    movable_paths_protected(groups, selected, keepers, &[])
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

/// What is known about one group member: its file size and media facts.
#[derive(Clone, Debug)]
pub struct MemberInfo {
    pub size: u64,
    pub media: MediaFacts,
}

/// How [`auto_keepers`] picks the keeper of each group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum KeepStrategy {
    Best,
    Smallest,
    Oldest,
    Newest,
}

impl KeepStrategy {
    /// Display name used by settings and the toolbar.
    pub fn label(self) -> &'static str {
        match self {
            Self::Best => "Best",
            Self::Smallest => "Smallest",
            Self::Oldest => "Oldest",
            Self::Newest => "Newest",
        }
    }
}

/// Keeper chosen for each group by `strategy`, one entry per group.
///
/// Members missing from `members` are never candidates, so a group with no
/// known member yields `None`. Ties go to the first member in group order, and
/// a member without a modified time ranks last for `Oldest`/`Newest`.
pub fn auto_keepers(
    groups: &[NearDuplicateGroup],
    members: &HashMap<PathBuf, MemberInfo>,
    criteria: &QualityCriteria,
    strategy: KeepStrategy,
) -> Vec<Option<PathBuf>> {
    groups
        .iter()
        .map(|group| {
            let known: Vec<(usize, &MemberInfo)> = group
                .paths
                .iter()
                .enumerate()
                .filter_map(|(index, path)| Some((index, members.get(path)?)))
                .collect();
            let keeper = match strategy {
                KeepStrategy::Best => {
                    let facts: Vec<MediaFacts> =
                        known.iter().map(|(_, info)| info.media.clone()).collect();
                    criteria
                        .best_index(&facts)
                        .and_then(|best| known.get(best))
                        .map(|&(index, _)| index)
                }
                KeepStrategy::Smallest => known
                    .iter()
                    .min_by_key(|(_, info)| info.size)
                    .map(|&(index, _)| index),
                KeepStrategy::Oldest | KeepStrategy::Newest => {
                    let mut picked: Option<(usize, i64)> = None;
                    for &(index, info) in &known {
                        let Some(millis) = info.media.modified_millis else {
                            continue;
                        };
                        let better = match picked {
                            None => true,
                            Some((_, current)) if strategy == KeepStrategy::Oldest => millis < current,
                            Some((_, current)) => millis > current,
                        };
                        if better {
                            picked = Some((index, millis));
                        }
                    }
                    picked
                        .map(|(index, _)| index)
                        .or_else(|| known.first().map(|&(index, _)| index))
                }
            };
            keeper.map(|index| group.paths[index].clone())
        })
        .collect()
}

/// Effective folder state of `path`: the deepest folder containing it wins.
///
/// `states` and the runtime `reference_folders` (always Reference) are merged
/// at query time, so a chip added in the GUI applies immediately and a deeper
/// Normal entry can override a parent Reference. At equal depth the reference
/// chips win, matching what the GUI shows.
pub fn folder_state_of(
    path: &std::path::Path,
    states: &[FolderStateEntry],
    reference_folders: &[std::path::PathBuf],
) -> FolderState {
    let mut best: Option<(usize, FolderState)> = None;
    let mut consider = |folder: &std::path::Path, state: FolderState| {
        if !is_under(path, folder) {
            return;
        }
        let depth = std::path::absolute(folder)
            .map(|folder| folder.components().count())
            .unwrap_or_else(|_| folder.components().count());
        if best.is_none_or(|(best_depth, _)| depth >= best_depth) {
            best = Some((depth, state));
        }
    };
    for entry in states {
        consider(&entry.path, entry.state);
    }
    for folder in reference_folders {
        consider(folder, FolderState::Reference);
    }
    best.map_or(FolderState::Normal, |(_, state)| state)
}

/// A pair may be reported unless both files are in Reference folders.
pub fn pair_allowed_by_folder_state(
    a: &std::path::Path,
    b: &std::path::Path,
    states: &[FolderStateEntry],
    reference_folders: &[std::path::PathBuf],
) -> bool {
    !(folder_state_of(a, states, reference_folders) == FolderState::Reference
        && folder_state_of(b, states, reference_folders) == FolderState::Reference)
}

/// A pair may be reported unless both files live under reference folders.
pub fn pair_allowed_by_reference(
    a: &std::path::Path,
    b: &std::path::Path,
    reference_folders: &[std::path::PathBuf],
) -> bool {
    pair_allowed_by_folder_state(a, b, &[], reference_folders)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quality::{MediaFacts, QualityCriteria};
    use std::collections::{HashMap, HashSet};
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
    fn originals_win_the_keeper_choice() {
        let paths = vec![PathBuf::from("work/a.mp4"), PathBuf::from("backup/a.mp4")];
        let facts = vec![MediaFacts::default(), MediaFacts::default()];
        let originals = vec![PathBuf::from("backup")];
        assert_eq!(
            effective_keeper_protected(&paths, &facts, &QualityCriteria::default(), None, &originals),
            Some(PathBuf::from("backup/a.mp4"))
        );
    }

    #[test]
    fn originals_are_never_movable() {
        let groups = [NearDuplicateGroup { paths: vec!["backup/a".into(), "work/a".into()], difference: 0.0 }];
        let selected: HashSet<PathBuf> = groups[0].paths.iter().cloned().collect();
        let originals = vec![PathBuf::from("backup")];
        let movable = movable_paths_protected(&groups, &selected, &[None], &originals);
        assert_eq!(movable, vec![PathBuf::from("work/a")]);
    }

    #[test]
    fn originals_are_never_movable_even_when_not_the_keeper() {
        let groups = [group(&["work/a", "backup/a"])];
        let keepers = [Some(PathBuf::from("work/a"))];
        let all = selected(&["work/a", "backup/a"]);
        assert_eq!(
            movable_paths_protected(&groups, &all, &keepers, &[PathBuf::from("backup")]),
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn originals_protect_their_contents() {
        let originals = [PathBuf::from("C:/library")];
        assert!(is_under_any(Path::new("C:/library/a.mp4"), &originals));
        assert!(is_under_any(Path::new("C:/library/sub/a.mp4"), &originals));
        // A sibling sharing the name prefix is not protected.
        assert!(!is_under_any(Path::new("C:/library2/a.mp4"), &originals));
        assert!(!is_under_any(Path::new("C:/downloads/a.mp4"), &originals));
        // A relative originals folder still matches an absolute scanned path.
        let relative = [PathBuf::from("backup")];
        let absolute = std::env::current_dir().unwrap().join("backup").join("a.mp4");
        assert!(is_under_any(&absolute, &relative));
    }

    #[cfg(windows)]
    #[test]
    fn originals_match_case_insensitively_on_windows() {
        let originals = [PathBuf::from("D:/Originals")];
        assert!(is_under_any(Path::new("d:/originals/sub/a.mp4"), &originals));
        assert!(!is_under_any(Path::new("D:/Originals2/a.mp4"), &originals));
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

    #[test]
    fn longest_folder_state_wins_and_normal_overrides() {
        let states = vec![
            FolderStateEntry { path: PathBuf::from("C:/library"), state: FolderState::Reference },
            FolderStateEntry { path: PathBuf::from("C:/library/drafts"), state: FolderState::Normal },
        ];
        assert_eq!(folder_state_of(Path::new("C:/library/a.mp4"), &states, &[]), FolderState::Reference);
        assert_eq!(folder_state_of(Path::new("C:/library/drafts/a.mp4"), &states, &[]), FolderState::Normal);
        assert_eq!(folder_state_of(Path::new("C:/elsewhere/a.mp4"), &states, &[]), FolderState::Normal);
    }

    #[test]
    fn reference_folders_are_merged_at_query_time() {
        let runtime = vec![PathBuf::from("C:/masters")];
        assert_eq!(folder_state_of(Path::new("C:/masters/a.mp4"), &[], &runtime), FolderState::Reference);
    }

    fn member(size: u64, width: u32, height: u32, modified: Option<i64>) -> MemberInfo {
        MemberInfo {
            size,
            media: MediaFacts {
                width: Some(width),
                height: Some(height),
                modified_millis: modified,
                ..MediaFacts::default()
            },
        }
    }

    #[test]
    fn auto_keepers_picks_by_strategy() {
        let groups = [group(&["a.mp4", "b.mp4", "c.mp4"])];
        let members = HashMap::from([
            (PathBuf::from("a.mp4"), member(30, 1280, 720, Some(300))),
            (PathBuf::from("b.mp4"), member(10, 1920, 1080, Some(100))),
            (PathBuf::from("c.mp4"), member(20, 640, 480, Some(200))),
        ]);
        let criteria = QualityCriteria::default();
        let keep = |strategy| auto_keepers(&groups, &members, &criteria, strategy);
        assert_eq!(keep(KeepStrategy::Best), vec![Some(PathBuf::from("b.mp4"))], "1080p");
        assert_eq!(keep(KeepStrategy::Smallest), vec![Some(PathBuf::from("b.mp4"))], "size 10");
        assert_eq!(keep(KeepStrategy::Oldest), vec![Some(PathBuf::from("b.mp4"))], "mtime 100");
        assert_eq!(keep(KeepStrategy::Newest), vec![Some(PathBuf::from("a.mp4"))], "mtime 300");
    }

    #[test]
    fn auto_keepers_maps_best_back_to_the_group_index() {
        // "unknown.mp4" has no info, so the best known member is the 3rd path
        // while being index 1 of the known-only facts.
        let groups = [group(&["unknown.mp4", "low.mp4", "high.mp4"])];
        let members = HashMap::from([
            (PathBuf::from("low.mp4"), member(10, 640, 480, Some(1))),
            (PathBuf::from("high.mp4"), member(20, 1920, 1080, Some(2))),
        ]);
        assert_eq!(
            auto_keepers(&groups, &members, &QualityCriteria::default(), KeepStrategy::Best),
            vec![Some(PathBuf::from("high.mp4"))]
        );
    }

    #[test]
    fn auto_keepers_is_none_without_member_info() {
        let groups = [group(&["a.mp4", "b.mp4"])];
        let members = HashMap::new();
        for strategy in [
            KeepStrategy::Best,
            KeepStrategy::Smallest,
            KeepStrategy::Oldest,
            KeepStrategy::Newest,
        ] {
            assert_eq!(
                auto_keepers(&groups, &members, &QualityCriteria::default(), strategy),
                vec![None]
            );
        }
    }

    #[test]
    fn auto_keepers_date_strategies_rank_missing_mtime_last() {
        let groups = [group(&["unknown.mp4", "old.mp4", "new.mp4"])];
        let members = HashMap::from([
            (PathBuf::from("unknown.mp4"), member(10, 640, 480, None)),
            (PathBuf::from("old.mp4"), member(20, 640, 480, Some(100))),
            (PathBuf::from("new.mp4"), member(30, 640, 480, Some(200))),
        ]);
        let criteria = QualityCriteria::default();
        assert_eq!(
            auto_keepers(&groups, &members, &criteria, KeepStrategy::Oldest),
            vec![Some(PathBuf::from("old.mp4"))]
        );
        assert_eq!(
            auto_keepers(&groups, &members, &criteria, KeepStrategy::Newest),
            vec![Some(PathBuf::from("new.mp4"))]
        );
    }

    #[test]
    fn auto_keepers_keeps_the_first_member_on_date_ties() {
        let groups = [group(&["a.mp4", "b.mp4"])];
        let members = HashMap::from([
            (PathBuf::from("a.mp4"), member(10, 640, 480, Some(100))),
            (PathBuf::from("b.mp4"), member(20, 640, 480, Some(100))),
        ]);
        let criteria = QualityCriteria::default();
        assert_eq!(
            auto_keepers(&groups, &members, &criteria, KeepStrategy::Newest),
            vec![Some(PathBuf::from("a.mp4"))]
        );
    }
}
