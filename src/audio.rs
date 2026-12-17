use std::f64::consts::PI;

pub const SAMPLE_RATE: usize = 11025;
pub const FRAME_SIZE: usize = 4096;
pub const FRAME_HOP: usize = 1365;

/// In-place radix-2 DIT Cooley-Tukey FFT (unnormalized forward transform).
pub fn fft_forward(re: &mut [f64], im: &mut [f64]) {
    let n = re.len();
    debug_assert_eq!(n, im.len());

    // Bit-reversal permutation.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    // Butterfly stages.
    let mut len = 2;
    while len <= n {
        let angle = -2.0 * PI / len as f64;
        let w_re = angle.cos();
        let w_im = angle.sin();
        let half = len >> 1;
        let mut i = 0;
        while i < n {
            let mut cur_re = 1.0;
            let mut cur_im = 0.0;
            for offset in 0..half {
                let u_re = re[i + offset];
                let u_im = im[i + offset];
                let v_re = re[i + offset + half] * cur_re - im[i + offset + half] * cur_im;
                let v_im = re[i + offset + half] * cur_im + im[i + offset + half] * cur_re;
                re[i + offset] = u_re + v_re;
                im[i + offset] = u_im + v_im;
                re[i + offset + half] = u_re - v_re;
                im[i + offset + half] = u_im - v_im;
                let next_re = cur_re * w_re - cur_im * w_im;
                cur_im = cur_re * w_im + cur_im * w_re;
                cur_re = next_re;
            }
            i += len;
        }
        len <<= 1;
    }
}

/// 5-tap FIR temporal smoothing over 12-element chroma frames.
pub struct ChromaFilter {
    ring: [[f64; 12]; 5],
    head: usize,
    count: usize,
}

impl ChromaFilter {
    pub fn new() -> Self {
        Self {
            ring: [[0.0; 12]; 5],
            head: 0,
            count: 0,
        }
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }

    /// Feeds one frame; returns true once the filter is primed (after 5 frames).
    pub fn feed(&mut self, input: &[f64; 12], output: &mut [f64; 12]) -> bool {
        const COEFFICIENTS: [f64; 5] = [0.25, 0.5, 1.0, 0.5, 0.25];
        const FILTER_NORM: f64 = 2.5;

        self.ring[self.head] = *input;
        self.head = (self.head + 1) % 5;
        if self.count < 5 {
            self.count += 1;
            if self.count < 5 {
                return false;
            }
        }

        *output = [0.0; 12];
        for i in 0..5 {
            let slot = (self.head + i) % 5;
            let weight = COEFFICIENTS[i];
            for bin in 0..12 {
                output[bin] += self.ring[slot][bin] * weight;
            }
        }
        for value in output.iter_mut() {
            *value /= FILTER_NORM;
        }
        true
    }
}

impl Default for ChromaFilter {
    fn default() -> Self {
        Self::new()
    }
}

/// L2-normalizes a chroma vector in place; near-zero vectors become all zeros.
pub fn normalize_chroma(chroma: &mut [f64; 12]) {
    const EPSILON: f64 = 1e-10;
    let sum_squares: f64 = chroma.iter().map(|value| value * value).sum();
    if sum_squares < EPSILON {
        *chroma = [0.0; 12];
        return;
    }
    let inverse_norm = 1.0 / sum_squares.sqrt();
    for value in chroma.iter_mut() {
        *value *= inverse_norm;
    }
}

/// 32 fixed pairwise comparisons of the chroma bins.
pub fn compute_fingerprint_word(chroma: &[f64; 12]) -> u32 {
    let mut fingerprint = 0u32;
    let mut bit = 0u32;
    let push = |a: usize, b: usize, fingerprint: &mut u32, bit: &mut u32| {
        if chroma[a] > chroma[b] {
            *fingerprint |= 1 << *bit;
        }
        *bit += 1;
    };
    for i in 0..12 {
        push(i, (i + 1) % 12, &mut fingerprint, &mut bit);
    }
    for i in 0..12 {
        push(i, (i + 3) % 12, &mut fingerprint, &mut bit);
    }
    for i in 0..8 {
        push(i, (i + 6) % 12, &mut fingerprint, &mut bit);
    }
    fingerprint
}

