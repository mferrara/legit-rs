//! `serve` on `legit-streams`' in-memory double: every source kind and definition gives the
//! result object `run` gives for the same request; errors become the contract's error results; a
//! task whose worker died is run by another and the delivery limit ends one that keeps dying; a
//! stop lets a task whose fetch has begun finish within the grace, releases one not yet begun at
//! once, and releases what outlasts the grace. And fetching by URL against a local server: the
//! size cap, timeouts, redirects, the allowlist, an allowed name that resolves to loopback, a query
//! string that reaches no log line and no result, and connections reused, as many as the jobs,
//! until the idle timeout. The local server speaks plain `http` only.

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use legit_hasher::serve::{FetchPolicy, Fetcher, ServeConfig, Server};
use legit_hasher::{Finished, RequestError, RunConfig};
use legit_streams::{Clock, EntryId, FastCaller, MemoryStreams, Producer, ResultReader, Streams, Task, TaskResult};
use serde_json::{Value, json};

use crate::support::{self, http::HttpServer};

/// Every log line written in this test binary, from any thread.
pub(crate) fn logs() -> &'static Mutex<Vec<u8>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let logs = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&logs);
        // The subscriber `serve` itself writes with, at every level...
        let _ = tracing::subscriber::set_global_default(legit_hasher::serve::subscriber(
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

/// The committed image files the golden requests read, by name.
fn committed_files() -> Vec<(String, Vec<u8>)> {
    let directory = support::fixtures().join("files");
    let mut files: Vec<(String, Vec<u8>)> = std::fs::read_dir(&directory)
        .expect("the fixture files are listed")
        .map(|entry| {
            let entry = entry.expect("an entry");
            let name = entry.file_name().to_string_lossy().into_owned();
            (name, std::fs::read(entry.path()).expect("a fixture file is readable"))
        })
        .collect();
    files.sort();
    files
}

fn file_server() -> HttpServer {
    let files = committed_files();
    HttpServer::start(
        files
            .iter()
            .map(|(name, bytes)| (name.as_str(), bytes.clone()))
            .collect(),
    )
}

/// A policy that lets the tests fetch from their local server: its address and port, and the
/// loopback range, which is refused by default.
fn local_policy(server: &HttpServer) -> FetchPolicy {
    let mut policy = FetchPolicy::new()
        .allow_host(&format!("127.0.0.1:{}", server.port))
        .and_then(|policy| policy.allow_range("127.0.0.0/8"))
        .expect("a valid policy");
    policy.allow_http = true;
    policy.timeout = Duration::from_secs(10);
    policy
}

/// A server's settings for tests: short waits, and no URL fetched.
fn config() -> ServeConfig {
    let mut config = ServeConfig::new("test-worker", 1);
    config.worker.concurrency = 4;
    config.worker.read_block = Duration::from_millis(100);
    config.worker.lease_heartbeat = Duration::from_millis(500);
    config.worker.claim_idle = Duration::from_secs(2);
    config.worker.shutdown_grace = Duration::from_secs(1);
    config.worker.flush_backoff = Duration::from_millis(50);
    if let Some(fast) = config.fast.as_mut() {
        fast.read_block = Duration::from_millis(100);
        fast.concurrency = 2;
    }
    config
}

/// The same, fetching URLs from `server`.
fn config_with(server: &HttpServer) -> ServeConfig {
    let mut config = config();
    config.fetch = local_policy(server);
    config
}

/// A task with these payload fields and no `reply_to`, so its result goes to `hash_results`.
fn task(task_id: &str, fields: &[(String, String)]) -> Task {
    fields
        .iter()
        .fold(
            Task::builder("app", "post", "1").task_id(task_id),
            |builder, (name, value)| builder.field(name.as_str(), value.as_str()),
        )
        .build()
        .expect("a valid task")
}

fn pairs(fields: &[(&str, &str)]) -> Vec<(String, String)> {
    fields
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect()
}

/// Run `tasks` through a server on the system clock and return each result by `task_id`.
fn serve_all(config: ServeConfig, tasks: &[Task]) -> HashMap<String, TaskResult> {
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let server = Server::start(config, Arc::clone(&streams), None).expect("the server starts");
    let producer = Producer::new(Arc::clone(&streams), "hash_tasks").unbounded();
    for task in tasks {
        producer.send(task).expect("the task is sent");
    }
    let reader = ResultReader::new(Arc::clone(&streams), "hash_results", "readers", "reader");
    let mut results = HashMap::new();
    let started = Instant::now();
    while results.len() < tasks.len() {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "timed out waiting for results"
        );
        for received in reader
            .read(100, Some(Duration::from_millis(50)))
            .expect("results are read")
        {
            let result = received.result.expect("a valid result");
            results.insert(result.task_id().to_owned(), result);
            reader.ack(&[received.id]).expect("acknowledged");
        }
    }
    server.stop();
    server.join().expect("the server stops cleanly");
    assert_eq!(streams.xlen("hash_tasks").expect("xlen"), 0, "every task was removed");
    results
}

/// The result lines `run` writes for `lines`, in order, with the limits `serve` has by default.
fn batch(lines: &[String]) -> Vec<String> {
    let input = lines.join("\n");
    let mut output = Vec::new();
    let config = RunConfig {
        jobs: 1,
        settings: ServeConfig::new("batch", 0).settings,
        ..RunConfig::new()
    };
    legit_hasher::run(input.as_bytes(), &mut output, &config, &Finished::default()).expect("the batch runs");
    String::from_utf8(output)
        .expect("UTF-8")
        .lines()
        .map(str::to_owned)
        .collect()
}

/// A batch result line without its `line` field, which a task has no use for.
fn without_line(line: &str) -> String {
    let start = line.find(",\"line\":").expect("a batch line has `line`");
    let end = line[start + 1..].find(',').expect("`line` is followed by `status`") + start + 1;
    format!("{}{}", &line[..start], &line[end..])
}

fn parse(json: &str) -> Value {
    serde_json::from_str(json).unwrap_or_else(|error| panic!("{error}: {json}"))
}

/// One golden request as a batch line and as a task's payload fields.
struct Case {
    label: String,
    batch_line: String,
    fields: Vec<(String, String)>,
    /// Whether the message may name the task's fields where the batch's names its own.
    message_names_fields: bool,
}

/// The golden requests that are requests, each with every way a task can carry its source: a
/// path becomes inline bytes and a URL on the local server.
fn cases(server: &HttpServer) -> Vec<Case> {
    let fixtures = support::fixtures();
    let text = std::fs::read_to_string(fixtures.join("requests.jsonl")).expect("the golden requests");
    let mut cases = Vec::new();
    for line in text.lines() {
        let Ok(Value::Object(request)) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let id = match request.get("id") {
            Some(Value::String(id)) => id.clone(),
            Some(Value::Number(id)) => id.to_string(),
            _ => continue,
        };
        // A task ignores fields it doesn't know, as the contract says, so a misspelt field isn't a
        // stream error...
        if request
            .keys()
            .any(|key| !matches!(key.as_str(), "id" | "path" | "text" | "base64" | "options"))
        {
            continue;
        }
        let sources: Vec<(&str, &str)> = ["path", "text", "base64"]
            .into_iter()
            .filter_map(|name| request.get(name).map(|value| (name, value)))
            .map(|(name, value)| value.as_str().map(|value| (name, value)))
            .collect::<Option<_>>()
            .unwrap_or_default();
        if sources.len()
            != ["path", "text", "base64"]
                .iter()
                .filter(|name| request.contains_key(**name))
                .count()
        {
            continue;
        }
        let path = sources
            .iter()
            .find(|(name, _)| *name == "path")
            .map(|(_, path)| fixtures.join(path));
        if path.as_ref().is_some_and(|path| !path.is_file()) {
            // `read_failed` is the batch's; a URL that isn't there is `url_expired`, below...
            continue;
        }
        let mut variants = vec!["inline"];
        if let Some(path) = &path {
            variants.push("url");
            if std::fs::metadata(path).is_ok_and(|metadata| metadata.len() == 0) {
                // An empty field is an absent one in the contract, so empty bytes go by URL only...
                variants.remove(0);
            }
        }
        for variant in variants {
            let mut batch = serde_json::Map::new();
            batch.insert("id".to_owned(), json!(id));
            let mut fields = pairs(&[("id", &id)]);
            for (name, value) in &sources {
                match *name {
                    "text" => {
                        batch.insert("text".to_owned(), json!(value));
                        fields.push(("text_data".to_owned(), (*value).to_owned()));
                    }
                    "base64" => {
                        batch.insert("base64".to_owned(), json!(value));
                        fields.push(("image_data".to_owned(), (*value).to_owned()));
                    }
                    _ => {
                        let path = path.as_ref().expect("a path");
                        batch.insert("path".to_owned(), json!(path.to_str().expect("a UTF-8 path")));
                        let name = Path::new(value)
                            .file_name()
                            .and_then(|name| name.to_str())
                            .expect("a name");
                        if variant == "url" {
                            fields.push(("image_url".to_owned(), server.url(&format!("/files/{name}"))));
                        } else {
                            let bytes = std::fs::read(path).expect("readable");
                            fields.push(("image_data".to_owned(), support::base64(&bytes)));
                        }
                    }
                }
            }
            if let Some(options) = request.get("options") {
                batch.insert("options".to_owned(), options.clone());
                fields.push(("options".to_owned(), options.to_string()));
            }
            cases.push(Case {
                label: format!("{id} ({variant})"),
                batch_line: Value::Object(batch).to_string(),
                fields,
                message_names_fields: sources.len() != 1 || sources.iter().any(|(name, _)| *name == "base64"),
            });
        }
    }
    cases
}

#[test]
fn worker_results_equal_batch_results_for_every_source_and_definition() {
    let server = file_server();
    let cases = cases(&server);
    assert!(cases.len() >= 40, "{} cases", cases.len());
    let expected = batch(&cases.iter().map(|case| case.batch_line.clone()).collect::<Vec<_>>());
    let tasks: Vec<Task> = cases
        .iter()
        .enumerate()
        .map(|(index, case)| task(&format!("app_case{index}"), &case.fields))
        .collect();
    let results = serve_all(config_with(&server), &tasks);

    let mut definitions = std::collections::HashSet::new();
    let mut sources = std::collections::HashSet::new();
    for (index, case) in cases.iter().enumerate() {
        let label = &case.label;
        let result = &results[&format!("app_case{index}")];
        let object = result
            .get("result")
            .unwrap_or_else(|| panic!("{label}: a result object"));
        let batch_object = without_line(&expected[index]);
        let (served, wanted) = (parse(object), parse(&batch_object));
        if object != batch_object {
            // Only a message naming the request's fields may differ, and only in its words...
            assert!(
                case.message_names_fields,
                "{label}:\n  serve: {object}\n  batch: {batch_object}"
            );
            let strip = |mut value: Value| {
                let had = value
                    .as_object_mut()
                    .and_then(|object| object.remove("error"))
                    .is_some();
                (value, had)
            };
            assert_eq!(strip(served.clone()), strip(wanted), "{label}");
        }
        for hash in served["hashes"].as_array().into_iter().flatten() {
            if hash["value"].is_string() {
                definitions.insert(hash["id"].as_str().expect("an id").to_owned());
            }
        }
        sources.extend(case.fields.iter().map(|(name, _)| name.clone()));

        // The envelope: the result object's status, and its code where the contract has none of
        // its own...
        let status = served["status"].as_str().expect("a status");
        assert_eq!(result.status().as_str(), status, "{label}");
        if status == "error" {
            let code = served["error_type"].as_str().expect("a code");
            let no_source = !case
                .fields
                .iter()
                .any(|(name, _)| matches!(name.as_str(), "text_data" | "image_data" | "image_url"));
            let contract_code = if code == "no_source" && no_source {
                "invalid_task"
            } else {
                code
            };
            assert_eq!(result.error_type(), Some(contract_code), "{label}");
            assert_eq!(result.error(), served["error"].as_str(), "{label}");
        } else {
            assert_eq!(result.error_type(), None, "{label}");
        }
        assert_eq!(result.worker_id(), Some("test-worker_1"), "{label}");
        assert_eq!(result.model_id(), Some("1"), "{label}");
    }
    let mut definitions: Vec<String> = definitions.into_iter().collect();
    definitions.sort();
    assert_eq!(
        definitions,
        [
            "average-v1",
            "blockhash-v1",
            "difference-v1",
            "minhash-legacy-v1",
            "minhash-v1",
            "pdq-v1",
            "perceptual-v1",
            "simhash-v1"
        ],
        "every definition gave a hash through the worker"
    );
    for source in ["text_data", "image_data", "image_url"] {
        assert!(sources.contains(source), "{source} was served");
    }
}

#[test]
fn a_task_gives_its_own_id_or_its_task_id() {
    let options = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"}]}"#;
    let results = serve_all(
        config(),
        &[
            task(
                "app_own",
                &pairs(&[("id", "photo-7"), ("text_data", "x"), ("options", options)]),
            ),
            task("app_none", &pairs(&[("text_data", "x"), ("options", options)])),
        ],
    );
    let id = |task_id: &str| parse(results[task_id].get("result").expect("a result object"))["id"].clone();
    assert_eq!(id("app_own"), "photo-7");
    assert_eq!(id("app_none"), "app_none");
}

#[test]
fn errors_are_the_contracts_error_results() {
    let options = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"}]}"#;
    let server = file_server();
    let missing = server.url("/files/nothing-here.png");
    let results = serve_all(
        config_with(&server),
        &[
            task("app_nothing", &pairs(&[("options", options)])),
            task(
                "app_two",
                &pairs(&[("text_data", "x"), ("image_url", &missing), ("options", options)]),
            ),
            task("app_no_options", &pairs(&[("text_data", "x")])),
            task("app_bad_json", &pairs(&[("text_data", "x"), ("options", "{format: 1")])),
            task("app_missing", &pairs(&[("image_url", &missing), ("options", options)])),
            task(
                "app_model",
                &[
                    ("text_data".to_owned(), "x".to_owned()),
                    ("options".to_owned(), options.to_owned()),
                ],
            ),
            task("app_half_pair", &pairs(&[("a", "perceptual-v1:c3f00f3c99a5a55a")])),
            task(
                "app_pair_and_source",
                &pairs(&[("a", "x"), ("b", "y"), ("text_data", "z")]),
            ),
        ],
    );
    let code = |task_id: &str| results[task_id].error_type().map(str::to_owned);
    let object = |task_id: &str| parse(results[task_id].get("result").expect("a result object"));
    assert_eq!(code("app_nothing").as_deref(), Some("invalid_task"));
    assert_eq!(object("app_nothing")["error_type"], "no_source");
    assert_eq!(code("app_two").as_deref(), Some("no_source"));
    assert_eq!(code("app_no_options").as_deref(), Some("invalid_options"));
    assert_eq!(code("app_bad_json").as_deref(), Some("invalid_options"));
    assert_eq!(code("app_missing").as_deref(), Some("url_expired"));
    assert_eq!(object("app_missing")["error_type"], "url_expired");
    assert_eq!(results["app_missing"].get("http_status"), Some("404"));
    assert!(
        object("app_missing")["runner"].is_object(),
        "the runner reaches the caller"
    );
    assert!(results["app_model"].is_success());
    assert_eq!(code("app_half_pair").as_deref(), Some("invalid_task"));
    assert_eq!(object("app_half_pair")["error_type"], "invalid_request");
    assert_eq!(code("app_pair_and_source").as_deref(), Some("invalid_task"));

    // A model this worker isn't...
    let task = Task::builder("app", "post", "1")
        .task_id("app_other_model")
        .model_name("other/model")
        .field("text_data", "x")
        .field("options", options)
        .build()
        .expect("a task");
    let results = serve_all(config(), &[task]);
    let result = &results["app_other_model"];
    assert_eq!(result.error_type(), Some("unsupported_model"));
    assert_eq!(result.get("supported_models"), Some("[\"legit-hasher\"]"));
}

#[test]
fn distances_are_what_the_distance_command_gives() {
    let pairs_of = [
        ("perceptual-v1:c3f00f3c99a5a55a", "perceptual-v1:c3f00f3c99a5a55b"),
        ("perceptual-v1:c3f00f3c99a5a55a", "average-v1:c3f00f3c99a5a55b"),
        ("perceptual-v1:c3f00f3c99a5a55a", "perceptual-v1:zz"),
    ];
    let tasks: Vec<Task> = pairs_of
        .iter()
        .enumerate()
        .map(|(index, (a, b))| task(&format!("app_pair{index}"), &pairs(&[("id", "p"), ("a", a), ("b", b)])))
        .collect();
    let results = serve_all(config(), &tasks);
    for (index, (a, b)) in pairs_of.iter().enumerate() {
        let comparison = legit_hasher::compare(json!({"id": "p", "a": a, "b": b}).to_string().as_bytes(), 1);
        let expected = without_line(&serde_json::to_string(&comparison).expect("JSON"));
        let result = &results[&format!("app_pair{index}")];
        assert_eq!(result.get("result"), Some(expected.as_str()));
        assert_eq!(
            result.error_type(),
            comparison.error_type.map(legit_hasher::DistanceError::as_str)
        );
    }
}

#[test]
fn the_fast_lane_hashes_text_and_compares_pairs_and_refuses_images() {
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let server = Server::start(config(), Arc::clone(&streams), None).expect("the server starts");
    let caller = FastCaller::new(Arc::clone(&streams), "hash_tasks:fast", "hash");
    let options = r#"{"format":1,"definitions":[{"id":"minhash-v1","shingle":5,"band_keys":16},{"id":"simhash-v1","tokens":"words"}]}"#;
    let call = |fields: &[(&str, &str)]| {
        let task = fields
            .iter()
            .fold(Task::builder("app", "query", "0"), |builder, (name, value)| {
                builder.field(*name, *value)
            })
            .build()
            .expect("a task");
        caller.call(&task, Duration::from_secs(10)).expect("an answer")
    };

    let text = "your parcel is waiting: confirm your address today";
    let result = call(&[("id", "q1"), ("text_data", text), ("options", options)]);
    let line = json!({"id": "q1", "text": text, "options": parse(options)}).to_string();
    assert_eq!(result.get("result"), Some(without_line(&batch(&[line])[0]).as_str()));
    assert!(result.is_success());

    let result = call(&[("a", "pdq-v1:00"), ("b", "pdq-v1:00")]);
    assert_eq!(result.error_type(), Some("invalid_hash"));
    let a = "perceptual-v1:c3f00f3c99a5a55a";
    let result = call(&[("a", a), ("b", a)]);
    assert_eq!(parse(result.get("result").expect("a result"))["distance"], 0);

    let result = call(&[("image_data", "iVBORw0KGgo="), ("options", options)]);
    assert_eq!(result.error_type(), Some("invalid_task"));
    assert!(result.error().is_some_and(|error| error.contains("bulk task stream")));

    server.stop();
    let reports = server.join().expect("the server stops");
    assert_eq!(reports.fast.map(|fast| fast.results), Some(4));
}

#[test]
fn a_task_is_held_to_the_text_options_and_definition_limits_on_both_lanes() {
    let logs = logs();
    let simhash = r#"{"id":"simhash-v1","tokens":"words"}"#;
    let options_of = |definitions: &[&str]| format!(r#"{{"format":1,"definitions":[{}]}}"#, definitions.join(","));
    let long_text = "Z".repeat(usize::try_from(legit_hasher::serve::DEFAULT_MAX_TEXT_BYTES).expect("fits") + 1);
    let exact_text = "Z".repeat(usize::try_from(legit_hasher::serve::DEFAULT_MAX_TEXT_BYTES).expect("fits"));
    let seventeen = options_of(&[simhash; 17]);
    let repeated = options_of(&[simhash, r#"{"tokens":"words","id":"simhash-v1"}"#]);
    let padded = format!(
        r#"{{"format":1,"definitions":[{simhash}],"orientation":"ignore"{}}}"#,
        " ".repeat(legit_hasher::MAX_OPTIONS_BYTES)
    );
    let wide = options_of(&[r#"{"id":"minhash-v1","shingle":65}"#]);
    let unknown_key = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"}],"REJECTED_KEY":1}"#;
    let one = options_of(&[simhash]);
    /// A name, the task's fields, and the error code it gets, or `None` for a success.
    type Limited<'a> = (&'a str, Vec<(&'a str, &'a str)>, Option<&'a str>);
    let cases: Vec<Limited> = vec![
        (
            "long_text",
            vec![("text_data", &long_text), ("options", &one)],
            Some("too_large"),
        ),
        ("exact_text", vec![("text_data", &exact_text), ("options", &one)], None),
        (
            "seventeen",
            vec![("text_data", "x"), ("options", &seventeen)],
            Some("invalid_options"),
        ),
        (
            "repeated",
            vec![("text_data", "x"), ("options", &repeated)],
            Some("invalid_options"),
        ),
        (
            "padded",
            vec![("text_data", "x"), ("options", &padded)],
            Some("invalid_options"),
        ),
        (
            "unknown_key",
            vec![("text_data", "x"), ("options", unknown_key)],
            Some("invalid_options"),
        ),
        ("wide", vec![("text_data", "x"), ("options", &wide)], None),
    ];

    // The bulk lane...
    let tasks: Vec<Task> = cases
        .iter()
        .map(|(name, fields, _)| task(&format!("app_{name}"), &pairs(fields)))
        .collect();
    let results = serve_all(config(), &tasks);
    for (name, _, code) in &cases {
        assert_eq!(results[&format!("app_{name}")].error_type(), *code, "bulk {name}");
    }
    let object = parse(results["app_wide"].get("result").expect("a result object"));
    assert_eq!(
        object["hashes"][0]["error_type"], "invalid_parameter",
        "a shingle of 65"
    );

    // ...and the fast lane alike.
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let server = Server::start(config(), Arc::clone(&streams), None).expect("the server starts");
    let caller = FastCaller::new(Arc::clone(&streams), "hash_tasks:fast", "hash");
    for (name, fields, code) in &cases {
        let task = fields
            .iter()
            .fold(Task::builder("app", "query", "0"), |builder, (field, value)| {
                builder.field(*field, *value)
            })
            .build()
            .expect("a task");
        let result = caller.call(&task, Duration::from_secs(10)).expect("an answer");
        assert_eq!(result.error_type(), *code, "fast {name}");
    }
    server.stop();
    server.join().expect("the server stops");

    // The worker's own lines for a refused task carry the entry id and the code, never the
    // task's text...
    let logged = String::from_utf8(logs.lock().unwrap_or_else(PoisonError::into_inner).clone()).expect("UTF-8");
    let refusals: Vec<&str> = logged
        .lines()
        .filter(|line| line.contains("A task was answered with an error"))
        .collect();
    assert!(
        refusals
            .iter()
            .any(|line| line.contains("\"error_type\":\"too_large\"")),
        "a refused task was logged with its code"
    );
    for (index, line) in refusals.iter().enumerate() {
        assert!(
            line.contains("\"entry\":\""),
            "refusal log line {index} names its entry"
        );
    }
    // The rejected text is a run of `Z`s; a run of 32 can't be a task id's ULID, which is 26
    // characters and may hold `ZZZZ` by chance...
    let rejected_text = "Z".repeat(32);
    for (index, line) in logged.lines().enumerate() {
        let clean = !line.contains(&rejected_text) && !line.contains("REJECTED_KEY");
        assert!(clean, "log line {index} holds a task's rejected text");
    }
}

/// A server on a manual clock, the way the claim and shutdown scenarios need one.
struct Manual {
    clock: Clock,
    streams: MemoryStreams,
}

impl Manual {
    fn new() -> Self {
        let clock = Clock::manual(1_700_000_000_000);
        Self {
            streams: MemoryStreams::with_clock(clock.clone()),
            clock,
        }
    }

    fn start(&self) -> Server {
        self.start_with(config())
    }

    fn start_with(&self, mut config: ServeConfig) -> Server {
        config.fast = None;
        Server::start(config, Arc::new(self.streams.clone()), Some(self.clock.clone())).expect("the server starts")
    }

    fn send(&self, task: &Task) -> EntryId {
        let fields: Vec<(&[u8], &[u8])> = task
            .fields()
            .iter()
            .map(|(name, value)| (name.as_bytes(), value.as_bytes()))
            .collect();
        self.streams.xadd("hash_tasks", &fields).expect("added")
    }

    fn eventually(&self, what: &str, mut check: impl FnMut() -> bool) {
        let started = Instant::now();
        while !check() {
            self.clock.settle();
            assert!(
                started.elapsed() < Duration::from_secs(20),
                "timed out waiting for {what}"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn results(&self) -> Vec<TaskResult> {
        self.streams
            .entries("hash_results")
            .iter()
            .map(|entry| TaskResult::from_entry(entry).expect("a result"))
            .collect()
    }

    fn stop(&self, server: Server) -> legit_hasher::serve::Reports {
        server.stop();
        let started = Instant::now();
        while !server.is_finished() {
            assert!(started.elapsed() < Duration::from_secs(20), "the server didn't stop");
            self.clock.advance(Duration::from_millis(100));
            thread::sleep(Duration::from_millis(1));
        }
        server.join().expect("the server ran")
    }
}

#[test]
fn a_task_whose_worker_died_is_run_by_another_and_the_delivery_limit_ends_one_that_keeps_dying() {
    let h = Manual::new();
    let options = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words","chunk_keys":4}]}"#;
    let orphan = h.send(&task(
        "app_orphan",
        &pairs(&[("text_data", "orphan"), ("options", options)]),
    ));
    let poison = h.send(&task(
        "app_poison",
        &pairs(&[("text_data", "poison"), ("options", options)]),
    ));
    // Workers that read the tasks and died: once for the first, three times for the second...
    h.streams
        .xgroup_create("hash_tasks", "hash_workers")
        .expect("the group");
    h.streams
        .xreadgroup("hash_tasks", "hash_workers", "dead-1", 2, None)
        .expect("the first deliveries");
    for dead in ["dead-2", "dead-3"] {
        let claim = h
            .streams
            .xautoclaim("hash_tasks", "hash_workers", dead, Duration::ZERO, poison, 1)
            .expect("claim");
        assert_eq!(claim.claimed[0].id, poison);
    }

    let server = h.start();
    assert!(h.results().is_empty(), "nothing is claimed before the threshold");
    h.clock.advance(Duration::from_millis(2_300));
    h.eventually("both results", || h.results().len() == 2);
    h.stop(server);

    let results: HashMap<String, TaskResult> = h
        .results()
        .into_iter()
        .map(|result| (result.task_id().to_owned(), result))
        .collect();
    let orphan_result = &results["app_orphan"];
    assert!(orphan_result.is_success());
    assert_eq!(orphan_result.worker_id(), Some("test-worker_1"));
    let line = json!({"id": "app_orphan", "text": "orphan", "options": parse(options)}).to_string();
    assert_eq!(
        orphan_result.get("result"),
        Some(without_line(&batch(&[line])[0]).as_str())
    );
    assert_eq!(results["app_poison"].error_type(), Some("max_deliveries_exceeded"));
    for id in [orphan, poison] {
        assert!(
            h.streams
                .xpending_entry("hash_tasks", "hash_workers", id)
                .expect("read")
                .is_none()
        );
    }
    assert_eq!(h.streams.xlen("hash_tasks").expect("xlen"), 0);
}

#[test]
fn a_stop_releases_the_tasks_still_running_to_other_workers() {
    let h = Manual::new();
    let server_http = file_server();
    let options = r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#;
    let url = server_http.url("/stall-body/scene.png");
    let id = h.send(&task("app_slow", &pairs(&[("image_url", &url), ("options", options)])));
    let server = h.start_with(config_with(&server_http));
    let meter = server.meter();
    h.eventually("the fetch to start", || server.stats().in_flight == 1);

    let reports = h.stop(server);
    assert_eq!(reports.bulk.released, [id]);
    let pending = h
        .streams
        .xpending_entry("hash_tasks", "hash_workers", id)
        .expect("read")
        .expect("a released task stays pending");
    assert_eq!(pending.consumer, "test-worker_1");
    assert!(
        pending.idle >= Duration::from_secs(2),
        "released for an immediate claim"
    );
    assert_eq!(pending.deliveries, 1);
    server_http.release();
    // The handler counts its outcome before it lowers `in_flight`, so once `in_flight` is 0 the
    // task is counted, with no sleep to wait for it...
    h.eventually("the late handler to return", || meter.stats().in_flight == 0);
    // ...and its result, which the worker would write only after the handler returned, is not there.
    // This catches a late result written by the time the counts settle, not one written later.
    assert!(h.results().is_empty(), "the late result is discarded");
    // The one documented exception: the worker released the task when the grace ran out, while
    // its handler still ran, and the handler can't learn that, so its late return is counted as
    // answered. A change that counts it `released` updates this...
    let stats = meter.stats();
    assert_eq!(
        (stats.in_flight, stats.done, stats.failed, stats.released),
        (0, 1, 0, 0)
    );
    assert!(
        h.streams
            .consumers("hash_tasks", "hash_workers")
            .contains(&"test-worker_1".to_owned())
    );
}

#[test]
fn a_stop_lets_a_fetch_already_begun_finish_within_the_grace_and_releases_a_task_not_yet_begun() {
    let h = Manual::new();
    let server_http = file_server();
    let options = r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#;
    let slow = h.send(&task(
        "app_slow",
        &pairs(&[
            ("image_url", &server_http.url("/stall-body/scene.png")),
            ("options", options),
        ]),
    ));
    let server = h.start_with(config_with(&server_http));
    let meter = server.meter();
    // The server has the request, so the fetch has begun: past the check made before it...
    h.eventually("the fetch to start", || {
        server_http
            .requests()
            .iter()
            .any(|target| target == "/stall-body/scene.png")
    });

    server.stop();
    // A task that reaches the worker after the stop is released at once, while the first runs...
    let queued = h.send(&task(
        "app_queued",
        &pairs(&[("image_url", &server_http.url("/files/grey.png")), ("options", options)]),
    ));
    let pending = |id| {
        h.streams
            .xpending_entry("hash_tasks", "hash_workers", id)
            .expect("read")
    };
    h.eventually("the queued task to be released", || {
        pending(queued).is_some_and(|entry| entry.idle >= Duration::from_secs(2))
    });
    assert_eq!(server.stats().in_flight, 1, "the slow task still runs");
    assert!(
        server_http.requests().iter().all(|target| target != "/files/grey.png"),
        "the queued task was never fetched"
    );

    // ...and the fetch already begun ends inside the grace, so its task is answered here.
    server_http.release();
    h.eventually("the slow task's result", || h.results().len() == 1);
    let reports = h.stop(server);
    assert_eq!(reports.bulk.released, [queued]);
    // The queued task was released before its handler ran, so it's counted nowhere...
    let stats = meter.stats();
    assert_eq!(
        (stats.in_flight, stats.done, stats.failed, stats.released),
        (0, 1, 0, 0)
    );
    let results = h.results();
    assert_eq!(results[0].task_id(), "app_slow");
    assert!(results[0].is_success(), "{:?}", results[0].fields());
    assert_eq!(results[0].worker_id(), Some("test-worker_1"));
    assert!(pending(slow).is_none(), "the answered task is acknowledged");
    assert_eq!(pending(queued).expect("still pending").deliveries, 1);
}

#[test]
fn a_task_whose_lease_is_lost_while_it_runs_is_counted_released_not_answered() {
    let h = Manual::new();
    let server_http = file_server();
    let options = r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#;
    let url = server_http.url("/stall-body/scene.png");
    let id = h.send(&task("app_taken", &pairs(&[("image_url", &url), ("options", options)])));
    let server = h.start_with(config_with(&server_http));
    let meter = server.meter();
    h.eventually("the fetch to start", || server.stats().in_flight == 1);
    // Another worker claims the task while its fetch stalls, and the next renewal finds it gone...
    let claimed = h
        .streams
        .xclaim_justid("hash_tasks", "hash_workers", "another-worker", &[id], None)
        .expect("claimed");
    assert_eq!(claimed, [id]);
    // The renewal is due within the second, and `advance` settles every thread after each timer it
    // fires, so the renewal has found the lease lost before the body is let through...
    h.clock.advance(Duration::from_secs(1));
    server_http.release();
    // Wait for the handler to return: it counts its outcome before it lowers `in_flight`, so once
    // `in_flight` is 0 again the outcome is counted, whichever it is, and the counts are final...
    let started = Instant::now();
    while meter.stats().in_flight != 0 {
        assert!(started.elapsed() < Duration::from_secs(20), "the handler didn't return");
        h.clock.advance(Duration::from_millis(100));
        thread::sleep(Duration::from_millis(2));
    }
    let stats = meter.stats();
    assert_eq!(
        (stats.in_flight, stats.done, stats.failed, stats.released),
        (0, 0, 0, 1),
        "its answer is discarded, so it's neither answered nor failed"
    );
    h.stop(server);
    assert!(h.results().is_empty(), "the answer was discarded");
}

// Fetching by URL...

fn fetcher(server: &HttpServer, adjust: impl FnOnce(&mut FetchPolicy)) -> Fetcher {
    let mut policy = local_policy(server);
    adjust(&mut policy);
    Fetcher::new(policy)
}

#[test]
fn a_fetch_reads_the_body_and_refuses_one_over_the_cap_without_holding_it() {
    let server = file_server();
    let files = committed_files();
    let (_, scene) = files.iter().find(|(name, _)| name == "scene.png").expect("scene.png");
    let size = scene.len() as u64;
    let url = server.url("/files/scene.png");

    let fetched = fetcher(&server, |policy| policy.max_bytes = size)
        .fetch(&url)
        .expect("exactly at the cap");
    assert_eq!(&fetched.bytes, scene);
    let refused = fetcher(&server, |policy| policy.max_bytes = size - 1)
        .fetch(&url)
        .expect_err("one over");
    assert_eq!(refused.code, RequestError::TooLarge);

    // Refused from its `Content-Length` before the body is read...
    let refused = fetcher(&server, |_| {})
        .fetch(&server.url("/declared-big"))
        .expect_err("declared too large");
    assert_eq!(refused.code, RequestError::TooLarge);

    // ...or, with no length, as soon as the bytes pass the cap, while the server would send a GiB.
    let started = Instant::now();
    let refused = fetcher(&server, |policy| policy.max_bytes = 1 << 20)
        .fetch(&server.url("/endless"))
        .expect_err("endless");
    assert_eq!(refused.code, RequestError::TooLarge);
    assert!(started.elapsed() < Duration::from_secs(5));
    thread::sleep(Duration::from_millis(200));
    assert!(
        server.endless_sent() < 64 << 20,
        "the client stopped reading at the cap: {} bytes sent",
        server.endless_sent()
    );
}

#[test]
fn a_fetch_that_takes_too_long_fails() {
    let server = file_server();
    for target in ["/stall-headers", "/stall-body/scene.png"] {
        let started = Instant::now();
        let refused = fetcher(&server, |policy| policy.timeout = Duration::from_millis(500))
            .fetch(&server.url(target))
            .expect_err(target);
        assert_eq!(refused.code, RequestError::DownloadFailed, "{target}");
        assert!(
            refused.message.contains("took longer than allowed"),
            "{target}: {}",
            refused.message
        );
        assert!(started.elapsed() < Duration::from_secs(5), "{target}");
    }
    server.release();
}

#[test]
fn a_redirect_is_followed_only_when_redirects_are_turned_on() {
    let server = file_server();
    // None by default: a redirect is `download_failed`, and its target is never asked for...
    let refused = fetcher(&server, |_| {})
        .fetch(&server.url("/redirect/1/grey.png"))
        .expect_err("not followed");
    assert_eq!(refused.code, RequestError::DownloadFailed);
    assert!(refused.message.contains("doesn't follow"), "{}", refused.message);
    assert!(server.requests().iter().all(|target| target != "/files/grey.png"));

    let fetched = fetcher(&server, |policy| policy.max_redirects = 3)
        .fetch(&server.url("/redirect/3/scene.png"))
        .expect("three redirects");
    assert!(!fetched.bytes.is_empty());
    let refused = fetcher(&server, |policy| policy.max_redirects = 3)
        .fetch(&server.url("/redirect/4/scene.png"))
        .expect_err("four");
    assert_eq!(refused.code, RequestError::DownloadFailed);
    assert!(refused.message.contains("more than 3 times"), "{}", refused.message);
}

#[test]
fn a_redirects_own_body_is_never_read() {
    let server = HttpServer::start(vec![("one.bin", b"x".to_vec())]);
    let one_byte = |policy: &mut FetchPolicy| {
        policy.max_bytes = 1;
        policy.max_redirects = 1;
    };
    // A 1-byte cap, a redirect with a 2-byte body, and a 1-byte final body: the cap holds the
    // body returned, and the redirect's is closed unread...
    let fetched = fetcher(&server, one_byte)
        .fetch(&server.url("/redirect-body/2/one.bin"))
        .expect("the final body is within the cap");
    assert_eq!(fetched.bytes, b"x");
    // ...even when it would never end.
    let started = Instant::now();
    let fetched = fetcher(&server, one_byte)
        .fetch(&server.url("/redirect-endless/one.bin"))
        .expect("the endless redirect body is not read");
    assert_eq!(fetched.bytes, b"x");
    assert!(started.elapsed() < Duration::from_secs(5));
    thread::sleep(Duration::from_millis(200));
    assert!(
        server.endless_sent() < 16 << 20,
        "the redirect's body was not drained: {} bytes sent",
        server.endless_sent()
    );
}

#[test]
fn an_allowed_host_is_allowed_on_one_port_even_through_a_redirect() {
    let server = file_server();
    let other = file_server();
    // `127.0.0.1` is allowed on the first server's port, and its range is open, but not on the
    // other's port...
    let refused = fetcher(&server, |_| {})
        .fetch(&other.url("/files/scene.png"))
        .expect_err("another port");
    assert_eq!(refused.code, RequestError::HostNotAllowed);
    assert!(refused.message.contains("port"), "{}", refused.message);
    let refused = fetcher(&server, |policy| policy.max_redirects = 3)
        .fetch(&server.url(&format!("/elsewhere/{}/scene.png", other.port)))
        .expect_err("redirected to another port");
    assert_eq!(refused.code, RequestError::HostNotAllowed);
    assert!(other.requests().is_empty(), "the other port was never connected to");
    // An entry for both ports allows both...
    let fetched = Fetcher::new(
        local_policy(&server)
            .allow_host(&format!("127.0.0.1:{}", other.port))
            .expect("valid"),
    )
    .fetch(&other.url("/files/scene.png"));
    assert!(fetched.is_ok());
}

#[test]
fn a_host_off_the_allowlist_is_refused_even_through_a_redirect() {
    let server = file_server();
    // `localhost` isn't listed, only `127.0.0.1`...
    let refused = fetcher(&server, |_| {})
        .fetch(&format!("http://localhost:{}/files/scene.png", server.port))
        .expect_err("not listed");
    assert_eq!(refused.code, RequestError::HostNotAllowed);
    let refused = fetcher(&server, |policy| policy.max_redirects = 3)
        .fetch(&server.url("/away/scene.png"))
        .expect_err("redirected away");
    assert_eq!(refused.code, RequestError::HostNotAllowed);
    assert!(
        refused.message.contains("`localhost` isn't on this worker's allowlist"),
        "{}",
        refused.message
    );
    // Plain `http` without the flag...
    let refused = fetcher(&server, |policy| policy.allow_http = false)
        .fetch(&server.url("/files/scene.png"))
        .expect_err("http");
    assert_eq!(refused.code, RequestError::HostNotAllowed);
    assert!(server.requests().iter().all(|target| target != "/files/scene.png"));
}

#[test]
fn a_user_or_password_is_never_sent_over_plain_http() {
    let server = file_server();
    let with_user = server
        .url("/files/scene.png")
        .replacen("http://", "http://user:PASSWORD-SECRET@", 1);
    let refused = fetcher(&server, |_| {}).fetch(&with_user).expect_err("in the clear");
    assert_eq!(refused.code, RequestError::HostNotAllowed);
    assert!(refused.message.contains("in the clear"), "{}", refused.message);
    let refused = fetcher(&server, |policy| policy.max_redirects = 3)
        .fetch(&server.url("/with-user/scene.png"))
        .expect_err("redirected to a URL with a user");
    assert_eq!(refused.code, RequestError::HostNotAllowed);
    let secret_sent = !refused.message.contains("SECRET");
    assert!(secret_sent, "the refusal names no password");
    assert!(server.requests().iter().all(|target| target != "/files/scene.png"));
}

#[test]
fn an_allowed_name_that_resolves_to_loopback_is_refused_before_connecting() {
    let server = file_server();
    let mut policy = FetchPolicy::new()
        .allow_host(&format!("localhost:{}", server.port))
        .expect("valid");
    policy.allow_http = true;
    let refused = Fetcher::new(policy)
        .fetch(&format!("http://localhost:{}/files/grey.png", server.port))
        .expect_err("loopback");
    assert_eq!(refused.code, RequestError::HostNotAllowed);
    assert!(refused.message.contains("loopback"), "{}", refused.message);
    assert!(
        server.requests().iter().all(|target| !target.contains("grey.png")),
        "no connection was made"
    );
}

#[test]
fn a_fetch_names_itself_with_its_user_agent() {
    let server = file_server();
    fetcher(&server, |_| {})
        .fetch(&server.url("/files/grey.png"))
        .expect("fetched");
    let custom = local_policy(&server)
        .with_user_agent("photo-indexer/2 (+https://example.com/bot)")
        .expect("valid");
    Fetcher::new(custom)
        .fetch(&server.url("/files/scene.png"))
        .expect("fetched");
    assert_eq!(
        server.user_agents(),
        [
            format!("legit-hasher/{}", env!("CARGO_PKG_VERSION")),
            "photo-indexer/2 (+https://example.com/bot)".to_owned()
        ]
    );
}

#[test]
fn a_fetch_reports_refusals_and_failures_of_the_server() {
    let server = file_server();
    for (target, code) in [
        ("/expired", RequestError::UrlExpired),
        ("/missing", RequestError::UrlExpired),
        ("/broken", RequestError::DownloadFailed),
    ] {
        assert_eq!(
            fetcher(&server, |_| {})
                .fetch(&server.url(target))
                .expect_err(target)
                .code,
            code,
            "{target}"
        );
    }
    let expired = fetcher(&server, |_| {})
        .fetch(&server.url("/expired"))
        .expect_err("403");
    assert!(
        expired
            .message
            .contains("for a URL with no signature, the object is gone or not public"),
        "{}",
        expired.message
    );
    // Nothing listens on the port of a server that's gone...
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("a port")
        .local_addr()
        .expect("an address")
        .port();
    let refused = Fetcher::new(
        local_policy(&server)
            .allow_host(&format!("127.0.0.1:{port}"))
            .expect("valid"),
    )
    .fetch(&format!("http://127.0.0.1:{port}/x.png"))
    .expect_err("closed port");
    assert_eq!(refused.code, RequestError::DownloadFailed);
}

#[test]
fn a_refused_status_is_url_expired_or_download_failed_and_the_failure_keeps_it() {
    let server = file_server();
    let fetch = |target: &str| {
        fetcher(&server, |_| {})
            .fetch_with_status(&server.url(target))
            .expect_err(target)
    };
    for status in [401, 403, 404, 410] {
        let failure = fetch(&format!("/status/{status}"));
        assert_eq!(failure.error.code, RequestError::UrlExpired, "{status}");
        assert_eq!(failure.status, Some(status));
        // `fetch` fails the same way, without the status...
        let error = fetcher(&server, |_| {})
            .fetch(&server.url(&format!("/status/{status}")))
            .expect_err("refused");
        assert_eq!(error, failure.error);
    }
    for status in [400, 405, 429, 500, 503] {
        let failure = fetch(&format!("/status/{status}"));
        assert_eq!(failure.error.code, RequestError::DownloadFailed, "{status}");
        assert_eq!(failure.status, Some(status));
        assert_eq!(
            failure.error.message,
            format!("`{}` answered `{status}`", server.url(&format!("/status/{status}")))
        );
    }
    // A credential refused reads as one; a missing object reads as missing, not as a signature...
    assert!(fetch("/status/403").error.message.contains("its signature has expired"));
    for (status, meaning) in [
        (404, "there is no object at this URL"),
        (410, "the object is gone for good"),
    ] {
        let message = fetch(&format!("/status/{status}")).error.message;
        assert!(message.ends_with(meaning), "{message}");
        assert!(!message.contains("signature"), "{message}");
    }
    // A redirect not followed is `download_failed` with its own status...
    let failure = fetch("/redirect/1/grey.png");
    assert_eq!(failure.error.code, RequestError::DownloadFailed);
    assert_eq!(failure.status, Some(302));
    // ...and one followed past the limit too, with the status of the last answer.
    let failure = fetcher(&server, |policy| policy.max_redirects = 1)
        .fetch_with_status(&server.url("/redirect/2/grey.png"))
        .expect_err("two");
    assert_eq!(
        (failure.error.code, failure.status),
        (RequestError::DownloadFailed, Some(302))
    );
    // A followed redirect to a refused status gives that status...
    let failure = fetcher(&server, |policy| policy.max_redirects = 1)
        .fetch_with_status(&server.url("/redirect/1/nothing-here.png"))
        .expect_err("missing");
    assert_eq!(
        (failure.error.code, failure.status),
        (RequestError::UrlExpired, Some(404))
    );

    // A failure with no HTTP answer has no status: a host refused, a connection that fails, a
    // timeout, a body over the cap...
    let refused = fetch_failure_without_answer(&server);
    for (what, failure) in refused {
        assert_eq!(failure.status, None, "{what}");
    }
    server.release();
}

/// Failures with no HTTP answer to give a status: a host off the allowlist, a closed port, a
/// timeout, and bodies over the cap, declared or read.
fn fetch_failure_without_answer(server: &HttpServer) -> Vec<(&'static str, legit_hasher::serve::FetchFailure)> {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("a port")
        .local_addr()
        .expect("an address")
        .port();
    let closed = Fetcher::new(
        local_policy(server)
            .allow_host(&format!("127.0.0.1:{port}"))
            .expect("valid"),
    );
    let failures = vec![
        (
            "host",
            fetcher(server, |_| {}).fetch_with_status("http://images.example.com/a.jpg"),
        ),
        (
            "connect",
            closed.fetch_with_status(&format!("http://127.0.0.1:{port}/x.png")),
        ),
        (
            "timeout",
            fetcher(server, |policy| policy.timeout = Duration::from_millis(300))
                .fetch_with_status(&server.url("/stall-headers")),
        ),
        (
            "declared",
            fetcher(server, |_| {}).fetch_with_status(&server.url("/declared-big")),
        ),
        (
            "read",
            fetcher(server, |policy| policy.max_bytes = 1024).fetch_with_status(&server.url("/endless")),
        ),
    ];
    let expected = [
        RequestError::HostNotAllowed,
        RequestError::DownloadFailed,
        RequestError::DownloadFailed,
        RequestError::TooLarge,
        RequestError::TooLarge,
    ];
    failures
        .into_iter()
        .zip(expected)
        .map(|((what, result), code)| {
            let failure = result.expect_err(what);
            assert_eq!(failure.error.code, code, "{what}");
            (what, failure)
        })
        .collect()
}

#[test]
fn an_error_result_carries_http_status_only_when_the_fetch_ended_on_a_refused_status() {
    let server = file_server();
    let options = r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#;
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .expect("a port")
        .local_addr()
        .expect("an address")
        .port();
    let secret = "?X-Amz-Signature=QUERY-SECRET";
    let cases: Vec<(String, &str, Option<&str>)> = vec![
        (server.url(&format!("/status/401{secret}")), "url_expired", Some("401")),
        (server.url(&format!("/status/403{secret}")), "url_expired", Some("403")),
        (server.url(&format!("/status/404{secret}")), "url_expired", Some("404")),
        (server.url(&format!("/status/410{secret}")), "url_expired", Some("410")),
        (
            server.url(&format!("/status/500{secret}")),
            "download_failed",
            Some("500"),
        ),
        (
            server.url(&format!("/redirect/1/grey.png{secret}")),
            "download_failed",
            Some("302"),
        ),
        (
            format!("https://images.example.com/a.jpg{secret}"),
            "host_not_allowed",
            None,
        ),
        (
            format!("http://127.0.0.1:{port}/x.png{secret}"),
            "download_failed",
            None,
        ),
        (server.url(&format!("/stall-headers{secret}")), "download_failed", None),
        (server.url(&format!("/declared-big{secret}")), "too_large", None),
    ];
    let tasks: Vec<Task> = cases
        .iter()
        .enumerate()
        .map(|(index, (url, _, _))| {
            task(
                &format!("app_status{index}"),
                &pairs(&[("image_url", url), ("options", options)]),
            )
        })
        .collect();
    let mut config = config_with(&server);
    config.fetch = config.fetch.allow_host(&format!("127.0.0.1:{port}")).expect("valid");
    config.fetch.timeout = Duration::from_millis(500);
    config.fetch.connect_retries = 0;
    let results = serve_all(config, &tasks);
    server.release();
    for (index, (_, code, status)) in cases.iter().enumerate() {
        let result = &results[&format!("app_status{index}")];
        assert_eq!(result.error_type(), Some(*code), "case {index}");
        assert_eq!(result.get("http_status"), *status, "case {index}");
        assert_eq!(
            parse(result.get("result").expect("a result object"))["error_type"],
            *code
        );
        for (name, value) in result.fields() {
            assert!(
                !value.contains("SECRET"),
                "case {index}: field `{name}` holds the query"
            );
        }
    }
}

#[test]
fn an_error_result_over_the_limits_keeps_its_code_and_drops_its_extra_fields() {
    let server = file_server();
    let options = r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#;
    let url = server.url("/status/404");
    let task = task("app_big", &pairs(&[("image_url", &url), ("options", options)]));
    let mut config = config_with(&server);
    // Room for the task and a bare error, not for the result object beside it...
    config.worker.limits.max_entry_bytes = 450;
    let results = serve_all(config, &[task]);
    let result = &results["app_big"];
    assert_eq!(result.error_type(), Some("url_expired"));
    assert_eq!(result.get("result"), None, "the result object was dropped");
    assert_eq!(
        result.get("http_status"),
        None,
        "dropped with it, as the README says it may be"
    );
}

#[test]
fn a_query_string_or_user_reaches_no_log_line_and_no_result() {
    let logs = logs();
    let server = file_server();
    let options = r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#;
    let secret = "?X-Amz-Signature=QUERY-SECRET-1&token=QUERY-SECRET-2";
    let with_user = |target: &str| {
        server
            .url(target)
            .replacen("http://", "http://user:PASSWORD-SECRET@", 1)
    };
    let urls = [
        server.url(&format!("/files/scene.png{secret}")),
        with_user(&format!("/files/scene.png{secret}")),
        server.url(&format!("/missing{secret}")),
        server.url(&format!("/expired{secret}")),
        server.url(&format!("/declared-big{secret}")),
        server.url(&format!("/away/scene.png{secret}")),
        server.url(&format!("/redirect/9/scene.png{secret}")),
        server.url(&format!("/with-user/scene.png{secret}")),
        format!("http://localhost:{}/files/scene.png{secret}", server.port),
        format!("https://images.example.com/a.jpg{secret}"),
        format!("not a url {secret}"),
    ];
    let tasks: Vec<Task> = urls
        .iter()
        .enumerate()
        .map(|(index, url)| {
            task(
                &format!("app_url{index}"),
                &pairs(&[("image_url", url), ("options", options)]),
            )
        })
        .collect();
    let mut config = config_with(&server);
    config.fetch.max_bytes = 4096;
    config.fetch.max_redirects = 3;
    let results = serve_all(config, &tasks);

    assert!(results["app_url0"].is_success() || results["app_url0"].error_type() == Some("too_large"));
    let mut codes: Vec<&str> = results.values().filter_map(TaskResult::error_type).collect();
    codes.sort_unstable();
    assert!(
        codes.contains(&"download_failed") && codes.contains(&"host_not_allowed") && codes.contains(&"url_expired")
    );
    // Each check names the place, never the value, so a failure prints no secret...
    for (task_id, result) in &results {
        for (name, value) in result.fields() {
            let clean = !value.contains("SECRET");
            assert!(clean, "{task_id}: result field `{name}` holds a secret");
        }
    }
    let logged = String::from_utf8(logs.lock().unwrap_or_else(PoisonError::into_inner).clone()).expect("UTF-8");
    let fetch_lines: Vec<&str> = logged
        .lines()
        .filter(|line| line.contains("An image_url couldn't be fetched"))
        .collect();
    assert!(!fetch_lines.is_empty(), "the failures were logged");
    for (index, line) in fetch_lines.iter().enumerate() {
        // The entry id, the code and the host; not the path, which is the task's own text...
        let shaped = line.contains("\"entry\":")
            && line.contains("\"error_type\":")
            && line.contains("\"host\":")
            && !line.contains("/missing")
            && !line.contains("scene.png");
        assert!(
            shaped,
            "fetch failure log line {index} has the entry, code and host only"
        );
    }
    for (index, line) in logged.lines().enumerate() {
        let clean = !line.contains("SECRET");
        assert!(clean, "log line {index} holds a secret");
    }
    // The server itself was asked with the query, as it must be...
    assert!(server.requests().iter().any(|target| target.contains("QUERY-SECRET-1")));
}

// Reusing connections, against a server that keeps them open as an object store does...

/// The small files the connection tests fetch.
fn keep_alive_server() -> HttpServer {
    HttpServer::keep_alive(vec![("one.bin", b"x".to_vec()), ("two.bin", b"yy".to_vec())])
}

#[test]
fn sequential_fetches_from_one_host_reuse_one_connection() {
    let server = keep_alive_server();
    let fetcher = fetcher(&server, |_| {});
    for _ in 0..200 {
        assert_eq!(
            fetcher.fetch(&server.url("/files/one.bin")).expect("fetched").bytes,
            b"x"
        );
    }
    assert_eq!(server.requests().len(), 200);
    assert_eq!(server.connections(), 1, "one connection, reused 199 times");
}

#[test]
fn eight_threads_hold_at_most_eight_connections() {
    let server = keep_alive_server();
    let fetcher = Arc::new(fetcher(&server, |policy| policy.max_idle_connections = Some(8)));
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let fetcher = Arc::clone(&fetcher);
            let url = server.url("/files/two.bin");
            thread::spawn(move || {
                for _ in 0..50 {
                    assert_eq!(fetcher.fetch(&url).expect("fetched").bytes, b"yy");
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().expect("the thread ran");
    }
    assert_eq!(server.requests().len(), 400);
    // At most 8 are in use at once, so a new one is opened only when all 8 are, or when one was
    // closed: the pool closes an idle connection that its probe finds closed or holding stray
    // bytes before it would reuse it. This server closes none, so 8 is expected; the margin of 2
    // is for such a probe on a loaded test host, and is still far from one connection a fetch.
    let opened = server.connections();
    assert!(opened <= 10, "{opened} connections for 400 fetches on 8 threads");
}

#[test]
fn a_worker_keeps_a_connection_a_job_and_counts_them_in_its_heartbeat() {
    let server = keep_alive_server();
    let mut config = config_with(&server);
    config.worker.concurrency = 8;
    let options = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"}]}"#;
    let tasks: Vec<Task> = (0..120)
        .map(|index| {
            task(
                &format!("app_c{index}"),
                &pairs(&[("image_url", &server.url("/files/one.bin")), ("options", options)]),
            )
        })
        .collect();
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let server_worker = Server::start(config, Arc::clone(&streams), None).expect("the server starts");
    let producer = Producer::new(Arc::clone(&streams), "hash_tasks");
    for task in &tasks {
        producer.send(task).expect("sent");
    }
    let started = Instant::now();
    while server_worker.stats().done < 120 {
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "the tasks weren't all answered"
        );
        thread::sleep(Duration::from_millis(10));
    }
    let stats = server_worker.stats();
    server_worker.stop();
    server_worker.join().expect("the server stops cleanly");
    // Each task's one byte isn't an image: every task fails `decode_failed` after its fetch...
    assert_eq!(stats.fetched, 120);
    assert_eq!(stats.connections_opened, server.connections());
    assert!(stats.connections_opened <= 10, "{stats:?}");
    assert_eq!(stats.connections_opened + stats.connections_reused, 120, "{stats:?}");
    assert_eq!(stats.connect_retries, 0);
}

#[test]
fn an_idle_connection_is_not_reused_past_the_idle_timeout_and_is_closed() {
    let server = keep_alive_server();
    let fetcher = fetcher(&server, |policy| policy.idle_timeout = Duration::from_millis(300));
    fetcher.fetch(&server.url("/files/one.bin")).expect("fetched");
    assert!(!fetcher.close_idle(), "not idle long enough yet");
    fetcher.fetch(&server.url("/files/one.bin")).expect("fetched");
    assert_eq!(server.connections(), 1);
    thread::sleep(Duration::from_millis(400));
    fetcher.fetch(&server.url("/files/one.bin")).expect("fetched");
    assert_eq!(
        server.connections(),
        2,
        "a connection past the idle timeout isn't reused"
    );

    // With no fetch for the idle timeout, the idle connections are closed, not merely skipped...
    thread::sleep(Duration::from_millis(400));
    assert!(fetcher.close_idle());
    let started = Instant::now();
    while server.closed() < 2 {
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the idle connection stayed open"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert!(!fetcher.close_idle(), "nothing left to close");

    // ...and a worker does it by itself once its tasks stop coming.
    let other = keep_alive_server();
    let mut config = config_with(&other);
    config.fetch.idle_timeout = Duration::from_millis(200);
    let options = r#"{"format":1,"definitions":[{"id":"simhash-v1","tokens":"words"}]}"#;
    let task = task(
        "app_idle",
        &pairs(&[("image_url", &other.url("/files/one.bin")), ("options", options)]),
    );
    let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
    let worker = Server::start(config, Arc::clone(&streams), None).expect("the server starts");
    Producer::new(Arc::clone(&streams), "hash_tasks")
        .send(&task)
        .expect("sent");
    let started = Instant::now();
    while other.closed() < 1 {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the worker kept its idle connection"
        );
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(worker.stats().done, 1);
    worker.stop();
    worker.join().expect("the server stops cleanly");
}

#[test]
fn a_redirects_connection_is_closed_and_never_reused() {
    // A redirect with a body, and one with none, which `ureq` would pool before the fetcher sees
    // it; followed, and not followed...
    for (target, max_redirects) in [
        ("/redirect-body/2/one.bin", 1),
        ("/redirect/1/one.bin", 1),
        ("/redirect/1/one.bin", 0),
        // ...and a body-less one after an informational `103` head, which `ureq` reads past to the
        // redirect: sent in one write, and in pieces that split both status lines and the end of
        // the first head...
        ("/early-redirect/one.bin", 1),
        ("/early-redirect/one.bin", 0),
        ("/early-redirect-split/one.bin", 1),
        ("/early-redirect-split/one.bin", 0),
    ] {
        let server = keep_alive_server();
        let fetcher = fetcher(&server, |policy| policy.max_redirects = max_redirects);
        let fetched = fetcher.fetch(&server.url(target));
        assert_eq!(fetched.is_ok(), max_redirects == 1, "{target}: {fetched:?}");
        fetcher.fetch(&server.url("/files/one.bin")).expect("fetched");
        fetcher.fetch(&server.url("/files/one.bin")).expect("fetched");
        let seen = server.seen();
        let targets: Vec<(u64, &str)> = seen
            .iter()
            .map(|seen| (seen.connection, seen.target.as_str()))
            .collect();
        // The redirect's connection carried the redirect only, and was closed with its body
        // unread; the next request opened another, which the ones after reused...
        let followed = usize::from(max_redirects == 1);
        let mut expected = vec![(1, target)];
        expected.extend(std::iter::repeat_n((2, "/files/one.bin"), 2 + followed));
        assert_eq!(targets, expected, "{target}, {max_redirects} redirects");
        let started = Instant::now();
        while server.closed() < 1 {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "{target}: the redirect's connection stayed open"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[test]
fn a_reused_connection_carries_no_cookie_or_credential_to_the_next_fetch() {
    let server = keep_alive_server();
    let fetcher = fetcher(&server, |_| {});
    fetcher.fetch(&server.url("/cookie/one.bin")).expect("fetched");
    fetcher.fetch(&server.url("/files/two.bin")).expect("fetched");
    fetcher.fetch(&server.url("/cookie/two.bin")).expect("fetched");
    fetcher.fetch(&server.url("/files/one.bin")).expect("fetched");
    let seen = server.seen();
    assert_eq!(seen.len(), 4);
    assert!(seen.iter().all(|seen| seen.connection == 1), "one connection: {seen:?}");
    // No cookie a response set, and no `Authorization`: a URL's user and password are refused
    // over plain `http`, which is all this server speaks, and over `https` they go with their own
    // URL's request only, on a connection pooled under that user, which no other URL shares...
    assert!(
        seen.iter()
            .all(|seen| seen.cookie.is_none() && seen.authorization.is_none()),
        "{seen:?}"
    );
}

#[test]
fn serve_help_prints_the_help_and_exits_0() {
    let help = crate::support::run(&["help"], b"");
    assert_eq!(help.status.code(), Some(0));
    for flag in ["--help", "-h"] {
        let run = crate::support::run(&["serve", flag], b"");
        assert_eq!(
            run.status.code(),
            Some(0),
            "serve {flag}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(run.stdout, help.stdout, "serve {flag} prints the help");
        assert!(
            run.stderr.is_empty(),
            "serve {flag}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
}
