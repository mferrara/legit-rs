//! An application that sends tasks of a made-up kind, `length`, to `length_tasks`, naming its own
//! result stream `results:app:length`, and reads their results from it.
//!
//! `cargo run --example producer` runs it on the in-memory double, with no server, and a stand-in
//! worker in the same process answers.
//!
//! With `REDIS_URL` set, such as `REDIS_URL=redis://127.0.0.1:6379 cargo run --example producer`,
//! it sends the tasks to that server and waits up to 30 s for their results: run the `worker`
//! example with the same `REDIS_URL` in another terminal, before or after this one. Tasks sent
//! first wait in the stream for the worker.

use std::sync::Arc;
use std::time::{Duration, Instant};

use legit_streams::{
    Error, Failure, MemoryStreams, Producer, RedisStreams, Reply, ResultReader, Streams, Task, Worker, WorkerConfig,
};

fn main() -> legit_streams::Result<()> {
    let url = std::env::var("REDIS_URL").ok();
    let streams: Arc<dyn Streams> = match &url {
        Some(url) => Arc::new(RedisStreams::open(url)?),
        None => Arc::new(MemoryStreams::new()),
    };

    // With no server, a worker in this process stands in for the `worker` example...
    let stand_in = match url {
        Some(_) => None,
        None => {
            let config = WorkerConfig {
                read_block: Duration::from_millis(100),
                ..WorkerConfig::new(
                    "length_tasks",
                    "length_workers",
                    "length-worker-stand-in_1",
                    "length_results",
                )
            };
            let worker = Worker::new(config, Arc::clone(&streams), |task: &Task, _: &_| {
                // The kind's required payload: without it the task is `invalid_task`...
                let text = task
                    .get("text_data")
                    .ok_or_else(|| Failure::new("invalid_task", "no `text_data`"))?;
                Ok(Reply::new().field("result", format!("{} bytes", text.len())))
            })?;
            Some(worker.spawn()?)
        }
    };

    // Create the result stream's group first, so results that come before the first read wait...
    let reader = ResultReader::new(Arc::clone(&streams), "results:app:length", "app", "app-example");
    reader.create_group()?;

    let producer = Producer::new(Arc::clone(&streams), "length_tasks");
    let mut sent = Vec::new();
    for text in ["first", "second", "third"] {
        let task = Task::builder("app", "post", "42")
            .reply_to(legit_streams::reply_to("app", "length"))
            .field("text_data", text)
            .build()?;
        match producer.send(&task) {
            Ok(id) => println!("Sent {} as entry {id}.", task.task_id()),
            Err(Error::StreamFull { depth, .. }) => println!("{depth} tasks waiting; try again later."),
            Err(error) => return Err(error),
        }
        sent.push(task.task_id().to_owned());
    }

    let (mut answered, started) = (0, Instant::now());
    while answered < sent.len() && started.elapsed() < Duration::from_secs(30) {
        for received in reader.read(25, Some(Duration::from_millis(500)))? {
            match &received.result {
                // Apply a result only to a task this application sent...
                Ok(result) if !sent.iter().any(|id| id == result.task_id()) => {
                    println!("{}: not a task of this run; ignored", result.task_id());
                }
                Ok(result) if result.is_success() => {
                    println!("{}: {}", result.task_id(), result.get("result").unwrap_or_default());
                    answered += 1;
                }
                Ok(result) => {
                    println!("{} failed: {:?}", result.task_id(), result.error());
                    answered += 1;
                }
                Err(error) => println!("Entry {} isn't a result: {error}", received.id),
            }
            // Acknowledge once the result is handled; a result read twice is handled once per
            // `task_id`...
            reader.ack(&[received.id])?;
        }
    }
    println!("{answered} of {} answered.", sent.len());

    if let Some(worker) = stand_in {
        worker.stop();
        worker.join()?;
    }
    Ok(())
}
