//! Worker scenarios written against the crate's public API only, so they run twice: on the
//! in-memory double with a manual clock (`tests/worker.rs`), and on a real Redis server with the
//! system clock, from a smoke tool outside the crate that includes this file by path.
//!
//! The timings are short so the real-server run takes seconds: a 500 ms heartbeat, a 2 s claim
//! threshold, 100 ms reads and a 1 s shutdown grace.

#![allow(dead_code, reason = "each binary that includes this file uses part of it")]

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use legit_streams::{
    AutoClaim, Clock, Context, Entry, EntryId, Error, Failure, Handler, LostLease, Pending, Renewal, Reply, Report,
    ResultReader, Running, Status, Streams, Task, TaskResult, Worker, WorkerConfig,
};

/// The group every scenario's workers read with.
pub const GROUP: &str = "workers";

/// A scenario: it panics when the behaviour it checks fails.
pub type Scenario = fn(&Harness);

/// Every scenario, by name.
pub const ALL: &[(&str, Scenario)] = &[
    (
        "a task is run once, answered and acknowledged",
        runs_once_and_acknowledges,
    ),
    ("a slow task keeps its lease", slow_task_keeps_its_lease),
    (
        "a dead worker's task is claimed and run again",
        dead_workers_task_is_claimed,
    ),
    (
        "the delivery limit answers with an error and stops retries",
        delivery_limit_stops_retries,
    ),
    (
        "a panicking handler gets an error result and the loop goes on",
        panicking_handler_gets_an_error_result,
    ),
    (
        "failures and invalid entries get error results",
        failures_and_invalid_entries_get_error_results,
    ),
    (
        "results go where the task says, to the default only without a reply_to",
        results_go_where_the_task_says,
    ),
    (
        "shutdown releases running tasks to other workers",
        shutdown_releases_running_tasks,
    ),
    ("N workers never run one entry twice", workers_never_run_an_entry_twice),
    (
        "a renewal after another worker's claim loses the lease",
        renewal_after_another_claim_loses_the_lease,
    ),
    (
        "a result isn't written once the lease is lost",
        no_result_once_the_lease_is_lost,
    ),
    (
        "a lease lost while a result write is retried stops the retries",
        no_retry_once_the_lease_is_lost,
    ),
    (
        "a lease known lost stops an acknowledgement retry whose renewal fails",
        no_acknowledgement_once_the_lease_is_known_lost,
    ),
    (
        "a task over the limits is invalid_task, however large its echoes",
        oversized_task_is_invalid_task,
    ),
    (
        "a group destroyed under a running handler: one run, one result",
        group_destroyed_under_a_running_handler,
    ),
    (
        "a lease lost before the handler starts: the handler never starts",
        lease_lost_before_the_handler_starts,
    ),
    (
        "a lease whose state stays unknown: retried, then the result is written and counted",
        unknown_lease_is_retried_then_written,
    ),
];

/// Destroys a consumer group, as an operator's `XGROUP DESTROY <stream> <group>` does.
pub type GroupDestroyer = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// What a scenario runs on: the streams, the clock, and a prefix that keeps its keys apart.
pub struct Harness {
    pub streams: Arc<dyn Streams>,
    pub clock: Clock,
    prefix: String,
    reader: Mutex<Option<ResultReader>>,
    read: Mutex<Vec<TaskResult>>,
    destroy_group: Option<GroupDestroyer>,
}

impl Harness {
    pub fn new(streams: Arc<dyn Streams>, clock: Clock, prefix: impl Into<String>) -> Self {
        Self {
            streams,
            clock,
            prefix: prefix.into(),
            reader: Mutex::new(None),
            read: Mutex::new(Vec::new()),
            destroy_group: None,
        }
    }

    /// Let the scenarios destroy a group, which [`Streams`] has no command for: the double does it
    /// in memory, a server with `XGROUP DESTROY` on a connection of the runner's own.
    #[must_use]
    pub fn with_group_destroyer(mut self, destroy: GroupDestroyer) -> Self {
        self.destroy_group = Some(destroy);
        self
    }

    /// Destroy a group of one of this scenario's streams, named without any key prefix.
    #[track_caller]
    pub fn destroy_group(&self, stream: &str, group: &str) {
        let destroy = self
            .destroy_group
            .as_ref()
            .expect("the runner gives the harness a way to destroy a group");
        destroy(stream, group);
    }