/// Bitwise majority vote: one 32-bit word per second of audio.
pub fn aggregate_majority_vote(frames: &[u32]) -> u32 {
    if frames.is_empty() {
        return 0;
    }
    let threshold = frames.len() / 2 + 1;
    let mut result = 0u32;
    for bit in 0..32 {
        let mask = 1u32 << bit;
        let count = frames.iter().filter(|&&frame| frame & mask != 0).count();
        if count >= threshold {
            result |= mask;
        }
    }
    result
}

fn hann_window() -> Vec<f64> {
    (0..FRAME_SIZE)
        .map(|i| 0.5 * (1.0 - (i as f64 * 2.0 * PI / (FRAME_SIZE as f64 - 1.0)).cos()))
        .collect()
}

fn chroma_map() -> Vec<i32> {
    const MIN_FREQ: f64 = 27.5; // A0
    const MAX_FREQ: f64 = 3520.0; // A7
    let bins = FRAME_SIZE / 2 + 1;
    let mut map = vec![-1i32; bins];
    for (i, slot) in map.iter_mut().enumerate().take(bins).skip(1) {
        let frequency = i as f64 * SAMPLE_RATE as f64 / FRAME_SIZE as f64;
        if !(MIN_FREQ..=MAX_FREQ).contains(&frequency) {
            continue;
        }
        let note = 12.0 * (frequency / MIN_FREQ).log2();
        let mut class = note as i32 % 12;
        if class < 0 {
            class += 12;
        }
        *slot = class;
    }
    map
}

