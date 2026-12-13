# legit-streams

A work contract over Redis Streams in Rust: typed task and result envelopes, a worker loop that
leases, reclaims and replies, a producer with a depth check, a result reader, and a fast lane for
work a caller waits for. It's a plain Rust library with no framework dependency and no async
runtime: blocking calls and threads.

It speaks an existing contract, version 1 of an envelope that a PHP producer and Python workers
already exchange, so a Rust program can take part on either side without inventing a second
format. This README is the public statement of that contract. An in-memory double of the stream
commands, on a clock the test moves, makes all of it testable without a server.

## Requirements

Rust 1.99 or newer, and Redis 6.2 or newer (`XAUTOCLAIM` arrived in 6.2). It has been run against
Redis 8.0.5.

TLS: this crate turns on no TLS feature of the `redis` crate. In a build where nothing else does,
`RedisStreams::open` refuses a `rediss://` URL, and its error says that TLS isn't built in. In a
build where another dependency turns one on, the URL is accepted and the connection uses TLS; this
crate's tests don't cover that build. The `redis` crate at 1.8.3, the version this crate is tested
with, never connects without TLS for a `rediss://` URL: it connects over TLS or refuses. A local
tunnel that terminates TLS, reached with a `redis://` URL, works in any build.

The Redis user a worker connects as needs, on its task stream, `xreadgroup`, `xautoclaim`,
`xpending`, `xclaim`, `xack`, `xdel` and `xgroup`, plus `eval` (the lease renewal and release are
server-side scripts that call `xpending` and `xclaim`), and `xadd` on the result streams. A fast
worker also needs `expire` on the reply keys; a fast caller needs `xadd` on the fast task stream
and `xread`, `xdel` and `del`. A producer needs `xadd` and `xlen` on its task stream; a result
reader needs `xreadgroup`, `xack`, `xdel`, `xgroup`, `xautoclaim` and `xpending` on its result
stream. `xinfo` on the task stream is needed only by a caller of `Streams::group_backlog`, and so
is `xlen`, which it sends only when the server reports no lag and can do without: no worker,
producer or reader of this crate calls it by itself.

## Installation

```toml
[dependencies]
legit-streams = "0.1"
```

## A first run

One Redis, one worker and one producer, for a made-up kind of task, `length`, whose worker answers
each task with the length of its text. In a first terminal, start a throwaway Redis:

```sh
docker run --rm -p 6379:6379 redis:8
```

In a second, from a checkout of this crate, start the worker. It creates its consumer group,
serves `length_tasks` for a minute, then stops cleanly:

```sh
REDIS_URL=redis://127.0.0.1:6379 cargo run --example worker
```

In a third, within that minute, send three tasks and wait for their results:

```sh
REDIS_URL=redis://127.0.0.1:6379 cargo run --example producer
```

The producer prints each task it sends, then each result as the worker answers it. The order
doesn't matter: tasks sent before the worker starts wait in the stream, and the producer waits up
to 30 s for its results. `REDIS_URL=redis://127.0.0.1:6379 cargo run --example fast` runs the fast
lane on the same server: a fast worker and a caller waiting for its reply, in one process.

Without `REDIS_URL`, each example runs on the in-memory double and needs no server.

## The contract in a page

This is version 1 of the contract. A task carries its version in the `v` field. A producer
sends `v` = `1`; a worker takes a task without `v` as version 1, since older producers send none,
and never runs a task whose `v` is present and isn't `1`: it answers it with the error type
`unsupported_version`. A task read without `v` keeps its fields as they were; `Producer::send` and
`FastCaller::call` send it on with `v` = `1` after `source`, and refuse with `Error::TooLarge`,
sending nothing, when the added field takes it over the bounds below.

**Names.** Each kind of work has a name, `{kind}`, of 1 to 16 characters matching
`^[a-z0-9_-]{1,16}$`, and its keys are named after it. With a kind `hash`:

| What | Name | Example |
|---|---|---|
| Bulk task stream | `{kind}_tasks` | `hash_tasks` |
| Worker group | `{kind}_workers`, one group per task stream | `hash_workers` |
| Default result stream, for a task that names no reply stream | `{kind}_results` | `hash_results` |
| Fast task stream, read with the same group | `{kind}_tasks:fast` | `hash_tasks:fast` |
| An application's result stream | `results:{app}:{kind}` | `results:app:hash` |
| A fast task's reply key | `results:{app}:{kind}:rpc:{task_id}` | `results:app:hash:rpc:app_01JDV3XK6T9Q4M8R2B7C5N1P0W` |
| Tasks an operator has set aside | `dead:{stream}` | `dead:hash_tasks` |

