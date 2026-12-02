//! Images: one decode for every definition, orientation, truncation, limits and timings.

use image::{DynamicImage, ImageBuffer, Luma, Rgb};
use legit_hashes::{Algorithm, LumaBuf, RgbaBuf, decode_luma_v1, decode_rgba_v1, pdq_v1};
use serde_json::{Value, json};

use crate::golden::turn;
use crate::support::{self, Scratch, json_lines};

#[test]
fn luma_from_the_rgba_decode_is_the_librarys_luma_decode() {
    let mut files: Vec<(String, Vec<u8>)> = support::files()
        .into_iter()
        .filter(|(_, bytes)| decode_luma_v1(bytes).is_ok())
        .map(|(name, bytes)| (name.to_owned(), bytes))
        .collect();
    let palette_like = DynamicImage::ImageRgb8(ImageBuffer::from_fn(16, 9, |x, _| Rgb([(x * 16) as u8, 0, 255])));
    files.push(("few-colours.png".to_owned(), support::png(&palette_like)));
    let wide_grey = DynamicImage::ImageLuma16(ImageBuffer::from_fn(13, 7, |x, y| Luma([(x * 5000 + y * 97) as u16])));
    files.push(("sixteen-bit-grey.png".to_owned(), support::png(&wide_grey)));
    assert!(files.len() >= 10);
    for (name, bytes) in files {
        let rgba = decode_rgba_v1(&bytes).expect("decodes");
        let via_rgba = LumaBuf::from_rgba8_v1(rgba.width(), rgba.height(), rgba.pixels()).expect("valid");
        let direct = decode_luma_v1(&bytes).expect("decodes");
        assert_eq!(via_rgba.pixels(), direct.pixels(), "{name}");
    }
}

fn request(id: &str, path: &std::path::Path, orientation: &str, definitions: &Value) -> String {
    json!({"id": id, "path": path, "options": {"format": 1, "orientation": orientation, "definitions": definitions}})
        .to_string()
}

#[test]
fn every_orientation_tag_turns_the_image_as_the_image_crate_does() {
    let scratch = Scratch::new("orientation");
    let scene = DynamicImage::ImageRgb8(support::scene(30, 20));
    let jpeg = support::jpeg(&scene, 92);
    let mut input = String::new();
    for tag in 1..=8u16 {
        let path = scratch.path(&format!("tag-{tag}.jpg"));
        std::fs::write(&path, support::with_orientation(&jpeg, tag)).expect("written");
        let both = json!([{"id": "pdq-v1"}, {"id": "average-v1"}]);
        input += &(request(&format!("both-{tag}"), &path, "apply", &both) + "\n");
        input += &(request(&format!("luma-{tag}"), &path, "apply", &json!([{"id": "average-v1"}])) + "\n");
    }
    let run = support::run(&["run"], input.as_bytes());
    assert_eq!(run.status.code(), Some(0), "{}", String::from_utf8_lossy(&run.stdout));
    let results = json_lines(&run.stdout);
    let rgba = decode_rgba_v1(&jpeg).expect("decodes");
    let luma = decode_luma_v1(&jpeg).expect("decodes");
    for tag in 1..=8u16 {
        let turned_rgba = turn(
            DynamicImage::ImageRgba8(
                image::RgbaImage::from_raw(rgba.width(), rgba.height(), rgba.pixels().to_vec()).expect("sizes"),
            ),
            tag,
        )
        .into_rgba8();
        let turned_luma = turn(
            DynamicImage::ImageLuma8(
                image::GrayImage::from_raw(luma.width(), luma.height(), luma.pixels().to_vec()).expect("sizes"),
            ),
            tag,
        )
        .into_luma8();
        let pdq = pdq_v1(
            RgbaBuf::new(turned_rgba.width(), turned_rgba.height(), turned_rgba.into_raw())
                .expect("valid")
                .view(),
        );
        let average = Algorithm::AverageV1
            .hash_luma(
                LumaBuf::new(turned_luma.width(), turned_luma.height(), turned_luma.into_raw())
                    .expect("valid")
                    .view(),
            )
            .expect("hashes");
        let both = &results[usize::from(tag - 1) * 2];
        let luma_only = &results[usize::from(tag - 1) * 2 + 1];
        assert_eq!(both["decode"]["orientation_tag"], tag);
        assert_eq!(both["decode"]["orientation_applied"], tag != 1);
        let sides = if tag >= 5 { (20, 30) } else { (30, 20) };
        assert_eq!(
            (both["width"].as_u64(), both["height"].as_u64()),
            (Some(sides.0), Some(sides.1)),
            "tag {tag}"
        );
        assert_eq!(both["hashes"][0]["value"], pdq.hash.to_string(), "tag {tag}");
        assert_eq!(both["hashes"][1]["value"], average.to_string(), "tag {tag}");
        assert_eq!(
            luma_only["hashes"][0]["value"],
            average.to_string(),
            "tag {tag}, luma only"
        );
    }
}

