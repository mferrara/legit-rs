//! `legit-hasher info`, and `--help` and `--version`.

use legit_hashes::{Algorithm, SignatureAlgorithm};
use serde_json::Value;

use crate::support;

fn info(args: &[&str]) -> Value {
    let mut all = vec!["info"];
    all.extend_from_slice(args);
    let output = support::run(&all, b"");
    assert_eq!(output.status.code(), Some(0));
    serde_json::from_slice(&output.stdout).expect("info prints JSON")
}

#[test]
fn info_names_every_definition_the_library_exports() {
    let info = info(&[]);
    let listed: Vec<&str> = info["definitions"]
        .as_array()
        .expect("a list")
        .iter()
        .map(|definition| definition["id"].as_str().expect("an id"))
        .collect();
    let mut exported: Vec<&str> = Algorithm::ALL.iter().map(|algorithm| algorithm.id()).collect();
    exported.extend(SignatureAlgorithm::ALL.iter().map(|algorithm| algorithm.id()));
    for id in &exported {
        assert!(
            listed.contains(id),
            "the library exports `{id}` but the runner doesn't offer it"
        );
    }
    assert_eq!(listed.len(), exported.len());
    let pdq = info["definitions"]
        .as_array()
        .expect("a list")
        .iter()
        .find(|definition| definition["id"] == "pdq-v1")
        .expect("pdq-v1");
    assert_eq!(pdq["bits"], 256);
    assert_eq!(pdq["input"], "rgba");
}

#[test]
fn info_reports_the_request_limits_the_user_agent_and_the_allocator() {
    let info = info(&[
        "--max-text-bytes",
        "1000",
        "--user-agent",
        "indexer/1 (+https://example.com/bot)",
    ]);
    assert_eq!(info["limits"]["max_text_bytes"], 1000);
    assert_eq!(info["limits"]["max_definitions"], 16);
    assert_eq!(info["limits"]["max_options_bytes"], 65_536);
    assert_eq!(info["limits"]["max_shingle"], 64);
    assert_eq!(info["serve"]["user_agent"], "indexer/1 (+https://example.com/bot)");
    assert!(self::info(&[])["serve"].get("user_agent").is_none(), "only when set");

    let malloc = |variables: &[(&str, &str)]| {
        let mut command = support::hasher();
        command
            .arg("info")
            .env_remove("GLIBC_TUNABLES")
            .env_remove(legit_hasher::MALLOC_VARIABLE);
        for (name, value) in variables {
            command.env(name, value);
        }
        let output = command.output().expect("runs");
        serde_json::from_slice::<Value>(&output.stdout).expect("JSON")["malloc"].clone()
    };
    if cfg!(all(target_os = "linux", target_env = "gnu")) {
        assert_eq!(malloc(&[]), "tuned");
        assert_eq!(malloc(&[(legit_hasher::MALLOC_VARIABLE, "default")]), "default");
        assert_eq!(malloc(&[("GLIBC_TUNABLES", "")]), "tunables");
    } else {
        assert_eq!(malloc(&[]), "system");
    }
}

#[test]
fn info_reports_the_format_limits_and_the_cpu() {
    let info = info(&["--max-pixels", "40000000", "--max-line-bytes", "1048576"]);
    assert_eq!(info["format"], 1);
    assert_eq!(info["runner"]["name"], "legit-hasher");
    assert_eq!(info["runner"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(info["image_formats"], serde_json::json!(["jpeg", "png"]));
    assert_eq!(info["limits"]["max_file_bytes"], legit_hashes::DECODE_MAX_INPUT);
    assert_eq!(info["limits"]["max_side"], legit_hashes::DECODE_MAX_DIMENSION);
    assert_eq!(info["limits"]["max_pixels"], 40_000_000);
    assert_eq!(info["limits"]["max_line_bytes"], 1_048_576);
    assert_eq!(info["limits"]["max_inline_bytes"], 786_432);
    let peak = info["limits"]["worker_peak_bytes"].as_u64().expect("a number");
    assert_eq!(info["limits"]["max_metadata_bytes"], legit_hasher::MAX_METADATA_BYTES);
    assert_eq!(peak, 64 * 1024 * 1024 + 16 * 1024 * 1024 + 14 * 40_000_000 + 1_048_576);
    let unlimited = self::info(&[]);
    assert_eq!(
        unlimited["limits"]["max_metadata_bytes"],
        legit_hashes::DECODE_MAX_ALLOC
    );
    assert_eq!(info["cpu"]["arch"], std::env::consts::ARCH);
    assert!(info["cpu"]["logical_cores"].as_u64().expect("a count") >= 1);
    let features = info["cpu"]["features"].as_object().expect("a map");
    if cfg!(target_arch = "x86_64") {
        for name in ["sse2", "sse4.2", "popcnt", "fma", "avx2", "avx512f", "avx512vpopcntdq"] {
            assert!(features[name].is_boolean(), "{name}");
        }
        // Every x86-64 processor has SSE2...
        assert_eq!(features["sse2"], true);
        assert_eq!(info["pdq_arithmetic"], "native-f32");
    }
    if cfg!(target_arch = "aarch64") {
        assert!(features["neon"].is_boolean());
    }
}

#[test]
fn help_and_version_print_and_succeed() {
    for flag in ["help", "--help"] {
        let output = support::run(&[flag], b"");
        assert_eq!(output.status.code(), Some(0));
        assert!(String::from_utf8_lossy(&output.stdout).contains("legit-hasher run"));
    }
    let output = support::run(&["--version"], b"");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        format!("legit-hasher {}", env!("CARGO_PKG_VERSION"))
    );
}

/// The versions `Cargo.lock` pins for the package `name`.
fn locked_versions(lock: &str, name: &str) -> Vec<String> {
    let name_line = format!("name = \"{name}\"");
    let lines: Vec<&str> = lock.lines().collect();
    lines
        .windows(2)
        .filter(|pair| pair[0] == name_line)
        .filter_map(|pair| pair[1].strip_prefix("version = \"")?.strip_suffix('"'))
        .map(str::to_owned)
        .collect()
}

#[test]
fn the_reported_releases_are_the_ones_the_lock_file_pins() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.lock");
    let lock = std::fs::read_to_string(path).unwrap_or_else(|error| panic!("{path}: {error}"));
    let hashes = locked_versions(&lock, "legit-hashes");
    let image = locked_versions(&lock, "image");
    assert_eq!(hashes.len(), 1, "one legit-hashes in the lock: {hashes:?}");
    assert_eq!(image.len(), 1, "one image in the lock: {image:?}");
    let runner = legit_hasher::RUNNER;
    assert_eq!(runner.hashes, hashes[0], "RUNNER.hashes differs from Cargo.lock");
    assert_eq!(
        runner.decoder,
        format!("image {}", image[0]),
        "RUNNER.decoder differs from Cargo.lock"
    );
    let reported = &info(&[])["runner"];
    assert_eq!(reported["hashes"], hashes[0]);
    assert_eq!(reported["decoder"], format!("image {}", image[0]));
}

#[test]
fn info_help_prints_the_help_and_exits_0() {
    let help = crate::support::run(&["help"], b"");
    assert_eq!(help.status.code(), Some(0));
    for flag in ["--help", "-h"] {
        let run = crate::support::run(&["info", flag], b"");
        assert_eq!(
            run.status.code(),
            Some(0),
            "info {flag}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        assert_eq!(run.stdout, help.stdout, "info {flag} prints the help");
        assert!(
            run.stderr.is_empty(),
            "info {flag}: {}",
            String::from_utf8_lossy(&run.stderr)
        );
    }
}
