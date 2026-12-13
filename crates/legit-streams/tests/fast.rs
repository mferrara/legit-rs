//! The fast lane on the in-memory double with a manual clock: every shared fast scenario, the
//! conformance fixtures of `fixtures/fast.json`, and the cases only a manual clock or the double's
//! inspection can stage.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use legit_streams::{
    AutoClaim, Clock, Context, Entry, EntryId, Error, Failure, FastCaller, FastWorker, FastWorkerConfig, MemoryStreams,
    Pending, Renewal, Reply, Streams, Task, TaskResult, is_valid_rpc_reply_to, rpc_reply_to,
};
use serde_json::Value;

use crate::fast_scenarios::{self as fast, FAST, Gate, REPLY_TTL};
use crate::scenarios::{GROUP, Harness};
use crate::support::{self, START_MS, pairs, string};

fn run(scenario: fn(&Harness)) {
    let (harness, _) = support::memory();
    scenario(&harness);
}

#[test]
fn a_call_answered_in_time() {
    run(fast::answered_in_time);
}

#[test]
fn a_call_past_its_deadline() {
    run(fast::past_its_deadline);
}

#[test]
fn a_reply_that_lands_before_the_caller_reads() {
    run(fast::reply_before_the_read);
}

#[test]
fn an_unread_reply_key_expires_renewed_by_each_reply() {
    run(fast::reply_key_expires);
}

#[test]
fn a_caller_that_gives_up_leaves_no_late_reply_beyond_the_keys_expiry() {
    run(fast::late_reply_expires);
}

#[test]
fn a_worker_stopped_mid_call() {
    run(fast::stopped_mid_call);
}

#[test]
fn fast_work_completes_while_every_bulk_slot_is_busy() {
    run(fast::fast_while_bulk_is_busy);
}

#[test]
fn hostile_reply_keys_get_no_answer() {
    run(fast::hostile_reply_keys);
}

#[test]
fn failures_get_error_replies() {
    run(fast::failures_get_error_replies);
}

#[test]
fn a_request_over_the_limits_is_invalid_task_however_large_its_echoes() {
    run(fast::oversized_request_is_invalid_task);
}

#[test]
fn a_group_destroyed_under_a_running_fast_handler_runs_it_once_with_one_reply() {
    run(fast::group_destroyed_under_a_running_fast_handler);
}

#[test]
fn the_fast_scenario_list_names_every_scenario() {
    support::assert_lists_every_scenario(
        FAST,
        include_str!("fast_scenarios.rs"),
        "pub const FAST",
        include_str!("fast.rs"),
        "run(fast::",
    );
}

/// The fixture file, checking that every case names the lines it came from.
fn fixture() -> Value {
    let path = format!("{}/tests/fixtures/fast.json", env!("CARGO_MANIFEST_DIR"));
    let json: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("readable")).expect("JSON");
    for section in ["requests", "replies", "reply_keys"] {
        let cases = json[section].as_array().expect("a list of cases");
        assert!(!cases.is_empty(), "{section}");
        for case in cases {
            assert!(
                case["pins"].as_array().is_some_and(|lines| !lines.is_empty()),
                "{}: every fixture says what it pins down",
                case["name"]
            );
        }
    }
    json
}

fn text(fields: &[(Vec<u8>, Vec<u8>)]) -> Vec<(String, String)> {
    fields
        .iter()
        .map(|(name, value)| {
            (
                String::from_utf8(name.clone()).expect("utf-8"),
                String::from_utf8(value.clone()).expect("utf-8"),
            )
        })
        .collect()
}

