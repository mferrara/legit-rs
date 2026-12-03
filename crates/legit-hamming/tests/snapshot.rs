//! Snapshot files: the format, loading, mapping, and every way a damaged one is caught.

use std::fs;
use std::sync::Arc;

use legit_hamming::snapshot::{self, Manifest};
use legit_hamming::{Error, Isa, Mapped, Options, Records, Scan, Search, Value, Verify, search};

use crate::support::{Rng, TempDir, with_ids};

fn sample() -> Records<u64> {
    Records::from_records([(7, 0x0102_0304_0506_0708u64), (9, 0), (12, u64::MAX)]).expect("rise")
}

#[test]
fn a_snapshot_is_little_endian_records_with_a_manifest_of_checksums() {
    let dir = TempDir::new();
    let manifest = snapshot::write(&dir.0, &sample(), 2).expect("written");
    assert_eq!(
        (manifest.width, manifest.ids, manifest.record_bytes, manifest.records),
        (64, true, 16, 3)
    );
    assert_eq!((manifest.first_id, manifest.last_id), (Some(7), Some(12)));
    assert_eq!(manifest.parts.len(), 2);
    let bytes = fs::read(dir.0.join("part-00000.bin")).expect("part");
    assert_eq!(bytes.len(), 32);
    assert_eq!(&bytes[..16], [7, 0, 0, 0, 0, 0, 0, 0, 8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(manifest.parts[0].sha256, snapshot::sha256_hex(&bytes));
    assert_eq!(manifest.parts[0].bytes, 32);
    let text = fs::read_to_string(dir.0.join(snapshot::MANIFEST)).expect("manifest");
    assert!(text.contains("\"format\": \"legit-hamming-snapshot\""), "{text}");
    assert_eq!(Manifest::read::<u64>(&dir.0).expect("reads"), manifest);
}

#[test]
fn a_snapshot_loads_and_maps_to_the_records_it_was_written_from() {
    let mut rng = Rng::new(5);
    let values: Vec<[u64; 4]> = (0..1_000).map(|_| rng.value()).collect();
    let records = with_ids(&mut rng, &values);
    let dir = TempDir::new();
    snapshot::write(&dir.0, &records, 333).expect("written");
    assert_eq!(snapshot::load::<[u64; 4]>(&dir.0).expect("loads"), records);
    let mapped = crate::support::map::<[u64; 4]>(&dir.0, Verify::Full).expect("maps");
    assert_eq!(mapped.len(), 1_000);
    assert_eq!(mapped.manifest().parts.len(), 4);
    assert_eq!(mapped.memory().mapped, 40_000);
    for position in [0, 332, 333, 999] {
        assert_eq!(mapped.id(position), records.id(position));
        assert_eq!(mapped.value(position), records.value(position));
    }
    let query = records.value(500);
    let expected = search(&Scan::new(Arc::new(records)), query, &Options::new(100));
    assert_eq!(search(&mapped, query, &Options::new(100)), expected);
}

#[test]
fn a_values_only_snapshot_holds_values_alone() {
    let dir = TempDir::new();
    let records = Records::from_values([3u64, 1, 2]).expect("fits");
    let manifest = snapshot::write(&dir.0, &records, 10).expect("written");
    assert_eq!(
        (manifest.ids, manifest.record_bytes, manifest.first_id),
        (false, 8, None)
    );
    assert_eq!(fs::read(dir.0.join("part-00000.bin")).expect("part").len(), 24);
    assert_eq!(snapshot::load::<u64>(&dir.0).expect("loads"), records);
    let mapped = crate::support::map::<u64>(&dir.0, Verify::Full).expect("maps");
    assert_eq!(mapped.id(0), None);
    assert_eq!(mapped.value(2), 2);
}

#[test]
fn an_empty_snapshot_writes_one_empty_part_and_maps() {
    let dir = TempDir::new();
    let manifest = snapshot::write(&dir.0, &Records::<u64>::with_ids(), 10).expect("written");
    assert_eq!(manifest.parts.len(), 1);
    assert_eq!(manifest.last_id, None);
    let mapped = crate::support::map::<u64>(&dir.0, Verify::Full).expect("maps");
    assert!(mapped.is_empty());
    assert!(search(&mapped, 0, &Options::new(64)).matches.is_empty());
}

#[test]
fn a_snapshot_is_never_overwritten() {
    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 10).expect("written");
    let error = snapshot::write(&dir.0, &sample(), 10).expect_err("exists");
    assert!(matches!(error, Error::Snapshot { .. }));
    assert!(
        error
            .to_string()
            .ends_with("already exists; a snapshot is never overwritten"),
        "{error}"
    );
}

#[test]
fn a_changed_byte_fails_the_checksum_on_load_and_on_a_full_map() {
    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 10).expect("written");
    let part = dir.0.join("part-00000.bin");
    let mut bytes = fs::read(&part).expect("part");
    bytes[28] ^= 1;
    fs::write(&part, &bytes).expect("damaged");
    assert!(matches!(snapshot::load::<u64>(&dir.0), Err(Error::Checksum { .. })));
    let error = crate::support::map::<u64>(&dir.0, Verify::Full).expect_err("damaged");
    assert!(matches!(&error, Error::Checksum { expected, actual, .. } if expected != actual));
    // Checking sizes only opens it, and the damage shows in the values...
    let mapped = crate::support::map::<u64>(&dir.0, Verify::SizesOnly).expect("sizes match");
    assert_eq!(mapped.value(1), 1 << 32);
}

