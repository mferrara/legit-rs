//! Fast-lane scenarios written against the crate's public API only, so they run twice: on the
//! in-memory double with a manual clock (`tests/fast.rs`), and on a real Redis server with the
//! system clock, from a smoke tool outside the crate that includes this file by path.
//!
//! Reply keys live 1 s and reads block 100 ms, so the real-server run takes seconds.

#![allow(dead_code, reason = "each binary that includes this file uses part of it")]

use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use legit_streams::{
    AutoClaim, Context, Entry, EntryId, Error, FastCaller, FastWorker, FastWorkerConfig, Handler, Pending, Renewal,
    Reply, Running, Status, Streams, Task, TaskResult, Worker, WorkerConfig, rpc_reply_to,
};

use crate::scenarios::{GROUP, Harness, Scenario};

/// How long a reply key lives in the scenarios.
pub const REPLY_TTL: Duration = Duration::from_secs(1);

/// Every fast-lane scenario, by name.
pub const FAST: &[(&str, Scenario)] = &[
    ("a call answered in time", answered_in_time),
    ("a call past its deadline", past_its_deadline),
    ("a reply that lands before the caller reads", reply_before_the_read),
    ("an unread reply key expires, renewed by each reply", reply_key_expires),
    (
        "a caller that gives up leaves no late reply beyond the key's expiry",
        late_reply_expires,
    ),
    ("a worker stopped mid-call", stopped_mid_call),
    (
        "fast work completes while every bulk slot is busy",
        fast_while_bulk_is_busy,
    ),
    ("hostile reply keys get no answer", hostile_reply_keys),
    ("failures get error replies", failures_get_error_replies),
    (
        "a request over the limits is invalid_task, however large its echoes",
        oversized_request_is_invalid_task,
    ),
    (
        "a group destroyed under a running fast handler: one run, one reply",
        group_destroyed_under_a_running_fast_handler,
    ),
];

/// The kind of the scenarios' fast lane: its reply keys are `results:<app>:text:rpc:…`.
pub const KIND: &str = "text";

/// The application name of a scenario's tasks: `app` on the double, and on a shared server
/// `smoke-` and the digits of the scenario's key prefix, which keep its reply keys apart from
/// another run's and stay within the 32 characters an application name may have.
pub fn app(h: &Harness) -> String {
    let prefix = h.key("");
    if prefix.is_empty() {
        return "app".to_owned();
    }
    let digits: Vec<String> = prefix
        .split(|c: char| !c.is_ascii_digit())
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    format!("smoke-{}", digits.join("_"))
}

/// The scenario's fast task stream.
pub fn fast_stream(h: &Harness) -> String {
    h.key("tasks:fast")
}

/// A fast worker's settings with the scenario timings.
pub fn fast_config(h: &Harness, consumer: &str) -> FastWorkerConfig {
    FastWorkerConfig {
        read_block: Duration::from_millis(100),
        reply_ttl: REPLY_TTL,
        ..FastWorkerConfig::new(fast_stream(h), GROUP, consumer, KIND)
    }
}

pub fn spawn_fast(h: &Harness, config: FastWorkerConfig, handler: impl Handler) -> Running {
    FastWorker::new(config, Arc::clone(&h.streams), handler)
        .expect("the settings are valid")
        .clock(h.clock.clone())
        .spawn()
        .expect("the worker starts")
}

pub fn caller(h: &Harness) -> FastCaller {
    FastCaller::new(Arc::clone(&h.streams), fast_stream(h), KIND).clock(h.clock.clone())
}

/// A fast task for this scenario's application.
pub fn query(h: &Harness, text: &str) -> Task {
    Task::builder(app(h), "query", "0")
        .task_name("query")
        .field("embed_role", "query")
        .field("text_data", text)
        .build()
        .expect("a valid task")
}

/// A task's reply key.
pub fn reply_key(task: &Task) -> String {
    rpc_reply_to(task.source(), KIND, task.task_id())
}

