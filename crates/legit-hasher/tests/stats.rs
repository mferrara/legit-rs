//! `serve --stats-file`: the document a worker driven by the in-memory double writes, its times
//! against the `processing_ms` of its results, its counts and backlog, how the file is replaced,
//! and what never reaches it.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use image::DynamicImage;
use legit_hasher::serve::{FetchPolicy, Meter, Sample, ServeConfig, Server, StatsFile, StatsState, stats_document};
use legit_streams::{
    AutoClaim, Entry, EntryId, FastCaller, GroupBacklog, MemoryStreams, Pending, Producer, Renewal, ResultReader,
    Streams, Task, TaskResult,
};
use serde_json::Value;

use crate::support::{self, Scratch, http::HttpServer};

/// Two text definitions that both succeed on any text.
const TEXT_OPTIONS: &str = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"},{"id":"minhash-v1","shingle":5,"band_keys":16}]}"#;

/// The same with `minhash-v1` given a band count that doesn't divide its values: it fails alone.
const ONE_FAILING: &str = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"},{"id":"minhash-v1","shingle":5,"band_keys":7}]}"#;

/// Every field of the document, in order.
const FIELDS: [&str; 14] = [
    "format",
    "program",
    "version",
    "state",
    "at",
    "started_at",
    "interval_s",
    "jobs",
    "in_flight",
    "bulk",
    "fast",
    "fetch",
    "definitions",
    "backlog",
];

/// A server's settings for these tests: short waits, four bulk jobs, no URL fetched.
fn config() -> ServeConfig {
    let mut config = ServeConfig::new("stats-worker", 1);
    config.worker.concurrency = 4;
    config.worker.read_block = Duration::from_millis(50);
    config.worker.shutdown_grace = Duration::from_secs(1);
    if let Some(fast) = config.fast.as_mut() {
        fast.read_block = Duration::from_millis(50);
    }
    config
}

fn start(config: ServeConfig) -> (Arc<dyn Streams>, Server) {
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let server = Server::start(config, Arc::clone(&streams), None).expect("the server starts");
    (streams, server)
}

fn text_task(text: &str, options: &str) -> Task {
    Task::builder("app", "post", "1")
        .field("text_data", text)
        .field("options", options)
        .build()
        .expect("a valid task")
}

/// Send `tasks` to `stream` and wait for as many results on `results`.
fn send_and_wait(streams: &Arc<dyn Streams>, stream: &str, results: &str, tasks: &[Task]) -> Vec<TaskResult> {
    let producer = Producer::new(Arc::clone(streams), stream).unbounded();
    for task in tasks {
        producer.send(task).expect("the task is sent");
    }
    let reader = ResultReader::new(Arc::clone(streams), results, "readers", "reader");
    let mut received = Vec::new();
    let started = Instant::now();
    while received.len() < tasks.len() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "timed out waiting for results"
        );
        for entry in reader
            .read(100, Some(Duration::from_millis(50)))
            .expect("results are read")
        {
            received.push(entry.result.expect("a valid result"));
            reader.ack(&[entry.id]).expect("acknowledged");
        }
    }
    received
}

fn document(sample: &Sample, previous: Option<&Sample>) -> Value {
    serde_json::from_str(&stats_document(sample, previous, StatsState::Running, None)).expect("the document is JSON")
}

fn read_document(path: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(path).expect("the file is read")).expect("the file is JSON")
}

fn sorted(mut names: Vec<&str>) -> Vec<&str> {
    names.sort_unstable();
    names
}

fn keys(object: &Value) -> Vec<&str> {
    object
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect()
}