#[test]
fn a_part_of_the_wrong_size_is_refused() {
    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 10).expect("written");
    let part = dir.0.join("part-00000.bin");
    let mut bytes = fs::read(&part).expect("part");
    bytes.pop();
    fs::write(&part, &bytes).expect("shortened");
    for error in [
        snapshot::load::<u64>(&dir.0).expect_err("short"),
        crate::support::map::<u64>(&dir.0, Verify::SizesOnly).expect_err("short"),
    ] {
        assert!(
            error.to_string().ends_with("is 47 bytes; the manifest says 48"),
            "{error}"
        );
    }
}

#[test]
fn a_snapshot_of_the_other_width_is_refused() {
    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 10).expect("written");
    let error = snapshot::load::<[u64; 4]>(&dir.0).expect_err("width");
    assert!(
        error.to_string().ends_with("holds 64-bit values, not 256-bit"),
        "{error}"
    );
}

#[test]
fn a_manifest_that_does_not_add_up_is_refused() {
    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 10).expect("written");
    let path = dir.0.join(snapshot::MANIFEST);
    let text = fs::read_to_string(&path).expect("manifest");
    for (from, to, reason) in [
        (
            "\"records\": 3,",
            "\"records\": 4,",
            "says 4 records, but its parts hold 3",
        ),
        (
            "\"version\": 1",
            "\"version\": 2",
            "version 2; this crate reads `legit-hamming-snapshot` version 1",
        ),
        (
            "\"record_bytes\": 16",
            "\"record_bytes\": 8",
            "says records are 8 bytes; they're 16",
        ),
        (
            "part-00000.bin",
            "../part-00000.bin",
            "not starting with `.`: part 0 (from 0) is `../part-00000.bin`",
        ),
        (
            "\"bytes\": 48",
            "\"bytes\": 40",
            "says part `part-00000.bin` has 3 records in 40 bytes",
        ),
    ] {
        fs::write(&path, text.replacen(from, to, 1)).expect("edited");
        let error = Manifest::read::<u64>(&dir.0).expect_err(reason);
        assert!(error.to_string().ends_with(reason), "{error}");
    }
    fs::write(&path, "not json").expect("edited");
    assert!(
        Manifest::read::<u64>(&dir.0)
            .expect_err("json")
            .to_string()
            .contains("isn't a manifest")
    );
}

