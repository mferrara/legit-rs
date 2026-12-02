//! The envelopes against the conformance fixtures: building each from typed values gives the
//! fixture's fields exactly, and parsing the fixture and writing it back loses nothing.

use legit_streams::{Entry, EntryId, Limits, Status, Task, TaskResult};
use serde_json::Value;

use crate::support::{self, Case, pairs, string};

fn optional(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

fn build_task(case: &Case) -> Task {
    let build = &case.build;
    let mut builder = Task::builder(
        string(&build["source"]),
        string(&build["model_type"]),
        string(&build["model_id"]),
    );
    if let Some(task_id) = optional(&build["task_id"]) {
        builder = builder.task_id(task_id);
    }
    if let Some(task_name) = optional(&build["task_name"]) {
        builder = builder.task_name(task_name);
    }
    if let Some(model_name) = optional(&build["model_name"]) {
        builder = builder.model_name(model_name);
    }
    if let Some(reply_to) = optional(&build["reply_to"]) {
        builder = builder.reply_to(reply_to);
    }
    for (name, value) in pairs(&build["extra"]) {
        builder = builder.field(name, value);
    }
    builder.build().unwrap_or_else(|error| panic!("{}: {error}", case.name))
}

fn build_result(case: &Case) -> TaskResult {
    let build = &case.build;
    let task_id = string(&build["task_id"]);
    let mut builder = match build["status"].as_str() {
        Some("success") => TaskResult::success(task_id),
        Some("error") => TaskResult::failure(task_id, string(&build["error"])),
        other => panic!("{}: unknown status {other:?}", case.name),
    };
    if let Some(error_type) = optional(&build["error_type"]) {
        builder = builder.error_type(error_type);
    }
    if let Some(model_type) = optional(&build["model_type"]) {
        builder = builder.model_type(model_type);
    }
    if let Some(model_id) = optional(&build["model_id"]) {
        builder = builder.model_id(model_id);
    }
    if let Some(task_name) = optional(&build["task_name"]) {
        builder = builder.task_name(task_name);
    }
    if let Some(model_name) = optional(&build["model_name"]) {
        builder = builder.model_name(model_name);
    }
    if let Some(worker_id) = optional(&build["worker_id"]) {
        builder = builder.worker_id(worker_id);
    }
    if let Some(ms) = build["processing_ms"].as_u64() {
        builder = builder.processing_ms(ms);
    }
    for (name, value) in pairs(&build["echo"]).into_iter().chain(pairs(&build["extra"])) {
        builder = builder.field(name, value);
    }
    builder.build().unwrap_or_else(|error| panic!("{}: {error}", case.name))
}

fn raw(fields: &[(String, String)]) -> Vec<(Vec<u8>, Vec<u8>)> {
    fields
        .iter()
        .map(|(name, value)| (name.clone().into_bytes(), value.clone().into_bytes()))
        .collect()
}

#[test]
fn every_task_kind_builds_to_the_fixtures_fields_exactly() {
    let cases = support::cases("tasks.json");
    assert_eq!(cases.len(), 5);
    for case in &cases {
        assert_eq!(build_task(case).fields(), case.fields.as_slice(), "{}", case.name);
    }
}

#[test]
fn every_task_fixture_parses_and_writes_back_losslessly() {
    for case in support::cases("tasks.json") {
        let task = Task::from_fields(case.fields.clone()).unwrap_or_else(|error| panic!("{}: {error}", case.name));
        assert_eq!(task.fields(), case.fields.as_slice(), "{}", case.name);
        let entry = Entry::new(EntryId::new(1, 0), raw(&case.fields));
        assert_eq!(Task::from_entry(&entry).as_ref(), Ok(&task), "{}", case.name);
        assert_eq!(task.clone().into_fields(), case.fields, "{}", case.name);

        let build = &case.build;
        assert_eq!(
            task.task_id(),
            build["task_id"].as_str().unwrap_or_default(),
            "{}",
            case.name
        );
        assert_eq!(task.source(), string(&build["source"]));
        assert_eq!(task.model_type(), string(&build["model_type"]));
        assert_eq!(task.model_id(), string(&build["model_id"]));
        assert_eq!(task.task_name(), build["task_name"].as_str().unwrap_or("default"));
        assert_eq!(task.model_name(), build["model_name"].as_str().unwrap_or(""));
        assert_eq!(task.reply_to(), build["reply_to"].as_str());
        assert_eq!(task.get("v"), Some("1"));
        let extra: Vec<(String, String)> = task
            .extra()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect();
        assert_eq!(extra, pairs(&build["extra"]), "{}", case.name);
    }
}

#[test]
fn every_result_kind_builds_to_the_fixtures_fields_exactly() {
    let cases = support::cases("results.json");
    let errors: Vec<&str> = cases
        .iter()
        .filter_map(|case| case.build["error_type"].as_str())
        .collect();
    // Every error type the contract names, each with a fixture...
    for error_type in [
        "download_failed",
        "url_expired",
        "decode_failed",
        "invalid_options",
        "invalid_task",
        "unsupported_model",
        "model_unavailable",
        "diarize_failed",
        "asr_failed",
        "result_too_large",
        "max_deliveries_exceeded",
        "internal",
        "invalid_dimensions",
        "invalid_embed_role",
    ] {
        assert!(errors.contains(&error_type), "a fixture for `{error_type}`");
    }
    for case in &cases {
        assert_eq!(build_result(case).fields(), case.fields.as_slice(), "{}", case.name);
    }
}

#[test]
fn every_result_fixture_parses_and_writes_back_losslessly() {
    for case in support::cases("results.json") {
        let result =
            TaskResult::from_fields(case.fields.clone()).unwrap_or_else(|error| panic!("{}: {error}", case.name));
        assert_eq!(result.fields(), case.fields.as_slice(), "{}", case.name);
        let entry = Entry::new(EntryId::new(1, 0), raw(&case.fields));
        assert_eq!(
            TaskResult::from_raw(&entry.fields, &Limits::default()).as_ref(),
            Ok(&result)
        );

        let build = &case.build;
        assert_eq!(result.task_id(), string(&build["task_id"]));
        let status = if build["status"] == "error" {
            Status::Error
        } else {
            Status::Success
        };
        assert_eq!(result.status(), status, "{}", case.name);
        assert_eq!(result.error(), build["error"].as_str());
        assert_eq!(result.error_type(), build["error_type"].as_str());
        assert_eq!(result.worker_id(), build["worker_id"].as_str());
        assert_eq!(result.processing_ms(), build["processing_ms"].as_u64());
        assert_eq!(result.model_type(), build["model_type"].as_str());
        assert_eq!(result.model_id(), build["model_id"].as_str());
        assert_eq!(result.task_name(), build["task_name"].as_str());
        assert_eq!(result.model_name(), build["model_name"].as_str());
    }
}

#[test]
fn a_worker_result_echoes_the_task_as_the_fixture_shows() {
    let tasks = support::cases("tasks.json");
    let task_case = tasks
        .iter()
        .find(|case| case.name == "text-embedding-documented-optional-fields")
        .expect("case");
    let results = support::cases("results.json");
    let result_case = results
        .iter()
        .find(|case| case.name == "success-embedding")
        .expect("case");
    let task = Task::from_fields(task_case.fields.clone()).expect("a valid task");

    let result = TaskResult::success(task.task_id())
        .echo(&task)
        .worker_id("worker-1")
        .processing_ms(0)
        .field("embedding", "AACAPwAAAEA=")
        .field("embedding_format", "base64_fp32")
        .field("dimensions", "2")
        .build()
        .expect("a valid result");
    assert_eq!(result.fields(), result_case.fields.as_slice());
}

#[test]
fn generated_task_ids_take_the_contracts_form() {
    let task = Task::builder("app", "post", "1").build().expect("a valid task");
    let ulid = task.task_id().strip_prefix("app_").expect("the app prefix");
    assert_eq!(ulid.len(), 26);
    assert!(
        ulid.bytes().all(|b| b"0123456789ABCDEFGHJKMNPQRSTVWXYZ".contains(&b)),
        "{ulid}"
    );
    assert_ne!(
        task.task_id(),
        Task::builder("app", "post", "1")
            .build()
            .expect("a valid task")
            .task_id()
    );
    // An empty id is replaced by a generated one...
    let task = Task::builder("app", "post", "1")
        .task_id("")
        .build()
        .expect("a valid task");
    assert!(task.task_id().starts_with("app_"));
}

#[test]
fn an_empty_reply_to_is_left_out_as_the_producer_leaves_it_out() {
    let task = Task::builder("app", "post", "1")
        .reply_to("")
        .build()
        .expect("a valid task");
    assert_eq!(task.reply_to(), None);
    assert!(task.fields().iter().all(|(name, _)| name != "reply_to"));
}

#[test]
fn reply_streams_follow_the_contracts_pattern() {
    assert_eq!(legit_streams::reply_to("app", "asr"), "results:app:asr");
    for valid in ["results:app:text", "results:A-b_9:image", "results:a:b"] {
        assert!(legit_streams::is_valid_reply_to(valid), "{valid}");
    }
    let long = format!("results:{}:text", "a".repeat(legit_streams::REPLY_TO_MAX_LEN));
    for invalid in [
        "",
        "results",
        "results:app",
        "results::text",
        "results:app:",
        "results:app:text:extra",
        "results:app:te xt",
        "results:app.x:text",
        "Results:app:text",
        "tasks:app:text",
        "results:app:t\u{e9}xt",
        long.as_str(),
    ] {
        assert!(!legit_streams::is_valid_reply_to(invalid), "{invalid}");
    }
}
