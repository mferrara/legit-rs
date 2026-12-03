//! `serve` on `legit-streams`' in-memory double: a search on either lane gives the bytes `query`
//! gives for the same options and snapshot; errors become the contract's error results with their
//! fields; a new snapshot is picked up under a running server; and no query value, id or match
//! reaches a log line.

use std::collections::HashMap;
use std::io::Write;
use std::process::Command;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use legit_hamming::serve::{ServeConfig, Server};
use legit_hamming::service::{Catalog, Limits, Service, SetSpec};
use legit_hamming::{Records, Value};
use legit_streams::{FastCaller, MemoryStreams, Producer, ResultReader, Streams, Task, TaskResult};
use serde_json::{Value as Json, json};

use crate::service::{SetDir, load_config, records};
use crate::support::{Rng, TempDir};

/// Every log line written in this test binary, from any thread.
pub(crate) fn logs() -> &'static Mutex<Vec<u8>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&logs);
        let _ = tracing::subscriber::set_global_default(legit_hamming::serve::subscriber(
            tracing::Level::TRACE,
            move || Capture(Arc::clone(&sink)),
        ));
        logs
    })
}

struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A server's settings for tests: short waits, and `CURRENT` read every 50 ms.
pub(crate) fn config() -> ServeConfig {
    let mut config = ServeConfig::new("test-worker", 1);
    config.worker.concurrency = 2;
    config.worker.read_block = Duration::from_millis(50);
    config.worker.lease_heartbeat = Duration::from_millis(500);
    config.worker.claim_idle = Duration::from_secs(2);
    config.worker.shutdown_grace = Duration::from_secs(1);
    config.worker.flush_backoff = Duration::from_millis(50);
    if let Some(fast) = config.fast.as_mut() {
        fast.read_block = Duration::from_millis(50);
    }
    config.reload = Duration::from_millis(50);
    config
}

/// A running server over `specs`, once every set with a `CURRENT` has loaded.
pub(crate) struct Running {
    pub(crate) server: Server,
    pub(crate) streams: Arc<dyn Streams>,
}

impl Running {
    fn start(specs: Vec<SetSpec>, limits: Limits, ready: usize) -> Self {
        Self::start_with(config(), specs, limits, ready)
    }

    fn start_with(config: ServeConfig, specs: Vec<SetSpec>, limits: Limits, ready: usize) -> Self {
        let catalog = Catalog::new(specs, load_config(false)).expect("a catalog");
        Self::start_catalog(config, catalog, limits, ready)
    }

    pub(crate) fn start_catalog(config: ServeConfig, catalog: Catalog, limits: Limits, ready: usize) -> Self {
        logs();
        let catalog = Arc::new(catalog);
        catalog.load_changed(&mut |_| {});
        let service = Arc::new(Service::new(Arc::clone(&catalog), limits, 2));
        let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
        let server = Server::start(config, service, Arc::clone(&streams), None).expect("the server starts");
        let started = Instant::now();
        while catalog.sets().len() - catalog.unready().len() < ready {
            assert!(started.elapsed() < Duration::from_secs(30), "the sets didn't load");
            std::thread::sleep(Duration::from_millis(10));
        }
        Self { server, streams }
    }

    /// Send `tasks` on the bulk lane and return each result by `task_id`.
    pub(crate) fn bulk(&self, tasks: &[Task]) -> HashMap<String, TaskResult> {
        let producer = Producer::new(Arc::clone(&self.streams), "hamming_tasks").unbounded();
        for task in tasks {
            producer.send(task).expect("the task is sent");
        }
        let reader = ResultReader::new(Arc::clone(&self.streams), "hamming_results", "readers", "reader");
        let mut results = HashMap::new();
        let started = Instant::now();
        while results.len() < tasks.len() {
            assert!(started.elapsed() < Duration::from_secs(30), "the results didn't come");
            for received in reader
                .read(100, Some(Duration::from_millis(50)))
                .expect("results are read")
            {
                let result = received.result.expect("a valid result");
                results.insert(result.task_id().to_owned(), result);
                reader.ack(&[received.id]).expect("acknowledged");
            }
        }
        results
    }

    pub(crate) fn fast(&self, task: &Task) -> TaskResult {
        FastCaller::new(Arc::clone(&self.streams), "hamming_tasks:fast", "hamming")
            .call(task, Duration::from_secs(10))
            .expect("a fast reply")
    }

    pub(crate) fn stop(self) {
        self.server.stop();
        self.server.join().expect("the server stops cleanly");
    }
}

pub(crate) fn task(task_id: &str, task_name: &str, options: &str) -> Task {
    Task::builder("app", "photo", "42")
        .task_id(task_id)
        .task_name(task_name)
        .field("options", options)
        .build()
        .expect("a valid task")
}

/// What `legit-hamming query` writes for `lines`, one line each, and its exit status.
fn query(arguments: &[&str], lines: &[String]) -> (Vec<String>, Option<i32>) {
    let input = TempDir::new();
    std::fs::create_dir_all(&input.0).expect("a directory");
    let path = input.0.join("requests.jsonl");
    std::fs::write(&path, lines.join("\n") + "\n").expect("requests are written");
    let output = Command::new(env!("CARGO_BIN_EXE_legit-hamming"))
        .arg("query")
        .args(arguments)
        .arg("--input")
        .arg(&path)
        .output()
        .expect("the program runs");
    let stdout = String::from_utf8(output.stdout).expect("UTF-8");
    (stdout.lines().map(str::to_owned).collect(), output.status.code())
}

