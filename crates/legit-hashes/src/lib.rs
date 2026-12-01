//! Similarity hashes of images and text that stay the same once stored: each algorithm is a
//! written, versioned definition whose output never changes.
//!
//! A plain Rust library with no framework dependency. It computes a [`Hash`](struct@Hash),
//! compares two with [`Hash::distance`], and splits one into [`Hash::chunks`], index keys for
//! finding near matches in a database.
//!
//! - Images: [`average_v1`], [`difference_v1`] and [`perceptual_v1`] hash a [`Luma`] image, an
//!   8-bit greyscale view; [`LumaBuf::from_rgb8_v1`] converts RGB. With the `image` feature,
//!   [`decode_luma_v1`] and [`Algorithm::hash_encoded`] read PNG and JPEG files.
//! - Text: [`simhash_v1`] hashes weighted features, such as the words from [`words_v1`] or the
//!   shingles from [`shingles_v1`].
//!
//! ```
//! use legit_hashes::{Hash, Luma, perceptual_v1, simhash_v1, words_v1};
//!
//! let pixels: Vec<u8> = (0..64 * 48).map(|i| (i % 64 * 4) as u8).collect();
//! let image = perceptual_v1(Luma::new(64, 48, &pixels)?);
//!
//! let text = simhash_v1(words_v1("A plain Rust library").map(|word| (word, 1)));
//!
//! // Store the string form; it names the algorithm and its version...
//! let stored = image.to_string();
//! assert!(stored.starts_with("perceptual-v1:"));
//! assert_eq!(stored.parse::<Hash>()?.distance(&image)?, 0);
//!
//! // ...and hashes of different algorithms don't compare.
//! assert!(image.distance(&text).is_err());
//! # Ok::<(), legit_hashes::Error>(())
//! ```
//!
//! Every hashing function and [`Algorithm`] variant names its version. A released definition never
//! changes its output; a change ships as a new version beside the old one. Nothing is called
//! "latest" or "default", so upgrading the crate never changes what an application stores.
//!
//! Features:
//!
//! - `image`: [`decode_luma_v1`] and [`Algorithm::hash_encoded`], decoding PNG and JPEG with the
//!   `image` crate.
//! - `serde`: `Serialize` and `Deserialize` for [`Hash`](struct@Hash) and [`Algorithm`], as
//!   their string forms.

#![forbid(unsafe_code)]

mod algorithm;
#[cfg(feature = "image")]
mod decode;
mod error;
mod hash;
mod image_hash;
mod luma;
mod perceptual;
#[cfg(feature = "serde")]
mod serde_support;
mod simhash;

pub use algorithm::Algorithm;
#[cfg(feature = "image")]
pub use decode::{DECODE_MAX_ALLOC, DECODE_MAX_DIMENSION, DECODE_MAX_INPUT, decode_luma_v1};
pub use error::{Error, Result};
pub use hash::Hash;
pub use image_hash::{average_v1, difference_v1};
pub use luma::{Luma, LumaBuf, MAX_DIMENSION, luma_v1};
pub use perceptual::perceptual_v1;
pub use simhash::{ShinglesV1, SimHashV1, WordsV1, shingles_v1, simhash_v1, words_v1};

/// The README's examples, compiled and run as doctests. One reads a file, so they need `image`.
#[cfg(all(doctest, feature = "image"))]
#[doc = include_str!("../README.md")]
struct ReadmeDoctests;
