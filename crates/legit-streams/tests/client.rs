//! The producer's depth check and the result reader: read, acknowledge, reclaim.

use std::time::Duration;

use legit_streams::{
    Clock, EntryId, Error, FastCaller, FastWorker, FastWorkerConfig, MemoryStreams, Producer, Reply, ResultReader,
    Streams, Task, TaskResult, Worker, WorkerConfig,
};

use crate::support::{self, START_MS};

fn task(n: u32) -> Task {
    Task::builder("app", "post", n.to_string())
        .field("text_data", "x")
        .build()
        .expect("a valid task")
}

fn add_result(streams: &MemoryStreams, stream: &str, result: &TaskResult) {
    streams.xadd(stream, &support::bytes(result.fields())).expect("xadd");
}

#[test]
fn the_producer_stops_at_the_target_depth() {
    let streams = MemoryStreams::new();
    let producer = Producer::new(streams.clone(), "tasks").target_depth(3);
    for n in 0..3 {
        producer.send(&task(n)).expect("room in the stream");
    }
    assert_eq!(
        producer.send(&task(3)),
        Err(Error::StreamFull {
            stream: "tasks".to_owned(),
            depth: 3,
            target_depth: 3
        })
    );
    assert_eq!(producer.depth(), Ok(3));

    // A worker that acknowledges and deletes a task makes room...
    let first = streams.entries("tasks")[0].id;
    streams.xdel("tasks", &[first]).expect("xdel");
    assert!(producer.send(&task(3)).is_ok());
}

#[test]
fn the_default_target_depth_is_300() {
    let producer = Producer::new(MemoryStreams::new(), "tasks");
    for n in 0..300 {
        producer.send(&task(n)).expect("room");
    }
    assert!(matches!(
        producer.send(&task(300)),
        Err(Error::StreamFull { target_depth: 300, .. })
    ));
    assert!(producer.unbounded().send(&task(300)).is_ok());
}

#[test]
fn the_producer_writes_the_tasks_fields_in_order() {
    let streams = MemoryStreams::new();
    let sent = task(1);
    let id = Producer::new(streams.clone(), "tasks").send(&sent).expect("sent");
    let entry = &streams.entries("tasks")[0];
    assert_eq!(entry.id, id);
    assert_eq!(Task::from_entry(entry), Ok(sent));
}

#[test]
fn the_reader_reads_acknowledges_and_deletes() {
    let streams = MemoryStreams::new();
    let reader = ResultReader::new(streams.clone(), "results:app:text", "app", "app-1");
    // The group is created on the first read, even before any result exists...
    assert!(reader.read(10, None).expect("read").is_empty());
    add_result(
        &streams,
        "results:app:text",
        &TaskResult::success("app_1").build().expect("result"),
    );
    add_result(
        &streams,
        "results:app:text",
        &TaskResult::failure("app_2", "failed").build().expect("result"),
    );

    let received = reader.read(10, None).expect("read");
    assert_eq!(received.len(), 2);
    assert_eq!(received[0].result.as_ref().map(TaskResult::task_id), Ok("app_1"));
    assert_eq!(received[1].result.as_ref().map(TaskResult::is_success), Ok(false));
    assert!(
        reader.read(10, None).expect("read").is_empty(),
        "each result is read once"
    );

    reader.ack(&[received[0].id]).expect("ack");
    assert_eq!(streams.xlen("results:app:text"), Ok(1));
    assert_eq!(
        streams.pending("results:app:text", "app").len(),
        1,
        "the other stays pending until acknowledged"
    );
}

#[test]
fn the_reader_reports_an_entry_that_isnt_a_result_and_removes_it() {
    let streams = MemoryStreams::new();
    let reader = ResultReader::new(streams.clone(), "results:app:text", "app", "app-1");
    reader.create_group().expect("group");
    let add = |fields: &[(&[u8], &[u8])]| streams.xadd("results:app:text", fields).expect("xadd");
    add(&[(b"status", b"success")]);
    add(&[(b"task_id", b"app_1"), (b"status", b"Success")]);
    add(&[(b"task_id", b"app_2"), (b"status", b"done")]);
    let valid = add(&[(b"task_id", b"app_3"), (b"status", b"error")]);
    let received = reader.read(10, None).expect("read");
    assert_eq!(received.len(), 4);
    assert_eq!(received[0].result, Err(Error::MissingField("task_id")));
    assert!(
        matches!(received[1].result, Err(Error::InvalidValue { .. })),
        "compared exactly"
    );
    assert!(matches!(received[2].result, Err(Error::InvalidValue { .. })));
    // An error result with no `error` or `error_type` is still a result: a permanent failure...
    let result = received[3].result.as_ref().expect("a result");
    assert_eq!((result.error(), result.error_type()), (None, None));

    // The three that aren't results are gone already; the valid one waits for the caller...
    assert_eq!(streams.xlen("results:app:text"), Ok(1));
    assert_eq!(streams.pending("results:app:text", "app").len(), 1);
    reader.ack(&[valid]).expect("ack");
    assert_eq!(streams.xlen("results:app:text"), Ok(0));
    assert!(streams.pending("results:app:text", "app").is_empty());
}

