use crate::config::ScaleFilter;

pub const GRAY_SIDE: usize = 32;
pub const GRAY_LEN: usize = GRAY_SIDE * GRAY_SIDE;

/// Cache identity of the visual fingerprint pipeline: bump the version when a
/// change alters the produced hashes, so old cache entries are resampled.
pub const FINGERPRINT_ALGORITHM_GRAY_PHASH: u32 = 1;
pub const FINGERPRINT_VERSION: u32 = 1;

pub const BLACK_PIXEL_LIMIT: u8 = 0x20;
pub const WHITE_PIXEL_LIMIT: u8 = 0xF0;
pub const BRIGHTNESS_SCALE_PER_PIXEL: f32 = 256.0;

/// Relative positions (between 0 and 1, both exclusive) of the frames sampled per
/// video: evenly spaced, never the very first or last frame. Accumulated in f32
/// exactly like VDF, because the values key the cached gray frames.
pub fn sample_positions(thumbnail_count: usize) -> Vec<f32> {
    sample_positions_in_range(thumbnail_count, 0.0, 1.0)
}

/// Like [`sample_positions`], but squashed into the relative range `start..end`
/// of the video (both clamped to 0..1, swapped when `start > end`). Positions
/// key the cache, so a different range naturally resamples. Consecutive equal
/// positions are dropped: a degenerate or very narrow range would otherwise
/// repeat a position and collide on the cache's (path, position) key.
pub fn sample_positions_in_range(thumbnail_count: usize, start: f32, end: f32) -> Vec<f32> {
    let (start, end) = if start <= end { (start, end) } else { (end, start) };
    let start = start.clamp(0.0, 1.0);
    let end = end.clamp(0.0, 1.0);
    let mut positions = Vec::with_capacity(thumbnail_count);
    let mut position_counter = 0f32;
    for _ in 0..thumbnail_count {
        position_counter += 1.0f32 / (thumbnail_count + 1) as f32;
        positions.push(start + position_counter * (end - start));
    }
    positions.dedup();
    positions
}

/// Timestamp in seconds for a sample position, capped by `max_sampling_duration`.
pub fn sample_timestamp(duration: f64, position: f32, max_sampling_duration: f64) -> f64 {
    let effective = if max_sampling_duration > 0.0 {
        duration.min(max_sampling_duration)
    } else {
        duration
    };
    effective * position as f64
}

/// Mean absolute difference per pixel, scaled to 0..1 (VDF `PercentageDifference`).
pub fn percentage_difference(a: &[u8], b: &[u8]) -> f32 {
    assert_eq!(
        a.len(),
        b.len(),
        "gray frame length mismatch: {} vs {} bytes",
        a.len(),
        b.len()
    );
    let diff: u64 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| x.abs_diff(y) as u64)
        .sum();
    diff as f32 / a.len() as f32 / BRIGHTNESS_SCALE_PER_PIXEL
}

/// Like [`percentage_difference`] but skips near-black / near-white pixel pairs
/// (VDF `PercentageDifferenceWithoutSpecificPixels`).
pub fn percentage_difference_masked(
    a: &[u8],
    b: &[u8],
    ignore_black_pixels: bool,
    ignore_white_pixels: bool,
) -> f32 {
    assert_eq!(
        a.len(),
        b.len(),
        "gray frame length mismatch: {} vs {} bytes",
        a.len(),
        b.len()
    );
    if !ignore_black_pixels && !ignore_white_pixels {
        return percentage_difference(a, b);
    }
    let mut diff: u64 = 0;
    let mut counter: u64 = 0;
    for (&x, &y) in a.iter().zip(b) {
        if ignore_black_pixels && !(x > BLACK_PIXEL_LIMIT && y > BLACK_PIXEL_LIMIT) {
            continue;
        }
        if ignore_white_pixels && !(x < WHITE_PIXEL_LIMIT && y < WHITE_PIXEL_LIMIT) {
            continue;
        }
        diff += x.abs_diff(y) as u64;
        counter += 1;
    }
    diff as f32 / counter as f32 / BRIGHTNESS_SCALE_PER_PIXEL
}

/// Mean squared error between two gray frames, in squared pixel units. Same
/// length assert convention as [`percentage_difference`].
pub fn mean_squared_error(a: &[u8], b: &[u8]) -> f32 {
    assert_eq!(
        a.len(),
        b.len(),
        "gray frame length mismatch: {} vs {} bytes",
        a.len(),
        b.len()
    );
    let sum: u64 = a
        .iter()
        .zip(b)
        .map(|(&x, &y)| {
            let diff = x.abs_diff(y) as u64;
            diff * diff
        })
        .sum();
    sum as f32 / a.len() as f32
}

/// False when at least `dark_percent`% of pixels are near-black (dark frame guard).
pub fn verify_gray_scale(data: &[u8], dark_percent: f64) -> bool {
    let dark_pixels = data
        .iter()
        .filter(|&&value| value <= BLACK_PIXEL_LIMIT)
        .count();
    100.0 / data.len() as f64 * (dark_pixels as f64) < dark_percent
}

/// Dark-frame check for RGB24 frames: a pixel is dark when every channel is at
/// or below the black-pixel limit; fails when at least `dark_percent`% are dark.
pub fn verify_rgb_frame_values(rgb: &[u8], dark_percent: f64) -> bool {
    let pixels = rgb.len() / 3;
    if pixels == 0 {
        return false;
    }
    let dark = rgb
        .chunks_exact(3)
        .filter(|channels| {
            channels[0] <= BLACK_PIXEL_LIMIT
                && channels[1] <= BLACK_PIXEL_LIMIT
                && channels[2] <= BLACK_PIXEL_LIMIT
        })
        .count();
    100.0 / pixels as f64 * (dark as f64) < dark_percent
}

