//! What the tests share: a seeded generator, procedural images, and deliberately naive second
//! implementations of the definitions to check the crate's against.

use std::f64::consts::PI;

use legit_hashes::{
    MinHashLegacyV1, MinHashV1, Signature, SignatureAlgorithm, minhash_legacy_v1, minhash_legacy_v1_shingles,
    minhash_v1, minhash_v1_shingles,
};
use sha1::{Digest, Sha1};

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

/// Encode bytes as lower-case hex.
pub fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    bytes
        .iter()
        .flat_map(|&byte| [DIGITS[usize::from(byte >> 4)], DIGITS[usize::from(byte & 0x0f)]])
        .map(char::from)
        .collect()
}

/// Decode hex into bytes.
pub fn unhex(hex: &str) -> Vec<u8> {
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("the fixture holds hex"))
        .collect()
}

/// A generator of RGBA buffers, as `tools/hash-ref/capture_pdq_blockhash.py` defines them and
/// `fixtures/README.md` describes them. Integer formulas only, so they're the same everywhere.
#[derive(Debug, Clone)]
pub enum Generator {
    Flat([u8; 4]),
    Gradient,
    GreyGradient,
    Noise(u64),
    NoiseAlpha(u64),
    GreyNoise(u64),
    Checker(u32),
    Rings(i64, i64),
    Hole(u64, [u32; 4]),
    Fade,
    Split,
}

impl Generator {
    /// The generator a fixture entry names.
    pub fn from_json(spec: &serde_json::Value) -> Self {
        let number = |key: &str| spec[key].as_u64().expect("the generator's parameters are numbers");
        let list = |key: &str| -> Vec<u64> {
            spec[key]
                .as_array()
                .expect("the parameter is a list")
                .iter()
                .map(|value| value.as_u64().expect("the list holds numbers"))
                .collect()
        };
        match spec["kind"].as_str().expect("a generator has a kind") {
            "flat" => {
                let rgba = list("rgba");
                Self::Flat(std::array::from_fn(|i| rgba[i] as u8))
            }
            "gradient" => Self::Gradient,
            "grey-gradient" => Self::GreyGradient,
            "noise" => Self::Noise(number("seed")),
            "noise-alpha" => Self::NoiseAlpha(number("seed")),
            "grey-noise" => Self::GreyNoise(number("seed")),
            "checker" => Self::Checker(number("cell") as u32),
            "rings" => Self::Rings(number("cx") as i64, number("cy") as i64),
            "hole" => {
                let rect = list("rect");
                Self::Hole(number("seed"), std::array::from_fn(|i| rect[i] as u32))
            }
            "fade" => Self::Fade,
            "split" => Self::Split,
            other => panic!("no generator `{other}`"),
        }
    }

    /// The `width` × `height` buffer, four bytes a pixel, row by row from the top left.
    pub fn rgba(&self, width: u32, height: u32) -> Vec<u8> {
        let mut rng = Rng::new(match self {
            Self::Noise(seed) | Self::NoiseAlpha(seed) | Self::GreyNoise(seed) | Self::Hole(seed, _) => *seed,
            _ => 0,
        });
        let (w1, h1, wh2) = ((width - 1).max(1), (height - 1).max(1), (width + height - 2).max(1));
        let mut out = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                let pixel = match *self {
                    Self::Flat(rgba) => rgba,
                    Self::Gradient => [
                        (255 * x / w1) as u8,
                        (255 * y / h1) as u8,
                        (255 * (x + y) / wh2) as u8,
                        255,
                    ],
                    Self::GreyGradient => {
                        let v = (255 * (x + 2 * y) / (width - 1 + 2 * (height - 1)).max(1)) as u8;
                        [v, v, v, 255]
                    }
                    Self::Noise(_) => [rng.next_u8(), rng.next_u8(), rng.next_u8(), 255],
                    Self::NoiseAlpha(_) => [rng.next_u8(), rng.next_u8(), rng.next_u8(), rng.next_u8()],
                    Self::GreyNoise(_) => {
                        let v = rng.next_u8();
                        [v, v, v, 255]
                    }
                    Self::Checker(cell) => {
                        let v: u8 = if (x / cell + y / cell) % 2 == 1 { 230 } else { 20 };
                        [v, 250 - v, v / 2, 255]
                    }
                    Self::Rings(cx, cy) => {
                        let d = (i64::from(x) - cx).pow(2) + (i64::from(y) - cy).pow(2);
                        [(d % 256) as u8, (d / 3 % 256) as u8, (x * y % 256) as u8, 255]
                    }
                    Self::Hole(_, [x0, y0, x1, y1]) => {
                        let inside = (x0..x1).contains(&x) && (y0..y1).contains(&y);
                        [
                            rng.next_u8(),
                            rng.next_u8(),
                            rng.next_u8(),
                            if inside { 0 } else { 255 },
                        ]
                    }
                    Self::Fade => [
                        (255 * x / w1) as u8,
                        (255 * y / h1) as u8,
                        (255 * (x + y) / wh2) as u8,
                        (255 * x / w1) as u8,
                    ],
                    Self::Split => {
                        if x < width / 2 {
                            [0, 0, 0, 255]
                        } else {
                            [255, 255, 255, 255]
                        }
                    }
                };
                out.extend_from_slice(&pixel);
            }
        }
        out
    }
}

