use std::path::{Path, PathBuf};

use videoduplicate::find_duplicates;

fn samples_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("samples")
}

/// The synthetic corpus contains exactly one byte-identical pair
/// (original.mp4 / exact_copy.mp4). Re-encoded, resized, sub-clip and
/// unrelated files must NOT be grouped as exact duplicates.
#[test]
fn finds_only_the_exact_duplicate_pair_in_samples() {
    let groups = find_duplicates(&samples_dir()).unwrap();

    assert_eq!(
        groups.len(),
        1,
        "expected exactly one exact-duplicate group, got: {groups:?}"
    );
    assert_eq!(
        groups[0].files,
        vec![
            samples_dir().join("exact_copy.mp4"),
            samples_dir().join("original.mp4")
        ]
    );
}
