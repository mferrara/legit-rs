//! Properties of distance and chunk keys over seeded random hashes; then of the signatures and band
//! keys of both MinHash definitions, `minhash-v1` and `minhash-legacy-v1`, over seeded sets of known
//! Jaccard similarity, and over texts.

use std::collections::{BTreeSet, HashMap};

use legit_hashes::{Algorithm, Hash, Signature};

use crate::support::{self, MINHASHES, MinHash, Rng};

fn random_hash(rng: &mut Rng) -> Hash {
    Hash::from_u64(Algorithm::PerceptualV1, rng.next_u64()).expect("perceptual-v1 is 64 bits")
}

/// `hash` with `count` distinct bits flipped.
fn flip(rng: &mut Rng, hash: &Hash, count: u32) -> Hash {
    let mut bits = hash.to_u64().expect("perceptual-v1 is 64 bits");
    let mut flipped = BTreeSet::new();
    while flipped.len() < count as usize {
        flipped.insert(rng.below(64));
    }
    for bit in flipped {
        bits ^= 1 << bit;
    }
    Hash::from_u64(hash.algorithm(), bits).expect("perceptual-v1 is 64 bits")
}

#[test]
fn distance_is_symmetric_bounded_and_zero_only_for_equal_bits() -> legit_hashes::Result<()> {
    let mut rng = Rng::new(10);
    for _ in 0..2_000 {
        let a = random_hash(&mut rng);
        let b = if rng.below(4) == 0 {
            a.clone()
        } else {
            random_hash(&mut rng)
        };
        let distance = a.distance(&b)?;
        assert_eq!(distance, b.distance(&a)?);
        assert!(distance <= a.bits());
        assert_eq!(distance == 0, a == b);
        assert_eq!(distance, (a.to_u64()? ^ b.to_u64()?).count_ones());
        let similarity = a.similarity(&b)?;
        assert!((0.0..=1.0).contains(&similarity));
    }
    Ok(())
}

#[test]
fn hashes_within_distance_d_share_a_chunk_when_there_are_more_than_d_chunks() -> legit_hashes::Result<()> {
    let mut rng = Rng::new(11);
    for count in 1..=64 {
        for _ in 0..50 {
            let a = random_hash(&mut rng);
            let distance = rng.below(u64::from(count)) as u32;
            let b = flip(&mut rng, &a, distance);
            assert_eq!(a.distance(&b)?, distance);
            let shared = a.chunks(count)?.into_iter().zip(b.chunks(count)?).any(|(x, y)| x == y);
            assert!(shared, "{count} chunks at distance {distance} share no key");
        }
    }
    Ok(())
}

#[test]
fn chunk_lookup_finds_exactly_what_a_full_scan_finds() -> legit_hashes::Result<()> {
    const WITHIN: u32 = 4;
    let mut rng = Rng::new(12);
    let mut stored: Vec<Hash> = (0..3_000).map(|_| random_hash(&mut rng)).collect();
    let queries: Vec<Hash> = (0..40).map(|_| random_hash(&mut rng)).collect();
    // Plant neighbours at every distance up to the limit, and a few just past it...
    for query in &queries {
        for distance in 0..=WITHIN + 2 {
            stored.push(flip(&mut rng, query, distance));
        }
    }

    let count = WITHIN + 1;
    let mut index: HashMap<(usize, u64), Vec<usize>> = HashMap::new();
    for (row, hash) in stored.iter().enumerate() {
        for (position, key) in hash.chunks(count)?.into_iter().enumerate() {
            index.entry((position, key)).or_default().push(row);
        }
    }

    for query in &queries {
        let mut candidates = BTreeSet::new();
        for (position, key) in query.chunks(count)?.into_iter().enumerate() {
            candidates.extend(index.get(&(position, key)).into_iter().flatten().copied());
        }
        let mut found = BTreeSet::new();
        for row in candidates {
            if stored[row].distance(query)? <= WITHIN {
                found.insert(row);
            }
        }
        let mut scanned = BTreeSet::new();
        for (row, hash) in stored.iter().enumerate() {
            if hash.distance(query)? <= WITHIN {
                scanned.insert(row);
            }
        }
        assert!(scanned.len() > WITHIN as usize, "the planted neighbours are found");
        assert_eq!(found, scanned);
    }
    Ok(())
}