#[test]
fn a_request_carries_the_fixtures_fields_exactly() {
    for case in fixture()["requests"].as_array().expect("cases") {
        let name = string(&case["name"]);
        let build = &case["build"];
        let mut builder = Task::builder(
            string(&build["source"]),
            string(&build["model_type"]),
            string(&build["model_id"]),
        )
        .task_id(string(&build["task_id"]));
        if let Some(task_name) = build["task_name"].as_str() {
            builder = builder.task_name(task_name);
        }
        if let Some(model_name) = build["model_name"].as_str() {
            builder = builder.model_name(model_name);
        }
        if let Some(reply_to) = build["reply_to"].as_str() {
            builder = builder.reply_to(reply_to);
        }
        for (field, value) in pairs(&build["extra"]) {
            builder = builder.field(field, value);
        }
        let task = builder.build().expect("a valid task");

        let clock = Clock::manual(build["now_ms"].as_u64().expect("now_ms"));
        let streams = MemoryStreams::with_clock(clock.clone());
        let caller = FastCaller::new(streams.clone(), "tasks:fast", "text").clock(clock.clone());
        let timeout = Duration::from_millis(build["timeout_ms"].as_u64().expect("timeout_ms"));
        let call = thread::spawn(move || caller.call(&task, timeout));
        let started = Instant::now();
        while streams.xlen("tasks:fast").unwrap_or_default() == 0 {
            assert!(started.elapsed() < Duration::from_secs(10), "{name}: never sent");
            thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(
            text(&streams.entries("tasks:fast")[0].fields),
            pairs(&case["fields"]),
            "{name}"
        );
        while !call.is_finished() {
            clock.advance(Duration::from_millis(100));
            thread::sleep(Duration::from_millis(1));
        }
        assert!(
            matches!(call.join().expect("no panic"), Err(Error::Timeout { .. })),
            "{name}"
        );
        assert_eq!(streams.xlen("tasks:fast").unwrap_or_default(), 0, "{name}: taken back");
    }
}

#[test]
fn a_reply_carries_the_fixtures_fields_exactly() {
    for case in fixture()["replies"].as_array().expect("cases") {
        let name = string(&case["name"]);
        let (h, streams) = support::memory();
        let request = pairs(&case["request"]);
        let key = request
            .iter()
            .find(|(field, _)| field == "reply_to")
            .map(|(_, value)| value.clone())
            .expect("a reply key");
        h.streams
            .xadd(&fast::fast_stream(&h), &support::bytes(&request))
            .expect("xadd");
        let handler = string(&case["handler"]);
        let stopping = handler == "stopping";
        let (started, started_rx) = fast::channel();
        let running = fast::spawn_fast(
            &h,
            fast::fast_config(&h, "host1-fast_1"),
            move |task: &Task, context: &Context| match handler.as_str() {
                "embedding" => Ok(Reply::new()
                    .field("embedding", "AACAPwAAAEA=")
                    .field("embedding_format", "base64_fp32")
                    .field("dimensions", "2")),
                "unsupported" => Err(
                    Failure::new("unsupported_model", format!("no model `{}`", task.model_name()))
                        .field("supported_models", "[\"example/text-model\"]"),
                ),
                "abandon" => Err(Failure::abandon("the handler gives up")),
                "stopping" => {
                    // Read, then stopped while it runs: it returns at its checkpoint...
                    fast::announce(&started, task.task_id());
                    while !context.is_stopping() {
                        thread::sleep(Duration::from_millis(1));
                    }
                    context.checkpoint()?;
                    Ok(Reply::new())
                }
                other => panic!("no handler `{other}` expected"),
            },
        );
        if stopping {
            fast::recv(&started_rx);
            running.stop();
        }
        h.eventually("the reply", || streams.xlen(&key).unwrap_or_default() == 1);
        assert_eq!(streams.ttl(&key), Some(REPLY_TTL), "{name}: the key expires");
        assert_eq!(text(&streams.entries(&key)[0].fields), pairs(&case["fields"]), "{name}");
        h.stop(running);
    }
}

#[test]
fn reply_keys_are_validated_as_the_fixtures_say() {
    for case in fixture()["reply_keys"].as_array().expect("cases") {
        assert_eq!(
            is_valid_rpc_reply_to(
                &string(&case["reply_to"]),
                &string(&case["kind"]),
                &string(&case["task_id"])
            ),
            case["valid"].as_bool().expect("valid"),
            "{}",
            case["name"]
        );
    }
    // The longest app, kind and task id give a key within the cap...
    let longest = rpc_reply_to(&"a".repeat(32), &"k".repeat(16), &"i".repeat(64));
    assert!(longest.len() <= legit_streams::REPLY_TO_MAX_LEN);
    assert!(is_valid_rpc_reply_to(&longest, &"k".repeat(16), &"i".repeat(64)));
    // ...and a kind outside its rules matches no key.
    for kind in ["", "Text", "a-kind-of-17-byte", "te:xt"] {
        let key = rpc_reply_to("app", kind, "app_1");
        assert!(!is_valid_rpc_reply_to(&key, kind, "app_1"), "{kind:?}");
    }
}

#[test]
fn a_deadline_is_checked_to_the_millisecond_on_the_workers_clock() {
    let (h, streams) = support::memory();
    let now = h.clock.now_ms();
    let on_time = fast::query(&h, "on time");
    let late = fast::query(&h, "late");
    fast::send_request(&h, &on_time, Some(now.to_string()));
    fast::send_request(&h, &late, Some((now - 1).to_string()));
    let unreadable = fast::query(&h, "unreadable");
    fast::send_request(&h, &unreadable, Some("soon".to_owned()));
    let running = fast::spawn_fast(&h, fast::fast_config(&h, "fast-1"), |task: &Task, _: &Context| {
        Ok(Reply::new().field("result", task.get("text_data").unwrap_or_default()))
    });
    h.eventually("every entry handled", || {
        streams.xlen(&fast::fast_stream(&h)).unwrap_or_default() == 0
    });
    let report = h.stop(running);
    assert_eq!(
        fast::replies(&h, &fast::reply_key(&on_time)).len(),
        1,
        "a deadline equal to now holds"
    );
    assert!(fast::replies(&h, &fast::reply_key(&late)).is_empty());
    assert_eq!(
        fast::replies(&h, &fast::reply_key(&unreadable)).len(),
        1,
        "an unreadable deadline is no deadline"
    );
    assert_eq!((report.results, report.expired), (2, 1));
}

#[test]
fn the_deadline_isnt_checked_again_after_the_work() {
    let (h, streams) = support::memory();
    let task = fast::query(&h, "slow");
    let deadline = h.clock.now_ms() + 100;
    fast::send_request(&h, &task, Some(deadline.to_string()));
    let clock = h.clock.clone();
    let running = fast::spawn_fast(&h, fast::fast_config(&h, "fast-1"), move |_: &Task, _: &Context| {
        clock.advance(Duration::from_millis(500));
        Ok(Reply::new())
    });
    let key = fast::reply_key(&task);
    h.eventually("the reply", || streams.xlen(&key).unwrap_or_default() == 1);
    h.stop(running);
    let reply = TaskResult::from_entry(&streams.entries(&key)[0]).expect("a result");
    assert!(reply.is_success(), "answered though it finished past its deadline");
    assert_eq!(reply.processing_ms(), Some(500));
}

#[test]
fn a_stop_finishes_every_task_read_however_long_it_runs() {
    let (h, streams) = support::memory();
    let gate = Arc::new(Gate::default());
    let held = Arc::clone(&gate);
    let (started, started_rx) = fast::channel();
    let running = fast::spawn_fast(&h, fast::fast_config(&h, "fast-1"), move |task: &Task, _: &Context| {
        fast::announce(&started, task.task_id());
        held.wait();
        Ok(Reply::new().field("result", "late but answered"))
    });
    let task = fast::query(&h, "slow");
    let call = {
        let (caller, task) = (fast::caller(&h), task.clone());
        thread::spawn(move || caller.call(&task, Duration::from_secs(60)))
    };
    fast::recv(&started_rx);

    // Stopped while the task runs, and kept running well past any grace: nothing is dropped...
    running.stop();
    for _ in 0..200 {
        h.clock.advance(Duration::from_millis(100));
    }
    assert!(!running.is_finished(), "the worker waits for the task it read");
    assert!(!call.is_finished(), "the caller is still waiting");
    gate.open();
    let result = call.join().expect("no panic").expect("the waiting caller is answered");
    assert_eq!(result.get("result"), Some("late but answered"));

    let report = h.stop(running);
    assert_eq!((report.results, report.abandoned), (1, 0));
    assert_eq!(streams.xlen(&fast::fast_stream(&h)).expect("xlen"), 0);
    assert!(streams.pending(&fast::fast_stream(&h), GROUP).is_empty());
    assert!(
        streams.consumers(&fast::fast_stream(&h), GROUP).is_empty(),
        "the consumer is removed"
    );
    assert_eq!(
        streams.xlen(&fast::reply_key(&task)).expect("xlen"),
        0,
        "the caller deleted its key"
    );
}

#[test]
fn a_fast_worker_never_claims_what_another_left_pending() {
    let (h, streams) = support::memory();
    let task = fast::query(&h, "orphan");
    let id = fast::send_request(&h, &task, None);
    streams.xgroup_create(&fast::fast_stream(&h), GROUP).expect("group");
    streams
        .xreadgroup(&fast::fast_stream(&h), GROUP, "dead-fast", 1, None)
        .expect("the dead worker reads");
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let running = fast::spawn_fast(&h, fast::fast_config(&h, "fast-1"), move |_: &Task, _: &Context| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(Reply::new())
    });
    h.advance(Duration::from_secs(600));
    h.stop(running);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let pending = streams.pending(&fast::fast_stream(&h), GROUP);
    assert_eq!(pending.len(), 1);
    assert_eq!((pending[0].id, pending[0].consumer.as_str()), (id, "dead-fast"));
}

