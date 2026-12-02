//! Tier B: bit-exact agreement with `fixtures/reference.json`, which `tools/hash-ref/capture.py`
//! wrote from Python ImageHash 4.3.2 and Pillow. The buffers are already at working size, so
//! nothing is resampled and every hash must match exactly. Then `fixtures/pdq-blockhash.json`,
//! which `tools/hash-ref/capture_pdq_blockhash.py` wrote from Meta's PDQ C++ reference and
//! blockhash-python, pixel buffers in and hashes out, which must match exactly too. Last,
//! `fixtures/minhash-affine32.json` and `fixtures/minhash-legacy.json`, which
//! `tools/hash-ref/capture_minhash.py` wrote from datasketch's two schemes, feature sets in and
//! signatures out, value for value.

use std::hash::Hasher;

use legit_hashes::{
    Algorithm, Luma, LumaBuf, Rgba, Signature, SignatureAlgorithm, blockhash_v1, pdq_v1, pdq_v1_luma, shingles_v1,
    simhash_v1, words_v1,
};
use serde_json::Value;
use sha1::{Digest, Sha1};
use siphasher::sip::SipHasher24;

use crate::support::{self, Generator, MINHASHES, fnv1a64, unhex};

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

/// The `pdq-v1` and `blockhash-v1` reference, which `tools/hash-ref/capture_pdq_blockhash.py` wrote
/// from Meta's PDQ C++ reference and blockhash-python. Each buffer comes from a generator in
/// `support`, at its full size: these are pixel-in vectors, with nothing resampled outside the
/// definitions.
fn wide_reference() -> Value {
    serde_json::from_str(include_str!("fixtures/pdq-blockhash.json")).expect("the reference file is JSON")
}

/// The entry's buffer, after checking it's the one the capture script hashed.
fn generated(entry: &Value) -> (u32, u32, Vec<u8>) {
    let (width, height) = (number(&entry["width"]), number(&entry["height"]));
    let rgba = Generator::from_json(&entry["generator"]).rgba(width, height);
    assert_eq!(
        format!("{:016x}", fnv1a64(&rgba)),
        text(&entry["fnv1a64"]),
        "the generator of `{}` gives the capture script's buffer",
        text(&entry["name"])
    );
    (width, height, rgba)
}

#[test]
fn the_wide_reference_came_from_the_pinned_references() {
    let reference = wide_reference();
    let tools = &reference["tools"];
    assert_eq!(tools["ThreatExchange"], "4af74a5ef94ff58b5744379a017b1f44be18bd3a");
    assert_eq!(tools["pdqhash"], "0.2.9");
    assert_eq!(tools["blockhash-python"], "f28b741a1f6bfff25763ae42dc2190051079998c");
    assert_eq!(tools["blockhash"], "a8150ecbeda719afcf8af559f3b7d7e98d941152");
    assert_eq!(tools["machine"], "x86_64");
    // The capture checked the compiled C++ against pdqhash on every RGB buffer...
    assert!(reference["checks"]["pdqhash_identical"].as_u64() >= Some(40));
}

#[test]
fn pdq_matches_meta_s_reference_bit_for_bit_with_its_quality() -> legit_hashes::Result<()> {
    let reference = wide_reference();
    let pdq = entries(&reference, "pdq");
    assert!(pdq.len() >= 40, "{} reference buffers", pdq.len());
    let mut greys = 0;
    for entry in pdq {
        let (width, height, rgba) = generated(entry);
        let name = text(&entry["name"]);
        let result = match text(&entry["path"]) {
            "rgb" => pdq_v1(Rgba::new(width, height, &rgba)?),
            "grey" => {
                greys += 1;
                let (pixels, _) = rgba.as_chunks::<4>();
                let levels: Vec<u8> = pixels.iter().map(|pixel| pixel[0]).collect();
                pdq_v1_luma(Luma::new(width, height, &levels)?)
            }
            other => panic!("unknown path `{other}`"),
        };
        assert_eq!(result.hash.to_hex(), text(&entry["hash"]), "the hash of `{name}`");
        assert_eq!(
            u32::from(result.quality),
            number(&entry["quality"]),
            "the quality of `{name}`"
        );
    }
    assert!(greys >= 3);
    Ok(())
}

