//! PDQ-based scanning: 512x512 gray sampling -> 256-bit PDQ hash -> quorum
//! comparison -> daisy-chain validated groups.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use crate::cache::{decide, Cache, CacheDecision, CachedFile, PdqFileState};
use crate::compare::duration_matches;
use crate::config::Config;
use crate::fingerprint::{flip_gray, rotate_gray, sample_positions_in_range, sample_timestamp};
use crate::group::{connected_components, daisy_chain_split};
use crate::pdq::{pdq_hash, PdqHash};
use crate::probe::EntryKind;
use crate::sample::FrameSource;
use crate::scan::{
    content_hash, file_kind, mtime_millis, walk_roots, NearDuplicateGroup, ScanControl,
    ScanProgress, ScanStage,
};

const MATRIX_BUDGET_BYTES: u64 = 1 << 30;

/// Cache identity of the PDQ pipeline (bump the version when hashes change).
pub const PDQ_ALGORITHM: u32 = 2;
pub const PDQ_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub struct PdqEntry {
    pub path: PathBuf,
    pub duration: f64,
    pub hashes: Vec<PdqHash>,
    /// Eight orientation hashes per sampled position: 0..3 are the quarter
    /// turns (index 0 equals `hashes`), 4..7 their horizontal mirrors; only
    /// 0..3 are filled when mirror comparison is disabled. Empty when
    /// rotation-aware comparison is disabled.
    pub rotations: Vec<Option<[PdqHash; 8]>>,
}

/// One PDQ pass: the entries it produced and the files it had to skip.
#[derive(Debug, Default)]
pub struct PdqOutcome {
    pub entries: Vec<PdqEntry>,
    pub errors: Vec<(PathBuf, String)>,
    /// True when the pass stopped early because its cancellation token was set.
    pub cancelled: bool,
}

/// Views a cached PDQ row through the shared cache-decision logic.
fn pdq_state_as_cached(state: &PdqFileState) -> CachedFile {
    CachedFile {
        path: state.path.clone(),
        size: state.size,
        mtime: state.mtime,
        content_hash: state.content_hash.clone(),
        duration: state.duration,
        kind: EntryKind::Video,
        flags: 0,
        audio_fingerprint: None,
        fp_algorithm: state.algorithm,
        fp_version: state.version,
        thumbnail_count: state.thumbnail_count,
        width: None,
        height: None,
        bitrate: None,
        codec: None,
        fps: None,
        captured_millis: None,
        identity: None,
        missing: false,
    }
}

/// Splits rotated cache rows into the orientation hashes of each expected
/// position. Requires the quarter turns (and, with `mirror`, their horizontal
/// mirrors); extra rows are ignored. Returns `None` when a position is missing
/// or lacks a required variant.
fn group_variants(
    rows: &[(f64, u32, [u64; 4])],
    expected: &[f64],
    mirror: bool,
) -> Option<Vec<[PdqHash; 8]>> {
    let variants = if mirror { 8 } else { 4 };
    let mut groups = Vec::with_capacity(expected.len());
    for &position in expected {
        let mut turns: [Option<PdqHash>; 8] = [None; 8];
        for row in rows.iter().filter(|row| row.0 == position) {
            if (row.1 as usize) < variants {
                turns[row.1 as usize] = Some(PdqHash(row.2));
            }
        }
        let mut group = [PdqHash([0; 4]); 8];
        for (index, turn) in turns.into_iter().enumerate().take(variants) {
            group[index] = turn?;
        }
        groups.push(group);
    }
    Some(groups)
}

/// Probes and PDQ-hashes every video under `root`, reusing the cache and
/// collecting per-file errors instead of aborting the whole pass.
pub fn scan_pdq_collect(
    root: &Path,
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
) -> anyhow::Result<PdqOutcome> {
    scan_pdq_collect_with_control(root, config, cache, source, &ScanControl::default())
}