#[test]
fn luma_definitions_agree_whether_or_not_colour_is_decoded_too() {
    let fixtures = support::fixtures();
    let mut input = String::new();
    let names = [
        "scene.png",
        "scene.jpg",
        "alpha.png",
        "grey.png",
        "grey.jpg",
        "grey-alpha.png",
        "sixteen-bit.png",
    ];
    let luma = json!([{"id": "average-v1"}, {"id": "difference-v1"}, {"id": "perceptual-v1"}]);
    let with_colour =
        json!([{"id": "average-v1"}, {"id": "difference-v1"}, {"id": "perceptual-v1"}, {"id": "blockhash-v1"}]);
    for name in names {
        let path = fixtures.join("files").join(name);
        input += &(request("luma", &path, "ignore", &luma) + "\n");
        input += &(request("both", &path, "ignore", &with_colour) + "\n");
    }
    let run = support::run(&["run"], input.as_bytes());
    assert_eq!(run.status.code(), Some(0));
    let results = json_lines(&run.stdout);
    for (pair, name) in results.chunks(2).zip(names) {
        for index in 0..3 {
            assert_eq!(
                pair[0]["hashes"][index]["value"], pair[1]["hashes"][index]["value"],
                "{name}"
            );
        }
    }
}

#[test]
fn a_cut_jpeg_is_hashed_and_flagged_and_an_intact_one_is_not() {
    let scratch = Scratch::new("truncated");
    let jpeg = support::jpeg(&DynamicImage::ImageRgb8(support::scene(64, 48)), 90);
    let mut input = String::new();
    let cuts = [
        jpeg.len(),
        jpeg.len() - 2,
        jpeg.len() * 9 / 10,
        jpeg.len() * 3 / 4,
        jpeg.len() / 2,
    ];
    for (index, cut) in cuts.into_iter().enumerate() {
        let path = scratch.path(&format!("cut-{index}.jpg"));
        std::fs::write(&path, &jpeg[..cut]).expect("written");
        input += &(request(&cut.to_string(), &path, "ignore", &json!([{"id": "pdq-v1"}])) + "\n");
    }
    let run = support::run(&["run"], input.as_bytes());
    let results = json_lines(&run.stdout);
    assert_eq!(results[0]["status"], "success");
    assert_eq!(results[0]["decode"]["truncated"], false);
    for result in &results[1..] {
        // A cut file is still hashed when the decoder fills it in; the flag says so...
        if result["status"] == "success" {
            assert_eq!(result["decode"]["truncated"], true, "{result}");
            assert!(result["hashes"][0]["value"].is_string());
        } else {
            assert_eq!(result["error_type"], "decode_failed", "{result}");
        }
    }
    assert!(
        results[1..].iter().any(|result| result["status"] == "success"),
        "the decoder fills cut JPEGs in"
    );
}

