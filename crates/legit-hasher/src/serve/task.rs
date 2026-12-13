//! One task of the kind `hash`, read from its fields, run, and answered with the runner's result
//! object.

use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use legit_streams::{Context, Failure, INVALID_TASK, Reply, Task, UNSUPPORTED_MODEL};
use serde_json::Value;

use super::{Counters, FAST_SOURCES, Fetcher, MODEL_NAME};
use crate::distance::{compare_pair, invalid_pair};
use crate::hasher::text_too_large;
use crate::request::{Id, Options, Request, Source, inline_bytes};
use crate::{DistanceError, MAX_OPTIONS_BYTES, Outcome, RequestError, Settings, Status, hash};

/// What every task of a server shares.
#[derive(Debug)]
pub(crate) struct Shared {
    pub(crate) settings: Settings,
    pub(crate) fetcher: Fetcher,
    pub(crate) counters: Arc<Counters>,
}

/// Which lane a handler serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    /// `{kind}_tasks`: every source, and distances.
    Bulk,
    /// `{kind}_tasks:fast`: text and distances, which a caller waits for.
    Fast,
}

/// The handler a worker runs each task with.
#[derive(Debug)]
pub(crate) struct Handler {
    shared: Arc<Shared>,
    lane: Lane,
}

impl Handler {
    pub(crate) const fn new(shared: Arc<Shared>, lane: Lane) -> Self {
        Self { shared, lane }
    }
}

/// A bulk task's count in `in_flight`, raised when it's made and lowered when it's dropped, so a
/// handler that panics lowers it too.
struct InFlight<'a>(&'a AtomicU64);

