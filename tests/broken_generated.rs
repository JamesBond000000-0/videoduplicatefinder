mod common;

#[test]
fn a_truncated_video_fails_decode_but_a_generated_one_passes() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    let video = common::generate_video(&media, "ok.mp4", "testsrc2=size=160x120:rate=10", 1.0);
    let bytes = std::fs::read(&video).unwrap();
    let truncated = media.join("broken.mp4");
    std::fs::write(&truncated, &bytes[..bytes.len() / 3]).unwrap();

    let source = videoduplicate::sample::CliFfmpeg::default();
    use videoduplicate::sample::FrameSource;
    assert!(source.verify_decodes(&video).unwrap());
    assert!(!source.verify_decodes(&truncated).unwrap());
}
