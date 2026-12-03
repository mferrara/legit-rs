//! The set that plans: what it chooses, what it reports, the threads it takes, and its failures.

use std::sync::Arc;
use std::time::{Duration, Instant};

use legit_hamming::{Cut, Error, Options, Planned, Records, Reference, Search, Stop, Strategy, search, search_batch};

use crate::support::{Rng, Unplanned};

fn uniform(count: usize, seed: u64) -> Arc<Records<u64>> {
    let mut rng = Rng::new(seed);
    Arc::new(Records::from_records((1..).zip((0..count).map(|_| rng.next()))).expect("ids rise"))
}

#[test]
fn a_near_query_probes_the_tables_and_its_estimate_is_the_candidates_it_reads() {
    let records = uniform(100_000, 1);
    let planned = Planned::new(Arc::clone(&records), usize::MAX, 1);
    let query = records.value(500) ^ 0b1001;
    let plan = planned.plan_query(&query, 5);
    assert_eq!(plan.strategy, Strategy::MultiIndex);
    assert!(!plan.forced);
    let estimate = plan.estimate.expect("tables give an estimate");
    assert!(estimate.counted);
    assert_eq!(estimate.keys, 36);
    assert_eq!(estimate.scan_cost, 100_000);
    assert_eq!(
        estimate.probe_cost,
        estimate.keys + Planned::<u64>::CANDIDATE_COST * estimate.candidates
    );
    let found = search(&planned, query, &Options::new(5));
    assert_eq!(found.plan, Some(plan));
    // The bucket sizes are exactly the entries the probe reads...
    assert_eq!(found.candidates, estimate.candidates);
    assert_eq!(found.matches[0].id, Some(501));
    assert_eq!(found.matches[0].distance, 2);
}

#[test]
fn a_radius_at_which_a_probe_would_read_more_than_a_scan_scans() {
    let records = uniform(100_000, 2);
    let planned = Planned::new(Arc::clone(&records), usize::MAX, 1);
    let found = search(&planned, records.value(9), &Options::new(20));
    let plan = found.plan.expect("planned");
    assert_eq!(plan.strategy, Strategy::Scan);
    let estimate = plan.estimate.expect("tables give an estimate");
    assert!(estimate.probe_cost >= estimate.scan_cost);
    // Counting stopped once the probe was sure to cost more...
    assert!(!estimate.counted);
    assert_eq!(found.candidates, 100_000);

    // Where the keys alone outnumber the records, the count isn't started...
    let small = uniform(1_000, 3);
    let plan = Planned::new(Arc::clone(&small), usize::MAX, 1).plan_query(&0, 15);
    let estimate = plan.estimate.expect("tables give an estimate");
    assert_eq!(
        (plan.strategy, estimate.candidates, estimate.counted),
        (Strategy::Scan, 0, false)
    );
    assert!(estimate.keys >= 1_000);
}

#[test]
fn a_batch_mixing_plans_runs_each_query_its_own_way_and_matches_the_reference() {
    // Half the records share one value, so its keys hold 50,000 entries in every table: a query
    // there scans, and a query elsewhere probes...
    let mut rng = Rng::new(4);
    let dense = rng.next();
    let values: Vec<u64> = (0..100_000)
        .map(|i| if i % 2 == 0 { dense } else { rng.next() })
        .collect();
    let records = Arc::new(Records::from_values(values.clone()).expect("fits"));
    let planned = Planned::new(Arc::clone(&records), usize::MAX, 2);
    let queries = [dense, values[1] ^ 1, rng.next(), dense ^ 0b11];
    let reference = Reference::new(Arc::clone(&records));
    for threads in [1, 3] {
        let options = Options::new(2).threads(threads);
        let found = search_batch(&planned, &queries, &options);
        let strategies: Vec<_> = found
            .iter()
            .map(|found| found.plan.expect("planned").strategy)
            .collect();
        assert_eq!(
            strategies,
            [
                Strategy::Scan,
                Strategy::MultiIndex,
                Strategy::MultiIndex,
                Strategy::Scan
            ]
        );
        let expected = search_batch(&reference, &queries, &options);
        for (query, (found, expected)) in found.iter().zip(&expected).enumerate() {
            assert_eq!(found.matches, expected.matches, "query {query} on {threads} threads");
            assert!(found.is_complete());
        }
        assert_eq!(found[0].matches.len(), 50_000);
    }
}

