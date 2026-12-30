//! `checkpoint.json`, the record beside a container's checkpoint. The archive is as big as the
//! memory of the container, so `podbag checkpoint ls` reads the record and not the archive.
//!
//! A save replaces two files, and it can end between them. So the new record is written under
//! another name before the new archive takes the place of the old one, and each record says
//! which archive it is about. The archive that is there then always has its record.

use super::{archive_path, removed};
use crate::paths::Dirs;
use crate::{Error, ErrorKind, Result, state};
use serde::{Deserialize, Serialize};
use std::fs::Metadata;
use std::io::Write;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

fn record_path(dirs: &Dirs, id: &str) -> PathBuf {
    dirs.container_dir(id).join("checkpoint.json")
}

/// The record of a new archive, until [`settle`].
fn next_path(dirs: &Dirs, id: &str) -> PathBuf {
    dirs.container_dir(id).join("checkpoint.json.part")
}

/// What is known about a checkpoint without its archive.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// When the container was saved (seconds since 1970).
    pub saved: u64,
    /// The image of the container, as the user named it.
    pub image: String,
    /// The version of the CRIU that saved it. None: CRIU did not say it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub criu: Option<String>,
    /// The release of the kernel that it ran on.
    pub kernel: String,
    /// The archive that this record is about.
    pub archive: Stamp,
}

/// What tells the archives of a container apart. A copy of the data folder keeps both.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    /// Bytes in the file.
    pub size: u64,
    /// When it was written (nanoseconds since 1970).
    pub modified_ns: i64,
}

impl Stamp {
    pub fn of(archive: &Metadata) -> Stamp {
        Stamp {
            size: archive.len(),
            modified_ns: archive
                .mtime()
                .saturating_mul(1_000_000_000)
                .saturating_add(archive.mtime_nsec()),
        }
    }
}

/// Write the record of an archive that is complete and takes its place next; [`settle`]
/// comes after that. The caller holds the checkpoint's lock.
pub fn write_next(dirs: &Dirs, id: &str, record: &Record) -> std::io::Result<()> {
    let mut file = std::fs::File::create(next_path(dirs, id))?;
    file.write_all(&serde_json::to_vec(record)?)?;
    file.sync_all()
}

/// After a save, whatever became of it: a new record whose archive is in its place becomes
/// the record, and any other new record goes. The caller holds the checkpoint's lock.
pub fn settle(dirs: &Dirs, id: &str) {
    let next = next_path(dirs, id);
    let new = archive(dirs, id)
        .ok()
        .flatten()
        .zip(read(&next))
        .is_some_and(|(archive, record)| record.archive == Stamp::of(&archive));
    // An error changes nothing for a reader: it looks under both names, and skips a record
    // that is about another archive.
    let _ = if new {
        std::fs::rename(&next, record_path(dirs, id))
    } else {
        std::fs::remove_file(&next)
    };
}

/// None for a record that is missing or damaged: the archive is good without one.
fn read(path: &Path) -> Option<Record> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The record of this archive. The new name comes first: a save that settles in between
/// moves a record from there to the other one.
fn record_of(dirs: &Dirs, id: &str, archive: &Metadata) -> Option<Record> {
    [next_path(dirs, id), record_path(dirs, id)]
        .iter()
        .filter_map(|path| read(path))
        .find(|record| record.archive == Stamp::of(archive))
}

/// The archive of the container's checkpoint; None when it has no checkpoint.
pub fn archive(dirs: &Dirs, id: &str) -> Result<Option<Metadata>> {
    match std::fs::metadata(archive_path(dirs, id)) {
        Ok(found) => Ok(Some(found)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(Error::io(
            format!(
                "cannot read the checkpoint of container {}",
                crate::id::short_id(id)
            ),
            &e,
            "check the permissions of the podbag data directory",
        )),
    }
}

/// Bytes that a file takes on the disk.
fn disk_use(file: &Metadata) -> u64 {
    file.blocks() * 512
}

/// The checkpoint of a container, for `podbag checkpoint ls`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Checkpoint {
    /// The container's name.
    pub container: String,
    pub image: String,
    /// When the container was saved (seconds since 1970).
    pub saved: u64,
    /// Bytes that the archive takes on the disk.
    pub size: u64,
    /// The CRIU version, and the kernel release; None when there is no record.
    pub criu: Option<String>,
    pub kernel: Option<String>,
}

/// Every checkpoint, newest first. A container that cannot be read does not hide the others:
/// it is left out, as in `podbag ps`.
pub fn list(dirs: &Dirs) -> Result<Vec<Checkpoint>> {
    let mut out = Vec::new();
    for id in state::list_ids(dirs)? {
        if let Ok(Some(checkpoint)) = checkpoint_of(dirs, &id) {
            out.push(checkpoint);
        }
    }
    out.sort_by(|a, b| {
        b.saved
            .cmp(&a.saved)
            .then_with(|| a.container.cmp(&b.container))
    });
    Ok(out)
}

