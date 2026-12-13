//! Multi-index hashing: its guarantee arithmetic, and exactness at the edge of each chunk radius.

use std::sync::Arc;

use legit_hamming::{
    Error, MultiIndex, Options, Records, Reference, Search, chunk_radii, guaranteed_radius, probes, search_batch,
};

use crate::support::Rng;

#[test]
fn the_guarantee_is_m_times_r_plus_one_minus_one() {
    assert_eq!(guaranteed_radius(4, 0), 3);
    assert_eq!(guaranteed_radius(4, 1), 7);
    assert_eq!(guaranteed_radius(4, 2), 11);
    assert_eq!(guaranteed_radius(16, 1), 31);
    assert_eq!(guaranteed_radius(8, 3), 31);
}

#[test]
fn chunk_radii_split_the_remainder_over_the_first_chunks() {
    assert_eq!(chunk_radii(4, 3), [Some(0); 4]);
    assert_eq!(chunk_radii(4, 1), [Some(0), Some(0), None, None]);
    assert_eq!(chunk_radii(4, 5), [Some(1), Some(1), Some(0), Some(0)]);
    assert_eq!(chunk_radii(4, 8), [Some(2), Some(1), Some(1), Some(1)]);
    assert_eq!(chunk_radii(16, 31), [Some(1); 16]);
    // Each split reaches its radius and the guarantee of the smallest radius used...
    for chunks in [2, 4, 8, 16] {
        for radius in 0..40 {
            let radii = chunk_radii(chunks, radius);
            let escape: u32 = radii.iter().map(|radius| radius.map_or(0, |r| r + 1)).sum();
            assert_eq!(escape, radius + 1, "{chunks} chunks, radius {radius}");
        }
    }
}

#[test]
fn probes_count_the_keys_within_each_chunk_radius() {
    assert_eq!(probes(16, &chunk_radii(4, 3)), 4);
    assert_eq!(probes(16, &chunk_radii(4, 7)), 4 * 17);
    assert_eq!(probes(16, &chunk_radii(4, 11)), 4 * (1 + 16 + 120));
    assert_eq!(probes(16, &chunk_radii(4, 8)), (1 + 16 + 120) + 3 * 17);
    assert_eq!(probes(32, &[Some(2)]), 1 + 32 + 496);
    // Past what a u64 holds, it saturates rather than overflowing...
    assert_eq!(probes(64, &[Some(64); 2]), u64::MAX);
    assert_eq!(probes(16, &chunk_radii(4, u32::MAX)), 4 * 65_536);
    // ...however wide the chunk, where a binomial alone passes what 128 bits hold, and at once...
    assert_eq!(probes(200, &[Some(200)]), u64::MAX);
    assert_eq!(probes(u32::MAX, &[Some(3)]), u64::MAX);
    assert_eq!(probes(u32::MAX, &[Some(u32::MAX)]), u64::MAX);
    assert_eq!(probes(200, &[Some(1)]), 201);
    assert_eq!(probes(200, &[Some(2)]), 1 + 200 + 19_900);
    assert!(chunk_radii(0, 8).is_empty());
}

#[test]
fn a_chunk_count_that_does_not_split_evenly_is_refused() {
    let records = Arc::new(Records::<u64>::values_only());
    for chunks in [0, 1, 2, 3, 5, 128] {
        let error = MultiIndex::new(Arc::clone(&records), chunks, 1).expect_err("uneven");
        assert!(matches!(error, Error::ChunkCount { bits: 64, .. }), "{chunks}");
    }
    let wide = Arc::new(Records::<[u64; 4]>::values_only());
    assert!(matches!(
        MultiIndex::new(wide, 4, 1),
        Err(Error::ChunkCount { chunks: 4, bits: 256 })
    ));
    assert!(matches!(
        MultiIndex::new(Arc::new(Records::<[u64; 4]>::values_only()), 8, 1),
        Err(Error::ChunkCount { chunks: 8, bits: 256 })
    ));
    assert_eq!(
        MultiIndex::new(records, 3, 1).expect_err("uneven").to_string(),
        "`3` chunks don't split 64 bits into equal chunks of 1, 2, 4, 8 or 16 bits"
    );
    assert_eq!(MultiIndex::<u64>::table_bytes(1_000, 2), None);
    assert_eq!(MultiIndex::<u64>::table_bytes(1_000, 4), Some(4 * (1_000 + 65_537) * 4));
}

#[test]
fn four_16_bit_chunks_find_every_value_at_distance_8_where_exact_bands_find_only_3() {
    // The case the guarantee table exists for: every flip spread over the four chunks...
    let mut rng = Rng::new(3);
    let query: u64 = rng.next();
    let mut values = Vec::new();
    for distance in 0..=9u32 {
        for _ in 0..50 {
            values.push(rng.flip(query, distance));
        }
    }
    let records = Arc::new(Records::from_values(values).expect("fits"));
    let index = MultiIndex::new(Arc::clone(&records), 4, 4).expect("valid");
    let found = search_batch(&index, &[query], &Options::new(8));
    let expected = search_batch(&Reference::new(records), &[query], &Options::new(8));
    assert_eq!(found[0].matches, expected[0].matches);
    assert_eq!(found[0].matches.len(), 450);
    assert_eq!(index.variant(), "multi-index/4x16");
    assert_eq!(index.chunks(), 4);
    assert_eq!(index.chunk_bits(), 16);
    assert_eq!(index.probes(8), 137 + 3 * 17);
}

#[test]
fn a_record_reached_from_several_tables_is_returned_once() {
    // Five copies of the query, and 100 values far from it in every chunk...
    let values = [7u64; 5].into_iter().chain((0..100).map(|i| u64::MAX - i));
    let records = Arc::new(Records::from_values(values).expect("fits"));
    let index = MultiIndex::new(records, 8, 1).expect("valid");
    let found = search_batch(&index, &[7], &Options::new(7).threads(3));
    assert_eq!(found[0].matches.len(), 5);
    // Each of the 8 chunks reaches all 5 copies, and all 40 entries are read...
    assert_eq!(found[0].candidates, 40);
}

#[test]
fn the_index_counts_its_tables_apart_from_the_records() {
    let records = Arc::new(Records::from_values((0..1000u64).map(|i| i * 7919)).expect("fits"));
    let index = MultiIndex::new(Arc::clone(&records), 4, 1).expect("valid");
    let memory = index.memory();
    assert_eq!(memory.records, records.heap_bytes());
    assert_eq!(Some(memory.index), MultiIndex::<u64>::table_bytes(1_000, 4));
    let small = MultiIndex::new(records, 8, 2).expect("valid").memory();
    assert_eq!(small.index, 8 * (1_000 + 257) * 4);
}

#[test]
fn a_radius_whose_probes_outnumber_the_records_scans_instead() {
    let records =
        Arc::new(Records::from_values((0..1000u64).map(|i| i.wrapping_mul(0x9e37_79b9_7f4a_7c15))).expect("fits"));
    let index = MultiIndex::new(Arc::clone(&records), 4, 1).expect("valid");
    assert!(!index.scans_at(7));
    assert!(!index.scans_at(11));
    assert!(index.scans_at(15));
    let found = search_batch(&index, &[0], &Options::new(30));
    assert_eq!(found[0].candidates, 1000);
    assert_eq!(
        found[0].matches,
        search_batch(&Reference::new(records), &[0], &Options::new(30))[0].matches
    );
}