    /// A key of this scenario's.
    pub fn key(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    pub fn tasks(&self) -> String {
        self.key("tasks")
    }

    pub fn results_stream(&self) -> String {
        self.key("results")
    }

    /// A worker's settings with the scenario timings.
    pub fn config(&self, consumer: &str) -> WorkerConfig {
        WorkerConfig {
            read_block: Duration::from_millis(100),
            lease_heartbeat: Duration::from_millis(500),
            claim_idle: Duration::from_secs(2),
            shutdown_grace: Duration::from_secs(1),
            flush_backoff: Duration::from_millis(50),
            ..WorkerConfig::new(self.tasks(), GROUP, consumer, self.results_stream())
        }
    }

    /// Let `by` pass: move a manual clock, or sleep.
    pub fn advance(&self, by: Duration) {
        if self.clock.is_manual() {
            self.clock.advance(by);
        } else {
            thread::sleep(by);
        }
    }

    /// Wait, in real time, until `check` holds.
    #[track_caller]
    pub fn eventually(&self, what: &str, mut check: impl FnMut() -> bool) {
        let started = Instant::now();
        loop {
            self.clock.settle();
            if check() {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "timed out waiting for {what}"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Let time pass in steps of `step`, moving a manual clock or sleeping, until `check` holds:
    /// for a thread that waits on the clock but doesn't take part in it, such as a task's.
    #[track_caller]
    pub fn advance_until(&self, what: &str, step: Duration, mut check: impl FnMut() -> bool) {
        let started = Instant::now();
        loop {
            self.clock.settle();
            if check() {
                return;
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "timed out waiting for {what}"
            );
            self.advance(step);
            thread::sleep(Duration::from_millis(2));
        }
    }

    /// Add a task to the task stream.
    pub fn send(&self, task: &Task) -> EntryId {
        let fields: Vec<(&[u8], &[u8])> = task
            .fields()
            .iter()
            .map(|(k, v)| (k.as_bytes(), v.as_bytes()))
            .collect();
        self.streams.xadd(&self.tasks(), &fields).expect("the task is added")
    }

    /// Add raw fields to the task stream.
    pub fn send_raw(&self, fields: &[(&[u8], &[u8])]) -> EntryId {
        self.streams.xadd(&self.tasks(), fields).expect("the entry is added")
    }

    pub fn spawn(&self, config: WorkerConfig, handler: impl Handler) -> Running {
        Worker::new(config, Arc::clone(&self.streams), handler)
            .expect("the settings are valid")
            .clock(self.clock.clone())
            .spawn()
            .expect("the worker starts")
    }

    /// Stop a worker and wait for its report.
    pub fn stop(&self, running: Running) -> Report {
        running.stop();
        if self.clock.is_manual() {
            let started = Instant::now();
            while !running.is_finished() {
                assert!(started.elapsed() < Duration::from_secs(10), "the worker didn't stop");
                self.clock.advance(Duration::from_millis(100));
                thread::sleep(Duration::from_millis(1));
            }
        }
        running.join().expect("the worker ran")
    }

    /// Every result read from a stream so far, reading any new ones.
    pub fn results_of(&self, stream: &str) -> Vec<TaskResult> {
        let mut reader = self.reader.lock().unwrap_or_else(PoisonError::into_inner);
        let reader =
            reader.get_or_insert_with(|| ResultReader::new(Arc::clone(&self.streams), stream, "readers", "reader"));
        let mut read = self.read.lock().unwrap_or_else(PoisonError::into_inner);
        for received in reader.read(100, None).expect("results are read") {
            read.push(received.result.expect("a valid result"));
        }
        read.clone()
    }

    /// Every result on the scenario's result stream so far.
    pub fn results(&self) -> Vec<TaskResult> {
        self.results_of(&self.results_stream())
    }

    fn pending(&self, id: EntryId) -> Option<legit_streams::Pending> {
        self.streams
            .xpending_entry(&self.tasks(), GROUP, id)
            .expect("the pending list is read")
    }
}

fn text_task(id: &str, text: &str) -> Task {
    Task::builder("app", "post", "42")
        .task_id(id)
        .field("text_data", text)
        .build()
        .expect("a valid task")
}

fn upper(task: &Task) -> Reply {
    Reply::new().field("result", task.get("text_data").unwrap_or_default().to_uppercase())
}

/// A gate the test opens to let blocked handlers return.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    fn wait(&self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        while !*open {
            open = self.changed.wait(open).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn open(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }
}

fn started_channel() -> (Arc<Mutex<Sender<String>>>, Receiver<String>) {
    let (sender, receiver) = mpsc::channel();
    (Arc::new(Mutex::new(sender)), receiver)
}

fn announce(sender: &Mutex<Sender<String>>, task: &Task) {
    let _ = sender
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .send(task.task_id().to_owned());
}

#[track_caller]
fn recv(receiver: &Receiver<String>) -> String {
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("a handler started")
}

pub fn runs_once_and_acknowledges(h: &Harness) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let task = text_task("app_once", "hello");
    let id = h.send(&task);
    let running = h.spawn(h.config("worker-1"), move |task: &Task, context: &Context| {
        counted.fetch_add(1, Ordering::SeqCst);
        assert_eq!(context.deliveries(), 1);
        assert!(!context.is_reclaimed());
        Ok(upper(task))
    });

    h.eventually("the result", || h.results().len() == 1);
    let report = h.stop(running);

    let result = &h.results()[0];
    assert_eq!(result.task_id(), "app_once");
    assert_eq!(result.status(), Status::Success);
    assert_eq!(result.get("result"), Some("HELLO"));
    assert_eq!(result.model_type(), Some("post"));
    assert_eq!(result.model_id(), Some("42"));
    assert_eq!(result.task_name(), Some("default"));
    assert_eq!(result.model_name(), Some(""));
    assert_eq!(result.worker_id(), Some("worker-1"));
    assert!(result.processing_ms().is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(report.results, 1);
    assert!(report.released.is_empty());
    assert_eq!(h.streams.xlen(&h.tasks()).expect("xlen"), 0, "the task is deleted");
    assert!(h.pending(id).is_none(), "the task is acknowledged");
}

pub fn slow_task_keeps_its_lease(h: &Harness) {
    let gate = Arc::new(Gate::default());
    let (started, started_rx) = started_channel();
    let held = Arc::clone(&gate);
    let id = h.send(&text_task("app_slow", "slow"));
    let a = h.spawn(h.config("worker-a"), move |task: &Task, _: &Context| {
        announce(&started, task);
        held.wait();
        Ok(upper(task))
    });
    recv(&started_rx);

    let b_runs = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&b_runs);
    let b = h.spawn(h.config("worker-b"), move |task: &Task, _: &Context| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(upper(task))
    });

    // Three times the claim threshold: without the heartbeat, B would claim it...
    h.advance(Duration::from_secs(6));
    assert_eq!(b_runs.load(Ordering::SeqCst), 0, "the other worker never ran the task");
    let pending = h.pending(id).expect("the task is still pending");
    assert_eq!(pending.consumer, "worker-a");
    assert_eq!(pending.deliveries, 1);
    assert!(
        pending.idle < Duration::from_secs(2),
        "the lease was renewed, idle {:?}",
        pending.idle
    );

    gate.open();
    h.eventually("the result", || h.results().len() == 1);
    h.stop(a);
    h.stop(b);
    assert_eq!(h.results()[0].worker_id(), Some("worker-a"));
    assert_eq!(b_runs.load(Ordering::SeqCst), 0);
}

pub fn dead_workers_task_is_claimed(h: &Harness) {
    let id = h.send(&text_task("app_orphan", "orphan"));
    // A worker that read the task and died: it never renews the lease...
    h.streams
        .xgroup_create(&h.tasks(), GROUP)
        .expect("the group is created");
    let read = h
        .streams
        .xreadgroup(&h.tasks(), GROUP, "dead-worker", 1, None)
        .expect("the dead worker reads");
    assert_eq!(read.len(), 1);

    let seen = Arc::new(Mutex::new(None));
    let record = Arc::clone(&seen);
    let b = h.spawn(h.config("worker-b"), move |task: &Task, context: &Context| {
        *record.lock().unwrap_or_else(PoisonError::into_inner) = Some((context.is_reclaimed(), context.deliveries()));
        Ok(upper(task))
    });
    assert!(h.results().is_empty(), "nothing is claimed before the threshold");
    h.advance(Duration::from_millis(2_300));
    h.eventually("the result", || h.results().len() == 1);
    h.stop(b);

    assert_eq!(*seen.lock().unwrap_or_else(PoisonError::into_inner), Some((true, 2)));
    let result = &h.results()[0];
    assert_eq!(result.task_id(), "app_orphan");
    assert_eq!(result.worker_id(), Some("worker-b"));
    assert!(h.pending(id).is_none());
    assert_eq!(h.streams.xlen(&h.tasks()).expect("xlen"), 0);
}

pub fn delivery_limit_stops_retries(h: &Harness) {
    let third = h.send(&text_task("app_third", "third"));
    let poison = h.send(&text_task("app_poison", "poison"));
    h.streams
        .xgroup_create(&h.tasks(), GROUP)
        .expect("the group is created");
    // Deliveries that died mid-task: two of the first, three of the second...
    h.streams
        .xreadgroup(&h.tasks(), GROUP, "dead-1", 2, None)
        .expect("the first deliveries");
    for (dead, ids) in [("dead-2", vec![third, poison]), ("dead-3", vec![poison])] {
        for id in ids {
            let claim = h
                .streams
                .xautoclaim(&h.tasks(), GROUP, dead, Duration::ZERO, id, 1)
                .expect("claim");
            assert_eq!(claim.claimed[0].id, id);
        }
    }
    assert_eq!(h.pending(third).map(|pending| pending.deliveries), Some(2));
    assert_eq!(h.pending(poison).map(|pending| pending.deliveries), Some(3));

    let calls = Arc::new(Mutex::new(Vec::new()));
    let counted = Arc::clone(&calls);
    // The default limit, 3: a task runs on deliveries 1, 2 and 3, and not on a fourth...
    let config = WorkerConfig {
        concurrency: 2,
        ..h.config("worker-b")
    };
    assert_eq!(config.max_deliveries, 3);
    let b = h.spawn(config, move |task: &Task, context: &Context| {
        counted
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((task.task_id().to_owned(), context.deliveries()));
        Ok(upper(task))
    });
    h.advance(Duration::from_millis(2_300));
    h.eventually("both results", || h.results().len() == 2);
    h.stop(b);

    let results: HashMap<String, TaskResult> = h
        .results()
        .into_iter()
        .map(|result| (result.task_id().to_owned(), result))
        .collect();
    assert!(results["app_third"].is_success(), "the third delivery runs");
    let result = &results["app_poison"];
    assert_eq!(result.status(), Status::Error);
    assert_eq!(result.error_type(), Some("max_deliveries_exceeded"));
    assert_eq!(
        result.error(),
        Some("delivered 4 times (max 3); earlier attempts died mid-task")
    );
    assert_eq!(result.model_id(), Some("42"));
    assert_eq!(
        *calls.lock().unwrap_or_else(PoisonError::into_inner),
        [("app_third".to_owned(), 3)],
        "the fourth delivery never ran"
    );
    assert!(h.pending(third).is_none() && h.pending(poison).is_none());
    assert_eq!(h.streams.xlen(&h.tasks()).expect("xlen"), 0);
}

pub fn panicking_handler_gets_an_error_result(h: &Harness) {
    h.send(&text_task("app_panics", "panic"));
    h.send(&text_task("app_fine", "fine"));
    let running = h.spawn(h.config("worker-1"), |task: &Task, _: &Context| {
        assert!(task.get("text_data") != Some("panic"), "the handler blew up on purpose");
        Ok(upper(task))
    });
    h.eventually("both results", || h.results().len() == 2);
    let report = h.stop(running);

    let results = h.results();
    let by_id: HashMap<&str, &TaskResult> = results.iter().map(|result| (result.task_id(), result)).collect();
    let panicked = by_id["app_panics"];
    assert_eq!(panicked.status(), Status::Error);
    assert_eq!(panicked.error_type(), Some("internal"));
    assert!(
        panicked
            .error()
            .is_some_and(|error| error.contains("the handler blew up on purpose")),
        "{panicked:?}"
    );
    assert_eq!(by_id["app_fine"].get("result"), Some("FINE"));
    assert_eq!(report.results, 2);
}

pub fn failures_and_invalid_entries_get_error_results(h: &Harness) {
    h.send(&text_task("app_unsupported", "x"));
    let missing = h.send_raw(&[(b"task_id", b"app_missing"), (b"v", b"1"), (b"text_data", b"no source")]);
    h.send_raw(&[(b"task_id", b"app_v2"), (b"v", b"2")]);
    h.send_raw(&[(b"task_id", b"app_bytes"), (b"text_data", &[0xff, 0xfe])]);
    // A `task_id` outside the rules is still answered, carried exactly as sent...
    h.send_raw(&[(b"task_id", b"a b"), (b"v", b"1")]);
    h.send_raw(&[(b"task_id", b"app:1"), (b"v", b"1")]);
    let long_id = "i".repeat(256);
    h.send_raw(&[(b"task_id", long_id.as_bytes()), (b"model_type", b"post")]);
    // No `task_id` to answer with: none, an empty one, one over 256 bytes or not UTF-8...
    let anonymous = h.send_raw(&[(b"v", b"1"), (b"text_data", b"no id")]);
    let empty = h.send_raw(&[(b"task_id", b""), (b"v", b"1")]);
    let too_long = "i".repeat(257);
    let over = h.send_raw(&[(b"task_id", too_long.as_bytes()), (b"v", b"1")]);
    let bytes = h.send_raw(&[(b"task_id", &[0xff, 0x31]), (b"v", b"1")]);
    let running = h.spawn(h.config("worker-1"), |_: &Task, _: &Context| {
        Err(Failure::new("unsupported_model", "no model `x`")
            .model_name("x")
            .field("supported_models", "[\"example/model-a\"]"))
    });
    h.eventually("seven results, and every entry removed", || {
        h.results().len() == 7 && h.streams.xlen(&h.tasks()).unwrap_or(1) == 0
    });
    h.stop(running);

    let results = h.results();
    let by_id: HashMap<&str, &TaskResult> = results.iter().map(|result| (result.task_id(), result)).collect();
    let unsupported = by_id["app_unsupported"];
    assert_eq!(unsupported.error_type(), Some("unsupported_model"));
    assert_eq!(unsupported.error(), Some("no model `x`"));
    assert_eq!(unsupported.model_name(), Some("x"));
    assert_eq!(unsupported.get("supported_models"), Some("[\"example/model-a\"]"));

    let missing_result = by_id["app_missing"];
    assert_eq!(missing_result.status(), Status::Error);
    assert_eq!(missing_result.error_type(), Some("invalid_task"));
    assert_eq!(
        (
            missing_result.model_type(),
            missing_result.model_id(),
            missing_result.task_name()
        ),
        (Some("unknown"), Some("unknown"), Some("unknown")),
        "a result always carries the echoes, `unknown` where the entry had none"
    );
    assert_eq!(
        missing_result.model_name(),
        Some(""),
        "`model_name` is as sent, here none"
    );
    assert!(
        missing_result
            .error()
            .is_some_and(|error| error.contains("`model_type`")),
        "{missing_result:?}"
    );
    assert!(h.pending(missing).is_none());

    assert!(
        by_id["app_v2"]
            .error()
            .is_some_and(|error| error.contains("version `2`"))
    );
    assert_eq!(by_id["app_v2"].error_type(), Some("unsupported_version"));
    assert!(
        by_id["app_bytes"]
            .error()
            .is_some_and(|error| error.contains("`text_data`"))
    );
    assert_eq!(by_id["app_bytes"].error_type(), Some("invalid_task"));
    for odd in ["a b", "app:1", long_id.as_str()] {
        assert_eq!(by_id[odd].error_type(), Some("invalid_task"), "{odd}");
        assert_eq!(by_id[odd].task_id(), odd, "the id exactly as sent");
    }
    assert_eq!(by_id[long_id.as_str()].model_type(), Some("post"));
    assert_eq!(by_id["a b"].model_type(), Some("unknown"));
    assert_eq!(
        results.len(),
        7,
        "the entries without a `task_id` to answer with get no result"
    );
    for id in [anonymous, empty, over, bytes] {
        assert!(h.pending(id).is_none(), "{id} is removed");
    }
    assert_eq!(
        h.streams.xlen(&h.tasks()).expect("xlen"),
        0,
        "every entry is acknowledged and deleted"
    );
}

pub fn results_go_where_the_task_says(h: &Harness) {
    let reply = h.key("reply");
    let reply_stream = format!("results:{}:text", reply.replace(':', "_"));
    let task = |id: &str| Task::builder("app", "post", "1").task_id(id);
    h.send(
        &task("app_routed")
            .reply_to(&reply_stream)
            .build()
            .expect("a valid task"),
    );
    h.send(&task("app_unnamed").build().expect("a valid task"));
    // A producer can't build this one; a worker runs it, but doesn't trust the key...
    let mut malformed = task("app_malformed").build().expect("a valid task").into_fields();
    malformed.insert(7, ("reply_to".to_owned(), "results:app:text:rpc:app_1".to_owned()));
    let pairs: Vec<(&[u8], &[u8])> = malformed.iter().map(|(k, v)| (k.as_bytes(), v.as_bytes())).collect();
    h.send_raw(&pairs);
    let runs = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&runs);
    // Routing is on by default: a worker honours a task's `reply_to`...
    let running = h.spawn(h.config("worker-1"), move |_: &Task, _: &Context| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(Reply::new())
    });
    h.eventually("the default stream's results", || h.results().len() == 2);
    h.eventually("every task acknowledged", || {
        h.streams.xlen(&h.tasks()).unwrap_or(1) == 0
    });
    let routed_results = Harness::new(Arc::clone(&h.streams), h.clock.clone(), "");
    h.eventually("the routed result", || {
        routed_results.results_of(&reply_stream).len() == 1
    });
    h.stop(running);
    assert_eq!(
        runs.load(Ordering::SeqCst),
        3,
        "the task with a malformed `reply_to` runs too"
    );
    let defaults: HashMap<String, TaskResult> = h
        .results()
        .into_iter()
        .map(|result| (result.task_id().to_owned(), result))
        .collect();
    assert!(
        defaults["app_unnamed"].is_success(),
        "a task with no `reply_to` goes to the default"
    );
    assert!(
        defaults["app_malformed"].is_success(),
        "a malformed `reply_to` falls back: the result goes to the default stream"
    );
    assert_eq!(routed_results.results_of(&reply_stream)[0].task_id(), "app_routed");

    // With routing turned off, `reply_to` is ignored...
    h.send(
        &task("app_unrouted")
            .reply_to(&reply_stream)
            .build()
            .expect("a valid task"),
    );
    let config = WorkerConfig {
        route_results_per_app: false,
        ..h.config("worker-2")
    };
    let running = h.spawn(config, |_: &Task, _: &Context| Ok(Reply::new()));
    h.eventually("the unrouted result", || h.results().len() == 3);
    h.stop(running);
    assert_eq!(h.results()[2].task_id(), "app_unrouted");
}

