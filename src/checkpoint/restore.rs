//! A container restored from a checkpoint archive: the checks when it is created (its
//! namespaces and mounts must fit the archive), and on Linux the CRIU restore that takes
//! the place of its command on the first start.

use super::archive::{Kind, Namespaces, PodbagDump};
use crate::spec::{ContainerSpec, Namespace};
use crate::volume::MountSource;
use crate::{Error, ErrorKind, Result};
use std::path::{Path, PathBuf};

/// Device nodes every container gets from the host: an archive may name these as mount
/// sources (masked kernel files are binds of `/dev/null`).
pub const FIXED_DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/full",
    "/dev/random",
    "/dev/urandom",
    "/dev/tty",
];

/// The files the start writes and binds (`/etc/hostname`, `/etc/hosts`,
/// `/etc/resolv.conf`) unless a mount covers them.
pub const START_FILES: &[&str] = &["hostname", "hosts", "resolv.conf"];

/// The archive named as a container's image: an absolute path to a regular file.
pub fn archive_path(image: &str) -> Option<PathBuf> {
    let path = Path::new(image);
    (path.is_absolute() && path.is_file()).then(|| path.to_path_buf())
}

/// Why a container of the OCI runtime handler `handler` gets no restore: runc and crun
/// have a checkpoint and restore of their own, which podbag does not drive.
pub fn oci_refused(handler: &str) -> Error {
    Error::new(
        ErrorKind::Unsupported,
        "cannot restore a checkpoint into this pod",
        format!(
            "the pod runs with the runtime handler {handler:?}, an OCI runtime: podbag \
             restores only into pods of its own runtime handler"
        ),
        "restore into a pod of podbag's own runtime handler (no runtimeClassName)",
    )
}

/// Refuse what a restore cannot give the new container: an OCI runtime's processes, the
/// pod's user namespace, and mounts that propagate (CRIU binds each external mount as a
/// private copy).
pub fn check_target(spec: &ContainerSpec) -> Result<()> {
    if let Some(rt) = &spec.oci {
        return Err(oci_refused(&rt.handler));
    }
    let refuse = |why: String, next: &str| {
        Err(Error::new(
            ErrorKind::Unsupported,
            "cannot restore a checkpoint into this pod",
            why,
            next,
        ))
    };
    if spec.namespaces.user.is_some() {
        return refuse(
            "the pod has a user namespace of its own (hostUsers: false): CRIU would make the \
             restored processes a new one, and bind the pod's idmapped mounts without their \
             ID mapping"
                .to_string(),
            "restore into a pod with hostUsers: true",
        );
    }
    for m in &spec.mounts {
        if let MountSource::Bind { propagation, .. } = &m.source
            && !propagation.is_private()
        {
            return refuse(
                format!(
                    "the mount at {} has propagation: a restored mount is a private copy",
                    m.target
                ),
                "leave mountPropagation out of the restored container",
            );
        }
    }
    Ok(())
}

/// CRIU's LSM options for a restore under SELinux, as runc gives them for CRI-O:
/// `(lsm_profile, lsm_mount_context)`. Without them each restored task gets back its old
/// process label, whose categories are the old pod's, and cannot use the new root,
/// `/dev/shm` or image volumes, which carry the new pod's file label. CRIU's own mounts
/// (`/dev/shm`, other tmpfs) get the new file label. Both are None without SELinux.
pub fn selinux_options(security: &crate::spec::Security) -> (Option<String>, Option<String>) {
    match &security.selinux_label {
        Some(label) => (
            Some(format!("selinux:{label}")),
            security.mount_label.clone(),
        ),
        None => (None, None),
    }
}

/// Where a restore mounts the new container's image volumes for CRIU to bind, in the
/// container's folder: `<n>` for the n-th image mount.
pub fn images_dir(container_dir: &Path) -> PathBuf {
    container_dir.join("restore-images")
}

/// `spec` with each image mount turned into a bind of its folder in [`images_dir`], where
/// the restore mounts that image (CRIU binds external mounts from host paths).
pub fn with_image_binds(spec: &ContainerSpec, container_dir: &Path) -> ContainerSpec {
    let dir = images_dir(container_dir);
    let mut out = spec.clone();
    let images = out
        .mounts
        .iter_mut()
        .filter(|m| matches!(m.source, MountSource::Image { .. }));
    for (n, m) in images.enumerate() {
        m.source = MountSource::Bind {
            path: dir.join(n.to_string()).display().to_string(),
            propagation: Default::default(),
            shallow_ro: false,
        };
    }
    out
}

