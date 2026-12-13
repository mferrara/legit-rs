//! The batch command: order and concurrency, resuming, and inputs no caller should send.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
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
        // The output holds failures, kept or redone, so every resume exits 1, even with nothing
        // left to do...
        assert_eq!(
            code,
            Some(1),
            "resuming after {cut} bytes: {}",
            String::from_utf8_lossy(&resumed.stderr)
        );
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

/// Text requests with these ids and definitions, one a line.
fn text_requests(ids: &[&str], definitions: &Value) -> String {
    ids.iter()
        .map(|id| {
            json!({"id": id, "text": format!("the text of {id}"), "options": {"format": 1, "definitions": definitions}})
                .to_string()
                + "\n"
        })
        .collect()
}

#[test]
fn an_output_of_another_program_or_format_is_not_resumed_and_kept() {
    let scratch = Scratch::new("not-ours");
    let output = scratch.path("results.jsonl");
    let path = output.to_str().expect("a UTF-8 path");
    let definitions = json!([{"id": "simhash-v1", "tokens": "words"}]);
    let requests = text_requests(&["a", "b", "c"], &definitions);
    let made = support::run(&["run", "--output", path], requests.as_bytes());
    assert_eq!(made.status.code(), Some(0));
    let ours = std::fs::read_to_string(&output).expect("read");
    let first = ours.lines().next().expect("a line").to_owned();
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut line: Value = serde_json::from_str(&first).expect("JSON");
        change(&mut line);
        line.to_string()
    };
    let cases = [
        (
            changed(&|line| line["format"] = json!(2)),
            "another format, and this runner writes format `1`",
        ),
        (
            changed(&|line| line["runner"]["name"] = json!("another-runner")),
            "written by another program, not `legit-hasher`",
        ),
        (changed(&|line| line["extra"] = json!(1)), "isn't a result line"),
        (
            changed(&|line| line["hashes"][0]["extra"] = json!(1)),
            "isn't a result line",
        ),
        (
            changed(&|line| {
                line.as_object_mut().expect("an object").remove("hashes");
            }),
            "neither a success",
        ),
        (
            changed(&|line| line["hashes"][0].as_object_mut().expect("an object").clear()),
            "isn't a result line",
        ),
        (
            changed(&|line| {
                line["hashes"][0].as_object_mut().expect("an object").remove("value");
            }),
            "neither a `value` nor",
        ),
    ];
    for (line, expected) in cases {
        // The foreign line second, so the line number is checked too...
        let content = format!("{first}\n{line}\n");
        std::fs::write(&output, &content).expect("written");
        for retry in [false, true] {
            let mut args = vec!["run", "--resume", "--output", path];
            if retry {
                args.push("--retry-failed");
            }
            let run = support::run(&args, requests.as_bytes());
            let stderr = String::from_utf8_lossy(&run.stderr);
            assert_eq!(run.status.code(), Some(2), "{line}: {stderr}");
            assert!(stderr.contains("line 2 of"), "{line}: {stderr}");
            assert!(stderr.contains(expected), "{line}: {stderr}");
            assert_eq!(
                std::fs::read_to_string(&output).expect("read"),
                content,
                "nothing is written"
            );
            assert_eq!(
                std::fs::read_dir(scratch.path("")).expect("listed").count(),
                1,
                "no temporary file is left"
            );
        }
    }
}

