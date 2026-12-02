//! The integration tests, in one binary. `conformance` checks the envelopes against the
//! conformance fixtures; `worker` runs the shared `scenarios` on the
//! in-memory double and adds the cases only a manual clock can stage; `hostile` feeds the parsers
//! and the worker what no producer should send; `client` covers the producer and the result
//! reader; `double` and `clock` pin down the test machinery itself. `fast` runs the shared
//! `fast_scenarios` of the fast lane on the double, checks its fixtures, and adds the cases only a
//! manual clock can stage.

mod client;
mod clock;
mod conformance;
mod double;
mod fast;
mod fast_scenarios;
mod hostile;
mod scenarios;
mod support;
mod worker;
