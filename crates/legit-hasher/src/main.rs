//! The `legit-hasher` command: `run`, `info` and `distance` over JSON lines, and with the `serve`
//! feature, `serve` over Redis Streams.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::Duration;

use legit_hasher::{DEFAULT_MAX_LINE_BYTES, Finished, Info, RunConfig, Settings, Summary};

mod flags;
#[cfg(feature = "serve")]
mod serve_command;

const HELP: &str = "\
legit-hasher: every legit-hashes definition, images and text, over JSON lines

Usage:
  legit-hasher run [options]       hash requests, one JSON line each, into results
  legit-hasher distance [options]  compare pairs of stored hashes or signatures
  legit-hasher info [limits]       print the definitions, limits and CPU as JSON
  legit-hasher serve [options]     take hashing tasks from Redis Streams and reply
                                   (in a build with the `serve` feature)
  legit-hasher help                print this help
  legit-hasher --version           print the version

Input and output (run, distance):
  --input FILE            read from FILE rather than standard input
  --output FILE           write to FILE rather than standard output
  --max-line-bytes N      the longest line read (default: 8388608, most: 1073741824); a
                          longer one is an invalid_request result, never held whole.
                          Also for info

Run:
  --jobs N                hash N requests at once (default: the available cores)
  --unordered             write each result as it finishes, not in request order
  --timings               add the time each step took, in microseconds
  --resume                skip requests whose ids already have a result in --output,
                          and append to it; a torn last line is cut and redone. The
                          output must be this runner's, from the same input and
                          definitions, or the run stops
  --retry-failed          with --resume, run the failed requests again too
  --progress SECONDS      report progress on standard error at this interval

Limits (run, info):
  --max-pixels N          refuse images of more pixels as too_large, and images whose
                          size can't be read before decoding (default: none)
  --max-text-bytes N      refuse longer texts as too_large (default: none; the line
                          limit bounds them)

Serve:
  --redis URL             the Redis server, such as redis://127.0.0.1:6379; without
                          it, LEGIT_HASHER_REDIS_URL, which keeps a password off the
                          command line
  --key-prefix PREFIX     a prefix every key on the server carries (default: none)
  --kind KIND             the task kind, which names the streams (default: hash)
  --consumer NAME         this worker's name in the group (default: legit-hasher-HOST);
                          the process id is added
  --jobs N                bulk tasks run at once (default: the available cores)
  --fast-jobs N           fast-lane tasks run at once (default: 2)
  --no-fast               serve the bulk lane only
  --allow-host HOST[:PORT] fetch image_url sources from HOST, a name, *.example.com for
                          every name under one, or an address ([v6]:PORT with a port),
                          on PORT or else the scheme's default port; repeatable. With
                          none, every image_url is refused
  --allow-hosts-file FILE the same, one host a line
  --allow-range CIDR      also connect to addresses in CIDR, such as 10.0.0.0/8, or to
                          one address; every
                          address that isn't public unicast is refused without one;
                          repeatable
  --allow-http            fetch plain http URLs too, for a private network
  --max-fetch-bytes N     the longest body fetched (default and most: 67108864)
  --connect-timeout S     seconds allowed to connect (default: 10)
  --fetch-timeout S       seconds allowed for a whole fetch (default: 60)
  --max-redirects N       redirects followed, each checked as the URL is (default: 0)
  --connect-retries N     times a request is tried again when it couldn't connect, or
                          lost its connection before any byte of a reply (default: 1)
  --idle-timeout S        seconds a connection may stay idle and still be reused
                          (default: 60)
  --user-agent TEXT       the User-Agent fetches send (default: legit-hasher/VERSION)
  --max-pixels N          as for run (default: 50000000)
  --max-text-bytes N      as for run (default: 1048576)
  --shutdown-grace S      seconds a stop waits for tasks already fetching or hashing;
                          a task not yet fetching is released at once (default: 30)
  --heartbeat S           seconds between heartbeat lines (default: 30)
  --stats-file PATH       rewrite PATH whole with a JSON document of what the worker
                          has done, at the start, every heartbeat and the stop; its
                          directory must exist
  --events-file PATH      replace PATH every interval with the tasks answered in it,
                          four numbers each, when there was one; its directory must
                          exist, and it isn't the stats file
  --events-interval S     seconds between events documents, from 0.2 to 60 (default: 1)
  --events-max N          the most tasks one events document holds; the rest are
                          counted in its dropped, from 1 to 100000 (default: 10000)
  --events-socket PATH    send a datagram to the Unix socket a collector has bound at
                          PATH when each task starts and when it is answered; dropped
                          when nobody can take it at once. Unix only
  --timings               as for run
  Log lines and heartbeats are JSON on standard error. SIGTERM or SIGINT stops it
  cleanly; a second one stops it at once.

