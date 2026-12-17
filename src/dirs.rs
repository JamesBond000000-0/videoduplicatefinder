//! Folder-tree digests: hash each directory bottom-up so copied trees can be
//! found by digest.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

use crate::config::Config;
use crate::exact::full_hash;
use crate::scan::dir_matches_pattern;

/// Directories whose trees hash identically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderGroup {
    pub digest: String,
    pub paths: Vec<PathBuf>,
}

/// Digests every directory under `root` bottom-up and groups equal digests.
///
/// A directory's digest is blake3 over its sorted children rendered as
/// `name|is_dir|digest`: files contribute [`full_hash`], subdirectories their
/// own digest. The walk prunes hidden directories (unless configured),
/// `.duplicates`, excluded patterns and depth exactly like
/// [`crate::scan::walk_files`]; symlinks are not followed. Directories nested
/// inside another reported directory are dropped.
pub fn folder_digest(root: &Path, config: &Config) -> Vec<FolderGroup> {
    let mut files: Vec<PathBuf> = Vec::new();
    // Every directory kept by the walk (root included) with its depth.
    let mut dirs: Vec<(PathBuf, usize)> = Vec::new();
    let walker = WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|entry| {
            if entry.depth() == 0 || !entry.file_type().is_dir() {
                return true;
            }
            let name = entry.file_name().to_string_lossy();
            // The quarantine folder is never scanned, hidden or not.
            if name == ".duplicates" {
                return false;
            }
            if name.starts_with('.') && !config.include_hidden_dirs {
                return false;
            }
            if config.max_depth.is_some_and(|max| entry.depth() >= max) {
                return false;
            }
            let path = entry.path().to_string_lossy();
            !config
                .excluded_dirs
                .iter()
                .any(|pattern| dir_matches_pattern(&path, pattern))
        });
    for entry in walker.flatten() {
        let depth = entry.depth();
        let is_dir = entry.file_type().is_dir();
        let is_file = entry.file_type().is_file();
        let path = entry.into_path();
        if is_dir {
            dirs.push((path, depth));
        } else if is_file {
            files.push(path);
        }
    }

    let mut digests: HashMap<PathBuf, String> = HashMap::new();
    for file in &files {
        if let Ok(digest) = full_hash(file) {
            digests.insert(file.clone(), digest);
        }
    }

    // Direct children of each directory, restricted to the kept entries.
    let mut file_children: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for file in files {
        if let Some(parent) = file.parent() {
            file_children.entry(parent.to_path_buf()).or_default().push(file);
        }
    }
    let mut dir_children: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
    for (dir, _) in &dirs {
        if let Some(parent) = dir.parent() {
            dir_children.entry(parent.to_path_buf()).or_default().push(dir.clone());
        }
    }

    // Deepest first, so every child directory is digested before its parent.
    dirs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    for (dir, _) in &dirs {
        let mut children: Vec<(String, bool, String)> = Vec::new();
        if let Some(subdirs) = dir_children.get(dir) {
            for subdir in subdirs {
                if let Some(digest) = digests.get(subdir) {
                    children.push((child_name(subdir), true, digest.clone()));
                }
            }
        }
        if let Some(subfiles) = file_children.get(dir) {
            for file in subfiles {
                if let Some(digest) = digests.get(file) {
                    children.push((child_name(file), false, digest.clone()));
                }
            }
        }
        children.sort();
        let mut hasher = blake3::Hasher::new();
        for (name, is_dir, digest) in &children {
            hasher.update(name.as_bytes());
            hasher.update(b"|");
            hasher.update(if *is_dir { b"true" } else { b"false" });
            hasher.update(b"|");
            hasher.update(digest.as_bytes());
            hasher.update(b"\n");
        }
        digests.insert(dir.clone(), hasher.finalize().to_hex().to_string());
    }

    let mut by_digest: HashMap<String, Vec<PathBuf>> = HashMap::new();
    for (dir, _) in &dirs {
        if let Some(digest) = digests.get(dir) {
            by_digest.entry(digest.clone()).or_default().push(dir.clone());
        }
    }
    let mut groups: Vec<FolderGroup> = by_digest
        .into_iter()
        .filter(|(_, paths)| paths.len() >= 2)
        .map(|(digest, mut paths)| {
            paths.sort();
            FolderGroup { digest, paths }
        })
        .collect();

    // A subtree inside another reported subtree is redundant.
    let reported: Vec<PathBuf> = groups
        .iter()
        .flat_map(|group| group.paths.iter().cloned())
        .collect();
    for group in &mut groups {
        group.paths.retain(|path| {
            !reported
                .iter()
                .any(|other| other != path && path.starts_with(other))
        });
    }
    groups.retain(|group| group.paths.len() >= 2);
    groups.sort_by(|a, b| a.paths.cmp(&b.paths));
    groups
}

fn child_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn a_copied_subtree_has_the_same_digest() {
        let dir = tempfile::tempdir().unwrap();
        for base in ["a", "b"] {
            std::fs::create_dir_all(dir.path().join(base).join("sub")).unwrap();
            std::fs::write(dir.path().join(base).join("sub/x.mp4"), b"x").unwrap();
            std::fs::write(dir.path().join(base).join("y.txt"), b"y").unwrap();
        }
        std::fs::write(dir.path().join("b/sub/x.mp4"), b"changed").unwrap();

        let groups = folder_digest(dir.path(), &Config::default());
        // a and b differ after the change; but a/sub and b/sub existed identically before.
        assert!(!groups.iter().any(|g| g.paths.len() >= 2 && g.paths.contains(&dir.path().join("a")) && g.paths.contains(&dir.path().join("b"))));
    }

    #[test]
    fn identical_trees_group_together() {
        let dir = tempfile::tempdir().unwrap();
        for base in ["a", "b"] {
            std::fs::create_dir_all(dir.path().join(base)).unwrap();
            std::fs::write(dir.path().join(base).join("x.mp4"), b"same").unwrap();
        }
        let groups = folder_digest(dir.path(), &Config::default());
        assert!(groups.iter().any(|g| g.paths.contains(&dir.path().join("a")) && g.paths.contains(&dir.path().join("b"))));
    }
}
