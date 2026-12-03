//! Snapshot files as the library and the service open them: the manifest read once within its
//! cap, a symbolic link where a file belongs refused, a part listed twice or under two names
//! refused, part names kept to a plain set and their number capped, a subset's ids as its exporter
//! chose, `verify` reading every part without a map, and no text of a manifest or a `CURRENT` in
//! what a load failure tells the log.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::Arc;

use legit_hamming::service::{Catalog, ErrorType, Event, Lane, Limits, Service, SetSpec, verify_snapshot};
use legit_hamming::{Error, Records, snapshot};
use serde_json::{Value as Json, json};

use crate::service::{SetDir, load_config, search};
use crate::support::TempDir;

/// The most parts a manifest may list, as the README states it.
const MAX_PARTS: usize = 65_536;

fn sample() -> Records<u64> {
    Records::from_records([(7, 0xffu64), (9, 0x0f), (12, 0)]).expect("ids rise")
}

fn read_manifest(dir: &Path) -> Json {
    serde_json::from_str(&fs::read_to_string(dir.join(snapshot::MANIFEST)).expect("a manifest")).expect("JSON")
}

fn write_manifest(dir: &Path, manifest: &Json) {
    fs::write(dir.join(snapshot::MANIFEST), manifest.to_string()).expect("written");
}

#[test]
fn the_library_refuses_a_manifest_or_a_part_that_is_a_symbolic_link() {
    let elsewhere = TempDir::new();
    fs::create_dir_all(&elsewhere.0).expect("a directory");

    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 10).expect("written");
    let part = dir.0.join("part-00000.bin");
    fs::rename(&part, elsewhere.0.join("part.bin")).expect("moved");
    symlink(elsewhere.0.join("part.bin"), &part).expect("a link");
    assert!(
        matches!(snapshot::load::<u64>(&dir.0), Err(Error::Snapshot { .. })),
        "a linked part is refused"
    );
    assert!(verify_snapshot(&dir.0).is_err());

    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 10).expect("written");
    let manifest = dir.0.join(snapshot::MANIFEST);
    fs::rename(&manifest, elsewhere.0.join("manifest.json")).expect("moved");
    symlink(elsewhere.0.join("manifest.json"), &manifest).expect("a link");
    assert!(matches!(
        snapshot::Manifest::read::<u64>(&dir.0),
        Err(Error::Snapshot { .. })
    ));
    assert!(matches!(snapshot::load::<u64>(&dir.0), Err(Error::Snapshot { .. })));
    assert!(verify_snapshot(&dir.0).is_err());

    // A snapshot directory that is itself a link, to a sound snapshot, is refused by every reader...
    let real = TempDir::new();
    snapshot::write(&real.0, &sample(), 10).expect("written");
    assert_eq!(snapshot::load::<u64>(&real.0).expect("sound"), sample());
    let linked = elsewhere.0.join("linked");
    symlink(&real.0, &linked).expect("a link");
    assert!(matches!(
        snapshot::Manifest::read::<u64>(&linked),
        Err(Error::Snapshot { reason, .. }) if reason.contains("symbolic link")
    ));
    assert!(matches!(snapshot::load::<u64>(&linked), Err(Error::Snapshot { .. })));
    assert!(matches!(snapshot::verify::<u64>(&linked), Err(Error::Snapshot { .. })));
    assert!(verify_snapshot(&linked).is_err());
    // SAFETY: the test owns the files and nothing writes them while they are mapped.
    assert!(unsafe { legit_hamming::Mapped::<u64>::open(&linked, legit_hamming::Verify::Full) }.is_err());
}

