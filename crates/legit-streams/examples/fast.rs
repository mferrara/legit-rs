//! The fast lane of a made-up kind, `length`: a fast worker serving `length_tasks:fast`, and a caller
//! that sends a task there and waits for its reply, in one process.
//!
//! `cargo run --example fast` runs both on the in-memory double, with no server.
//! `REDIS_URL=redis://127.0.0.1:6379 cargo run --example fast` runs them on that server.

use std::sync::Arc;
use std::time::Duration;

use legit_streams::{
    Error, Failure, FastCaller, FastWorker, FastWorkerConfig, MemoryStreams, RedisStreams, Reply, Streams, Task,
    fast_consumer_name,
};

fn main() -> legit_streams::Result<()> {
    let streams: Arc<dyn Streams> = match std::env::var("REDIS_URL") {
        Ok(url) => Arc::new(RedisStreams::open(&url)?),
        Err(_) => Arc::new(MemoryStreams::new()),
    };

    // The worker, on a host that serves the lane...
    let consumer = fast_consumer_name("length-worker-example", std::process::id());
    let config = FastWorkerConfig {
        concurrency: 2,
        ..FastWorkerConfig::new("length_tasks:fast", "length_workers", consumer, "length")
    };
    let running = FastWorker::new(config, Arc::clone(&streams), |task: &Task, _: &_| {
        // The kind's required payload: without it the task is `invalid_task`...
        let text = task
            .get("text_data")
            .ok_or_else(|| Failure::new("invalid_task", "no `text_data`"))?;
        Ok(Reply::new().field("result", format!("{} bytes", text.len())))
    })?
    .spawn()?;

    // ...and a caller, in the application. The builder's generated `task_id` carries the random
    // bits a fast task needs: its reply key is named after it.
    let caller = FastCaller::new(Arc::clone(&streams), "length_tasks:fast", "length");
    for text in ["Where is the station?", "Bonjour"] {
        let task = Task::builder("app", "query", "0").field("text_data", text).build()?;
        match caller.call(&task, Duration::from_secs(3)) {
            Ok(result) if result.is_success() => println!("{text:?}: {}", result.get("result").unwrap_or_default()),
            Ok(result) => println!("{text:?} failed: {:?}", result.error()),
            Err(Error::Timeout { .. }) => println!("{text:?}: no answer in time; using the slow path"),
            Err(error) => return Err(error),
        }
    }

    running.stop();
    running.join()?;
    Ok(())
}
