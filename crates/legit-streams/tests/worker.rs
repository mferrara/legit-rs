//! The worker on the in-memory double with a manual clock: every shared scenario, then the cases
//! that need the double's inspection or a clock stopped at an exact time.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use legit_streams::{
    Context, Entry, Error, Failure, Limits, MemoryStreams, Reply, Streams, Task, Worker, WorkerConfig,
};

use crate::scenarios::{self, GROUP, Harness, Renewals};
use crate::support;

fn run(scenario: fn(&Harness)) {
    let (harness, _) = support::memory();
    scenario(&harness);
}

#[test]
fn a_task_is_run_once_answered_and_acknowledged() {
    run(scenarios::runs_once_and_acknowledges);
}

#[test]
fn a_slow_task_keeps_its_lease() {
    run(scenarios::slow_task_keeps_its_lease);
}

#[test]
fn a_dead_workers_task_is_claimed_and_run_again() {
    run(scenarios::dead_workers_task_is_claimed);
}

#[test]
fn the_delivery_limit_answers_with_an_error_and_stops_retries() {
    run(scenarios::delivery_limit_stops_retries);
}

#[test]
fn a_panicking_handler_gets_an_error_result_and_the_loop_goes_on() {
    run(scenarios::panicking_handler_gets_an_error_result);
}

#[test]
fn failures_and_invalid_entries_get_error_results() {
    run(scenarios::failures_and_invalid_entries_get_error_results);
}

#[test]
fn results_go_where_the_task_says_and_to_the_default_only_without_a_reply_to() {
    run(scenarios::results_go_where_the_task_says);
}

#[test]
fn a_renewal_after_another_workers_claim_loses_the_lease() {
    run(scenarios::renewal_after_another_claim_loses_the_lease);
}

#[test]
fn a_result_isnt_written_once_the_lease_is_lost() {
    run(scenarios::no_result_once_the_lease_is_lost);
}

#[test]
fn a_lease_lost_while_a_result_write_is_retried_stops_the_retries() {
    run(scenarios::no_retry_once_the_lease_is_lost);
}

#[test]
fn a_deletion_that_fails_after_the_acknowledgement_is_tried_again() {
    let (h, streams) = support::memory();
    let renewals = Renewals::new(Arc::new(streams.clone()), "worker-1");
    // The acknowledgement lands and the deletion fails, then a second deletion fails too...
    *renewals.deletes_fail.lock().unwrap_or_else(PoisonError::into_inner) = 2;
    let id = h.send(
        &Task::builder("app", "post", "1")
            .task_id("app_ack")
            .build()
            .expect("task"),
    );
    let running = Worker::new(h.config("worker-1"), Arc::clone(&renewals), |_: &Task, _: &Context| {
        Ok(Reply::new())
    })
    .expect("the settings are valid")
    .clock(h.clock.clone())
    .spawn()
    .expect("the worker starts");
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    for _ in 0..20 {
        if streams.xlen(&h.tasks()).unwrap_or_default() == 0 {
            break;
        }
        h.advance(Duration::from_millis(100));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        *renewals.deletes_fail.lock().unwrap_or_else(PoisonError::into_inner),
        0,
        "both failures were met"
    );
    assert_eq!(streams.xlen(&h.tasks()), Ok(0), "the third try deleted the entry");
    assert!(
        streams
            .xpending_entry(&h.tasks(), GROUP, id)
            .expect("xpending")
            .is_none()
    );
    assert_eq!(h.stop(running).results, 1);
}

#[test]
fn a_lease_known_lost_stops_an_acknowledgement_retry_whose_renewal_fails() {
    run(scenarios::no_acknowledgement_once_the_lease_is_known_lost);
}

#[test]
fn a_task_over_the_limits_is_invalid_task_however_large_its_echoes() {
    run(scenarios::oversized_task_is_invalid_task);
}

