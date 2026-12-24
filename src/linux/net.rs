//! Connect containers to bridge networks, through netlink (no `ip` or `nft` programs).
//!
//! The bridge lives in the network namespace of the calling thread when `prepare_bridge`
//! runs (root mode: the host's). The container's side is set up from a short-lived thread
//! that joins the container's network namespace (`setns` works per thread).

use crate::netlink::{Socket, nft, route};
use crate::network::{Addresses, HostBridgeLock, Network};
use crate::{Error, ErrorKind, Result};
use std::fs::File;
use std::net::Ipv4Addr;
use std::os::fd::AsRawFd;

fn net_error(network: &str, what: &str, e: std::io::Error) -> Error {
    Error::new(
        ErrorKind::Runtime,
        format!("cannot connect the container to network {network}"),
        format!("{what}: {e}"),
        "check that the network's subnet does not clash with the host's networks",
    )
}

/// Ignore "already exists": another container may have made it a moment ago.
fn tolerate_exists(r: std::io::Result<()>) -> std::io::Result<()> {
    match r {
        Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Ok(()),
        r => r,
    }
}

/// Make sure the network's bridge exists with its gateway address and is up, that IPv4
/// forwarding is on, and that its masquerade rule is in place. Safe to repeat, and cheap
/// when everything is there already (every container's start comes through here).
pub fn prepare_bridge(net: &Network) -> Result<u32> {
    prepare_bridge_with_lock(net, None)
}

pub(crate) fn prepare_bridge_with_lock(
    net: &Network,
    host_bridge: Option<HostBridgeLock>,
) -> Result<u32> {
    if let Some(lock) = &host_bridge {
        lock.check_activation(net)?;
    }
    let fail = |what: &str, e: std::io::Error| net_error(&net.name, what, e);
    let (subnet, prefix) = net.cidr();
    let gateway: Ipv4Addr = net.gateway.parse().unwrap_or(subnet);
    let mut s = Socket::route().map_err(|e| fail("netlink", e))?;
    let index = match s
        .link_index(&net.bridge)
        .map_err(|e| fail("find bridge", e))?
    {
        Some(i) => i,
        None => {
            tolerate_exists(s.request(route::new_bridge(&net.bridge)))
                .map_err(|e| fail("create bridge", e))?;
            s.link_index(&net.bridge)
                .map_err(|e| fail("find bridge", e))?
                .ok_or_else(|| fail("find bridge", std::io::Error::other("it vanished")))?
        }
    };
    tolerate_exists(s.request(route::add_address(index, gateway.octets(), prefix)))
        .map_err(|e| fail("give the bridge its address", e))?;
    if let Some(subnet) = net.ipv6 {
        tolerate_exists(s.request(route::add_address6(index, subnet.gateway(), subnet.prefix)))
            .map_err(|e| fail("give the bridge its IPv6 address", e))?;
    }
    s.request(route::set_up(index))
        .map_err(|e| fail("bring the bridge up", e))?;
    drop(host_bridge);
    let forward = "/proc/sys/net/ipv4/ip_forward";
    if std::fs::read_to_string(forward)
        .map(|v| v.trim() != "1")
        .unwrap_or(true)
    {
        std::fs::write(forward, "1").map_err(|e| fail("turn on IPv4 forwarding", e))?;
    }
    let mut f = Socket::open(libc::NETLINK_NETFILTER).map_err(|e| fail("netlink", e))?;
    // A transaction makes the kernel wait for every CPU (several milliseconds), so the
    // rules are written only when they are not all there: for a network's first
    // container, after something removed or emptied the chains (a firewall reload), and
    // after an upgrade that changed the rules. Reading them is not a transaction.
    let in_place = nft::rule_queries(&net.bridge)
        .into_iter()
        .all(|(query, expected)| {
            f.dump(query)
                .is_ok_and(|rules| nft::rules_in_place(&rules, expected, subnet.octets(), prefix))
        });
    if !in_place {
        let first = f.next_seq();
        let (bytes, last) = nft::masquerade_batch(first, subnet.octets(), prefix, &net.bridge);
        f.request_raw(&bytes, last)
            .map_err(|e| fail("add the masquerade rule", e))?;
    }
    Ok(index)
}

/// The host side of a container's veth pair: `op` and the first 10 hex digits of its ID.
/// The host side of a container's veth pair for its interface number `interface` (`eth0`
/// has no number, as before containers had further networks).
pub fn veth_name(container_id: &str, interface: usize) -> String {
    let base = format!("op{}", &container_id[..10.min(container_id.len())]);
    if interface == 0 {
        base
    } else {
        format!("{base}{interface}")
    }
}

/// Run `f` in a thread that joined the network namespace of process `pid`.
pub fn in_netns<T: Send, E: From<std::io::Error> + Send>(
    pid: u32,
    f: impl FnOnce() -> std::result::Result<T, E> + Send,
) -> std::result::Result<T, E> {
    in_netns_file(&namespace(pid)?, f)
}

