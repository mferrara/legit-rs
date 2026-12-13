//! What a search returns: order, limits, budgets and the zero value.

use std::sync::Arc;
use std::time::Duration;

use legit_hamming::{
    Cut, Hit, HitList, Isa, Memory, MultiIndex, Options, Planned, Records, Reference, Scan, Search, Share, Stop,
    Strategy, Value, Verify, search, search_batch, snapshot,
};

use crate::support::{Rng, TempDir, Watched, map, with_ids};

fn records() -> Arc<Records<u64>> {
    // Ids 10, 20, ... with values at distances 3, 1, 2, 1, 0, 5 from 0...
    let values = [0b111u64, 0b1, 0b11, 0b1000, 0, 0b11111];
    Arc::new(Records::from_records((1..).map(|i| i * 10).zip(values)).expect("ids rise"))
}

#[test]
fn matches_come_sorted_by_distance_then_id_with_their_ids_and_values() {
    let found = search(&Scan::new(records()), 0, &Options::new(3));
    let got: Vec<_> = found
        .matches
        .iter()
        .map(|m| (m.distance, m.id, m.value, m.position))
        .collect();
    assert_eq!(
        got,
        [
            (0, Some(50), 0, 4),
            (1, Some(20), 1, 1),
            (1, Some(40), 8, 3),
            (2, Some(30), 3, 2),
            (3, Some(10), 7, 0)
        ]
    );
    assert!(found.is_complete());
    assert_eq!(found.cut_by, None);
    assert_eq!(found.candidates, 6);
}

#[test]
fn a_limit_keeps_the_nearest_matches_not_the_first_found_and_says_it_cut() {
    let found = search(&Scan::new(records()), 0, &Options::new(5).limit(3));
    let ids: Vec<_> = found.matches.iter().map(|m| m.id).collect();
    assert_eq!(ids, [Some(50), Some(20), Some(40)]);
    assert_eq!(found.cut_by, Some(Cut::Limit));
    assert!(!found.is_complete());
}

#[test]
fn a_limit_that_cuts_nothing_leaves_the_result_complete() {
    let found = search(&Scan::new(records()), 0, &Options::new(1).limit(3));
    assert_eq!(found.matches.len(), 3);
    assert!(found.is_complete());
}

#[test]
fn a_limit_of_zero_returns_nothing_and_says_more_exist() {
    let found = search(&Scan::new(records()), 0, &Options::new(1).limit(0));
    assert!(found.matches.is_empty());
    assert_eq!(found.cut_by, Some(Cut::Limit));
}

#[test]
fn a_size_budget_keeps_the_nearest_and_names_itself_when_it_is_the_tighter() {
    let scan = Scan::new(records());
    let found = search(&scan, 0, &Options::new(5).max_matches(2).limit(4));
    assert_eq!(
        found.matches.iter().map(|m| m.id).collect::<Vec<_>>(),
        [Some(50), Some(20)]
    );
    assert_eq!(found.cut_by, Some(Cut::Size));
    let found = search(&scan, 0, &Options::new(5).max_matches(4).limit(2));
    assert_eq!(found.cut_by, Some(Cut::Limit));
}

#[test]
fn a_spent_time_budget_says_the_result_was_cut_by_time() {
    let mut rng = Rng::new(1);
    let values: Vec<u64> = (0..100_000).map(|_| rng.next()).collect();
    let records = Arc::new(Records::from_values(values).expect("fits"));
    for found in [
        search(
            &Scan::new(Arc::clone(&records)),
            0,
            &Options::new(64).time_budget(Duration::ZERO),
        ),
        search(
            &MultiIndex::new(records, 4, 1).expect("valid"),
            0,
            &Options::new(64).time_budget(Duration::ZERO),
        ),
    ] {
        assert_eq!(found.cut_by, Some(Cut::Time));
        assert!(found.matches.iter().all(|m| m.distance == 0));
    }
}