#[test]
fn a_refusal_whose_every_echo_is_over_the_limits_keeps_its_code() {
    let (h, streams) = support::memory();
    // Every field a result echoes is over the limit, the four it always carries too...
    h.send(
        &Task::builder("app", "p".repeat(250), "i".repeat(250))
            .task_id("app_echoes")
            .task_name("n".repeat(250))
            .model_name("m".repeat(250))
            .field("metadata", "m".repeat(600))
            .build()
            .expect("task"),
    );
    let config = WorkerConfig {
        limits: Limits {
            max_entry_bytes: 512,
            ..Limits::default()
        },
        ..h.config("worker-1")
    };
    let running = h.spawn(config, |_: &Task, _: &Context| -> Result<Reply, Failure> {
        panic!("a task over the limits isn't run")
    });
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    h.stop(running);
    let result = &h.results()[0];
    assert_eq!(result.task_id(), "app_echoes");
    assert_eq!(result.error_type(), Some("invalid_task"), "{result:?}");
    assert_eq!(
        (result.model_type(), result.model_id(), result.task_name()),
        (Some("unknown"), Some("unknown"), Some("unknown")),
        "identity echoes that don't fit are `unknown`, not reported as the handler's"
    );
    assert_eq!(
        result.model_name(),
        Some("m".repeat(250).as_str()),
        "the `model_name` the task asked for is kept while it fits"
    );
    assert_eq!(result.get("metadata"), None);
    assert_eq!(streams.xlen(&h.tasks()).expect("xlen"), 0);
}

#[test]
fn a_refusal_keeps_a_requested_model_name_over_1024_bytes_while_it_fits() {
    let (h, streams) = support::memory();
    let model_name = "m".repeat(2_000);
    h.send(
        &Task::builder("app", "p".repeat(250), "i".repeat(250))
            .task_id("app_long_name")
            .task_name("n".repeat(250))
            .model_name(model_name.as_str())
            .field("metadata", "x".repeat(600))
            .build()
            .expect("task"),
    );
    // Too small for the identities beside the name, large enough for the name alone...
    let config = WorkerConfig {
        limits: Limits {
            max_entry_bytes: 2_500,
            ..Limits::default()
        },
        ..h.config("worker-1")
    };
    let running = h.spawn(config, |_: &Task, _: &Context| -> Result<Reply, Failure> {
        panic!("a task over the limits isn't run")
    });
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    h.stop(running);
    let result = &h.results()[0];
    assert_eq!(result.error_type(), Some("invalid_task"), "{result:?}");
    assert_eq!(
        (result.model_type(), result.model_id(), result.task_name()),
        (Some("unknown"), Some("unknown"), Some("unknown"))
    );
    assert_eq!(
        result.model_name(),
        Some(model_name.as_str()),
        "the identities give way before the name the task asked for"
    );
}

#[test]
fn an_empty_reply_to_is_no_reply_to() {
    let (h, streams) = support::memory();
    let mut fields = Task::builder("app", "post", "1")
        .task_id("app_empty_reply")
        .build()
        .expect("task")
        .into_fields();
    fields.insert(7, ("reply_to".to_owned(), String::new()));
    let pairs: Vec<(&[u8], &[u8])> = fields.iter().map(|(k, v)| (k.as_bytes(), v.as_bytes())).collect();
    h.send_raw(&pairs);
    let running = h.spawn(h.config("worker-1"), |_: &Task, _: &Context| {
        Ok(Reply::new().field("result", "ran"))
    });
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    h.stop(running);
    let result = &h.results()[0];
    assert!(result.is_success(), "the task ran: {result:?}");
    assert_eq!(result.get("result"), Some("ran"));
}

#[test]
fn shutdown_releases_running_tasks_to_other_workers() {
    run(scenarios::shutdown_releases_running_tasks);
}

#[test]
fn n_workers_never_run_one_entry_twice() {
    run(scenarios::workers_never_run_an_entry_twice);
}

#[test]
fn the_scenario_list_names_every_scenario() {
    support::assert_lists_every_scenario(
        scenarios::ALL,
        include_str!("scenarios.rs"),
        "pub const ALL",
        include_str!("worker.rs"),
        "run(scenarios::",
    );
}

#[test]
fn a_result_matches_the_conformance_fixture_field_for_field() {
    let (h, streams) = support::memory();
    let tasks = support::cases("tasks.json");
    let task_case = tasks
        .iter()
        .find(|case| case.name == "text-embedding-documented-optional-fields")
        .expect("case");
    let results = support::cases("results.json");
    let expected = &results
        .iter()
        .find(|case| case.name == "success-embedding")
        .expect("case")
        .fields;
    streams
        .xadd(&h.tasks(), &support::bytes(&task_case.fields))
        .expect("xadd");
    let config = WorkerConfig {
        route_results_per_app: true,
        ..h.config("worker-1")
    };
    let running = h.spawn(config, |_: &Task, _: &Context| {
        Ok(Reply::new()
            .field("embedding", "AACAPwAAAEA=")
            .field("embedding_format", "base64_fp32")
            .field("dimensions", "2"))
    });
    h.eventually("the result", || {
        streams.xlen("results:app:text").unwrap_or_default() == 1
    });
    h.stop(running);

    let entry = &streams.entries("results:app:text")[0];
    let fields: Vec<(String, String)> = entry
        .fields
        .iter()
        .map(|(name, value)| {
            (
                String::from_utf8(name.clone()).expect("utf-8"),
                String::from_utf8(value.clone()).expect("utf-8"),
            )
        })
        .collect();
    // On a clock that doesn't move, the task took no time...
    assert_eq!(&fields, expected);
}