#[test]
fn the_first_document_has_every_field_and_no_interval_rates_or_times() {
    let (_streams, server) = start(config());
    let first = server.meter().sample();
    let text = stats_document(&first, None, StatsState::Running, None);
    assert!(!text.contains('\n'), "one line");
    let document: Value = serde_json::from_str(&text).expect("JSON");
    assert_eq!(
        sorted(keys(&document)),
        sorted(FIELDS.to_vec()),
        "every field and no other"
    );
    let at: Vec<usize> = FIELDS
        .iter()
        .map(|field| text.find(&format!("\"{field}\":")).expect("the field"))
        .collect();
    assert!(at.is_sorted(), "the fields in order: {text}");
    assert_eq!(document["format"], 1);
    assert_eq!(document["program"], "legit-hasher");
    assert_eq!(document["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(document["state"], "running");
    let (at, started_at) = (
        document["at"].as_u64().expect("`at`"),
        document["started_at"].as_u64().expect("`started_at`"),
    );
    assert!(at >= started_at && at - started_at < 60, "{at} {started_at}");
    assert!(document["interval_s"].is_null());
    assert_eq!(document["jobs"], 4);
    assert_eq!(document["in_flight"], 0);
    for name in ["bulk", "fast"] {
        let lane = &document[name];
        // Only the bulk lane releases tasks...
        let mut expected = vec!["answered", "failed", "median_ms", "p95_ms", "rate_per_s"];
        if name == "bulk" {
            expected.push("released");
            assert_eq!(lane["released"], 0);
        }
        assert_eq!(sorted(keys(lane)), expected);
        assert_eq!((&lane["answered"], &lane["failed"]), (&Value::from(0), &Value::from(0)));
        for figure in ["rate_per_s", "median_ms", "p95_ms"] {
            assert!(lane[figure].is_null(), "{figure}");
        }
    }
    assert_eq!(
        sorted(keys(&document["fetch"])),
        [
            "connect_retries",
            "connections_opened",
            "connections_reused",
            "fetched",
            "fetched_bytes"
        ]
    );
    assert_eq!(document["definitions"], serde_json::json!({}));
    assert!(document["backlog"].is_null(), "no backlog was read");

    // The next document covers the interval since the first, empty here: no rate is unknown, and
    // no time is known...
    std::thread::sleep(Duration::from_millis(20));
    let second = document_after(&server.meter(), &first);
    assert!(second["interval_s"].as_f64().expect("an interval") > 0.0);
    assert_eq!(second["bulk"]["rate_per_s"], 0.0);
    assert!(second["bulk"]["median_ms"].is_null() && second["bulk"]["p95_ms"].is_null());
    server.stop();
    server.join().expect("the server stops");
}

fn document_after(meter: &Meter, previous: &Sample) -> Value {
    document(&meter.sample(), Some(previous))
}

/// The nearest-rank percentile of `values`.
fn exact(values: &mut [u64], quantile: f64) -> f64 {
    values.sort_unstable();
    #[expect(clippy::cast_possible_truncation, clippy::cast_sign_loss, reason = "a small rank")]
    let rank = ((quantile * values.len() as f64).ceil() as usize).max(1);
    values[rank - 1] as f64
}

#[test]
fn the_median_and_95th_percentile_are_at_most_a_tenth_over_the_results_processing_ms() {
    let image = support::png(&DynamicImage::ImageRgb8(support::scene(32, 32)));
    let http = HttpServer::start(vec![("scene.png", image)]);
    let mut config = config();
    config.worker.concurrency = 8;
    config.fast = None;
    let mut policy = FetchPolicy::new()
        .allow_host(&format!("127.0.0.1:{}", http.port))
        .and_then(|policy| policy.allow_range("127.0.0.0/8"))
        .expect("a valid policy");
    policy.allow_http = true;
    config.fetch = policy;
    let (streams, server) = start(config);
    let meter = server.meter();
    let before = meter.sample();
    // Each task waits a known time for its image, from 30 ms to 420 ms...
    let tasks: Vec<Task> = (0..40)
        .map(|n| {
            Task::builder("app", "post", "1")
                .field("image_url", http.url(&format!("/slow/{}/scene.png", 30 + 10 * n)))
                .field("options", r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#)
                .build()
                .expect("a valid task")
        })
        .collect();
    let results = send_and_wait(&streams, "hash_tasks", "hash_results", &tasks);
    assert!(results.iter().all(TaskResult::is_success));
    let document = document_after(&meter, &before);
    server.stop();
    server.join().expect("the server stops");

    let mut processing: Vec<u64> = results
        .iter()
        .map(|result| result.processing_ms().expect("`processing_ms`"))
        .collect();
    let bulk = &document["bulk"];
    assert_eq!(bulk["answered"], 40);
    assert_eq!(bulk["failed"], 0);
    // A figure is within a tenth of the time the handlers took, which is taken when each returns,
    // before the worker writes the result and takes its `processing_ms`. So a figure is at most a
    // tenth over the results' own, with 1 ms allowed as `processing_ms` is cut to a whole number
    // of milliseconds; how far under depends on the scheduler, and only the wait each task was
    // sure to have bounds it below.
    let mut waits: Vec<u64> = (0..40).map(|n| 30 + 10 * n).collect();
    for (figure, quantile) in [("median_ms", 0.5), ("p95_ms", 0.95)] {
        let got = bulk[figure].as_f64().expect(figure);
        let want = exact(&mut processing, quantile);
        let waited = exact(&mut waits, quantile);
        assert!(
            got <= (want + 1.0) * 1.1 && got >= waited * 0.9,
            "{figure}: {got} for {want} of {processing:?}, having waited {waited} ms"
        );
    }
    assert!(bulk["median_ms"].as_f64() < bulk["p95_ms"].as_f64());
    let interval = document["interval_s"].as_f64().expect("an interval");
    let rate = bulk["rate_per_s"].as_f64().expect("a rate");
    assert!((rate - 40.0 / interval).abs() < 0.1, "{rate} over {interval} s");
    assert_eq!(document["definitions"], serde_json::json!({"pdq-v1": 40}));
    assert!(document["fast"].is_null(), "no fast lane");
}

#[test]
fn failures_count_as_answered_and_failed_and_definitions_count_values_computed_on_both_lanes() {
    let (streams, server) = start(config());
    let meter = server.meter();
    let first = meter.sample();
    let mut tasks: Vec<Task> = (0..3).map(|n| text_task(&format!("text {n}"), TEXT_OPTIONS)).collect();
    // `minhash-v1` fails on this one, so the task is a failure with `simhash-v1` computed...
    tasks.push(text_task("one definition fails", ONE_FAILING));
    // ...and this one fails as a whole, before any definition runs.
    tasks.push(text_task("no options", "not json"));
    let results = send_and_wait(&streams, "hash_tasks", "hash_results", &tasks);
    assert_eq!(results.iter().filter(|result| !result.is_success()).count(), 1);
    let caller = FastCaller::new(Arc::clone(&streams), "hash_tasks:fast", "hash");
    let fast = Task::builder("app", "query", "0")
        .field("text_data", "a fast text")
        .field(
            "options",
            r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"}]}"#,
        )
        .build()
        .expect("a valid task");
    assert!(
        caller
            .call(&fast, Duration::from_secs(10))
            .expect("a reply")
            .is_success()
    );

    let document = document_after(&meter, &first);
    server.stop();
    server.join().expect("the server stops");
    assert_eq!(document["bulk"]["answered"], 5, "{document}");
    assert_eq!(document["bulk"]["failed"], 2, "{document}");
    assert_eq!(document["fast"]["answered"], 1, "{document}");
    assert_eq!(document["fast"]["failed"], 0, "{document}");
    assert!(document["fast"]["median_ms"].is_number(), "{document}");
    assert_eq!(
        document["definitions"],
        serde_json::json!({"minhash-v1": 3, "simhash-v1": 5}),
        "both lanes together, only values computed, and no definition never asked for"
    );
}

#[test]
fn fast_is_null_without_a_fast_lane() {
    let mut config = config();
    config.fast = None;
    let (_streams, server) = start(config);
    let meter = server.meter();
    let first = meter.sample();
    assert!(!first.fast_lane);
    assert!(document(&first, None)["fast"].is_null());
    assert!(document_after(&meter, &first)["fast"].is_null());
    server.stop();
    server.join().expect("the server stops");
}

#[test]
fn the_backlog_is_the_task_streams_and_null_when_it_cant_be_read() {
    let streams = MemoryStreams::new();
    let shared: Arc<dyn Streams> = Arc::new(streams.clone());
    // The worker creates its group as it starts; created first, a write right after can read it.
    streams
        .xgroup_create("hash_tasks", "hash_workers")
        .expect("the group is created");
    let server = Server::start(config(), Arc::clone(&shared), None).expect("the server starts");
    let meter = server.meter();
    let scratch = Scratch::new("stats-backlog");
    let path = scratch.path("stats.json");
    let mut file = StatsFile::new(&path).expect("the directory exists").with_backlog(
        Arc::clone(&shared),
        "hash_tasks",
        "hash_workers",
    );
    file.write(meter.sample(), StatsState::Running).expect("written");
    // The double always knows the lag, and reads the length too.
    assert_eq!(
        read_document(&path)["backlog"],
        serde_json::json!({"waiting": 0, "waiting_exact": true, "pending": 0, "length": 0})
    );
    server.stop();
    server.join().expect("the server stops");

    // With the worker stopped, five added, three delivered to another consumer, one acknowledged...
    let field: &[(&[u8], &[u8])] = &[(b"k", b"v")];
    let ids: Vec<_> = (0..5)
        .map(|_| streams.xadd("hash_tasks", field).expect("xadd"))
        .collect();
    assert_eq!(
        streams
            .xreadgroup("hash_tasks", "hash_workers", "elsewhere", 3, None)
            .expect("read")
            .len(),
        3
    );
    streams.xack("hash_tasks", "hash_workers", &ids[..1]).expect("ack");
    file.write(meter.sample(), StatsState::Stopped).expect("written");
    let document = read_document(&path);
    assert_eq!(document["state"], "stopped");
    assert_eq!(
        document["backlog"],
        serde_json::json!({"waiting": 2, "waiting_exact": true, "pending": 2, "length": 5})
    );

    // A group that doesn't exist can't be read: the document says nothing of the backlog.
    let mut missing =
        StatsFile::new(&path)
            .expect("the directory exists")
            .with_backlog(shared, "hash_tasks", "no_such_workers");
    missing.write(meter.sample(), StatsState::Stopped).expect("written");
    assert!(read_document(&path)["backlog"].is_null());
}

/// Streams whose backlog reads wait for a gate, answering the `n`th read with `n` tasks waiting;
/// everything else is a [`MemoryStreams`]'.
#[derive(Debug, Default)]
struct GatedBacklog {
    inner: MemoryStreams,
    open: std::sync::Mutex<bool>,
    opened: std::sync::Condvar,
    reads: std::sync::atomic::AtomicU64,
}

impl GatedBacklog {
    fn set(&self, open: bool) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = open;
        self.opened.notify_all();
    }
}

impl Streams for GatedBacklog {
    fn xadd(&self, stream: &str, fields: &[(&[u8], &[u8])]) -> legit_streams::Result<EntryId> {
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
    fn group_backlog(&self, _: &str, _: &str) -> legit_streams::Result<Option<GroupBacklog>> {
        let read = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        while !*open {
            open = self.opened.wait(open).unwrap_or_else(PoisonError::into_inner);
        }
        Ok(Some(GroupBacklog::new(0, Some(read))))
    }
}

#[test]
fn a_backlog_read_that_answers_late_is_never_written() {
    let streams = Arc::new(GatedBacklog::default());
    let scratch = Scratch::new("stats-late-backlog");
    let path = scratch.path("stats.json");
    let shared: Arc<dyn Streams> = Arc::clone(&streams) as Arc<dyn Streams>;
    let mut file =
        StatsFile::new(&path)
            .expect("the directory exists")
            .with_backlog(shared, "hash_tasks", "hash_workers");
    let (_streams, server) = start(config());
    let meter = server.meter();
    let waiting = |path: &Path| read_document(path)["backlog"]["waiting"].clone();

    // The first read outlasts its write's wait...
    file.write(meter.sample(), StatsState::Running).expect("written");
    assert!(read_document(&path)["backlog"].is_null());
    // ...and a write while it's still unanswered starts no other, and doesn't wait.
    let started = Instant::now();
    file.write(meter.sample(), StatsState::Running).expect("written");
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert!(read_document(&path)["backlog"].is_null());
    assert_eq!(streams.reads.load(Ordering::SeqCst), 1);

    // It answers late, 1 waiting: the next document reads afresh rather than write that answer.
    streams.set(true);
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && streams.reads.load(Ordering::SeqCst) == 1 {
        file.write(meter.sample(), StatsState::Running).expect("written");
        if !read_document(&path)["backlog"].is_null() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(waiting(&path), 2, "the backlog of the document's own read");
    file.write(meter.sample(), StatsState::Running).expect("written");
    assert_eq!(waiting(&path), 3);
    server.stop();
    server.join().expect("the server stops");
}

#[test]
fn the_backlog_is_exact_estimated_or_unknown_as_the_server_allows() {
    let (_streams, server) = start(config());
    let sample = server.meter().sample();
    let backlog = |backlog: Option<GroupBacklog>| {
        let text = stats_document(&sample, None, StatsState::Running, backlog);
        serde_json::from_str::<Value>(&text).expect("JSON")["backlog"].clone()
    };
    // The server's lag: exact, and no length read...
    assert_eq!(
        backlog(Some(GroupBacklog::new(64, Some(1_203)))),
        serde_json::json!({"waiting": 1_203, "waiting_exact": true, "pending": 64, "length": null})
    );
    // ...no lag, the length read: the estimate, marked as one...
    assert_eq!(
        backlog(Some(GroupBacklog::new(64, None).with_length(10_950))),
        serde_json::json!({"waiting": 10_886, "waiting_exact": false, "pending": 64, "length": 10_950})
    );
    // ...never below 0, when more is pending than the stream holds...
    assert_eq!(backlog(Some(GroupBacklog::new(64, None).with_length(9)))["waiting"], 0);
    // ...no lag and no length (`XLEN` refused): the pending count alone...
    assert_eq!(
        backlog(Some(GroupBacklog::new(64, None))),
        serde_json::json!({"waiting": null, "waiting_exact": false, "pending": 64, "length": null})
    );
    // ...and nothing read at all: no backlog.
    assert!(backlog(None).is_null());
    server.stop();
    server.join().expect("the server stops");
}

/// The names in a directory.
fn listing(directory: &Path) -> BTreeSet<String> {
    std::fs::read_dir(directory)
        .expect("the directory is listed")
        .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
        .collect()
}

/// The log lines that mention `needle`.
fn log_lines_with(needle: &str) -> Vec<String> {
    let logs = crate::serve::logs().lock().unwrap_or_else(PoisonError::into_inner);
    String::from_utf8_lossy(&logs)
        .lines()
        .filter(|line| line.contains(needle))
        .map(str::to_owned)
        .collect()
}

#[test]
fn a_write_replaces_the_file_whole_and_leaves_no_temporary_file_even_when_it_fails() {
    let _ = crate::serve::logs();
    let (_streams, server) = start(config());
    let meter = server.meter();
    let scratch = Scratch::new("stats-replace");
    let path = scratch.path("stats.json");
    let mut file = StatsFile::new(&path).expect("the directory exists");
    assert_eq!(file.path(), path);
    for _ in 0..3 {
        file.write(meter.sample(), StatsState::Running).expect("written");
        assert_eq!(
            listing(scratch.path("").as_path()),
            BTreeSet::from(["stats.json".to_owned()])
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
    }

    // A directory where the file goes makes the rename fail: the temporary file is removed, and
    // the failure is logged once while its kind stays the same...
    std::fs::remove_file(&path).expect("removed");
    std::fs::create_dir(&path).expect("a directory in the way");
    for _ in 0..3 {
        assert!(file.write(meter.sample(), StatsState::Running).is_err());
        assert_eq!(
            listing(scratch.path("").as_path()),
            BTreeSet::from(["stats.json".to_owned()])
        );
    }
    let shown = path.display().to_string();
    let failures = log_lines_with(&shown);
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert!(failures[0].contains("\"level\":\"WARN\""), "{failures:?}");
    // ...and the next write after the way is clear succeeds.
    std::fs::remove_dir(&path).expect("removed");
    file.write(meter.sample(), StatsState::Running).expect("written");
    assert_eq!(read_document(&path)["format"], 1);
    server.stop();
    server.join().expect("the server stops");
}

#[test]
fn a_reader_never_sees_anything_but_a_whole_document() {
    let streams = MemoryStreams::new();
    let shared: Arc<dyn Streams> = Arc::new(streams.clone());
    // The worker creates its group as it starts; created first, a write right after can read it.
    streams
        .xgroup_create("hash_tasks", "hash_workers")
        .expect("the group is created");
    let server = Server::start(config(), Arc::clone(&shared), None).expect("the server starts");
    let meter = server.meter();
    server.stop();
    server.join().expect("the server stops");
    let scratch = Scratch::new("stats-readers");
    let path = scratch.path("stats.json");
    let mut file =
        StatsFile::new(&path)
            .expect("the directory exists")
            .with_backlog(shared, "hash_tasks", "hash_workers");
    let done = AtomicBool::new(false);
    let reads = std::thread::scope(|scope| {
        let reader = scope.spawn(|| {
            let mut reads = 0_u64;
            while !done.load(Ordering::SeqCst) {
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        let document: Value = serde_json::from_slice(&bytes)
                            .unwrap_or_else(|error| panic!("{error}: {}", String::from_utf8_lossy(&bytes)));
                        assert!(bytes.ends_with(b"}\n"));
                        assert_eq!(document["format"], 1);
                        reads += 1;
                    }
                    Err(error) => assert_eq!(
                        error.kind(),
                        std::io::ErrorKind::NotFound,
                        "only before the first write"
                    ),
                }
            }
            reads
        });
        let field: &[(&[u8], &[u8])] = &[(b"k", b"v")];
        for _ in 0..1_000 {
            // The backlog grows, so the document's length changes from one write to the next...
            streams.xadd("hash_tasks", field).expect("xadd");
            file.write(meter.sample(), StatsState::Running).expect("written");
        }
        done.store(true, Ordering::SeqCst);
        reader.join().expect("the reader never saw part of a document")
    });
    assert!(reads > 0);
    assert_eq!(read_document(&path)["backlog"]["waiting"], 1_000);
    assert_eq!(
        listing(scratch.path("").as_path()),
        BTreeSet::from(["stats.json".to_owned()])
    );
}

/// Every object key and every string in a document.
fn names_and_strings<'a>(value: &'a Value, found: &mut BTreeSet<&'a str>) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                found.insert(key);
                names_and_strings(value, found);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| names_and_strings(item, found)),
        Value::String(text) => {
            found.insert(text);
        }
        _ => {}
    }
}

