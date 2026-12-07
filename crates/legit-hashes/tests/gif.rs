//! GIF files, with the `gif` feature: the frozen rules of `decode_rgba_v1`, the committed hashes of
//! generated files, and hostile files held to the decoder's limits before their pixels are read.
//!
//! Every GIF here is written by `support::gif` from numbers. To regenerate `fixtures/gif.json` after
//! a deliberate change, run with `LEGIT_HASHES_BLESS=1` and review the diff.

use std::time::{Duration, Instant};

use legit_hashes::{Algorithm, DECODE_MAX_ALLOC, DECODE_MAX_DIMENSION, Error, LumaBuf, decode_luma_v1, decode_rgba_v1};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::support::gif::{Frame, Gif, fixtures, lzw, palette, pattern, sub_blocks};
use crate::support::hex;

const IMAGE_ALGORITHMS: [Algorithm; 5] = [
    Algorithm::AverageV1,
    Algorithm::DifferenceV1,
    Algorithm::PerceptualV1,
    Algorithm::PdqV1,
    Algorithm::BlockhashV1,
];

fn sha256(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

/// A `width × height` screen with a 16-colour table and the given frames.
fn screen(width: u16, height: u16, frames: Vec<Frame>) -> Gif {
    Gif {
        width,
        height,
        palette: Some(palette(16, 0)),
        frames,
        ..Gif::default()
    }
}

fn frame(left: u16, top: u16, width: u16, height: u16) -> Frame {
    Frame {
        left,
        top,
        width,
        height,
        indices: pattern(width, height, 16, 0),
        ..Frame::default()
    }
}

/// What a fixture decodes to: its file's and pixels' SHA-256, and every image definition's hash.
fn describe(gif: &Gif) -> Value {
    let file = gif.encode();
    let rgba = decode_rgba_v1(&file).expect("the fixture decodes");
    let hashes: serde_json::Map<String, Value> = IMAGE_ALGORITHMS
        .iter()
        .map(|algorithm| {
            let hash = algorithm.hash_encoded(&file).expect("the fixture hashes");
            (algorithm.id().to_owned(), json!(hash.to_string()))
        })
        .collect();
    json!({
        "file_sha256": sha256(&file),
        "width": rgba.width(),
        "height": rgba.height(),
        "pixels_sha256": sha256(rgba.pixels()),
        "hashes": hashes,
    })
}

#[test]
fn the_gif_fixtures_decode_and_hash_as_committed() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/gif.json");
    if std::env::var_os("LEGIT_HASHES_BLESS").is_some() {
        let all: serde_json::Map<String, Value> = fixtures()
            .iter()
            .map(|(name, gif)| ((*name).to_owned(), describe(gif)))
            .collect();
        let text = serde_json::to_string_pretty(&Value::Object(all)).expect("JSON") + "\n";
        std::fs::write(path, text).expect("gif.json is written");
    }
    let committed: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("gif.json")).expect("JSON");
    assert_eq!(committed.as_object().map(serde_json::Map::len), Some(fixtures().len()));
    for (name, gif) in fixtures() {
        let file = gif.encode();
        let expected = &committed[name];
        assert_eq!(expected["file_sha256"], sha256(&file), "{name}: the generator changed");
        // The pixels are the ones worked out from the numbers, not only the ones committed...
        let rgba = decode_rgba_v1(&file).expect("decodes");
        assert_eq!(rgba.pixels(), gif.first_frame_rgba(), "{name}");
        assert_eq!(expected["pixels_sha256"], sha256(rgba.pixels()), "{name}");
        assert_eq!(
            (expected["width"].as_u64(), expected["height"].as_u64()),
            (Some(u64::from(gif.width)), Some(u64::from(gif.height))),
            "{name}"
        );
        for algorithm in IMAGE_ALGORITHMS {
            let hash = algorithm.hash_encoded(&file).expect("hashes");
            assert_eq!(
                expected["hashes"][algorithm.id()],
                hash.to_string(),
                "{name} {}",
                algorithm.id()
            );
        }
        // ...and luma is the v1 formula over them, alpha ignored.
        let luma = LumaBuf::from_rgba8_v1(rgba.width(), rgba.height(), rgba.pixels()).expect("valid");
        assert_eq!(decode_luma_v1(&file).expect("decodes"), luma, "{name}");
    }
}

