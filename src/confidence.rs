/// Independent evidence that two files are duplicates.
#[derive(Debug, Clone, Copy, Default)]
pub struct Signals {
    pub exact: bool,
    /// 0..1 visual similarity (grayscale, pHash or dense frame match).
    pub visual_similarity: Option<f32>,
    /// 0..1 audio fingerprint similarity.
    pub audio_similarity: Option<f32>,
    /// 0..1 embedding similarity.
    pub ai_similarity: Option<f32>,
    /// Duration, dimensions or codec agree.
    pub metadata_match: bool,
}

/// Combined confidence (0..1) and the methods that contributed, ready to show.
pub fn fuse(signals: &Signals) -> (f32, Vec<&'static str>) {
    let mut score = 0f32;
    let mut methods = Vec::new();

    if signals.exact {
        score += 0.9;
        methods.push("exact content");
    }
    if let Some(similarity) = signals.visual_similarity {
        if similarity > 0.0 {
            score += 0.7 * similarity;
            methods.push("visual");
        }
    }
    if let Some(similarity) = signals.audio_similarity {
        if similarity > 0.0 {
            score += 0.6 * similarity;
            methods.push("audio");
        }
    }
    if let Some(similarity) = signals.ai_similarity {
        if similarity > 0.0 {
            score += 0.6 * similarity;
            methods.push("AI embedding");
        }
    }
    if signals.metadata_match {
        score += 0.2;
        methods.push("metadata");
    }

    (score.min(1.0), methods)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_alone_is_confident() {
        let (score, methods) = fuse(&Signals {
            exact: true,
            ..Signals::default()
        });
        assert!((score - 0.9).abs() < 1e-6);
        assert_eq!(methods, vec!["exact content"]);
    }

    #[test]
    fn exact_plus_visual_saturates() {
        let (score, methods) = fuse(&Signals {
            exact: true,
            visual_similarity: Some(1.0),
            ..Signals::default()
        });
        assert_eq!(score, 1.0);
        assert!(methods.contains(&"visual"));
    }

    #[test]
    fn weak_audio_contributes_partially() {
        let (score, methods) = fuse(&Signals {
            audio_similarity: Some(0.5),
            ..Signals::default()
        });
        assert!((score - 0.3).abs() < 1e-6);
        assert_eq!(methods, vec!["audio"]);
    }

    #[test]
    fn metadata_alone_is_weak() {
        let (score, _) = fuse(&Signals {
            metadata_match: true,
            ..Signals::default()
        });
        assert!((score - 0.2).abs() < 1e-6);
    }

    #[test]
    fn no_signals_is_zero() {
        let (score, methods) = fuse(&Signals::default());
        assert_eq!(score, 0.0);
        assert!(methods.is_empty());
    }

    #[test]
    fn score_never_exceeds_one() {
        let (score, _) = fuse(&Signals {
            exact: true,
            visual_similarity: Some(1.0),
            audio_similarity: Some(1.0),
            ai_similarity: Some(1.0),
            metadata_match: true,
        });
        assert_eq!(score, 1.0);
    }
}