#[test]
fn no_name_address_error_hash_or_model_type_reaches_the_file() {
    let image = support::png(&DynamicImage::ImageRgb8(support::scene(32, 32)));
    let http = HttpServer::start(vec![("zqimage.png", image)]);
    // Distinctive values for everything a worker is configured with or handles: the kind, which
    // names the streams and the group, a key prefix on the streams, the consumer, the allowlist...
    let mut config = ServeConfig::for_kind("zqkind", "zqconsumer", 4242);
    config.worker.stream = format!("zqprefix:{}", config.worker.stream);
    config.worker.read_block = Duration::from_millis(50);
    if let Some(fast) = config.fast.as_mut() {
        fast.stream = format!("zqprefix:{}", fast.stream);
        fast.read_block = Duration::from_millis(50);
    }
    let mut policy = FetchPolicy::new()
        .allow_host("zqallowed.example")
        .and_then(|policy| policy.allow_host(&format!("127.0.0.1:{}", http.port)))
        .and_then(|policy| policy.allow_range("127.0.0.0/8"))
        .expect("a valid policy");
    policy.allow_http = true;
    config.fetch = policy;
    let (streams, server) = start(config);
    let meter = server.meter();
    let scratch = Scratch::new("stats-private");
    let path = scratch.path("stats.json");
    let mut file = StatsFile::new(&path).expect("the directory exists").with_backlog(
        Arc::clone(&streams),
        "zqprefix:zqkind_tasks",
        "zqkind_workers",
    );
    file.write(meter.sample(), StatsState::Running).expect("written");

    // ...and the application, the model type, URLs with a query, an address, payloads and errors.
    let url = http.url("/files/zqimage.png?zqquery=zqsecret");
    let missing = http.url("/missing?zqmissing=zqsecret2");
    let task = |field: &str, value: &str, options: &str| {
        Task::builder("zqapp", "zqmodeltype", "zqmodelid")
            .reply_to(legit_streams::reply_to("zqapp", "zqkind"))
            .field(field, value)
            .field("options", options)
            .build()
            .expect("a valid task")
    };
    let image_options = r#"{"format":1,"definitions":[{"id":"pdq-v1"},{"id":"perceptual-v1"}]}"#;
    let tasks = [
        task("image_url", &url, image_options),
        task("image_url", &missing, image_options),
        task("image_url", "http://zqblocked.example/zqpath.png", image_options),
        task("text_data", "zqtextpayload of some words", TEXT_OPTIONS),
        task("text_data", "zqtextpayload again", ONE_FAILING),
        task("text_data", "zqtextpayload", "{zqbadjson"),
    ];
    let results = send_and_wait(&streams, "zqprefix:zqkind_tasks", "results:zqapp:zqkind", &tasks);
    file.write(meter.sample(), StatsState::Running).expect("written");
    let running = std::fs::read_to_string(&path).expect("read");
    server.stop();
    server.join().expect("the server stops");
    file.write(meter.sample(), StatsState::Stopped).expect("written");
    let stopped = std::fs::read_to_string(&path).expect("read");

    let mut forbidden: Vec<String> = [
        "zq",
        "zqkind",
        "zqprefix",
        "zqconsumer",
        "zqkind_workers",
        "zqallowed",
        "zqapp",
        "zqmodeltype",
        "zqmodelid",
        "zqimage",
        "zqsecret",
        "127.0.0.1",
        "http",
        "missing",
        "not_found",
    ]
    .iter()
    .map(|text| (*text).to_owned())
    .collect();
    forbidden.push(format!("{}", http.port));
    forbidden.push(format!("{}", std::process::id()));
    let mut hashes = 0;
    for result in &results {
        for text in [result.error(), result.error_type()].into_iter().flatten() {
            forbidden.push(text.to_owned());
        }
        let object: Value = serde_json::from_str(result.get("result").expect("`result`")).expect("JSON");
        if let Some(error) = object["error"].as_str() {
            forbidden.push(error.to_owned());
        }
        for hash in object["hashes"].as_array().into_iter().flatten() {
            if let Some(value) = hash["value"].as_str() {
                let (_, hex) = value.split_once(':').expect("`<id>:<hex>`");
                forbidden.push(hex.to_owned());
                hashes += 1;
            }
            if let Some(error) = hash["error"].as_str() {
                forbidden.push(error.to_owned());
            }
        }
    }
    assert!(hashes >= 3, "hashes were computed: {results:?}");
    assert!(
        results.iter().any(|result| !result.is_success()),
        "errors were answered"
    );

    let mut allowed: BTreeSet<&str> = [
        "legit-hasher",
        env!("CARGO_PKG_VERSION"),
        "running",
        "stopped",
        "answered",
        "released",
        "failed",
        "rate_per_s",
        "median_ms",
        "p95_ms",
        "fetched",
        "fetched_bytes",
        "connections_opened",
        "connections_reused",
        "connect_retries",
        "waiting",
        "waiting_exact",
        "pending",
        "length",
    ]
    .into_iter()
    .chain(FIELDS)
    .collect();
    allowed.extend(legit_hasher::Definition::ALL.map(legit_hasher::Definition::id));
    for text in [&running, &stopped] {
        for needle in &forbidden {
            // A number in the document may equal a port or a process id by chance; only the
            // string forms are names...
            if needle.bytes().all(|byte| byte.is_ascii_digit()) {
                assert!(!text.contains(&format!("\"{needle}")), "`{needle}` in {text}");
            } else {
                assert!(!text.contains(needle.as_str()), "`{needle}` in {text}");
            }
        }
        let document: Value = serde_json::from_str(text).expect("JSON");
        let mut found = BTreeSet::new();
        names_and_strings(&document, &mut found);
        let unexpected: Vec<&&str> = found.difference(&allowed).collect();
        assert!(unexpected.is_empty(), "{unexpected:?} in {text}");
        assert_eq!(document["fetch"]["fetched"], 1, "{text}");
        assert!(document["backlog"].is_object(), "{text}");
    }
}