/// A new network namespace with its loopback up, before any process of the container is in
/// it: a child of this process that does nothing keeps it. It ends when this is dropped (or
/// with this process), and the namespace stays while something else uses it.
pub(crate) struct NewNetns {
    pid: u32,
}

impl NewNetns {
    /// The caller must be single-threaded, as with fork.
    pub(crate) fn make() -> Result<NewNetns> {
        let fail = |e: std::io::Error| {
            Error::io(
                "cannot make the container's network namespace",
                &e,
                "check the process limit",
            )
        };
        let (mut made, tell) = std::io::pipe().map_err(fail)?;
        let parent = std::process::id();
        let pid = super::fork_as(None, super::Parent::Caller).map_err(fail)?;
        if pid == 0 {
            drop(made);
            hold_new_netns(tell, parent);
        }
        let new = NewNetns { pid };
        drop(tell);
        let mut error = String::new();
        std::io::Read::read_to_string(&mut made, &mut error).map_err(fail)?;
        if error == NEW_NETNS_MADE {
            return Ok(new);
        }
        let why = if error.is_empty() {
            "its process ended".to_string()
        } else {
            error
        };
        Err(fail(std::io::Error::other(why)))
    }

    /// The process that keeps it.
    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }
}

impl Drop for NewNetns {
    fn drop(&mut self) {
        // SAFETY: a signal to our own child, which only `wait` below reaps.
        unsafe { libc::kill(self.pid as libc::pid_t, libc::SIGKILL) };
        let _ = super::wait(self.pid);
    }
}

/// What the process of [`NewNetns`] says when all is well; anything else is an error.
const NEW_NETNS_MADE: &str = "ok";

/// The forked child of [`NewNetns::make`].
fn hold_new_netns(mut tell: std::io::PipeWriter, parent: u32) -> ! {
    // SAFETY: plain system calls without memory arguments, in the only thread of this child.
    let made = unsafe {
        if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
            || libc::getppid() as u32 != parent
        {
            libc::_exit(1);
        }
        if libc::unshare(libc::CLONE_NEWNET) == 0 {
            super::init::loopback_up().map_err(|e| e.to_string())
        } else {
            Err(std::io::Error::last_os_error().to_string())
        }
    };
    let said = match &made {
        Ok(()) => NEW_NETNS_MADE,
        Err(e) => e.as_str(),
    };
    let told = std::io::Write::write_all(&mut tell, said.as_bytes());
    drop(tell);
    if made.is_err() || told.is_err() {
        // SAFETY: ending the child without running the parent's exit handlers.
        unsafe { libc::_exit(1) };
    }
    loop {
        // SAFETY: no arguments. It returns only after a signal handler ran.
        unsafe { libc::pause() };
    }
}

pub(crate) fn namespace(pid: u32) -> std::io::Result<File> {
    File::open(format!("/proc/{pid}/ns/net"))
}

pub(crate) fn in_netns_file<T: Send, E: From<std::io::Error> + Send>(
    ns: &File,
    f: impl FnOnce() -> std::result::Result<T, E> + Send,
) -> std::result::Result<T, E> {
    std::thread::scope(|scope| {
        scope
            .spawn(|| {
                join_netns(ns)?;
                f()
            })
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("network setup thread panicked").into()))
    })
}

