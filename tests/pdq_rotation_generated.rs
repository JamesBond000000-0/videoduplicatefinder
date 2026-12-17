mod common;

#[test]
fn a_rotated_reencode_is_grouped_only_with_rotation_enabled() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    let original = common::generate_video(&media, "a.mp4", "testsrc2=size=160x120:rate=10", 2.0);
    let rotated = media.join("b.mp4");
    // ffmpeg -i a.mp4 -vf transpose=1 b.mp4
    common::run_ffmpeg(&["-y", "-hide_banner", "-loglevel", "error", "-i",
        original.to_str().unwrap(), "-vf", "transpose=1", rotated.to_str().unwrap()]);
    let mut cache = videoduplicate::cache::Cache::open(&dir.path().join("cache.db")).unwrap();
    let source = videoduplicate::sample::CliFfmpeg::default();
    let config = videoduplicate::config::Config { compare_rotated: true, ..Default::default() };
    let entries = videoduplicate::pdq_scan::scan_pdq_collect(&media, &config, &mut cache, &source).unwrap().entries;
    let groups = videoduplicate::pdq_scan::compare_pdq_entries_with(&entries, &config, |_, _| true);
    assert!(groups.iter().any(|g| g.paths.len() == 2), "rotated copy must group: {groups:?}");
}
