//! Tier C: hashes of encoded files and edited images and texts.
//!
//! The bounds here are regression guards, not accuracy claims: they were set from the distances
//! measured on these procedural images and texts, with headroom, and say nothing about how well
//! a threshold separates real near-duplicates. Thresholds depend on the data and must be measured
//! on it.

use std::collections::BTreeMap;

use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::imageops::{self, FilterType};
use image::{ExtendedColorType, ImageEncoder, RgbImage};
use legit_hashes::{
    Algorithm, DECODE_MAX_DIMENSION, DECODE_MAX_INPUT, Error, Hash, LumaBuf, decode_luma_v1, simhash_v1, words_v1,
};

use crate::support::{Rng, scene};

const SIDE: u32 = 256;
const SEEDS: [u64; 5] = [1, 2, 3, 4, 5];
const IMAGE_ALGORITHMS: [Algorithm; 3] = [Algorithm::AverageV1, Algorithm::DifferenceV1, Algorithm::PerceptualV1];

// The bounds, for average, difference and perceptual. `measure` prints the distances they were
// set from; with `image` 0.25.10 those were, at most: a quality 85 JPEG 0, 0 and 2; the smaller
// copy 0, 0 and 0; the brighter copy 1, 1 and 4. Unrelated scenes were at least 11, 20 and 26
// apart. One changed word moved the prose 1 bit, and a random text at most 5...

/// The largest distance a quality 85 JPEG copy may be from the original.
const JPEG_BOUND: [u32; 3] = [4, 4, 6];
/// The largest distance a copy with about half the area may be from the original.
const RESIZE_BOUND: [u32; 3] = [4, 4, 6];
/// The largest distance a copy 24 levels brighter may be from the original.
const BRIGHTER_BOUND: [u32; 3] = [4, 4, 8];
/// The smallest distance between two unrelated scenes.
const UNRELATED_BOUND: [u32; 3] = [6, 12, 14];
/// The largest distance one changed word may move the hash of [`TEXT`].
const ONE_WORD_BOUND: u32 = 6;
/// The largest distance one changed word may move the hash of a random 200-word text.
const RANDOM_ONE_WORD_BOUND: u32 = 10;

fn png(width: u32, height: u32, pixels: &[u8], color: ExtendedColorType) -> Vec<u8> {
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(pixels, width, height, color)
        .expect("the test image encodes");
    bytes
}

fn jpeg(width: u32, height: u32, rgb: &[u8], quality: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, quality)
        .write_image(rgb, width, height, ExtendedColorType::Rgb8)
        .expect("the test image encodes");
    bytes
}

fn hash_rgb(algorithm: Algorithm, width: u32, height: u32, rgb: &[u8]) -> legit_hashes::Result<Hash> {
    algorithm.hash_luma(LumaBuf::from_rgb8_v1(width, height, rgb)?.view())
}

/// The distance from each scene's hash to the hash of its edited copy, for one algorithm.
fn edited_distances(
    algorithm: Algorithm,
    edit: impl Fn(&[u8]) -> legit_hashes::Result<Hash>,
) -> legit_hashes::Result<Vec<u32>> {
    SEEDS
        .iter()
        .map(|&seed| {
            let rgb = scene(SIDE, SIDE, seed);
            hash_rgb(algorithm, SIDE, SIDE, &rgb)?.distance(&edit(&rgb)?)
        })
        .collect()
}

fn jpeg_distances(algorithm: Algorithm) -> legit_hashes::Result<Vec<u32>> {
    edited_distances(algorithm, |rgb| algorithm.hash_encoded(&jpeg(SIDE, SIDE, rgb, 85)))
}

/// 181 * 181 is about half of 256 * 256, resized with another library's filter.
fn resize_distances(algorithm: Algorithm) -> legit_hashes::Result<Vec<u32>> {
    edited_distances(algorithm, |rgb| {
        let image = RgbImage::from_raw(SIDE, SIDE, rgb.to_vec()).expect("the buffer fits");
        let smaller = imageops::resize(&image, 181, 181, FilterType::Triangle);
        hash_rgb(algorithm, 181, 181, smaller.as_raw())
    })
}

fn brighter_distances(algorithm: Algorithm) -> legit_hashes::Result<Vec<u32>> {
    edited_distances(algorithm, |rgb| {
        let brighter: Vec<u8> = rgb.iter().map(|&value| value.saturating_add(24)).collect();
        hash_rgb(algorithm, SIDE, SIDE, &brighter)
    })
}

/// The distance between the hashes of each pair of different scenes.
fn unrelated_distances(algorithm: Algorithm) -> legit_hashes::Result<Vec<u32>> {
    let hashes = SEEDS
        .iter()
        .map(|&seed| hash_rgb(algorithm, SIDE, SIDE, &scene(SIDE, SIDE, seed)))
        .collect::<legit_hashes::Result<Vec<_>>>()?;
    let mut distances = Vec::new();
    for (i, a) in hashes.iter().enumerate() {
        for b in &hashes[i + 1..] {
            distances.push(a.distance(b)?);
        }
    }
    Ok(distances)
}

