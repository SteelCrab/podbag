//! `podbag checkpoint check`: can this system save containers? The facts come from the
//! kernel and from CRIU, on Linux; the verdicts are plain functions of them, testable
//! anywhere.

use crate::Result;
use crate::envcheck::{Item, Level, item};
use crate::netlink::diag::Kind;
use std::path::PathBuf;

/// The first version of CRIU that podbag works with.
const MIN_CRIU: u32 = 4;

/// What the check looks at. CRIU answers only to root, and podbag asks only a version that
/// it works with: `None` is "not asked".
#[derive(Debug, Clone)]
pub struct Facts {
    pub root: bool,
    pub cgroup2: bool,
    /// The CRIU program.
    pub criu: Result<PathBuf>,
    pub version: Option<Result<String>>,
    /// Whether CRIU can pack the files of a tmpfs with `tar` and `gzip`, or why not.
    pub packs: std::result::Result<(), String>,
    /// The kernel has `CONFIG_CHECKPOINT_RESTORE`.
    pub checkpoint_restore: bool,
    /// What CRIU says about the kernel. An error: podbag could not ask it.
    pub kernel: Option<Result<Kernel>>,
    /// Whether the kernel can list the sockets of each kind, or why it did not say.
    pub sockets: Vec<(Kind, std::result::Result<bool, String>)>,
    /// Whether the kernel can say which memory has changed.
    pub tracks_memory: Option<bool>,
    /// Asked for a container that uses the host's network: CRIU then needs only the lists of
    /// the sockets that the container has.
    pub host_network: bool,
    /// This is podbag's own VM on macOS or Windows: the user cannot install CRIU or change
    /// the kernel there.
    pub own_vm: bool,
}

/// CRIU's own check of the kernel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kernel {
    Passed,
    /// It passed, but a kind of sockets that CRIU asks for has no list.
    SocketsMissing,
    /// It failed, and why.
    Failed(String),
}

impl Kernel {
    /// From CRIU's answer and its log. CRIU ends its check at the first thing that it cannot
    /// do without: the last error in the log. (The error in its answer is the first one,
    /// which can be harmless.) The missing lists are only in the log: they do not fail
    /// CRIU's check, but the dump of a container with a network namespace of its own.
    pub fn from_answer(answer: Result<()>, log: &str) -> Kernel {
        match answer {
            Ok(()) if log.contains("Uncollected sockets") => Kernel::SocketsMissing,
            Ok(()) => Kernel::Passed,
            Err(e) => {
                let last = log.lines().rev().find_map(|l| l.split_once("Error ("));
                Kernel::Failed(match last {
                    // `Error (criu/cr-check.c:161): what failed`
                    Some((_, e)) => e.split_once("): ").map_or(e, |(_, e)| e).to_string(),
                    None => one_line(&e.why),
                })
            }
        }
    }
}

/// The first line of an error's text, which can end with lines of a log.
fn one_line(text: &str) -> String {
    text.lines().next().unwrap_or_default().trim().to_string()
}

/// `4.2.1` → 4.
fn major(version: &str) -> Option<u32> {
    version.split('.').next()?.parse().ok()
}

/// The verdict for each item, in the order shown.
pub fn evaluate(f: &Facts) -> Vec<Item> {
    let mut items = vec![root(f), cgroup(f), criu(f), packs(f), kernel(f)];
    items.extend(
        f.sockets
            .iter()
            .map(|(kind, found)| sockets(f, *kind, found)),
    );
    items.push(match f.tracks_memory {
        Some(true) => item(
            "memory tracking",
            Level::Ok,
            "the kernel can say which memory has changed",
            None,
        ),
        Some(false) => item(
            "memory tracking",
            Level::NotApplicable,
            "the kernel cannot say which memory has changed; no checkpoint needs it",
            None,
        ),
        None => item("memory tracking", Level::NotApplicable, "unknown", None),
    });
    if f.own_vm {
        // The first two are for the user, in the VM too.
        for i in items.iter_mut().skip(2).filter(|i| i.fix.is_some()) {
            i.fix = Some(
                "podbag's VM cannot get it: run the container on a Linux host, as root".to_string(),
            );
        }
    }
    items
}

