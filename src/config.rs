/// Visual fingerprint used for near-duplicate comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FingerprintKind {
    /// Legacy grayscale comparison, honoring `use_phashing` / `combine_grayscale_and_phash`.
    #[default]
    Gray,
    PHash,
    /// Perceptual quantizer hash: grouped by the PDQ pipeline, not the pair comparator.
    PDQ,
    AHash,
    DHash,
    WHash,
}

/// Hash algorithm for exact-duplicate grouping and the `hash` command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HashKind {
    #[default]
    Blake3,
    Sha256,
}

/// Resampling filter used when a gray frame is downscaled for comparison.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ScaleFilter {
    /// Mean of each source block (the legacy behavior).
    #[default]
    Box,
    /// Centre pixel of each source block.
    Nearest,
    /// Bilinear tent interpolation between source pixel centres.
    Triangle,
}

impl HashKind {
    /// The name used on the command line and in saved settings.
    pub fn label(self) -> &'static str {
        match self {
            Self::Blake3 => "blake3",
            Self::Sha256 => "sha256",
        }
    }
}

/// Named tolerance preset: applied once to a [`Config`] when selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TolerancePreset {
    Strict,
    Balanced,
    Loose,
}

impl TolerancePreset {
    /// Writes this preset's values into `config`. One-shot: later manual
    /// changes (sliders, `--percent`) win because nothing re-applies it.
    pub fn apply(self, config: &mut Config) {
        match self {
            TolerancePreset::Strict => {
                config.percent = 98.0;
                config.phash_required_matching_sample_ratio = 0.8;
                config.use_ssim_confirmation = true;
                config.ssim_threshold = 0.92;
            }
            TolerancePreset::Balanced => {
                config.percent = 96.0;
                config.phash_required_matching_sample_ratio = 0.6;
                config.use_ssim_confirmation = false;
            }
            TolerancePreset::Loose => {
                config.percent = 90.0;
                config.phash_required_matching_sample_ratio = 0.4;
                config.use_ssim_confirmation = false;
            }
        }
    }
}

/// Inherited state of a folder: normal, reference (master copies) or excluded
/// from the walk. The deepest matching ancestor wins.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FolderState {
    #[default]
    Normal,
    Reference,
    Excluded,
}

/// One folder with its configured state.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct FolderStateEntry {
    pub path: std::path::PathBuf,
    pub state: FolderState,
}

/// ONNX model contract: input tensor name, optional output name, input side
/// and per-channel normalization. Defaults match the DINOv2-small export.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct AiModelSpec {
    /// Name of the NCHW f32 input tensor.
    pub input_name: String,
    /// Output tensor to read; `None` tries image_embeds/pooler_output/last_hidden_state.
    pub output_name: Option<String>,
    /// Side of the square RGB frame fed to the model.
    pub input_size: usize,
    /// Per-channel mean subtracted before scaling.
    pub mean: [f32; 3],
    /// Per-channel standard deviation divisor.
    pub std: [f32; 3],
}

impl Default for AiModelSpec {
    fn default() -> Self {
        Self {
            input_name: "pixel_values".to_string(),
            output_name: None,
            input_size: 224,
            mean: [0.485, 0.456, 0.406],
            std: [0.229, 0.224, 0.225],
        }
    }
}