fn random_wide_hash(rng: &mut Rng, algorithm: Algorithm) -> Hash {
    let bytes: Vec<u8> = (0..32).map(|_| rng.next_u8()).collect();
    Hash::from_bytes(algorithm, &bytes).expect("the algorithm is 256 bits")
}

/// A 256-bit `hash` with `count` distinct bits flipped.
fn flip_wide(rng: &mut Rng, hash: &Hash, count: u32) -> Hash {
    let mut bytes = hash.as_bytes().to_vec();
    let mut flipped = BTreeSet::new();
    while flipped.len() < count as usize {
        flipped.insert(rng.below(256) as usize);
    }
    for bit in flipped {
        bytes[bit / 8] ^= 1 << (bit % 8);
    }
    Hash::from_bytes(hash.algorithm(), &bytes).expect("the length is unchanged")
}

#[test]
fn distance_between_wide_hashes_counts_every_differing_bit() -> legit_hashes::Result<()> {
    let mut rng = Rng::new(13);
    for algorithm in [Algorithm::PdqV1, Algorithm::BlockhashV1] {
        for _ in 0..500 {
            let a = random_wide_hash(&mut rng, algorithm);
            let flipped = rng.below(257) as u32;
            let b = flip_wide(&mut rng, &a, flipped);
            assert_eq!(a.distance(&b)?, flipped);
            assert_eq!(b.distance(&a)?, flipped);
            assert_eq!(flipped == 0, a == b);
            assert_eq!(a.similarity(&b)?, 1.0 - f64::from(flipped) / 256.0);
        }
    }
    Ok(())
}

#[test]
fn wide_hashes_within_distance_d_share_a_chunk_when_there_are_more_than_d_chunks() -> legit_hashes::Result<()> {
    let mut rng = Rng::new(14);
    for count in 4..=256 {
        for _ in 0..10 {
            let a = random_wide_hash(&mut rng, Algorithm::PdqV1);
            let distance = rng.below(u64::from(count)) as u32;
            let b = flip_wide(&mut rng, &a, distance);
            let keys = a.chunks(count)?;
            assert_eq!(keys.len(), count as usize);
            let shared = keys.into_iter().zip(b.chunks(count)?).any(|(x, y)| x == y);
            assert!(shared, "{count} chunks at distance {distance} share no key");
        }
    }
    Ok(())
}

/// The Jaccard similarities the statistical tests build pairs at, with the size of the shared part
/// of a union of 100 features: `shared / 100`.
const SIMILARITIES: [(f64, usize); 5] = [(0.1, 10), (0.3, 30), (0.5, 50), (0.7, 70), (0.9, 90)];

/// How many pairs the statistical tests build at each similarity.
const PAIRS: usize = 200;

/// Pairs of sets whose union is 100 features with `shared` of them in both, so their Jaccard
/// similarity is exactly `shared / 100`. Every feature is 12 seeded random bytes, so the sets of
/// different pairs are unrelated.
fn pairs(rng: &mut Rng, shared: usize, minhash: &MinHash) -> Vec<(Signature, Signature)> {
    (0..PAIRS)
        .map(|_| {
            let union: Vec<Vec<u8>> = (0..100).map(|_| rng.bytes(12)).collect();
            let only = (100 - shared) / 2;
            let left = minhash.of(&union[..shared + only]);
            let right = minhash.of(union[..shared].iter().chain(&union[shared + only..]));
            (left, right)
        })
        .collect()
}

/// The chance that two sets of similarity `s` share at least one of `bands` keys at the same
/// position: `1 - (1 - s^r)^b`.
fn band_probability(s: f64, bands: u32) -> f64 {
    let width = 128 / bands;
    1.0 - (1.0 - s.powi(width as i32)).powi(bands as i32)
}

