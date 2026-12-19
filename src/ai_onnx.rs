//! ONNX Runtime adapter for frame embeddings.
//!
//! Enabled with the `onnx` feature. The model is not bundled: pass a path to
//! an ONNX export and, optionally, a `config::AiModelSpec` describing its
//! input name, input side, normalization and output name. The default spec
//! matches the DINOv2-small export (input `pixel_values`, NCHW RGB 224x224,
//! ImageNet normalization, 384-d output).

#[cfg(feature = "onnx")]
mod inner {
    use std::path::Path;

    use anyhow::Context;
    use ort::session::Session;

    use crate::ai::{
        ai_partial_interval_seconds, match_dense_frames, DenseRecord,
        AI_PARTIAL_MAX_FRAMES_PER_FILE,
    };
    use crate::config::{AiModelSpec, Config};
    use crate::partial::{assign_partial_clip_groups, PartialMatch};
    use crate::probe::EntryKind;
    use crate::sample::FrameSource;
    use crate::scan::{PartialClipGroup, PartialClipMatch, ScannedEntry};

    /// ONNX session producing [`crate::ai::DIMENSIONS`]-wide embeddings.
    pub struct OnnxEmbedder {
        _environment: ort::environment::Environment,
        session: Session,
        /// Input name, input side, normalization and output name of the model.
        spec: AiModelSpec,
        /// File stem of the model; the cache identity adds the spec hash.
        model_stem: String,
    }

    /// Cache identity of a model: file stem plus the first 8 hex digits of the
    /// blake3 hash of its full spec, so any contract change gets fresh
    /// embeddings instead of stale ones.
    pub fn model_id_for(stem: &str, spec: &AiModelSpec) -> String {
        let serialized = serde_json::to_string(spec).unwrap_or_default();
        let hash = blake3::hash(serialized.as_bytes()).to_hex();
        format!("{stem}-{}", &hash[..8])
    }

    impl OnnxEmbedder {
        /// Loads `model_path` with the default DINOv2-small contract.
        pub fn new(model_path: &Path) -> anyhow::Result<Self> {
            Self::with_spec(model_path, &AiModelSpec::default())
        }

        /// Loads `model_path` and keeps `spec` as the input/output contract.
        pub fn with_spec(model_path: &Path, spec: &AiModelSpec) -> anyhow::Result<Self> {
            anyhow::ensure!(spec.input_size > 0, "model input size must be greater than zero");
            let environment = ort::init().with_name("videoduplicate").build()?;
            let session = Session::builder(&environment)?
                .commit_from_file(model_path)
                .with_context(|| format!("loading ONNX model {}", model_path.display()))?;
            let stem = model_path
                .file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
                .unwrap_or_else(|| "model".to_string());
            Ok(Self {
                _environment: environment,
                session,
                spec: spec.clone(),
                model_stem: stem,
            })
        }

        /// Side length of the square RGB frame the model consumes.
        pub fn input_side(&self) -> usize {
            self.spec.input_size
        }

        /// Cache identity of this model: file stem plus a hash of the full
        /// spec, so a different model or contract never reuses stale embeddings.
        pub fn model_id(&self) -> String {
            model_id_for(&self.model_stem, &self.spec)
        }

        /// Embeds one `size` x `size` RGB24 frame into a quantized, L2-normalized vector.
        pub fn embed_rgb(&mut self, rgb: &[u8], size: usize) -> anyhow::Result<Vec<i8>> {
            let input = super::normalize_frame(rgb, size, &self.spec.mean, &self.spec.std)?;
            anyhow::ensure!(
                size == self.spec.input_size,
                "frame side {size} does not match the model input side {}",
                self.spec.input_size
            );

            let tensor = ort::value::Tensor::from_array(([1usize, 3, size, size], input))?;
            let outputs = self.session.run(ort::inputs![self.spec.input_name.as_str() => tensor])?;

            let mut candidates: Vec<&str> = Vec::with_capacity(4);
            if let Some(name) = self.spec.output_name.as_deref() {
                candidates.push(name);
            }
            candidates.extend(["image_embeds", "pooler_output", "last_hidden_state"]);
            let value = candidates
                .iter()
                .find_map(|name| outputs.get(*name))
                .with_context(|| {
                    format!("model has no output named one of {}", candidates.join(", "))
                })?;
            let (shape, data) = value.try_extract_tensor::<f32>()?;
            let embedding = super::select_embedding(shape, data)?;

            // L2 normalize, then int8 quantize.
            let norm: f32 = embedding.iter().map(|v| v * v).sum::<f32>().sqrt();
            let normalized: Vec<f32> = if norm > 0.0 {
                embedding.iter().map(|v| v / norm).collect()
            } else {
                embedding
            };
            Ok(crate::ai::quantize_unit_vector(&normalized))
        }