#[test]
fn a_spent_time_budget_cuts_a_small_search_on_every_variant() {
    // Fewer records than the clock's interval of work: a deadline read only every thousand records
    // would never be seen...
    let values: Vec<u64> = (0..100u64).map(|i| i.wrapping_mul(0x9e37_79b9_7f4a_7c15)).collect();
    let records = Arc::new(Records::from_values(values).expect("fits"));
    let options = Options::new(64).time_budget(Duration::ZERO);
    let index = MultiIndex::new(Arc::clone(&records), 4, 1).expect("valid");
    let dir = TempDir::new();
    snapshot::write(&dir.0, &records, 1_000).expect("written");
    let mapped = map::<u64>(&dir.0, Verify::Full).expect("mapped");
    let found = [
        search(&Reference::new(Arc::clone(&records)), 0, &options),
        search(&mapped, 0, &options),
        search(&Scan::new(Arc::clone(&records)), 0, &options),
        search(&index, 0, &options),
        search(&Planned::new(Arc::clone(&records), 0, 1), 0, &options),
        search(&Planned::new(Arc::clone(&records), 64 << 20, 1), 0, &options),
    ];
    for found in found {
        assert_eq!(found.cut_by, Some(Cut::Time));
        assert_eq!(found.candidates, 0);
        assert!(found.matches.is_empty());
    }
    // ...and with time to spare, every one finds all 100.
    let options = Options::new(64).time_budget(Duration::from_secs(60));
    assert_eq!(search(&Scan::new(Arc::clone(&records)), 0, &options).matches.len(), 100);
    assert_eq!(search(&index, 0, &options).matches.len(), 100);
}

#[test]
fn a_spent_time_budget_stops_an_index_search_before_it_reads_a_posting() {
    let mut rng = Rng::new(2);
    let values: Vec<u64> = (0..100_000).map(|_| rng.next()).collect();
    let records = Arc::new(Records::from_values(values).expect("fits"));
    for chunks in [4, 8] {
        let index = MultiIndex::new(Arc::clone(&records), chunks, 1).expect("valid");
        for radius in [0, 5, 8] {
            // The index itself, not its fallback to a scan.
            assert!(!index.scans_at(radius));
            let options = Options::new(radius).time_budget(Duration::ZERO);
            for found in search_batch(&index, &[0, records.value(7), u64::MAX], &options) {
                assert_eq!(found.cut_by, Some(Cut::Time));
                assert_eq!(found.candidates, 0);
            }
        }
    }
}

#[test]
fn a_time_budget_stops_an_index_search_inside_one_dense_key() {
    // A million duplicates share every chunk, so a radius-0 search probes a single key holding a
    // million postings. Reading them all takes far longer than the budget, and the search must
    // notice the deadline among them, not only between keys.
    let records = Arc::new(Records::from_values(vec![0x1234_5678_9abc_def0u64; 1_000_000]).expect("fits"));
    let index = MultiIndex::new(records, 4, 1).expect("valid");
    assert!(!index.scans_at(0));
    let found = search(
        &index,
        0x1234_5678_9abc_def0,
        &Options::new(0).time_budget(Duration::from_micros(100)),
    );
    assert_eq!(found.cut_by, Some(Cut::Time));
    assert!(found.candidates < 1_000_000, "read {} postings", found.candidates);
    assert!(found.matches.iter().all(|m| m.distance == 0));
}

/// Search `queries` with a budget that runs out after the search has begun but long before it can
/// finish, and check it stopped part way through. Setting up a large batch can itself use a short
/// budget on a loaded machine, so the budget grows from 50 ms until the search gets to work.
fn check_stops_part_way<V: Value, S: Search<V>>(variant: &S, queries: &[V]) {
    let all = (variant.len() * queries.len()) as u64;
    for budget in [50, 100, 200] {
        let options = Options::new(V::BITS / 8).time_budget(Duration::from_millis(budget));
        let found = search_batch(variant, queries, &options);
        assert!(
            found.iter().all(|found| found.cut_by == Some(Cut::Time)),
            "{} ignored its deadline of {budget} ms",
            variant.variant()
        );
        let read: u64 = found.iter().map(|found| found.candidates).sum();
        assert!(read < all, "{} read all {all}", variant.variant());
        if read > 0 {
            return;
        }
    }
    panic!("{} never began within 200 ms", variant.variant());
}