#[test]
fn a_resumed_success_must_answer_the_definitions_asked_now() {
    let scratch = Scratch::new("other-definitions");
    let output = scratch.path("results.jsonl");
    let path = output.to_str().expect("a UTF-8 path");
    let ids = ["a", "b", "c", "d"];
    let made_with = json!([{"id": "minhash-v1", "shingle": 3, "band_keys": 16}, {"id": "simhash-v1", "tokens": "words"}, {"id": "pdq-v1"}]);
    let made = support::run(
        &["run", "--output", path],
        text_requests(&ids[..2], &made_with).as_bytes(),
    );
    assert_eq!(made.status.code(), Some(1), "pdq-v1 on text is a definition error");
    let content = std::fs::read(&output).expect("read");
    // The same definitions resume, the error entry compared by its id alone...
    let same = support::run(
        &["run", "--resume", "--output", path],
        text_requests(&ids, &made_with).as_bytes(),
    );
    assert_eq!(same.status.code(), Some(1), "{}", String::from_utf8_lossy(&same.stderr));
    assert_eq!(json_lines(&std::fs::read(&output).expect("read")).len(), 4);
    let asked = [
        json!([{"id": "minhash-v1", "shingle": 4, "band_keys": 16}, {"id": "simhash-v1", "tokens": "words"}, {"id": "pdq-v1"}]),
        json!([{"id": "minhash-v1", "shingle": 3, "band_keys": 8}, {"id": "simhash-v1", "tokens": "words"}, {"id": "pdq-v1"}]),
        json!([{"id": "minhash-v1", "shingle": 3}, {"id": "simhash-v1", "tokens": "words"}, {"id": "pdq-v1"}]),
        json!([{"id": "minhash-v1", "tokens": "words", "band_keys": 16}, {"id": "simhash-v1", "tokens": "words"}, {"id": "pdq-v1"}]),
        json!([{"id": "minhash-v1", "shingle": 3, "band_keys": 16}, {"id": "simhash-v1", "shingle": 2}, {"id": "pdq-v1"}]),
        json!([{"id": "minhash-v1", "shingle": 3, "band_keys": 16}, {"id": "simhash-v1", "tokens": "words"}]),
        json!([{"id": "minhash-v1", "shingle": 3, "band_keys": 16}, {"id": "simhash-v1", "tokens": "words"}, {"id": "perceptual-v1"}]),
        json!([{"id": "simhash-v1", "tokens": "words"}, {"id": "minhash-v1", "shingle": 3, "band_keys": 16}, {"id": "pdq-v1"}]),
        json!([{"id": "minhash-v1", "shingle": 3, "band_keys": 15}, {"id": "simhash-v1", "tokens": "words"}, {"id": "pdq-v1"}]),
    ];
    for definitions in asked {
        std::fs::write(&output, &content).expect("written");
        // The changed request comes second: the first is kept as it was...
        let requests = text_requests(&["c"], &made_with) + &text_requests(&["a"], &definitions);
        let run = support::run(
            &["run", "--resume", "--jobs", "1", "--output", path],
            requests.as_bytes(),
        );
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(2), "{definitions}: {stderr}");
        assert!(
            stderr.contains("line 1 of")
                && stderr.contains("doesn't answer what is asked now")
                && stderr.contains("line 2 of the input"),
            "{definitions}: {stderr}"
        );
        let written = json_lines(&std::fs::read(&output).expect("read"));
        assert_eq!(
            written.len(),
            3,
            "{definitions}: the result before the mismatch stands, none after"
        );
        assert_eq!(written[2]["id"], "c");
    }
    // A request that can't be read now, where the output holds a success for its id...
    std::fs::write(&output, &content).expect("written");
    let unreadable = json!({"id": "b", "text": "x", "options": {"format": 1}}).to_string() + "\n";
    let run = support::run(&["run", "--resume", "--output", path], unreadable.as_bytes());
    assert_eq!(run.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&run.stderr).contains("can't be read now"));
    assert_eq!(std::fs::read(&output).expect("read"), content);
}

/// A mismatch after `--retry-failed` names the line of the output as it is then, the rewritten
/// file's, not the line it was read from before the failures above it were removed.
#[test]
fn a_resume_mismatch_after_a_retry_names_the_rewritten_line() {
    let scratch = Scratch::new("mismatch-after-retry");
    let output = scratch.path("results.jsonl");
    let path = output.to_str().expect("a UTF-8 path");
    let words = json!([{"id": "simhash-v1", "tokens": "words"}]);
    // Two failures, `pdq-v1` on text, before the success of `s`...
    let made = support::run(
        &["run", "--jobs", "1", "--output", path],
        (text_requests(&["f1", "f2"], &json!([{"id": "pdq-v1"}])) + &text_requests(&["s"], &words)).as_bytes(),
    );
    assert_eq!(made.status.code(), Some(1), "{}", String::from_utf8_lossy(&made.stderr));
    let before = json_lines(&std::fs::read(&output).expect("read"));
    assert_eq!(before[2]["id"], "s", "the success is the third line before the retry");
    let run = support::run(
        &["run", "--resume", "--retry-failed", "--jobs", "1", "--output", path],
        text_requests(&["s"], &json!([{"id": "simhash-v1", "shingle": 3}])).as_bytes(),
    );
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert_eq!(run.status.code(), Some(2), "{stderr}");
    assert!(
        stderr.contains("line 1 of") && stderr.contains("doesn't answer what is asked now"),
        "{stderr}"
    );
    let after = json_lines(&std::fs::read(&output).expect("read"));
    assert_eq!(after.len(), 1, "the failures were removed, and nothing appended");
    assert_eq!(after[0]["id"], "s", "line 1 of the output is the success named");
}

