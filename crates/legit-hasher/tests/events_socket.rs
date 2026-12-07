//! `serve --events-socket`: the datagrams a worker driven by the in-memory double sends to a socket
//! each test binds, each task's start and finish against its result, the slots, the kinds, what is
//! dropped and when, what never reaches a datagram, and the flags.
//!
//! The kernel queues few datagrams for a reader (`net.unix.max_dgram_qlen`, 10 by default on
//! Linux), so a test that needs every event sends its tasks in batches whose events fit the queue,
//! and reads a batch's once its results are in: a handler sends a task's finish before its reply is
//! written, so nothing is still to come, and no test waits on a timer.

#![cfg(unix)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::ErrorKind;
use std::os::unix::net::UnixDatagram;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use image::DynamicImage;
use legit_hasher::serve::{
    EventsSocket, FetchPolicy, KIND_TEXT, MAX_DATAGRAM_BYTES, ServeConfig, Server, StatsState, stats_document,
};
use legit_streams::{FastCaller, MemoryStreams, Producer, ResultReader, Streams, Task, TaskResult};
use serde_json::Value;

use crate::support::{self, Scratch, http::HttpServer};

/// Two text definitions that both succeed on any text.
const TEXT_OPTIONS: &str = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"},{"id":"minhash-v1","shingle":5,"band_keys":16}]}"#;

/// The same with `minhash-v1` given a band count that doesn't divide its values: it fails alone.
const ONE_FAILING: &str = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"},{"id":"minhash-v1","shingle":5,"band_keys":7}]}"#;

/// One image definition.
const IMAGE_OPTIONS: &str = r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#;

/// A start's keys, and a finish's.
const START_KEYS: [&str; 8] = ["v", "w", "seq", "e", "t", "lane", "slot", "kind"];
const FINISH_KEYS: [&str; 10] = ["v", "w", "seq", "e", "t", "lane", "slot", "kind", "ok", "us"];

/// One datagram, read and checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Event {
    w: u64,
    seq: u64,
    finish: bool,
    t: u64,
    lane: u64,
    slot: u64,
    kind: u64,
    ok: Option<u64>,
    us: Option<u64>,
}

/// Parse a datagram, checking it is at most 200 bytes and an object of exactly the listed keys, in
/// order, each a non-negative whole number.
fn parse(bytes: &[u8]) -> Event {
    let text = std::str::from_utf8(bytes).expect("UTF-8");
    assert!(bytes.len() <= MAX_DATAGRAM_BYTES, "{} bytes: {text}", bytes.len());
    assert!(bytes.len() <= 200, "{text}");
    assert!(!text.ends_with('\n'), "no newline: {text}");
    let value: Value = serde_json::from_str(text).expect("JSON");
    let object = value.as_object().expect("an object");
    let finish = object.get("e").and_then(Value::as_u64) == Some(1);
    let expected: &[&str] = if finish { &FINISH_KEYS } else { &START_KEYS };
    let keys: Vec<&str> = object.keys().map(String::as_str).collect();
    assert_eq!(
        BTreeSet::from_iter(keys.iter().copied()),
        BTreeSet::from_iter(expected.iter().copied()),
        "{text}"
    );
    let at: Vec<usize> = expected
        .iter()
        .map(|key| text.find(&format!("\"{key}\":")).expect("the key"))
        .collect();
    assert!(at.is_sorted(), "the keys in order: {text}");
    assert!(object.values().all(Value::is_u64), "{text}");
    let number = |key: &str| object[key].as_u64().expect("a number");
    assert_eq!(number("v"), 1, "{text}");
    assert!(number("e") <= 1 && number("lane") <= 1 && number("kind") <= 2, "{text}");
    if finish {
        assert!(number("ok") <= 1, "{text}");
    }
    Event {
        w: number("w"),
        seq: number("seq"),
        finish,
        t: number("t"),
        lane: number("lane"),
        slot: number("slot"),
        kind: number("kind"),
        ok: finish.then(|| number("ok")),
        us: finish.then(|| number("us")),
    }
}

/// A collector: a datagram socket bound at a path in a scratch directory.
struct Reader {
    socket: UnixDatagram,
    path: PathBuf,
}

impl Reader {
    fn bind(path: &Path) -> Self {
        let socket = UnixDatagram::bind(path).expect("the socket is bound");
        socket
            .set_read_timeout(Some(Duration::from_secs(30)))
            .expect("a timeout");
        Self {
            socket,
            path: path.to_path_buf(),
        }
    }

    /// Read `count` datagrams, each already sent or about to be.
    fn read(&self, count: usize) -> Vec<Event> {
        let mut buffer = [0u8; 1024];
        (0..count)
            .map(|_| {
                let length = self.socket.recv(&mut buffer).expect("a datagram");
                parse(&buffer[..length])
            })
            .collect()
    }

    /// Whether nothing more is queued.
    fn is_empty(&self) -> bool {
        self.socket.set_nonblocking(true).expect("non-blocking");
        let mut buffer = [0u8; 1024];
        let empty = matches!(self.socket.recv(&mut buffer), Err(error) if error.kind() == ErrorKind::WouldBlock);
        self.socket.set_nonblocking(false).expect("blocking");
        empty
    }

    /// Close the socket and remove it, as a collector that stops does.
    fn close(self) {
        drop(self.socket);
        std::fs::remove_file(&self.path).expect("the socket file is removed");
    }
}