#[test]
fn processing_ms_is_measured_on_the_workers_clock() {
    let (h, streams) = support::memory();
    h.send(
        &Task::builder("app", "post", "1")
            .task_id("app_timed")
            .build()
            .expect("task"),
    );
    let clock = h.clock.clone();
    let running = h.spawn(h.config("worker-1"), move |_: &Task, _: &Context| {
        clock.advance(Duration::from_millis(1_250));
        Ok(Reply::new())
    });
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    h.stop(running);
    assert_eq!(h.results()[0].processing_ms(), Some(1_250));
}

#[test]
fn a_clean_stop_removes_the_consumer_when_it_owns_nothing() {
    let (h, streams) = support::memory();
    h.send(&Task::builder("app", "post", "1").build().expect("task"));
    let running = h.spawn(h.config("worker-1"), |_: &Task, _: &Context| Ok(Reply::new()));
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    assert_eq!(streams.consumers(&h.tasks(), GROUP), ["worker-1"]);
    h.stop(running);
    assert!(streams.consumers(&h.tasks(), GROUP).is_empty());
    assert!(streams.pending(&h.tasks(), GROUP).is_empty());
}

#[test]
fn a_stop_with_tasks_released_keeps_the_consumer_that_owns_them() {
    let (h, streams) = support::memory();
    h.send(&Task::builder("app", "post", "1").build().expect("task"));
    let stop = Arc::new(AtomicBool::new(false));
    let started = Arc::new(AtomicBool::new(false));
    let (flag, seen) = (Arc::clone(&stop), Arc::clone(&started));
    let running = h.spawn(h.config("worker-1"), move |_: &Task, _: &Context| {
        seen.store(true, Ordering::SeqCst);
        while !flag.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(Reply::new())
    });
    h.eventually("the handler to start", || started.load(Ordering::SeqCst));
    let report = h.stop(running);
    assert_eq!(report.released.len(), 1);
    assert_eq!(streams.consumers(&h.tasks(), GROUP), ["worker-1"]);
    let pending = &streams.pending(&h.tasks(), GROUP)[0];
    assert!(
        pending.idle >= Duration::from_secs(2),
        "released with the claim threshold as its idle time"
    );
    stop.store(true, Ordering::SeqCst);
}

#[test]
fn a_handler_that_checks_in_abandons_on_stop_and_releases_the_task() {
    let (h, streams) = support::memory();
    let id = h.send(&Task::builder("app", "post", "1").build().expect("task"));
    let started = Arc::new(AtomicBool::new(false));
    let seen = Arc::clone(&started);
    let running = h.spawn(h.config("worker-1"), move |_: &Task, context: &Context| {
        seen.store(true, Ordering::SeqCst);
        loop {
            context.checkpoint()?;
            std::thread::sleep(Duration::from_millis(1));
        }
    });
    h.eventually("the handler to start", || started.load(Ordering::SeqCst));
    let stopper = running.stopper();
    stopper.stop();
    h.eventually("the release", || {
        streams
            .pending(&h.tasks(), GROUP)
            .first()
            .is_some_and(|p| p.idle >= Duration::from_secs(2))
    });
    let report = h.stop(running);
    assert_eq!(report.released, [id]);
    assert_eq!(report.results, 0);
    assert_eq!(
        streams.xlen(&h.results_stream()).expect("xlen"),
        0,
        "an abandoned task gets no result"
    );
}

#[test]
fn a_task_whose_lease_is_lost_has_its_result_discarded() {
    let (h, streams) = support::memory();
    let id = h.send(&Task::builder("app", "post", "1").build().expect("task"));
    let lost = Arc::new(Mutex::new(None));
    let release = Arc::new(AtomicBool::new(false));
    let (record, wait) = (Arc::clone(&lost), Arc::clone(&release));
    let running = h.spawn(h.config("worker-1"), move |_: &Task, context: &Context| {
        while !wait.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        *record.lock().unwrap_or_else(PoisonError::into_inner) = Some(context.is_lease_lost());
        Ok(Reply::new())
    });
    h.eventually("the task to be taken", || {
        !streams.pending(&h.tasks(), GROUP).is_empty()
    });
    // An operator, or a separate control plane, hands the entry to someone else...
    streams
        .xclaim_justid(&h.tasks(), GROUP, "someone-else", &[id], None)
        .expect("xclaim");
    h.advance(Duration::from_millis(500));
    release.store(true, Ordering::SeqCst);
    h.eventually("the handler to finish", || {
        lost.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    });
    h.stop(running);
    assert_eq!(*lost.lock().unwrap_or_else(PoisonError::into_inner), Some(true));
    assert_eq!(streams.xlen(&h.results_stream()).expect("xlen"), 0);
    assert_eq!(streams.pending(&h.tasks(), GROUP)[0].consumer, "someone-else");
}

