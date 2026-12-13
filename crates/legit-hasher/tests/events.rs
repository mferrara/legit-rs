//! `serve --events-file`: the documents a worker driven by the in-memory double writes, each task's
//! four numbers against its result, what is dropped and why, how the file is replaced, what never
//! reaches it, and the flags. The writer is driven by [`EventsFile::write`], the call the `serve`
//! command makes every interval, so no test waits for one.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use image::DynamicImage;
use legit_hasher::serve::{
    Events, EventsDocument, EventsFile, FetchPolicy, ServeConfig, Server, StatsState, events_document,
};
use legit_streams::{FastCaller, MemoryStreams, Producer, ResultReader, Streams, Task, TaskResult};
use serde_json::Value;

use crate::support::{self, Scratch, http::HttpServer};

/// Two text definitions that both succeed on any text.
const TEXT_OPTIONS: &str = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"},{"id":"minhash-v1","shingle":5,"band_keys":16}]}"#;

/// The same with `minhash-v1` given a band count that doesn't divide its values: it fails alone.
const ONE_FAILING: &str = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"},{"id":"minhash-v1","shingle":5,"band_keys":7}]}"#;

/// Every field of the document, in order.
const FIELDS: [&str; 11] = [
    "format",
    "program",
    "version",
    "state",
    "started_at",
    "seq",
    "from_ms",
    "at_ms",
    "count",
    "dropped",
    "records",
];

/// A server's settings for these tests: short waits, four bulk jobs, no URL fetched.
fn config() -> ServeConfig {
    let mut config = ServeConfig::new("events-worker", 1);
    config.worker.concurrency = 4;
    config.worker.read_block = Duration::from_millis(50);
    config.worker.shutdown_grace = Duration::from_secs(1);
    if let Some(fast) = config.fast.as_mut() {
        fast.read_block = Duration::from_millis(50);
    }
    config
}

