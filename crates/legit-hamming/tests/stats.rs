//! `serve --stats-file`: the document a server driven by the in-memory double writes, its counts
//! and totals against the results it wrote, its backlog, how the file is replaced, and what never
//! reaches it.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use legit_hamming::Records;
use legit_hamming::serve::{ServeConfig, Server, StatsFile, StatsState, stats_document};
use legit_hamming::service::{Catalog, Limits, Service, SetSpec};
use legit_streams::{
    AutoClaim, Entry, EntryId, FastCaller, GroupBacklog, MemoryStreams, Pending, Producer, Renewal, ResultReader,
    Streams, Task, TaskResult,
};
use serde_json::{Value as Json, json};

use crate::serve::{Running, config, logs, task};
use crate::service::{SetDir, load_config, records};
use crate::support::{Rng, TempDir};

/// Every field of the document, in order.
const FIELDS: [&str; 14] = [
    "format",
    "program",
    "version",
    "state",
    "started_at",
    "at",
    "uptime_s",
    "interval_s",
    "in_flight",
    "bulk",
    "fast",
    "tasks",
    "totals",
    "backlog",
];

/// The fields of a lane.
const LANE: [&str; 6] = ["answered", "failed", "median_us", "p95_us", "p99_us", "rate_per_s"];

/// A server on `streams` over `catalog`, loaded first, with the bulk group created before it
/// starts, so the first document's backlog reads it whatever the worker's thread has done.
fn start(config: ServeConfig, catalog: Catalog, streams: &Arc<dyn Streams>) -> Running {
    logs();
    streams
        .xgroup_create(&config.worker.stream, &config.worker.group)
        .expect("the group is created");
    let catalog = Arc::new(catalog);
    catalog.load_changed(&mut |_| {});
    let service = Arc::new(Service::new(catalog, Limits::default(), 2));
    let server = Server::start(config, service, Arc::clone(streams), None).expect("the server starts");
    Running {
        server,
        streams: Arc::clone(streams),
    }
}

/// A catalog of the index `m` over `set`, changes logged in `state`, and the index `e` over
/// `empty`, which has no `CURRENT`.
fn catalog(set: &SetDir, empty: &SetDir, state: &Path) -> Catalog {
    let mut load = load_config(false);
    load.state_dir = Some(state.to_owned());
    load.write_changes = true;
    Catalog::new(
        vec![SetSpec::index("m", set.path()), SetSpec::index("e", empty.path())],
        load,
    )
    .expect("a catalog")
}

/// Send `tasks` on `stream` and return each result read from `results`, by `task_id`.
fn send_and_wait(
    streams: &Arc<dyn Streams>,
    stream: &str,
    results: &str,
    tasks: &[Task],
) -> HashMap<String, TaskResult> {
    let producer = Producer::new(Arc::clone(streams), stream).unbounded();
    for task in tasks {
        producer.send(task).expect("the task is sent");
    }
    let reader = ResultReader::new(Arc::clone(streams), results, "readers", "reader");
    let mut received = HashMap::new();
    let started = Instant::now();
    while received.len() < tasks.len() {
        assert!(started.elapsed() < Duration::from_secs(30), "the results didn't come");
        for entry in reader
            .read(100, Some(Duration::from_millis(50)))
            .expect("results are read")
        {
            let result = entry.result.expect("a valid result");
            received.insert(result.task_id().to_owned(), result);
            reader.ack(&[entry.id]).expect("acknowledged");
        }
    }
    received
}

fn read_document(path: &Path) -> Json {
    serde_json::from_slice(&std::fs::read(path).expect("the file is read")).expect("the file is JSON")
}

fn keys(object: &Json) -> Vec<&str> {
    let mut keys: Vec<&str> = object
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    keys.sort_unstable();
    keys
}

fn sorted<const N: usize>(mut names: [&str; N]) -> [&str; N] {
    names.sort_unstable();
    names
}

/// Every key and every string of `value`.
fn names_and_strings<'a>(value: &'a Json, found: &mut BTreeSet<&'a str>) {
    match value {
        Json::String(text) => {
            found.insert(text);
        }
        Json::Array(values) => values.iter().for_each(|value| names_and_strings(value, found)),
        Json::Object(object) => {
            for (key, value) in object {
                found.insert(key);
                names_and_strings(value, found);
            }
        }
        _ => {}
    }
}

/// The matches a search result returned and its queries cut.
fn matches_and_cut(result: &TaskResult) -> (u64, u64) {
    let object: Json = serde_json::from_str(result.get("result").expect("`result`")).expect("JSON");
    let queries = object["queries"].as_array().expect("queries");
    let matches = queries
        .iter()
        .map(|query| query["matches"].as_array().expect("matches").len() as u64)
        .sum();
    let cut = queries.iter().filter(|query| query["complete"] == false).count() as u64;
    (matches, cut)
}

