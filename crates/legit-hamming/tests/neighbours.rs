//! The measured neighbour table.

use std::sync::Arc;

use legit_hamming::{Isa, MultiIndex, Records, Reference, Scan, Value, neighbour_table};

use crate::support::{Rng, Watched, adversarial};

/// The table counted the plainest way, every record against every other.
fn brute_force<V: Value>(values: &[V], positions: &[usize], bound: u32) -> Vec<u64> {
    let mut counts = vec![0u64; bound as usize + 1];
    for &position in positions {
        for (other, value) in values.iter().enumerate() {
            let distance = value.distance(&values[position]);
            if other != position && distance <= bound {
                counts[distance as usize] += 1;
            }
        }
    }
    counts
}

#[test]
fn a_full_sample_counts_every_other_record_at_each_distance() {
    let mut rng = Rng::new(1);
    let anchors: Vec<u64> = (0..3).map(|_| rng.value()).collect();
    let values = adversarial(&mut rng, 700, &anchors, 4);
    let records = Arc::new(Records::from_values(values.clone()).expect("fits"));
    let all: Vec<usize> = (0..values.len()).collect();
    let expected = brute_force(&values, &all, 12);
    let table = neighbour_table(&Reference::new(Arc::clone(&records)), 10_000, 7, 12, 1);
    assert_eq!(table.sample, 700);
    assert_eq!(table.seed, 7);
    assert_eq!(table.counts, expected);
    // Duplicates count at distance 0, the record itself doesn't...
    assert!(table.counts[0] > 0);
}

#[test]
fn every_variant_and_path_measures_the_same_table_for_a_seed() {
    let mut rng = Rng::new(2);
    let anchors: Vec<[u64; 4]> = (0..3).map(|_| rng.value()).collect();
    let values = adversarial(&mut rng, 3_000, &anchors, 20);
    let records = Arc::new(Records::from_values(values).expect("fits"));
    let expected = neighbour_table(&Reference::new(Arc::clone(&records)), 150, 42, 40, 1);
    assert_eq!(expected.sample, 150);
    for isa in Isa::available() {
        let scan = Scan::with_isa(Arc::clone(&records), isa).expect("available");
        assert_eq!(neighbour_table(&scan, 150, 42, 40, 3), expected, "{isa}");
    }
    let index = MultiIndex::new(records, 16, 2).expect("valid");
    assert_eq!(neighbour_table(&index, 150, 42, 40, 2), expected);
}

#[test]
fn the_sample_repeats_for_a_seed_and_changes_with_it() {
    let mut rng = Rng::new(3);
    let values: Vec<u64> = (0..5_000)
        .map(|_| {
            let flips = rng.below(20) as u32;
            rng.flip(0, flips)
        })
        .collect();
    let records = Arc::new(Records::from_values(values).expect("fits"));
    let scan = Scan::new(records);
    let first = neighbour_table(&scan, 100, 1, 20, 2);
    assert_eq!(neighbour_table(&scan, 100, 1, 20, 1), first);
    assert_ne!(neighbour_table(&scan, 100, 2, 20, 1).counts, first.counts);
}

#[test]
fn an_empty_index_has_an_empty_sample() {
    let table = neighbour_table(&Scan::new(Arc::new(Records::<u64>::with_ids())), 10, 0, 3, 2);
    assert_eq!(table.sample, 0);
    assert_eq!(table.counts, [0; 4]);
}

#[test]
fn a_cluster_of_identical_records_is_counted_without_holding_its_matches() {
    // Every one of 100,000 records is a duplicate of every other: each sampled record has 99,999
    // others at distance 0, which a match list would hold in full.
    let records = Arc::new(Records::from_values(vec![0x5555_aaaa_0f0f_f0f0u64; 100_000]).expect("fits"));
    for threads in [1, 2] {
        let watched = Watched::new(Scan::new(Arc::clone(&records)));
        let table = neighbour_table(&watched, 300, 9, 4, threads);
        assert_eq!(table.sample, 300);
        assert_eq!(table.counts, [300 * 99_999, 0, 0, 0, 0]);
        // A histogram list holds its slack of 4,096 and at most one tile of 16,384.
        assert!(watched.peak() <= 4096 + 16_384, "held {} hits", watched.peak());
    }
}
