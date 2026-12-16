//! Non-UI state for the GUI, kept apart from the widgets that render it.

use std::collections::HashSet;
use std::path::PathBuf;

/// Bounded undo/redo history for the results selection. The results table
/// wires it up in a later task; it lives here so the state types stay
/// together.
#[derive(Debug, Default)]
#[allow(dead_code)]
pub struct SelectionUndoStack {
    undo: Vec<HashSet<PathBuf>>,
    redo: Vec<HashSet<PathBuf>>,
    limit: usize,
}
