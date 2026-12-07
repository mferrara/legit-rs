//! GIF files, in a build with the `gif` feature: what a result says of one, frames counted from
//! the structure, and hostile files answered within the limits `info` states.

use std::time::{Duration, Instant};

use legit_hashes::Algorithm;
use serde_json::{Value, json};

use crate::support::{self, Scratch, json_lines};

/// One image of a test GIF: its offset, its size and the index the file marks transparent.
#[derive(Clone, Copy)]
struct Frame {
    left: u16,
    top: u16,
    width: u16,
    height: u16,
    transparent: Option<u8>,
}

const fn frame(left: u16, top: u16, width: u16, height: u16) -> Frame {
    Frame {
        left,
        top,
        width,
        height,
        transparent: None,
    }
}

/// A GIF89a of a `width × height` screen with a four-colour table, the given application
/// extensions, and the frames, each pixel index `(x + 2y) mod 4`. Its LZW data is all literals,
/// with a clear code before each, so the code width never grows, and stops after 4,096 pixels.
fn gif(width: u16, height: u16, applications: &[(&[u8], &[u8])], frames: &[Frame]) -> Vec<u8> {
    let mut out = b"GIF89a".to_vec();
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&[0x81, 0, 0, 250, 250, 250, 200, 40, 40, 30, 160, 60, 20, 20, 120]);
    for (identifier, data) in applications {
        out.extend_from_slice(&[0x21, 0xFF, identifier.len() as u8]);
        out.extend_from_slice(identifier);
        sub_blocks(&mut out, data);
    }
    for frame in frames {
        let transparent = frame.transparent.unwrap_or(0);
        out.extend_from_slice(&[
            0x21,
            0xF9,
            4,
            u8::from(frame.transparent.is_some()),
            5,
            0,
            transparent,
            0,
        ]);
        out.push(0x2C);
        for value in [frame.left, frame.top, frame.width, frame.height] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&[0, 2]);
        // At most 4,096 pixels are written, so a hostile size costs the file nothing...
        let pixels = (usize::from(frame.width) * usize::from(frame.height)).min(4096);
        // A clear code (4) then the literal, three bits each, then the end code (5)...
        let codes = (0..pixels)
            .flat_map(|index| {
                let (x, y) = (index % usize::from(frame.width), index / usize::from(frame.width));
                [4, ((x + 2 * y) % 4) as u32]
            })
            .chain([5]);
        let (mut data, mut bits, mut count) = (Vec::new(), 0u32, 0);
        for code in codes {
            bits |= code << count;
            count += 3;
            while count >= 8 {
                data.push(bits as u8);
                bits >>= 8;
                count -= 8;
            }
        }
        if count > 0 {
            data.push(bits as u8);
        }
        sub_blocks(&mut out, &data);
    }
    out.push(0x3B);
    out
}

fn sub_blocks(out: &mut Vec<u8>, data: &[u8]) {
    for chunk in data.chunks(255) {
        out.push(chunk.len() as u8);
        out.extend_from_slice(chunk);
    }
    out.push(0);
}

const EVERY_IMAGE_DEFINITION: [Algorithm; 5] = [
    Algorithm::AverageV1,
    Algorithm::DifferenceV1,
    Algorithm::PerceptualV1,
    Algorithm::PdqV1,
    Algorithm::BlockhashV1,
];

/// Run one request per file through `legit-hasher run` with `flags`, every image definition each.
fn results(scratch: &Scratch, flags: &[&str], files: &[(&str, Vec<u8>)], orientation: &str) -> Vec<Value> {
    let definitions: Vec<Value> = EVERY_IMAGE_DEFINITION
        .iter()
        .map(|algorithm| json!({"id": algorithm.id()}))
        .collect();
    let mut input = String::new();
    for (name, bytes) in files {
        let path = scratch.path(name);
        std::fs::write(&path, bytes).expect("written");
        let options = json!({"format": 1, "orientation": orientation, "definitions": definitions});
        input += &(json!({"id": name, "path": path, "options": options}).to_string() + "\n");
    }
    let mut args = vec!["run"];
    args.extend_from_slice(flags);
    json_lines(&support::run(&args, input.as_bytes()).stdout)
}