/// Matching configuration, mirroring VDF's defaults.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Config {
    pub thumbnail_count: usize,
    /// First relative position sampled per video (0..1, default 0).
    pub sample_position_start: f32,
    /// Last relative position sampled per video (0..1, default 1).
    pub sample_position_end: f32,
    /// Similarity threshold in percent (VDF `Percent`, default 96).
    pub percent: f32,
    /// Quorum of sampled positions that must pass in pHash mode (default 0.6).
    pub phash_required_matching_sample_ratio: f32,
    pub use_phashing: bool,
    pub combine_grayscale_and_phash: bool,
    /// Visual fingerprint for comparison; when not `Gray` it wins over the
    /// legacy pHash flags above.
    pub fingerprint: FingerprintKind,
    /// Side of the square comparison grid for the gray-difference metric;
    /// clamped to 8/16/32 by [`Config::effective_comparison_side`]. pHash/PDQ
    /// keep their native size.
    pub comparison_side: usize,
    /// Resampling filter used when downscaling gray frames for comparison.
    pub scale_filter: ScaleFilter,
    /// Crop uniform borders from gray frames before the grayscale comparison
    /// (default false). pHash comparison uses hashes cached at scan time, so
    /// the crop does not apply there.
    pub crop_borders: bool,
    /// Side of the square hash grid for aHash/dHash/wHash; clamped to 8/16/32
    /// by [`Config::effective_hash_side`]. The default 8 reproduces the legacy
    /// 64-bit hashes.
    pub hash_side: usize,
    /// Last tolerance preset applied (kept for display); it is not re-applied
    /// at compare time.
    pub tolerance_preset: Option<TolerancePreset>,
    /// Duration prefilter tolerance in percent (default 20).
    pub percent_duration_difference: f64,
    pub duration_difference_min_seconds: f64,
    pub duration_difference_max_seconds: f64,
    pub ignore_black_pixels: bool,
    pub ignore_white_pixels: bool,
    /// Sample positions are capped to the first N seconds when > 0.
    pub max_sampling_duration_seconds: f64,
    pub include_images: bool,
    /// Partial-clip detection via audio fingerprinting (VDF default: off).
    pub enable_partial_clip_detection: bool,
    /// Minimum clip/source duration ratio.
    pub partial_clip_min_ratio: f64,
    /// Minimum audio fingerprint similarity (0-1).
    pub partial_clip_similarity_threshold: f32,
    pub partial_clip_require_visual_match: bool,
    pub partial_clip_visual_threshold: f32,
    /// Minimum tag similarity (0-1) for the music mode.
    pub music_tag_threshold: f32,
    /// Minimum audio-content similarity (0-1) when `music_compare_content` is on.
    pub music_content_threshold: f32,
    /// Duration prefilter tolerance of the music mode, in percent.
    pub music_duration_tolerance_percent: f64,
    /// Music mode: compare audio content in addition to tags.
    pub music_compare_content: bool,
    /// Minimum name similarity (0-1) for the `names` mode.
    pub name_similarity_threshold: f32,
    /// Allowed size difference in percent for the `names` mode.
    pub name_size_tolerance_percent: f32,
    /// `names` mode: also match plural/typo token forms.
    pub name_fuzzy_tokens: bool,
    /// `names` mode: blend token order into the similarity.
    pub name_ordered: bool,
    /// Also compare horizontally mirrored frames (rotation/flip tolerance).
    pub compare_horizontally_flipped: bool,
    /// Also compare frames rotated by 90/180/270 degrees.
    pub compare_rotated: bool,
    /// Require SSIM confirmation after a grayscale/pHash match.
    pub use_ssim_confirmation: bool,
    pub ssim_threshold: f32,
    /// AI dense partial detection (requires the `onnx` feature).
    pub enable_ai_partial_detection: bool,
    /// Per-frame cosine hit threshold for the AI dense pass (percent).
    pub ai_partial_hit_percent: f32,
    /// Whole-video AI similarity as an extra pair source (requires the `onnx` feature).
    pub enable_ai_similarity: bool,
    /// Mean embedding cosine a pair must reach to be grouped by AI similarity.
    pub ai_similarity_threshold: f32,
    /// Input/output names, input side and normalization of the ONNX model.
    pub ai_model_spec: AiModelSpec,
    /// Folders whose files are master copies: a pair with both files inside
    /// them is never reported as a duplicate.
    pub reference_folders: Vec<std::path::PathBuf>,
    /// Per-folder states inherited by their contents (Reference, Excluded or
    /// Normal to override a parent). Merged with `reference_folders` at query
    /// time; the deepest matching folder wins.
    pub folder_states: Vec<FolderStateEntry>,
    /// Files smaller than this many bytes are skipped by the walk.
    pub min_file_size: Option<u64>,
    /// Files larger than this many bytes are skipped by the walk.
    pub max_file_size: Option<u64>,
    /// Directory patterns pruned from the walk (`*` matches any string).
    pub excluded_dirs: Vec<String>,
    /// Gitignore-style patterns excluded from the walk, matched against each
    /// root-relative path.
    pub excluded_patterns: Vec<String>,
    /// Gitignore-style patterns that keep only matching files in the walk,
    /// matched against each root-relative path; empty keeps every file.
    pub included_patterns: Vec<String>,
    /// Deepest path level the walk descends to; files at this depth are kept.
    pub max_depth: Option<usize>,
    /// Also descend into hidden dot-directories (the quarantine folder stays excluded).
    pub include_hidden_dirs: bool,
    /// Drop hidden dot-files from the walk; hidden directories are governed
    /// separately by `include_hidden_dirs`. Explicit file roots bypass it.
    pub exclude_hidden_files: bool,
    /// Follow symbolic links during the walk; loops and unreadable links are
    /// reported as skipped entries, never fatal.
    pub follow_symlinks: bool,
    /// Keep symlinked files (links whose target is a regular file) in the
    /// walk. Directory links stay governed by `follow_symlinks`.
    pub include_symlinks: bool,
    /// Only group files that live under the same scan root.
    pub isolate_roots: bool,
    /// Only group pairs whose file names are equal.
    pub pair_same_name: bool,
    /// Only group pairs whose file names differ.
    pub pair_different_name: bool,
    /// Only group pairs that live in the same folder.
    pub pair_same_dirname: bool,
    /// Only group pairs whose modification times differ by at most this many
    /// milliseconds; unreadable files impose no constraint.
    pub pair_mtime_window_millis: Option<i64>,
    /// Only group pairs with the same width and height; unknown dimensions
    /// impose no constraint.
    pub pair_same_dimensions: bool,
    /// Only group pairs captured on the same UTC day (EXIF date or container
    /// creation time); unknown capture dates impose no constraint.
    pub pair_same_capture_date: bool,
    /// Stay on the root's file system (device on Unix, drive on Windows).
    pub one_file_system: bool,
    /// Keep files modified at or after this time (ms since the Unix epoch).
    pub modified_after_millis: Option<i64>,
    /// Keep files modified at or before this time (ms since the Unix epoch).
    pub modified_before_millis: Option<i64>,
    /// Extensions kept by the walk (lowercase, without the dot); empty keeps all.
    pub include_extensions: Vec<String>,
    /// Extensions dropped by the walk (lowercase, without the dot).
    pub exclude_extensions: Vec<String>,
    /// Open every file during the walk and report the ones that fail instead
    /// of scanning them.
    pub skip_unreadable: bool,
    /// Drop read-only files during the walk.
    pub skip_readonly: bool,
    /// Keep only files owned by these user ids; empty keeps all. Evaluated
    /// on Unix only.
    pub allowed_uids: Vec<u32>,
    /// Keep only files owned by these group ids; empty keeps all. Evaluated
    /// on Unix only.
    pub allowed_gids: Vec<u32>,
    /// Folders holding the only original copies (originals mode).
    pub originals_folders: Vec<std::path::PathBuf>,
    /// Report hard links to the same file as one file instead of duplicates.
    pub treat_hardlinks_as_one: bool,
    /// Replace duplicates with hard links even when their permissions differ.
    pub force_hardlink: bool,
    /// `exact` mode compares every file, not only video extensions.
    pub exact_include_all_files: bool,
    /// Byte-compare files that share a hash before grouping them.
    pub paranoid: bool,
    /// Exact mode: only group files whose permissions are equal.
    pub same_permissions: bool,
    /// Hash algorithm used by exact mode and the `hash` command.
    pub exact_hash: HashKind,
    /// Bytes hashed from each end by exact mode's first stage (default 4096).
    pub prehash_bytes: u64,
    /// Bytes hashed from the start by exact mode's middle stage (default 65536).
    pub midhash_bytes: u64,
    /// Trust the staged hashes and skip the full content hash (dangerous:
    /// same-size files can be grouped without being byte-identical).
    pub skip_content_hash: bool,
    /// Add 1 MiB and 16 MiB prefix stages before the full content hash.
    pub progressive_hash: bool,
    /// Fully decode every scanned file to detect broken media (explicit cost).
    pub verify_media_decode: bool,
    /// Worker threads the scan may use; the storage device can lower it.
    pub scan_threads: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            thumbnail_count: 1,
            sample_position_start: 0.0,
            sample_position_end: 1.0,
            percent: 96.0,
            phash_required_matching_sample_ratio: 0.6,
            use_phashing: false,
            combine_grayscale_and_phash: false,
            fingerprint: FingerprintKind::Gray,
            comparison_side: 32,
            scale_filter: ScaleFilter::Box,
            crop_borders: false,
            hash_side: 8,
            tolerance_preset: None,
            percent_duration_difference: 20.0,
            duration_difference_min_seconds: 0.0,
            duration_difference_max_seconds: 0.0,
            ignore_black_pixels: false,
            ignore_white_pixels: false,
            max_sampling_duration_seconds: 0.0,
            include_images: true,
            enable_partial_clip_detection: false,
            partial_clip_min_ratio: 0.10,
            partial_clip_similarity_threshold: 0.80,
            partial_clip_require_visual_match: true,
            partial_clip_visual_threshold: 0.85,
            music_tag_threshold: 0.85,
            music_content_threshold: 0.80,
            music_duration_tolerance_percent: 5.0,
            music_compare_content: false,
            name_similarity_threshold: 0.7,
            name_size_tolerance_percent: 25.0,
            name_fuzzy_tokens: false,
            name_ordered: false,
            compare_horizontally_flipped: false,
            compare_rotated: false,
            use_ssim_confirmation: false,
            ssim_threshold: 0.89,
            enable_ai_partial_detection: false,
            ai_partial_hit_percent: 89.0,
            enable_ai_similarity: false,
            ai_similarity_threshold: 0.90,
            ai_model_spec: AiModelSpec::default(),
            reference_folders: Vec::new(),
            folder_states: Vec::new(),
            min_file_size: None,
            max_file_size: None,
            excluded_dirs: Vec::new(),
            excluded_patterns: Vec::new(),
            included_patterns: Vec::new(),
            max_depth: None,
            include_hidden_dirs: false,
            exclude_hidden_files: false,
            follow_symlinks: false,
            include_symlinks: false,
            isolate_roots: false,
            pair_same_name: false,
            pair_different_name: false,
            pair_same_dirname: false,
            pair_mtime_window_millis: None,
            pair_same_dimensions: false,
            pair_same_capture_date: false,
            one_file_system: false,
            modified_after_millis: None,
            modified_before_millis: None,
            include_extensions: Vec::new(),
            exclude_extensions: Vec::new(),
            skip_unreadable: false,
            skip_readonly: false,
            allowed_uids: Vec::new(),
            allowed_gids: Vec::new(),
            originals_folders: Vec::new(),
            treat_hardlinks_as_one: true,
            force_hardlink: false,
            exact_include_all_files: false,
            paranoid: false,
            same_permissions: false,
            exact_hash: HashKind::Blake3,
            prehash_bytes: 4096,
            midhash_bytes: 64 * 1024,
            skip_content_hash: false,
            progressive_hash: false,
            verify_media_decode: false,
            scan_threads: 4,
        }
    }
}

