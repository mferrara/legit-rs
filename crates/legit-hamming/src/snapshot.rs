//! Snapshot files: a set of records on disk, in parts, with a manifest of checksums.
//!
//! A snapshot is a directory holding `MANIFEST.json` and one or more part files. A part is
//! fixed-width little-endian records one after another, with no header:
//!
//! - with ids, 8 bytes of id (an unsigned 64-bit integer), then the value: 16 bytes a record at
//!   64 bits, 40 at 256;
//! - without ids, the value alone: 8 or 32 bytes a record.
//!
//! The value is an unsigned little-endian integer, least significant byte first, so a 256-bit
//! value's bytes are its hex form's bytes reversed. Records are in rising id order across all the
//! parts, in the manifest's order. The manifest is JSON:
//!
//! ```json
//! {"format": "legit-hamming-snapshot", "version": 1, "width": 64, "ids": true,
//!  "record_bytes": 16, "records": 3, "first_id": 7, "last_id": 12,
//!  "parts": [{"file": "part-00000.bin", "records": 3, "bytes": 48,
//!             "sha256": "<64 hex digits>"}]}
//! ```
//!
//! `first_id` and `last_id` are `null` without ids, or with no records. `sha256` is the SHA-256 of
//! the part's bytes, as `sha256sum` prints it. An exporter may add `covers_seq`, an unsigned
//! integer: its statement that every change up to that position of a change log is reflected in
//! the snapshot ([`write_covering`] writes it). The search service replays the changes logged
//! above it over the snapshot, and shortens its log on the strength of it; the library reads it and
//! gives it no other meaning, and a manifest without it is read as without one. A writer writes the
//! parts first and the manifest last, so a directory with a manifest is complete. A snapshot is
//! never changed once written: a merge writes a new one.
//!
//! [`write()`] makes a snapshot durable before it returns: each part is synced, then the manifest is
//! written to a file beside its name, synced, and renamed into place, and then the directory is
//! synced (on Unix; elsewhere a directory can't be opened to sync). The name of the snapshot's
//! directory in the directory that holds it is the publisher's to make durable, with `CURRENT`:
//! [`service::publish`](crate::service::publish) does both.
//!
//! A snapshot of no records has two forms, and both load as an empty set: a manifest that lists no
//! part, and one that lists one empty part. [`write()`] writes the second, `part-00000.bin` of 0
//! bytes.
//!
//! A manifest is at most [`MANIFEST_MAX_BYTES`] and lists at most [`MAX_PARTS`] parts, each named
//! by 1 to [`PART_NAME_MAX`] bytes of `A-Z`, `a-z`, `0-9`, `.`, `_` and `-`, not starting with `.`,
//! no two the same name or the same file. A reader opens the manifest and each part once, refuses a
//! symbolic link or anything but a file in their place, and checks the size and, on Unix, the
//! identity (device and inode) of the handle it opened against the name it checked.

use std::collections::HashSet;
use std::fmt::Display;
use std::fs::{self, File, Metadata};
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::error::{Error, Result};
use crate::records::Records;
use crate::value::Value;

/// The `format` of a manifest.
pub const FORMAT: &str = "legit-hamming-snapshot";
/// The version of the format this crate reads and writes.
pub const VERSION: u32 = 1;
/// The manifest's file name.
pub const MANIFEST: &str = "MANIFEST.json";
/// The largest manifest read, in bytes: 16 MiB, room for every part [`MAX_PARTS`] allows.
pub const MANIFEST_MAX_BYTES: u64 = 16 << 20;
/// The most parts a manifest may list: 65,536.
pub const MAX_PARTS: usize = 65_536;
/// The longest name of a part file, in bytes: 128.
pub const PART_NAME_MAX: usize = 128;

/// The records read and checked at a time: each part is read in chunks of this many.
const CHUNK: usize = 4096;

/// A snapshot's manifest: what its parts hold, and their checksums.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Manifest {
    /// Always [`FORMAT`].
    pub format: String,
    /// The format version, [`VERSION`].
    pub version: u32,
    /// The value width in bits: 64 or 256.
    pub width: u32,
    /// Whether each record starts with an id.
    pub ids: bool,
    /// The size of a record in bytes.
    pub record_bytes: u32,
    /// How many records the parts hold in all.
    pub records: u64,
    /// The first record's id.
    pub first_id: Option<u64>,
    /// The last record's id.
    pub last_id: Option<u64>,
    /// The parts, in record order.
    pub parts: Vec<Part>,
    /// The position in a change log up to which, by the exporter's statement, every change is
    /// reflected in the snapshot, if it gives one. This library reads and reports it; the search
    /// service replays the changes above it over the snapshot and drops from its log the changes
    /// at or below it. No checksum of the manifest's own covers it: `CURRENT.sha256` beside
    /// `CURRENT` does, when the publisher writes one (see
    /// [`service::CURRENT_SHA256`](crate::service::CURRENT_SHA256)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covers_seq: Option<u64>,
}