/// Add a fast request by hand, as a caller other than [`FastCaller`] would: the task, its reply
/// key and, when given, a deadline.
pub fn send_request(h: &Harness, task: &Task, deadline_ms: Option<String>) -> EntryId {
    let mut fields: Vec<(String, String)> = task.fields().to_vec();
    let at = fields.iter().position(|(name, _)| name == "v").expect("a `v` field") + 1;
    fields.insert(at, ("reply_to".to_owned(), reply_key(task)));
    if let Some(deadline_ms) = deadline_ms {
        fields.push(("deadline_ms".to_owned(), deadline_ms));
    }
    let pairs: Vec<(&[u8], &[u8])> = fields.iter().map(|(k, v)| (k.as_bytes(), v.as_bytes())).collect();
    h.streams.xadd(&fast_stream(h), &pairs).expect("the request is added")
}

/// Call on a thread of its own, moving a manual clock until the call returns.
pub fn call(h: &Harness, caller: &FastCaller, task: &Task, timeout: Duration) -> legit_streams::Result<TaskResult> {
    let caller = caller.clone();
    let task = task.clone();
    let call = thread::spawn(move || caller.call(&task, timeout));
    let started = Instant::now();
    while !call.is_finished() {
        assert!(started.elapsed() < Duration::from_secs(20), "the call never returned");
        if h.clock.is_manual() {
            h.clock.advance(Duration::from_millis(50));
        }
        thread::sleep(Duration::from_millis(1));
    }
    call.join().expect("the call didn't panic")
}

/// The entries on a reply key, read without a group.
pub fn replies(h: &Harness, key: &str) -> Vec<Entry> {
    h.streams
        .xread(key, EntryId::ZERO, 0, None)
        .expect("the reply key is read")
}

fn assert_fast_stream_is_clean(h: &Harness, consumer: &str) {
    assert_eq!(
        h.streams.xlen(&fast_stream(h)).expect("xlen"),
        0,
        "every fast entry is deleted"
    );
    let owned = h
        .streams
        .xpending_consumer(&fast_stream(h), GROUP, consumer, 100)
        .unwrap_or_default();
    assert!(owned.is_empty(), "nothing is left pending: {owned:?}");
}

fn upper(task: &Task) -> Reply {
    Reply::new().field("result", task.get("text_data").unwrap_or_default().to_uppercase())
}

/// A gate the test opens to let blocked handlers return.
#[derive(Default)]
pub struct Gate {
    open: Mutex<bool>,
    changed: Condvar,
}

impl Gate {
    pub fn wait(&self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        while !*open {
            open = self.changed.wait(open).unwrap_or_else(PoisonError::into_inner);
        }
    }

    pub fn open(&self) {
        *self.open.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_all();
    }
}

pub fn channel() -> (Arc<Mutex<Sender<String>>>, Receiver<String>) {
    let (sender, receiver) = mpsc::channel();
    (Arc::new(Mutex::new(sender)), receiver)
}

pub fn announce(sender: &Mutex<Sender<String>>, what: &str) {
    let _ = sender
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .send(what.to_owned());
}

#[track_caller]
pub fn recv(receiver: &Receiver<String>) -> String {
    receiver
        .recv_timeout(Duration::from_secs(10))
        .expect("a handler started")
}

pub fn answered_in_time(h: &Harness) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let running = spawn_fast(h, fast_config(h, "fast-1"), move |task: &Task, context: &Context| {
        counted.fetch_add(1, Ordering::SeqCst);
        assert_eq!(context.deliveries(), 1);
        assert!(!context.is_reclaimed());
        Ok(upper(task))
    });
    let task = query(h, "hello");
    let result = call(h, &caller(h), &task, Duration::from_secs(3)).expect("a reply in time");
    let report = h.stop(running);

    assert_eq!(result.task_id(), task.task_id());
    assert_eq!(result.status(), Status::Success);
    assert_eq!(result.get("result"), Some("HELLO"));
    assert_eq!(result.model_type(), Some("query"));
    assert_eq!(result.model_id(), Some("0"));
    assert_eq!(result.task_name(), Some("query"));
    assert_eq!(result.worker_id(), Some("fast-1"));
    assert!(result.processing_ms().is_some());
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        replies(h, &reply_key(&task)).is_empty(),
        "the caller deleted its reply key"
    );
    assert_fast_stream_is_clean(h, "fast-1");
    assert_eq!((report.results, report.expired, report.invalid), (1, 0, 0));
}

