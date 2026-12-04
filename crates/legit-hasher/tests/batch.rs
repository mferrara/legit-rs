//! The batch command: order and concurrency, resuming, and inputs no caller should send.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::golden::golden_output;
use crate::support::{self, Scratch, fixtures, hasher, json_lines};

fn requests() -> Vec<u8> {
    std::fs::read(fixtures().join("requests.jsonl")).expect("requests.jsonl is committed")
}

fn sorted_lines(bytes: &[u8]) -> Vec<String> {
    let mut lines: Vec<String> = String::from_utf8_lossy(bytes).lines().map(str::to_owned).collect();
    lines.sort();
    lines
}

/// Every result's resume identity: its id, or its line when it has none, each exactly once.
fn assert_no_duplicates(output: &[u8]) {
    let mut seen = HashSet::new();
    for result in json_lines(output) {
        let identity = if result["id"].is_null() {
            format!("line:{}", result["line"])
        } else {
            result["id"].to_string()
        };
        assert!(seen.insert(identity.clone()), "{identity} appears twice");
    }
}

#[test]
fn one_job_and_eight_give_the_same_ordered_output() {
    let one = golden_output(&["run", "--jobs", "1"]);
    let eight = golden_output(&["run", "--jobs", "8"]);
    assert!(!one.is_empty());
    assert!(one == eight, "the outputs differ");
}

#[test]
fn unordered_output_holds_the_same_lines() {
    let ordered = golden_output(&["run", "--jobs", "4"]);
    let unordered = golden_output(&["run", "--jobs", "4", "--unordered"]);
    assert_eq!(sorted_lines(&ordered), sorted_lines(&unordered));
}

#[test]
fn a_killed_run_resumes_to_exactly_the_full_output() {
    let full = golden_output(&["run", "--jobs", "2"]);
    let scratch = Scratch::new("resume");
    let output = scratch.path("results.jsonl");
    let output = output.to_str().expect("a UTF-8 path");
    let newlines: Vec<usize> = full
        .iter()
        .enumerate()
        .filter_map(|(at, &byte)| (byte == b'\n').then_some(at + 1))
        .collect();
    // Nothing written, a whole first line, mid-line cuts, a cut just before a newline, and all
    // of it...
    let cuts = [
        0,
        newlines[0],
        newlines[0] + 7,
        full.len() / 3,
        full.len() / 2,
        newlines[newlines.len() / 2] - 1,
        full.len() - 1,
        full.len(),
    ];
    for cut in cuts {
        std::fs::write(output, &full[..cut]).expect("the partial output is written");
        let resumed = support::run(&["run", "--jobs", "3", "--resume", "--output", output], &requests());
        let code = resumed.status.code();
        assert!(resumed.stdout.is_empty(), "results go to the file");
        let written = std::fs::read(output).expect("the output is read");
        assert!(written == full, "resuming after {cut} bytes gave a different output");
        assert_no_duplicates(&written);
        // Only the redone requests decide the exit status...
        if cut == full.len() {
            assert_eq!(code, Some(0), "nothing was left to do");
        }
    }
}

#[test]
fn retry_failed_redoes_only_the_failures() {
    let full = golden_output(&["run", "--jobs", "2"]);
    let scratch = Scratch::new("retry");
    let output = scratch.path("results.jsonl");
    let output = output.to_str().expect("a UTF-8 path");
    std::fs::write(output, &full).expect("written");
    let retried = support::run(&["run", "--resume", "--retry-failed", "--output", output], &requests());
    assert_eq!(retried.status.code(), Some(1), "the failures fail again");
    let written = std::fs::read(output).expect("read");
    assert_eq!(sorted_lines(&written), sorted_lines(&full));
    assert_no_duplicates(&written);
    let results = json_lines(&written);
    let first_failure = results
        .iter()
        .position(|result| result["status"] == "error" || result.to_string().contains("error_type"))
        .expect("there are failures");
    assert!(
        results[first_failure..]
            .iter()
            .all(|result| result["status"] == "error" || result.to_string().contains("error_type")),
        "the kept successes come first, then the retried failures"
    );
}

#[test]
fn an_existing_output_is_never_overwritten_without_resume() {
    let scratch = Scratch::new("exists");
    let output = scratch.path("results.jsonl");
    std::fs::write(&output, b"keep me\n").expect("written");
    let run = support::run(&["run", "--output", output.to_str().expect("UTF-8")], &requests());
    assert_eq!(run.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&run.stderr).contains("--resume"));
    assert_eq!(std::fs::read(&output).expect("read"), b"keep me\n");
}

