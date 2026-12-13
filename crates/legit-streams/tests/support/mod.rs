//! What the tests share: the conformance fixtures, and a harness on the in-memory double.

use std::collections::BTreeSet;
use std::sync::Arc;

use legit_streams::{Clock, MemoryStreams};
use serde_json::Value;

use crate::scenarios::{Harness, Scenario};

/// The time every manual clock starts at.
pub const START_MS: u64 = 1_700_000_000_000;

/// A scenario harness on a fresh double with a manual clock, and the double itself.
pub fn memory() -> (Harness, MemoryStreams) {
    let clock = Clock::manual(START_MS);
    let streams = MemoryStreams::with_clock(clock.clone());
    let destroyer = streams.clone();
    let harness = Harness::new(Arc::new(streams.clone()), clock, "").with_group_destroyer(Arc::new(
        move |stream: &str, group: &str| {
            destroyer.xgroup_destroy(stream, group);
        },
    ));
    (harness, streams)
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

/// Check a list of shared scenarios against the source: every `pub fn <name>(h: &Harness)` of the
/// scenario file is in the list that starts at `list_start`, nothing else is, each is listed once
/// under a name of its own, and the test file runs each one on the double with `runs`, so the
/// smoke tool, which runs the list on a server, runs every scenario the double does.
pub fn assert_lists_every_scenario(
    list: &[(&str, Scenario)],
    scenarios: &str,
    list_start: &str,
    tests: &str,
    runs: &str,
) {
    let defined: BTreeSet<&str> = scenarios
        .lines()
        .filter_map(|line| line.strip_prefix("pub fn ")?.strip_suffix("(h: &Harness) {"))
        .collect();
    let start = scenarios.find(list_start).expect("the list is in the file");
    let block = &scenarios[start..start + scenarios[start..].find("\n];").expect("the list ends")];
    // The list's functions: its identifiers with an `_`, once its names are taken out...
    let unquoted: String = block.split('"').step_by(2).collect();
    let listed: Vec<&str> = unquoted
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
        .filter(|word| word.contains('_'))
        .collect();
    assert_eq!(listed.len(), list.len(), "one function per entry: {listed:?}");
    assert_eq!(
        listed.iter().copied().collect::<BTreeSet<_>>(),
        defined,
        "the list holds every scenario and nothing else"
    );
    let run: BTreeSet<&str> = tests
        .split(runs)
        .skip(1)
        .filter_map(|rest| rest.split(')').next())
        .filter(|name| {
            name.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
        .collect();
    assert_eq!(run, defined, "the double runs every scenario");
    let names: BTreeSet<&str> = list.iter().map(|(name, _)| *name).collect();
    assert_eq!(names.len(), list.len(), "every name is its own");
}
