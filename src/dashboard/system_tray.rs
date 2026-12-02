//! The native tray belongs to one process. A TUI can join it or request its shutdown.
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

fn directory() -> io::Result<PathBuf> {
    crate::client::ui_dir().ok_or_else(|| io::Error::other("No user configuration directory"))
}

fn acquire(dir: &Path) -> io::Result<Option<File>> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("tray.lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

fn owner(dir: &Path) -> io::Result<Option<u32>> {
    // Read the PID outside the locked file. Windows locks also restrict file reads.
    let pid = match std::fs::read_to_string(dir.join("tray.pid")) {
        Ok(pid) => pid.parse::<u32>().map_err(io::Error::other)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(acquire(dir)?.is_none().then_some(pid))
}

pub fn running() -> io::Result<bool> {
    Ok(owner(&directory()?)?.is_some())
}

/// The file lock is released by the OS if the app crashes.
pub struct Registration {
    dir: PathBuf,
    _lock: File,
    _watcher: mpsc::Sender<()>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.dir.join("tray.pid"));
        let _ = std::fs::remove_file(self.dir.join(format!("tray-{}.quit", std::process::id())));
    }
}

/// Publish a tray only after its OS menu exists. Deliver quit requests to its event loop.
pub fn register(quit: impl FnOnce() + Send + 'static) -> io::Result<Option<Registration>> {
    register_at(&directory()?, quit)
}

fn register_at(
    dir: &Path,
    quit: impl FnOnce() + Send + 'static,
) -> io::Result<Option<Registration>> {
    std::fs::create_dir_all(dir)?;
    // An inactive status probe may briefly own the lock while clearing a stale PID.
    let mut lock = acquire(dir)?;
    if lock.is_none() {
        std::thread::sleep(Duration::from_millis(20));
        lock = acquire(dir)?;
    }
    let Some(lock) = lock else { return Ok(None) };
    let pid = std::process::id();
    let request = dir.join(format!("tray-{pid}.quit"));
    let _ = std::fs::remove_file(&request);
    let mut pid_file = tempfile::NamedTempFile::new_in(dir)?;
    write!(pid_file, "{pid}")?;
    pid_file.persist(dir.join("tray.pid"))?;
    let (watcher, done) = mpsc::channel();
    std::thread::spawn(move || {
        loop {
            if std::fs::remove_file(&request).is_ok() {
                quit();
                break;
            }
            if done.recv_timeout(Duration::from_millis(500)) != Err(mpsc::RecvTimeoutError::Timeout)
            {
                break;
            }
        }
    });
    Ok(Some(Registration {
        dir: dir.to_owned(),
        _lock: lock,
        _watcher: watcher,
    }))
}

/// Let the old application's event loop finish before its package is replaced.
pub fn quit_for_update() -> io::Result<()> {
    quit_at(&directory()?)
}

fn quit_at(dir: &Path) -> io::Result<()> {
    let Some(pid) = owner(dir)? else {
        return Ok(());
    };
    let request = dir.join(format!("tray-{pid}.quit"));
    File::create(&request)?;
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(100));
        if owner(dir)? != Some(pid) {
            return Ok(());
        }
    }
    let _ = std::fs::remove_file(request);
    Err(io::Error::other(
        "Quit Podbag Desktop and try the update again",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tray_survives_its_launcher_and_quits_through_its_event_loop() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let (tx, rx) = mpsc::channel();
        let native = register_at(dir, move || tx.send(()).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(owner(dir).unwrap(), Some(std::process::id()));
        assert!(register_at(dir, || {}).unwrap().is_none());
        std::thread::scope(|threads| {
            let request = threads.spawn(|| quit_at(dir).unwrap());
            rx.recv_timeout(Duration::from_secs(3)).unwrap();
            drop(native);
            request.join().unwrap();
        });
        assert_eq!(owner(dir).unwrap(), None);
        assert!(!dir.join("tray.pid").exists());
        assert!(register_at(dir, || {}).unwrap().is_some());
    }

    #[test]
    fn a_crashed_owner_does_not_prevent_a_new_tray() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("tray.pid"), "4294960000").unwrap();
        assert_eq!(owner(dir.path()).unwrap(), None);
        assert!(register_at(dir.path(), || {}).unwrap().is_some());
    }
}
