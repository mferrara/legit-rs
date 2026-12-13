//! Resuming a batch: which requests an earlier run's output already answers, and whether it
//! answers what the input asks now.

use std::collections::HashMap;
use std::collections::hash_map::Entry as MapEntry;
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::hash::Hasher;
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use siphasher::sip::SipHasher24 as SipHasher64;
use siphasher::sip128::{Hasher128, SipHasher24};

use crate::request::{Entry, Id};
use crate::{DEFAULT_MAX_LINE_BYTES, Error, FORMAT, MAX_DEFINITIONS, RUNNER, Tokens};

/// What a result line may take beyond its request's line: the definitions' values and keys, and
/// the messages, all bounded by the request's limits. A result never echoes more of its request
/// than the request's own line held, so a result line of a request within `--max-line-bytes` is
/// at most that plus this.
pub const RESULT_LINE_MARGIN: usize = 1 << 20;

/// The requests an earlier run already answered, by id, read from its output file, with what each
/// answered, so a resumed request can be checked against it.
///
/// It holds a 128-bit hash of each id, a 64-bit fingerprint of the definitions its result
/// answered, and the line it's on: about 64 bytes a request in memory, so a million finished
/// requests take about 64 MB.
#[derive(Debug, Default, Clone)]
pub struct Finished {
    path: PathBuf,
    answers: HashMap<u128, Kept>,
    kept: u64,
    failed: u64,
    torn: bool,
    retried: u64,
}

/// One kept result line: the line, and for a success, what it answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Kept {
    /// The fingerprint of the success's definitions, as [`answered`] computes it; `0` for an
    /// error line.
    fingerprint: u64,
    /// The line, counting from 1, in the low 47 bits; whether it's a success in bit 47; and in
    /// the top 16, which of its hash entries gave an error, entry `i` in bit `48 + i`.
    packed: u64,
}

const LINE_BITS: u32 = 47;
const SUCCESS_BIT: u64 = 1 << LINE_BITS;

impl Kept {
    fn error(line: u64) -> Self {
        Self {
            fingerprint: 0,
            packed: line & (SUCCESS_BIT - 1),
        }
    }

    fn success(line: u64, fingerprint: u64, errors: u16) -> Self {
        Self {
            fingerprint,
            packed: (line & (SUCCESS_BIT - 1)) | SUCCESS_BIT | (u64::from(errors) << 48),
        }
    }

    /// The same line, moved to `line` of the output.
    const fn at(self, line: u64) -> Self {
        Self {
            fingerprint: self.fingerprint,
            packed: (self.packed & !(SUCCESS_BIT - 1)) | (line & (SUCCESS_BIT - 1)),
        }
    }

    const fn line(self) -> u64 {
        self.packed & (SUCCESS_BIT - 1)
    }

    const fn is_success(self) -> bool {
        self.packed & SUCCESS_BIT != 0
    }

    const fn errors(self) -> u16 {
        (self.packed >> 48) as u16
    }
}

/// What resuming makes of one request of the input.
#[derive(Debug)]
pub(crate) enum Resumed {
    /// The output has no result for it: run it.
    Run,
    /// The output already answers it: skip it.
    Skip,
    /// The output holds a result for its id that answers other definitions: stop the run.
    Mismatch(Error),
}

/// A result line, as resuming reads it: every field a result line has, and no other.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResultLine {
    format: u64,
    id: Value,
    line: Option<u64>,
    status: String,
    error_type: Option<String>,
    #[expect(dead_code, reason = "read only to accept the field")]
    error: Option<IgnoredAny>,
    #[expect(dead_code, reason = "read only to accept the field")]
    detected_format: Option<IgnoredAny>,
    #[expect(dead_code, reason = "read only to accept the field")]
    width: Option<IgnoredAny>,
    #[expect(dead_code, reason = "read only to accept the field")]
    height: Option<IgnoredAny>,
    #[expect(dead_code, reason = "read only to accept the field")]
    source: Option<IgnoredAny>,
    #[expect(dead_code, reason = "read only to accept the field")]
    decode: Option<IgnoredAny>,
    runner: RunnerLine,
    hashes: Option<Vec<HashLine>>,
    #[expect(dead_code, reason = "read only to accept the field")]
    timings: Option<IgnoredAny>,
}

/// A result's `runner`: only its name is read, since its releases differ from one version to the
/// next.
#[derive(Deserialize)]
struct RunnerLine {
    name: String,
}