#[test]
fn a_file_that_is_not_results_is_not_resumed() {
    let scratch = Scratch::new("foreign");
    let output = scratch.path("results.jsonl");
    std::fs::write(&output, b"{\"something\":\"else\"}\n").expect("written");
    let run = support::run(
        &["run", "--resume", "--output", output.to_str().expect("UTF-8")],
        &requests(),
    );
    assert_eq!(run.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&run.stderr).contains("isn't a result line"));
}

#[test]
fn an_empty_input_gives_no_output_and_success() {
    for input in [&b""[..], b"\n\n  \r\n"] {
        let run = support::run(&["run"], input);
        assert_eq!(run.status.code(), Some(0));
        assert!(run.stdout.is_empty());
    }
}

fn simhash_request(id: impl Into<Value>, text: &str) -> String {
    json!({"id": id.into(), "text": text, "options": {"format": 1, "definitions": [{"id": "simhash-v1", "tokens": "words"}]}})
        .to_string()
}

#[test]
fn a_huge_line_is_refused_and_the_run_goes_on() {
    let mut input = simhash_request("before", "one two") + "\n";
    input.push_str(&simhash_request("huge", &"word ".repeat(2 * 1024 * 1024)));
    input.push('\n');
    input.push_str(&simhash_request("after", "three four"));
    input.push_str("\r\n");
    let run = support::run(&["run", "--max-line-bytes", "1048576"], input.as_bytes());
    assert_eq!(run.status.code(), Some(1));
    let results = json_lines(&run.stdout);
    assert_eq!(results.len(), 3);
    assert_eq!(results[0]["status"], "success");
    assert_eq!(results[1]["id"], Value::Null);
    assert_eq!(results[1]["line"], 2);
    assert_eq!(results[1]["error_type"], "invalid_request");
    assert!(
        results[1]["error"]
            .as_str()
            .expect("message")
            .contains("--max-line-bytes")
    );
    assert_eq!(results[2]["id"], "after");
    assert_eq!(results[2]["status"], "success");
}

#[test]
fn text_and_options_limits_hold_on_run_too() {
    let simhash = json!({"id": "simhash-v1", "tokens": "words"});
    let options = |definitions: Value| json!({"format": 1, "definitions": definitions});
    let line = |id: &str, text: &str, options: Value| json!({"id": id, "text": text, "options": options}).to_string();
    let lines = [
        line("short", "four words of text", options(json!([simhash]))),
        line("long", &"x".repeat(101), options(json!([simhash]))),
        line(
            "sixteen",
            "x",
            options(Value::Array(
                (1..=16)
                    .map(|keys| json!({"id": "simhash-v1", "tokens": "words", "chunk_keys": keys}))
                    .collect(),
            )),
        ),
        line(
            "seventeen",
            "x",
            options(Value::Array(
                (0..17)
                    .map(|keys| json!({"id": "simhash-v1", "tokens": "words", "chunk_keys": keys % 16 + 1}))
                    .collect(),
            )),
        ),
        line(
            "repeated",
            "x",
            options(json!([{"id": "minhash-v1", "shingle": 5}, {"shingle": 5, "id": "minhash-v1"}])),
        ),
        line(
            "padded",
            "x",
            json!({"format": 1, "definitions": [{"id": "simhash-v1", "shingle": 3, "unused": "y".repeat(legit_hasher::MAX_OPTIONS_BYTES)}]}),
        ),
        line("wide", "x", options(json!([{"id": "minhash-v1", "shingle": 65}]))),
        line("widest", "x", options(json!([{"id": "minhash-v1", "shingle": 64}]))),
    ];
    let mut input = lines.join("\n");
    input.push('\n');
    let run = support::run(&["run", "--max-text-bytes", "100"], input.as_bytes());
    let results = json_lines(&run.stdout);
    let by_id = |id: &str| {
        results
            .iter()
            .find(|result| result["id"] == id)
            .unwrap_or_else(|| panic!("a result for {id}"))
    };
    assert_eq!(by_id("short")["status"], "success");
    assert_eq!(by_id("long")["error_type"], "too_large");
    assert!(
        by_id("long")["error"]
            .as_str()
            .expect("message")
            .contains("--max-text-bytes")
    );
    assert_eq!(by_id("sixteen")["status"], "success");
    assert_eq!(by_id("seventeen")["error_type"], "invalid_options");
    assert_eq!(by_id("repeated")["error_type"], "invalid_options");
    assert_eq!(by_id("padded")["error_type"], "invalid_options");
    assert_eq!(by_id("wide")["hashes"][0]["error_type"], "invalid_parameter");
    assert_eq!(by_id("widest")["status"], "success");
    assert!(by_id("widest")["hashes"][0]["value"].is_string());

    // Without the flag the line limit bounds a text, as before...
    let unlimited = json_lines(&support::run(&["run"], input.as_bytes()).stdout);
    assert_eq!(unlimited[1]["status"], "success");
}