#[test]
fn a_full_map_refuses_ids_that_do_not_rise() {
    // Two parts written separately, then put in the wrong order in the manifest...
    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 2).expect("written");
    let path = dir.0.join(snapshot::MANIFEST);
    let mut manifest: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("json");
    manifest["parts"].as_array_mut().expect("parts").reverse();
    fs::write(&path, manifest.to_string()).expect("edited");
    assert!(matches!(
        crate::support::map::<u64>(&dir.0, Verify::Full),
        Err(Error::IdOrder { previous: 12, id: 7 })
    ));
    assert!(matches!(
        snapshot::load::<u64>(&dir.0),
        Err(Error::IdOrder { previous: 12, id: 7 })
    ));
}

#[test]
fn a_missing_snapshot_is_an_io_error_naming_the_manifest() {
    let dir = TempDir::new();
    let error = crate::support::map::<u64>(&dir.0, Verify::Full).expect_err("missing");
    assert!(matches!(&error, Error::Io { path, .. } if path.ends_with(snapshot::MANIFEST)));
    assert!(std::error::Error::source(&error).is_some());
}

#[test]
fn a_mapped_snapshot_names_the_path_its_layout_really_runs() {
    for isa in Isa::available() {
        // 64-bit values alone are one column: every path has a kernel for it.
        assert_eq!(Mapped::<u64>::path_for(isa, false), isa);
        // Interleaved layouts have a vector kernel only for 64-bit records with ids on AVX-512.
        let with_ids = Mapped::<u64>::path_for(isa, true);
        let wide = Mapped::<[u64; 4]>::path_for(isa, true);
        match isa {
            Isa::Avx512 => assert_eq!(with_ids, Isa::Avx512),
            Isa::Avx2 => assert_eq!(with_ids, Isa::Popcnt),
            _ => assert!(matches!(with_ids, Isa::Scalar | Isa::Popcnt), "{isa}: {with_ids}"),
        }
        assert!(matches!(wide, Isa::Scalar | Isa::Popcnt), "{isa}: {wide}");
        assert_eq!(Mapped::<[u64; 4]>::path_for(isa, false), wide);
    }

    let mut rng = Rng::new(11);
    let values: Vec<[u64; 4]> = (0..100).map(|_| rng.value()).collect();
    let records = with_ids(&mut rng, &values);
    let dir = TempDir::new();
    snapshot::write(&dir.0, &records, 1_000).expect("written");
    for isa in Isa::available() {
        let mapped = crate::support::map_with_isa::<[u64; 4]>(&dir.0, Verify::SizesOnly, isa).expect("maps");
        assert_eq!(mapped.path(), Mapped::<[u64; 4]>::path_for(isa, true));
        assert_eq!(mapped.variant(), format!("mapped/{}", mapped.path()));
    }
}

/// Load, map and search the snapshot in `dir` every way the crate offers, reading every record of
/// whatever opens. Any of it may fail; none of it may panic.
fn exercise<V: Value>(dir: &std::path::Path) {
    let _ = Manifest::read::<V>(dir);
    if let Ok(records) = snapshot::load::<V>(dir) {
        let query = records
            .iter()
            .next()
            .map_or_else(|| V::from_words(&[0; 4][..V::WORDS]), |(_, value)| value);
        let _ = search(&Scan::new(Arc::new(records)), query, &Options::new(V::BITS / 4));
    }
    for verify in [Verify::Full, Verify::SizesOnly] {
        if let Ok(mapped) = crate::support::map::<V>(dir, verify) {
            for position in 0..mapped.len() {
                let _ = (mapped.id(position), mapped.value(position));
            }
            let _ = search(
                &mapped,
                V::from_words(&[0; 4][..V::WORDS]),
                &Options::new(V::BITS).threads(2),
            );
        }
    }
}

