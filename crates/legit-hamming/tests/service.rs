//! The search service without Redis: every error type, each limit at and just over its bound,
//! replies cut by limit, size and time, subsets, values-only sets, a swap while searches run, a
//! broken new snapshot leaving the old one served, and `stats` in each state.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;

use legit_hamming::service::{
    Catalog, ErrorType, Event, Lane, Limits, LoadConfig, Service, ServiceError, SetSpec, TableMemory,
};
use legit_hamming::{Records, Value, snapshot};
use serde_json::{Value as Json, json};

use crate::support::{Rng, TempDir};

/// A set's directory with snapshots written into it.
pub struct SetDir(pub TempDir);

impl SetDir {
    pub fn new() -> Self {
        let dir = TempDir::new();
        fs::create_dir_all(&dir.0).expect("a set directory");
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0.0
    }

    /// Write `records` as the snapshot `name`, and point `CURRENT` at it.
    pub fn publish<V: Value>(&self, name: &str, records: &Records<V>) {
        self.write(name, records);
        self.point(name);
    }

    pub fn write<V: Value>(&self, name: &str, records: &Records<V>) {
        snapshot::write(&self.path().join(name), records, 997).expect("the snapshot is written");
    }

    pub fn point(&self, name: &str) {
        fs::write(self.path().join("CURRENT"), format!("{name}\n")).expect("CURRENT is written");
    }
}

/// Load settings for tests: two threads, tables built, no neighbour table unless asked.
pub fn load_config(neighbours: bool) -> LoadConfig {
    let mut config = LoadConfig::default();
    config.threads = 2;
    config.neighbours = neighbours;
    config.sample = 200;
    config
}

/// A service over `specs`, loaded.
pub fn service(specs: Vec<SetSpec>, limits: Limits) -> Service {
    let catalog = Catalog::new(specs, load_config(false)).expect("a valid catalog");
    catalog.refresh(&mut |event| assert!(!matches!(event, Event::Failed { .. }), "a load failed: {event:?}"));
    Service::new(Arc::new(catalog), limits, 2)
}

/// Random records with ids, some values repeated many times.
pub fn records<V: Value>(rng: &mut Rng, count: usize) -> Records<V> {
    let mut values: Vec<V> = (0..count).map(|_| rng.value()).collect();
    for index in (0..count).step_by(7) {
        values[index] = values[0];
    }
    for index in (3..count).step_by(11) {
        values[index] = rng.flip(values[1], 1 + (index as u32 % 5));
    }
    crate::support::with_ids(rng, &values)
}

/// Every record within `radius` of `query`, as the result's matches: by distance, then id.
pub fn reference<V: Value>(records: &Records<V>, query: V, radius: u32, exclude_zero: bool) -> Vec<Json> {
    let mut found: Vec<(u32, usize)> = (0..records.len())
        .map(|position| (records.value(position).distance(&query), position))
        .filter(|&(distance, position)| distance <= radius && !(exclude_zero && records.value(position).is_zero()))
        .collect();
    found.sort_unstable();
    found
        .into_iter()
        .map(|(distance, position)| match records.id(position) {
            Some(id) => json!({"id": id, "value": records.value(position).to_hex(), "distance": distance}),
            None => json!({"value": records.value(position).to_hex(), "distance": distance}),
        })
        .collect()
}

pub fn search(service: &Service, options: &Json, lane: Lane) -> Result<Json, ServiceError> {
    service
        .search(&options.to_string(), lane)
        .map(|answer| serde_json::from_str(&answer.json).expect("the result is JSON"))
}

fn refused(service: &Service, options: &Json, lane: Lane) -> ServiceError {
    match search(service, options, lane) {
        Ok(_) => panic!("the request was answered, not refused"),
        Err(error) => error,
    }
}

fn options(index: &str, width: u32, radius: u32, values: &[String]) -> Json {
    json!({"format": 1, "index": index, "width": width, "radius": radius, "values": values})
}