#[test]
fn a_transparent_index_keeps_its_colour_with_alpha_0() {
    let mut first = frame(0, 0, 4, 1);
    first.indices = vec![0, 3, 1, 3];
    first.transparent = Some(3);
    let gif = screen(4, 1, vec![first]);
    let table = palette(16, 0);
    let [r, g, b] = table[3];
    let rgba = decode_rgba_v1(&gif.encode()).expect("decodes");
    assert_eq!(&rgba.pixels()[4..8], [r, g, b, 0]);
    assert_eq!(&rgba.pixels()[12..16], [r, g, b, 0]);
    assert_eq!(&rgba.pixels()[..4], [table[0][0], table[0][1], table[0][2], 255]);
    assert_ne!([r, g, b], [0, 0, 0], "the colour shows it was kept");
}

#[test]
fn the_screen_outside_the_first_frame_is_transparent_black_whatever_the_background() {
    let mut gif = screen(6, 5, vec![frame(2, 1, 3, 2)]);
    gif.background = 9;
    let rgba = decode_rgba_v1(&gif.encode()).expect("decodes");
    assert_eq!(rgba.pixels(), gif.first_frame_rgba());
    for (index, pixel) in rgba.pixels().as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (index % 6, index / 6);
        let inside = (2..5).contains(&x) && (1..3).contains(&y);
        assert_eq!(pixel[3], if inside { 255 } else { 0 }, "({x}, {y})");
        if !inside {
            assert_eq!(*pixel, [0, 0, 0, 0], "({x}, {y})");
        }
    }
}

#[test]
fn only_the_first_frame_is_decoded() {
    let mut second = frame(0, 0, 8, 8);
    second.indices = vec![15; 64];
    let gif = screen(8, 8, vec![frame(0, 0, 8, 8), second]);
    let alone = screen(8, 8, vec![frame(0, 0, 8, 8)]);
    assert_eq!(
        decode_rgba_v1(&gif.encode()).expect("decodes"),
        decode_rgba_v1(&alone.encode()).expect("decodes")
    );
}

#[test]
fn an_index_past_the_colour_table_is_transparent_black() {
    let mut first = frame(0, 0, 4, 1);
    first.indices = vec![0, 5, 1, 7];
    let gif = Gif {
        palette: Some(palette(4, 0)),
        ..screen(4, 1, vec![first])
    };
    let pixels = decode_rgba_v1(&gif.encode()).expect("decodes").into_pixels();
    assert_eq!(&pixels[4..8], [0, 0, 0, 0]);
    assert_eq!(&pixels[12..16], [0, 0, 0, 0]);
    assert_eq!(pixels, gif.first_frame_rgba());
}

#[test]
fn a_frame_reaching_past_the_screen_is_cut_at_its_edges() {
    let gif = screen(8, 6, vec![frame(5, 4, 10, 10)]);
    let rgba = decode_rgba_v1(&gif.encode()).expect("decodes");
    assert_eq!((rgba.width(), rgba.height()), (8, 6));
    assert_eq!(rgba.pixels(), gif.first_frame_rgba());
    // A frame wholly off the screen leaves it transparent...
    let gif = screen(8, 6, vec![frame(60_000, 60_000, 4, 4)]);
    assert!(
        decode_rgba_v1(&gif.encode())
            .expect("decodes")
            .pixels()
            .iter()
            .all(|&byte| byte == 0)
    );
}

