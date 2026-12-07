//! A GIF the structure walk refuses must reach no decoder: a screen over the side limit with a
//! one-pixel first frame, behind an ICC profile or an XMP block of 40,000,000 bytes, which the
//! decoder would copy as it reads the header. Under an allocator that counts every live byte,
//! decoding it through each public entry point is an error and holds far less than the metadata.
//!
//! In its own binary, with one test, so nothing else allocates while it counts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use legit_hashes::{Algorithm, DECODE_MAX_ALLOC, DECODE_MAX_DIMENSION, Error, decode_luma_v1, decode_rgba_v1};

/// The system allocator, counting the bytes live now and the most live since the last reset.
struct Counting;

static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

fn grew(by: usize) {
    let now = LIVE.fetch_add(by, Ordering::Relaxed) + by;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

// SAFETY: every call goes straight to `System`; the counters only observe the sizes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: the caller's contract is `System`'s.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        grew(layout.size());
        // SAFETY: as above.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size(), Ordering::Relaxed);
        // SAFETY: as above.
        unsafe { System.dealloc(pointer, layout) }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if size > layout.size() {
            grew(size - layout.size());
        } else {
            LIVE.fetch_sub(layout.size() - size, Ordering::Relaxed);
        }
        // SAFETY: as above.
        unsafe { System.realloc(pointer, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Run `work` and return its result and the most bytes it held live beyond what was live before.
fn measure<T>(work: impl FnOnce() -> T) -> (T, u64) {
    let before = LIVE.load(Ordering::Relaxed);
    PEAK.store(before, Ordering::Relaxed);
    let result = work();
    (result, (PEAK.load(Ordering::Relaxed) - before) as u64)
}

/// The metadata each file carries before its first image.
const METADATA_BYTES: usize = 40_000_000;

/// A `width × height` screen with a two-colour table, an application extension named `identifier`
/// holding [`METADATA_BYTES`] of data, then a 1 × 1 first frame and the trailer.
fn file(width: u16, height: u16, identifier: &[u8; 11]) -> Vec<u8> {
    let mut bytes = b"GIF89a".to_vec();
    bytes.extend_from_slice(&width.to_le_bytes());
    bytes.extend_from_slice(&height.to_le_bytes());
    bytes.extend_from_slice(&[0x80, 0, 0, 0, 0, 0, 255, 255, 255]);
    bytes.extend_from_slice(&[0x21, 0xFF, 11]);
    bytes.extend_from_slice(identifier);
    let mut left = METADATA_BYTES;
    while left > 0 {
        let length = left.min(255);
        bytes.push(length as u8);
        bytes.resize(bytes.len() + length, b'm');
        left -= length;
    }
    bytes.push(0);
    // The 1 × 1 frame at (0, 0): clear, index 0, end, in 3-bit codes.
    bytes.push(0x2C);
    for value in [0u16, 0, 1, 1] {
        bytes.extend_from_slice(&value.to_le_bytes());
    }
    bytes.extend_from_slice(&[0, 2, 2, 0x44, 0x01, 0, 0x3B]);
    bytes
}

#[test]
fn a_screen_over_the_side_limit_is_refused_before_the_decoder_reads_its_metadata() {
    const ALGORITHMS: [Algorithm; 5] = [
        Algorithm::AverageV1,
        Algorithm::DifferenceV1,
        Algorithm::PerceptualV1,
        Algorithm::PdqV1,
        Algorithm::BlockhashV1,
    ];
    // Far under the metadata: a decoder that had read the profile would hold at least all of it.
    let ceiling = 1 << 20;
    let wide = u16::try_from(DECODE_MAX_DIMENSION).expect("fits") + 3_616;
    assert_eq!(wide, 20_000);
    for identifier in [b"ICCRGBG1012", b"XMP DataXMP"] {
        let name = String::from_utf8_lossy(identifier);
        for (width, height) in [(wide, 1), (1, wide)] {
            let bytes = file(width, height, identifier);
            // Within every other limit: the input's length and the bytes the decoder would need.
            assert!(bytes.len() < legit_hashes::DECODE_MAX_INPUT);
            assert!(2 * METADATA_BYTES as u64 + 4 * 20_000 + 5 + 65_536 < DECODE_MAX_ALLOC);
            let mut outcomes = vec![
                ("decode_rgba_v1", measure(|| decode_rgba_v1(&bytes).map(drop))),
                ("decode_luma_v1", measure(|| decode_luma_v1(&bytes).map(drop))),
            ];
            for algorithm in ALGORITHMS {
                outcomes.push(("hash_encoded", measure(|| algorithm.hash_encoded(&bytes).map(drop))));
            }
            for (entry, (result, peak)) in outcomes {
                let shape = format!("{name}, {width}x{height}, {entry}");
                assert!(peak < ceiling, "{shape}: held {peak} bytes");
                match result {
                    Err(Error::Decode(message)) => {
                        assert!(message.contains("pixels a side"), "{shape}: {message}");
                    }
                    other => panic!("{shape}: {other:?}"),
                }
            }
        }
    }
}
