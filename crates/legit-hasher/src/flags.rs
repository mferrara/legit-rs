//! The flags each command takes: the parsers refuse any other, and the tests run every one of them,
//! so a flag added here is covered by them, and one added to a parser alone is refused.

/// The flags `run` takes.
pub const RUN: &[&str] = &[
    "--input",
    "--output",
    "--jobs",
    "--unordered",
    "--timings",
    "--resume",
    "--retry-failed",
    "--progress",
    "--max-line-bytes",
    "--max-pixels",
    "--max-text-bytes",
];

/// The flags `distance` takes.
pub const DISTANCE: &[&str] = &["--input", "--output", "--max-line-bytes"];

/// The flags `info` takes: the limits, and with the `serve` feature the user agent.
pub const INFO: &[&str] = &[
    "--max-line-bytes",
    "--max-pixels",
    "--max-text-bytes",
    #[cfg(feature = "serve")]
    "--user-agent",
];

/// The flags `serve` takes. `--events-socket` is one on every platform, refused where there is no
/// Unix domain socket.
#[cfg_attr(
    not(feature = "serve"),
    allow(dead_code, reason = "only a build with `serve` parses it")
)]
pub const SERVE: &[&str] = &[
    "--redis",
    "--key-prefix",
    "--kind",
    "--consumer",
    "--jobs",
    "--fast-jobs",
    "--no-fast",
    "--allow-host",
    "--allow-hosts-file",
    "--allow-range",
    "--allow-http",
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
    "--timings",
    "--max-pixels",
    "--max-text-bytes",
];
