//! Tier A: each definition against values worked out by hand, or by a naive second implementation
//! in `support`.

use std::f64::consts::PI;
use std::hash::Hasher;

use legit_hashes::{
    Algorithm, Error, Luma, LumaBuf, MinHashLegacyV1, MinHashV1, Rgba, RgbaBuf, SignatureAlgorithm, average_v1,
    blockhash_v1, difference_v1, luma_v1, minhash_legacy_v1, minhash_legacy_v1_shingles, minhash_v1,
    minhash_v1_shingles, pdq_v1, pdq_v1_luma, perceptual_v1, shingles_v1, simhash_v1, words_v1,
};
use sha1::{Digest, Sha1};
use siphasher::sip::SipHasher24;

use crate::support::{self, MINHASHES, Rng};

#[test]
fn luma_follows_the_integer_601_formula() {
    // (19595 * 255 + 32768) >> 16 = 5029493 >> 16 = 76, and so on...
    assert_eq!(luma_v1(255, 0, 0), 76);
    assert_eq!(luma_v1(0, 255, 0), 150);
    assert_eq!(luma_v1(0, 0, 255), 29);
    assert_eq!(luma_v1(255, 255, 255), 255);
    assert_eq!(luma_v1(0, 0, 0), 0);
    // 19595 * 12 + 38470 * 200 + 7471 * 99 + 32768 = 8701537, and 8701537 >> 16 = 132...
    assert_eq!(luma_v1(12, 200, 99), 132);
}

#[test]
fn grey_pixels_keep_their_value() {
    for value in 0..=255 {
        assert_eq!(luma_v1(value, value, value), value);
    }
}

#[test]
fn rgb_and_rgba_images_convert_pixel_by_pixel_ignoring_alpha() -> legit_hashes::Result<()> {
    let rgb = [255, 0, 0, 0, 255, 0, 0, 0, 255, 12, 200, 99];
    assert_eq!(LumaBuf::from_rgb8_v1(2, 2, &rgb)?.pixels(), [76, 150, 29, 132]);

    let rgba = [255, 0, 0, 0, 0, 255, 0, 128, 0, 0, 255, 255, 12, 200, 99, 7];
    assert_eq!(LumaBuf::from_rgba8_v1(2, 2, &rgba)?.pixels(), [76, 150, 29, 132]);
    Ok(())
}

#[test]
fn downscaling_to_the_same_size_changes_nothing() -> legit_hashes::Result<()> {
    let pixels = Rng::new(1).bytes(7 * 5);
    let same = Luma::new(7, 5, &pixels)?.downscale_v1(7, 5)?;
    assert_eq!(same.pixels(), pixels);
    Ok(())
}

#[test]
fn two_by_two_to_one_pixel_is_the_rounded_mean() -> legit_hashes::Result<()> {
    let one =
        |pixels: [u8; 4]| -> legit_hashes::Result<u8> { Ok(Luma::new(2, 2, &pixels)?.downscale_v1(1, 1)?.pixels()[0]) };
    // 101 / 4 = 25.25...
    assert_eq!(one([10, 20, 30, 41])?, 25);
    // 2 / 4 = 0.5 rounds up, 1 / 4 = 0.25 rounds down, 3 / 4 = 0.75 rounds up...
    assert_eq!(one([0, 0, 1, 1])?, 1);
    assert_eq!(one([0, 0, 0, 1])?, 0);
    assert_eq!(one([0, 1, 1, 1])?, 1);
    Ok(())
}

#[test]
fn an_integer_ratio_averages_whole_blocks() -> legit_hashes::Result<()> {
    let pixels = [0, 4, 8, 12, 1, 5, 9, 13];
    // (0 + 4 + 1 + 5) / 4 = 2.5 rounds to 3; (8 + 12 + 9 + 13) / 4 = 10.5 rounds to 11...
    assert_eq!(Luma::new(4, 2, &pixels)?.downscale_v1(2, 1)?.pixels(), [3, 11]);
    Ok(())
}

#[test]
fn three_to_two_weights_the_middle_pixel_by_its_overlap() -> legit_hashes::Result<()> {
    let pixels = [10, 20, 30, 40, 50, 60, 70, 80, 90];
    // A source pixel is 2 units, a target pixel 3, so each axis weighs [2, 1, 0] and [0, 1, 2],
    // and T = 9. Top left: 2 * (2 * 10 + 20) + (2 * 40 + 50) = 210, (210 + 4) / 9 = 23. Top
    // right: 2 * (20 + 2 * 30) + (50 + 2 * 60) = 330, 37. Bottom left: (2 * 40 + 50) +
    // 2 * (2 * 70 + 80) = 570, 63. Bottom right: (50 + 2 * 60) + 2 * (80 + 2 * 90) = 690, 77...
    assert_eq!(Luma::new(3, 3, &pixels)?.downscale_v1(2, 2)?.pixels(), [23, 37, 63, 77]);
    Ok(())
}

#[test]
fn enlarging_follows_from_the_same_formula() -> legit_hashes::Result<()> {
    assert_eq!(Luma::new(1, 1, &[7])?.downscale_v1(2, 2)?.pixels(), [7, 7, 7, 7]);
    // A source pixel is 3 units, a target pixel 2: the middle target pixel is half of each...
    assert_eq!(Luma::new(2, 1, &[0, 90])?.downscale_v1(3, 1)?.pixels(), [0, 45, 90]);
    Ok(())
}