#[test]
fn a_search_returns_every_match_the_reference_does_at_both_widths() {
    let mut rng = Rng::new(1);
    let (narrow, wide) = (SetDir::new(), SetDir::new());
    let narrow_records = records::<u64>(&mut rng, 5_000);
    let wide_records = records::<[u64; 4]>(&mut rng, 3_000);
    narrow.publish("2026-12-02T12-00-00Z", &narrow_records);
    wide.publish("w1", &wide_records);
    let service = service(
        vec![
            SetSpec::index("narrow", narrow.path()),
            SetSpec::index("wide", wide.path()),
        ],
        Limits::default(),
    );
    for radius in [0, 3, 8, 16] {
        let queries = [
            narrow_records.value(0),
            rng.flip(narrow_records.value(1), 2),
            rng.value(),
        ];
        let hex: Vec<String> = queries.iter().map(Value::to_hex).collect();
        let result = search(&service, &options("narrow", 64, radius, &hex), Lane::Bulk).expect("answered");
        assert_eq!(result["format"], 1);
        assert_eq!(result["index"], "narrow");
        assert_eq!(result["snapshot"], "2026-12-02T12-00-00Z");
        assert_eq!(result["seq"], 0);
        assert_eq!(result["exact"], true);
        assert!(result.get("subset").is_none());
        for (query, entry) in queries.iter().zip(result["queries"].as_array().expect("queries")) {
            assert_eq!(entry["complete"], true);
            assert!(entry.get("cut_by").is_none());
            assert!(["scan", "multi-index"].contains(&entry["plan"].as_str().expect("a plan")));
            assert_eq!(
                entry["matches"].as_array().expect("matches"),
                &reference(&narrow_records, *query, radius, false),
                "radius {radius}"
            );
        }
    }
    for radius in [0, 31, 96] {
        let query = rng.flip(wide_records.value(1), 3);
        let result = search(&service, &options("wide", 256, radius, &[query.to_hex()]), Lane::Fast).expect("answered");
        assert_eq!(
            result["queries"][0]["matches"].as_array().expect("matches"),
            &reference(&wide_records, query, radius, false),
            "radius {radius}"
        );
    }
}

#[test]
fn every_record_of_a_value_is_returned_and_zero_can_be_left_out() {
    let set = SetDir::new();
    let records =
        Records::from_records((1..=600u64).map(|id| (id, if id % 3 == 0 { 0 } else { 0b111 }))).expect("records");
    set.publish("s", &records);
    let service = service(vec![SetSpec::index("dups", set.path())], Limits::default());
    let result = search(
        &service,
        &options("dups", 64, 3, &[format!("{:016x}", 0b1u64)]),
        Lane::Bulk,
    )
    .expect("answered");
    assert_eq!(result["queries"][0]["matches"].as_array().map(Vec::len), Some(600));
    let mut request = options("dups", 64, 3, &[format!("{:016x}", 0b1u64)]);
    request["exclude_zero"] = json!(true);
    let result = search(&service, &request, Lane::Bulk).expect("answered");
    let matches = result["queries"][0]["matches"].as_array().expect("matches");
    assert_eq!(matches, &reference(&records, 0b1, 3, true));
    assert_eq!(matches.len(), 400);
}