/// One part file of a snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct Part {
    /// The file's name inside the snapshot directory: 1 to [`PART_NAME_MAX`] bytes of `A-Z`,
    /// `a-z`, `0-9`, `.`, `_` and `-`, not starting with `.`.
    pub file: String,
    /// How many records it holds.
    pub records: u64,
    /// Its size in bytes.
    pub bytes: u64,
    /// The SHA-256 of its bytes, as lower-case hex.
    pub sha256: String,
}

/// What is wrong with a snapshot file, in words that quote nothing the file holds. Every reason of
/// an [`Error::Snapshot`] this crate gives while reading a snapshot begins with one of these, the
/// detail after it, so a service can log the words alone: [`Fault::of`] finds them again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fault {
    Parse,
    TooLarge,
    Format,
    Width,
    RecordBytes,
    PartCount,
    PartName,
    PartTwice,
    PartSize,
    RecordCount,
    IdsWithout,
    IdRange,
    Link,
    NotFile,
    DirLink,
    NotDir,
    FileSize,
    Changed,
    BigEndian,
}

impl Fault {
    const ALL: [Self; 19] = [
        Self::Parse,
        Self::TooLarge,
        Self::Format,
        Self::Width,
        Self::RecordBytes,
        Self::PartCount,
        Self::PartName,
        Self::PartTwice,
        Self::PartSize,
        Self::RecordCount,
        Self::IdsWithout,
        Self::IdRange,
        Self::Link,
        Self::NotFile,
        Self::DirLink,
        Self::NotDir,
        Self::FileSize,
        Self::Changed,
        Self::BigEndian,
    ];

    /// The words, with `": "` after them when a detail follows. None is the start of another.
    pub(crate) const fn text(self) -> &'static str {
        match self {
            Self::Parse => "isn't a manifest: ",
            Self::TooLarge => "is larger than a manifest may be: ",
            Self::Format => "isn't a manifest of the format and version this crate reads: ",
            Self::Width => "is of another width: ",
            Self::RecordBytes => "gives a record size that isn't the format's: ",
            Self::PartCount => "lists more parts than a snapshot may have: ",
            Self::PartName => {
                "names a part that isn't 1 to 128 of `A-Z`, `a-z`, `0-9`, `.`, `_` and `-`, not starting with `.`: "
            }
            Self::PartTwice => "lists one file as two parts: ",
            Self::PartSize => "gives a part a size that isn't its records': ",
            Self::RecordCount => "gives a record count that isn't its parts': ",
            Self::IdsWithout => "gives a first or last id for records without ids",
            Self::IdRange => "gives ids that aren't the ones its parts begin and end with: ",
            Self::Link => "is a symbolic link; a snapshot holds files",
            Self::NotFile => "isn't a file",
            Self::DirLink => "is a symbolic link; a snapshot is a directory",
            Self::NotDir => "isn't a directory",
            Self::FileSize => "isn't the size the manifest says: ",
            Self::Changed => "changed while it was opened; a snapshot's files never change",
            Self::BigEndian => "can't be mapped on a big-endian CPU; load it",
        }
    }

    /// The fault a reason this crate gave begins with.
    pub(crate) fn of(reason: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|fault| reason.starts_with(fault.text()))
    }

    /// The words alone, without what would follow them.
    pub(crate) fn words(self) -> &'static str {
        self.text().trim_end_matches(": ")
    }

    /// An [`Error::Snapshot`] for `path` of this fault, with `detail` after its words.
    pub(crate) fn at(self, path: &Path, detail: impl Display) -> Error {
        Error::snapshot(path, format!("{}{detail}", self.text()))
    }
}

