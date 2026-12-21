use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::quarantine::{copy_file, move_file, move_to_quarantine_if_unchanged};
use crate::report::ReportData;
use crate::scan::{mtime_millis, NearDuplicateGroup};
use crate::selection::{is_under, is_under_any, select_all_but};

/// What should happen to one planned file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAction {
    MoveToQuarantine,
    MoveTo(PathBuf),
    CopyTo(PathBuf),
    Rename,
    Trash,
    Delete,
}

/// One file with the action chosen for it and the scanned facts used to
/// re-verify it before a destructive operation.
#[derive(Debug, Clone, PartialEq)]
pub struct PlannedAction {
    pub path: PathBuf,
    pub action: FileAction,
    pub size: u64,
    pub mtime: i64,
}

/// The full set of actions to run, plus the bytes they would reclaim.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActionPlan {
    pub actions: Vec<PlannedAction>,
    pub reclaimed_bytes: u64,
}

/// Outcome of running an [`ActionPlan`].
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ActionReport {
    pub done: Vec<PathBuf>,
    pub failed: Vec<(PathBuf, String)>,
    pub reclaimed_bytes: u64,
}

/// Key used to detect destination-name collisions: Windows paths compare
/// case-insensitively, so the key is case-folded there.
fn collision_key(path: &Path) -> String {
    let text = path.to_string_lossy();
    #[cfg(windows)]
    {
        text.to_lowercase()
    }
    #[cfg(not(windows))]
    {
        text.into_owned()
    }
}

/// First free name for `file` in `dir`: its own name, then `" (n)"` before the
/// extension. `taken` holds the names already reserved.
fn per_file_destination(dir: &Path, file: &Path, taken: &mut HashSet<String>) -> PathBuf {
    let name = file.file_name().unwrap_or(file.as_os_str());
    let stem = file.file_stem().unwrap_or(name);
    let extension = file.extension();
    let mut index = 0u32;
    loop {
        let candidate_name = if index == 0 {
            name.to_os_string()
        } else if let Some(extension) = extension {
            let mut candidate = stem.to_os_string();
            candidate.push(format!(" ({index})."));
            candidate.push(extension);
            candidate
        } else {
            let mut candidate = stem.to_os_string();
            candidate.push(format!(" ({index})"));
            candidate
        };
        let candidate = dir.join(candidate_name);
        if taken.insert(collision_key(&candidate)) {
            return candidate;
        }
        index += 1;
    }
}

/// Names already used in `dir`, keyed like [`collision_key`].
fn reserved_names(dir: &Path) -> HashSet<String> {
    let mut taken = HashSet::new();
    // Reserving names only reads the directory: planning (the default dry
    // run) must not touch the filesystem.
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            taken.insert(collision_key(&entry.path()));
        }
    }
    taken
}

/// `path`'s folder and the names reserved in it, `path` itself included so a
/// rename never resolves to its own source.
fn sibling_names(path: &Path) -> (PathBuf, HashSet<String>) {
    let parent = path.parent().unwrap_or(Path::new("")).to_path_buf();
    let mut taken = reserved_names(&parent);
    taken.insert(collision_key(path));
    (parent, taken)
}

/// Builds the plan for `groups`.
///
/// Every keeper is protected - `keepers[i]`, or the group's first path when
/// there is none - even when the same path is a duplicate in another group.
/// Only selected, unprotected paths are planned, each path at most once; paths
/// under `protected_folders` (originals) are never planned.
/// `facts` maps a path to its scanned `(size, mtime)`; unknown paths get
/// `(0, 0)`. `MoveTo(dir)` and `CopyTo(dir)` are expanded per file into
/// `dir/<name>`, with a `" (n)"` suffix on collision; planning never creates
/// anything, execution creates the directory. `Rename` reserves its free
/// numbered name in the file's own folder when it runs.
/// Actions are sorted by path.
pub fn plan(
    groups: &[NearDuplicateGroup],
    keepers: &[Option<PathBuf>],
    selected: &HashSet<PathBuf>,
    action: FileAction,
    facts: &HashMap<PathBuf, (u64, i64)>,
    protected_folders: &[PathBuf],
) -> ActionPlan {
    let protected: HashSet<PathBuf> = groups
        .iter()
        .enumerate()
        .filter_map(|(index, group)| {
            keepers
                .get(index)
                .and_then(Option::as_ref)
                .cloned()
                .or_else(|| group.paths.first().cloned())
        })
        .collect();

    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut actions = Vec::new();
    // move-to and copy-to plan one destination per file: using the bare
    // directory path for every file would overwrite all but the last one.
    let mut taken: HashSet<String> = match &action {
        FileAction::MoveTo(dir) | FileAction::CopyTo(dir) => reserved_names(dir),
        _ => HashSet::new(),
    };
    for group in groups {
        for path in &group.paths {
            if !selected.contains(path)
                || protected.contains(path)
                || is_under_any(path, protected_folders)
                || !seen.insert(path.clone())
            {
                continue;
            }
            let (size, mtime) = facts.get(path).copied().unwrap_or((0, 0));
            let planned_action = match &action {
                FileAction::MoveTo(dir) => {
                    FileAction::MoveTo(per_file_destination(dir, path, &mut taken))
                }
                FileAction::CopyTo(dir) => {
                    FileAction::CopyTo(per_file_destination(dir, path, &mut taken))
                }
                other => other.clone(),
            };
            actions.push(PlannedAction {
                path: path.clone(),
                action: planned_action,
                size,
                mtime,
            });
        }
    }
    actions.sort_by(|left, right| left.path.cmp(&right.path));

    ActionPlan {
        // A copy or a rename keeps the source: only an action that removes
        // the file from where it was planned reclaims its bytes.
        reclaimed_bytes: actions
            .iter()
            .filter(|planned| reclaims_source(&planned.action))
            .map(|planned| planned.size)
            .sum(),
        actions,
    }
}