#[test]
fn a_result_over_the_limits_becomes_result_too_large_and_keeps_the_echo() {
    let (h, streams) = support::memory();
    let task = Task::builder("app", "post", "9")
        .task_id("app_big")
        .field("metadata", "m")
        .build()
        .expect("task");
    h.send(&task);
    let config = WorkerConfig {
        limits: Limits {
            max_entry_bytes: 4_096,
            ..Limits::default()
        },
        ..h.config("worker-1")
    };
    let running = h.spawn(config, |_: &Task, _: &Context| {
        Ok(Reply::new().field("result", "x".repeat(10_000)))
    });
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    h.stop(running);
    let result = &h.results()[0];
    assert_eq!(result.error_type(), Some("result_too_large"));
    assert!(
        result
            .error()
            .is_some_and(|error| error.contains("over the limit of 4096")),
        "{result:?}"
    );
    assert_eq!(result.model_id(), Some("9"));
    assert_eq!(result.get("metadata"), Some("m"));
    assert_eq!(result.get("result"), None);
}

#[test]
fn a_handlers_error_over_the_limits_keeps_its_code_and_field_and_drops_the_echo_that_puts_it_over() {
    let (h, streams) = support::memory();
    // Within the worker's limits as a task, over them once its echo is in an error result...
    let task = Task::builder("app", "post", "9")
        .task_id("app_echo")
        .field("metadata", "m".repeat(3_900))
        .build()
        .expect("task");
    h.send(&task);
    let config = WorkerConfig {
        limits: Limits {
            max_entry_bytes: 4_096,
            ..Limits::default()
        },
        ..h.config("worker-1")
    };
    let running = h.spawn(config, |_: &Task, _: &Context| {
        Err(Failure::new("invalid_options", "refused").field("result", "x".repeat(200)))
    });
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    h.stop(running);
    let result = &h.results()[0];
    assert_eq!(result.error_type(), Some("invalid_options"), "{result:?}");
    assert_eq!(result.error(), Some("refused"));
    assert_eq!(result.get("metadata"), None, "the echo that didn't fit is dropped");
    let field = "x".repeat(200);
    assert_eq!(
        result.get("result"),
        Some(field.as_str()),
        "the handler's own field fits, and stays"
    );
    // The echoes a result always carries are kept, and the whole is within the limits...
    assert_eq!(
        (result.model_type(), result.model_id(), result.task_name()),
        (Some("post"), Some("9"), Some("default"))
    );
    assert!(entry_bytes(&streams.entries(&h.results_stream())[0]) <= 4_096);
}

/// The bytes of an entry's names and values, as `Limits::max_entry_bytes` counts them.
fn entry_bytes(entry: &Entry) -> usize {
    entry.fields.iter().map(|(name, value)| name.len() + value.len()).sum()
}

#[test]
fn a_handlers_error_whose_message_alone_is_over_the_limits_is_cut_to_fit() {
    let (h, streams) = support::memory();
    // A task just under the worker's limits, whose echoes, with the error, go over them...
    let limits = Limits {
        max_entry_bytes: 4_096,
        ..Limits::default()
    };
    let base = || Task::builder("app", "post", "9").task_id("app_long_error");
    let fixed: usize = base()
        .build()
        .expect("task")
        .fields()
        .iter()
        .map(|(k, v)| k.len() + v.len())
        .sum();
    let metadata = 4_096 - fixed - "metadata".len();
    let task = base().field("metadata", "m".repeat(metadata)).build().expect("task");
    assert_eq!(
        task.fields().iter().map(|(k, v)| k.len() + v.len()).sum::<usize>(),
        4_096
    );
    h.send(&task);
    // ...and a message of two-byte characters, so a cut can't land inside one...
    let config = WorkerConfig {
        limits,
        ..h.config("worker-1")
    };
    let running = h.spawn(config, |task: &Task, _: &Context| {
        Err(Failure::new(
            "decode_failed",
            format!("é{}", "é".repeat(task.get("metadata").unwrap_or_default().len())),
        ))
    });
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    h.stop(running);
    let entry = &streams.entries(&h.results_stream())[0];
    assert!(entry_bytes(entry) <= 4_096, "{} bytes", entry_bytes(entry));
    let result = &h.results()[0];
    assert_eq!(result.task_id(), "app_long_error");
    assert_eq!(result.error_type(), Some("decode_failed"), "the code is kept whole");
    let error = result.error().expect("an error message");
    assert!(error.starts_with("éé") && error.ends_with("é [truncated]"), "{error}");
    assert!(
        entry_bytes(entry) > 4_096 - 2 - " [truncated]".len(),
        "cut no shorter than it must be"
    );
    assert_eq!(result.get("metadata"), None);
}