/// One random change to `text`: a byte flipped, dropped or repeated, a number replaced by one at
/// an edge, or a part's file name replaced by one that points somewhere else.
fn mutate_manifest(rng: &mut Rng, text: &str) -> Vec<u8> {
    let mut bytes = text.as_bytes().to_vec();
    match rng.below(4) {
        0 => {
            let at = rng.below(bytes.len());
            bytes[at] ^= 1 << rng.below(8);
        }
        1 => {
            let at = rng.below(bytes.len());
            bytes.remove(at);
        }
        2 => {
            let at = rng.below(bytes.len());
            bytes.insert(at, bytes[at]);
        }
        _ => {
            let numbers: Vec<(usize, usize)> = text
                .char_indices()
                .filter(|&(at, c)| c.is_ascii_digit() && !text[..at].ends_with(|p: char| p.is_ascii_alphanumeric()))
                .map(|(at, _)| {
                    (
                        at,
                        at + text[at..]
                            .find(|c: char| !c.is_ascii_digit())
                            .unwrap_or(text.len() - at),
                    )
                })
                .collect();
            let (start, end) = numbers[rng.below(numbers.len())];
            let replacement = [
                "0",
                "1",
                "8",
                "40",
                "4294967295",
                "4294967296",
                "18446744073709551615",
                "18446744073709551616",
                "4611686018427387904",
                "-1",
                "1.5",
                "null",
                "\"..\"",
            ][rng.below(13)];
            bytes.splice(start..end, replacement.bytes());
        }
    }
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let names = [
        "..",
        "",
        "/etc/hostname",
        "MANIFEST.json",
        "part-00000.bin",
        "missing.bin",
        "a\u{0}b",
    ];
    if rng.below(5) == 0 {
        let name = names[rng.below(names.len())];
        return text.replacen("part-00001.bin", name, 1).into_bytes();
    }
    text.into_bytes()
}

fn fuzz<V: Value>(seed: u64, ids: bool, rounds: usize) {
    let mut rng = Rng::new(seed);
    let values: Vec<V> = (0..200).map(|_| rng.value()).collect();
    let records = if ids {
        with_ids(&mut rng, &values)
    } else {
        Records::from_values(values).expect("fits")
    };
    let dir = TempDir::new();
    snapshot::write(&dir.0, &records, 70).expect("written");
    let manifest_path = dir.0.join(snapshot::MANIFEST);
    let manifest = fs::read_to_string(&manifest_path).expect("manifest");
    let parts: Vec<(std::path::PathBuf, Vec<u8>)> = (0..3)
        .map(|part| {
            let path = dir.0.join(format!("part-{part:05}.bin"));
            let bytes = fs::read(&path).expect("part");
            (path, bytes)
        })
        .collect();
    for round in 0..rounds {
        fs::write(&manifest_path, &manifest).expect("restored");
        for (path, bytes) in &parts {
            fs::write(path, bytes).expect("restored");
        }
        let (path, mut bytes) = if rng.below(3) == 0 {
            let (path, bytes) = &parts[rng.below(parts.len())];
            let mut bytes = bytes.clone();
            match rng.below(3) {
                0 => {
                    let at = rng.below(bytes.len());
                    bytes[at] ^= 1 << rng.below(8);
                }
                1 => bytes.truncate(rng.below(bytes.len())),
                _ => bytes.extend(std::iter::repeat_n(0xff, 8 * (1 + rng.below(5)))),
            }
            (path.clone(), bytes)
        } else {
            (manifest_path.clone(), mutate_manifest(&mut rng, &manifest))
        };
        // A second change in a third of the rounds...
        if rng.below(3) == 0 && path == manifest_path {
            bytes = mutate_manifest(&mut rng, &String::from_utf8_lossy(&bytes));
        }
        fs::write(&path, &bytes).expect("damaged");
        let outcome = std::panic::catch_unwind(|| exercise::<V>(&dir.0));
        assert!(
            outcome.is_ok(),
            "round {round} of seed {seed} panicked with {}:\n{}",
            path.display(),
            String::from_utf8_lossy(&fs::read(&manifest_path).unwrap_or_default())
        );
    }
}

#[test]
fn no_damage_to_a_manifest_or_a_part_makes_a_reader_panic() {
    fuzz::<u64>(1, true, 400);
    fuzz::<u64>(2, false, 200);
    fuzz::<[u64; 4]>(3, true, 400);
    fuzz::<[u64; 4]>(4, false, 200);
}

