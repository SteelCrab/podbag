//! Container checkpoints with CRIU, for `podbag checkpoint` and `podbag cri`: the CRIU RPC
//! messages, the archive in CRI-O's layout, the dump of a running container and its restore
//! into a new one, or into itself.

use crate::paths::Dirs;
use crate::{Error, Result};
use std::fs::{File, TryLockError};
use std::path::PathBuf;

pub mod archive;
pub mod check;
#[cfg(target_os = "linux")]
pub mod criu;
#[cfg(target_os = "linux")]
pub mod dump;
#[cfg(target_os = "linux")]
pub(crate) mod in_place;
pub mod mounts;
pub mod restore;
#[allow(missing_docs)]
pub mod rpc;

/// The checkpoint that `podbag checkpoint` keeps of container `id`: one archive in the
/// container's folder, which goes with it.
pub fn archive_path(dirs: &Dirs, id: &str) -> PathBuf {
    dirs.container_dir(id).join("checkpoint.tar")
}

const LOCK: &str = "checkpoint.lock";

fn lock_failed(id: &str, e: &std::io::Error) -> Error {
    Error::io(
        format!(
            "cannot lock the checkpoint of container {}",
            crate::id::short_id(id)
        ),
        e,
        "check the permissions of the podbag data directory",
    )
}

fn open_lock(dirs: &Dirs, id: &str) -> Result<File> {
    crate::id::check(id)?;
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dirs.container_dir(id).join(LOCK))
        .map_err(|e| lock_failed(id, &e))
}

/// The lock of a container's checkpoint, held while one is saved: no other save, and no
/// change of the freezer (`pause`), can come in between. Waits for the process that holds
/// it. Released when dropped.
pub fn lock(dirs: &Dirs, id: &str) -> Result<File> {
    let file = open_lock(dirs, id)?;
    file.lock().map_err(|e| lock_failed(id, &e))?;
    Ok(file)
}

/// [`lock`] without waiting: None when another process holds it.
pub fn try_lock(dirs: &Dirs, id: &str) -> Result<Option<File>> {
    let file = open_lock(dirs, id)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(e)) => Err(lock_failed(id, &e)),
    }
}

/// Wait until no checkpoint of the container is being saved: a removal must not take the
/// folder from under a save, and a signal must find a container that can handle it. So a
/// container that a killed save left frozen runs again after this. A container that never
/// had a save has no lock file.
pub fn wait_for_save(dirs: &Dirs, id: &str) -> Result<Option<File>> {
    if !dirs.container_dir(id).join(LOCK).exists() {
        return Ok(None);
    }
    let held = lock(dirs, id)?;
    #[cfg(target_os = "linux")]
    dump::settle(dirs, id);
    Ok(Some(held))
}

#[cfg(test)]
mod tests {
    use super::rpc::{CriuOpts, CriuReq, CriuReqType};
    use super::*;
    use prost::Message;

    #[test]
    fn one_process_at_a_time_holds_the_checkpoint_lock() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs {
            data: tmp.path().join("data"),
            runtime: tmp.path().join("run"),
            config: tmp.path().join("cfg"),
        };
        let id = "c".repeat(64);
        // No container, no lock.
        assert!(try_lock(&dirs, &id).is_err());
        std::fs::create_dir_all(dirs.container_dir(&id)).unwrap();
        assert!(wait_for_save(&dirs, &id).unwrap().is_none());
        let held = try_lock(&dirs, &id).unwrap();
        assert!(held.is_some());
        assert!(try_lock(&dirs, &id).unwrap().is_none());
        drop(held);
        assert!(try_lock(&dirs, &id).unwrap().is_some());
        assert!(wait_for_save(&dirs, &id).unwrap().is_some());
        assert_eq!(
            archive_path(&dirs, &id),
            dirs.container_dir(&id).join("checkpoint.tar")
        );
    }

    #[test]
    fn a_version_request_is_two_bytes() {
        let req = CriuReq {
            r#type: CriuReqType::Version as i32,
            ..Default::default()
        };
        assert_eq!(req.encode_to_vec(), vec![0x08, 0x0a]);
    }

    #[test]
    fn options_keep_criu_defaults() {
        assert_eq!(CriuOpts::default().images_dir_fd, -1);
        assert_eq!(CriuOpts::default().log_level(), 2);
    }
}