#[test]
fn a_refusal_whose_message_alone_is_over_the_limits_is_cut_to_fit() {
    let (h, streams) = support::memory();
    // A field name of 256 bytes that aren't UTF-8: the refusal names it, each byte as a
    // three-byte replacement character...
    let bad_name = vec![0xff_u8; 256];
    let limits = Limits {
        max_entry_bytes: 700,
        ..Limits::default()
    };
    let mut fields: Vec<(Vec<u8>, Vec<u8>)> = Task::builder("app", "post", "9")
        .task_id("app_bad_name")
        .build()
        .expect("task")
        .into_fields()
        .into_iter()
        .map(|(name, value)| (name.into_bytes(), value.into_bytes()))
        .collect();
    fields.push((bad_name, b"x".to_vec()));
    // ...and echoes that take the entry to just under the limit.
    let used: usize = fields.iter().map(|(k, v)| k.len() + v.len()).sum();
    fields.push((b"metadata".to_vec(), vec![b'm'; 700 - used - "metadata".len() - 1]));
    let pairs: Vec<(&[u8], &[u8])> = fields.iter().map(|(k, v)| (k.as_slice(), v.as_slice())).collect();
    h.send_raw(&pairs);
    let config = WorkerConfig {
        limits,
        ..h.config("worker-1")
    };
    let running = h.spawn(config, |_: &Task, _: &Context| -> Result<Reply, Failure> {
        panic!("a task that isn't valid never runs")
    });
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    h.stop(running);
    let entry = &streams.entries(&h.results_stream())[0];
    assert!(entry_bytes(entry) <= 700, "{} bytes", entry_bytes(entry));
    let result = &h.results()[0];
    assert_eq!(result.task_id(), "app_bad_name");
    assert_eq!(result.error_type(), Some("invalid_task"));
    let error = result.error().expect("an error message");
    assert!(
        error.starts_with("the envelope's `\u{fffd}") && error.ends_with(" [truncated]"),
        "{error}"
    );
    assert_eq!(
        result.model_type(),
        Some("unknown"),
        "every echo went before the message was cut"
    );
}

#[test]
fn a_reply_that_sets_an_envelope_field_becomes_an_internal_error() {
    let (h, streams) = support::memory();
    h.send(
        &Task::builder("app", "post", "1")
            .task_id("app_bad_reply")
            .build()
            .expect("task"),
    );
    let running = h.spawn(h.config("worker-1"), |_: &Task, _: &Context| {
        Ok(Reply::new().field("status", "done"))
    });
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    h.stop(running);
    let result = &h.results()[0];
    assert_eq!(result.task_id(), "app_bad_reply");
    assert_eq!(result.error_type(), Some("internal"));
    assert!(
        result.error().is_some_and(|error| error.contains("`status`")),
        "{result:?}"
    );
}

#[test]
fn concurrency_bounds_how_many_tasks_run_at_once() {
    let (h, streams) = support::memory();
    for n in 0..6 {
        h.send(&Task::builder("app", "post", n.to_string()).build().expect("task"));
    }
    let now = Arc::new(Mutex::new((0usize, 0usize)));
    let counts = Arc::clone(&now);
    let config = WorkerConfig {
        concurrency: 3,
        ..h.config("worker-1")
    };
    let running = h.spawn(config, move |_: &Task, _: &Context| {
        {
            let mut counts = counts.lock().unwrap_or_else(PoisonError::into_inner);
            counts.0 += 1;
            counts.1 = counts.1.max(counts.0);
        }
        std::thread::sleep(Duration::from_millis(20));
        counts.lock().unwrap_or_else(PoisonError::into_inner).0 -= 1;
        Ok(Reply::new())
    });
    h.eventually("every result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 6
    });
    h.stop(running);
    let (_, peak) = *now.lock().unwrap_or_else(PoisonError::into_inner);
    assert!((1..=3).contains(&peak), "at most 3 at once, saw {peak}");
}