fn shares_a_key(left: &Signature, right: &Signature, bands: u32) -> bool {
    let (left, right) = (
        left.band_keys(bands).expect("a divisor"),
        right.band_keys(bands).expect("a divisor"),
    );
    left.iter().zip(&right).any(|(a, b)| a == b)
}

#[test]
fn the_estimate_tracks_the_true_similarity() -> legit_hashes::Result<()> {
    // With 128 values the standard error is at most sqrt(0.25 / 128), about 0.044: each pair must
    // land within 0.2 of the truth, about 4.5 standard errors, and the mean of 200 pairs within
    // 0.015, about 5 standard errors of the mean...
    for minhash in &MINHASHES {
        let id = minhash.algorithm.id();
        let mut rng = Rng::new(50);
        for (truth, shared) in SIMILARITIES {
            let estimates: Vec<f64> = pairs(&mut rng, shared, minhash)
                .iter()
                .map(|(left, right)| left.similarity(right))
                .collect::<legit_hashes::Result<_>>()?;
            for estimate in &estimates {
                assert!((estimate - truth).abs() <= 0.2, "{estimate} for {truth} under {id}");
            }
            let mean = estimates.iter().sum::<f64>() / estimates.len() as f64;
            assert!((mean - truth).abs() <= 0.015, "a mean of {mean} for {truth} under {id}");
        }
    }
    Ok(())
}

#[test]
fn the_share_of_pairs_with_a_common_band_key_tracks_the_formula() {
    // Over 200 pairs the observed share has a standard error of at most sqrt(0.25 / 200), about
    // 0.035: it must land within 0.12 of 1 - (1 - s^r)^b...
    for minhash in &MINHASHES {
        let id = minhash.algorithm.id();
        let mut rng = Rng::new(51);
        for (truth, shared) in SIMILARITIES {
            let pairs = pairs(&mut rng, shared, minhash);
            for bands in [16, 32, 64] {
                let found = pairs
                    .iter()
                    .filter(|(left, right)| shares_a_key(left, right, bands))
                    .count();
                let observed = found as f64 / pairs.len() as f64;
                let expected = band_probability(truth, bands);
                assert!(
                    (observed - expected).abs() <= 0.12,
                    "{observed} of pairs at {truth} share one of {bands} keys under {id}; the formula says {expected}"
                );
            }
        }
    }
}

/// A probability as the band-key tables print it: one decimal, and `> 99.9%` above that, so the
/// table never shows a probability below 1 as certain.
fn percent(probability: f64) -> String {
    if probability > 0.999 {
        "> 99.9%".to_owned()
    } else {
        format!("{:.1}%", probability * 100.0)
    }
}

#[test]
fn the_band_key_tables_in_the_docs_are_the_formula_s() {
    let rows: Vec<String> = [16, 32, 64]
        .into_iter()
        .map(|bands| {
            let cells: Vec<String> = [0.3, 0.5, 0.7, 0.85]
                .into_iter()
                .map(|s| percent(band_probability(s, bands)))
                .collect();
            format!("| {bands} × {} | {} |", 128 / bands, cells.join(" | "))
        })
        .collect();
    let readme = include_str!("../README.md");
    let rustdoc = include_str!("../src/signature.rs");
    for row in &rows {
        assert!(readme.contains(&format!("\n{row}\n")), "the README lacks `{row}`");
        assert!(rustdoc.contains(&format!("/// {row}\n")), "`band_keys` lacks `{row}`");
    }
    assert_eq!(rows[0], "| 16 × 8 | 0.1% | 6.1% | 61.3% | 99.4% |");
}