pub fn shutdown_releases_running_tasks(h: &Harness) {
    let gate = Arc::new(Gate::default());
    let (started, started_rx) = started_channel();
    let (finished, finished_rx) = started_channel();
    let held = Arc::clone(&gate);
    h.send(&text_task("app_quick", "quick"));
    let slow_1 = h.send(&text_task("app_slow_1", "slow"));
    let slow_2 = h.send(&text_task("app_slow_2", "slow"));
    let config = WorkerConfig {
        concurrency: 2,
        ..h.config("worker-a")
    };
    let a = h.spawn(config, move |task: &Task, _: &Context| {
        if task.get("text_data") == Some("slow") {
            announce(&started, task);
            held.wait();
            announce(&finished, task);
        }
        Ok(upper(task))
    });
    let mut running = HashSet::from([recv(&started_rx), recv(&started_rx)]);
    assert_eq!(running.len(), 2);
    h.eventually("the quick result", || h.results().len() == 1);

    let report = h.stop(a);
    assert_eq!(report.results, 1);
    let released: HashSet<EntryId> = report.released.iter().copied().collect();
    assert_eq!(released, HashSet::from([slow_1, slow_2]));
    for id in [slow_1, slow_2] {
        let pending = h.pending(id).expect("a released task stays pending");
        assert_eq!(pending.consumer, "worker-a");
        assert!(
            pending.idle >= Duration::from_secs(2),
            "released for an immediate claim, idle {:?}",
            pending.idle
        );
        assert_eq!(pending.deliveries, 1);
    }

    // Another worker takes both over at once, without waiting out the threshold...
    let seen = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&seen);
    let b = h.spawn(
        WorkerConfig {
            concurrency: 2,
            ..h.config("worker-b")
        },
        move |task: &Task, context: &Context| {
            record
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push((context.is_reclaimed(), context.deliveries()));
            Ok(upper(task))
        },
    );
    h.eventually("the released tasks' results", || h.results().len() == 3);
    h.stop(b);
    assert_eq!(
        *seen.lock().unwrap_or_else(PoisonError::into_inner),
        [(true, 2), (true, 2)]
    );

    // The first worker's handlers return late; their results are discarded...
    gate.open();
    running.remove(&recv(&finished_rx));
    running.remove(&recv(&finished_rx));
    assert!(running.is_empty());
    thread::sleep(Duration::from_millis(50));
    let results = h.results();
    assert_eq!(results.len(), 3);
    for result in results.iter().filter(|result| result.task_id() != "app_quick") {
        assert_eq!(result.worker_id(), Some("worker-b"));
    }
    assert_eq!(h.streams.xlen(&h.tasks()).expect("xlen"), 0);
}