fn root(f: &Facts) -> Item {
    if f.root {
        return item("root", Level::Ok, "podbag runs as root", None);
    }
    item(
        "root",
        Level::Fail,
        "podbag checkpoints containers only as root",
        Some("run the container as root (`sudo podbag run`), then use `sudo podbag checkpoint`"),
    )
}

fn cgroup(f: &Facts) -> Item {
    if f.cgroup2 {
        return item("cgroup v2", Level::Ok, "mounted at /sys/fs/cgroup", None);
    }
    item(
        "cgroup v2",
        Level::Fail,
        "not mounted: podbag cannot freeze a container to save it",
        Some("boot with systemd.unified_cgroup_hierarchy=1 (cgroup v2 only)"),
    )
}

fn criu(f: &Facts) -> Item {
    let path = match &f.criu {
        Ok(path) => path.display(),
        Err(e) => return item("criu", Level::Fail, e.why.as_str(), Some(&e.next)),
    };
    let other = "install criu 4 or later, or set PODBAG_CRIU to the path of one";
    match &f.version {
        None => item(
            "criu",
            Level::Ok,
            format!("{path}; only root can ask its version"),
            None,
        ),
        Some(Ok(v)) if major(v) >= Some(MIN_CRIU) => {
            item("criu", Level::Ok, format!("{v} ({path})"), None)
        }
        Some(Ok(v)) => item(
            "criu",
            Level::Fail,
            format!("{v} ({path}); podbag needs {MIN_CRIU} or later"),
            Some(other),
        ),
        Some(Err(e)) => item(
            "criu",
            Level::Fail,
            format!("{path}: {}: {}", e.what, one_line(&e.why)),
            Some(other),
        ),
    }
}

/// Each container has a tmpfs (`/dev`), so no save works without these programs.
fn packs(f: &Facts) -> Item {
    match &f.packs {
        Ok(()) => item(
            "tar and gzip",
            Level::Ok,
            "CRIU can pack the files of a tmpfs",
            None,
        ),
        Err(why) => item(
            "tar and gzip",
            Level::Fail,
            format!("CRIU cannot pack the files of a tmpfs: {why}"),
            Some("install GNU tar and gzip (`apt install tar gzip`)"),
        ),
    }
}

fn kernel(f: &Facts) -> Item {
    let (level, detail, fix) = match &f.kernel {
        // Whatever CRIU says: this is what the user can look for.
        _ if !f.checkpoint_restore => (
            Level::Fail,
            "no CONFIG_CHECKPOINT_RESTORE: CRIU cannot save processes".to_string(),
            Some("use a kernel with CONFIG_CHECKPOINT_RESTORE=y"),
        ),
        Some(Ok(Kernel::Failed(why))) => (
            Level::Fail,
            format!("CRIU's check failed: {why}"),
            Some(
                "correct what it names, or use another kernel (`sudo criu check` repeats the check)",
            ),
        ),
        Some(Ok(Kernel::SocketsMissing)) if !f.host_network && !explained(f) => (
            Level::Fail,
            format!("CRIU cannot list all sockets: {NOT_SAVED}"),
            Some("install criu 4.2.1 or later (older ones need UDP-Lite, which Linux 7.1 removed)"),
        ),
        Some(Ok(_)) => (Level::Ok, "CRIU's check passed".to_string(), None),
        // That says nothing about the kernel.
        Some(Err(e)) => (
            Level::Warn,
            format!("CRIU did not check it: {}: {}", e.what, one_line(&e.why)),
            Some(e.next.as_str()),
        ),
        None => (
            Level::NotApplicable,
            "has CONFIG_CHECKPOINT_RESTORE; CRIU did not check the rest".to_string(),
            None,
        ),
    };
    item("kernel", level, detail, fix)
}

/// Whether an item of [`sockets`] says why CRIU cannot list all sockets. (Not the netlink
/// one: CRIU does not count that list.)
fn explained(f: &Facts) -> bool {
    f.sockets
        .iter()
        .any(|(kind, found)| *kind != Kind::Netlink && *found != Ok(true))
}

const NOT_SAVED: &str = "containers with a network of their own cannot be saved";

