//! Properties of distance and chunk keys over seeded random hashes.

use std::collections::{BTreeSet, HashMap};

use legit_hashes::{Algorithm, Hash};

use crate::support::Rng;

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