/// The environment of a running process, on Linux.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn environment(pid: u32) -> Vec<String> {
    std::fs::read(format!("/proc/{pid}/environ"))
        .expect("readable")
        .split(|byte| *byte == 0)
        .map(|entry| String::from_utf8_lossy(entry).into_owned())
        .collect()
}

#[test]
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn run_never_starts_the_program_again() {
    use std::io::{BufRead, BufReader, Write};

    let mut child = hasher()
        .args(["run", "--jobs", "1"])
        .env_remove("GLIBC_TUNABLES")
        .env_remove(legit_hasher::MALLOC_VARIABLE)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts");
    let mut stdin = child.stdin.take().expect("piped");
    let mut stdout = BufReader::new(child.stdout.take().expect("piped"));
    // One result read back, so the program is past its start and waiting for the next line...
    writeln!(stdin, "{}", simhash_request("one", "a few words")).expect("written");
    stdin.flush().expect("flushed");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("a result");
    assert!(line.contains("\"status\":\"success\""), "{line}");
    let environment = environment(child.id());
    drop(stdin);
    assert!(child.wait().expect("exits").success());
    let started_again = environment.iter().any(|entry| entry.starts_with("GLIBC_TUNABLES="));
    assert!(!started_again, "the program ran itself again with GLIBC_TUNABLES");
}

#[test]
fn a_file_that_vanishes_after_listing_is_a_read_failure() {
    let scratch = Scratch::new("vanish");
    let small = std::fs::read(fixtures().join("files/small.png")).expect("committed");
    for name in ["a.png", "b.png", "c.png"] {
        std::fs::write(scratch.path(name), &small).expect("written");
    }
    // List the files, then lose one before the runner reads it...
    let mut listed: Vec<_> = std::fs::read_dir(scratch.path(""))
        .expect("listed")
        .map(|entry| entry.expect("an entry").path())
        .collect();
    listed.sort();
    let input: String = listed
        .iter()
        .map(|path| {
            json!({"id": path.file_name().expect("a name").to_string_lossy(), "path": path,
                "options": {"format": 1, "definitions": [{"id": "pdq-v1"}]}})
            .to_string()
                + "\n"
        })
        .collect();
    std::fs::remove_file(scratch.path("b.png")).expect("removed");
    let run = support::run(&["run"], input.as_bytes());
    assert_eq!(run.status.code(), Some(1));
    let results = json_lines(&run.stdout);
    let statuses: Vec<(&str, &str)> = results
        .iter()
        .map(|result| {
            (
                result["id"].as_str().expect("id"),
                result["error_type"].as_str().unwrap_or("none"),
            )
        })
        .collect();
    assert_eq!(
        statuses,
        [("a.png", "none"), ("b.png", "read_failed"), ("c.png", "none")]
    );
}

#[test]
fn input_and_output_files_work_like_the_pipes() {
    let scratch = Scratch::new("files");
    let input = scratch.path("requests.jsonl");
    let output = scratch.path("results.jsonl");
    std::fs::write(&input, requests()).expect("written");
    let run = hasher()
        .args(["run", "--input"])
        .arg(&input)
        .arg("--output")
        .arg(&output)
        .output()
        .expect("runs");
    assert_eq!(run.status.code(), Some(1));
    assert!(run.stdout.is_empty());
    assert!(std::fs::read(&output).expect("read") == golden_output(&["run"]));
}

#[test]
fn progress_goes_to_standard_error_only() {
    let run = support::run(&["run", "--progress", "1"], &requests());
    assert!(run.stdout == golden_output(&["run"]));
    let stderr = String::from_utf8_lossy(&run.stderr);
    let progress: Vec<Value> = stderr
        .lines()
        .filter(|line| line.starts_with('{'))
        .map(|line| serde_json::from_str(line).expect("a progress line is JSON"))
        .collect();
    let last = progress.last().expect("a summary line");
    assert_eq!(last["progress"], "finished");
    assert_eq!(last["done"], json_lines(&run.stdout).len());
    assert!(last["failed"].as_u64().expect("a count") > 0);
}

