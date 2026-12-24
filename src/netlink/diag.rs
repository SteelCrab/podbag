//! `sock_diag`: the kernel's lists of open sockets, one for each kind of socket. Each list
//! has a kernel option of its own (`CONFIG_UNIX_DIAG` and similar), often a module that the
//! kernel loads at the first request.

use super::{Message, NLM_F_DUMP, NLM_F_REQUEST};

const SOCK_DIAG_BY_FAMILY: u16 = 20;
const AF_UNIX: u8 = 1;
const AF_INET: u8 = 2;
const AF_NETLINK: u8 = 16;
const AF_PACKET: u8 = 17;
const IPPROTO_TCP: u8 = 6;
const IPPROTO_UDP: u8 = 17;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Unix,
    Tcp,
    Udp,
    Packet,
    Netlink,
}

impl Kind {
    pub const ALL: [Kind; 5] = [
        Kind::Unix,
        Kind::Tcp,
        Kind::Udp,
        Kind::Packet,
        Kind::Netlink,
    ];

    /// A request that shows whether the kernel has the list, and gets no socket of it: the
    /// answer is `ENOENT` when there is no list (see [`super::Socket::has_list`]).
    pub fn probe(self) -> Message {
        let header = match self {
            // Too short for the list, which then answers `EINVAL`.
            Kind::Unix => vec![AF_UNIX, 0],
            Kind::Packet => vec![AF_PACKET, 0],
            Kind::Netlink => vec![AF_NETLINK, 0],
            // Those two share one that answers for both. Only a whole request
            // (`struct inet_diag_req_v2`) gets to their own: here for the sockets in none of
            // the states.
            Kind::Tcp => inet_request(IPPROTO_TCP),
            Kind::Udp => inet_request(IPPROTO_UDP),
        };
        Message::new(SOCK_DIAG_BY_FAMILY, NLM_F_REQUEST | NLM_F_DUMP, &header)
    }
}

fn inet_request(protocol: u8) -> Vec<u8> {
    let mut request = vec![0; 56];
    request[..2].copy_from_slice(&[AF_INET, protocol]);
    request
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_probe_names_its_list_and_asks_for_no_socket() {
        for (kind, family, protocol, length) in [
            (Kind::Unix, 1, 0, 20),
            (Kind::Tcp, 2, 6, 72),
            (Kind::Udp, 2, 17, 72),
            (Kind::Packet, 17, 0, 20),
            (Kind::Netlink, 16, 0, 20),
        ] {
            let bytes = kind.probe().finish(7);
            assert_eq!(bytes.len(), length, "{kind:?}");
            assert_eq!(u16::from_ne_bytes(bytes[4..6].try_into().unwrap()), 20);
            assert_eq!(u16::from_ne_bytes(bytes[6..8].try_into().unwrap()), 0x301);
            assert_eq!(bytes[16..18], [family, protocol], "{kind:?}");
            // No state, and no address.
            assert!(bytes[18..].iter().all(|b| *b == 0), "{kind:?}");
        }
    }
}
