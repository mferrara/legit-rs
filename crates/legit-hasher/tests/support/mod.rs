//! Helpers: the binary, scratch directories, the generated images the fixtures are made of, and
//! an HTTP server for the URL tests.

pub mod http;

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};

use image::{DynamicImage, ImageBuffer, ImageFormat, Luma, LumaA, Rgb, Rgba, codecs::jpeg::JpegEncoder};

/// The committed fixtures: the golden request and result files, and `files/`.
pub fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The binary, run from the fixtures directory so the requests' relative paths resolve.
pub fn hasher() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_legit-hasher"));
    command.current_dir(fixtures());
    command
}

/// Run the binary with `args`, feeding it `input`.
pub fn run(args: &[&str], input: &[u8]) -> Output {
    let mut child = hasher()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the binary starts");
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let input = input.to_vec();
    let feeder = std::thread::spawn(move || {
        use std::io::Write;
        // The binary may stop reading early; a broken pipe is fine...
        let _ = stdin.write_all(&input);
    });
    let output = child.wait_with_output().expect("the binary runs");
    feeder.join().expect("the feeder finishes");
    output
}

/// The lines of an output, each parsed as JSON.
pub fn json_lines(bytes: &[u8]) -> Vec<serde_json::Value> {
    std::str::from_utf8(bytes)
        .expect("output is UTF-8")
        .lines()
        .map(|line| serde_json::from_str(line).unwrap_or_else(|error| panic!("{error}: {line}")))
        .collect()
}