impl Manifest {
    /// Read the manifest of the snapshot in `dir`, and check it describes values of type `V`.
    ///
    /// The file is opened once and read once, up to [`MANIFEST_MAX_BYTES`]: it must be a file,
    /// not a symbolic link, and the file its name gave when it was opened.
    ///
    /// # Errors
    ///
    /// [`Error::Io`] if it can't be read, and [`Error::Snapshot`] if it is a symbolic link or not a
    /// file, is larger than [`MANIFEST_MAX_BYTES`], isn't a manifest of this format and version, or
    /// its width, record size, counts or part names don't add up.
    pub fn read<V: Value>(dir: &Path) -> Result<Self> {
        let (path, manifest) = read_manifest(dir)?;
        manifest.check::<V>(&path)?;
        Ok(manifest)
    }

    /// Check the manifest at `path` describes values of type `V` and adds up: its format, width,
    /// record size, part count, part names and sizes, and record count.
    pub(crate) fn check<V: Value>(&self, path: &Path) -> Result<()> {
        if self.format != FORMAT || self.version != VERSION {
            return Err(Fault::Format.at(
                path,
                format_args!(
                    "it is format `{}` version {}; this crate reads `{FORMAT}` version {VERSION}",
                    self.format, self.version
                ),
            ));
        }
        if self.width != V::BITS {
            return Err(Fault::Width.at(
                path,
                format_args!("holds {}-bit values, not {}-bit", self.width, V::BITS),
            ));
        }
        if self.record_bytes != record_bytes::<V>(self.ids) {
            return Err(Fault::RecordBytes.at(
                path,
                format_args!(
                    "says records are {} bytes; they're {}",
                    self.record_bytes,
                    record_bytes::<V>(self.ids)
                ),
            ));
        }
        if self.parts.len() > MAX_PARTS {
            return Err(Fault::PartCount.at(path, format_args!("{} parts; at most {MAX_PARTS}", self.parts.len())));
        }
        let mut names = HashSet::with_capacity(self.parts.len());
        let mut total = 0u64;
        for (index, part) in self.parts.iter().enumerate() {
            if !is_part_name(&part.file) {
                return Err(Fault::PartName.at(path, format_args!("part {index} (from 0) is `{}`", part.file)));
            }
            if !names.insert(part.file.as_str()) {
                return Err(Fault::PartTwice.at(path, format_args!("part {index} (from 0) is `{}` again", part.file)));
            }
            if part.records.checked_mul(u64::from(self.record_bytes)) != Some(part.bytes) {
                return Err(Fault::PartSize.at(
                    path,
                    format_args!(
                        "says part `{}` has {} records in {} bytes",
                        part.file, part.records, part.bytes
                    ),
                ));
            }
            total = total.saturating_add(part.records);
        }
        if total != self.records {
            return Err(Fault::RecordCount.at(
                path,
                format_args!("says {} records, but its parts hold {total}", self.records),
            ));
        }
        if total > u64::from(u32::MAX) {
            return Err(Error::TooManyRecords);
        }
        if !self.ids && (self.first_id.is_some() || self.last_id.is_some()) {
            return Err(Fault::IdsWithout.at(path, ""));
        }
        Ok(())
    }

    /// The bytes of every part together: what [`load_counting`] reads.
    #[must_use]
    pub fn part_bytes(&self) -> u64 {
        self.parts
            .iter()
            .fold(0u64, |total, part| total.saturating_add(part.bytes))
    }

    /// Check that `first` and `last`, the ids the parts begin and end with, are the ones the
    /// manifest gives.
    pub(crate) fn check_ids(&self, path: &Path, first: Option<u64>, last: Option<u64>) -> Result<()> {
        if !self.ids || (first == self.first_id && last == self.last_id) {
            return Ok(());
        }
        let show = |id: Option<u64>| id.map_or_else(|| "none".to_owned(), |id| format!("`{id}`"));
        Err(Fault::IdRange.at(
            path,
            format_args!(
                "{} to {}, but the parts hold {} to {}",
                show(self.first_id),
                show(self.last_id),
                show(first),
                show(last)
            ),
        ))
    }
}