#[test]
fn max_pixels_refuses_larger_images_before_decoding() {
    let path = support::fixtures().join("files/scene.png");
    let mut input = request("scene", &path, "ignore", &json!([{"id": "pdq-v1"}])) + "\n";
    input += &(json!({"id": "text", "text": "unaffected", "options": {"format": 1, "definitions": [{"id": "simhash-v1", "shingle": 3}]}})
        .to_string()
        + "\n");
    let run = support::run(&["run", "--max-pixels", "1000"], input.as_bytes());
    let results = json_lines(&run.stdout);
    assert_eq!(results[0]["error_type"], "too_large");
    assert!(results[0]["error"].as_str().expect("message").contains("--max-pixels"));
    assert_eq!(results[1]["status"], "success");
    let allowed = support::run(&["run", "--max-pixels", "1536"], input.as_bytes());
    assert_eq!(json_lines(&allowed.stdout)[0]["status"], "success");
}

/// `png` with a chunk named `kind` holding `data` inserted before its `IEND`.
fn with_chunk_before_end(png: &[u8], kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let end = png.len() - 12;
    assert_eq!(&png[end + 4..end + 8], b"IEND");
    let mut chunk = kind.to_vec();
    chunk.extend_from_slice(data);
    let mut out = png[..end].to_vec();
    out.extend_from_slice(&u32::try_from(data.len()).expect("short").to_be_bytes());
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&support::crc32(&chunk).to_be_bytes());
    out.extend_from_slice(&png[end..]);
    out
}

#[test]
fn max_pixels_refuses_an_image_whose_size_cant_be_read_before_decoding() {
    let scratch = Scratch::new("unsized");
    // A stray byte between two segments: the decoder skips it, the header walk can't follow it...
    let jpeg = support::jpeg(&DynamicImage::ImageRgb8(support::scene(64, 48)), 90);
    let first_end = 4 + usize::from(u16::from_be_bytes([jpeg[4], jpeg[5]]));
    let mut sizeless = jpeg[..first_end].to_vec();
    sizeless.push(0x00);
    sizeless.extend_from_slice(&jpeg[first_end..]);
    let path = scratch.path("unsized.jpg");
    std::fs::write(&path, &sizeless).expect("written");
    let input = request("unsized", &path, "ignore", &json!([{"id": "pdq-v1"}])) + "\n";

    let unlimited = json_lines(&support::run(&["run"], input.as_bytes()).stdout);
    assert_eq!(
        unlimited[0]["status"], "success",
        "the decoder reads it: {}",
        unlimited[0]
    );
    let limited = json_lines(&support::run(&["run", "--max-pixels", "1000000"], input.as_bytes()).stdout);
    assert_eq!(limited[0]["error_type"], "too_large");
    let message = limited[0]["error"].as_str().expect("message");
    assert!(
        message.contains("its size could not be read before decoding"),
        "{message}"
    );
}

/// A PNG of `width` × `height` grey pixels whose pixel data is junk, so only its header can be read.
fn png_with_junk_pixels(width: u32, height: u32) -> Vec<u8> {
    let mut png = support::png_header_only(width, height);
    // An 8-bit grey header in place of the helper's RGBA one, so the decoder's buffer is 1 byte a
    // pixel...
    png[8 + 8 + 9] = 0;
    let crc = support::crc32(&png[12..12 + 4 + 13]);
    png[12 + 4 + 13..12 + 4 + 13 + 4].copy_from_slice(&crc.to_be_bytes());
    let junk = [0x78, 0x01, 0xff, 0xff];
    let mut chunk = b"IDAT".to_vec();
    chunk.extend_from_slice(&junk);
    png.extend_from_slice(&u32::try_from(junk.len()).expect("short").to_be_bytes());
    png.extend_from_slice(&chunk);
    png.extend_from_slice(&support::crc32(&chunk).to_be_bytes());
    let end = b"IEND";
    png.extend_from_slice(&0u32.to_be_bytes());
    png.extend_from_slice(end);
    png.extend_from_slice(&support::crc32(end).to_be_bytes());
    png
}

