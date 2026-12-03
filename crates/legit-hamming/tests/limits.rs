//! The bounds a search and a request keep: a hit list on a dense set, a thread count that can't
//! narrow to none, a time budget too long to add to the clock, limits whose sums don't fit, the
//! order a search's options are checked in, a key given twice, a list past its bound, and the
//! command line's own arithmetic on its limits.

use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use legit_hamming::service::{ErrorType, Lane, Limits, SetSpec};
use legit_hamming::{
    HitList, Memory, MultiIndex, Options, Planned, Planning, Records, Reference, Scan, Search, Share, Stop, Strategy,
    Value, search,
};
use serde_json::json;

use crate::service::{SetDir, records, search as search_service, service};
use crate::support::Rng;

/// A variant that records the largest capacity any of its lists had when a share's `collect`
/// returned: nothing shrinks a list while a share fills it, so this is its peak.
#[derive(Debug)]
struct Capacity<S> {
    inner: S,
    peak: AtomicUsize,
}

impl<V: Value, S: Search<V>> Search<V> for Capacity<S> {
    fn variant(&self) -> String {
        self.inner.variant()
    }

    fn len(&self) -> usize {
        self.inner.len()
    }

    fn has_ids(&self) -> bool {
        self.inner.has_ids()
    }

    fn id(&self, position: usize) -> Option<u64> {
        self.inner.id(position)
    }

    fn value(&self, position: usize) -> V {
        self.inner.value(position)
    }

    fn memory(&self) -> Memory {
        self.inner.memory()
    }

    fn plan(&self, queries: &[V], radius: u32, threads: usize, stop: &Stop) -> Planning {
        self.inner.plan(queries, radius, threads, stop)
    }

    fn collect(&self, queries: &[V], radius: u32, share: Share, stop: &Stop, out: &mut [HitList<'_>]) -> bool {
        let stopped = self.inner.collect(queries, radius, share, stop, out);
        let held = out.iter().map(|list| list.hits.capacity()).max().unwrap_or(0);
        self.peak.fetch_max(held, Ordering::Relaxed);
        stopped
    }
}

/// The largest capacity a list of `variant` reached in a search with `limit` 1 for the value every
/// record holds, on one thread and on two.
fn peak_list<S: Search<u64>>(variant: S) -> usize {
    let watched = Capacity {
        inner: variant,
        peak: AtomicUsize::new(0),
    };
    for threads in [1, 2] {
        let found = search(&watched, 0, &Options::new(0).limit(1).threads(threads));
        assert_eq!(found.matches.len(), 1, "{}", watched.variant());
    }
    watched.peak.load(Ordering::Relaxed)
}

#[test]
fn a_dense_set_searched_with_limit_one_holds_a_list_within_its_bound() {
    // Every record at distance 0 from the query: each tile is all hits...
    let records = Arc::new(Records::from_records((0..100_000u64).map(|id| (id, 0u64))).expect("records"));
    let tables = Planned::new(Arc::clone(&records), usize::MAX, 1);
    let peaks = [
        ("scan", peak_list(Scan::new(Arc::clone(&records)))),
        ("planned scan", peak_list(Planned::scan_only(Arc::clone(&records)))),
        (
            "multi-index",
            peak_list(tables.force(Some(Strategy::MultiIndex)).expect("tables")),
        ),
        ("reference", peak_list(Reference::new(Arc::clone(&records)))),
    ];
    for (name, peak) in peaks {
        // `max_hits(1)`: twice the hits kept, the slack of 4,096, and one run of pushes less one...
        assert!(peak <= 5_121, "{name} held a list of capacity {peak}");
    }
}

#[cfg(target_pointer_width = "64")]
#[test]
fn a_thread_count_past_u32_still_builds_the_tables() {
    let records = Arc::new(Records::from_values((0..1_000u64).map(|value| value * 31)).expect("records"));
    let (done, finished) = mpsc::channel();
    std::thread::spawn(move || {
        // 2³²: narrowed to a `u32`, it was 0 threads a batch of tables, and the build never ended...
        let index = MultiIndex::new(records, 4, 1 << 32).map(|index| index.len());
        let _ = done.send(index);
    });
    let built = finished.recv_timeout(Duration::from_secs(60)).expect("the build ends");
    assert_eq!(built.expect("the tables are built"), 1_000);
}

#[test]
fn a_time_budget_too_long_to_add_to_the_clock_means_no_budget() {
    let records = Arc::new(Records::from_values([0u64, 1, 3]).expect("records"));
    let scan = Scan::new(records);
    let found = search(&scan, 0, &Options::new(1).time_budget(Duration::MAX));
    assert!(found.is_complete());
    assert_eq!(found.matches.len(), 2);
}

#[test]
fn limits_whose_sums_overflow_are_refused_not_wrapped() {
    let mut limits = Limits::new();
    limits.max_change_records = usize::MAX;
    assert!(limits.validate().is_err());
    let mut limits = Limits::new();
    limits.max_remove_ids = usize::MAX / 2;
    assert!(limits.validate().is_err());
    let mut limits = Limits::new();
    limits.max_values = usize::MAX;
    assert!(limits.validate().is_err());
    assert_eq!(Limits::new().validate(), Ok(()));
}

fn program(arguments: &[&str], input: &str) -> std::process::Output {
    use std::io::Write;

    let mut child = Command::new(env!("CARGO_BIN_EXE_legit-hamming"))
        .args(arguments)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the program runs");
    let written = child.stdin.take().expect("standard input").write_all(input.as_bytes());
    if let Err(error) = written {
        assert_eq!(error.kind(), std::io::ErrorKind::BrokenPipe, "the input is written");
    }
    child.wait_with_output().expect("the program ends")
}

#[test]
fn the_command_line_checks_its_own_sums() {
    let mut rng = Rng::new(17);
    let set = SetDir::new();
    set.publish("first", &records::<u64>(&mut rng, 100));
    let index = format!("images={}", set.path().display());
    // A line bound of the largest size: the bytes it reads a line at a time can't overflow...
    let line = json!({"format": 1, "index": "images", "width": 64, "radius": 0, "values": ["0000000000000000"]});
    let output = program(
        &[
            "query",
            "--index",
            &index,
            "--max-options-bytes",
            &usize::MAX.to_string(),
        ],
        &format!("{line}\n"),
    );
    assert_eq!(
        output.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    // A change task bound whose log bytes don't fit is a mistake on the command line...
    let output = program(
        &[
            "query",
            "--index",
            &index,
            "--max-change-records",
            &usize::MAX.to_string(),
        ],
        "",
    );
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stderr).contains("change"));
}