#[test]
fn an_entry_deleted_while_pending_is_acknowledged_by_the_claim() {
    let (h, streams) = support::memory();
    let id = h.send(&Task::builder("app", "post", "1").build().expect("task"));
    streams.xgroup_create(&h.tasks(), GROUP).expect("group");
    streams
        .xreadgroup(&h.tasks(), GROUP, "dead-worker", 1, None)
        .expect("read");
    streams.xdel(&h.tasks(), &[id]).expect("xdel");
    let running = h.spawn(h.config("worker-1"), |_: &Task, _: &Context| Ok(Reply::new()));
    h.advance(Duration::from_millis(200));
    h.eventually("the pending list to empty", || {
        streams.pending(&h.tasks(), GROUP).is_empty()
    });
    let report = h.stop(running);
    assert_eq!(report.results, 0);
}

#[test]
fn settings_that_cant_work_are_refused() {
    let base = || WorkerConfig::new("tasks", GROUP, "worker-1", "results");
    let handler = |_: &Task, _: &Context| Ok(Reply::new());
    let invalid = [
        WorkerConfig {
            stream: String::new(),
            ..base()
        },
        WorkerConfig {
            consumer: String::new(),
            ..base()
        },
        WorkerConfig {
            concurrency: 0,
            ..base()
        },
        WorkerConfig {
            read_block: Duration::ZERO,
            ..base()
        },
        WorkerConfig {
            lease_heartbeat: Duration::from_secs(300),
            ..base()
        },
        WorkerConfig {
            lease_heartbeat: Duration::ZERO,
            ..base()
        },
        WorkerConfig {
            max_deliveries: 0,
            ..base()
        },
        WorkerConfig {
            flush_attempts: 0,
            ..base()
        },
        // Each result would come back as a task that isn't valid, answered on the same stream...
        WorkerConfig {
            result_stream: "tasks".to_owned(),
            ..base()
        },
    ];
    for config in invalid {
        let worker = Worker::new(config.clone(), MemoryStreams::new(), handler);
        assert!(matches!(worker, Err(Error::InvalidConfig(_))), "{config:?}");
    }
    assert!(Worker::new(base(), MemoryStreams::new(), handler).is_ok());
}

#[test]
fn a_failure_whose_type_isnt_snake_case_becomes_an_internal_error() {
    let (h, streams) = support::memory();
    for (id, error_type) in [
        ("app_ok", "decode_failed"),
        ("app_spaced", "Bad Type"),
        ("app_empty", ""),
    ] {
        h.send(
            &Task::builder("app", "post", "1")
                .task_id(id)
                .field("error_type", error_type)
                .build()
                .expect("task"),
        );
    }
    let running = h.spawn(h.config("worker-1"), |task: &Task, _: &Context| {
        Err(Failure::new(task.get("error_type").unwrap_or_default(), "it failed"))
    });
    h.eventually("the results", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 3
    });
    h.stop(running);
    let types: Vec<(String, Option<String>)> = h
        .results()
        .iter()
        .map(|result| (result.task_id().to_owned(), result.error_type().map(str::to_owned)))
        .collect();
    assert_eq!(
        types,
        [
            ("app_ok".to_owned(), Some("decode_failed".to_owned())),
            ("app_spaced".to_owned(), Some("internal".to_owned())),
            ("app_empty".to_owned(), Some("internal".to_owned())),
        ],
        "every error a worker writes has a type in lowercase snake case"
    );
}

#[test]
fn a_worker_that_claims_back_its_own_running_task_doesnt_run_it_twice() {
    let (h, streams) = support::memory();
    let id = h.send(
        &Task::builder("app", "post", "1")
            .task_id("app_self")
            .build()
            .expect("task"),
    );
    let starts = Arc::new(Mutex::new(0usize));
    let release = Arc::new(AtomicBool::new(false));
    let (counted, wait) = (Arc::clone(&starts), Arc::clone(&release));
    let config = WorkerConfig {
        concurrency: 2,
        ..h.config("worker-1")
    };
    let running = h.spawn(config, move |_: &Task, _: &Context| {
        *counted.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        while !wait.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(Reply::new())
    });
    h.eventually("the handler to start", || {
        *starts.lock().unwrap_or_else(PoisonError::into_inner) == 1
    });
    // Missed heartbeats: the entry, still this worker's, sits idle past the claim threshold...
    streams
        .xclaim_justid(&h.tasks(), GROUP, "worker-1", &[id], Some(Duration::from_secs(2)))
        .expect("xclaim");
    h.advance(Duration::from_millis(100));
    h.eventually("the worker to claim it back", || {
        streams.pending(&h.tasks(), GROUP)[0].deliveries == 2
    });
    assert_eq!(
        *starts.lock().unwrap_or_else(PoisonError::into_inner),
        1,
        "the running handler isn't duplicated"
    );

    // The flight is still tracked: a second task runs beside it, and the first one's result is written...
    h.send(
        &Task::builder("app", "post", "2")
            .task_id("app_other")
            .build()
            .expect("task"),
    );
    h.advance(Duration::from_millis(100));
    h.eventually("the second handler to start", || {
        *starts.lock().unwrap_or_else(PoisonError::into_inner) == 2
    });
    release.store(true, Ordering::SeqCst);
    h.eventually("both results", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 2
    });
    let report = h.stop(running);
    assert_eq!(report.results, 2);
    assert!(streams.pending(&h.tasks(), GROUP).is_empty());
}

