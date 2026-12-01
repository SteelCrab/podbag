//! A pod's namespaces without a pause container: the network, IPC and UTS namespaces are
//! made by a thread of their own and kept by bind mounts of their files; a shared PID
//! namespace is held by a tiny init (`podbag __pause`). The pod's /dev/shm is a tmpfs.
//! A pod with a user namespace of its own (`hostUsers: false`) gets all of them from a
//! short helper process (`podbag __podns`) instead: a thread cannot leave the process's
//! user namespace, and the other namespaces must belong to the new one.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::idmap::IdMaps;
use crate::{Error, ErrorKind, Result};

/// What a pod holds, as paths: the namespace files and its /dev/shm.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    pub net: Option<PathBuf>,
    pub ipc: Option<PathBuf>,
    pub uts: Option<PathBuf>,
    pub shm: Option<PathBuf>,
    /// The pod's user namespace; None: the host's.
    pub user: Option<PathBuf>,
}

/// Which namespaces the pod gets of its own (the others are the host's).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wanted {
    pub net: bool,
    pub ipc: bool,
    pub uts: bool,
}

/// The kernel settings that belong to a namespace the pod has of its own; `/` and `.`
/// both separate the parts of a name, as Kubernetes allows.
pub fn sysctl_path(name: &str, wanted: Wanted) -> Option<String> {
    let path = if name.contains('/') {
        name.to_string()
    } else {
        name.replace('.', "/")
    };
    if path.split('/').any(|p| p.is_empty() || p == "..") {
        return None;
    }
    let ipc = path.starts_with("kernel/shm")
        || path.starts_with("kernel/msg")
        || path == "kernel/sem"
        || path.starts_with("fs/mqueue/");
    let uts = path == "kernel/hostname" || path == "kernel/domainname";
    let own =
        (path.starts_with("net/") && wanted.net) || (ipc && wanted.ipc) || (uts && wanted.uts);
    own.then(|| format!("/proc/sys/{path}"))
}

/// Make the pod's namespaces in `dir` (created): a thread leaves the process's network,
/// IPC and UTS namespaces for new ones, sets them up and binds their files. With `userns`,
/// a helper process makes a user namespace with these ID maps and all of them in it. The
/// pod's /dev/shm gets the SELinux file label `shm_label`, if any.
pub fn hold(
    dir: &Path,
    wanted: Wanted,
    hostname: &str,
    sysctls: &[(String, String)],
    shm_label: Option<&str>,
    userns: Option<&IdMaps>,
) -> Result<Held> {
    std::fs::create_dir_all(dir).map_err(|e| io(format!("cannot create {}", dir.display()), e))?;
    let result = match userns {
        None => hold_in_thread(dir, wanted, hostname, sysctls),
        Some(maps) => hold_in_helper(dir, wanted, hostname, sysctls, maps),
    };
    let mut held = match result {
        Ok(h) => h,
        Err(e) => {
            release(dir);
            return Err(e);
        }
    };
    if wanted.ipc {
        let shm = dir.join("shm");
        if let Err(e) = mount_shm(&shm, shm_label) {
            release(dir);
            return Err(e);
        }
        held.shm = Some(shm);
    }
    Ok(held)
}

fn hold_in_thread(
    dir: &Path,
    wanted: Wanted,
    hostname: &str,
    sysctls: &[(String, String)],
) -> Result<Held> {
    let dir_owned = dir.to_path_buf();
    let hostname = hostname.to_string();
    let sysctls = sysctls.to_vec();
    std::thread::spawn(move || -> Result<Held> {
        let dir = dir_owned;
        let mut flags = 0;
        if wanted.net {
            flags |= libc::CLONE_NEWNET;
        }
        if wanted.ipc {
            flags |= libc::CLONE_NEWIPC;
        }
        if wanted.uts {
            flags |= libc::CLONE_NEWUTS;
        }
        let mut held = Held::default();
        if flags == 0 {
            return Ok(held);
        }
        // SAFETY: unshare with namespace flags changes only this thread, which ends below.
        if unsafe { libc::unshare(flags) } != 0 {
            return Err(io(
                "cannot make the pod's namespaces".into(),
                std::io::Error::last_os_error(),
            ));
        }
        set_up_inside(wanted, &hostname, &sysctls)?;
        for (want, kind, slot) in [
            (wanted.net, "net", &mut held.net),
            (wanted.ipc, "ipc", &mut held.ipc),
            (wanted.uts, "uts", &mut held.uts),
        ] {
            if want {
                let target = dir.join(kind);
                bind_ns(&format!("/proc/thread-self/ns/{kind}"), &target)?;
                *slot = Some(target);
            }
        }
        Ok(held)
    })
    .join()
    .unwrap_or_else(|_| {
        Err(Error::new(
            ErrorKind::Internal,
            "cannot make the pod's namespaces",
            "the thread that made them failed",
            "report this bug",
        ))
    })
}