#[test]
fn enlarging_a_long_thin_image_crosswise_averages_it() -> legit_hashes::Result<()> {
    // One column of 65,535 pixels to one row of 65,535: every target pixel covers the whole
    // column, so each is the column's rounded mean...
    let pixels = support::luma(1, 65_535, |_, y| if y % 2 == 1 { 200 } else { 0 });
    let resized = Luma::new(1, 65_535, &pixels)?.downscale_v1(65_535, 1)?;
    // 32,767 odd rows of 200: (6,553,400 + 32,767) / 65,535 = 100...
    assert!(resized.pixels().iter().all(|&pixel| pixel == 100));
    assert_eq!(resized.width(), 65_535);
    Ok(())
}

#[test]
fn the_downscale_matches_a_per_unit_square_average() -> legit_hashes::Result<()> {
    let mut rng = Rng::new(2);
    for _ in 0..300 {
        let (width, height) = (1 + rng.below(13) as u32, 1 + rng.below(13) as u32);
        let (target_width, target_height) = (1 + rng.below(11) as u32, 1 + rng.below(11) as u32);
        let pixels = rng.bytes((width * height) as usize);
        let resized = Luma::new(width, height, &pixels)?.downscale_v1(target_width, target_height)?;
        assert_eq!(
            resized.pixels(),
            support::naive_downscale(&pixels, width, height, target_width, target_height),
            "{width}x{height} to {target_width}x{target_height}"
        );
    }
    Ok(())
}

#[test]
fn average_sets_the_bits_strictly_above_the_mean() -> legit_hashes::Result<()> {
    // Rows 0-1 are 50, rows 2-5 are 100 and rows 6-7 are 150: the mean is exactly 100, and the
    // pixels equal to it stay clear...
    let pixels = support::luma(8, 8, |_, y| match y {
        0 | 1 => 50,
        2..=5 => 100,
        _ => 150,
    });
    assert_eq!(average_v1(Luma::new(8, 8, &pixels)?).to_hex(), "000000000000ffff");

    let flat = [77; 64];
    assert_eq!(average_v1(Luma::new(8, 8, &flat)?).to_hex(), "0000000000000000");
    Ok(())
}

#[test]
fn average_bits_run_row_by_row_from_the_most_significant() -> legit_hashes::Result<()> {
    let mut pixels = [0; 64];
    pixels[0] = 255;
    assert_eq!(average_v1(Luma::new(8, 8, &pixels)?).to_hex(), "8000000000000000");
    let mut pixels = [0; 64];
    pixels[63] = 255;
    assert_eq!(average_v1(Luma::new(8, 8, &pixels)?).to_hex(), "0000000000000001");
    let mut pixels = [0; 64];
    pixels[9] = 255;
    assert_eq!(average_v1(Luma::new(8, 8, &pixels)?).to_hex(), "0040000000000000");
    Ok(())
}

#[test]
fn average_reduces_a_larger_image_first() -> legit_hashes::Result<()> {
    // 16x16 with the right half bright reduces to 8x8 with the right half bright...
    let pixels = support::luma(16, 16, |x, _| if x >= 8 { 200 } else { 10 });
    assert_eq!(average_v1(Luma::new(16, 16, &pixels)?).to_hex(), "0f0f0f0f0f0f0f0f");
    Ok(())
}

#[test]
fn difference_sets_a_bit_only_when_the_right_neighbour_is_brighter() -> legit_hashes::Result<()> {
    let ramp = support::luma(9, 8, |x, _| (x * 25) as u8);
    assert_eq!(difference_v1(Luma::new(9, 8, &ramp)?).to_hex(), "ffffffffffffffff");

    let mirrored = support::luma(9, 8, |x, _| (200 - x * 25) as u8);
    assert_eq!(difference_v1(Luma::new(9, 8, &mirrored)?).to_hex(), "0000000000000000");

    // Equal neighbours stay clear: each row compares 10=10, 10<20, 20=20, ... giving 01010101...
    let steps = support::luma(9, 8, |x, _| (10 + x / 2 * 10) as u8);
    assert_eq!(difference_v1(Luma::new(9, 8, &steps)?).to_hex(), "5555555555555555");

    // Only the first row's first pair rises...
    let mut first = [50; 72];
    first[1] = 60;
    assert_eq!(difference_v1(Luma::new(9, 8, &first)?).to_hex(), "8000000000000000");
    Ok(())
}

#[test]
fn perceptual_matches_a_textbook_dct_and_a_sorted_median() -> legit_hashes::Result<()> {
    let mut rng = Rng::new(3);
    for _ in 0..8 {
        let pixels = rng.bytes(32 * 32);
        let expected = support::naive_median_bits(&support::naive_dct(&pixels));
        let hash = perceptual_v1(Luma::new(32, 32, &pixels)?);
        assert_eq!(hash.to_u64()?, expected);
        // 64 distinct coefficients and a strict median leave exactly half the bits set...
        assert_eq!(expected.count_ones(), 32);
    }
    Ok(())
}

#[test]
fn perceptual_reduces_a_larger_image_first() -> legit_hashes::Result<()> {
    let pixels = Rng::new(4).bytes(80 * 50);
    let reduced = support::naive_downscale(&pixels, 80, 50, 32, 32);
    let expected = support::naive_median_bits(&support::naive_dct(&reduced));
    assert_eq!(perceptual_v1(Luma::new(80, 50, &pixels)?).to_u64()?, expected);
    Ok(())
}

#[test]
fn perceptual_keeps_the_dc_term_as_the_first_bit() -> legit_hashes::Result<()> {
    // A bright image has a large DC coefficient, far above the median of the other frequencies...
    let pixels = Rng::new(5)
        .bytes(32 * 32)
        .into_iter()
        .map(|p| 200 + p % 32)
        .collect::<Vec<u8>>();
    let hash = perceptual_v1(Luma::new(32, 32, &pixels)?);
    assert_eq!(hash.as_bytes()[0] >> 7, 1);
    Ok(())
}