#[test]
fn max_pixels_holds_the_decoders_size_before_it_decodes() {
    let scratch = Scratch::new("misreported");
    let small = {
        let mut header = 1u32.to_be_bytes().to_vec();
        header.extend_from_slice(&1u32.to_be_bytes());
        header.extend_from_slice(&[8, 0, 0, 0, 0]);
        header
    };
    // A second header after the pixels says 1 x 1; the decoder reads the first, 64 x 48...
    let png = support::png(&DynamicImage::ImageRgb8(support::scene(64, 48)));
    let path = scratch.path("misreported.png");
    std::fs::write(&path, with_chunk_before_end(&png, b"IHDR", &small)).expect("written");
    let input = request("misreported", &path, "ignore", &json!([{"id": "pdq-v1"}])) + "\n";
    let unlimited = json_lines(&support::run(&["run"], input.as_bytes()).stdout);
    assert_eq!(
        unlimited[0]["status"], "success",
        "the decoder reads it: {}",
        unlimited[0]
    );
    assert_eq!(
        (unlimited[0]["width"].as_u64(), unlimited[0]["height"].as_u64()),
        (Some(64), Some(48))
    );
    let limited = json_lines(&support::run(&["run", "--max-pixels", "100"], input.as_bytes()).stdout);
    assert_eq!(limited[0]["error_type"], "too_large", "{}", limited[0]);
    let message = limited[0]["error"].as_str().expect("message");
    assert!(message.contains("the decoder reads the image as `64x48`"), "{message}");

    // ...and for 15000 x 15000 behind the same 1 x 1, it's refused before the decoder allocates its
    // 225 MB: the pixels are junk, so a decode would have failed after allocating, not been refused.
    let huge = with_chunk_before_end(&png_with_junk_pixels(15_000, 15_000), b"IHDR", &small);
    let path = scratch.path("huge.png");
    std::fs::write(&path, huge).expect("written");
    let input = request("huge", &path, "ignore", &json!([{"id": "pdq-v1"}])) + "\n";
    let unlimited = json_lines(&support::run(&["run"], input.as_bytes()).stdout);
    assert_eq!(unlimited[0]["error_type"], "decode_failed", "{}", unlimited[0]);
    let limited = json_lines(&support::run(&["run", "--max-pixels", "100"], input.as_bytes()).stdout);
    assert_eq!(limited[0]["error_type"], "too_large", "{}", limited[0]);
    let message = limited[0]["error"].as_str().expect("message");
    assert!(
        message.contains("the decoder reads the image as `15000x15000`"),
        "{message}"
    );
}

/// A zlib stream that inflates to `length` zero bytes, `length` one more than a multiple of 258: a
/// literal zero, then copies of 258 bytes from one back, in a fixed-Huffman block. About 400 KB
/// for 64 MiB.
fn zlib_zeros(length: usize) -> Vec<u8> {
    struct Bits {
        bytes: Vec<u8>,
        used: u32,
    }
    impl Bits {
        /// `count` bits of `value`, least significant first, as deflate packs its header fields.
        fn push(&mut self, value: u32, count: u32) {
            for bit in 0..count {
                if self.used.is_multiple_of(8) {
                    self.bytes.push(0);
                }
                let last = self.bytes.len() - 1;
                self.bytes[last] |= u8::try_from((value >> bit) & 1).expect("a bit") << (self.used % 8);
                self.used += 1;
            }
        }

        /// A Huffman code, most significant bit first.
        fn code(&mut self, code: u32, count: u32) {
            for bit in (0..count).rev() {
                self.push((code >> bit) & 1, 1);
            }
        }
    }
    assert_eq!((length - 1) % 258, 0);
    let mut bits = Bits {
        bytes: vec![0x78, 0x01],
        used: 16,
    };
    bits.push(1, 1); // the final block
    bits.push(1, 2); // fixed Huffman codes
    bits.code(0x30, 8); // the literal 0
    for _ in 0..(length - 1) / 258 {
        bits.code(0b1100_0101, 8); // length 258, code 285
        bits.code(0, 5); // distance 1
    }
    bits.code(0, 7); // the end of the block
    let mut out = bits.bytes;
    // The Adler-32 of `length` zeros: `a` stays 1 and `b` adds it once a byte...
    let b = u32::try_from(length % 65_521).expect("small");
    out.extend_from_slice(&((b << 16) | 1).to_be_bytes());
    out
}