/// In the pod's new namespaces: its hostname, loopback and kernel settings.
fn set_up_inside(wanted: Wanted, hostname: &str, sysctls: &[(String, String)]) -> Result<()> {
    if wanted.uts && !hostname.is_empty() {
        rustix::system::sethostname(hostname.as_bytes())
            .map_err(|e| io(format!("cannot set the pod hostname {hostname}"), e.into()))?;
    }
    if wanted.net {
        loopback_up().map_err(|e| io("cannot bring up the pod's loopback".into(), e))?;
    }
    for (name, value) in sysctls {
        let Some(path) = sysctl_path(name, wanted) else {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("cannot set the kernel setting {name}"),
                "it does not belong to a namespace of the pod",
                "set only namespaced settings (net.*, kernel.shm*, …)",
            ));
        };
        std::fs::write(&path, value).map_err(|e| io(format!("cannot set {name} to {value}"), e))?;
    }
    Ok(())
}

/// What `podbag __podns` sets up in the pod's namespaces.
#[derive(Debug, Serialize, Deserialize)]
pub struct PodNsRequest {
    pub wanted: Wanted,
    pub hostname: String,
    pub sysctls: Vec<(String, String)>,
}

/// The helper's first line: its user namespace exists and waits for its ID maps.
const USERNS_MADE: &str = "userns";
/// The helper's second line: the pod's namespaces are set up.
const READY: &str = "ready";

/// Make the pod's user namespace and its network, IPC and UTS namespaces with
/// `podbag __podns`: it makes the user namespace, this process maps its IDs, then it makes
/// the others inside. Their files are bound in `dir` while the helper waits.
fn hold_in_helper(
    dir: &Path,
    wanted: Wanted,
    hostname: &str,
    sysctls: &[(String, String)],
    maps: &IdMaps,
) -> Result<Held> {
    use std::io::{BufRead, Write};
    if !(wanted.net && wanted.ipc && wanted.uts) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "cannot make the pod's user namespace",
            "a pod with its own user namespace needs its own network, IPC and UTS namespaces",
            "leave hostNetwork and hostIPC out",
        ));
    }
    let request = serde_json::to_string(&PodNsRequest {
        wanted,
        hostname: hostname.to_string(),
        sysctls: sysctls.to_vec(),
    })
    .map_err(|e| {
        Error::new(
            ErrorKind::Internal,
            "cannot make the pod's namespaces",
            e.to_string(),
            "report this bug",
        )
    })?;
    let exe =
        std::env::current_exe().map_err(|e| io("cannot find the podbag program".into(), e))?;
    let mut child = std::process::Command::new(exe)
        .args(["__podns", &request])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| io("cannot start the pod's namespace helper".into(), e))?;
    let pid = child.id();
    let mut stdin = child.stdin.take();
    let mut stdout = std::io::BufReader::new(child.stdout.take().expect("piped"));
    let mut expect = |wanted: &str| -> Result<()> {
        let mut line = String::new();
        let _ = stdout.read_line(&mut line);
        let line = line.trim();
        if line == wanted {
            return Ok(());
        }
        Err(serde_json::from_str::<Error>(line).unwrap_or_else(|_| {
            Error::new(
                ErrorKind::Runtime,
                "cannot make the pod's namespaces",
                "the pod's namespace helper ended early",
                "check that `podbag cri serve` runs as root",
            )
        }))
    };
    let mut held = Held::default();
    let made = expect(USERNS_MADE)
        .and_then(|()| crate::idmap::write_maps(pid, maps))
        .and_then(|()| {
            let go = stdin.as_mut().expect("piped").write_all(b"go\n");
            go.map_err(|e| io("cannot talk to the pod's namespace helper".into(), e))
        })
        .and_then(|()| expect(READY))
        .and_then(|()| {
            for (kind, slot) in [
                ("user", &mut held.user),
                ("net", &mut held.net),
                ("ipc", &mut held.ipc),
                ("uts", &mut held.uts),
            ] {
                let target = dir.join(kind);
                bind_ns(&format!("/proc/{pid}/ns/{kind}"), &target)?;
                *slot = Some(target);
            }
            Ok(())
        });
    if made.is_err() {
        let _ = child.kill();
    }
    // Its input ends: the helper leaves.
    drop(stdin);
    let _ = child.wait();
    made.map(|()| held)
}

