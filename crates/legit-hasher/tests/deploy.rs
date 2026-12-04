//! The `deploy/` examples: the systemd units checked flag by flag against the program's help and
//! against each other, the events drop-in against the unit it extends, and the README and every
//! example file checked to name nothing private or secret, and to name each other.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn crate_dir() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
}

fn program() -> &'static str {
    env!("CARGO_BIN_EXE_legit-hasher")
}

const EVENTS: &str = "--events-file /run/legit-hasher/events.json --events-socket /run/legit-hasher-events/events.sock";

// The units.

#[test]
fn every_unit_runs_the_program_with_flags_it_knows() {
    let help = Command::new(program())
        .args(["serve", "--help"])
        .output()
        .expect("the help");
    assert_eq!(help.status.code(), Some(0));
    let help = String::from_utf8(help.stdout).expect("UTF-8");
    let byte_flags = [
        "--max-result-bytes",
        "--max-options-bytes",
        "--max-log-bytes",
        "--max-fetch-bytes",
        "--max-text-bytes",
        "--max-pixels",
    ];
    let files = unit_files();
    assert_eq!(files.len(), 3, "{files:?}");
    let base = unit(&crate_dir().join("deploy/systemd/legit-hasher.service"));
    let mut commands = 0;
    for path in &files {
        let unit = unit(path);
        let name = path.file_name().expect("a name").to_string_lossy();
        // The drop-in takes the rest of its unit from the unit it extends.
        let settings = if name == "events.conf" { &base } else { &unit };
        for command in values(&unit, "ExecStart")
            .into_iter()
            .filter(|command| !command.is_empty())
        {
            commands += 1;
            assert!(
                command.starts_with("/usr/local/bin/legit-hasher serve "),
                "{name}: {command}"
            );
            let words: Vec<&str> = command.split_whitespace().collect();
            for (at, word) in words.iter().enumerate().filter(|(_, word)| word.starts_with("--")) {
                let flag = word.split('=').next().expect("a flag");
                assert!(names_flag(&help, flag), "{name}: `{flag}` is not a flag of serve");
                if byte_flags.contains(&flag) {
                    let value = word
                        .split_once('=')
                        .map_or_else(|| words.get(at + 1).copied().unwrap_or(""), |(_, value)| value);
                    assert!(
                        !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit()),
                        "{name}: {flag} {value} in plain digits"
                    );
                }
            }
            let stop: u64 = one(settings, "TimeoutStopSec").parse().expect("seconds");
            assert!(
                stop >= 30 + 10,
                "{name}: TimeoutStopSec covers the 30 s shutdown grace and a margin"
            );
            let runtime = format!("/run/{}/", one(settings, "RuntimeDirectory"));
            assert!(
                flag_value(command, "--stats-file")
                    .expect("a stats file")
                    .starts_with(&runtime),
                "{name}: the stats file"
            );
            if let Some(events) = flag_value(command, "--events-file") {
                assert!(
                    events.starts_with(&runtime),
                    "{name}: the events file shares the runtime directory"
                );
            }
        }
    }
    assert_eq!(commands, 3, "two units and the drop-in each run the worker");
}

#[test]
fn the_fixed_and_dynamic_user_units_differ_only_in_the_user() {
    let systemd = crate_dir().join("deploy/systemd");
    let fixed = unit(&systemd.join("legit-hasher.service"));
    let dynamic = unit(&systemd.join("legit-hasher.dynamic-user.service"));
    assert_eq!(values(&dynamic, "DynamicUser"), ["yes"]);
    assert!(values(&dynamic, "User").is_empty());
    assert_eq!(values(&fixed, "User"), ["legit-hasher"]);
    assert!(values(&fixed, "DynamicUser").is_empty());
    assert_eq!(one(&fixed, "ExecStart"), one(&dynamic, "ExecStart"), "the same command");
    let without = |unit: &[(String, String)]| -> Vec<(String, String)> {
        unit.iter()
            .filter(|(key, _)| !["User", "Group", "DynamicUser"].contains(&key.as_str()))
            .cloned()
            .collect()
    };
    assert_eq!(without(&fixed), without(&dynamic), "every other line is the same");
}