/// Whether running `action` removes the file from where it was planned. A
/// copy or a rename leaves it in place.
fn reclaims_source(action: &FileAction) -> bool {
    matches!(
        action,
        FileAction::MoveToQuarantine
            | FileAction::Trash
            | FileAction::Delete
            | FileAction::MoveTo(_)
    )
}

/// Runs `plan` below `root`, or only reports it when `dry_run` is set.
///
/// A failure is recorded in [`ActionReport::failed`] and never stops the
/// remaining actions.
pub fn execute(root: &Path, plan: &ActionPlan, dry_run: bool) -> ActionReport {
    let roots = [root.to_path_buf()];
    execute_in_roots(&roots, plan, dry_run)
}

/// Whether a path is still there: known from `facts`, or asked from the disk
/// when metadata could not be read. An unreadable path counts as present, so
/// it is never treated as a missing keeper.
fn still_exists(path: &Path, facts: &HashMap<PathBuf, (u64, i64)>) -> bool {
    facts.contains_key(path) || path.try_exists().unwrap_or(true)
}

/// Builds the plan for a saved report: every member except each group's
/// keeper, with the report's originals folders and `extra_protected_folders`
/// protected.
///
/// The report is the safety baseline: a member whose current `(size, mtime)`
/// in `facts` differs from its saved entry is skipped with a warning, as is a
/// member that is gone. The keeper of a group is its saved
/// `SessionGroup::keeper` while that still exists, otherwise the first member
/// that does; a group with no member left on disk is dropped. `facts` maps a
/// path to its current `(size, mtime)`, used to re-verify each file before a
/// destructive action.
pub fn plan_from_report(
    report: &ReportData,
    action: FileAction,
    facts: &HashMap<PathBuf, (u64, i64)>,
    extra_protected_folders: &[PathBuf],
) -> ActionPlan {
    // Size and mtime each member had when the report was saved.
    let saved_facts: HashMap<&str, (u64, i64)> = report
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), (entry.size, entry.mtime)))
        .collect();
    let mut groups = Vec::new();
    let mut keepers = Vec::new();
    for (saved, group) in report.groups.iter().zip(report.near_groups()) {
        // Never protect a path that is gone: the group would then be emptied.
        let keeper = saved
            .keeper
            .as_ref()
            .map(PathBuf::from)
            .filter(|keeper| group.paths.contains(keeper) && still_exists(keeper, facts))
            .or_else(|| {
                group
                    .paths
                    .iter()
                    .find(|path| still_exists(path, facts))
                    .cloned()
            });
        let Some(keeper) = keeper else { continue };
        let mut paths = Vec::new();
        for path in &group.paths {
            let Some(current) = facts.get(path) else {
                eprintln!("warning: cannot re-verify {}; skipping it", path.display());
                continue;
            };
            if path != &keeper
                && saved_facts
                    .get(path.to_string_lossy().as_ref())
                    .is_some_and(|baseline| baseline != current)
            {
                eprintln!(
                    "warning: {} changed since the report was saved; skipping it",
                    path.display()
                );
                continue;
            }
            paths.push(path.clone());
        }
        if paths.len() < 2 {
            continue;
        }
        groups.push(NearDuplicateGroup {
            paths,
            difference: group.difference,
        });
        keepers.push(Some(keeper));
    }
    let selected = select_all_but(&groups, &keepers);
    let protected: Vec<PathBuf> = report
        .config
        .originals_folders
        .iter()
        .chain(extra_protected_folders)
        .cloned()
        .collect();
    plan(&groups, &keepers, &selected, action, facts, &protected)
}

/// Deepest root that contains `path`, if any; a nested root wins over its
/// parent. Matching goes through [`is_under`], so Windows paths compare
/// case-insensitively.
pub fn containing_root<'a>(roots: &'a [PathBuf], path: &Path) -> Option<&'a Path> {
    roots
        .iter()
        .filter(|root| is_under(path, root.as_path()))
        .max_by_key(|root| root.components().count())
        .map(|root| root.as_path())
}

/// Like [`execute`], but each planned path runs below the root that contains
/// it. A quarantine path under no root is reported as failed.
pub fn execute_in_roots(roots: &[PathBuf], plan: &ActionPlan, dry_run: bool) -> ActionReport {
    let mut report = ActionReport::default();
    for planned in &plan.actions {
        if dry_run {
            report.done.push(planned.path.clone());
            if reclaims_source(&planned.action) {
                report.reclaimed_bytes += planned.size;
            }
            continue;
        }
        match apply(containing_root(roots, &planned.path), planned) {
            Ok(()) => {
                report.done.push(planned.path.clone());
                if reclaims_source(&planned.action) {
                    report.reclaimed_bytes += planned.size;
                }
            }
            Err(err) => report.failed.push((planned.path.clone(), err)),
        }
    }
    report
}

/// Refuses a destination that appeared after planning, so an action never
/// overwrites a file it did not reserve.
fn ensure_destination_free(path: &Path) -> Result<(), String> {
    if path.exists() {
        return Err(format!(
            "{} appeared after planning; preview again",
            path.display()
        ));
    }
    Ok(())
}

