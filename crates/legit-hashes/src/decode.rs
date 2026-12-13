//! Decoding PNG and JPEG files, and GIF files with the `gif` feature, to luma or RGBA, with the
//! `image` feature.

use std::io::Cursor;

use image::{DynamicImage, ImageFormat, ImageReader, Limits};

use crate::{Error, LumaBuf, Result, RgbaBuf};

/// The widest or tallest file [`decode_luma_v1`] decodes: 16,384 pixels.
pub const DECODE_MAX_DIMENSION: u32 = 16_384;

/// The allocation limit this crate gives the `image` crate for decoding one file: 256 MiB. The
/// JPEG decoder's copy of its input and this crate's own conversion buffers come on top.
pub const DECODE_MAX_ALLOC: u64 = 256 * 1024 * 1024;

/// The longest file [`decode_luma_v1`] reads: 64 MiB. The JPEG decoder copies its whole input
/// before it applies any other limit, so a longer file is refused before decoding starts.
pub const DECODE_MAX_INPUT: usize = 64 * 1024 * 1024;

/// Decode a PNG or JPEG file, or with the `gif` feature a GIF file, and convert it to luma with
/// [`luma_v1`](crate::luma_v1).
///
/// The format is read from the bytes, not a file name. The crate decodes only the formats it
/// names, whatever formats of the `image` crate another dependency turns on: any other file is an
/// error. The file is decoded by the `image` crate, converted to 8-bit RGB with its `to_rgb8`, then
/// to luma with the v1 formula; alpha is ignored, and an 8-bit grayscale file keeps its values. Orientation metadata isn't applied. A GIF gives
/// the pixels [`decode_rgba_v1`] describes, its first frame on its screen, and its alpha is ignored
/// like any other: a transparent pixel counts as the colour it has there.
///
/// The limits bound what a hostile file can make the decoder allocate: the file may be at most
/// [`DECODE_MAX_INPUT`] bytes, a side at most [`DECODE_MAX_DIMENSION`] pixels, **and** the decoder
/// is held to an allocation limit of [`DECODE_MAX_ALLOC`] bytes. The last limit bounds the area
/// too: the decoded pixels must fit in it, so an 8-bit RGB file can have at most about 89
/// megapixels, such as 11,000×8,000, even though 12,000×8,000 is within the side limit. A file over
/// any limit is an error before its pixels are read. To hash a larger image, decode it yourself and
/// pass the RGB to [`LumaBuf::from_rgb8_v1`] or the luma to [`Luma::new`](crate::Luma::new).
///
/// The allocation limit is the one this crate gives the `image` crate. The JPEG decoder's copy of
/// its input comes on top, and so do this crate's own conversion buffers, such as the RGB copy and
/// the luma image, which grow with the pixel count the limits bound.
///
/// A GIF is held to the allocation limit from its structure, before its pixels are read: its
/// screen at four bytes a pixel, its first frame at four more a pixel unless it fills whole rows of
/// the screen, a byte for each of the frame's colour indices, and twice the bytes of any ICC
/// profile or XMP block before the frame, which the decoder keeps in a buffer that grows by
/// doubling, and 64 KiB for the decoder's own read buffer and LZW tables, must fit in
/// [`DECODE_MAX_ALLOC`]. A GIF whose one
/// frame fills its screen can have about 53 megapixels. Its screen's sides are held to
/// [`DECODE_MAX_DIMENSION`] from its structure too, and so are what the GIF decoder refuses
/// itself, an ICC profile or XMP block of more than 50,000,000 bytes and a first frame with no
/// colour table: such a file is an error before the decoder reads any of it.
///
/// Decoding isn't a validity check: a truncated JPEG may decode with its missing part filled in,
/// and hash without an error.
///
/// The hash definitions start from pixels. A PNG or a GIF decodes to the same pixels everywhere,
/// but a JPEG decoder may round differently from another, or from a later version of itself, so a
/// hash of a JPEG file can move by a few bits when the `image` crate changes.
///
/// # Errors
///
/// Returns [`Error::Decode`] when the bytes aren't a PNG or JPEG file (or a GIF file, with the
/// `gif` feature), are damaged, or are over the limits.
pub fn decode_luma_v1(bytes: &[u8]) -> Result<LumaBuf> {
    let rgb = decode(bytes)?.into_rgb8();
    LumaBuf::from_rgb8_v1(rgb.width(), rgb.height(), rgb.as_raw())
}