#[test]
fn a_gif_is_hashed_as_the_library_hashes_it_and_its_frames_counted() {
    let scratch = Scratch::new("gif-hashed");
    let first = Frame {
        transparent: Some(2),
        ..frame(4, 3, 30, 20)
    };
    let file = gif(
        40,
        30,
        &[(b"NETSCAPE2.0", &[1, 0, 0])],
        &[first, frame(0, 0, 40, 30), frame(9, 9, 2, 2)],
    );
    let result = &results(&scratch, &[], &[("animated.gif", file.clone())], "apply")[0];
    assert_eq!(result["status"], "success", "{result}");
    assert_eq!(
        (result["width"].as_u64(), result["height"].as_u64()),
        (Some(40), Some(30))
    );
    assert_eq!(
        result["decode"],
        json!({"format": "gif", "frames": 3, "orientation_tag": null, "orientation_applied": false, "truncated": false})
    );
    assert_eq!(result["runner"]["decoders"]["gif"], legit_hasher::DECODERS.gif);
    for (entry, algorithm) in result["hashes"]
        .as_array()
        .expect("hashes")
        .iter()
        .zip(EVERY_IMAGE_DEFINITION)
    {
        let library = algorithm.hash_encoded(&file).expect("the library hashes it");
        assert_eq!(entry["value"], library.to_string(), "{}", algorithm.id());
    }
}

#[test]
fn ten_thousand_frames_are_counted_and_only_the_first_decoded() {
    let scratch = Scratch::new("gif-frames");
    let frames = vec![frame(0, 0, 4, 4); 10_000];
    let many = gif(4, 4, &[], &frames);
    let one = gif(4, 4, &[], &frames[..1]);
    let mut cut = many.clone();
    cut.truncate(many.len() / 2);
    let started = Instant::now();
    let results = results(
        &scratch,
        &[],
        &[("many.gif", many), ("one.gif", one), ("cut.gif", cut)],
        "ignore",
    );
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    assert_eq!(results[0]["decode"]["frames"], 10_000);
    assert_eq!(results[0]["decode"]["truncated"], false);
    assert_eq!(
        results[0]["hashes"], results[1]["hashes"],
        "only the first frame is hashed"
    );
    // A file cut half way still holds its whole first frame; its frames are counted to the cut.
    assert_eq!(results[2]["decode"]["truncated"], true);
    let counted = results[2]["decode"]["frames"].as_u64().expect("a count");
    assert!((4_000..6_000).contains(&counted), "{counted}");
    assert_eq!(results[2]["hashes"], results[1]["hashes"]);
}