pub fn past_its_deadline(h: &Harness) {
    // No worker serves the lane: the caller times out, and takes its task back...
    let task = query(h, "nobody serves this");
    let started = h.clock.monotonic();
    let outcome = call(h, &caller(h), &task, Duration::from_millis(200));
    assert!(h.clock.monotonic() - started >= Duration::from_millis(200));
    assert_eq!(
        outcome,
        Err(Error::Timeout {
            task_id: task.task_id().to_owned(),
            timeout: Duration::from_millis(200)
        })
    );
    assert_eq!(
        h.streams.xlen(&fast_stream(h)).expect("xlen"),
        0,
        "the caller took its task back"
    );
    assert!(replies(h, &reply_key(&task)).is_empty());

    // A task the caller couldn't take back is past its deadline when a worker reads it: it's
    // deleted without running. One without a deadline still runs...
    let late = query(h, "too late");
    let past = h.clock.now_ms() - 1;
    send_request(h, &late, Some(past.to_string()));
    let timeless = query(h, "no deadline");
    send_request(h, &timeless, None);
    let ran = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&ran);
    let running = spawn_fast(h, fast_config(h, "fast-1"), move |task: &Task, _: &Context| {
        record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(task.get("text_data").unwrap_or_default().to_owned());
        Ok(upper(task))
    });
    h.eventually("the timeless task's reply", || {
        replies(h, &reply_key(&timeless)).len() == 1
    });
    h.eventually("both entries deleted", || {
        h.streams.xlen(&fast_stream(h)).unwrap_or_default() == 0
    });
    let report = h.stop(running);
    assert_eq!(*ran.lock().unwrap_or_else(PoisonError::into_inner), ["no deadline"]);
    assert!(replies(h, &reply_key(&late)).is_empty(), "no reply to an expired task");
    assert_eq!((report.results, report.expired), (1, 1));
    assert_fast_stream_is_clean(h, "fast-1");
}

/// Streams whose `XREAD` waits until its key holds an entry before reading: the reply is there
/// before the caller's read begins.
struct ReadsLate {
    inner: Arc<dyn Streams>,
    seen: Arc<Mutex<Option<u64>>>,
}

impl fmt::Debug for ReadsLate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadsLate").finish_non_exhaustive()
    }
}

impl Streams for ReadsLate {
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

    fn xread(
        &self,
        stream: &str,
        after: EntryId,
        count: usize,
        block: Option<Duration>,
    ) -> legit_streams::Result<Vec<Entry>> {
        let started = Instant::now();
        loop {
            let len = self.inner.xlen(stream)?;
            if len > 0 {
                *self.seen.lock().unwrap_or_else(PoisonError::into_inner) = Some(len);
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "the reply never came");
            thread::sleep(Duration::from_millis(1));
        }
        self.inner.xread(stream, after, count, block)
    }

    fn expire(&self, key: &str, ttl: Duration) -> legit_streams::Result<bool> {
        self.inner.expire(key, ttl)
    }

    fn del(&self, keys: &[&str]) -> legit_streams::Result<u64> {
        self.inner.del(keys)
    }
}