/// How many tasks a batch may hold so that its starts and finishes all fit the reader's queue.
fn batch() -> usize {
    let queue = std::fs::read_to_string("/proc/sys/net/unix/max_dgram_qlen")
        .ok()
        .and_then(|text| text.trim().parse::<usize>().ok())
        .unwrap_or(10);
    (queue / 2).clamp(1, 25)
}

/// A server's settings for these tests: short waits, four bulk jobs and two fast ones, no URL.
fn config() -> ServeConfig {
    let mut config = ServeConfig::new("socket-worker", 1);
    config.worker.concurrency = 4;
    config.worker.read_block = Duration::from_millis(50);
    config.worker.shutdown_grace = Duration::from_secs(1);
    if let Some(fast) = config.fast.as_mut() {
        fast.concurrency = 2;
        fast.read_block = Duration::from_millis(50);
    }
    config
}

/// `config` that may fetch from `http`.
fn fetching(mut config: ServeConfig, http: &HttpServer) -> ServeConfig {
    let mut policy = FetchPolicy::new()
        .allow_host(&format!("127.0.0.1:{}", http.port))
        .and_then(|policy| policy.allow_range("127.0.0.0/8"))
        .expect("a valid policy");
    policy.allow_http = true;
    config.fetch = policy;
    config
}

fn start(config: ServeConfig, path: &Path) -> (Arc<dyn Streams>, Server, Arc<EventsSocket>) {
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let socket = EventsSocket::new(path).expect("a short path");
    let server =
        Server::start_with_events_socket(config, Arc::clone(&streams), None, None, socket).expect("the server starts");
    let socket = server.events_socket().expect("the server sends events");
    (streams, server, socket)
}

fn task(field: &str, value: &str, options: &str) -> Task {
    Task::builder("app", "post", "1")
        .field(field, value)
        .field("options", options)
        .build()
        .expect("a valid task")
}

fn distance_task(a: &str, b: &str) -> Task {
    Task::builder("app", "post", "1")
        .field("a", a)
        .field("b", b)
        .build()
        .expect("a valid task")
}

/// Send `tasks` to the bulk lane and wait for as many results.
fn send_and_wait(streams: &Arc<dyn Streams>, tasks: &[Task]) -> Vec<TaskResult> {
    let producer = Producer::new(Arc::clone(streams), "hash_tasks").unbounded();
    for task in tasks {
        producer.send(task).expect("the task is sent");
    }
    wait_for(streams, tasks.len())
}