#[test]
fn blockhash_matches_blockhash_python_bit_for_bit() -> legit_hashes::Result<()> {
    let reference = wide_reference();
    let blockhash = entries(&reference, "blockhash");
    assert!(blockhash.len() >= 40, "{} reference buffers", blockhash.len());
    for entry in blockhash {
        let (width, height, rgba) = generated(entry);
        let hash = blockhash_v1(Rgba::new(width, height, &rgba)?);
        assert_eq!(hash.to_hex(), text(&entry["hash"]), "`{}`", text(&entry["name"]));
    }
    Ok(())
}

#[test]
fn the_c_blockhash_differs_only_where_the_definition_says() {
    // The C reference truncates the block area to an integer for its tie rule, which changes
    // the bits of these small images, whose block area isn't whole...
    let reference = wide_reference();
    let differs: Vec<&str> = entries(&reference, "blockhash")
        .iter()
        .filter(|entry| entry["c_hash"] != entry["hash"])
        .map(|entry| text(&entry["name"]))
        .collect();
    assert_eq!(differs, ["noise-17x17", "noise-15x15", "noise-20x20"]);
    assert!(entries(&reference, "blockhash").len() - differs.len() >= 39);
}

#[test]
fn the_minhash_references_came_from_pinned_datasketch() {
    for minhash in &MINHASHES {
        let reference = minhash.reference();
        let id = minhash.algorithm.id();
        assert_eq!(reference["source"], "datasketch", "{id}");
        assert_eq!(reference["tools"]["datasketch"], "2.0.0", "{id}");
        assert!(
            text(&reference["about"]).contains(&format!("legit-hashes' {id}.")),
            "{id}"
        );
        // The capture checked its own implementation against every set...
        assert!(
            reference["checks"]["own_implementation_identical"].as_u64() >= Some(60),
            "{id}"
        );
    }
    // ...the default MinHash against an explicit scheme="affine32"...
    let affine32 = MINHASHES[0].reference();
    assert!(text(&affine32["definition"]["call"]).starts_with("MinHash(num_perm=128, seed=1), whose scheme is"));
    assert!(affine32["checks"]["explicit_affine32_identical"].as_u64() >= Some(60));
    // ...and datasketch 1.9.0, whose default scheme the legacy one is, against every set.
    let legacy = MINHASHES[1].reference();
    assert!(text(&legacy["definition"]["call"]).contains("scheme=\"legacy\""));
    assert!(legacy["checks"]["datasketch_1.9.0_identical"].as_u64() >= Some(60));
}

/// A reference entry's expected signature: in full where the reference gives it, and always as
/// the SHA-1 of its 512 bytes, which the affine32 reference gives for every set.
fn expected_sha1(entry: &Value, algorithm: SignatureAlgorithm) -> legit_hashes::Result<String> {
    if let Some(sha1) = entry["sha1"].as_str() {
        return Ok(sha1.to_owned());
    }
    let signature = Signature::from_hex(algorithm, text(&entry["signature"]))?;
    Ok(support::hex(&Sha1::digest(signature.to_bytes())))
}

