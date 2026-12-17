//! Meta PDQ perceptual hash.
//!
//! Faithful port of the reference C++ implementation shipped with
//! ThreatExchange (`pdq/cpp/hashing/pdqhashing.cpp`,
//! `pdq/cpp/downscaling/downscaling.cpp` and `pdq/cpp/hashing/torben.cpp`).
//!
//! Pipeline for one 512x512 8-bit grayscale frame:
//!
//! 1. Downscale to 64x64 with two X/Y passes of a 1-D box filter (X, Y, X, Y,
//!    i.e. a tent filter) followed by decimation.
//! 2. Compute the quality metric on the 64x64 image.
//! 3. Compute the 64x64 DCT and keep the 16x16 low-frequency block, DC
//!    excluded.
//! 4. Bit `b` is 1 when coefficient `b` is strictly greater than the median.
//!
//! The arithmetic deliberately mirrors the reference: `f32` accumulation in
//! the same order, and the same heuristic constants. Golden vectors generated
//! with the reference C++ build are embedded in the tests.

pub const PDQ_SIDE: usize = 64;

const PDQ_LEN: usize = PDQ_SIDE * PDQ_SIDE;
const FULL_SIDE: usize = 512;
const FULL_LEN: usize = FULL_SIDE * FULL_SIDE;

/// Number of DCT rows/columns kept (frequencies 1..=16, DC excluded).
const DCT_KEEP: usize = 16;
/// Number of X/Y box-filter passes: two passes give a tent filter.
const NUM_JAROSZ_XY_PASSES: usize = 2;
/// Heuristic divisor from the reference quality metric.
const QUALITY_DIVISOR: i32 = 90;
const QUALITY_MAX: i32 = 100;

/// 256-bit PDQ hash.
///
/// Bit index `b` (row-major 16x16 DCT block: `b = i * 16 + j` for coefficient
/// `(i, j)`) lives in `words[b / 64]` at `1 << (b % 64)`. In other words,
/// `b = 0` is the least significant bit of `words[0]` and `b = 255` is the most
/// significant bit of `words[3]`.
///
/// [`PdqHash::to_hex`] serializes the words in reverse order (MSB word first)
/// and each word MSB-first, which reproduces the reference
/// `Hash256::format()`: bit 255 is the first hex character and bit 0 the last.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PdqHash(pub [u64; 4]);

impl PdqHash {
    /// Number of differing bits.
    pub fn hamming(&self, other: &Self) -> u32 {
        self.0
            .iter()
            .zip(other.0.iter())
            .map(|(a, b)| (a ^ b).count_ones())
            .sum()
    }

    /// Value of bit `index`.
    ///
    /// Like the reference `Hash256::getBit`, the index is taken modulo 256.
    pub fn bit(&self, index: usize) -> bool {
        let index = index & 255;
        (self.0[index / 64] >> (index % 64)) & 1 != 0
    }

    /// 64 lowercase hex characters in reference order (bit 255 first).
    pub fn to_hex(&self) -> String {
        let mut hex = String::with_capacity(64);
        for word in self.0.iter().rev() {
            hex.push_str(&format!("{word:016x}"));
        }
        hex
    }
}

/// Hash + quality (0-100) of a 512x512 8-bit gray frame.
///
/// # Panics
/// When `gray.len() != 512*512`.
pub fn pdq_hash(gray_512: &[u8]) -> (PdqHash, u8) {
    assert_eq!(gray_512.len(), FULL_LEN, "expected 512x512=262144 bytes");

    let mut luma: Vec<f32> = gray_512.iter().map(|&value| value as f32).collect();
    let mut scratch = vec![0f32; FULL_LEN];
    let downsampled = downscale_to_64(&mut luma, &mut scratch, FULL_SIDE, FULL_SIDE);

    let quality = quality_metric(&downsampled);
    let coefficients = dct_64_to_16(&downsampled);
    (buffer_16x16_to_hash(&coefficients), quality)
}

/// Quality metric of an already-downscaled 64x64 frame (0-100).
///
/// # Panics
/// When `gray_64.len() != 64*64`.
pub fn pdq_quality(gray_64: &[u8]) -> u8 {
    assert_eq!(gray_64.len(), PDQ_LEN, "expected 64x64=4096 bytes");
    let mut buffer = [0f32; PDQ_LEN];
    for (dst, &src) in buffer.iter_mut().zip(gray_64) {
        *dst = src as f32;
    }
    quality_metric(&buffer)
}