/// Like [`scan_pdq_collect`], with a cancellation token and a progress
/// callback. Cancellation is checked before each file, so the file in flight
/// finishes; [`PdqOutcome::cancelled`] records whether the token was set.
pub fn scan_pdq_collect_with_control(
    root: &Path,
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
    control: &ScanControl<'_>,
) -> anyhow::Result<PdqOutcome> {
    let positions = sample_positions_in_range(
        config.thumbnail_count,
        config.sample_position_start,
        config.sample_position_end,
    );
    let expected: Vec<f64> = positions.iter().map(|&p| p as f64).collect();
    let rotations_enabled = config.compare_rotated;
    let mirror_enabled = config.compare_horizontally_flipped;
    let mut outcome = PdqOutcome::default();
    let walk = walk_roots(&[root.to_path_buf()], config);
    outcome.errors.extend(walk.skipped);
    let total = walk.files.len();
    let mut done = 0usize;
    let is_cancelled = || control.cancel.is_some_and(|token| token.load(Ordering::SeqCst));

    for path in walk.files {
        if is_cancelled() {
            outcome.cancelled = true;
            break;
        }
        if !crate::scan::wait_while_paused(control.cancel, control.pause) {
            outcome.cancelled = true;
            break;
        }
        done += 1;
        if let Some(on_progress) = control.on_progress {
            on_progress(ScanProgress {
                done,
                total,
                stage: ScanStage::Pdq,
                root: None,
            });
        }
        if file_kind(&path, false) != Some(EntryKind::Video) {
            continue;
        }

        let metadata = match std::fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(err) => {
                outcome.errors.push((path, err.to_string()));
                continue;
            }
        };
        let size = metadata.len();
        let mtime = mtime_millis(&metadata);
        let path_key = path.to_string_lossy().to_string();

        // PDQ state lives in its own row: the gray `files` row is never touched.
        let pdq_state = cache.get_pdq_file(&path_key)?;
        let cached = pdq_state.as_ref().map(pdq_state_as_cached);
        let state_compatible = cached
            .as_ref()
            .map(|entry| entry.is_compatible(PDQ_ALGORITHM, PDQ_VERSION, expected.len()))
            .unwrap_or(false);
        // Rotation-aware entries need all four hashes of every position;
        // plain entries only need rotation 0.
        let cached_hashes = if state_compatible && !rotations_enabled {
            cache.get_pdq_samples(&path_key)?
        } else {
            Vec::new()
        };
        let cached_rotations = if state_compatible && rotations_enabled {
            group_variants(
                &cache.get_pdq_samples_rotated(&path_key)?,
                &expected,
                mirror_enabled,
            )
        } else {
            None
        };
        let compatible = state_compatible
            && if rotations_enabled {
                cached_rotations.is_some()
            } else {
                cached_hashes.len() == expected.len()
                    && cached_hashes
                        .iter()
                        .zip(&expected)
                        .all(|(sample, &position)| sample.0 == position)
            };
        let decision = decide(cached.as_ref(), size, mtime, || content_hash(&path).ok());

        match decision {
            CacheDecision::Reuse | CacheDecision::KeepAnalysis if compatible => {
                let state = pdq_state.expect("compatible pdq cache entry");
                if decision == CacheDecision::KeepAnalysis {
                    cache.upsert_pdq_file(&PdqFileState {
                        mtime,
                        ..state.clone()
                    })?;
                }
                let (hashes, rotations) = if let Some(rotations) = cached_rotations {
                    (
                        rotations.iter().map(|turns| turns[0]).collect(),
                        rotations.into_iter().map(Some).collect(),
                    )
                } else {
                    (
                        cached_hashes.iter().map(|sample| PdqHash(sample.1)).collect(),
                        Vec::new(),
                    )
                };
                outcome.entries.push(PdqEntry {
                    path,
                    duration: state.duration,
                    hashes,
                    rotations,
                });
            }
            _ => {
                let duration = match source.probe(&path) {
                    Ok(info) => info.duration_seconds,
                    Err(err) => {
                        outcome.errors.push((path, format!("{err:#}")));
                        continue;
                    }
                };
                let mut hashes = Vec::new();
                let mut rotations = Vec::new();
                let mut stored: Vec<(f64, u32, [u64; 4])> = Vec::new();
                let mut failed = false;
                for &position in &positions {
                    let timestamp =
                        sample_timestamp(duration, position, config.max_sampling_duration_seconds);
                    match source.gray_frame_512(&path, timestamp) {
                        Ok(Some(frame)) => {
                            let base = pdq_hash(&frame).0;
                            hashes.push(base);
                            let mut turns = [base; 8];
                            if rotations_enabled {
                                for (turn, slot) in turns.iter_mut().enumerate().take(4).skip(1) {
                                    *slot = pdq_hash(&rotate_gray(&frame, 512, turn as u8)).0;
                                }
                                if mirror_enabled {
                                    let mirrored = flip_gray(&frame, 512);
                                    for turn in 0..4 {
                                        turns[4 + turn] =
                                            pdq_hash(&rotate_gray(&mirrored, 512, turn as u8)).0;
                                    }
                                }
                            }
                            let turn_count = if !rotations_enabled {
                                1
                            } else if mirror_enabled {
                                8
                            } else {
                                4
                            };
                            for (rotation, hash) in turns.iter().enumerate().take(turn_count) {
                                stored.push((position as f64, rotation as u32, hash.0));
                            }
                            if rotations_enabled {
                                rotations.push(Some(turns));
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            outcome.errors.push((path.clone(), format!("{err:#}")));
                            failed = true;
                            break;
                        }
                    }
                }
                if failed || hashes.is_empty() {
                    continue;
                }
                cache.upsert_pdq_file(&PdqFileState {
                    path: path_key.clone(),
                    size,
                    mtime,
                    content_hash: content_hash(&path).ok(),
                    duration,
                    algorithm: PDQ_ALGORITHM,
                    version: PDQ_VERSION,
                    thumbnail_count: expected.len() as u32,
                })?;
                // Rotation 0 goes through the bulk writer (which clears the
                // path's old rows); the other turns are appended one by one.
                let base: Vec<(f64, [u64; 4])> = stored
                    .iter()
                    .filter(|row| row.1 == 0)
                    .map(|row| (row.0, row.2))
                    .collect();
                cache.put_pdq_samples(&path_key, &base)?;
                for (position, rotation, hash) in stored.iter().filter(|row| row.1 != 0) {
                    cache.put_pdq_sample(&path_key, *position, *rotation, *hash)?;
                }
                outcome.entries.push(PdqEntry {
                    path,
                    duration,
                    hashes,
                    rotations,
                });
            }
        }
    }
    outcome.cancelled |= is_cancelled();
    outcome.entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(outcome)
}