#[test]
fn band_keys_of_unrelated_sets_rarely_collide() -> legit_hashes::Result<()> {
    // 64 bands of 2 values share a key between sets of similarity 0 only when two of their
    // minimums collide, which for 100 random features happens about 1 time in 4 billion...
    for minhash in &MINHASHES {
        let mut rng = Rng::new(52);
        let signatures: Vec<Signature> = (0..100)
            .map(|_| minhash.of((0..100).map(|_| support::random_feature(&mut rng, 4, 12))))
            .collect();
        let mut keys = BTreeSet::new();
        for signature in &signatures {
            for (index, key) in signature.band_keys(64)?.into_iter().enumerate() {
                assert!(
                    keys.insert((index, key)),
                    "a key repeats between unrelated sets under {}",
                    minhash.algorithm
                );
            }
        }
    }
    Ok(())
}

/// Texts with lightly edited copies: a word swapped, a letter substituted, spacing changed.
const TEXTS: [[&str; 4]; 3] = [
    [
        "Your parcel could not be delivered because the address was incomplete. Please confirm your details at the link below within 48 hours.",
        "Your parcel could not be delivered because the address was incomplete. Please confirm your details at the link below within 24 hours.",
        "Your parcel could not be delivered because the adress was incomplete. Please confirm your details at the link below within 48 hours.",
        "Your parcel  could not be delivered because the address was incomplete.  Please confirm your details at the link below  within 48 hours.",
    ],
    [
        "The quarterly report shows revenue grew in every region, with the strongest results in the northern offices and a smaller gain in the south.",
        "The quarterly report shows revenue grew in every region, with the strongest results in the southern offices and a smaller gain in the north.",
        "The quarterly report shows revenue grew in every regi0n, with the strongest results in the northern offices and a smaller gain in the south.",
        "The quarterly report shows revenue grew in every region,with the strongest results in the northern offices and a smaller gain in the south.",
    ],
    [
        "Hi team, the deploy is postponed until Friday because the database migration still needs a review from the platform group.",
        "Hi team, the deploy is postponed until Monday because the database migration still needs a review from the platform group.",
        "Hi team, the deploy is postponed until Friday because the database migrati0n still needs a review from the platform group.",
        "Hi team,  the deploy is postponed until Friday because the database migration still needs a review from the platform group.",
    ],
];

#[test]
fn shingled_texts_score_light_edits_far_above_unrelated_texts() -> legit_hashes::Result<()> {
    // With shingles of 5, each light edit scores at least 0.7 against its original, and each pair
    // of unrelated texts at most 0.15. When frozen these scored 0.84 to 0.99, and 0 to 0.03,
    // under each definition...
    for minhash in &MINHASHES {
        let id = minhash.algorithm.id();
        let signatures: Vec<Vec<Signature>> = TEXTS
            .iter()
            .map(|texts| texts.iter().map(|text| (minhash.shingles)(text, 5)).collect())
            .collect::<legit_hashes::Result<_>>()?;
        for (texts, signatures) in TEXTS.iter().zip(&signatures) {
            for (edited, signature) in texts.iter().zip(signatures).skip(1) {
                let similarity = signatures[0].similarity(signature)?;
                assert!(similarity >= 0.7, "{similarity} for {edited:?} under {id}");
            }
        }
        for (i, left) in signatures.iter().enumerate() {
            for (j, right) in signatures.iter().enumerate() {
                if i != j {
                    for (a, b) in left.iter().zip(right) {
                        let similarity = a.similarity(b)?;
                        assert!(similarity <= 0.15, "{similarity} between unrelated texts under {id}");
                    }
                }
            }
        }
    }
    Ok(())
}

#[test]
fn a_lightly_edited_text_shares_a_band_key_at_32_bands() -> legit_hashes::Result<()> {
    for minhash in &MINHASHES {
        for texts in TEXTS {
            let original = (minhash.shingles)(texts[0], 5)?;
            for edited in &texts[1..] {
                assert!(
                    shares_a_key(&original, &(minhash.shingles)(edited, 5)?, 32),
                    "{edited:?} under {}",
                    minhash.algorithm
                );
            }
        }
    }
    Ok(())
}