/// `podbag __podns '<request>'`: make a user namespace, wait for its ID maps, make the
/// pod's network, IPC and UTS namespaces in it and set them up, then wait until the input
/// ends (`podbag cri serve` binds the namespace files meanwhile). One line each way;
/// errors are written as one line of JSON.
pub fn podns_main(request: &str) -> i32 {
    use std::io::{BufRead, Write};
    let say = |line: &str| {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}").and_then(|()| out.flush());
    };
    let fail = |e: Error| {
        say(&serde_json::to_string(&e).unwrap_or_default());
        1
    };
    let request: PodNsRequest = match serde_json::from_str(request) {
        Ok(r) => r,
        Err(e) => {
            return fail(Error::new(
                ErrorKind::Internal,
                "cannot make the pod's namespaces",
                e.to_string(),
                "report this bug",
            ));
        }
    };
    // SAFETY: prctl and unshare have no memory arguments; this process is single-threaded.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) };
    if unsafe { libc::unshare(libc::CLONE_NEWUSER) } != 0 {
        return fail(io(
            "cannot make the pod's user namespace".into(),
            std::io::Error::last_os_error(),
        ));
    }
    say(USERNS_MADE);
    let mut line = String::new();
    let stdin = std::io::stdin();
    if !matches!(stdin.lock().read_line(&mut line), Ok(n) if n > 0) {
        return 1;
    }
    // SAFETY: as above.
    if unsafe { libc::unshare(libc::CLONE_NEWNET | libc::CLONE_NEWIPC | libc::CLONE_NEWUTS) } != 0 {
        return fail(io(
            "cannot make the pod's namespaces".into(),
            std::io::Error::last_os_error(),
        ));
    }
    if let Err(e) = set_up_inside(request.wanted, &request.hostname, &request.sysctls) {
        return fail(e);
    }
    say(READY);
    let _ = std::io::copy(&mut stdin.lock(), &mut std::io::sink());
    0
}

/// Whether this kernel runs pods with user namespaces: idmapped overlay layers given as
/// descriptors need Linux 6.15.
pub fn userns_supported(release: &str) -> bool {
    crate::envcheck::parse_kernel(release) >= Some((6, 15))
}

/// Bind a namespace file onto `target` (an empty file made for it).
pub fn bind_ns(source: &str, target: &Path) -> Result<()> {
    std::fs::File::create(target)
        .map_err(|e| io(format!("cannot create {}", target.display()), e))?;
    rustix::mount::mount_bind(source, target).map_err(|e| {
        io(
            format!("cannot keep the namespace at {}", target.display()),
            e.into(),
        )
    })
}