pub fn workers_never_run_an_entry_twice(h: &Harness) {
    const TASKS: usize = 24;
    let running_now = Arc::new(Mutex::new(HashSet::new()));
    let runs = Arc::new(Mutex::new(HashMap::<String, usize>::new()));
    let overlap = Arc::new(AtomicBool::new(false));
    let finished = Arc::new(AtomicU64::new(0));
    for n in 0..TASKS {
        h.send(&text_task(&format!("app_many_{n}"), "many"));
    }
    let workers: Vec<Running> = ["worker-1", "worker-2", "worker-3"]
        .into_iter()
        .map(|consumer| {
            let (running_now, runs, overlap, finished) = (
                Arc::clone(&running_now),
                Arc::clone(&runs),
                Arc::clone(&overlap),
                Arc::clone(&finished),
            );
            h.spawn(
                WorkerConfig {
                    concurrency: 2,
                    ..h.config(consumer)
                },
                move |task: &Task, _: &Context| {
                    let id = task.task_id().to_owned();
                    if !running_now
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(id.clone())
                    {
                        overlap.store(true, Ordering::SeqCst);
                    }
                    *runs
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .entry(id.clone())
                        .or_default() += 1;
                    thread::sleep(Duration::from_millis(5));
                    running_now.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
                    finished.fetch_add(1, Ordering::SeqCst);
                    Ok(upper(task))
                },
            )
        })
        .collect();
    // Time runs fast while the tasks do: only the heartbeat keeps them from being claimed...
    let started = Instant::now();
    while h.results().len() < TASKS {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "timed out waiting for every result"
        );
        h.advance(Duration::from_millis(300));
    }
    for running in workers {
        h.stop(running);
    }
    assert!(!overlap.load(Ordering::SeqCst), "no entry ran on two workers at once");
    let runs = runs.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(runs.len(), TASKS);
    assert!(
        runs.values().all(|&count| count == 1),
        "every task ran exactly once: {runs:?}"
    );
    let ids: HashSet<String> = h.results().iter().map(|result| result.task_id().to_owned()).collect();
    assert_eq!(ids.len(), TASKS);
    assert_eq!(h.results().len(), TASKS);
    assert_eq!(h.streams.xlen(&h.tasks()).expect("xlen"), 0);
}

