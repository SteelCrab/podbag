//! Run a container with an OCI runtime: the bundle in the container's folder, then
//! `create` and `start`. The runtime's `create` leaves the container's init behind; it is
//! re-parented to the nearest subreaper (the keeper, or the shim that serves the container
//! itself) and watched like podbag's own containers. No runtime process stays.

use std::collections::BTreeMap;
use std::io::Read;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::cli::Cli;
use crate::paths::Dirs;
use crate::spec::{ContainerSpec, OciRuntime, Rootfs};
use crate::{Error, ErrorKind, Result};

/// The container's bundle: `config.json`, `init.pid` and the runtime's log.
pub fn bundle_dir(dirs: &Dirs, id: &str) -> PathBuf {
    dirs.container_dir(id).join("oci")
}

const LOG: &str = "runtime.log";

fn cli<'a>(dirs: &Dirs, id: &str, rt: &'a OciRuntime) -> Cli<'a> {
    Cli::new(rt, bundle_dir(dirs, id).join(LOG))
}

/// A container the runtime started.
pub struct Started {
    /// Its init, in this process's PID namespace.
    pub pid: u32,
    /// Its cgroup directory (under /sys/fs/cgroup), as the runtime made it.
    pub cgroup: Option<String>,
    /// With a terminal: its controlling side and the container side.
    pub terminal: Option<(OwnedFd, OwnedFd)>,
}

fn io_error(what: &str, e: std::io::Error) -> Error {
    Error::io(what, &e, "check the podbag data directory")
}

/// Make this process the subreaper of what it starts: an OCI runtime's `create` (and
/// `exec --detach`) leaves the container's process behind, and it comes here.
pub(crate) fn become_subreaper() -> Result<()> {
    // SAFETY: prctl with integer arguments has no memory preconditions.
    if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
        return Err(io_error(
            "cannot wait for the OCI runtime's container",
            std::io::Error::last_os_error(),
        ));
    }
    Ok(())
}

/// Start `spec` with the runtime `rt`. `stdio`: the container's stdin, stdout and stderr
/// (-1 each with a terminal). `parent`: who reaps the container's init.
pub fn start(
    dirs: &Dirs,
    spec: &ContainerSpec,
    rt: &OciRuntime,
    stdio: [RawFd; 3],
    parent: crate::linux::Parent,
) -> Result<Started> {
    if matches!(parent, crate::linux::Parent::Caller) {
        become_subreaper()?;
    }
    let id = spec.id.as_str();
    let bundle = bundle_dir(dirs, id);
    std::fs::create_dir_all(&bundle)
        .map_err(|e| io_error("cannot make the container's bundle", e))?;
    let cli = cli(dirs, id, rt);
    // A record of an earlier start.
    cli.delete(id)?;
    let root = mount_root(&spec.rootfs, spec.security.mount_label.as_deref())?;
    let started = start_on(dirs, spec, rt, &cli, &bundle, &root, stdio);
    if started.is_err() {
        release(dirs, spec);
    }
    started
}

fn start_on(
    dirs: &Dirs,
    spec: &ContainerSpec,
    rt: &OciRuntime,
    cli: &Cli<'_>,
    bundle: &Path,
    root: &str,
    stdio: [RawFd; 3],
) -> Result<Started> {
    let id = spec.id.as_str();
    let creds = crate::credentials::resolve_user(
        spec.user.as_deref(),
        &read_in_root(root, "etc/passwd"),
        &read_in_root(root, "etc/group"),
    )?;
    // As containerd: a Bidirectional mount needs a shared host mount, or the runtime would
    // make it cut off from the host.
    for m in &spec.mounts {
        if let crate::volume::MountSource::Bind {
            path,
            propagation: crate::volume::Propagation::Bidirectional,
            ..
        } = &m.source
        {
            crate::linux::require_shared(path, &m.target)?;
        }
    }
    let images = mount_images(&images_dir(dirs, id), spec)?;
    let config =
        super::config::bundle_config(spec, rt, root, &creds, swap_accounting(spec), &images)?;
    write_private(&bundle.join("config.json"), &config.to_string())?;
    let pid_file = bundle.join("init.pid");
    let _ = std::fs::remove_file(&pid_file);
    let terminal = if spec.tty {
        let (socket, listener) = console_socket(dirs)?;
        let created = cli.create(
            id,
            bundle,
            &pid_file,
            Some(&socket),
            [Stdio::null(), Stdio::null(), Stdio::null()],
        );
        let _ = std::fs::remove_file(&socket);
        created?;
        // The runtime sent the terminal during `create`: it waits in the socket.
        Some(receive_terminal(&listener)?)
    } else {
        cli.create(id, bundle, &pid_file, None, stdio.map(stdio_of))?;
        None
    };
    let pid = read_pid(rt, &pid_file)?;
    // On a failure, its init (waiting for `start`) ends with the record (`release`).
    cli.start(id)?;
    Ok(Started {
        pid,
        cgroup: cgroup_of(pid),
        terminal,
    })
}