/// FNV-1a, 64 bits, as the capture script records it for each generated buffer.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The features of a MinHash reference entry, as `tools/hash-ref/capture_minhash.py` defines them and
/// `fixtures/README.md` describes them.
pub fn minhash_features(spec: &serde_json::Value) -> Vec<Vec<u8>> {
    let number = |key: &str| spec[key].as_u64().expect("the parameter is a number");
    let lengths = || -> Vec<usize> {
        spec["lengths"]
            .as_array()
            .expect("the lengths are a list")
            .iter()
            .map(|length| length.as_u64().expect("a length is a number") as usize)
            .collect()
    };
    match spec["kind"].as_str().expect("a feature set has a kind") {
        "literal" => spec["hex"]
            .as_array()
            .expect("the features are a list")
            .iter()
            .map(|feature| unhex(feature.as_str().expect("a feature is hex")))
            .collect(),
        "text" => {
            let text = spec["text"].as_str().expect("the text is a string");
            match spec["tokeniser"].as_str().expect("a text has a tokeniser") {
                "words-v1" => naive_words(text),
                "shingles-v1" => naive_shingles(text, number("size") as usize),
                other => panic!("no tokeniser `{other}`"),
            }
        }
        "runs" => lengths()
            .into_iter()
            .map(|length| vec![number("byte") as u8; length])
            .collect(),
        "cycle" => lengths()
            .into_iter()
            .map(|length| (0..length).map(|i| (i % 256) as u8).collect())
            .collect(),
        "random" => {
            let mut rng = Rng::new(number("seed"));
            let (min_len, max_len) = (number("min_len"), number("max_len"));
            (0..number("count"))
                .map(|_| random_feature(&mut rng, min_len, max_len))
                .collect()
        }
        "pool" => {
            let mut rng = Rng::new(number("seed"));
            let pool: Vec<Vec<u8>> = (0..number("pool")).map(|_| random_feature(&mut rng, 1, 8)).collect();
            (0..number("count"))
                .map(|_| pool[rng.below(number("pool")) as usize].clone())
                .collect()
        }
        "numbered" => (number("start")..number("start") + number("count"))
            .map(|n| n.to_string().into_bytes())
            .collect(),
        other => panic!("no feature set kind `{other}`"),
    }
}

/// The `words-v1` words of `text`, as the capture script splits them: runs of characters that are
/// neither ASCII whitespace nor ASCII punctuation, ASCII letters lower-cased.
fn naive_words(text: &str) -> Vec<Vec<u8>> {
    text.split(|c: char| c.is_ascii_whitespace() || c.is_ascii_punctuation())
        .filter(|word| !word.is_empty())
        .map(|word| word.to_ascii_lowercase().into_bytes())
        .collect()
}

/// The `shingles-v1` shingles of `text`, as the capture script cuts them: every window of `size`
/// characters, or the whole text when it's shorter.
fn naive_shingles(text: &str, size: usize) -> Vec<Vec<u8>> {
    let chars: Vec<char> = text.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    chars
        .windows(size.min(chars.len()))
        .map(|window| window.iter().collect::<String>().into_bytes())
        .collect()
}

/// A feature of `min_len..=max_len` SplitMix64 bytes, its length drawn first.
pub fn random_feature(rng: &mut Rng, min_len: u64, max_len: u64) -> Vec<u8> {
    let length = min_len + rng.below(max_len - min_len + 1);
    rng.bytes(length as usize)
}

/// FNV-1a over each feature's length, four bytes big-endian, then its bytes, as the capture script
/// records it for each feature set.
pub fn fnv1a64_features(features: &[Vec<u8>]) -> u64 {
    let stream: Vec<u8> = features
        .iter()
        .flat_map(|feature| {
            let length = u32::try_from(feature.len()).expect("a feature is under 4 GiB");
            length.to_be_bytes().into_iter().chain(feature.iter().copied())
        })
        .collect();
    fnv1a64(&stream)
}

/// One of the two MinHash definitions, for the tests that run for both.
pub struct MinHash {
    pub algorithm: SignatureAlgorithm,
    /// The one-call function, such as `minhash_v1`.
    sign: fn(&[Vec<u8>]) -> Signature,
    /// The accumulator, such as `MinHashV1`, fed a feature at a time.
    accumulate: fn(&[Vec<u8>]) -> Signature,
    /// The shingle convenience, such as `minhash_v1_shingles`.
    pub shingles: fn(&str, usize) -> legit_hashes::Result<Signature>,
}

