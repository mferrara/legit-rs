//! Every variant, on every path this CPU has, returns exactly the reference's matches.

use std::sync::Arc;

use legit_hamming::{Found, Isa, Options, Records, Reference, Scan, Search, Value, search_batch};

use crate::support::{Rng, adversarial, planned_variants, queries, variants, with_ids};

fn key<V: Value>(found: &Found<V>) -> Vec<(u32, Option<u64>, V, u32)> {
    found
        .matches
        .iter()
        .map(|m| (m.position, m.id, m.value, m.distance))
        .collect()
}

fn check_all<V: Value>(records: Records<V>, queries: &[V], radii: &[u32]) {
    let records = Arc::new(records);
    let reference = Reference::new(Arc::clone(&records));
    let (variants, _dir) = variants(&records);
    for &radius in radii {
        let expected = search_batch(&reference, queries, &Options::new(radius));
        for threads in [1, 3] {
            let options = Options::new(radius).threads(threads);
            for variant in &variants {
                let found = search_batch(variant.as_ref(), queries, &options);
                assert_eq!(found.len(), expected.len());
                for (query, (found, expected)) in found.iter().zip(&expected).enumerate() {
                    assert!(found.is_complete(), "{} cut a search short", variant.variant());
                    assert_eq!(
                        key(found),
                        key(expected),
                        "{} on {threads} threads, radius {radius}, query {query}",
                        variant.variant()
                    );
                }
            }
        }
    }
}

#[test]
fn every_variant_matches_the_reference_on_adversarial_64_bit_records() {
    for seed in 0..4 {
        let mut rng = Rng::new(seed);
        let radius = [3, 5, 8, 12][seed as usize];
        let anchors: Vec<u64> = (0..5).map(|_| rng.value()).collect();
        let values = adversarial(&mut rng, 3_001 + seed as usize * 517, &anchors, radius);
        let queries = queries(&mut rng, &values, &anchors);
        let records = with_ids(&mut rng, &values);
        check_all(records, &queries, &[0, 1, radius, radius + 1, 16]);
    }
}

#[test]
fn every_variant_matches_the_reference_on_64_bit_values_without_ids() {
    let mut rng = Rng::new(10);
    let anchors: Vec<u64> = (0..4).map(|_| rng.value()).collect();
    let values = adversarial(&mut rng, 2_049, &anchors, 5);
    let queries = queries(&mut rng, &values, &anchors);
    check_all(Records::from_values(values).expect("fits"), &queries, &[0, 5, 6, 64]);
}

#[test]
fn every_variant_matches_the_reference_on_adversarial_256_bit_records() {
    for seed in 0..3 {
        let mut rng = Rng::new(100 + seed);
        let radius = [8, 31, 40][seed as usize];
        let anchors: Vec<[u64; 4]> = (0..5).map(|_| rng.value()).collect();
        let values = adversarial(&mut rng, 2_003 + seed as usize * 331, &anchors, radius);
        let queries = queries(&mut rng, &values, &anchors);
        let records = with_ids(&mut rng, &values);
        check_all(records, &queries, &[0, radius, radius + 1, 64]);
    }
}

#[test]
fn every_variant_matches_the_reference_at_the_full_width() {
    let mut rng = Rng::new(7);
    let anchors: Vec<[u64; 4]> = vec![rng.value()];
    let values = adversarial(&mut rng, 300, &anchors, 31);
    let queries = queries(&mut rng, &values, &anchors);
    check_all(Records::from_values(values).expect("fits"), &queries, &[255, 256, 300]);
}

/// Every way [`Planned`](legit_hamming::Planned) runs, against the reference, at every radius from
/// 0 to the width and one past it on 1 thread, and on 3 threads at every `threaded`th radius.
fn check_planned_at_every_radius<V: Value>(records: Records<V>, queries: &[V], threaded: u32) {
    let records = Arc::new(records);
    let reference = Reference::new(Arc::clone(&records));
    let planned = planned_variants(&records);
    for radius in 0..=V::BITS + 1 {
        let expected = search_batch(&reference, queries, &Options::new(radius));
        let threads: &[usize] = if radius % threaded == 0 { &[1, 3] } else { &[1] };
        for &threads in threads {
            let options = Options::new(radius).threads(threads);
            for variant in &planned {
                let found = search_batch(variant, queries, &options);
                for (query, (found, expected)) in found.iter().zip(&expected).enumerate() {
                    assert!(found.plan.is_some(), "{} gave no plan", variant.variant());
                    assert_eq!(
                        key(found),
                        key(expected),
                        "{} on {threads} threads, radius {radius}, query {query}",
                        variant.variant()
                    );
                }
            }
        }
    }
}

