use std::cmp::Ordering;

use serde::{Deserialize, Serialize};

/// Quality score of one copy (0-100), modeled on viddupe: resolution 70%,
/// bitrate 30%. Higher is better.
pub fn quality_score(width: u32, height: u32, bitrate: u64) -> f32 {
    let pixels = width as f32 * height as f32;
    let resolution = (pixels / (3840.0 * 2160.0)).min(1.0);
    let bitrate_score = (bitrate as f32 / 20_000_000.0).min(1.0);
    ((0.7 * resolution + 0.3 * bitrate_score) * 100.0).clamp(0.0, 100.0)
}

/// Index of the best (highest score) copy, first one on ties.
pub fn best_index(scores: &[f32]) -> Option<usize> {
    let mut best: Option<(usize, f32)> = None;
    for (index, &score) in scores.iter().enumerate() {
        if best.map_or(true, |(_, current)| score > current) {
            best = Some((index, score));
        }
    }
    best.map(|(index, _)| index)
}

/// One dimension of the lexicographic quality comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum QualityCriterion {
    Resolution,
    Bitrate,
    Codec,
    Fps,
    Duration,
    DateModified,
}

impl QualityCriterion {
    /// Display name used by settings and the results table.
    pub fn label(self) -> &'static str {
        match self {
            Self::Resolution => "Resolution",
            Self::Bitrate => "Bitrate",
            Self::Codec => "Codec",
            Self::Fps => "FPS",
            Self::Duration => "Duration",
            Self::DateModified => "Date modified",
        }
    }
}

/// Whatever the pipeline could extract about one file. Missing values rank
/// lowest in every comparison.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MediaFacts {
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub bitrate: Option<u64>,
    pub codec: Option<String>,
    pub fps: Option<f64>,
    pub duration: f64,
    pub modified_millis: Option<i64>,
    /// Capture time from EXIF or the container's creation time, when known.
    pub captured_millis: Option<i64>,
}

/// Order-aware quality model: the first enabled criterion that differs
/// decides, the next one breaks ties.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QualityCriteria {
    pub order: Vec<QualityCriterion>,
    pub disabled: Vec<QualityCriterion>,
}

impl Default for QualityCriteria {
    fn default() -> Self {
        Self {
            order: vec![
                QualityCriterion::Resolution,
                QualityCriterion::Bitrate,
                QualityCriterion::Codec,
                QualityCriterion::Fps,
                QualityCriterion::Duration,
                QualityCriterion::DateModified,
            ],
            disabled: Vec::new(),
        }
    }
}

impl QualityCriteria {
    /// Enabled criteria in evaluation order.
    pub fn active(&self) -> impl Iterator<Item = QualityCriterion> + '_ {
        self.order
            .iter()
            .copied()
            .filter(|criterion| !self.disabled.contains(criterion))
    }

    /// Lexicographic comparison: the first enabled criterion that differs
    /// decides. Missing values always rank lowest.
    pub fn rank(&self, a: &MediaFacts, b: &MediaFacts) -> Ordering {
        for criterion in self.active() {
            let ordering = match criterion {
                QualityCriterion::Resolution => resolution_pixels(a).cmp(&resolution_pixels(b)),
                QualityCriterion::Bitrate => a.bitrate.cmp(&b.bitrate),
                QualityCriterion::Codec => a
                    .codec
                    .as_deref()
                    .map(codec_rank)
                    .cmp(&b.codec.as_deref().map(codec_rank)),
                QualityCriterion::Fps => cmp_optional_f64(a.fps, b.fps),
                QualityCriterion::Duration => cmp_optional_f64(Some(a.duration), Some(b.duration)),
                QualityCriterion::DateModified => a
                    .captured_millis
                    .or(a.modified_millis)
                    .cmp(&b.captured_millis.or(b.modified_millis)),
            };
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        Ordering::Equal
    }

    /// Index of the best-ranked item, first one on ties.
    pub fn best_index(&self, items: &[MediaFacts]) -> Option<usize> {
        let mut best: Option<usize> = None;
        for (index, item) in items.iter().enumerate() {
            if best.map_or(true, |current| {
                self.rank(item, &items[current]) == Ordering::Greater
            }) {
                best = Some(index);
            }
        }
        best
    }
}