// ---------------------------------------------------------------------------
// Downscaling (port of pdq/cpp/downscaling/downscaling.cpp)
// ---------------------------------------------------------------------------

/// Window size of a single 1-D box pass: `ceil(old / (2 * new))`.
fn compute_jarosz_filter_window_size(old_dimension: usize, new_dimension: usize) -> usize {
    (old_dimension + 2 * new_dimension - 1) / (2 * new_dimension)
}

/// One 1-D box-filter pass over a strided vector, averaged with the same
/// shrinking-window edge handling as the reference.
fn box_1d(
    input: &[f32],
    output: &mut [f32],
    vector_length: usize,
    stride: usize,
    full_window_size: usize,
) {
    let half_window_size = (full_window_size + 2) / 2;
    let phase_1_nreps = half_window_size - 1;
    let phase_2_nreps = full_window_size - half_window_size + 1;
    let phase_3_nreps = vector_length - full_window_size;
    let phase_4_nreps = half_window_size - 1;

    let mut li = 0; // left edge of the read window, for subtracts
    let mut ri = 0; // right edge of the read window, for adds
    let mut oi = 0; // output index
    let mut sum = 0f32;
    let mut current_window_size = 0usize;

    // Phase 1: accumulate the first sum, no writes.
    for _ in 0..phase_1_nreps {
        sum += input[ri];
        current_window_size += 1;
        ri += stride;
    }
    // Phase 2: initial writes with a growing window.
    for _ in 0..phase_2_nreps {
        sum += input[ri];
        current_window_size += 1;
        output[oi] = sum / current_window_size as f32;
        ri += stride;
        oi += stride;
    }
    // Phase 3: writes with the full window.
    for _ in 0..phase_3_nreps {
        sum += input[ri];
        sum -= input[li];
        output[oi] = sum / current_window_size as f32;
        li += stride;
        ri += stride;
        oi += stride;
    }
    // Phase 4: final writes with a shrinking window.
    for _ in 0..phase_4_nreps {
        sum -= input[li];
        current_window_size -= 1;
        output[oi] = sum / current_window_size as f32;
        li += stride;
        oi += stride;
    }
}

fn box_along_rows(
    input: &[f32],
    output: &mut [f32],
    num_rows: usize,
    num_cols: usize,
    window_size: usize,
) {
    for row in 0..num_rows {
        let start = row * num_cols;
        box_1d(
            &input[start..start + num_cols],
            &mut output[start..start + num_cols],
            num_cols,
            1,
            window_size,
        );
    }
}

fn box_along_cols(
    input: &[f32],
    output: &mut [f32],
    num_rows: usize,
    num_cols: usize,
    window_size: usize,
) {
    for col in 0..num_cols {
        box_1d(
            &input[col..],
            &mut output[col..],
            num_rows,
            num_cols,
            window_size,
        );
    }
}

/// `nreps` X/Y pairs of 1-D box passes; the result ends up in `buffer1`.
fn jarosz_filter(
    buffer1: &mut [f32],
    buffer2: &mut [f32],
    num_rows: usize,
    num_cols: usize,
    window_size_along_rows: usize,
    window_size_along_cols: usize,
    nreps: usize,
) {
    for _ in 0..nreps {
        box_along_rows(buffer1, buffer2, num_rows, num_cols, window_size_along_rows);
        box_along_cols(buffer2, buffer1, num_rows, num_cols, window_size_along_cols);
    }
}

/// Nearest sample at the center of each target cell.
fn decimate(input: &[f32], in_num_rows: usize, in_num_cols: usize, output: &mut [f32; PDQ_LEN]) {
    for out_i in 0..PDQ_SIDE {
        let in_i = ((out_i as f64 + 0.5) * in_num_rows as f64 / PDQ_SIDE as f64) as usize;
        for out_j in 0..PDQ_SIDE {
            let in_j = ((out_j as f64 + 0.5) * in_num_cols as f64 / PDQ_SIDE as f64) as usize;
            output[out_i * PDQ_SIDE + out_j] = input[in_i * in_num_cols + in_j];
        }
    }
}