fn mount_shm(target: &Path, label: Option<&str>) -> Result<()> {
    use rustix::mount::MountFlags;
    std::fs::create_dir_all(target)
        .map_err(|e| io(format!("cannot create {}", target.display()), e))?;
    let data = crate::lsm::with_context("mode=1777,size=65536k", label);
    let data = std::ffi::CString::new(data).map_err(|_| {
        Error::new(
            ErrorKind::InvalidInput,
            "cannot mount the pod's /dev/shm",
            "the SELinux label contains a NUL byte",
            "check seLinuxOptions",
        )
    })?;
    rustix::mount::mount(
        "shm",
        target,
        "tmpfs",
        MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
        Some(data.as_c_str()),
    )
    .map_err(|e| {
        io(
            format!("cannot mount the pod's /dev/shm at {}", target.display()),
            e.into(),
        )
    })
}

/// Let go of everything a pod holds in `dir`, and the folder. What is gone already is
/// skipped.
pub fn release(dir: &Path) {
    for name in ["net", "ipc", "uts", "pid", "shm", "user"] {
        let path = dir.join(name);
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        let _ = rustix::mount::unmount(&path, rustix::mount::UnmountFlags::DETACH);
        let _ = std::fs::remove_file(&path).or_else(|_| std::fs::remove_dir(&path));
    }
    let _ = std::fs::remove_dir(dir);
}

/// Release only the network namespace (a stopped pod has no network).
pub fn release_net(dir: &Path) {
    let path = dir.join("net");
    if std::fs::symlink_metadata(&path).is_ok() {
        let _ = rustix::mount::unmount(&path, rustix::mount::UnmountFlags::DETACH);
        let _ = std::fs::remove_file(&path);
    }
}

fn loopback_up() -> std::io::Result<()> {
    let mut s = crate::netlink::Socket::route()?;
    if let Some(lo) = s.link_index("lo")? {
        s.request(crate::netlink::route::set_up(lo))?;
    }
    Ok(())
}

fn io(what: String, e: std::io::Error) -> Error {
    Error::io(what, &e, "check that `podbag cri serve` runs as root")
}

/// Start the init that holds a pod's PID namespace, and keep the namespace at `dir/pid`.
/// With the pod's user namespace `userns`, the PID namespace belongs to it. Returns its PID.
pub fn hold_pid(dir: &Path, userns: Option<&Path>) -> Result<u32> {
    use std::io::Read;
    let exe =
        std::env::current_exe().map_err(|e| io("cannot find the podbag program".into(), e))?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("__pause")
        .args(userns)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = cmd
        .spawn()
        .map_err(|e| io("cannot start the pod's PID namespace".into(), e))?;
    let mut out = String::new();
    let _ = child.stdout.take().map(|mut s| s.read_to_string(&mut out));
    let _ = child.wait();
    let pid: u32 = out.trim().parse().map_err(|_| {
        Error::new(
            ErrorKind::Runtime,
            "cannot start the pod's PID namespace",
            "its init did not report its PID",
            "report this bug",
        )
    })?;
    if let Err(e) = bind_ns(&format!("/proc/{pid}/ns/pid"), &dir.join("pid")) {
        stop_pid(pid);
        return Err(e);
    }
    Ok(pid)
}

/// Join the pod's user namespace `userns` as its root (the pod's IDs, not host root's),
/// non-dumpable. This process was executed in the host's user namespace and stays so
/// owned: with both, the pod's root may not attach to it with ptrace or open its /proc
/// files, though it can see it (`__pause` is PID 1 of a shared PID namespace).
fn become_pod_root(userns: &std::fs::File) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    crate::linux::make_undumpable()?;
    // SAFETY: plain system calls; the caller is single-threaded.
    let ok = unsafe {
        libc::setns(userns.as_raw_fd(), libc::CLONE_NEWUSER) == 0
            && libc::setresgid(0, 0, 0) == 0
            && libc::setgroups(0, std::ptr::null()) == 0
            && libc::setresuid(0, 0, 0) == 0
    };
    if !ok {
        return Err(std::io::Error::last_os_error());
    }
    // A change of user may make it dumpable again (fs.suid_dumpable).
    crate::linux::make_undumpable()
}

/// End a pod's init (only when that PID is still a podbag init).
pub fn stop_pid(pid: u32) {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    if cmdline.split(|&b| b == 0).any(|a| a == b"__pause") {
        // SAFETY: kill has no memory arguments.
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
    }
}