/// The output pipes of the checkpointed container that get the new container's pipes:
/// `(pipe:[ino] key, new descriptor)` for each of stdin, stdout and stderr that was a pipe.
/// `stdio` holds -1 where the new container has none.
pub fn stdio_inherits(descriptors: &[String], stdio: [i32; 3]) -> Result<Vec<(String, i32)>> {
    if descriptors.len() > stdio.len() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "cannot restore the checkpoint",
            format!(
                "it names {} standard descriptors, a container has 3",
                descriptors.len()
            ),
            "create the container from an archive that podbag made",
        ));
    }
    Ok(descriptors
        .iter()
        .zip(stdio)
        .filter(|(key, fd)| key.starts_with("pipe:") && *fd >= 0)
        .map(|(key, fd)| (key.clone(), fd))
        .collect())
}

/// A restore trusts the archive: CRIU's images set the restored processes' credentials,
/// capabilities, security settings and namespaces, which nothing here checks. So the
/// archive must be a regular file of root's that only root can write. It is opened once,
/// without following a link, and the checks are made on the open file: the caller reads
/// that file, never the path again.
pub fn open_trusted(archive: &Path) -> Result<std::fs::File> {
    use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
    let refuse = |why: String| {
        Error::new(
            ErrorKind::InvalidInput,
            format!("cannot restore from {}", archive.display()),
            why,
            "keep checkpoint archives as files of root's that only root can write, from a \
             source you trust",
        )
    };
    let file = std::fs::OpenOptions::new()
        .read(true)
        // O_NONBLOCK: a FIFO in the archive's place opens at once (and is refused below)
        // instead of waiting for a writer. It changes nothing for a regular file.
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK)
        .open(archive)
        .map_err(|e| match e.raw_os_error() {
            Some(libc::ELOOP) => refuse("the archive's path is a symbolic link".to_string()),
            _ => Error::io(
                format!("cannot restore from {}", archive.display()),
                &e,
                "give the path of a checkpoint archive",
            ),
        })?;
    let meta = file.metadata().map_err(|e| {
        Error::io(
            format!("cannot restore from {}", archive.display()),
            &e,
            "give the path of a checkpoint archive",
        )
    })?;
    trusted(meta.file_type().is_file(), meta.uid(), meta.mode())
        .map_err(|why| refuse(format!("the archive {why}")))?;
    Ok(file)
}

fn trusted(regular: bool, uid: u32, mode: u32) -> std::result::Result<(), String> {
    if !regular {
        return Err("is not a regular file".to_string());
    }
    if uid != 0 {
        return Err(format!("belongs to user {uid}, not root"));
    }
    if mode & 0o022 != 0 {
        return Err(format!(
            "can be written by others (mode {:o})",
            mode & 0o7777
        ));
    }
    Ok(())
}

fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Pod => "the pod's",
        Kind::Host => "the host's",
        Kind::Own => "its own",
    }
}

/// The new container must use the same kinds of network, IPC and UTS namespaces as the
/// checkpointed one (the pod's or the host's), and a PID namespace of its own. A container
/// of a pod has no network, IPC or UTS namespace of its own: a checkpoint of a container
/// with one (`podbag checkpoint`) does not fit a pod.
pub fn check_namespaces(dump: &PodbagDump, spec: &ContainerSpec) -> Result<()> {
    let (wanted, given) = (&dump.namespaces, Namespaces::of(spec));
    for (what, was, is) in [
        ("network", wanted.net, given.net),
        ("IPC", wanted.ipc, given.ipc),
        ("UTS", wanted.uts, given.uts),
    ] {
        if was != is {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "cannot restore into this pod",
                format!(
                    "the checkpointed container used {} {what} namespace, this container \
                     uses {}",
                    kind_name(was),
                    kind_name(is)
                ),
                if was == Kind::Own {
                    "restore a checkpoint that `crictl checkpoint` made of a pod's container"
                } else {
                    "restore into a pod of the same kind (host network or not, host IPC or not)"
                },
            ));
        }
    }
    if spec.namespaces.pid != Namespace::Own {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "cannot restore into this pod",
            "the container shares a PID namespace; a restore makes one of its own",
            "leave out shareProcessNamespace, hostPID and a target container",
        ));
    }
    Ok(())
}