#[test]
fn a_time_budget_stops_a_batch_inside_a_single_tile() {
    // 5,000 records, less than one tile, against 300,000 queries: 1.5 billion comparisons, which
    // no path finishes in 50 ms. A deadline checked only between tiles would never be seen.
    let mut rng = Rng::new(4);
    let values: Vec<u64> = (0..5_000).map(|_| rng.next()).collect();
    let queries: Vec<u64> = (0..300_000).map(|_| rng.next()).collect();
    let records = Arc::new(with_ids(&mut rng, &values));
    for isa in Isa::available() {
        check_stops_part_way(&Scan::with_isa(Arc::clone(&records), isa).expect("available"), &queries);
    }
    let dir = TempDir::new();
    snapshot::write(&dir.0, &records, 1_000_000).expect("written");
    check_stops_part_way(
        &crate::support::map::<u64>(&dir.0, Verify::SizesOnly).expect("maps"),
        &queries,
    );

    let wide: Vec<[u64; 4]> = (0..5_000).map(|_| rng.value()).collect();
    let wide_queries: Vec<[u64; 4]> = (0..300_000).map(|_| rng.value()).collect();
    let wide = Arc::new(with_ids(&mut rng, &wide));
    for isa in Isa::available() {
        check_stops_part_way(
            &Scan::with_isa(Arc::clone(&wide), isa).expect("available"),
            &wide_queries,
        );
    }
    let dir = TempDir::new();
    snapshot::write(&dir.0, &wide, 1_000_000).expect("written");
    check_stops_part_way(
        &crate::support::map::<[u64; 4]>(&dir.0, Verify::SizesOnly).expect("maps"),
        &wide_queries,
    );
}

/// A variant whose time budget runs out after it has found a match at each of `distances`, at
/// positions 0, 1, ..., before reaching a nearer record at the end of the set.
#[derive(Debug)]
struct RunsOutOfTime {
    distances: Vec<u32>,
}

impl Search<u64> for RunsOutOfTime {
    fn variant(&self) -> String {
        "runs-out-of-time".to_owned()
    }

    fn len(&self) -> usize {
        self.distances.len() + 1
    }

    fn has_ids(&self) -> bool {
        false
    }

    fn id(&self, _position: usize) -> Option<u64> {
        None
    }

    fn value(&self, position: usize) -> u64 {
        // A value at the position's distance from the query 0; the last record, never reached,
        // equals the query.
        self.distances
            .get(position)
            .map_or(0, |&distance| (1u64 << distance) - 1)
    }

    fn memory(&self) -> Memory {
        Memory::default()
    }

