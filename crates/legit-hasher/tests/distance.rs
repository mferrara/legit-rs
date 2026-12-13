//! `legit-hasher distance`: Hamming distances of bit hashes, matching values of signatures.

use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::Duration;

use legit_hashes::{Algorithm, Hash, minhash_legacy_v1, minhash_v1};
use serde_json::json;

use crate::support::{self, Scratch, hasher, json_lines};

#[test]
fn pairs_are_compared_and_mismatches_refused() {
    let a = Hash::from_hex(Algorithm::PerceptualV1, "c3f00f3c99a5a55a").expect("valid");
    let b = Hash::from_hex(Algorithm::PerceptualV1, "c3f00f3c99a5a55b").expect("valid");
    let pdq = Hash::from_hex(Algorithm::PdqV1, &"0f".repeat(32)).expect("valid");
    let pdq_far = Hash::from_hex(Algorithm::PdqV1, &"f0".repeat(32)).expect("valid");
    let first = minhash_v1(["a", "b", "c", "d"]);
    let second = minhash_v1(["a", "b", "c", "e"]);
    let legacy = minhash_legacy_v1(["a", "b", "c", "d"]);
    let lines = [
        json!({"id": 1, "a": a.to_string(), "b": b.to_string()}),
        json!({"a": pdq.to_string(), "b": pdq_far.to_string()}),
        json!({"id": "sets", "a": first.to_string(), "b": second.to_string()}),
        json!({"id": "versions", "a": first.to_string(), "b": legacy.to_string()}),
        json!({"id": "kinds", "a": a.to_string(), "b": first.to_string()}),
        json!({"id": "algorithms", "a": a.to_string(), "b": pdq.to_string()}),
        json!({"id": "garbage", "a": "perceptual-v1:zz", "b": a.to_string()}),
        json!({"id": "missing", "a": a.to_string()}),
        json!({"id": "extra", "a": a.to_string(), "b": a.to_string(), "c": 1}),
    ];
    let mut input: String = lines.iter().map(|line| line.to_string() + "\n").collect();
    input += "\nnot json\n";
    let output = support::run(&["distance"], input.as_bytes());
    assert_eq!(output.status.code(), Some(1));
    let results = json_lines(&output.stdout);
    assert_eq!(results.len(), 10);
    assert_eq!(results[0]["id"], 1);
    assert_eq!(results[0]["distance"], 1);
    assert_eq!(results[0]["bits"], 64);
    assert_eq!(results[0]["definition"], "perceptual-v1");
    assert_eq!(results[1]["id"], serde_json::Value::Null);
    assert_eq!(results[1]["distance"], 256);
    assert_eq!(
        results[2]["matching"],
        first.matching(&second).expect("same definition")
    );
    assert_eq!(results[2]["values"], 128);
    assert_eq!(
        results[2]["similarity"].as_f64(),
        Some(first.similarity(&second).expect("same definition"))
    );
    let codes: Vec<&str> = results[3..]
        .iter()
        .map(|result| result["error_type"].as_str().expect("an error"))
        .collect();
    assert_eq!(
        codes,
        [
            "mismatch",
            "mismatch",
            "mismatch",
            "invalid_hash",
            "invalid_request",
            "invalid_request",
            "invalid_request"
        ]
    );
    assert_eq!(results[9]["line"], 11);
}

#[test]
fn equal_hashes_succeed_with_exit_zero() {
    let hash = Hash::from_hex(Algorithm::BlockhashV1, &"5a".repeat(32)).expect("valid");
    let input = json!({"a": hash.to_string(), "b": hash.to_string()}).to_string();
    let output = support::run(&["distance"], input.as_bytes());
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(json_lines(&output.stdout)[0]["distance"], 0);
}

