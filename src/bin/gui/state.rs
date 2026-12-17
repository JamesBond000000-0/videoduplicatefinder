//! Non-UI state for the GUI, kept apart from the widgets that render it.

use std::collections::HashSet;
use std::path::PathBuf;

/// Bounded undo history for the results selection: each snapshot is the
/// selection as it was before a bulk change, so `undo` restores the last one.
/// Ctrl+Z in the GUI pops it; the limit keeps memory bounded.
#[derive(Debug)]
pub struct SelectionUndoStack {
    snapshots: Vec<HashSet<PathBuf>>,
    limit: usize,
}

impl SelectionUndoStack {
    pub fn new(limit: usize) -> Self {
        Self {
            snapshots: Vec::new(),
            limit,
        }
    }

    /// Records `current` before it changes. Past the limit the oldest
    /// snapshot is dropped, so only the most recent changes stay undoable.
    pub fn push(&mut self, current: &HashSet<PathBuf>) {
        if self.limit == 0 {
            return;
        }
        if self.snapshots.len() == self.limit {
            self.snapshots.remove(0);
        }
        self.snapshots.push(current.clone());
    }

    /// Restores the most recent snapshot into `current`. Returns false when
    /// there is nothing to restore.
    pub fn undo(&mut self, current: &mut HashSet<PathBuf>) -> bool {
        match self.snapshots.pop() {
            Some(snapshot) => {
                *current = snapshot;
                true
            }
            None => false,
        }
    }

    /// Forgets every snapshot, for when the selection was reset wholesale
    /// (rescan, loaded session).
    pub fn clear(&mut self) {
        self.snapshots.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_restores_the_previous_selection() {
        let mut stack = SelectionUndoStack::new(50);
        let mut current: HashSet<PathBuf> = HashSet::from([PathBuf::from("a")]);
        stack.push(&current);
        current.insert(PathBuf::from("b"));
        assert!(stack.undo(&mut current));
        assert_eq!(current, HashSet::from([PathBuf::from("a")]));
    }

    #[test]
    fn undo_on_empty_stack_is_a_no_op() {
        let mut stack = SelectionUndoStack::new(50);
        let mut current: HashSet<PathBuf> = HashSet::new();
        assert!(!stack.undo(&mut current));
    }

    #[test]
    fn old_snapshots_are_dropped_past_the_limit() {
        let mut stack = SelectionUndoStack::new(2);
        for i in 0..3 {
            stack.push(&HashSet::from([PathBuf::from(i.to_string())]));
        }
        let mut current = HashSet::new();
        stack.undo(&mut current);
        stack.undo(&mut current);
        assert!(!stack.undo(&mut current));
    }
}