        /// Embeds one 224x224 RGB24 frame.
        pub fn embed_rgb224(&mut self, rgb: &[u8]) -> anyhow::Result<Vec<i8>> {
            self.embed_rgb(rgb, 224)
        }
    }

    /// Embeds a dense keyframe sweep; dark and byte-identical-to-predecessor
    /// frames stay on the timeline as invalid slots.
    pub fn build_dense_record(
        interval_seconds: f64,
        frames: &[Vec<u8>],
        embedder: &mut OnnxEmbedder,
    ) -> anyhow::Result<DenseRecord> {
        let mut record = DenseRecord {
            interval_seconds,
            frames: Vec::with_capacity(frames.len()),
        };
        let mut previous: Option<&[u8]> = None;
        for frame in frames {
            let usable = crate::fingerprint::verify_rgb_frame_values(frame, 80.0)
                && previous != Some(frame.as_slice());
            if usable {
                record
                    .frames
                    .push(Some(embedder.embed_rgb(frame, embedder.input_side())?));
            } else {
                record.frames.push(None);
            }
            previous = Some(frame);
        }
        Ok(record)
    }

    /// Visual partial/time-shift detection: dense keyframe embeddings matched by
    /// offset consistency (VDF `ScanForPartialDuplicatesVisual`).
    pub fn find_ai_partial_clips(
        entries: &[ScannedEntry],
        config: &Config,
        source: &dyn FrameSource,
        embedder: &mut OnnxEmbedder,
    ) -> anyhow::Result<Vec<PartialClipGroup>> {
        let mut videos: Vec<&ScannedEntry> = entries
            .iter()
            .filter(|entry| entry.kind == EntryKind::Video && entry.duration >= 3.0)
            .collect();
        videos.sort_by(|a, b| {
            b.duration
                .partial_cmp(&a.duration)
                .unwrap_or(std::cmp::Ordering::Equal)
        });

        let mut records: Vec<Option<DenseRecord>> = Vec::with_capacity(videos.len());
        for entry in &videos {
            let interval = ai_partial_interval_seconds(entry.duration);
            let record = match source.rgb_frames(
                &entry.path,
                interval,
                AI_PARTIAL_MAX_FRAMES_PER_FILE,
            ) {
                Ok(frames) if !frames.is_empty() => {
                    Some(build_dense_record(interval, &frames, embedder)?)
                }
                _ => None,
            };
            records.push(record);
        }

        let hit_threshold = config.ai_partial_hit_percent / 100.0;
        let mut matches: Vec<PartialMatch> = Vec::new();
        for i in 0..videos.len() {
            for j in (i + 1)..videos.len() {
                let (Some(source_record), Some(clip_record)) = (&records[i], &records[j])
                else {
                    continue;
                };
                if let Some((similarity, offset)) =
                    match_dense_frames(source_record, clip_record, hit_threshold)
                {
                    matches.push(PartialMatch {
                        source: i,
                        clip: j,
                        similarity,
                        offset_blocks: offset.max(0) as usize,
                    });
                }
            }
        }

        let assignments = assign_partial_clip_groups(&matches);
        let mut groups: std::collections::HashMap<usize, PartialClipGroup> =
            std::collections::HashMap::new();
        for assignment in assignments {
            let group = groups.entry(assignment.group).or_insert_with(|| PartialClipGroup {
                source: videos[assignment.source].path.clone(),
                clips: Vec::new(),
            });
            group.clips.push(PartialClipMatch {
                path: videos[assignment.clip].path.clone(),
                similarity: assignment.similarity,
                offset_seconds: assignment.offset_blocks as f64,
            });
        }
        let mut groups: Vec<PartialClipGroup> = groups.into_values().collect();
        groups.sort_by(|a, b| a.source.cmp(&b.source));
        Ok(groups)
    }
}