/// The `perceptual-v1` hash of a vertical tricolour, black, red and yellow: stripe `i` starts at
/// column `i * width / 3`, rounded down.
fn tricolour(width: u32, height: u32) -> legit_hashes::Result<String> {
    let colours = [[0, 0, 0], [221, 0, 0], [255, 206, 0]];
    let stripe = |x: u32| (1..3).filter(|i| x >= i * width / 3).count();
    let rgb: Vec<u8> = (0..height)
        .flat_map(|_| 0..width)
        .flat_map(|x| colours[stripe(x)])
        .collect();
    Ok(perceptual_v1(LumaBuf::from_rgb8_v1(width, height, &rgb)?.view()).to_hex())
}

#[test]
fn perceptual_gives_a_flag_the_same_hash_at_any_size_that_keeps_its_stripes() -> legit_hashes::Result<()> {
    // The reductions are constant down every column, so 56 coefficients are exactly 0, and so is
    // the median: the hash is the signs of the first row. A width divisible by 3 puts the stripe
    // edges a third of the way across, at 10⅔ and 21⅓ reduced columns, so the two columns they
    // cross average the same shares of each colour at every such size...
    let small = tricolour(300, 180)?;
    assert_eq!(small, "a400000000000000");
    for (width, height) in [(900, 540), (1200, 720), (3, 2), (96, 1)] {
        assert_eq!(tricolour(width, height)?, small, "{width}×{height}");
    }

    // ...but 1000 isn't divisible by 3. Its stripes are 333, 333 and 334 pixels, so the edges fall
    // at 10.656 and 21.312 reduced columns, and the two columns that cross them reduce to 23 and
    // 156 where 300 wide gives 22 and 153. Two first-row coefficients lie close enough to 0 that
    // this turns them positive. ImageHash 4.3.2 gives the same bits for each reduction.
    assert_eq!(tricolour(1000, 600)?, "b600000000000000");
    Ok(())
}

#[test]
fn the_image_algorithms_dispatch_by_variant() -> legit_hashes::Result<()> {
    let pixels = Rng::new(6).bytes(40 * 30);
    let image = Luma::new(40, 30, &pixels)?;
    assert_eq!(Algorithm::AverageV1.hash_luma(image)?, average_v1(image));
    assert_eq!(Algorithm::DifferenceV1.hash_luma(image)?, difference_v1(image));
    assert_eq!(Algorithm::PerceptualV1.hash_luma(image)?, perceptual_v1(image));
    Ok(())
}

/// SipHash-2-4 of `bytes` under the key `(0, 0)`, straight from `siphasher`.
fn sip(bytes: &[u8]) -> u64 {
    let mut hasher = SipHasher24::new_with_keys(0, 0);
    hasher.write(bytes);
    hasher.finish()
}

#[test]
fn one_feature_gives_its_own_siphash() -> legit_hashes::Result<()> {
    assert_eq!(simhash_v1([("a", 1)]).to_u64()?, sip(b"a"));
    assert_eq!(simhash_v1([("a", 7)]).to_u64()?, sip(b"a"));
    Ok(())
}

#[test]
fn two_or_three_features_vote_bit_by_bit() -> legit_hashes::Result<()> {
    let (a, b, c) = (sip(b"a"), sip(b"b"), sip(b"c"));
    // Weights 2 and 1: each sum is ±2 ± 1, whose sign is the heavier feature's...
    assert_eq!(simhash_v1([("a", 2), ("b", 1)]).to_u64()?, a);
    // Equal weights: a sum is 2, 0 or -2, and 0 isn't above 0, so both must agree...
    assert_eq!(simhash_v1([("a", 1), ("b", 1)]).to_u64()?, a & b);
    // Three equal weights: the majority...
    assert_eq!(
        simhash_v1([("a", 1), ("b", 1), ("c", 1)]).to_u64()?,
        a & b | a & c | b & c
    );
    Ok(())
}

#[test]
fn repeated_features_add_and_zero_weights_count_for_nothing() {
    assert_eq!(
        simhash_v1([("a", 1), ("b", 1), ("a", 1)]),
        simhash_v1([("a", 2), ("b", 1)])
    );
    assert_eq!(simhash_v1([("a", 1), ("z", 0)]), simhash_v1([("a", 1)]));
    assert_eq!(simhash_v1([("a", 3), ("b", 5)]), simhash_v1([("a", 300), ("b", 500)]));
}

#[test]
fn no_features_give_the_all_zero_hash() {
    assert_eq!(
        simhash_v1(std::iter::empty::<(&str, u32)>()).to_hex(),
        "0000000000000000"
    );
    assert_eq!(simhash_v1([("a", 0)]).to_hex(), "0000000000000000");
    assert_eq!(
        simhash_v1(words_v1(" ,.; ").map(|word| (word, 1))).to_hex(),
        "0000000000000000"
    );
}

#[test]
fn simhash_is_stored_big_endian_so_its_hex_reads_as_the_value() {
    let hash = simhash_v1([("a", 1)]);
    assert_eq!(hash.to_hex(), format!("{:016x}", sip(b"a")));
    assert_eq!(hash.as_bytes(), sip(b"a").to_be_bytes());
}