/// `png` with a chunk named `kind` holding `data` inserted right after its `IHDR`.
fn with_chunk_after_header(png: &[u8], kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let after = 8 + 4 + 4 + 13 + 4;
    let mut chunk = kind.to_vec();
    chunk.extend_from_slice(data);
    let mut out = png[..after].to_vec();
    out.extend_from_slice(&u32::try_from(data.len()).expect("short").to_be_bytes());
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&support::crc32(&chunk).to_be_bytes());
    out.extend_from_slice(&png[after..]);
    out
}

#[test]
fn max_pixels_holds_what_reading_the_size_inflates() {
    let scratch = Scratch::new("metadata");
    // An 8 x 8 PNG whose ICC profile inflates to 64 MiB, more than the 16 MiB read with its size...
    let png = support::png(&DynamicImage::ImageRgb8(support::scene(8, 8)));
    let mut profile = b"icc\0\0".to_vec();
    profile.extend_from_slice(&zlib_zeros(258 * 260_101 + 1));
    let path = scratch.path("profile.png");
    std::fs::write(&path, with_chunk_after_header(&png, b"iCCP", &profile)).expect("written");
    let input = request("profile", &path, "ignore", &json!([{"id": "pdq-v1"}])) + "\n";

    // The decoder's own 256 MiB allows it, so without `--max-pixels` the image is hashed...
    let unlimited = json_lines(&support::run(&["run"], input.as_bytes()).stdout);
    assert_eq!(unlimited[0]["status"], "success", "{}", unlimited[0]);
    // ...and with it, the profile is refused before the size is known, far under the pixel limit.
    let limited = json_lines(&support::run(&["run", "--max-pixels", "1000000"], input.as_bytes()).stdout);
    assert_eq!(limited[0]["error_type"], "too_large", "{}", limited[0]);
    let message = limited[0]["error"].as_str().expect("message");
    assert!(message.contains("metadata"), "{message}");
    // A small profile is read as before...
    let mut small = b"icc\0\0".to_vec();
    small.extend_from_slice(&zlib_zeros(258 * 100 + 1));
    let path = scratch.path("small-profile.png");
    std::fs::write(&path, with_chunk_after_header(&png, b"iCCP", &small)).expect("written");
    let input = request("small", &path, "ignore", &json!([{"id": "pdq-v1"}])) + "\n";
    let limited = json_lines(&support::run(&["run", "--max-pixels", "1000000"], input.as_bytes()).stdout);
    assert_eq!(limited[0]["status"], "success", "{}", limited[0]);
}

#[test]
fn timings_add_fields_and_change_nothing_else() {
    let requests = std::fs::read(support::fixtures().join("requests.jsonl")).expect("committed");
    let timed = support::run(&["run", "--timings"], &requests);
    let plain = json_lines(&support::run(&["run"], &requests).stdout);
    let mut timed = json_lines(&timed.stdout);
    let mut seen_decode = false;
    for result in &mut timed {
        let object = result.as_object_mut().expect("an object");
        // Every request that reached hashing is timed; a line that isn't a request isn't...
        let timings = object.remove("timings");
        assert!(timings.is_some() || object["status"] == "error", "{object:?}");
        if let Some(timings) = timings {
            assert!(timings["total_us"].is_u64());
            seen_decode |= timings.get("decode_us").is_some();
        }
        for hash in object
            .get_mut("hashes")
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            let hash = hash.as_object_mut().expect("an object");
            let time = hash.remove("time_us");
            assert_eq!(time.is_some(), hash.contains_key("value"));
        }
    }
    assert!(seen_decode);
    assert_eq!(timed, plain);
}