#[test]
fn a_short_call_runs_on_one_thread_and_a_long_one_on_every_thread_given() {
    let records = uniform(1_000_000, 5);
    let planned = Planned::new(Arc::clone(&records), usize::MAX, 2);
    let near = records.value(77) ^ 1;
    // One probe of a few hundred candidates: well under a millisecond, one thread...
    let planning = planned.plan(&[near], 5, 16, &Stop::never());
    assert_eq!(planning.plans[0].strategy, Strategy::MultiIndex);
    assert_eq!(planning.threads, 1);
    // A scan of a million records is 4 threads' worth...
    let planning = planned.plan(&[near], 40, 16, &Stop::never());
    assert_eq!(planning.plans[0].strategy, Strategy::Scan);
    assert_eq!(planning.threads, 4);
    // ...and a batch of them every thread given.
    let batch = vec![near; 100];
    assert_eq!(planned.plan(&batch, 40, 16, &Stop::never()).threads, 16);
    assert_eq!(planned.plan(&batch, 40, 0, &Stop::never()).threads, 1);
    // A forced probe of one query splits at most its four tables between threads...
    let forced = planned.force(Some(Strategy::MultiIndex)).expect("has tables");
    assert_eq!(forced.plan(&[near], 40, 16, &Stop::never()).threads, 4);
    assert!(forced.plan(&[near], 40, 16, &Stop::never()).plans[0].forced);
}

#[test]
fn without_tables_every_query_scans_and_a_probe_cannot_be_forced() {
    let records = uniform(10_000, 6);
    let bytes = Planned::<u64>::table_bytes(10_000);
    assert_eq!(bytes, 4 * (10_000 + 65_537) * 4);
    assert!(Planned::new(Arc::clone(&records), bytes, 1).has_tables());
    let planned = Planned::new(Arc::clone(&records), bytes - 1, 1);
    assert!(!planned.has_tables());
    assert_eq!(planned.memory().index, 0);
    let found = search(&planned, records.value(3), &Options::new(0));
    let plan = found.plan.expect("planned");
    assert_eq!((plan.strategy, plan.estimate), (Strategy::Scan, None));
    assert_eq!(found.candidates, 10_000);
    let error = planned.force(Some(Strategy::MultiIndex)).expect_err("no tables");
    assert!(matches!(error, Error::NoTables));
    assert_eq!(
        error.to_string(),
        "there are no multi-index tables to probe; give them a larger memory budget"
    );
    assert!(!Planned::scan_only(records).has_tables());
}

#[test]
fn a_planned_set_names_its_path_tables_and_forced_plan_and_counts_its_tables() {
    let records = uniform(1_000, 7);
    let planned = Planned::new(Arc::clone(&records), usize::MAX, 1);
    let isa = planned.isa();
    assert_eq!(planned.variant(), format!("planned/{isa}+4x16"));
    assert_eq!(planned.memory().index, Planned::<u64>::table_bytes(1_000));
    assert_eq!(planned.memory().records, records.heap_bytes());
    let forced = planned.force(Some(Strategy::Scan)).expect("scan");
    assert_eq!(forced.variant(), format!("planned/{isa}+4x16 forced scan"));
    let wide = Arc::new(Records::from_values([[1u64; 4], [2; 4]]).expect("fits"));
    let wide = Planned::new(wide, usize::MAX, 1);
    assert_eq!(wide.variant(), format!("planned/{}+16x16", wide.isa()));
    assert_eq!(Planned::<[u64; 4]>::table_bytes(10), 16 * (10 + 65_537) * 4);
}

