use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use crate::config::{Config, HashKind};
use crate::scan::{fold_hardlinks, walk_roots};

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

/// Full-file blake3 hash of `path`, exposed for the folder-digest mode.
pub fn full_hash(path: &Path) -> std::io::Result<String> {
    hash_file(path)
}

/// Full-file hash of `path` with an explicit algorithm.
pub fn full_hash_with(path: &Path, kind: HashKind) -> std::io::Result<String> {
    hash_file_with(path, kind)
}

fn hash_file(path: &Path) -> std::io::Result<String> {
    hash_file_with(path, HashKind::Blake3)
}

/// One streaming hasher per algorithm, dispatched on [`HashKind`].
enum Hasher {
    Blake3(blake3::Hasher),
    Sha256(Sha256),
}

impl Hasher {
    fn new(kind: HashKind) -> Self {
        match kind {
            HashKind::Blake3 => Self::Blake3(blake3::Hasher::new()),
            HashKind::Sha256 => Self::Sha256(Sha256::new()),
        }
    }

    fn update(&mut self, data: &[u8]) {
        match self {
            Self::Blake3(hasher) => {
                hasher.update(data);
            }
            Self::Sha256(hasher) => {
                hasher.update(data);
            }
        }
    }

    fn finalize_hex(self) -> String {
        match self {
            Self::Blake3(hasher) => hasher.finalize().to_hex().to_string(),
            Self::Sha256(hasher) => format!("{:x}", hasher.finalize()),
        }
    }
}

/// Full-file hash of `path` with the selected algorithm.
pub fn hash_file_with(path: &Path, kind: HashKind) -> std::io::Result<String> {
    let mut hasher = Hasher::new(kind);
    let mut file = File::open(path)?;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize_hex())
}

/// Reads at most `length` bytes from the file's current position into `hasher`
/// through a fixed buffer. Returns how many bytes were read.
fn hash_up_to(file: &mut File, hasher: &mut Hasher, length: u64) -> std::io::Result<u64> {
    let mut remaining = length;
    let mut buffer = [0u8; COMPARE_CHUNK];
    while remaining > 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        let n = file.read(&mut buffer[..want])?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
        remaining -= n as u64;
    }
    Ok(length - remaining)
}

/// Hash of the first `length` bytes of `path`, or `None` when the file is
/// `length` bytes or shorter (the whole file was read).
pub fn prefix_hash(path: &Path, length: u64, kind: HashKind) -> std::io::Result<Option<String>> {
    let mut file = File::open(path)?;
    let mut hasher = Hasher::new(kind);
    if hash_up_to(&mut file, &mut hasher, length)? < length {
        return Ok(None);
    }
    // Exactly `length` bytes: one more read tells whether the file ends here.
    let mut probe = [0u8; 1];
    if file.read(&mut probe)? == 0 {
        return Ok(None);
    }
    Ok(Some(hasher.finalize_hex()))
}

/// Hash of `length` bytes of `path` starting at `offset` (stopping at EOF).
pub fn range_hash(path: &Path, offset: u64, length: u64, kind: HashKind) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut hasher = Hasher::new(kind);
    hash_up_to(&mut file, &mut hasher, length)?;
    Ok(hasher.finalize_hex())
}

const COMPARE_CHUNK: usize = 64 * 1024;

/// True when both files have the same length and identical bytes.
pub fn files_equal(a: &Path, b: &Path) -> std::io::Result<bool> {
    let length = a.metadata()?.len();
    if length != b.metadata()?.len() {
        return Ok(false);
    }
    let mut file_a = File::open(a)?;
    let mut file_b = File::open(b)?;
    let mut buf_a = vec![0u8; COMPARE_CHUNK];
    let mut buf_b = vec![0u8; COMPARE_CHUNK];
    let mut remaining = length;
    while remaining > 0 {
        let chunk = remaining.min(COMPARE_CHUNK as u64) as usize;
        file_a.read_exact(&mut buf_a[..chunk])?;
        file_b.read_exact(&mut buf_b[..chunk])?;
        if buf_a[..chunk] != buf_b[..chunk] {
            return Ok(false);
        }
        remaining -= chunk as u64;
    }
    Ok(true)
}