/// Where each external mount of the checkpoint comes from in the new container:
/// `(container path, host path)` in the archive's order. Only sources the new container's
/// settings give, or the fixed device nodes, are used: an archive cannot name host paths.
pub fn plan_mounts(dump: &PodbagDump, spec: &ContainerSpec) -> Result<Vec<(String, String)>> {
    let mut plan = Vec::new();
    let mut missing = Vec::new();
    for m in &dump.mounts {
        let from_mount = spec.mounts.iter().rev().find_map(|given| {
            (given.target == m.key)
                .then_some(&given.source)
                .and_then(|source| match source {
                    MountSource::Bind { path, .. } | MountSource::Volume { path, .. } => {
                        Some(path.clone())
                    }
                    _ => None,
                })
        });
        let from_device = || {
            spec.devices
                .iter()
                .find(|d| d.container == m.key)
                .map(|d| d.host.clone())
        };
        let fixed = || {
            (!m.from_spec && FIXED_DEVICES.contains(&m.source.as_str())).then(|| m.source.clone())
        };
        match from_mount.or_else(from_device).or_else(fixed) {
            Some(source) => plan.push((m.key.clone(), source)),
            None => missing.push(m.key.as_str()),
        }
    }
    if !missing.is_empty() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "cannot restore the checkpoint",
            format!("it needs mounts at: {}", missing.join(", ")),
            "add these mounts to the container",
        ));
    }
    Ok(plan)
}

/// `spec` with the binds of the files the start writes in `container_dir`, where no mount
/// covers them: what the start will mount (see `shim::net::files`).
pub fn with_start_files(spec: &ContainerSpec, container_dir: &Path) -> ContainerSpec {
    let mut out = spec.clone();
    let covered = |target: &str| {
        spec.mounts.iter().any(|m| {
            target == m.target
                || target.starts_with(&format!("{}/", m.target.trim_end_matches('/')))
        })
    };
    for name in START_FILES {
        let target = format!("/etc/{name}");
        if !covered(&target) {
            out.mounts.push(crate::volume::Mount {
                source: MountSource::Bind {
                    path: container_dir.join(name).display().to_string(),
                    propagation: Default::default(),
                    shallow_ro: false,
                },
                target,
                read_only: false,
                copy_up: false,
            });
        }
    }
    out
}

/// A restored container's first process, and its terminal (master, slave) when it had
/// one.
#[cfg(target_os = "linux")]
pub(crate) struct Restored {
    pub pid: u32,
    pub terminal: Option<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)>,
}