#[test]
fn each_error_type_is_given_with_its_fields() {
    let mut rng = Rng::new(2);
    let (index, subset) = (SetDir::new(), SetDir::new());
    index.publish("a", &records::<u64>(&mut rng, 500));
    subset.publish("b", &Records::from_values([1u64, 2, 3]).expect("values"));
    let empty = SetDir::new();
    let service = service(
        vec![
            SetSpec::index("images", index.path()),
            SetSpec::subset("images", "flagged", subset.path()),
            SetSpec::index("later", empty.path()),
        ],
        Limits::default(),
    );
    let value = "00000000000000ff".to_owned();
    let invalid = [
        "not json".to_owned(),
        "[]".to_owned(),
        String::new(),
        json!({"format": 2, "index": "images", "width": 64, "radius": 1, "values": [value]}).to_string(),
        json!({"index": "images", "width": 64, "radius": 1, "values": [value]}).to_string(),
        json!({"format": 1, "index": "images", "width": 64, "radius": 1, "values": [value], "limt": 3}).to_string(),
        json!({"format": 1, "index": "images", "width": 32, "radius": 1, "values": [value]}).to_string(),
        json!({"format": 1, "index": "images", "width": 64, "radius": -1, "values": [value]}).to_string(),
        json!({"format": 1, "index": "images", "width": 64, "radius": 1, "values": []}).to_string(),
        json!({"format": 1, "index": "images", "width": 64, "radius": 1, "values": ["xyz"]}).to_string(),
        json!({"format": 1, "index": "images", "width": 64, "radius": 1, "values": [value.repeat(4)]}).to_string(),
        json!({"format": 1, "index": "images", "width": 64, "radius": 1, "values": [value], "limit": 0}).to_string(),
        json!({"format": 1, "index": "images", "width": 64, "radius": 1, "values": [value], "exclude_zero": 1})
            .to_string(),
        json!({"format": 1, "index": 7, "width": 64, "radius": 1, "values": [value]}).to_string(),
    ];
    for text in &invalid {
        let error = service.search(text, Lane::Fast).expect_err("refused");
        assert_eq!(error.error_type, ErrorType::InvalidOptions, "for {text}");
        let object: Json = serde_json::from_str(&error.to_json()).expect("JSON");
        assert_eq!(object["error_type"], "invalid_options");
        assert_eq!(object["format"], 1);
    }

    let long = "x".repeat(200);
    let error = refused(
        &service,
        &options(&long, 64, 1, std::slice::from_ref(&value)),
        Lane::Fast,
    );
    assert_eq!(error.error_type, ErrorType::UnknownIndex);
    assert!(error.message.contains(&"x".repeat(64)) && !error.message.contains(&"x".repeat(65)));

    let mut request = options("images", 64, 1, std::slice::from_ref(&value));
    request["subset"] = json!("y".repeat(100));
    let error = refused(&service, &request, Lane::Fast);
    assert_eq!(error.error_type, ErrorType::UnknownSubset);
    assert!(error.message.contains(&"y".repeat(64)) && !error.message.contains(&"y".repeat(65)));

    let error = refused(&service, &options("images", 256, 1, &[value.repeat(4)]), Lane::Fast);
    assert_eq!(error.error_type, ErrorType::WidthMismatch);

    let error = refused(
        &service,
        &options("images", 64, 1, &[value.clone(), value.clone()]),
        Lane::Fast,
    );
    assert_eq!(error.error_type, ErrorType::TooManyValues);

    let error = refused(
        &service,
        &options("images", 64, 17, std::slice::from_ref(&value)),
        Lane::Fast,
    );
    assert_eq!(error.error_type, ErrorType::RadiusTooLarge);
    assert_eq!(error.max_radius, Some(16));
    let object: Json = serde_json::from_str(&error.to_json()).expect("JSON");
    assert_eq!(object["max_radius"], 16);
    assert_eq!(error.fields(), [("max_radius", "16".to_owned())]);

    let error = refused(
        &service,
        &options("later", 64, 1, std::slice::from_ref(&value)),
        Lane::Fast,
    );
    assert_eq!(error.error_type, ErrorType::NotReady);
    assert_eq!(error.state, Some("empty"));
    assert_eq!(
        serde_json::from_str::<Json>(&error.to_json()).expect("JSON")["state"],
        "empty"
    );

    // `internal` is for faults in the service itself, which no request can cause; its code is
    // the contract's...
    assert_eq!(ErrorType::Internal.as_str(), "internal");
}

#[test]
fn a_bad_value_is_named_by_its_position_and_what_is_wrong_without_its_text() {
    let set = SetDir::new();
    set.publish("a", &records::<u64>(&mut Rng::new(5), 10));
    let service = service(vec![SetSpec::index("images", set.path())], Limits::default());
    let good = "00000000000000ff";
    for (values, message) in [
        (
            json!([good, "abc123"]),
            "`values[1]` is 6 characters long; a value at this width is 16 hex digits",
        ),
        (
            json!(["zz0000000000beef"]),
            "`values[0]` holds a character that isn't a hex digit; a value at this width is 16 hex digits",
        ),
        (
            json!([good, good, 7]),
            "`values[2]` isn't a string; a value at this width is 16 hex digits",
        ),
    ] {
        let request = json!({"format": 1, "index": "images", "width": 64, "radius": 1, "values": values});
        let error = refused(&service, &request, Lane::Bulk);
        assert_eq!(error.error_type, ErrorType::InvalidOptions);
        assert_eq!(error.message, message);
    }
}