#[test]
fn every_refusal_carries_a_task_id_outside_the_rules_exactly_as_sent() {
    let (h, streams) = support::memory();
    let base = |task_id: &'static str, v: &'static str| -> Vec<(String, String)> {
        Task::builder("app", "post", "42")
            .build()
            .expect("task")
            .into_fields()
            .into_iter()
            .map(|(name, value)| match name.as_str() {
                "task_id" => (name, task_id.to_owned()),
                "v" => (name, v.to_owned()),
                _ => (name, value),
            })
            .collect()
    };
    // Delivered three times already, by workers that died mid-task...
    let poison = h.send_raw(&support::bytes(&base("x y", "1")));
    streams.xgroup_create(&h.tasks(), GROUP).expect("group");
    streams
        .xreadgroup(&h.tasks(), GROUP, "dead-1", 1, None)
        .expect("the first delivery");
    for dead in ["dead-2", "dead-3"] {
        streams
            .xautoclaim(&h.tasks(), GROUP, dead, Duration::ZERO, poison, 1)
            .expect("claim");
    }
    h.send_raw(&support::bytes(&base("a b", "2")));
    h.send_raw(&support::bytes(&base("a:b", "1")));
    let running = h.spawn(
        h.config("worker-1"),
        |_: &Task, _: &Context| -> Result<Reply, Failure> { panic!("none of these runs") },
    );
    h.eventually("the two new entries' results", || h.results().len() == 2);
    h.advance(Duration::from_millis(2_300));
    h.eventually("the poison task's result", || h.results().len() == 3);
    h.stop(running);
    let by_id: std::collections::HashMap<String, (Option<String>, Option<String>)> = h
        .results()
        .iter()
        .map(|result| {
            (
                result.task_id().to_owned(),
                (
                    result.error_type().map(str::to_owned),
                    result.model_type().map(str::to_owned),
                ),
            )
        })
        .collect();
    let answer = |error_type: &str| (Some(error_type.to_owned()), Some("post".to_owned()));
    assert_eq!(by_id["a b"], answer("unsupported_version"));
    assert_eq!(by_id["a:b"], answer("invalid_task"));
    assert_eq!(by_id["x y"], answer("max_deliveries_exceeded"));
    assert_eq!(streams.xlen(&h.tasks()), Ok(0));
}

#[test]
fn a_task_with_identity_fields_over_256_bytes_runs_and_is_answered_with_unknown() {
    let (h, streams) = support::memory();
    let long = "x".repeat(300);
    let fields: Vec<(String, String)> = Task::builder("app", "post", "42")
        .task_id("app_long")
        .task_name("embed")
        .build()
        .expect("task")
        .into_fields()
        .into_iter()
        .map(|(name, value)| match name.as_str() {
            "model_type" | "model_name" => (name, long.clone()),
            // Any non-empty source is read...
            "source" => (name, "My App".to_owned()),
            _ => (name, value),
        })
        .collect();
    h.send_raw(&support::bytes(&fields));
    let running = h.spawn(h.config("worker-1"), |task: &Task, _: &Context| {
        Ok(Reply::new().field("result", task.source()))
    });
    h.eventually("the result", || {
        streams.xlen(&h.results_stream()).unwrap_or_default() == 1
    });
    h.stop(running);
    let result = &h.results()[0];
    assert!(result.is_success(), "{result:?}");
    assert_eq!(result.get("result"), Some("My App"));
    assert_eq!(
        (result.model_type(), result.model_id(), result.task_name()),
        (Some("unknown"), Some("42"), Some("embed"))
    );
    assert_eq!(
        result.model_name(),
        Some(long.as_str()),
        "`model_name` is never replaced"
    );
}