#[test]
fn minhash_matches_datasketch_value_for_value() -> legit_hashes::Result<()> {
    let sets = support::minhash_sets();
    assert!(sets.len() >= 60, "{} reference sets", sets.len());
    for minhash in &MINHASHES {
        let id = minhash.algorithm.id();
        let reference = minhash.reference();
        let entries = reference["entries"].as_array().expect("the reference has entries");
        assert_eq!(entries.len(), sets.len(), "{id}");
        let (mut thousands, mut full) = (0, 0);
        for (entry, set) in entries.iter().zip(&sets) {
            let name = text(&entry["name"]);
            assert_eq!(entry["name"], set["name"], "{id} names the sets in order");
            let features = support::minhash_features(&set["features"]);
            assert_eq!(
                features.len() as u64,
                set["count"].as_u64().expect("a count"),
                "`{name}`"
            );
            assert_eq!(
                format!("{:016x}", support::fnv1a64_features(&features)),
                text(&entry["fnv1a64"]),
                "the features of `{name}` are the capture script's"
            );
            let signature = minhash.of(&features);
            assert_eq!(signature.algorithm(), minhash.algorithm);
            assert_eq!(
                support::hex(&Sha1::digest(signature.to_bytes())),
                expected_sha1(entry, minhash.algorithm)?,
                "`{name}` under {id}"
            );
            if let Some(hex) = entry["signature"].as_str() {
                let expected = Signature::from_hex(minhash.algorithm, hex)?;
                assert_eq!(signature.values(), expected.values(), "`{name}` under {id}");
                assert_eq!(signature.to_hex(), hex, "`{name}` under {id}");
                full += 1;
            }
            thousands += usize::from(features.len() >= 1000);

            // One feature at a time, and from the text, give the same...
            assert_eq!(
                minhash.one_at_a_time(&features),
                signature,
                "`{name}` under {id} a feature at a time"
            );
            let spec = &set["features"];
            if spec["tokeniser"] == "shingles-v1" {
                let size = number(&spec["size"]) as usize;
                assert_eq!((minhash.shingles)(text(&spec["text"]), size)?, signature, "`{name}`");
            }
            if spec["tokeniser"] == "words-v1" {
                assert_eq!(minhash.of(words_v1(text(&spec["text"]))), signature, "`{name}`");
            }
        }
        assert!(thousands >= 5, "{thousands} sets of thousands of features");
        assert!(full >= 6, "{full} signatures in full under {id}");
    }
    Ok(())
}

#[test]
fn the_reference_sets_cover_the_edge_cases() {
    let sets = support::minhash_sets();
    let find = |name: &str| {
        sets.iter()
            .find(|entry| entry["name"] == name)
            .unwrap_or_else(|| panic!("no set `{name}`"))
    };
    for minhash in &MINHASHES {
        let reference = minhash.reference();
        let entries = reference["entries"].as_array().expect("the reference has entries");
        let expected = |name: &str| {
            let entry = entries
                .iter()
                .find(|entry| entry["name"] == name)
                .unwrap_or_else(|| panic!("no set `{name}`"));
            expected_sha1(entry, minhash.algorithm).expect("a signature")
        };
        let id = minhash.algorithm.id();
        // The empty set is all maximums, as datasketch initialises it...
        let empty = Signature::from_values(minhash.algorithm, &[u32::MAX; 128]).expect("128 values");
        assert_eq!(expected("empty"), support::hex(&Sha1::digest(empty.to_bytes())), "{id}");
        assert_eq!(expected("empty-text"), expected("empty"), "{id}");
        // A set ignores repetition and order...
        assert_eq!(expected("the-same-feature-three-times"), expected("one-word"), "{id}");
        assert_eq!(expected("two-features-reversed"), expected("two-features"), "{id}");
        assert_eq!(expected("two-features-repeated"), expected("two-features"), "{id}");
    }
    // ...the legacy reference gives the empty signature in full...
    let legacy = MINHASHES[1].reference();
    let first = &legacy["entries"][0];
    assert_eq!(first["name"], "empty");
    assert_eq!(text(&first["signature"]), "ffffffff".repeat(128));
    // ...and bytes that aren't UTF-8 are features like any others.
    let invalid = support::minhash_features(&find("invalid-utf-8")["features"]);
    assert!(invalid.iter().all(|feature| std::str::from_utf8(feature).is_err()));
    assert!(find("random-20000")["distinct"].as_u64() > Some(19_000));
}

#[test]
fn the_two_minhash_definitions_differ_on_every_reference_set_but_the_empty_ones() -> legit_hashes::Result<()> {
    let [affine32, legacy] = MINHASHES.map(|minhash| minhash.reference());
    let pairs = affine32["entries"]
        .as_array()
        .expect("entries")
        .iter()
        .zip(legacy["entries"].as_array().expect("entries"));
    for (new, old) in pairs {
        let name = text(&new["name"]);
        let same = expected_sha1(new, SignatureAlgorithm::MinHashV1)?
            == expected_sha1(old, SignatureAlgorithm::MinHashLegacyV1)?;
        assert_eq!(same, name.starts_with("empty"), "`{name}`");
    }
    Ok(())
}