/// Whether `name` can be a part file's name: 1 to [`PART_NAME_MAX`] bytes of `A-Z`, `a-z`, `0-9`,
/// `.`, `_` and `-`, not starting with `.`, so it names one file inside the snapshot directory on
/// every platform.
fn is_part_name(name: &str) -> bool {
    (1..=PART_NAME_MAX).contains(&name.len())
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

/// Open the file `path` names to read, refusing a symbolic link or anything but a file, and check
/// the handle opened is the file the name gave when it was checked: a file, and on Unix the same
/// device and inode. Returns the handle and its metadata, read from the handle.
pub(crate) fn open_file(path: &Path) -> Result<(File, Metadata)> {
    let named = fs::symlink_metadata(path).map_err(|error| Error::io(path, error))?;
    if named.file_type().is_symlink() {
        return Err(Fault::Link.at(path, ""));
    }
    if !named.is_file() {
        return Err(Fault::NotFile.at(path, ""));
    }
    let file = File::open(path).map_err(|error| Error::io(path, error))?;
    let opened = file.metadata().map_err(|error| Error::io(path, error))?;
    if !opened.is_file() || identity(&opened) != identity(&named) {
        return Err(Fault::Changed.at(path, ""));
    }
    Ok((file, opened))
}

/// A file's device and inode, which tell two names of one file apart from two files; `None` where
/// the platform doesn't give them.
#[cfg(unix)]
#[expect(
    clippy::unnecessary_wraps,
    reason = "the same signature as where the platform gives none"
)]
pub(crate) fn identity(metadata: &Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((metadata.dev(), metadata.ino()))
}

/// A file's device and inode, which tell two names of one file apart from two files; `None` where
/// the platform doesn't give them.
#[cfg(not(unix))]
pub(crate) const fn identity(_: &Metadata) -> Option<(u64, u64)> {
    None
}

/// Read the manifest of the snapshot in `dir`, opened once and read once up to
/// [`MANIFEST_MAX_BYTES`], and parse it, not yet checked against a width: its path, and it.
pub(crate) fn read_manifest(dir: &Path) -> Result<(PathBuf, Manifest)> {
    read_manifest_summed(dir).map(|(path, manifest, _)| (path, manifest))
}