#[test]
fn a_png_round_trip_gives_the_same_hash_as_the_raw_pixels() -> legit_hashes::Result<()> {
    for seed in SEEDS {
        let rgb = scene(SIDE, SIDE, seed);
        let file = png(SIDE, SIDE, &rgb, ExtendedColorType::Rgb8);
        for algorithm in IMAGE_ALGORITHMS {
            assert_eq!(algorithm.hash_encoded(&file)?, hash_rgb(algorithm, SIDE, SIDE, &rgb)?);
        }
    }
    Ok(())
}

#[test]
fn greyscale_and_rgba_files_decode_to_the_expected_luma() -> legit_hashes::Result<()> {
    let rgb = scene(64, 48, 9);
    let luma = LumaBuf::from_rgb8_v1(64, 48, &rgb)?;

    let grey = png(64, 48, luma.pixels(), ExtendedColorType::L8);
    assert_eq!(decode_luma_v1(&grey)?, luma, "an 8-bit greyscale file keeps its values");

    let (pixels, _) = rgb.as_chunks::<3>();
    let rgba: Vec<u8> = pixels
        .iter()
        .enumerate()
        .flat_map(|(i, &[red, green, blue])| [red, green, blue, (i % 256) as u8])
        .collect();
    let rgba = png(64, 48, &rgba, ExtendedColorType::Rgba8);
    assert_eq!(decode_luma_v1(&rgba)?, luma, "alpha is ignored");
    Ok(())
}

#[test]
fn a_quality_85_jpeg_stays_close() -> legit_hashes::Result<()> {
    for (algorithm, bound) in IMAGE_ALGORITHMS.into_iter().zip(JPEG_BOUND) {
        let distances = jpeg_distances(algorithm)?;
        assert!(distances.iter().all(|&d| d <= bound), "{algorithm}: {distances:?}");
    }
    Ok(())
}

#[test]
fn halving_the_area_stays_close() -> legit_hashes::Result<()> {
    for (algorithm, bound) in IMAGE_ALGORITHMS.into_iter().zip(RESIZE_BOUND) {
        let distances = resize_distances(algorithm)?;
        assert!(distances.iter().all(|&d| d <= bound), "{algorithm}: {distances:?}");
    }
    Ok(())
}

#[test]
fn a_brightness_shift_stays_close() -> legit_hashes::Result<()> {
    for (algorithm, bound) in IMAGE_ALGORITHMS.into_iter().zip(BRIGHTER_BOUND) {
        let distances = brighter_distances(algorithm)?;
        assert!(distances.iter().all(|&d| d <= bound), "{algorithm}: {distances:?}");
    }
    Ok(())
}

#[test]
fn unrelated_images_stay_apart() -> legit_hashes::Result<()> {
    for (algorithm, bound) in IMAGE_ALGORITHMS.into_iter().zip(UNRELATED_BOUND) {
        let distances = unrelated_distances(algorithm)?;
        assert!(distances.iter().all(|&d| d >= bound), "{algorithm}: {distances:?}");
    }
    Ok(())
}

#[test]
fn files_that_dont_decode_are_errors() {
    assert!(matches!(decode_luma_v1(b"not an image"), Err(Error::Decode(_))));
    assert!(matches!(decode_luma_v1(&[]), Err(Error::Decode(_))));

    let file = png(8, 8, &[0; 64 * 3], ExtendedColorType::Rgb8);
    assert!(matches!(decode_luma_v1(&file[..file.len() / 2]), Err(Error::Decode(_))));

    // GIF isn't a format the crate decodes...
    assert!(matches!(
        decode_luma_v1(b"GIF89a\x01\x00\x01\x00\x00\x00\x00;"),
        Err(Error::Decode(_))
    ));

    assert_eq!(
        Algorithm::SimHashV1.hash_encoded(&file),
        Err(Error::NotAnImageAlgorithm(Algorithm::SimHashV1))
    );
}

#[test]
fn files_over_the_decoder_limits_are_errors() -> legit_hashes::Result<()> {
    let wide = DECODE_MAX_DIMENSION + 1;
    let file = png(wide, 1, &vec![0; wide as usize], ExtendedColorType::L8);
    let error = decode_luma_v1(&file).unwrap_err();
    assert!(matches!(error, Error::Decode(_)), "{error}");

    let edge = png(
        DECODE_MAX_DIMENSION,
        1,
        &vec![0; DECODE_MAX_DIMENSION as usize],
        ExtendedColorType::L8,
    );
    assert_eq!(decode_luma_v1(&edge)?.width(), DECODE_MAX_DIMENSION);
    Ok(())
}