#[test]
fn a_search_on_either_lane_gives_the_bytes_query_gives() {
    let mut rng = Rng::new(20);
    let (index, subset) = (SetDir::new(), SetDir::new());
    let records = records::<[u64; 4]>(&mut rng, 3_000);
    index.publish("2026-12-02T12-00-00Z", &records);
    subset.publish(
        "flagged-1",
        &Records::from_values([records.value(2), [0; 4]]).expect("values"),
    );
    // A set with no snapshot beside the ready ones: `query` answers its searches `not_ready`, as
    // the stream does, and the others as usual...
    let empty = SetDir::new();
    let index_flag = format!("m={}", index.path().display());
    let subset_flag = format!("m.flagged={}", subset.path().display());
    let empty_flag = format!("later={}", empty.path().display());
    let running = Running::start(
        vec![
            SetSpec::index("m", index.path()),
            SetSpec::subset("m", "flagged", subset.path()),
            SetSpec::index("later", empty.path()),
        ],
        Limits::default(),
        2,
    );
    let value = |position: usize| records.value(position).to_hex();
    let bulk: Vec<String> = [
        json!({"format": 1, "index": "m", "width": 256, "radius": 40, "values": [value(0), value(1), value(2)]}),
        json!({"format": 1, "index": "m", "width": 256, "radius": 96, "values": [value(3)], "limit": 7}),
        json!({"format": 1, "index": "m", "width": 256, "radius": 31, "values": [value(2)], "subset": "flagged", "exclude_zero": true}),
        json!({"format": 1, "index": "m", "width": 256, "radius": 97, "values": [value(0)]}),
        json!({"format": 1, "index": "m", "width": 64, "radius": 3, "values": ["00000000000000ff"]}),
        json!({"format": 1, "index": "other", "width": 256, "radius": 3, "values": [value(0)]}),
        json!({"format": 1, "index": "later", "width": 256, "radius": 3, "values": [value(0)]}),
    ]
    .iter()
    .map(Json::to_string)
    .collect();
    let (lines, status) = query(
        &["--index", &index_flag, "--subset", &subset_flag, "--index", &empty_flag],
        &bulk,
    );
    assert_eq!(status, Some(1), "some requests are errors");
    assert_eq!(lines.len(), bulk.len(), "every request is answered");
    assert!(lines[6].contains(r#""error_type":"not_ready""#));
    let tasks: Vec<Task> = bulk
        .iter()
        .enumerate()
        .map(|(position, options)| task(&format!("app_b{position}"), "search", options))
        .collect();
    let results = running.bulk(&tasks);
    for (position, line) in lines.iter().enumerate() {
        let result = &results[&format!("app_b{position}")];
        assert_eq!(result.get("result"), Some(line.as_str()), "bulk request {position}");
        let object: Json = serde_json::from_str(line).expect("JSON");
        match object.get("error_type").and_then(Json::as_str) {
            Some(code) => assert_eq!(result.error_type(), Some(code)),
            None => assert!(result.is_success()),
        }
    }

    let fast = json!({"format": 1, "index": "m", "width": 256, "radius": 24, "values": [value(5)]}).to_string();
    let fast_empty =
        json!({"format": 1, "index": "later", "width": 256, "radius": 24, "values": [value(5)]}).to_string();
    let (lines, status) = query(
        &["--index", &index_flag, "--index", &empty_flag, "--lane", "fast"],
        &[fast.clone(), fast_empty.clone()],
    );
    assert_eq!(status, Some(1));
    let reply = running.fast(&task("app_f1", "search", &fast));
    assert!(reply.is_success());
    assert_eq!(reply.get("result"), Some(lines[0].as_str()));
    let reply = running.fast(&task("app_f3", "search", &fast_empty));
    assert_eq!(
        (reply.error_type(), reply.get("state")),
        (Some("not_ready"), Some("empty"))
    );
    assert_eq!(reply.get("result"), Some(lines[1].as_str()));
    // Two values are more than the fast lane takes...
    let two =
        json!({"format": 1, "index": "m", "width": 256, "radius": 24, "values": [value(5), value(6)]}).to_string();
    let reply = running.fast(&task("app_f2", "default", &two));
    assert_eq!(reply.error_type(), Some("too_many_values"));
    running.stop();
}

#[test]
fn errors_carry_the_contracts_fields() {
    let mut rng = Rng::new(21);
    let (index, empty) = (SetDir::new(), SetDir::new());
    index.publish("s1", &records::<u64>(&mut rng, 500));
    let running = Running::start(
        vec![SetSpec::index("m", index.path()), SetSpec::index("later", empty.path())],
        Limits::default(),
        1,
    );
    let search = |index: &str, radius: u32| {
        json!({"format": 1, "index": index, "width": 64, "radius": radius, "values": ["00000000000000ff"]}).to_string()
    };
    let unsupported = Task::builder("app", "photo", "1")
        .task_id("app_model")
        .model_name("something-else")
        .field("options", search("m", 1))
        .build()
        .expect("a task");
    let tasks = vec![
        task("app_radius", "search", &search("m", 17)),
        task("app_empty", "search", &search("later", 1)),
        task("app_append", "append", &search("m", 1)),
        task("app_stats", "stats", r#"{"format":1,"index":"m"}"#),
        task("app_stats_empty", "stats", r#"{"format":1,"index":"later"}"#),
        task("app_no_options", "search", ""),
        unsupported,
    ];
    let results = running.bulk(&tasks);

    let radius = &results["app_radius"];
    assert_eq!(radius.error_type(), Some("radius_too_large"));
    assert_eq!(radius.get("max_radius"), Some("16"));
    let object: Json = serde_json::from_str(radius.get("result").expect("`result`")).expect("JSON");
    assert_eq!(
        (&object["error_type"], &object["max_radius"]),
        (&json!("radius_too_large"), &json!(16))
    );
    assert_eq!(radius.task_name(), Some("search"));
    assert_eq!(radius.model_id(), Some("42"));

    let empty = &results["app_empty"];
    assert_eq!(
        (empty.error_type(), empty.get("state")),
        (Some("not_ready"), Some("empty"))
    );

    assert_eq!(results["app_append"].error_type(), Some("invalid_task"));
    assert_eq!(results["app_model"].error_type(), Some("unsupported_model"));
    assert_eq!(results["app_no_options"].error_type(), Some("invalid_options"));

    let stats: Json = serde_json::from_str(results["app_stats"].get("result").expect("`result`")).expect("JSON");
    assert_eq!(
        (&stats["state"], &stats["snapshot"]["name"]),
        (&json!("ready"), &json!("s1"))
    );
    assert_eq!(stats["limits"]["max_values"], 5_000);
    let stats: Json = serde_json::from_str(results["app_stats_empty"].get("result").expect("`result`")).expect("JSON");
    assert_eq!(stats["state"], "empty");

    let beat = running.server.heartbeat();
    assert!(beat.tasks.search >= 4 && beat.tasks.stats >= 2 && beat.tasks.append >= 1);
    assert_eq!(beat.errors.get("radius_too_large"), Some(&1));
    assert_eq!(beat.errors.get("invalid_task"), Some(&1));
    assert!(beat.bulk.count >= 7);
    running.stop();
}

#[test]
fn a_new_snapshot_is_served_under_a_running_server() {
    let mut rng = Rng::new(22);
    let set = SetDir::new();
    let first = records::<u64>(&mut rng, 2_000);
    let second = records::<u64>(&mut rng, 2_500);
    set.publish("first", &first);
    let running = Running::start(vec![SetSpec::index("m", set.path())], Limits::default(), 1);
    let options =
        json!({"format": 1, "index": "m", "width": 64, "radius": 2, "values": [second.value(9).to_hex()]}).to_string();
    let reply = running.fast(&task("app_s1", "search", &options));
    let object: Json = serde_json::from_str(reply.get("result").expect("`result`")).expect("JSON");
    assert_eq!(object["snapshot"], "first");
    set.publish("second", &second);
    let started = Instant::now();
    loop {
        let reply = running.fast(&task(
            &format!("app_s{}", started.elapsed().as_millis()),
            "search",
            &options,
        ));
        let object: Json = serde_json::from_str(reply.get("result").expect("`result`")).expect("JSON");
        if object["snapshot"] == "second" {
            assert_eq!(
                object["queries"][0]["matches"].as_array().expect("matches"),
                &crate::service::reference(&second, second.value(9), 2, false)
            );
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "the new snapshot wasn't served"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    running.stop();
}

#[test]
fn no_query_value_id_or_match_reaches_a_log_line() {
    let set = SetDir::new();
    let secret_value = 0x5ec2_e7ab_cdef_0123u64;
    let secret_id = 918_273_645_546_372_819u64;
    set.publish(
        "s",
        &Records::from_records([(17, secret_value ^ 1), (secret_id, secret_value)]).expect("records"),
    );
    let running = Running::start(vec![SetSpec::index("m", set.path())], Limits::default(), 1);
    let hex = secret_value.to_hex();
    let tasks = vec![
        task(
            "app_l1",
            "search",
            &json!({"format": 1, "index": "m", "width": 64, "radius": 1, "values": [hex]}).to_string(),
        ),
        task(
            "app_l2",
            "search",
            &json!({"format": 1, "index": "m", "width": 64, "radius": 1, "values": [format!("{hex}zz")]}).to_string(),
        ),
        task(
            "app_l3",
            "search",
            &json!({"format": 1, "index": "m", "width": 64, "radius": 99, "values": [hex]}).to_string(),
        ),
    ];
    let results = running.bulk(&tasks);
    assert!(
        results["app_l1"]
            .get("result")
            .is_some_and(|result| result.contains(&secret_id.to_string()))
    );
    running.stop();
    let logs = String::from_utf8_lossy(&logs().lock().unwrap_or_else(PoisonError::into_inner)).into_owned();
    assert!(logs.contains("A task was answered with an error"));
    for secret in [hex, (secret_value ^ 1).to_hex(), secret_id.to_string()] {
        // The secret itself isn't printed on failure...
        assert!(
            !logs.contains(&secret),
            "a log line holds a query value, an id or a match"
        );
    }
}

#[test]
fn a_failed_load_logs_no_record_id() {
    let (low, high) = (735_102_948_221u64, 735_102_949_998u64);
    let records = Records::from_records([(low, 1u64), (low + 5, 2), (high, 3)]).expect("records");
    let set = SetDir::new();
    // Ids out of order: the second record's id rewritten below the first's...
    set.write("order", &records);
    let part = set.path().join("order").join("part-00000.bin");
    let mut bytes = std::fs::read(&part).expect("a part");
    bytes[16..24].copy_from_slice(&(low - 7).to_le_bytes());
    std::fs::write(&part, bytes).expect("rewritten");
    // A manifest whose first id isn't the parts'...
    set.write("range", &records);
    let manifest = set.path().join("range").join("MANIFEST.json");
    let mut object: Json =
        serde_json::from_str(&std::fs::read_to_string(&manifest).expect("a manifest")).expect("JSON");
    object["first_id"] = json!(low + 1);
    std::fs::write(&manifest, object.to_string()).expect("rewritten");
    // A manifest whose ids are strings, which its parser's message would quote...
    set.write("typed", &records);
    let manifest = set.path().join("typed").join("MANIFEST.json");
    let mut object: Json =
        serde_json::from_str(&std::fs::read_to_string(&manifest).expect("a manifest")).expect("JSON");
    object["first_id"] = json!(low.to_string());
    object["last_id"] = json!(high.to_string());
    std::fs::write(&manifest, object.to_string()).expect("rewritten");
    let secrets: Vec<String> = [low, low + 1, low + 5, low - 7, high]
        .iter()
        .map(u64::to_string)
        .collect();

    set.point("order");
    let running = Running::start(vec![SetSpec::index("m", set.path())], Limits::default(), 0);
    let stats = r#"{"format":1,"index":"m"}"#;
    for snapshot in ["range", "typed"] {
        set.point(snapshot);
        let started = Instant::now();
        loop {
            let task_id = format!("app_r{snapshot}{}", started.elapsed().as_millis());
            let reply = running.fast(&task(&task_id, "stats", stats));
            let object: Json = serde_json::from_str(reply.get("result").expect("`result`")).expect("JSON");
            if object["last_failure"]["snapshot"] == snapshot {
                assert_eq!(object["last_failure"]["code"], "manifest");
                break;
            }
            assert!(
                started.elapsed() < Duration::from_secs(30),
                "the load of `{snapshot}` wasn't tried"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
    running.stop();

    let catalog = Catalog::new(vec![SetSpec::index("m", set.path())], load_config(false)).expect("a catalog");
    for (snapshot, code) in [("order", "ids"), ("range", "manifest"), ("typed", "manifest")] {
        set.point(snapshot);
        let mut reasons = Vec::new();
        catalog.load_changed(&mut |event| {
            if let legit_hamming::service::Event::Failed { code, reason, .. } = event {
                reasons.push((*code, reason.clone()));
            }
        });
        assert_eq!(reasons.len(), 1, "`{snapshot}` failed once");
        assert_eq!(reasons[0].0, code);
        assert!(
            reasons[0].1.contains(snapshot),
            "the reason names the snapshot at fault"
        );
        // The ids themselves aren't printed on failure...
        assert!(
            !secrets.iter().any(|secret| reasons[0].1.contains(secret)),
            "a reason holds a record id"
        );
    }
    let logs = String::from_utf8_lossy(&logs().lock().unwrap_or_else(PoisonError::into_inner)).into_owned();
    assert!(logs.contains("A snapshot failed to load"));
    assert!(
        !secrets.iter().any(|secret| logs.contains(secret)),
        "a log line holds a record id"
    );
}

#[test]
fn a_reply_is_sized_to_the_room_its_tasks_echoes_leave_on_both_lanes() {
    let set = SetDir::new();
    let records = Records::from_records((1..=3_000u64).map(|id| (id, 0xffu64))).expect("records");
    set.publish("s", &records);
    let entry = 512 << 10;
    let mut config = config();
    config.worker.limits.max_entry_bytes = entry;
    if let Some(fast) = config.fast.as_mut() {
        fast.limits.max_entry_bytes = entry;
    }
    let running = Running::start_with(config, vec![SetSpec::index("m", set.path())], Limits::default(), 1);
    let options =
        json!({"format": 1, "index": "m", "width": 64, "radius": 0, "values": ["00000000000000ff"]}).to_string();
    let with_metadata = |task_id: &str, metadata: usize| {
        Task::builder("app", "photo", "42")
            .task_id(task_id)
            .task_name("search")
            .field("options", options.as_str())
            .field("metadata", "m".repeat(metadata))
            .build()
            .expect("a valid task")
    };
    // About 30,000 bytes left for the result, against 3,000 matches of 72: cut by size, and the
    // entry within its bound with the metadata echoed...
    let roomy = entry - legit_hamming::serve::ENVELOPE_ROOM - 30_000;
    let bulk = running.bulk(&[with_metadata("app_e1", roomy)]);
    let fast = running.fast(&with_metadata("app_e2", roomy));
    for result in [&bulk["app_e1"], &fast] {
        assert!(result.is_success(), "{:?}", result.error_type());
        assert_eq!(result.get("metadata").map(str::len), Some(roomy));
        let text = result.get("result").expect("`result`");
        assert!(text.len() <= 30_000);
        let object: Json = serde_json::from_str(text).expect("JSON");
        let entry = &object["queries"][0];
        assert_eq!((&entry["complete"], &entry["cut_by"]), (&json!(false), &json!("size")));
        let kept = entry["matches"].as_array().map_or(0, Vec::len);
        assert!(kept > 300 && kept < 3_000, "{kept} matches kept");
    }
    // Too little room for even an empty entry: refused before the search, not cut after it...
    let cramped = entry - legit_hamming::serve::ENVELOPE_ROOM - 200;
    let bulk = running.bulk(&[with_metadata("app_e3", cramped)]);
    let fast = running.fast(&with_metadata("app_e4", cramped));
    for result in [&bulk["app_e3"], &fast] {
        assert_eq!(result.error_type(), Some("too_many_values"));
    }
    running.stop();
}

/// A catalog over one index that writes its change log in `state`, as `serve --state-dir` does.
pub(crate) fn catalog_with_changes(set: &SetDir, state: &std::path::Path) -> Catalog {
    let mut load = load_config(false);
    load.state_dir = Some(state.to_owned());
    load.write_changes = true;
    Catalog::new(vec![SetSpec::index("m", set.path())], load).expect("a catalog")
}

#[test]
fn changes_on_the_stream_are_answered_with_their_seq_and_searchable_at_once() {
    let mut rng = Rng::new(40);
    let set = SetDir::new();
    set.publish("s1", &records::<u64>(&mut rng, 500));
    let state = TempDir::new();
    let mut config = config();
    config.worker.concurrency = 1;
    let running = Running::start_catalog(config, catalog_with_changes(&set, &state.0), Limits::default(), 1);
    let (added, moved) = ("5a5a5a5a5a5a5a5a", "a5a5a5a5a5a5a5a5");
    let append = json!({"format": 1, "index": "m", "width": 64, "records": [[987_654_321, added]]}).to_string();
    let results = running.bulk(&[task("app_c1", "append", &append)]);
    let first = results["app_c1"].get("result").expect("`result`").to_owned();
    assert_eq!(
        first,
        r#"{"format":1,"index":"m","seq":1,"added":1,"changed":0,"removed":0,"unchanged":0}"#
    );
    // Searchable once its result can be read, on either lane...
    let search = json!({"format": 1, "index": "m", "width": 64, "radius": 0, "values": [added]}).to_string();
    let reply = running.fast(&task("app_f1", "search", &search));
    let found: Json = serde_json::from_str(reply.get("result").expect("`result`")).expect("JSON");
    assert_eq!(found["seq"], 1);
    assert_eq!(
        found["queries"][0]["matches"],
        json!([{"id": 987_654_321u64, "value": added, "distance": 0}])
    );
    // ...and `query` reading the state directory gives the same bytes.
    let state_flag = state.0.display().to_string();
    let index_flag = format!("m={}", set.path().display());
    let (lines, status) = query(
        &["--index", &index_flag, "--state-dir", &state_flag, "--lane", "fast"],
        std::slice::from_ref(&search),
    );
    assert_eq!(status, Some(0));
    assert_eq!(reply.get("result"), Some(lines[0].as_str()));

    // A conflict carries its ids and count; a repeat is answered as the first time; a change on
    // the quick path is refused...
    let conflict = json!({"format": 1, "index": "m", "width": 64, "records": [[987_654_321, moved]]}).to_string();
    let replace = json!({"format": 1, "index": "m", "width": 64, "records": [[987_654_321, moved]]}).to_string();
    let remove = json!({"format": 1, "index": "m", "width": 64, "ids": [987_654_321, 987_654_322]}).to_string();
    let results = running.bulk(&[task("app_c2", "append", &conflict)]);
    let failed = &results["app_c2"];
    assert_eq!(failed.error_type(), Some("conflict"));
    assert_eq!(
        (failed.get("ids"), failed.get("count")),
        (Some("[987654321]"), Some("1"))
    );
    let object: Json = serde_json::from_str(failed.get("result").expect("`result`")).expect("JSON");
    assert_eq!(
        (&object["ids"], &object["count"]),
        (&json!([987_654_321u64]), &json!(1))
    );
    let results = running.bulk(&[task("app_c3", "replace", &replace)]);
    assert!(
        results["app_c3"]
            .get("result")
            .is_some_and(|result| result.contains(r#""seq":2,"added":0,"changed":1"#))
    );
    let results = running.bulk(&[task("app_c1", "append", &append), task("app_c4", "remove", &remove)]);
    assert_eq!(results["app_c1"].get("result"), Some(first.as_str()));
    assert!(
        results["app_c4"]
            .get("result")
            .is_some_and(|result| result.contains(r#""seq":4,"added":0,"changed":0,"removed":1,"unchanged":1"#))
    );
    let reply = running.fast(&task("app_f2", "replace", &replace));
    assert_eq!(reply.error_type(), Some("invalid_task"));
    let stats = running.bulk(&[task("app_s", "stats", r#"{"format":1,"index":"m"}"#)]);
    let stats: Json = serde_json::from_str(stats["app_s"].get("result").expect("`result`")).expect("JSON");
    assert_eq!(stats["seq"], 4);
    assert_eq!(stats["changes"]["log"]["last_seq"], 4);
    assert_eq!(
        stats["changes"]["held"],
        json!({"values": 0, "removals": 2, "bytes": stats["changes"]["held"]["bytes"]})
    );
    let beat = running.server.heartbeat();
    assert!(beat.tasks.append >= 2 && beat.tasks.replace >= 1 && beat.tasks.remove >= 1);
    assert_eq!(beat.errors.get("conflict"), Some(&1));
    running.stop();
    // No id or value of a change reaches a log line...
    let logs = String::from_utf8_lossy(&logs().lock().unwrap_or_else(PoisonError::into_inner)).into_owned();
    for secret in ["987654321", added, moved] {
        assert!(!logs.contains(secret), "`{secret}` was logged");
    }
}

#[test]
fn a_worker_that_takes_changes_runs_one_bulk_task_at_a_time() {
    let set = SetDir::new();
    set.publish("s1", &records::<u64>(&mut Rng::new(41), 10));
    let state = TempDir::new();
    let catalog = Arc::new(catalog_with_changes(&set, &state.0));
    let service = Arc::new(Service::new(catalog, Limits::default(), 1));
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let mut config = config();
    config.worker.concurrency = 2;
    let error = Server::start(config, service, streams, None).expect_err("two at once is refused");
    assert!(matches!(error, legit_streams::Error::InvalidConfig(_)), "{error}");
}

#[test]
fn a_second_serve_on_the_same_state_directory_refuses_to_start() {
    let set = SetDir::new();
    set.publish("s1", &records::<u64>(&mut Rng::new(42), 10));
    let state = TempDir::new();
    // This process holds the index's lock, as a running `serve` would...
    let _first = catalog_with_changes(&set, &state.0);
    let index_flag = format!("m={}", set.path().display());
    let state_flag = state.0.display().to_string();
    let serve = |extra: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_legit-hamming"))
            .args([
                "serve",
                "--redis",
                "redis://127.0.0.1:1",
                "--index",
                &index_flag,
                "--state-dir",
                &state_flag,
            ])
            .args(extra)
            .output()
            .expect("the program runs")
    };
    let output = serve(&[]);
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("another process holds"), "{stderr}");
    let output = serve(&["--jobs", "2"]);
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("`--jobs` is 1"));
}

#[test]
fn a_change_is_refused_before_it_is_applied_when_its_reply_could_not_be_written() {
    let set = SetDir::new();
    let held: Vec<(u64, u64)> = (1..=200u64).map(|id| (id, 0xffu64)).collect();
    set.publish("s1", &Records::from_records(held).expect("records"));
    let state = TempDir::new();
    let entry = 128 << 10;
    let mut config = config();
    config.worker.concurrency = 1;
    config.worker.limits.max_entry_bytes = entry;
    config.fast = None;
    let running = Running::start_catalog(config, catalog_with_changes(&set, &state.0), Limits::default(), 1);
    let room_at = entry - legit_hamming::serve::ENVELOPE_ROOM;
    let records =
        |first: u64, value: &str| -> Json { Json::Array((first..first + 150).map(|id| json!([id, value])).collect()) };
    let kinds: [(&str, String); 5] = [
        // A conflict with 100 ids listed: the largest change reply...
        (
            "append",
            json!({"format": 1, "index": "m", "width": 64, "records": records(1, "00000000000000aa")}).to_string(),
        ),
        (
            "append",
            json!({"format": 1, "index": "m", "width": 64, "records": records(1_000, "00000000000000ab")}).to_string(),
        ),
        (
            "replace",
            json!({"format": 1, "index": "m", "width": 64, "records": records(2_000, "00000000000000ac")}).to_string(),
        ),
        (
            "remove",
            json!({"format": 1, "index": "m", "width": 64, "ids": (3_000..3_150).collect::<Vec<u64>>()}).to_string(),
        ),
        ("stats", json!({"format": 1, "index": "m"}).to_string()),
    ];
    assert_eq!(legit_hamming::serve::CHANGE_RESULT_BYTES, 4_096);
    let mut step = 0;
    for (kind, options) in &kinds {
        // Around the room a change needs, and around the room its reply takes...
        for left in [16, 100, 1_000, 2_500, 4_000, 4_095, 4_096, 4_200, 8_000] {
            step += 1;
            let task_id = format!("app_r{step}");
            let base = || {
                Task::builder("app", "photo", "42")
                    .task_id(&task_id)
                    .task_name(*kind)
                    .field("options", options.as_str())
            };
            let echoes = base().build().expect("a task");
            let echoed: usize = [
                "model_type",
                "model_id",
                "task_name",
                "model_name",
                "metadata",
                "embedder_key",
            ]
            .iter()
            .filter_map(|name| echoes.get(name).map(|value| name.len() + value.len()))
            .sum();
            let metadata = room_at - left - echoed - "metadata".len();
            let cramped = base().field("metadata", "m".repeat(metadata)).build().expect("a task");
            let told = running.bulk(&[cramped]).remove(&task_id).expect("a result");
            assert_ne!(
                told.error_type(),
                Some("result_too_large"),
                "{kind} with {left} bytes left"
            );
            if *kind == "stats" {
                assert!(told.is_success() || told.error_type() == Some("invalid_task"), "{left}");
                continue;
            }
            // What was stored: the same task again with room to spare is answered from the log if
            // it was applied (or a conflict recorded), and applied now if it wasn't.
            let again = running
                .bulk(&[base().build().expect("a task")])
                .remove(&task_id)
                .expect("a result");
            if left < 4_096 {
                assert_eq!(told.error_type(), Some("invalid_task"), "{kind} with {left} bytes left");
                assert!(
                    again.is_success() || again.error_type() == Some("conflict"),
                    "{kind}: applied now"
                );
            } else {
                assert!(
                    told.is_success() || told.error_type() == Some("conflict"),
                    "{kind} with {left} left: {:?}",
                    told.error()
                );
                assert_eq!(
                    again.get("result"),
                    told.get("result"),
                    "{kind} with {left}: one answer"
                );
            }
            if told.is_success() || again.is_success() {
                // Every change task here changes the index: put its ids back for the next.
                let reset =
                    json!({"format": 1, "index": "m", "width": 64, "ids": (1_000..3_150).collect::<Vec<u64>>()})
                        .to_string();
                running.bulk(&[task(&format!("app_x{step}"), "remove", &reset)]);
            }
        }
    }
    running.stop();
}

#[test]
fn a_server_refuses_transport_limits_that_cannot_carry_its_results() {
    let set = SetDir::new();
    set.publish("s1", &records::<u64>(&mut Rng::new(43), 10));
    let state = TempDir::new();
    let start = |limits: legit_streams::Limits| {
        let mut config = config();
        config.worker.concurrency = 1;
        config.worker.limits = limits;
        config.fast = None;
        let service = Arc::new(Service::new(
            Arc::new(catalog_with_changes(&set, &state.0)),
            Limits::default(),
            1,
        ));
        Server::start(config, service, Arc::new(MemoryStreams::new()), None)
    };
    let short = [
        legit_streams::Limits {
            max_fields: 8,
            ..legit_streams::Limits::default()
        },
        legit_streams::Limits {
            max_field_name: 10,
            ..legit_streams::Limits::default()
        },
        legit_streams::Limits {
            max_entry_bytes: 64 << 10,
            ..legit_streams::Limits::default()
        },
    ];
    for limits in short {
        let error = start(limits).expect_err("refused at start");
        assert!(matches!(error, legit_streams::Error::InvalidConfig(_)), "{error}");
    }
}

#[test]
fn at_the_fewest_fields_allowed_every_result_fits_and_a_change_that_stands_says_so() {
    let set = SetDir::new();
    set.publish("s1", &Records::from_records([(1u64, 0xffu64)]).expect("records"));
    let state = TempDir::new();
    let mut config = config();
    config.worker.concurrency = 1;
    config.worker.limits.max_fields = legit_hamming::serve::RESULT_FIELDS;
    config.fast = None;
    let running = Running::start_catalog(config, catalog_with_changes(&set, &state.0), Limits::default(), 1);
    let echoing = |task_id: &str, name: &str, options: &Json| {
        Task::builder("app", "photo", "42")
            .task_id(task_id)
            .task_name(name)
            .field("options", options.to_string())
            .field("metadata", "m")
            .field("embedder_key", "k")
            .build()
            .expect("a task")
    };
    let applied = json!({"format": 1, "index": "m", "width": 64, "records": [[2, "00000000000000aa"]]});
    let conflict = json!({"format": 1, "index": "m", "width": 64, "records": [[1, "00000000000000aa"]]});
    let results = running.bulk(&[
        echoing("app_n1", "append", &applied),
        echoing("app_n2", "append", &conflict),
    ]);
    assert!(results["app_n1"].is_success(), "{:?}", results["app_n1"]);
    assert_eq!(
        results["app_n2"].error_type(),
        Some("conflict"),
        "{:?}",
        results["app_n2"]
    );
    assert_eq!(results["app_n2"].get("ids"), Some("[1]"));
    running.stop();
}

#[test]
fn at_the_admission_boundary_a_refusal_keeps_its_code_and_applies_nothing() {
    let set = SetDir::new();
    set.publish("s1", &Records::from_records([(1u64, 0xffu64)]).expect("records"));
    let state = TempDir::new();
    let entry = 128 << 10;
    let mut config = config();
    config.worker.concurrency = 1;
    config.worker.limits.max_entry_bytes = entry;
    config.fast = None;
    let running = Running::start_catalog(config, catalog_with_changes(&set, &state.0), Limits::default(), 1);
    let kinds = [
        (
            "append",
            json!({"format": 1, "index": "m", "width": 64, "records": [[2, "00000000000000aa"]]}),
            "invalid_task",
        ),
        (
            "remove",
            json!({"format": 1, "index": "m", "width": 64, "ids": [1]}),
            "invalid_task",
        ),
        ("stats", json!({"format": 1, "index": "m"}), "invalid_task"),
        (
            "search",
            json!({"format": 1, "index": "m", "width": 64, "radius": 0, "values": ["00000000000000ff"]}),
            "too_many_values",
        ),
    ];
    for (step, (kind, options, code)) in kinds.iter().enumerate() {
        let task_id = format!("app_b{step}");
        let base = || {
            Task::builder("app", "photo", "42")
                .task_id(&task_id)
                .task_name(*kind)
                .field("options", options.to_string())
        };
        // The task as large as the worker reads: its echo leaves no room for any result...
        let others: usize = base()
            .build()
            .expect("a task")
            .fields()
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum();
        let metadata = entry - others - "metadata".len();
        let full = base().field("metadata", "m".repeat(metadata)).build().expect("a task");
        let told = running.bulk(&[full]).remove(&task_id).expect("a result");
        assert_eq!(told.error_type(), Some(*code), "{kind}: {told:?}");
        assert_eq!(told.get("metadata"), None, "{kind}: the echo is dropped");
        if *kind == "append" || *kind == "remove" {
            assert!(
                told.error().is_some_and(|error| error.contains("echoed fields")),
                "{told:?}"
            );
            // Nothing was stored: the same task with room is applied now.
            let again = running
                .bulk(&[base().build().expect("a task")])
                .remove(&task_id)
                .expect("a result");
            assert!(again.is_success(), "{kind}: {again:?}");
        }
    }
    running.stop();
}

/// That `result` is an error result whose `result` field is its error object: the same code and
/// message, at format 1.
fn carries_its_object(result: &TaskResult, code: &str, what: &str) {
    assert_eq!(result.error_type(), Some(code), "{what}: {result:?}");
    let text = result
        .get("result")
        .unwrap_or_else(|| panic!("{what}: no `result` in {result:?}"));
    let object: Json = serde_json::from_str(text).expect("the error object is JSON");
    assert_eq!(object["format"], 1, "{what}");
    assert_eq!(object["error_type"], code, "{what}");
    assert_eq!(object["error"].as_str(), result.error(), "{what}");
}

#[test]
fn every_error_the_service_writes_carries_its_object_in_result_on_each_lane() {
    let (set, empty) = (SetDir::new(), SetDir::new());
    set.publish("s1", &Records::from_records([(1u64, 0xffu64)]).expect("records"));
    let state = TempDir::new();
    let mut limits = Limits::default();
    limits.max_values = 2;
    limits.max_change_records = 10;
    limits.max_remove_ids = 10;
    // Room for the header and one task of ten 64-bit records, not two...
    limits.max_log_bytes = 1_000;
    let mut load = load_config(false);
    load.state_dir = Some(state.0.clone());
    load.write_changes = true;
    let catalog = Catalog::new(
        vec![SetSpec::index("m", set.path()), SetSpec::index("later", empty.path())],
        load,
    )
    .expect("a catalog");
    let mut config = config();
    config.worker.concurrency = 1;
    let entry = config.worker.limits.max_entry_bytes;
    let running = Running::start_catalog(config, catalog, limits, 1);

    let value = "00000000000000ff";
    let search = |index: &str, width: u32, radius: u32, values: &[&str]| {
        json!({"format": 1, "index": index, "width": width, "radius": radius, "values": values}).to_string()
    };
    let wide = "0".repeat(64);
    let mut unknown_subset: Json = serde_json::from_str(&search("m", 64, 1, &[value])).expect("JSON");
    unknown_subset["subset"] = json!("flagged");
    let unknown_subset = unknown_subset.to_string();
    let other_model = |task_id: &str| {
        Task::builder("app", "photo", "42")
            .task_id(task_id)
            .model_name("something-else")
            .field("options", search("m", 64, 1, &[value]))
            .build()
            .expect("a task")
    };
    let records = |first: u64| {
        json!({"format": 1, "index": "m", "width": 64,
               "records": (first..first + 10).map(|id| json!([id, value])).collect::<Vec<_>>()})
        .to_string()
    };
    // Searches and `stats`, on either lane...
    let both: Vec<(&str, Task)> = vec![
        ("invalid_options", task("e_options", "search", "not json")),
        (
            "unknown_index",
            task("e_index", "search", &search("other", 64, 1, &[value])),
        ),
        (
            "unknown_index",
            task("e_stats", "stats", r#"{"format":1,"index":"other"}"#),
        ),
        ("unknown_subset", task("e_subset", "search", &unknown_subset)),
        (
            "width_mismatch",
            task("e_width", "search", &search("m", 256, 1, &[&wide])),
        ),
        (
            "radius_too_large",
            task("e_radius", "search", &search("m", 64, 17, &[value])),
        ),
        (
            "not_ready",
            task("e_ready", "search", &search("later", 64, 1, &[value])),
        ),
        ("invalid_task", task("e_name", "rename", &search("m", 64, 1, &[value]))),
        ("unsupported_model", other_model("e_model")),
    ];
    let mut covered = std::collections::BTreeSet::new();
    let fast_too_many = task("e_many", "search", &search("m", 64, 1, &[value, value]));
    let fast_change = task("e_change", "append", &records(100));
    for (code, task) in both
        .iter()
        .map(|(code, task)| (*code, task))
        .chain([("too_many_values", &fast_too_many), ("invalid_task", &fast_change)])
    {
        carries_its_object(&running.fast(task), code, &format!("fast {}", task.task_id()));
        covered.insert(("fast", code));
    }
    // ...and on the bulk lane, with the changes only it takes: a conflict, a log past its bound,
    // and a change whose echoes leave room for its error but not for any change's result.
    let tasks: Vec<Task> = both.iter().map(|(_, task)| task.clone()).collect();
    let first = running.bulk(&tasks);
    for (code, task) in &both {
        carries_its_object(&first[task.task_id()], code, &format!("bulk {}", task.task_id()));
        covered.insert(("bulk", *code));
    }
    let results = running.bulk(&[task("e_many", "search", &search("m", 64, 1, &[value, value, value]))]);
    carries_its_object(&results["e_many"], "too_many_values", "bulk e_many");
    let conflict = json!({"format": 1, "index": "m", "width": 64, "records": [[1, "00000000000000aa"]]}).to_string();
    let results = running.bulk(&[task("e_conflict", "append", &conflict)]);
    carries_its_object(&results["e_conflict"], "conflict", "bulk e_conflict");
    let results = running.bulk(&[task("e_log1", "append", &records(100))]);
    assert!(results["e_log1"].is_success(), "{:?}", results["e_log1"]);
    let results = running.bulk(&[task("e_log2", "append", &records(200))]);
    carries_its_object(&results["e_log2"], "log_full", "bulk e_log2");
    let echoes = task("e_room", "append", &records(300));
    let echoed: usize = [
        "model_type",
        "model_id",
        "task_name",
        "model_name",
        "metadata",
        "embedder_key",
    ]
    .iter()
    .filter_map(|name| echoes.get(name).map(|value| name.len() + value.len()))
    .sum();
    let metadata = entry - legit_hamming::serve::ENVELOPE_ROOM - 2_000 - echoed - "metadata".len();
    let cramped = Task::builder("app", "photo", "42")
        .task_id("e_room")
        .task_name("append")
        .field("options", records(300))
        .field("metadata", "m".repeat(metadata))
        .build()
        .expect("a task");
    let results = running.bulk(&[cramped]);
    carries_its_object(&results["e_room"], "invalid_task", "bulk e_room");
    covered.extend([("bulk", "too_many_values"), ("bulk", "conflict"), ("bulk", "log_full")]);
    let model = &first["e_model"];
    assert_eq!(model.get("supported_models"), Some(r#"["legit-hamming"]"#));
    let object: Json = serde_json::from_str(model.get("result").expect("`result`")).expect("JSON");
    assert_eq!(object["supported_models"], json!(["legit-hamming"]));
    let name: Json = serde_json::from_str(first["e_name"].get("result").expect("`result`")).expect("JSON");
    assert_eq!(
        name["error"],
        "this worker answers the `task_name`s `search` (or `default`) and `stats`, and with `--state-dir` \
         `append`, `replace` and `remove` on the bulk stream"
    );
    running.stop();

    // A change to a service without `--state-dir`...
    let plain = Running::start(vec![SetSpec::index("m", set.path())], Limits::default(), 1);
    let results = plain.bulk(&[task("e_plain", "append", &records(400))]);
    carries_its_object(&results["e_plain"], "invalid_task", "bulk e_plain");
    plain.stop();

    // Every code the service writes, but `internal`, which no request can cause, on the bulk lane;
    // on the quick path, every code but those of a change.
    for error_type in legit_hamming::service::ErrorType::ALL {
        let code = error_type.as_str();
        if code != "internal" {
            assert!(covered.contains(&("bulk", code)), "`{code}` on the bulk lane");
        }
        if !["internal", "conflict", "log_full"].contains(&code) {
            assert!(covered.contains(&("fast", code)), "`{code}` on the quick path");
        }
    }
}
