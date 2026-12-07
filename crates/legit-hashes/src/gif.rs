//! A GIF file's structure up to its first image, read without decoding, so that what the decoder
//! will allocate is known before it starts. With the `gif` feature.

use crate::{DECODE_MAX_ALLOC, DECODE_MAX_DIMENSION, Error, Result};

/// The two signatures a GIF file starts with. The `image` crate reads the format from them.
pub(crate) const SIGNATURES: [&[u8]; 2] = [b"GIF87a", b"GIF89a"];

/// An application extension's identifier for an ICC profile, which the decoder keeps a copy of.
const ICC: &[u8] = b"ICCRGBG1012";

/// An application extension's identifier for XMP metadata, which the decoder keeps a copy of.
const XMP: &[u8] = b"XMP DataXMP";

/// The decoder's own buffers, whatever the file: its 8 KiB read buffer and its LZW tables, which
/// measured 37,775 bytes in all with `gif` 0.14.2 and `weezl` 0.1.12, with headroom.
pub(crate) const DECODER_BUFFERS: u64 = 64 * 1024;

/// The most the decoder keeps of one ICC profile or XMP block: the `gif` crate's own memory limit,
/// which `image` leaves at its default (`gif` 0.14.2). It refuses a block past it as it reads it,
/// so a block past it is refused here first.
pub(crate) const KEPT_BLOCK_LIMIT: u64 = 50_000_000;

/// What decoding the first frame of a GIF costs, from its logical screen and first image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FirstFrame {
    /// The logical screen: the canvas the first frame is drawn on.
    pub screen: (u32, u32),
    /// The first image's left and top offset on the screen.
    pub offset: (u32, u32),
    /// The first image's own width and height, which may reach past the screen.
    pub size: (u32, u32),
    /// The bytes of the ICC profile and XMP blocks before the first image, which the decoder keeps.
    /// Its buffer for them grows by doubling, so it may hold up to twice this.
    pub metadata: u64,
    /// The bytes the decoder keeps of the largest one of those blocks, as it counts them against
    /// [`KEPT_BLOCK_LIMIT`]: a profile's data, and an XMP block's data with each sub-block's length
    /// byte.
    pub largest_kept: u64,
    /// Whether the first image has a colour table, its own or the screen's: the decoder refuses
    /// one without.
    pub colour_table: bool,
}

impl FirstFrame {
    /// The most the decoder allocates for the first frame: the screen as RGBA, the frame as RGBA
    /// too unless it fills whole rows of the screen (then it's decoded in place), a byte for each
    /// of the frame's colour indices, twice the metadata it keeps, and [`DECODER_BUFFERS`].
    pub(crate) fn decoder_bytes(&self) -> u64 {
        let pixels = |(width, height): (u32, u32)| u64::from(width) * u64::from(height);
        let in_place = self.offset.0 == 0
            && self.size.0 == self.screen.0
            && u64::from(self.offset.1) + u64::from(self.size.1) <= u64::from(self.screen.1);
        let frame = pixels(self.size);
        pixels(self.screen) * 4 + if in_place { 0 } else { frame * 4 } + frame + 2 * self.metadata + DECODER_BUFFERS
    }
}

/// Follow a GIF from its header to the descriptor of its first image, as the decoder does: an
/// unknown block or extension is an error there too. Every read is bounded by `bytes`.
pub(crate) fn first_frame(bytes: &[u8]) -> Result<FirstFrame> {
    let damaged = |what: &str| Error::Decode(format!("the GIF {what}"));
    let short = || damaged("ends before its first image");
    let u16_at = |at: usize| -> Option<u32> {
        Some(u32::from(u16::from_le_bytes(
            bytes.get(at..at.checked_add(2)?)?.try_into().ok()?,
        )))
    };
    let (Some(width), Some(height), Some(&flags)) = (u16_at(6), u16_at(8), bytes.get(10)) else {
        return Err(short());
    };
    let mut at = 13 + if flags & 0x80 == 0 { 0 } else { 3 << ((flags & 7) + 1) };
    let mut metadata = 0u64;
    let mut largest_kept = 0u64;
    loop {
        match *bytes.get(at).ok_or_else(short)? {
            0x21 => {
                let label = *bytes.get(at + 1).ok_or_else(short)?;
                // Plain text, graphic control, comment and application: the decoder refuses others.
                if !matches!(label, 0x01 | 0xF9 | 0xFE | 0xFF) {
                    return Err(damaged(&format!("has an unknown extension `0x{label:02X}`")));
                }
                at += 2;
                let mut kept = None;
                let mut first = true;
                let mut block = 0u64;
                loop {
                    let length = usize::from(*bytes.get(at).ok_or_else(short)?);
                    at += 1;
                    if length == 0 {
                        break;
                    }
                    let data = bytes.get(at..at + length).ok_or_else(short)?;
                    if label == 0xFF && first {
                        kept = [ICC, XMP].into_iter().find(|identifier| data == *identifier);
                    } else if let Some(identifier) = kept {
                        // The decoder keeps XMP with each sub-block's length byte.
                        metadata += 1 + length as u64;
                        block += length as u64 + u64::from(identifier == XMP);
                    }
                    first = false;
                    at += length;
                }
                largest_kept = largest_kept.max(block);
            }
            0x2C => {
                let (Some(left), Some(top), Some(frame_width), Some(frame_height), Some(&frame_flags)) = (
                    u16_at(at + 1),
                    u16_at(at + 3),
                    u16_at(at + 5),
                    u16_at(at + 7),
                    bytes.get(at + 9),
                ) else {
                    return Err(short());
                };
                return Ok(FirstFrame {
                    screen: (width, height),
                    offset: (left, top),
                    size: (frame_width, frame_height),
                    metadata,
                    largest_kept,
                    colour_table: flags & 0x80 != 0 || frame_flags & 0x80 != 0,
                });
            }
            0x3B => return Err(damaged("holds no image")),
            other => return Err(damaged(&format!("has an unknown block `0x{other:02X}`"))),
        }
    }
}