#[test]
fn a_manifest_whose_ids_are_not_the_parts_is_refused_and_numbers_past_u64_do_not_overflow() {
    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 10).expect("written");
    let path = dir.0.join(snapshot::MANIFEST);
    let text = fs::read_to_string(&path).expect("manifest");
    fs::write(&path, text.replacen("\"last_id\": 12", "\"last_id\": 13", 1)).expect("edited");
    for error in [
        snapshot::load::<u64>(&dir.0).expect_err("last id"),
        crate::support::map::<u64>(&dir.0, Verify::Full).expect_err("last id"),
    ] {
        assert!(
            error
                .to_string()
                .ends_with("begin and end with: `7` to `13`, but the parts hold `7` to `12`"),
            "{error}"
        );
    }
    // Checking sizes only doesn't read the ids...
    assert!(crate::support::map::<u64>(&dir.0, Verify::SizesOnly).is_ok());

    // 2^60 records of 16 bytes overflow a u64 of bytes; it's an error, not an overflow...
    let huge = text
        .replacen("\"records\": 3,", "\"records\": 1152921504606846976,", 2)
        .replacen("\"bytes\": 48", "\"bytes\": 0", 1);
    fs::write(&path, huge).expect("edited");
    let error = Manifest::read::<u64>(&dir.0).expect_err("overflow");
    assert!(error.to_string().contains("records in 0 bytes"), "{error}");

    fs::write(
        &path,
        text.replacen("\"first_id\": 7", "\"first_id\": 7, \"ids\": false", 1),
    )
    .expect("edited");
    assert!(Manifest::read::<u64>(&dir.0).is_err());
}

#[test]
fn a_part_that_is_a_directory_is_refused() {
    let dir = TempDir::new();
    snapshot::write(&dir.0, &Records::<u64>::with_ids(), 10).expect("written");
    let part = dir.0.join("part-00000.bin");
    fs::remove_file(&part).expect("removed");
    fs::create_dir(&part).expect("a directory in its place");
    for error in [
        snapshot::load::<u64>(&dir.0).expect_err("directory"),
        crate::support::map::<u64>(&dir.0, Verify::SizesOnly).expect_err("directory"),
    ] {
        assert!(matches!(error, Error::Snapshot { .. } | Error::Io { .. }), "{error}");
    }
}

/// Where `a_snapshot_of_more_parts_than_open_files_allowed_loads_and_maps` leaves its snapshot for
/// the run of this test binary it starts.
const MANY_PARTS_DIR: &str = "LEGIT_HAMMING_TEST_MANY_PARTS_DIR";

#[test]
#[cfg(unix)]
fn a_snapshot_of_more_parts_than_open_files_allowed_loads_and_maps() {
    // 200 parts, read by this test binary run again with at most 48 files open: a reader that
    // held every part open at once would fail with too many open files...
    let records = Records::from_records((1..=200u64).map(|id| (id, id * 7))).expect("rise");
    let dir = TempDir::new();
    snapshot::write(&dir.0, &records, 1).expect("written");
    let binary = std::env::current_exe().expect("the test binary");
    let status = std::process::Command::new("sh")
        .args(["-c", "ulimit -n 48 && exec \"$0\" \"$@\""])
        .arg(&binary)
        .args([
            "--exact",
            "snapshot::many_parts_read_with_few_files_open",
            "--ignored",
            "--test-threads=1",
        ])
        .env(MANY_PARTS_DIR, &dir.0)
        .status()
        .expect("the test binary runs");
    assert!(
        status.success(),
        "reading 200 parts with 48 files open failed: {status}"
    );
}

#[test]
#[ignore = "run by a_snapshot_of_more_parts_than_open_files_allowed_loads_and_maps, with few files"]
fn many_parts_read_with_few_files_open() {
    let dir = std::path::PathBuf::from(std::env::var_os(MANY_PARTS_DIR).expect("started by its parent test"));
    let loaded = snapshot::load::<u64>(&dir).expect("loads");
    assert_eq!(loaded.len(), 200);
    for verify in [Verify::Full, Verify::SizesOnly] {
        let mapped = crate::support::map::<u64>(&dir, verify).expect("maps");
        assert_eq!(mapped.manifest().parts.len(), 200);
        assert_eq!(mapped.value(199), 200 * 7);
    }
}
