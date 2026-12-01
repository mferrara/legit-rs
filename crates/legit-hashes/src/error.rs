//! The crate's error type.

use std::fmt;

use crate::Algorithm;

/// The result of a fallible operation in this crate.
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// What went wrong. Every failure in this crate, bad input included, is one of these; nothing
/// panics.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// An image or resize target with a width or height of 0.
    ZeroDimension {
        /// The width given.
        width: u32,
        /// The height given.
        height: u32,
    },
    /// An image or resize target wider or taller than [`MAX_DIMENSION`](crate::MAX_DIMENSION), or
    /// on a 32-bit target, one with more pixels than a buffer can hold.
    DimensionTooLarge {
        /// The width given.
        width: u32,
        /// The height given.
        height: u32,
    },
    /// A pixel buffer whose length doesn't match its width and height.
    BufferLength {
        /// The length the width, height and channel count call for.
        expected: usize,
        /// The length given.
        actual: usize,
    },
    /// Image hashing asked of an algorithm that hashes text.
    NotAnImageAlgorithm(Algorithm),
    /// Two hashes compared across algorithms or versions.
    AlgorithmMismatch {
        /// The algorithm of the hash compared from.
        left: Algorithm,
        /// The algorithm of the hash compared to.
        right: Algorithm,
    },
    /// An algorithm id that this version of the crate doesn't know.
    UnknownAlgorithm(String),
    /// A hash string without the `:` between the algorithm id and the hex.
    MissingSeparator,
    /// Hex or bytes of the wrong length for the algorithm.
    WrongLength {
        /// The algorithm the value was read for.
        algorithm: Algorithm,
        /// The length the algorithm needs, in hex digits or bytes as the input is.
        expected: usize,
        /// The length given.
        actual: usize,
    },
    /// A hex string with a character that isn't a hex digit.
    InvalidHex,
    /// An integer form asked of an algorithm whose hashes aren't 64 bits wide.
    NoIntegerForm {
        /// The algorithm of the hash.
        algorithm: Algorithm,
    },
    /// A chunk count outside `1..=bits`.
    ChunkCount {
        /// The count asked for.
        count: u32,
        /// The width of the hash in bits.
        bits: u32,
    },
    /// A shingle size of 0.
    ShingleSize,
    /// An encoded image that couldn't be decoded, or that is over the decoder limits.
    #[cfg(feature = "image")]
    Decode(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimension { width, height } => {
                write!(
                    f,
                    "`{width}x{height}` has a side of 0; width and height must be at least 1"
                )
            }
            Self::DimensionTooLarge { width, height } => write!(
                f,
                "`{width}x{height}` is too large; width and height must be at most `{}`",
                crate::MAX_DIMENSION
            ),
            Self::BufferLength { expected, actual } => {
                write!(
                    f,
                    "the pixel buffer holds `{actual}` bytes; its size calls for `{expected}`"
                )
            }
            Self::NotAnImageAlgorithm(algorithm) => write!(f, "`{algorithm}` hashes text, not images"),
            Self::AlgorithmMismatch { left, right } => {
                write!(
                    f,
                    "can't compare hashes of different algorithms, `{left}` and `{right}`"
                )
            }
            Self::UnknownAlgorithm(id) => write!(f, "`{id}` isn't a known hash algorithm"),
            Self::MissingSeparator => f.write_str("a hash is written `<algorithm>:<hex>`; the `:` is missing"),
            Self::WrongLength { algorithm, actual, .. } => write!(
                f,
                "`{algorithm}` hashes are `{}` hex digits or `{}` bytes long, not `{actual}`",
                algorithm.bits() / 4,
                algorithm.bits() / 8
            ),
            Self::InvalidHex => f.write_str("the hash holds a character that isn't a hex digit"),
            Self::NoIntegerForm { algorithm } => {
                write!(
                    f,
                    "`{algorithm}` hashes aren't 64 bits wide, so they have no integer form"
                )
            }
            Self::ChunkCount { count, bits } => {
                write!(f, "can't split `{bits}` bits into `{count}` chunks; use 1 to `{bits}`")
            }
            Self::ShingleSize => f.write_str("a shingle must be at least 1 character long"),
            #[cfg(feature = "image")]
            Self::Decode(message) => write!(f, "couldn't decode the image: {message}"),
        }
    }
}

impl std::error::Error for Error {}
