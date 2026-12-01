//! The stored forms of a hash and its algorithm, chunk keys, and every error.

use legit_hashes::{Algorithm, Error, Hash, Luma, LumaBuf, MAX_DIMENSION, average_v1, shingles_v1};

fn average(hex: &str) -> Hash {
    Hash::from_hex(Algorithm::AverageV1, hex).expect("the test hex is valid")
}

#[test]
fn algorithms_have_stable_ids_and_widths() -> legit_hashes::Result<()> {
    let ids = Algorithm::ALL.map(Algorithm::id);
    assert_eq!(ids, ["average-v1", "difference-v1", "perceptual-v1", "simhash-v1"]);
    for algorithm in Algorithm::ALL {
        assert_eq!(algorithm.bits(), 64);
        assert_eq!(Algorithm::from_id(algorithm.id())?, algorithm);
        assert_eq!(algorithm.to_string().parse::<Algorithm>()?, algorithm);
    }
    assert!(Algorithm::PerceptualV1.is_image());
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

    for algorithm in Algorithm::ALL {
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