/// [`read_manifest`], also giving the SHA-256 of the bytes read, as lower-case hex.
pub(crate) fn read_manifest_summed(dir: &Path) -> Result<(PathBuf, Manifest, String)> {
    // The directory itself, not only the files in it: a link to another is refused too...
    // (one that isn't there is told by its manifest's name, below)...
    if let Ok(named) = fs::symlink_metadata(dir) {
        if named.file_type().is_symlink() {
            return Err(Fault::DirLink.at(dir, ""));
        }
        if !named.is_dir() {
            return Err(Fault::NotDir.at(dir, ""));
        }
    }
    let path = dir.join(MANIFEST);
    let (file, metadata) = open_file(&path)?;
    let too_large = || Fault::TooLarge.at(&path, format_args!("more than {MANIFEST_MAX_BYTES} bytes"));
    if metadata.len() > MANIFEST_MAX_BYTES {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    file.take(MANIFEST_MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| Error::io(&path, error))?;
    if bytes.len() as u64 > MANIFEST_MAX_BYTES {
        return Err(too_large());
    }
    let manifest = serde_json::from_slice(&bytes).map_err(|error| Fault::Parse.at(&path, error))?;
    Ok((path, manifest, sha256_hex(&bytes)))
}

/// The size of a record in bytes.
#[must_use]
pub const fn record_bytes<V: Value>(ids: bool) -> u32 {
    (V::WORDS as u32 + if ids { 1 } else { 0 }) * 8
}

/// Write `records` as a snapshot in `dir`, at most `records_per_part` records a part, and return
/// its manifest. Creates `dir` if it doesn't exist.
///
/// The snapshot is durable when this returns: each part synced as it is written, then the manifest
/// written to `.MANIFEST.json.new`, synced, and renamed to `MANIFEST.json`, then `dir` synced (on
/// Unix). A failure before the rename can leave parts and `.MANIFEST.json.new` behind, never a
/// manifest; a failure of the directory's sync, after the rename, returns its error with
/// `MANIFEST.json` whole and in place, but not known to be on disk: a snapshot whose write failed
/// is never published. Syncing the name of `dir` in its parent is left to whoever publishes it.
///
/// # Errors
///
/// [`Error::Snapshot`] if `dir` already holds a manifest or the records would take more than
/// [`MAX_PARTS`] parts, and [`Error::Io`] if a file can't be written.
pub fn write<V: Value>(dir: &Path, records: &Records<V>, records_per_part: usize) -> Result<Manifest> {
    write_covering(dir, records, records_per_part, None)
}

/// [`write()`], with the manifest's `covers_seq`: the exporter's statement that every change up to
/// that position of the service's change log is reflected in the records.
///
/// ```
/// use legit_hamming::{Records, snapshot};
///
/// let dir = std::env::temp_dir().join(format!("legit-hamming-covering-doc-{}", std::process::id()));
/// let records = Records::from_records([(7, 0xffu64)])?;
/// let manifest = snapshot::write_covering(&dir, &records, 1_000, Some(41))?;
/// assert_eq!(snapshot::Manifest::read::<u64>(&dir)?.covers_seq, Some(41));
/// # assert_eq!(manifest.covers_seq, Some(41));
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), legit_hamming::Error>(())
/// ```
///
/// # Errors
///
/// As [`write()`].
pub fn write_covering<V: Value>(
    dir: &Path,
    records: &Records<V>,
    records_per_part: usize,
    covers_seq: Option<u64>,
) -> Result<Manifest> {
    let manifest_path = dir.join(MANIFEST);
    if manifest_path.exists() {
        return Err(Error::snapshot(
            manifest_path,
            "already exists; a snapshot is never overwritten",
        ));
    }
    let per_part = records_per_part.max(1);
    if records.len().div_ceil(per_part) > MAX_PARTS {
        return Err(Error::snapshot(
            manifest_path,
            format!("would list more than {MAX_PARTS} parts; write more records a part"),
        ));
    }
    fs::create_dir_all(dir).map_err(|error| Error::io(dir, error))?;
    let ids = records.has_ids();
    let mut parts = Vec::new();
    let mut start = 0;
    while start < records.len() || (start == 0 && parts.is_empty()) {
        let end = (start + per_part).min(records.len());
        let file = format!("part-{:05}.bin", parts.len());
        let path = dir.join(&file);
        let mut writer = BufWriter::new(File::create(&path).map_err(|error| Error::io(&path, error))?);
        let mut hasher = Sha256::new();
        let mut buffer = Vec::with_capacity(record_bytes::<V>(ids) as usize);
        for position in start..end {
            buffer.clear();
            if let Some(id) = records.id(position) {
                buffer.extend_from_slice(&id.to_le_bytes());
            }
            records.value(position).write_le(&mut buffer);
            hasher.update(&buffer);
            writer.write_all(&buffer).map_err(|error| Error::io(&path, error))?;
        }
        writer
            .into_inner()
            .map_err(|error| Error::io(&path, error.into_error()))?
            .sync_all()
            .map_err(|error| Error::io(&path, error))?;
        let count = (end - start) as u64;
        parts.push(Part {
            file,
            records: count,
            bytes: count * u64::from(record_bytes::<V>(ids)),
            sha256: hex(&hasher.finalize()),
        });
        if end == records.len() {
            break;
        }
        start = end;
    }
    let (first_id, last_id) = match records.ids() {
        Some(ids) => (ids.first().copied(), ids.last().copied()),
        None => (None, None),
    };
    let manifest = Manifest {
        format: FORMAT.to_owned(),
        version: VERSION,
        width: V::BITS,
        ids,
        record_bytes: record_bytes::<V>(ids),
        records: records.len() as u64,
        first_id,
        last_id,
        parts,
        covers_seq,
    };
    let text =
        serde_json::to_string_pretty(&manifest).map_err(|error| Error::snapshot(&manifest_path, error.to_string()))?;
    for step in manifest_steps(dir, (text + "\n").into_bytes()) {
        step.run()?;
    }
    Ok(manifest)
}

/// The name the manifest is written under before it is renamed into place: it can't be a part's,
/// which never starts with `.`, and a reader never opens it.
pub(crate) const MANIFEST_NEW: &str = ".MANIFEST.json.new";

/// One step of putting a file on disk durably.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// Create the file, or empty it, and write these bytes to it.
    Write(PathBuf, Vec<u8>),
    /// Make the file's bytes durable.
    SyncFile(PathBuf),
    /// Rename the first name to the second.
    Rename(PathBuf, PathBuf),
    /// Make the directory's names durable; nothing where a directory can't be synced.
    SyncDir(PathBuf),
}

impl Step {
    pub(crate) fn run(&self) -> Result<()> {
        match self {
            Self::Write(path, bytes) => fs::write(path, bytes).map_err(|error| Error::io(path, error)),
            Self::SyncFile(path) => sync_file(path).map_err(|error| Error::io(path, error)),
            Self::Rename(from, to) => fs::rename(from, to).map_err(|error| Error::io(to, error)),
            Self::SyncDir(dir) => sync_dir(dir).map_err(|error| Error::io(dir, error)),
        }
    }
}