/// One entry of a result's `hashes`: every field an entry has, and no other.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HashLine {
    id: String,
    shingle: Option<u32>,
    tokens: Option<String>,
    value: Option<IgnoredAny>,
    #[expect(dead_code, reason = "read only to accept the field")]
    quality: Option<IgnoredAny>,
    #[expect(dead_code, reason = "read only to accept the field")]
    empty: Option<IgnoredAny>,
    chunk_keys: Option<Vec<IgnoredAny>>,
    band_keys: Option<Vec<IgnoredAny>>,
    error_type: Option<IgnoredAny>,
    #[expect(dead_code, reason = "read only to accept the field")]
    error: Option<IgnoredAny>,
    #[expect(dead_code, reason = "read only to accept the field")]
    time_us: Option<IgnoredAny>,
}

/// One hash entry as a resumed request is compared with it: its id, and for an entry that gave a
/// value, the parameters the result reports.
struct Answered<'a> {
    id: &'a str,
    parameters: Option<Parameters>,
}

/// The parameters a hash entry with a value reports: a text definition's `tokens` or `shingle`,
/// and how many chunk or band keys it returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Parameters {
    tokens: Option<Tokens>,
    chunk_keys: Option<u32>,
    band_keys: Option<u32>,
}

impl Finished {
    /// Read the output of an earlier run at `path`, ready to append to, holding its lines to
    /// [`DEFAULT_MAX_LINE_BYTES`] plus [`RESULT_LINE_MARGIN`]: [`Finished::load_with_limit`] with
    /// that limit.
    ///
    /// # Errors
    ///
    /// As [`Finished::load_with_limit`].
    pub fn load(path: &Path, retry_failed: bool) -> Result<Self, Error> {
        Self::load_with_limit(path, retry_failed, DEFAULT_MAX_LINE_BYTES)
    }

