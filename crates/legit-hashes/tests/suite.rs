//! The integration tests, in one binary. `definition` is tier A, `reference` tier B and
//! `end_to_end` tier C; `freeze` guards the released definitions, `properties` the laws of
//! distance and chunk keys, and `stored` the stored forms and every error.
//!
//! The crate's dev-dependency on itself turns on the `image` and `serde` features, so these all
//! run under a plain `cargo test` in the workspace, except `gif`, which runs with `--features gif`
//! so the plain run checks the default build. The published package drops that dependency, so
//! there the tests that need a feature run only when it's turned on.

mod definition;
#[cfg(feature = "image")]
mod end_to_end;
mod freeze;
#[cfg(feature = "gif")]
mod gif;
mod properties;
mod reference;
mod stored;
mod support;