#[test]
fn the_reader_takes_back_results_a_crashed_reader_left_pending() {
    let clock = Clock::manual(START_MS);
    let streams = MemoryStreams::with_clock(clock.clone());
    let crashed = ResultReader::new(streams.clone(), "results:app:text", "app", "app-old");
    crashed.create_group().expect("group");
    for n in 0..5 {
        add_result(
            &streams,
            "results:app:text",
            &TaskResult::success(format!("app_{n}")).build().expect("result"),
        );
    }
    assert_eq!(crashed.read(10, None).expect("read").len(), 5);
    // One of the five was deleted by hand while pending...
    let gone = streams.entries("results:app:text")[2].id;
    streams.xdel("results:app:text", &[gone]).expect("xdel");

    let reader = ResultReader::new(streams.clone(), "results:app:text", "app", "app-new");
    assert!(
        reader.reclaim(Duration::from_secs(300), 2).expect("reclaim").is_empty(),
        "not idle long enough"
    );
    clock.advance(Duration::from_secs(300));
    // Batches of two, so the scan takes three pages to cover the four left...
    let taken = reader.reclaim(Duration::from_secs(300), 2).expect("reclaim");
    let ids: Vec<&str> = taken
        .iter()
        .map(|received| received.result.as_ref().expect("a valid result").task_id())
        .collect();
    assert_eq!(ids, ["app_0", "app_1", "app_3", "app_4"]);
    assert!(
        crashed
            .reclaim(Duration::from_secs(300), 10)
            .expect("reclaim")
            .is_empty(),
        "they're the new reader's now, and not idle"
    );
    let pending = streams.pending("results:app:text", "app");
    assert_eq!(pending.len(), 4, "the deleted entry's pending record is acknowledged");
    assert!(
        pending
            .iter()
            .all(|pending| pending.consumer == "app-new" && pending.deliveries == 2)
    );
    assert!(
        taken.iter().all(|received| received.deliveries == Some(2)),
        "each comes back with its delivery count: {taken:?}"
    );
}

#[test]
fn a_reclaim_scans_on_past_a_page_that_claimed_nothing() {
    let clock = Clock::manual(START_MS);
    let streams = MemoryStreams::with_clock(clock.clone());
    let crashed = ResultReader::new(streams.clone(), "results:app:text", "app", "app-old");
    crashed.create_group().expect("group");
    for n in 0..12 {
        add_result(
            &streams,
            "results:app:text",
            &TaskResult::success(format!("app_{n}")).build().expect("result"),
        );
    }
    assert_eq!(crashed.read(20, None).expect("read").len(), 12);
    clock.advance(Duration::from_secs(300));
    // Another consumer took the first ten back just now, so they aren't idle...
    let busy = streams
        .xautoclaim("results:app:text", "app", "app-busy", Duration::ZERO, EntryId::ZERO, 10)
        .expect("claim");
    assert_eq!(busy.claimed.len(), 10);

    // ...and a scan one at a time examines ten entries per call: its first page claims nothing,
    // and the scan goes on to the two idle ones behind them.
    let reader = ResultReader::new(streams, "results:app:text", "app", "app-new");
    let taken = reader.reclaim(Duration::from_secs(300), 1).expect("reclaim");
    let ids: Vec<&str> = taken
        .iter()
        .map(|received| received.result.as_ref().expect("a valid result").task_id())
        .collect();
    assert_eq!(ids, ["app_10", "app_11"]);
}

#[test]
fn a_reader_sees_each_results_delivery_count_to_bound_its_retries() {
    let clock = Clock::manual(START_MS);
    let streams = MemoryStreams::with_clock(clock.clone());
    let reader = ResultReader::new(streams.clone(), "results:app:hash", "app", "app-1");
    reader.create_group().expect("group");
    add_result(
        &streams,
        "results:app:hash",
        &TaskResult::success("app_1").build().expect("result"),
    );
    let first = reader.read(10, None).expect("read");
    assert_eq!(first[0].deliveries, Some(1), "a first read is the first delivery");
    // A result whose handling keeps failing is never acknowledged, and comes back counted...
    for expected in 2..=4 {
        clock.advance(Duration::from_secs(300));
        let again = reader.reclaim(Duration::from_secs(300), 10).expect("reclaim");
        assert_eq!(again.len(), 1);
        assert_eq!(again[0].id, first[0].id);
        assert_eq!(again[0].deliveries, Some(expected));
    }
}