#[test]
fn bad_flags_are_refused_before_anything_runs() {
    for args in [
        &["run", "--jobs", "0"][..],
        &["run", "--jobs"],
        &["run", "--frobnicate"],
        &["run", "--resume"],
        &["run", "--retry-failed", "--output", "x"],
        &["distance", "--jobs", "2"],
        &["hash"],
        &["run", "--max-text-bytes", "x"],
        &["run", "--user-agent", "indexer/1"],
        &["info", "--user-agent", "a\tb"],
        &["serve", "--user-agent", "a\r\nX-Injected: 1"],
        &["serve", "--allow-host", "images.example.com:0"],
        &["serve", "--allow-host", "images.example.com:"],
        &["serve", "--allow-host", "[fe80::1%eth0]"],
        &["serve", "--allow-host", "2130706433"],
    ] {
        let run = support::run(args, b"");
        assert_eq!(run.status.code(), Some(2), "{args:?}");
        assert!(run.stdout.is_empty(), "{args:?}");
        assert!(
            String::from_utf8_lossy(&run.stderr).contains("legit-hasher help"),
            "{args:?}"
        );
    }
}

/// The peak resident memory of a running process, on Linux.
fn peak_rss_kib(pid: u32) -> Option<u64> {
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).ok()?;
    let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
    line.split_whitespace().nth(1)?.parse().ok()
}

/// The bound a long run must stay under: the runner holds at most `4 × jobs + 4` requests in
/// flight, a few hundred bytes each here, so its peak is the process's own size plus a little.
const MILLION_PEAK_KIB: u64 = 64 * 1024;

#[test]
fn a_million_tiny_text_requests_finish_quickly_in_bounded_memory() {
    const COUNT: u64 = 1_000_000;
    let started = Instant::now();
    let mut child = hasher()
        .args(["run", "--jobs", "2"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("starts");
    let pid = child.id();
    let mut stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    let (all_read, read) = mpsc::channel();
    let counter = std::thread::spawn(move || {
        let mut lines = 0u64;
        let mut failures = 0u64;
        let mut last = String::new();
        for line in BufReader::new(stdout).lines() {
            let line = line.expect("UTF-8 output");
            lines += 1;
            failures += u64::from(!line.contains(r#""status":"success""#) || line.contains("error_type"));
            if lines == COUNT {
                last = line;
                let _ = all_read.send(());
            }
        }
        (lines, failures, last)
    });
    let feeder = std::thread::spawn(move || {
        let mut writer = std::io::BufWriter::new(&mut stdin);
        for id in 0..COUNT {
            writeln!(
                writer,
                r#"{{"id":{id},"text":"w{id} x","options":{{"format":1,"definitions":[{{"id":"simhash-v1","tokens":"words"}}]}}}}"#
            )
            .expect("the runner reads its input");
        }
        writer.flush().expect("flushed");
        drop(writer);
        stdin
    });
    let stdin = feeder.join().expect("the feeder finishes");
    read.recv_timeout(Duration::from_secs(600))
        .expect("every result arrives");
    // Still running, with its input open, so its peak can be read...
    let peak = peak_rss_kib(pid);
    drop(stdin);
    let status = child.wait().expect("exits");
    let (lines, failures, last) = counter.join().expect("the counter finishes");
    let elapsed = started.elapsed();
    assert!(status.success());
    assert_eq!((lines, failures), (COUNT, 0));
    assert!(
        last.starts_with(&format!(r#"{{"format":1,"id":{},"line":{COUNT}"#, COUNT - 1)),
        "{last}"
    );
    if let Some(peak) = peak {
        assert!(peak < MILLION_PEAK_KIB, "the peak was {peak} KiB");
    }
    assert!(elapsed < Duration::from_secs(300), "it took {elapsed:?}");
}

#[test]
fn run_help_prints_the_help_and_exits_0() {
    let help = crate::support::run(&["help"], b"");
    assert_eq!(help.status.code(), Some(0));
    for flag in ["--help", "-h"] {
        let run = crate::support::run(&["run", flag], b"");
        assert_eq!(
            run.status.code(),
            Some(0),
            "run {flag}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(run.stdout, help.stdout, "run {flag} prints the help");
        assert!(
            run.stderr.is_empty(),
            "run {flag}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
}