/// What [`Renewals`] does with a consumer's next lease renewal.
enum Mode {
    /// Send it on.
    Pass,
    /// Fail it, as a heartbeat that never reaches the server.
    Stall,
    /// Run the hook, then send it on.
    Hook(Box<dyn FnOnce() + Send>),
}

/// Streams that pass every command through, but let a scenario stall one consumer's lease
/// renewals or run a hook at the next one, and record what each renewal of its found.
pub struct Renewals {
    inner: Arc<dyn Streams>,
    consumer: String,
    mode: Mutex<Mode>,
    lost: Mutex<Vec<LostLease>>,
    /// Fail every `XADD`, as a result stream that can't be reached.
    writes_fail: AtomicBool,
    /// How many `XADD`s failed so.
    failed_writes: AtomicUsize,
    /// How many of the next `XDEL`s fail, as a connection that drops after an `XACK`.
    pub deletes_fail: Mutex<usize>,
    /// How many of the next acknowledgements fail before reaching the server.
    pub acks_fail: Mutex<usize>,
    /// How many of the consumer's renewals were stalled.
    stalled: AtomicUsize,
}

impl Renewals {
    pub fn new(inner: Arc<dyn Streams>, consumer: &str) -> Arc<Self> {
        Arc::new(Self {
            inner,
            consumer: consumer.to_owned(),
            mode: Mutex::new(Mode::Pass),
            lost: Mutex::new(Vec::new()),
            writes_fail: AtomicBool::new(false),
            failed_writes: AtomicUsize::new(0),
            deletes_fail: Mutex::new(0),
            acks_fail: Mutex::new(0),
            stalled: AtomicUsize::new(0),
        })
    }

    fn set(&self, mode: Mode) {
        *self.mode.lock().unwrap_or_else(PoisonError::into_inner) = mode;
    }

    /// The renewals of the consumer that found its lease lost, in order.
    pub fn lost(&self) -> Vec<LostLease> {
        self.lost.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl std::fmt::Debug for Renewals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Renewals")
            .field("consumer", &self.consumer)
            .finish_non_exhaustive()
    }
}

impl Streams for Renewals {
    fn xadd(&self, stream: &str, fields: &[(&[u8], &[u8])]) -> legit_streams::Result<EntryId> {
        if self.writes_fail.load(Ordering::SeqCst) {
            self.failed_writes.fetch_add(1, Ordering::SeqCst);
            return Err(Error::Redis("the result stream can't be reached".to_owned()));
        }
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
        let mut left = self.deletes_fail.lock().unwrap_or_else(PoisonError::into_inner);
        if *left > 0 {
            *left -= 1;
            return Err(Error::Redis("the connection dropped".to_owned()));
        }
        drop(left);
        self.inner.xdel(stream, ids)
    }

    /// Two commands, as on a server, so the acknowledgement can land and the deletion fail.
    fn xack_xdel(&self, stream: &str, group: &str, ids: &[EntryId]) -> legit_streams::Result<()> {
        let mut left = self.acks_fail.lock().unwrap_or_else(PoisonError::into_inner);
        if *left > 0 {
            *left -= 1;
            return Err(Error::Redis("the connection dropped".to_owned()));
        }
        drop(left);
        self.inner.xack(stream, group, ids)?;
        self.xdel(stream, ids)?;
        Ok(())
    }

    fn xgroup_delconsumer(&self, stream: &str, group: &str, consumer: &str) -> legit_streams::Result<u64> {
        self.inner.xgroup_delconsumer(stream, group, consumer)
    }

    fn renew_lease(&self, stream: &str, group: &str, consumer: &str, id: EntryId) -> legit_streams::Result<Renewal> {
        if consumer == self.consumer {
            let mode = std::mem::replace(
                &mut *self.mode.lock().unwrap_or_else(PoisonError::into_inner),
                Mode::Pass,
            );
            match mode {
                Mode::Pass => {}
                Mode::Stall => {
                    self.set(Mode::Stall);
                    self.stalled.fetch_add(1, Ordering::SeqCst);
                    return Err(Error::Redis("the heartbeat stalled".to_owned()));
                }
                Mode::Hook(hook) => hook(),
            }
        }
        let renewal = self.inner.renew_lease(stream, group, consumer, id);
        if consumer == self.consumer
            && let Ok(Renewal::Lost(lost)) = renewal
        {
            self.lost.lock().unwrap_or_else(PoisonError::into_inner).push(lost);
        }
        renewal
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
}

/// Wait, in real time and without moving the clock, until `id` is pending for `consumer`.
fn wait_for_owner(streams: &dyn Streams, stream: &str, id: EntryId, consumer: &str) {
    let started = Instant::now();
    while streams
        .xpending_entry(stream, GROUP, id)
        .ok()
        .flatten()
        .is_none_or(|pending| pending.consumer != consumer)
    {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "{consumer} never claimed the entry"
        );
        thread::sleep(Duration::from_millis(1));
    }
}