/// The steps that put the manifest `bytes` of the snapshot in `dir` on disk once its parts are
/// synced, in order: written beside its name, synced, renamed into place, and the directory synced,
/// so the manifest a reader finds is whole, and a power loss leaves a whole manifest or none.
pub(crate) fn manifest_steps(dir: &Path, bytes: Vec<u8>) -> [Step; 4] {
    let new = dir.join(MANIFEST_NEW);
    [
        Step::Write(new.clone(), bytes),
        Step::SyncFile(new.clone()),
        Step::Rename(new, dir.join(MANIFEST)),
        Step::SyncDir(dir.to_owned()),
    ]
}

/// Make the bytes of the file at `path` durable: opened to read, which Unix syncs as it does a file
/// opened to write, so a file its owner made read-only is synced too.
#[cfg(unix)]
fn sync_file(path: &Path) -> std::io::Result<()> {
    File::open(path)?.sync_all()
}

/// Make the bytes of the file at `path` durable: opened to write, as this platform needs.
#[cfg(not(unix))]
fn sync_file(path: &Path) -> std::io::Result<()> {
    fs::OpenOptions::new().write(true).open(path)?.sync_all()
}

/// Make the names in the directory `dir` durable.
#[cfg(unix)]
pub(crate) fn sync_dir(dir: &Path) -> std::io::Result<()> {
    File::open(dir)?.sync_all()
}

/// A directory can't be opened to sync here: nothing is done.
#[cfg(not(unix))]
pub(crate) fn sync_dir(_: &Path) -> std::io::Result<()> {
    Ok(())
}

/// Check that every part of a snapshot is a file of the size its manifest says, and that no two
/// parts are one file, before anything is read or reserved, so a manifest can't make a reader set
/// aside more memory than its files hold or read one file twice. The parts are looked at by name,
/// not opened: each is opened once, when it is read, and checked again on its handle then.
pub(crate) fn check_parts(dir: &Path, manifest: &Manifest) -> Result<()> {
    let mut files = HashSet::with_capacity(manifest.parts.len());
    for (index, part) in manifest.parts.iter().enumerate() {
        let path = dir.join(&part.file);
        let metadata = fs::symlink_metadata(&path).map_err(|error| Error::io(&path, error))?;
        if metadata.file_type().is_symlink() {
            return Err(Fault::Link.at(&path, ""));
        }
        if !metadata.is_file() {
            return Err(Fault::NotFile.at(&path, ""));
        }
        check_size(&path, &metadata, part)?;
        if let Some(identity) = identity(&metadata)
            && !files.insert(identity)
        {
            return Err(Fault::PartTwice.at(
                &dir.join(MANIFEST),
                format_args!(
                    "part {index} (from 0), `{}`, is a part before it under another name",
                    part.file
                ),
            ));
        }
    }
    Ok(())
}

fn check_size(path: &Path, metadata: &Metadata, part: &Part) -> Result<()> {
    if metadata.len() == part.bytes {
        Ok(())
    } else {
        Err(Fault::FileSize.at(
            path,
            format_args!("is {} bytes; the manifest says {}", metadata.len(), part.bytes),
        ))
    }
}

/// Open one part of the snapshot in `dir` once, checking on the handle that it is the file its name
/// gave, of the size its manifest says.
pub(crate) fn open_part(dir: &Path, part: &Part) -> Result<(PathBuf, File)> {
    let path = dir.join(&part.file);
    let (file, metadata) = open_file(&path)?;
    check_size(&path, &metadata, part)?;
    Ok((path, file))
}

/// Read every part of the snapshot in `dir` that `manifest` lists, in order, each opened once and
/// read in chunks of whole records, giving each chunk to `each` and adding its bytes to `read`, and
/// check each part's SHA-256 once it is read.
fn read_parts(
    dir: &Path,
    manifest: &Manifest,
    read: &AtomicU64,
    mut each: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let record_bytes = manifest.record_bytes as usize;
    let mut buffer = vec![0u8; record_bytes * CHUNK];
    for part in &manifest.parts {
        let (path, mut file) = open_part(dir, part)?;
        let mut hasher = Sha256::new();
        let mut left = part.records;
        while left > 0 {
            let count = usize::try_from(left).map_or(CHUNK, |left| left.min(CHUNK));
            let bytes = &mut buffer[..count * record_bytes];
            file.read_exact(bytes).map_err(|error| Error::io(&path, error))?;
            read.fetch_add(bytes.len() as u64, Ordering::Relaxed);
            hasher.update(&*bytes);
            each(bytes)?;
            left -= count as u64;
        }
        check_sum(&path, &part.sha256, &hasher.finalize())?;
    }
    Ok(())
}

