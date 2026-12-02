//! `legit-hasher serve`: the command-line front of [`legit_hasher::serve`].

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use legit_hasher::Settings;
use legit_hasher::serve::{
    self, BACKLOG_TIMEOUT, DEFAULT_HEARTBEAT, FetchPolicy, ServeConfig, Server, StatsFile, StatsState,
};
use legit_streams::{RedisStreams, Streams};

use crate::{Usage, number};

/// The environment variable `--redis` defaults to, so a password needn't be on the command line.
const REDIS_URL_VARIABLE: &str = "LEGIT_HASHER_REDIS_URL";

/// How often the main loop looks for a signal or a stopped worker.
const POLL: Duration = Duration::from_millis(100);

/// The settings `serve` takes from its command line.
#[derive(Debug)]
struct Arguments {
    redis: Option<String>,
    key_prefix: String,
    kind: String,
    consumer: Option<String>,
    jobs: Option<usize>,
    fast_jobs: usize,
    no_fast: bool,
    fetch: FetchPolicy,
    hosts_files: Vec<PathBuf>,
    shutdown_grace: Duration,
    heartbeat: Duration,
    stats_file: Option<PathBuf>,
    settings: Settings,
}

/// Run `legit-hasher serve` with the arguments after the command.
pub(crate) fn serve(rest: &[String]) -> Result<ExitCode, Usage> {
    let mut arguments = parse(rest)?;
    for path in &arguments.hosts_files {
        let text = std::fs::read_to_string(path)
            .map_err(|error| Usage(format!("couldn't read `{}`: {error}", path.display())))?;
        arguments.fetch = arguments
            .fetch
            .clone()
            .allow_hosts_from(&text)
            .map_err(|message| Usage(format!("`{}`, {message}", path.display())))?;
    }
    let stats_file = arguments
        .stats_file
        .as_ref()
        .map(|path| StatsFile::new(path).map_err(|error| Usage(format!("`--stats-file {}`: {error}", path.display()))))
        .transpose()?;
    let url = arguments
        .redis
        .clone()
        .or_else(|| std::env::var(REDIS_URL_VARIABLE).ok())
        .ok_or_else(|| Usage(format!("`serve` needs `--redis URL`, or `{REDIS_URL_VARIABLE}` set")))?;
    if !legit_streams::is_valid_kind(&arguments.kind) {
        return Err(Usage(format!(
            "`--kind` is 1 to 16 of `a-z`, `0-9`, `_` and `-`, not `{}`",
            arguments.kind
        )));
    }
    let prefix = arguments
        .consumer
        .clone()
        .unwrap_or_else(|| format!("legit-hasher-{}", host_name()));
    let mut config = ServeConfig::for_kind(&arguments.kind, &prefix, std::process::id());
    config.worker.concurrency = arguments.jobs.unwrap_or(config.worker.concurrency);
    config.worker.shutdown_grace = arguments.shutdown_grace;
    config.fast = match (arguments.no_fast, config.fast) {
        (false, Some(mut fast)) => {
            fast.concurrency = arguments.fast_jobs;
            Some(fast)
        }
        _ => None,
    };
    config.settings = arguments.settings;
    config.fetch = arguments.fetch;

    // Set directly, never with `try_init`, which would also send the HTTP client's `log` records,
    // whole URLs included, to the log...
    let _ = tracing::subscriber::set_global_default(serve::subscriber(tracing::Level::INFO, std::io::stderr));

    let stop = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT] {
        // A second signal while stopping ends the process at once...
        signal_hook::flag::register_conditional_shutdown(signal, 1, Arc::clone(&stop))
            .and_then(|_| signal_hook::flag::register(signal, Arc::clone(&stop)))
            .map_err(|error| Usage(format!("couldn't handle signals: {error}")))?;
    }

    let streams = RedisStreams::open(&url)
        .map(|streams| streams.with_key_prefix(arguments.key_prefix.clone()))
        .map_err(|error| Usage(format!("couldn't open `--redis`: {error}")))?;
    // The stats file reads the backlog on a connection of its own, never one of the workers'...
    let mut stats_file = stats_file.map(|file| {
        let backlog: Arc<dyn Streams> = Arc::new(streams.clone().timeout(BACKLOG_TIMEOUT));
        file.with_backlog(backlog, config.worker.stream.clone(), config.worker.group.clone())
    });
    let streams: Arc<dyn Streams> = Arc::new(streams);
    let consumer = config.worker.consumer.clone();
    let server = match Server::start(config, streams, None) {
        Ok(server) => server,
        Err(error) => {
            tracing::error!(error = %error, "The hashing worker couldn't start");
            return Ok(ExitCode::from(2));
        }
    };
    let meter = server.meter();
    // A failed write is logged by the file itself, and never stops the worker...
    let mut write_stats = |state| {
        if let Some(file) = stats_file.as_mut() {
            let _ = file.write(meter.sample(), state);
        }
    };
    write_stats(StatsState::Running);
    let mut last = Instant::now();
    while !stop.load(Ordering::SeqCst) && !server.is_finished() {
        if last.elapsed() >= arguments.heartbeat {
            last = Instant::now();
            heartbeat(&server, &consumer, "running");
            write_stats(StatsState::Running);
        }
        std::thread::sleep(POLL);
    }
    let asked = stop.load(Ordering::SeqCst);
    if asked {
        tracing::info!("Stopping on a signal; running tasks have the shutdown grace to finish");
    }
    server.stop();
    heartbeat(&server, &consumer, "stopping");
    let joined = server.join();
    write_stats(StatsState::Stopped);
    match joined {
        Ok(_) if asked => Ok(ExitCode::SUCCESS),
        Ok(_) => Ok(ExitCode::from(2)),
        Err(error) => {
            tracing::error!(error = %error, "The hashing worker stopped with an error");
            Ok(ExitCode::from(2))
        }
    }
}