/// Worker A runs a task, and its heartbeat stalls past the claim threshold, so worker B claims the
/// task. A's next renewal runs with B's claim landing just before it.
///
/// That is where the window was. The heartbeat used to renew in two commands: it read the
/// entry's owner, then claimed the entry with `XCLAIM … 0 <id> JUSTID`. With B's claim between the
/// two, A read itself as the owner and its `XCLAIM` took the entry straight back from B: both ran
/// the task, each holding what it believed was the lease, and B's next heartbeat found the entry
/// gone from it. Now the check and the renewal are one step on the server, so a claim lands before
/// the renewal or after it, never between: here A finds the lease lost, writes nothing, and B's
/// run stands.
pub fn renewal_after_another_claim_loses_the_lease(h: &Harness) {
    let id = h.send(&text_task("app_contested", "contested"));
    let renewals = Renewals::new(Arc::clone(&h.streams), "worker-a");
    let (started_a, started_a_rx) = started_channel();
    let (gate_a, gate_b) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
    let lost_a = Arc::new(Mutex::new(None));
    let (held, record) = (Arc::clone(&gate_a), Arc::clone(&lost_a));
    let a = Worker::new(
        h.config("worker-a"),
        Arc::clone(&renewals),
        move |task: &Task, context: &Context| {
            announce(&started_a, task);
            held.wait();
            *record.lock().unwrap_or_else(PoisonError::into_inner) = Some(context.is_lease_lost());
            Ok(upper(task))
        },
    )
    .expect("the settings are valid")
    .clock(h.clock.clone())
    .spawn()
    .expect("worker A starts");
    recv(&started_a_rx);

    // A stalls: its renewals don't reach the server while the entry sits idle past the threshold...
    renewals.set(Mode::Stall);
    h.advance(Duration::from_millis(2_500));
    assert_eq!(
        h.pending(id).map(|pending| pending.consumer),
        Some("worker-a".to_owned())
    );

    // ...then B starts and claims the entry just before A's next renewal runs.
    let (started_b, started_b_rx) = started_channel();
    let b_running = Arc::new(Mutex::new(None));
    let hook = {
        let (streams, clock, config) = (Arc::clone(&h.streams), h.clock.clone(), h.config("worker-b"));
        let (b_slot, held) = (Arc::clone(&b_running), Arc::clone(&gate_b));
        let stream = h.tasks();
        move || {
            let b = Worker::new(config, Arc::clone(&streams), move |task: &Task, _: &Context| {
                announce(&started_b, task);
                held.wait();
                Ok(upper(task))
            })
            .expect("the settings are valid")
            .clock(clock)
            .spawn()
            .expect("worker B starts");
            *b_slot.lock().unwrap_or_else(PoisonError::into_inner) = Some(b);
            wait_for_owner(streams.as_ref(), &stream, id, "worker-b");
        }
    };
    renewals.set(Mode::Hook(Box::new(hook)));
    h.advance(Duration::from_millis(500));
    h.eventually("A's renewal", || !renewals.lost().is_empty());
    assert_eq!(renewals.lost()[0], LostLease::OtherConsumer);
    assert_eq!(recv(&started_b_rx), "app_contested", "B runs the task");
    assert_eq!(
        h.pending(id).map(|pending| pending.consumer),
        Some("worker-b".to_owned()),
        "A's renewal didn't take the entry back"
    );

    gate_a.open();
    h.eventually("A's handler", || {
        lost_a.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    });
    assert_eq!(*lost_a.lock().unwrap_or_else(PoisonError::into_inner), Some(true));
    let report_a = h.stop(a);
    assert_eq!(report_a.results, 0, "A wrote no result");
    assert!(h.results().is_empty());
    assert_eq!(
        h.pending(id).map(|pending| pending.consumer),
        Some("worker-b".to_owned())
    );

    gate_b.open();
    h.eventually("B's result", || h.results().len() == 1);
    let b = b_running
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
        .expect("B was started");
    let report_b = h.stop(b);
    assert_eq!(report_b.results, 1);
    let result = &h.results()[0];
    assert_eq!(result.worker_id(), Some("worker-b"));
    assert_eq!(result.get("result"), Some("CONTESTED"));
    assert!(h.pending(id).is_none());
}

/// Worker A's handler finishes after worker B claimed its task, before A's next heartbeat could
/// notice. The renewal A makes right before it writes a result finds the lease lost, so A writes
/// nothing and leaves the entry to B. Before that renewal, A wrote its result and acknowledged
/// the entry under B, whose own result was then discarded.
pub fn no_result_once_the_lease_is_lost(h: &Harness) {
    let id = h.send(&text_task("app_late", "late"));
    let renewals = Renewals::new(Arc::clone(&h.streams), "worker-a");
    let (started_a, started_a_rx) = started_channel();
    let (gate_a, gate_b) = (Arc::new(Gate::default()), Arc::new(Gate::default()));
    let held = Arc::clone(&gate_a);
    let a = Worker::new(
        h.config("worker-a"),
        Arc::clone(&renewals),
        move |task: &Task, _: &Context| {
            announce(&started_a, task);
            held.wait();
            Ok(upper(task))
        },
    )
    .expect("the settings are valid")
    .clock(h.clock.clone())
    .spawn()
    .expect("worker A starts");
    recv(&started_a_rx);
    // A stalls past the threshold, and B claims the task...
    renewals.set(Mode::Stall);
    h.advance(Duration::from_millis(2_500));
    let (started_b, started_b_rx) = started_channel();
    let held = Arc::clone(&gate_b);
    let b = h.spawn(h.config("worker-b"), move |task: &Task, _: &Context| {
        announce(&started_b, task);
        held.wait();
        Ok(upper(task))
    });
    assert_eq!(recv(&started_b_rx), "app_late", "B claimed the task");
    renewals.set(Mode::Pass);

    // A's handler returns. On a manual clock no heartbeat runs before A's write, so the renewal
    // that finds the lease lost is the one right before it...
    gate_a.open();
    h.eventually("A's renewal before its write", || !renewals.lost().is_empty());
    assert_eq!(renewals.lost()[0], LostLease::OtherConsumer);
    let report_a = h.stop(a);
    assert_eq!(report_a.results, 0, "A wrote no result");
    assert!(h.results().is_empty());
    assert_eq!(
        h.pending(id).map(|pending| pending.consumer),
        Some("worker-b".to_owned())
    );

    gate_b.open();
    h.eventually("B's result", || h.results().len() == 1);
    assert_eq!(h.stop(b).results, 1);
    assert_eq!(h.results()[0].worker_id(), Some("worker-b"));
    assert!(h.pending(id).is_none());
}