#[test]
fn a_manifest_is_read_once_within_its_cap_by_the_library_too() {
    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 10).expect("written");
    let path = dir.0.join(snapshot::MANIFEST);
    let text = fs::read_to_string(&path).expect("a manifest");
    let cap = 16 << 20;
    // Exactly at the cap, whitespace and all, it is read...
    fs::write(&path, format!("{text}{}", " ".repeat(cap - text.len()))).expect("padded");
    assert_eq!(snapshot::load::<u64>(&dir.0).expect("at the cap"), sample());
    // ...and a byte over, it isn't...
    fs::write(&path, format!("{text}{}", " ".repeat(cap + 1 - text.len()))).expect("padded");
    for error in [
        snapshot::Manifest::read::<u64>(&dir.0).expect_err("over the cap"),
        snapshot::load::<u64>(&dir.0).expect_err("over the cap"),
    ] {
        assert!(matches!(error, Error::Snapshot { .. }), "{error}");
    }
    assert!(verify_snapshot(&dir.0).is_err());
}

#[test]
fn a_part_listed_twice_or_under_two_names_is_refused() {
    // A values-only set has no ids to tell a part read twice: the manifest must...
    let dir = TempDir::new();
    let values = Records::from_values([1u64, 2, 3]).expect("values");
    snapshot::write(&dir.0, &values, 10).expect("written");
    let mut manifest = read_manifest(&dir.0);
    let part = manifest["parts"][0].clone();
    manifest["parts"] = json!([&part, &part]);
    manifest["records"] = json!(6);
    write_manifest(&dir.0, &manifest);
    assert!(matches!(snapshot::load::<u64>(&dir.0), Err(Error::Snapshot { .. })));
    assert!(verify_snapshot(&dir.0).is_err());
    // The manifest alone says so, before any part is looked at...
    assert!(matches!(
        snapshot::Manifest::read::<u64>(&dir.0),
        Err(Error::Snapshot { reason, .. }) if reason.contains("again")
    ));

    // ...and the same file under a second name...
    fs::hard_link(dir.0.join("part-00000.bin"), dir.0.join("part-00001.bin")).expect("a hard link");
    let mut alias = part;
    alias["file"] = json!("part-00001.bin");
    manifest["parts"] = json!([manifest["parts"][0].clone(), alias]);
    write_manifest(&dir.0, &manifest);
    assert!(matches!(snapshot::load::<u64>(&dir.0), Err(Error::Snapshot { .. })));
    assert!(verify_snapshot(&dir.0).is_err());

    // The service refuses it as a manifest, and serves nothing from it...
    let set = SetDir::new();
    set.write("twice", &values);
    let snapshot_dir = set.path().join("twice");
    let mut manifest = read_manifest(&snapshot_dir);
    manifest["parts"] = json!([manifest["parts"][0].clone(), manifest["parts"][0].clone()]);
    manifest["records"] = json!(6);
    write_manifest(&snapshot_dir, &manifest);
    set.point("twice");
    let catalog = Catalog::new(vec![SetSpec::index("m", set.path())], load_config(false)).expect("a catalog");
    let mut events = Vec::new();
    catalog.refresh(&mut |event| events.push(event.clone()));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::Failed { code: "manifest", .. })),
        "{events:?}"
    );
    assert!(!events.iter().any(|event| matches!(event, Event::Loaded { .. })));
}

#[test]
fn a_part_name_outside_the_plain_set_is_refused_and_one_at_the_bound_is_read() {
    let dir = TempDir::new();
    snapshot::write(&dir.0, &sample(), 10).expect("written");
    let manifest = read_manifest(&dir.0);
    for name in [
        String::new(),
        "a".repeat(129),
        "part 0.bin".to_owned(),
        ".part".to_owned(),
        "part:0".to_owned(),
        "pärt.bin".to_owned(),
        "../part-00000.bin".to_owned(),
    ] {
        let mut edited = manifest.clone();
        edited["parts"][0]["file"] = json!(name);
        write_manifest(&dir.0, &edited);
        assert!(
            matches!(snapshot::Manifest::read::<u64>(&dir.0), Err(Error::Snapshot { .. })),
            "the part name {name:?} is refused"
        );
    }
    let long = "a".repeat(128);
    fs::rename(dir.0.join("part-00000.bin"), dir.0.join(&long)).expect("renamed");
    let mut edited = manifest;
    edited["parts"][0]["file"] = json!(long);
    write_manifest(&dir.0, &edited);
    assert_eq!(snapshot::load::<u64>(&dir.0).expect("128 bytes is a name"), sample());
}

