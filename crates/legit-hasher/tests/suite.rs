//! The integration tests, in one binary. They run the built `legit-hasher` program. `golden`
//! compares the committed request file's results byte for byte and checks every hash against the
//! library; `batch` covers order, concurrency, resuming and hostile input; `images` covers the one
//! decode, orientation, truncation and limits; `info` and `distance` cover the other commands;
//! `serve` covers the worker on the in-memory double and fetching by URL from a local server, and
//! `stats`, `events` and `events_socket` its stats file, events file and events socket; `deploy`
//! checks the example files under `deploy/`. `gif` covers GIF files in a build with the `gif`
//! feature, which the plain `cargo test` leaves off so it checks the default build.

mod batch;
mod deploy;
mod distance;
mod events;
mod events_socket;
#[cfg(feature = "gif")]
mod gif;
mod golden;
mod images;
mod info;
mod serve;
mod stats;
mod support;