/// Wait for `count` results on the bulk lane's result stream.
fn wait_for(streams: &Arc<dyn Streams>, count: usize) -> Vec<TaskResult> {
    let reader = ResultReader::new(Arc::clone(streams), "hash_results", "readers", "reader");
    let mut received = Vec::new();
    let started = Instant::now();
    while received.len() < count {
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

/// Call the fast lane with `tasks`, one after another.
fn call_fast(streams: &Arc<dyn Streams>, tasks: &[Task]) -> Vec<TaskResult> {
    let caller = FastCaller::new(Arc::clone(streams), "hash_tasks:fast", "hash");
    tasks
        .iter()
        .map(|task| caller.call(task, Duration::from_secs(10)).expect("a reply"))
        .collect()
}

/// Send `tasks` to the bulk lane in batches, reading each batch's events once its results are in.
fn bulk_in_batches(streams: &Arc<dyn Streams>, reader: &Reader, tasks: &[Task]) -> (Vec<TaskResult>, Vec<Event>) {
    let (mut results, mut events) = (Vec::new(), Vec::new());
    for chunk in tasks.chunks(batch()) {
        results.extend(send_and_wait(streams, chunk));
        events.extend(reader.read(2 * chunk.len()));
    }
    (results, events)
}

/// Call the fast lane with `tasks` in batches, reading each batch's events after its replies.
fn fast_in_batches(streams: &Arc<dyn Streams>, reader: &Reader, tasks: &[Task]) -> (Vec<TaskResult>, Vec<Event>) {
    let (mut results, mut events) = (Vec::new(), Vec::new());
    for chunk in tasks.chunks(batch()) {
        results.extend(call_fast(streams, chunk));
        events.extend(reader.read(2 * chunk.len()));
    }
    (results, events)
}

/// The tasks of an event stream: each start paired with the next finish of its lane and slot, in
/// `seq` order. Checks that a slot is never started twice before its finish, and that every start
/// has its finish and every finish its start.
fn pair(events: &[Event]) -> Vec<(Event, Event)> {
    let mut sorted = events.to_vec();
    sorted.sort_by_key(|event| event.seq);
    let mut running: BTreeMap<(u64, u64), Event> = BTreeMap::new();
    let mut tasks = Vec::new();
    for event in sorted {
        let key = (event.lane, event.slot);
        if event.finish {
            let start = running.remove(&key).expect("a finish has its start");
            tasks.push((start, event));
        } else {
            assert!(
                running.insert(key, event).is_none(),
                "slot {key:?} started again before its finish: {event:?}"
            );
        }
    }
    assert!(running.is_empty(), "starts without a finish: {running:?}");
    tasks
}

/// Pair each finish's time with a result's `processing_ms`, both sorted, and check the finish's is
/// never the later. The finish's time is taken when the handler returns, and `processing_ms` when
/// the worker writes the result, after it, so the two agree only as closely as the scheduler lets
/// them: a busy machine can put any time between. All that holds whatever it does is the order,
/// with 1 ms allowed as `processing_ms` is cut to a whole number of milliseconds.
fn assert_times_not_later(mut took_us: Vec<u64>, results: &[TaskResult]) {
    let mut processing: Vec<u64> = results
        .iter()
        .map(|result| result.processing_ms().expect("`processing_ms`"))
        .collect();
    took_us.sort_unstable();
    processing.sort_unstable();
    assert_eq!(took_us.len(), processing.len());
    for (took, processing) in took_us.iter().zip(&processing) {
        assert!(
            *took < (processing + 1) * 1_000,
            "{took} µs for {processing} ms: {took_us:?}"
        );
    }
}

/// The first hash value of a successful result.
fn first_value(result: &TaskResult) -> String {
    let object: Value = serde_json::from_str(result.get("result").expect("`result`")).expect("JSON");
    object["hashes"][0]["value"].as_str().expect("a value").to_owned()
}

#[test]
fn every_task_has_one_start_and_one_finish_numbered_without_a_gap() {
    let image = support::png(&DynamicImage::ImageRgb8(support::scene(32, 32)));
    let http = HttpServer::start(vec![("scene.png", image)]);
    let scratch = Scratch::new("socket-pairs");
    let reader = Reader::bind(&scratch.path("events.sock"));
    let (streams, server, socket) = start(fetching(config(), &http), &reader.path);

    // Bulk: texts, images by value and by URL that wait a known time, one failure...
    let png = support::base64(&support::png(&DynamicImage::ImageRgb8(support::scene(24, 24))));
    let mut bulk: Vec<Task> = (0..6)
        .map(|n| task("text_data", &format!("a bulk text {n}"), TEXT_OPTIONS))
        .collect();
    bulk.extend((0..3).map(|_| task("image_data", &png, IMAGE_OPTIONS)));
    bulk.extend((0..4).map(|n| {
        task(
            "image_url",
            &http.url(&format!("/slow/{}/scene.png", 20 + 15 * n)),
            IMAGE_OPTIONS,
        )
    }));
    bulk.push(task("text_data", "a broken one", "not json"));
    let (bulk_results, bulk_events) = bulk_in_batches(&streams, &reader, &bulk);
    // ...then fast texts, the third failing.
    let fast: Vec<Task> = (0..5)
        .map(|n| {
            let options = if n == 2 { "not json" } else { TEXT_OPTIONS };
            task("text_data", &format!("a fast text {n}"), options)
        })
        .collect();
    let (fast_results, fast_events) = fast_in_batches(&streams, &reader, &fast);
    server.stop();
    server.join().expect("the server stops");
    assert!(reader.is_empty(), "two events a task and no more");

    let all: Vec<Event> = bulk_events.iter().chain(&fast_events).copied().collect();
    let total = bulk.len() + fast.len();
    assert_eq!(all.len(), 2 * total);
    // Numbered 1, 2, 3... in the order they arrived, with no gap: nothing was dropped.
    assert_eq!(
        all.iter().map(|event| event.seq).collect::<Vec<_>>(),
        (1..=2 * total as u64).collect::<Vec<_>>()
    );
    assert_eq!((socket.sent(), socket.dropped()), (2 * total as u64, 0));
    assert!(all.windows(2).all(|pair| pair[0].t <= pair[1].t), "times in order");
    let started_at = server_started_at(&all);
    assert!(all.iter().all(|event| event.w == started_at));

    let bulk_tasks = pair(&bulk_events);
    let fast_tasks = pair(&fast_events);
    assert_eq!((bulk_tasks.len(), fast_tasks.len()), (bulk.len(), fast.len()));
    for (start, finish) in bulk_tasks.iter().chain(&fast_tasks) {
        assert!(start.seq < finish.seq && start.t <= finish.t, "{start:?} {finish:?}");
        assert_eq!((start.lane, start.kind), (finish.lane, finish.kind));
    }
    assert!(bulk_tasks.iter().all(|(start, _)| start.lane == 0 && start.slot < 4));
    assert!(fast_tasks.iter().all(|(start, _)| start.lane == 1 && start.slot < 2));
    // Kind and outcome as sent: six good texts and one broken, three inline images and four by URL.
    let outcomes = |tasks: &[(Event, Event)]| {
        let mut outcomes: Vec<(u64, u64)> = tasks
            .iter()
            .map(|(_, finish)| (finish.kind, finish.ok.expect("ok")))
            .collect();
        outcomes.sort_unstable();
        outcomes
    };
    let mut expected = vec![(1, 1); 7];
    expected.extend([(2, 0)]);
    expected.extend([(2, 1); 6]);
    assert_eq!(outcomes(&bulk_tasks), expected);
    assert_eq!(outcomes(&fast_tasks), [(2, 0), (2, 1), (2, 1), (2, 1), (2, 1)]);
    assert_eq!(
        bulk_results.iter().filter(|result| result.is_success()).count(),
        bulk.len() - 1
    );
    assert_times_not_later(
        bulk_tasks.iter().map(|(_, finish)| finish.us.expect("us")).collect(),
        &bulk_results,
    );
    assert_times_not_later(
        fast_tasks.iter().map(|(_, finish)| finish.us.expect("us")).collect(),
        &fast_results,
    );
    // The slowest image waited 65 ms, measured to the microsecond.
    assert!(bulk_tasks.iter().any(|(_, finish)| finish.us.expect("us") >= 65_000));
}

/// The `w` all events share.
fn server_started_at(events: &[Event]) -> u64 {
    let started_at = events.first().expect("an event").w;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs();
    assert!(started_at <= now && now - started_at < 3_600, "{started_at}");
    started_at
}

#[test]
fn a_task_takes_the_lowest_free_slot_and_no_two_running_tasks_share_one() {
    let image = support::png(&DynamicImage::ImageRgb8(support::scene(32, 32)));
    let http = HttpServer::start(vec![("scene.png", image)]);
    let scratch = Scratch::new("socket-slots");
    let reader = Reader::bind(&scratch.path("events.sock"));
    let (streams, server, _socket) = start(fetching(config(), &http), &reader.path);
    let producer = Producer::new(Arc::clone(&streams), "hash_tasks").unbounded();
    let gated = |gate: usize| {
        task(
            "image_url",
            &http.url(&format!("/gate/{gate}/scene.png")),
            IMAGE_OPTIONS,
        )
    };

    // Four tasks held open by their fetch: the four jobs hold slots 0 to 3...
    for gate in 0..4 {
        producer.send(&gated(gate)).expect("sent");
    }
    let starts = reader.read(4);
    assert!(starts.iter().all(|event| !event.finish && event.lane == 0));
    assert_eq!(
        starts.iter().map(|event| event.slot).collect::<BTreeSet<_>>(),
        BTreeSet::from([0, 1, 2, 3])
    );
    // ...one of them is let go, and frees its slot...
    http.open("2");
    let freed = reader.read(1)[0];
    assert!(freed.finish && freed.ok == Some(1), "{freed:?}");
    wait_for(&streams, 1);
    // ...which the next task takes.
    producer.send(&gated(4)).expect("sent");
    let next = reader.read(1)[0];
    assert!(!next.finish, "{next:?}");
    assert_eq!(next.slot, freed.slot);
    for gate in [0, 1, 3, 4] {
        http.open(&gate.to_string());
    }
    let mut events = starts;
    events.push(freed);
    events.push(next);
    events.extend(reader.read(4));
    wait_for(&streams, 4);

    // A few hundred tasks on both lanes, checked from the event stream alone: each batch a fast
    // call made while its bulk tasks run, its events read once all are answered.
    let per_batch = batch().max(2) - 1;
    let mut fast_results = Vec::new();
    for round in 0..300 / (per_batch + 1) {
        let chunk: Vec<Task> = (0..per_batch)
            .map(|n| task("text_data", &format!("text {round} {n}"), TEXT_OPTIONS))
            .collect();
        for task in &chunk {
            producer.send(task).expect("sent");
        }
        fast_results.extend(call_fast(
            &streams,
            &[task("text_data", &format!("fast text {round}"), TEXT_OPTIONS)],
        ));
        wait_for(&streams, chunk.len());
        events.extend(reader.read(2 * (chunk.len() + 1)));
    }
    server.stop();
    server.join().expect("the server stops");
    assert!(reader.is_empty());
    let tasks = pair(&events);
    assert!(tasks.len() >= 250, "{}", tasks.len());
    assert_eq!(
        tasks.iter().filter(|(start, _)| start.lane == 1).count(),
        fast_results.len()
    );
    assert!(
        tasks
            .iter()
            .all(|(start, _)| start.slot < if start.lane == 0 { 4 } else { 2 })
    );
    // The bulk lane ran tasks side by side, so more than one slot was used.
    let used: BTreeSet<u64> = tasks
        .iter()
        .filter(|(start, _)| start.lane == 0)
        .map(|(start, _)| start.slot)
        .collect();
    assert_eq!(used, BTreeSet::from([0, 1, 2, 3]));
}

/// Every datagram already queued.
fn drain(reader: &Reader) -> Vec<Event> {
    reader.socket.set_nonblocking(true).expect("non-blocking");
    let mut buffer = [0u8; 1024];
    let mut events = Vec::new();
    while let Ok(length) = reader.socket.recv(&mut buffer) {
        events.push(parse(&buffer[..length]));
    }
    reader.socket.set_nonblocking(false).expect("blocking");
    events
}

#[test]
fn datagrams_leave_in_seq_order_so_a_gap_is_always_a_drop() {
    let image = support::png(&DynamicImage::ImageRgb8(support::scene(16, 16)));
    let http = HttpServer::start(vec![("scene.png", image)]);
    let scratch = Scratch::new("socket-order");
    let reader = Reader::bind(&scratch.path("events.sock"));
    let mut config = fetching(config(), &http);
    config.worker.concurrency = 64;
    let (streams, server, socket) = start(config, &reader.path);
    // A reader that only reads, on a thread of its own, until the run is over and nothing is left.
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let receiver = {
        let socket = reader.socket.try_clone().expect("a second handle");
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .expect("a timeout");
        let done = Arc::clone(&done);
        std::thread::spawn(move || {
            let mut buffer = [0u8; 256];
            let mut received = Vec::new();
            loop {
                match socket.recv(&mut buffer) {
                    Ok(length) => received.push(buffer[..length].to_vec()),
                    Err(_) if done.load(std::sync::atomic::Ordering::SeqCst) => break received,
                    Err(_) => {}
                }
            }
        })
    };
    let producer = Producer::new(Arc::clone(&streams), "hash_tasks").unbounded();
    // Sixty-four handlers held open by one gate, let go together, so their finishes race...
    let gated = task("image_url", &http.url("/gate/all/scene.png"), IMAGE_OPTIONS);
    for _ in 0..64 {
        producer.send(&gated).expect("sent");
    }
    let started = Instant::now();
    while socket.sent() + socket.dropped() < 64 {
        assert!(started.elapsed() < Duration::from_secs(60), "the 64 starts");
        std::thread::yield_now();
    }
    http.open("all");
    wait_for(&streams, 64);
    // ...then thousands of short texts through the same 64 jobs.
    let options = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"}]}"#;
    let texts: Vec<Task> = (0..3_000)
        .map(|n| task("text_data", &format!("text {n}"), options))
        .collect();
    send_and_wait(&streams, &texts);
    server.stop();
    server.join().expect("the server stops");
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    let events: Vec<Event> = receiver
        .join()
        .expect("the reader")
        .iter()
        .map(|bytes| parse(bytes))
        .collect();

    let total = 2 * (64 + 3_000);
    let (sent, dropped) = (socket.sent(), socket.dropped());
    assert_eq!(sent + dropped, total);
    assert_eq!(events.len() as u64, sent, "every datagram sent was received");
    // Strictly rising `seq`, and each step past one an event dropped: a gap is always a drop...
    let mut missing = events.first().map_or(0, |event| event.seq - 1);
    for pair in events.windows(2) {
        assert!(
            pair[0].seq < pair[1].seq,
            "out of order: {:?} then {:?}",
            pair[0],
            pair[1]
        );
        assert!(
            pair[0].t <= pair[1].t,
            "time went back: {:?} then {:?}",
            pair[0],
            pair[1]
        );
        missing += pair[1].seq - pair[0].seq - 1;
    }
    missing += total - events.last().map_or(0, |event| event.seq);
    assert_eq!(missing, dropped, "the gaps are the drops");
    // ...so with nothing dropped, each `seq` is one more than the one before.
    if dropped == 0 {
        assert!(events.windows(2).all(|pair| pair[1].seq == pair[0].seq + 1));
    }
    // The 64 ran side by side: they held 64 different slots at once.
    let gated_slots: BTreeSet<u64> = events
        .iter()
        .filter(|event| !event.finish && event.kind == 1)
        .map(|event| event.slot)
        .collect();
    assert!(gated_slots.iter().all(|slot| *slot < 64), "{gated_slots:?}");
}

#[test]
fn a_text_is_kind_2_an_image_kind_1_and_a_distance_kind_0() {
    let image = support::png(&DynamicImage::ImageRgb8(support::scene(32, 32)));
    let http = HttpServer::start(vec![("scene.png", image.clone())]);
    let scratch = Scratch::new("socket-kinds");
    let reader = Reader::bind(&scratch.path("events.sock"));
    let (streams, server, _socket) = start(fetching(config(), &http), &reader.path);
    let (results, mut events) = bulk_in_batches(
        &streams,
        &reader,
        &[task("text_data", "some words to hash", TEXT_OPTIONS)],
    );
    let value = first_value(&results[0]);
    for (bulk_task, kind) in [
        (task("image_data", &support::base64(&image), IMAGE_OPTIONS), 1),
        (task("image_url", &http.url("/files/scene.png"), IMAGE_OPTIONS), 1),
        (distance_task(&value, &value), 0),
    ] {
        let (results, batch) = bulk_in_batches(&streams, &reader, &[bulk_task]);
        assert!(results[0].is_success(), "{:?}", results[0]);
        assert!(batch.iter().all(|event| event.kind == kind), "{batch:?}");
        events.extend(batch);
    }
    let (results, fast) = fast_in_batches(
        &streams,
        &reader,
        &[
            task("text_data", "a fast text", TEXT_OPTIONS),
            distance_task(&value, &value),
        ],
    );
    assert!(results.iter().all(TaskResult::is_success));
    server.stop();
    server.join().expect("the server stops");
    assert_eq!(events[0].kind, u64::from(KIND_TEXT));
    assert_eq!(
        pair(&fast)
            .iter()
            .map(|(start, finish)| (start.lane, start.kind, finish.kind))
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([(1, 2, 2), (1, 0, 0)])
    );
}

#[test]
fn failures_finish_with_ok_0_and_the_finishes_add_up_to_the_stats_files_counts() {
    let scratch = Scratch::new("socket-totals");
    let reader = Reader::bind(&scratch.path("events.sock"));
    let (streams, server, _socket) = start(config(), &reader.path);
    let meter = server.meter();
    let bulk = vec![
        task("text_data", "fine", TEXT_OPTIONS),
        task("text_data", "one definition fails", ONE_FAILING),
        task("text_data", "the task fails", "not json"),
        task("image_data", "not base64!", IMAGE_OPTIONS),
        task("text_data", "fine again", TEXT_OPTIONS),
    ];
    let (_, bulk_events) = bulk_in_batches(&streams, &reader, &bulk);
    let fast = vec![
        task("text_data", "fast and fine", TEXT_OPTIONS),
        task("text_data", "fast with one failing", ONE_FAILING),
        task("image_data", "AAAA", IMAGE_OPTIONS),
    ];
    let (_, fast_events) = fast_in_batches(&streams, &reader, &fast);
    server.stop();
    server.join().expect("the server stops");

    let outcomes = |events: &[Event]| {
        pair(events)
            .into_iter()
            .map(|(_, finish)| finish.ok.expect("ok"))
            .collect::<Vec<_>>()
    };
    // The order the bulk lane answered in may differ from the order sent; the counts can't.
    let mut bulk_outcomes = outcomes(&bulk_events);
    bulk_outcomes.sort_unstable();
    assert_eq!(bulk_outcomes, [0, 0, 0, 1, 1]);
    // The fast lane was called one task at a time, so its finishes come in order.
    assert_eq!(outcomes(&fast_events), [1, 0, 0]);

    let document: Value = serde_json::from_str(&stats_document(&meter.sample(), None, StatsState::Stopped, None))
        .expect("the stats document");
    for (events, lane) in [(&bulk_events, "bulk"), (&fast_events, "fast")] {
        let finishes: Vec<&Event> = events.iter().filter(|event| event.finish).collect();
        let failed = finishes.iter().filter(|event| event.ok == Some(0)).count() as u64;
        assert_eq!(document[lane]["answered"], finishes.len() as u64, "{lane}: {document}");
        assert_eq!(document[lane]["failed"], failed, "{lane}: {document}");
    }
}

#[test]
fn a_task_whose_handler_panics_still_finishes_failed_and_frees_its_slot() {
    // The handler's own panic is a unit test of the crate, as only its test build can make one:
    // here, the hold a handler takes, dropped by a panic as a handler's is.
    let scratch = Scratch::new("socket-panic");
    let reader = Reader::bind(&scratch.path("events.sock"));
    let socket = EventsSocket::new(&reader.path).expect("a short path");
    let held = socket.begin(false, KIND_TEXT);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let task = socket.begin(false, KIND_TEXT);
        assert_eq!(task.slot(), 1);
        panic!("a handler panics");
    }));
    assert!(panicked.is_err());
    let after = socket.begin(false, KIND_TEXT);
    assert_eq!(after.slot(), 1, "the panicked task's slot is free again");
    after.finish(true, Duration::from_micros(5));
    held.finish(true, Duration::from_micros(7));
    let events = reader.read(6);
    let tasks = pair(&events);
    assert_eq!(tasks.len(), 3);
    let (start, finish) = tasks
        .iter()
        .find(|(start, _)| start.seq == 2)
        .expect("the task that panicked");
    assert_eq!((start.slot, finish.slot, finish.seq), (1, 1, 3));
    assert_eq!(finish.ok, Some(0), "a panic is a failure");
    assert!(reader.is_empty());
}