fn apply(root: Option<&Path>, planned: &PlannedAction) -> Result<(), String> {
    match &planned.action {
        FileAction::MoveToQuarantine => {
            let root = root.ok_or_else(|| {
                format!("{} is outside the scan roots", planned.path.display())
            })?;
            move_to_quarantine_if_unchanged(root, &planned.path, planned.size, planned.mtime)
                .map(|_moved| ())
                .map_err(|err| err.to_string())
        }
        FileAction::Trash => trash::delete(&planned.path).map_err(|err| err.to_string()),
        // Permanent deletion is not recoverable: re-verify the file is still
        // the one that was previewed before removing it.
        FileAction::Delete => {
            let metadata = std::fs::metadata(&planned.path).map_err(|err| err.to_string())?;
            if metadata.len() != planned.size || mtime_millis(&metadata) != planned.mtime {
                return Err("changed since it was planned; preview again".to_string());
            }
            std::fs::remove_file(&planned.path).map_err(|err| err.to_string())
        }
        FileAction::MoveTo(destination) => {
            ensure_destination_free(destination)?;
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            }
            move_file(&planned.path, destination).map_err(|err| err.to_string())
        }
        // A copy never removes its source, so the source is left as it is.
        FileAction::CopyTo(destination) => {
            ensure_destination_free(destination)?;
            if let Some(parent) = destination.parent() {
                std::fs::create_dir_all(parent).map_err(|err| err.to_string())?;
            }
            copy_file(&planned.path, destination).map_err(|err| err.to_string())
        }
        // Plans normally expand a rename into a concrete move; a hand-built
        // plan resolves its free name here, right before the move.
        FileAction::Rename => {
            let (parent, mut taken) = sibling_names(&planned.path);
            let destination = per_file_destination(&parent, &planned.path, &mut taken);
            ensure_destination_free(&destination)?;
            move_file(&planned.path, &destination).map_err(|err| err.to_string())
        }
    }
}

/// One answer to the guided prune prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PruneChoice {
    /// Leave the group as it is (the default).
    Keep,
    /// 0-based member indexes to prune.
    Move(Vec<usize>),
    /// Pass over the group without pruning anything.
    Skip,
    /// Stop the whole selection.
    Quit,
    /// Unreadable answer: ask again.
    Invalid,
}

/// Parses one prune answer. Members are numbered from 1 on screen and from 0
/// in the result; a number outside `1..=members` makes the whole line
/// [`PruneChoice::Invalid`].
pub fn parse_prune_line(line: &str, members: usize) -> PruneChoice {
    let mut words = line.split_whitespace();
    let Some(command) = words.next() else {
        return PruneChoice::Keep;
    };
    match command {
        "k" | "keep" => PruneChoice::Keep,
        "s" | "skip" => PruneChoice::Skip,
        "q" | "quit" => PruneChoice::Quit,
        "m" | "move" => {
            let mut indexes = Vec::new();
            for word in words {
                match word.parse::<usize>() {
                    Ok(number) if (1..=members).contains(&number) => indexes.push(number - 1),
                    _ => return PruneChoice::Invalid,
                }
            }
            if indexes.is_empty() {
                PruneChoice::Invalid
            } else {
                PruneChoice::Move(indexes)
            }
        }
        _ => PruneChoice::Invalid,
    }
}