/// Mirrors a gray image horizontally (each row reversed).
pub fn flip_gray(gray: &[u8], side: usize) -> Vec<u8> {
    assert_eq!(gray.len(), side * side, "gray image must be side x side");
    let mut flipped = vec![0u8; gray.len()];
    for y in 0..side {
        for x in 0..side {
            flipped[y * side + x] = gray[y * side + (side - 1 - x)];
        }
    }
    flipped
}

/// Rotates a square gray image by `quarter_turns` × 90° clockwise (mod 4).
///
/// # Panics
/// When `gray` is not exactly `side * side` bytes.
pub fn rotate_gray(gray: &[u8], side: usize, quarter_turns: u8) -> Vec<u8> {
    assert_eq!(gray.len(), side * side, "gray image must be side x side");
    let mut rotated = vec![0u8; gray.len()];
    match quarter_turns % 4 {
        0 => rotated.copy_from_slice(gray),
        1 => {
            for y in 0..side {
                for x in 0..side {
                    rotated[y * side + x] = gray[(side - 1 - x) * side + y];
                }
            }
        }
        2 => {
            for y in 0..side {
                for x in 0..side {
                    rotated[y * side + x] = gray[(side - 1 - y) * side + (side - 1 - x)];
                }
            }
        }
        _ => {
            for y in 0..side {
                for x in 0..side {
                    rotated[y * side + x] = gray[x * side + (side - 1 - y)];
                }
            }
        }
    }
    rotated
}

/// Structural similarity (SSIM) of two equal-sized 8-bit gray images.
pub fn ssim(a: &[u8], b: &[u8], width: usize, height: usize) -> f32 {
    assert_eq!(a.len(), b.len(), "images must have the same length");
    assert_eq!(a.len(), width * height, "length must equal width * height");
    let n = a.len() as f64;
    if n == 0.0 {
        return 1.0;
    }
    let mean_a = a.iter().map(|&v| v as f64).sum::<f64>() / n;
    let mean_b = b.iter().map(|&v| v as f64).sum::<f64>() / n;
    let mut variance_a = 0f64;
    let mut variance_b = 0f64;
    let mut covariance = 0f64;
    for (&x, &y) in a.iter().zip(b) {
        let dx = x as f64 - mean_a;
        let dy = y as f64 - mean_b;
        variance_a += dx * dx;
        variance_b += dy * dy;
        covariance += dx * dy;
    }
    variance_a /= n;
    variance_b /= n;
    covariance /= n;

    // Standard SSIM constants for 8-bit data.
    const C1: f64 = (0.01 * 255.0) * (0.01 * 255.0);
    const C2: f64 = (0.03 * 255.0) * (0.03 * 255.0);
    let numerator = (2.0 * mean_a * mean_b + C1) * (2.0 * covariance + C2);
    let denominator =
        (mean_a * mean_a + mean_b * mean_b + C1) * (variance_a + variance_b + C2);
    (numerator / denominator) as f32
}

/// 64-bit perceptual hash of a 32x32 gray frame (VDF `ComputePHashFromGray32x32`).
///
/// # Panics
/// When `gray` is not exactly 1024 bytes.
pub fn phash(gray: &[u8]) -> u64 {
    const N: usize = GRAY_SIDE;
    const K: usize = 8;

    assert_eq!(gray.len(), GRAY_LEN, "expected 32x32=1024 bytes");

    let alpha = (2.0f32 / N as f32).sqrt();
    let mut cos = [0f32; K * N];
    for k in 0..K {
        for i in 0..N {
            let angle = ((2 * i + 1) * (k + 1)) as f64 * std::f64::consts::PI / (2.0 * N as f64);
            cos[k * N + i] = angle.cos() as f32;
        }
    }

    // Row pass: temp[u * N + y] = alpha * dot(row y, cos[u]).
    let mut temp = [0f32; K * N];
    for (y, row) in gray.chunks_exact(N).enumerate() {
        for u in 0..K {
            let mut sum = 0f32;
            for (x, &pixel) in row.iter().enumerate() {
                sum += pixel as f32 * cos[u * N + x];
            }
            temp[u * N + y] = alpha * sum;
        }
    }

    // Column pass over the low-frequency 8x8 block.
    let mut ac = [0f32; K * K];
    let mut index = 0;
    for v in 0..K {
        for u in 0..K {
            let column = &temp[u * N..u * N + N];
            let mut sum = 0f32;
            for y in 0..N {
                sum += column[y] * cos[v * N + y];
            }
            ac[index] = alpha * sum;
            index += 1;
        }
    }

    let mut sorted = ac;
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = (sorted[31] + sorted[32]) * 0.5;

    let mut hash = 0u64;
    for (i, &value) in ac.iter().enumerate() {
        if value > median {
            hash |= 1u64 << i;
        }
    }
    hash
}

/// 64-bit average hash (aHash) of a 32x32 gray frame: the frame is reduced to
/// an 8x8 grid of 4x4 block means and a bit is set for every block mean above
/// the mean of the 64 block values (row-major, bit i = i-th block).
///
/// # Panics
/// When `gray` is not exactly 1024 bytes.
pub fn ahash(gray: &[u8]) -> u64 {
    const N: usize = GRAY_SIDE;
    const BLOCK: usize = N / 8;

    assert_eq!(gray.len(), GRAY_LEN, "expected 32x32=1024 bytes");

    let mut means = [0f32; 64];
    let mut total = 0f32;
    for by in 0..8 {
        for bx in 0..8 {
            let mut sum = 0u32;
            for y in 0..BLOCK {
                for x in 0..BLOCK {
                    sum += gray[(by * BLOCK + y) * N + bx * BLOCK + x] as u32;
                }
            }
            let mean = sum as f32 / (BLOCK * BLOCK) as f32;
            means[by * 8 + bx] = mean;
            total += mean;
        }
    }
    let average = total / 64.0;

    let mut hash = 0u64;
    for (i, &mean) in means.iter().enumerate() {
        if mean > average {
            hash |= 1u64 << i;
        }
    }
    hash
}