/// Worker A has run its task, but its result stream can't be reached and its renewals don't reach
/// the server, so it keeps retrying the write while the entry sits idle past the threshold, and
/// worker B claims the task. Each try first renews the lease a few times, then goes ahead with its
/// state unknown. When A's connection recovers, its next try checks the lease first, finds it
/// lost, and stops: A writes nothing and acknowledges nothing, and B's run stands. Before, A
/// renewed once before the first try only: its retries wrote its result and then acknowledged and
/// deleted the entry B was running.
pub fn no_retry_once_the_lease_is_lost(h: &Harness) {
    let renewals = Renewals::new(Arc::clone(&h.streams), "worker-a");
    renewals.set(Mode::Stall);
    renewals.writes_fail.store(true, Ordering::SeqCst);
    let id = h.send(&text_task("app_retried", "retried"));
    let config = WorkerConfig {
        flush_attempts: 10_000,
        flush_backoff: Duration::from_millis(10),
        ..h.config("worker-a")
    };
    let a = Worker::new(config, Arc::clone(&renewals), |task: &Task, _: &Context| {
        Ok(upper(task))
    })
    .expect("the settings are valid")
    .clock(h.clock.clone())
    .spawn()
    .expect("worker A starts");
    // A renews again, pausing, before it goes ahead with the lease's state unknown...
    h.advance_until("A's first failed write", Duration::from_millis(100), || {
        renewals.failed_writes.load(Ordering::SeqCst) > 0
    });

    // A retries while the entry sits idle past the threshold, and B claims it...
    h.advance(Duration::from_millis(2_500));
    let (started_b, started_b_rx) = started_channel();
    let gate_b = Arc::new(Gate::default());
    let held = Arc::clone(&gate_b);
    let b = h.spawn(h.config("worker-b"), move |task: &Task, _: &Context| {
        announce(&started_b, task);
        held.wait();
        Ok(upper(task))
    });
    assert_eq!(recv(&started_b_rx), "app_retried", "B claimed the task");

    // ...then A's connection recovers, and its next try finds the lease lost.
    renewals.set(Mode::Pass);
    renewals.writes_fail.store(false, Ordering::SeqCst);
    h.advance(Duration::from_millis(1_000));
    h.eventually("A to find the lease lost", || !renewals.lost().is_empty());
    let report_a = h.stop(a);
    assert_eq!(report_a.results, 0, "A wrote no result");
    assert_eq!(
        report_a.lease_unknown, 1,
        "A went ahead with the lease unknown, counted once"
    );
    assert!(h.results().is_empty());
    assert_eq!(
        h.pending(id).map(|pending| pending.consumer),
        Some("worker-b".to_owned())
    );

    gate_b.open();
    h.eventually("B's result", || h.results().len() == 1);
    assert_eq!(h.stop(b).results, 1);
    assert_eq!(h.results()[0].worker_id(), Some("worker-b"));
    assert!(h.pending(id).is_none());
}

/// Worker A has written its result, but its first acknowledgement fails, and while it waits to try
/// again its renewals don't reach the server, so worker B claims the task. A's heartbeat then
/// finds the lease lost. When A tries the acknowledgement again, its renewal fails once more and
/// says nothing; the loss A already knows stops the try, and B's entry stays B's. Before, a
/// retry after a sent acknowledgement went by the renewal alone, and acknowledged and deleted the
/// entry B was running.
pub fn no_acknowledgement_once_the_lease_is_known_lost(h: &Harness) {
    let renewals = Renewals::new(Arc::clone(&h.streams), "worker-a");
    *renewals.acks_fail.lock().unwrap_or_else(PoisonError::into_inner) = usize::MAX;
    let id = h.send(&text_task("app_acked", "acked"));
    let config = WorkerConfig {
        flush_attempts: 10,
        flush_backoff: Duration::from_secs(10),
        ..h.config("worker-a")
    };
    let a = Worker::new(config, Arc::clone(&renewals), |task: &Task, _: &Context| {
        Ok(upper(task))
    })
    .expect("the settings are valid")
    .clock(h.clock.clone())
    .spawn()
    .expect("worker A starts");
    h.eventually("A's result", || h.results().len() == 1);

    // A's renewals stall while it waits to try again, and B claims the task...
    renewals.set(Mode::Stall);
    h.advance(Duration::from_millis(2_500));
    let (started_b, started_b_rx) = started_channel();
    let gate_b = Arc::new(Gate::default());
    let held = Arc::clone(&gate_b);
    let b = h.spawn(h.config("worker-b"), move |task: &Task, _: &Context| {
        announce(&started_b, task);
        held.wait();
        Ok(upper(task))
    });
    assert_eq!(recv(&started_b_rx), "app_acked", "B claimed the task");

    // ...A's heartbeat finds the lease lost...
    renewals.set(Mode::Pass);
    h.advance(Duration::from_millis(600));
    h.eventually("A's heartbeat to find the lease lost", || !renewals.lost().is_empty());

    // ...and A's next try, whose renewal fails again, acknowledges nothing.
    renewals.set(Mode::Stall);
    *renewals.acks_fail.lock().unwrap_or_else(PoisonError::into_inner) = 0;
    h.advance(Duration::from_secs(10));
    let report_a = h.stop(a);
    assert_eq!(report_a.results, 1);
    assert_eq!(
        h.pending(id).map(|pending| pending.consumer),
        Some("worker-b".to_owned()),
        "B's entry wasn't acknowledged"
    );
    assert_eq!(h.streams.xlen(&h.tasks()).expect("xlen"), 1);

    gate_b.open();
    h.eventually("B's result", || h.results().len() == 2);
    assert_eq!(h.stop(b).results, 1);
    assert!(h.pending(id).is_none());
}

/// A task refused for being over the worker's limits is answered `invalid_task`, even when the
/// fields its result would echo are themselves over them, and the handler never runs; a handler's
/// own reply over the limits is still `result_too_large`.
pub fn oversized_task_is_invalid_task(h: &Harness) {
    let reply = h.key("reply");
    let reply_stream = format!("results:{}:text", reply.replace(':', "_"));
    // Within a producer's default bounds, over this worker's 1,024 bytes...
    h.send(
        &Task::builder("app", "post", "1")
            .task_id("app_large")
            .reply_to(&reply_stream)
            .field("metadata", "m".repeat(2_048))
            .build()
            .expect("a valid task"),
    );
    h.send(
        &Task::builder("app", "post", "2")
            .task_id("app_large_reply")
            .field("metadata", "m")
            .build()
            .expect("a valid task"),
    );
    let ran = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&ran);
    let config = WorkerConfig {
        limits: legit_streams::Limits {
            max_entry_bytes: 1_024,
            ..legit_streams::Limits::default()
        },
        ..h.config("worker-1")
    };
    let running = h.spawn(config, move |task: &Task, _: &Context| {
        record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(task.task_id().to_owned());
        Ok(Reply::new().field("result", "x".repeat(2_048)))
    });
    let routed = Harness::new(Arc::clone(&h.streams), h.clock.clone(), "");
    h.eventually("both results, and every entry removed", || {
        routed.results_of(&reply_stream).len() == 1
            && h.results().len() == 1
            && h.streams.xlen(&h.tasks()).unwrap_or(1) == 0
    });
    h.stop(running);
    assert_eq!(
        *ran.lock().unwrap_or_else(PoisonError::into_inner),
        ["app_large_reply"],
        "the task over the limits isn't run"
    );

    let refused = &routed.results_of(&reply_stream)[0];
    assert_eq!(refused.task_id(), "app_large");
    assert_eq!(refused.status(), Status::Error);
    assert_eq!(refused.error_type(), Some("invalid_task"), "{refused:?}");
    assert!(
        refused.error().is_some_and(|error| error.contains("entry bytes")),
        "the refusal keeps its own message: {refused:?}"
    );
    assert_eq!(refused.get("metadata"), None, "the oversized echo is dropped");
    assert_eq!((refused.model_type(), refused.model_id()), (Some("post"), Some("1")));

    let too_large = &h.results()[0];
    assert_eq!(too_large.task_id(), "app_large_reply");
    assert_eq!(too_large.error_type(), Some("result_too_large"), "{too_large:?}");
    assert_eq!(too_large.get("result"), None);
    assert_eq!(too_large.get("metadata"), Some("m"), "a small echo stays");
}