#[test]
fn a_manifest_of_more_parts_than_the_cap_is_refused() {
    let dir = TempDir::new();
    snapshot::write(&dir.0, &Records::<u64>::with_ids(), 10).expect("written");
    let mut manifest = read_manifest(&dir.0);
    let empty = manifest["parts"][0].clone();
    manifest["parts"] = Json::Array(
        (0..=MAX_PARTS)
            .map(|index| {
                let mut part = empty.clone();
                part["file"] = json!(format!("part-{index:06}.bin"));
                part
            })
            .collect(),
    );
    write_manifest(&dir.0, &manifest);
    let error = snapshot::Manifest::read::<u64>(&dir.0).expect_err("too many parts");
    assert!(error.to_string().contains(&MAX_PARTS.to_string()), "{error}");
}

#[test]
fn a_subset_returns_ids_when_exported_with_them_and_values_only_without() {
    let index = SetDir::new();
    let (with_ids, values_only) = (SetDir::new(), SetDir::new());
    let records = Records::from_records([(3, 0xf0u64), (5, 0xf1), (8, 0x0f)]).expect("ids rise");
    index.publish("i1", &records);
    with_ids.publish("s1", &Records::from_records([(5, 0xf1u64)]).expect("ids rise"));
    values_only.publish("s1", &Records::from_values([0xf1u64]).expect("values"));
    let state = TempDir::new();
    fs::create_dir_all(&state.0).expect("a state directory");
    let mut config = load_config(false);
    config.state_dir = Some(state.0.clone());
    config.write_changes = true;
    let catalog = Catalog::new(
        vec![
            SetSpec::index("images", index.path()),
            SetSpec::subset("images", "flagged", with_ids.path()),
            SetSpec::subset("images", "plain", values_only.path()),
        ],
        config,
    )
    .expect("a catalog");
    catalog.refresh(&mut |event| assert!(!matches!(event, Event::Failed { .. }), "{event:?}"));
    let service = Service::new(Arc::new(catalog), Limits::default(), 1);
    let request = |subset: &str| json!({"format": 1, "index": "images", "subset": subset, "width": 64, "radius": 0, "values": ["00000000000000f1"]});
    let found = search(&service, &request("flagged"), Lane::Fast).expect("answered");
    assert_eq!(
        found["queries"][0]["matches"],
        json!([{"id": 5, "value": "00000000000000f1", "distance": 0}])
    );
    let found = search(&service, &request("plain"), Lane::Fast).expect("answered");
    assert_eq!(
        found["queries"][0]["matches"],
        json!([{"value": "00000000000000f1", "distance": 0}])
    );
    // Either shape, a subset takes no changes...
    let change =
        json!({"format": 1, "index": "images", "subset": "flagged", "width": 64, "records": [[9, "00000000000000aa"]]});
    let error = service
        .change("app_1", "append", &change.to_string())
        .expect_err("a subset takes no changes");
    assert_eq!(error.error_type, ErrorType::InvalidOptions);
}

#[test]
fn verify_reads_every_part_and_finds_what_a_load_finds() {
    let dir = TempDir::new();
    let records = Records::from_records((0..1_000u64).map(|id| (id * 3, id.wrapping_mul(0x9e37_79b9_7f4a_7c15))))
        .expect("ids rise");
    snapshot::write(&dir.0, &records, 97).expect("written");
    let verified = verify_snapshot(&dir.0).expect("sound");
    assert_eq!(
        (verified.records, verified.parts, verified.first_id, verified.last_id),
        (1_000, 11, Some(0), Some(2_997))
    );
    // Parts in the wrong order: ids that don't rise...
    let mut manifest = read_manifest(&dir.0);
    manifest["parts"].as_array_mut().expect("parts").swap(0, 1);
    write_manifest(&dir.0, &manifest);
    assert!(verify_snapshot(&dir.0).is_err());
    manifest["parts"].as_array_mut().expect("parts").swap(0, 1);
    write_manifest(&dir.0, &manifest);
    // A damaged byte: a checksum that doesn't match...
    let part = dir.0.join("part-00004.bin");
    let mut bytes = fs::read(&part).expect("a part");
    bytes[10] ^= 1;
    fs::write(&part, bytes).expect("damaged");
    let error = verify_snapshot(&dir.0).expect_err("damaged");
    assert!(error.contains("SHA-256"), "{error}");
}