/// The PID the runtime wrote to `pid_file`.
fn read_pid(rt: &OciRuntime, pid_file: &Path) -> Result<u32> {
    let mut text = String::new();
    std::fs::File::open(pid_file)
        .and_then(|mut f| f.read_to_string(&mut text))
        .map_err(|e| io_error("cannot read the container's PID from the OCI runtime", e))?;
    text.trim().parse().map_err(|_| {
        Error::new(
            ErrorKind::Runtime,
            format!("the OCI runtime {} gave no process ID", rt.handler),
            format!("{} holds {text:?}", pid_file.display()),
            "check the runtime handler in the file given to --runtime-handlers",
        )
    })
}

/// A console socket for the runtime to send a terminal on: its path and its listener.
fn console_socket(dirs: &Dirs) -> Result<(PathBuf, UnixListener)> {
    let dir = dirs.runtime.join("oci");
    std::fs::create_dir_all(&dir)
        .map_err(|e| io_error("cannot make the console socket's folder", e))?;
    // Short: a socket path holds at most 108 bytes.
    let socket = dir.join(format!("console-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket)
        .map_err(|e| io_error("cannot listen for the container's terminal", e))?;
    Ok((socket, listener))
}

/// Where the image mounts of container `id` are made on the host, one entry each.
fn images_dir(dirs: &Dirs, id: &str) -> PathBuf {
    bundle_dir(dirs, id).join("images")
}

/// Mount the image mounts of `spec` on the host in `dir`, read-only and noexec (with the
/// container's SELinux file label on a composefs overlay, as podbag's own containers get
/// it); the host folder of each, by target, for the bundle's binds.
fn mount_images(dir: &Path, spec: &ContainerSpec) -> Result<BTreeMap<String, String>> {
    unmount_images(dir);
    let images = spec
        .mounts
        .iter()
        .filter(|m| matches!(m.source, crate::volume::MountSource::Image { .. }));
    let mut out = BTreeMap::new();
    for (i, m) in images.enumerate() {
        std::fs::create_dir_all(dir)
            .map_err(|e| io_error("cannot make the folder of the image mounts", e))?;
        let name = i.to_string();
        crate::linux::image_on_host(dir, &name, &m.source, spec.security.mount_label.as_deref())
            .map_err(|e| {
                Error::new(
                    ErrorKind::Runtime,
                    format!(
                        "cannot mount the image volume at {} for the OCI runtime",
                        m.target
                    ),
                    e.to_string(),
                    "check that the image is still pulled",
                )
            })?;
        out.insert(m.target.clone(), dir.join(&name).display().to_string());
    }
    Ok(out)
}

/// Unmount what `mount_images` made in `dir` (nothing there is fine).
fn unmount_images(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        loop {
            match rustix::mount::unmount(&path, rustix::mount::UnmountFlags::DETACH) {
                Ok(()) => continue,
                Err(rustix::io::Errno::INVAL) | Err(rustix::io::Errno::NOENT) => break,
                Err(e) => {
                    eprintln!("podbag: cannot unmount {}: {e}", path.display());
                    break;
                }
            }
        }
    }
}

/// The root directory: the image overlay mounted at `merged` on the host, or a plain one.
/// The overlay gets the SELinux file `label`, as podbag's own containers' roots do. It is
/// private: with `rootfsPropagation` `rshared`, the runtime's mounts on it must not reach
/// the host.
fn mount_root(rootfs: &Rootfs, label: Option<&str>) -> Result<String> {
    match rootfs {
        Rootfs::Dir { path } => Ok(path.clone()),
        Rootfs::Overlay {
            lower,
            upper,
            work,
            merged,
            data,
        } => {
            std::fs::create_dir_all(merged)
                .map_err(|e| io_error("cannot make the container's root folder", e))?;
            let options = crate::linux::overlay_options(lower, data.as_deref(), upper, work, false);
            let options = crate::lsm::with_context(&options, label);
            let options = std::ffi::CString::new(options).map_err(|_| {
                Error::new(
                    ErrorKind::InvalidInput,
                    "cannot set up the container root filesystem",
                    "an overlay path contains a NUL byte",
                    "use another data directory",
                )
            })?;
            rustix::mount::mount(
                "overlay",
                merged.as_str(),
                "overlay",
                rustix::mount::MountFlags::empty(),
                Some(options.as_c_str()),
            )
            .map_err(|e| io_error("cannot mount the image overlay", e.into()))?;
            if let Err(e) = rustix::mount::mount_change(
                merged.as_str(),
                rustix::mount::MountPropagationFlags::PRIVATE,
            ) {
                let _ =
                    rustix::mount::unmount(merged.as_str(), rustix::mount::UnmountFlags::DETACH);
                return Err(io_error("cannot make the image overlay private", e.into()));
            }
            Ok(merged.clone())
        }
    }
}

/// A file of the container's root, resolved inside it; "" when it is missing.
fn read_in_root(root: &str, path: &str) -> String {
    use rustix::fs::{Mode, OFlags, ResolveFlags};
    let read = || -> std::io::Result<String> {
        let dir = rustix::fs::open(
            root,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let fd = rustix::fs::openat2(
            &dir,
            path,
            OFlags::RDONLY | OFlags::CLOEXEC,
            Mode::empty(),
            ResolveFlags::IN_ROOT,
        )?;
        let mut text = String::new();
        std::fs::File::from(fd).read_to_string(&mut text)?;
        Ok(text)
    };
    read().unwrap_or_default()
}

/// Whether the kernel has swap accounting, where the runtime makes the container's
/// cgroup: `memory.swap.max` in the directory above it.
fn swap_accounting(spec: &ContainerSpec) -> bool {
    match &spec.cgroup {
        crate::cgroup::Placement::Exact { path } => Path::new(path)
            .parent()
            .is_some_and(|p| p.join("memory.swap.max").exists()),
        _ => true,
    }
}

fn write_private(path: &Path, text: &str) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
        .map_err(|e| io_error(&format!("cannot write {}", path.display()), e))
}

/// A copy of descriptor `fd` for the runtime; -1: nothing.
fn stdio_of(fd: RawFd) -> Stdio {
    if fd < 0 {
        return Stdio::null();
    }
    // SAFETY: the caller's descriptor stays open during the call; we only copy it.
    match unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned() {
        Ok(owned) => Stdio::from(owned),
        Err(_) => Stdio::null(),
    }
}

/// The terminal's controlling side from the console socket, and the container side
/// opened through it.
fn receive_terminal(listener: &UnixListener) -> Result<(OwnedFd, OwnedFd)> {
    let fail = |e: std::io::Error| {
        Error::io(
            "cannot set up the container terminal",
            &e,
            "check that the OCI runtime supports --console-socket",
        )
    };
    listener.set_nonblocking(true).map_err(fail)?;
    let (conn, _) = listener.accept().map_err(fail)?;
    conn.set_nonblocking(false).map_err(fail)?;
    let master = crate::linux::pty::recv_fd(conn.as_raw_fd()).map_err(fail)?;
    let slave = crate::linux::pty::peer(&master).map_err(fail)?;
    Ok((master, slave))
}

/// `/sys/fs/cgroup` and the cgroup v2 path of process `pid`.
fn cgroup_of(pid: u32) -> Option<String> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    text.lines()
        .find_map(|l| l.strip_prefix("0::"))
        .map(|path| format!("/sys/fs/cgroup{}", path.trim_end_matches('/')))
}