fn checkpoint_of(dirs: &Dirs, id: &str) -> Result<Option<Checkpoint>> {
    let Some(mut found) = archive(dirs, id)? else {
        return Ok(None);
    };
    let record = loop {
        let record = record_of(dirs, id, &found);
        let Some(now) = archive(dirs, id)? else {
            return Ok(None);
        };
        // No record, and another archive than before: a save replaced both just now.
        if record.is_some() || Stamp::of(&now) == Stamp::of(&found) {
            break record;
        }
        found = now;
    };
    let (container, image) = match state::read_config(dirs, id) {
        Ok(spec) => (spec.name, spec.image_name.unwrap_or_default()),
        // It was removed just now.
        Err(e) if e.kind == ErrorKind::NotFound => return Ok(None),
        // Its settings are damaged, and the archive takes its space all the same.
        Err(_) => (crate::id::short_id(id).to_string(), String::new()),
    };
    let (image, saved, criu, kernel) = match record {
        Some(r) => (r.image, r.saved, r.criu, Some(r.kernel)),
        None => (image, u64::try_from(found.mtime()).unwrap_or(0), None, None),
    };
    Ok(Some(Checkpoint {
        container,
        image,
        saved,
        size: disk_use(&found),
        criu,
        kernel,
    }))
}

/// How many checkpoints there are, and the bytes that they take on the disk. What cannot be
/// read is not counted, and is no error: `podbag system df`, Docker's `/system/df` and the
/// CRI's `ImageFsInfo` must still tell the size of the images.
pub fn usage(dirs: &Dirs) -> (u64, u64) {
    let (mut count, mut bytes) = (0, 0);
    for id in state::list_ids(dirs).unwrap_or_default() {
        if let Ok(Some(found)) = archive(dirs, &id) {
            count += 1;
            bytes += disk_use(&found);
        }
    }
    (count, bytes)
}

