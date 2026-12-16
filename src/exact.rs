use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use walkdir::WalkDir;

pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "webm", "wmv", "m4v", "flv", "mpg", "mpeg", "ts",
];

/// A set of files whose contents are byte-identical.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub hash: String,
    pub files: Vec<PathBuf>,
}

/// Returns true when the path has a video file extension (case-insensitive).
pub fn is_video_file(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| VIDEO_EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    let mut hasher = blake3::Hasher::new();
    let mut file = File::open(path)?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().to_hex().to_string())
}

const PREHASH_CHUNK: u64 = 4096;
const MIDHASH_CHUNK: u64 = 64 * 1024;

/// Cheap prefilter: blake3 over the first and last 4 KiB. `None` for files
/// small enough that a full read costs nothing.
fn prehash_file(path: &Path) -> std::io::Result<Option<[u8; 32]>> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size <= 2 * PREHASH_CHUNK {
        return Ok(None);
    }
    let mut hasher = blake3::Hasher::new();
    let mut head = [0u8; PREHASH_CHUNK as usize];
    file.read_exact(&mut head)?;
    hasher.update(&head);
    file.seek(SeekFrom::End(-(PREHASH_CHUNK as i64)))?;
    let mut tail = [0u8; PREHASH_CHUNK as usize];
    file.read_exact(&mut tail)?;
    hasher.update(&tail);
    Ok(Some(hasher.finalize().into()))
}

/// Second prefilter stage: hash of the first 64 KiB. `None` for files small
/// enough that reading the rest is cheap anyway.
fn midhash_file(path: &Path) -> std::io::Result<Option<[u8; 32]>> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size <= MIDHASH_CHUNK {
        return Ok(None);
    }
    let mut buffer = vec![0u8; MIDHASH_CHUNK as usize];
    file.read_exact(&mut buffer)?;
    let mut hasher = blake3::Hasher::new();
    hasher.update(&buffer);
    Ok(Some(hasher.finalize().into()))
}

fn group_by_key(
    paths: Vec<PathBuf>,
    key: impl Fn(&Path) -> std::io::Result<Option<[u8; 32]>>,
) -> HashMap<Option<[u8; 32]>, Vec<PathBuf>> {
    let mut groups: HashMap<Option<[u8; 32]>, Vec<PathBuf>> = HashMap::new();
    for path in paths {
        if let Ok(k) = key(&path) {
            groups.entry(k).or_default().push(path);
        }
    }
    groups
}

/// Scans `root` recursively for byte-identical video files.
pub fn find_duplicates(root: &Path) -> std::io::Result<Vec<DuplicateGroup>> {
    // Cheap prefilter: only files sharing a size can be identical.
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    for entry in WalkDir::new(root).follow_links(false) {
        let entry = match entry {
            Ok(entry) => entry,
            Err(_) => continue,
        };
        if !entry.file_type().is_file() {
            continue;
        }
        let path = entry.into_path();
        if !is_video_file(&path) {
            continue;
        }
        if let Ok(meta) = path.metadata() {
            by_size.entry(meta.len()).or_default().push(path);
        }
    }

    let mut groups = Vec::new();
    for paths in by_size.into_values() {
        if paths.len() < 2 {
            continue;
        }
        // Second prefilter: head+tail hash, so huge non-duplicates are never
        // read in full. Unreadable files are skipped like a failed full hash.
        for candidates in group_by_key(paths, prehash_file).into_values() {
            if candidates.len() < 2 {
                continue;
            }
            // Third stage: first 64 KiB before reading the whole file.
            for candidates in group_by_key(candidates, midhash_file).into_values() {
                if candidates.len() < 2 {
                    continue;
                }
                let mut by_hash: HashMap<String, Vec<PathBuf>> = HashMap::new();
                for path in candidates {
                    if let Ok(hash) = hash_file(&path) {
                        by_hash.entry(hash).or_default().push(path);
                    }
                }
                for (hash, mut files) in by_hash {
                    if files.len() > 1 {
                        files.sort();
                        groups.push(DuplicateGroup { hash, files });
                    }
                }
            }
        }
    }
    groups.sort_by(|a, b| a.hash.cmp(&b.hash));
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn recognizes_video_extensions_case_insensitively() {
        assert!(is_video_file(Path::new("a.mp4")));
        assert!(is_video_file(Path::new("a.MKV")));
        assert!(!is_video_file(Path::new("a.txt")));
        assert!(!is_video_file(Path::new("noext")));
    }

    #[test]
    fn groups_byte_identical_videos_only() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.mp4"), b"same").unwrap();
        fs::write(dir.path().join("b.mp4"), b"same").unwrap();
        fs::write(dir.path().join("c.mp4"), b"different").unwrap();
        fs::write(dir.path().join("d.txt"), b"same").unwrap();

        let groups = find_duplicates(dir.path()).unwrap();

        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0].files,
            vec![dir.path().join("a.mp4"), dir.path().join("b.mp4")]
        );
    }

    #[test]
    fn same_size_different_content_is_not_grouped() {
        // Identical head/tail (the prehash stage) but different middles: the
        // full hash must still keep them apart.
        let dir = tempfile::tempdir().unwrap();
        let mut a = vec![0u8; 20_000];
        a[10_000] = 1;
        let mut b = vec![0u8; 20_000];
        b[10_000] = 2;
        fs::write(dir.path().join("a.mp4"), &a).unwrap();
        fs::write(dir.path().join("b.mp4"), &b).unwrap();

        assert!(find_duplicates(dir.path()).unwrap().is_empty());
    }

    #[test]
    fn returns_empty_for_folder_without_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.mp4"), b"one").unwrap();
        fs::write(dir.path().join("b.mp4"), b"two").unwrap();

        assert!(find_duplicates(dir.path()).unwrap().is_empty());
    }
}