/// Refuse a GIF before decoding on everything the decoder would refuse it for from what the walk
/// reads: a screen side over [`DECODE_MAX_DIMENSION`], an ICC profile or XMP block over
/// [`KEPT_BLOCK_LIMIT`], a first frame with no colour table, more than [`DECODE_MAX_ALLOC`] to
/// allocate for its first frame, or no pixels to give.
pub(crate) fn check(bytes: &[u8]) -> Result<()> {
    let frame = first_frame(bytes)?;
    let (width, height) = frame.screen;
    if width > DECODE_MAX_DIMENSION || height > DECODE_MAX_DIMENSION {
        return Err(Error::Decode(format!(
            "the GIF's screen is `{width}x{height}`; the decoder's limit is `{DECODE_MAX_DIMENSION}` pixels a side"
        )));
    }
    if frame.largest_kept > KEPT_BLOCK_LIMIT {
        return Err(Error::Decode(format!(
            "the GIF's ICC profile or XMP block before its first image keeps `{}` bytes; the decoder's limit is `{KEPT_BLOCK_LIMIT}`",
            frame.largest_kept
        )));
    }
    if width == 0 || height == 0 {
        return Err(Error::Decode(format!(
            "the GIF's screen is `{width}x{height}`, no pixels"
        )));
    }
    let (frame_width, frame_height) = frame.size;
    if frame_width == 0 || frame_height == 0 {
        return Err(Error::Decode(format!(
            "the GIF's first frame is `{frame_width}x{frame_height}`, no pixels"
        )));
    }
    if !frame.colour_table {
        return Err(Error::Decode(
            "the GIF's first frame has no colour table, its own or the screen's".to_owned(),
        ));
    }
    let needed = frame.decoder_bytes();
    if needed > DECODE_MAX_ALLOC {
        return Err(Error::Decode(format!(
            "the GIF's first frame, `{frame_width}x{frame_height}` on a `{width}x{height}` screen, needs `{needed}` bytes to decode; the decoder's limit is `{DECODE_MAX_ALLOC}`"
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A GIF89a header and screen with a two-colour global table, then `rest`.
    fn gif(width: u16, height: u16, rest: &[u8]) -> Vec<u8> {
        let mut bytes = b"GIF89a".to_vec();
        bytes.extend_from_slice(&width.to_le_bytes());
        bytes.extend_from_slice(&height.to_le_bytes());
        bytes.extend_from_slice(&[0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
        bytes.extend_from_slice(rest);
        bytes
    }

    fn descriptor(left: u16, top: u16, width: u16, height: u16) -> Vec<u8> {
        let mut bytes = vec![0x2C];
        for value in [left, top, width, height] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes.push(0);
        bytes
    }

    #[test]
    fn the_first_image_is_found_past_extensions_and_its_metadata_counted() {
        let mut rest = vec![0x21, 0xF9, 4, 1, 0, 0, 0, 0];
        rest.extend_from_slice(&[0x21, 0xFF, 11]);
        rest.extend_from_slice(ICC);
        rest.extend_from_slice(&[3, 1, 2, 3, 2, 4, 5, 0]);
        rest.extend_from_slice(&[0x21, 0xFE, 2, b'h', b'i', 0]);
        rest.extend(descriptor(2, 3, 4, 5));
        let frame = first_frame(&gif(10, 8, &rest)).expect("found");
        assert_eq!(frame.screen, (10, 8));
        assert_eq!(frame.offset, (2, 3));
        assert_eq!(frame.size, (4, 5));
        assert_eq!(frame.metadata, 4 + 3);
        // Screen as RGBA, the frame as RGBA and as indices, and the profile's buffer...
        assert_eq!(
            frame.decoder_bytes(),
            10 * 8 * 4 + 20 * 4 + 20 + 2 * 7 + DECODER_BUFFERS
        );
        // ...and a frame filling the screen's rows decodes in place.
        let whole = first_frame(&gif(10, 8, &descriptor(0, 2, 10, 6))).expect("found");
        assert_eq!(whole.decoder_bytes(), 10 * 8 * 4 + 60 + DECODER_BUFFERS);
    }

    /// A 1 × 1 image's descriptor at (0, 0), its LZW data (clear, index 0, end) and the trailer.
    fn one_pixel() -> Vec<u8> {
        [descriptor(0, 0, 1, 1).as_slice(), &[2, 2, 0x44, 0x01, 0, 0x3B]].concat()
    }

    /// An application extension named `identifier`, its data in sub-blocks of `lengths`.
    fn application(identifier: &[u8], lengths: impl IntoIterator<Item = usize>) -> Vec<u8> {
        let mut bytes = vec![0x21, 0xFF, 11];
        bytes.extend_from_slice(identifier);
        for length in lengths {
            bytes.push(u8::try_from(length).expect("a sub-block's length"));
            bytes.resize(bytes.len() + length, b'x');
        }
        bytes.push(0);
        bytes
    }

    /// What `image`, with no walk before it, makes of `bytes`.
    fn decoder_says(bytes: &[u8]) -> std::result::Result<(), String> {
        image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|error| error.to_string())?
            .decode()
            .map(drop)
            .map_err(|error| error.to_string())
    }

    #[test]
    fn a_screen_side_over_the_limit_is_refused_whatever_its_area() {
        let wide = gif(20_000, 1, &one_pixel());
        let error = check(&wide).expect_err("refused").to_string();
        assert!(
            error.contains("`20000x1`") && error.contains("`16384` pixels a side"),
            "{error}"
        );
        assert!(check(&gif(1, 20_000, &one_pixel())).is_err());
        assert!(check(&gif(16_384, 1, &one_pixel())).is_ok());
        assert!(decoder_says(&gif(16_384, 1, &one_pixel())).is_ok());
    }

    #[test]
    fn a_first_frame_with_no_colour_table_is_refused_as_the_decoder_refuses_it() {
        let mut bare = gif(1, 1, &one_pixel());
        // No global table: the flags byte clear and the six table bytes gone.
        bare[10] = 0;
        bare.drain(13..19);
        let error = check(&bare).expect_err("refused").to_string();
        assert!(error.contains("no colour table") && !error.contains("limit"), "{error}");
        assert!(decoder_says(&bare).is_err());
        // A local table of its own is enough.
        let mut local = bare.clone();
        local[13 + 9] = 0x80;
        local.splice(13 + 10..13 + 10, [0, 0, 0, 255, 255, 255]);
        assert!(check(&local).is_ok());
        assert!(decoder_says(&local).is_ok());
    }

    #[test]
    fn a_kept_block_is_refused_past_the_decoders_own_limit_to_the_byte() {
        // A profile of exactly the limit, and one byte more...
        let limit = usize::try_from(KEPT_BLOCK_LIMIT).expect("fits");
        let profile = |bytes: usize| {
            let lengths = std::iter::repeat_n(255, bytes / 255).chain(Some(bytes % 255).filter(|&rest| rest > 0));
            gif(1, 1, &[application(ICC, lengths), one_pixel()].concat())
        };
        // ...and XMP, which the decoder keeps with a length byte for each sub-block: 195,312 of
        // 255 bytes and one of 127 make exactly the limit.
        let xmp = |last: usize| {
            gif(
                1,
                1,
                &[
                    application(XMP, std::iter::repeat_n(255, 195_312).chain([last])),
                    one_pixel(),
                ]
                .concat(),
            )
        };
        for (name, at, over) in [("ICC", profile(limit), profile(limit + 1)), ("XMP", xmp(127), xmp(128))] {
            assert_eq!(
                first_frame(&at).expect("found").largest_kept,
                KEPT_BLOCK_LIMIT,
                "{name}"
            );
            assert!(check(&at).is_ok(), "{name}");
            assert!(
                decoder_says(&at).is_ok(),
                "{name}: the decoder takes a block at its limit"
            );
            let error = check(&over).expect_err("refused").to_string();
            assert!(
                error.contains("`50000001`") && error.contains("limit"),
                "{name}: {error}"
            );
            assert!(decoder_says(&over).is_err(), "{name}: the decoder refuses one past it");
        }
    }

    #[test]
    fn a_structure_the_decoder_refuses_is_an_error_at_every_cut() {
        let file = gif(
            4,
            4,
            &[[0x21, 0xFE, 1, b'x', 0].as_slice(), &descriptor(0, 0, 4, 4)].concat(),
        );
        assert!(first_frame(&file).is_ok());
        for cut in 0..file.len() {
            assert!(first_frame(&file[..cut]).is_err(), "cut at {cut}");
        }
        assert!(first_frame(&gif(4, 4, &[0x21, 0x02, 0])).is_err(), "unknown extension");
        assert!(first_frame(&gif(4, 4, &[0x00])).is_err(), "unknown block");
        assert!(first_frame(&gif(4, 4, &[0x3B])).is_err(), "no image");
    }
}
