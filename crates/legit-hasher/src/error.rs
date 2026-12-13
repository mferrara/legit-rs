//! The crate's error type: what stops a whole run. A bad request never does; it gets an error
//! result instead.

use std::fmt;
use std::path::PathBuf;

/// The result of a fallible operation in this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What stopped a run.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// Reading the input, writing the output, or reading the output being resumed failed.
    Io {
        /// What was being done, such as "couldn't write the output".
        context: String,
        /// The underlying error.
        source: std::io::Error,
    },
    /// The output file being resumed holds a complete line that isn't a result line.
    NotAResult {
        /// The output file.
        path: PathBuf,
        /// The line, counting from 1.
        line: u64,
    },
    /// The runner itself failed, such as a thread that panicked outside any request.
    Internal(String),
    /// The output file being resumed holds a result line this run can't resume from: a result of
    /// another format or another program, one this runner never writes, or a line longer than
    /// the limit. Found before any request runs.
    NotResumable {
        /// The output file.
        path: PathBuf,
        /// The line, counting from 1.
        line: u64,
        /// What's wrong with it.
        reason: String,
    },
    /// The output file being resumed holds a success for a request's id that answers other
    /// definitions than the request asks now, or a success for a request that can't be read now:
    /// it was made from another input. Found when that request is read, so the results written
    /// before it stand.
    ResumeMismatch {
        /// The output file.
        path: PathBuf,
        /// The line of the output, counting from 1, as the output is when the error is returned:
        /// with `retry_failed`, the line of the rewritten file, without the failed lines removed.
        line: u64,
        /// Which request, and what differs.
        reason: String,
    },
    /// A retry of failed results found the temporary file of another retry of the same output
    /// beside it: one still running, or one stopped before it finished.
    ResumeInProgress {
        /// The temporary file.
        path: PathBuf,
    },
}

impl Error {
    pub(crate) fn io(context: impl Into<String>, source: std::io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { context, source } => write!(f, "{context}: {source}"),
            Self::NotAResult { path, line } => write!(
                f,
                "line {line} of `{}` isn't a result line, so it can't be resumed; check the file is this runner's output",
                path.display()
            ),
            Self::Internal(message) => write!(f, "the runner failed: {message}"),
            Self::NotResumable { path, line, reason } => {
                write!(f, "line {line} of `{}` can't be resumed: {reason}", path.display())
            }
            Self::ResumeMismatch { path, line, reason } => write!(
                f,
                "line {line} of `{}` doesn't answer what is asked now: {reason}; resume an output only with the input \
                 and definitions that made it",
                path.display()
            ),
            Self::ResumeInProgress { path } => write!(
                f,
                "`{}` is the temporary file of another `--retry-failed` of this output: one may be running, or an \
                 earlier one was stopped before it finished; once sure none is running, delete it and retry",
                path.display()
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}