#[test]
fn a_resume_mismatch_ends_the_run_while_its_input_stays_open() {
    let scratch = Scratch::new("mismatch-open-input");
    let output = scratch.path("results.jsonl");
    let path = output.to_str().expect("a UTF-8 path");
    let made_with = json!([{"id": "simhash-v1", "tokens": "words"}]);
    let made = support::run(&["run", "--output", path], text_requests(&["a"], &made_with).as_bytes());
    assert_eq!(made.status.code(), Some(0));
    let mut child = hasher()
        .args(["run", "--resume", "--output", path])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    // The same id with other definitions, and then nothing more, the input left open...
    let other = json!([{"id": "simhash-v1", "shingle": 3}]);
    stdin
        .write_all(text_requests(&["a"], &other).as_bytes())
        .expect("the request is written");
    stdin.flush().expect("flushed");
    let (status, stderr) = exit_within(&mut child, Duration::from_secs(30));
    drop(stdin);
    assert_eq!(status, Some(2), "{stderr}");
    assert!(stderr.contains("doesn't answer what is asked now"), "{stderr}");
    assert_eq!(
        json_lines(&std::fs::read(&output).expect("read")).len(),
        1,
        "nothing was appended"
    );
}

/// The exit status of `child` once it exits, within `limit`, and its standard error; killed and
/// `None` when it doesn't.
fn exit_within(child: &mut std::process::Child, limit: Duration) -> (Option<i32>, String) {
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().expect("waited") {
            break status.code();
        }
        if started.elapsed() > limit {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = std::io::Read::read_to_string(&mut pipe, &mut stderr);
    }
    (status, stderr)
}

/// A named pipe at `path`, which a request can name as its `path`: the runner's read of it waits
/// until the test writes to it and closes it.
#[cfg(unix)]
fn fifo(path: &Path) {
    let made = std::process::Command::new("mkfifo")
        .arg(path)
        .status()
        .expect("mkfifo runs");
    assert!(made.success(), "mkfifo {}", path.display());
}

/// Open the named pipe at `path` for writing, which waits until a reader opens it, within `limit`.
#[cfg(unix)]
fn open_fifo_within(path: &Path, limit: Duration) -> std::fs::File {
    let (sender, opened) = mpsc::channel();
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        let _ = sender.send(std::fs::OpenOptions::new().write(true).open(&path));
    });
    opened
        .recv_timeout(limit)
        .expect("a reader opened the pipe in time")
        .expect("the pipe opens")
}

