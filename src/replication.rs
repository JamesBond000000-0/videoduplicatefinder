use std::collections::HashSet;
use std::path::PathBuf;

use crate::scan::NearDuplicateGroup;

/// What a library looks like at a desired replication count.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ReplicationReport {
    /// Extra copies beyond `keep`, per over-replicated group.
    pub extra_copies: Vec<PathBuf>,
    /// Groups with fewer members than `keep`.
    pub under_replicated: Vec<Vec<PathBuf>>,
    /// Files that belong to no group at all.
    pub unique: Vec<PathBuf>,
}

/// `entries` is every scanned path; `groups` are the near-duplicate groups.
///
/// A group with more than `keep` members contributes everything after its
/// first `keep` paths (group order preserved) to `extra_copies`; a group with
/// fewer contributes its whole path list to `under_replicated`. With
/// `keep == 0` every grouped file is therefore an extra copy.
pub fn replication_report(
    entries: &[PathBuf],
    groups: &[NearDuplicateGroup],
    keep: usize,
) -> ReplicationReport {
    let mut report = ReplicationReport::default();
    let mut grouped = HashSet::new();
    for group in groups {
        grouped.extend(group.paths.iter().cloned());
        if group.paths.len() > keep {
            report
                .extra_copies
                .extend(group.paths.iter().skip(keep).cloned());
        } else if group.paths.len() < keep {
            report.under_replicated.push(group.paths.clone());
        }
    }
    report.unique = entries
        .iter()
        .filter(|entry| !grouped.contains(*entry))
        .cloned()
        .collect();
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn group(paths: &[&str]) -> NearDuplicateGroup {
        NearDuplicateGroup {
            paths: paths.iter().map(PathBuf::from).collect(),
            difference: 0.0,
        }
    }

    fn paths(items: &[&str]) -> Vec<PathBuf> {
        items.iter().map(PathBuf::from).collect()
    }

    #[test]
    fn keep_two_marks_the_third_member_extra() {
        let entries = paths(&["a", "b", "c", "d", "e"]);
        let groups = [group(&["a", "b", "c"]), group(&["d", "e"])];
        let report = replication_report(&entries, &groups, 2);
        assert_eq!(report.extra_copies, paths(&["c"]));
        assert!(report.under_replicated.is_empty());
        assert!(report.unique.is_empty());
    }

    #[test]
    fn keep_three_flags_the_small_group() {
        let entries = paths(&["a", "b", "c", "d", "e"]);
        let groups = [group(&["a", "b", "c"]), group(&["d", "e"])];
        let report = replication_report(&entries, &groups, 3);
        assert!(report.extra_copies.is_empty());
        assert_eq!(report.under_replicated, vec![paths(&["d", "e"])]);
        assert!(report.unique.is_empty());
    }

    #[test]
    fn ungrouped_entry_is_unique() {
        let entries = paths(&["a", "b", "c", "d", "e", "f"]);
        let groups = [group(&["a", "b", "c"]), group(&["d", "e"])];
        let report = replication_report(&entries, &groups, 2);
        assert_eq!(report.extra_copies, paths(&["c"]));
        assert!(report.under_replicated.is_empty());
        assert_eq!(report.unique, paths(&["f"]));
    }

    #[test]
    fn keep_one_keeps_only_the_first_member() {
        let entries = paths(&["a", "b", "c", "d", "e"]);
        let groups = [group(&["a", "b", "c"]), group(&["d", "e"])];
        let report = replication_report(&entries, &groups, 1);
        assert_eq!(report.extra_copies, paths(&["b", "c", "e"]));
        assert!(report.under_replicated.is_empty());
        assert!(report.unique.is_empty());
    }

    #[test]
    fn exact_replication_is_reported_nowhere() {
        let entries = paths(&["a", "b"]);
        let groups = [group(&["a", "b"])];
        let report = replication_report(&entries, &groups, 2);
        assert!(report.extra_copies.is_empty());
        assert!(report.under_replicated.is_empty());
        assert!(report.unique.is_empty());
    }

    #[test]
    fn group_paths_do_not_need_to_be_entries() {
        let groups = [group(&["a", "b"])];
        let report = replication_report(&[], &groups, 3);
        assert!(report.extra_copies.is_empty());
        assert_eq!(report.under_replicated, vec![paths(&["a", "b"])]);
        assert!(report.unique.is_empty());
    }

    #[test]
    fn empty_inputs_produce_an_empty_report() {
        let report = replication_report(&[], &[], 2);
        assert_eq!(report, ReplicationReport::default());
    }
}
