//! Publishing a snapshot: naming it in `CURRENT` once it, and the name of it, are durable.

use std::path::Path;

use super::catalog::is_snapshot_name;
use super::{CURRENT, CURRENT_SHA256};
use crate::error::{Error, Result};
use crate::snapshot::{self, Step};

/// Name the snapshot `name`, already written whole in the set directory `set`, in `set`'s
/// `CURRENT`, so a service serves it, durably and in the order a reader relies on:
///
/// 1. each part the manifest lists, the manifest, and the snapshot's directory are synced, then
///    `set`, which holds the snapshot directory's name;
/// 2. `CURRENT.sha256` is written beside `CURRENT` with the manifest's SHA-256, through a new file
///    synced and renamed into place (see [`CURRENT_SHA256`]);
/// 3. `CURRENT` is written the same way, naming `name`;
/// 4. `set` is synced again, which holds both names.
///
/// A power loss at any moment leaves `CURRENT` naming the snapshot it named, or this one whole.
/// A snapshot [`snapshot::write`] wrote is synced already, and syncing it again costs little; one an
/// exporter wrote by other means is made durable here. Files and directories are synced as the
/// platform allows: on Unix every one, elsewhere the files only.
///
/// ```
/// use legit_hamming::{Records, service, snapshot};
///
/// let set = std::env::temp_dir().join(format!("legit-hamming-publish-doc-{}", std::process::id()));
/// snapshot::write(&set.join("2026-12-13"), &Records::from_records([(7, 0xffu64)])?, 1_000)?;
/// service::publish(&set, "2026-12-13")?;
/// assert_eq!(std::fs::read_to_string(set.join(service::CURRENT))?, "2026-12-13\n");
/// # std::fs::remove_dir_all(&set).ok();
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
///
/// # Errors
///
/// [`Error::Snapshot`] for a `name` that isn't a snapshot name `CURRENT` can give, or a manifest
/// that can't be read or isn't one; [`Error::Io`] when a file can't be synced, written or renamed,
/// in which case `CURRENT` names what it named before, or this snapshot.
pub fn publish(set: &Path, name: &str) -> Result<()> {
    if !is_snapshot_name(name) {
        return Err(Error::snapshot(
            set.join(name),
            "isn't a snapshot name: 1 to 128 of `A-Z`, `a-z`, `0-9`, `.`, `_`, `:` and `-`, not starting with `.`",
        ));
    }
    let (_, manifest, digest) = snapshot::read_manifest_summed(&set.join(name))?;
    let parts: Vec<&str> = manifest.parts.iter().map(|part| part.file.as_str()).collect();
    for step in publish_steps(set, name, &parts, &digest) {
        step.run()?;
    }
    Ok(())
}

/// The steps [`publish`] takes, in order, for the snapshot `name` of the set directory `set` whose
/// manifest lists `parts` and has the SHA-256 `digest`.
pub(crate) fn publish_steps(set: &Path, name: &str, parts: &[&str], digest: &str) -> Vec<Step> {
    let dir = set.join(name);
    let mut steps: Vec<Step> = parts.iter().map(|part| Step::SyncFile(dir.join(part))).collect();
    steps.push(Step::SyncFile(dir.join(snapshot::MANIFEST)));
    steps.push(Step::SyncDir(dir));
    steps.push(Step::SyncDir(set.to_owned()));
    let line = format!("{digest}  {name}/{}\n", snapshot::MANIFEST);
    for (file, bytes) in [(CURRENT_SHA256, line), (CURRENT, format!("{name}\n"))] {
        let new = set.join(format!("{file}.new"));
        steps.push(Step::Write(new.clone(), bytes.into_bytes()));
        steps.push(Step::SyncFile(new.clone()));
        steps.push(Step::Rename(new, set.join(file)));
    }
    steps.push(Step::SyncDir(set.to_owned()));
    steps
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::Records;

    #[test]
    fn the_snapshot_and_its_name_are_durable_before_current_names_it() {
        let set = Path::new("sets").join("images");
        let dir = set.join("s1");
        let digest = "ab".repeat(32);
        let steps = publish_steps(&set, "s1", &["part-00000.bin", "part-00001.bin"], &digest);
        let new = |file: &str| set.join(format!("{file}.new"));
        assert_eq!(
            steps,
            [
                Step::SyncFile(dir.join("part-00000.bin")),
                Step::SyncFile(dir.join("part-00001.bin")),
                Step::SyncFile(dir.join("MANIFEST.json")),
                Step::SyncDir(dir.clone()),
                Step::SyncDir(set.clone()),
                Step::Write(
                    new(CURRENT_SHA256),
                    format!("{digest}  s1/MANIFEST.json\n").into_bytes()
                ),
                Step::SyncFile(new(CURRENT_SHA256)),
                Step::Rename(new(CURRENT_SHA256), set.join(CURRENT_SHA256)),
                Step::Write(new(CURRENT), b"s1\n".to_vec()),
                Step::SyncFile(new(CURRENT)),
                Step::Rename(new(CURRENT), set.join(CURRENT)),
                Step::SyncDir(set.clone()),
            ]
        );
    }

    #[test]
    fn a_published_snapshot_is_named_with_its_manifest_s_sum() {
        let set = std::env::temp_dir().join(format!("legit-hamming-publish-{}", std::process::id()));
        let _ = fs::remove_dir_all(&set);
        let records = Records::from_records([(7, 0xffu64), (9, 1)]).expect("ids rise");
        snapshot::write(&set.join("s1"), &records, 1).expect("written");
        publish(&set, "s1").expect("published");
        assert_eq!(fs::read_to_string(set.join(CURRENT)).expect("CURRENT"), "s1\n");
        let manifest = fs::read(set.join("s1").join(snapshot::MANIFEST)).expect("the manifest");
        assert_eq!(
            fs::read_to_string(set.join(CURRENT_SHA256)).expect("the sum"),
            format!("{}  s1/MANIFEST.json\n", snapshot::sha256_hex(&manifest))
        );
        assert!(!set.join("CURRENT.new").exists() && !set.join("CURRENT.sha256.new").exists());
        // A name `CURRENT` can't give, and a snapshot with no manifest, are refused, and `CURRENT`
        // still names what it did...
        assert!(publish(&set, "../s1").is_err());
        assert!(publish(&set, ".s1").is_err());
        fs::create_dir_all(set.join("s2")).expect("a directory");
        assert!(publish(&set, "s2").is_err());
        assert_eq!(fs::read_to_string(set.join(CURRENT)).expect("CURRENT"), "s1\n");
        let _ = fs::remove_dir_all(&set);
    }
}