#[test]
fn a_gif_with_no_pixels_to_give_is_an_error() {
    for gif in [
        screen(0, 4, vec![frame(0, 0, 4, 4)]),
        screen(4, 4, vec![frame(0, 0, 0, 4)]),
    ] {
        let error = decode_rgba_v1(&gif.encode()).unwrap_err();
        assert!(matches!(error, Error::Decode(_)), "{error}");
    }
    // A first frame of no rows or no columns, interlaced or not, is an error too: the decoder
    // itself would read an interlaced one of no rows as a frame and leave the screen empty...
    for (width, height) in [(4, 0), (0, 4)] {
        for interlaced in [false, true] {
            let mut empty_frame = frame(0, 0, width, height);
            empty_frame.interlaced = interlaced;
            let gif = screen(4, 4, vec![empty_frame]);
            let expected = format!("the GIF's first frame is `{width}x{height}`, no pixels");
            assert_eq!(decode_rgba_v1(&gif.encode()), Err(Error::Decode(expected.clone())));
            assert_eq!(decode_luma_v1(&gif.encode()), Err(Error::Decode(expected)));
        }
    }
    let empty = screen(4, 4, Vec::new());
    assert_eq!(
        decode_rgba_v1(&empty.encode()),
        Err(Error::Decode("the GIF holds no image".to_owned()))
    );
    let no_table = Gif {
        palette: None,
        ..screen(4, 4, vec![frame(0, 0, 4, 4)])
    };
    assert!(matches!(decode_rgba_v1(&no_table.encode()), Err(Error::Decode(_))));
}

/// Decode `file`, which must be refused, and say how long that took.
fn refused(file: &[u8]) -> (String, Duration) {
    let started = Instant::now();
    let error = decode_rgba_v1(file).unwrap_err();
    let elapsed = started.elapsed();
    let Error::Decode(message) = error else {
        panic!("not a decode error: {error}")
    };
    assert_eq!(decode_luma_v1(file), Err(Error::Decode(message.clone())));
    (message, elapsed)
}

#[test]
fn a_frame_larger_than_its_screen_is_refused_before_it_is_decoded() {
    // Sixteen thousand pixels a side on a 4 × 4 screen: 1.28 GB of frame for 64 bytes of screen.
    let mut huge = frame(0, 0, 16_000, 16_000);
    huge.indices = vec![0; 16];
    let mut file = screen(4, 4, Vec::new()).encode();
    file.pop();
    let mut descriptor = vec![0x2C, 0, 0, 0, 0];
    descriptor.extend_from_slice(&huge.width.to_le_bytes());
    descriptor.extend_from_slice(&huge.height.to_le_bytes());
    descriptor.extend_from_slice(&[0, 4]);
    file.extend(descriptor);
    sub_blocks(&mut file, &lzw(4, &huge.indices));
    file.push(0x3B);
    let (message, elapsed) = refused(&file);
    assert_eq!(
        message,
        format!(
            "the GIF's first frame, `16000x16000` on a `4x4` screen, needs `1280065600` bytes to decode; the decoder's limit is `{DECODE_MAX_ALLOC}`"
        )
    );
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
}

#[test]
fn a_screen_over_the_limits_is_refused_before_it_is_decoded() {
    // A side over the limit...
    let wide = (DECODE_MAX_DIMENSION + 1) as u16;
    let (message, _) = refused(&screen(wide, 1, vec![frame(0, 0, 1, 1)]).encode());
    assert!(message.contains("limit"), "{message}");
    // ...and sides within it whose area isn't: 16,384² at four bytes is 1 GiB.
    let side = DECODE_MAX_DIMENSION as u16;
    let (message, elapsed) = refused(&screen(side, side, vec![frame(0, 0, 1, 1)]).encode());
    assert!(message.contains("the decoder's limit"), "{message}");
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
    // At the edge: an 8,192-pixel-wide screen with a one-pixel frame decodes while its four bytes
    // a pixel, the frame's own four and its index byte, and 64 KiB for the decoder's own buffers,
    // fit in the limit, and not a row more.
    let rows = ((DECODE_MAX_ALLOC - 5 - 64 * 1024) / (8192 * 4)) as u16;
    let edge = |height: u16| screen(8192, height, vec![frame(1, 0, 1, 1)]).encode();
    assert_eq!(decode_rgba_v1(&edge(rows)).expect("decodes").height(), u32::from(rows));
    let (message, _) = refused(&edge(rows + 1));
    assert!(message.contains("the decoder's limit"), "{message}");
}