/// Wait until the socket bound at `path` is closed everywhere: until a datagram sent there is refused.
///
/// Dropping a reader's socket closes this process's handle to it, but not always the socket. A child
/// process another test is starting at that moment holds a copy of every handle this process has
/// open, from its fork until it starts its program, which closes them; until then the socket stays
/// open, and a datagram sent to it is queued rather than refused. Once this process's handle is
/// closed no later child can copy it, so a refusal is final.
fn wait_until_closed(path: &Path) {
    let probe = UnixDatagram::unbound().expect("a socket");
    probe.set_nonblocking(true).expect("non-blocking");
    let started = Instant::now();
    loop {
        match probe.send_to(b"", path) {
            Err(error) if error.kind() == ErrorKind::ConnectionRefused => return,
            // Still open somewhere: queued, or its queue full...
            _ => {
                assert!(started.elapsed() < Duration::from_secs(60), "the socket is closed");
                std::thread::yield_now();
            }
        }
    }
}

#[test]
fn with_no_reader_tasks_are_answered_and_events_dropped_and_a_reader_that_binds_later_gets_the_later_ones() {
    let scratch = Scratch::new("socket-absent");
    let path = scratch.path("events.sock");
    let (streams, server, socket) = start(config(), &path);
    let first: Vec<Task> = (0..5)
        .map(|n| task("text_data", &format!("unread {n}"), TEXT_OPTIONS))
        .collect();
    let results = send_and_wait(&streams, &first);
    assert!(results.iter().all(TaskResult::is_success));
    assert!(!path.exists(), "the worker creates nothing at the path");
    assert_eq!(std::fs::read_dir(scratch.path("")).expect("listed").count(), 0);
    assert_eq!((socket.sent(), socket.dropped()), (0, 10));

    // A reader binds: the next events reach it, numbered after the ten it never saw...
    let reader = Reader::bind(&path);
    let (_, events) = bulk_in_batches(&streams, &reader, &[task("text_data", "read", TEXT_OPTIONS)]);
    assert_eq!(events.iter().map(|event| event.seq).collect::<Vec<_>>(), [11, 12]);
    // ...it goes away, leaving its socket file: dropped again...
    let reader_path = reader.path.clone();
    drop(reader.socket);
    wait_until_closed(&reader_path);
    assert!(reader_path.exists());
    let results = send_and_wait(&streams, &[task("text_data", "gone", TEXT_OPTIONS)]);
    assert!(results[0].is_success());
    assert_eq!((socket.sent(), socket.dropped()), (2, 12));
    // ...and a new socket bound at the same path receives the events after it.
    std::fs::remove_file(&reader_path).expect("removed");
    let reader = Reader::bind(&reader_path);
    let (_, events) = bulk_in_batches(&streams, &reader, &[task("text_data", "back", TEXT_OPTIONS)]);
    assert_eq!(events.iter().map(|event| event.seq).collect::<Vec<_>>(), [15, 16]);
    assert_eq!((socket.sent(), socket.dropped()), (4, 12));
    server.stop();
    server.join().expect("the server stops");
    reader.close();
}