/// A success written in the same turn as the mismatch that ends the run, with the input open: it
/// is on the output when the program exits. The order is made, not timed: request `b` reads a
/// named pipe the test holds shut, so one job waits in it; the other job takes `a`, the mismatch,
/// and then `c`, which reads a second pipe, so the test knows `a` is done once `c` opens it. Only
/// then is `b` let through: its success comes after the mismatch, which waits for it in order.
///
/// What it catches: a program that ends without writing `b`, or without flushing it, or that writes
/// anything after the mismatch, every time, as the order is made by the pipes. What it can't: a
/// program that calls its notification before the flush but happens to flush before the process
/// ends, since the exit races the flush; the unit test
/// `run::tests::a_success_before_a_resume_mismatch_is_flushed_before_stopping_is_called` checks
/// that order deterministically, with a writer that records it through `run_notifying`.
#[cfg(unix)]
#[test]
fn a_success_written_just_before_a_resume_mismatch_is_on_the_output() {
    let scratch = Scratch::new("mismatch-after-success");
    let output = scratch.path("results.jsonl");
    let path = output.to_str().expect("a UTF-8 path");
    let made_with = json!([{"id": "simhash-v1", "tokens": "words"}]);
    let made = support::run(&["run", "--output", path], text_requests(&["a"], &made_with).as_bytes());
    assert_eq!(made.status.code(), Some(0));
    let (slow, gate) = (scratch.path("slow.png"), scratch.path("gate.png"));
    fifo(&slow);
    fifo(&gate);
    let mut child = hasher()
        .args(["run", "--resume", "--jobs", "2", "--output", path])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let image = |id: &str, file: &Path| {
        json!({"id": id, "path": file.to_str().expect("a UTF-8 path"), "options": {"format": 1, "definitions": [{"id": "pdq-v1"}]}})
            .to_string()
            + "\n"
    };
    let other = json!([{"id": "simhash-v1", "shingle": 3}]);
    let requests = image("b", &slow) + &text_requests(&["a"], &other) + &image("c", &gate);
    stdin.write_all(requests.as_bytes()).expect("the requests are written");
    stdin.flush().expect("flushed");
    // `c` has begun, so `a` is done and its mismatch waits for `b`...
    let gate_writer = open_fifo_within(&gate, Duration::from_secs(30));
    let mut slow_writer = open_fifo_within(&slow, Duration::from_secs(30));
    slow_writer
        .write_all(&std::fs::read(fixtures().join("files/grey.png")).expect("a PNG"))
        .expect("the image is written");
    drop(slow_writer);
    let (status, stderr) = exit_within(&mut child, Duration::from_secs(30));
    drop(stdin);
    drop(gate_writer);
    assert_eq!(status, Some(2), "{stderr}");
    assert!(stderr.contains("doesn't answer what is asked now"), "{stderr}");
    let written = json_lines(&std::fs::read(&output).expect("read"));
    let ids: Vec<&Value> = written.iter().map(|line| &line["id"]).collect();
    assert_eq!(
        ids,
        [&json!("a"), &json!("b")],
        "b's success is kept, and nothing after the mismatch"
    );
    assert_eq!(written[1]["status"], "success", "{}", written[1]);
}

#[test]
fn a_retry_refuses_a_temporary_file_of_another_and_leaves_none() {
    let scratch = Scratch::new("retry-temporary");
    let output = scratch.path("results.jsonl");
    let path = output.to_str().expect("a UTF-8 path");
    let definitions = json!([{"id": "simhash-v1", "tokens": "words"}, {"id": "pdq-v1"}]);
    let requests = text_requests(&["a", "b"], &definitions);
    let made = support::run(&["run", "--output", path], requests.as_bytes());
    assert_eq!(made.status.code(), Some(1));
    let content = std::fs::read(&output).expect("read");
    for name in ["results.jsonl.resume-tmp", "results.jsonl.resume-tmp.4242"] {
        let other = scratch.path(name);
        std::fs::write(&other, b"another retry's\n").expect("written");
        let run = support::run(
            &["run", "--resume", "--retry-failed", "--output", path],
            requests.as_bytes(),
        );
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains("named for it plus `.resume-tmp`") && stderr.contains("delete it"),
            "{stderr}"
        );
        assert_eq!(
            std::fs::read(&other).expect("read"),
            b"another retry's\n",
            "never truncated"
        );
        assert_eq!(std::fs::read(&output).expect("read"), content);
        std::fs::remove_file(&other).expect("removed");
    }
    // Names that only look alike are another output's...
    std::fs::write(scratch.path("results.jsonl.resume-tmp.x"), b"").expect("written");
    std::fs::write(scratch.path("other.jsonl.resume-tmp.1"), b"").expect("written");
    let run = support::run(
        &["run", "--resume", "--retry-failed", "--output", path],
        requests.as_bytes(),
    );
    assert_eq!(run.status.code(), Some(1), "{}", String::from_utf8_lossy(&run.stderr));
    let mut names: Vec<String> = std::fs::read_dir(scratch.path(""))
        .expect("listed")
        .map(|entry| entry.expect("an entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "other.jsonl.resume-tmp.1",
            "results.jsonl",
            "results.jsonl.resume-tmp.x"
        ]
    );
    assert_eq!(
        sorted_lines(&std::fs::read(&output).expect("read")),
        sorted_lines(&content)
    );
}