/// Read the snapshot in `dir` into memory, checking every part's SHA-256 and that ids rise.
///
/// No file can make it panic: whatever a damaged or hostile snapshot holds, it returns records or
/// one of the errors below, and it never sets aside more memory than the part files hold.
///
/// ```
/// use legit_hamming::{Records, snapshot};
///
/// let dir = std::env::temp_dir().join(format!("legit-hamming-doc-{}", std::process::id()));
/// let records = Records::from_records([(7, 0x0102_0304u64), (9, 0)])?;
/// snapshot::write(&dir, &records, 1_000)?;
/// assert_eq!(snapshot::load::<u64>(&dir)?, records);
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), legit_hamming::Error>(())
/// ```
///
/// # Errors
///
/// What [`Manifest::read`] returns; [`Error::Io`] if a part can't be read; [`Error::Snapshot`]
/// if a part is a symbolic link, isn't a file of the size the manifest says, is another part
/// under a second name, or the ids the parts begin and end with aren't the manifest's;
/// [`Error::Checksum`] if a part's SHA-256 isn't the manifest's; [`Error::IdOrder`] if an id
/// doesn't rise; and [`Error::OutOfMemory`] if the records' memory can't be set aside.
pub fn load<V: Value>(dir: &Path) -> Result<Records<V>> {
    load_counting(dir, &AtomicU64::new(0)).map(|(_, records)| records)
}

/// [`load`], also returning the manifest, and adding to `read` the bytes of the parts as they are
/// read, so another thread can report how far a load has got: [`Manifest::part_bytes`] is the
/// total it reaches.
///
/// # Errors
///
/// As [`load`].
pub fn load_counting<V: Value>(dir: &Path, read: &AtomicU64) -> Result<(Manifest, Records<V>)> {
    let (path, manifest) = read_manifest(dir)?;
    manifest.check::<V>(&path)?;
    let records = load_listed(dir, &manifest, read)?;
    Ok((manifest, records))
}

/// Read the parts `manifest`, already read from `dir` and checked for `V`, lists: what [`load`]
/// does once it has the manifest.
pub(crate) fn load_listed<V: Value>(dir: &Path, manifest: &Manifest, read: &AtomicU64) -> Result<Records<V>> {
    check_parts(dir, manifest)?;
    let mut records = if manifest.ids {
        Records::with_ids()
    } else {
        Records::values_only()
    };
    // At most `u32::MAX`, which `check` has made sure of...
    records.try_reserve(usize::try_from(manifest.records).unwrap_or(usize::MAX))?;
    let record_bytes = manifest.record_bytes as usize;
    read_parts(dir, manifest, read, |bytes| {
        for record in bytes.chunks_exact(record_bytes) {
            if manifest.ids {
                let (id, value) = record.split_at(8);
                records.push(
                    u64::from_le_bytes(id.try_into().expect("eight bytes")),
                    V::read_le(value),
                )?;
            } else {
                records.push_value(V::read_le(record))?;
            }
        }
        Ok(())
    })?;
    let ids = records.ids().unwrap_or_default();
    manifest.check_ids(&dir.join(MANIFEST), ids.first().copied(), ids.last().copied())?;
    Ok(records)
}

/// Check the snapshot in `dir` as [`load`] does, without holding its records: the manifest, and
/// every part read once in chunks of 4,096 records through a buffer, for its size, its SHA-256 and
/// that ids rise. Nothing is mapped, and the memory used doesn't grow with the snapshot.
///
/// ```
/// use legit_hamming::{Records, snapshot};
///
/// let dir = std::env::temp_dir().join(format!("legit-hamming-verify-doc-{}", std::process::id()));
/// snapshot::write(&dir, &Records::from_records([(7, 0xffu64), (9, 0)])?, 1)?;
/// assert_eq!(snapshot::verify::<u64>(&dir)?.parts.len(), 2);
/// # std::fs::remove_dir_all(&dir).ok();
/// # Ok::<(), legit_hamming::Error>(())
/// ```
///
/// # Errors
///
/// As [`load`], but for [`Error::OutOfMemory`].
pub fn verify<V: Value>(dir: &Path) -> Result<Manifest> {
    let (path, manifest) = read_manifest(dir)?;
    verify_listed::<V>(dir, &path, manifest)
}