/// 64-bit difference hash (dHash) of a 32x32 gray frame: on an 8x8 grid of
/// samples, a bit is set when the left sample is brighter than its right
/// neighbour (row-major, bit i = (y, x) with i = y * 8 + x).
///
/// # Panics
/// When `gray` is not exactly 1024 bytes.
pub fn dhash(gray: &[u8]) -> u64 {
    const N: usize = GRAY_SIDE;

    assert_eq!(gray.len(), GRAY_LEN, "expected 32x32=1024 bytes");

    let sample = |x: usize, y: usize| -> u8 {
        let sx = (x as f32 * 31.0 / 8.0).round() as usize;
        let sy = (y as f32 * 31.0 / 7.0).round() as usize;
        gray[sy * N + sx]
    };

    let mut hash = 0u64;
    for y in 0..8 {
        for x in 0..8 {
            if sample(x, y) > sample(x + 1, y) {
                hash |= 1u64 << (y * 8 + x);
            }
        }
    }
    hash
}

/// 64-bit wavelet hash (wHash) of a 32x32 gray frame: two levels of 2D Haar
/// low-pass filtering leave an 8x8 block of coefficients, and a bit is set for
/// every coefficient above their median (row-major, bit i = i-th coefficient).
///
/// # Panics
/// When `gray` is not exactly 1024 bytes.
pub fn whash(gray: &[u8]) -> u64 {
    const N: usize = GRAY_SIDE;

    assert_eq!(gray.len(), GRAY_LEN, "expected 32x32=1024 bytes");

    let mut current: Vec<f32> = gray.iter().map(|&v| v as f32).collect();
    let mut side = N;
    for _ in 0..2 {
        let half = side / 2;
        let mut next = vec![0f32; half * half];
        for y in 0..half {
            for x in 0..half {
                let top_left = current[(2 * y) * side + 2 * x];
                let top_right = current[(2 * y) * side + 2 * x + 1];
                let bottom_left = current[(2 * y + 1) * side + 2 * x];
                let bottom_right = current[(2 * y + 1) * side + 2 * x + 1];
                next[y * half + x] = (top_left + top_right + bottom_left + bottom_right) * 0.25;
            }
        }
        current = next;
        side = half;
    }

    let mut sorted = current.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let median = (sorted[31] + sorted[32]) * 0.5;

    let mut hash = 0u64;
    for (i, &value) in current.iter().enumerate() {
        if value > median {
            hash |= 1u64 << i;
        }
    }
    hash
}

/// 64-bit hash of one sampled frame under the selected fingerprint kind.
///
/// `Gray` and `PHash` reuse the already computed pHash. `PDQ` hashes come from
/// its own pipeline, so the pair comparator never asks for one.
pub fn hash_for(kind: crate::config::FingerprintKind, gray: &[u8], phash: u64) -> u64 {
    use crate::config::FingerprintKind;
    match kind {
        FingerprintKind::Gray | FingerprintKind::PHash => phash,
        FingerprintKind::AHash => ahash(gray),
        FingerprintKind::DHash => dhash(gray),
        FingerprintKind::WHash => whash(gray),
        FingerprintKind::PDQ => 0,
    }
}

/// Number of bits in a `side` × `side` hash.
pub fn bit_len(side: usize) -> u32 {
    (side * side) as u32
}

/// Box-averaged downscale of a square 8-bit gray image.
///
/// Each output pixel is the mean of its `from_side / to_side` square block.
///
/// # Panics
/// When `gray` is not `from_side × from_side` bytes, or `to_side` is zero or
/// does not divide `from_side`.
pub fn downscale_gray(gray: &[u8], from_side: usize, to_side: usize) -> Vec<u8> {
    downscale_gray_with(gray, from_side, to_side, ScaleFilter::Box)
}

/// Downscale of a square 8-bit gray image with the selected resampling filter.
///
/// # Panics
/// When `gray` is not `from_side × from_side` bytes, or `to_side` is zero or
/// does not divide `from_side`.
pub fn downscale_gray_with(
    gray: &[u8],
    from_side: usize,
    to_side: usize,
    filter: ScaleFilter,
) -> Vec<u8> {
    assert_eq!(
        gray.len(),
        from_side * from_side,
        "gray image must be from_side x from_side"
    );
    assert!(
        to_side > 0 && from_side % to_side == 0,
        "from_side must be a multiple of to_side"
    );
    let factor = from_side / to_side;
    if factor == 1 {
        return gray.to_vec();
    }
    let mut out = vec![0u8; to_side * to_side];
    match filter {
        ScaleFilter::Box => {
            let block_area = (factor * factor) as u32;
            for y in 0..to_side {
                for x in 0..to_side {
                    let mut sum = 0u32;
                    for dy in 0..factor {
                        for dx in 0..factor {
                            sum += gray[(y * factor + dy) * from_side + x * factor + dx] as u32;
                        }
                    }
                    out[y * to_side + x] = (sum / block_area) as u8;
                }
            }
        }
        ScaleFilter::Nearest => {
            for y in 0..to_side {
                for x in 0..to_side {
                    out[y * to_side + x] =
                        gray[(y * factor + factor / 2) * from_side + x * factor + factor / 2];
                }
            }
        }
        ScaleFilter::Triangle => {
            let scale = factor as f32;
            let last = (from_side - 1) as f32;
            for y in 0..to_side {
                let sy = ((y as f32 + 0.5) * scale - 0.5).clamp(0.0, last);
                let y0 = sy.floor() as usize;
                let y1 = (y0 + 1).min(from_side - 1);
                let wy = sy - y0 as f32;
                for x in 0..to_side {
                    let sx = ((x as f32 + 0.5) * scale - 0.5).clamp(0.0, last);
                    let x0 = sx.floor() as usize;
                    let x1 = (x0 + 1).min(from_side - 1);
                    let wx = sx - x0 as f32;
                    let top = gray[y0 * from_side + x0] as f32 * (1.0 - wx)
                        + gray[y0 * from_side + x1] as f32 * wx;
                    let bottom = gray[y1 * from_side + x0] as f32 * (1.0 - wx)
                        + gray[y1 * from_side + x1] as f32 * wx;
                    out[y * to_side + x] = (top * (1.0 - wy) + bottom * wy) as u8;
                }
            }
        }
    }
    out
}