/// A directory of its own for one test, removed when dropped.
#[derive(Debug)]
pub struct Scratch(PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "legit-hasher-{name}-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("the scratch directory is created");
        Self(path)
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Bytes as lower-case hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::new(), |mut out, byte| {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Standard base64 with padding, written out so the tests don't rely on the runner's decoder.
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let mut three = [0u8; 3];
        three[..chunk.len()].copy_from_slice(chunk);
        let joined = u32::from(three[0]) << 16 | u32::from(three[1]) << 8 | u32::from(three[2]);
        for index in 0..4 {
            if index <= chunk.len() {
                out.push(char::from(ALPHABET[(joined >> (18 - 6 * index) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A procedural colour scene: gradients and a few shapes, nothing flat or symmetric.
pub fn scene(width: u32, height: u32) -> ImageBuffer<Rgb<u8>, Vec<u8>> {
    ImageBuffer::from_fn(width, height, |x, y| {
        let disc = (i64::from(x) - i64::from(width) / 3).pow(2) + (i64::from(y) - i64::from(height) / 2).pow(2)
            < i64::from(height * height / 9);
        let red = (x * 255 / width.max(2)) as u8;
        let green = ((y * 191 / height.max(2)) as u8).wrapping_add(if disc { 64 } else { 0 });
        let blue = ((x * 3 + y * 5) % 256) as u8;
        Rgb([red, green, blue])
    })
}

pub fn png(image: &DynamicImage) -> Vec<u8> {
    let mut bytes = Vec::new();
    image
        .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
        .expect("PNG encodes");
    bytes
}

pub fn jpeg(image: &DynamicImage, quality: u8) -> Vec<u8> {
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, quality)
        .encode_image(image)
        .expect("JPEG encodes");
    bytes
}

/// A JPEG with an EXIF segment carrying orientation `tag`, inserted after the start marker.
pub fn with_orientation(jpeg: &[u8], tag: u16) -> Vec<u8> {
    let mut tiff = Vec::new();
    tiff.extend_from_slice(b"MM\0*");
    tiff.extend_from_slice(&8u32.to_be_bytes());
    tiff.extend_from_slice(&1u16.to_be_bytes());
    tiff.extend_from_slice(&0x0112u16.to_be_bytes());
    tiff.extend_from_slice(&3u16.to_be_bytes());
    tiff.extend_from_slice(&1u32.to_be_bytes());
    tiff.extend_from_slice(&tag.to_be_bytes());
    tiff.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
    let length = u16::try_from(2 + 6 + tiff.len()).expect("the segment is small");
    let mut out = jpeg[..2].to_vec();
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(&tiff);
    out.extend_from_slice(&jpeg[2..]);
    out
}

/// The CRC-32 of a PNG chunk's type and data.
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                0xEDB8_8320 ^ (crc >> 1)
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A PNG that is only a signature and a header stating `width` × `height` RGBA, with no pixels:
/// enough to be refused for its size before any decoding.
pub fn png_header_only(width: u32, height: u32) -> Vec<u8> {
    let mut chunk = b"IHDR".to_vec();
    chunk.extend_from_slice(&width.to_be_bytes());
    chunk.extend_from_slice(&height.to_be_bytes());
    chunk.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1A\n".to_vec();
    out.extend_from_slice(&13u32.to_be_bytes());
    out.extend_from_slice(&chunk);
    out.extend_from_slice(&crc32(&chunk).to_be_bytes());
    out
}

/// The classic 43-byte one-pixel GIF.
pub const GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\xFF\xFF\xFF\x00\x00\x00!\xF9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";

/// The start of a lossless WebP: its RIFF header, as a server would send it.
pub const WEBP: &[u8] =
    b"RIFF\x1A\x00\x00\x00WEBPVP8L\x0D\x00\x00\x00\x2F\x00\x00\x00\x10\x07\x10\x11\x11\x88\x88\xFE\x07\x00";

/// An error page saved under an image's name.
pub const HTML: &[u8] =
    b"<!DOCTYPE html>\n<html><head><title>404 Not Found</title></head><body>Not found</body></html>\n";

/// Every generated image file the golden requests read, by name. The GIF and the WebP carry a
/// `.jpg` name, as misnamed uploads do: the runner reads the format from the bytes.
pub fn files() -> Vec<(&'static str, Vec<u8>)> {
    let colour = DynamicImage::ImageRgb8(scene(48, 32));
    let scene_jpeg = jpeg(&colour, 90);
    let cut = scene_jpeg[..scene_jpeg.len() * 6 / 10].to_vec();
    let rgba = DynamicImage::ImageRgba8(ImageBuffer::from_fn(40, 24, |x, y| {
        let Rgb([r, g, b]) = *scene(40, 24).get_pixel(x, y);
        Rgba([r, g, b, if x < 10 { 0 } else { (y * 10) as u8 }])
    }));
    let grey = DynamicImage::ImageLuma8(ImageBuffer::from_fn(32, 32, |x, y| {
        Luma([((x * 7 + y * 3) % 256) as u8])
    }));
    let grey_alpha = DynamicImage::ImageLumaA8(ImageBuffer::from_fn(20, 20, |x, y| {
        LumaA([(x * 12) as u8, (y * 12) as u8])
    }));
    let wide = DynamicImage::ImageRgb16(ImageBuffer::from_fn(24, 16, |x, y| {
        Rgb([(x * 2700) as u16, (y * 4000 + 77) as u16, ((x + y) * 1500) as u16])
    }));
    let small = DynamicImage::ImageRgb8(scene(8, 8));
    let mut broken = png(&colour);
    broken.truncate(broken.len() / 2);
    vec![
        ("scene.png", png(&colour)),
        ("scene.jpg", scene_jpeg.clone()),
        ("scene-cut.jpg", cut),
        ("scene-rotated.jpg", with_orientation(&scene_jpeg, 6)),
        ("alpha.png", png(&rgba)),
        ("grey.png", png(&grey)),
        ("grey.jpg", jpeg(&grey, 85)),
        ("grey-alpha.png", png(&grey_alpha)),
        ("sixteen-bit.png", png(&wide)),
        ("small.png", png(&small)),
        ("broken.png", broken),
        ("too-wide.png", png_header_only(20_000, 10)),
        ("too-many-bytes.png", png_header_only(16_000, 16_000)),
        ("gif-bytes.jpg", GIF.to_vec()),
        ("webp-bytes.jpg", WEBP.to_vec()),
        ("error-page.jpg", HTML.to_vec()),
        ("empty.jpg", Vec::new()),
    ]
}