/// Probes and PDQ-hashes every video under `root`, reusing the cache.
pub fn scan_pdq(
    root: &Path,
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
) -> anyhow::Result<Vec<PdqEntry>> {
    Ok(scan_pdq_collect(root, config, cache, source)?.entries)
}

/// Quorum comparison over 256-bit PDQ hashes (same semantics as pHash).
pub fn compare_pdq(a: &[PdqHash], b: &[PdqHash], config: &Config) -> Option<f32> {
    let sample_count = a.len().min(b.len());
    if sample_count == 0 {
        return None;
    }
    let required_matches = config.required_phash_matches(sample_count);
    let max_bits = ((1.0 - config.percent as f64 / 100.0) * 256.0).floor() as u32;

    let mut matches = 0usize;
    let mut diff_sum = 0f32;
    for j in 0..sample_count {
        let distance = a[j].hamming(&b[j]);
        let similarity = 1.0 - distance as f32 / 256.0;
        diff_sum += 1.0 - similarity;
        if distance <= max_bits {
            matches += 1;
        } else if matches + (sample_count - j - 1) < required_matches {
            return None;
        }
    }
    if matches < required_matches {
        return None;
    }
    Some(diff_sum / sample_count as f32)
}

/// Best Hamming distance at one position over the allowed orientation
/// variants: all pairs of relative rotations, including the mirrored turns
/// when `mirror` is set.
fn best_rotation_distance(a: &PdqEntry, b: &PdqEntry, index: usize, mirror: bool) -> u32 {
    let variants = if mirror { 8 } else { 4 };
    let a_rotations = a.rotations.get(index).and_then(|turns| turns.as_ref());
    let b_rotations = b.rotations.get(index).and_then(|turns| turns.as_ref());
    match (a_rotations, b_rotations) {
        (Some(a_rotations), Some(b_rotations)) => {
            let mut best = u32::MAX;
            for ra in 0..variants {
                for rb in 0..variants {
                    best = best.min(a_rotations[ra].hamming(&b_rotations[rb]));
                }
            }
            best
        }
        (None, Some(b_rotations)) => b_rotations[..variants]
            .iter()
            .map(|hash| a.hashes[index].hamming(hash))
            .min()
            .unwrap_or(u32::MAX),
        (Some(a_rotations), None) => a_rotations[..variants]
            .iter()
            .map(|hash| b.hashes[index].hamming(hash))
            .min()
            .unwrap_or(u32::MAX),
        (None, None) => a.hashes[index].hamming(&b.hashes[index]),
    }
}