/// Moves the criterion at `index` one slot up (`up`) or down. Returns false
/// when the index is out of range or already at the edge it would move to.
pub fn move_criterion(order: &mut Vec<QualityCriterion>, index: usize, up: bool) -> bool {
    if index >= order.len() {
        return false;
    }
    let target = if up {
        match index.checked_sub(1) {
            Some(target) => target,
            None => return false,
        }
    } else if index + 1 < order.len() {
        index + 1
    } else {
        return false;
    };
    order.swap(index, target);
    true
}

/// Enables or disables `criterion` in the ranking, keeping `disabled` free of
/// duplicates.
pub fn set_criterion_enabled(
    criteria: &mut QualityCriteria,
    criterion: QualityCriterion,
    enabled: bool,
) {
    criteria.disabled.retain(|&existing| existing != criterion);
    if !enabled {
        criteria.disabled.push(criterion);
    }
}

/// Codec preference: hevc/h265 > av1 > vp9 > h264 > anything else.
pub fn codec_rank(codec: &str) -> u8 {
    match codec.to_ascii_lowercase().as_str() {
        "hevc" | "h265" => 5,
        "av1" => 4,
        "vp9" => 3,
        "h264" => 2,
        _ => 1,
    }
}

/// Pixel count, or `None` when either dimension is unknown.
fn resolution_pixels(facts: &MediaFacts) -> Option<u64> {
    Some(u64::from(facts.width?) * u64::from(facts.height?))
}

/// `None` (and NaN) rank lowest; otherwise the larger value wins.
fn cmp_optional_f64(a: Option<f64>, b: Option<f64>) -> Ordering {
    match (finite(a), finite(b)) {
        (Some(a), Some(b)) => a.partial_cmp(&b).unwrap_or(Ordering::Equal),
        (Some(_), None) => Ordering::Greater,
        (None, Some(_)) => Ordering::Less,
        (None, None) => Ordering::Equal,
    }
}