#[test]
fn the_words_tokeniser_splits_on_ascii_whitespace_and_punctuation_only() {
    let words = |text: &str| words_v1(text).collect::<Vec<_>>();
    assert_eq!(words("Hello, World!"), ["hello", "world"]);
    assert_eq!(words("  don't__stop\t\r\n\x0cnow "), ["don", "t", "stop", "now"]);
    // Only ASCII letters are lower-cased; other characters, even other whitespace, are kept...
    assert_eq!(words("ÉCOLE École"), ["École", "École"]);
    assert_eq!(words("a\u{a0}b c\u{b}d"), ["a\u{a0}b", "c\u{b}d"]);
    assert_eq!(words("x—y «z»"), ["x—y", "«z»"]);
    assert_eq!(words("the the"), ["the", "the"]);
    assert!(words("").is_empty());
    assert!(words("... !!!").is_empty());
}

#[test]
fn the_shingles_tokeniser_takes_every_window_of_characters() -> legit_hashes::Result<()> {
    fn shingles(text: &str, size: usize) -> legit_hashes::Result<Vec<&str>> {
        Ok(shingles_v1(text, size)?.collect())
    }
    let text = "abcd";
    assert_eq!(shingles(text, 2)?, ["ab", "bc", "cd"]);
    assert_eq!(shingles(text, 4)?, ["abcd"]);
    assert_eq!(shingles(text, 1)?, ["a", "b", "c", "d"]);
    // A shorter text is one shingle, an empty one none...
    assert_eq!(shingles("ab", 5)?, ["ab"]);
    assert!(shingles("", 3)?.is_empty());
    // Windows count characters, not bytes, and keep case and spaces...
    assert_eq!(shingles("Aé b", 2)?, ["Aé", "é ", " b"]);
    assert_eq!(shingles_v1(text, 2)?.len(), 3);
    Ok(())
}

/// The tokeniser's windows, taken the plain way: every character boundary in a vector, and each
/// shingle the bytes between boundary `i` and boundary `i + size`.
fn naive_shingles(text: &str, size: usize) -> Vec<&str> {
    let mut boundaries: Vec<usize> = text.char_indices().map(|(index, _)| index).collect();
    boundaries.push(text.len());
    let chars = boundaries.len() - 1;
    if chars == 0 {
        return Vec::new();
    }
    let size = size.min(chars);
    (0..=chars - size)
        .map(|i| &text[boundaries[i]..boundaries[i + size]])
        .collect()
}

#[test]
fn the_shingles_tokeniser_gives_the_windows_of_its_definition() -> legit_hashes::Result<()> {
    let texts = [
        "",
        "a",
        "ab",
        "The quick brown fox",
        "crème brûlée",
        "日本語のテキスト",
        "a\u{1F600}b\u{10FFFF}c\u{80}\u{7FF}\u{800}\u{FFFF}\u{10000}",
        "  spaces\tand\nlines  ",
    ];
    for text in texts {
        for size in 1..=text.chars().count() + 2 {
            let expected = naive_shingles(text, size);
            let mut shingles = shingles_v1(text, size)?;
            for left in (0..=expected.len()).rev() {
                assert_eq!(shingles.size_hint(), (left, Some(left)), "{text:?} {size}");
                let next = shingles.next();
                assert_eq!(next, expected.get(expected.len() - left).copied(), "{text:?} {size}");
            }
            assert_eq!(shingles.next(), None, "{text:?} {size}: the iterator stays done");
        }
    }
    Ok(())
}

#[test]
fn shingle_and_word_features_hash_their_utf8_bytes() -> legit_hashes::Result<()> {
    let (cre, rem) = (sip("crè".as_bytes()), sip("rèm".as_bytes()));
    let hash = simhash_v1(shingles_v1("crèm", 3)?.map(|shingle| (shingle, 1)));
    assert_eq!(hash.to_u64()?, cre & rem);
    Ok(())
}

/// The 16×16 PDQ frequencies of a 64×64 image the textbook way, in `f64` with `f64::cos`:
/// `B[i][j] = Σ D[i][k] · A[k][l] · D[j][l]`, `D[i][k] = sqrt(2 / 64) · cos(π / 128 · (i + 1) · (2k + 1))`.
fn naive_pdq_coefficients(levels: &[u8]) -> Vec<f64> {
    let d = |i: usize, k: usize| (2.0_f64 / 64.0).sqrt() * (PI / 128.0 * (i + 1) as f64 * (2 * k + 1) as f64).cos();
    let mut coefficients = Vec::with_capacity(256);
    for i in 0..16 {
        for j in 0..16 {
            let mut sum = 0.0;
            for k in 0..64 {
                for l in 0..64 {
                    sum += d(i, k) * f64::from(levels[k * 64 + l]) * d(j, l);
                }
            }
            coefficients.push(sum);
        }
    }
    coefficients
}

/// Meta's hex for a set of bits: bit `k` is worth `2^k` in a 256-bit number, printed big-endian.
fn meta_hex(bits: &[bool]) -> String {
    let binary: String = bits.iter().rev().map(|&bit| if bit { '1' } else { '0' }).collect();
    binary_to_hex(&binary)
}

/// A string of `0` and `1`, four to a hex digit.
fn binary_to_hex(binary: &str) -> String {
    let (nibbles, _) = binary.as_bytes().as_chunks::<4>();
    nibbles
        .iter()
        .map(|nibble| {
            let value = nibble.iter().fold(0, |value, &bit| value << 1 | u32::from(bit == b'1'));
            char::from_digit(value, 16).expect("a nibble is a hex digit")
        })
        .collect()
}