/// Quorum comparison like [`compare_pdq`], but each position is aligned by its
/// best relative rotation first. Mirrored orientations are only considered
/// when `compare_horizontally_flipped` is set.
pub fn compare_pdq_rotated(a: &PdqEntry, b: &PdqEntry, config: &Config) -> Option<f32> {
    let sample_count = a.hashes.len().min(b.hashes.len());
    if sample_count == 0 {
        return None;
    }
    let required_matches = config.required_phash_matches(sample_count);
    let max_bits = ((1.0 - config.percent as f64 / 100.0) * 256.0).floor() as u32;

    let mut matches = 0usize;
    let mut diff_sum = 0f32;
    for j in 0..sample_count {
        let distance = best_rotation_distance(a, b, j, config.compare_horizontally_flipped);
        diff_sum += distance as f32 / 256.0;
        if distance <= max_bits {
            matches += 1;
        } else if matches + (sample_count - j - 1) < required_matches {
            return None;
        }
    }
    if matches < required_matches {
        return None;
    }
    Some(diff_sum / sample_count as f32)
}

/// Groups PDQ entries by similarity, validating with the daisy-chain splitter.
pub fn compare_pdq_entries(entries: &[PdqEntry], config: &Config) -> Vec<NearDuplicateGroup> {
    compare_pdq_entries_with(entries, config, |_, _| true)
}