/// What [`verify`] does once it has read the manifest at `path`.
pub(crate) fn verify_listed<V: Value>(dir: &Path, path: &Path, manifest: Manifest) -> Result<Manifest> {
    manifest.check::<V>(path)?;
    check_parts(dir, &manifest)?;
    let (mut first, mut previous): (Option<u64>, Option<u64>) = (None, None);
    let record_bytes = manifest.record_bytes as usize;
    read_parts(dir, &manifest, &AtomicU64::new(0), |bytes| {
        if !manifest.ids {
            return Ok(());
        }
        for record in bytes.chunks_exact(record_bytes) {
            let id = u64::from_le_bytes(record[..8].try_into().expect("eight bytes"));
            if let Some(previous) = previous
                && id <= previous
            {
                return Err(Error::IdOrder { previous, id });
            }
            first.get_or_insert(id);
            previous = Some(id);
        }
        Ok(())
    })?;
    manifest.check_ids(path, first, previous)?;
    Ok(manifest)
}

pub(crate) fn check_sum(path: &Path, expected: &str, actual: &[u8]) -> Result<()> {
    let actual = hex(actual);
    if actual == expected.to_ascii_lowercase() {
        Ok(())
    } else {
        Err(Error::Checksum {
            path: PathBuf::from(path),
            expected: expected.to_owned(),
            actual,
        })
    }
}

/// The SHA-256 of `bytes`, as lower-case hex.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    hex(&Sha256::digest(bytes))
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_manifest_is_written_beside_synced_renamed_and_its_directory_synced() {
        let dir = Path::new("snapshots").join("s1");
        let new = dir.join(MANIFEST_NEW);
        assert_eq!(
            manifest_steps(&dir, b"{}".to_vec()),
            [
                Step::Write(new.clone(), b"{}".to_vec()),
                Step::SyncFile(new.clone()),
                Step::Rename(new, dir.join(MANIFEST)),
                Step::SyncDir(dir.clone()),
            ]
        );
        assert!(!is_part_name(MANIFEST_NEW), "never a part's name");
    }

    #[test]
    fn a_written_snapshot_leaves_no_temporary_manifest() {
        let dir = std::env::temp_dir().join(format!("legit-hamming-manifest-steps-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let records = Records::from_records([(7, 0xffu64)]).expect("ids rise");
        write_covering(&dir, &records, 10, Some(3)).expect("written");
        assert!(!dir.join(MANIFEST_NEW).exists());
        assert_eq!(Manifest::read::<u64>(&dir).expect("read").covers_seq, Some(3));
        // One left by a write that stopped before its rename is no manifest, and is replaced...
        let again = dir.with_extension("again");
        let _ = fs::remove_dir_all(&again);
        fs::create_dir_all(&again).expect("a directory");
        fs::write(again.join(MANIFEST_NEW), b"{\"half").expect("a stale file");
        assert!(Manifest::read::<u64>(&again).is_err());
        write(&again, &records, 10).expect("written over the stale file");
        assert_eq!(load::<u64>(&again).expect("loads"), records);
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::remove_dir_all(&again);
    }

    #[cfg(unix)]
    #[test]
    fn write_renames_the_manifest_into_place_and_never_writes_it_through_its_name() {
        // A link at `MANIFEST.json` to a file that doesn't exist: a write through the name would
        // follow it and make that file, leaving the link; a rename over the name replaces the link.
        let root = std::env::temp_dir().join(format!("legit-hamming-manifest-rename-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let dir = root.join("s1");
        fs::create_dir_all(&dir).expect("a directory");
        let elsewhere = root.join("elsewhere.json");
        std::os::unix::fs::symlink(&elsewhere, dir.join(MANIFEST)).expect("a link");
        let records = Records::from_records([(7, 0xffu64)]).expect("ids rise");
        write(&dir, &records, 10).expect("written");
        let manifest = fs::symlink_metadata(dir.join(MANIFEST)).expect("the manifest");
        assert!(
            manifest.is_file(),
            "the manifest is a file renamed into place, not the link"
        );
        assert!(!elsewhere.exists(), "nothing was written through the manifest's name");
        assert_eq!(load::<u64>(&dir).expect("loads"), records);
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn no_fault_s_words_begin_another_s() {
        for fault in Fault::ALL {
            for other in Fault::ALL.into_iter().filter(|other| *other != fault) {
                assert!(!other.text().starts_with(fault.text()), "{fault:?} begins {other:?}");
            }
            assert_eq!(Fault::of(&format!("{}detail", fault.text())), Some(fault));
        }
    }
}
