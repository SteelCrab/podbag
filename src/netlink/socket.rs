//! A netlink socket that sends one request at a time and reads the kernel's answer.

use super::diag::Kind;
use super::{Message, NLMSG_DONE, NLMSG_ERROR};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

pub struct Socket {
    fd: OwnedFd,
    seq: u32,
}

impl Socket {
    /// `protocol`: `libc::NETLINK_ROUTE`, `libc::NETLINK_NETFILTER` or
    /// `libc::NETLINK_SOCK_DIAG`. The socket belongs to the calling thread's network
    /// namespace.
    pub fn open(protocol: i32) -> io::Result<Socket> {
        // SAFETY: plain socket creation; the result is checked.
        let fd = unsafe {
            libc::socket(
                libc::AF_NETLINK,
                libc::SOCK_RAW | libc::SOCK_CLOEXEC,
                protocol,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a fresh descriptor that nothing else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: sockaddr_nl is plain data; zero means "kernel picks the port ID".
        let mut addr: libc::sockaddr_nl = unsafe { std::mem::zeroed() };
        addr.nl_family = libc::AF_NETLINK as u16;
        // SAFETY: a valid address of the stated size.
        let rc = unsafe {
            libc::bind(
                fd.as_raw_fd(),
                &addr as *const libc::sockaddr_nl as *const libc::sockaddr,
                std::mem::size_of::<libc::sockaddr_nl>() as u32,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Socket { fd, seq: 1 })
    }

    pub fn route() -> io::Result<Socket> {
        Socket::open(libc::NETLINK_ROUTE)
    }

    /// Send `bytes` (one or more finished messages) and collect the answers until the
    /// kernel acknowledges message `last_seq` or ends a dump. An error answer is returned
    /// as that errno. Returns the payloads of the other answers.
    fn exchange(&mut self, bytes: &[u8], last_seq: u32) -> io::Result<Vec<Vec<u8>>> {
        self.exchange_until(bytes, last_seq, false)
    }

    /// As `exchange`; with `whole_dump`, only the end of a dump ends the reading (a
    /// listing must be read to its end, or its last message meets the next request).
    fn exchange_until(
        &mut self,
        bytes: &[u8],
        last_seq: u32,
        whole_dump: bool,
    ) -> io::Result<Vec<Vec<u8>>> {
        // SAFETY: sending from a valid buffer.
        let sent =
            unsafe { libc::send(self.fd.as_raw_fd(), bytes.as_ptr().cast(), bytes.len(), 0) };
        if sent < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut answers = Vec::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            // SAFETY: receiving into a valid buffer.
            let got =
                unsafe { libc::recv(self.fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) };
            if got < 0 {
                let e = io::Error::last_os_error();
                if e.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(e);
            }
            let mut at = 0usize;
            let got = got as usize;
            while at + 16 <= got {
                let len = u32::from_ne_bytes(buf[at..at + 4].try_into().unwrap()) as usize;
                let ty = u16::from_ne_bytes(buf[at + 4..at + 6].try_into().unwrap());
                let seq = u32::from_ne_bytes(buf[at + 8..at + 12].try_into().unwrap());
                if len < 16 || at + len > got {
                    return Err(io::Error::other("malformed netlink answer"));
                }
                let body = &buf[at + 16..at + len];
                match ty {
                    NLMSG_ERROR => {
                        let errno = i32::from_ne_bytes(body[0..4].try_into().unwrap());
                        if errno != 0 {
                            return Err(io::Error::from_raw_os_error(-errno));
                        }
                        if seq == last_seq {
                            return Ok(answers);
                        }
                    }
                    // The end of a listing says how it went, too.
                    NLMSG_DONE => {
                        return match body.first_chunk().map(|n| i32::from_ne_bytes(*n)) {
                            Some(errno) if errno < 0 => Err(io::Error::from_raw_os_error(-errno)),
                            _ => Ok(answers),
                        };
                    }
                    _ => answers.push(body.to_vec()),
                }
                at += (len + 3) & !3;
            }
            if !answers.is_empty() && last_seq == 0 && !whole_dump {
                return Ok(answers);
            }
        }
    }

    /// Send one request that asks for an acknowledgement.
    pub fn request(&mut self, msg: Message) -> io::Result<()> {
        let seq = self.next_seq();
        self.exchange(&msg.finish(seq), seq).map(drop)
    }

    /// Send pre-built bytes (a batch) whose last message has sequence `last_seq`.
    pub fn request_raw(&mut self, bytes: &[u8], last_seq: u32) -> io::Result<Vec<Vec<u8>>> {
        self.exchange(bytes, last_seq)
    }

    /// Send one listing request (`NLM_F_DUMP`) and return every entry of the answer.
    pub fn dump(&mut self, msg: Message) -> io::Result<Vec<Vec<u8>>> {
        let seq = self.next_seq();
        self.exchange_until(&msg.finish(seq), 0, true)
    }

    /// Whether the kernel has the list of these sockets. (On a socket for
    /// `libc::NETLINK_SOCK_DIAG`.)
    pub fn has_list(&mut self, sockets: Kind) -> io::Result<bool> {
        match self.dump(sockets.probe()) {
            Ok(_) => Ok(true),
            Err(e) => match e.raw_os_error() {
                Some(libc::ENOENT) => Ok(false),
                // The list is there, and does not take the short request.
                Some(libc::EINVAL) => Ok(true),
                _ => Err(e),
            },
        }
    }

    pub fn next_seq(&mut self) -> u32 {
        self.seq += 1;
        self.seq
    }

    /// The index of link `name`, or `None` if there is no such link.
    pub fn link_index(&mut self, name: &str) -> io::Result<Option<u32>> {
        Ok(self.link(name)?.map(|(index, _)| index))
    }

    /// The interface index and its bridge index, if it is attached to a bridge.
    pub(crate) fn link(&mut self, name: &str) -> io::Result<Option<(u32, Option<u32>)>> {
        let seq = self.next_seq();
        let answers = match self.exchange(&super::route::get_link(name).finish(seq), 0) {
            Ok(answers) => answers,
            Err(e) if e.raw_os_error() == Some(libc::ENODEV) => return Ok(None),
            Err(e) => return Err(e),
        };
        let Some(answer) = answers.first().filter(|a| a.len() >= 16) else {
            return Err(io::Error::other("missing netlink interface information"));
        };
        let index = u32::from_ne_bytes(answer[4..8].try_into().unwrap());
        let mut attrs = &answer[16..];
        while attrs.len() >= 4 {
            let len = u16::from_ne_bytes(attrs[..2].try_into().unwrap()) as usize;
            let kind = u16::from_ne_bytes(attrs[2..4].try_into().unwrap());
            if len < 4 || (len + 3) & !3 > attrs.len() {
                return Err(io::Error::other("invalid netlink interface attribute"));
            }
            if kind == super::route::IFLA_MASTER && len == 8 {
                let master = u32::from_ne_bytes(attrs[4..8].try_into().unwrap());
                return Ok(Some((index, Some(master))));
            }
            attrs = &attrs[(len + 3) & !3..];
        }
        Ok(Some((index, None)))
    }
}