impl<'a> InFlight<'a> {
    fn raise(counter: &'a AtomicU64) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for InFlight<'_> {
    /// Lowered only once the task's outcome is counted, in `done`, `released` or the fast lane's
    /// counts, and with `Release`: a sample that reads `in_flight` first, with `Acquire`, and sees
    /// it lowered sees that outcome too, so no sample finds a task in neither.
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

impl legit_streams::Handler for Handler {
    fn handle(&self, task: &Task, context: &Context) -> Result<Reply, Failure> {
        let counters = &self.shared.counters;
        // The start, before anything else; dropped by a panic or a release, it sends the finish as
        // a failure...
        #[cfg(unix)]
        let event = counters
            .socket
            .as_deref()
            .map(|socket| socket.begin(self.lane == Lane::Fast, super::socket::task_kind(task)));
        let in_flight = (self.lane == Lane::Bulk).then(|| InFlight::raise(&counters.in_flight));
        let (done, failed, times) = match self.lane {
            Lane::Bulk => (&counters.done, &counters.failed, &counters.bulk_times),
            Lane::Fast => (&counters.fast_done, &counters.fast_failed, &counters.fast_times),
        };
        let answer = match panic::catch_unwind(AssertUnwindSafe(|| self.answer(task, context))) {
            Ok(answer) => answer,
            // The worker answers a panic with an `internal` error: answered, and failed...
            Err(panic) => {
                let elapsed = context.elapsed();
                times.record(elapsed);
                done.fetch_add(1, Ordering::Relaxed);
                failed.fetch_add(1, Ordering::Relaxed);
                drop(in_flight);
                if let Some(events) = &counters.events {
                    events.record(self.lane == Lane::Fast, true, elapsed);
                }
                panic::resume_unwind(panic);
            }
        };
        // The time the result's `processing_ms` reports, to the nanosecond...
        let elapsed = context.elapsed();
        // On the bulk lane a task abandoned, at a stop or on a lost lease, is released unanswered,
        // and so is the answer of one whose lease is found lost by the time its handler returns:
        // the worker discards it. Neither is answered or failed. The lease is asked once, here.
        // In `legit-streams` 0.1.5 asking makes the loss final for the run: once
        // `is_lease_lost` has said `true`, the worker writes no result of this run even if the
        // entry is delivered to it again meanwhile, which is what counting it released needs, as a
        // task counted released has its result discarded. The fast lane answers an abandoned task
        // with `internal`, so there it's answered and failed, below...
        if self.lane == Lane::Bulk
            && (matches!(&answer, Err(failure) if failure.is_abandon()) || context.is_lease_lost())
        {
            counters.released.fetch_add(1, Ordering::Relaxed);
            drop(in_flight);
            return answer.map(|answer| answer.reply);
        }
        if let Err(failure) = &answer {
            // The entry id and the code only: never the task's text, which was refused...
            tracing::debug!(
                entry = %context.entry_id(),
                error_type = failure.error_type().unwrap_or_default(),
                "A task was answered with an error"
            );
        }
        // Every task counted as answered is timed, failures included...
        times.record(elapsed);
        let is_failure = matches!(&answer, Ok(Answer { failed: true, .. }) | Err(_));
        done.fetch_add(1, Ordering::Relaxed);
        if is_failure {
            failed.fetch_add(1, Ordering::Relaxed);
        }
        drop(in_flight);
        // Four numbers, as the stats file counts the task, and only when the events file asks...
        if let Some(events) = &counters.events {
            events.record(self.lane == Lane::Fast, is_failure, elapsed);
        }
        // ...and the finish once the reply is ready, counted as the stats file counts it.
        #[cfg(unix)]
        if let Some(event) = event {
            event.finish(!is_failure, elapsed);
        }
        answer.map(|answer| answer.reply)
    }
}

/// Why a task's source couldn't be had: the code, the message, and the HTTP status a fetch ended
/// on when it ended on a refused one.
type SourceFailure = (RequestError, String, Option<u16>);

/// A successful reply, and whether its result object holds a failed definition.
struct Answer {
    reply: Reply,
    failed: bool,
}

/// A field's value, or `None` when it's missing or empty: the contract reads an empty value as
/// absent.
fn present<'a>(task: &'a Task, name: &str) -> Option<&'a str> {
    task.get(name).filter(|value| !value.is_empty())
}

impl Handler {
    fn answer(&self, task: &Task, context: &Context) -> Result<Answer, Failure> {
        // The unit tests' way to make a handler panic; no build but theirs has it.
        #[cfg(test)]
        assert!(task.get("panic_in_test").is_none(), "a handler panics, as a test asked");
        let model = task.model_name();
        if !model.is_empty() && model != MODEL_NAME {
            return Err(Failure::new(
                UNSUPPORTED_MODEL,
                format!(
                    "this worker is `{MODEL_NAME}`; it serves no model `{model}`, and an empty `model_name` is fine"
                ),
            )
            .field("supported_models", format!("[\"{MODEL_NAME}\"]")));
        }
        let id = Id::Text(present(task, "id").unwrap_or(task.task_id()).to_owned());
        // `text_data` is a source even when empty: an empty text is hashed, as on the command line...
        let sources: Vec<&str> = [
            task.get("text_data").map(|_| "text_data"),
            present(task, "image_data").map(|_| "image_data"),
            present(task, "image_url").map(|_| "image_url"),
        ]
        .into_iter()
        .flatten()
        .collect();
        let pair = (present(task, "a"), present(task, "b"));
        if pair != (None, None) {
            if !sources.is_empty() {
                return Err(request_failure(
                    &Outcome::error(
                        Some(id),
                        RequestError::InvalidRequest,
                        "the task gives a source and a pair `a` and `b`; a task hashes one source or compares one pair",
                    ),
                    Some(INVALID_TASK),
                ));
            }
            return distance(id, pair);
        }
        let name = match sources.as_slice() {
            [name] => *name,
            [] => {
                let outcome = Outcome::error(
                    Some(id),
                    RequestError::NoSource,
                    "the task needs one source: `text_data`, `image_data` or `image_url`, or a pair `a` and `b`",
                );
                return Err(request_failure(&outcome, Some(INVALID_TASK)));
            }
            _ => {
                let outcome = Outcome::error(
                    Some(id),
                    RequestError::NoSource,
                    format!(
                        "the task gives more than one source (`{}`); give exactly one",
                        sources.join("`, `")
                    ),
                );
                return Err(request_failure(&outcome, None));
            }
        };
        if self.lane == Lane::Fast && !FAST_SOURCES.contains(&name) {
            let outcome = Outcome::error(
                Some(id),
                RequestError::NoSource,
                format!("the fast lane takes `text_data` and pairs; send `{name}` to the bulk task stream"),
            );
            return Err(request_failure(&outcome, Some(INVALID_TASK)));
        }
        if name == "text_data"
            && let Some(message) = text_too_large(task.get(name).map_or(0, str::len), self.shared.settings)
        {
            // Refused before the text is copied, parsed or tokenised...
            return Err(request_failure(
                &Outcome::error(Some(id), RequestError::TooLarge, message),
                None,
            ));
        }
        // Measured before it's parsed...
        let options = match present(task, "options") {
            None => Err("the request has no `options`".to_owned()),
            Some(options) if options.len() > MAX_OPTIONS_BYTES => Err(format!(
                "`options` is `{}` bytes of JSON; it may be at most `{MAX_OPTIONS_BYTES}`",
                options.len()
            )),
            Some(options) => match serde_json::from_str::<Value>(options) {
                Err(error) => Err(format!("`options` isn't JSON: {error}")),
                Ok(options) => Options::from_json(&options),
            },
        };
        let options = match options {
            Ok(options) => {
                // Asked for, whether or not the fetch, the decode or the definition then fails...
                self.shared.counters.definitions.ask(&options);
                options
            }
            Err(message) => {
                return Err(request_failure(
                    &Outcome::error(Some(id), RequestError::InvalidOptions, message),
                    None,
                ));
            }
        };
        if name == "image_url" {
            // The unit tests' way to hold a handler here, after it began and before this check,
            // until the worker is stopping; no build but theirs has it.
            #[cfg(test)]
            while task.get("stop_in_test").is_some() && !context.is_stopping() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            // A stopping worker releases a task whose fetch hasn't begun, rather than begin it...
            context.checkpoint()?;
        }
        // ...but once a fetch has begun, the task runs to its answer within the shutdown grace:
        // the hash takes milliseconds, and a source already downloaded isn't thrown away. What
        // still runs when the grace ends, the worker releases.
        let (source, read_us) = match self.source(task, name, context) {
            Ok(source) => source,
            Err((code, message, status)) => {
                let failure = request_failure(&Outcome::error(Some(id), code, message), None);
                return Err(with_status(failure, status));
            }
        };
        let request = Request { id, source, options };
        let mut outcome = hash(&request, self.shared.settings);
        self.shared.counters.definitions.count(&outcome);
        if let (Some(read_us), Some(timings)) = (read_us, outcome.timings.as_mut()) {
            timings.read_us = Some(read_us);
            timings.total_us = timings.total_us.saturating_add(read_us);
        }
        if outcome.status == Status::Error {
            return Err(request_failure(&outcome, None));
        }
        Ok(Answer {
            failed: outcome.is_failure(),
            reply: Reply::new().field("result", outcome.to_json()),
        })
    }