#[test]
fn the_first_document_has_every_field_in_order_and_no_interval_rates_or_times() {
    let set = SetDir::new();
    set.publish("s1", &records::<u64>(&mut Rng::new(60), 300));
    let (empty, state) = (SetDir::new(), TempDir::new());
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let mut config = config();
    config.worker.concurrency = 1;
    let running = start(config, catalog(&set, &empty, &state.0), &streams);
    let scratch = TempDir::new();
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("stats.json");
    let mut file = StatsFile::new(&path).expect("the directory exists").with_backlog(
        Arc::clone(&streams),
        "hamming_tasks",
        "hamming_workers",
    );
    file.write(running.server.meter().sample(), StatsState::Running)
        .expect("written");
    let text = std::fs::read_to_string(&path).expect("read");
    assert!(
        text.ends_with('\n') && text.matches('\n').count() == 1,
        "one line: {text}"
    );
    let document: Json = serde_json::from_str(&text).expect("JSON");
    assert_eq!(keys(&document), sorted(FIELDS), "every field and no other");
    let at: Vec<usize> = FIELDS
        .iter()
        .map(|field| text.find(&format!("\"{field}\":")).expect("the field"))
        .collect();
    assert!(at.is_sorted(), "the fields in order: {text}");
    assert_eq!(document["format"], 1);
    assert_eq!(document["program"], "legit-hamming");
    assert_eq!(document["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(document["state"], "running");
    let (at, started_at) = (
        document["at"].as_u64().expect("`at`"),
        document["started_at"].as_u64().expect("`started_at`"),
    );
    assert!(at >= started_at, "{at} {started_at}");
    assert!(document["uptime_s"].is_u64());
    assert!(document["interval_s"].is_null());
    assert_eq!(document["in_flight"], 0);
    for lane in ["bulk", "fast"] {
        let lane = &document[lane];
        assert_eq!(keys(lane), sorted(LANE));
        assert_eq!((&lane["answered"], &lane["failed"]), (&json!(0), &json!(0)));
        for figure in ["rate_per_s", "median_us", "p95_us", "p99_us"] {
            assert!(lane[figure].is_null(), "{figure}");
        }
    }
    assert_eq!(
        document["tasks"],
        json!({
            "search": {"answered": 0, "failed": 0, "values": 0, "matches": 0, "incomplete": 0},
            "stats": {"answered": 0, "failed": 0},
            "append": {"answered": 0, "failed": 0},
            "replace": {"answered": 0, "failed": 0},
            "remove": {"answered": 0, "failed": 0},
        })
    );
    assert_eq!(
        document["totals"],
        json!({"sets": 2, "records": 300, "changes_held": 0, "ready": 1, "not_ready": 1})
    );
    assert_eq!(
        document["backlog"],
        json!({"waiting": 0, "waiting_exact": true, "pending": 0, "length": 0})
    );
    running.stop();
}

#[test]
fn counts_and_totals_are_those_of_the_results_written_on_both_lanes() {
    let mut rng = Rng::new(61);
    let set = SetDir::new();
    let held = records::<u64>(&mut rng, 500);
    set.publish("s1", &held);
    let (empty, state) = (SetDir::new(), TempDir::new());
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let mut config = config();
    config.worker.concurrency = 1;
    let running = start(config, catalog(&set, &empty, &state.0), &streams);
    let meter = running.server.meter();
    let scratch = TempDir::new();
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("stats.json");
    let mut file = StatsFile::new(&path).expect("the directory exists").with_backlog(
        Arc::clone(&streams),
        "hamming_tasks",
        "hamming_workers",
    );
    file.write(meter.sample(), StatsState::Running).expect("written");

    let (first, second, third) = (record(&held, 0), record(&held, 1), record(&held, 2));
    let hex = |value: u64| format!("{value:016x}");
    let shared = hex(first.1);
    let search = |values: &[String], limit: Option<u64>| {
        let mut options = json!({"format": 1, "index": "m", "width": 64, "radius": 0, "values": values});
        if let Some(limit) = limit {
            options["limit"] = json!(limit);
        }
        options.to_string()
    };
    let new_id = 1_000_000_000_u64;
    let tasks = [
        // The value of every seventh record, cut by its limit, and one nothing holds...
        task("app_s1", "search", &search(&[shared.clone(), hex(!first.1)], Some(3))),
        task("app_s2", "default", &search(&[hex(second.1)], None)),
        task(
            "app_s3",
            "search",
            r#"{"format":1,"index":"nope","width":64,"radius":0,"values":["00"]}"#,
        ),
        task("app_t1", "stats", r#"{"format":1,"index":"m"}"#),
        task("app_t2", "stats", r#"{"format":1,"index":"e"}"#),
        task(
            "app_a1",
            "append",
            &json!({"format": 1, "index": "m", "width": 64, "records": [[new_id, "5a5a5a5a5a5a5a5a"]]}).to_string(),
        ),
        // An id held with another value: a conflict...
        task(
            "app_a2",
            "append",
            &json!({"format": 1, "index": "m", "width": 64, "records": [[second.0, hex(!second.1)]]}).to_string(),
        ),
        task(
            "app_r1",
            "replace",
            &json!({"format": 1, "index": "m", "width": 64, "records": [[third.0, "a5a5a5a5a5a5a5a5"]]}).to_string(),
        ),
        task(
            "app_d1",
            "remove",
            &json!({"format": 1, "index": "m", "width": 64, "ids": [first.0]}).to_string(),
        ),
        task("app_d2", "remove", r#"{"format":1,"index":"m","width":64,"ids":[]}"#),
        // A name this worker doesn't serve: its lane counts it, no task name does...
        task("app_x1", "frobnicate", "{}"),
    ];
    let results = send_and_wait(&streams, "hamming_tasks", "hamming_results", &tasks);
    let fast = [
        running.fast(&task("app_f1", "search", &search(&[shared], Some(2)))),
        running.fast(&task(
            "app_f2",
            "search",
            r#"{"format":1,"index":"e","width":64,"radius":0,"values":["00"]}"#,
        )),
        running.fast(&task(
            "app_f3",
            "remove",
            r#"{"format":1,"index":"m","width":64,"ids":[1]}"#,
        )),
    ];
    let failed = |id: &str| !results[id].is_success();
    let expect_failed = ["app_s3", "app_a2", "app_d2", "app_x1"];
    for (id, result) in &results {
        assert_eq!(
            !result.is_success(),
            expect_failed.contains(&id.as_str()),
            "{id}: {result:?}"
        );
    }
    assert!(
        fast[0].is_success() && !fast[1].is_success() && !fast[2].is_success(),
        "{fast:?}"
    );
    let (mut matches, mut cut) = (0, 0);
    for result in [&results["app_s1"], &results["app_s2"], &fast[0]] {
        let (found, cut_here) = matches_and_cut(result);
        matches += found;
        cut += cut_here;
    }
    assert!(cut >= 2, "the limits cut: {cut}");

    // A heartbeat's document, then the last, once the server has stopped...
    std::thread::sleep(Duration::from_millis(20));
    file.write(meter.sample(), StatsState::Running).expect("written");
    let heartbeat = read_document(&path);
    running.stop();
    file.write(meter.sample(), StatsState::Stopped).expect("written");
    let last = read_document(&path);

    let tally = |answered: u64, failed: u64| json!({"answered": answered, "failed": failed});
    let tasks = json!({
        "search": {"answered": 5, "failed": 2, "values": 4, "matches": matches, "incomplete": cut},
        "stats": tally(2, 0),
        "append": tally(2, 1),
        "replace": tally(1, 0),
        "remove": tally(3, 2),
    });
    for document in [&heartbeat, &last] {
        assert_eq!(document["tasks"], tasks, "{document}");
        assert_eq!(
            (&document["bulk"]["answered"], &document["bulk"]["failed"]),
            (&json!(results.len()), &json!(expect_failed.len())),
            "{document}"
        );
        assert_eq!(
            (&document["fast"]["answered"], &document["fast"]["failed"]),
            (&json!(3), &json!(2)),
            "{document}"
        );
        // An id added and one replaced hold a value, one removed doesn't...
        assert_eq!(
            document["totals"],
            json!({"sets": 2, "records": 500, "changes_held": 3, "ready": 1, "not_ready": 1}),
            "{document}"
        );
        assert_eq!(document["in_flight"], 0, "{document}");
    }
    assert!(failed("app_x1"));
    assert_eq!(heartbeat["state"], "running");
    assert_eq!(last["state"], "stopped");
    // Each lane's times are of the tasks since the document before, as one bucket's middle each...
    let bulk = &heartbeat["bulk"];
    let (median, p95, p99) = (
        bulk["median_us"].as_u64().expect("a median"),
        bulk["p95_us"].as_u64().expect("a 95th percentile"),
        bulk["p99_us"].as_u64().expect("a 99th percentile"),
    );
    assert!(median <= p95 && p95 <= p99, "{bulk}");
    let interval = heartbeat["interval_s"].as_f64().expect("an interval");
    let rate = bulk["rate_per_s"].as_f64().expect("a rate");
    assert!(
        (rate * interval - 11.0).abs() <= 11.0 * 0.05,
        "{rate} over {interval} s"
    );
    for figure in ["median_us", "p95_us", "p99_us"] {
        assert!(last["bulk"][figure].is_null(), "no task since the heartbeat's: {last}");
    }
    assert_eq!(last["bulk"]["rate_per_s"], 0.0, "{last}");
    // Stopped, every task acknowledged: nothing waits or is pending...
    assert_eq!(
        last["backlog"],
        json!({"waiting": 0, "waiting_exact": true, "pending": 0, "length": 0}),
        "{last}"
    );
}

/// The id and value of the record at `position`.
fn record(records: &Records<u64>, position: usize) -> (u64, u64) {
    (records.id(position).expect("an id"), records.value(position))
}

#[test]
fn fast_is_null_without_a_fast_lane() {
    let set = SetDir::new();
    set.publish("s1", &records::<u64>(&mut Rng::new(62), 10));
    let (empty, state) = (SetDir::new(), TempDir::new());
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let mut config = config();
    config.worker.concurrency = 1;
    config.fast = None;
    let running = start(config, catalog(&set, &empty, &state.0), &streams);
    let text = stats_document(&running.server.meter().sample(), None, StatsState::Running, None);
    let document: Json = serde_json::from_str(&text).expect("JSON");
    assert!(document["fast"].is_null(), "{document}");
    assert!(
        document["bulk"].is_object() && document["backlog"].is_null(),
        "{document}"
    );
    running.stop();
}

#[test]
fn the_backlog_counts_what_waits_and_is_null_when_it_cant_be_read() {
    let set = SetDir::new();
    set.publish("s1", &records::<u64>(&mut Rng::new(63), 10));
    let (empty, state) = (SetDir::new(), TempDir::new());
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let mut config = config();
    config.worker.concurrency = 1;
    let running = start(config, catalog(&set, &empty, &state.0), &streams);
    let meter = running.server.meter();
    let scratch = TempDir::new();
    std::fs::create_dir_all(&scratch.0).expect("a directory");

    // A stream no worker reads, its group created and three entries waiting...
    let other: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    other
        .xgroup_create("waiting_tasks", "waiting_workers")
        .expect("created");
    let producer = Producer::new(Arc::clone(&other), "waiting_tasks").unbounded();
    for n in 0..3 {
        producer
            .send(&task(&format!("app_w{n}"), "search", "{}"))
            .expect("sent");
    }
    let path = scratch.0.join("waiting.json");
    let mut file = StatsFile::new(&path).expect("the directory exists").with_backlog(
        Arc::clone(&other),
        "waiting_tasks",
        "waiting_workers",
    );
    file.write(meter.sample(), StatsState::Running).expect("written");
    // The double always knows the lag, and reads the length too.
    assert_eq!(
        read_document(&path)["backlog"],
        json!({"waiting": 3, "waiting_exact": true, "pending": 0, "length": 3})
    );

    // ...and a group that doesn't exist: the document is written, without a backlog.
    let path = scratch.0.join("none.json");
    let mut file = StatsFile::new(&path).expect("the directory exists").with_backlog(
        Arc::clone(&other),
        "waiting_tasks",
        "no_such_group",
    );
    file.write(meter.sample(), StatsState::Running).expect("written");
    assert!(read_document(&path)["backlog"].is_null());
    running.stop();
}

#[test]
fn the_backlog_is_exact_estimated_or_unknown_as_the_server_allows() {
    let set = SetDir::new();
    set.publish("s1", &records::<u64>(&mut Rng::new(65), 10));
    let (empty, state) = (SetDir::new(), TempDir::new());
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let mut config = config();
    config.worker.concurrency = 1;
    let running = start(config, catalog(&set, &empty, &state.0), &streams);
    let sample = running.server.meter().sample();
    let backlog = |backlog: Option<GroupBacklog>| {
        let text = stats_document(&sample, None, StatsState::Running, backlog);
        serde_json::from_str::<Json>(&text).expect("JSON")["backlog"].clone()
    };
    // The server's lag: exact, and no length read...
    assert_eq!(
        backlog(Some(GroupBacklog::new(64, Some(1_203)))),
        json!({"waiting": 1_203, "waiting_exact": true, "pending": 64, "length": null})
    );
    // ...no lag, the length read: the estimate, marked as one...
    assert_eq!(
        backlog(Some(GroupBacklog::new(64, None).with_length(10_950))),
        json!({"waiting": 10_886, "waiting_exact": false, "pending": 64, "length": 10_950})
    );
    // ...never below 0, when more is pending than the stream holds...
    assert_eq!(backlog(Some(GroupBacklog::new(64, None).with_length(9)))["waiting"], 0);
    // ...no lag and no length (`XLEN` refused): the pending count alone...
    assert_eq!(
        backlog(Some(GroupBacklog::new(64, None))),
        json!({"waiting": null, "waiting_exact": false, "pending": 64, "length": null})
    );
    // ...and nothing read at all: no backlog.
    assert!(backlog(None).is_null());
    running.stop();
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).expect("metadata").permissions().mode() & 0o777
}

#[test]
fn a_write_replaces_the_file_whole_with_mode_0644_and_leaves_no_temporary_file_even_when_it_fails() {
    let set = SetDir::new();
    set.publish("s1", &records::<u64>(&mut Rng::new(64), 10));
    let (empty, state) = (SetDir::new(), TempDir::new());
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let mut config = config();
    config.worker.concurrency = 1;
    let running = start(config, catalog(&set, &empty, &state.0), &streams);
    let meter = running.server.meter();
    let scratch = TempDir::new();
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("stats.json");
    let temporary = scratch.0.join("stats.json.tmp");
    // A temporary file a crash left behind, private and holding something else...
    std::fs::write(&temporary, "x".repeat(10_000)).expect("written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&temporary, std::fs::Permissions::from_mode(0o600)).expect("set");
    }
    std::fs::write(
        &path,
        "an old document that is much longer than the new one will be, ".repeat(100),
    )
    .expect("written");
    let mut file = StatsFile::new(&path).expect("the directory exists");
    file.write(meter.sample(), StatsState::Running).expect("written");
    let document = read_document(&path);
    assert_eq!(document["state"], "running");
    assert!(!temporary.exists(), "renamed over the file");
    #[cfg(unix)]
    assert_eq!(mode(&path), 0o644);

    // A directory in the file's place: the write fails, the temporary file is removed, and the
    // directory is left as it was...
    std::fs::remove_file(&path).expect("removed");
    std::fs::create_dir(&path).expect("a directory in the way");
    assert!(file.write(meter.sample(), StatsState::Running).is_err());
    assert!(!temporary.exists(), "no temporary file left");
    assert!(path.is_dir());
    std::fs::remove_dir(&path).expect("removed");
    file.write(meter.sample(), StatsState::Stopped).expect("written");
    assert_eq!(read_document(&path)["state"], "stopped");
    running.stop();
}

#[test]
fn a_failed_write_stops_no_worker_is_logged_once_and_the_next_document_covers_its_interval() {
    let set = SetDir::new();
    let held = records::<u64>(&mut Rng::new(65), 50);
    set.publish("s1", &held);
    let (empty, state) = (SetDir::new(), TempDir::new());
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let mut config = config();
    config.worker.concurrency = 1;
    let running = start(config, catalog(&set, &empty, &state.0), &streams);
    let meter = running.server.meter();
    let scratch = TempDir::new();
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("logged-once.json");
    let mut file = StatsFile::new(&path).expect("the directory exists");
    file.write(meter.sample(), StatsState::Running).expect("written");

    let search = |id: &str| {
        task(
            id,
            "search",
            &json!({"format": 1, "index": "m", "width": 64, "radius": 1, "values": [format!("{:016x}", record(&held, 0).1)]})
                .to_string(),
        )
    };
    running.bulk(&[search("app_1"), search("app_2")]);
    std::fs::remove_file(&path).expect("removed");
    std::fs::create_dir(&path).expect("a directory in the way");
    assert!(file.write(meter.sample(), StatsState::Running).is_err());
    // The worker carries on, and a second failure of the same kind isn't logged again...
    running.bulk(&[search("app_3")]);
    assert!(file.write(meter.sample(), StatsState::Running).is_err());
    std::fs::remove_dir(&path).expect("removed");
    std::thread::sleep(Duration::from_millis(20));
    file.write(meter.sample(), StatsState::Running).expect("written");
    let document = read_document(&path);
    running.stop();

    let logged = String::from_utf8_lossy(&logs().lock().expect("the logs")).into_owned();
    let warnings = logged
        .lines()
        .filter(|line| line.contains("Couldn't write the stats file") && line.contains("logged-once.json"))
        .count();
    assert_eq!(warnings, 1, "{logged}");
    // ...and the next document covers the interval since the last one written, every task included.
    assert_eq!(document["bulk"]["answered"], 3, "{document}");
    let interval = document["interval_s"].as_f64().expect("an interval");
    let rate = document["bulk"]["rate_per_s"].as_f64().expect("a rate");
    assert!((rate * interval - 3.0).abs() <= 3.0 * 0.05, "{rate} over {interval} s");
    assert!(document["bulk"]["median_us"].is_u64(), "{document}");
}

#[test]
fn no_name_path_stream_task_id_value_id_or_error_text_reaches_the_file() {
    let mut rng = Rng::new(66);
    let index = SetDir::new();
    let held = records::<u64>(&mut rng, 200);
    index.publish("zqsnapshotname", &held);
    let subset = SetDir::new();
    subset.publish(
        "zqsubsetsnapshot",
        &Records::from_records([(5_u64, 0x00ff_00ff_00ff_00ff_u64)]).expect("records"),
    );
    let state = TempDir::new();
    let mut load = load_config(false);
    load.state_dir = Some(state.0.clone());
    load.write_changes = true;
    let catalog = Catalog::new(
        vec![
            SetSpec::index("zqindexname", index.path()),
            SetSpec::subset("zqindexname", "zqsubsetname", subset.path()),
        ],
        load,
    )
    .expect("a catalog");
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let mut config = ServeConfig::for_kind("zqkind", "zqconsumer", 4_242_424);
    config.worker.concurrency = 1;
    config.worker.read_block = Duration::from_millis(50);
    if let Some(fast) = config.fast.as_mut() {
        fast.read_block = Duration::from_millis(50);
    }
    config.reload = Duration::from_millis(50);
    let running = start(config, catalog, &streams);
    let meter = running.server.meter();
    let scratch = TempDir::new();
    std::fs::create_dir_all(&scratch.0).expect("a directory");
    let path = scratch.0.join("stats.json");
    let mut file = StatsFile::new(&path).expect("the directory exists").with_backlog(
        Arc::clone(&streams),
        "zqkind_tasks",
        "zqkind_workers",
    );
    file.write(meter.sample(), StatsState::Running).expect("written");
    let start_text = std::fs::read_to_string(&path).expect("read");

    let (id, value) = record(&held, 17);
    let marked = |task_id: &str, name: &str, options: String| {
        Task::builder("zqapp", "zqmodeltype", "zqmodelid")
            .task_id(task_id)
            .task_name(name)
            .field("metadata", r#"{"zqmetadata":1}"#)
            .field("embedder_key", "zqembedder")
            .field("options", options)
            .build()
            .expect("a valid task")
    };
    let added_id = 987_654_321_987_u64;
    let tasks = [
        marked(
            "zqapp_zqtaskone",
            "search",
            json!({"format": 1, "index": "zqindexname", "width": 64, "radius": 2, "values": [format!("{value:016x}")]})
                .to_string(),
        ),
        marked(
            "zqapp_zqtasktwo",
            "search",
            json!({"format": 1, "index": "zqindexname", "subset": "zqsubsetname", "width": 64, "radius": 0, "values": ["00ff00ff00ff00ff"]})
                .to_string(),
        ),
        marked(
            "zqapp_zqtaskthree",
            "append",
            json!({"format": 1, "index": "zqindexname", "width": 64, "records": [[added_id, "5a5a5a5a5a5a5a5a"]]})
                .to_string(),
        ),
        marked(
            "zqapp_zqtaskfour",
            "search",
            r#"{"format":1,"index":"zqnosuchindex","width":64,"radius":0,"values":["0000000000000000"]}"#.to_owned(),
        ),
        marked(
            "zqapp_zqtaskfive",
            "search",
            r#"{"format":1,"index":"zqindexname","zqbadkey":1}"#.to_owned(),
        ),
        marked("zqapp_zqtasksix", "zqtaskname", "{}".to_owned()),
        marked(
            "zqapp_zqtaskseven",
            "append",
            json!({"format": 1, "index": "zqindexname", "width": 64, "records": [[id, "c3c3c3c3c3c3c3c3"]]}).to_string(),
        ),
    ];
    let results = send_and_wait(&streams, "zqkind_tasks", "zqkind_results", &tasks);
    let quick = FastCaller::new(Arc::clone(&streams), "zqkind_tasks:fast", "zqkind")
        .call(
            &marked(
                "zqapp_zqtaskquick",
                "search",
                json!({"format": 1, "index": "zqindexname", "width": 64, "radius": 0, "values": ["5a5a5a5a5a5a5a5a"]})
                    .to_string(),
            ),
            Duration::from_secs(10),
        )
        .expect("a fast reply");
    std::thread::sleep(Duration::from_millis(20));
    file.write(meter.sample(), StatsState::Running).expect("written");
    let heartbeat_text = std::fs::read_to_string(&path).expect("read");
    running.stop();
    file.write(meter.sample(), StatsState::Stopped).expect("written");
    let stop_text = std::fs::read_to_string(&path).expect("read");

    // Every name, path, identity, id, value and error text the server saw...
    let mut forbidden: Vec<String> = [
        "zqindexname",
        "zqsubsetname",
        "zqsnapshotname",
        "zqsubsetsnapshot",
        "zqkind",
        "zqconsumer",
        "zqapp",
        "zqmodeltype",
        "zqmodelid",
        "zqmetadata",
        "zqembedder",
        "zqtask",
        "zqnosuchindex",
        "zqbadkey",
        "zqtaskname",
        "5a5a5a5a5a5a5a5a",
        "c3c3c3c3c3c3c3c3",
        "00ff00ff00ff00ff",
        "legit-hamming-test",
        "results",
        "conflict",
        "invalid",
        "unknown",
        "MANIFEST",
        "CURRENT",
    ]
    .iter()
    .map(|text| (*text).to_owned())
    .collect();
    for dir in [index.path(), subset.path(), &state.0, &scratch.0] {
        forbidden.push(dir.display().to_string());
    }
    forbidden.push(format!("{value:016x}"));
    forbidden.push(added_id.to_string());
    let mut failures = 0;
    for result in results.values().chain([&quick]) {
        for text in [result.error(), result.error_type()].into_iter().flatten() {
            forbidden.push(text.to_owned());
            failures += 1;
        }
    }
    assert!(failures >= 6, "errors were answered: {results:?}");
    let allowed: BTreeSet<&str> = [
        "legit-hamming",
        env!("CARGO_PKG_VERSION"),
        "running",
        "stopped",
        "search",
        "stats",
        "append",
        "replace",
        "remove",
        "values",
        "matches",
        "incomplete",
        "sets",
        "records",
        "changes_held",
        "ready",
        "not_ready",
        "waiting",
        "waiting_exact",
        "pending",
        "length",
    ]
    .into_iter()
    .chain(FIELDS)
    .chain(LANE)
    .collect();
    for text in [&start_text, &heartbeat_text, &stop_text] {
        for needle in &forbidden {
            assert!(!text.contains(needle.as_str()), "`{needle}` in {text}");
        }
        let document: Json = serde_json::from_str(text).expect("JSON");
        let mut found = BTreeSet::new();
        names_and_strings(&document, &mut found);
        let unexpected: Vec<&&str> = found.difference(&allowed).collect();
        assert!(unexpected.is_empty(), "{unexpected:?} in {text}");
    }
    let heartbeat: Json = serde_json::from_str(&heartbeat_text).expect("JSON");
    assert_eq!(heartbeat["bulk"]["answered"], 7, "{heartbeat}");
    assert_eq!(heartbeat["totals"]["sets"], 2, "{heartbeat}");
    assert!(heartbeat["backlog"].is_object(), "{heartbeat}");
}

#[test]
fn a_stats_file_whose_directory_does_not_exist_is_refused_before_anything_runs() {
    let output = Command::new(env!("CARGO_BIN_EXE_legit-hamming"))
        .args([
            "serve",
            "--redis",
            "redis://127.0.0.1:1",
            "--index",
            "m=/no/such/set",
            "--stats-file",
            "/no/such/directory/stats.json",
        ])
        .output()
        .expect("the program runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--stats-file"), "{stderr}");
    assert!(stderr.contains("legit-hamming help"), "{stderr}");
    assert!(!stderr.contains("Starting"), "nothing started: {stderr}");
}

#[test]
fn the_help_names_the_stats_file() {
    let output = Command::new(env!("CARGO_BIN_EXE_legit-hamming"))
        .arg("help")
        .output()
        .expect("the program runs");
    let help = String::from_utf8_lossy(&output.stdout);
    assert!(help.contains("--stats-file PATH"), "{help}");
}

/// The in-memory double, but every write to the result streams fails while `refuse` is set: a
/// Redis that takes tasks and refuses their results.
#[derive(Debug, Default)]
struct RefusingResults {
    inner: MemoryStreams,
    refuse: AtomicBool,
    refused: AtomicU64,
}

impl RefusingResults {
    fn check(&self, stream: &str) -> legit_streams::Result<()> {
        if self.refuse.load(Ordering::SeqCst) && (stream == "hamming_results" || stream.starts_with("results:")) {
            self.refused.fetch_add(1, Ordering::SeqCst);
            return Err(legit_streams::Error::Redis("result writes are refused".to_owned()));
        }
        Ok(())
    }
}

impl Streams for RefusingResults {
    fn xadd(&self, stream: &str, fields: &[(&[u8], &[u8])]) -> legit_streams::Result<EntryId> {
        self.check(stream)?;
        self.inner.xadd(stream, fields)
    }

    fn xlen(&self, stream: &str) -> legit_streams::Result<u64> {
        self.inner.xlen(stream)
    }

    fn xgroup_create(&self, stream: &str, group: &str) -> legit_streams::Result<bool> {
        self.inner.xgroup_create(stream, group)
    }

    fn xreadgroup(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        count: usize,
        block: Option<Duration>,
    ) -> legit_streams::Result<Vec<Entry>> {
        self.inner.xreadgroup(stream, group, consumer, count, block)
    }

    fn xautoclaim(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        min_idle: Duration,
        start: EntryId,
        count: usize,
    ) -> legit_streams::Result<AutoClaim> {
        self.inner.xautoclaim(stream, group, consumer, min_idle, start, count)
    }

    fn xclaim_justid(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        ids: &[EntryId],
        idle: Option<Duration>,
    ) -> legit_streams::Result<Vec<EntryId>> {
        self.inner.xclaim_justid(stream, group, consumer, ids, idle)
    }

    fn xpending_entry(&self, stream: &str, group: &str, id: EntryId) -> legit_streams::Result<Option<Pending>> {
        self.inner.xpending_entry(stream, group, id)
    }

    fn xpending_consumer(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        count: usize,
    ) -> legit_streams::Result<Vec<Pending>> {
        self.inner.xpending_consumer(stream, group, consumer, count)
    }

    fn xack(&self, stream: &str, group: &str, ids: &[EntryId]) -> legit_streams::Result<u64> {
        self.inner.xack(stream, group, ids)
    }

    fn xdel(&self, stream: &str, ids: &[EntryId]) -> legit_streams::Result<u64> {
        self.inner.xdel(stream, ids)
    }

    fn xack_xdel(&self, stream: &str, group: &str, ids: &[EntryId]) -> legit_streams::Result<()> {
        self.inner.xack_xdel(stream, group, ids)
    }

    fn xgroup_delconsumer(&self, stream: &str, group: &str, consumer: &str) -> legit_streams::Result<u64> {
        self.inner.xgroup_delconsumer(stream, group, consumer)
    }

    fn renew_lease(&self, stream: &str, group: &str, consumer: &str, id: EntryId) -> legit_streams::Result<Renewal> {
        self.inner.renew_lease(stream, group, consumer, id)
    }

    fn release_lease(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        id: EntryId,
        idle: Duration,
    ) -> legit_streams::Result<bool> {
        self.inner.release_lease(stream, group, consumer, id, idle)
    }

    fn xread(
        &self,
        stream: &str,
        after: EntryId,
        count: usize,
        block: Option<Duration>,
    ) -> legit_streams::Result<Vec<Entry>> {
        self.inner.xread(stream, after, count, block)
    }

    fn expire(&self, key: &str, ttl: Duration) -> legit_streams::Result<bool> {
        self.inner.expire(key, ttl)
    }

    fn del(&self, keys: &[&str]) -> legit_streams::Result<u64> {
        self.inner.del(keys)
    }

    fn xadd_expire(&self, stream: &str, fields: &[(&[u8], &[u8])], ttl: Duration) -> legit_streams::Result<EntryId> {
        self.check(stream)?;
        self.inner.xadd_expire(stream, fields, ttl)
    }

    fn group_backlog(&self, stream: &str, group: &str) -> legit_streams::Result<Option<GroupBacklog>> {
        self.inner.group_backlog(stream, group)
    }
}

#[test]
fn answered_counts_the_handlers_replies_not_the_transports_refusals_nor_whether_a_result_was_written() {
    let set = SetDir::new();
    let held = records::<u64>(&mut Rng::new(67), 50);
    set.publish("s1", &held);
    let (empty, state) = (SetDir::new(), TempDir::new());
    let refusing = Arc::new(RefusingResults::default());
    let streams: Arc<dyn Streams> = Arc::clone(&refusing) as Arc<dyn Streams>;
    let mut config = config();
    config.worker.concurrency = 1;
    let running = start(config, catalog(&set, &empty, &state.0), &streams);
    let meter = running.server.meter();

    // Envelopes the transport answers itself, never handing them to the service: a version it
    // doesn't read, and an empty `task_name`...
    let envelope = |task_id: &'static str, task_name: &'static str, version: &'static str| {
        let fields: [(&[u8], &[u8]); 8] = [
            (b"task_id", task_id.as_bytes()),
            (b"model_type", b"photo"),
            (b"model_id", b"42"),
            (b"task_name", task_name.as_bytes()),
            (b"model_name", b""),
            (b"source", b"app"),
            (b"v", version.as_bytes()),
            (
                b"options",
                br#"{"format":1,"index":"m","width":64,"radius":1,"values":["0000000000000000"]}"#,
            ),
        ];
        streams.xadd("hamming_tasks", &fields).expect("the entry is added");
    };
    envelope("app_v2", "search", "2");
    envelope("app_empty", "", "1");
    let reader = ResultReader::new(Arc::clone(&streams), "hamming_results", "readers", "reader");
    let mut refused = HashMap::new();
    let started = Instant::now();
    while refused.len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(30), "the refusals didn't come");
        for entry in reader
            .read(10, Some(Duration::from_millis(50)))
            .expect("results are read")
        {
            let result = entry.result.expect("a valid result");
            refused.insert(result.task_id().to_owned(), result.error_type().map(str::to_owned));
        }
    }
    assert_eq!(refused["app_v2"].as_deref(), Some("unsupported_version"));
    assert_eq!(refused["app_empty"].as_deref(), Some("invalid_task"));
    let sample = meter.sample();
    assert_eq!((sample.bulk.answered, sample.bulk.failed), (0, 0), "{sample:?}");

    // A search the service answers, whose result can't be written: it counts once, as the
    // handler's reply, though no result exists and the task stays pending for redelivery.
    refusing.refuse.store(true, Ordering::SeqCst);
    let value = format!("{:016x}", record(&held, 0).1);
    Producer::new(Arc::clone(&streams), "hamming_tasks")
        .unbounded()
        .send(&task(
            "app_unwritten",
            "search",
            &json!({"format": 1, "index": "m", "width": 64, "radius": 1, "values": [value]}).to_string(),
        ))
        .expect("the task is sent");
    let started = Instant::now();
    while refusing.refused.load(Ordering::SeqCst) == 0 {
        assert!(started.elapsed() < Duration::from_secs(30), "no result write was tried");
        std::thread::sleep(Duration::from_millis(10));
    }
    let Running { server, .. } = running;
    server.stop();
    // The worker may report the write it couldn't make; what is counted is the point here...
    let _ = server.join();
    let last = meter.sample();
    assert_eq!((last.bulk.answered, last.bulk.failed), (1, 0), "{last:?}");
    assert_eq!(last.search.answered, 1, "{last:?}");
    assert!(
        reader
            .read(10, None)
            .expect("results are read")
            .iter()
            .all(|entry| entry
                .result
                .as_ref()
                .is_ok_and(|result| result.task_id() != "app_unwritten")),
        "no result of it was written"
    );
    assert_eq!(
        refusing.inner.pending("hamming_tasks", "hamming_workers").len(),
        1,
        "it stays pending"
    );
}
