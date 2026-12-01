//! Tier B: bit-exact agreement with `fixtures/reference.json`, which `tools/hash-ref/capture.py`
//! wrote from Python ImageHash 4.3.2 and Pillow. The buffers are already at working size, so
//! nothing is resampled and every hash must match exactly.

use std::hash::Hasher;

use legit_hashes::{Algorithm, Luma, LumaBuf, shingles_v1, simhash_v1, words_v1};
use serde_json::Value;
use siphasher::sip::SipHasher24;

use crate::support::unhex;

fn reference() -> Value {
    serde_json::from_str(include_str!("fixtures/reference.json")).expect("the reference file is JSON")
}

fn entries<'a>(reference: &'a Value, section: &str) -> &'a [Value] {
    reference[section]["entries"]
        .as_array()
        .expect("each section has entries")
}

fn text(value: &Value) -> &str {
    value.as_str().expect("the field is a string")
}

fn number(value: &Value) -> u32 {
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .expect("the field is a small number")
}

#[test]
fn the_reference_came_from_imagehash() {
    let reference = reference();
    assert_eq!(reference["source"], "ImageHash");
    assert_eq!(reference["tools"]["ImageHash"], "4.3.2");
}

#[test]
fn every_image_hash_matches_imagehash_bit_for_bit() -> legit_hashes::Result<()> {
    let reference = reference();
    let images = entries(&reference, "images");
    for algorithm in [Algorithm::AverageV1, Algorithm::DifferenceV1, Algorithm::PerceptualV1] {
        let count = images
            .iter()
            .filter(|entry| entry["algorithm"] == algorithm.id())
            .count();
        assert!(count >= 7, "{algorithm} has {count} reference buffers");
    }
    for entry in images {
        let algorithm: Algorithm = text(&entry["algorithm"]).parse()?;
        let pixels = unhex(text(&entry["pixels"]));
        let image = Luma::new(number(&entry["width"]), number(&entry["height"]), &pixels)?;
        assert_eq!(
            algorithm.hash_luma(image)?.to_hex(),
            text(&entry["hash"]),
            "{algorithm} of `{}`",
            text(&entry["name"])
        );
    }
    Ok(())
}

#[test]
fn luma_matches_pillow() -> legit_hashes::Result<()> {
    let reference = reference();
    for entry in entries(&reference, "luma") {
        let rgb = unhex(text(&entry["rgb"]));
        let luma = LumaBuf::from_rgb8_v1(number(&entry["width"]), number(&entry["height"]), &rgb)?;
        assert_eq!(luma.pixels(), unhex(text(&entry["luma"])), "`{}`", text(&entry["name"]));
    }
    Ok(())
}

#[test]
fn siphash_gives_the_published_test_vector() {
    // The SipHash paper's example: key 00..0f, the 15 bytes 00..0e...
    let mut hasher = SipHasher24::new_with_keys(
        u64::from_le_bytes([0, 1, 2, 3, 4, 5, 6, 7]),
        u64::from_le_bytes([8, 9, 10, 11, 12, 13, 14, 15]),
    );
    hasher.write(&(0..15).collect::<Vec<u8>>());
    assert_eq!(hasher.finish(), 0xa129_ca61_49be_45e5);
}

#[test]
fn siphash_matches_the_zero_key_vectors() {
    let reference = reference();
    for entry in entries(&reference, "siphash") {
        let mut hasher = SipHasher24::new_with_keys(0, 0);
        hasher.write(&unhex(text(&entry["input"])));
        assert_eq!(format!("{:016x}", hasher.finish()), text(&entry["u64"]));
    }
}

#[test]
fn simhash_matches_an_independent_implementation() -> legit_hashes::Result<()> {
    let reference = reference();
    for entry in entries(&reference, "simhash") {
        let input = text(&entry["text"]);
        let hash = match text(&entry["tokeniser"]) {
            "words-v1" => simhash_v1(words_v1(input).map(|word| (word, 1))),
            "shingles-v1" => {
                let size = number(&entry["size"]) as usize;
                simhash_v1(shingles_v1(input, size)?.map(|shingle| (shingle, 1)))
            }
            other => panic!("unknown tokeniser `{other}`"),
        };
        assert_eq!(hash.to_hex(), text(&entry["hash"]), "{input:?}");
    }
    Ok(())
}