#[test]
fn a_stats_file_whose_directory_does_not_exist_is_refused_before_anything_runs() {
    let run = support::run(
        &[
            "serve",
            "--redis",
            "redis://127.0.0.1:1",
            "--stats-file",
            "/no/such/directory/stats.json",
        ],
        b"",
    );
    assert_eq!(run.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains("--stats-file"), "{stderr}");
    assert!(stderr.contains("legit-hasher help"), "{stderr}");
    assert!(!stderr.contains("Hashing worker"), "nothing started: {stderr}");
}

#[test]
fn definitions_asked_for_by_a_task_that_fails_before_hashing_are_counted_at_zero() {
    let (streams, server) = start(config());
    let meter = server.meter();
    let task = |field: &str, value: &str, options: &str| {
        Task::builder("app", "post", "1")
            .field(field, value)
            .field("options", options)
            .build()
            .expect("a valid task")
    };
    let tasks = [
        // No host is allowed, so the fetch is refused before anything is read...
        task(
            "image_url",
            "https://images.example.com/a.png",
            r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#,
        ),
        // ...these bytes aren't an image, so the decode fails before any definition runs...
        task(
            "image_data",
            &support::base64(b"not an image at all"),
            r#"{"format":1,"definitions":[{"id":"perceptual-v1"}]}"#,
        ),
        // ...and an id the runner doesn't offer, a failed definition, is never kept.
        task(
            "image_data",
            &support::base64(b"not an image either"),
            r#"{"format":1,"definitions":[{"id":"no-such-hash-v9"}]}"#,
        ),
    ];
    let results = send_and_wait(&streams, "hash_tasks", "hash_results", &tasks);
    let mut codes: Vec<_> = results.iter().filter_map(TaskResult::error_type).collect();
    codes.sort_unstable();
    assert_eq!(codes, ["decode_failed", "host_not_allowed"], "{results:?}");
    let document = document(&meter.sample(), None);
    server.stop();
    server.join().expect("the server stops");
    assert_eq!(document["bulk"]["failed"], 3, "{document}");
    assert_eq!(
        document["definitions"],
        serde_json::json!({"pdq-v1": 0, "perceptual-v1": 0}),
        "{document}"
    );
}