/// Asks about each group on `out` and reads the answers from `input`.
///
/// Every group is listed with its numbered members and the menu; an invalid
/// answer asks again, a move collects the chosen paths, and a quit or the end
/// of the input stops the selection. Returns the paths to prune.
pub fn prune_selection(
    groups: &[NearDuplicateGroup],
    input: &mut impl std::io::BufRead,
    out: &mut impl std::io::Write,
) -> std::io::Result<Vec<PathBuf>> {
    let mut chosen = Vec::new();
    let mut line = String::new();
    for (index, group) in groups.iter().enumerate() {
        writeln!(
            out,
            "\n[group {}] best difference {:.2}%",
            index + 1,
            group.difference * 100.0
        )?;
        for (member, path) in group.paths.iter().enumerate() {
            writeln!(out, "  [{}] {}", member + 1, path.display())?;
        }
        loop {
            write!(out, "[k]eep [m]ove [s]kip [q]uit: ")?;
            out.flush()?;
            line.clear();
            if input.read_line(&mut line)? == 0 {
                return Ok(chosen);
            }
            match parse_prune_line(&line, group.paths.len()) {
                PruneChoice::Keep | PruneChoice::Skip => break,
                PruneChoice::Move(indexes) => {
                    for index in indexes {
                        if let Some(path) = group.paths.get(index) {
                            chosen.push(path.clone());
                        }
                    }
                    break;
                }
                PruneChoice::Quit => return Ok(chosen),
                PruneChoice::Invalid => writeln!(out, "  ? use e.g. m 1 3, s, k or q")?,
            }
        }
    }
    Ok(chosen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::report::ReportData;
    use crate::scan::NearDuplicateGroup;
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;

    fn group(paths: &[&str]) -> NearDuplicateGroup {
        NearDuplicateGroup { paths: paths.iter().map(PathBuf::from).collect(), difference: 0.0 }
    }

    fn scanned_entry(path: &std::path::Path) -> crate::scan::ScannedEntry {
        let meta = std::fs::metadata(path).unwrap();
        crate::scan::ScannedEntry {
            path: path.to_path_buf(),
            kind: crate::probe::EntryKind::Video,
            duration: 1.0,
            samples: Vec::new(),
            too_dark: false,
            audio_fingerprint: None,
            size: meta.len(),
            mtime: crate::scan::mtime_millis(&meta),
            width: None,
            height: None,
            bitrate: None,
            codec: None,
            fps: None,
            captured_millis: None,
        }
    }

    fn facts_of(paths: &[&std::path::Path]) -> HashMap<PathBuf, (u64, i64)> {
        paths
            .iter()
            .map(|path| {
                let meta = std::fs::metadata(path).unwrap();
                (path.to_path_buf(), (meta.len(), crate::scan::mtime_millis(&meta)))
            })
            .collect()
    }

    #[test]
    fn plan_keeps_the_keeper_and_dedupes_paths() {
        let groups = [group(&["a", "b"]), group(&["b", "c"])];
        let keepers = [Some(PathBuf::from("a")), Some(PathBuf::from("b"))];
        let selected: HashSet<PathBuf> = ["a", "b", "c"].into_iter().map(PathBuf::from).collect();
        let facts = ["a", "b", "c"].into_iter().map(|p| (PathBuf::from(p), (10, 1))).collect();

        let plan = plan(&groups, &keepers, &selected, FileAction::MoveToQuarantine, &facts, &[]);
        // a is a keeper, b is a keeper of the second group: only c is planned.
        assert_eq!(plan.actions.iter().map(|a| a.path.clone()).collect::<Vec<_>>(), vec![PathBuf::from("c")]);
        assert_eq!(plan.reclaimed_bytes, 10);
    }

    #[test]
    fn dry_run_touches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.mp4");
        std::fs::write(&file, b"data").unwrap();
        let plan = ActionPlan {
            actions: vec![PlannedAction { path: file.clone(), action: FileAction::Delete, size: 4, mtime: 0 }],
            reclaimed_bytes: 4,
        };
        let report = execute(dir.path(), &plan, true);
        assert_eq!(report.done, vec![file.clone()]);
        assert!(file.exists());
    }

    #[test]
    fn delete_removes_and_quarantine_moves() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mp4");
        let b = dir.path().join("b.mp4");
        std::fs::write(&a, b"data").unwrap();
        std::fs::write(&b, b"data").unwrap();
        // Each file's own metadata: both actions re-verify size and mtime.
        let a_meta = std::fs::metadata(&a).unwrap();
        let b_meta = std::fs::metadata(&b).unwrap();
        let plan = ActionPlan {
            actions: vec![
                PlannedAction { path: a.clone(), action: FileAction::Delete,
                                size: a_meta.len(), mtime: crate::scan::mtime_millis(&a_meta) },
                PlannedAction { path: b.clone(), action: FileAction::MoveToQuarantine, size: 4,
                                mtime: crate::scan::mtime_millis(&b_meta) },
            ],
            reclaimed_bytes: 8,
        };
        let report = execute(dir.path(), &plan, false);
        assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
        assert!(!a.exists());
        assert!(!b.exists());
        assert!(dir.path().join(".duplicates/b.mp4").exists());
    }

    #[test]
    fn changed_file_is_refused_not_moved() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.mp4");
        std::fs::write(&file, b"data").unwrap();
        let plan = ActionPlan {
            actions: vec![PlannedAction { path: file.clone(), action: FileAction::MoveToQuarantine, size: 999, mtime: 0 }],
            reclaimed_bytes: 4,
        };
        let report = execute(dir.path(), &plan, false);
        assert_eq!(report.failed.len(), 1);
        assert!(file.exists());
    }

    #[test]
    fn changed_delete_is_refused_not_removed() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.mp4");
        std::fs::write(&file, b"data").unwrap();
        // A stale plan: the size no longer matches the file on disk.
        let plan = ActionPlan {
            actions: vec![PlannedAction { path: file.clone(), action: FileAction::Delete, size: 999, mtime: 0 }],
            reclaimed_bytes: 999,
        };
        let report = execute(dir.path(), &plan, false);
        assert!(file.exists(), "a changed file must not be permanently deleted");
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, file);
        assert!(report.failed[0].1.contains("changed since it was planned"), "{}", report.failed[0].1);
        assert!(report.done.is_empty());
        assert_eq!(report.reclaimed_bytes, 0);
    }

    #[test]
    fn plan_protects_the_first_path_when_no_keeper_is_given() {
        let groups = [group(&["a", "b"])];
        let keepers: [Option<PathBuf>; 0] = [];
        let selected: HashSet<PathBuf> = ["a", "b"].into_iter().map(PathBuf::from).collect();
        let facts = HashMap::new();

        let plan = plan(&groups, &keepers, &selected, FileAction::Delete, &facts, &[]);

        assert_eq!(plan.actions.len(), 1);
        assert_eq!(plan.actions[0].path, PathBuf::from("b"));
        // Unknown facts default to (0, 0).
        assert_eq!((plan.actions[0].size, plan.actions[0].mtime), (0, 0));
        assert_eq!(plan.reclaimed_bytes, 0);
    }

    #[test]
    fn plan_only_takes_selected_paths_and_sorts_them() {
        let groups = [group(&["b", "a", "c"])];
        let keepers = [Some(PathBuf::from("b"))];
        let selected: HashSet<PathBuf> = ["c", "a"].into_iter().map(PathBuf::from).collect();
        let facts = HashMap::new();

        let plan = plan(&groups, &keepers, &selected, FileAction::Trash, &facts, &[]);

        assert_eq!(plan.actions.iter().map(|a| a.path.clone()).collect::<Vec<_>>(),
                   vec![PathBuf::from("a"), PathBuf::from("c")]);
        assert!(plan.actions.iter().all(|a| a.action == FileAction::Trash));
    }

    #[test]
    fn plan_never_touches_protected_paths() {
        let groups = [NearDuplicateGroup { paths: vec!["backup/a".into(), "work/a".into()], difference: 0.0 }];
        let selected: HashSet<PathBuf> = groups[0].paths.iter().cloned().collect();
        let facts: HashMap<PathBuf, (u64, i64)> = groups[0].paths.iter().map(|p| (p.clone(), (10, 1))).collect();
        let plan = plan(&groups, &[None], &selected, FileAction::MoveToQuarantine, &facts, &[PathBuf::from("backup")]);
        assert_eq!(plan.actions.len(), 1);
        assert_eq!(plan.actions[0].path, PathBuf::from("work/a"));
    }

    #[test]
    fn plan_skips_protected_paths_even_when_not_the_keeper() {
        let groups = [group(&["work/a", "backup/a"])];
        let selected: HashSet<PathBuf> = groups[0].paths.iter().cloned().collect();
        let facts = HashMap::new();
        let plan = plan(
            &groups,
            &[Some(PathBuf::from("work/a"))],
            &selected,
            FileAction::Delete,
            &facts,
            &[PathBuf::from("backup")],
        );
        assert!(plan.actions.is_empty());
    }

    #[test]
    fn report_plan_keeps_each_groups_keeper() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mp4");
        let b = dir.path().join("b.mp4");
        let c = dir.path().join("c.mp4");
        for path in [&a, &b, &c] {
            std::fs::write(path, b"x").unwrap();
        }
        let group = NearDuplicateGroup {
            paths: vec![a.clone(), b.clone(), c.clone()],
            difference: 0.1,
        };
        let mut report =
            ReportData::capture(dir.path(), &Config::default(), &[], &[group], &[]);
        report.groups[0].keeper = Some(b.to_string_lossy().into_owned());
        let facts: HashMap<PathBuf, (u64, i64)> = [&a, &b, &c]
            .into_iter()
            .map(|path| {
                let meta = std::fs::metadata(path).unwrap();
                (path.clone(), (meta.len(), crate::scan::mtime_millis(&meta)))
            })
            .collect();

        let plan = plan_from_report(&report, FileAction::Delete, &facts, &[]);

        let planned: Vec<PathBuf> = plan.actions.iter().map(|action| action.path.clone()).collect();
        assert_eq!(planned, vec![a.clone(), c.clone()]);
        // dry-run leaves them, apply deletes only the planned ones
        let dry = execute(dir.path(), &plan, true);
        assert_eq!(dry.done.len(), 2);
        assert!(a.exists() && b.exists() && c.exists());
        let applied = execute(dir.path(), &plan, false);
        assert!(applied.failed.is_empty());
        assert!(b.exists() && !a.exists() && !c.exists());
    }

    #[test]
    fn report_plan_protects_originals_and_the_keeper() {
        let report_paths = ["backup/a.mp4", "work/a.mp4", "work/b.mp4"];
        let group = NearDuplicateGroup {
            paths: report_paths.iter().map(PathBuf::from).collect(),
            difference: 0.0,
        };
        let config = Config { originals_folders: vec![PathBuf::from("backup")], ..Config::default() };
        let mut report = ReportData::capture(Path::new("C:/media"), &config, &[], &[group], &[]);
        report.groups[0].keeper = Some("work/a.mp4".into());
        let facts: HashMap<PathBuf, (u64, i64)> =
            report_paths.iter().map(|path| (PathBuf::from(path), (10, 1))).collect();

        let plan = plan_from_report(&report, FileAction::Delete, &facts, &[]);

        let planned: Vec<PathBuf> = plan.actions.iter().map(|action| action.path.clone()).collect();
        // work/a is the keeper and backup/a is an original: only work/b runs.
        assert_eq!(planned, vec![PathBuf::from("work/b.mp4")]);
        assert_eq!(plan.reclaimed_bytes, 10);
    }

    #[test]
    fn report_plan_skips_a_file_changed_since_the_report() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mp4");
        let b = dir.path().join("b.mp4");
        let c = dir.path().join("c.mp4");
        for path in [&a, &b, &c] {
            std::fs::write(path, b"x").unwrap();
        }
        let entries: Vec<_> = [&a, &b, &c].into_iter().map(|path| scanned_entry(path)).collect();
        let group = NearDuplicateGroup {
            paths: vec![a.clone(), b.clone(), c.clone()],
            difference: 0.0,
        };
        let mut report =
            ReportData::capture(dir.path(), &Config::default(), &entries, &[group], &[]);
        report.groups[0].keeper = Some(b.to_string_lossy().into_owned());
        // a is edited after the report was saved.
        std::fs::write(&a, b"changed data").unwrap();
        let facts = facts_of(&[&a, &b, &c]);

        let plan = plan_from_report(&report, FileAction::Delete, &facts, &[]);

        let planned: Vec<PathBuf> = plan.actions.iter().map(|action| action.path.clone()).collect();
        assert_eq!(planned, vec![c.clone()], "a changed file must not be planned");
    }

    #[test]
    fn report_plan_falls_back_when_the_saved_keeper_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mp4");
        let b = dir.path().join("b.mp4");
        let c = dir.path().join("c.mp4");
        for path in [&a, &b, &c] {
            std::fs::write(path, b"x").unwrap();
        }
        let entries: Vec<_> = [&a, &b, &c].into_iter().map(|path| scanned_entry(path)).collect();
        let group = NearDuplicateGroup {
            paths: vec![a.clone(), b.clone(), c.clone()],
            difference: 0.0,
        };
        let mut report =
            ReportData::capture(dir.path(), &Config::default(), &entries, &[group], &[]);
        report.groups[0].keeper = Some(b.to_string_lossy().into_owned());
        std::fs::remove_file(&b).unwrap();
        let facts = facts_of(&[&a, &c]);

        let plan = plan_from_report(&report, FileAction::Delete, &facts, &[]);

        let planned: Vec<PathBuf> = plan.actions.iter().map(|action| action.path.clone()).collect();
        // The keeper falls back to the first existing member: the group is not emptied.
        assert_eq!(planned, vec![c.clone()]);
    }

    #[test]
    fn report_plan_protects_folders_passed_by_the_cli() {
        let report_paths = ["backup/a.mp4", "work/a.mp4", "work/b.mp4"];
        let group = NearDuplicateGroup {
            paths: report_paths.iter().map(PathBuf::from).collect(),
            difference: 0.0,
        };
        let mut report =
            ReportData::capture(Path::new("C:/media"), &Config::default(), &[], &[group], &[]);
        report.groups[0].keeper = Some("work/a.mp4".into());
        let facts: HashMap<PathBuf, (u64, i64)> =
            report_paths.iter().map(|path| (PathBuf::from(path), (10, 1))).collect();

        let plan =
            plan_from_report(&report, FileAction::Delete, &facts, &[PathBuf::from("backup")]);

        let planned: Vec<PathBuf> = plan.actions.iter().map(|action| action.path.clone()).collect();
        assert_eq!(planned, vec![PathBuf::from("work/b.mp4")]);
    }

    #[test]
    fn move_to_creates_the_parent_directory() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.mp4");
        std::fs::write(&file, b"data").unwrap();
        let destination = dir.path().join("nested/out/b.mp4");
        let plan = ActionPlan {
            actions: vec![PlannedAction {
                path: file.clone(),
                action: FileAction::MoveTo(destination.clone()),
                size: 4,
                mtime: 0,
            }],
            reclaimed_bytes: 4,
        };

        let report = execute(dir.path(), &plan, false);

        assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
        assert!(!file.exists());
        assert_eq!(std::fs::read(&destination).unwrap(), b"data");
        assert_eq!(report.reclaimed_bytes, 4);
    }

    #[test]
    fn move_to_keeps_every_file_when_names_collide() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("first/clip.mp4");
        let second = dir.path().join("second/clip.mp4");
        std::fs::create_dir_all(first.parent().unwrap()).unwrap();
        std::fs::create_dir_all(second.parent().unwrap()).unwrap();
        std::fs::write(&first, b"one").unwrap();
        std::fs::write(&second, b"two").unwrap();
        let keeper = dir.path().join("keeper.mp4");
        std::fs::write(&keeper, b"keep").unwrap();
        let group = NearDuplicateGroup {
            paths: vec![first.clone(), second.clone(), keeper.clone()],
            difference: 0.0,
        };
        let selected: HashSet<PathBuf> = [first.clone(), second.clone()].into_iter().collect();
        let destination = dir.path().join("out");

        let plan = plan(
            &[group],
            &[Some(keeper)],
            &selected,
            FileAction::MoveTo(destination.clone()),
            &HashMap::new(),
            &[],
        );

        assert!(
            !destination.exists(),
            "planning must not create the destination directory"
        );
        assert_eq!(plan.actions.len(), 2);
        let destinations: Vec<PathBuf> = plan
            .actions
            .iter()
            .map(|planned| match &planned.action {
                FileAction::MoveTo(destination) => destination.clone(),
                other => panic!("unexpected action: {other:?}"),
            })
            .collect();
        assert_ne!(destinations[0], destinations[1]);

        let dry = execute(dir.path(), &plan, true);
        assert_eq!(dry.done.len(), 2);
        assert!(
            !destination.exists(),
            "a dry run must not create the destination directory"
        );
        assert!(first.exists() && second.exists());
        let applied = execute(dir.path(), &plan, false);
        assert!(applied.failed.is_empty(), "failed: {:?}", applied.failed);
        assert!(destination.is_dir(), "applying creates the destination directory");
        assert!(!first.exists() && !second.exists());
        let mut contents: Vec<Vec<u8>> = std::fs::read_dir(&destination)
            .unwrap()
            .map(|entry| std::fs::read(entry.unwrap().path()).unwrap())
            .collect();
        contents.sort();
        assert_eq!(contents, vec![b"one".to_vec(), b"two".to_vec()]);
    }

    #[test]
    fn move_to_does_not_overwrite_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::fs::write(out.join("clip.mp4"), b"existing").unwrap();
        let source = dir.path().join("clip.mp4");
        std::fs::write(&source, b"new").unwrap();
        let keeper = dir.path().join("keeper.mp4");
        std::fs::write(&keeper, b"keep").unwrap();
        let group = NearDuplicateGroup {
            paths: vec![keeper.clone(), source.clone()],
            difference: 0.0,
        };
        let selected: HashSet<PathBuf> = [source].into_iter().collect();

        let plan = plan(
            &[group],
            &[Some(keeper)],
            &selected,
            FileAction::MoveTo(out.clone()),
            &HashMap::new(),
            &[],
        );

        assert_eq!(plan.actions[0].action, FileAction::MoveTo(out.join("clip (1).mp4")));
        let report = execute(dir.path(), &plan, false);
        assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
        assert_eq!(std::fs::read(out.join("clip.mp4")).unwrap(), b"existing");
        assert_eq!(std::fs::read(out.join("clip (1).mp4")).unwrap(), b"new");
    }

    #[test]
    fn move_to_refuses_a_destination_that_appeared_after_planning() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("clip.mp4");
        std::fs::write(&source, b"source").unwrap();
        let keeper = dir.path().join("keeper.mp4");
        std::fs::write(&keeper, b"keep").unwrap();
        let group = NearDuplicateGroup {
            paths: vec![keeper.clone(), source.clone()],
            difference: 0.0,
        };
        let selected: HashSet<PathBuf> = [source.clone()].into_iter().collect();
        let out = dir.path().join("out");

        let plan = plan(
            &[group],
            &[Some(keeper)],
            &selected,
            FileAction::MoveTo(out.clone()),
            &HashMap::new(),
            &[],
        );

        // Another process creates the reserved name between planning and execution.
        std::fs::create_dir_all(&out).unwrap();
        let destination = out.join("clip.mp4");
        std::fs::write(&destination, b"late").unwrap();

        let report = execute(dir.path(), &plan, false);
        assert_eq!(report.failed.len(), 1, "a late destination must be refused");
        assert_eq!(std::fs::read(&destination).unwrap(), b"late");
        assert!(source.exists(), "the source stays when the move is refused");
    }

    #[test]
    fn copy_to_keeps_the_source_and_reserves_names() {
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("one/clip.mp4");
        let second = dir.path().join("two/clip.mp4");
        let keeper_a = dir.path().join("one/keeper.mp4");
        let keeper_b = dir.path().join("two/keeper.mp4");
        for path in [&first, &second, &keeper_a, &keeper_b] {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        }
        std::fs::write(&first, b"one").unwrap();
        std::fs::write(&second, b"two").unwrap();
        std::fs::write(&keeper_a, b"keep").unwrap();
        std::fs::write(&keeper_b, b"keep").unwrap();
        let groups = [
            NearDuplicateGroup { paths: vec![keeper_a.clone(), first.clone()], difference: 0.0 },
            NearDuplicateGroup { paths: vec![keeper_b.clone(), second.clone()], difference: 0.0 },
        ];
        let keepers = [Some(keeper_a), Some(keeper_b)];
        let selected: HashSet<PathBuf> = [first.clone(), second.clone()].into();
        let facts: HashMap<PathBuf, (u64, i64)> = [(first.clone(), (3, 0)), (second.clone(), (3, 0))].into();

        let out = dir.path().join("out");
        let plan = plan(&groups, &keepers, &selected, FileAction::CopyTo(out.clone()), &facts, &[]);

        assert!(!out.exists());
        let report = execute(dir.path(), &plan, false);
        assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
        assert!(first.exists() && second.exists(), "copy never removes the source");
        assert_eq!(std::fs::read_to_string(out.join("clip.mp4")).unwrap(), "one");
        assert_eq!(std::fs::read_to_string(out.join("clip (1).mp4")).unwrap(), "two");
    }

    #[test]
    fn rename_moves_within_the_folder_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clip.mp4");
        let keeper = dir.path().join("keeper.mp4");
        std::fs::write(&file, b"x").unwrap();
        std::fs::write(&keeper, b"keep").unwrap();
        std::fs::write(dir.path().join("clip (1).mp4"), b"taken").unwrap();
        let group = NearDuplicateGroup { paths: vec![keeper.clone(), file.clone()], difference: 0.0 };
        let selected: HashSet<PathBuf> = [file.clone()].into();

        let plan = plan(&[group], &[Some(keeper)], &selected, FileAction::Rename, &HashMap::new(), &[]);
        let report = execute(dir.path(), &plan, false);

        assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
        assert!(dir.path().join("clip (2).mp4").exists());
        assert_eq!(std::fs::read(dir.path().join("clip (1).mp4")).unwrap(), b"taken");
        assert!(!file.exists());
    }

    #[test]
    fn copy_to_reclaims_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clip.mp4");
        let keeper = dir.path().join("keeper.mp4");
        std::fs::write(&file, b"data").unwrap();
        std::fs::write(&keeper, b"keep").unwrap();
        let group = NearDuplicateGroup { paths: vec![keeper.clone(), file.clone()], difference: 0.0 };
        let selected: HashSet<PathBuf> = [file.clone()].into();
        let facts: HashMap<PathBuf, (u64, i64)> = [(file, (4, 0))].into();

        let out = dir.path().join("out");
        let plan =
            plan(&[group], &[Some(keeper)], &selected, FileAction::CopyTo(out.clone()), &facts, &[]);

        assert_eq!(plan.actions.len(), 1, "the copy is still planned");
        assert_eq!(plan.reclaimed_bytes, 0, "a copy keeps the source");
        let report = execute(dir.path(), &plan, false);
        assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
        assert_eq!(report.reclaimed_bytes, 0, "a copy reclaims nothing");
        assert!(out.join("clip.mp4").exists());
    }

    #[test]
    fn rename_reclaims_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clip.mp4");
        let keeper = dir.path().join("keeper.mp4");
        std::fs::write(&file, b"data").unwrap();
        std::fs::write(&keeper, b"keep").unwrap();
        let group = NearDuplicateGroup { paths: vec![keeper.clone(), file.clone()], difference: 0.0 };
        let selected: HashSet<PathBuf> = [file.clone()].into();
        let facts: HashMap<PathBuf, (u64, i64)> = [(file, (4, 0))].into();

        let plan = plan(&[group], &[Some(keeper)], &selected, FileAction::Rename, &facts, &[]);

        assert_eq!(plan.actions.len(), 1, "the rename is still planned");
        assert_eq!(plan.reclaimed_bytes, 0, "a rename keeps the file");
    }

    #[test]
    fn hand_built_rename_avoids_existing_names() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("clip.mp4");
        std::fs::write(&file, b"x").unwrap();
        std::fs::write(dir.path().join("clip (1).mp4"), b"taken").unwrap();
        let plan = ActionPlan {
            actions: vec![PlannedAction {
                path: file.clone(),
                action: FileAction::Rename,
                size: 1,
                mtime: 0,
            }],
            reclaimed_bytes: 1,
        };

        let report = execute(dir.path(), &plan, false);

        assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
        assert!(dir.path().join("clip (2).mp4").exists());
        assert_eq!(std::fs::read(dir.path().join("clip (1).mp4")).unwrap(), b"taken");
        assert!(!file.exists());
    }

    #[test]
    fn one_failure_does_not_stop_the_rest() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.mp4");
        let existing = dir.path().join("existing.mp4");
        std::fs::write(&existing, b"data").unwrap();
        let meta = std::fs::metadata(&existing).unwrap();
        let plan = ActionPlan {
            actions: vec![
                PlannedAction { path: missing.clone(), action: FileAction::Delete, size: 4, mtime: 0 },
                PlannedAction { path: existing.clone(), action: FileAction::Delete,
                                size: meta.len(), mtime: crate::scan::mtime_millis(&meta) },
            ],
            reclaimed_bytes: 8,
        };

        let report = execute(dir.path(), &plan, false);

        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, missing);
        assert_eq!(report.done, vec![existing.clone()]);
        assert!(!existing.exists());
        assert_eq!(report.reclaimed_bytes, 4);
    }

    #[test]
    fn quarantine_uses_the_root_containing_each_path() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let second_file = second.path().join("b.mp4");
        std::fs::write(&second_file, b"two").unwrap();
        let meta = std::fs::metadata(&second_file).unwrap();
        let plan = ActionPlan {
            actions: vec![PlannedAction {
                path: second_file.clone(),
                action: FileAction::MoveToQuarantine,
                size: meta.len(),
                mtime: crate::scan::mtime_millis(&meta),
            }],
            reclaimed_bytes: 3,
        };

        let roots = vec![first.path().to_path_buf(), second.path().to_path_buf()];
        let report = execute_in_roots(&roots, &plan, false);

        assert!(report.failed.is_empty(), "failed: {:?}", report.failed);
        assert!(
            first.path().join(".duplicates").read_dir().is_err(),
            "nothing may land under the first root"
        );
        assert_eq!(
            std::fs::read(second.path().join(".duplicates/b.mp4")).unwrap(),
            b"two"
        );
        assert!(!second_file.exists());
    }

    #[test]
    fn prune_lines_parse_choices() {
        assert_eq!(parse_prune_line("", 3), PruneChoice::Keep);
        assert_eq!(parse_prune_line("k", 3), PruneChoice::Keep);
        assert_eq!(parse_prune_line("s", 3), PruneChoice::Skip);
        assert_eq!(parse_prune_line("q", 3), PruneChoice::Quit);
        assert_eq!(parse_prune_line("m 2", 3), PruneChoice::Move(vec![1]));
        assert_eq!(parse_prune_line("m 1 3", 3), PruneChoice::Move(vec![0, 2]));
        assert_eq!(parse_prune_line("m 9", 3), PruneChoice::Invalid);
        assert_eq!(parse_prune_line("x", 3), PruneChoice::Invalid);
    }

    #[test]
    fn prune_selection_reads_a_script_and_quits() {
        let groups = [group(&["a", "b", "c"]), group(&["d", "e"])];
        let mut input = std::io::Cursor::new("m 2\ns\nq\n");
        let mut out = Vec::new();
        let chosen = prune_selection(&groups, &mut input, &mut out).unwrap();
        assert_eq!(chosen, vec![PathBuf::from("b")]);
    }

    #[test]
    fn quarantine_outside_every_root_is_reported_as_failed() {
        let stray_dir = tempfile::tempdir().unwrap();
        let root_dir = tempfile::tempdir().unwrap();
        let stray = stray_dir.path().join("stray.mp4");
        std::fs::write(&stray, b"data").unwrap();
        let meta = std::fs::metadata(&stray).unwrap();
        let plan = ActionPlan {
            actions: vec![PlannedAction {
                path: stray.clone(),
                action: FileAction::MoveToQuarantine,
                size: meta.len(),
                mtime: crate::scan::mtime_millis(&meta),
            }],
            reclaimed_bytes: 4,
        };

        let roots = vec![root_dir.path().to_path_buf()];
        let report = execute_in_roots(&roots, &plan, false);

        assert!(report.done.is_empty());
        assert_eq!(report.failed.len(), 1);
        assert_eq!(report.failed[0].0, stray);
        assert!(
            report.failed[0].1.contains("outside the scan roots"),
            "{}",
            report.failed[0].1
        );
        assert!(stray.exists());
    }
}