fn images() -> (SetDir, legit_hamming::service::Service) {
    let mut rng = Rng::new(5);
    let set = SetDir::new();
    set.publish("first", &records::<u64>(&mut rng, 300));
    let service = service(vec![SetSpec::index("images", set.path())], Limits::default());
    (set, service)
}

#[test]
fn limit_and_exclude_zero_are_checked_before_any_value_is_decoded() {
    let (_set, service) = images();
    let base = json!({"format": 1, "index": "images", "width": 64, "radius": 2, "values": ["not hex"]});
    for (key, bad) in [("limit", json!(0)), ("limit", json!("ten")), ("exclude_zero", json!(1))] {
        let mut options = base.clone();
        options[key] = bad;
        let error = search_service(&service, &options, Lane::Bulk).expect_err("refused");
        assert_eq!(error.error_type, ErrorType::InvalidOptions);
        assert!(error.message.contains(key), "{key}: {}", error.message);
    }
    // And before the values are counted, as a type is checked before the count...
    let options = json!({"format": 1, "index": "images", "width": 64, "radius": 2, "limit": 0,
        "values": ["0000000000000000", "0000000000000001"]});
    let error = search_service(&service, &options, Lane::Fast).expect_err("refused");
    assert_eq!(error.error_type, ErrorType::InvalidOptions);
    assert!(error.message.contains("limit"), "{}", error.message);
}

#[test]
fn a_key_given_twice_is_refused_not_the_last_taken() {
    let (_set, service) = images();
    for text in [
        r#"{"format":1,"index":"images","width":64,"radius":0,"radius":2,"values":["0000000000000000"]}"#,
        r#"{"format":1,"format":1,"index":"images","width":64,"radius":0,"values":["0000000000000000"]}"#,
        r#"{"format":1,"index":"images","width":64,"radius":0,"values":["0000000000000000"],"values":[]}"#,
        r#"{"format":1,"index":"images","width":64,"radius":0,"limit":3,"values":["0000000000000000"],"limit":3}"#,
    ] {
        let error = service.search(text, Lane::Bulk).expect_err("refused");
        assert_eq!(error.error_type, ErrorType::InvalidOptions, "{text}");
        assert!(error.message.contains("twice"), "{text}: {}", error.message);
    }
    // A key the request doesn't take is named as such, given once or twice...
    let text =
        r#"{"format":1,"index":"images","width":64,"radius":0,"values":["0000000000000000"],"other":1,"other":2}"#;
    let error = service.search(text, Lane::Bulk).expect_err("refused");
    assert!(error.message.contains("`other`"), "{}", error.message);
    let error = service
        .stats(r#"{"format":1,"index":"images","index":"other"}"#)
        .expect_err("refused");
    assert_eq!(error.error_type, ErrorType::InvalidOptions);
}

#[test]
fn a_list_past_the_lanes_bound_is_counted_and_refused_without_being_held() {
    let (_set, service) = images();
    // Every count past the bound is reported as it was, whatever the values hold...
    let values: Vec<serde_json::Value> = (0..5_001).map(|at| json!([at, {"deep": [at]}])).collect();
    let options = json!({"format": 1, "index": "images", "width": 64, "radius": 2, "values": values});
    let error = search_service(&service, &options, Lane::Bulk).expect_err("refused");
    assert_eq!(error.error_type, ErrorType::TooManyValues);
    assert!(error.message.contains("5001"), "{}", error.message);
    let error = search_service(
        &service,
        &json!({"format": 1, "index": "images", "width": 64, "radius": 2, "values": ["0", "1"]}),
        Lane::Fast,
    )
    .expect_err("refused");
    assert_eq!(error.error_type, ErrorType::TooManyValues);
    // An unknown key is still named first, whatever it holds...
    let text = format!(
        r#"{{"format":1,"index":"images","width":64,"radius":2,"values":["0000000000000000"],"extra":[{}]}}"#,
        vec!["1"; 10_000].join(",")
    );
    let error = service.search(&text, Lane::Bulk).expect_err("refused");
    assert_eq!(error.error_type, ErrorType::InvalidOptions);
    assert!(error.message.contains("`extra`"), "{}", error.message);
    // And JSON that doesn't parse is still told as such...
    let error = service
        .search(r#"{"format":1,"values":[1,2,"#, Lane::Bulk)
        .expect_err("refused");
    assert!(error.message.contains("isn't JSON"), "{}", error.message);
    let error = service.search("[1,2,3]", Lane::Bulk).expect_err("refused");
    assert!(error.message.contains("is a JSON object"), "{}", error.message);
}