/// Restore the checkpoint unpacked in `from.dir` in place of the container's command: the
/// root filesystem gets the archive's changes, then CRIU restores the processes, as
/// children of `parent`, into `group`. `stdio` is the container's new output (the write
/// ends of its pipes; unused with a terminal). Runs in the starter, single-threaded; it
/// moves this process into a mount namespace of its own.
#[cfg(target_os = "linux")]
pub(crate) fn start(
    spec: &ContainerSpec,
    from: &crate::spec::RestoreFrom,
    stdio: [std::os::fd::RawFd; 3],
    group: Option<&crate::cgroup::Group>,
    parent: crate::linux::Parent,
) -> Result<Restored> {
    use super::archive;
    use super::criu::{Spawn, Swrk};
    use super::rpc::{
        CgroupRoot, CriuCgMode, CriuOpts, CriuReq, CriuReqType, ExtMountMap, InheritFd,
        JoinNamespace,
    };
    use rustix::mount::{MountPropagationFlags, UnmountFlags};
    use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};

    // The CRI server checked this at create; a spec written by hand was not.
    check_target(spec)?;
    let dir = Path::new(&from.dir);
    let failed = |what: &str| {
        let what = what.to_string();
        move |e: std::io::Error| {
            Error::io(
                what.clone(),
                &e,
                "see the restore log in the container's restore folder",
            )
        }
    };
    // 1. What the archive needs, from what this container has.
    let dump: PodbagDump = serde_json::from_slice(
        &std::fs::read(dir.join(archive::PODBAG_DUMP))
            .map_err(failed("cannot read the checkpoint"))?,
    )
    .map_err(|e| {
        Error::new(
            ErrorKind::InvalidInput,
            "cannot read the checkpoint",
            format!("{}: {e}", archive::PODBAG_DUMP),
            "create the container again from the archive",
        )
    })?;
    let crate::spec::Rootfs::Overlay { merged, .. } = &spec.rootfs else {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "cannot restore the checkpoint",
            "the container's root filesystem is a folder, not an image",
            "create the container from the archive",
        ));
    };

    // 2. A mount namespace of our own: host mounts still arrive, ours stay here.
    // SAFETY: unshare has no memory arguments; the starter is single-threaded.
    if unsafe { libc::unshare(libc::CLONE_NEWNS) } != 0 {
        return Err(failed("cannot make a mount namespace")(
            std::io::Error::last_os_error(),
        ));
    }
    rustix::mount::mount_change(
        "/",
        MountPropagationFlags::REC | MountPropagationFlags::DOWNSTREAM,
    )
    .map_err(|e| failed("cannot make a mount namespace")(e.into()))?;

    // The image volumes, mounted here for CRIU to bind (they go with this namespace).
    let container_dir = dir.parent().unwrap_or(dir);
    let images = spec
        .mounts
        .iter()
        .filter(|m| matches!(m.source, MountSource::Image { .. }));
    for (n, m) in images.enumerate() {
        let at = images_dir(container_dir);
        std::fs::create_dir_all(&at)
            .and_then(|()| {
                crate::linux::image_on_host(
                    &at,
                    &n.to_string(),
                    &m.source,
                    spec.security.mount_label.as_deref(),
                )
            })
            .map_err(|e| {
                Error::io(
                    format!("cannot mount the image volume at {}", m.target),
                    &e,
                    "check that the image is still pulled",
                )
            })?;
    }
    let plan = plan_mounts(&dump, &with_image_binds(spec, container_dir))?;

    // 3. The root filesystem.
    crate::linux::mount_restore_root(&spec.rootfs, spec.security.mount_label.as_deref())?;
    let unmount = || {
        // The bind of the root, then the overlay below it.
        while rustix::mount::unmount(merged.as_str(), UnmountFlags::DETACH).is_ok() {}
    };

    // 4. The archive's changes, applied inside the new root.
    if let Err(e) = apply_changes(dir, merged, &dump) {
        unmount();
        return Err(e);
    }

    // 5. A read-only root: CRIU's bind of it keeps the flag.
    if spec.security.read_only_rootfs {
        let ro = rustix::mount::mount_remount(
            merged.as_str(),
            rustix::mount::MountFlags::BIND | rustix::mount::MountFlags::RDONLY,
            "",
        );
        if let Err(e) = ro {
            unmount();
            return Err(failed("cannot make the root filesystem read-only")(
                e.into(),
            ));
        }
    }

    // 6. Descriptors CRIU gives the restored processes, from number 4 on.
    let mut inherit: Vec<(i32, BorrowedFd<'_>)> = Vec::new();
    let mut inherit_fd = Vec::new();
    let mut next = 4;
    if !dump.tty {
        for (key, fd) in stdio_inherits(&dump.descriptors, stdio)? {
            // SAFETY: the caller's descriptors stay open until this returns.
            inherit.push((next, unsafe { BorrowedFd::borrow_raw(fd) }));
            inherit_fd.push(InheritFd { key, fd: next });
            next += 1;
        }
    }
    let netns: Option<OwnedFd> = match &spec.namespaces.net {
        Namespace::Join { path } => Some(
            std::fs::File::open(path)
                .map_err(failed("cannot open the pod's network namespace"))?
                .into(),
        ),
        _ => None,
    };
    if let Some(ns) = &netns {
        inherit.push((next, std::os::fd::AsFd::as_fd(ns)));
        inherit_fd.push(InheritFd {
            key: "extRootNetNS".to_string(),
            fd: next,
        });
    }
    let join_ns = [("ipc", &spec.namespaces.ipc), ("uts", &spec.namespaces.uts)]
        .into_iter()
        .filter_map(|(ns, how)| match how {
            Namespace::Join { path } => Some(JoinNamespace {
                ns: ns.to_string(),
                ns_file: path.clone(),
                extra_opt: None,
            }),
            _ => None,
        })
        .collect();

    // 7. CRIU's restore.
    let open_dir = |p: &Path| std::fs::File::open(p).map_err(failed("cannot open the checkpoint"));
    let restored = (|| {
        let images = open_dir(&dir.join(archive::CHECKPOINT_DIR))?;
        let work = open_dir(dir)?;
        let cg_root = group
            .and_then(|g| g.path().strip_prefix(crate::cgroup::ROOT).ok())
            .map(|rel| CgroupRoot {
                ctrl: None,
                path: format!("/{}", rel.display()),
            })
            .into_iter()
            .collect();
        let (lsm_profile, lsm_mount_context) = selinux_options(&spec.security);
        let label = spec.security.mount_label.as_deref();
        super::criu::labelled_log(&dir.join(archive::RESTORE_LOG), label)?;
        let opts = CriuOpts {
            images_dir_fd: images.as_raw_fd(),
            work_dir_fd: Some(work.as_raw_fd()),
            log_file: Some(archive::RESTORE_LOG.to_string()),
            log_level: Some(4),
            root: Some(merged.clone()),
            rst_sibling: Some(true),
            notify_scripts: Some(true),
            manage_cgroups: Some(true),
            manage_cgroups_mode: Some(CriuCgMode::Soft as i32),
            cg_root,
            ext_mnt: plan
                .iter()
                .map(|(key, val)| ExtMountMap {
                    key: key.clone(),
                    val: val.clone(),
                })
                .collect(),
            inherit_fd,
            join_ns,
            evasive_devices: Some(true),
            file_locks: Some(true),
            tcp_close: Some(true),
            orphan_pts_master: Some(dump.tty),
            lsm_profile,
            lsm_mount_context,
            ..Default::default()
        };
        let mut swrk = Swrk::start(Spawn {
            parent,
            cgroup: group.map(crate::cgroup::Group::fd),
            inherit,
        })?;
        let mut master = None;
        let answer = swrk.call(
            &CriuReq {
                r#type: CriuReqType::Restore as i32,
                opts: Some(opts),
                ..Default::default()
            },
            &dir.join(archive::RESTORE_LOG),
            &mut |script, fd| {
                if script == "orphan-pts-master" {
                    master = fd;
                }
                Ok(())
            },
        );
        swrk.end();
        let pid = answer?.restore.map(|r| r.pid).unwrap_or(0);
        if pid <= 0 {
            return Err(Error::new(
                ErrorKind::Runtime,
                "CRIU failed",
                "it named no restored process",
                format!("see {}", dir.join(archive::RESTORE_LOG).display()),
            ));
        }
        Ok((pid as u32, master))
    })();

    // 8. The root stays mounted in the restored processes' own namespace only.
    unmount();
    let (pid, master) = restored?;
    let _ = std::fs::remove_dir_all(dir.join(archive::CHECKPOINT_DIR));
    let _ = std::fs::remove_file(dir.join(archive::ROOTFS_DIFF));
    let terminal = match (dump.tty, master) {
        (false, _) => None,
        (true, None) => {
            // SAFETY: a signal to the process CRIU just restored for us.
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
            return Err(Error::new(
                ErrorKind::Runtime,
                "CRIU sent no terminal",
                "the restored container had a terminal, and CRIU gave back no master",
                "report this bug",
            ));
        }
        (true, Some(master)) => match crate::linux::pty::peer(&master) {
            Ok(slave) => Some((master, slave)),
            Err(e) => {
                // SAFETY: a signal to the process CRIU just restored for us.
                unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
                return Err(failed("cannot open the restored terminal")(e));
            }
        },
    };
    Ok(Restored { pid, terminal })
}