Memory: on 64-bit Linux with glibc, run and serve keep freed memory for reuse; set
LEGIT_HASHER_MALLOC=default, or GLIBC_TUNABLES, to keep glibc's own settings.

Switches, such as --resume, take no value: --resume=false is refused, not ignored.
A flag that takes a value takes the next argument, or the text after `=`; a next
argument that begins with `--` is refused as a value, so --output --resume is a
mistake. Write such a value after `=`: --output=--resume.
Before any request is read, no error quotes anything read from the command line
or from a file a flag names: it names the flag, or an argument or line by its
position.

Exit status: 0 when every request succeeded, 1 when any request or definition
failed (each failure is a result line; resuming, a failure kept from before counts
too), 2 when the run itself couldn't go on.
`serve` exits 0 after a clean stop on a signal, and 2 when it couldn't run.

The request and result formats are in the README: https://docs.rs/legit-hasher
";

/// A command-line mistake, printed with a pointer to the help; or, holding exactly
/// [`HELP_ASKED`], a command's `--help` or `-h`, which prints the help instead.
struct Usage(String);

/// What a command's parser gives for `--help` or `-h` where it reads a flag: no mistake's message is
/// a bare flag, so it can't be one.
const HELP_ASKED: &str = "--help";

#[derive(Default)]
struct Arguments {
    input: Option<PathBuf>,
    output: Option<PathBuf>,
    jobs: Option<usize>,
    unordered: bool,
    timings: bool,
    resume: bool,
    retry_failed: bool,
    progress: Option<Duration>,
    max_line_bytes: Option<usize>,
    max_pixels: Option<u64>,
    max_text_bytes: Option<u64>,
    user_agent: Option<String>,
}