#[test]
fn lzw_data_that_goes_on_past_the_frame_is_not_read() {
    // A 16 × 16 frame whose image data carries 32 MiB of codes after its 256 pixels: the frame
    // decodes from the first of them and the rest is never read...
    let base = screen(16, 16, vec![frame(0, 0, 16, 16)]);
    let mut stored = base.frames[0].indices.clone();
    stored.resize(32 << 20, 3);
    let mut file = screen(16, 16, Vec::new()).encode();
    file.pop();
    file.extend_from_slice(&[0x2C, 0, 0, 0, 0, 16, 0, 16, 0, 0, 4]);
    sub_blocks(&mut file, &lzw(4, &stored));
    file.push(0x3B);
    let started = Instant::now();
    assert_eq!(
        decode_rgba_v1(&file).expect("decodes").pixels(),
        base.first_frame_rgba()
    );
    assert!(started.elapsed() < Duration::from_secs(2), "{:?}", started.elapsed());
}

#[test]
fn ten_thousand_frames_cost_what_the_first_one_does() {
    let frames: Vec<Frame> = (0..10_000).map(|_| frame(0, 0, 8, 8)).collect();
    let file = screen(8, 8, frames).encode();
    let started = Instant::now();
    let rgba = decode_rgba_v1(&file).expect("decodes");
    assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
    assert_eq!(rgba.pixels(), screen(8, 8, vec![frame(0, 0, 8, 8)]).first_frame_rgba());
}

#[test]
fn metadata_the_decoder_keeps_counts_toward_the_limit() {
    // An ICC profile of 40 MB before a one-pixel frame on an 8,192 × 7,900 screen, 259 MB...
    let mut gif = screen(8192, 7900, vec![frame(1, 0, 1, 1)]);
    assert!(decode_rgba_v1(&gif.encode()).is_ok(), "the pixels alone fit");
    gif.applications = vec![(b"ICCRGBG1012".to_vec(), vec![0; 40_000_000])];
    let (message, _) = refused(&gif.encode());
    assert!(message.contains("the decoder's limit"), "{message}");
}

#[test]
fn a_cut_gif_is_an_error_or_its_first_frame_whole() {
    let mut frames: Vec<Frame> = (0..3u32).map(|_| frame(0, 0, 12, 10)).collect();
    frames[0].interlaced = true;
    frames[0].transparent = Some(2);
    let gif = screen(12, 10, frames);
    let file = gif.encode();
    let first = gif.first_frame_rgba();
    let mut whole = 0;
    for cut in 0..file.len() {
        match decode_rgba_v1(&file[..cut]) {
            Ok(rgba) => {
                assert_eq!(rgba.pixels(), first, "cut at {cut}");
                whole += 1;
            }
            Err(Error::Decode(_)) => {}
            Err(other) => panic!("cut at {cut}: {other}"),
        }
    }
    assert!(whole > 0, "a file cut after its first frame still decodes it");
}

#[test]
fn a_gif_in_place_of_another_format_is_read_from_its_bytes() {
    let file = screen(4, 4, vec![frame(0, 0, 4, 4)]).encode();
    for algorithm in IMAGE_ALGORITHMS {
        assert!(algorithm.hash_encoded(&file).is_ok(), "{}", algorithm.id());
    }
    assert_eq!(
        Algorithm::SimHashV1.hash_encoded(&file),
        Err(Error::NotAnImageAlgorithm(Algorithm::SimHashV1))
    );
}