impl Config {
    /// `comparison_side` rounded to the supported 8/16/32 grid.
    pub fn effective_comparison_side(&self) -> usize {
        if self.comparison_side <= 12 {
            8
        } else if self.comparison_side <= 24 {
            16
        } else {
            32
        }
    }

    /// `hash_side` rounded to the supported 8/16/32 grid.
    pub fn effective_hash_side(&self) -> usize {
        if self.hash_side <= 12 {
            8
        } else if self.hash_side <= 24 {
            16
        } else {
            32
        }
    }

    /// Allowed duration difference in seconds (VDF `GetDurationToleranceSeconds`).
    pub fn duration_tolerance_seconds(&self, duration_seconds: f64) -> f64 {
        if self.percent_duration_difference > 0.0 {
            let mut tolerance =
                duration_seconds * self.percent_duration_difference / 100.0;
            if self.duration_difference_min_seconds > 0.0 {
                tolerance = tolerance.max(self.duration_difference_min_seconds);
            }
            if self.duration_difference_max_seconds > 0.0 {
                tolerance = tolerance.min(self.duration_difference_max_seconds);
            }
            tolerance.max(0.0)
        } else {
            self.duration_difference_min_seconds
                .max(self.duration_difference_max_seconds)
                .max(0.0)
        }
    }