/// An edit of a manifest.
type Edit = fn(&mut Json);

/// A string no file the tests write holds, put where a manifest or a `CURRENT` holds text.
const MARKER: &str = "zq-marker-7f3a";

#[test]
fn no_text_of_a_manifest_or_current_reaches_what_a_load_failure_tells() {
    let set = SetDir::new();
    let records = sample();
    set.publish("good", &records);
    let catalog = Catalog::new(vec![SetSpec::index("m", set.path())], load_config(false)).expect("a catalog");
    let mut told = Vec::new();
    catalog.refresh(&mut |event| told.push(format!("{event:?}")));
    assert!(told.iter().any(|event| event.contains("Loaded")), "{told:?}");

    let edits: [(&str, Edit); 7] = [
        ("format", |manifest| manifest["format"] = json!(MARKER)),
        ("version", |manifest| manifest["version"] = json!(MARKER)),
        ("checksum", |manifest| manifest["parts"][0]["sha256"] = json!(MARKER)),
        ("part-name", |manifest| {
            manifest["parts"][0]["file"] = json!(format!("{MARKER} x"))
        }),
        ("part-path", |manifest| {
            manifest["parts"][0]["file"] = json!(format!("../{MARKER}"))
        }),
        ("part-missing", |manifest| manifest["parts"][0]["file"] = json!(MARKER)),
        ("covers", |manifest| manifest["covers_seq"] = json!(MARKER)),
    ];
    for (name, edit) in edits {
        set.write(name, &records);
        let dir = set.path().join(name);
        let mut manifest = read_manifest(&dir);
        edit(&mut manifest);
        write_manifest(&dir, &manifest);
        set.point(name);
        let mut events = Vec::new();
        catalog.refresh(&mut |event| events.push(format!("{event:?}")));
        assert!(
            events.iter().any(|event| event.contains("Failed")),
            "{name}: {events:?}"
        );
        // A label of a part's name may be told, but only one the format allows...
        let leaked: Vec<_> = events
            .iter()
            .filter(|event| event.contains(MARKER) && name != "part-missing")
            .collect();
        assert!(leaked.is_empty(), "{name}: {leaked:?}");
    }
    for current in [
        format!("{MARKER} {MARKER}\n"),
        format!("{MARKER}/x\n"),
        format!("{}\n", MARKER.repeat(20)),
        format!("{MARKER}\n{MARKER}\n"),
    ] {
        set.point("good");
        catalog.refresh(&mut |_| {});
        fs::write(set.path().join("CURRENT"), &current).expect("CURRENT is written");
        let mut events = Vec::new();
        catalog.refresh(&mut |event| events.push(format!("{event:?}")));
        assert!(
            events.iter().any(|event| event.contains("Refused")),
            "{current:?}: {events:?}"
        );
        assert!(
            events.iter().all(|event| !event.contains(MARKER)),
            "{current:?}: {events:?}"
        );
    }
    let mut bytes = MARKER.as_bytes().to_vec();
    bytes.push(0xff);
    fs::write(set.path().join("CURRENT"), bytes).expect("CURRENT is written");
    let mut events = Vec::new();
    catalog.refresh(&mut |event| events.push(format!("{event:?}")));
    assert!(events.iter().all(|event| !event.contains(MARKER)), "{events:?}");
}