#[test]
fn pdq_matches_a_textbook_dct_and_a_sorted_median() -> legit_hashes::Result<()> {
    let mut rng = Rng::new(40);
    for _ in 0..4 {
        let levels = rng.bytes(64 * 64);
        let coefficients = naive_pdq_coefficients(&levels);
        let mut sorted = coefficients.clone();
        sorted.sort_by(|a, b| a.partial_cmp(b).expect("the coefficients are finite"));
        // The reference's median is the 128th smallest coefficient; the bits above it are set.
        // The next one up must be clear of it by more than `f32` rounding could move either...
        let median = sorted[127];
        assert!(sorted[128] - median > 0.01, "{} against {median}", sorted[128]);
        let bits: Vec<bool> = coefficients.iter().map(|&value| value > median).collect();

        let pdq = pdq_v1_luma(Luma::new(64, 64, &levels)?);
        assert_eq!(pdq.hash.to_hex(), meta_hex(&bits));
        assert_eq!(
            pdq.hash.as_bytes().iter().map(|byte| byte.count_ones()).sum::<u32>(),
            128
        );
    }
    Ok(())
}

#[test]
fn pdq_quality_counts_the_strong_steps_between_neighbours() -> legit_hashes::Result<()> {
    // Steps of 0 to 10 levels, only some of them large enough to count. For a 64×64 image the
    // reduction is the image itself, so the score is the integer formula of the definition...
    let levels = support::luma(64, 64, |x, y| (x / 4 * 7 + y / 8 * 10 + (x + y) % 3) as u8);
    let step = |u: u8, v: u8| (i32::from(u) - i32::from(v)) * 100 / 255;
    let mut sum = 0;
    for y in 0..64 {
        for x in 0..64 {
            if y < 63 {
                sum += step(levels[y * 64 + x], levels[(y + 1) * 64 + x]).abs();
            }
            if x < 63 {
                sum += step(levels[y * 64 + x], levels[y * 64 + x + 1]).abs();
            }
        }
    }
    let expected = (sum / 90).min(100);
    assert!((1..100).contains(&expected), "a score between the extremes: {expected}");
    assert_eq!(i32::from(pdq_v1_luma(Luma::new(64, 64, &levels)?).quality), expected);

    // A flat image has no steps, and noise saturates the score...
    assert_eq!(pdq_v1_luma(Luma::new(64, 64, &[90; 64 * 64])?).quality, 0);
    assert_eq!(
        pdq_v1_luma(Luma::new(64, 64, &Rng::new(41).bytes(64 * 64))?).quality,
        100
    );
    Ok(())
}

#[test]
fn pdq_of_an_image_under_five_pixels_a_side_is_all_zeros() -> legit_hashes::Result<()> {
    let zeros = "0".repeat(64);
    for (width, height) in [(1, 1), (4, 4), (4, 300), (300, 4)] {
        let rgba = Rng::new(42).bytes(width * height * 4);
        let pdq = pdq_v1(Rgba::new(width as u32, height as u32, &rgba)?);
        assert_eq!((pdq.hash.to_hex(), pdq.quality), (zeros.clone(), 0), "{width}×{height}");
        let grey = pdq_v1_luma(Luma::new(width as u32, height as u32, &rgba[..width * height])?);
        assert_eq!(grey.hash.to_hex(), zeros);
    }
    let five = pdq_v1(Rgba::new(5, 5, &Rng::new(43).bytes(100))?);
    assert_ne!(five.hash.to_hex(), zeros);
    Ok(())
}

#[test]
fn pdq_ignores_alpha() -> legit_hashes::Result<()> {
    let mut rgba = Rng::new(44).bytes(80 * 60 * 4);
    let pdq = pdq_v1(Rgba::new(80, 60, &rgba)?);
    for (i, sample) in rgba.iter_mut().enumerate() {
        if i % 4 == 3 {
            *sample = (i % 7) as u8;
        }
    }
    assert_eq!(pdq_v1(Rgba::new(80, 60, &rgba)?), pdq);
    Ok(())
}

/// The value of an RGBA pixel to blockhash: `R + G + B`, or 765 when it's fully transparent.
fn block_value(pixel: &[u8]) -> f64 {
    if pixel[3] == 0 {
        765.0
    } else {
        pixel[..3].iter().map(|&sample| f64::from(sample)).sum()
    }
}

/// The 256 block values of an image at least 16 pixels a side, the direct way: each pixel's value
/// times the area of it that lies in each block, blocks `width / 16` by `height / 16` pixels.
fn naive_block_values(rgba: &[u8], width: u32, height: u32) -> Vec<f64> {
    let (block_width, block_height) = (f64::from(width) / 16.0, f64::from(height) / 16.0);
    let overlap =
        |start: f64, end: f64, pixel: u32| (end.min(f64::from(pixel + 1)) - start.max(f64::from(pixel))).max(0.0);
    let mut blocks = vec![0.0; 256];
    for (index, block) in blocks.iter_mut().enumerate() {
        let (top, left) = ((index / 16) as f64 * block_height, (index % 16) as f64 * block_width);
        for y in 0..height {
            let along_y = overlap(top, top + block_height, y);
            for x in 0..width {
                let i = ((y * width + x) * 4) as usize;
                *block += block_value(&rgba[i..i + 4]) * along_y * overlap(left, left + block_width, x);
            }
        }
    }
    blocks
}

/// The bits blockhash sets for 256 block values: each band of four rows against its median.
fn naive_block_bits(blocks: &[f64], width: u32, height: u32) -> String {
    let half = f64::from(width) * f64::from(height) / 256.0 * 384.0;
    let mut bits = String::new();
    for band in blocks.chunks(64) {
        let mut sorted = band.to_vec();
        sorted.sort_by(|a, b| a.partial_cmp(b).expect("the values are finite"));
        let median = (sorted[31] + sorted[32]) / 2.0;
        for &value in band {
            let set = value > median || ((value - median).abs() < 1.0 && median > half);
            bits.push(if set { '1' } else { '0' });
        }
    }
    binary_to_hex(&bits)
}