#[test]
fn concurrency_bounds_the_tasks_run_at_once() {
    let (h, _) = support::memory();
    let gate = Arc::new(Gate::default());
    let held = Arc::clone(&gate);
    let (started, started_rx) = fast::channel();
    let config = legit_streams::FastWorkerConfig {
        concurrency: 2,
        ..fast::fast_config(&h, "fast-1")
    };
    let running = fast::spawn_fast(&h, config, move |task: &Task, _: &Context| {
        fast::announce(&started, task.task_id());
        held.wait();
        Ok(Reply::new())
    });
    for n in 0..3 {
        fast::send_request(&h, &fast::query(&h, &n.to_string()), None);
    }
    fast::recv(&started_rx);
    fast::recv(&started_rx);
    h.clock.settle();
    assert!(
        started_rx.recv_timeout(Duration::from_millis(50)).is_err(),
        "a third waits"
    );
    gate.open();
    fast::recv(&started_rx);
    let report = h.stop(running);
    assert_eq!(report.results, 3);
}

#[test]
fn the_caller_refuses_a_kind_that_cant_name_a_reply_key() {
    let streams = MemoryStreams::new();
    let task = Task::builder("app", "query", "0").build().expect("a valid task");
    for kind in ["", "Text", "my kind", "\u{e9}", "te:xt", &"a".repeat(17)] {
        let caller = FastCaller::new(streams.clone(), "tasks:fast", kind);
        assert!(
            matches!(
                caller.call(&task, Duration::from_secs(1)),
                Err(Error::InvalidValue { .. })
            ),
            "{kind}"
        );
    }
    assert_eq!(streams.xlen("tasks:fast").expect("xlen"), 0, "nothing was sent");
}