/// Decode a PNG or JPEG file, or with the `gif` feature a GIF file, to 8-bit RGBA, the input of
/// `pdq-v1` and `blockhash-v1`.
///
/// The format is read from the bytes, not a file name. The crate decodes only the formats it
/// names, whatever formats of the `image` crate another dependency turns on: any other file is an
/// error. The file is decoded by the `image` crate within the limits [`decode_luma_v1`] states; the
/// RGBA copy comes on top, four bytes a pixel, and while a 16-bit file other than RGBA converts, an
/// 8-bit copy of its samples is held beside it, a byte a sample: five bytes a pixel at most for
/// 16-bit gray, six for gray with alpha and seven for RGB. Orientation metadata isn't applied. The
/// conversion to RGBA, frozen:
///
/// - RGB: each pixel keeps its colour and gets alpha 255.
/// - RGBA: kept as it is, alpha included. A palette file's transparency becomes its alpha.
/// - Greyscale: a level `v` becomes `(v, v, v)`, with the file's alpha, or 255 without one.
/// - 16-bit samples, alpha included, narrow to 8 bits as `(s + 128) / 257` in integer division,
///   the nearest 8-bit value.
/// - GIF, with the `gif` feature: the first frame, as a viewer shows it before any time has
///   passed. The canvas is the file's logical screen, every pixel `(0, 0, 0, 0)` to start with; the
///   first frame is drawn on it at its offset, interlaced rows in their places, and any part of the
///   frame outside the screen is cut off. A frame pixel is its colour in the frame's local colour
///   table, or the global one when the frame has none, with alpha 255. A pixel of the transparent
///   index has alpha 0 and keeps that index's colour, as a PNG palette entry made transparent does;
///   an index past the end of the table is `(0, 0, 0, 0)`; so is every pixel of the screen the
///   frame doesn't cover. The background colour the file names is ignored, as browsers ignore it.
///   No later frame is decoded, so a frame's delay and disposal never matter. A GIF whose screen
///   has no pixels, or whose first frame has none, is an error.
///
/// Alpha is kept, not applied: a transparent pixel keeps the colour it's stored with, often black,
/// or for a GIF the colour above.
/// `blockhash-v1` counts a pixel with alpha 0 as white, and `pdq-v1` ignores alpha, as Meta's
/// reference does with the RGB it's given, so a transparent area hashes as whatever colour the
/// file stores there. Composite the image onto a background first if that matters.
///
/// The hash definitions start from pixels. A PNG decodes to the same pixels everywhere, and a GIF
/// to the same pixels under any decoder that follows the rules above, but a JPEG decoder may round
/// differently from another, or from a later version of itself, so a hash of a JPEG file can move
/// by a few bits when the `image` crate changes, or from the hash another program computes from
/// its own decoding.
///
/// ```no_run
/// use legit_hashes::{blockhash_v1, decode_rgba_v1, pdq_v1};
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let image = decode_rgba_v1(&std::fs::read("upload.png")?)?;
/// let pdq = pdq_v1(image.view());
/// let block = blockhash_v1(image.view());
/// # Ok(())
/// # }
/// ```
///
/// # Errors
///
/// Returns [`Error::Decode`] when the bytes aren't a PNG or JPEG file (or a GIF file, with the
/// `gif` feature), are damaged, or are over the limits.
pub fn decode_rgba_v1(bytes: &[u8]) -> Result<RgbaBuf> {
    let image = decode(bytes)?;
    let (width, height) = (image.width(), image.height());
    let pixels: Vec<u8> = match image {
        DynamicImage::ImageRgba8(image) => image.into_raw(),
        DynamicImage::ImageRgb8(image) => expand(&image.into_raw(), 3, |&[r, g, b, ..]| [r, g, b, u8::MAX]),
        DynamicImage::ImageLuma8(image) => expand(&image.into_raw(), 1, |&[v, ..]| [v, v, v, u8::MAX]),
        DynamicImage::ImageLumaA8(image) => expand(&image.into_raw(), 2, |&[v, a, ..]| [v, v, v, a]),
        DynamicImage::ImageRgba16(image) => image.into_raw().into_iter().map(narrow).collect(),
        DynamicImage::ImageRgb16(image) => expand_wide(&image.into_raw(), 3, |&[r, g, b, ..]| [r, g, b, u8::MAX]),
        DynamicImage::ImageLuma16(image) => expand_wide(&image.into_raw(), 1, |&[v, ..]| [v, v, v, u8::MAX]),
        DynamicImage::ImageLumaA16(image) => expand_wide(&image.into_raw(), 2, |&[v, a, ..]| [v, v, v, a]),
        other => {
            return Err(Error::Decode(format!(
                "the file's `{:?}` samples aren't 8 or 16-bit integers",
                other.color()
            )));
        }
    };
    RgbaBuf::new(width, height, pixels)
}