/// Tent-filter downscale to 64x64. A 64x64 input is copied verbatim, matching
/// the reference fast path.
fn downscale_to_64(
    luma: &mut [f32],
    scratch: &mut [f32],
    num_rows: usize,
    num_cols: usize,
) -> [f32; PDQ_LEN] {
    let mut output = [0f32; PDQ_LEN];
    if num_rows == PDQ_SIDE && num_cols == PDQ_SIDE {
        output.copy_from_slice(luma);
        return output;
    }

    let window_size_along_rows = compute_jarosz_filter_window_size(num_cols, PDQ_SIDE);
    let window_size_along_cols = compute_jarosz_filter_window_size(num_rows, PDQ_SIDE);

    jarosz_filter(
        luma,
        scratch,
        num_rows,
        num_cols,
        window_size_along_rows,
        window_size_along_cols,
        NUM_JAROSZ_XY_PASSES,
    );
    decimate(luma, num_rows, num_cols, &mut output);
    output
}

// ---------------------------------------------------------------------------
// Quality metric (port of pdqImageDomainQualityMetric)
// ---------------------------------------------------------------------------

/// Sum of absolute nearest-neighbour gradients, quantized and scaled.
fn quality_metric(buffer: &[f32; PDQ_LEN]) -> u8 {
    let mut gradient_sum = 0i32;

    // Vertical neighbours: each column, 64x63.
    for i in 0..PDQ_SIDE - 1 {
        for j in 0..PDQ_SIDE {
            let u = buffer[i * PDQ_SIDE + j];
            let v = buffer[(i + 1) * PDQ_SIDE + j];
            let d = (((u - v) * 100.0) / 255.0) as i32;
            gradient_sum += d.abs();
        }
    }
    // Horizontal neighbours: each row, 64x63.
    for i in 0..PDQ_SIDE {
        for j in 0..PDQ_SIDE - 1 {
            let u = buffer[i * PDQ_SIDE + j];
            let v = buffer[i * PDQ_SIDE + j + 1];
            let d = (((u - v) * 100.0) / 255.0) as i32;
            gradient_sum += d.abs();
        }
    }

    let quality = gradient_sum / QUALITY_DIVISOR;
    quality.min(QUALITY_MAX) as u8
}

// ---------------------------------------------------------------------------
// 2-D DCT (port of dct64To16)
// ---------------------------------------------------------------------------

/// 16x64 DCT matrix: row `i` is frequency `i + 1`, column `j` is sample `j`.
///
/// `D[i][j] = sqrt(2 / 64) * cos(pi / (2 * 64) * (i + 1) * (2j + 1))`,
/// evaluated in `f64` and stored as `f32` exactly like the reference.
fn dct_matrix_64() -> [f32; DCT_KEEP * PDQ_SIDE] {
    let num_cols = PDQ_SIDE;
    let matrix_scale_factor = (2.0f64 / num_cols as f64).sqrt() as f32;

    let mut matrix = [0f32; DCT_KEEP * PDQ_SIDE];
    for i in 0..DCT_KEEP {
        for j in 0..PDQ_SIDE {
            let angle = (std::f64::consts::PI / 2.0 / num_cols as f64)
                * (i + 1) as f64
                * (2 * j + 1) as f64;
            matrix[i * PDQ_SIDE + j] = (matrix_scale_factor as f64 * angle.cos()) as f32;
        }
    }
    matrix
}

/// `B = D A D^T`, keeping rows/columns 1..=16 of the 64x64 output (DC
/// excluded). `A` is the 64x64 image, row-major.
fn dct_64_to_16(a: &[f32; PDQ_LEN]) -> [f32; DCT_KEEP * DCT_KEEP] {
    let d = dct_matrix_64();

    // T = D A: 16x64.
    let mut t = [0f32; DCT_KEEP * PDQ_SIDE];
    for i in 0..DCT_KEEP {
        for j in 0..PDQ_SIDE {
            let mut sum = 0f32;
            for k in 0..PDQ_SIDE {
                sum += d[i * PDQ_SIDE + k] * a[k * PDQ_SIDE + j];
            }
            t[i * PDQ_SIDE + j] = sum;
        }
    }

    // B = T D^T: 16x16.
    let mut b = [0f32; DCT_KEEP * DCT_KEEP];
    for i in 0..DCT_KEEP {
        for j in 0..DCT_KEEP {
            let mut sum = 0f32;
            for k in 0..PDQ_SIDE {
                sum += t[i * PDQ_SIDE + k] * d[j * PDQ_SIDE + k];
            }
            b[i * DCT_KEEP + j] = sum;
        }
    }
    b
}