/// Splits `paths` into groups of byte-identical files: each group ascending,
/// groups ordered by their first path. Unreadable files count as different.
fn split_by_content(mut paths: Vec<PathBuf>) -> Vec<Vec<PathBuf>> {
    paths.sort();
    if paths.is_empty() {
        return Vec::new();
    }
    let reference = paths[0].clone();
    let mut same = vec![reference.clone()];
    let mut rest = Vec::new();
    for path in paths.into_iter().skip(1) {
        if files_equal(&reference, &path).unwrap_or(false) {
            same.push(path);
        } else {
            rest.push(path);
        }
    }
    let mut groups = vec![same];
    groups.extend(split_by_content(rest));
    groups
}

/// Permission material compared by `same_permissions`: the readonly flag
/// everywhere, and mode's low 9 bits, uid and gid additionally on Unix
/// (the same material as `quarantine::permissions_equal`).
fn permission_key(metadata: &std::fs::Metadata) -> String {
    let readonly = metadata.permissions().readonly();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;

        format!(
            "{readonly}:{:o}:{}:{}",
            metadata.mode() & 0o777,
            metadata.uid(),
            metadata.gid()
        )
    }
    #[cfg(not(unix))]
    {
        readonly.to_string()
    }
}

/// Splits `paths` by [`permission_key`]. If any member's metadata cannot be
/// read, the whole group is returned unsplit so no file is dropped.
fn split_by_permissions(paths: Vec<PathBuf>) -> Vec<Vec<PathBuf>> {
    let mut by_key: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut unreadable = false;
    for path in &paths {
        match path.metadata() {
            Ok(meta) => by_key
                .entry(permission_key(&meta))
                .or_default()
                .push(path.clone()),
            Err(_) => unreadable = true,
        }
    }
    if unreadable {
        return vec![paths];
    }
    by_key.into_values().collect()
}

/// Hashes exactly `length` bytes from the file's current position through a
/// fixed buffer, so a huge configured stage size never allocates it up front.
fn hash_region(file: &mut File, hasher: &mut blake3::Hasher, length: u64) -> std::io::Result<()> {
    let mut remaining = length;
    let mut buffer = [0u8; COMPARE_CHUNK];
    while remaining > 0 {
        let want = remaining.min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..want])?;
        hasher.update(&buffer[..want]);
        remaining -= want as u64;
    }
    Ok(())
}

/// Cheap prefilter: blake3 over the first and last `chunk` bytes. `None` for
/// files small enough that a full read costs nothing.
fn prehash_file(path: &Path, chunk: u64) -> std::io::Result<Option<[u8; 32]>> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    // Saturating: a huge configured chunk must not overflow this comparison.
    if size <= chunk.saturating_mul(2) {
        return Ok(None);
    }
    let mut hasher = blake3::Hasher::new();
    hash_region(&mut file, &mut hasher, chunk)?;
    file.seek(SeekFrom::End(-(chunk as i64)))?;
    hash_region(&mut file, &mut hasher, chunk)?;
    Ok(Some(hasher.finalize().into()))
}

/// Second prefilter stage: hash of the first `chunk` bytes. `None` for files
/// small enough that reading the rest is cheap anyway.
fn midhash_file(path: &Path, chunk: u64) -> std::io::Result<Option<[u8; 32]>> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    if size <= chunk {
        return Ok(None);
    }
    let mut hasher = blake3::Hasher::new();
    hash_region(&mut file, &mut hasher, chunk)?;
    Ok(Some(hasher.finalize().into()))
}

/// Blake3 hex of the first `length` bytes of `path`: the skip-mode identity
/// when a stage declined to hash the file.
fn prefix_hex(path: &Path, length: u64) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    let mut hasher = blake3::Hasher::new();
    hash_region(&mut file, &mut hasher, length)?;
    Ok(hasher.finalize().to_hex().to_string())
}

fn group_by_key<K: Eq + std::hash::Hash>(
    paths: Vec<PathBuf>,
    key: impl Fn(&Path) -> std::io::Result<Option<K>>,
) -> HashMap<Option<K>, Vec<PathBuf>> {
    let mut groups: HashMap<Option<K>, Vec<PathBuf>> = HashMap::new();
    for path in paths {
        if let Ok(k) = key(&path) {
            groups.entry(k).or_default().push(path);
        }
    }
    groups
}

