//! Decoding PNG and JPEG files to luma, with the `image` feature.

use std::io::Cursor;

use image::{ImageReader, Limits};

use crate::{Error, LumaBuf, Result};

/// The widest or tallest file [`decode_luma_v1`] decodes: 16,384 pixels.
pub const DECODE_MAX_DIMENSION: u32 = 16_384;

/// The most memory the decoder may allocate for one file: 256 MiB.
pub const DECODE_MAX_ALLOC: u64 = 256 * 1024 * 1024;

/// The longest file [`decode_luma_v1`] reads: 64 MiB. The JPEG decoder copies its whole input
/// before it applies any other limit, so a longer file is refused before decoding starts.
pub const DECODE_MAX_INPUT: usize = 64 * 1024 * 1024;

/// Decode a PNG or JPEG file and convert it to luma with [`luma_v1`](crate::luma_v1).
///
/// The format is read from the bytes, not a file name. The file is decoded by the `image` crate,
/// converted to 8-bit RGB with its `to_rgb8`, then to luma with the v1 formula; alpha is ignored,
/// and an 8-bit greyscale file keeps its values. Orientation metadata isn't applied.
///
/// The limits bound what a hostile file can make the decoder allocate: the file may be at most
/// [`DECODE_MAX_INPUT`] bytes, a side at most [`DECODE_MAX_DIMENSION`] pixels, **and** the decoder
/// may allocate at most [`DECODE_MAX_ALLOC`] bytes. The last limit bounds the area too: the
/// decoded pixels must fit in it, so an 8-bit RGB file can have at most about 89 megapixels, such
/// as 11,000×8,000, even though 12,000×8,000 is within the side limit. A file over any limit is an
/// error before its pixels are read. To hash a larger image, decode it yourself and pass the RGB
/// to [`LumaBuf::from_rgb8_v1`] or the luma to [`Luma::new`](crate::Luma::new). The RGB copy and
/// the luma image come on top, at most four bytes for each pixel the limits allow.
///
/// Decoding isn't a validity check: a truncated JPEG may decode with its missing part filled in,
/// and hash without an error.
///
/// The hash definitions start from pixels. A PNG decodes to the same pixels everywhere, but a
/// JPEG decoder may round differently from another, or from a later version of itself, so a hash
/// of a JPEG file can move by a few bits when the `image` crate changes.
///
/// # Errors
///
/// Returns [`Error::Decode`] when the bytes aren't a PNG or JPEG file, are damaged, or are over
/// the limits.
pub fn decode_luma_v1(bytes: &[u8]) -> Result<LumaBuf> {
    if bytes.len() > DECODE_MAX_INPUT {
        return Err(Error::Decode(format!(
            "the file is `{}` bytes; at most `{DECODE_MAX_INPUT}` are read",
            bytes.len()
        )));
    }
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|error| Error::Decode(error.to_string()))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(DECODE_MAX_DIMENSION);
    limits.max_image_height = Some(DECODE_MAX_DIMENSION);
    limits.max_alloc = Some(DECODE_MAX_ALLOC);
    reader.limits(limits);
    let image = reader.decode().map_err(|error| Error::Decode(error.to_string()))?;
    let rgb = image.into_rgb8();
    LumaBuf::from_rgb8_v1(rgb.width(), rgb.height(), rgb.as_raw())
}