// ---------------------------------------------------------------------------
// Median and bits (port of torben.cpp and pdqBuffer16x16ToBits)
// ---------------------------------------------------------------------------

/// Exact median selection by bisection (Torben Mogensen / N. Devillard).
///
/// For an even number of elements this returns an element of the input (the
/// lower median), not the average of the two middle values, exactly like the
/// reference. The bit extraction only compares against it, so any copy of the
/// median value gives the same bits.
fn median(m: &[f32]) -> f32 {
    let n = m.len();
    let mut min = m[0];
    let mut max = m[0];
    for &value in &m[1..] {
        if value < min {
            min = value;
        }
        if value > max {
            max = value;
        }
    }

    loop {
        let guess = (min + max) / 2.0;
        let mut less = 0usize;
        let mut greater = 0usize;
        let mut equal = 0usize;
        let mut max_lt_guess = min;
        let mut min_gt_guess = max;

        for &value in m {
            if value < guess {
                less += 1;
                if value > max_lt_guess {
                    max_lt_guess = value;
                }
            } else if value > guess {
                greater += 1;
                if value < min_gt_guess {
                    min_gt_guess = value;
                }
            } else {
                equal += 1;
            }
        }

        let half = (n + 1) / 2;
        if less <= half && greater <= half {
            return if less >= half {
                max_lt_guess
            } else if less + equal >= half {
                guess
            } else {
                min_gt_guess
            };
        } else if less > greater {
            max = max_lt_guess;
        } else {
            min = min_gt_guess;
        }
    }
}