fn start(config: ServeConfig, max: usize) -> (Arc<dyn Streams>, Server, Events) {
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let server = Server::start_with_events(config, Arc::clone(&streams), None, max).expect("the server starts");
    let events = server.events().expect("the server records events");
    (streams, server, events)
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

/// Call the fast lane with `tasks`, one after another.
fn call_fast(streams: &Arc<dyn Streams>, tasks: &[Task]) -> Vec<TaskResult> {
    let caller = FastCaller::new(Arc::clone(streams), "hash_tasks:fast", "hash");
    tasks
        .iter()
        .map(|task| caller.call(task, Duration::from_secs(10)).expect("a reply"))
        .collect()
}

fn read_document(path: &Path) -> Value {
    let bytes = std::fs::read(path).expect("the file is read");
    assert!(bytes.ends_with(b"}\n"), "one line and a newline");
    assert_eq!(bytes.iter().filter(|byte| **byte == b'\n').count(), 1);
    serde_json::from_slice(&bytes).expect("the file is JSON")
}

/// A written document's records, as numbers.
fn records(document: &EventsDocument) -> &[[u64; 4]] {
    &document.records
}

/// The names in a directory.
fn listing(directory: &Path) -> BTreeSet<String> {
    std::fs::read_dir(directory)
        .expect("the directory is listed")
        .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
        .collect()
}

#[test]
fn tasks_answered_before_the_first_document_go_in_the_second() {
    let (streams, server, events) = start(config(), 100);
    let tasks: Vec<Task> = (0..3).map(|n| text_task(&format!("early {n}"), TEXT_OPTIONS)).collect();
    send_and_wait(&streams, "hash_tasks", "hash_results", &tasks);
    let scratch = Scratch::new("events-early");
    let mut file = EventsFile::new(scratch.path("events.json")).expect("the directory exists");
    let first = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("a first document");
    assert_eq!((first.seq, first.records.len(), first.dropped), (1, 0, 0), "{first:?}");
    assert_eq!(read_document(file.path())["count"], 0);
    let second = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("the tasks answered before the first");
    assert_eq!(
        (second.seq, second.records.len(), second.dropped),
        (2, 3, 0),
        "{second:?}"
    );
    assert!(
        second
            .records
            .iter()
            .all(|row| row[0] == 0 && row[1] == 0 && row[2] == 1),
        "{second:?}"
    );
    server.stop();
    server.join().expect("the server stops");
}

#[test]
fn the_first_document_is_numbered_1_and_empty_and_the_last_says_stopped() {
    let (_streams, server, events) = start(config(), 100);
    let scratch = Scratch::new("events-first");
    let path = scratch.path("events.json");
    let mut file = EventsFile::new(&path).expect("the directory exists");
    assert_eq!(file.path(), path);
    let first = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("a first document");
    let text = std::fs::read_to_string(&path).expect("read");
    assert_eq!(
        text,
        format!("{}\n", events_document(&first)),
        "the file is the function's document"
    );
    let document = read_document(&path);
    let keys: Vec<&str> = document
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        BTreeSet::from_iter(keys),
        BTreeSet::from(FIELDS),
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
    assert_eq!(document["seq"], 1);
    assert_eq!(document["count"], 0);
    assert_eq!(document["dropped"], 0);
    assert_eq!(document["records"], serde_json::json!([]));
    assert_eq!(
        document["started_at"],
        server.meter().sample().started_at,
        "the stats file's"
    );
    let (from_ms, at_ms) = (
        document["from_ms"].as_u64().expect("`from_ms`"),
        document["at_ms"].as_u64().expect("`at_ms`"),
    );
    assert_eq!(
        from_ms / 1_000,
        events.started_at(),
        "the first starts when the worker did"
    );
    assert!(at_ms >= from_ms && at_ms - from_ms < 60_000, "{from_ms} {at_ms}");

    server.stop();
    server.join().expect("the server stops");
    let last = file
        .write(&events, StatsState::Stopped)
        .expect("written")
        .expect("a last document, even with nothing in it");
    let document = read_document(&path);
    assert_eq!(document["state"], "stopped");
    assert_eq!(document["seq"], 2);
    assert_eq!(document["from_ms"], at_ms, "from the previous document's end");
    assert!(last.records.is_empty());
}

/// Pair each record's time with a result's `processing_ms`, both sorted, and check the record's is
/// never the later. The record's time is taken when the handler returns, and `processing_ms` when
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

#[test]
fn each_task_is_its_lane_its_outcome_and_its_time_in_the_order_answered() {
    let image = support::png(&DynamicImage::ImageRgb8(support::scene(32, 32)));
    let http = HttpServer::start(vec![("scene.png", image)]);
    let mut config = config();
    config.worker.concurrency = 8;
    let mut policy = FetchPolicy::new()
        .allow_host(&format!("127.0.0.1:{}", http.port))
        .and_then(|policy| policy.allow_range("127.0.0.0/8"))
        .expect("a valid policy");
    policy.allow_http = true;
    config.fetch = policy;
    let (streams, server, events) = start(config, 1_000);
    let scratch = Scratch::new("events-records");
    let mut file = EventsFile::new(scratch.path("events.json")).expect("the directory exists");
    let first = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("first");

    // Twelve bulk tasks that wait a known time for their image, from 30 ms to 140 ms...
    let bulk: Vec<Task> = (0..12)
        .map(|n| {
            Task::builder("app", "post", "1")
                .field("image_url", http.url(&format!("/slow/{}/scene.png", 30 + 10 * n)))
                .field("options", r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#)
                .build()
                .expect("a valid task")
        })
        .collect();
    let bulk_results = send_and_wait(&streams, "hash_tasks", "hash_results", &bulk);
    assert!(bulk_results.iter().all(TaskResult::is_success));
    // ...then five fast texts, the fourth failing as a whole.
    let fast: Vec<Task> = (0..5)
        .map(|n| {
            let options = if n == 3 { "not json" } else { TEXT_OPTIONS };
            Task::builder("app", "query", "0")
                .field("text_data", format!("a fast text {n}"))
                .field("options", options)
                .build()
                .expect("a valid task")
        })
        .collect();
    let fast_results = call_fast(&streams, &fast);
    assert_eq!(
        fast_results.iter().map(TaskResult::is_success).collect::<Vec<_>>(),
        [true, true, true, false, true]
    );

    let document = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("tasks were answered");
    server.stop();
    server.join().expect("the server stops");
    let rows = records(&document);
    assert_eq!(rows.len(), 17);
    assert_eq!(read_document(file.path())["count"], 17);
    assert_eq!(document.dropped, 0);
    assert_eq!(document.from_ms, first.at_ms);
    let length = document.at_ms - document.from_ms;
    assert!(rows.windows(2).all(|pair| pair[0][0] <= pair[1][0]), "{rows:?}");
    assert!(rows.iter().all(|row| row[0] <= length), "{rows:?} within {length} ms");
    // The bulk tasks were all answered before the first fast one was sent...
    assert!(rows[..12].iter().all(|row| row[1] == 0 && row[2] == 1), "{rows:?}");
    assert_eq!(
        rows[12..].iter().map(|row| (row[1], row[2])).collect::<Vec<_>>(),
        [(1, 1), (1, 1), (1, 1), (1, 0), (1, 1)]
    );
    assert_times_not_later(rows[..12].iter().map(|row| row[3]).collect(), &bulk_results);
    assert_times_not_later(rows[12..].iter().map(|row| row[3]).collect(), &fast_results);
    // A time is measured to the microsecond, and the slowest task waited 140 ms for its image.
    assert!(rows[..12].iter().any(|row| row[3] >= 140_000), "{rows:?}");
}

#[test]
fn failures_are_outcome_0_and_the_documents_add_up_to_the_stats_files_counts() {
    let (streams, server, events) = start(config(), 1_000);
    let meter = server.meter();
    let scratch = Scratch::new("events-totals");
    let mut file = EventsFile::new(scratch.path("events.json")).expect("the directory exists");
    let mut documents = vec![
        file.write(&events, StatsState::Running)
            .expect("written")
            .expect("first"),
    ];

    // One task fails as a whole, one has a failed definition, two succeed...
    let tasks = [
        text_task("text one", TEXT_OPTIONS),
        text_task("no options", "not json"),
        text_task("one definition fails", ONE_FAILING),
        text_task("text two", TEXT_OPTIONS),
    ];
    let results = send_and_wait(&streams, "hash_tasks", "hash_results", &tasks);
    assert_eq!(results.iter().filter(|result| !result.is_success()).count(), 1);
    documents.extend(file.write(&events, StatsState::Running).expect("written"));
    let outcomes: BTreeSet<(u64, u64)> = documents[1].records.iter().map(|row| (row[1], row[2])).collect();
    assert_eq!(outcomes, BTreeSet::from([(0, 0), (0, 1)]));
    assert_eq!(
        documents[1].records.iter().filter(|row| row[2] == 0).count(),
        2,
        "both failures"
    );

    // ...and more on both lanes, over two more documents and the last.
    send_and_wait(
        &streams,
        "hash_tasks",
        "hash_results",
        &[text_task("text three", ONE_FAILING)],
    );
    call_fast(
        &streams,
        &[text_task("fast one", TEXT_OPTIONS), text_task("fast two", "{")],
    );
    documents.extend(file.write(&events, StatsState::Running).expect("written"));
    call_fast(&streams, &[text_task("fast three", TEXT_OPTIONS)]);
    server.stop();
    server.join().expect("the server stops");
    documents.extend(file.write(&events, StatsState::Stopped).expect("written"));
    assert_eq!(documents.len(), 4);

    let mut counts = [0; 4];
    for row in documents.iter().flat_map(|document| &document.records) {
        let lane = 2 * usize::try_from(row[1]).expect("a lane");
        counts[lane] += 1;
        counts[lane + 1] += 1 - row[2];
    }
    let stats = meter.sample().stats;
    assert_eq!(
        counts,
        [stats.done, stats.failed, stats.fast_done, stats.fast_failed],
        "the stats file's `answered` and `failed` on each lane"
    );
    assert_eq!(counts, [5, 3, 3, 1]);
}

#[test]
fn an_interval_with_no_answered_task_writes_nothing_and_takes_no_number() {
    let (streams, server, events) = start(config(), 100);
    let scratch = Scratch::new("events-quiet");
    let path = scratch.path("events.json");
    let mut file = EventsFile::new(&path).expect("the directory exists");
    file.write(&events, StatsState::Running)
        .expect("written")
        .expect("first");
    let first = std::fs::read(&path).expect("read");
    for _ in 0..3 {
        assert_eq!(
            file.write(&events, StatsState::Running).expect("nothing to write"),
            None
        );
        assert_eq!(std::fs::read(&path).expect("read"), first, "the file is left as it was");
    }
    send_and_wait(
        &streams,
        "hash_tasks",
        "hash_results",
        &[text_task("one", TEXT_OPTIONS)],
    );
    let second = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("a task was answered");
    assert_eq!((second.seq, second.records.len()), (2, 1));
    assert_eq!(
        file.write(&events, StatsState::Running).expect("nothing to write"),
        None
    );
    send_and_wait(
        &streams,
        "hash_tasks",
        "hash_results",
        &[text_task("two", TEXT_OPTIONS)],
    );
    let third = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("a task was answered");
    assert_eq!((third.seq, third.records.len()), (3, 1));
    assert_eq!(
        third.from_ms, second.at_ms,
        "the interval runs from the last document written"
    );
    server.stop();
    server.join().expect("the server stops");
}

#[test]
fn past_events_max_a_task_is_counted_in_dropped_and_not_kept() {
    let (streams, server, events) = start(config(), 5);
    assert_eq!(events.max(), 5);
    let scratch = Scratch::new("events-max");
    let mut file = EventsFile::new(scratch.path("events.json")).expect("the directory exists");
    file.write(&events, StatsState::Running)
        .expect("written")
        .expect("first");
    let tasks: Vec<Task> = (0..12).map(|n| text_task(&format!("text {n}"), TEXT_OPTIONS)).collect();
    send_and_wait(&streams, "hash_tasks", "hash_results", &tasks);
    let document = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("tasks were answered");
    assert_eq!((document.records.len(), document.dropped), (5, 7));
    let written = read_document(file.path());
    assert_eq!((&written["count"], &written["dropped"]), (&5.into(), &7.into()));
    // The next interval starts again from nothing.
    send_and_wait(&streams, "hash_tasks", "hash_results", &tasks[..2]);
    let next = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("tasks were answered");
    assert_eq!((next.records.len(), next.dropped), (2, 0));
    server.stop();
    server.join().expect("the server stops");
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
fn a_failed_write_writes_nothing_leaves_no_temporary_file_and_drops_its_records() {
    let _ = crate::serve::logs();
    let (streams, server, events) = start(config(), 100);
    let scratch = Scratch::new("events-failure");
    let path = scratch.path("events.json");
    let mut file = EventsFile::new(&path).expect("the directory exists");
    let first = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("first");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).expect("metadata").permissions().mode();
        assert_eq!(mode & 0o777, 0o644);
    }

    // A directory where the file goes makes the rename fail, three intervals running...
    std::fs::remove_file(&path).expect("removed");
    std::fs::create_dir(&path).expect("a directory in the way");
    for n in 0..3 {
        send_and_wait(
            &streams,
            "hash_tasks",
            "hash_results",
            &[text_task(&format!("lost {n}"), TEXT_OPTIONS)],
        );
        assert!(file.write(&events, StatsState::Running).is_err());
        assert_eq!(
            listing(scratch.path("").as_path()),
            BTreeSet::from(["events.json".to_owned()])
        );
        assert!(path.is_dir(), "no document was written");
    }
    let failures = log_lines_with(&path.display().to_string());
    assert_eq!(
        failures.len(),
        1,
        "logged once while its kind stays the same: {failures:?}"
    );
    assert!(failures[0].contains("\"level\":\"WARN\""), "{failures:?}");

    // ...and the next document, once the way is clear, counts their records as dropped.
    std::fs::remove_dir(&path).expect("removed");
    send_and_wait(
        &streams,
        "hash_tasks",
        "hash_results",
        &[text_task("kept", TEXT_OPTIONS)],
    );
    let next = file
        .write(&events, StatsState::Running)
        .expect("written")
        .expect("a task was answered");
    assert_eq!(next.seq, 2, "a failed write takes no number");
    assert_eq!((next.records.len(), next.dropped), (1, 3));
    assert_eq!(next.from_ms, first.at_ms, "from the last document written");
    assert!(next.records[0][0] <= next.at_ms - next.from_ms);
    assert_eq!(read_document(&path)["dropped"], 3);
    let after = file
        .write(&events, StatsState::Stopped)
        .expect("written")
        .expect("the last");
    assert_eq!(after.dropped, 0, "counted once");
    server.stop();
    server.join().expect("the server stops");
}

#[test]
fn a_reader_never_sees_anything_but_a_whole_document() {
    let (streams, server, events) = start(config(), 100);
    let scratch = Scratch::new("events-readers");
    let path = scratch.path("events.json");
    let mut file = EventsFile::new(&path).expect("the directory exists");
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
        let producer = Producer::new(Arc::clone(&streams), "hash_tasks").unbounded();
        for n in 0..1_000 {
            // A task now and then, so the document's length changes from one write to the next...
            if n % 100 == 0 {
                producer.send(&text_task("a text", TEXT_OPTIONS)).expect("sent");
            }
            // ...and a last document always written, as the stop's is.
            file.write(&events, StatsState::Stopped).expect("written");
        }
        done.store(true, Ordering::SeqCst);
        reader.join().expect("the reader never saw part of a document")
    });
    assert!(reads > 0);
    assert_eq!(read_document(&path)["seq"], 1_000);
    assert_eq!(
        listing(scratch.path("").as_path()),
        BTreeSet::from(["events.json".to_owned()])
    );
    server.stop();
    server.join().expect("the server stops");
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
fn no_id_name_source_url_definition_or_error_reaches_the_file() {
    let image = support::png(&DynamicImage::ImageRgb8(support::scene(32, 32)));
    let http = HttpServer::start(vec![("zqimage.png", image)]);
    // Distinctive values for everything a worker is configured with: the kind, which names the
    // streams and the group, a key prefix on the streams, the consumer, the allowlist...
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
    let (streams, server, events) = start(config, 1_000);
    let scratch = Scratch::new("events-private");
    let path = scratch.path("events.json");
    let mut file = EventsFile::new(&path).expect("the directory exists");
    let mut texts = Vec::new();
    file.write(&events, StatsState::Running).expect("written");
    texts.push(std::fs::read_to_string(&path).expect("read"));

    // ...and the task ids, the model fields, URLs with a query, an address, sources, a definition
    // id the runner doesn't offer, and errors.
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
    let results = send_and_wait(&streams, "zqprefix:zqkind_tasks", "results:zqapp:zqkind", &tasks);
    let fast = FastCaller::new(Arc::clone(&streams), "zqprefix:zqkind_tasks:fast", "zqkind");
    let fast_result = fast
        .call(
            &task("text_data", "zqfastpayload", "{zqfastbadjson"),
            Duration::from_secs(10),
        )
        .expect("a reply");
    file.write(&events, StatsState::Running).expect("written");
    texts.push(std::fs::read_to_string(&path).expect("read"));
    server.stop();
    server.join().expect("the server stops");
    file.write(&events, StatsState::Stopped).expect("written");
    texts.push(std::fs::read_to_string(&path).expect("read"));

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
    assert!(
        results.iter().any(|result| !result.is_success()),
        "errors were answered"
    );
    assert!(results.iter().any(TaskResult::is_success), "hashes were computed");

    let allowed = BTreeSet::from_iter(
        ["legit-hasher", env!("CARGO_PKG_VERSION"), "running", "stopped"]
            .into_iter()
            .chain(FIELDS),
    );
    for text in &texts {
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
        for row in document["records"].as_array().expect("records") {
            let row = row.as_array().expect("a record");
            assert_eq!(row.len(), 4, "{text}");
            assert!(row.iter().all(Value::is_u64), "{text}");
        }
    }
    let answered: usize = texts
        .iter()
        .map(|text| {
            serde_json::from_str::<Value>(text).expect("JSON")["count"]
                .as_u64()
                .expect("count") as usize
        })
        .sum();
    assert_eq!(answered, tasks.len() + 1, "every task was recorded");
}

