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
    Algorithm, DECODE_MAX_DIMENSION, DECODE_MAX_INPUT, Error, Hash, LumaBuf, RgbaBuf, blockhash_v1, decode_luma_v1,
    decode_rgba_v1, pdq_v1, pdq_v1_luma, simhash_v1, words_v1,
};

use crate::support::{Rng, scene};

const SIDE: u32 = 256;
const SEEDS: [u64; 5] = [1, 2, 3, 4, 5];
const IMAGE_ALGORITHMS: [Algorithm; 5] = [
    Algorithm::AverageV1,
    Algorithm::DifferenceV1,
    Algorithm::PerceptualV1,
    Algorithm::PdqV1,
    Algorithm::BlockhashV1,
];

// The bounds, for average, difference, perceptual, PDQ and blockhash. `measure` prints the
// distances they were set from; with `image` 0.25.10 those were, at most: a quality 85 JPEG 0, 0,
// 2, 28 and 2; the smaller copy 0, 0, 0, 24 and 2; the brighter copy 1, 1, 4, 48 and 1. Unrelated
// scenes were at least 11, 20, 26, 110 and 72 apart, of 64, 64, 64, 256 and 256 bits. PDQ's are
// its own: Meta's C++ reference gives the same two hashes for the brighter copy of scene 2, whose
// highlights clip, and its smooth scenes leave many frequencies near the median. One changed word
// moved the prose 1 bit, and a random text at most 5...

/// The largest distance a quality 85 JPEG copy may be from the original.
const JPEG_BOUND: [u32; 5] = [4, 4, 6, 36, 8];
/// The largest distance a copy with about half the area may be from the original.
const RESIZE_BOUND: [u32; 5] = [4, 4, 6, 32, 8];
/// The largest distance a copy 24 levels brighter may be from the original.
const BRIGHTER_BOUND: [u32; 5] = [4, 4, 8, 56, 6];
/// The smallest distance between two unrelated scenes.
const UNRELATED_BOUND: [u32; 5] = [6, 12, 14, 90, 56];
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

/// Hash RGB pixels: the v1 image hashes through `luma_v1`, the colour ones as they are.
fn hash_rgb(algorithm: Algorithm, width: u32, height: u32, rgb: &[u8]) -> legit_hashes::Result<Hash> {
    algorithm.hash_rgba(RgbaBuf::from_rgb8(width, height, rgb)?.view())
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

    // A GIF with no image in it is an error, with the `gif` feature or without it...
    assert!(matches!(
        decode_luma_v1(b"GIF89a\x01\x00\x01\x00\x00\x00\x00;"),
        Err(Error::Decode(_))
    ));

    assert_eq!(
        Algorithm::SimHashV1.hash_encoded(&file),
        Err(Error::NotAnImageAlgorithm(Algorithm::SimHashV1))
    );
}

/// The formats the build decodes, as the refusal names them.
#[cfg(not(feature = "gif"))]
const DECODED: &str = "PNG and JPEG";
#[cfg(feature = "gif")]
const DECODED: &str = "PNG, JPEG and GIF";

/// Without the `gif` feature a GIF is refused, though the test build's `image` decodes it.
#[cfg(not(feature = "gif"))]
#[test]
fn without_the_gif_feature_a_gif_is_refused_though_image_could_decode_it() {
    // A whole, valid 4 × 4 GIF of black pixels, which the `gif` feature decodes...
    let gif = b"GIF89a\x04\0\x04\0\x80\0\0\0\0\0\xFF\xFF\xFF,\0\0\0\0\x04\0\x04\0\0\x02\x0D\x04\x41\x10\x04\x41\x10\x04\x41\x10\x04\x41\x10\x05\0;";
    // ...and that `image` decodes here, since the dev-dependency turns its `gif` feature on.
    assert!(
        image::load_from_memory(gif).is_ok(),
        "the test build's `image` decodes GIF"
    );
    let refused = Error::Decode(format!("the file's format is `Gif`; this build decodes {DECODED}"));
    assert_eq!(decode_rgba_v1(gif), Err(refused.clone()));
    assert_eq!(decode_luma_v1(gif), Err(refused.clone()));
    for algorithm in IMAGE_ALGORITHMS {
        assert_eq!(algorithm.hash_encoded(gif), Err(refused.clone()), "{algorithm}");
    }
}