/// The output is a pipe whose reading end only a shell's own processes ever hold: the shell starts
/// the runner and a reader, and nothing else, so no other test's child can inherit that end and
/// keep it open. The reader closes it, after reading one result line or none, and says so; only
/// then is the next request sent, so its write fails, with no sleep deciding the outcome.
#[cfg(unix)]
#[test]
fn a_failed_output_ends_the_run_while_its_input_stays_open() {
    // The first write failing, and a write that succeeds before a later one fails...
    for written_first in [false, true] {
        let reads = if written_first { "head -n 1; " } else { "" };
        let script =
            format!(r#"{{ "$0" run --jobs 2; echo "status $?" >&2; }} | {{ {reads}exec 0<&-; echo closed; }}"#);
        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .arg(env!("CARGO_BIN_EXE_legit-hasher"))
            .current_dir(fixtures())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the shell starts");
        let mut stdin = child.stdin.take().expect("stdin is piped");
        let mut stdout = BufReader::new(child.stdout.take().expect("stdout is piped"));
        let mut send = |id: &str| {
            stdin
                .write_all((simhash_request(id, "one two") + "\n").as_bytes())
                .expect("the request is written");
            stdin.flush().expect("flushed");
        };
        let mut line = String::new();
        if written_first {
            send("first");
            // Its result was read whole, so that write succeeded...
            stdout.read_line(&mut line).expect("the first result");
            assert!(line.contains(r#""id":"first""#), "{line}");
            line.clear();
        }
        // ...and the reading end is closed now, so the next write fails while the input stays
        // open. One request only: another would end the program's wait on its input.
        stdout.read_line(&mut line).expect("the reader's word");
        assert_eq!(line, "closed\n", "written first {written_first}");
        send("second");
        let (status, stderr) = exit_within(&mut child, Duration::from_secs(30));
        drop(send);
        drop(stdin);
        assert!(
            status.is_some(),
            "written first {written_first}: the run waited on its open input after its output failed"
        );
        assert!(stderr.contains("status 2"), "written first {written_first}: {stderr}");
        assert!(
            stderr.contains("couldn't write the output"),
            "written first {written_first}: {stderr}"
        );
    }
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

/// Every switch of every command, written with a value: a usage error naming the switch, never the
/// switch turned on whatever the value says (`--allow-http=false` once allowed plain HTTP).
#[test]
fn a_switch_given_a_value_is_refused() {
    let switches: [(&str, &[&str]); 4] = [
        (
            "run",
            &["--unordered", "--timings", "--resume", "--retry-failed", "--help"],
        ),
        ("serve", &["--no-fast", "--allow-http", "--timings", "--help"]),
        ("info", &["--help"]),
        ("distance", &["--help"]),
    ];
    let scratch = Scratch::new("switches");
    let output = scratch.path("results.jsonl");
    let output = output.to_str().expect("a UTF-8 path");
    for (command, flags) in switches {
        for flag in flags {
            for value in ["true", "false", ""] {
                let written = format!("{flag}={value}");
                // Every other setting the command needs is given, so only the switch is wrong...
                let args: Vec<&str> = match command {
                    "run" => vec![command, &written, "--resume", "--output", output],
                    "serve" => vec![command, &written, "--redis", "redis://127.0.0.1:1"],
                    _ => vec![command, &written],
                };
                let run = support::run(&args, &requests());
                assert_eq!(run.status.code(), Some(2), "{args:?}");
                assert!(run.stdout.is_empty(), "{args:?}");
                let stderr = String::from_utf8_lossy(&run.stderr);
                assert!(
                    stderr.contains(&format!("`{flag}` is a switch and takes no value")),
                    "{args:?}: {stderr}"
                );
                assert!(!Path::new(output).exists(), "{args:?}: nothing ran");
            }
        }
    }
    // Written alone, each is still a switch...
    let run = support::run(
        &["run", "--timings", "--unordered", "--jobs", "1"],
        (simhash_request(1, "a b") + "\n").as_bytes(),
    );
    assert_eq!(run.status.code(), Some(0), "{}", String::from_utf8_lossy(&run.stderr));
    assert!(json_lines(&run.stdout)[0]["timings"]["total_us"].is_u64());
}

/// Every flag that takes a value, of every command, followed by a switch: the switch is never taken
/// for the value (`serve --consumer --allow-http` named the consumer `--allow-http`), and the same
/// value written after `=` is.
#[test]
fn a_flag_that_takes_a_value_refuses_another_flag_for_it() {
    let valued: [(&str, &str, &[&str]); 4] = [
        (
            "run",
            "--resume",
            &[
                "--input",
                "--output",
                "--jobs",
                "--progress",
                "--max-line-bytes",
                "--max-pixels",
                "--max-text-bytes",
            ],
        ),
        (
            "info",
            "--help",
            &["--max-line-bytes", "--max-pixels", "--max-text-bytes", "--user-agent"],
        ),
        ("distance", "--help", &["--input", "--output", "--max-line-bytes"]),
        (
            "serve",
            "--allow-http",
            &[
                "--redis",
                "--key-prefix",
                "--kind",
                "--consumer",
                "--jobs",
                "--fast-jobs",
                "--allow-host",
                "--allow-hosts-file",
                "--allow-range",
                "--max-fetch-bytes",
                "--connect-timeout",
                "--fetch-timeout",
                "--max-redirects",
                "--connect-retries",
                "--idle-timeout",
                "--user-agent",
                "--shutdown-grace",
                "--heartbeat",
                "--stats-file",
                "--events-file",
                "--events-interval",
                "--events-socket",
                "--events-max",
                "--max-pixels",
                "--max-text-bytes",
            ],
        ),
    ];
    for (command, switch, flags) in valued {
        for flag in flags {
            let args = [command, flag, switch];
            let run = support::run(&args, b"");
            let stderr = String::from_utf8_lossy(&run.stderr);
            assert_eq!(run.status.code(), Some(2), "{args:?}: {stderr}");
            assert!(run.stdout.is_empty(), "{args:?}");
            assert!(
                stderr.contains(&format!(
                    "`{flag}` needs a value, and the argument after it is another flag"
                )),
                "{args:?}: {stderr}"
            );
            assert!(
                !fixtures().join(switch).exists(),
                "{args:?}: no file named for the switch"
            );
        }
    }
    // Written after `=`, a value that begins with `--` is taken...
    let info = support::run(&["info", "--user-agent=--agent/1"], b"");
    assert_eq!(info.status.code(), Some(0), "{}", String::from_utf8_lossy(&info.stderr));
    let info: Value = serde_json::from_slice(&info.stdout).expect("JSON");
    assert_eq!(info["serve"]["user_agent"], "--agent/1");
    let run = support::run(&["run", "--input=--no-such-file"], b"");
    assert_eq!(run.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("couldn't open the `--input` file"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

/// The flags each command takes, as the parsers read them.
#[path = "../src/flags.rs"]
mod flags;

/// A value no flag takes, which holds a password, a host and a port: not a URL (two ports), not a
/// user agent (a tab), not a number, a kind or a range, and as a path, one in a directory that
/// doesn't exist.
const SENTINEL: &str = "redis://:s3cr3t-pw@sentinel-host.example.com:47213:x\t";

/// The parts of [`SENTINEL`] none of which an error may show.
const SECRETS: [&str; 3] = ["s3cr3t-pw", "sentinel-host.example.com", "47213"];

/// Run `args` with nothing on the input and no Redis URL in the environment, and check that it exits
/// `2` before any work, with none of the sentinel's parts on standard error.
fn assert_refused_unechoed(args: &[&str]) {
    let output = hasher()
        .args(args)
        .env_remove("LEGIT_HASHER_REDIS_URL")
        .stdin(Stdio::null())
        .output()
        .expect("the binary runs");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "{args:?}: {stderr}");
    assert!(output.stdout.is_empty(), "{args:?}: nothing ran");
    for secret in SECRETS {
        assert!(!stderr.contains(secret), "{args:?} shows `{secret}`: {stderr}");
    }
}

/// Every flag the sentinel can be given to, in the three ways it can be: as the next argument, after
/// `=`, and as a stray argument before the flag.
fn assert_no_flag_echoes(command: &str, flags: &[&str]) {
    for flag in flags {
        let inline = format!("{flag}={SENTINEL}");
        assert_refused_unechoed(&[command, flag, SENTINEL]);
        assert_refused_unechoed(&[command, &inline]);
        assert_refused_unechoed(&[command, SENTINEL, flag]);
    }
    assert_refused_unechoed(&[command, SENTINEL]);
}

/// `run`, `distance` and `info`: no error made while the command line, and what its flags name, are
/// read quotes a value, whatever flag it's given to, or none.
#[test]
fn the_command_parser_never_echoes_a_value() {
    assert_refused_unechoed(&[SENTINEL]);
    assert_no_flag_echoes("run", flags::RUN);
    assert_no_flag_echoes("distance", flags::DISTANCE);
    assert_no_flag_echoes("info", flags::INFO);
    // An output that can't be resumed is named by its flag, not its path...
    let scratch = Scratch::new("resume-unechoed");
    let output = scratch.path("s3cr3t-pw@sentinel-host.example.com:47213.jsonl");
    std::fs::write(&output, b"{\"something\":\"else\"}\n").expect("written");
    let path = output.to_str().expect("a UTF-8 path");
    for retry in [false, true] {
        let mut args = vec!["run", "--resume", "--output", path];
        if retry {
            args.push("--retry-failed");
        }
        assert_refused_unechoed(&args);
    }
    let mut temporary = output.clone().into_os_string();
    temporary.push(".resume-tmp.4242");
    std::fs::write(&temporary, b"").expect("written");
    assert_refused_unechoed(&["run", "--resume", "--retry-failed", "--output", path]);
    // ...and nothing the output holds is quoted: one case for each reason a line is refused, every
    // string the line carries the sentinel, the refused line second, so its line is named...
    let made = support::run(
        &["run"],
        text_requests(&["ok"], &json!([{"id": "simhash-v1", "tokens": "words"}])).as_bytes(),
    );
    let good = String::from_utf8(made.stdout).expect("UTF-8");
    let good: Value = serde_json::from_str(good.trim_end()).expect("a result line");
    let changed = |change: &dyn Fn(&mut Value)| {
        let mut line = good.clone();
        line["id"] = json!(SENTINEL);
        change(&mut line);
        line.to_string()
    };
    let cases = [
        // An unknown field, its name and value the sentinel: not a result line.
        changed(&|line| line[SENTINEL] = json!(SENTINEL)),
        // Another format, and another program's name.
        changed(&|line| {
            line["format"] = json!(2);
            line["runner"]["name"] = json!(SENTINEL);
        }),
        changed(&|line| line["runner"]["name"] = json!(SENTINEL)),
        // An unknown field in a hash entry.
        changed(&|line| line["hashes"][0][SENTINEL] = json!(SENTINEL)),
        // A success without its `hashes`, carrying an error's fields; and a status of neither kind.
        changed(&|line| {
            line.as_object_mut().expect("an object").remove("hashes");
            line["error_type"] = json!(SENTINEL);
            line["error"] = json!(SENTINEL);
        }),
        changed(&|line| line["status"] = json!(SENTINEL)),
        // A definition id with parameters this runner never writes, and one with neither a value
        // nor an error.
        changed(&|line| {
            line["hashes"][0]["id"] = json!(SENTINEL);
            line["hashes"][0]["shingle"] = json!(3);
        }),
        changed(&|line| {
            line["hashes"][0]["id"] = json!(SENTINEL);
            line["hashes"][0].as_object_mut().expect("an object").remove("value");
        }),
        // A line longer than the limit allows.
        changed(&|line| line["id"] = json!(format!("{SENTINEL}{}", "x".repeat(1 << 20)))),
    ];
    let refused = scratch.path("refused.jsonl");
    let refused_path = refused.to_str().expect("a UTF-8 path");
    for (case, line) in cases.iter().enumerate() {
        std::fs::write(&refused, format!("{good}\n{line}\n")).expect("written");
        for retry in [false, true] {
            let mut args = vec!["run", "--resume", "--max-line-bytes", "1", "--output", refused_path];
            if retry {
                args.push("--retry-failed");
            }
            assert_refused_unechoed(&args);
            let run = support::run(&args, b"");
            let stderr = String::from_utf8_lossy(&run.stderr);
            assert!(
                stderr.contains("line 2 of the `--output` file"),
                "case {case}: {stderr}"
            );
        }
    }
    // A temporary file another retry left, its process id the sentinel's port.
    std::fs::write(&refused, format!("{good}\n")).expect("written");
    let mut temporary = refused.clone().into_os_string();
    temporary.push(".resume-tmp.47213");
    std::fs::write(&temporary, b"").expect("written");
    assert_refused_unechoed(&["run", "--resume", "--retry-failed", "--output", refused_path]);
    // ...and a stray argument by its position.
    let run = support::run(&["run", "--jobs", "2", SENTINEL], b"");
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("argument 3 after the command"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
}

/// `serve`: as for the other commands, every flag, and an entry of a hosts file by its position.
#[test]
fn the_serve_parser_never_echoes_a_value() {
    assert_no_flag_echoes("serve", flags::SERVE);
    let scratch = Scratch::new("hosts-unechoed");
    let hosts = scratch.path("hosts");
    std::fs::write(&hosts, format!("# allowed\nimages.example.com\n\n{SENTINEL}\n")).expect("written");
    let hosts = hosts.to_str().expect("a UTF-8 path");
    assert_refused_unechoed(&["serve", "--allow-hosts-file", hosts]);
    let run = support::run(&["serve", "--allow-hosts-file", hosts], b"");
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("line 4 of the file given to `--allow-hosts-file` number 1"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let run = support::run(
        &[
            "serve",
            "--allow-range",
            "10.0.0.0/8",
            "--allow-range",
            "cache-7.example.com",
        ],
        b"",
    );
    let stderr = String::from_utf8_lossy(&run.stderr);
    assert!(
        stderr.contains("`--allow-range` number 2 isn't valid") && !stderr.contains("cache-7"),
        "{stderr}"
    );
}

/// `--max-line-bytes` takes at most 1 GiB, so no sum made of it can overflow; at that bound a resumed
/// run reads its output as it is, and the library saturates past it.
#[test]
fn the_line_limit_is_bounded_and_its_arithmetic_saturates() {
    for (too_many, command) in [
        ("1073741825", "run"),
        ("18446744073709551615", "info"),
        ("1073741825", "distance"),
    ] {
        let run = support::run(&[command, "--max-line-bytes", too_many], b"");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert_eq!(run.status.code(), Some(2), "{stderr}");
        assert!(
            stderr.contains("`--max-line-bytes` takes a whole number from 1 to 1073741824"),
            "{stderr}"
        );
    }
    let scratch = Scratch::new("line-limit");
    let output = scratch.path("results.jsonl");
    let path = output.to_str().expect("a UTF-8 path");
    let words = json!([{"id": "simhash-v1", "tokens": "words"}]);
    let made = support::run(&["run", "--output", path], text_requests(&["a"], &words).as_bytes());
    assert_eq!(made.status.code(), Some(0));
    let resumed = support::run(
        &["run", "--resume", "--max-line-bytes", "1073741824", "--output", path],
        text_requests(&["a", "b"], &words).as_bytes(),
    );
    assert_eq!(
        resumed.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&resumed.stderr)
    );
    let written = std::fs::read(&output).expect("read");
    assert_eq!(json_lines(&written).len(), 2, "a is kept, never run again");
    assert_no_duplicates(&written);
    for retry in [false, true] {
        let finished = legit_hasher::Finished::load_with_limit(&output, retry, usize::MAX).expect("loaded");
        assert_eq!(finished.kept(), 2, "the largest limit reads every line");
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