#[test]
fn without_events_the_server_keeps_no_buffer() {
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let server = Server::start(config(), Arc::clone(&streams), None).expect("the server starts");
    assert!(server.events().is_none(), "no buffer, so the task path records nothing");
    send_and_wait(
        &streams,
        "hash_tasks",
        "hash_results",
        &[text_task("a text", TEXT_OPTIONS)],
    );
    assert!(server.events().is_none());
    server.stop();
    server.join().expect("the server stops");
    for max in [0, 100_001] {
        let refused = Server::start_with_events(config(), Arc::new(MemoryStreams::new()), None, max);
        assert!(
            matches!(refused, Err(legit_streams::Error::InvalidConfig(_))),
            "{max}: {refused:?}"
        );
    }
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
    let scratch = Scratch::new("events-usage");
    let events = scratch.path("events.json");
    let events = events.to_str().expect("a UTF-8 path");
    let stats = scratch.path("stats.json");
    let stats = stats.to_str().expect("a UTF-8 path");
    let same = format!("{}/./events.json", scratch.path("").display());
    let (stats_tmp, events_tmp) = (format!("{stats}.tmp"), format!("{events}.tmp"));
    let directory = scratch.path("");
    let directory = directory.to_str().expect("a UTF-8 path");
    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec!["--events-interval", "2"], "--events-file"),
        (vec!["--events-max", "10"], "--events-file"),
        (
            vec!["--events-file", events, "--events-interval", "0.1"],
            "--events-interval",
        ),
        (
            vec!["--events-file", events, "--events-interval", "60.5"],
            "--events-interval",
        ),
        (
            vec!["--events-file", events, "--events-interval", "NaN"],
            "--events-interval",
        ),
        (
            vec!["--events-file", events, "--events-interval", "soon"],
            "--events-interval",
        ),
        (vec!["--events-file", events, "--events-max", "0"], "--events-max"),
        (vec!["--events-file", events, "--events-max", "100001"], "--events-max"),
        (vec!["--events-file", "/no/such/directory/events.json"], "--events-file"),
        (vec!["--events-file", directory], "--events-file"),
        (vec!["--events-file", events, "--stats-file", events], "same file"),
        (vec!["--events-file", events, "--stats-file", &same], "same file"),
        // Either file named as the temporary file the other is written through...
        (
            vec!["--events-file", &stats_tmp, "--stats-file", stats],
            "temporary file `--stats-file`",
        ),
        (
            vec!["--events-file", events, "--stats-file", &events_tmp],
            "temporary file `--events-file`",
        ),
        (vec!["--events-file"], "--events-file"),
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
    assert_eq!(
        listing(scratch.path("").as_path()),
        BTreeSet::new(),
        "nothing was written"
    );
    // The bounds themselves are taken: the worker starts, and stops as Redis can't be reached.
    let run = serve(&[
        "--events-file",
        events,
        "--stats-file",
        stats,
        "--events-interval",
        "0.2",
        "--events-max",
        "100000",
    ]);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(2), "{stderr}");
    assert!(stderr.contains("Hashing worker started"), "{stderr}");
    assert!(stderr.contains(r#""kind":"hash""#), "{stderr}");
    // The kind logged is the one configured...
    let run = serve(&["--kind", "thumbs"]);
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(stderr.contains(r#""kind":"thumbs""#), "{stderr}");
    // The writer's first document and its last, after the workers stopped...
    let document = read_document(Path::new(events));
    assert_eq!(document["state"], "stopped", "{document}");
    assert_eq!(document["seq"], 2, "{document}");
    assert_eq!(document["count"], 0, "{document}");
    assert_eq!(read_document(Path::new(stats))["state"], "stopped");
}

#[test]
fn the_help_names_the_three_flags() {
    let run = support::run(&["help"], b"");
    let help = String::from_utf8_lossy(&run.stdout);
    for flag in ["--events-file PATH", "--events-interval S", "--events-max N"] {
        assert!(help.contains(flag), "{flag}: {help}");
    }
}