/// A format the `image` crate decodes in this build, because another dependency turned it on,
/// isn't one this crate names, so it is refused before any decoder reads it.
#[test]
fn a_format_image_decodes_but_the_crate_does_not_name_is_refused() {
    let mut bmp = Vec::new();
    image::codecs::bmp::BmpEncoder::new(&mut bmp)
        .write_image(
            &[255, 0, 0, 0, 255, 0, 0, 0, 255, 9, 9, 9],
            2,
            2,
            ExtendedColorType::Rgb8,
        )
        .expect("the test image encodes");
    assert!(
        image::load_from_memory(&bmp).is_ok(),
        "the test build's `image` decodes BMP"
    );

    let refused = Error::Decode(format!("the file's format is `Bmp`; this build decodes {DECODED}"));
    assert_eq!(decode_luma_v1(&bmp), Err(refused.clone()));
    assert_eq!(decode_rgba_v1(&bmp), Err(refused.clone()));
    for algorithm in IMAGE_ALGORITHMS {
        assert_eq!(algorithm.hash_encoded(&bmp), Err(refused.clone()), "{algorithm}");
    }
    assert_eq!(
        refused.to_string(),
        format!("couldn't decode the image: the file's format is `Bmp`; this build decodes {DECODED}")
    );

    // Bytes in no format `image` knows name none...
    assert_eq!(
        decode_luma_v1(b"not an image"),
        Err(Error::Decode(format!(
            "the file's format isn't recognized; this build decodes {DECODED}"
        )))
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

/// The encoded files `tools/hash-ref/capture_pdq_blockhash.py` wrote with Pillow, and the hashes
/// the references give for the pixels Pillow decodes from them.
fn committed_files() -> serde_json::Value {
    serde_json::from_str(include_str!("fixtures/pdq-blockhash.json")).expect("the reference file is JSON")
}

fn committed_file(name: &str) -> &'static [u8] {
    match name {
        "scene.png" => include_bytes!("fixtures/files/scene.png"),
        "scene-q90.jpg" => include_bytes!("fixtures/files/scene-q90.jpg"),
        "badge.png" => include_bytes!("fixtures/files/badge.png"),
        "scene-grey.png" => include_bytes!("fixtures/files/scene-grey.png"),
        other => panic!("no committed file `{other}`"),
    }
}

/// A stored hash from the reference file.
fn reference_hash(algorithm: Algorithm, entry: &serde_json::Value, key: &str) -> Hash {
    Hash::from_hex(algorithm, entry[key].as_str().expect("the hash is a string")).expect("the reference hex is valid")
}

/// The largest distance from a hash of a JPEG file to the reference's hash of the same file,
/// decoded by Pillow: Meta's rule for a PDQ implementation, 10 bits when the quality is 80 or
/// more, and for blockhash a bound set from the measured 2 bits. `image` 0.25.10 measured 0 and 2.
const OTHER_DECODER_BOUND: [u32; 2] = [10, 8];

/// The largest distance from `pdq-v1` of a greyscale file, hashed as RGB, to the reference's
/// file hasher, which takes the levels as luma. Measured 0 on the committed file.
const GREY_AS_RGB_BOUND: u32 = 8;

#[test]
fn committed_files_hash_as_the_references_hash_them() -> legit_hashes::Result<()> {
    let reference = committed_files();
    let entries = reference["files"]["entries"]
        .as_array()
        .expect("the files have entries");
    assert_eq!(entries.len(), 4);
    for entry in entries {
        let name = entry["file"].as_str().expect("the file has a name");
        let file = committed_file(name);
        let image = decode_rgba_v1(file)?;
        let pdq = pdq_v1(image.view());
        let blockhash = blockhash_v1(image.view());
        let (pdq_reference, blockhash_reference) = (
            reference_hash(Algorithm::PdqV1, entry, "pdq"),
            reference_hash(Algorithm::BlockhashV1, entry, "blockhash"),
        );
        let quality = entry["quality"].as_u64().expect("the quality is a number");
        assert_eq!(Algorithm::PdqV1.hash_encoded(file)?, pdq.hash);
        assert_eq!(Algorithm::BlockhashV1.hash_encoded(file)?, blockhash);
        match name {
            // A PNG decodes to the same pixels everywhere, so the hashes are the reference's...
            "scene.png" | "badge.png" => {
                assert_eq!(pdq.hash, pdq_reference, "{name}");
                assert_eq!(u64::from(pdq.quality), quality, "{name}");
                assert_eq!(blockhash, blockhash_reference, "{name}");
            }
            // ...and a greyscale one too, through the greyscale path the reference takes for it.
            "scene-grey.png" => {
                let grey = pdq_v1_luma(decode_luma_v1(file)?.view());
                assert_eq!(grey.hash, pdq_reference);
                assert_eq!(u64::from(grey.quality), quality);
                assert!(pdq.hash.distance(&pdq_reference)? <= GREY_AS_RGB_BOUND);
                assert_eq!(blockhash, blockhash_reference);
            }
            // A JPEG decoder rounds its own way...
            "scene-q90.jpg" => {
                assert!(quality >= 80, "Meta's rule applies at quality 80 or more");
                assert!(pdq.hash.distance(&pdq_reference)? <= OTHER_DECODER_BOUND[0]);
                assert!(blockhash.distance(&blockhash_reference)? <= OTHER_DECODER_BOUND[1]);
            }
            other => panic!("no expectation for `{other}`"),
        }
    }
    Ok(())
}

#[test]
fn files_decode_to_rgba_as_the_v1_conversion_says() -> legit_hashes::Result<()> {
    let rgb = scene(8, 4, 10);
    let opaque = RgbaBuf::from_rgb8(8, 4, &rgb)?;
    assert_eq!(decode_rgba_v1(&png(8, 4, &rgb, ExtendedColorType::Rgb8))?, opaque);

    let (pixels, _) = rgb.as_chunks::<3>();
    let rgba: Vec<u8> = pixels
        .iter()
        .enumerate()
        .flat_map(|(i, &[red, green, blue])| [red, green, blue, (i * 9) as u8])
        .collect();
    let decoded = decode_rgba_v1(&png(8, 4, &rgba, ExtendedColorType::Rgba8))?;
    assert_eq!(decoded.pixels(), rgba, "alpha is kept");

    let levels: Vec<u8> = (0..32).map(|i| (i * 8) as u8).collect();
    let grey = decode_rgba_v1(&png(8, 4, &levels, ExtendedColorType::L8))?;
    assert_eq!(grey, RgbaBuf::from_luma(legit_hashes::Luma::new(8, 4, &levels)?));
    let grey_alpha: Vec<u8> = levels.iter().flat_map(|&v| [v, 255 - v]).collect();
    let decoded = decode_rgba_v1(&png(8, 4, &grey_alpha, ExtendedColorType::La8))?;
    let expected: Vec<u8> = levels.iter().flat_map(|&v| [v, v, v, 255 - v]).collect();
    assert_eq!(decoded.pixels(), expected);
    Ok(())
}

#[test]
fn sixteen_bit_samples_narrow_to_the_nearest_eight_bit_value() -> legit_hashes::Result<()> {
    // (s + 128) / 257: 128 is still 0, 129 is 1, 32,896 is 128, 65,406 is 254, 65,535 is 255...
    let samples: [u16; 6] = [0, 128, 129, 32_896, 65_406, 65_535];
    let narrowed: [u8; 6] = [0, 0, 1, 128, 254, 255];
    let bytes = |values: &[u16]| -> Vec<u8> { values.iter().flat_map(|value| value.to_ne_bytes()).collect() };

    let grey = decode_rgba_v1(&png(6, 1, &bytes(&samples), ExtendedColorType::L16))?;
    let expected: Vec<u8> = narrowed.iter().flat_map(|&v| [v, v, v, 255]).collect();
    assert_eq!(grey.pixels(), expected);

    let rgb: Vec<u16> = samples.iter().flat_map(|&s| [s, 65_535 - s, s]).collect();
    let decoded = decode_rgba_v1(&png(6, 1, &bytes(&rgb), ExtendedColorType::Rgb16))?;
    // The green samples, 65,535 - s, are 65,535, 65,407, 65,406, 32,639, 129 and 0...
    let green: [u8; 6] = [255, 255, 254, 127, 1, 0];
    let expected: Vec<u8> = narrowed.iter().zip(green).flat_map(|(&v, w)| [v, w, v, 255]).collect();
    assert_eq!(decoded.pixels(), expected);

    let rgba: Vec<u16> = samples.iter().flat_map(|&s| [s, s, s, s]).collect();
    let decoded = decode_rgba_v1(&png(6, 1, &bytes(&rgba), ExtendedColorType::Rgba16))?;
    let expected: Vec<u8> = narrowed.iter().flat_map(|&v| [v; 4]).collect();
    assert_eq!(decoded.pixels(), expected);

    let grey_alpha: Vec<u16> = samples.iter().flat_map(|&s| [s, 65_535]).collect();
    let decoded = decode_rgba_v1(&png(6, 1, &bytes(&grey_alpha), ExtendedColorType::La16))?;
    let expected: Vec<u8> = narrowed.iter().flat_map(|&v| [v, v, v, 255]).collect();
    assert_eq!(decoded.pixels(), expected);
    Ok(())
}

#[test]
fn rgba_decoding_refuses_what_luma_decoding_refuses() {
    assert!(matches!(decode_rgba_v1(b"not an image"), Err(Error::Decode(_))));
    let file = png(8, 8, &[0; 64 * 3], ExtendedColorType::Rgb8);
    assert!(matches!(decode_rgba_v1(&file[..file.len() / 2]), Err(Error::Decode(_))));
    let wide = DECODE_MAX_DIMENSION + 1;
    let file = png(wide, 1, &vec![0; wide as usize], ExtendedColorType::L8);
    assert!(matches!(decode_rgba_v1(&file), Err(Error::Decode(_))));
    let mut padded = jpeg(16, 16, &scene(16, 16, 8), 85);
    padded.resize(DECODE_MAX_INPUT + 1, 0);
    assert!(matches!(decode_rgba_v1(&padded), Err(Error::Decode(_))));
    assert!(matches!(Algorithm::PdqV1.hash_encoded(&padded), Err(Error::Decode(_))));
}

#[test]
fn the_fixtures_stay_under_200_kb() -> std::io::Result<()> {
    fn size(path: &std::path::Path) -> std::io::Result<u64> {
        if path.is_dir() {
            std::fs::read_dir(path)?.map(|entry| size(&entry?.path())).sum()
        } else {
            Ok(path.metadata()?.len())
        }
    }
    let fixtures = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
    let total = size(&fixtures)?;
    assert!(total < 200 * 1024, "{total} bytes");
    Ok(())
}