/// Apply `rootfs-diff.tar` and `deleted.files` inside the root at `merged`, and make the
/// mount points of the external mounts. In a child chrooted into the root, so no path of
/// the archive can lead out of it.
#[cfg(target_os = "linux")]
fn apply_changes(dir: &Path, merged: &str, dump: &PodbagDump) -> Result<()> {
    use super::archive;
    let fail = |why: String| {
        Error::new(
            ErrorKind::Runtime,
            "cannot apply the checkpoint's file changes",
            why,
            "see the restore log in the container's restore folder",
        )
    };
    let diff = std::fs::File::open(dir.join(archive::ROOTFS_DIFF)).ok();
    let deleted: Vec<String> = match std::fs::read(dir.join(archive::DELETED_FILES)) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| fail(e.to_string()))?,
        Err(_) => Vec::new(),
    };
    let points: Vec<(String, bool)> = dump
        .mounts
        .iter()
        .filter(|m| {
            !["/dev", "/proc", "/sys"]
                .iter()
                .any(|top| m.key == *top || m.key.starts_with(&format!("{top}/")))
        })
        .map(|m| (m.key.clone(), m.dir))
        .collect();
    let root =
        std::ffi::CString::new(merged).map_err(|_| fail("a NUL byte in the root path".into()))?;
    let pid = crate::linux::fork_as(None, crate::linux::Parent::Caller)
        .map_err(|e| fail(e.to_string()))?;
    if pid == 0 {
        // SAFETY: the forked child of a single-threaded process; it ends with _exit.
        let code = unsafe {
            if libc::chroot(root.as_ptr()) != 0 || libc::chdir(c"/".as_ptr()) != 0 {
                1
            } else {
                match change_files(diff, &deleted, &points) {
                    Ok(()) => 0,
                    Err(e) => {
                        eprintln!("podbag: cannot apply the checkpoint's file changes: {e}");
                        1
                    }
                }
            }
        };
        // SAFETY: ending the child without running the parent's exit handlers.
        unsafe { libc::_exit(code) };
    }
    match crate::linux::wait(pid)? {
        0 => Ok(()),
        code => Err(fail(format!("the helper ended with {code}"))),
    }
}