#[test]
fn the_events_drop_in_adds_exactly_the_events_flags_and_their_group() {
    let systemd = crate_dir().join("deploy/systemd");
    let base = one(&unit(&systemd.join("legit-hasher.service")), "ExecStart").to_owned();
    let drop_in = unit(&systemd.join("legit-hasher.service.d/events.conf"));
    assert_eq!(
        values(&drop_in, "ExecStart"),
        ["", format!("{base} {EVENTS}").as_str()],
        "a reset, then the unit's command plus the events flags"
    );
    let socket = flag_value(EVENTS, "--events-socket").expect("a socket");
    let directory = Path::new(socket)
        .parent()
        .and_then(Path::file_name)
        .expect("a directory")
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        values(&drop_in, "SupplementaryGroups"),
        [directory.as_str()],
        "the group the socket's directory is named for"
    );
    assert_eq!(directory, "legit-hasher-events");
}

/// The `key=value` lines of a unit file, comments and section headers left out.
fn unit(path: &Path) -> Vec<(String, String)> {
    fs::read_to_string(path)
        .expect("a unit file")
        .lines()
        .map(str::trim)
        .filter(|line| !(line.is_empty() || line.starts_with('#') || line.starts_with(';') || line.starts_with('[')))
        .map(|line| {
            let (key, value) = line.split_once('=').expect("a key=value line");
            (key.trim().to_owned(), value.trim().to_owned())
        })
        .collect()
}

fn values<'a>(unit: &'a [(String, String)], key: &str) -> Vec<&'a str> {
    unit.iter()
        .filter(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
        .collect()
}

fn one<'a>(unit: &'a [(String, String)], key: &str) -> &'a str {
    let found = values(unit, key);
    assert_eq!(found.len(), 1, "one {key}=");
    found[0]
}

/// The value after `flag` in `command`'s words.
fn flag_value<'a>(command: &'a str, flag: &str) -> Option<&'a str> {
    let words: Vec<&str> = command.split_whitespace().collect();
    words
        .iter()
        .position(|word| *word == flag)
        .and_then(|at| words.get(at + 1).copied())
}

/// Whether `help` holds `flag` as a whole flag, not inside a longer one.
fn names_flag(help: &str, flag: &str) -> bool {
    help.match_indices(flag).any(|(at, _)| {
        let whole = |c: Option<char>| c.is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '-'));
        whole(help[..at].chars().next_back()) && whole(help[at + flag.len()..].chars().next())
    })
}