pub fn reply_before_the_read(h: &Harness) {
    let running = spawn_fast(h, fast_config(h, "fast-1"), |task: &Task, _: &Context| Ok(upper(task)));
    let seen = Arc::new(Mutex::new(None));
    let streams = ReadsLate {
        inner: Arc::clone(&h.streams),
        seen: Arc::clone(&seen),
    };
    let caller = FastCaller::new(streams, fast_stream(h), KIND).clock(h.clock.clone());
    let task = query(h, "early");
    let result = caller
        .call(&task, Duration::from_secs(5))
        .expect("the early reply is read");
    h.stop(running);
    assert_eq!(
        *seen.lock().unwrap_or_else(PoisonError::into_inner),
        Some(1),
        "the reply was on the key before the read began"
    );
    assert_eq!(result.task_id(), task.task_id());
    assert_eq!(result.get("result"), Some("EARLY"));
    assert!(replies(h, &reply_key(&task)).is_empty());
}

pub fn reply_key_expires(h: &Harness) {
    let running = spawn_fast(h, fast_config(h, "fast-1"), |task: &Task, _: &Context| Ok(upper(task)));
    // A reply no caller reads...
    let task = query(h, "unread");
    let key = reply_key(&task);
    send_request(h, &task, None);
    h.eventually("the reply", || replies(h, &key).len() == 1);

    // A second reply to the same key, from a task that reuses the id, sets the expiry again...
    h.advance(Duration::from_millis(600));
    assert_eq!(replies(h, &key).len(), 1, "alive within its expiry");
    send_request(h, &task, None);
    h.eventually("the second reply", || replies(h, &key).len() == 2);
    h.advance(Duration::from_millis(600));
    assert_eq!(replies(h, &key).len(), 2, "the second reply renewed the expiry");
    h.advance(Duration::from_millis(600));
    h.eventually("the key's expiry", || replies(h, &key).is_empty());
    assert_eq!(h.streams.xlen(&key).expect("xlen"), 0);
    let report = h.stop(running);
    assert_eq!(report.results, 2);
    assert_fast_stream_is_clean(h, "fast-1");
}

pub fn late_reply_expires(h: &Harness) {
    let gate = Arc::new(Gate::default());
    let held = Arc::clone(&gate);
    let (started, started_rx) = channel();
    let running = spawn_fast(h, fast_config(h, "fast-1"), move |task: &Task, _: &Context| {
        announce(&started, task.task_id());
        held.wait();
        Ok(upper(task))
    });
    let task = query(h, "slow");
    let key = reply_key(&task);
    let outcome = call(h, &caller(h), &task, Duration::from_millis(200));
    assert!(matches!(outcome, Err(Error::Timeout { .. })), "{outcome:?}");
    assert_eq!(
        recv(&started_rx),
        task.task_id(),
        "the worker took the task before the deadline"
    );
    assert!(replies(h, &key).is_empty(), "the caller deleted its key");

    // The handler finishes after the caller gave up: its reply lands, and expires...
    gate.open();
    h.eventually("the late reply", || replies(h, &key).len() == 1);
    h.advance(REPLY_TTL + Duration::from_millis(100));
    h.eventually("the late reply's expiry", || replies(h, &key).is_empty());
    let report = h.stop(running);
    assert_eq!(report.results, 1);
    assert_fast_stream_is_clean(h, "fast-1");
}