/// Thresholds the 16x16 DCT block at its median.
fn buffer_16x16_to_hash(coefficients: &[f32; DCT_KEEP * DCT_KEEP]) -> PdqHash {
    let median = median(coefficients);
    let mut words = [0u64; 4];
    for (index, &value) in coefficients.iter().enumerate() {
        if value > median {
            words[index / 64] |= 1u64 << (index % 64);
        }
    }
    PdqHash(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- deterministic pseudo-random test data ----

    fn xorshift(state: &mut u64) -> u64 {
        *state ^= *state << 13;
        *state ^= *state >> 7;
        *state ^= *state << 17;
        *state
    }

    fn gray_64(seed: u64) -> Vec<u8> {
        let mut state = seed | 1;
        (0..PDQ_LEN)
            .map(|_| (xorshift(&mut state) & 0xFF) as u8)
            .collect()
    }

    // ---- basic API behaviour ----

    #[test]
    fn hash_is_deterministic() {
        let frame = gray_64(7);
        let mut full = vec![0u8; FULL_LEN];
        for (i, value) in full.iter_mut().enumerate() {
            *value = frame[i % PDQ_LEN];
        }
        assert_eq!(pdq_hash(&full), pdq_hash(&full));
    }

    #[test]
    fn solid_frames_have_zero_quality() {
        assert_eq!(pdq_quality(&[0u8; PDQ_LEN]), 0);
        assert_eq!(pdq_quality(&[255u8; PDQ_LEN]), 0);

        // Solid black: every DCT coefficient is exactly zero, so nothing is
        // above the median and the hash is all zeros.
        let (hash, quality) = pdq_hash(&[0u8; FULL_LEN]);
        assert_eq!(quality, 0);
        assert_eq!(hash, PdqHash([0; 4]));
        assert_eq!(
            hash.to_hex(),
            "0000000000000000000000000000000000000000000000000000000000000000"
        );
    }

    #[test]
    fn solid_white_matches_reference() {
        // Rounding makes the constant image's coefficients tiny but unequal,
        // so the reference does not produce an all-zero hash here. Golden
        // value from the reference C++ build.
        let (hash, quality) = pdq_hash(&[255u8; FULL_LEN]);
        assert_eq!(quality, 0);
        assert_eq!(
            hash.to_hex(),
            "00001134000011342c4b00002c4b1134000000002c4b2c4b00002c4b8200554b"
        );
    }

    #[test]
    fn noisy_frame_scores_higher_quality_than_solid() {
        let solid = pdq_quality(&[128u8; PDQ_LEN]);
        let noisy = pdq_quality(&gray_64(3));
        assert_eq!(solid, 0);
        assert!(noisy > solid, "noisy {noisy} should beat solid {solid}");
        assert!(noisy > 50);
    }

    #[test]
    fn quality_is_capped_at_100() {
        // Alternating 0/255 pixels maximize the gradients.
        let mut frame = [0u8; PDQ_LEN];
        for (i, value) in frame.iter_mut().enumerate() {
            *value = if i % 2 == 0 { 0 } else { 255 };
        }
        assert_eq!(pdq_quality(&frame), 100);
    }

    #[test]
    fn bit_layout_and_hex_order() {
        // words[0] holds bits 0..64 and is printed last.
        let hash = PdqHash([1, 0, 0, 0]);
        assert!(hash.bit(0));
        assert!(!hash.bit(1));
        assert!(!hash.bit(64));
        assert_eq!(
            hash.to_hex(),
            "0000000000000000000000000000000000000000000000000000000000000001"
        );

        let hash = PdqHash([0, 0, 0, 1]);
        assert!(hash.bit(192));
        assert_eq!(
            hash.to_hex(),
            "0000000000000001000000000000000000000000000000000000000000000000"
        );
    }

    #[test]
    fn hamming_counts_differing_bits() {
        let a = PdqHash([0, 0, 0, 0]);
        let b = PdqHash([0b1011, 0, 0, 1 << 63]);
        assert_eq!(a.hamming(&a), 0);
        assert_eq!(a.hamming(&b), 4);
        assert_eq!(b.hamming(&a), 4);
    }

    #[test]
    #[should_panic]
    fn pdq_hash_wrong_length_panics() {
        pdq_hash(&[0u8; 1024]);
    }

    #[test]
    #[should_panic]
    fn pdq_quality_wrong_length_panics() {
        pdq_quality(&[0u8; 1023]);
    }

    // ---- full 64x64 DCT reference ----

    /// Full 64x64 orthonormal DCT computed with the same separable `f32`
    /// arithmetic as the production code. Row 0 uses the DC normalization;
    /// rows 1..64 are exactly the production DCT rows. The 1..=16 block is
    /// extracted afterwards, so the production 16x64-only pass must match it
    /// bit for bit.
    fn reference_full_dct(frame: &[u8]) -> [f32; DCT_KEEP * DCT_KEEP] {
        const N: usize = PDQ_SIDE;
        let mut matrix = [[0f32; N]; N];

        let dc_scale = (1.0f64 / N as f64).sqrt() as f32;
        let ac_scale = (2.0f64 / N as f64).sqrt() as f32;
        for (u, row) in matrix.iter_mut().enumerate() {
            let scale = if u == 0 { dc_scale } else { ac_scale };
            for (j, cell) in row.iter_mut().enumerate() {
                let angle = (std::f64::consts::PI / 2.0 / N as f64) * u as f64 * (2 * j + 1) as f64;
                *cell = (scale as f64 * angle.cos()) as f32;
            }
        }

        // Rows 1..=16 must be bit-identical to the production matrix, so the
        // comparison below isolates the effect of truncating the transform.
        let truncated = dct_matrix_64();
        for u in 1..=DCT_KEEP {
            assert_eq!(matrix[u][..], truncated[(u - 1) * N..u * N]);
        }

        let luma: [f32; PDQ_LEN] = std::array::from_fn(|i| frame[i] as f32);

        // T = D A (all 64 rows).
        let mut t = [[0f32; N]; N];
        for (u, row) in t.iter_mut().enumerate() {
            for (j, cell) in row.iter_mut().enumerate() {
                let mut sum = 0f32;
                for k in 0..N {
                    sum += matrix[u][k] * luma[k * N + j];
                }
                *cell = sum;
            }
        }

        // B = T D^T (all 64x64 coefficients).
        let mut b = [[0f32; N]; N];
        for u in 0..N {
            for v in 0..N {
                let mut sum = 0f32;
                for k in 0..N {
                    sum += t[u][k] * matrix[v][k];
                }
                b[u][v] = sum;
            }
        }

        // Read rows/columns 1..=16, DC excluded.
        let mut kept = [0f32; DCT_KEEP * DCT_KEEP];
        for i in 0..DCT_KEEP {
            for j in 0..DCT_KEEP {
                kept[i * DCT_KEEP + j] = b[i + 1][j + 1];
            }
        }
        kept
    }

    fn corpus_64() -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        for seed in 0..6u64 {
            frames.push(gray_64(seed * 31 + 1));
            let mut structured = vec![0u8; PDQ_LEN];
            for y in 0..PDQ_SIDE {
                for x in 0..PDQ_SIDE {
                    structured[y * PDQ_SIDE + x] =
                        ((x * (seed as usize + 1) + y * 3) ^ (x * y)) as u8;
                }
            }
            frames.push(structured);
        }
        frames.push(vec![0u8; PDQ_LEN]);
        frames.push(vec![255u8; PDQ_LEN]);
        frames.push(vec![128u8; PDQ_LEN]);
        frames
    }

    #[test]
    fn optimized_dct_matches_full_dct_reference_exactly() {
        for (index, frame) in corpus_64().iter().enumerate() {
            let luma: [f32; PDQ_LEN] = std::array::from_fn(|i| frame[i] as f32);
            let optimized = dct_64_to_16(&luma);
            let reference = reference_full_dct(frame);

            for (i, (actual, expected)) in optimized.iter().zip(reference.iter()).enumerate() {
                assert_eq!(
                    actual.to_bits(),
                    expected.to_bits(),
                    "frame {index} coefficient {i}: {actual} != {expected}"
                );
            }
            assert_eq!(
                buffer_16x16_to_hash(&optimized),
                buffer_16x16_to_hash(&reference),
                "frame {index}: hash differs"
            );
        }
    }

    // ---- golden vectors from the reference C++ build ----

    const GOLDEN_512: [(u8, &str, u8); 11] = [
        (
            0,
            "92c0fd8a41eec4e595094095bf64f7e44958239d51fa47e575f49805cd32ade3",
            100,
        ),
        (
            1,
            "45a68b6ad7aea3565b52094a6a5554cceaae5254e35a4b1bd55db5522c6c6993",
            44,
        ),
        (
            2,
            "42445501040511cf0649513313700829014357a348c0a3e40fb74c020a5f2ff6",
            44,
        ),
        (
            3,
            "5555aaaa5555aaaa5555aaaa5555aaaa5555aaaa5555aaaa5555aaaa5555aaaa",
            100,
        ),
        (
            4,
            "abba080dae720c45fbaa327aae72a85f88d837aaaf73a7afcdd85110af525110",
            93,
        ),
        (
            5,
            "00ff55aa00ff55aa00ff55aa00ff55aaff00aa55ff00aa55ff00aa55ff00aa55",
            100,
        ),
        (
            6,
            "c4cf708c038f1e28c3a37b287f8fce38f38b14b87daf0328186b9f48f053f346",
            46,
        ),
        (
            7,
            "0000000000000000000000000000000000000000000000000000000000000000",
            0,
        ),
        (
            8,
            "00001134000011342c4b00002c4b1134000000002c4b2c4b00002c4b8200554b",
            0,
        ),
        (
            9,
            "40a32b9abdca38dcd3135f647d81a0a7518de39c1e960a9bee1cd5e5638b9e05",
            100,
        ),
        (
            10,
            "2aaa2aaaf0d52afaf0d500d5d0d500d5ff2a3f2ad0d53f2ad0d52f2ad0d52f2a",
            100,
        ),
    ];

    const GOLDEN_64: [(u8, &str, u8); 7] = [
        (
            0,
            "7604df3928232299ca62f25099cc4e47f46e4b6f8f6f7914723ae7690bb1e434",
            100,
        ),
        (
            1,
            "b48b6d14c59b6ac7654564a465754935adaab54a514bd8a55293156dd655ad5b",
            44,
        ),
        (
            2,
            "ffff28a2aaaaa220aaa882aaffff8088aaaaa2a8ffff8282aaaaa002fddf0a82",
            100,
        ),
        (
            3,
            "0000000000000000000000000000000000000000000000000000000000000000",
            0,
        ),
        (
            4,
            "00001134000011342c4b00002c4b1134000000002c4b2c4b00002c4b8200554b",
            0,
        ),
        (
            5,
            "9e7979e65866e59ae1a69618869e58695a59e1e6e961968697866a5a7a5e81a1",
            100,
        ),
        (
            6,
            "2aaa9230aaaa9235ffff9235ffead340aaaad348aaaa9248aaaad248aaff9248",
            100,
        ),
    ];

    /// 512x512 input used by the C++ harness; integer-only formulas so it is
    /// reproduced exactly.
    fn reference_512(kind: u8) -> Vec<u8> {
        let seed: u64 = if kind == 9 { 42 } else { 1 };
        let mut state = seed | 1;
        let mut image = vec![0u8; FULL_LEN];
        for y in 0..FULL_SIDE {
            for x in 0..FULL_SIDE {
                let index = y * FULL_SIDE + x;
                image[index] = match kind {
                    0 | 9 => (xorshift(&mut state) & 0xFF) as u8,
                    1 => ((x * 255) / 511) as u8,
                    2 => ((y * 255) / 511) as u8,
                    3 => {
                        if ((x / 16) + (y / 16)) & 1 != 0 {
                            255
                        } else {
                            0
                        }
                    }
                    4 => {
                        let dx = x as i32 - 256;
                        let dy = y as i32 - 256;
                        (((dx * dx + dy * dy) / 512) & 0xFF) as u8
                    }
                    5 => ((((x + y) / 8) * 17) & 0xFF) as u8,
                    6 => {
                        let value = (x / 2 + y / 3) as i32 + (xorshift(&mut state) & 0x1F) as i32;
                        value.min(255) as u8
                    }
                    7 => 0,
                    8 => 255,
                    10 => (128 + ((x ^ y) & 0x7F)) as u8,
                    _ => 0,
                };
            }
        }
        image
    }

    /// 64x64 input used by the C++ harness.
    fn reference_64(kind: u8) -> Vec<u8> {
        let mut state = 12345u64;
        let mut image = vec![0u8; PDQ_LEN];
        for y in 0..PDQ_SIDE {
            for x in 0..PDQ_SIDE {
                let index = y * PDQ_SIDE + x;
                image[index] = match kind {
                    0 => (xorshift(&mut state) & 0xFF) as u8,
                    1 => ((x * 255) / 63) as u8,
                    2 => {
                        if ((x / 4) + (y / 4)) & 1 != 0 {
                            255
                        } else {
                            0
                        }
                    }
                    3 => 0,
                    4 => 255,
                    5 => {
                        let dx = x as i32 - 31;
                        let dy = y as i32 - 31;
                        if dx * dx + dy * dy < 400 { 200 } else { 30 }
                    }
                    6 => (128 + ((x * 3 + y * 5) & 0x3F)) as u8,
                    _ => 0,
                };
            }
        }
        image
    }

    /// Direct 64x64 path of the reference hasher (no downscaling).
    fn hash_from_gray_64(frame: &[u8]) -> PdqHash {
        let luma: [f32; PDQ_LEN] = std::array::from_fn(|i| frame[i] as f32);
        buffer_16x16_to_hash(&dct_64_to_16(&luma))
    }

    #[test]
    fn matches_reference_golden_512x512() {
        for &(kind, expected_hex, expected_quality) in &GOLDEN_512 {
            let (hash, quality) = pdq_hash(&reference_512(kind));
            assert_eq!(hash.to_hex(), expected_hex, "case {kind}");
            assert_eq!(quality, expected_quality, "case {kind}");
        }
    }

    #[test]
    fn matches_reference_golden_64x64() {
        for &(kind, expected_hex, expected_quality) in &GOLDEN_64 {
            let frame = reference_64(kind);
            assert_eq!(
                hash_from_gray_64(&frame).to_hex(),
                expected_hex,
                "case {kind}"
            );
            assert_eq!(pdq_quality(&frame), expected_quality, "case {kind}");
        }
    }
}
