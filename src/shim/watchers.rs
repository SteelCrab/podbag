//! Clients attached to a container's terminal: each gets every chunk of its output, raw.

use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;

/// The most clients attached to one terminal at a time.
pub const MAX_WATCHERS: usize = 16;

/// The send buffer each watcher asks for: room for a burst while its client is busy.
const SEND_BUFFER: libc::c_int = 4 * 1024 * 1024;

/// The connections of attached clients. A watcher that cannot take a chunk at once is
/// dropped: its holder never waits for a client and never buffers for one; the log keeps
/// everything.
#[derive(Default)]
pub(crate) struct Watchers {
    streams: Vec<UnixStream>,
}

impl Watchers {
    /// Add a client's connection. It is sent to without waiting from now on.
    pub(crate) fn add(&mut self, s: UnixStream) {
        let _ = s.set_nonblocking(true);
        let size = SEND_BUFFER;
        for option in [libc::SO_SNDBUFFORCE, libc::SO_SNDBUF] {
            // SAFETY: setsockopt reads an int from a valid pointer of the given length.
            let rc = unsafe {
                libc::setsockopt(
                    s.as_raw_fd(),
                    libc::SOL_SOCKET,
                    option,
                    (&raw const size).cast(),
                    std::mem::size_of_val(&size) as libc::socklen_t,
                )
            };
            if rc == 0 {
                break;
            }
        }
        self.streams.push(s);
    }

    /// Send `data` to every watcher; keep only those that took all of it at once.
    pub(crate) fn send(&mut self, data: &[u8]) {
        self.streams.retain(|s| {
            // SAFETY: sending from a valid slice, without waiting and without SIGPIPE.
            let n = unsafe {
                libc::send(
                    s.as_raw_fd(),
                    data.as_ptr().cast(),
                    data.len(),
                    libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL,
                )
            };
            n >= 0 && n as usize == data.len()
        });
    }

    /// Drop the watchers whose client has left. Output finds them too, but a quiet
    /// terminal writes none: without this they would use up the places.
    pub(crate) fn prune(&mut self) {
        self.streams.retain(|s| {
            let mut byte = 0u8;
            // SAFETY: peeking into a valid one-byte buffer, without waiting.
            let n = unsafe {
                libc::recv(
                    s.as_raw_fd(),
                    (&raw mut byte).cast(),
                    1,
                    libc::MSG_PEEK | libc::MSG_DONTWAIT,
                )
            };
            // 0: the client closed its side; an error other than "nothing yet": gone.
            n > 0
                || (n < 0
                    && std::io::Error::last_os_error().kind() == std::io::ErrorKind::WouldBlock)
        });
    }

    /// How many clients are attached.
    pub(crate) fn len(&self) -> usize {
        self.streams.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_watcher_gets_each_chunk_and_a_gone_one_is_dropped() {
        let mut w = Watchers::default();
        let (a, mut a_peer) = UnixStream::pair().unwrap();
        let (b, b_peer) = UnixStream::pair().unwrap();
        w.add(a);
        w.add(b);
        drop(b_peer);
        w.send(b"hi\r\n");
        assert_eq!(w.len(), 1);
        let mut got = [0u8; 4];
        a_peer.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"hi\r\n");
    }

    #[test]
    fn a_client_that_left_is_pruned_without_output() {
        let mut w = Watchers::default();
        let (a, a_peer) = UnixStream::pair().unwrap();
        let (b, _b_peer) = UnixStream::pair().unwrap();
        w.add(a);
        w.add(b);
        drop(a_peer);
        w.prune();
        assert_eq!(w.len(), 1);
    }

    #[test]
    fn a_watcher_that_cannot_keep_up_is_dropped_without_waiting() {
        let mut w = Watchers::default();
        let (a, _unread) = UnixStream::pair().unwrap();
        w.add(a);
        let chunk = vec![b'x'; 64 * 1024];
        let started = std::time::Instant::now();
        for _ in 0..1024 {
            w.send(&chunk);
        }
        assert_eq!(w.len(), 0);
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }
}