pub fn stopped_mid_call(h: &Harness) {
    let gate = Arc::new(Gate::default());
    let held = Arc::clone(&gate);
    let (started, started_rx) = channel();
    let config = FastWorkerConfig {
        concurrency: 2,
        ..fast_config(h, "fast-1")
    };
    let running = spawn_fast(h, config, move |task: &Task, context: &Context| {
        announce(&started, task.get("text_data").unwrap_or_default());
        held.wait();
        if task.get("text_data") == Some("abandon") {
            context.checkpoint()?;
        }
        Ok(upper(task))
    });
    let fast = caller(h);
    let finish = query(h, "finish");
    let abandon = query(h, "abandon");
    let finishing = {
        let fast = fast.clone();
        thread::spawn(move || fast.call(&finish, Duration::from_secs(10)))
    };
    let abandoning = thread::spawn(move || fast.call(&abandon, Duration::from_secs(2)));
    let mut seen = [recv(&started_rx), recv(&started_rx)];
    seen.sort();
    assert_eq!(seen, ["abandon", "finish"]);

    // Stopped while both run: each gets one reply, the one that abandons an `internal` error...
    running.stop();
    gate.open();
    let finished = finishing.join().expect("no panic").expect("answered despite the stop");
    assert_eq!(finished.get("result"), Some("FINISH"));
    let abandoned = abandoning
        .join()
        .expect("no panic")
        .expect("answered rather than left to time out");
    assert_eq!(abandoned.status(), Status::Error);
    assert_eq!(abandoned.error_type(), Some("internal"));
    assert_eq!(abandoned.error(), Some("the worker stopped before the task finished"));
    let report = h.stop(running);
    assert_eq!((report.results, report.abandoned), (2, 1));
    assert_fast_stream_is_clean(h, "fast-1");
}

/// One handler for both lanes: bulk tasks wait at the gate, fast ones don't.
struct Shared {
    gate: Gate,
    started: Mutex<Sender<String>>,
}

impl Shared {
    fn handle(&self, task: &Task) -> Reply {
        if task.get("text_data") == Some("bulk") {
            announce(&self.started, task.task_id());
            self.gate.wait();
        }
        upper(task)
    }
}

pub fn fast_while_bulk_is_busy(h: &Harness) {
    let (sender, started_rx) = mpsc::channel();
    let shared = Arc::new(Shared {
        gate: Gate::default(),
        started: Mutex::new(sender),
    });
    for n in 0..3 {
        h.send(
            &Task::builder("app", "post", n.to_string())
                .task_id(format!("app_bulk_{n}"))
                .field("text_data", "bulk")
                .build()
                .expect("a valid task"),
        );
    }
    let bulk_handler = Arc::clone(&shared);
    let bulk = Worker::new(
        WorkerConfig {
            concurrency: 2,
            ..h.config("bulk-1")
        },
        Arc::clone(&h.streams),
        move |task: &Task, _: &Context| Ok(bulk_handler.handle(task)),
    )
    .expect("valid settings")
    .clock(h.clock.clone())
    .spawn()
    .expect("the bulk worker starts");
    recv(&started_rx);
    recv(&started_rx);

    // Every bulk slot is busy, and a third bulk task waits; the fast lane answers anyway...
    let fast_handler = Arc::clone(&shared);
    let fast = spawn_fast(h, fast_config(h, "fast-1"), move |task: &Task, _: &Context| {
        Ok(fast_handler.handle(task))
    });
    let task = query(h, "quick");
    let result = call(h, &caller(h), &task, Duration::from_secs(5)).expect("the fast lane answers");
    assert_eq!(result.get("result"), Some("QUICK"));
    assert!(h.results().is_empty(), "no bulk task has finished");

    shared.gate.open();
    h.eventually("every bulk result", || h.results().len() == 3);
    h.stop(fast);
    h.stop(bulk);
}

/// A hostile case: its name, its `task_id` and its `reply_to`, if any.
type Hostile = (&'static str, Vec<u8>, Option<Vec<u8>>);

/// A task envelope with hostile `reply_to` and `task_id` values.
fn hostile(task_id: &[u8], reply_to: Option<&[u8]>) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut fields = vec![
        (b"task_id".to_vec(), task_id.to_vec()),
        (b"model_type".to_vec(), b"query".to_vec()),
        (b"model_id".to_vec(), b"0".to_vec()),
        (b"task_name".to_vec(), b"query".to_vec()),
        (b"model_name".to_vec(), Vec::new()),
        (b"source".to_vec(), b"app".to_vec()),
        (b"v".to_vec(), b"1".to_vec()),
    ];
    if let Some(reply_to) = reply_to {
        fields.push((b"reply_to".to_vec(), reply_to.to_vec()));
    }
    fields.push((b"text_data".to_vec(), b"hostile".to_vec()));
    fields
}