#[test]
fn a_padded_file_over_the_input_limit_is_refused_before_decoding() -> legit_hashes::Result<()> {
    let rgb = scene(16, 16, 8);
    let small = jpeg(16, 16, &rgb, 85);
    let expected = decode_luma_v1(&small)?;

    // The JPEG decoder copies its whole input first, so trailing padding alone must be refused...
    let mut padded = small;
    padded.resize(DECODE_MAX_INPUT, 0);
    assert_eq!(decode_luma_v1(&padded)?, expected, "a file at the limit still decodes");

    padded.push(0);
    let error = decode_luma_v1(&padded).unwrap_err();
    assert_eq!(
        error,
        Error::Decode(format!(
            "the file is `{}` bytes; at most `{DECODE_MAX_INPUT}` are read",
            DECODE_MAX_INPUT + 1
        ))
    );
    assert!(matches!(
        Algorithm::AverageV1.hash_encoded(&padded),
        Err(Error::Decode(_))
    ));
    Ok(())
}

/// About 200 words of plain prose, written for this test.
const TEXT: &str = "The harbour wakes before the town does. Long before the first bus leaves the depot, the \
    fishing boats are already sliding past the breakwater, their lamps swinging in the dark like slow \
    lanterns. On the quay a woman in a yellow coat counts crates of ice, writing each number on a board \
    with a stub of chalk. A dog follows the gulls along the wall and never catches one. By six the bakery \
    has opened its shutters, and the smell of bread drifts down to the water, where it mixes with diesel \
    and salt. The ferry to the islands sounds its horn twice, which means the sea is calm enough to cross. \
    Children arrive with satchels and stop to watch the crane lift a broken engine from a trawler. An old \
    man repairs nets on an upturned barrel, his hands moving faster than his eyes. When the sun finally \
    clears the hill, the whole bay turns the colour of copper for a minute or two, and then it is simply \
    morning. Nobody remarks on it. They have seen it every day, and they will see it again tomorrow, \
    unless the fog comes in from the west and hides everything until noon.";

fn words_hash(text: &str) -> Hash {
    simhash_v1(words_v1(text).map(|word| (word, 1)))
}

/// A text of `count` words drawn from a vocabulary of made-up words.
fn random_text(rng: &mut Rng, count: usize) -> String {
    (0..count)
        .map(|_| format!("w{}", rng.below(5_000)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// The distance after changing one word of [`TEXT`].
fn one_word_distance() -> legit_hashes::Result<u32> {
    words_hash(TEXT).distance(&words_hash(&TEXT.replace("yellow", "green")))
}

/// The distances after changing one word in each of 200 random texts of 200 words.
fn random_one_word_distances() -> legit_hashes::Result<Vec<u32>> {
    let mut rng = Rng::new(20);
    (0..200)
        .map(|_| {
            let text = random_text(&mut rng, 200);
            let mut words: Vec<&str> = text.split(' ').collect();
            let replacement = format!("x{}", rng.below(5_000));
            words[rng.below(200) as usize] = &replacement;
            words_hash(&text).distance(&words_hash(&words.join(" ")))
        })
        .collect()
}

#[test]
fn identical_text_is_distance_zero() -> legit_hashes::Result<()> {
    assert!(words_v1(TEXT).count() >= 190);
    assert_eq!(
        words_hash(TEXT).distance(&words_hash(&TEXT.chars().collect::<String>()))?,
        0
    );
    Ok(())
}

#[test]
fn changing_one_word_of_two_hundred_stays_small() -> legit_hashes::Result<()> {
    assert!(one_word_distance()? <= ONE_WORD_BOUND);
    assert!(random_one_word_distances()?.iter().all(|&d| d <= RANDOM_ONE_WORD_BOUND));
    Ok(())
}

#[test]
fn unrelated_texts_sit_near_half_the_bits() -> legit_hashes::Result<()> {
    let mut rng = Rng::new(21);
    let mut total = 0;
    for _ in 0..200 {
        let distance = words_hash(&random_text(&mut rng, 200)).distance(&words_hash(&random_text(&mut rng, 200)))?;
        // 64 fair coin flips: 32 ± 4, so 12 to 52 is five standard deviations...
        assert!((12..=52).contains(&distance), "{distance}");
        total += distance;
    }
    let mean = f64::from(total) / 200.0;
    assert!((30.0..=34.0).contains(&mean), "{mean}");
    Ok(())
}

#[test]
fn scaling_every_weight_changes_nothing() {
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    for word in words_v1(TEXT) {
        *counts.entry(word).or_default() += 1;
    }
    let hash = simhash_v1(counts.iter().map(|(word, &count)| (word, count)));
    for factor in [2, 7, 1_000] {
        assert_eq!(
            simhash_v1(counts.iter().map(|(word, &count)| (word, count * factor))),
            hash
        );
    }
    assert_eq!(simhash_v1(words_v1(TEXT).map(|word| (word, 1))), hash);
}

#[test]
#[ignore = "prints the measured distances the bounds above were set from"]
fn measure() -> legit_hashes::Result<()> {
    for algorithm in IMAGE_ALGORITHMS {
        println!(
            "{algorithm}: jpeg {:?} resize {:?} brighter {:?} unrelated {:?}",
            jpeg_distances(algorithm)?,
            resize_distances(algorithm)?,
            brighter_distances(algorithm)?,
            unrelated_distances(algorithm)?,
        );
    }
    println!("text one word: {}", one_word_distance()?);
    println!("random texts one word: {:?}", random_one_word_distances()?.iter().max());
    Ok(())
}
