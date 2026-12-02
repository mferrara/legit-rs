//! What the tests share: the conformance fixtures, and a harness on the in-memory double.

use std::sync::Arc;

use legit_streams::{Clock, MemoryStreams};
use serde_json::Value;

use crate::scenarios::Harness;

/// The time every manual clock starts at.
pub const START_MS: u64 = 1_700_000_000_000;

/// A scenario harness on a fresh double with a manual clock, and the double itself.
pub fn memory() -> (Harness, MemoryStreams) {
    let clock = Clock::manual(START_MS);
    let streams = MemoryStreams::with_clock(clock.clone());
    (Harness::new(Arc::new(streams.clone()), clock, ""), streams)
}

/// One case of a fixture file.
#[derive(Debug)]
pub struct Case {
    pub name: String,
    pub build: Value,
    pub fields: Vec<(String, String)>,
}

/// The cases of `tests/fixtures/<file>`.
pub fn cases(file: &str) -> Vec<Case> {
    let path = format!("{}/tests/fixtures/{file}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).expect("the fixture is readable");
    let json: Value = serde_json::from_str(&text).expect("the fixture is JSON");
    json["cases"]
        .as_array()
        .expect("the fixture has cases")
        .iter()
        .map(|case| {
            assert!(
                case["pins"].as_array().is_some_and(|lines| !lines.is_empty()),
                "{}: every fixture says what it pins down",
                case["name"]
            );
            Case {
                name: string(&case["name"]),
                build: case["build"].clone(),
                fields: pairs(&case["fields"]),
            }
        })
        .collect()
}

pub fn string(value: &Value) -> String {
    value.as_str().expect("a string").to_owned()
}

pub fn pairs(value: &Value) -> Vec<(String, String)> {
    value
        .as_array()
        .map(|pairs| pairs.iter().map(|pair| (string(&pair[0]), string(&pair[1]))).collect())
        .unwrap_or_default()
}

/// Fields as the byte pairs `Streams::xadd` takes.
pub fn bytes(fields: &[(String, String)]) -> Vec<(&[u8], &[u8])> {
    fields
        .iter()
        .map(|(name, value)| (name.as_bytes(), value.as_bytes()))
        .collect()
}