#[test]
fn each_limit_holds_at_its_bound_and_refuses_just_over() {
    let mut rng = Rng::new(3);
    let set = SetDir::new();
    // Twenty records at distance 0 from the query, then others farther away...
    let mut values: Vec<u64> = vec![0xff; 20];
    values.extend((0..200).map(|_| rng.value::<u64>()));
    let records = crate::support::with_ids(&mut rng, &values);
    set.publish("s", &records);
    let mut limits = Limits::default();
    limits.max_values = 3;
    limits.max_values_fast = 2;
    limits.max_options_bytes = 400;
    limits.max_radius_64 = 10;
    limits.max_matches = 20;
    let service = service(vec![SetSpec::index("m", set.path())], limits);
    let value = format!("{:016x}", 0xffu64);

    let three = vec![value.clone(); 3];
    assert!(search(&service, &options("m", 64, 0, &three), Lane::Bulk).is_ok());
    let four = vec![value.clone(); 4];
    assert_eq!(
        refused(&service, &options("m", 64, 0, &four), Lane::Bulk).error_type,
        ErrorType::TooManyValues
    );
    assert!(search(&service, &options("m", 64, 0, &three[..2]), Lane::Fast).is_ok());
    assert_eq!(
        refused(&service, &options("m", 64, 0, &three), Lane::Fast).error_type,
        ErrorType::TooManyValues
    );

    assert!(
        search(
            &service,
            &options("m", 64, 10, std::slice::from_ref(&value)),
            Lane::Fast
        )
        .is_ok()
    );
    let error = refused(
        &service,
        &options("m", 64, 11, std::slice::from_ref(&value)),
        Lane::Fast,
    );
    assert_eq!(
        (error.error_type, error.max_radius),
        (ErrorType::RadiusTooLarge, Some(10))
    );

    let text = options("m", 64, 0, std::slice::from_ref(&value)).to_string();
    let padded = |length: usize| format!("{text:<length$}");
    assert!(service.search(&padded(400), Lane::Fast).is_ok());
    assert_eq!(
        service
            .search(&padded(401), Lane::Fast)
            .expect_err("refused")
            .error_type,
        ErrorType::InvalidOptions
    );

    // Exactly `max_matches` matches: complete. One more: cut by size, the nearest kept...
    let result = search(&service, &options("m", 64, 0, std::slice::from_ref(&value)), Lane::Fast).expect("answered");
    assert_eq!(result["queries"][0]["complete"], true);
    assert_eq!(result["queries"][0]["matches"].as_array().map(Vec::len), Some(20));
    let mut tighter = limits;
    tighter.max_matches = 19;
    let service = Service::new(Arc::clone(service.catalog()), tighter, 2);
    let result = search(&service, &options("m", 64, 0, std::slice::from_ref(&value)), Lane::Fast).expect("answered");
    let entry = &result["queries"][0];
    assert_eq!((&entry["complete"], &entry["cut_by"]), (&json!(false), &json!("size")));
    assert_eq!(
        entry["matches"].as_array().expect("matches")[..],
        reference(&records, 0xff, 0, false)[..19]
    );
}