/// Full pipeline: mono 16-bit PCM at 11025 Hz -> one fingerprint word per second.
pub fn fingerprint_from_pcm(samples: &[i16]) -> Vec<u32> {
    let hann = hann_window();
    let map = chroma_map();
    let mut filter = ChromaFilter::new();
    let mut second_frames: Vec<u32> = Vec::new();
    let mut aggregated: Vec<u32> = Vec::new();
    let mut frame_index: u64 = 0;
    let mut position = 0usize;

    let mut re = [0f64; FRAME_SIZE];
    let mut im = [0f64; FRAME_SIZE];
    let mut filtered = [0f64; 12];

    while position + FRAME_SIZE <= samples.len() {
        for i in 0..FRAME_SIZE {
            re[i] = samples[position + i] as f64 * (1.0 / 32768.0) * hann[i];
            im[i] = 0.0;
        }
        fft_forward(&mut re, &mut im);

        let mut chroma = [0.0f64; 12];
        for i in 1..FRAME_SIZE / 2 {
            let class = map[i];
            if class < 0 {
                continue;
            }
            chroma[class as usize] += re[i] * re[i] + im[i] * im[i];
        }

        if filter.feed(&chroma, &mut filtered) {
            normalize_chroma(&mut filtered);
            let fingerprint = compute_fingerprint_word(&filtered);
            let frame_seconds = frame_index as f64 * FRAME_HOP as f64 / SAMPLE_RATE as f64;
            let bucket = frame_seconds.floor();
            if !second_frames.is_empty() && bucket > aggregated.len() as f64 {
                aggregated.push(aggregate_majority_vote(&second_frames));
                second_frames.clear();
            }
            second_frames.push(fingerprint);
        }
        frame_index += 1;
        position += FRAME_HOP;
    }

    if !second_frames.is_empty() {
        aggregated.push(aggregate_majority_vote(&second_frames));
    }
    aggregated
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- FFT (ported from VDF FftServiceTests) ----

    fn dft(re: &[f64], im: &[f64]) -> (Vec<f64>, Vec<f64>) {
        let n = re.len();
        let mut out_re = vec![0.0; n];
        let mut out_im = vec![0.0; n];
        for k in 0..n {
            for t in 0..n {
                let angle = -2.0 * PI * (k * t) as f64 / n as f64;
                out_re[k] += re[t] * angle.cos() - im[t] * angle.sin();
                out_im[k] += re[t] * angle.sin() + im[t] * angle.cos();
            }
        }
        (out_re, out_im)
    }

    #[test]
    fn fft_dc_signal_energy_in_bin_zero() {
        let mut re = [1.0; 8];
        let mut im = [0.0; 8];
        fft_forward(&mut re, &mut im);
        assert!((re[0] - 8.0).abs() < 1e-10);
        for k in 1..8 {
            assert!(re[k].abs() < 1e-10, "re[{k}] = {}", re[k]);
            assert!(im[k].abs() < 1e-10, "im[{k}] = {}", im[k]);
        }
    }

    #[test]
    fn fft_known_length4_matches_hand_calculation() {
        let mut re = [1.0, 0.0, -1.0, 0.0];
        let mut im = [0.0; 4];
        fft_forward(&mut re, &mut im);
        assert!((re[0] - 0.0).abs() < 1e-10);
        assert!((re[1] - 2.0).abs() < 1e-10);
        assert!((re[2] - 0.0).abs() < 1e-10);
        assert!((re[3] - 2.0).abs() < 1e-10);
        for k in 0..4 {
            assert!(im[k].abs() < 1e-10);
        }
    }

    #[test]
    fn fft_matches_naive_dft() {
        let mut state = 12345u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % 1000) as f64 / 500.0 - 1.0
        };
        let n = 64;
        let re: Vec<f64> = (0..n).map(|_| next()).collect();
        let im: Vec<f64> = (0..n).map(|_| next()).collect();
        let (expected_re, expected_im) = dft(&re, &im);
        let mut actual_re = re;
        let mut actual_im = im;
        fft_forward(&mut actual_re, &mut actual_im);
        for k in 0..n {
            assert!((actual_re[k] - expected_re[k]).abs() < 1e-8, "re[{k}]");
            assert!((actual_im[k] - expected_im[k]).abs() < 1e-8, "im[{k}]");
        }
    }

    // ---- Chroma filter ----

    fn unit_frame(index: usize) -> [f64; 12] {
        let mut frame = [0.0; 12];
        frame[index] = 1.0;
        frame
    }

    #[test]
    fn filter_emits_only_after_five_frames() {
        let mut filter = ChromaFilter::new();
        let mut output = [0.0; 12];
        for i in 0..4 {
            assert!(!filter.feed(&unit_frame(i), &mut output), "frame {i} must not emit");
        }
        assert!(filter.feed(&unit_frame(4), &mut output), "5th frame must emit");
    }

    #[test]
    fn filter_output_is_weighted_triangular_average() {
        let mut filter = ChromaFilter::new();
        let mut output = [0.0; 12];
        // Five frames, each a unit vector at its own index.
        for i in 0..5 {
            filter.feed(&unit_frame(i), &mut output);
        }
        let coefficients = [0.25, 0.5, 1.0, 0.5, 0.25];
        for i in 0..5 {
            assert!((output[i] - coefficients[i] / 2.5).abs() < 1e-12, "bin {i} = {}", output[i]);
        }
        for i in 5..12 {
            assert_eq!(output[i], 0.0);
        }
    }

    #[test]
    fn filter_reset_clears_state() {
        let mut filter = ChromaFilter::new();
        let mut output = [0.0; 12];
        for i in 0..4 {
            filter.feed(&unit_frame(i), &mut output);
        }
        filter.reset();
        for i in 0..4 {
            assert!(!filter.feed(&unit_frame(i), &mut output));
        }
        assert!(filter.feed(&unit_frame(4), &mut output));
    }

    // ---- Normalizer ----

    #[test]
    fn normalize_scales_to_unit_length() {
        let mut chroma = [0.0; 12];
        chroma[0] = 3.0;
        chroma[1] = 4.0;
        normalize_chroma(&mut chroma);
        assert!((chroma[0] - 0.6).abs() < 1e-12);
        assert!((chroma[1] - 0.8).abs() < 1e-12);
    }

    #[test]
    fn normalize_zero_vector_stays_zero() {
        let mut chroma = [0.0; 12];
        normalize_chroma(&mut chroma);
        assert_eq!(chroma, [0.0; 12]);
    }

    #[test]
    fn normalize_tiny_vector_is_cleared() {
        let mut chroma = [1e-7; 12]; // sum of squares ~ 1.2e-13 < 1e-10
        normalize_chroma(&mut chroma);
        assert_eq!(chroma, [0.0; 12]);
    }

    // ---- Fingerprint word (ported from VDF FingerprintCalculatorTests) ----

    #[test]
    fn fingerprint_all_zero_chroma_is_zero() {
        assert_eq!(compute_fingerprint_word(&[0.0; 12]), 0);
    }

    #[test]
    fn fingerprint_all_equal_chroma_is_zero() {
        assert_eq!(compute_fingerprint_word(&[0.5; 12]), 0);
    }

    #[test]
    fn fingerprint_known_chroma_sets_expected_bits() {
        let mut chroma = [0.0; 12];
        chroma[0] = 1.0;
        let word = compute_fingerprint_word(&chroma);
        assert!(word & (1 << 0) != 0, "bit 0 (adjacent 0>1)");
        assert!(word & (1 << 12) != 0, "bit 12 (minor third 0>3)");
        assert!(word & (1 << 24) != 0, "bit 24 (tritone 0>6)");
    }

    // ---- Majority vote (ported from VDF FingerprintCalculatorTests) ----

    #[test]
    fn majority_vote_empty_is_zero() {
        assert_eq!(aggregate_majority_vote(&[]), 0);
    }

    #[test]
    fn majority_vote_single_item_is_identity() {
        assert_eq!(aggregate_majority_vote(&[0xDEADBEEF]), 0xDEADBEEF);
    }

    #[test]
    fn majority_vote_majority_sets_bit() {
        // 3 of 5 have bit 0: threshold 5/2+1 = 3 -> set.
        assert!(aggregate_majority_vote(&[1, 1, 1, 0, 0]) & 1 != 0);
    }

    #[test]
    fn majority_vote_exact_half_is_not_set() {
        // 2 of 4: threshold 3 -> not set.
        assert!(aggregate_majority_vote(&[1, 1, 0, 0]) & 1 == 0);
    }

    // ---- End-to-end PCM pipeline ----

    fn sine_pcm(seconds: f64, frequency: f64) -> Vec<i16> {
        let count = (SAMPLE_RATE as f64 * seconds) as usize;
        (0..count)
            .map(|i| {
                let value =
                    (2.0 * PI * frequency * i as f64 / SAMPLE_RATE as f64).sin();
                (value * 12000.0) as i16
            })
            .collect()
    }

    #[test]
    fn pcm_pipeline_emits_one_word_per_second() {
        let pcm = sine_pcm(3.0, 440.0);
        let fingerprint = fingerprint_from_pcm(&pcm);
        assert_eq!(fingerprint.len(), 3);
    }

    #[test]
    fn pcm_pipeline_is_deterministic() {
        let pcm = sine_pcm(2.0, 220.0);
        assert_eq!(fingerprint_from_pcm(&pcm), fingerprint_from_pcm(&pcm));
    }

    #[test]
    fn silence_produces_silent_fingerprint() {
        let pcm = vec![0i16; SAMPLE_RATE * 2];
        let fingerprint = fingerprint_from_pcm(&pcm);
        assert!(!fingerprint.is_empty());
        assert!(fingerprint.iter().all(|&word| word == 0));
    }

    #[test]
    fn different_tones_produce_different_fingerprints() {
        let a = fingerprint_from_pcm(&sine_pcm(2.0, 440.0));
        let b = fingerprint_from_pcm(&sine_pcm(2.0, 880.0));
        assert_ne!(a, b);
    }
}