#[test]
fn a_fast_worker_needs_a_valid_kind() {
    for kind in ["", "Text", &"a".repeat(17)] {
        let config = FastWorkerConfig::new("tasks:fast", "workers", "fast-1", kind);
        assert!(
            matches!(
                FastWorker::new(config, MemoryStreams::new(), |_: &Task, _: &Context| Ok(Reply::new())),
                Err(Error::InvalidConfig(_))
            ),
            "{kind:?}"
        );
    }
}

/// Entries on a reply key that aren't a reply to the call's task: one that isn't a result, one
/// whose `status` isn't exactly `success` or `error`, and a result for another task.
fn strays(streams: &MemoryStreams, key: &str) {
    let other = TaskResult::success("app_2").build().expect("a result");
    let other: Vec<(&[u8], &[u8])> = other
        .fields()
        .iter()
        .map(|(k, v)| (k.as_bytes(), v.as_bytes()))
        .collect();
    streams.xadd(key, &[(b"status", b"done")]).expect("not a result");
    streams
        .xadd(key, &[(b"task_id", b"app_1"), (b"status", b"Success")])
        .expect("a bad status");
    streams.xadd(key, &other).expect("another task's result");
}

/// Call on a manual clock, moving it until the call returns.
fn call_on(clock: &Clock, caller: FastCaller, task: Task, timeout: Duration) -> legit_streams::Result<TaskResult> {
    let call = thread::spawn(move || caller.call(&task, timeout));
    let started = Instant::now();
    while !call.is_finished() {
        assert!(started.elapsed() < Duration::from_secs(10), "the call never returned");
        clock.advance(Duration::from_millis(100));
        thread::sleep(Duration::from_millis(1));
    }
    call.join().expect("no panic")
}

