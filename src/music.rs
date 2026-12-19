//! Music duplicate detection: metadata tags plus optional audio-content
//! comparison, cached in the `music_files` table.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use crate::audio::fingerprint_from_pcm;
use crate::cache::{decide_identity, Cache, CacheDecision, MusicFileState};
use crate::config::Config;
use crate::group::{connected_components, daisy_chain_split};
use crate::partial::is_silent_fingerprint;
use crate::sample::FrameSource;
use crate::scan::{content_hash, mtime_millis, walk_roots};

/// Audio file extensions understood by the music mode.
pub const AUDIO_EXTENSIONS: &[&str] =
    &["mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "wma"];

const DEFAULT_MATRIX_BUDGET_BYTES: u64 = 1 << 30;

/// Metadata tags used for music comparison.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MusicTags {
    pub title: Option<String>,
    pub artist: Option<String>,
    pub album: Option<String>,
    pub year: Option<String>,
    pub genre: Option<String>,
}

impl MusicTags {
    /// Reads the lowercase keys probe stores; blank values count as missing.
    pub fn from_tags(tags: &BTreeMap<String, String>) -> Self {
        let get = |key: &str| {
            tags.get(key)
                .map(|value| value.trim())
                .filter(|value| !value.is_empty())
                .map(str::to_string)
        };
        Self {
            title: get("title"),
            artist: get("artist"),
            album: get("album"),
            year: get("year"),
            genre: get("genre"),
        }
    }
}

/// One music file with the data the comparison needs.
#[derive(Debug, Clone, PartialEq)]
pub struct MusicEntry {
    pub path: PathBuf,
    pub size: u64,
    pub duration: f64,
    pub tags: MusicTags,
    pub audio_fingerprint: Option<Vec<u32>>,
}

/// A set of music files that are duplicates of each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MusicGroup {
    pub paths: Vec<PathBuf>,
}