#[test]
fn a_reply_is_cut_by_limit_by_size_and_by_time_and_says_so() {
    let mut rng = Rng::new(4);
    let set = SetDir::new();
    let records = records::<u64>(&mut rng, 4_000);
    set.publish("s", &records);
    let query = records.value(1);
    let hex = [query.to_hex()];

    let service = service(vec![SetSpec::index("m", set.path())], Limits::default());
    let full = reference(&records, query, 16, false);
    assert!(full.len() > 10);
    let mut request = options("m", 64, 16, &hex);
    request["limit"] = json!(10);
    let result = search(&service, &request, Lane::Fast).expect("answered");
    let entry = &result["queries"][0];
    assert_eq!((&entry["complete"], &entry["cut_by"]), (&json!(false), &json!("limit")));
    assert_eq!(entry["matches"].as_array().expect("matches")[..], full[..10]);
    // A limit of exactly the number of matches cuts nothing...
    request["limit"] = json!(full.len());
    assert_eq!(
        search(&service, &request, Lane::Fast).expect("answered")["queries"][0]["complete"],
        true
    );

    // A result budget too small for every match keeps fewer per query, chosen before the search...
    let mut small = Limits::default();
    small.max_result_bytes = 512 + 96 * 3 + 3 * 5 * 72;
    let sized = Service::new(Arc::clone(service.catalog()), small, 2);
    let three = vec![query.to_hex(); 3];
    let result = search(&sized, &options("m", 64, 16, &three), Lane::Bulk).expect("answered");
    let text = sized
        .search(&options("m", 64, 16, &three).to_string(), Lane::Bulk)
        .expect("answered")
        .json;
    assert!(text.len() <= small.max_result_bytes);
    for entry in result["queries"].as_array().expect("queries") {
        assert_eq!((&entry["complete"], &entry["cut_by"]), (&json!(false), &json!("size")));
        assert_eq!(entry["matches"].as_array().expect("matches")[..], full[..5]);
    }

    // A time budget too short for a scan of many records: only matches at distance 0 are kept...
    let big = SetDir::new();
    let mut values: Vec<[u64; 4]> = (0..120_000).map(|_| rng.value()).collect();
    values[60_000] = [7; 4];
    values[119_000] = [7; 4];
    let big_records = crate::support::with_ids(&mut rng, &values);
    big.publish("big", &big_records);
    let catalog = Catalog::new(vec![SetSpec::index("big", big.path())], {
        let mut config = load_config(false);
        config.table_memory = TableMemory::Bytes(0);
        config
    })
    .expect("a catalog");
    catalog.refresh(&mut |_| {});
    let mut hurried = Limits::default();
    hurried.query_time_ms = 1;
    let timed = Service::new(Arc::new(catalog), hurried, 1);
    let queries: Vec<String> = (0..64).map(|_| [7u64; 4].to_hex()).collect();
    let result = search(&timed, &options("big", 256, 96, &queries), Lane::Bulk).expect("answered");
    let zero = reference(&big_records, [7; 4], 0, false);
    for entry in result["queries"].as_array().expect("queries") {
        assert_eq!((&entry["complete"], &entry["cut_by"]), (&json!(false), &json!("time")));
        assert_eq!(entry["plan"], "scan");
        for found in entry["matches"].as_array().expect("matches") {
            assert_eq!(found["distance"], 0);
            assert!(zero.contains(found));
        }
    }
}

#[test]
fn a_subset_is_searched_alone_and_a_values_only_set_has_no_ids() {
    let mut rng = Rng::new(5);
    let (index, flagged, wrong) = (SetDir::new(), SetDir::new(), SetDir::new());
    let records = records::<[u64; 4]>(&mut rng, 1_000);
    index.publish("i1", &records);
    let flagged_values: Vec<[u64; 4]> = vec![records.value(3), rng.flip(records.value(3), 4), [0; 4]];
    let flagged_records = Records::from_values(flagged_values).expect("values");
    flagged.publish("hourly-1", &flagged_records);
    wrong.publish("w", &Records::from_values([1u64]).expect("values"));
    let catalog = Catalog::new(
        vec![
            SetSpec::subset("images", "flagged", flagged.path()),
            SetSpec::subset("images", "wrong", wrong.path()),
            SetSpec::index("images", index.path()),
        ],
        load_config(false),
    )
    .expect("a catalog");
    let mut failures = Vec::new();
    catalog.refresh(&mut |event| {
        if let Event::Failed { set, code, .. } = event {
            failures.push((set.clone(), *code));
        }
    });
    assert_eq!(failures, [("images.wrong".to_owned(), "width")]);
    let service = Service::new(Arc::new(catalog), Limits::default(), 2);
    let mut request = options("images", 256, 8, &[records.value(3).to_hex()]);
    request["subset"] = json!("flagged");
    let result = search(&service, &request, Lane::Fast).expect("answered");
    assert_eq!(
        (&result["subset"], &result["snapshot"]),
        (&json!("flagged"), &json!("hourly-1"))
    );
    let matches = result["queries"][0]["matches"].as_array().expect("matches");
    assert_eq!(matches, &reference(&flagged_records, records.value(3), 8, false));
    assert_eq!(matches.len(), 2);
    assert!(matches.iter().all(|found| found.get("id").is_none()));
    request["subset"] = json!("wrong");
    assert_eq!(refused(&service, &request, Lane::Fast).error_type, ErrorType::NotReady);
}