#[test]
fn anything_on_the_reply_key_but_the_tasks_result_is_skipped_and_the_call_times_out() {
    let clock = Clock::manual(START_MS);
    let streams = MemoryStreams::with_clock(clock.clone());
    let task = Task::builder("app", "query", "0")
        .task_id("app_1")
        .build()
        .expect("task");
    let key = rpc_reply_to("app", "text", "app_1");
    strays(&streams, &key);
    let caller = FastCaller::new(streams.clone(), "tasks:fast", "text").clock(clock.clone());
    let started = clock.now_ms();
    let outcome = call_on(&clock, caller, task, Duration::from_secs(1));
    assert!(matches!(outcome, Err(Error::Timeout { .. })), "{outcome:?}");
    assert!(clock.now_ms() >= started + 1_000, "it waited out its deadline");
    assert_eq!(streams.xlen(&key).expect("xlen"), 0, "the key is deleted");
    assert_eq!(
        streams.xlen("tasks:fast").expect("xlen"),
        0,
        "the request is taken back"
    );
}

#[test]
fn a_reply_after_entries_that_arent_one_is_the_calls_result() {
    let clock = Clock::manual(START_MS);
    let streams = MemoryStreams::with_clock(clock.clone());
    let task = Task::builder("app", "query", "0")
        .task_id("app_1")
        .build()
        .expect("task");
    let key = rpc_reply_to("app", "text", "app_1");
    strays(&streams, &key);
    let reply = TaskResult::failure("app_1", "no model")
        .error_type("unsupported_model")
        .build()
        .expect("a result");
    let pairs: Vec<(&[u8], &[u8])> = reply
        .fields()
        .iter()
        .map(|(k, v)| (k.as_bytes(), v.as_bytes()))
        .collect();
    streams.xadd(&key, &pairs).expect("the reply");
    let caller = FastCaller::new(streams.clone(), "tasks:fast", "text").clock(clock.clone());
    let result = call_on(&clock, caller, task, Duration::from_secs(1)).expect("the reply");
    assert_eq!(
        result, reply,
        "an error reply is handed to the caller as it was written"
    );
    assert_eq!(streams.xlen(&key).expect("xlen"), 0, "the key is deleted");
}

#[test]
fn a_task_read_without_a_version_is_sent_on_the_fast_lane_as_version_1() {
    let (h, _) = support::memory();
    // An older producer's task, with no `v`...
    let fields: Vec<(String, String)> = Task::builder("app", "query", "0")
        .field("text_data", "legacy")
        .build()
        .expect("task")
        .into_fields()
        .into_iter()
        .filter(|(name, _)| name != "v")
        .collect();
    let task = Task::from_fields(fields).expect("version 1");
    assert_eq!(task.get("v"), None, "a task read keeps its fields as they were");

    let running = fast::spawn_fast(&h, fast::fast_config(&h, "fast-1"), |task: &Task, _: &Context| {
        Ok(Reply::new().field("result", task.get("text_data").unwrap_or_default().to_uppercase()))
    });
    let result = fast::call(&h, &fast::caller(&h), &task, Duration::from_secs(3)).expect("answered");
    assert_eq!(result.get("result"), Some("LEGACY"));
    h.stop(running);
}

#[test]
fn a_request_over_the_bounds_once_its_fields_are_added_isnt_sent() {
    let streams = MemoryStreams::new();
    // 254 fields read without `v`: `v`, `reply_to` and `deadline_ms` would make 257...
    let mut fields: Vec<(String, String)> = Task::builder("app", "query", "0")
        .build()
        .expect("task")
        .into_fields()
        .into_iter()
        .filter(|(name, _)| name != "v")
        .collect();
    fields.extend((0..248).map(|n| (format!("f{n}"), String::new())));
    let task = Task::from_fields(fields).expect("a valid legacy task");
    assert_eq!(task.fields().len(), 254);
    let caller = FastCaller::new(streams.clone(), "tasks:fast", "text");
    assert!(matches!(
        caller.call(&task, Duration::from_secs(1)),
        Err(Error::TooLarge {
            what: "fields",
            actual: 257,
            ..
        })
    ));
    assert_eq!(streams.xlen("tasks:fast").expect("xlen"), 0, "nothing was sent");
}

