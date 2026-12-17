mod common;

#[test]
fn same_tags_group_and_different_tags_do_not() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    common::generate_audio_with_tags(&media, "a.mp3", 440, &[("title", "Song"), ("artist", "A")]);
    common::generate_audio_with_tags(&media, "b.mp3", 440, &[("title", "Song"), ("artist", "A")]);
    common::generate_audio_with_tags(&media, "c.mp3", 440, &[("title", "Other"), ("artist", "B")]);

    let cache_dir = dir.path().join("cache.db");
    let mut cache = videoduplicate::cache::Cache::open(&cache_dir).unwrap();
    let groups = videoduplicate::music::find_music_duplicates(
        &media, &videoduplicate::config::Config::default(),
        &mut cache, &videoduplicate::sample::CliFfmpeg::default(),
    ).unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].paths.len(), 2);
}