    /// How many sampled positions must pass the pHash threshold.
    pub fn required_phash_matches(&self, sample_count: usize) -> usize {
        let ratio = self
            .phash_required_matching_sample_ratio
            .clamp(0.01, 1.0);
        ((sample_count as f32 * ratio).ceil() as usize).max(1)
    }
}

/// Parses `YYYY-MM-DD` as UTC midnight, in milliseconds since the Unix epoch.
/// Malformed or out-of-range dates return `None`.
pub fn parse_date_millis(text: &str) -> Option<i64> {
    let mut parts = text.split('-');
    let year: i64 = parts.next()?.parse().ok()?;
    let month: i64 = parts.next()?.parse().ok()?;
    let day: i64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || !(1..=9999).contains(&year) {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if !(1..=days_in_month).contains(&day) {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400_000)
}

/// Days since the Unix epoch for a civil date (Howard Hinnant's algorithm).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let month_index = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_vdf() {
        let config = Config::default();
        assert_eq!(config.thumbnail_count, 1);
        assert_eq!(config.percent, 96.0);
        assert_eq!(config.phash_required_matching_sample_ratio, 0.6);
        assert!(!config.use_phashing);
        assert_eq!(config.percent_duration_difference, 20.0);
        assert!(!config.enable_partial_clip_detection);
        assert!(!config.enable_ai_similarity);
        assert_eq!(config.ai_similarity_threshold, 0.90);
        assert_eq!(config.partial_clip_min_ratio, 0.10);
        assert_eq!(config.partial_clip_similarity_threshold, 0.80);
        assert!(config.partial_clip_require_visual_match);
        assert_eq!(config.partial_clip_visual_threshold, 0.85);
        assert!(config.reference_folders.is_empty());
        assert_eq!(config.min_file_size, None);
        assert_eq!(config.max_file_size, None);
        assert!(config.excluded_dirs.is_empty());
        assert_eq!(config.max_depth, None);
        assert!(!config.include_hidden_dirs);
        assert!(config.treat_hardlinks_as_one);
        assert!(!config.force_hardlink);
        assert!(!config.exact_include_all_files);
        assert_eq!(config.scan_threads, 4);
    }

    // ---- ported from VDF DurationToleranceTests ----

    #[test]
    fn percent_only_returns_percent_seconds() {
        let config = Config {
            percent_duration_difference: 1.0,
            ..Config::default()
        };
        assert!((config.duration_tolerance_seconds(3600.0) - 36.0).abs() < 1e-6);
        assert!((config.duration_tolerance_seconds(60.0) - 0.6).abs() < 1e-6);
    }

    #[test]
    fn percent_with_min_seconds_raises_to_floor() {
        let config = Config {
            percent_duration_difference: 1.0,
            duration_difference_min_seconds: 5.0,
            ..Config::default()
        };
        assert!((config.duration_tolerance_seconds(60.0) - 5.0).abs() < 1e-6);
        assert!((config.duration_tolerance_seconds(3600.0) - 36.0).abs() < 1e-6);
    }

    #[test]
    fn percent_with_max_seconds_caps_to_ceiling() {
        let config = Config {
            percent_duration_difference: 1.0,
            duration_difference_max_seconds: 10.0,
            ..Config::default()
        };
        assert!((config.duration_tolerance_seconds(3600.0) - 10.0).abs() < 1e-6);
        assert!((config.duration_tolerance_seconds(60.0) - 0.6).abs() < 1e-6);
    }

    #[test]
    fn percent_with_min_and_max_clamps_between() {
        let config = Config {
            percent_duration_difference: 1.0,
            duration_difference_min_seconds: 5.0,
            duration_difference_max_seconds: 10.0,
            ..Config::default()
        };
        assert!((config.duration_tolerance_seconds(60.0) - 5.0).abs() < 1e-6);
        assert!((config.duration_tolerance_seconds(700.0) - 7.0).abs() < 1e-6);
        assert!((config.duration_tolerance_seconds(3600.0) - 10.0).abs() < 1e-6);
    }

    #[test]
    fn percent_zero_all_zero_returns_zero() {
        let config = Config {
            percent_duration_difference: 0.0,
            ..Config::default()
        };
        assert_eq!(config.duration_tolerance_seconds(3600.0), 0.0);
    }

    #[test]
    fn percent_zero_with_max_only_uses_max_as_flat_tolerance() {
        let config = Config {
            percent_duration_difference: 0.0,
            duration_difference_max_seconds: 15.0,
            ..Config::default()
        };
        assert_eq!(config.duration_tolerance_seconds(3600.0), 15.0);
        assert_eq!(config.duration_tolerance_seconds(60.0), 15.0);
    }

    #[test]
    fn percent_zero_with_min_and_max_uses_larger_bound() {
        let config = Config {
            percent_duration_difference: 0.0,
            duration_difference_min_seconds: 5.0,
            duration_difference_max_seconds: 15.0,
            ..Config::default()
        };
        assert_eq!(config.duration_tolerance_seconds(3600.0), 15.0);
    }

    #[test]
    fn required_phash_matches_follows_quorum() {
        let mut config = Config::default();
        assert_eq!(config.required_phash_matches(4), 3); // ceil(4*0.6)
        config.phash_required_matching_sample_ratio = 1.0;
        assert_eq!(config.required_phash_matches(4), 4);
        config.phash_required_matching_sample_ratio = 0.4;
        assert_eq!(config.required_phash_matches(5), 2);
        assert_eq!(config.required_phash_matches(1), 1);
    }

    #[test]
    fn fingerprint_kind_roundtrips_and_defaults_to_gray() {
        assert_eq!(Config::default().fingerprint, FingerprintKind::Gray);
        let config = Config { fingerprint: FingerprintKind::DHash, ..Config::default() };
        let back: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(back.fingerprint, FingerprintKind::DHash);
        // Old settings files without the key still load.
        let old: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(old.fingerprint, FingerprintKind::Gray);
    }

    #[test]
    fn ai_model_spec_defaults_and_roundtrips() {
        let spec = AiModelSpec::default();
        assert_eq!(spec.input_name, "pixel_values");
        assert_eq!(spec.input_size, 224);
        let config = Config {
            ai_model_spec: AiModelSpec { input_size: 384, ..AiModelSpec::default() },
            ..Config::default()
        };
        let back: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(back.ai_model_spec.input_size, 384);
    }

    #[test]
    fn ai_model_spec_fills_missing_fields_from_defaults() {
        let default = AiModelSpec::default();
        assert_eq!(default.output_name, None);
        assert_eq!(default.mean, [0.485, 0.456, 0.406]);
        assert_eq!(default.std, [0.229, 0.224, 0.225]);

        // A settings file from before the spec existed still loads.
        let old: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(old.ai_model_spec, AiModelSpec::default());

        // A partial spec object keeps the remaining defaults.
        let partial: Config =
            serde_json::from_str(r#"{"ai_model_spec": {"input_size": 384}}"#).unwrap();
        assert_eq!(partial.ai_model_spec.input_size, 384);
        assert_eq!(partial.ai_model_spec.input_name, "pixel_values");
        assert_eq!(partial.ai_model_spec.mean, AiModelSpec::default().mean);
    }

    #[test]
    fn walk_filter_fields_default_to_off_and_old_settings_still_load() {
        let config = Config::default();
        assert!(config.excluded_patterns.is_empty());
        assert!(!config.follow_symlinks);
        assert!(!config.one_file_system);
        assert_eq!(config.modified_after_millis, None);
        assert_eq!(config.modified_before_millis, None);
        assert!(config.include_extensions.is_empty());
        assert!(config.exclude_extensions.is_empty());
        assert!(!config.skip_unreadable);
        assert!(!config.skip_readonly);
        assert!(config.allowed_uids.is_empty());
        assert!(config.allowed_gids.is_empty());
        assert!(config.originals_folders.is_empty());
        assert!(!config.include_symlinks);
        assert!(!config.isolate_roots);

        let old: Config = serde_json::from_str("{}").unwrap();
        assert!(!old.follow_symlinks);
        assert!(!old.include_symlinks);
        assert!(!old.isolate_roots);
        assert!(!old.skip_readonly);
        assert!(old.allowed_uids.is_empty());
        assert!(old.allowed_gids.is_empty());
        assert!(old.excluded_patterns.is_empty());
        let partial: Config =
            serde_json::from_str(r#"{"include_extensions": ["mp4"]}"#).unwrap();
        assert_eq!(partial.include_extensions, vec!["mp4".to_string()]);
        assert!(partial.exclude_extensions.is_empty());

        let permissions: Config =
            serde_json::from_str(r#"{"skip_readonly": true, "allowed_uids": [1000], "allowed_gids": [1000, 1001]}"#).unwrap();
        assert!(permissions.skip_readonly);
        assert_eq!(permissions.allowed_uids, vec![1000]);
        assert_eq!(permissions.allowed_gids, vec![1000, 1001]);
    }

    #[test]
    fn verify_media_decode_defaults_off_and_old_settings_still_load() {
        assert!(!Config::default().verify_media_decode);
        let old: Config = serde_json::from_str("{}").unwrap();
        assert!(!old.verify_media_decode);
        let on: Config = serde_json::from_str(r#"{"verify_media_decode": true}"#).unwrap();
        assert!(on.verify_media_decode);
    }

    #[test]
    fn crop_borders_defaults_off_and_old_settings_still_load() {
        assert!(!Config::default().crop_borders);
        let old: Config = serde_json::from_str("{}").unwrap();
        assert!(!old.crop_borders);
        let on: Config = serde_json::from_str(r#"{"crop_borders": true}"#).unwrap();
        assert!(on.crop_borders);
    }

    #[test]
    fn config_roundtrips_through_json() {
        let config = Config {
            percent: 88.0,
            reference_folders: vec!["D:\\masters".into()],
            ..Config::default()
        };
        let back: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(back.percent, 88.0);
        assert_eq!(back.reference_folders, vec![std::path::PathBuf::from("D:\\masters")]);
    }

    #[test]
    fn comparison_side_is_clamped_to_supported_values() {
        assert_eq!(Config { comparison_side: 4, ..Config::default() }.effective_comparison_side(), 8);
        assert_eq!(Config { comparison_side: 20, ..Config::default() }.effective_comparison_side(), 16);
        assert_eq!(Config { comparison_side: 100, ..Config::default() }.effective_comparison_side(), 32);
        assert_eq!(Config::default().effective_comparison_side(), 32);
    }

    #[test]
    fn hash_side_is_clamped_to_supported_values() {
        assert_eq!(Config { hash_side: 4, ..Config::default() }.effective_hash_side(), 8);
        assert_eq!(Config { hash_side: 20, ..Config::default() }.effective_hash_side(), 16);
        assert_eq!(Config { hash_side: 100, ..Config::default() }.effective_hash_side(), 32);
        assert_eq!(Config::default().effective_hash_side(), 8);
    }

    #[test]
    fn music_thresholds_have_defaults_and_old_settings_still_load() {
        let config = Config::default();
        assert_eq!(config.music_tag_threshold, 0.85);
        assert_eq!(config.music_content_threshold, 0.80);
        assert_eq!(config.music_duration_tolerance_percent, 5.0);
        assert!(!config.music_compare_content);
        let old: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(old.music_tag_threshold, 0.85);
        assert_eq!(old.music_duration_tolerance_percent, 5.0);
    }

    #[test]
    fn dates_parse_as_utc_midnight() {
        assert_eq!(parse_date_millis("1970-01-02"), Some(86_400_000));
        assert_eq!(parse_date_millis("2020-05-06"), Some(1_588_723_200_000));
        assert_eq!(parse_date_millis("not a date"), None);
        assert_eq!(parse_date_millis("2020-13-01"), None);
    }

    #[test]
    fn folder_states_default_empty_and_old_settings_still_load() {
        assert!(Config::default().folder_states.is_empty());
        let old: Config = serde_json::from_str("{}").unwrap();
        assert!(old.folder_states.is_empty());
        let config = Config {
            folder_states: vec![FolderStateEntry {
                path: "C:/library".into(),
                state: FolderState::Excluded,
            }],
            ..Config::default()
        };
        let back: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(back.folder_states, config.folder_states);
    }

    #[test]
    fn exact_hash_defaults_to_blake3_and_roundtrips() {
        assert_eq!(Config::default().exact_hash, HashKind::Blake3);
        // Old settings files without the key still load.
        let old: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(old.exact_hash, HashKind::Blake3);
        let config = Config { exact_hash: HashKind::Sha256, ..Config::default() };
        let back: Config = serde_json::from_str(&serde_json::to_string(&config).unwrap()).unwrap();
        assert_eq!(back.exact_hash, HashKind::Sha256);
    }

    #[test]
    fn name_thresholds_have_defaults_and_old_settings_still_load() {
        let config = Config::default();
        assert_eq!(config.name_similarity_threshold, 0.7);
        assert_eq!(config.name_size_tolerance_percent, 25.0);
        let old: Config = serde_json::from_str("{}").unwrap();
        assert_eq!(old.name_similarity_threshold, 0.7);
        assert_eq!(old.name_size_tolerance_percent, 25.0);
        let partial: Config =
            serde_json::from_str(r#"{"name_similarity_threshold": 0.9}"#).unwrap();
        assert_eq!(partial.name_similarity_threshold, 0.9);
        assert_eq!(partial.name_size_tolerance_percent, 25.0);
    }
}