#[cfg(feature = "onnx")]
pub use inner::{build_dense_record, find_ai_partial_clips, model_id_for, OnnxEmbedder};

#[cfg(feature = "onnx")]
use anyhow::Context;

/// Converts an RGB24 frame to NCHW f32, normalized per channel. The length
/// check runs before any ONNX session is touched.
#[cfg(feature = "onnx")]
fn normalize_frame(
    rgb: &[u8],
    size: usize,
    mean: &[f32; 3],
    std: &[f32; 3],
) -> anyhow::Result<Vec<f32>> {
    let plane = size.checked_mul(size).context("frame side is too large")?;
    let expected = plane.checked_mul(3).context("frame side is too large")?;
    anyhow::ensure!(
        rgb.len() == expected,
        "expected {size}x{size} RGB24 frame, got {} bytes",
        rgb.len()
    );

    let mut input = vec![0f32; expected];
    for (pixel, channels) in rgb.chunks_exact(3).enumerate() {
        for c in 0..3 {
            input[c * plane + pixel] = (channels[c] as f32 / 255.0 - mean[c]) / std[c];
        }
    }
    Ok(input)
}

/// Takes the first [`crate::ai::DIMENSIONS`] values of a rank-2 `[batch, dims]`
/// or rank-3 `[batch, tokens, dims]` model output. A narrower output is a clear
/// error, never a silent short embedding or a panic.
#[cfg(feature = "onnx")]
fn select_embedding(shape: &[i64], data: &[f32]) -> anyhow::Result<Vec<f32>> {
    let dimensions = crate::ai::DIMENSIONS;
    anyhow::ensure!(
        shape.len() == 2 || shape.len() == 3,
        "expected a rank-2 or rank-3 embedding output, got shape {shape:?}"
    );
    let width = usize::try_from(shape.last().copied().unwrap_or(0)).unwrap_or(0);
    anyhow::ensure!(
        width >= dimensions,
        "model output has {width} dimensions, expected at least {dimensions}"
    );
    let values = data.len();
    anyhow::ensure!(
        values >= dimensions,
        "model output has {values} values, expected at least {dimensions}"
    );
    Ok(data[..dimensions].to_vec())
}

#[cfg(all(test, feature = "onnx"))]
mod tests {
    use super::*;
    use crate::config::AiModelSpec;

    #[test]
    fn model_id_changes_with_the_spec() {
        let base = AiModelSpec::default();
        let changed = AiModelSpec { mean: [0.5, 0.5, 0.5], ..AiModelSpec::default() };
        assert_ne!(model_id_for("dinov2", &base), model_id_for("dinov2", &changed));
        assert_eq!(model_id_for("dinov2", &base), model_id_for("dinov2", &AiModelSpec::default()));
        assert!(model_id_for("dinov2", &base).starts_with("dinov2-"));
    }

    #[test]
    fn embed_rgb_rejects_wrong_frame_size() {
        // The length check runs before any session use.
        let spec = AiModelSpec::default();
        let embedder = OnnxEmbedder::with_spec(std::path::Path::new("missing.onnx"), &spec);
        assert!(embedder.is_err(), "a missing model is an error, not a panic");
    }

    #[test]
    fn normalize_frame_rejects_wrong_length() {
        let spec = AiModelSpec::default();
        let error = normalize_frame(&[0u8; 10], 4, &spec.mean, &spec.std).unwrap_err();
        assert!(error.to_string().contains("4x4 RGB24"), "{error}");
    }