#[test]
fn a_reader_that_never_reads_delays_no_task_and_its_events_are_counted_dropped() {
    let scratch = Scratch::new("socket-full");
    let reader = Reader::bind(&scratch.path("events.sock"));
    let mut config = config();
    config.fast = None;
    let (streams, server, socket) = start(config, &reader.path);
    let options = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"}]}"#;
    let tasks: Vec<Task> = (0..3_000)
        .map(|n| task("text_data", &format!("text {n}"), options))
        .collect();
    let started = Instant::now();
    let results = send_and_wait(&streams, &tasks);
    let took = started.elapsed();
    server.stop();
    server.join().expect("the server stops");
    assert_eq!(results.len(), 3_000);
    assert!(results.iter().all(TaskResult::is_success));
    assert!(took < Duration::from_secs(60), "{took:?}");
    let (sent, dropped) = (socket.sent(), socket.dropped());
    assert_eq!(sent + dropped, 6_000);
    assert!(dropped > 0 && sent < 6_000, "sent {sent}, dropped {dropped}");
    // What was queued is what was sent, and every datagram is whole.
    let queued = drain(&reader);
    assert_eq!(queued.len() as u64, sent);
}

#[test]
fn no_id_name_source_url_definition_or_error_reaches_a_datagram() {
    let image = support::png(&DynamicImage::ImageRgb8(support::scene(32, 32)));
    let http = HttpServer::start(vec![("zqimage.png", image)]);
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
    let scratch = Scratch::new("socket-private");
    let reader = Reader::bind(&scratch.path("zqsocket.sock"));
    let (streams, server, _socket) = start(config, &reader.path);

    let url = http.url("/files/zqimage.png?zqquery=zqsecret");
    let missing = http.url("/missing?zqmissing=zqsecret2");
    let task = |field: &str, value: &str, options: &str| {
        Task::builder("zqapp", "zqmodeltype", "zqmodelid")
            .reply_to(legit_streams::reply_to("zqapp", "zqkind"))
            .field("id", "zqtaskid")
            .field(field, value)
            .field("options", options)
            .build()
            .expect("a valid task")
    };
    let image_options = r#"{"format":1,"definitions":[{"id":"pdq-v1"},{"id":"perceptual-v1"}]}"#;
    let mut tasks = vec![
        task("image_url", &url, image_options),
        task("image_url", &missing, image_options),
        task("image_url", "http://zqblocked.example/zqpath.png", image_options),
        task("text_data", "zqtextpayload of some words", TEXT_OPTIONS),
        task("text_data", "zqtextpayload again", ONE_FAILING),
        task("text_data", "zqtextpayload", "{zqbadjson"),
        task(
            "text_data",
            "zqtextpayload unknown",
            r#"{"format":1,"definitions":[{"id":"zqdefinition-v1"}]}"#,
        ),
    ];
    tasks.push(
        Task::builder("zqapp", "zqmodeltype", "zqmodelid")
            .reply_to(legit_streams::reply_to("zqapp", "zqkind"))
            .model_name("zqmodelname")
            .field("text_data", "zqtextpayload")
            .field("options", TEXT_OPTIONS)
            .build()
            .expect("a valid task"),
    );
    let producer = Producer::new(Arc::clone(&streams), "zqprefix:zqkind_tasks").unbounded();
    let results_reader = ResultReader::new(Arc::clone(&streams), "results:zqapp:zqkind", "readers", "reader");
    let mut results = Vec::new();
    let mut texts = Vec::new();
    let mut buffer = [0u8; 1024];
    for chunk in tasks.chunks(batch()) {
        for task in chunk {
            producer.send(task).expect("sent");
        }
        let started = Instant::now();
        let mut received = 0;
        while received < chunk.len() {
            assert!(started.elapsed() < Duration::from_secs(60), "timed out");
            for entry in results_reader.read(100, Some(Duration::from_millis(50))).expect("read") {
                results.push(entry.result.expect("a valid result"));
                received += 1;
            }
        }
        for _ in 0..2 * chunk.len() {
            let length = reader.socket.recv(&mut buffer).expect("a datagram");
            texts.push(String::from_utf8(buffer[..length].to_vec()).expect("UTF-8"));
        }
    }
    let fast = FastCaller::new(Arc::clone(&streams), "zqprefix:zqkind_tasks:fast", "zqkind");
    let fast_result = fast
        .call(
            &task("text_data", "zqfastpayload", "{zqfastbadjson"),
            Duration::from_secs(10),
        )
        .expect("a reply");
    for _ in 0..2 {
        let length = reader.socket.recv(&mut buffer).expect("a datagram");
        texts.push(String::from_utf8(buffer[..length].to_vec()).expect("UTF-8"));
    }
    server.stop();
    server.join().expect("the server stops");
    assert!(
        results.iter().any(|result| !result.is_success()),
        "errors were answered"
    );
    assert!(results.iter().any(TaskResult::is_success), "hashes were computed");

    let mut forbidden: Vec<String> = [
        "zq",
        "127.0.0.1",
        "http",
        "missing",
        "not_found",
        "unsupported_model",
        "pdq",
        "simhash",
        "minhash",
        "perceptual",
        "legit",
        "app",
        "sock",
    ]
    .iter()
    .map(|text| (*text).to_owned())
    .collect();
    forbidden.push(format!("{}", http.port));
    forbidden.push(format!("{}", std::process::id()));
    for result in results.iter().chain([&fast_result]) {
        forbidden.push(result.task_id().to_owned());
        for text in [result.error(), result.error_type()].into_iter().flatten() {
            forbidden.push(text.to_owned());
        }
    }
    assert_eq!(texts.len(), 2 * (tasks.len() + 1));
    for text in &texts {
        parse(text.as_bytes());
        for needle in &forbidden {
            // A number may equal a port or a process id by chance; only a string form is a name...
            if needle.bytes().all(|byte| byte.is_ascii_digit()) {
                assert!(!text.contains(&format!("\"{needle}")), "`{needle}` in {text}");
            } else {
                assert!(!text.contains(needle.as_str()), "`{needle}` in {text}");
            }
        }
        // Not a string anywhere: only the fixed keys are quoted.
        assert_eq!(text.matches('"').count(), 2 * text.matches(':').count(), "{text}");
    }
}