#[test]
fn the_timeout_error_says_what_timed_out() {
    let error = Error::Timeout {
        task_id: "app_1".to_owned(),
        timeout: Duration::from_millis(1_500),
    };
    assert_eq!(error.to_string(), "no reply to task `app_1` within 1500 ms");
}

/// The bulk commands only, as an implementation written before the fast lane has them.
#[derive(Debug)]
struct BulkOnly(MemoryStreams);

impl Streams for BulkOnly {
    fn xadd(&self, stream: &str, fields: &[(&[u8], &[u8])]) -> legit_streams::Result<EntryId> {
        self.0.xadd(stream, fields)
    }

    fn xlen(&self, stream: &str) -> legit_streams::Result<u64> {
        self.0.xlen(stream)
    }

    fn xgroup_create(&self, stream: &str, group: &str) -> legit_streams::Result<bool> {
        self.0.xgroup_create(stream, group)
    }

    fn xreadgroup(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        count: usize,
        block: Option<Duration>,
    ) -> legit_streams::Result<Vec<Entry>> {
        self.0.xreadgroup(stream, group, consumer, count, block)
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
        self.0.xautoclaim(stream, group, consumer, min_idle, start, count)
    }

    fn xclaim_justid(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        ids: &[EntryId],
        idle: Option<Duration>,
    ) -> legit_streams::Result<Vec<EntryId>> {
        self.0.xclaim_justid(stream, group, consumer, ids, idle)
    }

    fn xpending_entry(&self, stream: &str, group: &str, id: EntryId) -> legit_streams::Result<Option<Pending>> {
        self.0.xpending_entry(stream, group, id)
    }

    fn xpending_consumer(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        count: usize,
    ) -> legit_streams::Result<Vec<Pending>> {
        self.0.xpending_consumer(stream, group, consumer, count)
    }

    fn xack(&self, stream: &str, group: &str, ids: &[EntryId]) -> legit_streams::Result<u64> {
        self.0.xack(stream, group, ids)
    }

    fn xdel(&self, stream: &str, ids: &[EntryId]) -> legit_streams::Result<u64> {
        self.0.xdel(stream, ids)
    }

    fn xgroup_delconsumer(&self, stream: &str, group: &str, consumer: &str) -> legit_streams::Result<u64> {
        self.0.xgroup_delconsumer(stream, group, consumer)
    }

    fn renew_lease(&self, stream: &str, group: &str, consumer: &str, id: EntryId) -> legit_streams::Result<Renewal> {
        self.0.renew_lease(stream, group, consumer, id)
    }

    fn release_lease(
        &self,
        stream: &str,
        group: &str,
        consumer: &str,
        id: EntryId,
        idle: Duration,
    ) -> legit_streams::Result<bool> {
        self.0.release_lease(stream, group, consumer, id, idle)
    }
}

#[test]
fn an_implementation_without_the_fast_commands_refuses_them_and_the_call_cleans_up() {
    let streams = BulkOnly(MemoryStreams::new());
    assert!(matches!(
        streams.xread("k", EntryId::ZERO, 1, None),
        Err(Error::Redis(_))
    ));
    assert!(matches!(
        streams.expire("k", Duration::from_secs(1)),
        Err(Error::Redis(_))
    ));
    assert!(matches!(streams.del(&["k"]), Err(Error::Redis(_))));
    // ...and, written before `group_backlog` too, can't tell a group's backlog.
    streams.xgroup_create("k", "g").expect("group");
    assert_eq!(streams.group_backlog("k", "g"), Ok(None));
    let inner = streams.0.clone();
    let caller = FastCaller::new(streams, "tasks:fast", "text");
    let task = Task::builder("app", "query", "0").build().expect("task");
    assert!(matches!(
        caller.call(&task, Duration::from_secs(1)),
        Err(Error::Redis(_))
    ));
    assert_eq!(inner.xlen("tasks:fast").expect("xlen"), 0, "the task was taken back");
}