/// The pending record of `id` in the scenario's group, or `None` while the group is gone.
fn pending_if_grouped(h: &Harness, id: EntryId) -> Option<Pending> {
    h.streams.xpending_entry(&h.tasks(), GROUP, id).ok().flatten()
}

/// An operator destroys the group while a handler runs. The worker's next read finds `NOGROUP`,
/// makes the group again from `0`, and reads the running entry again: it isn't started a second
/// time, the running handler holds the lease again, even when a heartbeat found it lost while the
/// group was gone, and its result is written once. Before, the second delivery started a second
/// handler, and the first was no longer tracked by the stop or the concurrency count.
pub fn group_destroyed_under_a_running_handler(h: &Harness) {
    let id = h.send(&text_task("app_regrouped", "regrouped"));
    let runs = Arc::new(AtomicUsize::new(0));
    let (started, started_rx) = started_channel();
    let gate = Arc::new(Gate::default());
    let (counted, held) = (Arc::clone(&runs), Arc::clone(&gate));
    // A free slot, so the worker reads while the handler runs...
    let config = WorkerConfig {
        concurrency: 2,
        ..h.config("worker-a")
    };
    let a = h.spawn(config, move |task: &Task, _: &Context| {
        counted.fetch_add(1, Ordering::SeqCst);
        announce(&started, task);
        held.wait();
        Ok(upper(task))
    });
    assert_eq!(recv(&started_rx), "app_regrouped");

    h.destroy_group(&h.tasks(), GROUP);
    h.advance_until("the entry delivered again", Duration::from_millis(100), || {
        pending_if_grouped(h, id).is_some_and(|pending| pending.consumer == "worker-a")
    });
    // Heartbeats and reads go on; still one run...
    h.advance(Duration::from_millis(1_200));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "the handler wasn't started a second time"
    );

    gate.open();
    h.eventually("the result", || h.results().len() == 1);
    let report = h.stop(a);
    assert_eq!(report.results, 1);
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(h.results().len(), 1, "one result");
    assert_eq!(h.results()[0].get("result"), Some("REGROUPED"));
    assert!(pending_if_grouped(h, id).is_none());
    assert_eq!(h.streams.xlen(&h.tasks()).expect("xlen"), 0);
}

/// Another worker claims a task between its delivery and the renewal right before its handler
/// would start. The handler never starts, nothing is written, and the task is left to its owner.
/// Before, the renewal found the lease lost and the handler started anyway.
pub fn lease_lost_before_the_handler_starts(h: &Harness) {
    let id = h.send(&text_task("app_taken", "taken"));
    let renewals = Renewals::new(Arc::clone(&h.streams), "worker-a");
    let (streams, tasks) = (Arc::clone(&h.streams), h.tasks());
    renewals.set(Mode::Hook(Box::new(move || {
        let taken = streams
            .xclaim_justid(&tasks, GROUP, "worker-b", &[id], None)
            .expect("B takes the entry");
        assert_eq!(taken, [id]);
    })));
    let runs = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&runs);
    let a = Worker::new(
        h.config("worker-a"),
        Arc::clone(&renewals),
        move |task: &Task, _: &Context| {
            counted.fetch_add(1, Ordering::SeqCst);
            Ok(upper(task))
        },
    )
    .expect("the settings are valid")
    .clock(h.clock.clone())
    .spawn()
    .expect("worker A starts");
    h.eventually("A's renewal before the handler", || !renewals.lost().is_empty());
    assert_eq!(renewals.lost()[0], LostLease::OtherConsumer);
    let report = h.stop(a);
    assert_eq!(runs.load(Ordering::SeqCst), 0, "the handler never started");
    assert_eq!(report.results, 0);
    assert!(h.results().is_empty());
    assert_eq!(
        h.pending(id).map(|pending| pending.consumer),
        Some("worker-b".to_owned()),
        "the task is left to its owner"
    );
    assert_eq!(h.streams.xlen(&h.tasks()).expect("xlen"), 1);
}

/// A task finishes while its worker's renewals get no answer. Right before the write, the worker
/// renews again, a few times, pausing in between, and then goes ahead with the lease's state
/// unknown: the result is written, at least once as the contract has it, the task acknowledged,
/// and the task counted in the report. Before, one renewal without an answer was enough to go
/// ahead, and nothing counted it.
pub fn unknown_lease_is_retried_then_written(h: &Harness) {
    let id = h.send(&text_task("app_unknown", "unknown"));
    let renewals = Renewals::new(Arc::clone(&h.streams), "worker-a");
    let (started, started_rx) = started_channel();
    let gate = Arc::new(Gate::default());
    let held = Arc::clone(&gate);
    let a = Worker::new(
        h.config("worker-a"),
        Arc::clone(&renewals),
        move |task: &Task, _: &Context| {
            announce(&started, task);
            held.wait();
            Ok(upper(task))
        },
    )
    .expect("the settings are valid")
    .clock(h.clock.clone())
    .spawn()
    .expect("worker A starts");
    assert_eq!(recv(&started_rx), "app_unknown");

    renewals.set(Mode::Stall);
    gate.open();
    h.advance_until("the result", Duration::from_millis(100), || h.results().len() == 1);
    assert!(
        renewals.stalled.load(Ordering::SeqCst) >= 4,
        "the renewal before the write was tried four times"
    );
    h.advance_until("the acknowledgement", Duration::from_millis(100), || {
        pending_if_grouped(h, id).is_none()
    });
    renewals.set(Mode::Pass);
    let report = h.stop(a);
    assert_eq!(report.results, 1);
    assert_eq!(
        report.lease_unknown, 1,
        "counted once, for its write and its acknowledgement"
    );
    assert_eq!(h.results()[0].get("result"), Some("UNKNOWN"));
    assert_eq!(h.streams.xlen(&h.tasks()).expect("xlen"), 0);
}