/// Remove the checkpoint of a container, and its record. The caller holds the checkpoint's
/// lock.
pub fn remove(dirs: &Dirs, id: &str) -> Result<()> {
    // The archive first: a record alone is no checkpoint.
    for path in [
        archive_path(dirs, id),
        record_path(dirs, id),
        next_path(dirs, id),
    ] {
        removed(&path, std::fs::remove_file(&path))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn dirs_in(tmp: &tempfile::TempDir) -> Dirs {
        Dirs {
            data: tmp.path().join("data"),
            runtime: tmp.path().join("run"),
            config: tmp.path().join("cfg"),
        }
    }

    fn container(dirs: &Dirs, id: char, name: &str) -> String {
        let mut spec = crate::spec::spec_fixture();
        spec.id = id.to_string().repeat(64);
        spec.name = name.into();
        spec.image_name = Some("docker.io/library/alpine:3".into());
        state::write_config(dirs, &spec).unwrap();
        spec.id
    }

    /// A new archive of `size` bytes, not in its place yet, and its record.
    fn new_archive(dirs: &Dirs, id: &str, size: usize, saved: u64) -> (PathBuf, Record) {
        let part = dirs.container_dir(id).join("checkpoint.tar.part");
        std::fs::write(&part, vec![7; size]).unwrap();
        let record = Record {
            saved,
            image: "docker.io/library/alpine:3".into(),
            criu: Some(format!("4.{saved}")),
            kernel: "7.0.0".into(),
            archive: Stamp::of(&std::fs::metadata(&part).unwrap()),
        };
        (part, record)
    }

    fn save(dirs: &Dirs, id: &str, size: usize, saved: u64) {
        let (part, record) = new_archive(dirs, id, size, saved);
        write_next(dirs, id, &record).unwrap();
        std::fs::rename(part, archive_path(dirs, id)).unwrap();
        settle(dirs, id);
    }

    fn only(dirs: &Dirs) -> Checkpoint {
        let mut list = list(dirs).unwrap();
        assert_eq!(list.len(), 1);
        list.remove(0)
    }

    #[test]
    fn the_newest_checkpoint_comes_first() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs_in(&tmp);
        assert!(list(&dirs).unwrap().is_empty());
        assert_eq!(usage(&dirs), (0, 0));
        let old = container(&dirs, 'a', "old");
        let new = container(&dirs, 'b', "new");
        container(&dirs, 'c', "without");
        save(&dirs, &old, 10_000, 5);
        save(&dirs, &new, 1, 6);
        let seen = list(&dirs).unwrap();
        let names: Vec<&str> = seen.iter().map(|c| c.container.as_str()).collect();
        assert_eq!(names, ["new", "old"]);
        assert_eq!(seen[1].image, "docker.io/library/alpine:3");
        assert_eq!(seen[1].saved, 5);
        assert_eq!(seen[1].criu.as_deref(), Some("4.5"));
        assert_eq!(seen[1].kernel.as_deref(), Some("7.0.0"));
        // What the files take on the disk, as `du` counts.
        let blocks = |id: &str| disk_use(&archive(&dirs, id).unwrap().unwrap());
        assert_eq!(seen[1].size, blocks(&old));
        assert_eq!(usage(&dirs), (2, blocks(&old) + blocks(&new)));

        // One that cannot be read, here a file in the place of a folder, hides no other.
        std::fs::write(dirs.container_dir(&"d".repeat(64)), "").unwrap();
        assert!(archive(&dirs, &"d".repeat(64)).is_err());
        assert_eq!(list(&dirs).unwrap(), seen);
        assert_eq!(usage(&dirs), (2, blocks(&old) + blocks(&new)));
    }

    #[test]
    fn a_save_that_ends_at_any_moment_leaves_an_archive_with_its_record() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs_in(&tmp);
        let id = container(&dirs, 'a', "c");
        save(&dirs, &id, 10, 1);
        let old = only(&dirs);
        assert_eq!(old.criu.as_deref(), Some("4.1"));

        let (part, record) = new_archive(&dirs, &id, 20, 2);
        assert_eq!(only(&dirs), old);
        // A record that is cut short.
        std::fs::write(next_path(&dirs, &id), r#"{"saved":2,"#).unwrap();
        assert_eq!(only(&dirs), old);
        write_next(&dirs, &id, &record).unwrap();
        assert_eq!(only(&dirs), old);
        // It ended here: the new record goes, and the old pair stays.
        settle(&dirs, &id);
        assert!(!next_path(&dirs, &id).exists());
        assert_eq!(only(&dirs), old);

        write_next(&dirs, &id, &record).unwrap();
        std::fs::rename(part, archive_path(&dirs, &id)).unwrap();
        let new = only(&dirs);
        assert_eq!(new.criu.as_deref(), Some("4.2"));
        // It ended here: the next save settles it before it writes a record of its own.
        settle(&dirs, &id);
        assert!(!next_path(&dirs, &id).exists());
        assert_eq!(only(&dirs), new);
        settle(&dirs, &id);
        assert_eq!(only(&dirs), new);
    }

    #[test]
    fn a_reader_never_sees_an_archive_without_its_record() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs_in(&tmp);
        let id = container(&dirs, 'a', "c");
        save(&dirs, &id, 1, 1);
        let done = AtomicBool::new(false);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                // Each has another size: they come faster than the clock of the files goes.
                for n in 2..=300 {
                    save(&dirs, &id, n, n as u64);
                }
                done.store(true, Ordering::Relaxed);
            });
            let mut last = 0;
            while !done.load(Ordering::Relaxed) {
                let seen = only(&dirs);
                assert_eq!(seen.criu, Some(format!("4.{}", seen.saved)));
                assert!(seen.saved >= last);
                last = seen.saved;
            }
        });
        assert_eq!(only(&dirs).saved, 300);
    }

    #[test]
    fn an_archive_is_listed_without_a_good_record() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs_in(&tmp);
        let id = container(&dirs, 'a', "c");
        save(&dirs, &id, 10, 1);
        let known = only(&dirs);
        let written = archive(&dirs, &id).unwrap().unwrap().mtime() as u64;
        let bare = Checkpoint {
            saved: written,
            criu: None,
            kernel: None,
            ..known.clone()
        };
        let record = std::fs::read(record_path(&dirs, &id)).unwrap();
        // Missing, damaged, and of another archive.
        std::fs::remove_file(record_path(&dirs, &id)).unwrap();
        assert_eq!(only(&dirs), bare);
        std::fs::write(record_path(&dirs, &id), "{").unwrap();
        assert_eq!(only(&dirs), bare);
        let mut other: Record = serde_json::from_slice(&record).unwrap();
        other.archive.modified_ns += 1;
        std::fs::write(record_path(&dirs, &id), serde_json::to_vec(&other).unwrap()).unwrap();
        assert_eq!(only(&dirs), bare);
        // One of a later podbag, which knows more.
        let mut more: serde_json::Value = serde_json::from_slice(&record).unwrap();
        more["later"] = true.into();
        std::fs::write(record_path(&dirs, &id), more.to_string()).unwrap();
        assert_eq!(only(&dirs), known);
        // The settings of the container are damaged.
        std::fs::write(dirs.container_dir(&id).join("config.json"), "{").unwrap();
        assert_eq!(only(&dirs).container, crate::id::short_id(&id));
        // A record without an archive is no checkpoint.
        std::fs::remove_file(archive_path(&dirs, &id)).unwrap();
        assert!(list(&dirs).unwrap().is_empty());
    }

    #[test]
    fn a_removed_checkpoint_leaves_the_container() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs_in(&tmp);
        let id = container(&dirs, 'a', "c");
        save(&dirs, &id, 10, 1);
        let (_, record) = new_archive(&dirs, &id, 20, 2);
        write_next(&dirs, &id, &record).unwrap();
        remove(&dirs, &id).unwrap();
        for path in [archive_path, record_path, next_path] {
            assert!(!path(&dirs, &id).exists());
        }
        assert!(list(&dirs).unwrap().is_empty());
        state::read_config(&dirs, &id).unwrap();
        // One that is not there is no error.
        remove(&dirs, &id).unwrap();
    }
}
