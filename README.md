# legit-rs

Crates for [Laravel for Rust](https://crates.io/crates/laravel-rust), and plain Rust libraries
those crates build on. Each is published to crates.io under a `legit-*` name.

This is not an official Laravel project.

## Crates

| Crate | What it does | Docs |
| --- | --- | --- |
| [`legit-hamming`](crates/legit-hamming/README.md) | Exact Hamming radius search over 64-bit and 256-bit hashes in memory, as a library and as a search service on the command line and on Redis Streams. | [docs.rs](https://docs.rs/legit-hamming) |
| [`legit-hasher`](crates/legit-hasher/README.md) | Every `legit-hashes` definition for callers in any language: a command-line runner over JSON lines, and a worker that takes hashing tasks from Redis Streams. | [docs.rs](https://docs.rs/legit-hasher) |
| [`legit-hashes`](crates/legit-hashes/README.md) | Similarity hashes for images and text, with versioned, frozen definitions. | [docs.rs](https://docs.rs/legit-hashes) |
| [`legit-streams`](crates/legit-streams/README.md) | A work contract over Redis Streams: task and result envelopes, a worker with leases and reclaim, a producer, a result reader and a fast request-and-reply lane. | [docs.rs](https://docs.rs/legit-streams) |

## Requirements

Rust 1.99 or newer.

## Development

Every change must pass these three commands over the whole workspace:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
```

## How this repository is updated

The crates are developed in a private working repository and published here, one commit per
release, so the history of this repository is a list of releases.

Issues are welcome. A pull request is read and, if it is taken, applied upstream; it then arrives
here with the next release rather than being merged directly. See
[CONTRIBUTING.md](CONTRIBUTING.md).

## Built with flower

These crates are built with [flower](https://useflower.dev).

## License

MIT. See [LICENSE.md](LICENSE.md).
