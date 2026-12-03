//! `podbag __vm-standby`: what stays of the VM host while its VM is off. The host starts
//! it with the lock, the two listening sockets and the docker.sock clients that stayed
//! connected through the idle stop (inherited), and ends; the standby waits: when one of
//! the sockets has a connection, or a parked client sends a request, it becomes the host
//! (exec `__vm-host`), which starts a VM and serves them. So `docker.sock` answers while
//! the VM is off, an app that watches the events waits here without starting a VM, and
//! the standby holds no VM. SIGTERM, SIGINT or SIGHUP (`podbag vm stop`, a logout) end it.

use super::host::{Inherited, paths, remove_files, write_whole};
use std::os::fd::RawFd;

/// What a parked client did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Parked {
    /// It sent something (a request): it waits, unread, for the next VM.
    Sent,
    /// It closed its side.
    Closed,
    /// Nothing: it still waits (for events).
    Quiet,
}

/// Look at a parked client without reading from it.
pub fn parked(fd: RawFd) -> Parked {
    let mut byte = 0u8;
    // SAFETY: a one-byte buffer on the stack; MSG_PEEK leaves the byte in the socket.
    let n = unsafe {
        libc::recv(
            fd,
            (&mut byte as *mut u8).cast(),
            1,
            libc::MSG_PEEK | libc::MSG_DONTWAIT,
        )
    };
    match n {
        1.. => Parked::Sent,
        0 => Parked::Closed,
        _ if std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock => {
            Parked::Quiet
        }
        _ => Parked::Closed,
    }
}

/// After a poll: drop the parked clients that closed (`revents`, in the order of
/// `parked`), and whether one sent a request (then the VM starts).
fn sort_parked(parked: &mut Vec<RawFd>, revents: &[i16]) -> bool {
    let mut sent = false;
    let mut kept = Vec::with_capacity(parked.len());
    for (&fd, &events) in parked.iter().zip(revents) {
        match (events != 0).then(|| self::parked(fd)) {
            Some(Parked::Closed) => {
                // SAFETY: a client socket this process owns, closed once.
                unsafe { libc::close(fd) };
            }
            Some(Parked::Sent) => {
                sent = true;
                kept.push(fd);
            }
            Some(Parked::Quiet) | None => kept.push(fd),
        }
    }
    *parked = kept;
    sent
}

pub fn standby_main() -> i32 {
    let Some(mut fds) = Inherited::from_env() else {
        eprintln!("podbag: __vm-standby is started by the VM host");
        return 2;
    };
    let p = match paths() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("podbag: {e}");
            return 1;
        }
    };
    // `podbag vm stop` signals the process in the pid file, and a standby whatever state it
    // finds: the state first, so that this pid never shows with the host's old state.
    write_whole(&p.state, "standby");
    write_whole(&p.pid, &std::process::id().to_string());
    // Signals as bytes on a pipe, watched with the sockets.
    let mut pipe = [0; 2];
    // SAFETY: pipe fills two descriptors; both are made close-on-exec.
    unsafe {
        if libc::pipe(pipe.as_mut_ptr()) != 0 {
            eprintln!("podbag: {}", std::io::Error::last_os_error());
            return 1;
        }
        for fd in pipe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
        }
    }
    // SAFETY: getppid has no arguments.
    let parent = unsafe { libc::getppid() };
    let signals = [libc::SIGTERM, libc::SIGINT, libc::SIGHUP];
    crate::signals::notify_pipe(pipe[1], &signals);
    loop {
        let mut watch: Vec<libc::pollfd> = [fds.docker, fds.vm, pipe[0]]
            .iter()
            .chain(&fds.parked)
            .map(|&fd| libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            })
            .collect();
        // SAFETY: a vector of pollfds, with its length.
        if unsafe { libc::poll(watch.as_mut_ptr(), watch.len() as libc::nfds_t, -1) } < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            eprintln!("podbag: {}", std::io::Error::last_os_error());
            remove_files(&p);
            return 1;
        }
        if watch[2].revents != 0 {
            remove_files(&p);
            return 0;
        }
        let revents: Vec<i16> = watch[3..].iter().map(|w| w.revents).collect();
        let sent = sort_parked(&mut fds.parked, &revents);
        if sent || watch[0].revents != 0 || watch[1].revents != 0 {
            // Not while the host that started it still ends: an exec next to an ending
            // parent has hung in macOS's kernel (2 s at most). A host that had ended
            // before this process looked left it to launchd (pid 1): nothing to wait for.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            // SAFETY: getppid has no arguments.
            while parent != 1
                && unsafe { libc::getppid() } == parent
                && std::time::Instant::now() < deadline
            {
                // A stop asked meanwhile ends the standby: the exec would lose it.
                let mut stop = libc::pollfd {
                    fd: pipe[0],
                    events: libc::POLLIN,
                    revents: 0,
                };
                // SAFETY: one pollfd on the stack.
                if unsafe { libc::poll(&mut stop, 1, 10) } > 0 {
                    remove_files(&p);
                    return 0;
                }
            }
            // Held across exec (a child keeps the mask) for the host's own signal thread.
            crate::signals::block(&signals);
            // One that came just before the block is in the pipe, which the exec closes.
            let mut stop = libc::pollfd {
                fd: pipe[0],
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one pollfd on the stack.
            if unsafe { libc::poll(&mut stop, 1, 0) } > 0 {
                remove_files(&p);
                return 0;
            }
            let e = fds.exec("__vm-host");
            eprintln!("podbag: cannot start the VM host again: {e}");
            remove_files(&p);
            return 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::os::fd::{AsRawFd, IntoRawFd};
    use std::os::unix::net::UnixStream;

    #[test]
    fn a_parked_client_is_seen_without_being_read() {
        let (mut client, parked_end) = UnixStream::pair().unwrap();
        assert_eq!(parked(parked_end.as_raw_fd()), Parked::Quiet);
        client.write_all(b"GET /_ping HTTP/1.1\r\n\r\n").unwrap();
        assert_eq!(parked(parked_end.as_raw_fd()), Parked::Sent);
        // Still there, for the VM that answers it.
        assert_eq!(parked(parked_end.as_raw_fd()), Parked::Sent);
        let (client, parked_end) = UnixStream::pair().unwrap();
        drop(client);
        assert_eq!(parked(parked_end.as_raw_fd()), Parked::Closed);
    }

    #[test]
    fn closed_clients_go_and_a_request_starts_the_vm() {
        let (watcher, watched) = UnixStream::pair().unwrap();
        let (gone, left) = UnixStream::pair().unwrap();
        let (mut asker, asked) = UnixStream::pair().unwrap();
        let mut fds: Vec<RawFd> = [watched, left, asked]
            .into_iter()
            .map(IntoRawFd::into_raw_fd)
            .collect();
        let (watched, asked) = (fds[0], fds[2]);
        drop(gone);
        // Only the closed one woke the poll: it goes, and nothing starts.
        assert!(!sort_parked(
            &mut fds,
            &[0, libc::POLLIN | libc::POLLHUP, 0]
        ));
        assert_eq!(fds, [watched, asked]);
        asker.write_all(b"GET /_ping HTTP/1.1\r\n\r\n").unwrap();
        assert!(sort_parked(&mut fds, &[0, libc::POLLIN]));
        assert_eq!(fds, [watched, asked]);
        for fd in fds {
            // SAFETY: the test's own descriptors, closed once.
            unsafe { libc::close(fd) };
        }
        drop(watcher);
    }
}