#[test]
fn blockhash_matches_a_direct_area_weighted_block_sum() -> legit_hashes::Result<()> {
    let mut rng = Rng::new(45);
    for round in 0..60 {
        let (width, height) = (16 + rng.below(70) as u32, 16 + rng.below(70) as u32);
        let mut rgba = rng.bytes((width * height * 4) as usize);
        // Every third image has some fully transparent pixels...
        if round % 3 == 0 {
            for alpha in rgba.iter_mut().skip(3).step_by(4) {
                *alpha = if *alpha < 40 { 0 } else { *alpha };
            }
        }
        let expected = naive_block_bits(&naive_block_values(&rgba, width, height), width, height);
        assert_eq!(
            blockhash_v1(Rgba::new(width, height, &rgba)?).to_hex(),
            expected,
            "{width}×{height}"
        );
    }
    Ok(())
}

#[test]
fn blockhash_breaks_ties_with_the_median_by_its_brightness() -> legit_hashes::Result<()> {
    let flat = |rgba: [u8; 4]| -> legit_hashes::Result<String> {
        let pixels: Vec<u8> = rgba.repeat(32 * 32);
        Ok(blockhash_v1(Rgba::new(32, 32, &pixels)?).to_hex())
    };
    let (zeros, ones) = ("0".repeat(64), "f".repeat(64));
    // Every block equals the median, so the median's brightness decides: mid-grey, 384 a pixel,
    // isn't above half and stays clear; one level more is...
    assert_eq!(flat([0, 0, 0, 255])?, zeros);
    assert_eq!(flat([128, 128, 128, 255])?, zeros);
    assert_eq!(flat([128, 128, 129, 255])?, ones);
    assert_eq!(flat([255, 255, 255, 255])?, ones);
    // ...and a transparent pixel is white, whatever its colour.
    assert_eq!(flat([0, 0, 0, 0])?, ones);
    assert_eq!(flat([0, 0, 0, 1])?, zeros);
    Ok(())
}

/// The number of bits set in each band of four block rows.
fn bits_per_band(hash: &legit_hashes::Hash) -> Vec<u32> {
    hash.as_bytes()
        .chunks(8)
        .map(|band| band.iter().map(|byte| byte.count_ones()).sum())
        .collect()
}

#[test]
fn blockhash_sets_half_of_each_band_when_its_values_are_distinct() -> legit_hashes::Result<()> {
    // 16×16 pixels, one a block. Each band's 64 values are distinct even sums, so none but the
    // one above the median lies within 1 of it, and exactly 32 bits are set, whatever the
    // median's brightness...
    let mut rng = Rng::new(46);
    for _ in 0..200 {
        let mut rgba = Vec::with_capacity(16 * 16 * 4);
        for _ in 0..4 {
            let mut sums: Vec<u32> = (0..383).map(|i| 2 * i).collect();
            for i in 0..64 {
                let j = i + rng.below(383 - i as u64) as usize;
                sums.swap(i, j);
            }
            for &sum in &sums[..64] {
                let channel = |low: u32| (sum.saturating_sub(low)).min(255) as u8;
                rgba.extend_from_slice(&[channel(0), channel(255), channel(510), 255]);
            }
        }
        let hash = blockhash_v1(Rgba::new(16, 16, &rgba)?);
        assert_eq!(bits_per_band(&hash), [32, 32, 32, 32], "{}", hash.to_hex());
    }

    // The exception: 64 distinct bright blocks, 1 apart, so the one just below the median lies
    // within 1 of it, and the median is above mid-grey. Its bit is set too, 33 in all...
    let band: Vec<u8> = (0..16 * 16)
        .flat_map(|i| [255, 255, (90 + i % 64) as u8, 255])
        .collect();
    let hash = blockhash_v1(Rgba::new(16, 16, &band)?);
    assert_eq!(bits_per_band(&hash), [33, 33, 33, 33]);
    Ok(())
}

#[test]
fn the_colour_algorithms_dispatch_by_variant() -> legit_hashes::Result<()> {
    let rgba = Rng::new(47).bytes(40 * 30 * 4);
    let image = Rgba::new(40, 30, &rgba)?;
    assert_eq!(Algorithm::PdqV1.hash_rgba(image)?, pdq_v1(image).hash);
    assert_eq!(Algorithm::BlockhashV1.hash_rgba(image)?, blockhash_v1(image));
    // The v1 image hashes convert to luma first, ignoring alpha...
    let luma = LumaBuf::from_rgba8_v1(40, 30, &rgba)?;
    assert_eq!(Algorithm::PerceptualV1.hash_rgba(image)?, perceptual_v1(luma.view()));
    assert_eq!(Algorithm::AverageV1.hash_rgba(image)?, average_v1(luma.view()));

    // ...and the colour hashes read luma as grey...
    let levels = Rng::new(48).bytes(40 * 30);
    let grey = Luma::new(40, 30, &levels)?;
    assert_eq!(Algorithm::PdqV1.hash_luma(grey)?, pdq_v1_luma(grey).hash);
    assert_eq!(
        Algorithm::BlockhashV1.hash_luma(grey)?,
        blockhash_v1(RgbaBuf::from_luma(grey).view())
    );
    assert_eq!(
        Algorithm::SimHashV1.hash_rgba(image),
        Err(legit_hashes::Error::NotAnImageAlgorithm(Algorithm::SimHashV1))
    );
    Ok(())
}

