//! ONNX Runtime adapter for DINOv2-small frame embeddings.
//!
//! Enabled with the `onnx` feature. The model is not bundled: pass a path to a
//! DINOv2-small ONNX export (input `pixel_values`, NCHW RGB 224x224, ImageNet
//! normalization) and the runtime binaries are provided by the `ort` crate.

#[cfg(feature = "onnx")]
mod inner {
    use std::path::Path;

    use anyhow::Context;
    use ort::session::Session;

    use crate::ai::{
        ai_partial_interval_seconds, match_dense_frames, DenseRecord,
        AI_PARTIAL_MAX_FRAMES_PER_FILE,
    };
    use crate::config::Config;
    use crate::partial::{assign_partial_clip_groups, PartialMatch};
    use crate::probe::EntryKind;
    use crate::sample::FrameSource;
    use crate::scan::{PartialClipGroup, PartialClipMatch, ScannedEntry};

    pub const INPUT_SIDE: usize = 224;

    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const STD: [f32; 3] = [0.229, 0.224, 0.225];

    /// DINOv2-small ONNX session producing 384-d embeddings.
    pub struct OnnxEmbedder {
        _environment: ort::environment::Environment,
        session: Session,
        /// `model file stem-input side`: keys cached embeddings to the model.
        model_id: String,
    }

    impl OnnxEmbedder {
        pub fn new(model_path: &Path) -> anyhow::Result<Self> {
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
                model_id: format!("{stem}-{INPUT_SIDE}"),
            })
        }

        /// Side length of the square RGB frame the model consumes.
        pub fn input_side(&self) -> usize {
            INPUT_SIDE
        }

        /// Cache identity of this model: file stem plus input side, so a
        /// different model never reuses stale embeddings.
        pub fn model_id(&self) -> &str {
            &self.model_id
        }

        /// Embeds one `size` x `size` RGB24 frame into a quantized, L2-normalized vector.
        pub fn embed_rgb(&mut self, rgb: &[u8], size: usize) -> anyhow::Result<Vec<i8>> {
            anyhow::ensure!(
                rgb.len() == size * size * 3,
                "expected {size}x{size} RGB24 frame, got {} bytes",
                rgb.len()
            );

            // NCHW, ImageNet-normalized.
            let plane = size * size;
            let mut input = vec![0f32; 3 * plane];
            for (pixel, channels) in rgb.chunks_exact(3).enumerate() {
                for c in 0..3 {
                    input[c * plane + pixel] = (channels[c] as f32 / 255.0 - MEAN[c]) / STD[c];
                }
            }

            let tensor = ort::value::Tensor::from_array(([1usize, 3, size, size], input))?;
            let outputs = self.session.run(ort::inputs!["pixel_values" => tensor])?;

            let value = outputs
                .get("image_embeds")
                .or_else(|| outputs.get("pooler_output"))
                .or_else(|| outputs.get("last_hidden_state"))
                .context("model has no image_embeds/pooler_output/last_hidden_state output")?;
            let (shape, data) = value.try_extract_tensor::<f32>()?;

            let dimensions = crate::ai::DIMENSIONS;
            // last_hidden_state is [1, tokens, dims]: take the CLS token (index 0).
            let embedding: Vec<f32> = if shape.len() == 3 {
                data[0..dimensions].to_vec()
            } else {
                data[0..dimensions].to_vec()
            };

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
            self.embed_rgb(rgb, INPUT_SIDE)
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
                record.frames.push(Some(embedder.embed_rgb224(frame)?));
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
pub use inner::{build_dense_record, find_ai_partial_clips, OnnxEmbedder};

#[cfg(all(test, feature = "onnx"))]
mod tests {
    use super::*;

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
}