    fn collect(&self, _: &[u64], _: u32, _: Share, _: &Stop, out: &mut [HitList<'_>]) -> bool {
        for list in out {
            for (position, &distance) in self.distances.iter().enumerate() {
                list.hits.push(Hit {
                    position: position as u32,
                    distance,
                });
            }
            list.trim();
        }
        true
    }
}

#[test]
fn a_time_cut_returns_only_matches_no_unreached_record_can_be_nearer_than() {
    // Found a match at distance 8 before time ran out, but a record at distance 0 was never
    // reached: returning the distance-8 match would claim it is the nearest when it isn't.
    let variant = RunsOutOfTime { distances: vec![8] };
    let found = search(&variant, 0, &Options::new(8).time_budget(Duration::from_secs(1)));
    assert!(found.matches.is_empty());
    assert_eq!(found.cut_by, Some(Cut::Time));

    // A match at distance 0 is proven nearest whatever else exists, so it is kept.
    let variant = RunsOutOfTime {
        distances: vec![8, 0, 3],
    };
    let found = search(
        &variant,
        0,
        &Options::new(8).time_budget(Duration::from_secs(1)).limit(5),
    );
    assert_eq!(
        found
            .matches
            .iter()
            .map(|m| (m.position, m.distance))
            .collect::<Vec<_>>(),
        [(1, 0)]
    );
    assert_eq!(found.cut_by, Some(Cut::Time));
}

/// The most hits a list keeping `keep` may hold when a share returns: twice what it keeps, its
/// slack of 4,096, and one tile of a scan, 16,384.
const fn held_at_most(keep: usize) -> usize {
    2 * keep + 4096 + 16_384
}

/// 200,000 records all within distance 1 of the query 0: 199,990 at distance 1, then the 10
/// nearest, at distance 0, last of all.
fn nearest_last() -> Arc<Records<u64>> {
    let count = 200_000u64;
    let values = (0..count).map(|i| if i >= count - 10 { 0 } else { 1u64 << (i % 64) });
    Arc::new(Records::from_records((1..).zip(values)).expect("ids rise"))
}

#[test]
fn a_size_budget_bounds_the_hits_held_while_searching_and_still_keeps_the_nearest() {
    let records = nearest_last();
    check_size_budget(|| Scan::new(Arc::clone(&records)));
    check_size_budget(|| MultiIndex::new(Arc::clone(&records), 4, 1).expect("valid"));
    for strategy in [Strategy::Scan, Strategy::MultiIndex] {
        check_size_budget(|| {
            Planned::new(Arc::clone(&records), usize::MAX, 1)
                .force(Some(strategy))
                .expect("has tables")
        });
    }
}

fn check_size_budget<S: Search<u64>>(make: impl Fn() -> S) {
    let nearest: Vec<_> = (199_991..=200_000).map(Some).collect();
    for threads in [1, 2] {
        let watched = Watched::new(make());
        let options = Options::new(1).max_matches(10).threads(threads);
        for found in search_batch(&watched, &[0, 0, 0], &options) {
            assert_eq!(found.matches.iter().map(|m| m.id).collect::<Vec<_>>(), nearest);
            assert_eq!(found.cut_by, Some(Cut::Size));
        }
        assert!(
            watched.peak() <= held_at_most(10),
            "{} on {threads} threads held {} hits for a size budget of 10",
            watched.variant(),
            watched.peak()
        );
    }
}

#[test]
fn a_limit_bounds_the_hits_held_too() {
    let watched = Watched::new(Scan::new(nearest_last()));
    let found = search(&watched, 0, &Options::new(1).limit(3));
    assert_eq!(found.matches.len(), 3);
    assert_eq!(found.cut_by, Some(Cut::Limit));
    assert!(watched.peak() <= held_at_most(3), "held {}", watched.peak());
}

#[test]
fn excluded_zeros_are_dropped_while_searching_not_held_to_the_end() {
    // 200,000 all-zero records within the radius, and 5 that count, first.
    let values = (0..200_005u64).map(|i| if i < 5 { 1u64 << i } else { 0 });
    let records = Arc::new(Records::from_records((1..).zip(values)).expect("ids rise"));
    let watched = Watched::new(Scan::new(records));
    let found = search(&watched, 0, &Options::new(1).exclude_zero(true));
    assert_eq!(
        found.matches.iter().map(|m| m.id).collect::<Vec<_>>(),
        (1..=5).map(Some).collect::<Vec<_>>()
    );
    assert!(found.is_complete());
    assert!(watched.peak() <= held_at_most(0), "held {}", watched.peak());
}

#[test]
fn excluding_zero_drops_only_all_zero_values() {
    let found = search(&Scan::new(records()), 0, &Options::new(1).exclude_zero(true));
    assert_eq!(
        found.matches.iter().map(|m| m.id).collect::<Vec<_>>(),
        [Some(20), Some(40)]
    );
    assert!(found.is_complete());
}

#[test]
fn a_set_without_ids_returns_matches_without_ids_in_position_order() {
    let records = Arc::new(Records::from_values([5u64, 4, 5, 7]).expect("fits"));
    let found = search(&Scan::new(records), 5, &Options::new(1));
    let got: Vec<_> = found.matches.iter().map(|m| (m.position, m.id, m.distance)).collect();
    assert_eq!(got, [(0, None, 0), (2, None, 0), (1, None, 1), (3, None, 1)]);
}

#[test]
fn an_empty_set_finds_nothing_and_is_complete() {
    let empty = Arc::new(Records::<[u64; 4]>::with_ids());
    let found = search_batch(&Scan::new(empty), &[[0; 4], [1; 4]], &Options::new(256).threads(4));
    assert_eq!(found.len(), 2);
    assert!(
        found
            .iter()
            .all(|found| found.matches.is_empty() && found.is_complete())
    );
}

#[test]
fn a_batch_returns_one_result_a_query_in_query_order() {
    let found = search_batch(&Scan::new(records()), &[0b11111, 0], &Options::new(0));
    assert_eq!(found[0].matches[0].id, Some(60));
    assert_eq!(found[1].matches[0].id, Some(50));
}

#[test]
fn zero_threads_counts_as_one() {
    let found = search(&Scan::new(records()), 0, &Options::new(0).threads(0));
    assert_eq!(found.matches.len(), 1);
}

#[test]
fn shares_split_a_range_into_consecutive_parts_that_cover_it() {
    for length in [0, 1, 63, 64, 1_000, 65_537] {
        for count in 1..9 {
            let mut next = 0;
            for index in 0..count {
                let range = Share { index, count }.range(length);
                assert_eq!(range.start, next, "length {length}, share {index} of {count}");
                if index + 1 < count {
                    assert_eq!(range.len() % 64, 0);
                }
                next = range.end;
            }
            assert_eq!(next, length);
        }
    }
}