    /// The task's source, and for a URL how long the fetch took, in microseconds; or the code and
    /// message it failed with, and the HTTP status a fetch ended on when it ended on a refused
    /// one.
    fn source(&self, task: &Task, name: &str, context: &Context) -> Result<(Source, Option<u64>), SourceFailure> {
        let value = task.get(name).unwrap_or_default();
        match name {
            "text_data" => Ok((Source::Text(value.to_owned()), None)),
            "image_data" => inline_bytes("image_data", value)
                .map(|bytes| (Source::Bytes(bytes), None))
                .map_err(|(code, message)| (code, message, None)),
            _ => {
                let counters = &self.shared.counters;
                match self.shared.fetcher.fetch_with_status(value) {
                    Ok(fetched) => {
                        counters.fetched.fetch_add(1, Ordering::Relaxed);
                        counters
                            .fetched_bytes
                            .fetch_add(fetched.bytes.len() as u64, Ordering::Relaxed);
                        let read_us = u64::try_from(fetched.elapsed.as_micros()).unwrap_or(u64::MAX);
                        Ok((Source::Bytes(fetched.bytes), Some(read_us)))
                    }
                    Err(failure) => {
                        // The entry id, the code, the URL's host and the status when there is one:
                        // never its path, query or user...
                        tracing::warn!(
                            entry = %context.entry_id(),
                            error_type = failure.error.code.as_str(),
                            host = %super::url_host(value),
                            http_status = failure.status,
                            "An image_url couldn't be fetched"
                        );
                        Err((failure.error.code, failure.error.message, failure.status))
                    }
                }
            }
        }
    }
}

/// The error answer for a request that failed as a whole: the contract's `error_type` is the
/// runner's code, or `contract_code` where the contract names its own, and `result` holds the
/// whole result object, so what was learned of the source reaches the caller.
fn request_failure(outcome: &Outcome, contract_code: Option<&str>) -> Failure {
    let code = contract_code
        .or_else(|| outcome.error_type.map(RequestError::as_str))
        .unwrap_or(RequestError::Internal.as_str());
    Failure::new(code, outcome.error.clone().unwrap_or_default()).field("result", outcome.to_json())
}

/// The error answer of a fetch that ended on a refused HTTP status, with that status as the
/// result's `http_status`, in decimal digits; unchanged when it had no status.
fn with_status(failure: Failure, status: Option<u16>) -> Failure {
    match status {
        Some(status) => failure.field("http_status", status.to_string()),
        None => failure,
    }
}

/// Compare a pair, as `legit-hasher distance` compares one line.
fn distance(id: Id, pair: (Option<&str>, Option<&str>)) -> Result<Answer, Failure> {
    let comparison = match pair {
        (Some(a), Some(b)) => compare_pair(id, a, b),
        _ => invalid_pair(id, "a distance task needs `a` and `b`, each a stored hash or signature"),
    };
    let json = serde_json::to_string(&comparison).unwrap_or_default();
    match comparison.error_type {
        Some(code) => {
            let contract_code = match code {
                DistanceError::InvalidRequest => INVALID_TASK,
                code => code.as_str(),
            };
            Err(Failure::new(contract_code, comparison.error.unwrap_or_default()).field("result", json))
        }
        None => Ok(Answer {
            reply: Reply::new().field("result", json),
            failed: false,
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use legit_streams::{MemoryStreams, Producer, Streams, Task};

    use crate::serve::{ServeConfig, Server};

    /// A bulk task whose handler began before a stop and abandons at the check made before its
    /// fetch is counted `released`, never `done` or `failed`, and gets no result.
    #[test]
    fn a_handler_that_abandons_at_a_stop_is_counted_released() {
        let mut config = ServeConfig::new("abandon-at-stop", 1);
        config.worker.concurrency = 1;
        config.worker.read_block = Duration::from_millis(50);
        config.fast = None;
        let streams: Arc<dyn Streams> = Arc::new(MemoryStreams::new());
        let server = Server::start(config, Arc::clone(&streams), None).expect("the server starts");
        let task = Task::builder("app", "post", "1")
            .field("image_url", "https://images.example.com/a.png")
            .field("options", r#"{"format":1,"definitions":[{"id":"pdq-v1"}]}"#)
            .field("stop_in_test", "1")
            .build()
            .expect("a valid task");
        let id = Producer::new(Arc::clone(&streams), "hash_tasks")
            .send(&task)
            .expect("sent");
        // The handler has begun, and waits for the stop before its check...
        let started = Instant::now();
        while server.stats().in_flight == 0 {
            assert!(started.elapsed() < Duration::from_secs(20), "the handler didn't begin");
            std::thread::sleep(Duration::from_millis(1));
        }
        let meter = server.meter();
        server.stop();
        let reports = server.join().expect("the server stops");
        assert_eq!(reports.bulk.released, [id]);
        let stats = meter.stats();
        assert_eq!(
            (stats.in_flight, stats.done, stats.failed, stats.released),
            (0, 0, 0, 1)
        );
        assert_eq!(streams.xlen("hash_results").expect("xlen"), 0, "no result is written");
    }
}