/// CRIU reads all lists for a container with a network namespace of its own, also when the
/// container has no such socket, and the dump fails without one of them.
fn sockets(f: &Facts, kind: Kind, found: &std::result::Result<bool, String>) -> Item {
    let (name, option, module) = match kind {
        Kind::Unix => ("unix sockets", "CONFIG_UNIX_DIAG", "unix_diag"),
        Kind::Tcp => ("tcp sockets", "CONFIG_INET_TCP_DIAG", "tcp_diag"),
        Kind::Udp => ("udp sockets", "CONFIG_INET_UDP_DIAG", "udp_diag"),
        Kind::Packet => ("packet sockets", "CONFIG_PACKET_DIAG", "af_packet_diag"),
        Kind::Netlink => ("netlink sockets", "CONFIG_NETLINK_DIAG", "netlink_diag"),
    };
    let (level, detail) = match (found, kind) {
        (Ok(true), _) => return item(name, Level::Ok, format!("has {option}"), None),
        // CRIU goes on without this list, and saves such a socket as if it were new.
        (Ok(false), Kind::Netlink) => (
            Level::Warn,
            format!("no {option}: a saved netlink socket loses its address and its groups"),
        ),
        (Ok(false), _) if f.host_network => (
            Level::Warn,
            format!("no {option}: a container that has such a socket cannot be saved"),
        ),
        (Ok(false), _) => (Level::Fail, format!("no {option}: {NOT_SAVED}")),
        (Err(why), _) => {
            return item(
                name,
                Level::Fail,
                format!("the kernel did not answer: {why}"),
                Some("allow netlink sockets (NETLINK_SOCK_DIAG) for podbag and CRIU"),
            );
        }
    };
    let fix = format!("sudo modprobe {module}; if there is none, use a kernel with {option}");
    item(name, level, detail, Some(&fix))
}

/// The item of container `name`, from what podbag says about a checkpoint of it.
pub fn container(name: &str, answer: Result<()>) -> Item {
    match answer {
        // Not "can be saved": the system can lack something.
        Ok(()) => item(
            "container",
            Level::Ok,
            format!("{name} runs, and no setting blocks a save"),
            None,
        ),
        Err(e) => item(
            "container",
            Level::Fail,
            format!("{name}: {}", one_line(&e.why)),
            Some(&e.next),
        ),
    }
}

/// Check this system, and container `name` when there is one. An error: there is no such
/// container.
#[cfg(target_os = "linux")]
pub fn run(name: Option<&str>) -> Result<Vec<Item>> {
    use super::archive;
    use super::dump;
    use crate::{paths, state};
    let Some(name) = name else {
        return Ok(evaluate(&gather(false)));
    };
    let dirs = paths::dirs()?;
    let id = state::resolve(&dirs, name)?;
    let spec = state::read_config(&dirs, &id)?;
    let st = state::reconcile(&dirs, &id)?;
    let answer = dump::stays(&spec).and_then(|()| dump::ready(&dirs, &spec, &st).map(drop));
    let host_network = archive::Namespaces::of(&spec).net == archive::Kind::Host;
    let mut items = evaluate(&gather(host_network));
    items.push(container(name, answer));
    Ok(items)
}

#[cfg(target_os = "linux")]
fn gather(host_network: bool) -> Facts {
    use super::criu;
    use std::path::Path;
    // SAFETY: geteuid has no preconditions.
    let root = unsafe { libc::geteuid() } == 0;
    let found = criu::binary();
    let version = (root && found.is_ok()).then(criu::version);
    let works = version
        .as_ref()
        .is_some_and(|v| v.as_ref().is_ok_and(|v| major(v) >= Some(MIN_CRIU)));
    let in_vm = std::env::current_exe().is_ok_and(|exe| exe == Path::new("/init"));
    Facts {
        root,
        cgroup2: Path::new(crate::cgroup::ROOT)
            .join("cgroup.controllers")
            .exists(),
        criu: found,
        version,
        packs: criu::packs(),
        // The file is there with this option only.
        checkpoint_restore: Path::new("/proc/sys/kernel/ns_last_pid").exists(),
        kernel: works.then(criu::check),
        sockets: Kind::ALL.map(|kind| (kind, has_list(kind))).to_vec(),
        // An error: CRIU's check says what is wrong.
        tracks_memory: works.then(criu::tracks_memory).and_then(Result::ok),
        host_network,
        own_vm: in_vm || crate::wsl::managed_engine(),
    }
}