/// Opt-in progressive stages: 1 MiB then 16 MiB of prefix hash. A stage only
/// splits a group when it could read the whole prefix; smaller files stay
/// together under the stage's `None` key.
fn progressive_split(paths: Vec<PathBuf>) -> Vec<Vec<PathBuf>> {
    let mut groups = vec![paths];
    for stage in [1024 * 1024, 16 * 1024 * 1024] {
        groups = groups
            .into_iter()
            .flat_map(|paths| {
                group_by_key(paths, |path| prefix_hash(path, stage, HashKind::Blake3))
                    .into_values()
            })
            .filter(|group| group.len() > 1)
            .collect();
    }
    groups
}

/// Scans `root` recursively for byte-identical video files.
pub fn find_duplicates(root: &Path) -> std::io::Result<Vec<DuplicateGroup>> {
    find_duplicates_with(root, &Config::default())
}

/// Like [`find_duplicates`], honoring the configured walk filters and
/// folding hard links into one file.
pub fn find_duplicates_with(root: &Path, config: &Config) -> std::io::Result<Vec<DuplicateGroup>> {
    let mut paths: Vec<PathBuf> = walk_roots(&[root.to_path_buf()], config)
        .files
        .into_iter()
        .filter(|path| config.exact_include_all_files || is_video_file(path))
        .collect();
    if config.treat_hardlinks_as_one {
        paths = fold_hardlinks(paths).0;
    }
    // Cheap prefilter: only files sharing a size can be identical.
    let mut by_size: HashMap<u64, Vec<PathBuf>> = HashMap::new();
    for path in paths {
        if let Ok(meta) = path.metadata() {
            by_size.entry(meta.len()).or_default().push(path);
        }
    }

    let prehash_chunk = config.prehash_bytes.max(1);
    let midhash_chunk = config.midhash_bytes.max(1);

    let mut groups = Vec::new();
    for paths in by_size.into_values() {
        if paths.len() < 2 {
            continue;
        }
        // Second prefilter: head+tail hash, so huge non-duplicates are never
        // read in full. Unreadable files are skipped like a failed full hash.
        for candidates in
            group_by_key(paths, |path| prehash_file(path, prehash_chunk)).into_values()
        {
            if candidates.len() < 2 {
                continue;
            }
            // Third stage: the first `midhash_bytes` before reading the whole file.
            for (midhash_key, candidates) in
                group_by_key(candidates, |path| midhash_file(path, midhash_chunk))
            {
                if candidates.len() < 2 {
                    continue;
                }
                // Optional progressive stages: longer prefixes before the full read.
                let candidate_groups = if config.progressive_hash {
                    progressive_split(candidates)
                } else {
                    vec![candidates]
                };
                for candidates in candidate_groups {
                    let mut by_hash: HashMap<String, Vec<PathBuf>> = HashMap::new();
                    if config.skip_content_hash {
                        // Explicitly dangerous: the identity comes from the staged
                        // hashes only. A stage that declined has nothing to trust,
                        // so hash the bytes it would have covered (the whole file
                        // for small files) instead of degenerating to size alone.
                        match midhash_key {
                            Some(key) => {
                                let size = candidates
                                    .first()
                                    .and_then(|path| path.metadata().ok())
                                    .map(|meta| meta.len())
                                    .unwrap_or_default();
                                let hex = blake3::Hash::from(key).to_hex().to_string();
                                by_hash.insert(format!("{size}-{hex}"), candidates);
                            }
                            None => {
                                for path in candidates {
                                    let size = path
                                        .metadata()
                                        .map(|meta| meta.len())
                                        .unwrap_or_default();
                                    if let Ok(hex) = prefix_hex(&path, size.min(midhash_chunk)) {
                                        by_hash
                                            .entry(format!("{size}-{hex}"))
                                            .or_default()
                                            .push(path);
                                    }
                                }
                            }
                        }
                    } else {
                        for path in candidates {
                            if let Ok(hash) = hash_file_with(&path, config.exact_hash) {
                                by_hash.entry(hash).or_default().push(path);
                            }
                        }
                    }
                    for (hash, files) in by_hash {
                        // Opt-in permission split: identical bytes with different
                        // permissions stay apart.
                        let subgroups = if config.same_permissions {
                            split_by_permissions(files)
                        } else {
                            vec![files]
                        };
                        for files in subgroups {
                            // Opt-in last stage: a hash match must also be a byte match.
                            let subgroups = if config.paranoid {
                                split_by_content(files)
                            } else {
                                vec![files]
                            };
                            for mut files in subgroups {
                                if files.len() > 1 {
                                    files.sort();
                                    groups.push(DuplicateGroup { hash: hash.clone(), files });
                                }
                            }
                        }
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
    fn paranoid_mode_still_groups_byte_identical_videos() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.mp4"), b"same").unwrap();
        fs::write(dir.path().join("b.mp4"), b"same").unwrap();
        fs::write(dir.path().join("c.mp4"), b"different").unwrap();
        fs::write(dir.path().join("d.txt"), b"same").unwrap();

        let config = Config { paranoid: true, ..Config::default() };
        let groups = find_duplicates_with(dir.path(), &config).unwrap();

        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0].files,
            vec![dir.path().join("a.mp4"), dir.path().join("b.mp4")]
        );
    }

    #[test]
    fn same_permissions_splits_identical_content() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mp4");
        let b = dir.path().join("b.mp4");
        std::fs::write(&a, b"same").unwrap();
        std::fs::write(&b, b"same").unwrap();
        let mut permissions = std::fs::metadata(&b).unwrap().permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&b, permissions).unwrap();

        let loose = find_duplicates_with(dir.path(), &Config::default()).unwrap();
        assert_eq!(loose.len(), 1);
        let strict = find_duplicates_with(dir.path(), &Config { same_permissions: true, ..Config::default() }).unwrap();
        assert!(strict.is_empty(), "different permissions must not group");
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

    #[test]
    fn all_files_mode_includes_non_video_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), b"same").unwrap();
        std::fs::write(dir.path().join("b.txt"), b"same").unwrap();
        assert!(find_duplicates_with(dir.path(), &Config::default()).unwrap().is_empty());
        let config = Config { exact_include_all_files: true, ..Config::default() };
        assert_eq!(find_duplicates_with(dir.path(), &config).unwrap().len(), 1);
    }

    #[test]
    fn files_equal_compares_bytes_not_just_size() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.bin");
        let b = dir.path().join("b.bin");
        let c = dir.path().join("c.bin");
        std::fs::write(&a, b"abcd").unwrap();
        std::fs::write(&b, b"abcd").unwrap();
        std::fs::write(&c, b"abce").unwrap();
        assert!(files_equal(&a, &b).unwrap());
        assert!(!files_equal(&a, &c).unwrap());
        assert!(files_equal(&a, &dir.path().join("missing.bin")).is_err());
    }

    #[test]
    fn split_by_content_separates_same_size_different_bytes() {
        let dir = tempfile::tempdir().unwrap();
        for (name, data) in [("a", b"one"), ("b", b"one"), ("c", b"two"), ("d", b"two")] {
            std::fs::write(dir.path().join(name), data).unwrap();
        }
        let paths = ["a", "b", "c", "d"].map(|n| dir.path().join(n)).to_vec();
        let groups = split_by_content(paths);
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().all(|group| group.len() == 2));
    }

    #[test]
    fn sha256_matches_the_nist_vector() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("abc.bin");
        std::fs::write(&file, b"abc").unwrap();
        assert_eq!(
            full_hash_with(&file, HashKind::Sha256).unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_ne!(full_hash_with(&file, HashKind::Blake3).unwrap(), full_hash_with(&file, HashKind::Sha256).unwrap());
    }

    #[test]
    fn sha256_exact_mode_still_groups_identical_files() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.mp4"), b"same").unwrap();
        fs::write(dir.path().join("b.mp4"), b"same").unwrap();
        let config = Config { exact_hash: HashKind::Sha256, ..Config::default() };
        let groups = find_duplicates_with(dir.path(), &config).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 2);
    }

    #[test]
    fn stage_sizes_change_where_files_split() {
        let dir = tempfile::tempdir().unwrap();
        // Same first and last byte, different second byte: only the 64 KiB stage
        // (or the full hash) can separate them.
        std::fs::write(dir.path().join("a.mp4"), b"aXc").unwrap();
        std::fs::write(dir.path().join("b.mp4"), b"aYc").unwrap();
        let config = Config { prehash_bytes: 1, midhash_bytes: 2, ..Config::default() };
        let groups = find_duplicates_with(dir.path(), &config).unwrap();
        assert!(groups.is_empty());

        // Skipping the full hash trusts the stages, so the difference must sit
        // beyond the midhash window (the prehash only sees head and tail).
        std::fs::write(dir.path().join("c.mp4"), b"abXcd").unwrap();
        std::fs::write(dir.path().join("d.mp4"), b"abYcd").unwrap();
        let skipping = Config { skip_content_hash: true, ..config };
        let groups = find_duplicates_with(dir.path(), &skipping).unwrap();
        assert_eq!(groups.len(), 1, "skipping the full hash trusts the stages");
        assert_eq!(groups[0].files.len(), 2);
        assert!(groups[0].hash.starts_with("5-"));
        assert!(groups[0].hash.len() >= 12);
    }

    #[test]
    fn skip_content_hash_still_compares_small_files() {
        let dir = tempfile::tempdir().unwrap();
        // Smaller than every stage chunk, so both stage hashes decline them:
        // the identity must compare content, not just fall back to the size.
        std::fs::write(dir.path().join("a.mp4"), b"aa").unwrap();
        std::fs::write(dir.path().join("b.mp4"), b"bb").unwrap();
        std::fs::write(dir.path().join("c.mp4"), b"aa").unwrap();
        let config = Config { skip_content_hash: true, ..Config::default() };
        let groups = find_duplicates_with(dir.path(), &config).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].files.len(), 2, "only the identical pair groups");
    }

    #[test]
    fn prefix_hash_reads_only_the_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("long.bin");
        std::fs::write(&file, vec![7u8; 4096]).unwrap();
        assert!(prefix_hash(&file, 1024, HashKind::Blake3).unwrap().is_some());
        assert!(prefix_hash(&file, 8192, HashKind::Blake3).unwrap().is_none());
    }

    #[test]
    fn range_hash_matches_the_slice_hash() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("data.bin");
        std::fs::write(&file, b"0123456789").unwrap();
        let slice = dir.path().join("slice.bin");
        std::fs::write(&slice, b"2345").unwrap();
        assert_eq!(
            range_hash(&file, 2, 4, HashKind::Blake3).unwrap(),
            full_hash_with(&slice, HashKind::Blake3).unwrap()
        );
        assert_ne!(
            range_hash(&file, 2, 4, HashKind::Blake3).unwrap(),
            range_hash(&file, 3, 4, HashKind::Blake3).unwrap()
        );
    }

    #[test]
    fn progressive_stages_split_before_the_full_hash() {
        let dir = tempfile::tempdir().unwrap();
        let size = 2 * 1024 * 1024;
        // Same head, tail and midhash window; the difference sits inside the
        // 1 MiB progressive stage.
        let mut a = vec![0u8; size];
        let mut b = vec![0u8; size];
        a[100_000] = 1;
        b[100_000] = 2;
        fs::write(dir.path().join("a.mp4"), &a).unwrap();
        fs::write(dir.path().join("b.mp4"), &b).unwrap();
        let skipping = Config { skip_content_hash: true, ..Config::default() };
        assert_eq!(
            find_duplicates_with(dir.path(), &skipping).unwrap().len(),
            1,
            "without progressive stages the shared midhash groups them"
        );
        let progressive = Config { progressive_hash: true, ..skipping };
        assert!(
            find_duplicates_with(dir.path(), &progressive).unwrap().is_empty(),
            "the 1 MiB stage sees the difference"
        );
    }

    #[test]
    fn hardlinked_copies_are_not_reported_as_duplicates() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.mp4");
        let b = dir.path().join("b.mp4");
        std::fs::write(&a, b"same").unwrap();
        std::fs::hard_link(&a, &b).unwrap();

        assert!(find_duplicates_with(dir.path(), &Config::default()).unwrap().is_empty());
        let config = Config { treat_hardlinks_as_one: false, ..Config::default() };
        assert_eq!(find_duplicates_with(dir.path(), &config).unwrap().len(), 1);
    }
}