/// After the container's end, or before its removal: the runtime forgets it, and its
/// root is unmounted (not mounted is fine). Never fails; problems go to stderr.
pub fn release(dirs: &Dirs, spec: &ContainerSpec) {
    let Some(rt) = &spec.oci else {
        return;
    };
    if let Err(e) = cli(dirs, &spec.id, rt).delete(&spec.id) {
        eprintln!("podbag: {e}");
    }
    unmount_images(&images_dir(dirs, &spec.id));
    if let Rootfs::Overlay { merged, .. } = &spec.rootfs {
        match rustix::mount::unmount(merged.as_str(), rustix::mount::UnmountFlags::DETACH) {
            Ok(()) | Err(rustix::io::Errno::INVAL) | Err(rustix::io::Errno::NOENT) => {}
            Err(e) => eprintln!(
                "podbag: cannot unmount the root of container {}: {e}",
                crate::id::short_id(&spec.id)
            ),
        }
    }
}

/// Send `signal` to the container through its runtime.
pub fn kill(dirs: &Dirs, spec: &ContainerSpec, signal: i32) -> Result<()> {
    let Some(rt) = &spec.oci else {
        return Err(Error::new(
            ErrorKind::Internal,
            "cannot signal the container through an OCI runtime",
            "it has none",
            "report this bug",
        ));
    };
    cli(dirs, &spec.id, rt).kill(&spec.id, signal)
}