#[test]
fn an_entry_that_becomes_claimable_behind_the_claim_cursor_is_claimed_on_a_later_pass() {
    let (h, streams) = support::memory();
    let ids: Vec<_> = (1..=3)
        .map(|n| h.send(&Task::builder("app", "post", n.to_string()).build().expect("task")))
        .collect();
    streams.xgroup_create(&h.tasks(), GROUP).expect("group");
    streams
        .xreadgroup(&h.tasks(), GROUP, "dead", 3, None)
        .expect("a worker that dies reads all three");
    h.advance(Duration::from_millis(2_300));
    // The first is renewed just before the dead worker goes: not claimable yet...
    streams
        .xclaim_justid(&h.tasks(), GROUP, "dead", &[ids[0]], None)
        .expect("renewed");
    let order = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&order);
    let running = h.spawn(h.config("worker-1"), move |task: &Task, _: &Context| {
        seen.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(task.model_id().to_owned());
        Ok(Reply::new())
    });
    // One slot: a claim of one entry at a time, the cursor carried from claim to claim...
    h.eventually("the two idle entries run", || h.results().len() == 2);
    assert_eq!(*order.lock().unwrap_or_else(PoisonError::into_inner), ["2", "3"]);
    // ...and back round to the start, where the first is now idle past the threshold.
    h.advance(Duration::from_millis(2_300));
    h.eventually("the first entry runs", || h.results().len() == 3);
    h.stop(running);
    assert_eq!(*order.lock().unwrap_or_else(PoisonError::into_inner), ["2", "3", "1"]);
    assert_eq!(streams.xlen(&h.tasks()), Ok(0));
}

#[test]
fn a_handler_reads_the_time_its_result_reports_as_processing_ms() {
    use legit_streams::{FastCaller, FastWorker, FastWorkerConfig, Producer, ResultReader};

    let streams = MemoryStreams::new();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let handler = {
        let seen = Arc::clone(&seen);
        move |_: &Task, context: &Context| {
            std::thread::sleep(Duration::from_millis(30));
            seen.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(context.elapsed());
            Ok(Reply::new())
        }
    };
    let config = WorkerConfig {
        read_block: Duration::from_millis(20),
        ..WorkerConfig::new("tasks", GROUP, "worker", "results")
    };
    let bulk = Worker::new(config, streams.clone(), handler.clone())
        .expect("a worker")
        .spawn()
        .expect("spawned");
    let fast_config = FastWorkerConfig {
        read_block: Duration::from_millis(20),
        ..FastWorkerConfig::new("tasks:fast", GROUP, "fast-worker", "text")
    };
    let fast = FastWorker::new(fast_config, streams.clone(), handler)
        .expect("a fast worker")
        .spawn()
        .expect("spawned");

    let task = Task::builder("app", "post", "1").build().expect("a task");
    Producer::new(streams.clone(), "tasks").send(&task).expect("sent");
    let reader = ResultReader::new(streams.clone(), "results", "readers", "reader");
    let bulk_result = loop {
        if let Some(received) = reader.read(1, Some(Duration::from_millis(20))).expect("read").pop() {
            break received.result.expect("a result");
        }
    };
    let fast_task = Task::builder("app", "query", "0").build().expect("a task");
    let fast_result = FastCaller::new(streams, "tasks:fast", "text")
        .call(&fast_task, Duration::from_secs(10))
        .expect("a reply");
    bulk.stop();
    fast.stop();
    bulk.join().expect("stopped");
    fast.join().expect("stopped");

    let seen = seen.lock().unwrap_or_else(PoisonError::into_inner).clone();
    assert_eq!(seen.len(), 2);
    for (elapsed, result) in seen.iter().zip([bulk_result, fast_result]) {
        let reported = result.processing_ms().expect("`processing_ms`");
        let elapsed = u64::try_from(elapsed.as_millis()).expect("a short time");
        assert!(elapsed >= 30, "{elapsed} ms");
        // The worker reads the clock once more, after the handler returns...
        assert!(
            reported >= elapsed && reported - elapsed < 20,
            "{reported} ms reported, {elapsed} ms read"
        );
    }
}

#[test]
fn a_group_destroyed_under_a_running_handler_runs_it_once_with_one_result() {
    run(scenarios::group_destroyed_under_a_running_handler);
}

#[test]
fn a_lease_lost_before_the_handler_starts_never_starts_it() {
    run(scenarios::lease_lost_before_the_handler_starts);
}

#[test]
fn a_lease_whose_state_stays_unknown_is_retried_then_written_and_counted() {
    run(scenarios::unknown_lease_is_retried_then_written);
}
