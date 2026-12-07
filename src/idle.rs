//! Idle engine lifecycle. Locks live separately from sockets and status markers.

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::time::Duration;

pub const DEFAULT_SECONDS: u64 = 60;

pub(crate) fn seconds(variable: &str) -> u64 {
    std::env::var(variable)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(DEFAULT_SECONDS)
}

pub(crate) fn lock_file(path: &Path) -> io::Result<File> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(path)
}

#[cfg(target_os = "linux")]
pub fn engine_timeout() -> Duration {
    Duration::from_secs(seconds("PODBAG_ENGINE_IDLE"))
}

#[cfg(windows)]
pub(crate) fn vm_timeout() -> Duration {
    Duration::from_secs(seconds("PODBAG_VM_IDLE"))
}

#[cfg(target_os = "linux")]
pub(crate) fn workloads_busy(dirs: &crate::paths::Dirs) -> bool {
    crate::swarm::peer::enrolled(dirs)
        || crate::swarm::busy()
        || crate::containers::ContainerHandle::list(false).map_or(true, |list| !list.is_empty())
        // A shim or keeper still holds this lock between writing the exited state
        // and handing a restart to the restarter. Check it before scanning for that
        // restarter, which must acquire the guest work lock to start the container.
        || crate::state::list_ids(dirs).map_or(true, |ids| {
            ids.iter().any(|id| !matches!(crate::state::try_shim_lock(dirs, id), Ok(Some(_))))
        })
        || restart_pending(dirs)
}

/// A restarter (`podbag __restart`) stays alive between restart attempts.
#[cfg(target_os = "linux")]
fn restart_pending(dirs: &crate::paths::Dirs) -> bool {
    let Ok(procs) = std::fs::read_dir("/proc") else {
        return true;
    };
    procs.flatten().any(|proc| {
        proc.file_name()
            .to_str()
            .is_some_and(|name| name.bytes().all(|b| b.is_ascii_digit()))
            && std::fs::read(proc.path().join("cmdline")).is_ok_and(|cmdline| {
                let mut args = cmdline.split(|&b| b == 0).skip(1);
                args.next() == Some(b"__restart".as_slice())
                    && args
                        .next()
                        .and_then(|id| std::str::from_utf8(id).ok())
                        .is_some_and(|id| {
                            crate::id::check(id).is_ok() && dirs.container_dir(id).is_dir()
                        })
            })
    })
}