pub fn hostile_reply_keys(h: &Harness) {
    let app = app(h);
    let id = "app_01JDV3XK6T9Q4M8R2B7C5N1P0W";
    let rpc = rpc_reply_to(&app, KIND, id);
    let long_app = "a".repeat(300);
    let cases: Vec<Hostile> = vec![
        (
            "another task's id",
            id.into(),
            Some(rpc_reply_to(&app, KIND, "app_other").into_bytes()),
        ),
        (
            "the bulk reply stream",
            id.into(),
            Some(format!("results:{app}:text").into_bytes()),
        ),
        (
            "another lane's kind",
            id.into(),
            Some(format!("results:{app}:image:rpc:{id}").into_bytes()),
        ),
        (
            "an app over 32 bytes",
            id.into(),
            Some(rpc_reply_to(&"a".repeat(33), KIND, id).into_bytes()),
        ),
        (
            "a task id with a colon",
            b"app:1".to_vec(),
            Some(rpc_reply_to(&app, KIND, "app:1").into_bytes()),
        ),
        (
            "a task id over 64 bytes",
            "a".repeat(65).into_bytes(),
            Some(rpc_reply_to(&app, KIND, &"a".repeat(65)).into_bytes()),
        ),
        ("trailing bytes", id.into(), Some(format!("{rpc}x").into_bytes())),
        ("leading bytes", id.into(), Some(format!("x{rpc}").into_bytes())),
        (
            "a capital in the app",
            id.into(),
            Some(format!("results:{app}A:text:rpc:{id}").into_bytes()),
        ),
        (
            "an empty app",
            id.into(),
            Some(format!("results::text:rpc:{id}").into_bytes()),
        ),
        (
            "a colon in the app",
            id.into(),
            Some(format!("results:{app}:x:text:rpc:{id}").into_bytes()),
        ),
        (
            "a space in the app",
            id.into(),
            Some(format!("results:{app} :text:rpc:{id}").into_bytes()),
        ),
        (
            "a newline in the app",
            id.into(),
            Some(format!("results:{app}\n:text:rpc:{id}").into_bytes()),
        ),
        (
            "a non-ASCII app",
            id.into(),
            Some(format!("results:{app}\u{e9}:text:rpc:{id}").into_bytes()),
        ),
        (
            "over the length cap",
            id.into(),
            Some(rpc_reply_to(&long_app, KIND, id).into_bytes()),
        ),
        (
            "a reply key that isn't UTF-8",
            id.into(),
            Some([rpc.as_bytes(), &[0xff]].concat()),
        ),
        (
            "a task id that isn't UTF-8",
            vec![0xff],
            Some(format!("results:{app}:text:rpc:\u{fffd}").into_bytes()),
        ),
        ("no reply key", id.into(), None),
        ("an empty reply key", id.into(), Some(Vec::new())),
        (
            "an empty task id",
            Vec::new(),
            Some(format!("results:{app}:text:rpc:").into_bytes()),
        ),
        ("the task stream itself", id.into(), Some(fast_stream(h).into_bytes())),
    ];
    for (_, task_id, reply_to) in &cases {
        let fields = hostile(task_id, reply_to.as_deref());
        let pairs: Vec<(&[u8], &[u8])> = fields.iter().map(|(k, v)| (k.as_slice(), v.as_slice())).collect();
        h.streams.xadd(&fast_stream(h), &pairs).expect("added");
    }
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    let running = spawn_fast(h, fast_config(h, "fast-1"), move |task: &Task, _: &Context| {
        counted.fetch_add(1, Ordering::SeqCst);
        Ok(upper(task))
    });
    // The loop goes on: a valid call after them is answered...
    let task = query(h, "valid");
    let result = call(h, &caller(h), &task, Duration::from_secs(5)).expect("the valid call is answered");
    assert_eq!(result.get("result"), Some("VALID"));
    let report = h.stop(running);

    assert_eq!(calls.load(Ordering::SeqCst), 1, "only the valid task ran");
    assert_eq!(report.invalid, cases.len() as u64);
    assert_eq!(report.results, 1);
    for (name, _, reply_to) in &cases {
        if let Some(key) = reply_to.as_deref().and_then(|key| std::str::from_utf8(key).ok())
            && !key.is_empty()
            && key != fast_stream(h)
        {
            assert!(replies(h, key).is_empty(), "{name}: nothing was written to `{key}`");
        }
    }
    assert!(replies(h, &rpc).is_empty(), "nor to the key the id would have had");
    assert_fast_stream_is_clean(h, "fast-1");
}

