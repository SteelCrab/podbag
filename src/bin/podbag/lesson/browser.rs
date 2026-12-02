//! The Windows course runs inside a WSL distribution with Windows interop disabled.
//! Its host owns a private directory for browser requests for just that foreground course.
use std::io;

#[cfg(any(target_os = "linux", windows))]
pub const BRIDGE: &str = "PODBAG_TRAINING_BROWSER_BRIDGE";

pub fn open(port: u16) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    if let Some(dir) = std::env::var_os(BRIDGE) {
        return exchange::request(std::path::Path::new(&dir), port);
    }
    open_loopback(port)
}

fn open_loopback(port: u16) -> io::Result<()> {
    open::that_detached(format!("http://127.0.0.1:{port}/"))
}

#[cfg(any(target_os = "linux", windows, test))]
mod exchange {
    use std::{
        fs,
        io::{self, Write},
        path::Path,
        time::Duration,
    };

    fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        temp.write_all(bytes)?;
        temp.persist_noclobber(path)?;
        Ok(())
    }

    /// Each request has its own response so a delayed reply cannot complete a later step.
    #[cfg(any(target_os = "linux", test))]
    pub(super) fn request(dir: &Path, port: u16) -> io::Result<()> {
        let attempt = tempfile::Builder::new().prefix("visit-").tempdir_in(dir)?;
        publish(&attempt.path().join("port"), &port.to_be_bytes())?;
        let reply = attempt.path().join("result");
        let start = std::time::Instant::now();
        loop {
            match fs::read_to_string(&reply) {
                Ok(text) if text.is_empty() => return Ok(()),
                Ok(error) => return Err(io::Error::other(error)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
            if start.elapsed() >= Duration::from_secs(15) {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "The Windows host did not answer the browser request.",
                ));
            }
            std::thread::sleep(Duration::from_millis(75));
        }
    }

    #[cfg(any(windows, test))]
    fn serve(dir: &Path, launch: &impl Fn(u16) -> io::Result<()>) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if !entry.file_name().to_string_lossy().starts_with("visit-")
                || !entry.file_type()?.is_dir()
            {
                continue;
            }
            let dir = entry.path();
            // Claim exactly once, even if the client exits while the browser opens.
            let claimed = dir.join("claimed");
            if fs::rename(dir.join("port"), &claimed).is_err() {
                continue;
            }
            let result = (|| {
                let meta = claimed.symlink_metadata()?;
                if !meta.is_file() || meta.len() != 2 {
                    return Err(io::Error::other("Invalid practice port."));
                }
                let bytes = fs::read(&claimed)?;
                let bytes: [u8; 2] = bytes
                    .try_into()
                    .map_err(|_| io::Error::other("Invalid practice port."))?;
                let port = u16::from_be_bytes(bytes);
                if port == 0 {
                    return Err(io::Error::other("Invalid practice port."));
                }
                launch(port)
            })();
            let reply = result.err().map(|e| e.to_string()).unwrap_or_default();
            // The foreground practice request may already have timed out or been closed.
            let _ = publish(&dir.join("result"), reply.as_bytes());
        }
        Ok(())
    }

    #[cfg(any(windows, test))]
    pub(super) fn host<T>(
        library: &Path,
        launch: impl Fn(u16) -> io::Result<()> + Send,
        session: impl FnOnce(&Path) -> io::Result<T>,
    ) -> io::Result<T> {
        let dir = tempfile::Builder::new()
            .prefix("browser-session-")
            .tempdir_in(library)?;
        let path = dir.path();
        let (stop, done) = std::sync::mpsc::channel::<()>();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                while matches!(
                    done.recv_timeout(Duration::from_millis(75)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    let _ = serve(path, &launch);
                }
            });
            let result = session(path);
            drop(stop);
            result
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::sync::Mutex;

        #[test]
        fn host_opens_the_requested_port_once_and_cleans_up_after_the_session() {
            let library = tempfile::tempdir().unwrap();
            let seen = Mutex::new(Vec::new());
            host(
                library.path(),
                |port| {
                    seen.lock().unwrap().push(port);
                    if port == 8081 {
                        Err(io::Error::other("Browser unavailable"))
                    } else {
                        Ok(())
                    }
                },
                |bridge| {
                    request(bridge, 8080)?;
                    assert_eq!(
                        request(bridge, 8081).unwrap_err().to_string(),
                        "Browser unavailable"
                    );
                    assert_eq!(fs::read_dir(bridge)?.count(), 0);
                    Ok(())
                },
            )
            .unwrap();
            assert_eq!(*seen.lock().unwrap(), vec![8080, 8081]);
            assert_eq!(fs::read_dir(library.path()).unwrap().count(), 0);
        }
    }
}

#[cfg(windows)]
pub(super) fn forward(library: &std::path::Path, args: &[String]) -> io::Result<i32> {
    exchange::host(library, open_loopback, |bridge| {
        let path = podbag::wsl::wsl_path(&bridge.to_string_lossy()).map_err(io::Error::other)?;
        Ok(podbag::windows::forward(args, &[(BRIDGE.into(), path)]))
    })
}
