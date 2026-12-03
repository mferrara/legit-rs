//! The integration tests, in one binary. They run the built `legit-hasher` program. `golden`
//! compares the committed request file's results byte for byte and checks every hash against the
//! library; `batch` covers order, concurrency, resuming and hostile input; `images` covers the one
//! decode, orientation, truncation and limits; `info` and `distance` cover the other commands;
//! `serve` covers the worker on the in-memory double and fetching by URL from a local server, and
//! `stats` and `events` its stats and events files.

mod batch;
mod distance;
mod events;
mod golden;
mod images;
mod info;
mod serve;
mod stats;
mod support;