    /// Read the output of an earlier run at `path`, ready to append to, whose requests were held
    /// to `max_line_bytes`.
    ///
    /// Every complete result line counts as finished, successful or failed. Each must be this
    /// runner's: a result line of [`FORMAT`] whose `runner.name` is this runner's, with no field a
    /// result doesn't have, a success with its `hashes` and an error with its `error_type`. A
    /// success's hash entries are kept as a fingerprint, so a request skipped because of it can be
    /// checked against it ([`run`](crate::run) does). A last line without its newline, which a
    /// killed process can leave, isn't trusted: the file is cut back to the end of the line before
    /// it, and that request runs again. With `retry_failed`, the lines of failed requests are
    /// removed from the file too, and those requests run again; the kept lines are written to a
    /// temporary file beside the output, named for it and this process, which then replaces it. A
    /// missing file is an empty one.
    ///
    /// No line longer than `max_line_bytes` plus [`RESULT_LINE_MARGIN`], newline not counted, is
    /// read: more than a result of any request within `max_line_bytes` takes.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Io`] when the file can't be read or rewritten; [`Error::NotAResult`] when
    /// a complete line isn't a result line, holds a field a result line doesn't have, or has no
    /// usable `id` or `line`; [`Error::NotResumable`] when a line is a result line of another
    /// format, another runner, or one this runner never writes, or is longer than the limit; and,
    /// with `retry_failed`, [`Error::ResumeInProgress`] when a temporary file of an earlier retry
    /// of this output is still beside it. Nothing is changed on an error, and no temporary file is
    /// left behind.
    pub fn load_with_limit(path: &Path, retry_failed: bool, max_line_bytes: usize) -> Result<Self, Error> {
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(Error::io("couldn't open the output", error)),
        };
        let limit = max_line_bytes.saturating_add(RESULT_LINE_MARGIN);
        if !retry_failed {
            let (finished, good_length) = Self::read(file, path, limit, None)?;
            if finished.torn {
                cut(path, good_length)?;
            }
            return Ok(finished);
        }
        if let Some(other) = earlier_retry(path)? {
            return Err(Error::ResumeInProgress { path: other });
        }
        let rewrite_path = rewrite_path(path, std::process::id());
        let rewrite = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&rewrite_path)
            .map_err(|error| Error::io("couldn't create the retry's temporary file beside the output", error))?;
        let rewritten =
            Self::read(file, path, limit, Some((BufWriter::new(rewrite), &rewrite_path))).and_then(|(finished, _)| {
                fs::rename(&rewrite_path, path)
                    .map_err(|error| Error::io("couldn't replace the output with the retry's temporary file", error))?;
                Ok(finished)
            });
        if rewritten.is_err() {
            // The output itself is untouched until the rename, which either happened or didn't...
            let _ = fs::remove_file(&rewrite_path);
        }
        rewritten
    }

    /// Read every line of `file`, the output at `path`, writing the kept ones to `rewrite` when
    /// given and syncing it. Returns what was read and the length of the complete lines read.
    fn read(
        file: File,
        path: &Path,
        limit: usize,
        rewrite: Option<(BufWriter<File>, &Path)>,
    ) -> Result<(Self, u64), Error> {
        let mut finished = Self {
            path: path.to_path_buf(),
            ..Self::default()
        };
        let mut reader = BufReader::new(file);
        let (mut rewrite, rewrite_path) = rewrite.unzip();
        let rewrite_failed = |error| {
            let what = if rewrite_path.is_some() {
                "couldn't write the retry's temporary file"
            } else {
                "couldn't write the output"
            };
            Error::io(what, error)
        };
        let mut good_length = 0u64;
        let mut line = Vec::new();
        let mut number = 0u64;
        loop {
            line.clear();
            // Saturating, as `limit` may be as large as `usize` holds.
            let read = (&mut reader)
                .take((limit as u64).saturating_add(1))
                .read_until(b'\n', &mut line)
                .map_err(|error| Error::io("couldn't read the output", error))?;
            if read == 0 {
                break;
            }
            number += 1;
            if line.last() != Some(&b'\n') {
                if read > limit {
                    return Err(Error::NotResumable {
                        path: path.to_path_buf(),
                        line: number,
                        reason: format!(
                            "it's longer than `{limit}` bytes, more than a result of a request within \
                             `--max-line-bytes` takes; give the `--max-line-bytes` the output was made with"
                        ),
                    });
                }
                finished.torn = true;
                break;
            }
            let (key, kept, failed) = parse(&line, path, number)?;
            if failed {
                if rewrite.is_some() {
                    finished.retried += 1;
                    continue;
                }
                finished.failed += 1;
            }
            // The line it will be on in the output a mismatch names: the rewritten file's, after a
            // retry removed the failures before it, and the line read otherwise, as every line read
            // before it was kept.
            let kept = kept.at(finished.kept + 1);
            match finished.answers.entry(key) {
                MapEntry::Vacant(vacant) => {
                    vacant.insert(kept);
                }
                // The same id twice, which a request should never give: a success is what a
                // resumed request is checked against...
                MapEntry::Occupied(mut occupied) => {
                    if !occupied.get().is_success() && kept.is_success() {
                        occupied.insert(kept);
                    }
                }
            }
            finished.kept += 1;
            good_length += read as u64;
            if let Some(rewrite) = &mut rewrite {
                rewrite.write_all(&line).map_err(rewrite_failed)?;
            }
        }
        if let Some(rewrite) = rewrite {
            let file = rewrite
                .into_inner()
                .map_err(|error| rewrite_failed(error.into_error()))?;
            file.sync_all().map_err(rewrite_failed)?;
        }
        Ok((finished, good_length))
    }

    /// What resuming makes of the request with this resume key, which asks for `definitions`, or
    /// for nothing when it couldn't be read; `input_line` is its line of the input. A request the
    /// output answers with a success is skipped only when that success answers the same
    /// definitions; one answered with an error is skipped as it is.
    pub(crate) fn resumed(&self, key: u128, definitions: Option<&[Entry]>, id: &str, input_line: u64) -> Resumed {
        let Some(kept) = self.answers.get(&key).copied() else {
            return Resumed::Run;
        };
        if !kept.is_success() {
            return Resumed::Skip;
        }
        let reason = match definitions {
            Some(definitions) if asked(definitions, kept.errors()) == kept.fingerprint => return Resumed::Skip,
            Some(_) => format!(
                "it's the result for the id {id}, which line {input_line} of the input asks with other definitions \
                 than it answers"
            ),
            None => format!(
                "it's a success for the id {id}, and the request at line {input_line} of the input with that id \
                 can't be read now"
            ),
        };
        Resumed::Mismatch(Error::ResumeMismatch {
            path: self.path.clone(),
            line: kept.line(),
            reason,
        })
    }

    /// How many result lines were kept.
    #[must_use]
    pub const fn kept(&self) -> u64 {
        self.kept
    }

    /// How many of the kept result lines are failures: a request-level error, or an error on any
    /// definition. Always `0` after `retry_failed`, which keeps none.
    #[must_use]
    pub const fn failed(&self) -> u64 {
        self.failed
    }

    /// Whether the file ended in a torn line, which was cut away.
    #[must_use]
    pub const fn was_torn(&self) -> bool {
        self.torn
    }

    /// How many failed results were removed to run again.
    #[must_use]
    pub const fn retried(&self) -> u64 {
        self.retried
    }
}

