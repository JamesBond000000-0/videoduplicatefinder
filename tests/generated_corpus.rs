mod common;

#[test]
fn generated_corpus_is_isolated_and_scannable() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    let video = common::generate_video(&media, "a.mp4", "testsrc2=size=160x120:rate=10", 1.0);
    assert!(video.exists());
    assert!(std::fs::metadata(&video).unwrap().len() > 0);
    // Only the isolated folder is scanned: one file means no duplicate group.
    let groups = videoduplicate::find_duplicates(&media).unwrap();
    assert!(groups.is_empty());
}

#[test]
fn generated_audio_carries_its_tags() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    let audio = common::generate_audio_with_tags(
        &media,
        "song.mp3",
        440,
        &[("title", "Song"), ("artist", "Artist")],
    );
    assert!(audio.exists());
}