[`legit-hasher`](https://crates.io/crates/legit-hasher) is a worker of this contract and serves the
kind `hash`.

A kind never uses a task stream name that begins with `results:` or `dead:`: this crate's
workers, fast workers, producers and fast callers refuse one with `Error::InvalidConfig`.

An operator that sets a task aside may answer it with a `max_deliveries_exceeded` error result,
written after the task has left the live stream, so its producer isn't left waiting. A reader must
not rely on it: a task set aside can also go unanswered, as a task can be answered twice.

**Streams and groups.** An application adds each task to a task stream with `XADD`. Workers read
it through one consumer group, each under its own consumer name, so each task goes to one worker.
Redis keeps every delivered, unacknowledged entry in the group's *pending list*, with the consumer
that owns it, how long it has sat idle and how many times it has been delivered.

**Leased workers only.** The contract has two ways of recovering the tasks of a worker that dies,
and this crate implements one: the leased model below, in which a worker renews a lease on each
task it runs and claims tasks whose lease has lapsed. Leased and unleased workers must not share a
group: a `Worker` of this crate would claim an unleased worker's running tasks once they sat idle
past the claim threshold. Run this crate's workers only on groups whose every worker renews
leases.

**The task envelope.** A task is a flat map of string fields. A producer never repeats a field
name; a reader may refuse an entry that does, or take the last occurrence, never the first. This
crate's envelopes refuse it (`Error::DuplicateField`); where the crate reads a raw entry, as
`Entry::field` does, it takes the last. An empty value means the field is absent, unless the
field says otherwise. `task_id`, `model_type`, `model_id`, `task_name` and `source` are required
and not empty, of a producer and of a task a worker reads; `model_name` is required and may be
empty; `v` is required of a producer. This crate's builder always writes all of them.

| Field | Meaning |
|---|---|
| `task_id` | 1 to 64 ASCII letters, digits, `_` and `-`: unique across applications, and the key the result carries back. The crate generates `{app}_{ULID}`, the recommended form; a worker runs any id of that alphabet |
| `model_type`, `model_id` | The application's record type and id, echoed back untouched; at most 256 bytes each from a producer |
| `task_name` | A label for logs, `default` unless set; at most 256 bytes from a producer |
| `model_name` | Which model to use; empty means the worker's default |
| `source` | The producing application. A producer sends 1 to 32 lowercase ASCII letters, digits, `_` and `-`, the form the crate builds; a worker reading a task requires only that it isn't empty |
| `v` | The envelope version, `1` |
| `reply_to` | The stream the result goes to, `results:{app}:{kind}`, matching `^results:[A-Za-z0-9_-]+:[A-Za-z0-9_-]+$` and at most 128 bytes. Optional on an instance with a single application; with more than one, every producer must send it and every worker must honour it |
| anything else | The payload, such as `text_data`, `image_data` (base64) or `audio_url`, and optional settings such as `embed_role`, `prefix`, `dimensions`, `embedder_key` and `metadata`. This crate keeps them in order and never interprets them; a worker echoes `embedder_key` and `metadata` on its result when the task has them |

A producer names its fields in lowercase snake case, `[a-z_][a-z0-9_]*`, at most 64 bytes; the
builder refuses any other name. A reader is looser: it takes any name of up to 256 bytes.

**A task the worker can't read**, because a field of the envelope is missing or empty, its
`task_id` breaks the rule above, a name is repeated, a field name or value isn't UTF-8, or the
entry is outside the size bounds (a field name over 256 bytes among them), is never run and never
left pending:

- When the entry has a non-empty `task_id`, the worker answers it with an error result of type
  `invalid_task`, carrying the `task_id` exactly as it was sent, even one outside the rule, routed
  as any result is, and removes the task. It builds no key from that id.
- When it has none, the worker logs it and removes it. This crate counts a `task_id` over 256
  bytes, or one that isn't UTF-8, as none, and so is one too long for any error result within the
  worker's limits (see below).

The same answer, with its own error type, goes to a task refused for its version or its delivery
count. These are the only reasons a worker answers a task without running it. The delivery count
comes first, before the envelope is read, so an entry that breaks a worker while being read is
stopped too: an unreadable entry past the delivery limit is answered `max_deliveries_exceeded`. A
result reader takes such a result like any other: it requires only a non-empty `task_id`.

When a worker answers a task whose `model_type`, `model_id` or `task_name` is missing, empty or over
256 bytes, it writes the literal `unknown` in its place, whether it ran the task or not. That alone
is no reason to refuse a task. A result's `model_name` is never replaced: where nothing ran, it is
the name the task asked for, which may be empty. The code stays `invalid_task` even when the fields
the result echoes are over the worker's limits: optional echoes such as `metadata` are dropped and
the three above become `unknown`, while `model_name` is kept as the task asked; it is emptied only
when it alone is too large to carry. A handler's error is kept the same way, its code and message,
its fields and echoes dropped as they must be. A handler's successful result over the limits becomes
a `result_too_large` error; when even that doesn't fit, it's cut to its identity and error, with
each echo over 1,024 bytes written as `unknown` and a `model_name` over 1,024 bytes emptied. Last,
an error whose message alone keeps it over the limits, whatever its path, has the message cut short
on a character boundary and ending in ` [truncated]`, so the entry fits; when fewer than 12 bytes,
the marker's length, are left for the message, it is cut without the marker, possibly to nothing.
Its code is never cut. An error whose other fields alone are over the limits, such as a handler's
error with an error type over them, becomes an `internal` error saying that its result doesn't fit,
cut the same way. A worker never writes a result over its limits: it refuses, at start, limits that
can't hold its own smallest error result, with a task id of 64 bytes, the longest a valid task has,
its consumer name and 64 bytes of message (`Error::InvalidConfig`), so every task it runs has an
answer that fits. Only a refusal carrying a longer task id can fit nowhere; it is removed
unanswered, as above.

**Reserved field names.** Names starting with `_` are reserved for whoever operates the Redis
instance, and `requeue_count` and `requeued_at` for workers that put a task back. A producer
never sends a payload field with a reserved name (the builder refuses one with
`Error::ReservedField`). A worker ignores fields it doesn't know, these included, and passes them
through untouched if it publishes the entry again.

**Leases.** A worker that takes a task holds a lease on it while it runs: every 60 s, the reference
value, it renews the lease. A renewal is one atomic step on the server: if, at the instant it runs,
the entry is pending in the group for this consumer, its idle time becomes 0 and nothing else
changes, neither the owner nor the delivery count; otherwise nothing changes, and the lease is
lost. A check followed by a separate claim doesn't conform: another worker's claim could land
between the two, and the second command would take the entry straight back. The crate sends this
script, with `KEYS[1]` the task stream and `ARGV` the group, the consumer and the entry id:

```lua
-- 1  renewed: pending for this consumer, idle time now 0
-- 0  lost: not pending in the group (acknowledged or deleted)
-- -1 lost: pending for another consumer; nothing changed
local p = redis.call('XPENDING', KEYS[1], ARGV[1], ARGV[3], ARGV[3], 1)
if #p == 0 then return 0 end
if p[1][2] ~= ARGV[2] then return -1 end
local c = redis.call('XCLAIM', KEYS[1], ARGV[1], ARGV[2], 0, ARGV[3], 'JUSTID')
if #c == 0 then return 0 end
return 1
```

The second `0` is an entry still pending but already deleted from the stream: `XCLAIM` drops it
from the pending list and returns nothing. Lost is one outcome with two causes: the entry isn't
pending in the group (acknowledged or deleted, or the group itself is gone, `NOGROUP`), or it's
pending for another consumer. A server may report a `NOGROUP` raised inside the script with the
code `ERR` and the original error in the message; the crate reads `NOGROUP` in either place. A
worker treats both causes the same: it stops at its next safe point, writes no result, and neither
acknowledges nor deletes the entry. Reading the consumer's own history with `XREADGROUP … 0` isn't
a renewal: it resets the idle time but counts a delivery on every read.

A renewal has three outcomes, which this crate keeps apart: renewed, lost, and unknown. A renewal
that gets another error reply or times out is unknown: it says nothing about the lease, so the
worker keeps working and tries again at the next interval. A worker renews right before its
handler starts, and a lease found lost there means the handler doesn't start. It also renews
right before each try of writing a result and of acknowledging the task, retries included, and
stops, writing and acknowledging nothing more, as soon as it knows the lease is lost. When that
renewal is unknown, it tries again, up to three more times, pausing a quarter of the time the
lease has left (at most 1 s) between tries, and not at all once a whole claim threshold has
passed since the lease was last renewed. When none of them answers, it goes ahead: a result
written twice is better than one never written. It logs a warning with the entry id, and counts
the task in `Report::lease_unknown`.

**Claiming.** A worker claims entries whose worker died or stalled before it reads new ones. It
claims only entries idle for at least the *claim threshold*, 300 s by default here, the contract's
reference value, with `XAUTOCLAIM`. A deployment may choose other values, but the threshold belongs
to the stream's group: every worker on a group must use the same one. The renewal interval is at
most a third of it, so a worker misses two renewals before another may claim its task. This crate's
claim step sends `XAUTOCLAIM <stream> <group> <consumer> <threshold> <cursor> COUNT <n>`, with
`<n>` the worker's free slots. The cursor starts at `0-0`, and each claim carries on from the
cursor the last one returned. A scan that reaches the end of the pending list returns `0-0`, so the
next claim starts again from the beginning and an entry that became claimable behind the cursor is
claimed on a later pass; a failed claim also starts over at `0-0`. When a claim takes entries, the
worker runs them and claims again before it reads; only a claim that takes none lets it read new
entries. Every entry taken, claimed or read, has its delivery count checked before it runs.

**Release.** A worker may release a task it holds rather than leave it to the claim threshold: the
same atomic step as a renewal, but setting the entry's idle time to the claim threshold, so the
next worker's claim takes it at once. This crate releases the tasks still running when a stop's
grace runs out, and a task whose handler abandons it, at any time (`Failure::abandon`). Each
release is followed by a claim, and each claim counts a delivery, so a task released three times
reaches the delivery limit. A task that shouldn't run at all is answered with an error, never
released. The release script answers released (1) or lost (0, -1), as for a renewal:

```lua
-- KEYS[1] = task stream; ARGV = group, consumer, entry id, idle ms
local p = redis.call('XPENDING', KEYS[1], ARGV[1], ARGV[3], ARGV[3], 1)
if #p == 0 then return 0 end
if p[1][2] ~= ARGV[2] then return -1 end
local c = redis.call('XCLAIM', KEYS[1], ARGV[1], ARGV[2], 0, ARGV[3], 'IDLE', ARGV[4], 'JUSTID')
if #c == 0 then return 0 end
return 1
```

**The delivery limit.** Each claim counts a delivery. A task runs on deliveries 1 to 3, the
contract's default limit: an entry whose delivery count is more than 3 when a worker takes it gets
a `max_deliveries_exceeded` error result instead of another run, so a task that kills its worker
can't kill them all. A worker that can't read an entry's delivery count runs it as delivery 1.

**A lost group.** A worker whose read finds its group gone (`NOGROUP`) creates it again, from `0`,
never from `$`: everything still in a task stream is unfinished work. Delivery counts start again
with the new group. A task answered and deleted is gone, and isn't delivered again. Every entry
still in the stream is delivered again, at least once as results are: a task whose result was
written but whose entry wasn't yet deleted is answered twice. An entry delivered to the worker
that is still running it isn't started a second time by that worker: the delivery makes it that
worker's own in the new group, and the worker renews its lease at once. When that renewal passes,
the running handler holds the lease again, even when a renewal found it lost while the group was
gone, and its result is written once. There are exceptions, in which the result is discarded: the
handler has already been told the lease was lost (`Context::is_lease_lost` returned `true`, or
`Context::checkpoint` failed for it), which is final for the run; the renewal at the delivery gets
no answer after a loss was already found, since the heartbeat no longer renews a lost lease; or the
delivery arrives after the run discarded its result and before the run ends. The entry then stays
this worker's own in the new group, and the task runs again when a claim takes it: a claim
threshold after the delivery, or at once when the handler abandoned the task and the release
found the entry this worker's. With several workers on the group, a group made again can deliver
a running entry to another worker: that worker runs it, and the first finds its lease lost and
discards its result. A worker with no free slot doesn't read, so it learns that its group is gone
from a renewal instead: the lease is lost, the running task's result is discarded, and the task
runs again once the worker makes the group again and reads it.

**Results.** When a task is done, the worker adds a result to the result stream, then
acknowledges and deletes the task (`XACK` + `XDEL`), in that order. A result is a flat map too:

| Field | Meaning |
|---|---|
| `task_id` | The task's id; always |
| `status` | Exactly `success` or `error`; always |
| `model_type`, `model_id`, `task_name`, `model_name` | Echoed from the task, always, with `unknown` as above. `model_name` names what ran only when something ran: on a success, where it may be a fuller name than the one requested, or on a failure of a stage after the model was chosen. A task rejected before anything ran echoes the name it asked for, and a handler sets no other there |
| `error`, `error_type` | On error: a message and a code. A worker sends `error_type` on every error (see [Errors](#errors)); a reader copes without one |
| `worker_id`, `processing_ms` | Should be written: the worker's consumer name, and how long it took. This crate's workers write them; its readers don't require them |
| `requested_model_name` | Optional |
| `embedder_key`, `metadata` | Echoed when the task had them |
| anything else | The output, such as `result` (JSON) or `embedding` with `embedding_format` |

An entry with no `task_id`, or whose `status` isn't exactly `success` or `error`, isn't a result:
a reader reports it to its caller as malformed, then acknowledges and deletes it, as
`ResultReader::read` does. Leaving an entry pending is right only for a handler failure that may
pass on a retry. A reader requires nothing else of a result: a missing `error_type`, or one it
doesn't know, is a failure that won't pass on a retry, never a reason to refuse the result.

**Where a result goes.** A worker sends a result to its task's `reply_to` when that's a valid reply
stream, and to its own default result stream, `{kind}_results`, when the task names none. When
`reply_to` is present but not valid, the task still runs and its result goes to the default result
stream, with a warning in the worker's log: a result in the wrong place can be found, and a dropped
one can't. Every result is routed this way, errors included. The default result stream serves an
instance with a single application: with more than one application on an instance, every producer
must send `reply_to` and every worker must honour it. The application reads its stream with a
consumer group, handles each result, then acknowledges and deletes it.

**Results are at least once.** A worker writes a result, and acknowledges the task, only after a
renewal right before passed, or after every renewal it tried there went unanswered. A task can
still be answered twice, for example when a worker crashed between writing its result and
acknowledging it; when a write that landed lost its reply on the way back and was tried again;
when a worker stalled for a whole claim threshold between a renewal that passed and the step it
guarded; when a worker went ahead with the lease's state unknown while another had claimed the
task, which its report counts; or when a group made again delivered a task already answered, as
above. `XACK` doesn't check the owner. A consumer of results must be idempotent per `task_id`.

**The fast lane** carries tasks a caller waits for: a task stream of its own, `{kind}_tasks:fast`,
a reply key per task, `results:{app}:{kind}:rpc:{task_id}`, and a deadline. [Fast lane](#fast-lane)
below has its rules.

**Lengths and characters.** A producer keeps to every rule in this table. A worker answers a task
without running it only for its delivery count, its version, or what makes it unreadable, as above:
a missing or empty required field, a `task_id` outside its rule, a repeated name, a field name or
value that isn't UTF-8, or the size bounds. The other rules here are a producer's, or are checked
where the value names a key:

| What | Rule |
|---|---|
| `task_id` | `^[A-Za-z0-9_-]{1,64}$` |
| `model_type`, `model_id`, `task_name` | 1 to 256 bytes from a producer; a worker reads any non-empty value and answers `unknown` for one over 256 bytes |
| Application name (`source`, `{app}`) | 1 to 32 lowercase `[a-z0-9_-]` from a producer and in a fast reply key; a worker reads any non-empty `source`; a bulk `reply_to` also admits upper case in `{app}` |
| Bulk `reply_to` | `^results:[A-Za-z0-9_-]+:[A-Za-z0-9_-]+$`, at most 128 bytes; any other is replaced by the default result stream |
| Kind (`{kind}`) | `^[a-z0-9_-]{1,16}$` |
| Fast reply key | `results:{app}:{kind}:rpc:{task_id}` exactly, at most 128 bytes. Whether its `{app}` equals the task's `source` isn't compared in version 1 |
| Payload field names, from a producer | `[a-z_][a-z0-9_]*`, at most 64 bytes, and not reserved; a reader takes any name of up to 256 bytes |
| `deadline_ms` | A plain decimal integer of Unix milliseconds: digits only. A worker takes one it can't read as no deadline |

A worker also bounds what it reads: `Limits` refuses an entry with more than 256 fields, a field
name over 256 bytes, or more than 64 MiB of names and values together. The bounds apply once
Redis has delivered the entry: they keep a hostile entry from a handler and off a result stream,
not out of memory.

**A key prefix.** A deployment may put a constant prefix in front of every key; many frameworks
prefix every key of a connection. Every party on the instance then uses the same prefix. Names
inside entries, such as `reply_to`, are always written without it, and whoever touches Redis adds
it. Group names and consumer names are never prefixed. The default is no prefix. With this crate,
`RedisStreams::open(url)?.with_key_prefix("app_")` adds it to every key a command names and to
`KEYS[1]` of both scripts, and nothing else.

## Security model

Every party that can write to the Redis instance is trusted. Nothing in the contract binds a reply
to its caller or a task to its sender:

- Any writer can name another application's `reply_to` on a bulk task, and neither `source` nor
  the key's `{app}` is checked against the connection that wrote it.
- A fast reply isn't authenticated: anyone who can write to the instance and learns or reuses a
  `task_id` can write a reply to its key.

The control is the instance's access rules (ACLs), not the envelope. Don't expose the Redis to
untrusted writers. Give producers no read access to task streams, so a `task_id` stays as good as
a reply token, and let each application write only its own task fields and read only its own
result keys.

**Credentials in payloads.** A payload may carry a URL with a credential in it, such as a presigned
`audio_url`. A worker never logs payload values. This crate's own logs carry entry ids and task
ids, stream and consumer names and the kinds of errors, and no other field's value: an
`unsupported_version` error names a task's `v` only when it's a number of up to 9 digits. A
`Task`'s `Debug` shows its field names and no value at all, not even the task id, since `Debug`
output can end up anywhere; a handler should keep to the same rule.

## A worker

```rust,no_run
use legit_streams::{Context, Failure, RedisStreams, Reply, Task, Worker, WorkerConfig};

fn length(task: &Task, context: &Context) -> Result<Reply, Failure> {
    // The kind's required payload; without it the task is `invalid_task`...
    let text = task.get("text_data").ok_or_else(|| Failure::new("invalid_task", "no `text_data`"))?;
    if !task.model_name().is_empty() && task.model_name() != "example/length" {
        return Err(Failure::new("unsupported_model", format!("no model `{}`", task.model_name()))
            .field("supported_models", "[\"example/length\"]"));
    }
    context.checkpoint()?;
    Ok(Reply::new().field("result", text.len().to_string()))
}

fn main() -> legit_streams::Result<()> {
    let streams = RedisStreams::open("redis://127.0.0.1:6379")?;
    let config = WorkerConfig {
        concurrency: 4,
        ..WorkerConfig::new("length_tasks", "length_workers", "length-worker-host1_4242", "length_results")
    };
    let running = Worker::new(config, streams, length)?.spawn()?;

    // Stop on a signal or when the work runs out; here, after a minute...
    std::thread::sleep(std::time::Duration::from_secs(60));
    running.stop();
    let report = running.join()?;
    println!("{} results, {} released", report.results, report.released_total);
    Ok(())
}
```

`examples/worker.rs` is a fuller worker of the same kind: `cargo run --example worker`.

The handler runs on a thread of its own per task, up to `concurrency` at once. A panic is caught
and answered with an `internal` error; one bad task never stops the loop. A long handler can call
`context.checkpoint()?` between stages to return early when the worker is stopping or has lost
the lease.

A handler that returns `Failure::abandon` has its task released, as above: this crate's feature,
allowed at any time, and counted against the task's delivery limit by the claim that follows.

A worker reads an entry's delivery count before it starts the entry's thread. When no thread can
be started, the entry is released, and the worker pauses before its next claim: 1 s, doubled for
each such batch in a row, at most 30 s, and back to 1 s once a thread starts. The claim that takes
the entry back counts a delivery, so a task that never gets a thread is answered
`max_deliveries_exceeded` once past the limit, with no thread. An entry the worker already runs,
delivered to it again by a claim or by a group made again, is never started a second time by that
worker; [A lost group](#the-contract-in-a-page) says when its result is written.
`Report::released` lists the latest 1,024 entries released (`RELEASED_KEPT`), so a worker that
runs for a long time keeps a bounded list, and `Report::released_total` counts them all.

On `stop`, the worker takes no new task and waits up to `shutdown_grace` for the tasks it runs. Any
still running are released, and their late results are discarded. A released task can be claimed at
once by another worker while the first handler is still running. A worker that releases or abandons
a task should stop working on it, and `context.checkpoint()` is how a long handler notices it has
been released; where the work can't be interrupted, the task may run in two places at once, which
at-least-once delivery already requires a handler to tolerate. The worker then removes its consumer
from the group if it owns nothing. Nothing is left that only an operator could recover.

A stop doesn't interrupt the read loop. A read in progress finishes first, which takes up to
`read_block`, and so do the entries it or a claim delivered: the loop reads each one's delivery
count, and answers one past the delivery limit with its `max_deliveries_exceeded` error itself,
with no thread. While the server doesn't answer, that answer's retries hold the stop too: up to
`flush_attempts` tries of the write and then of the acknowledgement, with `flush_backoff` growing
between them, each try after up to four lease renewals, and every command waiting up to the
connection's timeout (`RedisStreams::timeout`, 30 s by default).

### Settings

| `WorkerConfig` field | Default | What it does |
|---|---|---|
| `stream`, `group`, `consumer`, `result_stream` | (given) | Where tasks come from, who reads them, where results of tasks without a valid `reply_to` go; the result stream can't be the task stream |
| `route_results_per_app` | `true` | Send a result to its task's valid `reply_to`; off, every result goes to `result_stream`. Turn it off only on an instance with a single application |
| `concurrency` | 1 | Tasks run at once; each claim and read takes at most the slots free |
| `read_block` | 5 s | How long one read waits; also the longest a stop waits for a read, though not for the entries it delivered (see above) |
| `lease_heartbeat` | 60 s | How often each running task's lease is renewed; at most a third of `claim_idle` |
| `claim_idle` | 300 s | The group's claim threshold; the same on every worker of the group |
| `max_deliveries` | 3 | The last delivery a task runs on; past it, `max_deliveries_exceeded` |
| `shutdown_grace` | 30 s | How long a stop waits for running tasks before releasing them |
| `flush_attempts`, `flush_backoff` | 5, 2 s | Retries for writing a result and acknowledging, with a growing wait |
| `limits` | see above | Bounds on a task read and a result written |

## A producer and a result reader

```rust,no_run
use std::time::Duration;
use legit_streams::{Error, Producer, RedisStreams, ResultReader, Task};

fn main() -> legit_streams::Result<()> {
    let streams = RedisStreams::open("redis://127.0.0.1:6379")?;

    let task = Task::builder("app", "post", "42")
        .model_name("example/length")
        .reply_to(legit_streams::reply_to("app", "length"))
        .field("text_data", "Where is the station?")
        .build()?;
    match Producer::new(streams.clone(), "length_tasks").send(&task) {
        Ok(id) => println!("sent {} as entry {id}", task.task_id()),
        Err(Error::StreamFull { depth, .. }) => println!("{depth} tasks waiting; try again later"),
        Err(error) => return Err(error),
    }

    let reader = ResultReader::new(streams, "results:app:length", "app", "app-host1");
    for received in reader.read(25, Some(Duration::from_secs(5)))? {
        match &received.result {
            Ok(result) if result.is_success() => println!("{}: {:?}", result.task_id(), result.get("result")),
            Ok(result) => println!("{} failed: {:?} {:?}", result.task_id(), result.error_type(), result.error()),
            Err(error) => println!("entry {} isn't a result: {error}", received.id),
        }
        reader.ack(&[received.id])?;
    }
    // Results a crashed reader left unacknowledged for five minutes, each with its delivery count...
    for stranded in reader.reclaim(Duration::from_secs(300), 25)? {
        println!("entry {} delivered {:?} times", stranded.id, stranded.deliveries);
    }
    Ok(())
}
```

`examples/producer.rs` sends three tasks and reads their results: `cargo run --example producer`.

`Producer::send` checks the stream's length first and refuses with `Error::StreamFull` at the
target depth, 300 by default, the contract's reference value: inline payloads make a stream's depth
its memory use. The check and the add are two commands, so producers sending at once can pass the
depth by a few tasks: it's a brake, not a hard cap.

Only `TaskBuilder::build` enforces the producer's rules. `Producer::send` sends a task it was given
as it is: a task read from a stream rather than built keeps every field it has, reserved names
included, as the contract requires of a task put back on a stream. Only a task being built must not
use a reserved name.

**A reader's two rules.** A reader should bound how many times it retries one result, using the
entry's delivery count, and set aside one that keeps failing: `Received::deliveries` is 1 from
`ResultReader::read`, and the count after the claim from `ResultReader::reclaim`. And a reader
should apply a result only to a task it issued: any writer to the instance can name its stream,
and a result can be repeated.

**A reader that stops.** A process that stops cleanly should delete its consumer from the group,
and must first check that the consumer owns no pending entries. `ResultReader` has no call for it:
on the same `Streams`, call `Streams::xpending_consumer(stream, group, consumer, 1)` and, when it
returns nothing, `Streams::xgroup_delconsumer(stream, group, consumer)`, as the workers do when
they stop.

## A group's backlog

`Streams::group_backlog(stream, group)` reads how much work a consumer group hasn't finished, for a
status page or a producer's pace, off the path that runs tasks. Its `GroupBacklog` holds `pending`,
the entries delivered to a consumer and not yet acknowledged; `lag`, the server's own count of the
entries not yet delivered, from `XINFO GROUPS`; and `length`, the stream's length when it was read.
`GroupBacklog::waiting` is the figure to use: `Waiting::Exact` with the lag when the server gives
one; otherwise `Waiting::Estimate`, the length less the pending entries and never below 0; `None`
when neither could be read. The lag always wins over the estimate.

```rust
use legit_streams::{GroupBacklog, MemoryStreams, Streams, Waiting};

fn main() -> legit_streams::Result<()> {
    let streams = MemoryStreams::new();
    streams.xgroup_create("images", "images_workers")?;
    for _ in 0..3 {
        streams.xadd("images", &[(b"url".as_slice(), b"https://example.com/1.jpg".as_slice())])?;
    }
    streams.xreadgroup("images", "images_workers", "worker-a", 1, None)?;
    let backlog = streams.group_backlog("images", "images_workers")?.expect("the double always tells");
    assert_eq!(backlog.waiting(), Some(Waiting::Exact(2)));

    // What a server without a lag gives: 64 pending in a stream of 10,950 entries.
    let estimated = GroupBacklog::new(64, None).with_length(10_950);
    assert_eq!(estimated.waiting(), Some(Waiting::Estimate(10_886)));
    assert!(!estimated.waiting().is_some_and(Waiting::is_exact));
    Ok(())
}
```

`RedisStreams` sends `XLEN` only when `XINFO GROUPS` gives no lag, after it and not atomically with
it. When `XLEN` is refused, as by an access-control list without it, or fails, the backlog comes back
without a length and `waiting` is `None`: never an error. `MemoryStreams` always knows the lag, and
reads the length too.

**When the server stops reporting the lag.** Measured on Redis 8.0.5, with `XINFO GROUPS` after
each step. The lag turned nil in two cases, and in no other that was tried:

- The entry the group was delivered last was deleted while an older entry was still in the stream.
  The lag is nil from that delete. If the group then reads again before every older entry is gone,
  the server loses its count of the entries the group has read (`entries-read` turns nil too), and
  the lag stays nil after that, but for a moment when the group's last-delivered entry happens to be
  the stream's first. If the older entries go first, the lag comes back with nothing lost.
  The older entry need not be pending: one left behind for good, acknowledged and never deleted,
  does the same, so on such a stream even a consumer taking one entry at a time, in order, lost the
  count at its second entry.
- An entry the group hadn't been delivered yet was deleted with `XDEL`: nil at once, and while the
  group read on towards it.

A lost count came back, exact, at the group's first read made when nothing older than what it read
was left in the stream (its pending list empty, everything before deleted), or when the group read
the stream's last entry. A drained group's lag is an exact 0 again. The lag was kept when entries
behind the group's last-delivered one were deleted, in any order; when a consumer deleted each
batch whole before reading the next, over 400 batches with the stream down to a handful of entries
or empty; and across trims: `XTRIM MINID` below the group's position, pending entries included, and
`XTRIM MAXLEN` cutting entries not yet delivered, after which the lag counts what is left.

A `Worker` running several tasks meets the first case by itself. While every job is busy it isn't
reading, so when the newest task it took is the first to finish, that task's entry is deleted while
it is still the group's last-delivered one, and the worker's next read loses the count. Run with
four jobs and one quick task among slow ones, the crate's `Worker` did exactly that, and the count
came back when its four jobs finished together. So a busy worker whose tasks finish out of order
loses the count sooner or later, and the count stays lost until its pending list empties or the
group catches up with the end of the stream. The worker doesn't try to avoid this: holding back the
delete of the newest entry until a newer one is delivered would change when entries leave the
stream.

**When the estimate is right and when it is wrong.** It is right for a stream that one consumer
group reads and whose workers delete what they acknowledge, as `Worker` and `FastWorker` do. It is
off when:

- entries are acknowledged and not yet deleted: they are counted, so it runs high by at most the
  tasks finishing at that instant, and corrects itself;
- a worker died between the acknowledgement and the delete: the entry stays in the stream for good,
  never delivered again, and the estimate is one too high from then on. A drained group's lag is
  then an exact 0 while the length is 1, which is why an estimate must never decide that a stream
  is drained: only an exact 0 says so. Such an entry also makes the server lose its count at the
  next delete, as above, until the group reaches the end of the stream;
- entries were trimmed, by a producer's `MAXLEN` or `MINID` or an operator, or deleted while
  pending: they stay in the pending list until acknowledged, so pending can exceed what the stream
  holds, hence the floor at 0, and the estimate can run low;
- a second consumer group reads the stream: the length then counts that group's unfinished work
  too, and the estimate means nothing.

## Fast lane

The bulk lane suits work nobody waits for: a task may sit behind others, or behind a machine
starting up. The fast lane is for small tasks a caller waits for, such as hashing a text as it's
written or checking a distance while a user waits for a page. A caller sends a task with a reply
key of its own and a deadline, and blocks on that key; a fast worker, serving no other stream,
answers on it.

Each fast lane has a kind, which names its reply keys. The kind is a required setting of both the
worker and the caller: a worker answers only reply keys of its own kind.

```rust,no_run
use std::time::Duration;
use legit_streams::{Error, Failure, FastCaller, FastWorker, FastWorkerConfig, RedisStreams, Reply, Task};

fn main() -> legit_streams::Result<()> {
    let streams = RedisStreams::open("redis://127.0.0.1:6379")?;

    // The worker, on a host that serves the lane...
    let consumer = legit_streams::fast_consumer_name("length-worker-host1", std::process::id());
    let config = FastWorkerConfig {
        concurrency: 4,
        ..FastWorkerConfig::new("length_tasks:fast", "length_workers", consumer, "length")
    };
    let running = FastWorker::new(config, streams.clone(), |task: &Task, _: &_| {
        let text = task.get("text_data").ok_or_else(|| Failure::new("invalid_task", "no `text_data`"))?;
        Ok(Reply::new().field("result", text.len().to_string()))
    })?
    .spawn()?;

    // ...and a caller, in the application.
    let caller = FastCaller::new(streams, "length_tasks:fast", "length");
    let task = Task::builder("app", "query", "0").field("text_data", "Where is the station?").build()?;
    match caller.call(&task, Duration::from_secs(3)) {
        Ok(result) if result.is_success() => println!("{:?}", result.get("result")),
        Ok(result) => println!("failed: {:?}", result.error()),
        Err(Error::Timeout { .. }) => println!("no answer in time; using the slow path"),
        Err(error) => return Err(error),
    }

    running.stop();
    running.join()?;
    Ok(())
}
```

`examples/fast.rs` runs both: `cargo run --example fast`.

**The request** is a task on the fast task stream with two more fields, which `FastCaller::call`
sets:

| Field | Meaning |
|---|---|
| `reply_to` | The task's reply key, `results:{app}:{kind}:rpc:{task_id}`, with `{app}` the task's `source` |
| `deadline_ms` | Optional: the Unix time in milliseconds after which the caller no longer waits; the caller's clock plus its timeout |

A fast task's `task_id` must carry at least 64 random bits: the reply key is named after it, and
an id another party can guess is a key it can answer. The builder's generated `{app}_{ULID}` id
does; a caller that sets its own id with `TaskBuilder::task_id` owns that.

**The reply key** is a stream of its own, which only this task's result goes to. A worker answers
only when `reply_to` is exactly `results:{app}:{kind}:rpc:{task_id}` for the task's own `task_id`
and the worker's own kind, within the lengths and characters above; it acknowledges and deletes
any other task unanswered. The reply is a result as the bulk lane writes it. The worker adds it,
then sets the key to expire 60 s later, then acknowledges and deletes the task. The caller reads
the key from its start (`XREAD … STREAMS <key> 0`), so a reply that came before the read is still
seen, and then deletes it. A reply whose caller gave up expires with its key.

**The deadline** is a plain decimal integer of Unix milliseconds. It's checked when the worker
reads the task, against the worker's clock, with no tolerance: strictly past it, the task is
acknowledged and deleted without running, since its caller has given up; a worker whose clock
reads exactly the deadline still answers. Caller and worker clocks must agree to well within a
timeout. A missing, empty or unreadable `deadline_ms` (a sign, a point, an exponent, a blank) is
no deadline. The deadline isn't checked again after the work: a task that finishes late is still
answered, and its reply expires unread.

**The worker's order** for each fast task: first the reply key (a bad one: the task is removed,
unanswered), then the deadline (past: removed, unanswered), and every other task gets exactly
one result, success or error. A task the worker can't serve gets an error result, not silence. A
reply that can't be written isn't tried again, and the task is still removed.

**The caller** reads its key from `0` and takes a reply only when it's a result whose `task_id` is
the task's own and whose `status` is exactly `success` or `error`. It hands a reply of either
status to the application as it was written: an `error` reply is an answer, and the application
decides what to do with it. Anything else on the key isn't a reply. A caller should read past it
and keep waiting until its timeout, as this crate's caller does, so a genuine reply that arrives
after a stray entry is still taken; a caller may instead give up at the first. Either way a stray
entry alone ends as a timeout, never as a result. Once it has a reply, the caller deletes the key.

**On a timeout** `call` returns `Error::Timeout`, having tried to delete its task from the stream,
so no worker starts it, and its reply key. Both are best effort: a deletion that fails is logged,
not retried. A worker that reads the task after its deadline deletes it unanswered, one that read
it before answers on the key, and a reply nobody reads expires with the key. Nothing is left to
wait for: the caller falls back, to a slower path or an error for its user. It doesn't send the
task again, since its deadline has passed.

**The worker** reads with a consumer group, as the bulk lane does, but never claims, leases,
releases or retries: a fast task is answered once or not at all. A group made again from `0` after
`NOGROUP` delivers every fast entry still in the stream again. One delivered to the worker that is
still running it isn't run a second time by that worker: the running handler answers it and
acknowledges it in the new group. With several fast workers on the group, a group made again can
deliver a running request to another worker, which runs it and replies too, since the fast lane
has no lease; the caller still takes the first reply. One left in the stream by a worker that died
or couldn't delete it is a new request again: past its deadline it's deleted unanswered, and
otherwise it runs and is answered, which for a task already answered is a second reply. Its caller
still takes one answer or none: the first reply on its key, which it then deletes, and a later
reply lands on a key no caller reads, and expires. An error, a panic or an envelope that isn't a
task gets an error result, as in the bulk lane. A handler that abandons its task,
and a task no thread could be started for, get an `internal` error result, so the caller falls
back at once rather than at its timeout. A worker asked to stop reads no more and answers what it
has read, however long that takes, since a caller may still be waiting; a handler that checks
`context.checkpoint()` once the worker is stopping returns early, and its task is answered with an
`internal` error. A fast worker runs on threads of its own, so a process can run one beside a bulk
`Worker` on the same connection pool: a bulk task holds a bulk slot, never a fast one, and the
fast lane is never queued behind bulk work.

Any consumer name unique within the group works for a fast worker. This crate's helper,
`fast_consumer_name`, gives `<prefix>-fast_<pid>`, which keeps a host's fast consumer beside its
bulk one in a listing.

| `FastWorkerConfig` field | Default | What it does |
|---|---|---|
| `stream`, `group`, `consumer` | (given) | Where tasks come from, and who reads them |
| `kind` | (given) | The lane's kind, the `{kind}` of the reply keys it answers |
| `concurrency` | 1 | Tasks run at once, each on a thread of its own; also the most one read takes |
| `read_block` | 1 s | How long one read waits; also the longest a stop waits for a read |
| `reply_ttl` | 60 s | How long a reply key lives after a reply; whole seconds |
| `limits` | see above | Bounds on a task read and a result written |

**What an operator does for the lane.** A fast entry left pending, because its worker died or
couldn't acknowledge it, is never run again, and nothing in this crate removes it. An operator, or
a separate control plane, deletes fast entries older than a limit, 120 s as the reference value,
pending or not, and counts them; it never sends them again, since no caller waits any more. It also
alerts when the lane holds entries and no fast consumer has read for a while, because then every
caller is falling back, and it keeps the lane out of any measure of bulk demand: a fast backlog
means the fast workers are down, not that more bulk capacity is needed.

## Errors

The result error types the contract names, which a handler returns with `Failure::new` and a
reader sees in `error_type`:

| `error_type` | When |
|---|---|
| `unsupported_model` | The worker doesn't serve the requested model or method; it never substitutes another. Add `supported_models` |
| `model_unavailable` | The worker serves the model but can't run it now. Add `unavailable_reason`, and `retry_after_s` when a retry may succeed |
| `invalid_dimensions` | An output width the model can't give. Add `dimensions_requested` and `supported_dimensions` |
| `invalid_embed_role` | `embed_role` is neither `query` nor `passage` |
| `invalid_options` | A payload option is malformed |
| `download_failed`, `url_expired` | A payload given by reference couldn't be fetched; `url_expired` when the URL's credential was refused |
| `decode_failed` | The payload was fetched or received but couldn't be decoded, for any kind of task |
| `diarize_failed`, `asr_failed` | A stage of an audio task failed |
| `result_too_large` | The handler's successful reply is over the worker's limits (the worker sets it). A handler's error over them keeps its own code, its echoes and fields dropped as a refusal's are |
| `max_deliveries_exceeded` | Delivered more than the limit (the worker sets it), or set aside by whoever operates the Redis instance, who may write this result too; its `error` text should say which |
| `invalid_task` | The envelope couldn't be read (the worker sets it), or the kind's required payload is missing (the handler sets it) |
| `unsupported_version` | The task's `v` is present and isn't `1` (the worker sets it) |
| `internal` | The handler panicked or returned an unusable reply, such as an error type that isn't lowercase snake case, or a fast task was abandoned or couldn't be started (the worker sets it) |

Error types are an open set in lowercase snake case. The crate has a constant for each above,
such as `legit_streams::UNSUPPORTED_MODEL`, and keeps them as strings: a reader treats a code it
doesn't know, or none, as a failure that won't pass on a retry, and never refuses the result for
it.

The crate's own `Error`, from every fallible call:

| Variant | When |
|---|---|
| `Redis` | The server refused a command or couldn't be reached; never shows the URL's password |
| `UnexpectedReply` | The server answered with a shape the crate can't read |
| `NoGroup` | The consumer group doesn't exist |
| `MissingField`, `EmptyField` | An envelope lacks a required field, or has an empty one that mustn't be |
| `DuplicateField` | An envelope names a field twice |
| `InvalidUtf8` | A field name or value isn't UTF-8 |
| `UnsupportedVersion` | A task's `v` isn't `1` |
| `InvalidValue` | A value outside the contract's rules: a `task_id` outside its rule, a `source`, identity field, `reply_to` or field name a producer may not send, a fast lane kind that can't name a reply key, a result `status` other than exactly `success` or `error`, or an error type a worker would write that isn't lowercase snake case |
| `ReservedField` | A builder was given an extra field named like an envelope field, or with a reserved name |
| `TooLarge` | An entry over its `Limits` |
| `InvalidEntryId` | An id that isn't `<ms>-<seq>` |
| `StreamFull` | The task stream is at the producer's target depth |
| `InvalidConfig` | Settings that can't work, such as a heartbeat over a third of the claim threshold, a task stream named `results:…` or `dead:…`, a result stream that is the task stream, or limits too small for the worker's own smallest error result |
| `Thread` | A worker thread couldn't be started |
| `Timeout` | A fast-lane call got no reply in time; fall back |

## Compatibility

The wire format is the contract's version 1, named by a task's `v` field. A worker built on this
crate reads version 1, and a task without `v`, and answers any other with `unsupported_version`.

The crate's Rust API may still change before 1.0; a release that changes it says so. No type of
the `redis` crate appears in the public API: `RedisStreams` takes a URL and reports failures as
this crate's `Error`, so a change of `redis` version is not by itself a breaking change here.
`Streams` is a public trait with required methods; an implementation outside this crate may need
new methods in a later release.

## What it doesn't do

It doesn't start or stop machines, watch stream depth, trim streams, set aside poison tasks or
expire old entries: an operator or a separate control plane does that, and the worker only keeps
its own entries claimable. The one expiry it sets is on a fast reply key. It doesn't interpret
payloads or results: what a task means is the handler's business.

## Testing

`MemoryStreams` runs exactly the stream commands the crate sends, in memory, with the semantics
Redis 7 and newer give them; its lease renewal and release are one step under one lock, as the
server runs a script. On a `Clock::manual`, entry ids, idle times, key expiry and blocking reads
follow a time only the test moves, and `Clock::advance` moves it one due timer at a time, letting
the worker's read loop and lease heartbeat finish each step, so lease expiry, idle claims and
delivery counts are tested to the millisecond:

```rust
use std::time::Duration;
use legit_streams::{Clock, EntryId, MemoryStreams, Streams};

fn main() -> legit_streams::Result<()> {
    let clock = Clock::manual(1_700_000_000_000);
    let streams = MemoryStreams::with_clock(clock.clone());
    streams.xgroup_create("hash_tasks", "hash_workers")?;
    let id = streams.xadd("hash_tasks", &[(b"task_id".as_slice(), b"app_1".as_slice())])?;
    streams.xreadgroup("hash_tasks", "hash_workers", "worker-a", 1, None)?;

    clock.advance(Duration::from_secs(300));
    let claim = streams.xautoclaim("hash_tasks", "hash_workers", "worker-b", Duration::from_secs(300), EntryId::ZERO, 1)?;
    assert_eq!(claim.claimed[0].id, id);
    Ok(())
}
```

The crate's tests run on the double. Before release, every command the crate issues, the lease
renewal and release scripts included, and the `XINFO GROUPS` of `Streams::group_backlog` after adds,
reads, acknowledgements and a claim, was run against the in-memory double and a Redis 8.0.5 server
and gave identical answers, with no key prefix and with one; every worker and fast-lane
scenario of the test suite passed against that server too, in both runs. It hasn't been run
against Redis 6.2. On one machine, with server and client together, a fast-lane call to a handler
that answers at once took a median of about 0.2 ms and under 0.5 ms at the 99th percentile, over
10,000 calls; a round trip measures the client, the server and the machine together, so expect
other numbers elsewhere. The double always knows a group's lag, where a
server can answer nil: [A group's backlog](#a-groups-backlog) says when, as measured against Redis
8.0.5. For 0.1.4, `RedisStreams::group_backlog` itself was run against that server, giving the
lag, then the estimate once the lag was nil, then an exact 0 once drained, and a `Worker` with four
jobs was run beside it; no other command changed, and the rest wasn't run again. In the tests,
`RedisStreams::group_backlog` with a lag, with a nil or missing one, and with `XLEN` refused runs
against a stand-in server that records the commands it is sent. For 0.1.5, the comparison of every
command with the double and every worker and fast-lane scenario, the new ones included, were run
again against Redis 8.0.5, with no key prefix and with one, and all passed; among the new ones, an
operator's `XGROUP DESTROY` under a running handler, on each lane, gave one run and one answer.
The comparison also covers a group destroyed under delivered entries: the server answers `XACK` on
it with 0, not `NOGROUP`, and the `XACK` plus `XDEL` pipeline succeeds and deletes the entry, as
the double does.

## Changes

### 0.1.5

Fixes to recovery paths: after an operator's action, a shortage of threads, a server that stops
answering, or settings that can't work. The wire format doesn't change, and a 0.1.4 peer works
with it unchanged.

An entry delivered again to the worker that runs it, as a group made again from `0` after
`NOGROUP` delivers every entry still in the stream, is no longer started a second time by that
worker, on the bulk lane or the fast lane: the running handler keeps it, and the worker writes its
result at most once. On the bulk lane, a lease found lost while the group was gone is the running
handler's again when the renewal made at that delivery passes, unless the handler has already been
told of the loss by `Context::is_lease_lost` or `Context::checkpoint`: once told, the loss is final
for the run, and its result is discarded. With several workers on a group, a group made again can
deliver a running entry to another worker, which runs it: on the bulk lane the first worker then
finds its lease lost and discards its result; on the fast lane, which has no lease, both reply,
and the caller takes the first reply. [A lost group](#the-contract-in-a-page) and
[Fast lane](#fast-lane) say what a group made again delivers.

A task no thread can be started for has its delivery count read first, so the delivery limit ends
the round, and the worker pauses before its next claim, from 1 s up to 30 s. The delivery count is
now read, and a task past the limit answered, on the read loop rather than on a task thread: while
the server doesn't answer, that answer's retries hold the read loop, and a stop waits for them, as
[A worker](#a-worker) says. `Report::released` keeps the latest 1,024 entries, `RELEASED_KEPT`; the
new `Report::released_total` counts them all.

A lease is renewed, lost or unknown. A lease found lost right before the handler starts means the
handler doesn't start. An unknown renewal right before writing a result or acknowledging is tried
up to three more times within the time the lease has left; when none answers, the worker goes
ahead, logs a warning with the entry id, and counts the task in the new `Report::lease_unknown`.
[Leases](#the-contract-in-a-page) and "Results are at least once" state the guarantees.

A `WorkerConfig` whose `result_stream` is its task stream is refused with `Error::InvalidConfig`,
and so are a `WorkerConfig`'s and a `FastWorkerConfig`'s `limits` when they can't hold the worker's
own smallest error result. A worker no longer writes a result over its limits: an error result whose
message alone is over them has the message cut short and marked ` [truncated]` (with fewer than 12
bytes left for the message, cut without the marker, possibly to nothing), and one whose other fields
are over them becomes an `internal` error that fits. A stop is no longer delayed by a wake-up missed
between reading the stop flag and waiting. `ResultReader::reclaim` scans on past a page that claimed
nothing. The manual clock no longer spins on a deadline between two milliseconds, the double no
longer overflows at the largest entry id, and `MemoryStreams::xgroup_destroy` stages an operator's
`XGROUP DESTROY` in tests.

`Entry::field` takes the last of a repeated name, where it took the first, as the contract asks of
a reader; for an entry that names each field once, which is every entry a producer sends, nothing
changes. A `Task`'s and a `TaskBuilder`'s `Debug` show field names only, and
`Error::UnsupportedVersion` carries a `v` only when it's a number of up to 9 digits, so the crate's
logs carry no field's value but ids. `RedisStreams::open` says why it refuses a `rediss://` URL in
a build without TLS: this crate turns on no TLS feature of the `redis` crate, and in a build where
nothing else does, the URL is refused at `open`, as in 0.1.4, now with an error that says TLS isn't
built in rather than that the URL isn't valid. In a build where another dependency turns one on,
the URL is accepted and the connection uses TLS, as in 0.1.4. The producer example counts each
task's answer once, and waits only for the tasks the stream took.

### 0.1.4

`GroupBacklog` gains `length`, the stream's length when it was read, with `GroupBacklog::with_length`,
and `GroupBacklog::waiting`, which gives `Waiting::Exact` with the server's lag or, when the server
reports none, `Waiting::Estimate` from the length. `RedisStreams::group_backlog` sends `XLEN` when
the lag is nil or missing, and only then; a refused `XLEN` leaves the length `None`.
`MemoryStreams::group_backlog` sets the length too, so its answer is no longer equal to
`GroupBacklog::new(pending, lag)`: a test that compares the double's whole `GroupBacklog` with
`GroupBacklog::new(pending, lag)` now needs `.with_length(n)`, or should compare `waiting()` or the
fields it cares about. [A group's backlog](#a-groups-backlog) says, from a run against Redis 8.0.5,
when the server stops reporting the lag and when the estimate is off. No existing field changes
meaning, and nothing changes in how tasks are read, leased, acknowledged or deleted.

### 0.1.3

A handler's own error result over the worker's limits now keeps its `error_type`, with its echoes
and fields dropped as a refusal's are; only a successful reply over the limits becomes
`result_too_large`. A reader that used to see `result_too_large` for an oversized error now sees the
handler's own code, such as `invalid_options`.

### 0.1.2

Documentation only: who may write a `max_deliveries_exceeded` result.

### 0.1.1

`Streams::group_backlog`, a consumer group's backlog on a task stream, and `Context::elapsed`.

### 0.1.0

The first release.

## Credits

[redis-rs](https://github.com/redis-rs/redis-rs) is the client under `RedisStreams`. General job
queues for Rust, such as [apalis](https://github.com/geofmureithi/apalis), store jobs in formats of
their own; this crate exists to speak one existing cross-language contract field for field.

## License

MIT. See [LICENSE.md](LICENSE.md).