#[test]
fn the_doubles_expiry_follows_its_clock() {
    let clock = Clock::manual(START_MS);
    let streams = MemoryStreams::with_clock(clock.clone());
    let field: &[(&[u8], &[u8])] = &[(b"k", b"v")];
    assert!(!streams.expire("missing", Duration::from_secs(1)).expect("expire"));

    // Rounded up to whole seconds, as `EXPIRE` takes them...
    streams.xadd("a", field).expect("xadd");
    assert!(streams.expire("a", Duration::from_millis(1_200)).expect("expire"));
    assert_eq!(streams.ttl("a"), Some(Duration::from_secs(2)));
    // A plain add keeps the expiry; an add with one sets it again...
    clock.advance(Duration::from_millis(500));
    streams.xadd("a", field).expect("xadd");
    assert_eq!(streams.ttl("a"), Some(Duration::from_millis(1_500)));
    streams
        .xadd_expire("a", field, Duration::from_secs(2))
        .expect("xadd_expire");
    assert_eq!(streams.ttl("a"), Some(Duration::from_secs(2)));
    // The key lives through its last millisecond and goes after it...
    clock.advance(Duration::from_secs(2));
    assert_eq!(streams.xlen("a").expect("xlen"), 3);
    clock.advance(Duration::from_millis(1));
    assert_eq!(streams.xlen("a").expect("xlen"), 0);
    assert!(streams.entries("a").is_empty());
    assert_eq!(streams.ttl("a"), None);
    // A new key of the same name has no expiry...
    streams.xadd("a", field).expect("xadd");
    assert_eq!(streams.ttl("a"), None);
    // A zero expiry deletes, as Redis does...
    assert!(streams.expire("a", Duration::ZERO).expect("expire"));
    assert_eq!(streams.xlen("a").expect("xlen"), 0);
    // A group goes with its stream...
    streams.xgroup_create("g", GROUP).expect("group");
    streams.expire("g", Duration::from_secs(1)).expect("expire");
    clock.advance(Duration::from_millis(1_001));
    assert!(matches!(
        streams.xreadgroup("g", GROUP, "c", 1, None),
        Err(Error::NoGroup { .. })
    ));
}

#[test]
fn the_doubles_xread_reads_after_an_id_and_blocks_on_its_clock() {
    let clock = Clock::manual(START_MS);
    let streams = MemoryStreams::with_clock(clock.clone());
    let field: &[(&[u8], &[u8])] = &[(b"k", b"v")];
    assert!(streams.xread("r", EntryId::ZERO, 1, None).expect("xread").is_empty());
    let first = streams.xadd("r", field).expect("xadd");
    let second = streams.xadd("r", field).expect("xadd");
    let ids = |entries: Vec<Entry>| entries.into_iter().map(|entry| entry.id).collect::<Vec<_>>();
    assert_eq!(
        ids(streams.xread("r", EntryId::ZERO, 0, None).expect("xread")),
        [first, second]
    );
    assert_eq!(ids(streams.xread("r", EntryId::ZERO, 1, None).expect("xread")), [first]);
    assert_eq!(ids(streams.xread("r", first, 5, None).expect("xread")), [second]);
    assert_eq!(streams.del(&["r", "r", "missing"]).expect("del"), 1);
    assert_eq!(streams.del(&[]).expect("del"), 0);

    // A blocking read wakes on an add, and otherwise when the clock passes its timeout...
    let seen = Arc::new(Mutex::new(None));
    let reader = {
        let (streams, seen) = (streams.clone(), Arc::clone(&seen));
        thread::spawn(move || {
            let read = streams.xread("w", EntryId::ZERO, 1, Some(Duration::from_secs(5)));
            *seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(read.map(|entries| entries.len()));
        })
    };
    thread::sleep(Duration::from_millis(20));
    streams.xadd("w", field).expect("xadd");
    reader.join().expect("no panic");
    assert_eq!(*seen.lock().unwrap_or_else(PoisonError::into_inner), Some(Ok(1)));
    let timed_out = thread::spawn(move || streams.xread("none", EntryId::ZERO, 1, Some(Duration::from_millis(300))));
    while !timed_out.is_finished() {
        clock.advance(Duration::from_millis(100));
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(timed_out.join().expect("no panic").map(|entries| entries.len()), Ok(0));
}
