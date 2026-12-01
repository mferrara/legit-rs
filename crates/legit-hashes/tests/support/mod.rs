//! What the tests share: a seeded generator, procedural images, and deliberately naive second
//! implementations of the definitions to check the crate's against.

use std::f64::consts::PI;

/// SplitMix64, the generator `tools/hash-ref/capture.py` uses: fully specified and seeded.
#[derive(Debug, Clone)]
pub struct Rng(u64);

impl Rng {
    pub const fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// The top byte of the next number, as the capture script's noise takes it.
    pub fn next_u8(&mut self) -> u8 {
        (self.next_u64() >> 56) as u8
    }

    /// A number in `0..bound`.
    pub fn below(&mut self, bound: u64) -> u64 {
        self.next_u64() % bound
    }

    pub fn bytes(&mut self, len: usize) -> Vec<u8> {
        (0..len).map(|_| self.next_u8()).collect()
    }
}

/// A luma image from a formula of `(x, y)`.
pub fn luma(width: u32, height: u32, formula: impl Fn(u32, u32) -> u8) -> Vec<u8> {
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| formula(x, y))
        .collect()
}

/// A smooth, photo-like RGB image: a few seeded colour waves and blobs over a gradient, with a
/// little noise. It uses `f64::sin` and `exp`, whose last bit can differ between platforms, so
/// it serves distance bounds, never exact hashes.
#[cfg(feature = "image")]
pub fn scene(width: u32, height: u32, seed: u64) -> Vec<u8> {
    let mut rng = Rng::new(seed);
    let mut unit = || rng.next_u64() as f64 / u64::MAX as f64;
    let waves: Vec<[f64; 5]> = (0..4)
        .map(|_| [unit() * 0.08, unit() * 0.08, unit() * 6.3, unit() * 60.0, unit() * 3.0])
        .collect();
    let blobs: Vec<[f64; 4]> = (0..5)
        .map(|_| {
            [
                unit() * 256.0,
                unit() * 256.0,
                15.0 + unit() * 50.0,
                unit() * 200.0 - 100.0,
            ]
        })
        .collect();
    let mut grain = Rng::new(seed ^ 0x5eed);
    let mut rgb = Vec::with_capacity(width as usize * height as usize * 3);
    for y in 0..height {
        for x in 0..width {
            let (fx, fy) = (f64::from(x), f64::from(y));
            let mut channels = [60.0 + fx * 0.3, 90.0 + fy * 0.4, 120.0 + (fx + fy) * 0.1];
            for [kx, ky, phase, amplitude, tint] in &waves {
                let wave = amplitude * (kx * fx + ky * fy + phase).sin();
                for (index, channel) in channels.iter_mut().enumerate() {
                    *channel += wave * (1.0 + (tint + index as f64).sin()) / 2.0;
                }
            }
            for [cx, cy, radius, strength] in &blobs {
                let distance = ((fx - cx).powi(2) + (fy - cy).powi(2)) / (radius * radius);
                for channel in &mut channels {
                    *channel += strength * (-distance).exp();
                }
            }
            for channel in channels {
                let noisy = channel + f64::from(grain.next_u8() % 9) - 4.0;
                rgb.push(noisy.clamp(0.0, 255.0) as u8);
            }
        }
    }
    rgb
}

/// The v1 downscale computed the slow way: split every source pixel into `target width` ×
/// `target height` unit squares, then average the `source width` × `source height` units under
/// each target pixel, rounding half up.
pub fn naive_downscale(pixels: &[u8], width: u32, height: u32, target_width: u32, target_height: u32) -> Vec<u8> {
    let (sw, sh, dw, dh) = (
        width as usize,
        height as usize,
        target_width as usize,
        target_height as usize,
    );
    let total = (sw * sh) as u64;
    let mut out = Vec::with_capacity(dw * dh);
    for row in 0..dh {
        for column in 0..dw {
            let mut sum = 0_u64;
            for unit_y in row * sh..(row + 1) * sh {
                for unit_x in column * sw..(column + 1) * sw {
                    sum += u64::from(pixels[unit_y / dh * sw + unit_x / dw]);
                }
            }
            out.push(((sum + total / 2) / total) as u8);
        }
    }
    out
}

/// The 8×8 lowest frequencies of the unnormalised 2-D DCT-II of a 32×32 image, as the textbook
/// double sum with `f64::cos`, row by row.
pub fn naive_dct(pixels: &[u8]) -> Vec<f64> {
    let basis = |k: usize, n: usize| (PI * k as f64 * (2 * n + 1) as f64 / 64.0).cos();
    let mut coefficients = Vec::with_capacity(64);
    for u in 0..8 {
        for v in 0..8 {
            let mut sum = 0.0;
            for row in 0..32 {
                for column in 0..32 {
                    sum += f64::from(pixels[row * 32 + column]) * basis(u, row) * basis(v, column);
                }
            }
            coefficients.push(4.0 * sum);
        }
    }
    coefficients
}

/// The bits of `values` above their median, the mean of the two middle values, found by sorting.
pub fn naive_median_bits(values: &[f64]) -> u64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).expect("the coefficients are finite"));
    let middle = sorted.len() / 2;
    let median = (sorted[middle - 1] + sorted[middle]) / 2.0;
    values
        .iter()
        .fold(0, |bits, &value| bits << 1 | u64::from(value > median))
}

/// Decode hex into bytes.
pub fn unhex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("the fixture holds hex"))
        .collect()
}