#[test]
fn a_swap_while_searches_run_fails_none_and_each_reply_names_what_it_searched() {
    let mut rng = Rng::new(6);
    let set = SetDir::new();
    let first = records::<u64>(&mut rng, 20_000);
    let second = records::<u64>(&mut rng, 30_000);
    set.publish("first", &first);
    let service = Arc::new(service(vec![SetSpec::index("m", set.path())], Limits::default()));
    let queries: Vec<u64> = vec![first.value(0), second.value(0), first.value(5), rng.value()];
    let stop = Arc::new(AtomicBool::new(false));
    let answered = Arc::new(AtomicUsize::new(0));
    let searchers: Vec<_> = (0..2)
        .map(|lane| {
            let (service, stop, queries) = (Arc::clone(&service), Arc::clone(&stop), queries.clone());
            let answered = Arc::clone(&answered);
            thread::spawn(move || {
                let lane = if lane == 0 { Lane::Fast } else { Lane::Bulk };
                let mut replies = Vec::new();
                let mut turn = 0;
                while !stop.load(Ordering::SeqCst) || replies.len() < 4 {
                    let query = queries[turn % queries.len()];
                    turn += 1;
                    let result = search(&service, &options("m", 64, 6, &[query.to_hex()]), lane)
                        .unwrap_or_else(|error| panic!("a search failed during the swap: {}", error.error_type));
                    replies.push((query, result));
                    answered.fetch_add(1, Ordering::SeqCst);
                }
                replies
            })
        })
        .collect();
    // Replies from the first snapshot before the swap, and from the second after it...
    let wait_for = |count: usize| {
        let started = std::time::Instant::now();
        while answered.load(Ordering::SeqCst) < count {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "the searches stalled"
            );
            thread::yield_now();
        }
    };
    wait_for(8);
    set.write("second", &second);
    set.point("second");
    let mut events = Vec::new();
    service.catalog().refresh(&mut |event| events.push(event.clone()));
    assert!(events.iter().any(|event| matches!(
        event,
        Event::Loaded { snapshot, replaced: Some(old), .. } if snapshot == "second" && old == "first"
    )));
    wait_for(answered.load(Ordering::SeqCst) + 8);
    stop.store(true, Ordering::SeqCst);
    let mut seen = [0, 0];
    for searcher in searchers {
        for (query, result) in searcher.join().expect("no searcher panicked") {
            let records = match result["snapshot"].as_str() {
                Some("first") => {
                    seen[0] += 1;
                    &first
                }
                Some("second") => {
                    seen[1] += 1;
                    &second
                }
                other => panic!("a reply names {other:?}"),
            };
            assert_eq!(
                result["queries"][0]["matches"].as_array().expect("matches"),
                &reference(records, query, 6, false)
            );
        }
    }
    assert!(seen[0] > 0 && seen[1] > 0, "replies from each snapshot: {seen:?}");
}

