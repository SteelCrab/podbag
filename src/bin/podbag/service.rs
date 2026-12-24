//! `podbag system service`: the Docker Engine API on a Unix socket.

use std::path::PathBuf;
use std::time::Duration;

/// Foreground engine operations can wake a service that was previously used. An
/// installation that has only used the daemonless CLI has no API service to wake.
#[cfg(target_os = "linux")]
pub fn cli_activity(cmd: &crate::args::Cmd) -> Option<std::fs::File> {
    use crate::args::{Cmd, SystemCmd};
    use podbag::client::{Endpoint, podbag_program};
    if !matches!(
        cmd,
        Cmd::Run(_)
            | Cmd::Create(_)
            | Cmd::Start { .. }
            | Cmd::Restart { .. }
            | Cmd::Pull { .. }
            | Cmd::Push { .. }
            | Cmd::Tag { .. }
            | Cmd::Images
            | Cmd::Info { .. }
            | Cmd::Load { .. }
            | Cmd::Image { .. }
            | Cmd::Save { .. }
            | Cmd::Rmi { .. }
            | Cmd::Build(_)
            | Cmd::Commit { .. }
            | Cmd::Export { .. }
            | Cmd::Diff { .. }
            | Cmd::Ps { .. }
            | Cmd::Inspect { .. }
            | Cmd::Logs { .. }
            | Cmd::Rm { .. }
            | Cmd::Stop { .. }
            | Cmd::Kill { .. }
            | Cmd::Exec(_)
            | Cmd::Stats { .. }
            | Cmd::Top { .. }
            | Cmd::Checkpoint(_)
            | Cmd::Restore { .. }
            | Cmd::Pause { .. }
            | Cmd::Unpause { .. }
            | Cmd::Rename { .. }
            | Cmd::Update(_)
            | Cmd::Network { .. }
            | Cmd::Volume { .. }
            | Cmd::Swarm { .. }
            | Cmd::ExtendedNetwork(_)
            | Cmd::Service(_)
            | Cmd::Node(_)
            | Cmd::Stack(_)
            | Cmd::Secret(_)
            | Cmd::Config(_)
            | Cmd::System {
                cmd: SystemCmd::Df
                    | SystemCmd::Prune { .. }
                    | SystemCmd::Verify { .. }
                    | SystemCmd::Compress { .. }
                    | SystemCmd::Decompress { .. }
            }
    ) {
        return None;
    }
    if podbag::wsl::managed_engine() {
        return podbag::wsl::protect_work().ok();
    }
    let exe = podbag_program();
    let endpoint = Endpoint::podbag_default(&exe).ok()?;
    if !matches!(&endpoint, Endpoint::Socket { path, .. } if podbag::api::activity_path(path).is_file())
    {
        return None;
    }
    let activity = endpoint.activity_lock(false).ok().flatten()?;
    if endpoint.sleeping() {
        // The CLI can still do its work even if the optional API service fails to start.
        let _ = endpoint.ensure_running(&exe, true);
    }
    Some(activity)
}

pub fn service(
    socket: Option<PathBuf>,
    timeout: Option<u64>,
    print_units: bool,
    buildkit: bool,
) -> i32 {
    // Before anything else: the socket systemd passed, if any (no threads yet).
    let activated = podbag::api::activation_listener();
    let dirs = match podbag::paths::dirs() {
        Ok(d) => d,
        Err(e) => return crate::image::report(&e),
    };
    let default_socket = podbag::api::default_socket(&dirs);
    let socket = socket.unwrap_or_else(|| default_socket.clone());
    if print_units {
        let exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("podbag"));
        // SAFETY: geteuid has no preconditions.
        let rootless = unsafe { libc::geteuid() } != 0;
        print!("{}", podbag::api::units(&socket, &exe, rootless));
        return 0;
    }
    #[cfg(target_os = "linux")]
    let sleep_when_idle = socket == default_socket
        && timeout.is_none()
        && !buildkit
        && !podbag::wsl::managed_engine();
    #[cfg(not(target_os = "linux"))]
    let sleep_when_idle = false;
    let timeout = timeout.map(Duration::from_secs).unwrap_or_else(|| {
        #[cfg(target_os = "linux")]
        if sleep_when_idle {
            return podbag::idle::engine_timeout();
        }
        Duration::from_secs(60)
    });
    let opts = podbag::api::ServeOptions {
        socket,
        timeout: (!timeout.is_zero()).then_some(timeout),
        sleep_when_idle,
        activated,
        managed_buildkit: buildkit,
    };
    match podbag::api::serve(opts) {
        Ok(()) => 0,
        Err(e) => crate::image::report(&e),
    }
}

/// `podbag system dial-stdio`: stdin and stdout as one connection to the API socket,
/// until the socket closes.
pub fn dial_stdio(socket: Option<PathBuf>, observe: bool) -> i32 {
    use podbag::client::{Endpoint, podbag_program};
    let exe = podbag_program();
    let endpoint = match socket {
        Some(path) => Ok(Endpoint::Socket { path, own: false }),
        None => Endpoint::find(&exe),
    };
    let path = match endpoint.and_then(|e| {
        e.ensure_running(&exe, true)?;
        match e {
            Endpoint::Socket { path, .. } => Ok(path),
            Endpoint::Command(_) => Err("the Docker API is not on a socket here".into()),
        }
    }) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("podbag: {e}");
            return 1;
        }
    };
    let socket = match std::os::unix::net::UnixStream::connect(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("podbag: cannot connect to {}: {e}", path.display());
            return 1;
        }
    };
    let Ok(mut to_socket) = socket.try_clone() else {
        return 1;
    };
    if observe {
        use std::io::Write;
        let mut stderr = std::io::stderr().lock();
        if stderr
            .write_all(&[podbag::wsl::OBSERVER_READY])
            .and_then(|()| stderr.flush())
            .is_err()
        {
            return 1;
        }
    }
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut std::io::stdin().lock(), &mut to_socket);
        let _ = to_socket.shutdown(std::net::Shutdown::Write);
    });
    let mut out = std::io::stdout().lock();
    let mut from_socket = socket;
    i32::from(relay_response(&mut from_socket, &mut out).is_err())
}

// A followed log or event stream can stay open with no new bytes for a long
// time. Make each batch visible to the other side of the stdio pipe before
// blocking on the next read.
fn relay_response(
    input: &mut impl std::io::Read,
    output: &mut impl std::io::Write,
) -> std::io::Result<()> {
    let mut buffer = [0; 32 * 1024];
    loop {
        let read = match input.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(err),
        };
        output.write_all(&buffer[..read])?;
        output.flush()?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn relay_flushes_before_waiting_on_the_open_stream() {
        struct Input<'a> {
            flushed: &'a Cell<bool>,
            sent: bool,
        }
        impl std::io::Read for Input<'_> {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                if self.sent {
                    assert!(self.flushed.get());
                    return Ok(0);
                }
                self.sent = true;
                buffer[..3].copy_from_slice(b"log");
                Ok(3)
            }
        }
        struct Output<'a> {
            flushed: &'a Cell<bool>,
            bytes: Vec<u8>,
        }
        impl std::io::Write for Output<'_> {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                self.bytes.extend_from_slice(bytes);
                Ok(bytes.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.flushed.set(true);
                Ok(())
            }
        }
        let flushed = Cell::new(false);
        let mut output = Output {
            flushed: &flushed,
            bytes: Vec::new(),
        };
        relay_response(
            &mut Input {
                flushed: &flushed,
                sent: false,
            },
            &mut output,
        )
        .unwrap();
        assert_eq!(output.bytes, b"log");
    }
}