/// Inside the chroot: unpack the diff, remove the deleted paths, make the mount points.
#[cfg(target_os = "linux")]
fn change_files(
    diff: Option<std::fs::File>,
    deleted: &[String],
    points: &[(String, bool)],
) -> std::result::Result<(), String> {
    if let Some(mut diff) = diff {
        let options = crate::archive::PutOptions {
            copy_uid_gid: true,
            ..Default::default()
        };
        crate::archive::extract(Path::new("/"), "/", &mut diff, &options)
            .map_err(|e| e.to_string())?;
    }
    for path in deleted {
        let path = Path::new(path);
        let gone = match std::fs::symlink_metadata(path) {
            Ok(m) if m.is_dir() => std::fs::remove_dir_all(path),
            Ok(_) => std::fs::remove_file(path),
            Err(_) => Ok(()),
        };
        gone.map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
    }
    for (key, dir) in points {
        let path = Path::new(key);
        if std::fs::symlink_metadata(path).is_ok() {
            continue;
        }
        let made = if *dir {
            std::fs::create_dir_all(path)
        } else {
            path.parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::File::create(path).map(drop))
        };
        made.map_err(|e| format!("cannot make the mount point {key}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checkpoint::archive::Namespaces;
    use crate::checkpoint::mounts::ExternalMount;
    use crate::volume::Mount;

    fn dump(mounts: Vec<ExternalMount>) -> PodbagDump {
        PodbagDump {
            version: 1,
            tty: false,
            descriptors: Vec::new(),
            namespaces: Namespaces {
                net: Kind::Host,
                ipc: Kind::Pod,
                uts: Kind::Host,
            },
            mounts,
            networks: Vec::new(),
        }
    }

    fn external(key: &str, source: &str, from_spec: bool) -> ExternalMount {
        ExternalMount {
            key: key.into(),
            source: source.into(),
            dir: false,
            from_spec,
        }
    }

    /// A container in a pod on the host's network, with the pod's IPC namespace.
    fn spec() -> ContainerSpec {
        let mut spec = crate::spec::spec_fixture();
        spec.network = crate::network::NetworkMode::Host;
        spec.namespaces.ipc = Namespace::Join {
            path: "/run/ns/ipc".into(),
        };
        spec.namespaces.uts = Namespace::Host;
        spec
    }

    fn bind(path: &str, target: &str) -> Mount {
        Mount {
            source: MountSource::Bind {
                path: path.into(),
                propagation: Default::default(),
                shallow_ro: false,
            },
            target: target.into(),
            read_only: false,
            copy_up: false,
        }
    }

    #[test]
    fn check_namespaces_wants_the_same_kinds() {
        let d = dump(Vec::new());
        check_namespaces(&d, &spec()).unwrap();
        let mut pod_net = spec();
        pod_net.network = crate::network::NetworkMode::None;
        pod_net.namespaces.net = Namespace::Join {
            path: "/run/ns/net".into(),
        };
        let err = check_namespaces(&d, &pod_net).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        assert!(err.why.contains("network"), "{err:?}");
        let mut host_ipc = spec();
        host_ipc.namespaces.ipc = Namespace::Host;
        let err = check_namespaces(&d, &host_ipc).unwrap_err();
        assert!(err.why.contains("IPC"), "{err:?}");
        // A checkpoint of an ordinary container does not fit a pod.
        for own in [
            |n: &mut Namespaces| n.net = Kind::Own,
            |n: &mut Namespaces| n.ipc = Kind::Own,
            |n: &mut Namespaces| n.uts = Kind::Own,
        ] {
            let mut d = dump(Vec::new());
            own(&mut d.namespaces);
            let err = check_namespaces(&d, &spec()).unwrap_err();
            assert!(err.why.contains("used its own"), "{err:?}");
            assert!(err.next.contains("crictl checkpoint"), "{err:?}");
        }
        let mut shared_pid = spec();
        shared_pid.namespaces.pid = Namespace::Join {
            path: "/run/ns/pid".into(),
        };
        assert_eq!(
            check_namespaces(&d, &shared_pid).unwrap_err().kind,
            ErrorKind::InvalidInput
        );
    }

    #[test]
    fn plan_mounts_maps_targets_and_devices() {
        let d = dump(vec![
            external("/data", "/old/data", true),
            external("/dev/fuse", "/dev/fuse", true),
            external("/proc/kcore", "/dev/null", false),
        ]);
        let mut s = spec();
        s.mounts = vec![bind("/new/data", "/data")];
        s.devices = vec![crate::spec::Device::new("/dev/fuse", "", "").unwrap()];
        assert_eq!(
            plan_mounts(&d, &s).unwrap(),
            [
                ("/data".to_string(), "/new/data".to_string()),
                ("/dev/fuse".to_string(), "/dev/fuse".to_string()),
                ("/proc/kcore".to_string(), "/dev/null".to_string()),
            ]
        );
    }

    #[test]
    fn plan_mounts_refuses_host_paths_the_request_does_not_give() {
        let d = dump(vec![external("/proc/kcore", "/etc/shadow", false)]);
        let err = plan_mounts(&d, &spec()).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        assert!(err.why.contains("/proc/kcore"), "{err:?}");
        let d = dump(vec![external("/data", "/old/data", true)]);
        let err = plan_mounts(&d, &spec()).unwrap_err();
        assert!(err.why.contains("/data"), "{err:?}");
        // A fixed device named by the old settings is not taken from the host either.
        let d = dump(vec![external("/data", "/dev/null", true)]);
        assert!(plan_mounts(&d, &spec()).is_err());
    }

    #[test]
    fn start_files_are_mounts_unless_covered() {
        let d = dump(vec![external(
            "/etc/hosts",
            "/var/lib/podbag/c/old/hosts",
            false,
        )]);
        assert!(plan_mounts(&d, &spec()).is_err());
        let with = with_start_files(&spec(), Path::new("/var/lib/podbag/c/new"));
        assert_eq!(
            plan_mounts(&d, &with).unwrap(),
            [(
                "/etc/hosts".to_string(),
                "/var/lib/podbag/c/new/hosts".to_string()
            )]
        );
        let mut covered = spec();
        covered.mounts = vec![bind("/h", "/etc/hosts")];
        let with = with_start_files(&covered, Path::new("/n"));
        assert_eq!(with.mounts.len(), 3);
    }

    #[test]
    fn check_target_refuses_what_a_restore_cannot_give() {
        check_target(&spec()).unwrap();
        let mut oci = spec();
        oci.oci = Some(crate::spec::OciRuntime {
            handler: "runc".into(),
            path: "/usr/sbin/runc".into(),
            root: "/run/x".into(),
            args: Vec::new(),
            cgroups_path: String::new(),
            systemd_cgroup: false,
        });
        let err = check_target(&oci).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(err.why.contains("\"runc\""), "{err:?}");
        let mut userns = spec();
        userns.namespaces.user = Some("/run/podbag/cri/ns/p/user".into());
        let err = check_target(&userns).unwrap_err();
        assert!(err.why.contains("hostUsers: false"), "{err:?}");
        for propagation in [
            crate::volume::Propagation::Bidirectional,
            crate::volume::Propagation::HostToContainer,
        ] {
            let mut shared = spec();
            shared.mounts = vec![bind("/srv", "/data")];
            if let MountSource::Bind { propagation: p, .. } = &mut shared.mounts[0].source {
                *p = propagation;
            }
            let err = check_target(&shared).unwrap_err();
            assert_eq!(err.kind, ErrorKind::Unsupported);
            assert!(err.why.contains("/data has propagation"), "{err:?}");
        }
    }

    /// A spec written by hand skips the CRI server's checks: the restore itself refuses,
    /// before it reads the archive or makes a mount namespace.
    #[cfg(target_os = "linux")]
    #[test]
    fn start_refuses_what_a_restore_cannot_give() {
        let from = crate::spec::RestoreFrom {
            dir: "/nonexistent/podbag-restore".into(),
        };
        let mut userns = spec();
        userns.namespaces.user = Some("/run/podbag/cri/ns/p/user".into());
        let mut oci = spec();
        oci.oci = Some(crate::spec::OciRuntime {
            handler: "runc".into(),
            path: "/usr/sbin/runc".into(),
            root: "/run/x".into(),
            args: Vec::new(),
            cgroups_path: String::new(),
            systemd_cgroup: false,
        });
        for (s, why) in [(userns, "hostUsers: false"), (oci, "\"runc\"")] {
            let parent = crate::linux::Parent::Caller;
            let Err(err) = start(&s, &from, [-1; 3], None, parent) else {
                panic!("the restore went on");
            };
            assert_eq!(err.kind, ErrorKind::Unsupported, "{err:?}");
            assert!(err.why.contains(why), "{err:?}");
        }
    }

    #[test]
    fn a_restore_under_selinux_gets_the_new_labels() {
        let mut s = spec();
        assert_eq!(selinux_options(&s.security), (None, None));
        s.security.selinux_label = Some("system_u:system_r:container_t:s0:c3,c4".into());
        s.security.mount_label = Some("system_u:object_r:container_file_t:s0:c3,c4".into());
        assert_eq!(
            selinux_options(&s.security),
            (
                Some("selinux:system_u:system_r:container_t:s0:c3,c4".to_string()),
                Some("system_u:object_r:container_file_t:s0:c3,c4".to_string())
            )
        );
    }

    #[test]
    fn image_volumes_are_planned_from_the_new_container() {
        let image = Mount {
            source: MountSource::Image {
                digest: "sha256:1".into(),
                lower: "/l".into(),
                data: None,
                stage: "/s".into(),
                sub_path: String::new(),
            },
            target: "/img".into(),
            read_only: true,
            copy_up: false,
        };
        let d = dump(vec![
            external("/img", "", true),
            external("/data", "/old", true),
        ]);
        let mut s = spec();
        s.mounts = vec![image.clone(), bind("/new", "/data"), image];
        s.mounts[2].target = "/img2".into();
        // The image mount names no host path: not plannable as it is.
        assert!(plan_mounts(&d, &s).is_err());
        let with = with_image_binds(&s, Path::new("/c"));
        assert_eq!(
            plan_mounts(&d, &with).unwrap(),
            [
                ("/img".to_string(), "/c/restore-images/0".to_string()),
                ("/data".to_string(), "/new".to_string()),
            ]
        );
        assert!(matches!(
            &with.mounts[2].source,
            MountSource::Bind { path, .. } if path == "/c/restore-images/1"
        ));
    }

    #[test]
    fn stdio_inherits_pairs_pipes_with_new_descriptors() {
        let keys = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            stdio_inherits(&keys(&["/dev/null", "pipe:[1]", "pipe:[2]"]), [5, 6, 7]).unwrap(),
            [("pipe:[1]".to_string(), 6), ("pipe:[2]".to_string(), 7)]
        );
        // A terminal: no descriptors to give.
        assert!(
            stdio_inherits(&keys(&["pipe:[1]"]), [-1, -1, -1])
                .unwrap()
                .is_empty()
        );
        let err = stdio_inherits(&keys(&["pipe:[1]"; 4]), [5, 6, 7]).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        assert!(err.why.contains("4 standard descriptors"), "{err:?}");
    }

    #[test]
    fn only_root_owned_archives_are_trusted() {
        assert!(trusted(true, 0, 0o100600).is_ok());
        assert!(
            trusted(true, 1000, 0o100600)
                .unwrap_err()
                .contains("user 1000")
        );
        assert!(
            trusted(true, 0, 0o100620)
                .unwrap_err()
                .contains("written by others")
        );
        assert!(
            trusted(false, 0, 0o040755)
                .unwrap_err()
                .contains("not a regular file")
        );
        // A file of the test user (tests do not run as root here) is refused.
        let tmp = tempfile::tempdir().unwrap();
        let own = tmp.path().join("own.tar");
        std::fs::write(&own, "").unwrap();
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } != 0 {
            let err = open_trusted(&own).unwrap_err();
            assert_eq!(err.kind, ErrorKind::InvalidInput);
            assert!(err.why.contains("not root"), "{err:?}");
        }
        assert!(open_trusted(Path::new("/nonexistent/ck.tar")).is_err());
    }

    #[test]
    fn a_fifo_is_refused_without_waiting_for_a_writer() {
        let tmp = tempfile::tempdir().unwrap();
        let fifo = tmp.path().join("ck.tar");
        let c = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid path; mkfifo has no other memory arguments.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let err = open_trusted(&fifo).unwrap_err();
        assert!(err.why.contains("not a regular file"), "{err:?}");
    }

    #[test]
    fn a_link_to_a_root_file_is_not_trusted() {
        // Any file of root's that only root writes stands in for an archive here.
        let root_file = Path::new("/etc/passwd");
        assert!(open_trusted(root_file).is_ok());
        let tmp = tempfile::tempdir().unwrap();
        let link = tmp.path().join("ck.tar");
        std::os::unix::fs::symlink(root_file, &link).unwrap();
        let err = open_trusted(&link).unwrap_err();
        assert_eq!(err.kind, ErrorKind::InvalidInput);
        assert!(err.why.contains("symbolic link"), "{err:?}");
    }

    #[test]
    fn archive_path_wants_an_absolute_file() {
        assert_eq!(archive_path("busybox:1.36"), None);
        let file = tempfile::NamedTempFile::new().unwrap();
        let path = file.path().to_path_buf();
        assert!(path.is_absolute());
        assert_eq!(archive_path(path.to_str().unwrap()), Some(path.clone()));
        assert_eq!(archive_path(path.parent().unwrap().to_str().unwrap()), None);
    }
}