#[test]
fn each_reply_arrives_while_the_input_stays_open() {
    let a = Hash::from_hex(Algorithm::PerceptualV1, "c3f00f3c99a5a55a").expect("valid");
    let b = Hash::from_hex(Algorithm::PerceptualV1, "c3f00f3c99a5a55b").expect("valid");
    let mut child = hasher()
        .arg("distance")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts");
    let mut stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    let (line_read, read) = mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in BufReader::new(stdout).lines() {
            if line_read.send(line.expect("UTF-8 output")).is_err() {
                break;
            }
        }
    });
    for (id, other) in [(1, &b), (2, &a)] {
        writeln!(
            stdin,
            "{}",
            json!({"id": id, "a": a.to_string(), "b": other.to_string()})
        )
        .expect("written");
        stdin.flush().expect("flushed");
        let line = read
            .recv_timeout(Duration::from_secs(30))
            .unwrap_or_else(|_| panic!("the reply to pair {id} arrives before the input ends"));
        let reply: serde_json::Value = serde_json::from_str(&line).expect("JSON");
        assert_eq!(reply["id"], id);
        assert_eq!(reply["distance"], u32::from(id == 1));
    }
    drop(stdin);
    assert!(child.wait().expect("exits").success());
    reader.join().expect("the reader finishes");
}

#[test]
fn a_line_over_the_limit_is_refused_and_the_rest_compared() {
    let a = Hash::from_hex(Algorithm::PerceptualV1, "c3f00f3c99a5a55a").expect("valid");
    let pair = json!({"id": 1, "a": a.to_string(), "b": a.to_string()}).to_string();
    let long = json!({"id": 2, "a": "x".repeat(300), "b": a.to_string()}).to_string();
    let input = format!("{pair}\n{long}\n{pair}\n");
    let limit = (pair.len() + 10).to_string();
    let output = support::run(&["distance", "--max-line-bytes", &limit], input.as_bytes());
    assert_eq!(output.status.code(), Some(1));
    let results = json_lines(&output.stdout);
    assert_eq!(results.len(), 3);
    assert_eq!(
        (results[0]["status"].as_str(), results[2]["status"].as_str()),
        (Some("success"), Some("success"))
    );
    assert_eq!(results[1]["line"], 2);
    assert_eq!(
        results[1]["id"],
        json!(null),
        "the long line isn't read, so its id isn't known"
    );
    assert_eq!(results[1]["error_type"], "invalid_request");
    assert!(
        results[1]["error"]
            .as_str()
            .expect("a message")
            .contains("--max-line-bytes")
    );
    // The default holds a line of 8 MiB...
    let output = support::run(&["distance"], input.as_bytes());
    assert_eq!(output.status.code(), Some(1), "only the garbage pair fails");
    assert_eq!(json_lines(&output.stdout)[1]["error_type"], "invalid_hash");
}

#[test]
fn an_existing_output_is_refused_and_kept() {
    let hash = Hash::from_hex(Algorithm::BlockhashV1, &"5a".repeat(32)).expect("valid");
    let input = json!({"a": hash.to_string(), "b": hash.to_string()}).to_string();
    let scratch = Scratch::new("distance-exists");
    let output = scratch.path("distances.jsonl");
    let path = output.to_str().expect("UTF-8");
    std::fs::write(&output, b"keep me\n").expect("written");
    let refused = support::run(&["distance", "--output", path], input.as_bytes());
    assert_eq!(refused.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("exists; remove it"));
    assert_eq!(std::fs::read(&output).expect("read"), b"keep me\n");
    std::fs::remove_file(&output).expect("removed");
    let written = support::run(&["distance", "--output", path], input.as_bytes());
    assert_eq!(written.status.code(), Some(0));
    assert_eq!(json_lines(&std::fs::read(&output).expect("read"))[0]["distance"], 0);
}

#[test]
fn distance_help_prints_the_help_and_exits_0() {
    let help = crate::support::run(&["help"], b"");
    assert_eq!(help.status.code(), Some(0));
    for flag in ["--help", "-h"] {
        let run = crate::support::run(&["distance", flag], b"");
        assert_eq!(
            run.status.code(),
            Some(0),
            "distance {flag}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(run.stdout, help.stdout, "distance {flag} prints the help");
        assert!(
            run.stderr.is_empty(),
            "distance {flag}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
}