#[test]
fn a_broken_new_snapshot_or_current_leaves_the_old_one_served() {
    let mut rng = Rng::new(7);
    let set = SetDir::new();
    let records = records::<u64>(&mut rng, 3_000);
    set.publish("good", &records);
    let service = service(vec![SetSpec::index("m", set.path())], Limits::default());
    let still_good = |service: &Service| {
        let result = search(service, &options("m", 64, 4, &[records.value(0).to_hex()]), Lane::Fast).expect("answered");
        assert_eq!(result["snapshot"], "good");
    };
    let mut events = Vec::new();
    let mut refresh = |service: &Service| {
        events.clear();
        service.catalog().refresh(&mut |event| events.push(event.clone()));
        events.clone()
    };

    // A part whose bytes don't match its checksum...
    set.write("damaged", &records);
    let part = set.path().join("damaged").join("part-00001.bin");
    let mut bytes = fs::read(&part).expect("a part");
    // A bit of a value, not an id: a damaged id is found as ids out of order before the sum...
    bytes[9] ^= 0x40;
    fs::write(&part, bytes).expect("damaged");
    set.point("damaged");
    let events_now = refresh(&service);
    assert!(
        matches!(
            events_now.as_slice(),
            [Event::Loading { .. }, Event::Failed { code: "checksum", .. }]
        ),
        "{events_now:?}"
    );
    still_good(&service);
    // ...isn't tried again at once while `CURRENT` still names it...
    assert!(refresh(&service).is_empty());
    let stats: Json =
        serde_json::from_str(&service.stats(r#"{"format":1,"index":"m"}"#).expect("stats")).expect("JSON");
    assert_eq!(
        (&stats["state"], &stats["last_failure"]["code"]),
        (&json!("ready"), &json!("checksum"))
    );

    // A part that is a symbolic link...
    set.write("linked", &records);
    let linked = set.path().join("linked");
    fs::rename(linked.join("part-00000.bin"), set.path().join("elsewhere.bin")).expect("moved");
    symlink(set.path().join("elsewhere.bin"), linked.join("part-00000.bin")).expect("a link");
    set.point("linked");
    assert!(matches!(
        refresh(&service).as_slice(),
        [Event::Failed { code: "manifest", .. }]
    ));
    still_good(&service);

    // `CURRENT`s that don't name one directory inside the set's...
    let outside = TempDir::new();
    snapshot::write(&outside.0, &records, 1_000).expect("a snapshot outside");
    symlink(&outside.0, set.path().join("escape")).expect("a link");
    fs::create_dir_all(set.path().join("nested").join("deeper")).expect("dirs");
    for current in [
        "../good",
        "nested/deeper",
        "escape",
        "missing",
        "",
        ".hidden",
        "good\ngood",
        &"a".repeat(300),
    ] {
        fs::write(set.path().join("CURRENT"), format!("{current}\n")).expect("CURRENT is written");
        let events = refresh(&service);
        assert!(
            matches!(events.as_slice(), [Event::Refused { .. }]),
            "CURRENT {current:?}: {events:?}"
        );
        still_good(&service);
        set.point("good");
        assert!(refresh(&service).is_empty());
    }
    fs::remove_file(set.path().join("CURRENT")).expect("removed");
    symlink(set.path().join("elsewhere.bin"), set.path().join("CURRENT")).expect("a link");
    assert!(matches!(refresh(&service).as_slice(), [Event::Refused { .. }]));
    // A refusal is told once, not at every refresh...
    assert!(refresh(&service).is_empty());
    still_good(&service);

    // A sound one is then served...
    fs::remove_file(set.path().join("CURRENT")).expect("removed");
    set.publish("better", &records);
    assert!(matches!(
        refresh(&service).as_slice(),
        [Event::Loading { .. }, Event::Loaded { .. }]
    ));
    let result = search(&service, &options("m", 64, 4, &[records.value(0).to_hex()]), Lane::Fast).expect("answered");
    assert_eq!(result["snapshot"], "better");
}

#[test]
fn stats_reports_each_state() {
    let mut rng = Rng::new(8);
    let set = SetDir::new();
    let first = records::<u64>(&mut rng, 2_000);
    let catalog = Catalog::new(vec![SetSpec::index("m", set.path())], load_config(true)).expect("a catalog");
    let service = Service::new(Arc::new(catalog), Limits::default(), 2);
    let stats = |service: &Service| -> Json {
        serde_json::from_str(&service.stats(r#"{"format":1,"index":"m"}"#).expect("stats")).expect("JSON")
    };

    let empty = stats(&service);
    assert_eq!((&empty["state"], &empty["seq"]), (&json!("empty"), &json!(0)));
    assert!(empty.get("snapshot").is_none() && empty.get("loading").is_none());
    assert_eq!(empty["limits"]["max_matches"], 10_000);
    assert_eq!(empty["limits"]["max_radius_256"], 96);

    set.write("first", &first);
    // `covers_seq`, when the manifest gives it, is read and reported...
    let manifest = set.path().join("first").join("MANIFEST.json");
    let mut object: Json = serde_json::from_str(&fs::read_to_string(&manifest).expect("a manifest")).expect("JSON");
    object["covers_seq"] = json!(42);
    fs::write(&manifest, object.to_string()).expect("written");
    set.point("first");
    let mut seen_loading = None;
    service.catalog().refresh(&mut |event| {
        if matches!(event, Event::Loading { .. }) {
            seen_loading = Some(stats(&service));
        }
    });
    let loading = seen_loading.expect("a load was seen");
    assert_eq!(loading["state"], "loading");
    assert_eq!(loading["loading"]["snapshot"], "first");
    assert_eq!(loading["loading"]["bytes"], 2_000 * 16);

    let ready = stats(&service);
    assert_eq!(ready["state"], "ready");
    let snapshot = &ready["snapshot"];
    assert_eq!(
        (&snapshot["name"], &snapshot["records"]),
        (&json!("first"), &json!(2_000))
    );
    assert_eq!(
        (&snapshot["width"], &snapshot["ids"], &snapshot["tables"]),
        (&json!(64), &json!(true), &json!(true))
    );
    assert_eq!(snapshot["covers_seq"], 42);
    assert!(snapshot["loaded_at"].as_str().is_some_and(|at| at.ends_with('Z')));
    let neighbours = &ready["neighbours"];
    assert_eq!(
        (&neighbours["state"], &neighbours["sample"]),
        (&json!("measured"), &json!(200))
    );
    assert_eq!(neighbours["counts"].as_array().map(Vec::len), Some(17));
    assert!(ready["memory"]["records"].as_u64().is_some_and(|bytes| bytes >= 32_000));

    // A newer snapshot loading beside the one served...
    set.publish("second", &records::<u64>(&mut rng, 1_000));
    let mut seen = None;
    service.catalog().refresh(&mut |event| {
        if matches!(event, Event::Loading { .. }) {
            seen = Some(stats(&service));
        }
    });
    let both = seen.expect("a load was seen");
    assert_eq!(
        (&both["state"], &both["snapshot"]["name"]),
        (&json!("ready"), &json!("first"))
    );
    assert_eq!(both["loading"]["snapshot"], "second");
    assert_eq!(stats(&service)["snapshot"]["name"], "second");
    assert!(stats(&service)["snapshot"]["covers_seq"].is_null());
}

#[test]
fn a_search_of_a_loading_index_is_not_ready_with_its_state() {
    let mut rng = Rng::new(9);
    let set = SetDir::new();
    set.publish("first", &records::<u64>(&mut rng, 1_000));
    let catalog = Catalog::new(vec![SetSpec::index("m", set.path())], load_config(false)).expect("a catalog");
    let service = Service::new(Arc::new(catalog), Limits::default(), 2);
    let request = json!({"format": 1, "index": "m", "width": 64, "radius": 0, "values": ["0000000000000000"]});
    let mut error = None;
    service.catalog().refresh(&mut |event| {
        if matches!(event, Event::Loading { .. }) {
            error = Some(refused(&service, &request, Lane::Fast));
        }
    });
    let error = error.expect("a load was seen");
    assert_eq!((error.error_type, error.state), (ErrorType::NotReady, Some("loading")));
    assert_eq!(error.fraction, Some(0.0));
    let fields: Vec<&str> = error.fields().iter().map(|(name, _)| *name).collect();
    assert_eq!(fields, ["state", "fraction"]);
    assert!(search(&service, &request, Lane::Fast).is_ok());
}

#[test]
fn a_catalog_refuses_bad_names_and_settings() {
    let set = SetDir::new();
    let config = load_config(false);
    for specs in [
        vec![SetSpec::index("Bad", set.path())],
        vec![SetSpec::index("m", set.path()), SetSpec::index("m", set.path())],
        vec![SetSpec::subset("nothing", "s", set.path())],
        vec![SetSpec::index("m", set.path().join("missing"))],
        vec![],
    ] {
        assert!(Catalog::new(specs, config.clone()).is_err());
    }
    assert!(SetSpec::parse_index("images=/srv/x").is_ok());
    assert!(SetSpec::parse_index("images").is_err());
    assert!(SetSpec::parse_subset("images.flagged=/srv/y").is_ok());
    assert!(SetSpec::parse_subset("images=/srv/y").is_err());
    let mut limits = Limits::default();
    assert!(limits.validate().is_ok());
    limits.max_result_bytes = 1_000;
    assert!(limits.validate().is_err());
}