#[test]
fn rgba_buffers_are_made_from_rgb_and_grey_pixel_by_pixel() -> legit_hashes::Result<()> {
    let rgb = RgbaBuf::from_rgb8(2, 1, &[1, 2, 3, 4, 5, 6])?;
    assert_eq!(rgb.pixels(), [1, 2, 3, 255, 4, 5, 6, 255]);
    assert_eq!((rgb.width(), rgb.height()), (2, 1));
    let grey = RgbaBuf::from_luma(Luma::new(1, 2, &[9, 250])?);
    assert_eq!(grey.view().pixels(), [9, 9, 9, 255, 250, 250, 250, 255]);
    assert_eq!(grey.clone().into_pixels(), grey.pixels());
    let owned = RgbaBuf::new(1, 1, vec![1, 2, 3, 4])?;
    assert_eq!(owned.view(), Rgba::new(1, 1, &[1, 2, 3, 4])?);
    Ok(())
}

#[test]
fn sha1_gives_the_fips_180_test_vectors() {
    let hex = |bytes: &[u8]| support::hex(bytes);
    assert_eq!(hex(&Sha1::digest(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(hex(&Sha1::digest(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    assert_eq!(
        hex(&Sha1::digest(
            b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"
        )),
        "84983e441c3bd26ebaae4aa1f95129e5e54670f1"
    );
    assert_eq!(
        hex(&Sha1::digest(vec![b'a'; 1_000_000])),
        "34aa973cd4c4daa4f61eeb2bdbad27316534016f"
    );
}

#[test]
fn the_naive_murmur3_finalizer_gives_datasketch_s_values() {
    // datasketch 2.0.0's _fmix(h, 32), which `minhash-v1` mixes each feature hash with, gives
    // these...
    assert_eq!(support::naive_fmix32(0), 0);
    assert_eq!(support::naive_fmix32(1), 0x514e_28b7);
    assert_eq!(support::naive_fmix32(0xffff_ffff), 0x81f1_6f39);
}

#[test]
fn the_permutations_are_datasketch_s() {
    // For minhash-v1, datasketch draws 128 values k from [0, 2^31) and makes each a = 2k + 1, odd,
    // then 128 values b from [0, 2^32); the first pair is the one NumPy's legacy generator gives
    // at seed 1...
    let affine32 = MINHASHES[0].permutations();
    assert_eq!(affine32.len(), 128);
    assert_eq!(affine32[0], (0xd583_e84b, 0x0cc9_bff8));
    for (a, b) in affine32 {
        assert!(a % 2 == 1 && a < 1 << 32, "{a:x}");
        assert!(b < 1 << 32, "{b:x}");
    }
    // ...and for minhash-legacy-v1 it draws a from [1, 2^61 - 1) and b from [0, 2^61 - 1), pair
    // by pair.
    let legacy = MINHASHES[1].permutations();
    assert_eq!(legacy.len(), 128);
    assert_eq!(legacy[0], (0x0ac1_f425_ff47_80ec, 0x1867_2f8c_eebc_1448));
    for (a, b) in legacy {
        assert!((1..(1 << 61) - 1).contains(&a));
        assert!(b < (1 << 61) - 1);
    }
}

#[test]
fn minhash_matches_a_naive_implementation_on_tiny_sets() {
    let sets: [&[&[u8]]; 8] = [
        &[],
        &[b""],
        &[b"a"],
        &[b"a", b"b"],
        &[b"hello", b"world"],
        &[b"\xff\xfe", b"\x00"],
        &["Größe".as_bytes(), "東京".as_bytes()],
        &[b"one", b"two", b"three", b"four", b"five"],
    ];
    for minhash in &MINHASHES {
        for features in sets {
            assert_eq!(
                minhash.of(features).values(),
                minhash.naive(features),
                "{features:?} under {}",
                minhash.algorithm
            );
        }
    }
}

#[test]
fn the_one_call_functions_and_accumulators_are_each_definition_s() {
    let features = ["stored", "hashes", "outlive", "the", "code"];
    assert_eq!(minhash_v1(features).algorithm(), SignatureAlgorithm::MinHashV1);
    assert_eq!(
        minhash_legacy_v1(features).algorithm(),
        SignatureAlgorithm::MinHashLegacyV1
    );
    let mut v1 = MinHashV1::new();
    let mut legacy = MinHashLegacyV1::new();
    for feature in features {
        v1.add(feature);
        legacy.add(feature);
    }
    assert_eq!(v1.finish(), minhash_v1(features));
    assert_eq!(legacy.finish(), minhash_legacy_v1(features));
    assert_eq!(MinHashV1::default(), MinHashV1::new());
    assert_eq!(MinHashLegacyV1::default(), MinHashLegacyV1::new());
    // The same features give different values under the two definitions...
    assert_ne!(minhash_v1(features).values(), minhash_legacy_v1(features).values());
}

#[test]
fn minhash_ignores_repetition_and_order() {
    for minhash in &MINHASHES {
        assert_eq!(minhash.of(["a", "b", "a", "a"]), minhash.of(["b", "a"]));
        assert_eq!(minhash.of(["x"; 10]), minhash.of(["x"]));
        assert_eq!(minhash.one_at_a_time(["c", "b", "a", "b"]), minhash.of(["a", "b", "c"]));
    }
}

#[test]
fn minhash_hashes_bytes_so_strings_and_byte_strings_agree() {
    assert_eq!(minhash_v1(["crème"]), minhash_v1(["crème".as_bytes()]));
    assert_eq!(minhash_v1([vec![0xff_u8]]), minhash_v1([[0xff_u8]]));
    assert_eq!(minhash_legacy_v1(["crème"]), minhash_legacy_v1(["crème".as_bytes()]));
    assert_eq!(minhash_legacy_v1([vec![0xff_u8]]), minhash_legacy_v1([[0xff_u8]]));
    for minhash in &MINHASHES {
        assert_ne!(minhash.of(["a"]), minhash.of(["A"]));
        assert_ne!(minhash.of([""]), minhash.empty());
    }
}

#[test]
fn the_union_of_signatures_is_the_signature_of_the_union() -> legit_hashes::Result<()> {
    let mut rng = Rng::new(40);
    let features: Vec<Vec<u8>> = (0..300).map(|_| support::random_feature(&mut rng, 1, 12)).collect();
    let (left, right) = (&features[..200], &features[100..]);
    for minhash in &MINHASHES {
        assert_eq!(minhash.of(left).union(&minhash.of(right))?, minhash.of(&features));
        assert_eq!(minhash.of(left).union(&minhash.empty())?, minhash.of(left));
    }
    Ok(())
}

#[test]
fn text_signatures_hash_the_shingles() -> legit_hashes::Result<()> {
    let text = "Größe, crème brûlée";
    assert_eq!(minhash_v1_shingles(text, 5)?, minhash_v1(shingles_v1(text, 5)?));
    assert_eq!(
        minhash_legacy_v1_shingles(text, 5)?,
        minhash_legacy_v1(shingles_v1(text, 5)?)
    );
    for minhash in &MINHASHES {
        assert_eq!((minhash.shingles)("abc", 5)?, minhash.of(["abc"]));
        assert!((minhash.shingles)("", 5)?.is_empty());
        assert_eq!((minhash.shingles)(text, 0), Err(Error::ShingleSize));
    }
    Ok(())
}

#[test]
fn similarity_is_the_share_of_equal_positions() -> legit_hashes::Result<()> {
    for minhash in &MINHASHES {
        let first = minhash.of(["a", "b", "c", "d"]);
        let second = minhash.of(["a", "b", "c", "e"]);
        let equal = first
            .values()
            .iter()
            .zip(second.values())
            .filter(|(a, b)| a == b)
            .count();
        assert_eq!(first.matching(&second)? as usize, equal);
        assert_eq!(first.similarity(&second)?, equal as f64 / 128.0);
        assert_eq!(first.matching(&first)?, 128);
    }
    Ok(())
}

#[test]
fn signatures_of_the_two_definitions_never_compare_or_merge() {
    let v1 = minhash_v1(["a", "b", "c"]);
    let legacy = minhash_legacy_v1(["a", "b", "c"]);
    let mismatch = |left, right| Error::SignatureMismatch { left, right };
    let (new, old) = (SignatureAlgorithm::MinHashV1, SignatureAlgorithm::MinHashLegacyV1);
    assert_eq!(v1.matching(&legacy).unwrap_err(), mismatch(new, old));
    assert_eq!(legacy.matching(&v1).unwrap_err(), mismatch(old, new));
    assert_eq!(v1.similarity(&legacy).unwrap_err(), mismatch(new, old));
    assert_eq!(v1.union(&legacy).unwrap_err(), mismatch(new, old));
    assert_eq!(legacy.union(&v1).unwrap_err(), mismatch(old, new));
    // Not even two empty signatures, whose values are the same...
    let (empty_v1, empty_legacy) = (MINHASHES[0].empty(), MINHASHES[1].empty());
    assert_eq!(empty_v1.values(), empty_legacy.values());
    assert_ne!(empty_v1, empty_legacy);
    assert_eq!(empty_v1.similarity(&empty_legacy).unwrap_err(), mismatch(new, old));
    assert_eq!(empty_v1.union(&empty_legacy).unwrap_err(), mismatch(new, old));
}

/// A band key written out again from its docs.
fn naive_band_key(index: u32, values: &[u32]) -> u64 {
    let mut bytes = index.to_be_bytes().to_vec();
    for value in values {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    let mut hasher = SipHasher24::new_with_keys(0, 0);
    hasher.write(&bytes);
    hasher.finish()
}

#[test]
fn band_keys_hash_the_band_index_and_its_values() -> legit_hashes::Result<()> {
    for minhash in &MINHASHES {
        let signature = (minhash.shingles)("The quick brown fox jumps over the lazy dog", 5)?;
        for bands in [1, 2, 4, 8, 16, 32, 64, 128] {
            let width = 128 / bands as usize;
            let expected: Vec<u64> = signature
                .values()
                .chunks(width)
                .zip(0..)
                .map(|(band, index)| naive_band_key(index, band))
                .collect();
            assert_eq!(signature.band_keys(bands)?, expected, "{bands} bands");
        }
    }
    Ok(())
}

#[test]
fn equal_values_in_different_bands_give_different_keys() -> legit_hashes::Result<()> {
    for minhash in &MINHASHES {
        // The empty signature has the same values in every band, so only the index tells them
        // apart...
        let keys = minhash.empty().band_keys(32)?;
        let distinct: std::collections::BTreeSet<u64> = keys.iter().copied().collect();
        assert_eq!(distinct.len(), 32);
        assert_eq!(keys[0], naive_band_key(0, &[u32::MAX; 4]));
    }
    Ok(())
}

#[test]
fn the_two_definitions_give_one_set_different_band_keys() -> legit_hashes::Result<()> {
    // The same layout over different values: a key of one never finds the same set under the other...
    let text = "The quick brown fox jumps over the lazy dog";
    let v1 = minhash_v1_shingles(text, 5)?.band_keys(32)?;
    let legacy = minhash_legacy_v1_shingles(text, 5)?.band_keys(32)?;
    assert!(v1.iter().zip(&legacy).all(|(a, b)| a != b));
    Ok(())
}
