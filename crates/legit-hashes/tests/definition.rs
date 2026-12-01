//! Tier A: each definition against values worked out by hand, or by a naive second implementation
//! in `support`.

use std::hash::Hasher;

use legit_hashes::{
    Algorithm, Luma, LumaBuf, average_v1, difference_v1, luma_v1, perceptual_v1, shingles_v1, simhash_v1, words_v1,
};
use siphasher::sip::SipHasher24;

use crate::support::{self, Rng};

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

#[test]
fn shingle_and_word_features_hash_their_utf8_bytes() -> legit_hashes::Result<()> {
    let (cre, rem) = (sip("crè".as_bytes()), sip("rèm".as_bytes()));
    let hash = simhash_v1(shingles_v1("crèm", 3)?.map(|shingle| (shingle, 1)));
    assert_eq!(hash.to_u64()?, cre & rem);
    Ok(())
}