fn unit_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut directories = vec![crate_dir().join("deploy/systemd")];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(&directory).expect("a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                directories.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

// What the README and the examples name.

/// Every file under `deploy/`.
fn deploy_files() -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut directories = vec![crate_dir().join("deploy")];
    while let Some(directory) = directories.pop() {
        for entry in fs::read_dir(&directory).expect("a directory") {
            let path = entry.expect("an entry").path();
            if path.is_dir() {
                directories.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// Whether `word` appears in `text` as a whole word, of letters, digits, `_` and `-`.
fn whole_word(text: &str, word: &str) -> bool {
    text.match_indices(word).any(|(at, _)| {
        let boundary = |c: Option<char>| c.is_none_or(|c| !(c.is_alphanumeric() || c == '_' || c == '-'));
        boundary(text[..at].chars().next_back()) && boundary(text[at + word.len()..].chars().next())
    })
}

/// Each dotted quad of `text` in a private range, unless written as the range's own block.
fn private_addresses(text: &str) -> Vec<String> {
    let blocks = [
        [["10", "0", "0", "0"].join("."), "/8".to_owned()].concat(),
        [["172", "16", "0", "0"].join("."), "/12".to_owned()].concat(),
        [["192", "168", "0", "0"].join("."), "/16".to_owned()].concat(),
        [["100", "64", "0", "0"].join("."), "/10".to_owned()].concat(),
    ];
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if !bytes[at].is_ascii_digit() || (at > 0 && (bytes[at - 1].is_ascii_digit() || bytes[at - 1] == b'.')) {
            at += 1;
            continue;
        }
        let end = at
            + bytes[at..]
                .iter()
                .take_while(|b| b.is_ascii_digit() || **b == b'.')
                .count();
        let run = text[at..end].trim_end_matches('.');
        let octets: Vec<u32> = run.split('.').map_while(|octet| octet.parse().ok()).collect();
        if run.split('.').count() == 4 && octets.len() == 4 && octets.iter().all(|octet| *octet <= 255) {
            let [a, b, ..] = [octets[0], octets[1], octets[2], octets[3]];
            let private = a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 100 && (64..=127).contains(&b));
            if private && !blocks.iter().any(|block| text[at..].starts_with(block.as_str())) {
                found.push(run.to_owned());
            }
        }
        at = end.max(at + 1);
    }
    found
}

/// What a file the package ships must not hold.
fn leaks(text: &str, in_deploy: bool) -> Vec<String> {
    let mut found: Vec<String> = private_addresses(text)
        .into_iter()
        .map(|address| format!("the address {address}"))
        .collect();
    let lower = text.to_lowercase();
    if lower.contains(&[".ts", ".net"].concat()) {
        found.push("a tailnet name".to_owned());
    }
    for home in [["/Us", "ers/"].concat(), ["/ho", "me/"].concat()] {
        if text
            .match_indices(&home)
            .any(|(at, _)| text[at + home.len()..].starts_with(|c: char| c.is_ascii_alphanumeric()))
        {
            found.push(format!("a path under {home}"));
        }
    }
    let body = ["AA", "AA"].concat();
    for prefix in [
        ["ssh-", "ed25519"].concat(),
        ["ssh-", "rsa"].concat(),
        ["ecdsa-", "sha2"].concat(),
    ] {
        for (at, _) in text.match_indices(&prefix) {
            let rest = &text[at + prefix.len()..];
            let key = rest
                .split_whitespace()
                .find(|word| !word.starts_with('-') || word.len() > 30)
                .unwrap_or("");
            if key.starts_with(&body)
                || rest
                    .split_whitespace()
                    .next()
                    .is_some_and(|word| word.starts_with(&body))
            {
                found.push(format!("a {prefix} key"));
            }
        }
    }
    let fingerprint = ["SHA", "256:"].concat();
    for (at, _) in text.match_indices(&fingerprint) {
        let run = text[at + fingerprint.len()..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || b"+/=".contains(b))
            .count();
        if run >= 20 {
            found.push("a key fingerprint".to_owned());
        }
    }
    for (at, _) in text.match_indices('@') {
        let local = text[..at]
            .chars()
            .rev()
            .take_while(|c| c.is_ascii_alphanumeric() || "._%+-".contains(*c))
            .count();
        let domain: String = text[at + 1..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || ".-".contains(*c))
            .collect();
        let domain = domain.trim_end_matches(['.', '-']).to_lowercase();
        let tld = domain.rsplit('.').next().unwrap_or("");
        let address =
            local > 0 && domain.contains('.') && tld.len() >= 2 && tld.chars().all(|c| c.is_ascii_alphabetic());
        if address && domain != "example.com" && !domain.ends_with(".example.com") {
            found.push(format!("an e-mail address at {domain}"));
        }
    }
    for word in [
        ["med", "ia"].concat(),
        ["ban", "ned"].concat(),
        ["known", "-bad"].concat(),
    ] {
        if whole_word(&lower, &word) {
            found.push(format!("the word {word}"));
        }
    }
    for word in [["TO", "DO"].concat(), ["FIX", "ME"].concat()] {
        if whole_word(text, &word) {
            found.push(format!("a {word} marker"));
        }
    }
    if in_deploy {
        let mut run = 0;
        for byte in text.bytes() {
            run = if byte.is_ascii_hexdigit() { run + 1 } else { 0 };
            if run == 32 {
                found.push("32 or more hexadecimal digits in a row".to_owned());
            }
        }
    }
    found
}

#[test]
fn the_leak_check_finds_what_it_looks_for() {
    let address = ["192", "168", "1", "20"].join(".");
    assert_eq!(
        leaks(&format!("bind {address}"), false),
        [format!("the address {address}")]
    );
    let block = [["10", "0", "0", "0"].join("."), "/8".to_owned()].concat();
    assert!(leaks(&format!("refuses {block}, and 192.0.2.10 and 1.10.0.1.2"), false).is_empty());
    assert_eq!(
        leaks(
            &format!("ssh-ed25519 {}C3NzaC1lZDI1NTE5 someone", ["AA", "AA"].concat()),
            false
        )
        .len(),
        1
    );
    assert!(
        leaks(
            "ssh-ed25519 REPLACE_WITH_THE_EXPORTER_PUBLIC_KEY images-pdq-exporter",
            false
        )
        .is_empty()
    );
    assert_eq!(
        leaks(
            &format!("{}ABCDEFGHIJKLMNOPQRSTUVWXYZ012", ["SHA", "256:"].concat()),
            false
        )
        .len(),
        1
    );
    assert_eq!(leaks(&["someone@", "mail.test.org"].concat(), false).len(), 1);
    assert!(leaks("someone@images.example.com and redis://:x@127.0.0.1:6390", false).is_empty());
    assert_eq!(leaks(&["/ho", "me/someone/x"].concat(), false).len(), 1);
    assert_eq!(leaks(&["the ", "med", "ia server"].concat(), false).len(), 1);
    assert!(leaks("the median", false).is_empty());
    let hex = "0123456789abcdef".repeat(2);
    assert_eq!(leaks(&hex, true).len(), 1);
    assert!(leaks(&hex, false).is_empty());
}

#[test]
fn the_readme_and_the_examples_name_nothing_private_or_secret() {
    let readme = fs::read_to_string(crate_dir().join("README.md")).expect("the README");
    assert_eq!(leaks(&readme, false), Vec::<String>::new(), "README.md");
    let files = deploy_files();
    assert_eq!(files.len(), 8, "{files:?}");
    for path in files {
        let text = fs::read_to_string(&path).expect("a UTF-8 file");
        assert_eq!(leaks(&text, true), Vec::<String>::new(), "{}", path.display());
        let first = text.lines().nth(usize::from(text.starts_with("#!"))).unwrap_or("");
        assert!(first.starts_with('#'), "{} starts with a comment", path.display());
        assert!(
            text.contains("See Deploying in the crate's README"),
            "{} points to Deploying",
            path.display()
        );
    }
}

#[test]
fn the_readme_and_the_examples_name_each_other() {
    let readme = fs::read_to_string(crate_dir().join("README.md")).expect("the README");
    let named: Vec<&str> = readme
        .match_indices("deploy/")
        .filter(|(at, _)| {
            readme[..*at]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_ascii_alphanumeric() || "_-./".contains(c)))
        })
        .map(|(at, _)| {
            let length = readme[at..]
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || b"._/-".contains(b))
                .count();
            readme[at..at + length].trim_end_matches('.')
        })
        .collect();
    assert!(!named.is_empty(), "the README names the examples");
    for path in &named {
        assert!(
            crate_dir().join(path).exists(),
            "the README names {path}, which isn't there"
        );
    }
    for path in deploy_files() {
        let relative = path
            .strip_prefix(crate_dir())
            .expect("in the crate")
            .to_string_lossy()
            .into_owned();
        assert!(named.contains(&relative.as_str()), "the README doesn't name {relative}");
    }
}