/// True when the path has an audio extension (case-insensitive).
fn is_audio_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(|extension| AUDIO_EXTENSIONS.contains(&extension.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

fn present(tag: &Option<String>) -> Option<&str> {
    tag.as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

/// Exact (case-insensitive) match is 1, containment 0.5, otherwise 0.
fn string_similarity(a: &str, b: &str) -> f32 {
    let (a, b) = (a.to_lowercase(), b.to_lowercase());
    if a == b {
        1.0
    } else if a.contains(&b) || b.contains(&a) {
        0.5
    } else {
        0.0
    }
}

/// Present tag values in title, artist, album, year order, lowercased.
fn lowered_tags(tags: &MusicTags) -> [Option<String>; 4] {
    [
        present(&tags.title).map(str::to_lowercase),
        present(&tags.artist).map(str::to_lowercase),
        present(&tags.album).map(str::to_lowercase),
        present(&tags.year).map(str::to_lowercase),
    ]
}

/// Weighted tag similarity: title 0.5, artist 0.3, album 0.15, year 0.05.
/// Fields missing on either side are dropped from the denominator.
pub fn tag_similarity(a: &MusicTags, b: &MusicTags) -> f32 {
    weighted_tag_similarity(&lowered_tags(a), &lowered_tags(b))
}

/// Weighted similarity of two lowercased tag sets, aligned by field.
fn weighted_tag_similarity(a: &[Option<String>; 4], b: &[Option<String>; 4]) -> f32 {
    let mut score = 0.0f32;
    let mut weight_sum = 0.0f32;
    for ((left, right), weight) in a.iter().zip(b).zip([0.5f32, 0.3, 0.15, 0.05]) {
        let (Some(left), Some(right)) = (left, right) else {
            continue;
        };
        weight_sum += weight;
        score += weight * string_similarity(left, right);
    }
    if weight_sum == 0.0 {
        0.0
    } else {
        score / weight_sum
    }
}

/// Best window match of the shorter fingerprint inside the longer one,
/// normalized by the shorter length. `None` without audio.
///
/// Windows are scored by the fraction of identical words. The words are
/// 32-bit chroma comparisons, and bit-level Hamming would rate two unrelated
/// sparse words as nearly equal (small values share their high zero bits),
/// so whole-word agreement is the meaningful measure here.
pub fn content_similarity(a: &[u32], b: &[u32]) -> Option<f32> {
    if a.is_empty() || b.is_empty() {
        return None;
    }
    let (shorter, longer) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let mut best = 0.0f32;
    for offset in 0..=longer.len() - shorter.len() {
        let window = &longer[offset..offset + shorter.len()];
        let matching = shorter
            .iter()
            .zip(window)
            .filter(|(left, right)| left == right)
            .count();
        best = best.max(matching as f32 / shorter.len() as f32);
    }
    Some(best)
}

/// Duration prefilter for music pairs, using the music-specific tolerance.
pub fn music_duration_matches(a: f64, b: f64, config: &Config) -> bool {
    let tolerance =
        a.min(b).max(0.0) * config.music_duration_tolerance_percent.max(0.0) / 100.0;
    (a - b).abs() <= tolerance
}

/// Per-file pair inputs, prepared once: duration, lowercased tags and the
/// fingerprint slice when it is present and not silent.
struct PairData<'a> {
    duration: f64,
    tags: [Option<String>; 4],
    fingerprint: Option<&'a [u32]>,
}

fn pair_data(entry: &MusicEntry) -> PairData<'_> {
    PairData {
        duration: entry.duration,
        tags: lowered_tags(&entry.tags),
        // Two silent tracks would otherwise match each other perfectly.
        fingerprint: entry
            .audio_fingerprint
            .as_deref()
            .filter(|fingerprint| !is_silent_fingerprint(fingerprint)),
    }
}

/// Pair score (0..=1) when the pair passes the duration gate and matches by
/// tags or, in content mode, by audio content; `None` otherwise.
fn pair_is_similar(a: &PairData, b: &PairData, config: &Config) -> Option<f32> {
    if !music_duration_matches(a.duration, b.duration, config) {
        return None;
    }
    let tag_score = weighted_tag_similarity(&a.tags, &b.tags);
    if tag_score >= config.music_tag_threshold {
        return Some(tag_score);
    }
    if !config.music_compare_content {
        return None;
    }
    match (a.fingerprint, b.fingerprint) {
        (Some(first), Some(second)) => content_similarity(first, second)
            .filter(|&similarity| similarity >= config.music_content_threshold),
        _ => None,
    }
}

/// Loads one file's music state from the cache, probing or fingerprinting it
/// again only when the cached row is missing or stale.
fn music_entry(
    path: &Path,
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
) -> anyhow::Result<MusicEntry> {
    let metadata = std::fs::metadata(path)?;
    let size = metadata.len();
    let mtime = mtime_millis(&metadata);
    let path_key = path.to_string_lossy().to_string();
    let cached = cache.get_music_file(&path_key)?;
    let decision = decide_identity(
        cached
            .as_ref()
            .map(|entry| (entry.size, entry.mtime, entry.content_hash.as_deref())),
        size,
        mtime,
        || content_hash(path).ok(),
    );

    let mut write_back = decision != CacheDecision::Reuse;
    let mut state = match (decision, cached) {
        (CacheDecision::Reuse, Some(state)) => state,
        (CacheDecision::KeepAnalysis, Some(mut state)) => {
            state.mtime = mtime;
            state
        }
        _ => {
            let info = source.probe(path)?;
            MusicFileState {
                path: path_key,
                size,
                mtime,
                content_hash: content_hash(path).ok(),
                duration: info.duration_seconds,
                tags: info.tags,
                audio_fingerprint: None,
            }
        }
    };

    if config.music_compare_content && state.audio_fingerprint.is_none() {
        state.audio_fingerprint = Some(fingerprint_from_pcm(&source.audio_pcm(path)?));
        write_back = true;
    }
    if write_back {
        cache.upsert_music_file(&state)?;
    }

    Ok(MusicEntry {
        path: path.to_path_buf(),
        size: state.size,
        duration: state.duration,
        tags: MusicTags::from_tags(&state.tags),
        audio_fingerprint: state.audio_fingerprint,
    })
}

/// Finds duplicate music files: tag similarity, or audio-content similarity
/// when `music_compare_content` is set, always gated by duration.
pub fn find_music_duplicates(
    root: &Path,
    config: &Config,
    cache: &mut Cache,
    source: &dyn FrameSource,
) -> anyhow::Result<Vec<MusicGroup>> {
    let paths: Vec<PathBuf> = walk_roots(&[root.to_path_buf()], config)
        .files
        .into_iter()
        .filter(|path| is_audio_file(path))
        .collect();

    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        // A file that cannot be probed is skipped like an unreadable entry.
        if let Ok(entry) = music_entry(&path, config, cache, source) {
            entries.push(entry);
        }
    }

    let prepared: Vec<PairData> = entries.iter().map(pair_data).collect();
    // Pair scores are memoized once and shared by the component and
    // daisy-chain passes.
    let pair_scores = RefCell::new(HashMap::<(usize, usize), Option<f32>>::new());
    let pair_score = |a: usize, b: usize| -> Option<f32> {
        let key = if a < b { (a, b) } else { (b, a) };
        if let Some(score) = pair_scores.borrow().get(&key).copied() {
            return score;
        }
        let score = pair_is_similar(&prepared[key.0], &prepared[key.1], config);
        pair_scores.borrow_mut().insert(key, score);
        score
    };
    let mut groups = Vec::new();
    for component in connected_components(entries.len(), |a, b| pair_score(a, b).is_some()) {
        if component.len() < 2 {
            continue;
        }
        let split = daisy_chain_split(
            component.len(),
            |a, b| pair_score(component[a], component[b]).is_some(),
            DEFAULT_MATRIX_BUDGET_BYTES,
        );
        for group in split.groups {
            if group.len() < 2 {
                continue;
            }
            let mut paths: Vec<PathBuf> = group
                .iter()
                .map(|&local| entries[component[local]].path.clone())
                .collect();
            paths.sort();
            groups.push(MusicGroup { paths });
        }
    }
    groups.sort_by(|a, b| a.paths.cmp(&b.paths));
    Ok(groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    #[test]
    fn tag_similarity_ignores_missing_fields() {
        let a = MusicTags { title: Some("Song".into()), artist: Some("A".into()), ..MusicTags::default() };
        let b = MusicTags { title: Some("Song".into()), artist: Some("A".into()), album: Some("X".into()), ..MusicTags::default() };
        assert_eq!(tag_similarity(&a, &b), 1.0);
    }

    #[test]
    fn tag_similarity_separates_different_artists() {
        let a = MusicTags { title: Some("Song".into()), artist: Some("A".into()), ..MusicTags::default() };
        let b = MusicTags { title: Some("Song".into()), artist: Some("B".into()), ..MusicTags::default() };
        assert!(tag_similarity(&a, &b) < 0.8);
    }

    #[test]
    fn content_similarity_prefers_the_aligned_window() {
        let a = vec![1u32, 2, 3, 4, 5];
        let b = vec![0u32, 9, 1, 2, 3, 4, 5];
        assert!(content_similarity(&a, &b).unwrap() > 0.95);
        assert!(content_similarity(&a, &[7u32, 7, 7]).unwrap() < 0.5);
    }

    #[test]
    fn duration_gate_is_five_percent_by_default() {
        let config = Config::default();
        assert!(music_duration_matches(10.0, 10.4, &config));
        assert!(!music_duration_matches(10.0, 11.0, &config));
    }

    #[test]
    fn from_tags_reads_lowercase_keys() {
        let mut tags = std::collections::BTreeMap::new();
        for (key, value) in [
            ("title", "Song"),
            ("artist", "A"),
            ("album", "Album"),
            ("year", "2001"),
            ("genre", "Rock"),
            ("encoder", "LAME"),
        ] {
            tags.insert(key.to_string(), value.to_string());
        }
        let music = MusicTags::from_tags(&tags);
        assert_eq!(music.title.as_deref(), Some("Song"));
        assert_eq!(music.artist.as_deref(), Some("A"));
        assert_eq!(music.album.as_deref(), Some("Album"));
        assert_eq!(music.year.as_deref(), Some("2001"));
        assert_eq!(music.genre.as_deref(), Some("Rock"));
    }

    #[test]
    fn tag_similarity_scores_containment_half() {
        let a = MusicTags { title: Some("Song".into()), ..MusicTags::default() };
        let b = MusicTags { title: Some("Song (Remastered)".into()), ..MusicTags::default() };
        assert_eq!(tag_similarity(&a, &b), 0.5);
    }

    #[test]
    fn tag_similarity_without_common_fields_is_zero() {
        let a = MusicTags { title: Some("Song".into()), ..MusicTags::default() };
        assert_eq!(tag_similarity(&a, &MusicTags::default()), 0.0);
    }

    #[test]
    fn content_similarity_is_none_for_empty_fingerprints() {
        assert_eq!(content_similarity(&[], &[1, 2]), None);
        assert_eq!(content_similarity(&[1], &[]), None);
    }

    #[test]
    fn duration_gate_follows_the_configured_tolerance() {
        let config = Config { music_duration_tolerance_percent: 10.0, ..Config::default() };
        assert!(music_duration_matches(10.0, 10.9, &config));
        assert!(!music_duration_matches(10.0, 11.2, &config));
    }

    #[test]
    fn pair_is_similar_compares_content_in_content_mode() {
        let config = Config { music_compare_content: true, ..Config::default() };
        let identical = [1u32, 2, 3, 4];
        let unrelated = [9u32, 9, 9, 9];
        let a = PairData {
            duration: 10.0,
            tags: [None, None, None, None],
            fingerprint: Some(&identical),
        };
        let b = PairData {
            duration: 10.0,
            tags: [None, None, None, None],
            fingerprint: Some(&identical),
        };
        let c = PairData {
            duration: 10.0,
            tags: [None, None, None, None],
            fingerprint: Some(&unrelated),
        };
        assert!(pair_is_similar(&a, &b, &config).is_some());
        assert!(pair_is_similar(&a, &c, &config).is_none());
    }
}