#[test]
fn without_a_socket_the_server_opens_none() {
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let server = Server::start(config(), Arc::clone(&streams), None).expect("the server starts");
    assert!(
        server.events_socket().is_none(),
        "no sender, so the task path sends nothing"
    );
    send_and_wait(&streams, &[task("text_data", "a text", TEXT_OPTIONS)]);
    assert!(server.events_socket().is_none());
    server.stop();
    server.join().expect("the server stops");
    let events = Server::start_with_events(config(), Arc::new(MemoryStreams::new()), None, 10).expect("starts");
    assert!(events.events_socket().is_none());
    events.stop();
    events.join().expect("the server stops");
    // A socket, with or without the events file: the bounds of `events_max` hold as without one.
    for max in [0, 100_001] {
        let socket = EventsSocket::new(std::env::temp_dir().join("x.sock")).expect("a short path");
        let refused =
            Server::start_with_events_socket(config(), Arc::new(MemoryStreams::new()), None, Some(max), socket);
        assert!(
            matches!(refused, Err(legit_streams::Error::InvalidConfig(_))),
            "{max}: {refused:?}"
        );
    }
    let socket = EventsSocket::new(std::env::temp_dir().join("x.sock")).expect("a short path");
    let both = Server::start_with_events_socket(config(), Arc::new(MemoryStreams::new()), None, Some(10), socket)
        .expect("starts");
    assert!(both.events().is_some() && both.events_socket().is_some());
    both.stop();
    both.join().expect("the server stops");
}