/// Like [`compare_pdq_entries`], but `pair_allowed` can exclude candidate
/// pairs (ignore lists, reference folders), mirroring
/// [`crate::scan::compare_entries_with`].
pub fn compare_pdq_entries_with(
    entries: &[PdqEntry],
    config: &Config,
    pair_allowed: impl Fn(&Path, &Path) -> bool,
) -> Vec<NearDuplicateGroup> {
    let mut pairs: HashMap<(usize, usize), f32> = HashMap::new();
    for i in 0..entries.len() {
        for j in i + 1..entries.len() {
            if !duration_matches(entries[i].duration, entries[j].duration, config) {
                continue;
            }
            if !pair_allowed(&entries[i].path, &entries[j].path) {
                continue;
            }
            let difference = if config.compare_rotated {
                compare_pdq_rotated(&entries[i], &entries[j], config)
            } else {
                compare_pdq(&entries[i].hashes, &entries[j].hashes, config)
            };
            if let Some(difference) = difference {
                pairs.insert((i, j), difference);
            }
        }
    }

    let components = connected_components(entries.len(), |a, b| {
        let key = if a < b { (a, b) } else { (b, a) };
        pairs.contains_key(&key)
    });

    let mut groups = Vec::new();
    for component in components {
        if component.len() < 2 {
            continue;
        }
        let split = daisy_chain_split(
            component.len(),
            |a, b| {
                let (ga, gb) = (component[a], component[b]);
                let key = if ga < gb { (ga, gb) } else { (gb, ga) };
                pairs.contains_key(&key)
            },
            MATRIX_BUDGET_BYTES,
        );
        for group in split.groups {
            if group.len() < 2 {
                continue;
            }
            let mut indices: Vec<usize> = group.iter().map(|&local| component[local]).collect();
            indices.sort_unstable();
            let mut difference = f32::MAX;
            for x in 0..indices.len() {
                for y in x + 1..indices.len() {
                    if let Some(&d) = pairs.get(&(indices[x], indices[y])) {
                        difference = difference.min(d);
                    }
                }
            }
            let mut paths: Vec<PathBuf> = indices.iter().map(|&i| entries[i].path.clone()).collect();
            paths.sort();
            groups.push(NearDuplicateGroup {
                paths,
                difference: if difference == f32::MAX { 0.0 } else { difference },
            });
        }
    }
    groups.sort_by(|a, b| a.paths.cmp(&b.paths));
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::probe::MediaInfo;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct FakePdqSource {
        probe_calls: AtomicUsize,
        frame_calls: AtomicUsize,
        frame: Vec<u8>,
        fail_path: Option<PathBuf>,
    }

    impl FakePdqSource {
        fn new() -> Self {
            Self {
                probe_calls: AtomicUsize::new(0),
                frame_calls: AtomicUsize::new(0),
                frame: (0..512 * 512).map(|i| (i % 251) as u8).collect(),
                fail_path: None,
            }
        }
    }

    impl FrameSource for FakePdqSource {
        fn probe(&self, _path: &Path) -> anyhow::Result<MediaInfo> {
            self.probe_calls.fetch_add(1, Ordering::SeqCst);
            Ok(MediaInfo {
                duration_seconds: 10.0,
                bitrate_bps: None,
                streams: Vec::new(),
                tags: Default::default(),
            })
        }

        fn gray_frame(
            &self,
            _path: &Path,
            _timestamp_seconds: f64,
        ) -> anyhow::Result<Option<Vec<u8>>> {
            Ok(None)
        }

        fn audio_pcm(&self, _path: &Path) -> anyhow::Result<Vec<i16>> {
            anyhow::bail!("unsupported")
        }

        fn gray_frame_512(
            &self,
            path: &Path,
            _timestamp_seconds: f64,
        ) -> anyhow::Result<Option<Vec<u8>>> {
            self.frame_calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_path.as_deref() == Some(path) {
                anyhow::bail!("cannot decode {}", path.display());
            }
            Ok(Some(self.frame.clone()))
        }
    }

    #[test]
    fn pdq_scan_does_not_clobber_the_gray_row() {
        // Seed the files row as the gray scan would.
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir(&media).unwrap();
        let file = media.join("a.mp4");
        std::fs::write(&file, b"video-a").unwrap();
        let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
        let key = file.to_string_lossy().to_string();
        let metadata = std::fs::metadata(&file).unwrap();
        let gray_row = CachedFile {
            path: key.clone(),
            size: metadata.len(),
            mtime: mtime_millis(&metadata),
            content_hash: None,
            duration: 10.0,
            kind: EntryKind::Video,
            flags: 0,
            audio_fingerprint: None,
            fp_algorithm: crate::fingerprint::FINGERPRINT_ALGORITHM_GRAY_PHASH,
            fp_version: crate::fingerprint::FINGERPRINT_VERSION,
            thumbnail_count: 4,
            width: Some(320),
            height: Some(180),
            bitrate: None,
            codec: None,
            fps: None,
            captured_millis: None,
            identity: None,
            missing: false,
        };
        cache.upsert_file(&gray_row).unwrap();

        scan_pdq(&media, &Config::default(), &mut cache, &FakePdqSource::new()).unwrap();

        let after = cache.get_file(&key).unwrap().unwrap();
        assert_eq!(after.width, Some(320), "PDQ must not overwrite gray attributes");
        assert_eq!(after.fp_algorithm, crate::fingerprint::FINGERPRINT_ALGORITHM_GRAY_PHASH);
    }

    #[test]
    fn one_bad_file_does_not_abort_the_pdq_pass() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir(&media).unwrap();
        std::fs::write(media.join("bad.mp4"), b"bad").unwrap();
        std::fs::write(media.join("good.mp4"), b"good").unwrap();
        let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
        let mut source = FakePdqSource::new();
        source.fail_path = Some(media.join("bad.mp4"));

        let outcome = scan_pdq_collect(&media, &Config::default(), &mut cache, &source).unwrap();
        assert_eq!(outcome.entries.len(), 1);
        assert_eq!(outcome.errors.len(), 1);
    }

    #[test]
    fn rescan_reuses_pdq_cache() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir(&media).unwrap();
        std::fs::write(media.join("a.mp4"), b"video-a").unwrap();
        let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
        let source = FakePdqSource::new();

        let first = scan_pdq(&media, &Config::default(), &mut cache, &source).unwrap();
        assert_eq!(first.len(), 1);
        let (probes, frames) = (source.probe_calls.load(Ordering::SeqCst), source.frame_calls.load(Ordering::SeqCst));

        let second = scan_pdq(&media, &Config::default(), &mut cache, &source).unwrap();
        assert_eq!(second[0].hashes, first[0].hashes);
        assert_eq!(source.probe_calls.load(Ordering::SeqCst), probes, "probe must not rerun");
        assert_eq!(source.frame_calls.load(Ordering::SeqCst), frames, "sampling must not rerun");
    }

    #[test]
    fn mirror_scan_stores_eight_variants_and_reuses_them() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir(&media).unwrap();
        let file = media.join("a.mp4");
        std::fs::write(&file, b"video-a").unwrap();
        let key = file.to_string_lossy().to_string();
        let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
        let source = FakePdqSource::new();
        let config = Config {
            compare_rotated: true,
            compare_horizontally_flipped: true,
            ..Config::default()
        };

        let first = scan_pdq(&media, &config, &mut cache, &source).unwrap();
        assert_eq!(cache.get_pdq_samples_rotated(&key).unwrap().len(), 8);
        let rotations = first[0].rotations[0].unwrap();
        assert_eq!(rotations[0], first[0].hashes[0]);
        let frames = source.frame_calls.load(Ordering::SeqCst);

        let second = scan_pdq(&media, &config, &mut cache, &source).unwrap();
        assert_eq!(second[0].rotations, first[0].rotations);
        assert_eq!(
            source.frame_calls.load(Ordering::SeqCst),
            frames,
            "sampling must not rerun"
        );
    }

    #[test]
    fn mirror_flag_controls_whether_eight_rows_are_required() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir(&media).unwrap();
        let file = media.join("a.mp4");
        std::fs::write(&file, b"video-a").unwrap();
        let key = file.to_string_lossy().to_string();
        let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
        let source = FakePdqSource::new();
        let rotated = Config {
            compare_rotated: true,
            ..Config::default()
        };
        let mirrored = Config {
            compare_rotated: true,
            compare_horizontally_flipped: true,
            ..Config::default()
        };

        scan_pdq(&media, &rotated, &mut cache, &source).unwrap();
        assert_eq!(cache.get_pdq_samples_rotated(&key).unwrap().len(), 4);
        let frames = source.frame_calls.load(Ordering::SeqCst);

        // Mirror on needs eight rows: the four-row cache is rejected.
        scan_pdq(&media, &mirrored, &mut cache, &source).unwrap();
        assert_eq!(cache.get_pdq_samples_rotated(&key).unwrap().len(), 8);
        let frames_after_resample = source.frame_calls.load(Ordering::SeqCst);
        assert!(frames_after_resample > frames);

        // Mirror off still reads the first four rows of the eight-row cache.
        scan_pdq(&media, &rotated, &mut cache, &source).unwrap();
        assert_eq!(source.frame_calls.load(Ordering::SeqCst), frames_after_resample);
    }

    fn hash(bit_pattern: u64) -> PdqHash {
        PdqHash([bit_pattern; 4])
    }

    #[test]
    fn identical_hashes_match_with_zero_difference() {
        let a = [hash(0xAAAA), hash(0x5555)];
        assert_eq!(compare_pdq(&a, &a, &Config::default()), Some(0.0));
    }

    #[test]
    fn opposite_hashes_do_not_match() {
        let a = [hash(0)];
        let b = [hash(u64::MAX)];
        assert_eq!(compare_pdq(&a, &b, &Config::default()), None);
    }

    #[test]
    fn quorum_is_honored() {
        let a = [hash(0), hash(0)];
        let b = [hash(0), hash(u64::MAX)];
        // 1 of 2 matches: fails at 60% (needs 2) ...
        assert_eq!(compare_pdq(&a, &b, &Config::default()), None);
        // ... but passes when only 1 match is required.
        let config = Config {
            phash_required_matching_sample_ratio: 0.4,
            ..Config::default()
        };
        let difference = compare_pdq(&a, &b, &config).unwrap();
        assert_eq!(difference, 0.5);
    }

    #[test]
    fn relative_rotation_matches_rotated_hashes() {
        // Same frame at rotation 0 vs a hash set where rotation 1 equals it.
        let a = PdqEntry { path: "a.mp4".into(), duration: 10.0, hashes: vec![hash(7)],
            rotations: vec![Some([hash(7), hash(9), hash(11), hash(13), hash(1), hash(2), hash(3), hash(4)])] };
        let b = PdqEntry { path: "b.mp4".into(), duration: 10.0, hashes: vec![hash(9)],
            rotations: vec![Some([hash(9), hash(11), hash(13), hash(7), hash(4), hash(3), hash(2), hash(1)])] };
        let config = Config { compare_rotated: true, ..Config::default() };
        assert!(compare_pdq(&a.hashes, &b.hashes, &config).is_none());
        assert!(compare_pdq_rotated(&a, &b, &config).is_some());
    }

    #[test]
    fn group_variants_requires_mirror_rows_only_when_mirroring() {
        let expected = [0.5];
        let rows = |count: u32| -> Vec<(f64, u32, [u64; 4])> {
            (0..count)
                .map(|rotation| (0.5, rotation, [rotation as u64; 4]))
                .collect()
        };
        let four = rows(4);
        let eight = rows(8);

        assert!(group_variants(&four, &expected, false).is_some());
        assert!(group_variants(&four, &expected, true).is_none());
        let grouped = group_variants(&eight, &expected, true).unwrap();
        assert_eq!(grouped[0][7], PdqHash([7; 4]));
        // Mirror off ignores the extra mirrored rows.
        let grouped = group_variants(&eight, &expected, false).unwrap();
        assert_eq!(grouped[0][3], PdqHash([3; 4]));
    }

    #[test]
    fn mirrored_hashes_match_only_with_the_flag() {
        let base = [hash(0), hash(0), hash(0), hash(0)];
        let mirrored = [hash(u64::MAX), hash(u64::MAX), hash(u64::MAX), hash(u64::MAX)];
        let a = PdqEntry { path: "a.mp4".into(), duration: 10.0, hashes: vec![hash(0)],
            rotations: vec![Some([base[0], base[1], base[2], base[3], mirrored[0], mirrored[1], mirrored[2], mirrored[3]])] };
        let b = PdqEntry { path: "b.mp4".into(), duration: 10.0, hashes: vec![hash(u64::MAX)],
            rotations: vec![Some([hash(u64::MAX), hash(u64::MAX), hash(u64::MAX), hash(u64::MAX), hash(0), hash(0), hash(0), hash(0)])] };
        let off = Config { compare_rotated: true, compare_horizontally_flipped: false, ..Config::default() };
        let on = Config { compare_rotated: true, compare_horizontally_flipped: true, ..Config::default() };
        assert!(compare_pdq_rotated(&a, &b, &off).is_none());
        assert!(compare_pdq_rotated(&a, &b, &on).is_some());
    }

    #[test]
    fn entries_group_by_hash_and_duration() {
        let entry = |path: &str, duration: f64, value: u64| PdqEntry {
            path: PathBuf::from(path),
            duration,
            hashes: vec![hash(value)],
            rotations: Vec::new(),
        };
        let entries = vec![
            entry("a.mp4", 10.0, 7),
            entry("b.mp4", 10.5, 7),
            entry("c.mp4", 100.0, 7), // duration gate
            entry("d.mp4", 10.0, 0),  // different hash
        ];
        let groups = compare_pdq_entries(&entries, &Config::default());
        assert_eq!(groups.len(), 1);
        assert_eq!(
            groups[0].paths,
            vec![PathBuf::from("a.mp4"), PathBuf::from("b.mp4")]
        );
    }

    #[test]
    fn pdq_control_cancel_skips_the_remaining_files() {
        let dir = tempfile::tempdir().unwrap();
        let media = dir.path().join("media");
        std::fs::create_dir(&media).unwrap();
        std::fs::write(media.join("a.mp4"), b"a").unwrap();
        std::fs::write(media.join("b.mp4"), b"b").unwrap();
        let mut cache = Cache::open(&dir.path().join("cache.db")).unwrap();
        let cancel = std::sync::atomic::AtomicBool::new(true);
        let control = ScanControl { cancel: Some(&cancel), pause: None, on_progress: None };

        let outcome = scan_pdq_collect_with_control(&media, &Config::default(), &mut cache, &FakePdqSource::new(), &control).unwrap();
        assert!(outcome.entries.is_empty());
        assert_eq!(outcome.cancelled, true);
    }
}