#[test]
fn a_spent_time_budget_cuts_a_planned_search_whichever_way_it_runs() {
    let records = uniform(200_000, 8);
    let planned = Planned::new(Arc::clone(&records), usize::MAX, 1);
    for radius in [3, 30] {
        let found = search(&planned, 0, &Options::new(radius).time_budget(Duration::ZERO));
        assert_eq!(found.cut_by, Some(Cut::Time));
        assert!(found.matches.iter().all(|m| m.distance == 0));
    }
}

#[test]
fn a_spent_time_budget_stops_planning_before_it_counts_a_bucket() {
    let records = uniform(100_000, 10);
    let planned = Planned::new(Arc::clone(&records), usize::MAX, 1);
    let queries: Vec<u64> = (0..2_000).map(|position| records.value(position) ^ 1).collect();
    // A deadline already past: no bucket is counted, and no query has an estimate...
    let planning = planned.plan(&queries, 8, 1, &Stop::at(Instant::now()));
    assert!(
        planning
            .plans
            .iter()
            .all(|plan| (plan.strategy, plan.estimate) == (Strategy::Scan, None))
    );
    for found in search_batch(&planned, &queries, &Options::new(8).time_budget(Duration::ZERO)) {
        assert_eq!(found.cut_by, Some(Cut::Time));
        assert_eq!(found.plan.and_then(|plan| plan.estimate), None);
        assert_eq!(found.candidates, 0);
    }
    // ...a deadline far off plans every query in full...
    let later = Stop::at(Instant::now() + Duration::from_secs(3_600));
    let planning = planned.plan(&queries, 8, 1, &later);
    assert!(
        planning
            .plans
            .iter()
            .all(|plan| plan.estimate.is_some_and(|estimate| estimate.counted))
    );
    // ...and a forced plan keeps its strategy when planning is cut.
    let forced = planned.force(Some(Strategy::MultiIndex)).expect("has tables");
    let planning = forced.plan(&queries, 8, 1, &Stop::at(Instant::now()));
    assert!(
        planning
            .plans
            .iter()
            .all(|plan| plan.strategy == Strategy::MultiIndex && plan.forced)
    );
}

#[test]
fn a_spent_time_budget_stops_the_planning_a_wrapper_leaves_to_its_planned_set() {
    // A wrapper passes its lists on without plans, so the planned set plans them in `collect`.
    // Counting radius 12's 1,108 keys for each of 200,000 queries takes seconds; with the budget
    // spent, none may be counted, and the search returns in a few tens of milliseconds...
    let records = uniform(100_000, 11);
    let live = Unplanned(Planned::new(Arc::clone(&records), usize::MAX, 1));
    let queries: Vec<u64> = (0..200_000).map(|query| records.value(query % 100_000) ^ 1).collect();
    let started = Instant::now();
    let found = search_batch(&live, &queries, &Options::new(12).time_budget(Duration::ZERO));
    let elapsed = started.elapsed();
    assert!(
        found
            .iter()
            .all(|found| found.cut_by == Some(Cut::Time) && found.candidates == 0)
    );
    assert!(elapsed < Duration::from_secs(1), "a spent search took {elapsed:?}");
}

#[test]
fn a_wrapper_over_a_planned_set_plans_inside_each_share() {
    // A wrapper passes its lists on without plans: the planned set plans them itself...
    let records = uniform(50_000, 9);
    let live = Unplanned(Planned::new(Arc::clone(&records), usize::MAX, 1));
    for threads in [1, 2] {
        let found = search(&live, records.value(10), &Options::new(3).threads(threads));
        let ids: Vec<_> = found.matches.iter().map(|m| m.id).collect();
        assert_eq!(ids, [Some(11)]);
        assert_eq!(found.plan, None);
    }
}