/// Run `serve` with `args` after `--redis` on a port nothing listens on, which `serve` doesn't
/// reach before it has checked its flags.
fn serve(args: &[&str]) -> std::process::Output {
    let mut all = vec!["serve", "--redis", "redis://127.0.0.1:1"];
    all.extend_from_slice(args);
    support::run(&all, b"")
}

#[test]
fn the_flags_mistakes_are_refused_before_anything_runs() {
    let scratch = Scratch::new("socket-usage");
    let path = |name: &str| scratch.path(name).to_str().expect("a UTF-8 path").to_owned();
    let (socket, stats, events) = (path("events.sock"), path("stats.json"), path("events.json"));
    let (stats_tmp, events_tmp) = (format!("{stats}.tmp"), format!("{events}.tmp"));
    let same = format!("{}/./stats.json", scratch.path("").display());
    let long = format!("{}/{}.sock", scratch.path("").display(), "s".repeat(120));
    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec!["--events-socket", &stats, "--stats-file", &stats], "same path"),
        (vec!["--events-socket", &same, "--stats-file", &stats], "same path"),
        (vec!["--events-socket", &events, "--events-file", &events], "same path"),
        (
            vec!["--events-socket", &stats_tmp, "--stats-file", &stats],
            "temporary file `--stats-file`",
        ),
        (
            vec!["--events-socket", &events_tmp, "--events-file", &events],
            "temporary file `--events-file`",
        ),
        (vec!["--events-socket", &long], "more than a Unix socket address holds"),
        (vec!["--events-socket", ""], "names no socket"),
        (vec!["--events-socket"], "--events-socket"),
    ];
    for (args, says) in &cases {
        let run = serve(args);
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(2), "{args:?}: {stderr}");
        assert!(stderr.contains(says), "{args:?}: {stderr}");
        assert!(stderr.contains("legit-hasher help"), "{args:?}: {stderr}");
        assert!(
            !stderr.contains("Hashing worker"),
            "nothing started: {args:?}: {stderr}"
        );
    }
    assert_eq!(std::fs::read_dir(scratch.path("")).expect("listed").count(), 0);

    // With the other two files the worker starts, and stops as Redis can't be reached; it never
    // creates the socket, and its heartbeat counts what it sent and dropped.
    let run = serve(&[
        "--events-socket",
        &socket,
        "--stats-file",
        &stats,
        "--events-file",
        &events,
    ]);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("Hashing worker started"), "{stderr}");
    assert!(!Path::new(&socket).exists(), "{stderr}");
    let heartbeat = stderr
        .lines()
        .find(|line| line.contains("Heartbeat"))
        .expect("a heartbeat line");
    assert!(heartbeat.contains(r#""events_sent":0"#), "{heartbeat}");
    assert!(heartbeat.contains(r#""events_dropped":0"#), "{heartbeat}");
    // Without the flag, the heartbeat has neither count.
    let run = serve(&[]);
    let stderr = String::from_utf8_lossy(&run.stderr);
    let heartbeat = stderr
        .lines()
        .find(|line| line.contains("Heartbeat"))
        .expect("a heartbeat line");
    assert!(!heartbeat.contains("events_"), "{heartbeat}");
}

#[test]
fn the_help_names_the_flag() {
    let run = support::run(&["help"], b"");
    let help = String::from_utf8_lossy(&run.stdout);
    assert!(help.contains("--events-socket PATH"), "{help}");
}