/// `podbag __pause [USERNS]`: make a new PID namespace for this process's children, fork
/// its init, print the init's PID, and leave. The init reaps what ends below it and waits
/// for SIGKILL. With the pod's user namespace file, the PID namespace belongs to it and the
/// init is the pod's root (see `become_pod_root`).
pub fn pause_main(userns: Option<&str>) -> i32 {
    if let Some(path) = userns {
        let joined = std::fs::File::open(path).and_then(|file| become_pod_root(&file));
        if joined.is_err() {
            return 1;
        }
    }
    // SAFETY: unshare has no memory arguments; this process is single-threaded.
    if unsafe { libc::unshare(libc::CLONE_NEWPID) } != 0 {
        return 1;
    }
    // SAFETY: fork in a single-threaded process.
    match unsafe { libc::fork() } {
        0 => {
            extern "C" fn nothing(_: libc::c_int) {}
            // SAFETY: setsid, dup2 and signal handlers on our own process.
            unsafe {
                libc::setsid();
                let null = libc::open(c"/dev/null".as_ptr(), libc::O_RDWR);
                if null >= 0 {
                    for fd in 0..3 {
                        libc::dup2(null, fd);
                    }
                }
                libc::signal(libc::SIGCHLD, nothing as *const () as libc::sighandler_t);
            }
            loop {
                // SAFETY: reaping our children; pause until the next signal.
                unsafe {
                    while libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) > 0 {}
                    libc::pause();
                }
            }
        }
        pid if pid > 0 => {
            println!("{pid}");
            0
        }
        _ => 1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fork a process that runs `body` with the user namespace descriptor `userns`.
    fn fork_running(body: fn(i32) -> !, userns: i32) -> libc::pid_t {
        // SAFETY: the child runs only system calls, then ends with _exit or exec.
        match unsafe { libc::fork() } {
            0 => body(userns),
            pid => pid,
        }
    }

    /// Whether root of the pod's user namespace (all its capabilities, CAP_SYS_PTRACE
    /// included) can attach to `pid` with ptrace.
    fn pod_root_attaches(userns: i32, pid: libc::pid_t) -> bool {
        // SAFETY: the child runs only system calls and ends with _exit.
        let attacker = unsafe { libc::fork() };
        if attacker == 0 {
            // SAFETY: plain system calls in the forked child.
            unsafe {
                if libc::setns(userns, libc::CLONE_NEWUSER) != 0
                    || libc::setresgid(0, 0, 0) != 0
                    || libc::setresuid(0, 0, 0) != 0
                {
                    libc::_exit(2);
                }
                let seized = libc::ptrace(libc::PTRACE_SEIZE, pid, 0, 0);
                libc::_exit(if seized == 0 { 0 } else { 1 });
            }
        }
        let mut status = 0;
        // SAFETY: waiting for our own child.
        unsafe { libc::waitpid(attacker, &mut status, 0) };
        assert!(libc::WIFEXITED(status), "the attacker ended with {status}");
        assert_ne!(
            libc::WEXITSTATUS(status),
            2,
            "the attacker could not become pod root"
        );
        libc::WEXITSTATUS(status) == 0
    }

    /// Wait until `pid` is in the user namespace `userns` and runs `comm`.
    fn wait_for(pid: libc::pid_t, userns: &std::fs::File, comm: &str) {
        use std::os::unix::fs::MetadataExt;
        let ns = userns.metadata().unwrap().ino();
        for _ in 0..200 {
            let joined =
                std::fs::metadata(format!("/proc/{pid}/ns/user")).is_ok_and(|m| m.ino() == ns);
            let named = std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .is_ok_and(|c| c.trim() == comm);
            if joined && named {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("process {pid} did not get ready");
    }

    fn end(pid: libc::pid_t) {
        // SAFETY: killing and reaping our own child.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
            libc::waitpid(pid, std::ptr::null_mut(), 0);
        }
    }

    /// A process of podbag in the pod's user namespace (`__pause`, a container's starter
    /// before it executes the command, an exec helper's child) must be out of reach of the
    /// pod's root: attaching to it would give the pod host root's files and namespaces.
    #[test]
    #[ignore = "needs root: dev/vm.sh test-root"]
    fn the_pod_root_cannot_trace_podbag_in_its_user_namespace_as_root() {
        use std::os::fd::AsRawFd;
        let range = crate::idmap::IdRange {
            container: 0,
            host: 2_621_440,
            length: 65_536,
        };
        let userns = crate::idmap::test_user_ns(&IdMaps {
            uids: vec![range],
            gids: vec![range],
        });
        let fd = userns.as_raw_fd();
        // What `__pause` was: joined before exec, so the exec made it the pod's.
        fn joined_then_executed(userns: i32) -> ! {
            // SAFETY: system calls and exec in the forked child.
            unsafe {
                libc::setns(userns, libc::CLONE_NEWUSER);
                let argv = [c"sleep".as_ptr(), c"30".as_ptr(), std::ptr::null()];
                libc::execv(c"/bin/sleep".as_ptr(), argv.as_ptr());
                libc::_exit(3)
            }
        }
        // `__pause` now: executed outside, then it becomes the pod's root.
        fn pause(userns: i32) -> ! {
            // SAFETY: the descriptor stays open; the forked child only makes system calls.
            let file = std::mem::ManuallyDrop::new(unsafe {
                <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(userns)
            });
            if become_pod_root(&file).is_err() {
                // SAFETY: as above.
                unsafe { libc::_exit(4) }
            }
            let _ = rustix::thread::set_name(c"pause");
            loop {
                // SAFETY: as above.
                unsafe { libc::pause() };
            }
        }
        // A starter or an exec helper between its join and the container's command.
        fn starter(userns: i32) -> ! {
            // SAFETY: as above.
            unsafe {
                if crate::linux::make_undumpable().is_err()
                    || libc::setns(userns, libc::CLONE_NEWUSER) != 0
                {
                    libc::_exit(4);
                }
            }
            let _ = rustix::thread::set_name(c"starter");
            loop {
                // SAFETY: as above.
                unsafe { libc::pause() };
            }
        }
        let old = fork_running(joined_then_executed, fd);
        wait_for(old, &userns, "sleep");
        let control = pod_root_attaches(fd, old);
        end(old);
        assert!(
            control,
            "the old __pause could be traced: the test can see an attach"
        );
        for (body, name) in [(pause as fn(i32) -> !, "pause"), (starter, "starter")] {
            let pid = fork_running(body, fd);
            wait_for(pid, &userns, name);
            let attached = pod_root_attaches(fd, pid);
            end(pid);
            assert!(!attached, "the pod's root attached to the {name}");
        }
    }

    #[test]
    fn user_namespaces_need_linux_6_15() {
        assert!(!userns_supported("6.14.0-1-generic"));
        assert!(userns_supported("6.15.2"));
        assert!(userns_supported("7.0.0-43-generic"));
        assert!(!userns_supported("garbage"));
    }

    #[test]
    fn only_settings_of_the_pods_own_namespaces_are_set() {
        let all = Wanted {
            net: true,
            ipc: true,
            uts: true,
        };
        let host_net = Wanted { net: false, ..all };
        assert_eq!(
            sysctl_path("net.ipv4.ip_unprivileged_port_start", all).as_deref(),
            Some("/proc/sys/net/ipv4/ip_unprivileged_port_start")
        );
        assert_eq!(sysctl_path("net.ipv4.ip_forward", host_net), None);
        assert_eq!(
            sysctl_path("kernel/shm_rmid_forced", host_net).as_deref(),
            Some("/proc/sys/kernel/shm_rmid_forced")
        );
        assert_eq!(
            sysctl_path("fs.mqueue.msg_max", all).as_deref(),
            Some("/proc/sys/fs/mqueue/msg_max")
        );
        assert_eq!(sysctl_path("kernel.panic", all), None);
        assert_eq!(sysctl_path("net/../../etc", all), None);
        assert_eq!(sysctl_path("net..x", all), None);
    }
}