/// Move the calling thread into a network namespace we opened.
pub(crate) fn join_netns(ns: &File) -> std::io::Result<()> {
    // SAFETY: the namespace descriptor is open and setns affects only this thread.
    if unsafe { libc::setns(ns.as_raw_fd(), libc::CLONE_NEWNET) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Connect process `pid` (a new container, in its own network namespace) to the network:
/// a veth pair on the bridge `bridge_index`, `eth<interface>` inside with `ip`, and for
/// `eth0` the default route.
pub fn connect(
    net: &Network,
    bridge_index: u32,
    container_id: &str,
    pid: u32,
    addresses: Addresses,
    interface: usize,
) -> Result<()> {
    let ns = namespace(pid)
        .map_err(|e| net_error(&net.name, "open the container's network namespace", e))?;
    let host_side = veth_name(container_id, interface);
    let mut socket = Socket::route().map_err(|e| net_error(&net.name, "netlink", e))?;
    // A former run's namespace may still be going away. Only startup may replace the
    // old device. A live operation must leave an occupied interface alone.
    if let Some(index) = socket
        .link_index(&host_side)
        .map_err(|e| net_error(&net.name, "find the old veth", e))?
    {
        delete_veth(&mut socket, index)
            .map_err(|e| net_error(&net.name, "remove the old veth", e))?;
    }
    connect_peer(net, bridge_index, &host_side, &ns, addresses, interface)
        .map_err(|e| net_error(&net.name, "set up the veth pair", e))
}

pub(crate) fn connect_peer(
    net: &Network,
    bridge_index: u32,
    host_side: &str,
    ns: &File,
    addresses: Addresses,
    interface: usize,
) -> std::io::Result<()> {
    let (_, prefix) = net.cidr();
    let gateway: Ipv4Addr = net.gateway.parse().unwrap_or(Ipv4Addr::UNSPECIFIED);
    let inside = format!("eth{interface}");
    let mut socket = Socket::route()?;
    socket.request(route::new_veth(host_side, &inside, ns.as_raw_fd()))?;
    let configure = |socket: &mut Socket| -> std::io::Result<()> {
        let index = socket
            .link_index(host_side)?
            .ok_or_else(|| std::io::Error::other("the new veth disappeared"))?;
        socket.request(route::set_master(index, bridge_index))?;
        socket.request(route::set_up(index))?;
        in_netns_file(ns, || -> std::io::Result<()> {
            let mut socket = Socket::route()?;
            if let Some(lo) = socket.link_index("lo")? {
                socket.request(route::set_up(lo))?;
            }
            let link = socket
                .link_index(&inside)?
                .ok_or_else(|| std::io::Error::other(format!("{inside} is missing")))?;
            socket.request(route::set_mac(link, mac_of(addresses.ipv4)))?;
            socket.request(route::add_address(link, addresses.ipv4.octets(), prefix))?;
            if let (Some(address), Some(subnet)) = (addresses.ipv6, net.ipv6) {
                socket.request(route::add_address6(link, address, subnet.prefix))?;
            }
            socket.request(route::set_up(link))?;
            if interface == 0 {
                socket.request(route::add_default_route(gateway.octets()))?;
            }
            Ok(())
        })
    };
    if let Err(error) = configure(&mut socket) {
        let cleanup = match socket.link_index(host_side) {
            Ok(Some(index)) => delete_veth(&mut socket, index),
            Ok(None) => Ok(()),
            Err(error) => Err(error),
        };
        if let Err(cleanup) = cleanup {
            return Err(std::io::Error::other(format!(
                "{error}; removing the incomplete veth failed: {cleanup}"
            )));
        }
        return Err(error);
    }
    Ok(())
}

/// The hardware address that goes with a container's address. The host and the other
/// containers of the network remember it for the address: with another one after a restart
/// or a restore, the container would get no answer from them, or give none, for seconds.
fn mac_of(address: Ipv4Addr) -> [u8; 6] {
    let [a, b, c, d] = address.octets();
    // `02`: chosen by the administrator of the link, not by a maker of hardware.
    [0x02, 0x42, a, b, c, d]
}

pub(crate) fn delete_veth(socket: &mut Socket, index: u32) -> std::io::Result<()> {
    match socket.request(route::del_link(index)) {
        Err(e) if e.raw_os_error() == Some(libc::ENODEV) => Ok(()),
        done => done,
    }
}

/// Remove a network's bridge device and its NAT chain from the calling thread's network
/// namespace (root mode: the host's). Missing pieces are not an error.
pub fn remove_bridge(net: &Network) -> Result<()> {
    let fail = |what: &str, e: std::io::Error| {
        Error::new(
            ErrorKind::Runtime,
            format!("cannot remove network {}", net.name),
            format!("{what}: {e}"),
            "remove the bridge by hand with `ip link del`",
        )
    };
    let mut s = Socket::route().map_err(|e| fail("netlink", e))?;
    if let Some(index) = s
        .link_index(&net.bridge)
        .map_err(|e| fail("find bridge", e))?
    {
        s.request(route::del_link(index))
            .map_err(|e| fail("delete bridge", e))?;
    }
    let mut f = Socket::open(libc::NETLINK_NETFILTER).map_err(|e| fail("netlink", e))?;
    let first = f.next_seq();
    let (bytes, last) = nft::remove_masquerade_batch(first, &net.bridge);
    match f.request_raw(&bytes, last) {
        Err(e) if e.raw_os_error() == Some(libc::ENOENT) => Ok(()),
        r => r.map(drop).map_err(|e| fail("delete the NAT chain", e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hardware_address_goes_with_the_address() {
        let mac = mac_of(Ipv4Addr::new(10, 78, 0, 9));
        assert_eq!(mac, [0x02, 0x42, 10, 78, 0, 9]);
        // One machine's address, not a group's, and not of a maker of hardware.
        assert_eq!(mac[0] & 0b11, 0b10);
    }

    #[test]
    #[ignore = "needs root to make a network namespace: dev/vm.sh test-root"]
    fn a_new_network_namespace_goes_with_its_owner_as_root() {
        use std::os::unix::fs::MetadataExt;
        let inode = |file: &File| file.metadata().unwrap().ino();
        let made = NewNetns::make().unwrap();
        let pid = made.pid();
        let ns = namespace(pid).unwrap();
        assert_ne!(inode(&ns), inode(&File::open("/proc/self/ns/net").unwrap()));
        // Its loopback works.
        in_netns_file(&ns, || -> std::io::Result<()> {
            let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
            std::net::TcpStream::connect(listener.local_addr()?).map(drop)
        })
        .unwrap();
        drop(made);
        assert!(namespace(pid).is_err(), "its process is still there");
    }
}