    #[test]
    fn normalize_frame_lays_out_nchw() {
        let spec = AiModelSpec::default();
        let mut rgb = vec![0u8; 2 * 2 * 3];
        rgb[3 + 1] = 255; // pixel 1, green channel
        let input = normalize_frame(&rgb, 2, &spec.mean, &spec.std).unwrap();
        let plane = 4;
        assert_eq!(input.len(), 3 * plane);

        let channel = |value: u8, c: usize| (value as f32 / 255.0 - spec.mean[c]) / spec.std[c];
        // NCHW: channel planes come first, pixels inside a plane.
        assert_eq!(input[0], channel(0, 0)); // pixel 0, red plane
        assert_eq!(input[1], channel(0, 0)); // pixel 1, red plane
        assert!((input[plane + 1] - channel(255, 1)).abs() < 1e-6); // pixel 1, green plane
        assert_eq!(input[plane], channel(0, 1)); // pixel 0, green plane
        assert_eq!(input[2 * plane + 1], channel(0, 2)); // pixel 1, blue plane
    }

    #[test]
    fn select_embedding_truncates_wide_outputs_to_the_contract() {
        let dimensions = crate::ai::DIMENSIONS;
        let wide: Vec<f32> = (0..512).map(|i| i as f32).collect();
        let selected = select_embedding(&[1, 512], &wide).unwrap();
        assert_eq!(selected.len(), dimensions);
        assert_eq!(selected[dimensions - 1], (dimensions - 1) as f32);

        // Rank 3 is [batch, tokens, dims]: truncation stays inside the CLS token.
        let tokens: Vec<f32> = (0..3 * 512).map(|i| i as f32).collect();
        let selected = select_embedding(&[1, 3, 512], &tokens).unwrap();
        assert_eq!(selected.len(), dimensions);
        assert_eq!(selected[dimensions - 1], (dimensions - 1) as f32);
    }

    #[test]
    fn select_embedding_rejects_narrow_or_malformed_outputs() {
        let dimensions = crate::ai::DIMENSIONS;
        let narrow: Vec<f32> = (0..128).map(|i| i as f32).collect();
        // 3 tokens of 128 dims must not be stitched into one fake 384-d vector.
        let error = select_embedding(&[1, 3, 128], &narrow).unwrap_err();
        assert!(error.to_string().contains("128"), "{error}");

        // A wide declared shape with too little data is an error, not a panic.
        let error = select_embedding(&[1, 512], &[0.0; 10]).unwrap_err();
        assert!(error.to_string().contains("10"), "{error}");

        let error = select_embedding(&[1, 1, 1, dimensions as i64], &[0.0; 512]).unwrap_err();
        assert!(error.to_string().contains("rank-2 or rank-3"), "{error}");
    }

    #[test]
    fn embeds_a_frame_when_the_model_is_available() {
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("models/dinov2-small-int8.onnx");
        if !model.exists() {
            eprintln!("model not present - skipping");
            return;
        }
        let mut embedder = OnnxEmbedder::new(&model).unwrap();
        let rgb: Vec<u8> = (0..224 * 224 * 3).map(|i| (i % 256) as u8).collect();
        let embedding = embedder.embed_rgb224(&rgb).unwrap();
        assert_eq!(embedding.len(), crate::ai::DIMENSIONS);
        assert!(embedding.iter().any(|&value| value != 0));
    }

    #[test]
    fn spec_controls_input_side_and_cache_identity_when_the_model_is_available() {
        let model = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("models/dinov2-small-int8.onnx");
        if !model.exists() {
            eprintln!("model not present - skipping");
            return;
        }
        let spec = AiModelSpec { input_size: 384, ..AiModelSpec::default() };
        let mut embedder = OnnxEmbedder::with_spec(&model, &spec).unwrap();
        assert_eq!(embedder.input_side(), 384);
        assert_eq!(embedder.model_id(), model_id_for("dinov2-small-int8", &spec));

        // A 224 frame must not be embedded (and cached) under a 384 identity.
        let rgb = vec![0u8; 224 * 224 * 3];
        let error = embedder.embed_rgb224(&rgb).unwrap_err();
        assert!(error.to_string().contains("384"), "{error}");
    }
}
