mod common;

#[test]
#[ignore = "runs the evaluator over the generated corpus"]
fn evaluator_scores_the_generated_corpus() {
    let dir = common::media_dir();
    let media = dir.path().join("media");
    common::generate_video(&media, "a.mp4", "testsrc2=size=160x120:rate=10", 1.0);
    common::generate_video(&media, "b.mp4", "testsrc2=size=160x120:rate=10", 1.0);
    common::generate_video(&media, "c.mp4", "color=c=red:size=160x120:rate=10", 1.0);
    // Ground truth: a and b are the same source; c is unrelated.
    let mut cache = videoduplicate::cache::Cache::open(&dir.path().join("cache.db")).unwrap();
    let source = videoduplicate::sample::CliFfmpeg::default();
    let config = videoduplicate::config::Config::default();
    let outcome = videoduplicate::scan::scan(&media, &config, &mut cache, &source).unwrap();
    let groups = videoduplicate::scan::compare_entries(&outcome.entries, &config);
    let detected = videoduplicate::eval::group_set(&groups);
    let truth = videoduplicate::eval::group_set(&[videoduplicate::scan::NearDuplicateGroup {
        paths: vec![media.join("a.mp4"), media.join("b.mp4")],
        difference: 0.0,
    }]);
    assert!(videoduplicate::eval::jaccard(&detected, &truth) > 0.0);
}