fn finite(value: Option<f64>) -> Option<f64> {
    value.filter(|value| value.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn higher_resolution_wins() {
        let full_hd = quality_score(1920, 1080, 5_000_000);
        let sd = quality_score(640, 480, 5_000_000);
        assert!(full_hd > sd, "{full_hd} vs {sd}");
    }

    #[test]
    fn higher_bitrate_wins_at_same_resolution() {
        let high = quality_score(1280, 720, 8_000_000);
        let low = quality_score(1280, 720, 1_000_000);
        assert!(high > low);
    }

    #[test]
    fn score_is_clamped_to_100() {
        assert!(quality_score(7680, 4320, 100_000_000) <= 100.0);
        assert!(quality_score(0, 0, 0) >= 0.0);
    }

    #[test]
    fn best_index_picks_the_maximum() {
        assert_eq!(best_index(&[10.0, 30.0, 20.0]), Some(1));
        assert_eq!(best_index(&[50.0, 50.0]), Some(0), "first on ties");
        assert_eq!(best_index(&[]), None);
    }

    #[test]
    fn criteria_are_lexicographic_by_order() {
        let criteria = QualityCriteria::default();
        let hd = MediaFacts { width: Some(1920), height: Some(1080), ..MediaFacts::default() };
        let sd = MediaFacts { width: Some(640), height: Some(480), ..MediaFacts::default() };
        // Resolution comes first: the HD item ranks better regardless of bitrate.
        let sd_with_high_bitrate = MediaFacts { bitrate: Some(50_000_000), ..sd.clone() };
        assert_eq!(criteria.rank(&hd, &sd_with_high_bitrate), std::cmp::Ordering::Greater);
    }

    #[test]
    fn disabled_criterion_is_skipped() {
        let criteria = QualityCriteria { disabled: vec![QualityCriterion::Resolution], ..QualityCriteria::default() };
        let a = MediaFacts { width: Some(640), height: Some(480), bitrate: Some(2_000_000), ..MediaFacts::default() };
        let b = MediaFacts { width: Some(1920), height: Some(1080), bitrate: Some(1_000_000), ..MediaFacts::default() };
        assert_eq!(criteria.rank(&a, &b), std::cmp::Ordering::Greater); // bitrate decides
    }

    #[test]
    fn missing_values_rank_lowest() {
        let criteria = QualityCriteria::default();
        let known = MediaFacts { width: Some(320), height: Some(240), ..MediaFacts::default() };
        let unknown = MediaFacts::default();
        assert_eq!(criteria.rank(&known, &unknown), std::cmp::Ordering::Greater);
    }

    #[test]
    fn newest_date_wins_and_codec_order_is_fixed() {
        let criteria = QualityCriteria { order: vec![QualityCriterion::DateModified], ..QualityCriteria::default() };
        let old = MediaFacts { modified_millis: Some(1), ..MediaFacts::default() };
        let new = MediaFacts { modified_millis: Some(2), ..MediaFacts::default() };
        assert_eq!(criteria.rank(&new, &old), std::cmp::Ordering::Greater);
        assert!(codec_rank("hevc") > codec_rank("av1"));
        assert!(codec_rank("av1") > codec_rank("vp9"));
        assert!(codec_rank("vp9") > codec_rank("h264"));
    }

    #[test]
    fn captured_date_beats_file_mtime() {
        let criteria = QualityCriteria { order: vec![QualityCriterion::DateModified], ..QualityCriteria::default() };
        let older_mtime_but_newer_capture = MediaFacts { modified_millis: Some(1), captured_millis: Some(2), ..MediaFacts::default() };
        let newer_mtime = MediaFacts { modified_millis: Some(3), captured_millis: None, ..MediaFacts::default() };
        assert_eq!(criteria.rank(&older_mtime_but_newer_capture, &newer_mtime), std::cmp::Ordering::Less);
    }

    #[test]
    fn capture_date_wins_over_mtime_when_both_are_known() {
        let criteria = QualityCriteria { order: vec![QualityCriterion::DateModified], ..QualityCriteria::default() };
        let newer_capture_but_older_mtime = MediaFacts { modified_millis: Some(1), captured_millis: Some(5), ..MediaFacts::default() };
        let newer_mtime_but_older_capture = MediaFacts { modified_millis: Some(3), captured_millis: Some(2), ..MediaFacts::default() };
        assert_eq!(criteria.rank(&newer_capture_but_older_mtime, &newer_mtime_but_older_capture), std::cmp::Ordering::Greater);
    }

    #[test]
    fn best_index_picks_the_top_ranked_member() {
        let criteria = QualityCriteria::default();
        let items = vec![
            MediaFacts { width: Some(640), height: Some(480), ..MediaFacts::default() },
            MediaFacts { width: Some(1920), height: Some(1080), ..MediaFacts::default() },
        ];
        assert_eq!(criteria.best_index(&items), Some(1));
        assert_eq!(criteria.best_index(&[]), None);
    }

    #[test]
    fn move_criterion_swaps_neighbors_and_clamps_at_the_edges() {
        let mut order = vec![QualityCriterion::Resolution, QualityCriterion::Bitrate, QualityCriterion::Codec];
        assert!(move_criterion(&mut order, 1, true));
        assert_eq!(order, vec![QualityCriterion::Bitrate, QualityCriterion::Resolution, QualityCriterion::Codec]);
        assert!(!move_criterion(&mut order, 0, true));
        assert!(move_criterion(&mut order, 2, false) == false);
    }

    #[test]
    fn move_criterion_rejects_an_out_of_range_index() {
        let mut order = vec![QualityCriterion::Resolution];
        assert!(!move_criterion(&mut order, 1, true));
        assert!(!move_criterion(&mut order, 1, false));
        assert!(!move_criterion(&mut Vec::new(), 0, true));
        assert_eq!(order, vec![QualityCriterion::Resolution]);
    }

    #[test]
    fn disabling_a_criterion_removes_it_from_the_ranking() {
        let mut criteria = QualityCriteria::default();
        set_criterion_enabled(&mut criteria, QualityCriterion::Resolution, false);
        assert!(criteria.disabled.contains(&QualityCriterion::Resolution));
        set_criterion_enabled(&mut criteria, QualityCriterion::Resolution, true);
        assert!(!criteria.disabled.contains(&QualityCriterion::Resolution));
    }

    #[test]
    fn disabling_twice_never_duplicates_the_criterion() {
        let mut criteria = QualityCriteria::default();
        set_criterion_enabled(&mut criteria, QualityCriterion::Bitrate, false);
        set_criterion_enabled(&mut criteria, QualityCriterion::Bitrate, false);
        assert_eq!(criteria.disabled, vec![QualityCriterion::Bitrate]);
        set_criterion_enabled(&mut criteria, QualityCriterion::Bitrate, true);
        assert!(criteria.disabled.is_empty());
    }
}