impl MinHash {
    /// The signature of `features` from the one-call function.
    pub fn of<F: AsRef<[u8]>>(&self, features: impl IntoIterator<Item = F>) -> Signature {
        (self.sign)(&owned(features))
    }

    /// The signature of `features` from the accumulator, one feature at a time.
    pub fn one_at_a_time<F: AsRef<[u8]>>(&self, features: impl IntoIterator<Item = F>) -> Signature {
        (self.accumulate)(&owned(features))
    }

    /// The signature of the empty set.
    pub fn empty(&self) -> Signature {
        self.of::<&[u8]>([])
    }

    /// The definition's reference file, which `tools/hash-ref/capture_minhash.py` wrote from
    /// datasketch 2.0.0.
    pub fn reference(&self) -> serde_json::Value {
        let text = match self.algorithm {
            SignatureAlgorithm::MinHashV1 => include_str!("../fixtures/minhash-affine32.json"),
            SignatureAlgorithm::MinHashLegacyV1 => include_str!("../fixtures/minhash-legacy.json"),
            other => panic!("no reference for `{other}`"),
        };
        serde_json::from_str(text).expect("the reference file is JSON")
    }

    /// The 128 permutations `(a, b)` the reference recorded from datasketch.
    pub fn permutations(&self) -> Vec<(u64, u64)> {
        let parse = |value: &serde_json::Value| {
            u64::from_str_radix(value.as_str().expect("a parameter is hex"), 16).expect("a parameter fits 64 bits")
        };
        self.reference()["permutations"]
            .as_array()
            .expect("the reference has permutations")
            .iter()
            .map(|pair| (parse(&pair[0]), parse(&pair[1])))
            .collect()
    }

    /// The definition written out again from its docs, in 128-bit arithmetic, with the permutations
    /// the reference recorded from datasketch rather than the crate's own table.
    pub fn naive(&self, features: &[&[u8]]) -> Vec<u32> {
        let permutations = self.permutations();
        let mut values = vec![u32::MAX; 128];
        for feature in features {
            let digest = Sha1::digest(feature);
            let h = u128::from(u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]]));
            for (value, &(a, b)) in values.iter_mut().zip(&permutations) {
                let (a, b) = (u128::from(a), u128::from(b));
                let permuted = match self.algorithm {
                    SignatureAlgorithm::MinHashV1 => (a * naive_fmix32(h) + b) % (1 << 32),
                    SignatureAlgorithm::MinHashLegacyV1 => (a * h + b) % (1 << 64) % ((1 << 61) - 1) % (1 << 32),
                    other => panic!("no naive `{other}`"),
                };
                *value = (*value).min(permuted as u32);
            }
        }
        values
    }
}

/// Both MinHash definitions: `minhash-v1`, datasketch's `affine32`, and `minhash-legacy-v1`.
pub const MINHASHES: [MinHash; 2] = [
    MinHash {
        algorithm: SignatureAlgorithm::MinHashV1,
        sign: sign_v1,
        accumulate: accumulate_v1,
        shingles: minhash_v1_shingles,
    },
    MinHash {
        algorithm: SignatureAlgorithm::MinHashLegacyV1,
        sign: sign_legacy_v1,
        accumulate: accumulate_legacy_v1,
        shingles: minhash_legacy_v1_shingles,
    },
];

fn owned<F: AsRef<[u8]>>(features: impl IntoIterator<Item = F>) -> Vec<Vec<u8>> {
    features.into_iter().map(|feature| feature.as_ref().to_vec()).collect()
}

fn sign_v1(features: &[Vec<u8>]) -> Signature {
    minhash_v1(features)
}

fn sign_legacy_v1(features: &[Vec<u8>]) -> Signature {
    minhash_legacy_v1(features)
}

fn accumulate_v1(features: &[Vec<u8>]) -> Signature {
    let mut signature = MinHashV1::new();
    for feature in features {
        signature.add(feature);
    }
    signature.finish()
}

fn accumulate_legacy_v1(features: &[Vec<u8>]) -> Signature {
    let mut signature = MinHashLegacyV1::new();
    for feature in features {
        signature.add(feature);
    }
    signature.finish()
}

/// MurmurHash3's 32-bit finalizer, as `minhash-v1`'s docs give it, in 128-bit arithmetic.
pub fn naive_fmix32(mut h: u128) -> u128 {
    h ^= h >> 16;
    h = h * 0x85eb_ca6b % (1 << 32);
    h ^= h >> 13;
    h = h * 0xc2b2_ae35 % (1 << 32);
    h ^ (h >> 16)
}

/// The feature sets of the MinHash references, `minhash-legacy.json`'s, which
/// `minhash-affine32.json` names in the same order.
pub fn minhash_sets() -> Vec<serde_json::Value> {
    MINHASHES[1].reference()["entries"]
        .as_array()
        .expect("the reference has entries")
        .clone()
}
/// The GIF writer, for the `gif` feature's tests.
#[cfg(feature = "gif")]
pub mod gif;