/// Read one complete result line, `number` of the output at `path`: its resume key, what it
/// answered, and whether it's a failure.
fn parse(line: &[u8], path: &Path, number: u64) -> Result<(u128, Kept, bool), Error> {
    let not_a_result = || Error::NotAResult {
        path: path.to_path_buf(),
        line: number,
    };
    let not_resumable = |reason: String| Error::NotResumable {
        path: path.to_path_buf(),
        line: number,
        reason,
    };
    let parsed: ResultLine = serde_json::from_slice(line).map_err(|_| not_a_result())?;
    if parsed.format != u64::from(FORMAT) {
        // Nothing read from the line is quoted, its format included: only this runner's own...
        return Err(not_resumable(format!(
            "it's a result of another format, and this runner writes format `{FORMAT}`"
        )));
    }
    if parsed.runner.name != RUNNER.name {
        return Err(not_resumable(format!(
            "it was written by another program, not `{}`",
            RUNNER.name
        )));
    }
    let key = match (Id::from_json(&parsed.id), parsed.line) {
        (Some(id), _) => key(&id.to_string()),
        (None, Some(line)) if parsed.id.is_null() => key(&format!("line:{line}")),
        _ => return Err(not_a_result()),
    };
    match (parsed.status.as_str(), parsed.error_type, parsed.hashes) {
        ("error", Some(_), None) => Ok((key, Kept::error(number), true)),
        ("success", None, Some(hashes)) if !hashes.is_empty() && hashes.len() <= MAX_DEFINITIONS => {
            let mut answers = Vec::with_capacity(hashes.len());
            let mut errors = 0u16;
            for (index, hash) in hashes.iter().enumerate() {
                let parameters = match (&hash.value, &hash.error_type) {
                    (Some(_), None) => Some(Parameters {
                        tokens: match (hash.tokens.as_deref(), hash.shingle) {
                            (None, None) => None,
                            (Some("words"), None) => Some(Tokens::Words),
                            (None, Some(size)) => Some(Tokens::Shingles(size)),
                            _ => {
                                return Err(not_resumable(format!(
                                    "`hashes[{index}]` gives `tokens` and `shingle` this runner never writes"
                                )));
                            }
                        },
                        chunk_keys: count(hash.chunk_keys.as_ref()),
                        band_keys: count(hash.band_keys.as_ref()),
                    }),
                    (None, Some(_)) => {
                        errors |= 1 << index;
                        None
                    }
                    _ => {
                        let has = if hash.value.is_some() {
                            "both a `value` and"
                        } else {
                            "neither a `value` nor"
                        };
                        return Err(not_resumable(format!(
                            "`hashes[{index}]` has {has} an `error_type`, where an entry has one of them"
                        )));
                    }
                };
                answers.push(Answered {
                    id: &hash.id,
                    parameters,
                });
            }
            Ok((key, Kept::success(number, fingerprint(&answers), errors), errors != 0))
        }
        _ => Err(not_resumable(
            "it's neither a success with 1 to 16 `hashes` nor an error with an `error_type`".to_owned(),
        )),
    }
}

/// The number of keys in a list of them.
fn count(keys: Option<&Vec<IgnoredAny>>) -> Option<u32> {
    keys.map(|keys| u32::try_from(keys.len()).unwrap_or(u32::MAX))
}

/// The fingerprint of what a request's `definitions` would be answered with, entry for entry, by a
/// result whose entries in `errors` gave an error: the same as [`fingerprint`] of that result's
/// entries when it answers these definitions. An entry the request can't run, its parameters
/// refused, never matches an entry that gave a value.
fn asked(definitions: &[Entry], errors: u16) -> u64 {
    let answers: Vec<Answered<'_>> = definitions
        .iter()
        .enumerate()
        .map(|(index, entry)| Answered {
            id: &entry.id,
            parameters: match (&entry.plan, index < 16 && errors & (1 << index) != 0) {
                (_, true) => None,
                (Ok(plan), false) => Some(Parameters {
                    tokens: plan.tokens,
                    chunk_keys: plan.chunk_keys,
                    band_keys: plan.band_keys,
                }),
                // No result entry gives a value with no parameters at all and a zero count...
                (Err(_), false) => Some(Parameters {
                    tokens: None,
                    chunk_keys: Some(0),
                    band_keys: Some(0),
                }),
            },
        })
        .collect();
    fingerprint(&answers)
}