/// One heartbeat line on standard error.
fn heartbeat(server: &Server, consumer: &str, state: &str) {
    let stats = server.stats();
    tracing::info!(
        state,
        consumer,
        uptime_s = stats.uptime_s,
        in_flight = stats.in_flight,
        done = stats.done,
        failed = stats.failed,
        fast_done = stats.fast_done,
        fast_failed = stats.fast_failed,
        fetched = stats.fetched,
        fetched_bytes = stats.fetched_bytes,
        connections_opened = stats.connections_opened,
        connections_reused = stats.connections_reused,
        connect_retries = stats.connect_retries,
        "Heartbeat"
    );
}

/// The machine's name for the default consumer name, keeping only the characters a consumer name
/// takes without quoting.
fn host_name() -> String {
    let name = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .or_else(|| std::env::var("COMPUTERNAME").ok())
        .unwrap_or_default();
    let name: String = name
        .trim()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(64)
        .collect();
    if name.is_empty() { "host".to_owned() } else { name }
}

fn parse(rest: &[String]) -> Result<Arguments, Usage> {
    let mut arguments = Arguments {
        redis: None,
        key_prefix: String::new(),
        kind: serve::KIND.to_owned(),
        consumer: None,
        jobs: None,
        fast_jobs: 2,
        no_fast: false,
        fetch: FetchPolicy::new(),
        hosts_files: Vec::new(),
        shutdown_grace: Duration::from_secs(30),
        heartbeat: DEFAULT_HEARTBEAT,
        stats_file: None,
        settings: ServeConfig::new("", 0).settings,
    };
    let mut iter = rest.iter();
    while let Some(flag) = iter.next() {
        let (flag, inline) = match flag.split_once('=') {
            Some((flag, value)) if flag.starts_with("--") => (flag, Some(value.to_owned())),
            _ => (flag.as_str(), None),
        };
        let mut value = || {
            inline
                .clone()
                .or_else(|| iter.next().cloned())
                .ok_or_else(|| Usage(format!("`{flag}` needs a value")))
        };
        let seconds = |text: String| number::<u64>(flag, &text, 1).map(Duration::from_secs);
        match flag {
            "--redis" => arguments.redis = Some(value()?),
            "--key-prefix" => arguments.key_prefix = value()?,
            "--kind" => arguments.kind = value()?,
            "--consumer" => arguments.consumer = Some(value()?),
            "--jobs" => arguments.jobs = Some(number(flag, &value()?, 1)?),
            "--fast-jobs" => arguments.fast_jobs = number(flag, &value()?, 1)?,
            "--no-fast" => arguments.no_fast = true,
            "--allow-host" => {
                arguments.fetch = arguments.fetch.allow_host(&value()?).map_err(Usage)?;
            }
            "--allow-hosts-file" => arguments.hosts_files.push(PathBuf::from(value()?)),
            "--allow-range" => {
                arguments.fetch = arguments.fetch.allow_range(&value()?).map_err(Usage)?;
            }
            "--allow-http" => arguments.fetch.allow_http = true,
            "--max-fetch-bytes" => arguments.fetch.max_bytes = number(flag, &value()?, 1)?,
            "--connect-timeout" => arguments.fetch.connect_timeout = seconds(value()?)?,
            "--fetch-timeout" => arguments.fetch.timeout = seconds(value()?)?,
            "--max-redirects" => arguments.fetch.max_redirects = number(flag, &value()?, 0)?,
            "--connect-retries" => arguments.fetch.connect_retries = number(flag, &value()?, 0)?,
            "--idle-timeout" => arguments.fetch.idle_timeout = seconds(value()?)?,
            "--user-agent" => {
                arguments.fetch = arguments
                    .fetch
                    .with_user_agent(&value()?)
                    .map_err(|message| Usage(format!("`--user-agent`: {message}")))?;
            }
            "--shutdown-grace" => arguments.shutdown_grace = seconds(value()?)?,
            "--heartbeat" => arguments.heartbeat = seconds(value()?)?,
            "--stats-file" => arguments.stats_file = Some(PathBuf::from(value()?)),
            "--timings" => arguments.settings.timings = true,
            "--max-pixels" => arguments.settings.max_pixels = Some(number(flag, &value()?, 1)?),
            "--max-text-bytes" => arguments.settings.max_text_bytes = Some(number(flag, &value()?, 0)?),
            _ => return Err(Usage(format!("`{flag}` isn't an option here"))),
        }
    }
    Ok(arguments)
}