/// Each result's error type and message, by request id.
fn errors(results: &[Value]) -> Vec<(String, String, String)> {
    results
        .iter()
        .map(|result| {
            (
                result["id"].as_str().unwrap_or_default().to_owned(),
                result["error_type"].as_str().unwrap_or("none").to_owned(),
                result["error"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect()
}

#[test]
fn hostile_gifs_are_refused_within_the_limits_before_decoding() {
    let scratch = Scratch::new("gif-hostile");
    let icc: Vec<u8> = vec![7; 20 << 20];
    let mut unknown_block = gif(8, 8, &[], &[]);
    unknown_block.insert(unknown_block.len() - 1, 0x99);
    // An interlaced first frame of no rows: the descriptor's flags byte is nine past its 0x2C.
    // The same profile, the file cut half way through it.
    let mut cut_profile = gif(8, 8, &[(b"ICCRGBG1012", &icc)], &[frame(0, 0, 8, 8)]);
    cut_profile.truncate(cut_profile.len() / 2);
    let mut no_rows = gif(8, 8, &[], &[frame(0, 0, 8, 0)]);
    let descriptor = no_rows.iter().rposition(|&byte| byte == 0x2C).expect("a descriptor");
    no_rows[descriptor + 9] = 0x40;
    let files = [
        ("huge-frame.gif", gif(4, 4, &[], &[frame(0, 0, 16_000, 16_000)])),
        ("wide.gif", gif(20_000, 10, &[], &[frame(0, 0, 1, 1)])),
        ("huge-screen.gif", gif(16_000, 16_000, &[], &[frame(0, 0, 1, 1)])),
        ("big-frame-small-screen.gif", gif(10, 10, &[], &[frame(0, 0, 50, 50)])),
        (
            "profile.gif",
            gif(8, 8, &[(b"ICCRGBG1012", &icc)], &[frame(0, 0, 8, 8)]),
        ),
        ("no-image.gif", gif(8, 8, &[], &[])),
        ("unknown-block.gif", unknown_block),
        ("far-offset.gif", gif(8, 8, &[], &[frame(60_000, 60_000, 4, 4)])),
        ("interlaced-no-rows.gif", no_rows),
        ("cut-profile.gif", cut_profile),
    ];
    let started = Instant::now();
    let held = results(&scratch, &["--max-pixels", "1000"], &files, "ignore");
    let unheld = results(&scratch, &[], &files, "ignore");
    assert!(started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
    let too_large = "too_large";
    let expected_held = [
        (
            "huge-frame.gif",
            too_large,
            "the image is `4x4`, `1280065600` bytes decoded",
        ),
        (
            "wide.gif",
            too_large,
            "the image is `20000x10`; a side may be at most `16384` pixels",
        ),
        (
            "huge-screen.gif",
            too_large,
            "the image is `16000x16000`, `1024065541` bytes decoded",
        ),
        (
            "big-frame-small-screen.gif",
            too_large,
            "the image's first frame is `50x50`, `2500` pixels; `--max-pixels` allows `1000`",
        ),
        (
            "profile.gif",
            too_large,
            "the decoder would allocate `42107524` bytes for the metadata it keeps",
        ),
        (
            "no-image.gif",
            "decode_failed",
            "the GIF can't be followed to its first image",
        ),
        (
            "unknown-block.gif",
            "decode_failed",
            "the GIF can't be followed to its first image",
        ),
        ("far-offset.gif", "none", ""),
        (
            "interlaced-no-rows.gif",
            "decode_failed",
            "couldn't decode the image: the GIF's first frame is `8x0`, no pixels",
        ),
        // Cut inside its profile, before any image: refused before the decoder sees it, with
        // or without `--max-pixels`.
        (
            "cut-profile.gif",
            "decode_failed",
            "the GIF can't be followed to its first image",
        ),
    ];
    for ((id, kind, message), (expected_id, expected_kind, start)) in errors(&held).into_iter().zip(expected_held) {
        assert_eq!((id.as_str(), kind.as_str()), (expected_id, expected_kind), "{message}");
        assert!(message.contains(start), "{id}: {message}");
    }
    // Without `--max-pixels`, the frame and the profile are held to the decoder's own limit...
    let unheld = errors(&unheld);
    assert_eq!(unheld[3].1, "none", "{:?}", unheld[3]);
    assert_eq!(unheld[4].1, "none", "{:?}", unheld[4]);
    assert_eq!(unheld[0].1, "too_large");
    assert_eq!(unheld[2].1, "too_large");
    assert_eq!(unheld[8].1, "decode_failed", "{:?}", unheld[8]);
    assert_eq!(unheld[9].1, "decode_failed", "{:?}", unheld[9]);
    assert_eq!(errors(&held).len(), 10);
}

#[test]
fn a_gif_wholly_transparent_at_a_far_offset_hashes_as_transparent_black() {
    let scratch = Scratch::new("gif-offset");
    let file = gif(8, 8, &[], &[frame(60_000, 60_000, 4, 4)]);
    let result = &results(&scratch, &[], &[("far.gif", file.clone())], "ignore")[0];
    let rgba = legit_hashes::decode_rgba_v1(&file).expect("decodes");
    assert!(rgba.pixels().iter().all(|&byte| byte == 0));
    assert_eq!(
        result["hashes"][3]["value"],
        Algorithm::PdqV1.hash_encoded(&file).expect("hashes").to_string()
    );
}
