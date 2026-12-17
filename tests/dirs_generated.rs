mod common;

use videoduplicate::config::Config;
use videoduplicate::dirs::folder_digest;

#[test]
fn identical_generated_media_trees_group_together() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    std::fs::create_dir_all(media.join("a")).unwrap();
    std::fs::create_dir_all(media.join("b")).unwrap();
    let clip = common::generate_video(
        &media.join("a"),
        "clip.mp4",
        "testsrc=duration=1:rate=10",
        1.0,
    );
    std::fs::copy(&clip, media.join("b").join("clip.mp4")).unwrap();

    let groups = folder_digest(&media, &Config::default());
    assert!(
        groups.iter().any(|group| group.paths.contains(&media.join("a"))
            && group.paths.contains(&media.join("b"))),
        "identical media trees must group: {groups:?}"
    );
}

#[test]
fn a_changed_media_copy_is_not_grouped() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    std::fs::create_dir_all(media.join("a")).unwrap();
    std::fs::create_dir_all(media.join("b")).unwrap();
    let clip = common::generate_video(
        &media.join("a"),
        "clip.mp4",
        "testsrc=duration=1:rate=10",
        1.0,
    );
    let copy = media.join("b").join("clip.mp4");
    std::fs::copy(&clip, &copy).unwrap();
    let mut file = std::fs::OpenOptions::new().append(true).open(&copy).unwrap();
    std::io::Write::write_all(&mut file, b"changed").unwrap();
    drop(file);

    let groups = folder_digest(&media, &Config::default());
    assert!(
        !groups.iter().any(|group| group.paths.contains(&media.join("a"))
            && group.paths.contains(&media.join("b"))),
        "a changed copy must not group: {groups:?}"
    );
}