/// A command the runtime started in a container.
pub struct Exec {
    /// The command, in this process's PID namespace; this process reaps it.
    pub pid: u32,
    /// The terminal's controlling side, with a terminal.
    pub master: Option<OwnedFd>,
}

/// Run `command` in the running container `spec` through its runtime (`exec --detach`).
/// The command is re-parented to this process (a subreaper from now on), which waits for
/// it. Its stdio is this process's: stdin only with `options.interactive`.
pub fn exec(
    dirs: &Dirs,
    spec: &ContainerSpec,
    rt: &OciRuntime,
    command: &[String],
    options: &crate::containers::ExecOptions,
) -> Result<Exec> {
    become_subreaper()?;
    let id = spec.id.as_str();
    let bundle = bundle_dir(dirs, id);
    let config: serde_json::Value = std::fs::read(bundle.join("config.json"))
        .map_err(|e| io_error("cannot read the container's bundle", e))
        .and_then(|bytes| {
            serde_json::from_slice(&bytes).map_err(|e| {
                Error::new(
                    ErrorKind::Internal,
                    "cannot read the container's bundle",
                    e.to_string(),
                    "start the container again",
                )
            })
        })?;
    let process = super::config::exec_process(&config, command, options)?;
    let me = std::process::id();
    let process_file = bundle.join(format!("exec-{me}.json"));
    let pid_file = bundle.join(format!("exec-{me}.pid"));
    write_private(&process_file, &process.to_string())?;
    let cli = cli(dirs, id, rt);
    let ran = if options.tty {
        console_socket(dirs).and_then(|(socket, listener)| {
            let done = cli.exec(
                id,
                &process_file,
                &pid_file,
                Some(&socket),
                [Stdio::null(), Stdio::null(), Stdio::null()],
            );
            let _ = std::fs::remove_file(&socket);
            done?;
            let (master, _) = receive_terminal(&listener)?;
            match options.size {
                Some((rows, cols)) => crate::linux::pty::set_size(master.as_raw_fd(), rows, cols),
                None => crate::linux::pty::copy_size(0, master.as_raw_fd()),
            }
            Ok(Some(master))
        })
    } else {
        let stdin = if options.interactive {
            stdio_of(0)
        } else {
            Stdio::null()
        };
        cli.exec(
            id,
            &process_file,
            &pid_file,
            None,
            [stdin, stdio_of(1), stdio_of(2)],
        )
        .map(|()| None)
    };
    let pid = ran.and_then(|master| Ok((read_pid(rt, &pid_file)?, master)));
    let _ = std::fs::remove_file(&process_file);
    let _ = std::fs::remove_file(&pid_file);
    let (pid, master) = pid?;
    Ok(Exec { pid, master })
}

/// Write the cgroup `files` of the running container `spec` through its runtime, so that
/// the runtime's record (and a systemd unit) stays right.
pub fn update(
    dirs: &Dirs,
    spec: &ContainerSpec,
    rt: &OciRuntime,
    files: &std::collections::BTreeMap<String, String>,
) -> Result<()> {
    let bundle = bundle_dir(dirs, &spec.id);
    let file = bundle.join("update.json");
    let resources = serde_json::json!({
        "unified": super::config::unified(files, swap_accounting(spec)),
    });
    write_private(&file, &resources.to_string())?;
    let done = cli(dirs, &spec.id, rt).update(&spec.id, &file);
    let _ = std::fs::remove_file(&file);
    done
}
