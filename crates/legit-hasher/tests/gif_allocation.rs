//! Every cut and every changed length byte of a GIF with an ICC profile, an XMP block, a comment,
//! a local colour table and two frames, through `legit_hashes::decode_rgba_v1` and through the
//! runner with and without `--max-pixels`, under an allocator that counts every live byte: none
//! may hold more than the limits state, and each must give the whole file's pixels or an error.
//!
//! In its own binary, with one test, so nothing else allocates while it counts.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use legit_hasher::{DEFAULT_MAX_LINE_BYTES, Info, Request, Settings, Status};

#[path = "support/gif_files.rs"]
mod gif_files;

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

/// One request for `path` with every image definition.
fn request(path: &std::path::Path) -> Request {
    let definitions: Vec<serde_json::Value> =
        ["average-v1", "difference-v1", "perceptual-v1", "pdq-v1", "blockhash-v1"]
            .iter()
            .map(|id| serde_json::json!({"id": id}))
            .collect();
    let line = serde_json::json!({"id": "x", "path": path, "options": {"format": 1, "definitions": definitions}});
    Request::from_json(line.to_string().as_bytes()).expect("a valid request")
}

#[test]
fn no_cut_or_changed_length_allocates_past_the_limits_or_gives_other_pixels() {
    let directory = std::env::temp_dir().join(format!("legit-hasher-gif-allocation-{}", std::process::id()));
    std::fs::create_dir_all(&directory).expect("a scratch directory");
    let path = directory.join("file.gif");
    let whole = gif_files::rich();
    let pixels = legit_hashes::decode_rgba_v1(&whole)
        .expect("the whole file decodes")
        .into_pixels();
    std::fs::write(&path, &whole).expect("written");
    let settings = [
        Settings::default(),
        Settings {
            max_pixels: Some(4_000),
            ..Settings::default()
        },
    ];
    let hashes: Vec<_> = settings
        .iter()
        .map(|&each| legit_hasher::hash(&request(&path), each).hashes.expect("hashes"))
        .collect();
    let bounds: Vec<u64> = settings
        .iter()
        .map(|&each| Info::detect(each, DEFAULT_MAX_LINE_BYTES).limits.worker_peak_bytes)
        .collect();
    let mut variants = gif_files::variants();
    assert!(variants.len() > 1_000, "{} variants", variants.len());
    variants.extend(gif_files::oversized());
    let (mut decoded, mut refused) = (0, 0);
    for (name, file) in &variants {
        let (result, peak) = measure(|| legit_hashes::decode_rgba_v1(file));
        assert!(
            peak <= legit_hashes::DECODE_MAX_ALLOC,
            "{name}: the library held {peak} bytes"
        );
        match result {
            Ok(rgba) => {
                assert_eq!(
                    rgba.pixels(),
                    pixels.as_slice(),
                    "{name}: other pixels than the whole file's"
                );
                decoded += 1;
            }
            Err(legit_hashes::Error::Decode(_)) => refused += 1,
            Err(other) => panic!("{name}: {other}"),
        }
        std::fs::write(&path, file).expect("written");
        let request = request(&path);
        for ((&each, expected), &bound) in settings.iter().zip(&hashes).zip(&bounds) {
            let (outcome, peak) = measure(|| legit_hasher::hash(&request, each));
            assert!(peak <= bound, "{name}: the runner held {peak} bytes, past {bound}");
            match outcome.status {
                Status::Success => assert_eq!(outcome.hashes.as_ref(), Some(expected), "{name}: other hashes"),
                Status::Error => assert!(
                    matches!(
                        outcome.error_type,
                        Some(legit_hasher::RequestError::DecodeFailed | legit_hasher::RequestError::TooLarge)
                    ),
                    "{name}: {:?}",
                    outcome.error
                ),
            }
        }
    }
    let _ = std::fs::remove_dir_all(&directory);
    assert!(decoded > 0 && refused > 0, "{decoded} decoded, {refused} refused");
}