/// Each pixel of `channels` 8-bit samples as RGBA. `pixel` reads the first `channels` of four.
fn expand(samples: &[u8], channels: usize, pixel: impl Fn(&[u8; 4]) -> [u8; 4]) -> Vec<u8> {
    samples
        .chunks_exact(channels)
        .flat_map(|chunk| {
            let mut padded = [0; 4];
            padded[..channels].copy_from_slice(chunk);
            pixel(&padded)
        })
        .collect()
}

/// Each pixel of `channels` 16-bit samples as 8-bit RGBA, each sample narrowed first.
fn expand_wide(samples: &[u16], channels: usize, pixel: impl Fn(&[u8; 4]) -> [u8; 4]) -> Vec<u8> {
    let narrowed: Vec<u8> = samples.iter().copied().map(narrow).collect();
    expand(&narrowed, channels, pixel)
}

/// A 16-bit sample as the nearest 8-bit one: `(s + 128) / 257`.
fn narrow(sample: u16) -> u8 {
    // At most (65,535 + 128) / 257 = 255...
    ((u32::from(sample) + 128) / 257) as u8
}

/// The formats this build decodes, for error messages.
#[cfg(not(feature = "gif"))]
const DECODED_FORMATS: &str = "PNG and JPEG";

/// The formats this build decodes, for error messages.
#[cfg(feature = "gif")]
const DECODED_FORMATS: &str = "PNG, JPEG and GIF";

/// The most bytes of a file's start that `image` reads its format from.
const SIGNATURE_LENGTH: usize = 16;

/// Whether this build decodes `format`: PNG and JPEG, and GIF with the `gif` feature.
fn decodes(format: ImageFormat) -> bool {
    matches!(format, ImageFormat::Png | ImageFormat::Jpeg) || (cfg!(feature = "gif") && format == ImageFormat::Gif)
}

/// Decode a PNG or JPEG file, or a GIF with the `gif` feature, within the limits.
fn decode(bytes: &[u8]) -> Result<DynamicImage> {
    if bytes.len() > DECODE_MAX_INPUT {
        return Err(Error::Decode(format!(
            "the file is `{}` bytes; at most `{DECODE_MAX_INPUT}` are read",
            bytes.len()
        )));
    }
    // The format is read from the file's first bytes, as `image` reads it, and must be one this
    // crate names. Cargo builds `image` with every format any crate in the build turns on, so
    // `image` may decode more than this; a format it would decode but this crate doesn't name is
    // refused here. The reader is given the format, so `image` decodes it with its own decoder for
    // that format and never asks a decoding hook an application registered...
    let format = match image::guess_format(&bytes[..bytes.len().min(SIGNATURE_LENGTH)]) {
        Ok(format) if decodes(format) => format,
        Ok(format) => {
            return Err(Error::Decode(format!(
                "the file's format is `{format:?}`; this build decodes {DECODED_FORMATS}"
            )));
        }
        Err(_) => {
            return Err(Error::Decode(format!(
                "the file's format isn't recognized; this build decodes {DECODED_FORMATS}"
            )));
        }
    };
    // No GIF byte reaches `image` or `gif` until this crate's own walk has followed the file to
    // its first image descriptor and checked every limit from what it found: a walk that can't get
    // that far is an error here, with no decoder made. (`image` holds a GIF's screen and frame
    // buffers to the limit, not the frame's colour indices or the metadata the decoder keeps.)
    #[cfg(feature = "gif")]
    if format == ImageFormat::Gif {
        crate::gif::check(bytes)?;
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(DECODE_MAX_DIMENSION);
    limits.max_image_height = Some(DECODE_MAX_DIMENSION);
    limits.max_alloc = Some(DECODE_MAX_ALLOC);
    reader.limits(limits);
    reader.decode().map_err(|error| Error::Decode(error.to_string()))
}