#[test]
fn no_party_sends_to_a_task_stream_named_like_a_result_or_set_aside_stream() {
    let streams = MemoryStreams::new();
    let task = task(1);
    // A reply key among them: a fast worker answers on `results:…` keys only, so its task stream
    // can never be where its replies go...
    for stream in [
        "results:app:hash",
        "results:x:y",
        "results:app:hash:rpc:app_1",
        "dead:hash_tasks",
        "dead:",
    ] {
        assert!(
            matches!(
                Producer::new(streams.clone(), stream).send(&task),
                Err(Error::InvalidConfig(_))
            ),
            "{stream}"
        );
        assert!(
            matches!(
                FastCaller::new(streams.clone(), stream, "hash").call(&task, Duration::from_millis(1)),
                Err(Error::InvalidConfig(_))
            ),
            "{stream}"
        );
        let worker = Worker::new(
            WorkerConfig::new(stream, "hash_workers", "w", "hash_results"),
            streams.clone(),
            |_: &Task, _: &_| Ok(Reply::new()),
        );
        assert!(matches!(worker, Err(Error::InvalidConfig(_))), "{stream}");
        let fast = FastWorker::new(
            FastWorkerConfig::new(stream, "hash_workers", "w", "hash"),
            streams.clone(),
            |_: &Task, _: &_| Ok(Reply::new()),
        );
        assert!(matches!(fast, Err(Error::InvalidConfig(_))), "{stream}");
        assert_eq!(streams.xlen(stream), Ok(0), "{stream}: nothing was sent");
    }
    // A name that merely contains them is a task stream like any other...
    for stream in ["hash_tasks", "hash_tasks:fast", "my_results:x", "undead:x"] {
        assert!(Producer::new(streams.clone(), stream).send(&task).is_ok(), "{stream}");
    }
}

#[test]
fn reading_blocks_until_a_result_arrives_or_the_time_runs_out() {
    let clock = Clock::manual(START_MS);
    let streams = MemoryStreams::with_clock(clock.clone());
    let reader = ResultReader::new(streams.clone(), "results:app:text", "app", "app-1");
    reader.create_group().expect("group");

    let waiting = std::thread::spawn({
        let reader = reader.clone();
        move || reader.read(10, Some(Duration::from_secs(3)))
    });
    std::thread::sleep(Duration::from_millis(20));
    add_result(
        &streams,
        "results:app:text",
        &TaskResult::success("app_1").build().expect("result"),
    );
    let received = waiting.join().expect("the reader ran").expect("read");
    assert_eq!(received.len(), 1);
    assert_eq!(clock.now_ms(), START_MS, "it returned without the clock moving");

    let waiting = std::thread::spawn(move || reader.read(10, Some(Duration::from_secs(3))));
    let mut moved = 0;
    while !waiting.is_finished() {
        clock.advance(Duration::from_millis(500));
        moved += 500;
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(waiting.join().expect("the reader ran").expect("read").is_empty());
    assert!(
        moved >= 3_000,
        "it waited out its 3 s on the manual clock, returned after {moved} ms"
    );
}

/// A task as an older producer writes it, with no `v`, and `extra` payload fields.
fn legacy(extra: usize) -> Task {
    let mut fields: Vec<(String, String)> = Task::builder("app", "post", "1")
        .task_id("app_legacy")
        .build()
        .expect("task")
        .into_fields()
        .into_iter()
        .filter(|(name, _)| name != "v")
        .collect();
    fields.extend((0..extra).map(|n| (format!("f{n}"), String::new())));
    Task::from_fields(fields).expect("a valid legacy task")
}

#[test]
fn a_task_read_without_a_version_is_sent_on_as_version_1_within_the_bounds() {
    let streams = MemoryStreams::new();
    let producer = Producer::new(streams.clone(), "tasks");

    // 255 fields read, 256 sent with `v`: at the bound, and a worker reads it...
    let task = legacy(249);
    assert_eq!(task.fields().len(), 255);
    assert_eq!(task.get("v"), None, "a task read keeps its fields as they were");
    producer.send(&task).expect("sent");
    let sent = Task::from_entry(&streams.entries("tasks")[0]).expect("a worker reads it");
    assert_eq!(sent.fields().len(), 256);
    assert_eq!(
        sent.fields()[6],
        ("v".to_owned(), "1".to_owned()),
        "`v` right after `source`"
    );

    // ...but 256 fields read would be 257 sent: refused, and nothing is sent.
    let task = legacy(250);
    assert_eq!(task.fields().len(), 256);
    assert!(matches!(
        producer.send(&task),
        Err(Error::TooLarge {
            what: "fields",
            limit: 256,
            actual: 257
        })
    ));
    assert_eq!(streams.xlen("tasks"), Ok(1));
}
