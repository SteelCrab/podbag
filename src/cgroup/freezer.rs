//! The cgroup v2 freezer: `pause` and `unpause` stop and continue every process of a
//! container's group at once (`cgroup.freeze`); `cgroup.events` says when it is done.

use std::path::Path;
use std::time::{Duration, Instant};

/// How long freezing may take before it is given up (runc waits about as long).
pub const LIMIT: Duration = Duration::from_secs(10);

/// Whether the group at `dir` is frozen, from the `frozen` line of `cgroup.events`.
/// None: the file or the line is missing (no freezer, or no group).
pub fn frozen(dir: &Path) -> Option<bool> {
    let events = std::fs::read_to_string(dir.join("cgroup.events")).ok()?;
    frozen_in(&events)
}

fn frozen_in(events: &str) -> Option<bool> {
    events
        .lines()
        .find_map(|l| l.strip_prefix("frozen "))
        .map(|v| v.trim() == "1")
}

/// Whether a thread of the frozen group at `dir`, or of a group below it, waits in `vfork`
/// (also `posix_spawn`) for a child that has not started its program yet. The kernel counts
/// that thread as frozen, but it cannot stop for ptrace before its child goes on, and the
/// child is frozen too: CRIU would wait for it in vain. Every other thread of a frozen group
/// sleeps or is stopped, so the state `D` tells this one. For a moment before that wait the
/// kernel counts it as frozen already, and it is still in the state `R` (on a busy host).
#[cfg(target_os = "linux")]
pub fn in_vfork(dir: &Path) -> std::io::Result<bool> {
    for tid in std::fs::read_to_string(dir.join("cgroup.threads"))?.lines() {
        // The file in `task` is about this thread alone: `/proc/<tid>/stat` adds up all the
        // threads of its process, for each of them. Bytes, not text: a name can hold any.
        match std::fs::read(format!("/proc/{tid}/task/{tid}/stat")) {
            Ok(stat) if matches!(state_in(&stat), Some(b'D' | b'R')) => return Ok(true),
            Ok(_) => {}
            // Killed since the list was read (a frozen process can be).
            Err(e) if ended(&e) => {}
            Err(e) => return Err(e),
        }
    }
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() && in_vfork(&entry.path())? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether reading a file of `/proc/<tid>` failed because the thread is gone.
#[cfg(target_os = "linux")]
fn ended(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::NotFound || e.raw_os_error() == Some(libc::ESRCH)
}

/// The state letter of a `stat` line: the field after the name, which is in
/// brackets and can hold brackets and spaces itself.
#[cfg(target_os = "linux")]
fn state_in(stat: &[u8]) -> Option<u8> {
    let end = stat.iter().rposition(|b| *b == b')')?;
    stat.get(end + 2).copied()
}

/// Freeze (`true`) or thaw the group, and wait until the kernel says it is done. A
/// freeze that does not finish within `limit` is undone.
pub fn set(dir: &Path, freeze: bool, limit: Duration) -> std::io::Result<()> {
    let file = dir.join("cgroup.freeze");
    if !file.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            format!(
                "{} is missing: the kernel has no cgroup v2 freezer (Linux 5.2 or later)",
                file.display()
            ),
        ));
    }
    std::fs::write(&file, if freeze { "1" } else { "0" })?;
    let deadline = Instant::now() + limit;
    loop {
        match frozen(dir) {
            Some(now) if now == freeze => return Ok(()),
            None => return Err(std::io::Error::other("cannot read cgroup.events")),
            Some(_) => {}
        }
        if Instant::now() >= deadline {
            if freeze {
                let _ = std::fs::write(&file, "0");
            }
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "the processes did not {} within {} seconds",
                    if freeze { "stop" } else { "continue" },
                    limit.as_secs()
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frozen_line_of_cgroup_events() {
        assert_eq!(frozen_in("populated 1\nfrozen 1\n"), Some(true));
        assert_eq!(frozen_in("populated 1\nfrozen 0\n"), Some(false));
        assert_eq!(frozen_in("populated 1\n"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_state_of_a_thread_comes_after_its_name() {
        assert_eq!(state_in(b"12 (sh) D 1 12 12 0"), Some(b'D'));
        assert_eq!(state_in(b"12 (a) S (b) D 1 12 12 0"), Some(b'D'));
        assert_eq!(state_in(b"12 (a) D (b) S 1 12 12 0"), Some(b'S'));
        assert_eq!(state_in(b"12 (\xff\xfe) D 1 12 12 0"), Some(b'D'));
        assert_eq!(state_in(b"12 (sh)"), None);
        assert_eq!(state_in(b""), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_thread_that_still_runs_is_on_its_way_into_vfork() -> std::io::Result<()> {
        let tmp = tempfile::tempdir()?;
        let inner = tmp.path().join("inner");
        std::fs::create_dir(&inner)?;
        // A group whose thread sleeps, and one in it with this thread, which runs.
        let mut sleeper = std::process::Command::new("sleep").arg("60").spawn()?;
        std::fs::write(tmp.path().join("cgroup.threads"), sleeper.id().to_string())?;
        std::fs::write(inner.join("cgroup.threads"), "")?;
        let deadline = Instant::now() + LIMIT;
        while in_vfork(tmp.path())? && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        let asleep = in_vfork(tmp.path());
        let me = rustix::thread::gettid().as_raw_nonzero().to_string();
        std::fs::write(inner.join("cgroup.threads"), me)?;
        let awake = in_vfork(tmp.path());
        sleeper.kill()?;
        sleeper.wait()?;
        assert!(!asleep?);
        assert!(awake?);
        Ok(())
    }

    #[test]
    fn freezing_waits_for_the_kernel_and_gives_up_in_time() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        // No freezer at all.
        let e = set(dir, true, Duration::from_millis(50)).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::Unsupported);
        // The kernel has frozen it already.
        std::fs::write(dir.join("cgroup.freeze"), "0").unwrap();
        std::fs::write(dir.join("cgroup.events"), "populated 1\nfrozen 1\n").unwrap();
        set(dir, true, Duration::from_millis(50)).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("cgroup.freeze")).unwrap(),
            "1"
        );
        assert_eq!(frozen(dir), Some(true));
        // It never thaws: the wait ends.
        let e = set(dir, false, Duration::from_millis(50)).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
        // A freeze that never finishes is undone.
        std::fs::write(dir.join("cgroup.events"), "populated 1\nfrozen 0\n").unwrap();
        let e = set(dir, true, Duration::from_millis(50)).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::TimedOut);
        assert_eq!(
            std::fs::read_to_string(dir.join("cgroup.freeze")).unwrap(),
            "0"
        );
    }
}
