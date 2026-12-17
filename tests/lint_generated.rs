mod common;

#[test]
fn lint_only_reports_inside_the_isolated_folder() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    common::generate_video(&media, "ok.mp4", "testsrc2=size=160x120:rate=10", 1.0);
    std::fs::write(media.join("empty.txt"), b"").unwrap();
    let items = videoduplicate::lint::lint(&media, &videoduplicate::lint::LintConfig::default());
    assert!(items.iter().any(|i| i.kind == videoduplicate::lint::LintKind::EmptyFile));
    assert!(items.iter().all(|i| i.path.starts_with(&media)));
}