#[test]
fn planned_matches_the_reference_at_every_64_bit_radius_with_tables_and_without_and_forced_each_way() {
    let mut rng = Rng::new(300);
    let anchors: Vec<u64> = (0..4).map(|_| rng.value()).collect();
    let values = adversarial(&mut rng, 1_200, &anchors, 8);
    let queries = queries(&mut rng, &values, &anchors);
    check_planned_at_every_radius(with_ids(&mut rng, &values), &queries, 1);
}

#[test]
fn planned_matches_the_reference_at_every_256_bit_radius_with_tables_and_without_and_forced_each_way() {
    let mut rng = Rng::new(301);
    let anchors: Vec<[u64; 4]> = (0..3).map(|_| rng.value()).collect();
    let values = adversarial(&mut rng, 400, &anchors, 31);
    // A probe forced at a radius near the width looks up most of the 16 tables' 65,536 keys, so
    // fewer queries: the anchors, zero, all ones, two stored values and a random one...
    let mut queries = queries(&mut rng, &values, &anchors);
    queries.truncate(anchors.len() + 5);
    check_planned_at_every_radius(Records::from_values(values).expect("fits"), &queries, 4);
}

#[test]
fn every_variant_returns_every_record_that_shares_a_value() {
    // Thousands of ids with one value, as real collections have: nothing deduplicates by value...
    let mut rng = Rng::new(302);
    let shared: u64 = rng.value();
    let near = rng.flip(shared, 3);
    let mut values: Vec<u64> = (0..6_000).map(|_| rng.value()).collect();
    for position in (0..values.len()).step_by(2) {
        values[position] = shared;
    }
    values[1] = near;
    let records = Arc::new(with_ids(&mut rng, &values));
    let (variants, _dir) = variants(&records);
    let expected: Vec<Option<u64>> = (0..values.len())
        .filter(|&position| values[position] == shared)
        .map(|position| records.id(position))
        .collect();
    assert_eq!(expected.len(), 3_000);
    for variant in &variants {
        for threads in [1, 2] {
            let found = legit_hamming::search(variant.as_ref(), shared, &Options::new(3).threads(threads));
            let at_zero: Vec<Option<u64>> = found.matches.iter().filter(|m| m.distance == 0).map(|m| m.id).collect();
            assert_eq!(at_zero, expected, "{} on {threads} threads", variant.variant());
            assert_eq!(found.matches.len(), 3_001, "{}", variant.variant());
            assert_eq!(found.matches[3_000].id, records.id(1));
        }
    }
}

/// The path [`Isa::best_for`] picks for `V`, and that a default [`Scan`] runs, is one of the scan
/// paths [`variants`] holds, so the tests above check it against the reference on this machine.
fn assert_the_chosen_path_is_checked<V: Value>(values: Vec<V>) {
    let records = Arc::new(Records::from_values(values).expect("fits"));
    let chosen = Isa::best_for::<V>();
    assert_eq!(Scan::new(Arc::clone(&records)).variant(), format!("scan/{chosen}"));
    let (variants, _dir) = variants(&records);
    let names: Vec<String> = variants.iter().map(|variant| variant.variant()).collect();
    assert!(
        names.contains(&format!("scan/{chosen}")),
        "{} bits: {chosen} is chosen but not checked: {names:?}",
        V::BITS
    );
}

#[test]
fn the_path_chosen_for_each_width_is_one_the_suite_checks_against_the_reference() {
    assert_the_chosen_path_is_checked::<u64>(vec![1, 2, 3]);
    assert_the_chosen_path_is_checked::<[u64; 4]>(vec![[1, 2, 3, 4], [5, 6, 7, 8]]);
}

#[test]
fn every_variant_on_every_path_reports_its_path_by_name() {
    let records = Arc::new(Records::from_values([1u64, 2, 3]).expect("fits"));
    let (variants, _dir) = variants(&records);
    let names: Vec<String> = variants.iter().map(|variant| variant.variant()).collect();
    assert!(names.contains(&"scan/scalar".to_owned()), "{names:?}");
    assert!(names.contains(&"multi-index/4x16".to_owned()), "{names:?}");
    assert!(names.contains(&"mapped/scalar".to_owned()), "{names:?}");
    assert!(names.contains(&"planned/scalar+4x16".to_owned()), "{names:?}");
    assert!(
        names
            .iter()
            .any(|name| name.starts_with("planned/") && !name.contains('+')),
        "{names:?}"
    );
    assert!(
        names.iter().any(|name| name.ends_with("forced multi-index")),
        "{names:?}"
    );
    for isa in Isa::available() {
        assert!(names.contains(&format!("scan/{isa}")), "{names:?}");
    }
}
