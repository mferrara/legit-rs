//! The integration tests, in one binary. `equivalence` checks every variant, on every path the
//! CPU running it has, against the reference on adversarial data; `service`, `serve` and `cli`
//! check the search service, its worker on the in-memory Redis double and the program, and `stats`
//! the worker's stats file; `deploy` the example files under `deploy/`, the accept script run
//! against the real `verify`; the rest check each part's behaviour and failures.

mod changes;
mod cli;
mod deploy;
mod equivalence;
mod files;
mod limits;
mod multi_index;
mod neighbours;
mod planned;
mod records;
mod search;
mod serve;
mod service;
mod snapshot;
mod stats;
mod support;
