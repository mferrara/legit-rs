//! The stored forms of a hash and its algorithm, chunk keys, and every error; then the same for
//! set signatures and their band keys.

use legit_hashes::{
    Algorithm, Error, Hash, Luma, LumaBuf, MAX_DIMENSION, Rgba, RgbaBuf, Signature, SignatureAlgorithm, average_v1,
    minhash_legacy_v1, minhash_v1, shingles_v1,
};

use crate::support::MINHASHES;

/// The algorithms of 0.1, all 64 bits wide.
const V1: [Algorithm; 4] = [
    Algorithm::AverageV1,
    Algorithm::DifferenceV1,
    Algorithm::PerceptualV1,
    Algorithm::SimHashV1,
];

fn average(hex: &str) -> Hash {
    Hash::from_hex(Algorithm::AverageV1, hex).expect("the test hex is valid")
}

#[test]
fn algorithms_have_stable_ids_and_widths() -> legit_hashes::Result<()> {
    let ids = Algorithm::ALL.map(Algorithm::id);
    assert_eq!(ids[..4], ["average-v1", "difference-v1", "perceptual-v1", "simhash-v1"]);
    assert_eq!(ids[4..], ["pdq-v1", "blockhash-v1"]);
    for algorithm in V1 {
        assert_eq!(algorithm.bits(), 64);
    }
    for algorithm in Algorithm::ALL {
        assert_eq!(Algorithm::from_id(algorithm.id())?, algorithm);
        assert_eq!(algorithm.to_string().parse::<Algorithm>()?, algorithm);
    }
    assert_eq!(Algorithm::PdqV1.bits(), 256);
    assert_eq!(Algorithm::BlockhashV1.bits(), 256);
    assert!(Algorithm::PerceptualV1.is_image());
    assert!(Algorithm::PdqV1.is_image());
    assert!(Algorithm::BlockhashV1.is_image());
    assert!(!Algorithm::SimHashV1.is_image());
    Ok(())
}

#[test]
fn ids_match_exactly_and_never_alias_a_version() {
    for id in [
        "average",
        "Average-v1",
        "average-v1 ",
        "perceptual",
        "phash",
        "latest",
        "default",
        "",
    ] {
        assert_eq!(
            Algorithm::from_id(id),
            Err(Error::UnknownAlgorithm(id.to_owned())),
            "{id:?}"
        );
    }
}