/// Uniform-border crop rectangle `(x, y, width, height)` of a square gray
/// image: trims rows/columns from each edge while their value spread stays
/// within `tolerance`, at most `side / 4` per edge so the kept region is never
/// smaller than half the side.
///
/// # Panics
/// When `gray` is not exactly `side * side` bytes.
pub fn crop_uniform_borders(
    gray: &[u8],
    side: usize,
    tolerance: u8,
) -> (usize, usize, usize, usize) {
    assert_eq!(gray.len(), side * side, "gray image must be side x side");
    let max_trim = side / 4;
    let spread = |values: &mut dyn Iterator<Item = u8>| {
        let (min, max) = values.fold((u8::MAX, 0u8), |(min, max), v| (min.min(v), max.max(v)));
        max - min
    };
    let row_uniform =
        |y: usize| spread(&mut gray[y * side..(y + 1) * side].iter().copied()) <= tolerance;
    let column_uniform = |x: usize| spread(&mut (0..side).map(|y| gray[y * side + x])) <= tolerance;

    let mut top = 0;
    while top < max_trim && row_uniform(top) {
        top += 1;
    }
    let mut bottom = 0;
    while bottom < max_trim && row_uniform(side - 1 - bottom) {
        bottom += 1;
    }
    let mut left = 0;
    while left < max_trim && column_uniform(left) {
        left += 1;
    }
    let mut right = 0;
    while right < max_trim && column_uniform(side - 1 - right) {
        right += 1;
    }
    (left, top, side - left - right, side - top - bottom)
}

/// Nearest-neighbour resample of `rect` `(x, y, width, height)` inside a square
/// gray image to a `to_side` × `to_side` output: output pixel `(ox, oy)` reads
/// `(x + ox * width / to_side, y + oy * height / to_side)`.
///
/// # Panics
/// When `gray` is not exactly `from_side * from_side` bytes.
pub fn resize_region_nearest(
    gray: &[u8],
    from_side: usize,
    rect: (usize, usize, usize, usize),
    to_side: usize,
) -> Vec<u8> {
    assert_eq!(
        gray.len(),
        from_side * from_side,
        "gray image must be from_side x from_side"
    );
    let (x0, y0, width, height) = rect;
    let mut out = vec![0u8; to_side * to_side];
    for oy in 0..to_side {
        let sy = y0 + oy * height / to_side;
        for ox in 0..to_side {
            let sx = x0 + ox * width / to_side;
            out[oy * to_side + ox] = gray[sy * from_side + sx];
        }
    }
    out
}

/// `side` × `side` hash of a 32×32 gray frame as a word sequence: bit `i`
/// lives in word `i / 64` at bit `i % 64`.
///
/// `Gray`/`PHash` keep their native 64-bit pHash (the side does not change
/// them); `PDQ` has no pair-level hash and yields no words. At side 8 the
/// aHash/dHash/wHash words equal the legacy 64-bit [`ahash`]/[`dhash`]/[`whash`].
pub fn hash_words(gray: &[u8], kind: crate::config::FingerprintKind, side: usize) -> Vec<u64> {
    use crate::config::FingerprintKind;
    match kind {
        FingerprintKind::Gray | FingerprintKind::PHash => vec![phash(gray)],
        FingerprintKind::PDQ => Vec::new(),
        FingerprintKind::AHash => pack_bits(ahash_bits(gray, side)),
        FingerprintKind::DHash => pack_bits(dhash_bits(gray, side)),
        FingerprintKind::WHash => pack_bits(whash_bits(gray, side)),
    }
}

/// Packs one bit per position into 64-bit words (bit i = word i/64, bit i%64).
fn pack_bits(bits: Vec<bool>) -> Vec<u64> {
    let mut words = vec![0u64; bits.len().div_ceil(64)];
    for (i, bit) in bits.into_iter().enumerate() {
        if bit {
            words[i / 64] |= 1u64 << (i % 64);
        }
    }
    words
}

/// `side` × `side` aHash bits: block means compared with their overall mean.
fn ahash_bits(gray: &[u8], side: usize) -> Vec<bool> {
    const N: usize = GRAY_SIDE;

    assert_eq!(gray.len(), GRAY_LEN, "expected 32x32=1024 bytes");
    assert!(side > 0 && N % side == 0, "side must divide 32");

    let block = N / side;
    let mut means = vec![0f32; side * side];
    let mut total = 0f32;
    for by in 0..side {
        for bx in 0..side {
            let mut sum = 0u32;
            for y in 0..block {
                for x in 0..block {
                    sum += gray[(by * block + y) * N + bx * block + x] as u32;
                }
            }
            let mean = sum as f32 / (block * block) as f32;
            means[by * side + bx] = mean;
            total += mean;
        }
    }
    let average = total / (side * side) as f32;
    means.into_iter().map(|mean| mean > average).collect()
}

/// `side` × `side` dHash bits: sampled left neighbour brighter than right.
fn dhash_bits(gray: &[u8], side: usize) -> Vec<bool> {
    const N: usize = GRAY_SIDE;

    assert_eq!(gray.len(), GRAY_LEN, "expected 32x32=1024 bytes");
    assert!(side > 0, "side must be positive");

    let sample = |x: usize, y: usize| -> u8 {
        let sx = (x as f32 * (N - 1) as f32 / side as f32).round() as usize;
        let sy = if side > 1 {
            (y as f32 * (N - 1) as f32 / (side - 1) as f32).round() as usize
        } else {
            0
        };
        gray[sy * N + sx]
    };

    let mut bits = Vec::with_capacity(side * side);
    for y in 0..side {
        for x in 0..side {
            bits.push(sample(x, y) > sample(x + 1, y));
        }
    }
    bits
}