pub fn failures_get_error_replies(h: &Harness) {
    let running = spawn_fast(h, fast_config(h, "fast-1"), |task: &Task, _: &Context| {
        match task.get("text_data") {
            Some("panic") => panic!("the handler blew up on purpose"),
            Some("unsupported") => Err(legit_streams::Failure::new("unsupported_model", "no model `x`")
                .field("supported_models", "[\"example/model-a\"]")),
            _ => Ok(upper(task)),
        }
    });
    let fast = caller(h);
    let unsupported = call(h, &fast, &query(h, "unsupported"), Duration::from_secs(5)).expect("an error reply");
    assert_eq!(unsupported.status(), Status::Error);
    assert_eq!(unsupported.error_type(), Some("unsupported_model"));
    assert_eq!(unsupported.get("supported_models"), Some("[\"example/model-a\"]"));
    let panicked = call(h, &fast, &query(h, "panic"), Duration::from_secs(5)).expect("an error reply");
    assert_eq!(panicked.error_type(), Some("internal"));
    assert!(
        panicked
            .error()
            .is_some_and(|error| error.contains("blew up on purpose"))
    );

    // An envelope that isn't a valid task, with a valid reply key, gets an error reply...
    let app = app(h);
    let id = format!("{app}_invalid");
    let key = rpc_reply_to(&app, KIND, &id);
    let pairs: Vec<(&[u8], &[u8])> = vec![
        (b"task_id", id.as_bytes()),
        (b"v", b"1"),
        (b"reply_to", key.as_bytes()),
        (b"text_data", b"no model_type"),
    ];
    h.streams.xadd(&fast_stream(h), &pairs).expect("added");
    h.eventually("the invalid task's reply", || replies(h, &key).len() == 1);
    let reply = TaskResult::from_entry(&replies(h, &key)[0]).expect("a valid result");
    assert_eq!(reply.task_id(), id);
    assert_eq!(reply.status(), Status::Error);
    assert_eq!(reply.error_type(), Some("invalid_task"));
    assert!(
        reply.error().is_some_and(|error| error.contains("`model_type`")),
        "{reply:?}"
    );
    h.streams.del(&[key.as_str()]).expect("del");

    let report = h.stop(running);
    assert_eq!(report.results, 3);
    assert_fast_stream_is_clean(h, "fast-1");
}