/// A 64-bit hash of a list of hash entries as they're compared: how many there are, and for each
/// its id and, when it gave a value, its parameters.
fn fingerprint(answers: &[Answered<'_>]) -> u64 {
    let mut hasher = SipHasher64::new_with_keys(0, 0);
    hasher.write_u64(answers.len() as u64);
    for answer in answers {
        hasher.write_u64(answer.id.len() as u64);
        hasher.write(answer.id.as_bytes());
        let Some(parameters) = answer.parameters else {
            hasher.write_u8(0);
            continue;
        };
        hasher.write_u8(1);
        match parameters.tokens {
            None => hasher.write_u8(0),
            Some(Tokens::Words) => hasher.write_u8(1),
            Some(Tokens::Shingles(size)) => {
                hasher.write_u8(2);
                hasher.write_u32(size);
            }
        }
        for keys in [parameters.chunk_keys, parameters.band_keys] {
            match keys {
                None => hasher.write_u8(0),
                Some(count) => {
                    hasher.write_u8(1);
                    hasher.write_u32(count);
                }
            }
        }
    }
    hasher.finish()
}

/// Cut the output at `path` back to `length`, the end of its last complete line.
fn cut(path: &Path, length: u64) -> Result<(), Error> {
    OpenOptions::new()
        .write(true)
        .open(path)
        .and_then(|file| file.set_len(length))
        .map_err(|error| Error::io("couldn't cut the torn last line of the output", error))
}

/// The name every temporary file of a retry of the output at `path` starts with: its own name
/// plus `.resume-tmp`.
fn rewrite_prefix(path: &Path) -> OsString {
    let mut name = path.file_name().map(std::ffi::OsStr::to_os_string).unwrap_or_default();
    name.push(".resume-tmp");
    name
}

/// Where a retry by process `pid` writes the output at `path` before it replaces it: beside it,
/// named for it and the process.
fn rewrite_path(path: &Path, pid: u32) -> PathBuf {
    let mut name = rewrite_prefix(path);
    name.push(format!(".{pid}"));
    path.with_file_name(name)
}

/// A temporary file an earlier retry of the output at `path` left beside it, or that another
/// retry is writing now: one named for the output, with any process id, or with none, as before
/// 0.1.11.
fn earlier_retry(path: &Path) -> Result<Option<PathBuf>, Error> {
    let prefix = rewrite_prefix(path);
    let prefix = prefix.as_encoded_bytes();
    let directory = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let entries = fs::read_dir(directory).map_err(|error| Error::io("couldn't list the output's directory", error))?;
    for entry in entries {
        let entry = entry.map_err(|error| Error::io("couldn't list the output's directory", error))?;
        let name = entry.file_name();
        let name = name.as_encoded_bytes();
        let ours = name.strip_prefix(prefix).is_some_and(|rest| {
            rest.is_empty()
                || rest
                    .strip_prefix(b".")
                    .is_some_and(|pid| pid.iter().all(u8::is_ascii_digit))
        });
        if ours {
            return Ok(Some(path.with_file_name(entry.file_name())));
        }
    }
    Ok(None)
}

/// The resume key of an id printed as JSON, or of `line:N` for a line without one.
pub(crate) fn key(text: &str) -> u128 {
    let mut hasher = SipHasher24::new_with_keys(0, 0);
    hasher.write(text.as_bytes());
    hasher.finish128().as_u128()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kept_line_packs_its_line_success_and_errors() {
        let kept = Kept::success(12_345, 7, 0b1000_0000_0000_0101);
        assert_eq!(
            (kept.line(), kept.is_success(), kept.errors()),
            (12_345, true, 0b1000_0000_0000_0101)
        );
        let moved = kept.at(3);
        assert_eq!(
            (moved.line(), moved.is_success(), moved.errors(), moved.fingerprint),
            (3, true, 0b1000_0000_0000_0101, 7)
        );
        let kept = Kept::error(9);
        assert_eq!((kept.line(), kept.is_success(), kept.errors()), (9, false, 0));
        assert_eq!(kept.at(2), Kept::error(2));
        assert_eq!(size_of::<(u128, Kept)>(), 32);
    }

    #[test]
    fn a_request_matches_the_fingerprint_of_its_own_result() {
        let line = br#"{"id":1,"text":"a b c","options":{"format":1,"definitions":[{"id":"minhash-v1","shingle":3,"band_keys":16},{"id":"simhash-v1","tokens":"words"},{"id":"pdq-v1","chunk_keys":4},{"id":"nope-v1"}]}}"#;
        let request = crate::Request::from_json(line).expect("valid");
        let outcome = crate::hash(&request, crate::Settings::default());
        let (_, kept, failed) = parse(outcome.to_json().as_bytes(), Path::new("out"), 3).expect("resumable");
        assert!(
            failed,
            "two entries failed: an image definition on text, and an unknown one"
        );
        assert_eq!(kept.errors(), 0b1100);
        assert_eq!(asked(&request.options.definitions, kept.errors()), kept.fingerprint);
    }
}