/// Set glibc's allocator, once, at the start of `run` and `serve`: keep freed blocks of up to
/// 32 MiB for reuse rather than map and unmap each one, and keep up to 128 MiB free before
/// returning memory to the kernel. glibc otherwise maps each decoded image's buffers afresh and
/// unmaps them when freed, so every page of every image is faulted in again. No result changes;
/// the README's "Memory and `--jobs`" gives the measurement. Only on 64-bit glibc: on 32-bit, the
/// largest `M_MMAP_THRESHOLD` glibc takes is 512 KiB, so it would refuse this one.
#[cfg(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64"))]
fn keep_freed_memory() {
    use std::ffi::c_int;

    /// `M_TRIM_THRESHOLD` and `M_MMAP_THRESHOLD`, from glibc's `malloc.h`.
    const M_TRIM_THRESHOLD: c_int = -1;
    const M_MMAP_THRESHOLD: c_int = -3;

    unsafe extern "C" {
        /// glibc's `int mallopt(int param, int value)`.
        fn mallopt(param: c_int, value: c_int) -> c_int;
    }

    // SAFETY: `mallopt` takes two integers and touches only glibc's own allocator parameters,
    // which it guards with its own lock; the parameters and values are ones glibc's manual
    // documents. It runs first thing in `main`, before this program starts any thread, and a
    // value glibc refuses leaves its default in place (`mallopt` returns 0, which is ignored).
    unsafe {
        mallopt(M_MMAP_THRESHOLD, 32 << 20);
        mallopt(M_TRIM_THRESHOLD, 128 << 20);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu", target_pointer_width = "64")))]
const fn keep_freed_memory() {}

fn main() -> ExitCode {
    let mut arguments = std::env::args().skip(1);
    let command = arguments.next();
    if matches!(command.as_deref(), Some("run" | "serve"))
        && legit_hasher::Malloc::detect() == legit_hasher::Malloc::Tuned
    {
        keep_freed_memory();
    }
    let rest: Vec<String> = arguments.collect();
    let result = match command.as_deref() {
        Some("run") => parse(&rest, flags::RUN).and_then(|arguments| run(&arguments)),
        Some("distance") => parse(&rest, flags::DISTANCE).and_then(|arguments| distance(&arguments)),
        Some("info") => parse(&rest, flags::INFO).and_then(|arguments| info(&arguments)),
        #[cfg(feature = "serve")]
        Some("serve") => serve_command::serve(&rest),
        #[cfg(not(feature = "serve"))]
        Some("serve") => Err(Usage(
            "this build has no `serve`; build it with `--features serve`".to_owned(),
        )),
        Some("help" | "--help" | "-h") | None => {
            print!("{HELP}");
            Ok(ExitCode::SUCCESS)
        }
        Some("--version" | "-V") => {
            println!("legit-hasher {}", env!("CARGO_PKG_VERSION"));
            Ok(ExitCode::SUCCESS)
        }
        Some(_) => Err(Usage(
            "the first argument isn't a command; it isn't shown, as it may hold a value".to_owned(),
        )),
    };
    result.unwrap_or_else(|Usage(message)| {
        if message == HELP_ASKED {
            print!("{HELP}");
            return ExitCode::SUCCESS;
        }
        eprintln!("legit-hasher: {message}; see `legit-hasher help`");
        ExitCode::from(2)
    })
}

fn parse(rest: &[String], allowed: &[&str]) -> Result<Arguments, Usage> {
    let mut arguments = Arguments::default();
    let mut iter = rest.iter().enumerate();
    while let Some((position, argument)) = iter.next() {
        let (flag, inline) = split_flag(argument);
        if matches!(flag, "--help" | "-h") {
            switch(flag, inline)?;
            return Err(Usage(HELP_ASKED.to_owned()));
        }
        if !allowed.contains(&flag) {
            return Err(not_an_option(flag, position));
        }
        let mut value = || flag_value(flag, inline, &mut iter);
        match flag {
            "--input" => arguments.input = Some(PathBuf::from(value()?)),
            "--output" => arguments.output = Some(PathBuf::from(value()?)),
            "--jobs" => arguments.jobs = Some(number(flag, &value()?, 1)?),
            "--progress" => arguments.progress = Some(Duration::from_secs(number(flag, &value()?, 1)?)),
            "--max-line-bytes" => {
                arguments.max_line_bytes = Some(number_within(flag, &value()?, 1, MOST_LINE_BYTES)?);
            }
            "--max-pixels" => arguments.max_pixels = Some(number(flag, &value()?, 1)?),
            "--max-text-bytes" => arguments.max_text_bytes = Some(number(flag, &value()?, 0)?),
            "--user-agent" => arguments.user_agent = Some(value()?),
            "--unordered" => arguments.unordered = switch(flag, inline)?,
            "--timings" => arguments.timings = switch(flag, inline)?,
            "--resume" => arguments.resume = switch(flag, inline)?,
            _ => arguments.retry_failed = switch(flag, inline)?,
        }
    }
    Ok(arguments)
}

/// The most `--max-line-bytes` takes: 1 GiB, far past any request a caller sends, and small enough
/// that every sum and product the runner makes of it, such as the line limit plus the 1 MiB a result
/// may add when resuming, or twice the limit in `info`, fits in a `usize` of 32 bits as well. The
/// arithmetic saturates regardless, for a library caller that passes more.
const MOST_LINE_BYTES: usize = 1 << 30;

/// The longest flag name a usage error quotes.
const MOST_QUOTED_FLAG: usize = 40;

/// An argument as a flag and the value written after its `=`, if any: `--jobs=4` is `--jobs` and
/// `4`. Only an argument that begins with `--` has a value after `=`.
fn split_flag(argument: &str) -> (&str, Option<&str>) {
    match argument.split_once('=') {
        Some((flag, value)) if flag.starts_with("--") => (flag, Some(value)),
        _ => (argument, None),
    }
}

/// The usage error for `flag`, the argument at `position` (counting from 0 after the command), when
/// it isn't an option of the command. It quotes the flag only when it is written as one: a `-`
/// and at most 40 letters, digits and `-`. Anything else may be a value whose flag was left out, a
/// Redis URL with its password for one, so it is named by its position alone, never its text.
fn not_an_option(flag: &str, position: usize) -> Usage {
    let written_as_a_flag = flag.starts_with('-')
        && flag.len() <= MOST_QUOTED_FLAG
        && flag.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-');
    let position = position + 1;
    if written_as_a_flag {
        Usage(format!("`{flag}` isn't an option here"))
    } else if flag.starts_with('-') {
        Usage(format!(
            "argument {position} after the command isn't an option here; it isn't shown, as it may hold a value"
        ))
    } else {
        Usage(format!(
            "argument {position} after the command is a value no flag takes; it isn't shown, as it may hold a \
             password, and a flag that takes a value takes only the one argument after it"
        ))
    }
}

/// The value of `flag`: the text after its `=` when written so, or else the next argument. A next
/// argument that begins with `--` is another flag, not this one's value, so it's refused: a value
/// that begins with `--` is written after `=`. The usage error never quotes a value.
fn flag_value<'a>(
    flag: &str,
    inline: Option<&str>,
    rest: &mut impl Iterator<Item = (usize, &'a String)>,
) -> Result<String, Usage> {
    if let Some(inline) = inline {
        return Ok(inline.to_owned());
    }
    match rest.next() {
        Some((_, next)) if next.starts_with("--") => Err(Usage(format!(
            "`{flag}` needs a value, and the argument after it is another flag; write `{flag}=VALUE` for a value \
             that begins with `--`"
        ))),
        Some((_, next)) => Ok(next.clone()),
        None => Err(Usage(format!("`{flag}` needs a value"))),
    }
}

/// A switch, such as `--resume`: on when it's given, off when it isn't, so it takes no value. One
/// written with a value (`--allow-http=false`, `--resume=`) is a mistake rather than a switch
/// turned on, since the value would otherwise be ignored whatever it said. The usage error doesn't
/// quote the value, which may be one meant for another flag. Returns `true`, the switch's setting,
/// when `inline` is `None`.
fn switch(flag: &str, inline: Option<&str>) -> Result<bool, Usage> {
    match inline {
        None => Ok(true),
        Some(_) => Err(Usage(format!(
            "`{flag}` is a switch and takes no value: give `{flag}` alone to turn it on, and leave it out to keep \
             it off"
        ))),
    }
}

/// A whole number type a flag takes, with its largest value.
trait Whole: std::str::FromStr + PartialOrd + From<u8> + std::fmt::Display + Copy {
    /// The largest value of the type.
    const MOST: Self;
}

impl Whole for u32 {
    const MOST: Self = Self::MAX;
}

impl Whole for u64 {
    const MOST: Self = Self::MAX;
}

impl Whole for usize {
    const MOST: Self = Self::MAX;
}

/// The whole number `text` gives `flag`, at least `least`.
fn number<T: Whole>(flag: &str, text: &str, least: u8) -> Result<T, Usage> {
    number_within(flag, text, least, T::MOST)
}

/// The whole number `text` gives `flag`, from `least` to `most`. The usage error states the flag
/// and the range, never the text, which may be a value meant for another flag.
fn number_within<T: Whole>(flag: &str, text: &str, least: u8, most: T) -> Result<T, Usage> {
    match text.parse::<T>() {
        Ok(value) if value >= T::from(least) && value <= most => Ok(value),
        _ => Err(Usage(format!("`{flag}` takes a whole number from {least} to {most}"))),
    }
}

fn input(arguments: &Arguments) -> Result<Box<dyn BufRead + Send>, Usage> {
    match &arguments.input {
        Some(path) if path.as_os_str() != "-" => File::open(path)
            .map(|file| Box::new(BufReader::with_capacity(1 << 16, file)) as Box<dyn BufRead + Send>)
            .map_err(|error| Usage(format!("couldn't open the `--input` file: {error}"))),
        _ => Ok(Box::new(BufReader::with_capacity(1 << 16, io::stdin()))),
    }
}

/// The exit status of a run or a comparison: `1` when any line failed, this run's or, resuming, one
/// kept from before, since a failed request is failed whichever run answered it.
fn exit(summary: Summary, kept_failed: u64) -> ExitCode {
    if summary.failed > 0 || kept_failed > 0 {
        ExitCode::from(1)
    } else {
        ExitCode::SUCCESS
    }
}

/// Why the output given to `--output` can't be resumed, as [`Finished::load_with_limit`]'s error
/// says it but naming the flag rather than the path, which is the flag's value: by the flag, the
/// line and the reason, or the operating system's own error. A temporary file of another retry is
/// named by the pattern of its name. Nothing read from the output, or from its directory, is quoted.
fn resume_refused(error: &legit_hasher::Error) -> String {
    use legit_hasher::Error;
    match error {
        Error::Io { source, .. } => format!("the `--output` file couldn't be resumed: {source}"),
        Error::NotAResult { line, .. } => format!(
            "line {line} of the `--output` file isn't a result line, so it can't be resumed; check the file is this \
             runner's output"
        ),
        Error::NotResumable { line, reason, .. } => {
            format!("line {line} of the `--output` file can't be resumed: {reason}")
        }
        // The file is named by the pattern this program chose, never by its name as listed: the
        // output's name is the flag's value, and the process id is read from the directory...
        Error::ResumeInProgress { .. } => "beside the `--output` file is a temporary file of another \
             `--retry-failed` of it, named for it plus `.resume-tmp` and perhaps a process id: one may be running, or \
             an earlier one was stopped before it finished; once sure none is running, delete it and retry"
            .to_owned(),
        // No other error comes of loading an output; should one, it is said without its text...
        _ => "the `--output` file couldn't be resumed".to_owned(),
    }
}

fn fatal(error: &legit_hasher::Error) -> ExitCode {
    eprintln!("legit-hasher: {error}");
    ExitCode::from(2)
}

/// How a run ended, as its thread tells the main thread.
enum Ended {
    /// The run finished, or stopped on an error.
    Run(Result<Summary, legit_hasher::Error>),
    /// The run ended early on an error, which the message gives: the output couldn't be written,
    /// or a resumed result doesn't answer its request. What it wrote before is flushed; the run
    /// may still be waiting on its input.
    Output(String),
}

fn run(arguments: &Arguments) -> Result<ExitCode, Usage> {
    if arguments.resume && arguments.output.is_none() {
        return Err(Usage(
            "`--resume` needs `--output FILE`, the results to resume".to_owned(),
        ));
    }
    if arguments.retry_failed && !arguments.resume {
        return Err(Usage("`--retry-failed` goes with `--resume`".to_owned()));
    }
    let config = RunConfig {
        jobs: arguments.jobs.unwrap_or_else(|| RunConfig::new().jobs),
        ordered: !arguments.unordered,
        settings: Settings {
            timings: arguments.timings,
            max_pixels: arguments.max_pixels,
            max_text_bytes: arguments.max_text_bytes,
        },
        max_line_bytes: arguments.max_line_bytes.unwrap_or(DEFAULT_MAX_LINE_BYTES),
        progress: arguments.progress,
    };
    let reader = input(arguments)?;
    let finished = match (&arguments.output, arguments.resume) {
        (Some(path), true) => match Finished::load_with_limit(path, arguments.retry_failed, config.max_line_bytes) {
            Ok(finished) => finished,
            Err(error) => {
                eprintln!("legit-hasher: {}", resume_refused(&error));
                return Ok(ExitCode::from(2));
            }
        },
        _ => Finished::default(),
    };
    let file = match &arguments.output {
        Some(path) => {
            let file = if arguments.resume {
                OpenOptions::new().create(true).append(true).open(path)
            } else {
                OpenOptions::new().create_new(true).write(true).open(path)
            };
            match file {
                Ok(file) => Some(file),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    return Err(Usage(
                        "the `--output` file exists; pass `--resume` to continue it, or remove it".to_owned(),
                    ));
                }
                Err(error) => return Err(Usage(format!("couldn't open the `--output` file: {error}"))),
            }
        }
        None => None,
    };
    let kept_failed = finished.failed();
    // The run goes on a thread of its own, so an early end, a failed output or a resumed result
    // that doesn't answer its request, ends the program at once: the run stops, but its reader may
    // be waiting on an input that stays open, such as a pipe whose writer neither writes nor
    // closes it, and nothing can stop a read in progress. `run_notifying` says so only once the
    // results it wrote are flushed, so no byte it took is left in a buffer when the program ends...
    let (sender, ended) = mpsc::channel();
    let stopping_sender = sender.clone();
    let stopping = move |error: &legit_hasher::Error| {
        let _ = stopping_sender.send(Ended::Output(error.to_string()));
    };
    let started = std::thread::Builder::new()
        .name("legit-hasher-run".to_owned())
        .spawn(move || {
            let result = match file {
                Some(file) => legit_hasher::run_notifying(
                    reader,
                    BufWriter::with_capacity(1 << 16, file),
                    &config,
                    &finished,
                    &stopping,
                ),
                None => legit_hasher::run_notifying(
                    reader,
                    BufWriter::new(io::stdout().lock()),
                    &config,
                    &finished,
                    &stopping,
                ),
            };
            let _ = sender.send(Ended::Run(result));
        });
    if let Err(error) = started {
        return Ok(fatal(&legit_hasher::Error::Internal(format!(
            "couldn't start the run: {error}"
        ))));
    }
    Ok(match ended.recv() {
        Ok(Ended::Run(Ok(summary))) => exit(summary, kept_failed),
        Ok(Ended::Run(Err(error))) => fatal(&error),
        Ok(Ended::Output(message)) => {
            eprintln!("legit-hasher: {message}");
            ExitCode::from(2)
        }
        // The run's thread panicked outside any request, before it could say how it ended...
        Err(_) => fatal(&legit_hasher::Error::Internal("the run's thread panicked".to_owned())),
    })
}

fn distance(arguments: &Arguments) -> Result<ExitCode, Usage> {
    let reader = input(arguments)?;
    let max_line_bytes = arguments.max_line_bytes.unwrap_or(DEFAULT_MAX_LINE_BYTES);
    let summary = match &arguments.output {
        Some(path) => match OpenOptions::new().create_new(true).write(true).open(path) {
            Ok(file) => legit_hasher::distances_with_limit(reader, BufWriter::new(file), max_line_bytes),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                return Err(Usage("the `--output` file exists; remove it".to_owned()));
            }
            Err(error) => return Err(Usage(format!("couldn't open the `--output` file: {error}"))),
        },
        None => legit_hasher::distances_with_limit(reader, BufWriter::new(io::stdout().lock()), max_line_bytes),
    };
    Ok(summary.map_or_else(|error| fatal(&error), |summary| exit(summary, 0)))
}

fn info(arguments: &Arguments) -> Result<ExitCode, Usage> {
    #[cfg_attr(not(feature = "serve"), allow(unused_mut))]
    let mut info = Info::detect(
        Settings {
            timings: false,
            max_pixels: arguments.max_pixels,
            max_text_bytes: arguments.max_text_bytes,
        },
        arguments.max_line_bytes.unwrap_or(DEFAULT_MAX_LINE_BYTES),
    );
    #[cfg(feature = "serve")]
    if let (Some(serve), Some(user_agent)) = (info.serve.as_mut(), &arguments.user_agent) {
        legit_hasher::serve::FetchPolicy::new()
            .with_user_agent(user_agent)
            .map_err(|message| Usage(format!("`--user-agent`: {message}")))?;
        serve.user_agent = Some(user_agent.clone());
    }
    let json = serde_json::to_string_pretty(&info).map_err(|error| Usage(error.to_string()))?;
    let mut stdout = io::stdout().lock();
    if writeln!(stdout, "{json}").is_err() {
        return Ok(ExitCode::from(2));
    }
    Ok(ExitCode::SUCCESS)
}