/// A request refused for being over the fast worker's limits is answered `invalid_task`, even
/// when the fields its reply would echo are themselves over them, and the handler never runs; a
/// handler's own reply over the limits is still `result_too_large`.
pub fn oversized_request_is_invalid_task(h: &Harness) {
    let ran = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&ran);
    let config = FastWorkerConfig {
        limits: legit_streams::Limits {
            max_entry_bytes: 1_024,
            ..legit_streams::Limits::default()
        },
        ..fast_config(h, "fast-1")
    };
    let running = spawn_fast(h, config, move |task: &Task, _: &Context| {
        record
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(task.task_id().to_owned());
        Ok(Reply::new().field("result", "x".repeat(2_048)))
    });
    let fast = caller(h);
    // Within a caller's default bounds, over this worker's 1,024 bytes...
    let large = Task::builder(app(h), "query", "0")
        .task_name("query")
        .field("text_data", "large")
        .field("metadata", "m".repeat(2_048))
        .build()
        .expect("a valid task");
    let refused = call(h, &fast, &large, Duration::from_secs(5)).expect("an error reply");
    assert_eq!(refused.task_id(), large.task_id());
    assert_eq!(refused.status(), Status::Error);
    assert_eq!(refused.error_type(), Some("invalid_task"), "{refused:?}");
    assert!(
        refused.error().is_some_and(|error| error.contains("entry bytes")),
        "the refusal keeps its own message: {refused:?}"
    );
    assert_eq!(refused.get("metadata"), None, "the oversized echo is dropped");
    assert_eq!((refused.model_type(), refused.model_id()), (Some("query"), Some("0")));

    let small = Task::builder(app(h), "query", "0")
        .task_name("query")
        .field("text_data", "small")
        .field("metadata", "m")
        .build()
        .expect("a valid task");
    let too_large = call(h, &fast, &small, Duration::from_secs(5)).expect("an error reply");
    assert_eq!(too_large.error_type(), Some("result_too_large"), "{too_large:?}");
    assert_eq!(too_large.get("result"), None);
    assert_eq!(too_large.get("metadata"), Some("m"), "a small echo stays");

    let report = h.stop(running);
    assert_eq!(report.results, 2);
    assert_eq!(
        *ran.lock().unwrap_or_else(PoisonError::into_inner),
        [small.task_id()],
        "the request over the limits isn't run"
    );
    assert_fast_stream_is_clean(h, "fast-1");
}

/// An operator destroys the group while a fast handler runs. The worker makes the group again
/// from `0`, and its next read delivers the running request again: it isn't run a second time,
/// and the running handler answers it once and acknowledges it in the new group. Before, the second
/// delivery started a second handler.
pub fn group_destroyed_under_a_running_fast_handler(h: &Harness) {
    let runs = Arc::new(AtomicUsize::new(0));
    let gate = Arc::new(Gate::default());
    let (started, started_rx) = channel();
    let (counted, held) = (Arc::clone(&runs), Arc::clone(&gate));
    // A free slot, so the worker reads while the handler runs...
    let config = FastWorkerConfig {
        concurrency: 2,
        ..fast_config(h, "fast-1")
    };
    let running = spawn_fast(h, config, move |task: &Task, _: &Context| {
        counted.fetch_add(1, Ordering::SeqCst);
        announce(&started, task.task_id());
        held.wait();
        Ok(upper(task))
    });
    let task = query(h, "regrouped");
    let calling = {
        let (fast, task) = (caller(h), task.clone());
        thread::spawn(move || fast.call(&task, Duration::from_secs(30)))
    };
    assert_eq!(recv(&started_rx), task.task_id());

    h.destroy_group(&fast_stream(h), GROUP);
    h.advance_until("the request delivered again", Duration::from_millis(100), || {
        h.streams
            .xpending_consumer(&fast_stream(h), GROUP, "fast-1", 10)
            .is_ok_and(|owned| owned.len() == 1)
    });
    h.advance(Duration::from_millis(700));
    assert_eq!(
        runs.load(Ordering::SeqCst),
        1,
        "the handler wasn't started a second time"
    );

    gate.open();
    let started = Instant::now();
    while !calling.is_finished() {
        assert!(started.elapsed() < Duration::from_secs(20), "the call never returned");
        if h.clock.is_manual() {
            h.clock.advance(Duration::from_millis(50));
        }
        thread::sleep(Duration::from_millis(1));
    }
    let result = calling.join().expect("no panic").expect("one reply");
    assert_eq!(result.get("result"), Some("REGROUPED"));
    let report = h.stop(running);
    assert_eq!(report.results, 1, "one reply");
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert!(
        replies(h, &reply_key(&task)).is_empty(),
        "the caller deleted its reply key"
    );
    assert_fast_stream_is_clean(h, "fast-1");
}