#[test]
fn a_failed_first_write_leaves_the_next_document_written_a_first_document() {
    let (streams, server) = start(config());
    let meter = server.meter();
    let scratch = Scratch::new("stats-first-failure");
    let path = scratch.path("stats.json");
    let mut file = StatsFile::new(&path).expect("the directory exists");
    std::fs::create_dir(&path).expect("a directory in the way");
    assert!(file.write(meter.sample(), StatsState::Running).is_err());
    send_and_wait(
        &streams,
        "hash_tasks",
        "hash_results",
        &[text_task("a text", TEXT_OPTIONS)],
    );
    std::fs::remove_dir(&path).expect("removed");
    file.write(meter.sample(), StatsState::Running).expect("written");
    let document = read_document(&path);
    server.stop();
    server.join().expect("the server stops");
    assert!(document["interval_s"].is_null(), "{document}");
    assert_eq!(document["bulk"]["answered"], 1, "{document}");
    for figure in ["rate_per_s", "median_ms", "p95_ms"] {
        assert!(document["bulk"][figure].is_null(), "{figure}: {document}");
    }
}

#[test]
fn a_failed_write_leaves_the_last_document_written_the_baseline_with_the_times_since() {
    let (streams, server) = start(config());
    let meter = server.meter();
    let scratch = Scratch::new("stats-later-failure");
    let path = scratch.path("stats.json");
    let mut file = StatsFile::new(&path).expect("the directory exists");
    // The test's clock starts before the sample the next interval is measured from, so that
    // interval is never the longer of the two, however long the write after the sample takes.
    let written_at = Instant::now();
    file.write(meter.sample(), StatsState::Running).expect("written");

    // Three tasks answered before a write that fails, none after it...
    let tasks: Vec<Task> = (0..3).map(|n| text_task(&format!("text {n}"), TEXT_OPTIONS)).collect();
    send_and_wait(&streams, "hash_tasks", "hash_results", &tasks);
    std::thread::sleep(Duration::from_millis(50));
    std::fs::remove_file(&path).expect("removed");
    std::fs::create_dir(&path).expect("a directory in the way");
    assert!(file.write(meter.sample(), StatsState::Running).is_err());
    std::thread::sleep(Duration::from_millis(50));
    std::fs::remove_dir(&path).expect("removed");
    file.write(meter.sample(), StatsState::Running).expect("written");
    let since_written = written_at.elapsed().as_secs_f64();
    let document = read_document(&path);
    server.stop();
    server.join().expect("the server stops");

    // ...so the next document covers the interval since the last one written, those tasks included.
    let interval = document["interval_s"].as_f64().expect("an interval");
    assert!(
        interval >= 0.1 && interval <= since_written + 0.000_5,
        "{interval} s: {document}"
    );
    let rate = document["bulk"]["rate_per_s"].as_f64().expect("a rate");
    assert!(
        (rate * interval - 3.0).abs() < 0.1,
        "{rate} over {interval} s: {document}"
    );
    assert!(document["bulk"]["median_ms"].is_number(), "{document}");
    assert!(document["bulk"]["p95_ms"].is_number(), "{document}");
}