/// `side` × `side` wHash bits: Haar low-pass repeated until `side`, then
/// every coefficient above the median.
fn whash_bits(gray: &[u8], side: usize) -> Vec<bool> {
    const N: usize = GRAY_SIDE;

    assert_eq!(gray.len(), GRAY_LEN, "expected 32x32=1024 bytes");
    assert!(
        side > 0 && N % side == 0 && (N / side).is_power_of_two(),
        "side must be 32 / 2^k"
    );

    let mut current: Vec<f32> = gray.iter().map(|&v| v as f32).collect();
    let mut current_side = N;
    while current_side > side {
        let half = current_side / 2;
        let mut next = vec![0f32; half * half];
        for y in 0..half {
            for x in 0..half {
                let top_left = current[(2 * y) * current_side + 2 * x];
                let top_right = current[(2 * y) * current_side + 2 * x + 1];
                let bottom_left = current[(2 * y + 1) * current_side + 2 * x];
                let bottom_right = current[(2 * y + 1) * current_side + 2 * x + 1];
                next[y * half + x] =
                    (top_left + top_right + bottom_left + bottom_right) * 0.25;
            }
        }
        current = next;
        current_side = half;
    }

    let mut sorted = current.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mid = current.len() / 2;
    let median = if mid == 0 {
        sorted[0]
    } else {
        (sorted[mid - 1] + sorted[mid]) * 0.5
    };
    current.into_iter().map(|value| value > median).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---- sample positions (ported from VDF SamplePositionsTests) ----

    #[test]
    fn one_frame_is_the_midpoint() {
        assert_eq!(sample_positions(1), vec![0.5f32]);
    }

    #[test]
    fn three_frames_are_the_quarters() {
        assert_eq!(sample_positions(3), vec![0.25f32, 0.5, 0.75]);
    }

    #[test]
    fn no_frames_is_empty() {
        assert!(sample_positions(0).is_empty());
    }

    #[test]
    fn positions_are_accumulated_like_vdf() {
        let positions = sample_positions(50);
        assert_eq!(positions.len(), 50);
        let mut expected = 0f32;
        for (i, position) in positions.iter().enumerate() {
            expected += 1.0f32 / 51.0;
            assert_eq!(*position, expected, "position {i} differs from f32 accumulation");
        }
        assert!(positions[0] > 0.0 && positions[49] < 1.0);
    }

    #[test]
    fn sample_range_maps_positions_and_defaults_to_the_whole_video() {
        assert_eq!(sample_positions_in_range(2, 0.0, 1.0), sample_positions(2));
        let middle = sample_positions_in_range(2, 0.25, 0.75);
        assert!((middle[0] - (0.25 + (1.0 / 3.0) * 0.5)).abs() < 1e-6);
        assert!((middle[1] - (0.25 + (2.0 / 3.0) * 0.5)).abs() < 1e-6);
        // A degenerate range repeats one position; it must be sampled once.
        assert_eq!(sample_positions_in_range(2, 0.6, 0.6), vec![0.6f32]);
    }

    #[test]
    fn timestamp_is_position_times_duration() {
        assert_eq!(sample_timestamp(10.0, 0.5, 0.0), 5.0);
        // Cap applies before the position is applied.
        assert_eq!(sample_timestamp(100.0, 0.5, 10.0), 5.0);
    }

    // ---- percentage difference (ported from VDF GrayBytesUtilsTests) ----

    #[test]
    fn percentage_difference_max_is_almost_one() {
        let black = [0u8; 1024];
        let white = [255u8; 1024];
        let diff = percentage_difference(&black, &white);
        assert!((diff - 255.0 / 256.0).abs() < 1e-6, "got {diff}");
    }

    #[test]
    fn percentage_difference_identical_is_zero() {
        let img: Vec<u8> = (0..1024).map(|i| (i % 256) as u8).collect();
        assert_eq!(percentage_difference(&img, &img), 0.0);
    }

    #[test]
    fn percentage_difference_large_buffer_no_overflow() {
        let a = [0u8; 4096];
        let b = [255u8; 4096];
        let diff = percentage_difference(&a, &b);
        assert!((diff - 255.0 / 256.0).abs() < 1e-6, "got {diff}");
    }

    #[test]
    fn masked_difference_ignores_black_and_white() {
        let mut a = [0x10u8; 1024];
        let mut b = [0x00u8; 1024];
        a[0] = 0x80;
        b[0] = 0x80;
        assert_eq!(percentage_difference_masked(&a, &b, true, false), 0.0);

        let mut a = [0xFFu8; 1024];
        let mut b = [0xF8u8; 1024];
        a[0] = 0x80;
        b[0] = 0x80;
        assert_eq!(percentage_difference_masked(&a, &b, false, true), 0.0);
    }

    #[test]
    fn masked_difference_boundary_values_are_excluded() {
        // Valid iff v > 0x20 AND v < 0xF0.
        let mut a = [0x20u8; 1024];
        let mut b = [0xF0u8; 1024];
        a[0] = 0x80;
        b[0] = 0x80;
        a[1] = 0x21;
        b[1] = 0x21;
        a[2] = 0xEF;
        b[2] = 0xEF;
        assert_eq!(percentage_difference_masked(&a, &b, true, true), 0.0);
    }

    #[test]
    fn mean_squared_error_is_zero_for_equal_frames() {
        assert_eq!(mean_squared_error(&[10, 20, 30], &[10, 20, 30]), 0.0);
        assert_eq!(mean_squared_error(&[0, 255], &[255, 0]), 65025.0);
        assert!((mean_squared_error(&[0, 10], &[10, 0]) - 100.0).abs() < 1e-6);
    }

    // ---- dark frame guard ----

    #[test]
    fn verify_gray_scale_thresholds() {
        assert!(!verify_gray_scale(&[0u8; 1024], 80.0), "all black must fail");
        assert!(verify_gray_scale(&[0xFFu8; 1024], 80.0), "all white must pass");

        let mut just_below = [0x80u8; 100];
        for px in just_below.iter_mut().take(79) {
            *px = 0x00;
        }
        assert!(verify_gray_scale(&just_below, 80.0), "79% dark must pass");

        let mut at_threshold = [0x80u8; 100];
        for px in at_threshold.iter_mut().take(80) {
            *px = 0x00;
        }
        assert!(!verify_gray_scale(&at_threshold, 80.0), "80% dark must fail");
        assert!(verify_gray_scale(&at_threshold, 40.0) == false);
        assert!(verify_gray_scale(&at_threshold, 90.0));
    }

    #[test]
    fn verify_rgb_thresholds() {
        assert!(!verify_rgb_frame_values(&[0u8; 300], 80.0), "all black must fail");
        assert!(verify_rgb_frame_values(&[0xFFu8; 300], 80.0), "all white must pass");

        let mut just_below = vec![0x80u8; 300];
        for pixel in just_below.chunks_exact_mut(3).take(79) {
            pixel.fill(0);
        }
        assert!(verify_rgb_frame_values(&just_below, 80.0), "79% dark must pass");

        let mut at_threshold = vec![0x80u8; 300];
        for pixel in at_threshold.chunks_exact_mut(3).take(80) {
            pixel.fill(0);
        }
        assert!(!verify_rgb_frame_values(&at_threshold, 80.0), "80% dark must fail");
    }

    #[test]
    fn flip_gray_reverses_each_row() {
        let mut img = vec![0u8; 32 * 32];
        for y in 0..32 {
            for x in 0..32 {
                img[y * 32 + x] = x as u8;
            }
        }
        let flipped = flip_gray(&img, 32);
        for y in 0..32 {
            for x in 0..32 {
                assert_eq!(flipped[y * 32 + x], (31 - x) as u8);
            }
        }
        assert_eq!(flip_gray(&flipped, 32), img, "double flip is identity");
    }

    #[test]
    fn flip_gray_handles_legacy_16x16() {
        let mut img = vec![0u8; 16 * 16];
        for y in 0..16 {
            for x in 0..16 {
                img[y * 16 + x] = (x * 7) as u8;
            }
        }
        let flipped = flip_gray(&img, 16);
        assert_eq!(flip_gray(&flipped, 16), img);
        assert_eq!(flipped[0], img[15]);
    }

    #[test]
    fn four_quarter_turns_are_the_identity() {
        let img: Vec<u8> = (0..1024).map(|i| (i % 251) as u8).collect();
        assert_eq!(rotate_gray(&img, 32, 4), img);
        assert_eq!(rotate_gray(&img, 32, 0), img);
    }

    #[test]
    fn one_quarter_turn_moves_the_top_row_to_the_right_column() {
        let mut img = vec![0u8; 32 * 32];
        for x in 0..32 {
            img[x] = 7;
        } // top row
        let rotated = rotate_gray(&img, 32, 1);
        for y in 0..32 {
            assert_eq!(rotated[y * 32 + 31], 7, "right column at row {y}");
        }
    }

    #[test]
    fn ssim_identical_images_is_one() {
        let img: Vec<u8> = (0..1024).map(|i| (i % 251) as u8).collect();
        let value = ssim(&img, &img, 32, 32);
        assert!((value - 1.0).abs() < 1e-5, "got {value}");
    }

    #[test]
    fn ssim_black_vs_white_is_near_zero() {
        let black = [0u8; 1024];
        let white = [255u8; 1024];
        assert!(ssim(&black, &white, 32, 32) < 0.01);
    }

    #[test]
    fn ssim_slight_change_stays_high() {
        let img: Vec<u8> = (0..1024).map(|i| (i % 251) as u8).collect();
        let mut modified = img.clone();
        for value in modified.iter_mut().take(8) {
            *value = value.saturating_add(3);
        }
        let value = ssim(&img, &modified, 32, 32);
        assert!(value > 0.9 && value < 1.0, "got {value}");
    }

    // ---- perceptual hash (ported from VDF PerceptualHashTests) ----

    fn xorshift_bytes(seed: u64) -> Vec<u8> {
        let mut state = seed | 1;
        (0..GRAY_LEN)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state & 0xFF) as u8
            })
            .collect()
    }

    fn blur(src: &[u8], radius: i32) -> Vec<u8> {
        let mut dst = vec![0u8; GRAY_LEN];
        for y in 0..32i32 {
            for x in 0..32i32 {
                let mut sum = 0i32;
                let mut cnt = 0i32;
                for dy in -radius..=radius {
                    for dx in -radius..=radius {
                        let yy = y + dy;
                        let xx = x + dx;
                        if !(0..32).contains(&yy) || !(0..32).contains(&xx) {
                            continue;
                        }
                        sum += src[(yy * 32 + xx) as usize] as i32;
                        cnt += 1;
                    }
                }
                dst[(y * 32 + x) as usize] = (sum / cnt) as u8;
            }
        }
        dst
    }

    #[test]
    fn phash_is_stable_for_flat_frames() {
        assert_eq!(phash(&[0u8; 1024]), phash(&[0u8; 1024]));
        assert_eq!(phash(&[0xFFu8; 1024]), phash(&[0xFFu8; 1024]));
    }

    #[test]
    fn phash_single_pixel_change_stays_similar() {
        let mut img = xorshift_bytes(42);
        let h1 = phash(&img);
        img[512] ^= 0x10;
        let h2 = phash(&img);
        let distance = (h1 ^ h2).count_ones();
        assert!(distance <= 10, "hamming {distance} too large for 1-pixel change");
    }

    #[test]
    fn phash_very_different_inputs_differ() {
        let textured = blur(&xorshift_bytes(7), 2);
        let inverse: Vec<u8> = textured.iter().map(|v| 255 - v).collect();
        let distance = (phash(&textured) ^ phash(&inverse)).count_ones();
        assert!(distance > 20, "hamming {distance} too small for inverted image");
    }

    #[test]
    #[should_panic]
    fn phash_wrong_length_panics() {
        phash(&[0u8; 512]);
    }

    /// Full N×N DCT reference (ported from the VDF test) that the production
    /// 8×8-only implementation must match within 2 bits.
    fn reference_full_dct(gray: &[u8]) -> u64 {
        const N: usize = 32;
        const K: usize = 8;
        let mut cos = [[0f32; N]; N];
        for (k, row) in cos.iter_mut().enumerate() {
            for (i, c) in row.iter_mut().enumerate() {
                *c = (((2 * i + 1) * k) as f64 * std::f64::consts::PI / (2.0 * N as f64)).cos()
                    as f32;
            }
        }
        let mut alpha = [0f32; N];
        alpha[0] = (1.0 / N as f32).sqrt();
        for a in alpha.iter_mut().skip(1) {
            *a = (2.0 / N as f32).sqrt();
        }

        let input: Vec<f32> = gray.iter().map(|&v| v as f32).collect();
        let mut temp = [0f32; N * N];
        for y in 0..N {
            for u in 0..N {
                let mut sum = 0f32;
                for x in 0..N {
                    sum += input[y * N + x] * cos[u][x];
                }
                temp[y * N + u] = alpha[u] * sum;
            }
        }
        let mut dct = [0f32; N * N];
        for u in 0..N {
            for v in 0..N {
                let mut sum = 0f32;
                for y in 0..N {
                    sum += temp[y * N + u] * cos[v][y];
                }
                dct[v * N + u] = alpha[v] * sum;
            }
        }
        let mut ac = [0f32; K * K];
        let mut idx = 0;
        for v in 1..=K {
            for u in 1..=K {
                ac[idx] = dct[v * N + u];
                idx += 1;
            }
        }
        let mut sorted = ac;
        sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let median = (sorted[31] + sorted[32]) * 0.5;
        let mut hash = 0u64;
        for (i, value) in ac.iter().enumerate() {
            if *value > median {
                hash |= 1u64 << i;
            }
        }
        hash
    }

    fn corpus() -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        for seed in 0..8u64 {
            let noise = xorshift_bytes(seed * 31 + 1);
            frames.push(blur(&noise, 2));
            frames.push(blur(&noise, 5));
            // Low contrast
            let base = (seed * 37 % 240) as i32;
            let lc: Vec<u8> = noise.iter().map(|v| (base + (v % 12) as i32).min(255) as u8).collect();
            frames.push(blur(&lc, 2));
            // Dark fade
            frames.push(blur(&noise, 3).iter().map(|v| v / 12).collect());
            // Gradient + noise
            let mut g = vec![0u8; GRAY_LEN];
            let ax = (seed as f64 % 8.0) - 4.0;
            let ay = ((seed * 3) as f64 % 8.0) - 4.0;
            for y in 0..32 {
                for x in 0..32 {
                    let v = 128.0 + ax * (x as f64 - 16.0) + ay * (y as f64 - 16.0)
                        + ((x * 7 + y * 13 + seed as usize) % 13) as f64
                        - 6.0;
                    g[y * 32 + x] = v.clamp(0.0, 255.0) as u8;
                }
            }
            frames.push(g);
        }
        frames
    }

    #[test]
    fn phash_matches_full_dct_reference_within_two_bits() {
        for (i, frame) in corpus().iter().enumerate() {
            let actual = phash(frame);
            let expected = reference_full_dct(frame);
            let distance = (actual ^ expected).count_ones();
            assert!(distance <= 2, "frame {i}: hamming {distance} exceeds 2-bit tolerance");
        }
    }

    // ---- 64-bit hash variants: aHash / dHash / wHash ----

    #[test]
    fn new_hashes_are_stable_and_length_checked() {
        let frame: Vec<u8> = (0..GRAY_LEN).map(|i| (i % 251) as u8).collect();
        for hash in [ahash, dhash, whash] {
            assert_eq!(hash(&frame), hash(&frame));
        }
    }

    #[test]
    fn flat_frame_has_zero_ahash() {
        // No block is above the mean when every pixel is equal.
        assert_eq!(ahash(&[128u8; GRAY_LEN]), 0);
    }

    #[test]
    fn horizontal_gradient_is_all_zero_for_dhash() {
        // dhash bit = left sample > right sample: a rising gradient never sets it.
        let mut frame = vec![0u8; GRAY_LEN];
        for y in 0..32 {
            for x in 0..32 {
                frame[y * 32 + x] = x as u8;
            }
        }
        assert_eq!(dhash(&frame), 0);
    }

    #[test]
    fn ahash_of_a_gradient_has_half_the_bits_set() {
        let mut frame = vec![0u8; GRAY_LEN];
        for y in 0..32 {
            for x in 0..32 {
                frame[y * 32 + x] = x as u8;
            }
        }
        // 8 columns of block means span 4..28: half are above the mean.
        assert_eq!(ahash(&frame).count_ones(), 32);
    }

    #[test]
    fn inverted_frame_differs_for_every_hash() {
        let frame: Vec<u8> = (0..GRAY_LEN).map(|i| ((i * 7) % 251) as u8).collect();
        let inverted: Vec<u8> = frame.iter().map(|v| 255 - v).collect();
        for hash in [ahash, dhash, whash] {
            assert!( (hash(&frame) ^ hash(&inverted)).count_ones() > 20 );
        }
    }

    #[test]
    #[should_panic]
    fn ahash_rejects_wrong_length() {
        ahash(&[0u8; 512]);
    }

    // ---- variable hash side / bit length ----

    #[test]
    fn hash_words_at_side_8_matches_the_u64_versions() {
        use crate::config::FingerprintKind;

        let frame: Vec<u8> = (0..GRAY_LEN).map(|i| ((i * 13) % 251) as u8).collect();
        assert_eq!(hash_words(&frame, FingerprintKind::AHash, 8), vec![ahash(&frame)]);
        assert_eq!(hash_words(&frame, FingerprintKind::DHash, 8), vec![dhash(&frame)]);
        assert_eq!(hash_words(&frame, FingerprintKind::WHash, 8), vec![whash(&frame)]);
    }

    #[test]
    fn bit_length_follows_the_side() {
        use crate::config::FingerprintKind;

        assert_eq!(bit_len(8), 64);
        assert_eq!(bit_len(16), 256);
        assert_eq!(bit_len(32), 1024);
        assert_eq!(hash_words(&[128u8; GRAY_LEN], FingerprintKind::AHash, 16).len(), 4);
    }

    #[test]
    fn downscale_averages_blocks() {
        let mut gray = vec![0u8; GRAY_LEN];
        for y in 0..4 {
            for x in 0..4 {
                gray[y * 32 + x] = 200; // one 4x4 block
            }
        }
        let small = downscale_gray(&gray, 32, 16);
        assert_eq!(small.len(), 256);
        // The 4x4 block covers a 2x2 area of output pixels: those average to
        // 200, the rest of the row is uncovered and averages to 0.
        assert_eq!(small[0], 200);
        assert_eq!(small[1], 200);
        assert_eq!(small[2], 0);
        assert_eq!(small[16], 200);
        assert_eq!(small[18], 0);
    }

    #[test]
    fn default_hash_side_reproduces_the_64_bit_hashes() {
        use crate::config::{Config, FingerprintKind};

        let frame: Vec<u8> = (0..GRAY_LEN).map(|i| ((i * 7 + 3) % 251) as u8).collect();
        let side = Config::default().effective_hash_side();
        assert_eq!(side, 8);
        assert_eq!(hash_words(&frame, FingerprintKind::AHash, side), vec![ahash(&frame)]);
        assert_eq!(hash_words(&frame, FingerprintKind::DHash, side), vec![dhash(&frame)]);
        assert_eq!(hash_words(&frame, FingerprintKind::WHash, side), vec![whash(&frame)]);
    }

    // ---- downscale filter selection ----

    #[test]
    fn scale_filters_agree_on_flat_blocks_and_differ_on_gradients() {
        // 4x4 horizontal gradient, downscaled to 2x2 (factor 2).
        let gradient: Vec<u8> = (0..16).map(|i| (i % 4) as u8 * 60).collect();
        let boxed = downscale_gray_with(&gradient, 4, 2, ScaleFilter::Box);
        let nearest = downscale_gray_with(&gradient, 4, 2, ScaleFilter::Nearest);
        let triangle = downscale_gray_with(&gradient, 4, 2, ScaleFilter::Triangle);
        // Box averages each 2x2 block; Nearest takes its centre pixel.
        assert_eq!(boxed, vec![30, 150, 30, 150]);
        assert_eq!(nearest, vec![60, 180, 60, 180]);
        // With factor 2 a tent is the block average, so it equals Box here; the
        // factor-3 test below separates them.
        assert_eq!(triangle, boxed);
        // The default path is exactly the old function.
        assert_eq!(downscale_gray(&gradient, 4, 2), boxed);

        // 6x6 -> 2x2 (factor 3): tent weights the centre more than a flat average.
        let spiky: Vec<u8> = (0..36).map(|i| if i % 3 == 1 { 255 } else { 0 }).collect();
        assert_ne!(
            downscale_gray_with(&spiky, 6, 2, ScaleFilter::Triangle),
            downscale_gray_with(&spiky, 6, 2, ScaleFilter::Box)
        );
    }

    #[test]
    fn hash_side_eight_is_a_64_bit_hash() {
        assert_eq!(bit_len(8), 64);
    }

    // ---- uniform-border crop ----

    fn bars(side: usize, border: usize) -> Vec<u8> {
        let mut frame = vec![0u8; side * side];
        for y in border..side - border {
            for x in border..side - border {
                frame[y * side + x] = 200;
            }
        }
        frame
    }

    #[test]
    fn uniform_borders_are_cropped_but_never_below_half() {
        assert_eq!(crop_uniform_borders(&bars(32, 4), 32, 8), (4, 4, 24, 24));
        // A featureless frame crops at most side/4 per edge, keeping half the side.
        let solid = vec![0u8; 32 * 32];
        let (_, _, width, height) = crop_uniform_borders(&solid, 32, 8);
        assert_eq!((width, height), (16, 16));
    }

    #[test]
    fn cropped_region_resamples_back_to_the_inner_pattern() {
        // An 8x8 pattern scaled 2x inside 8-pixel uniform borders.
        let inner: Vec<u8> = (0..64).map(|i| (i * 7 % 251) as u8).collect();
        let mut framed = vec![0u8; 32 * 32];
        for y in 0..8 {
            for x in 0..8 {
                for dy in 0..2 {
                    for dx in 0..2 {
                        framed[(8 + y * 2 + dy) * 32 + 8 + x * 2 + dx] = inner[y * 8 + x];
                    }
                }
            }
        }
        let rect = crop_uniform_borders(&framed, 32, 8);
        assert_eq!(rect, (8, 8, 16, 16));
        assert_eq!(resize_region_nearest(&framed, 32, rect, 8), inner);
    }
}