#[test]
fn hex_is_the_bytes_in_order_lower_case() -> legit_hashes::Result<()> {
    let hash = average("0123456789abcdef");
    assert_eq!(hash.as_bytes(), [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
    assert_eq!(hash.to_hex(), "0123456789abcdef");
    assert_eq!(Hash::from_hex(Algorithm::AverageV1, "0123456789ABCDEF")?, hash);
    assert_eq!(Hash::from_bytes(Algorithm::AverageV1, hash.as_bytes())?, hash);
    Ok(())
}

#[test]
fn the_string_form_names_the_algorithm_and_round_trips() -> legit_hashes::Result<()> {
    let pixels: Vec<u8> = (0..64).map(|i| if i % 8 < 4 { 0 } else { 255 }).collect();
    let hash = average_v1(Luma::new(8, 8, &pixels)?);
    assert_eq!(hash.to_string(), "average-v1:0f0f0f0f0f0f0f0f");
    assert_eq!("average-v1:0f0f0f0f0f0f0f0f".parse::<Hash>()?, hash);

    for algorithm in V1 {
        let hash = Hash::from_u64(algorithm, 0xfedc_ba98_7654_3210)?;
        let printed = hash.to_string();
        assert_eq!(printed, format!("{}:fedcba9876543210", algorithm.id()));
        assert_eq!(printed.parse::<Hash>()?, hash);
    }
    Ok(())
}

#[test]
fn the_same_bits_under_another_algorithm_are_another_hash() -> legit_hashes::Result<()> {
    let average = Hash::from_u64(Algorithm::AverageV1, 42)?;
    let difference = Hash::from_u64(Algorithm::DifferenceV1, 42)?;
    assert_ne!(average, difference);
    assert_eq!(average.as_bytes(), difference.as_bytes());
    Ok(())
}

#[test]
fn the_integer_forms_share_one_bit_pattern() -> legit_hashes::Result<()> {
    let hash = average("8000000000000001");
    assert_eq!(hash.to_u64()?, 0x8000_0000_0000_0001);
    assert_eq!(hash.to_i64()?, i64::MIN + 1);
    assert_eq!(Hash::from_u64(Algorithm::AverageV1, 0x8000_0000_0000_0001)?, hash);
    assert_eq!(Hash::from_i64(Algorithm::AverageV1, i64::MIN + 1)?, hash);

    let small = average("000000000000002a");
    assert_eq!(small.to_u64()?, 42);
    assert_eq!(small.to_i64()?, 42);
    assert_eq!(average("ffffffffffffffff").to_i64()?, -1);
    Ok(())
}

#[test]
fn distance_counts_differing_bits_and_similarity_scales_it() -> legit_hashes::Result<()> {
    let zeros = average("0000000000000000");
    assert_eq!(zeros.distance(&average("0000000000000000"))?, 0);
    assert_eq!(zeros.distance(&average("8000000000000001"))?, 2);
    assert_eq!(zeros.distance(&average("ffffffffffffffff"))?, 64);
    assert_eq!(zeros.similarity(&average("000000000000ffff"))?, 0.75);
    assert_eq!(zeros.similarity(&zeros)?, 1.0);
    Ok(())
}

#[test]
fn chunk_keys_split_the_bits_in_order() -> legit_hashes::Result<()> {
    let value = 0x0123_4567_89ab_cdef_u64;
    let hash = Hash::from_u64(Algorithm::PerceptualV1, value)?;
    assert_eq!(hash.chunks(1)?, [value]);
    assert_eq!(hash.chunks(4)?, [0x0123, 0x4567, 0x89ab, 0xcdef]);
    assert_eq!(hash.chunks(8)?, [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
    // 64 = 4 * 13 + 12: four 13-bit keys, then one of 12...
    assert_eq!(
        hash.chunks(5)?,
        [
            value >> 51,
            value >> 38 & 0x1fff,
            value >> 25 & 0x1fff,
            value >> 12 & 0x1fff,
            value & 0xfff
        ]
    );
    // 64 = 22 + 21 + 21...
    assert_eq!(
        hash.chunks(3)?,
        [value >> 42, value >> 21 & 0x1f_ffff, value & 0x1f_ffff]
    );
    let bits = hash.chunks(64)?;
    assert_eq!(bits.len(), 64);
    assert!(bits.iter().enumerate().all(|(i, &bit)| bit == value >> (63 - i) & 1));
    Ok(())
}

#[test]
fn bad_image_sizes_are_errors() {
    let pixels = [0; 16];
    assert_eq!(
        Luma::new(0, 4, &pixels),
        Err(Error::ZeroDimension { width: 0, height: 4 })
    );
    assert_eq!(
        Luma::new(4, 0, &pixels),
        Err(Error::ZeroDimension { width: 4, height: 0 })
    );
    assert_eq!(
        Luma::new(MAX_DIMENSION + 1, 1, &pixels),
        Err(Error::DimensionTooLarge {
            width: 65_536,
            height: 1
        })
    );
    assert_eq!(
        Luma::new(1, MAX_DIMENSION + 1, &[0; 65_536]),
        Err(Error::DimensionTooLarge {
            width: 1,
            height: 65_536
        })
    );
    assert_eq!(
        Luma::new(4, 3, &pixels),
        Err(Error::BufferLength {
            expected: 12,
            actual: 16
        })
    );
    assert_eq!(
        LumaBuf::new(4, 5, pixels.to_vec()),
        Err(Error::BufferLength {
            expected: 20,
            actual: 16
        })
    );
    assert_eq!(
        LumaBuf::from_rgb8_v1(2, 2, &pixels),
        Err(Error::BufferLength {
            expected: 12,
            actual: 16
        })
    );
    assert_eq!(
        LumaBuf::from_rgba8_v1(2, 2, &pixels[..12]),
        Err(Error::BufferLength {
            expected: 16,
            actual: 12
        })
    );
    assert_eq!(
        LumaBuf::from_rgb8_v1(0, 2, &[]),
        Err(Error::ZeroDimension { width: 0, height: 2 })
    );
}

#[test]
fn bad_resize_targets_are_errors() -> legit_hashes::Result<()> {
    let pixels = [0; 4];
    let image = Luma::new(2, 2, &pixels)?;
    assert_eq!(
        image.downscale_v1(0, 1),
        Err(Error::ZeroDimension { width: 0, height: 1 })
    );
    assert_eq!(
        image.downscale_v1(1, MAX_DIMENSION + 1),
        Err(Error::DimensionTooLarge {
            width: 1,
            height: 65_536
        })
    );
    assert_eq!(image.downscale_v1(MAX_DIMENSION, 1)?.pixels().len(), 65_535);
    Ok(())
}

#[test]
fn text_algorithms_dont_hash_images() -> legit_hashes::Result<()> {
    let pixels = [0; 4];
    let image = Luma::new(2, 2, &pixels)?;
    assert_eq!(
        Algorithm::SimHashV1.hash_luma(image),
        Err(Error::NotAnImageAlgorithm(Algorithm::SimHashV1))
    );
    Ok(())
}

#[test]
fn comparing_across_algorithms_or_versions_is_an_error_not_a_number() -> legit_hashes::Result<()> {
    let average = Hash::from_u64(Algorithm::AverageV1, 0)?;
    let perceptual = Hash::from_u64(Algorithm::PerceptualV1, 0)?;
    let mismatch = Err(Error::AlgorithmMismatch {
        left: Algorithm::AverageV1,
        right: Algorithm::PerceptualV1,
    });
    assert_eq!(average.distance(&perceptual), mismatch);
    assert!(average.similarity(&perceptual).is_err());
    assert_eq!(
        average.distance(&perceptual).unwrap_err().to_string(),
        "can't compare hashes of different algorithms, `average-v1` and `perceptual-v1`"
    );
    Ok(())
}

#[test]
fn malformed_stored_hashes_are_errors() {
    assert_eq!("0f0f0f0f0f0f0f0f".parse::<Hash>(), Err(Error::MissingSeparator));
    assert_eq!(
        "average:0f0f0f0f0f0f0f0f".parse::<Hash>(),
        Err(Error::UnknownAlgorithm("average".to_owned()))
    );
    assert_eq!("average-v1:0f0f0f0f0f0f0f0g".parse::<Hash>(), Err(Error::InvalidHex));
    assert_eq!("average-v1:0f0f-f0f0f0f0f0f".parse::<Hash>(), Err(Error::InvalidHex));
    assert_eq!("average-v1:0f0f0f0f0f0f0fé".parse::<Hash>(), Err(Error::InvalidHex));
    assert_eq!(
        "average-v1:0f0f".parse::<Hash>(),
        Err(Error::WrongLength {
            algorithm: Algorithm::AverageV1,
            expected: 16,
            actual: 4
        })
    );
    assert_eq!(
        "average-v1:".parse::<Hash>(),
        Err(Error::WrongLength {
            algorithm: Algorithm::AverageV1,
            expected: 16,
            actual: 0
        })
    );
    assert_eq!(
        Hash::from_bytes(Algorithm::SimHashV1, &[1, 2, 3]),
        Err(Error::WrongLength {
            algorithm: Algorithm::SimHashV1,
            expected: 8,
            actual: 3
        })
    );
}

#[test]
fn chunk_counts_outside_one_to_bits_are_errors() -> legit_hashes::Result<()> {
    let hash = Hash::from_u64(Algorithm::AverageV1, 1)?;
    assert_eq!(hash.chunks(0), Err(Error::ChunkCount { count: 0, bits: 64 }));
    assert_eq!(hash.chunks(65), Err(Error::ChunkCount { count: 65, bits: 64 }));
    Ok(())
}

#[test]
fn a_shingle_size_of_zero_is_an_error() {
    assert_eq!(shingles_v1("text", 0).map(|_| ()), Err(Error::ShingleSize));
}

#[test]
fn error_messages_say_what_went_wrong() {
    let messages = [
        (
            Error::ZeroDimension { width: 0, height: 4 },
            "`0x4` has a side of 0; width and height must be at least 1",
        ),
        (
            Error::DimensionTooLarge {
                width: 70_000,
                height: 1,
            },
            "`70000x1` is too large; width and height must be at most `65535`",
        ),
        (
            Error::BufferLength {
                expected: 12,
                actual: 16,
            },
            "the pixel buffer holds `16` bytes; its size calls for `12`",
        ),
        (
            Error::NotAnImageAlgorithm(Algorithm::SimHashV1),
            "`simhash-v1` hashes text, not images",
        ),
        (
            Error::AlgorithmMismatch {
                left: Algorithm::AverageV1,
                right: Algorithm::PerceptualV1,
            },
            "can't compare hashes of different algorithms, `average-v1` and `perceptual-v1`",
        ),
        (
            Error::UnknownAlgorithm("average-v9".to_owned()),
            "`average-v9` isn't a known hash algorithm",
        ),
        (
            Error::MissingSeparator,
            "a hash is written `<algorithm>:<hex>`; the `:` is missing",
        ),
        (
            Error::WrongLength {
                algorithm: Algorithm::AverageV1,
                expected: 16,
                actual: 4,
            },
            "`average-v1` hashes are `16` hex digits or `8` bytes long, not `4`",
        ),
        (Error::InvalidHex, "the hash holds a character that isn't a hex digit"),
        (
            Error::NoIntegerForm {
                algorithm: Algorithm::AverageV1,
            },
            "`average-v1` hashes aren't 64 bits wide, so they have no integer form",
        ),
        (
            Error::ChunkCount { count: 0, bits: 64 },
            "can't split `64` bits into `0` chunks; use 1 to `64`",
        ),
        (Error::ShingleSize, "a shingle must be at least 1 character long"),
    ];
    for (error, message) in messages {
        assert_eq!(error.to_string(), message);
    }
}

#[cfg(feature = "serde")]
#[test]
fn hashes_and_algorithms_serialize_as_their_string_forms() -> Result<(), serde_json::Error> {
    let hash = legit_hashes::simhash_v1([("a", 1)]);
    let json = serde_json::to_string(&hash)?;
    assert_eq!(json, format!("\"{hash}\""));
    assert_eq!(serde_json::from_str::<Hash>(&json)?, hash);

    assert_eq!(serde_json::to_string(&Algorithm::DifferenceV1)?, "\"difference-v1\"");
    assert_eq!(
        serde_json::from_str::<Algorithm>("\"difference-v1\"")?,
        Algorithm::DifferenceV1
    );

    let error = serde_json::from_str::<Hash>("\"average-v2:0000000000000000\"").unwrap_err();
    assert!(
        error.to_string().contains("`average-v2` isn't a known hash algorithm"),
        "{error}"
    );
    assert!(serde_json::from_str::<Hash>("42").is_err());
    assert!(serde_json::from_str::<Algorithm>("\"latest\"").is_err());
    Ok(())
}

fn pdq(hex: &str) -> Hash {
    Hash::from_hex(Algorithm::PdqV1, hex).expect("the test hex is valid")
}

#[test]
fn a_wide_hash_has_64_hex_digits_and_32_bytes_in_order() -> legit_hashes::Result<()> {
    let hex = "0123456789abcdef".repeat(4);
    for algorithm in [Algorithm::PdqV1, Algorithm::BlockhashV1] {
        let hash = Hash::from_hex(algorithm, &hex)?;
        assert_eq!(hash.bits(), 256);
        assert_eq!(hash.to_hex(), hex);
        assert_eq!(hash.as_bytes().len(), 32);
        assert_eq!(hash.as_bytes()[..8], [0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef]);
        assert_eq!(Hash::from_hex(algorithm, &hex.to_uppercase())?, hash);
        assert_eq!(Hash::from_bytes(algorithm, hash.as_bytes())?, hash);
        let printed = hash.to_string();
        assert_eq!(printed, format!("{}:{hex}", algorithm.id()));
        assert_eq!(printed.parse::<Hash>()?, hash);
    }
    // Held inline: the algorithm and 32 bytes, no heap allocation...
    assert!(std::mem::size_of::<Hash>() <= 40);
    Ok(())
}

#[test]
fn pdq_bits_count_from_the_end_as_meta_prints_them() -> legit_hashes::Result<()> {
    // Bit k is worth 2^k: bit 0, the first coefficient's, is the last bit of the hex...
    let first = pdq(&format!("{}1", "0".repeat(63)));
    assert_eq!(first.as_bytes()[31], 1);
    let keys = first.chunks(256)?;
    assert_eq!(keys[255], 1);
    assert!(keys[..255].iter().all(|&bit| bit == 0));
    // ...and bit 255 the first.
    let last = pdq(&format!("8{}", "0".repeat(63)));
    assert_eq!(last.chunks(256)?[0], 1);
    assert_eq!(first.distance(&last)?, 2);
    Ok(())
}

#[test]
fn wide_hashes_have_no_integer_form() {
    let hash = pdq(&"f".repeat(64));
    let error = Error::NoIntegerForm {
        algorithm: Algorithm::PdqV1,
    };
    assert_eq!(hash.to_u64(), Err(error.clone()));
    assert_eq!(hash.to_i64(), Err(error.clone()));
    assert_eq!(Hash::from_u64(Algorithm::PdqV1, 1), Err(error));
    assert_eq!(
        Hash::from_i64(Algorithm::BlockhashV1, -1),
        Err(Error::NoIntegerForm {
            algorithm: Algorithm::BlockhashV1
        })
    );
    assert_eq!(
        Error::NoIntegerForm {
            algorithm: Algorithm::PdqV1
        }
        .to_string(),
        "`pdq-v1` hashes aren't 64 bits wide, so they have no integer form"
    );
}

#[test]
fn wide_hashes_split_into_four_to_256_chunk_keys() -> legit_hashes::Result<()> {
    let hash = pdq(&"0123456789abcdef".repeat(4));
    assert_eq!(hash.chunks(4)?, [0x0123_4567_89ab_cdef; 4]);
    assert_eq!(hash.chunks(16)?, [0x0123, 0x4567, 0x89ab, 0xcdef].repeat(4));
    assert_eq!(hash.chunks(32)?.len(), 32);
    // 256 = 5 * 51 + 1: one key of 52 bits, then four of 51...
    let five = hash.chunks(5)?;
    assert_eq!(five.len(), 5);
    assert_eq!(five[0], 0x0000_1234_5678_9abc);
    assert!(five[1..].iter().all(|&key| key >> 51 == 0));
    assert_eq!(hash.chunks(3), Err(Error::ChunkCount { count: 3, bits: 256 }));
    assert_eq!(hash.chunks(1), Err(Error::ChunkCount { count: 1, bits: 256 }));
    assert_eq!(hash.chunks(257), Err(Error::ChunkCount { count: 257, bits: 256 }));
    assert_eq!(
        Error::ChunkCount { count: 3, bits: 256 }.to_string(),
        "can't split `256` bits into `3` chunks; use 4 to `256`"
    );
    Ok(())
}

#[test]
fn malformed_wide_hashes_are_errors() {
    assert_eq!(
        "pdq-v1:0f0f0f0f0f0f0f0f".parse::<Hash>(),
        Err(Error::WrongLength {
            algorithm: Algorithm::PdqV1,
            expected: 64,
            actual: 16
        })
    );
    assert_eq!(
        Hash::from_bytes(Algorithm::BlockhashV1, &[0; 8]),
        Err(Error::WrongLength {
            algorithm: Algorithm::BlockhashV1,
            expected: 32,
            actual: 8
        })
    );
    assert_eq!(
        format!("pdq-v1:{}g", "0".repeat(63)).parse::<Hash>(),
        Err(Error::InvalidHex)
    );
    assert_eq!(
        Error::WrongLength {
            algorithm: Algorithm::PdqV1,
            expected: 64,
            actual: 16
        }
        .to_string(),
        "`pdq-v1` hashes are `64` hex digits or `32` bytes long, not `16`"
    );
    // A 64-bit hash's hex doesn't parse as a wide one, nor the reverse...
    assert!(Hash::from_hex(Algorithm::AverageV1, &"0".repeat(64)).is_err());
    let wide = pdq(&"0".repeat(64));
    let narrow = Hash::from_hex(Algorithm::PerceptualV1, &"0".repeat(16)).expect("valid");
    assert_eq!(
        wide.distance(&narrow),
        Err(Error::AlgorithmMismatch {
            left: Algorithm::PdqV1,
            right: Algorithm::PerceptualV1
        })
    );
}

#[test]
fn bad_rgba_sizes_are_errors() {
    let pixels = [0; 16];
    assert_eq!(
        Rgba::new(0, 1, &pixels),
        Err(Error::ZeroDimension { width: 0, height: 1 })
    );
    assert_eq!(
        Rgba::new(MAX_DIMENSION + 1, 1, &pixels),
        Err(Error::DimensionTooLarge {
            width: 65_536,
            height: 1
        })
    );
    assert_eq!(
        Rgba::new(2, 1, &pixels),
        Err(Error::BufferLength {
            expected: 8,
            actual: 16
        })
    );
    assert_eq!(
        RgbaBuf::new(3, 2, pixels.to_vec()),
        Err(Error::BufferLength {
            expected: 24,
            actual: 16
        })
    );
    assert_eq!(
        RgbaBuf::from_rgb8(2, 2, &pixels),
        Err(Error::BufferLength {
            expected: 12,
            actual: 16
        })
    );
    assert_eq!(
        RgbaBuf::from_rgb8(1, 0, &[]),
        Err(Error::ZeroDimension { width: 1, height: 0 })
    );
}

#[cfg(feature = "serde")]
#[test]
fn wide_hashes_serialize_as_their_string_forms() -> Result<(), serde_json::Error> {
    let hash = pdq(&"0123456789abcdef".repeat(4));
    let json = serde_json::to_string(&hash)?;
    assert_eq!(json, format!("\"pdq-v1:{}\"", "0123456789abcdef".repeat(4)));
    assert_eq!(serde_json::from_str::<Hash>(&json)?, hash);
    assert_eq!(serde_json::to_string(&Algorithm::BlockhashV1)?, "\"blockhash-v1\"");
    assert!(serde_json::from_str::<Hash>("\"pdq-v1:00\"").is_err());
    Ok(())
}

#[test]
fn debug_shows_the_algorithm_and_the_hash_s_own_bytes() {
    assert_eq!(
        format!("{:?}", average("0102030405060708")),
        "Hash { algorithm: AverageV1, bytes: [1, 2, 3, 4, 5, 6, 7, 8] }"
    );
    assert_eq!(format!("{:?}", pdq(&"0".repeat(64))).matches(", ").count(), 32);
}

/// A `minhash-v1` signature whose values count up from `first`, so every position and byte is easy
/// to see.
fn counting(first: u32) -> Signature {
    counting_in(SignatureAlgorithm::MinHashV1, first)
}

/// A signature of `algorithm` whose values count up from `first`.
fn counting_in(algorithm: SignatureAlgorithm, first: u32) -> Signature {
    let values: Vec<u32> = (first..first + 128).collect();
    Signature::from_values(algorithm, &values).expect("128 values")
}

#[test]
fn signature_algorithms_have_stable_ids_and_sizes() -> legit_hashes::Result<()> {
    assert_eq!(
        SignatureAlgorithm::ALL.map(SignatureAlgorithm::id),
        ["minhash-v1", "minhash-legacy-v1"]
    );
    assert_eq!(SignatureAlgorithm::MinHashV1.value_count(), 128);
    assert_eq!(SignatureAlgorithm::MinHashLegacyV1.value_count(), 128);
    for algorithm in SignatureAlgorithm::ALL {
        assert_eq!(SignatureAlgorithm::from_id(algorithm.id())?, algorithm);
        assert_eq!(algorithm.to_string().parse::<SignatureAlgorithm>()?, algorithm);
    }
    for id in [
        "minhash",
        "MinHash-v1",
        "minhash-v1 ",
        "minhash-v2",
        "minhash-affine32-v1",
        "minhash-v1-legacy",
        "legacy",
        "latest",
        "",
    ] {
        assert_eq!(
            SignatureAlgorithm::from_id(id),
            Err(Error::UnknownAlgorithm(id.to_owned())),
            "{id:?}"
        );
    }
    Ok(())
}

#[test]
fn bit_hash_and_signature_ids_are_told_apart() {
    for algorithm in SignatureAlgorithm::ALL {
        assert_eq!(Algorithm::from_id(algorithm.id()), Err(Error::NotABitHash(algorithm)));
        assert_eq!(
            format!("{algorithm}:{}", "00".repeat(512)).parse::<Hash>(),
            Err(Error::NotABitHash(algorithm))
        );
    }
    for algorithm in Algorithm::ALL {
        assert_eq!(
            SignatureAlgorithm::from_id(algorithm.id()),
            Err(Error::NotASignature(algorithm))
        );
    }
    assert_eq!(
        "simhash-v1:0000000000000000".parse::<Signature>(),
        Err(Error::NotASignature(Algorithm::SimHashV1))
    );
}

#[test]
fn signature_bytes_are_the_values_big_endian_in_order() -> legit_hashes::Result<()> {
    for algorithm in SignatureAlgorithm::ALL {
        let signature = counting_in(algorithm, 0x0102_0300);
        let bytes = signature.to_bytes();
        assert_eq!(bytes.len(), 512);
        assert_eq!(bytes[..8], [0x01, 0x02, 0x03, 0x00, 0x01, 0x02, 0x03, 0x01]);
        assert_eq!(bytes[508..], [0x01, 0x02, 0x03, 0x7f]);
        assert_eq!(Signature::from_bytes(algorithm, &bytes)?, signature);
    }
    Ok(())
}

#[test]
fn signature_hex_reads_as_the_values() -> legit_hashes::Result<()> {
    for algorithm in SignatureAlgorithm::ALL {
        let signature = counting_in(algorithm, 0xfffe_ff00);
        let hex = signature.to_hex();
        assert_eq!(hex.len(), 1024);
        assert_eq!(hex[..24], *"fffeff00fffeff01fffeff02");
        assert_eq!(Signature::from_hex(algorithm, &hex)?, signature);
        assert_eq!(Signature::from_hex(algorithm, &hex.to_uppercase())?, signature);
    }
    Ok(())
}

#[test]
fn the_signature_string_form_names_the_algorithm_and_round_trips() -> legit_hashes::Result<()> {
    for algorithm in SignatureAlgorithm::ALL {
        let signature = counting_in(algorithm, 7);
        let printed = signature.to_string();
        assert_eq!(printed, format!("{}:{}", algorithm.id(), signature.to_hex()));
        assert_eq!(printed.parse::<Signature>()?, signature);
        assert_eq!(signature.algorithm(), algorithm);
        assert_eq!(Signature::from_values(algorithm, signature.values())?, signature);
    }
    assert!(counting(7).to_string().starts_with("minhash-v1:"));
    assert!(
        counting_in(SignatureAlgorithm::MinHashLegacyV1, 7)
            .to_string()
            .starts_with("minhash-legacy-v1:")
    );
    Ok(())
}

#[test]
fn stored_signatures_of_the_two_definitions_never_read_as_each_other() -> legit_hashes::Result<()> {
    let v1 = minhash_v1(["stored", "hashes"]);
    let legacy = minhash_legacy_v1(["stored", "hashes"]);
    let (read_v1, read_legacy) = (
        v1.to_string().parse::<Signature>()?,
        legacy.to_string().parse::<Signature>()?,
    );
    assert_eq!(read_v1.algorithm(), SignatureAlgorithm::MinHashV1);
    assert_eq!(read_legacy.algorithm(), SignatureAlgorithm::MinHashLegacyV1);
    assert_eq!(
        read_v1.similarity(&read_legacy),
        Err(Error::SignatureMismatch {
            left: SignatureAlgorithm::MinHashV1,
            right: SignatureAlgorithm::MinHashLegacyV1,
        })
    );
    // The same values under each id are two different signatures...
    let values = counting_in(SignatureAlgorithm::MinHashLegacyV1, 7);
    let relabelled = Signature::from_values(SignatureAlgorithm::MinHashV1, values.values())?;
    assert_ne!(relabelled, values);
    assert_ne!(relabelled.to_string(), values.to_string());
    assert!(relabelled.matching(&values).is_err());
    // ...and the id is read exactly, so one never passes for the other.
    let hex = v1.to_hex();
    for id in ["minhash-legacy", "minhash-v1-legacy", "legacy-v1", "minhash-legacy-v1 "] {
        assert_eq!(
            format!("{id}:{hex}").parse::<Signature>(),
            Err(Error::UnknownAlgorithm(id.to_owned())),
            "{id:?}"
        );
    }
    Ok(())
}

#[test]
fn malformed_stored_signatures_are_errors() {
    for algorithm in SignatureAlgorithm::ALL {
        let length = |expected, actual| {
            Err(Error::SignatureLength {
                algorithm,
                expected,
                actual,
            })
        };
        assert_eq!(Signature::from_bytes(algorithm, &[0; 511]), length(512, 511));
        assert_eq!(Signature::from_bytes(algorithm, &[0; 513]), length(512, 513));
        assert_eq!(Signature::from_bytes(algorithm, &[]), length(512, 0));
        assert_eq!(Signature::from_hex(algorithm, &"0".repeat(1023)), length(1024, 1023));
        assert_eq!(Signature::from_hex(algorithm, &"0".repeat(16)), length(1024, 16));
        assert_eq!(Signature::from_values(algorithm, &[0; 127]), length(128, 127));
        assert_eq!(Signature::from_values(algorithm, &[0; 256]), length(128, 256));
        let mut bad = "0".repeat(1023);
        bad.push('g');
        assert_eq!(Signature::from_hex(algorithm, &bad), Err(Error::InvalidHex));
        assert_eq!(
            Signature::from_hex(algorithm, &format!("{}é", "0".repeat(1022))),
            Err(Error::InvalidHex)
        );
        assert_eq!(
            format!("{algorithm}:{}", "0".repeat(16)).parse::<Signature>(),
            length(1024, 16)
        );
    }
    assert_eq!(
        "ffffffff".repeat(128).parse::<Signature>(),
        Err(Error::MissingSeparator)
    );
    assert_eq!(
        format!("minhash-v2:{}", "0".repeat(1024)).parse::<Signature>(),
        Err(Error::UnknownAlgorithm("minhash-v2".to_owned()))
    );
}

#[test]
fn band_counts_that_dont_divide_the_values_are_errors() -> legit_hashes::Result<()> {
    for algorithm in SignatureAlgorithm::ALL {
        let signature = counting_in(algorithm, 0);
        for bands in [1, 2, 4, 8, 16, 32, 64, 128] {
            let keys = signature.band_keys(bands)?;
            assert_eq!(keys.len(), bands as usize);
            assert_eq!(signature.band_keys_i64(bands)?.len(), bands as usize);
        }
        for bands in [0, 3, 5, 6, 7, 12, 20, 96, 127, 129, 256, u32::MAX] {
            let error = Error::BandCount { bands, values: 128 };
            assert_eq!(signature.band_keys(bands), Err(error.clone()), "{bands} bands");
            assert_eq!(signature.band_keys_i64(bands), Err(error));
        }
    }
    Ok(())
}

#[test]
fn signed_band_keys_share_the_unsigned_bit_patterns() -> legit_hashes::Result<()> {
    for minhash in &MINHASHES {
        let signature = minhash.of(["a", "b", "c"]);
        let unsigned = signature.band_keys(64)?;
        let signed = signature.band_keys_i64(64)?;
        for (u, s) in unsigned.iter().zip(&signed) {
            assert_eq!(u.to_be_bytes(), s.to_be_bytes());
        }
        // A key with its top bit set is negative, so the column takes the full range...
        assert!(signed.iter().any(|&key| key < 0));
    }
    Ok(())
}

#[test]
fn empty_signatures_say_so() -> legit_hashes::Result<()> {
    for minhash in &MINHASHES {
        let empty = minhash.empty();
        assert!(empty.is_empty());
        assert_eq!(empty.values(), [u32::MAX; 128]);
        // Two empty sets estimate 1.0, as datasketch's do, so callers check is_empty first...
        assert_eq!(empty.similarity(&minhash.empty())?, 1.0);
        assert!(!minhash.of([""]).is_empty());
        assert!(!counting_in(minhash.algorithm, 0).is_empty());
        let mut almost = [u32::MAX; 128];
        almost[127] = u32::MAX - 1;
        assert!(!Signature::from_values(minhash.algorithm, &almost)?.is_empty());
        assert_eq!(minhash.of(["a"]).similarity(&empty)?, 0.0);
    }
    Ok(())
}

#[test]
fn signature_error_messages_say_what_went_wrong() {
    let messages = [
        (
            Error::NotABitHash(SignatureAlgorithm::MinHashV1),
            "`minhash-v1` makes signatures, not bit hashes; read it as a `Signature`",
        ),
        (
            Error::NotASignature(Algorithm::SimHashV1),
            "`simhash-v1` makes bit hashes, not signatures; read it as a `Hash`",
        ),
        (
            Error::NotABitHash(SignatureAlgorithm::MinHashLegacyV1),
            "`minhash-legacy-v1` makes signatures, not bit hashes; read it as a `Signature`",
        ),
        (
            Error::SignatureMismatch {
                left: SignatureAlgorithm::MinHashV1,
                right: SignatureAlgorithm::MinHashLegacyV1,
            },
            "can't compare signatures of different algorithms, `minhash-v1` and `minhash-legacy-v1`",
        ),
        (
            Error::SignatureLength {
                algorithm: SignatureAlgorithm::MinHashV1,
                expected: 512,
                actual: 4,
            },
            "`minhash-v1` signatures are `1024` hex digits, `512` bytes or `128` values long, not `4`",
        ),
        (
            Error::SignatureLength {
                algorithm: SignatureAlgorithm::MinHashLegacyV1,
                expected: 1024,
                actual: 4,
            },
            "`minhash-legacy-v1` signatures are `1024` hex digits, `512` bytes or `128` values long, not `4`",
        ),
        (
            Error::BandCount { bands: 3, values: 128 },
            "can't split `128` values into `3` equal bands; use a divisor of `128`",
        ),
    ];
    for (error, message) in messages {
        assert_eq!(error.to_string(), message);
    }
}

#[cfg(feature = "serde")]
#[test]
fn signatures_and_their_algorithms_serialize_as_their_string_forms() -> Result<(), serde_json::Error> {
    for minhash in &MINHASHES {
        let signature = minhash.of(["a", "b"]);
        let json = serde_json::to_string(&signature)?;
        assert_eq!(json, format!("\"{signature}\""));
        assert_eq!(serde_json::from_str::<Signature>(&json)?, signature);
        assert!(serde_json::from_str::<Hash>(&json).is_err());
    }
    let signature = minhash_v1(["a", "b"]);
    let json = serde_json::to_string(&signature)?;
    assert!(json.starts_with("\"minhash-v1:"));

    assert_eq!(serde_json::to_string(&SignatureAlgorithm::MinHashV1)?, "\"minhash-v1\"");
    assert_eq!(
        serde_json::from_str::<SignatureAlgorithm>("\"minhash-v1\"")?,
        SignatureAlgorithm::MinHashV1
    );
    assert_eq!(
        serde_json::to_string(&SignatureAlgorithm::MinHashLegacyV1)?,
        "\"minhash-legacy-v1\""
    );
    assert_eq!(
        serde_json::from_str::<SignatureAlgorithm>("\"minhash-legacy-v1\"")?,
        SignatureAlgorithm::MinHashLegacyV1
    );

    let error = serde_json::from_str::<Signature>("\"minhash-v1:00\"").unwrap_err();
    assert!(error.to_string().contains("`minhash-v1` signatures are"), "{error}");
    assert!(serde_json::from_str::<Signature>(&format!("\"{}\"", legit_hashes::simhash_v1([("a", 1)]))).is_err());
    assert!(serde_json::from_str::<Hash>(&json).is_err());
    assert!(serde_json::from_str::<Signature>("42").is_err());
    assert!(serde_json::from_str::<SignatureAlgorithm>("\"simhash-v1\"").is_err());
    Ok(())
}

#[test]
fn signature_debug_shows_the_algorithm_and_the_values() {
    let debug = format!("{:?}", counting(0));
    assert!(
        debug.starts_with("Signature { algorithm: MinHashV1, values: [0, 1, 2,"),
        "{debug}"
    );
}