#[cfg(target_os = "linux")]
fn has_list(kind: Kind) -> std::result::Result<bool, String> {
    crate::netlink::Socket::open(libc::NETLINK_SOCK_DIAG)
        .and_then(|mut socket| socket.has_list(kind))
        .map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::envcheck::exit_code;
    use crate::{Error, ErrorKind};

    fn error(why: &str, next: &str) -> Error {
        Error::new(ErrorKind::Runtime, "it failed", why, next)
    }

    fn good() -> Facts {
        Facts {
            root: true,
            cgroup2: true,
            criu: Ok("/usr/sbin/criu".into()),
            version: Some(Ok("4.2".into())),
            packs: Ok(()),
            checkpoint_restore: true,
            kernel: Some(Ok(Kernel::Passed)),
            sockets: Kind::ALL.map(|kind| (kind, Ok(true))).to_vec(),
            tracks_memory: Some(true),
            host_network: false,
            own_vm: false,
        }
    }

    fn with(change: impl FnOnce(&mut Facts)) -> Vec<Item> {
        let mut f = good();
        change(&mut f);
        evaluate(&f)
    }

    fn named<'a>(items: &'a [Item], name: &str) -> &'a Item {
        items
            .iter()
            .find(|i| i.name == name)
            .unwrap_or_else(|| panic!("no item {name}: {items:?}"))
    }

    #[test]
    fn a_ready_system() {
        let items = evaluate(&good());
        assert!(items.iter().all(|i| i.level == Level::Ok), "{items:?}");
        assert!(items.iter().all(|i| i.fix.is_none()), "{items:?}");
        assert_eq!(exit_code(&items), 0);
        assert_eq!(named(&items, "criu").detail, "4.2 (/usr/sbin/criu)");
    }

    #[test]
    fn what_a_checkpoint_needs_fails_with_a_fix() {
        type Change = fn(&mut Facts);
        let cases: [(&str, Change, &str, &str); 13] = [
            ("root", |f| f.root = false, "only as root", "sudo podbag"),
            ("cgroup v2", |f| f.cgroup2 = false, "freeze", "cgroup v2"),
            (
                "criu",
                |f| f.criu = Err(error("no `criu` in PATH", "apt install criu")),
                "no `criu`",
                "apt install criu",
            ),
            (
                "criu",
                |f| f.version = Some(Ok("3.19".into())),
                "3.19 (/usr/sbin/criu); podbag needs 4",
                "criu 4",
            ),
            (
                "criu",
                |f| f.version = Some(Err(error("no answer\nand a log", "see it"))),
                "/usr/sbin/criu: it failed: no answer",
                "PODBAG_CRIU",
            ),
            (
                "tar and gzip",
                |f| f.packs = Err("no `tar` in PATH".into()),
                "cannot pack the files of a tmpfs: no `tar`",
                "GNU tar and gzip",
            ),
            (
                "kernel",
                |f| f.checkpoint_restore = false,
                "no CONFIG_CHECKPOINT_RESTORE",
                "CONFIG_CHECKPOINT_RESTORE=y",
            ),
            (
                "kernel",
                |f| f.kernel = Some(Ok(Kernel::Failed("no kcmp".into()))),
                "CRIU's check failed: no kcmp",
                "criu check",
            ),
            (
                "kernel",
                |f| f.kernel = Some(Ok(Kernel::SocketsMissing)),
                "cannot list all sockets",
                "criu 4.2.1",
            ),
            (
                "unix sockets",
                |f| f.sockets[0].1 = Ok(false),
                "no CONFIG_UNIX_DIAG",
                "modprobe unix_diag",
            ),
            (
                "tcp sockets",
                |f| f.sockets[1].1 = Ok(false),
                "no CONFIG_INET_TCP_DIAG",
                "modprobe tcp_diag",
            ),
            (
                "udp sockets",
                |f| f.sockets[2].1 = Err("Protocol not supported".into()),
                "Protocol not supported",
                "NETLINK_SOCK_DIAG",
            ),
            (
                "packet sockets",
                |f| f.sockets[3].1 = Ok(false),
                "no CONFIG_PACKET_DIAG",
                "modprobe af_packet_diag",
            ),
        ];
        for (name, change, detail, fix) in cases {
            let items = with(change);
            let i = named(&items, name);
            assert_eq!(i.level, Level::Fail, "{name}: {i:?}");
            assert!(i.detail.contains(detail), "{name}: {i:?}");
            assert!(!i.detail.contains('\n'), "{name}: {i:?}");
            let text = i.fix.as_deref().unwrap_or_default();
            assert!(text.contains(fix), "{name}: {i:?}");
            assert_eq!(exit_code(&items), 1, "{name}");
            // The others are fine.
            let failed = items.iter().filter(|i| i.level == Level::Fail).count();
            assert_eq!(failed, 1, "{name}: {items:?}");
        }
    }

    #[test]
    fn without_netlink_lists_containers_can_be_saved() {
        // CRIU's check says nothing of them, but of the others.
        let items = with(|f| f.sockets[4].1 = Ok(false));
        let i = named(&items, "netlink sockets");
        assert_eq!(i.level, Level::Warn, "{i:?}");
        assert!(i.fix.as_deref().unwrap().contains("netlink_diag"), "{i:?}");
        assert_eq!(exit_code(&items), 0);
    }

    #[test]
    fn a_container_on_the_hosts_network_needs_only_the_lists_of_its_sockets() {
        let items = with(|f| {
            f.host_network = true;
            f.kernel = Some(Ok(Kernel::SocketsMissing));
            f.sockets[0].1 = Ok(false);
        });
        let i = named(&items, "unix sockets");
        assert_eq!(i.level, Level::Warn, "{i:?}");
        assert!(i.fix.as_deref().unwrap().contains("unix_diag"), "{i:?}");
        assert_eq!(exit_code(&items), 0);
        // UDP-Lite is what it lacks: then no container has such a socket.
        let items = with(|f| {
            f.host_network = true;
            f.kernel = Some(Ok(Kernel::SocketsMissing));
        });
        assert_eq!(named(&items, "kernel").level, Level::Ok);
    }

    #[test]
    fn a_missing_list_is_named_once() {
        let items = with(|f| {
            f.kernel = Some(Ok(Kernel::SocketsMissing));
            f.sockets[0].1 = Ok(false);
        });
        assert_eq!(named(&items, "unix sockets").level, Level::Fail);
        assert_eq!(named(&items, "kernel").level, Level::Ok);
        // The netlink list is not what CRIU misses.
        let items = with(|f| {
            f.kernel = Some(Ok(Kernel::SocketsMissing));
            f.sockets[4].1 = Ok(false);
        });
        assert_eq!(named(&items, "kernel").level, Level::Fail);
    }

    #[test]
    fn what_criu_was_not_asked_is_no_failure() {
        // Without root, or with a CRIU that is too old.
        let items = with(|f| {
            f.root = false;
            f.version = None;
            f.kernel = None;
            f.tracks_memory = None;
        });
        let i = named(&items, "criu");
        assert_eq!(i.level, Level::Ok);
        assert!(i.detail.contains("/usr/sbin/criu"), "{i:?}");
        for name in ["kernel", "memory tracking"] {
            assert_eq!(named(&items, name).level, Level::NotApplicable, "{name}");
        }
        assert_eq!(exit_code(&items), 1, "root is needed");
        // arm64 has no such memory tracking, and no checkpoint needs it.
        let items = with(|f| f.tracks_memory = Some(false));
        assert_eq!(named(&items, "memory tracking").level, Level::NotApplicable);
        assert_eq!(exit_code(&items), 0);
    }

    #[test]
    fn a_check_that_podbag_could_not_start_says_nothing_about_the_kernel() {
        let no_folder = || Err(error("no such folder\nand more", "set TMPDIR"));
        let items = with(|f| f.kernel = Some(no_folder()));
        let i = named(&items, "kernel");
        assert_eq!(i.level, Level::Warn, "{i:?}");
        assert_eq!(i.detail, "CRIU did not check it: it failed: no such folder");
        assert_eq!(i.fix.as_deref(), Some("set TMPDIR"));
        assert_eq!(exit_code(&items), 0);
        // This one is known without CRIU.
        let items = with(|f| {
            f.kernel = Some(no_folder());
            f.checkpoint_restore = false;
        });
        assert_eq!(named(&items, "kernel").level, Level::Fail);
    }

    #[test]
    fn in_podbags_vm_there_is_nothing_to_install() {
        let items = with(|f| {
            f.own_vm = true;
            f.criu = Err(error("no `criu` in PATH", "apt install criu"));
            f.packs = Err("no `tar` in PATH".into());
            f.checkpoint_restore = false;
            f.sockets[0].1 = Ok(false);
        });
        for name in ["criu", "tar and gzip", "kernel", "unix sockets"] {
            let i = named(&items, name);
            assert_eq!(i.level, Level::Fail);
            assert!(i.fix.as_deref().unwrap().contains("Linux host"), "{i:?}");
        }
        assert_eq!(named(&items, "tcp sockets").fix, None);
    }

    #[test]
    fn criu_says_what_the_kernel_lacks() {
        // CRIU 4.2 on Linux 6.18 without the option, and without most lists of sockets.
        let failed = || Err(error("Diag module missing (-2)\n", "see the log"));
        let log = "\
(00.000154) Error (criu/sockets.c:216): sockets: Diag module missing (-2)
(00.069378) Error (criu/tun.c:85): tun: Unable to create tun: No such file or directory
(00.114602) sockets: Uncollected sockets! Will probably fail later.
(00.114620) Error (criu/cr-check.c:160): sys/kernel/ns_last_pid sysctl is inaccessible: No such file or directory
(00.114622) Warn  (criu/cr-check.c:1674): Does not look good.
";
        assert_eq!(
            Kernel::from_answer(failed(), log),
            Kernel::Failed(
                "sys/kernel/ns_last_pid sysctl is inaccessible: No such file or directory".into()
            )
        );
        assert_eq!(
            Kernel::from_answer(failed(), ""),
            Kernel::Failed("Diag module missing (-2)".into())
        );
        let missing = "\
(00.006304) sockets: Sockets collect procedure family AF_UNIX proto IPPROTO_IP: -2
(00.047916) sockets: Uncollected sockets! Will probably fail later.
Looks good.
";
        assert_eq!(Kernel::from_answer(Ok(()), missing), Kernel::SocketsMissing);
        assert_eq!(Kernel::from_answer(Ok(()), "Looks good.\n"), Kernel::Passed);
    }

    #[test]
    fn versions() {
        assert_eq!(major("4.2"), Some(4));
        assert_eq!(major("4.2.1"), Some(4));
        assert_eq!(major("3.17.1"), Some(3));
        assert_eq!(major("10.0"), Some(10));
        assert_eq!(major(""), None);
    }

    #[test]
    fn a_container_that_cannot_be_saved() {
        let i = container("web", Err(error("it uses GPUs", "run it without --gpus")));
        assert_eq!(
            (i.level, i.detail.as_str()),
            (Level::Fail, "web: it uses GPUs")
        );
        assert_eq!(i.fix.as_deref(), Some("run it without --gpus"));
        let i = container("web", Ok(()));
        assert_eq!(
            (i.level, i.detail.as_str()),
            (Level::Ok, "web runs, and no setting blocks a save")
        );
        assert_eq!(i.fix, None);
    }

    /// The kernel of a test host with CRIU has all of them.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs root and criu: dev/root-lib-tests.sh"]
    fn the_kernel_answers_for_each_kind_of_socket_as_root() {
        for kind in Kind::ALL {
            assert_eq!(has_list(kind), Ok(true), "{kind:?}");
        }
        // On a busy host the lists are long: the question gets none of it.
        let _open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut socket = crate::netlink::Socket::open(libc::NETLINK_SOCK_DIAG).unwrap();
        assert!(socket.dump(Kind::Tcp.probe()).unwrap().is_empty());
    }
}
