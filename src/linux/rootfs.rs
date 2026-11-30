//! Mount the container's root filesystem and switch to it.

use crate::spec::Rootfs;
use crate::{Error, ErrorKind, Result};
use rustix::mount::{MountFlags, MountPropagationFlags, UnmountFlags};
use std::ffi::CStr;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;

/// Mount the root filesystem (an overlay of the image, or a plain directory), then
/// /proc, /dev, /sys and friends under it, then pivot_root into it.
/// Runs in the container process, inside its new mount namespace.
pub(super) fn enter_rootfs(
    spec: &Rootfs,
    mounts: &[crate::volume::Mount],
    own_netns: bool,
    rootless: bool,
    security: &crate::spec::Security,
    prepared: &super::mounts::Prepared,
    gpu: Option<&crate::gpu::nvidia::Setup>,
) -> Result<()> {
    let privileged = security.privileged;
    // Mounts of the host reach the container only through a mount that asks for them:
    // then the copies of the host's mounts stay slaves (they receive, never send), as with
    // runc's rslave. A Bidirectional mount is the exception: it is a peer copy taken before
    // the container was cloned (`prepare_detached`), so it sends as well as receives. New
    // mounts made here stay in the container, except those made below a Bidirectional
    // mount (here or later by the container): they reach the host too, as with runc.
    let receive = mounts.iter().any(|m| {
        matches!(&m.source, crate::volume::MountSource::Bind { propagation, .. } if !propagation.is_private())
    });
    step(
        rootless,
        "make mounts private",
        rustix::mount::mount_change(
            "/",
            MountPropagationFlags::REC
                | if receive {
                    MountPropagationFlags::DOWNSTREAM
                } else {
                    MountPropagationFlags::PRIVATE
                },
        ),
    )?;
    let (masked, read_only) = kernel_paths(security);
    // Where SELinux is on: the file label of the container's root and of the mounts made
    // here, as `context=` options.
    let label = security.mount_label.as_deref();
    let rootfs = mount_root(spec, rootless, prepared.root.as_ref(), label)?;
    let rootfs = rootfs.as_ref();
    if gpu.is_some() && rootfs == Path::new("/") {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "cannot configure NVIDIA GPUs",
            "the host root filesystem cannot be used with NVIDIA driver mounts",
            "select a container image or an unpacked container root filesystem",
        ));
    }

    let at = |p: &str| rootfs.join(p);

    let mount_fs = |source, target: &Path, fstype, flags, data| {
        mount_fs(rootless, source, target, fstype, flags, data)
    };
    let labelled = |options: &str| mount_data(&crate::lsm::with_context(options, label));
    let (dev_data, pts_data, shm_data) = (
        labelled("mode=0755")?,
        labelled("newinstance,ptmxmode=0666,mode=0620")?,
        labelled("mode=1777")?,
    );
    let make_dir = |path: &Path| make_dir(rootless, path);

    mount_fs(
        "proc",
        &at("proc"),
        "proc",
        MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
        None,
    )?;
    mask(rootless, rootfs, &masked, "proc/")?;
    for rel in read_only.iter().filter(|p| p.starts_with("proc/")) {
        let path = at(rel);
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        step(
            rootless,
            &format!("bind {rel}"),
            rustix::mount::mount_bind(&path, &path),
        )?;
        step(
            rootless,
            &format!("make {rel} read-only"),
            set_read_only(&path, true),
        )?;
    }
    mount_fs(
        "tmpfs",
        &at("dev"),
        "tmpfs",
        MountFlags::NOSUID,
        Some(dev_data.as_c_str()),
    )?;

    for dev in ["null", "zero", "full", "random", "urandom", "tty"] {
        let target = at("dev").join(dev);
        step(
            rootless,
            "create a device mount point",
            std::fs::File::create(&target).map(drop),
        )?;
        step(
            rootless,
            "bind a device node",
            rustix::mount::mount_bind(format!("/dev/{dev}").as_str(), &target),
        )?;
    }

    mount_fs(
        "devpts",
        &at("dev/pts"),
        "devpts",
        MountFlags::NOSUID | MountFlags::NOEXEC,
        Some(pts_data.as_c_str()),
    )?;
    for (link, target) in [
        ("ptmx", "pts/ptmx"),
        ("fd", "/proc/self/fd"),
        ("stdin", "/proc/self/fd/0"),
        ("stdout", "/proc/self/fd/1"),
        ("stderr", "/proc/self/fd/2"),
    ] {
        step(
            rootless,
            "create a /dev link",
            std::os::unix::fs::symlink(target, at("dev").join(link)),
        )?;
    }
    mount_fs(
        "shm",
        &at("dev/shm"),
        "tmpfs",
        MountFlags::NOSUID | MountFlags::NODEV,
        Some(shm_data.as_c_str()),
    )?;
    let mqueue_flags = MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC;
    let mqueue = at("dev/mqueue");
    // A kernel may not label mqueue: then it is mounted without a context, as by runc.
    let labelled_mqueue = match label {
        Some(_) => {
            make_dir(&mqueue)?;
            let data = labelled("")?;
            match rustix::mount::mount(
                "mqueue",
                &mqueue,
                "mqueue",
                mqueue_flags,
                Some(data.as_c_str()),
            ) {
                Err(rustix::io::Errno::INVAL) => false,
                other => {
                    step(rootless, "mount dev/mqueue", other)?;
                    true
                }
            }
        }
        None => false,
    };
    if !labelled_mqueue {
        mount_fs("mqueue", &mqueue, "mqueue", mqueue_flags, None)?;
    }

    // A new sysfs shows the network devices of the namespace it is mounted in. Root can
    // mount one in any network namespace (as runc does); rootless only in one its user
    // namespace owns, so without one it binds the host's.
    let sys = at("sys");
    if own_netns || !rootless {
        let writable = if privileged {
            MountFlags::empty()
        } else {
            MountFlags::RDONLY
        };
        mount_fs(
            "sysfs",
            &sys,
            "sysfs",
            MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC | writable,
            None,
        )?;
    } else {
        make_dir(&sys)?;
        step(
            rootless,
            "bind /sys",
            rustix::mount::mount_bind_recursive("/sys", &sys),
        )?;
    }
    // The container's own cgroup tree (its cgroup namespace), where the host has cgroup v2.
    // The kernel refuses cgroup2 right on the root of the bound host cgroup2 mount (same
    // superblock: EBUSY), and that mount cannot be detached in rootless mode (it is locked),
    // so an empty tmpfs goes in between.
    let cgroup = sys.join("fs/cgroup");
    if Path::new("/sys/fs/cgroup/cgroup.controllers").exists() && cgroup.is_dir() {
        step(
            rootless,
            "cover sys/fs/cgroup",
            rustix::mount::mount(
                "tmpfs",
                &cgroup,
                "tmpfs",
                MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
                Some(c"size=0,mode=0755"),
            ),
        )?;
        step(
            rootless,
            "mount sys/fs/cgroup",
            rustix::mount::mount(
                "cgroup2",
                &cgroup,
                "cgroup2",
                MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
                None,
            ),
        )?;
    }
    // Privileged: /sys and the container's own cgroup stay writable (as far as the kernel
    // lets its user namespace write).
    mask(rootless, rootfs, &masked, "sys/")?;
    if !privileged {
        step(rootless, "make /sys read-only", set_read_only(&sys, true))?;
    }
    if let Some(gpu) = gpu {
        super::mounts::mount_all(rootless, rootfs, &gpu.mounts, &prepared.mounts, label)?;
        gpu.run_hooks(rootfs)?;
    }
    // The container's own mounts come last, as with runc, so they may cover /dev/shm.
    super::mounts::mount_all(rootless, rootfs, mounts, &prepared.mounts, label)?;
    // Other kernel paths a caller listed.
    mask(rootless, rootfs, &masked, "")?;
    for rel in read_only
        .iter()
        .filter(|p| !p.starts_with("proc/") && !p.starts_with("sys/"))
    {
        let path = at(rel);
        if std::fs::symlink_metadata(&path).is_err() {
            continue;
        }
        step(
            rootless,
            &format!("bind {rel}"),
            rustix::mount::mount_bind(&path, &path),
        )?;
        step(
            rootless,
            &format!("make {rel} read-only"),
            set_read_only(&path, true),
        )?;
    }

    step(
        rootless,
        "enter the root filesystem",
        rustix::process::chdir(rootfs),
    )?;
    step(
        rootless,
        "pivot_root",
        rustix::process::pivot_root(".", "."),
    )?;
    step(
        rootless,
        "detach the old root",
        rustix::mount::unmount(".", UnmountFlags::DETACH),
    )?;
    step(rootless, "enter the new root", rustix::process::chdir("/"))
}

/// The kernel paths to hide and to make read-only, relative to the root: the caller's
/// lists, or Docker's; none for a privileged container (it sees the kernel's files as
/// they are).
pub(crate) fn kernel_paths(security: &crate::spec::Security) -> (Vec<String>, Vec<String>) {
    if security.privileged {
        return (Vec::new(), Vec::new());
    }
    let relative = |list: &Option<Vec<String>>, default: &[&str]| -> Vec<String> {
        match list {
            Some(paths) => paths
                .iter()
                .map(|p| p.trim_start_matches('/').to_string())
                .filter(|p| !p.is_empty() && !p.split('/').any(|c| c == ".."))
                .collect(),
            None => default.iter().map(|p| p.to_string()).collect(),
        }
    };
    (
        relative(&security.masked_paths, &MASKED),
        relative(&security.readonly_paths, &READ_ONLY),
    )
}

/// After `pivot_root`: make the root mount read-only (not the mounts on it).
pub(super) fn make_root_read_only(rootless: bool) -> Result<()> {
    step(
        rootless,
        "make the root filesystem read-only",
        set_read_only(Path::new("/"), false),
    )
}

/// Kernel files and directories a container must not read (Docker's list). Files are
/// covered with /dev/null, directories with an empty read-only tmpfs.
const MASKED: [&str; 12] = [
    "proc/asound",
    "proc/acpi",
    "proc/interrupts",
    "proc/kcore",
    "proc/keys",
    "proc/latency_stats",
    "proc/timer_list",
    "proc/timer_stats",
    "proc/sched_debug",
    "proc/scsi",
    "sys/firmware",
    "sys/devices/virtual/powercap",
];

/// Kernel settings a container may read but not change (Docker's list).
const READ_ONLY: [&str; 5] = [
    "proc/bus",
    "proc/fs",
    "proc/irq",
    "proc/sys",
    "proc/sysrq-trigger",
];

/// Mount the root filesystem of `spec` as root, with the SELinux file label `label`, for a
/// restore from a checkpoint (`checkpoint::restore`): nothing was made before a clone.
pub(crate) fn mount_restore_root(spec: &Rootfs, label: Option<&str>) -> Result<()> {
    mount_root(spec, false, None, label).map(drop)
}

/// Mount the container's root filesystem (the image overlay, or bind its directory onto
/// itself, as pivot_root needs a mount). Returns where it is. A `root` made before the
/// container was cloned (`prepare_root`) is attached instead, at the working folder, and
/// its place is named through its descriptor: in the pod's user namespace, the folders
/// above it may be out of reach. An overlay mounted here gets the SELinux file label
/// `label`, if any (a plain directory keeps its own labels; a prepared root got it when
/// it was made).
fn mount_root<'a>(
    spec: &'a Rootfs,
    rootless: bool,
    root: Option<&super::mounts::PreparedRoot>,
    label: Option<&str>,
) -> Result<std::borrow::Cow<'a, Path>> {
    let rootfs = match (spec, root) {
        (_, Some(root)) => {
            // The starter made `merged` the working folder (see spawn): `root.at` names
            // it in the host's mounts, not in this copy.
            let attached = rustix::fs::open(
                ".",
                rustix::fs::OFlags::PATH
                    | rustix::fs::OFlags::DIRECTORY
                    | rustix::fs::OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
            .map_err(std::io::Error::from)
            .and_then(|at| super::mounts::attach(root.tree.as_fd(), at.as_fd()));
            step(rootless, "attach the image overlay", attached)?;
            // A new private mount already: no bind onto itself.
            let place = format!("/proc/self/fd/{}", root.tree.as_raw_fd());
            return Ok(std::borrow::Cow::Owned(place.into()));
        }
        (Rootfs::Dir { path }, None) => Path::new(path),
        (
            Rootfs::Overlay {
                lower,
                upper,
                work,
                merged,
                data,
            },
            None,
        ) => {
            let options = overlay_options(lower, data.as_deref(), upper, work, rootless);
            let options = crate::lsm::with_context(&options, label);
            let options = std::ffi::CString::new(options).map_err(|_| {
                Error::new(
                    ErrorKind::InvalidInput,
                    "cannot set up the container root filesystem",
                    "an overlay path contains a NUL byte",
                    "use another data directory",
                )
            })?;
            step(
                rootless,
                "mount the image overlay",
                rustix::mount::mount(
                    "overlay",
                    merged.as_str(),
                    "overlay",
                    MountFlags::empty(),
                    Some(options.as_c_str()),
                ),
            )?;
            Path::new(merged)
        }
    };
    step(
        rootless,
        "bind the root filesystem",
        rustix::mount::mount_bind_recursive(rootfs, rootfs),
    )?;
    Ok(std::borrow::Cow::Borrowed(rootfs))
}

/// The container's root filesystem with the pod's IDs (`idmapped_root`), and its place
/// (`merged`, created when missing), opened while the folders above it are in reach.
pub(super) fn prepare_root(
    spec: &Rootfs,
    userns: BorrowedFd<'_>,
    label: Option<&str>,
) -> Result<super::mounts::PreparedRoot> {
    let tree = idmapped_root(spec, userns, label)?;
    let Rootfs::Overlay { merged, .. } = spec else {
        unreachable!("idmapped_root takes only an overlay");
    };
    let at = std::fs::create_dir_all(merged).and_then(|()| {
        Ok(rustix::fs::open(
            merged.as_str(),
            rustix::fs::OFlags::PATH | rustix::fs::OFlags::DIRECTORY | rustix::fs::OFlags::CLOEXEC,
            rustix::fs::Mode::empty(),
        )?)
    });
    let at = at.map_err(|e| {
        Error::io(
            format!("cannot open {merged}"),
            &e,
            "check the permissions of the podbag data directory",
        )
    })?;
    Ok(super::mounts::PreparedRoot { tree, at })
}

/// The container's root filesystem as a detached overlay mount that shows the IDs of the
/// user namespace `userns`: made from idmapped copies of the image layer and of the
/// container folder that holds `upper` and `work`. Built in the host's user namespace (an
/// overlay mount itself cannot be idmapped before Linux 7.3, and a user namespace cannot
/// mount a composefs image). Needs Linux 6.15 (layers given as descriptors). Where SELinux
/// is on, it gets the container's file `label` (`context=`), as an overlay mounted in the
/// container does.
pub(super) fn idmapped_root(
    spec: &Rootfs,
    userns: BorrowedFd<'_>,
    label: Option<&str>,
) -> Result<OwnedFd> {
    let Rootfs::Overlay {
        lower,
        upper,
        work,
        data,
        ..
    } = spec
    else {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "cannot run a container on a plain folder in a pod's user namespace",
            "only an image's files can be shown with the pod's IDs",
            "run the container from an image",
        ));
    };
    let (upper, work) = (Path::new(upper), Path::new(work));
    let (Some(folder), Some(upper_name), Some(work_name)) =
        (upper.parent(), upper.file_name(), work.file_name())
    else {
        return Err(Error::new(
            ErrorKind::Internal,
            "cannot set up the container root filesystem",
            "the overlay's upper or work folder has no parent",
            "report this bug",
        ));
    };
    if work.parent() != Some(folder) {
        return Err(Error::new(
            ErrorKind::Internal,
            "cannot set up the container root filesystem",
            "the overlay's upper and work folders are in different folders",
            "report this bug",
        ));
    }
    let built = || -> std::io::Result<OwnedFd> {
        use rustix::fs::OFlags;
        use rustix::mount::{FsMountFlags, FsOpenFlags, MountAttrFlags};
        let lower = super::mounts::idmapped_tree(Path::new(lower), userns, false)?;
        let folder = super::mounts::idmapped_tree(folder, userns, false)?;
        let layer = |name| {
            rustix::fs::openat(
                &folder,
                name,
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                rustix::fs::Mode::empty(),
            )
        };
        let (upper, work) = (layer(upper_name)?, layer(work_name)?);
        let fs = rustix::mount::fsopen("overlay", FsOpenFlags::FSOPEN_CLOEXEC)?;
        rustix::mount::fsconfig_set_string(&fs, "source", "overlay")?;
        rustix::mount::fsconfig_set_fd(&fs, "lowerdir+", lower.as_fd())?;
        if let Some(data) = data {
            rustix::mount::fsconfig_set_string(&fs, "datadir+", data.as_str())?;
        }
        rustix::mount::fsconfig_set_fd(&fs, "upperdir", upper.as_fd())?;
        rustix::mount::fsconfig_set_fd(&fs, "workdir", work.as_fd())?;
        // The same choices as overlay_options.
        rustix::mount::fsconfig_set_string(&fs, "index", "off")?;
        if data.is_some() {
            rustix::mount::fsconfig_set_string(&fs, "metacopy", "on")?;
            rustix::mount::fsconfig_set_string(&fs, "redirect_dir", "on")?;
        }
        if let Some(label) = label {
            rustix::mount::fsconfig_set_string(&fs, "context", label)?;
        }
        // overlayfs makes its own files (the work folder, copies) with the credentials of
        // the process that creates it. Through the idmapped container folder, root of the
        // host has no ID: create it as the folder's owner seen there (the pod's root).
        let owner = rustix::fs::fstat(&folder)?;
        as_fs_owner(owner.st_uid, owner.st_gid, || {
            Ok(rustix::mount::fsconfig_create(&fs)?)
        })?;
        Ok(rustix::mount::fsmount(
            &fs,
            FsMountFlags::FSMOUNT_CLOEXEC,
            MountAttrFlags::empty(),
        )?)
    };
    built().map_err(|e| {
        Error::new(
            ErrorKind::Runtime,
            "cannot map the IDs of the container's root filesystem",
            e.to_string(),
            "use Linux 6.15 or later",
        )
    })
}

/// Run `f` on this thread with the file system user and group `uid` and `gid`, keeping the
/// capabilities that changing them clears.
fn as_fs_owner<T>(
    uid: u32,
    gid: u32,
    f: impl FnOnce() -> std::io::Result<T>,
) -> std::io::Result<T> {
    let caps = rustix::thread::capabilities(None)?;
    // SAFETY: raw setfsgid and setfsuid change only this thread's credentials; they
    // return the old IDs.
    let (old_gid, old_uid) = unsafe {
        (
            libc::syscall(libc::SYS_setfsgid, gid),
            libc::syscall(libc::SYS_setfsuid, uid),
        )
    };
    let out = rustix::thread::set_capabilities(None, caps)
        .map_err(std::io::Error::from)
        .and_then(|()| f());
    // SAFETY: as above.
    unsafe {
        libc::syscall(libc::SYS_setfsuid, old_uid);
        libc::syscall(libc::SYS_setfsgid, old_gid);
    }
    let _ = rustix::thread::set_capabilities(None, caps);
    out
}

/// For copying files of a container that does not run: in a mount namespace of this
/// process's own, mount its root filesystem and its volumes and bind mounts (not its tmpfs
/// mounts: they would hold nothing afterwards) and make it this process's root.
pub(super) fn enter_files(spec: &crate::spec::ContainerSpec, rootless: bool) -> Result<()> {
    if spec
        .mounts
        .iter()
        .any(|m| matches!(m.source, crate::volume::MountSource::Driver { .. }))
    {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "cannot access files of a stopped container with an external volume",
            "the volume driver supplies a mount only while the container runs",
            "start the container before using copy operations",
        ));
    }
    step(
        rootless,
        "make mounts private",
        rustix::mount::mount_change(
            "/",
            MountPropagationFlags::REC | MountPropagationFlags::PRIVATE,
        ),
    )?;
    let rootfs = mount_root(&spec.rootfs, rootless, None, None)?;
    let rootfs = rootfs.as_ref();
    let lasting: Vec<crate::volume::Mount> = spec
        .mounts
        .iter()
        .filter(|m| !matches!(m.source, crate::volume::MountSource::Tmpfs { .. }))
        .map(for_copy)
        .collect();
    let detached = super::mounts::prepare_detached(rootless, &lasting)?;
    super::mounts::mount_all(rootless, rootfs, &lasting, &detached, None)?;
    step(
        rootless,
        "enter the root filesystem",
        rustix::process::chdir(rootfs),
    )?;
    step(rootless, "make it the root", rustix::process::chroot("."))?;
    step(rootless, "enter the root", rustix::process::chdir("/"))
}

/// A mount as a file copy into a stopped container makes it. A new volume is filled with
/// the image's files at the first start, not here. A copy needs no propagation, so a bind
/// becomes private (a Bidirectional bind would need a shared host mount).
fn for_copy(m: &crate::volume::Mount) -> crate::volume::Mount {
    let source = match &m.source {
        crate::volume::MountSource::Bind {
            path, shallow_ro, ..
        } => crate::volume::MountSource::Bind {
            path: path.clone(),
            propagation: crate::volume::Propagation::Private,
            shallow_ro: *shallow_ro,
        },
        other => other.clone(),
    };
    crate::volume::Mount {
        source,
        copy_up: false,
        ..m.clone()
    }
}

/// For reading what a container that does not run changed: in a mount namespace of this
/// process's own, mount its root filesystem (without volumes). Returns the upper
/// directory, the merged view and the image (lower) directory.
pub(super) fn mount_changes(
    spec: &crate::spec::ContainerSpec,
    rootless: bool,
) -> Result<(String, String, String)> {
    let Rootfs::Overlay {
        lower,
        upper,
        merged,
        ..
    } = &spec.rootfs
    else {
        return Err(no_image_layer(&spec.name));
    };
    step(
        rootless,
        "make mounts private",
        rustix::mount::mount_change(
            "/",
            MountPropagationFlags::REC | MountPropagationFlags::PRIVATE,
        ),
    )?;
    mount_root(&spec.rootfs, rootless, None, None)?;
    Ok((upper.clone(), merged.clone(), lower.clone()))
}

/// A container on a plain folder (`run --rootfs`) has no image to compare with.
pub(super) fn no_image_layer(name: &str) -> Error {
    Error::new(
        ErrorKind::Unsupported,
        format!("cannot read the changes of container {name}"),
        "it runs on a plain folder (--rootfs), not on an image",
        "copy its files with `podbag cp`",
    )
}

/// Cover the masked paths under `root` that start with `prefix`. Paths this kernel does
/// not have are skipped.
/// overlayfs options for a container's root. `data` is the object store when `lower` is an
/// image's EROFS metadata (composefs): a data-only layer, which needs metacopy and redirects.
/// Inside a user namespace, overlayfs keeps its metadata in user.* xattrs.
pub(crate) fn overlay_options(
    lower: &str,
    data: Option<&str>,
    upper: &str,
    work: &str,
    rootless: bool,
) -> String {
    let mut options = format!("lowerdir={lower}");
    if let Some(data) = data {
        options.push_str(&format!("::{data}"));
    }
    options.push_str(&format!(",upperdir={upper},workdir={work}"));
    // Paths with the same content share an inode in the image. With the inode index, a
    // copy-up would keep that link, and a write to one path would show at the others.
    // Some kernels turn the index on by default; Docker and Podman turn it off too.
    options.push_str(",index=off");
    if data.is_some() {
        options.push_str(",metacopy=on,redirect_dir=on");
    }
    if rootless {
        options.push_str(",userxattr");
    }
    options
}

/// overlayfs options for an image mount (a Kubernetes image volume) of an image kept as
/// EROFS metadata over the object store. overlayfs needs two layers without an upper one,
/// so the data-only layer is the second, as libcomposefs mounts it. It is only read.
/// Where SELinux is on, it gets the container's file `label`, as the root overlay does.
pub(crate) fn image_overlay_options(lower: &str, data: &str, label: Option<&str>) -> String {
    crate::lsm::with_context(
        &format!("lowerdir={lower}::{data},metacopy=on,redirect_dir=on"),
        label,
    )
}

/// `prefix` "" takes the paths outside /proc and /sys.
fn mask(rootless: bool, root: &Path, masked: &[String], prefix: &str) -> Result<()> {
    let wanted = |p: &&String| match prefix {
        "" => !p.starts_with("proc/") && !p.starts_with("sys/"),
        _ => p.starts_with(prefix),
    };
    for rel in masked.iter().filter(wanted) {
        let path = root.join(rel);
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        let covered = if meta.is_dir() {
            rustix::mount::mount(
                "tmpfs",
                &path,
                "tmpfs",
                MountFlags::RDONLY | MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
                None,
            )
        } else {
            rustix::mount::mount_bind("/dev/null", &path)
        };
        step(rootless, &format!("mask {rel}"), covered)?;
    }
    Ok(())
}

fn mount_fs(
    rootless: bool,
    source: &str,
    target: &Path,
    fstype: &str,
    flags: MountFlags,
    data: Option<&CStr>,
) -> Result<()> {
    make_dir(rootless, target)?;
    step(
        rootless,
        &format!("mount {}", target_name(target)),
        rustix::mount::mount(source, target, fstype, flags, data),
    )
}

/// Mount options as the C string `mount(2)` takes.
fn mount_data(options: &str) -> Result<std::ffi::CString> {
    std::ffi::CString::new(options).map_err(|_| {
        Error::new(
            ErrorKind::InvalidInput,
            "cannot set up the container root filesystem",
            "a mount option contains a NUL byte",
            "check the SELinux options",
        )
    })
}

fn make_dir(rootless: bool, path: &Path) -> Result<()> {
    step(
        rootless,
        &format!("create {}", target_name(path)),
        std::fs::create_dir_all(path),
    )
}

/// The last two path components, for error messages ("dev/pts").
fn target_name(path: &Path) -> String {
    let parts: Vec<_> = path.components().rev().take(2).collect();
    parts
        .iter()
        .rev()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/")
}

/// Add RDONLY while preserving inherited mount restrictions, including flags
/// locked by the parent user namespace. Only kernel paths include submounts.
fn set_read_only(path: &Path, recursive: bool) -> std::io::Result<()> {
    #[repr(C)]
    struct MountAttr {
        attr_set: u64,
        attr_clr: u64,
        propagation: u64,
        userns_fd: u64,
    }
    const MOUNT_ATTR_RDONLY: u64 = 0x1;
    let attr = MountAttr {
        attr_set: MOUNT_ATTR_RDONLY,
        attr_clr: 0,
        propagation: 0,
        userns_fd: 0,
    };
    let c_path = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(std::io::Error::other)?;
    // SAFETY: valid NUL-terminated path, a correctly sized mount_attr, and documented flags.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            libc::AT_FDCWD,
            c_path.as_ptr(),
            if recursive {
                libc::AT_RECURSIVE as libc::c_uint
            } else {
                0
            },
            &attr as *const MountAttr,
            std::mem::size_of::<MountAttr>(),
        )
    };
    if rc == -1 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// Turn an OS error from one setup step into a podbag error.
fn step<T, E: Into<std::io::Error>>(
    rootless: bool,
    name: &str,
    r: std::result::Result<T, E>,
) -> Result<T> {
    r.map_err(|e| {
        let e: std::io::Error = e.into();
        if let Some(denied) = super::userns_denial(rootless, Some(&e), None) {
            return denied;
        }
        Error::new(
            ErrorKind::Runtime,
            "cannot set up the container root filesystem",
            format!("{name}: {e}"),
            "check that the root filesystem directory holds a complete Linux system",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kernel_paths_come_from_the_settings_or_dockers_lists() {
        use crate::spec::Security;
        let (masked, read_only) = kernel_paths(&Security::default());
        assert_eq!(masked.len(), MASKED.len());
        assert!(read_only.contains(&"proc/sys".to_string()));
        let privileged = Security {
            privileged: true,
            ..Default::default()
        };
        assert_eq!(kernel_paths(&privileged), (vec![], vec![]));
        let own = Security {
            masked_paths: Some(vec!["/proc/kcore".into(), "/x/../etc".into(), "/".into()]),
            readonly_paths: Some(vec![]),
            ..Default::default()
        };
        assert_eq!(
            kernel_paths(&own),
            (vec!["proc/kcore".to_string()], Vec::<String>::new())
        );
    }

    #[test]
    fn image_overlay_options_have_no_upper_layer() {
        assert_eq!(
            image_overlay_options("/r/images/ab", "/s/objects", None),
            "lowerdir=/r/images/ab::/s/objects,metacopy=on,redirect_dir=on"
        );
        // With SELinux: the container's file label, like the root overlay.
        assert_eq!(
            image_overlay_options(
                "/r/images/ab",
                "/s/objects",
                Some("system_u:object_r:container_file_t:s0:c1,c2")
            ),
            "lowerdir=/r/images/ab::/s/objects,metacopy=on,redirect_dir=on,\
             context=\"system_u:object_r:container_file_t:s0:c1,c2\""
        );
    }

    #[test]
    fn overlay_options_for_both_methods() {
        assert_eq!(
            overlay_options("/s/img", None, "/c/upper", "/c/work", false),
            "lowerdir=/s/img,upperdir=/c/upper,workdir=/c/work,index=off"
        );
        assert_eq!(
            overlay_options("/s/img", None, "/c/upper", "/c/work", true),
            "lowerdir=/s/img,upperdir=/c/upper,workdir=/c/work,index=off,userxattr"
        );
        assert_eq!(
            overlay_options(
                "/r/images/ab",
                Some("/s/objects"),
                "/c/upper",
                "/c/work",
                false
            ),
            "lowerdir=/r/images/ab::/s/objects,upperdir=/c/upper,workdir=/c/work,index=off,\
             metacopy=on,redirect_dir=on"
        );
    }

    #[test]
    #[ignore = "needs root: dev/vm.sh test-root"]
    fn an_idmapped_overlay_shows_and_writes_container_ids_as_root() {
        use std::os::fd::AsFd;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        const HOST: u32 = 2_621_440;
        let range = crate::idmap::IdRange {
            container: 0,
            host: HOST,
            length: 65_536,
        };
        let maps = crate::idmap::IdMaps {
            uids: vec![range],
            gids: vec![range],
        };
        let userns = crate::idmap::test_user_ns(&maps);
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = |name: &str| tmp.path().join(name);
        for name in ["lower", "c", "c/upper", "c/work", "c/merged"] {
            std::fs::create_dir(path(name)).unwrap();
        }
        std::fs::write(path("lower/f"), "image\n").unwrap();
        std::fs::write(path("lower/g"), "g\n").unwrap();
        std::os::unix::fs::chown(path("lower/g"), Some(1000), Some(1000)).unwrap();
        let text = |name: &str| path(name).to_string_lossy().into_owned();
        let spec = Rootfs::Overlay {
            lower: text("lower"),
            upper: text("c/upper"),
            work: text("c/work"),
            merged: text("c/merged"),
            data: None,
        };
        let meta = |name: &str| std::fs::metadata(path(name)).unwrap();
        crate::store::composefs::in_private_mount_ns(|| {
            let root = idmapped_root(&spec, userns.as_fd(), None)?;
            let merged = rustix::fs::open(
                path("c/merged"),
                rustix::fs::OFlags::PATH | rustix::fs::OFlags::DIRECTORY,
                rustix::fs::Mode::empty(),
            )
            .unwrap();
            super::super::mounts::attach(root.as_fd(), merged.as_fd()).unwrap();
            assert_eq!(meta("c/merged/f").uid(), HOST);
            assert_eq!(meta("c/merged/g").uid(), HOST + 1000);
            super::super::mounts::as_fs_ids(HOST, || {
                use std::io::Write;
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(path("c/merged/f"))
                    .and_then(|mut f| f.write_all(b"changed\n"))?;
                std::fs::write(path("c/merged/new"), "new\n")
            })
            .unwrap();
            Ok(())
        })
        .unwrap();
        assert_eq!(meta("c/upper/f").uid(), 0);
        assert_eq!(meta("c/upper/new").uid(), 0);
        assert_eq!(std::fs::read_to_string(path("lower/f")).unwrap(), "image\n");
        assert_eq!(
            std::fs::read_to_string(path("c/upper/f")).unwrap(),
            "image\nchanged\n"
        );
    }

    /// The kernel's default for the overlay inode index, on for one test and put back when
    /// the guard goes, even when the test panics.
    struct IndexDefault(String);

    impl IndexDefault {
        const PARAM: &str = "/sys/module/overlay/parameters/index";

        fn on() -> IndexDefault {
            let old = std::fs::read_to_string(Self::PARAM).unwrap();
            std::fs::write(Self::PARAM, "Y").unwrap();
            IndexDefault(old.trim().to_string())
        }
    }

    impl Drop for IndexDefault {
        fn drop(&mut self) {
            let _ = std::fs::write(Self::PARAM, &self.0);
        }
    }

    /// Paths with the same content share an inode in the image. With the kernel's
    /// `index=on`, a copy-up keeps such hard links, and a write to one path would change
    /// the others: the mount must turn the index off.
    #[test]
    #[ignore = "needs root: dev/vm.sh test-root"]
    fn a_write_changes_only_its_own_path_under_an_index_on_default_as_root() {
        let _index = IndexDefault::on();
        // Without index=off the write shows at the other path; else this file system
        // cannot test it (the kernel falls back to no index).
        let control = write_one_read_the_other(|lower, upper, work| {
            format!("lowerdir={lower},upperdir={upper},workdir={work}")
        });
        if control == "same\n" {
            eprintln!("the kernel does not use the inode index here: skipped");
            return;
        }
        let seen = write_one_read_the_other(|lower, upper, work| {
            overlay_options(lower, None, upper, work, false)
        });
        assert_eq!(seen, "same\n");
    }

    /// Mount an overlay whose lower directory holds `a` and `b`, one inode, with the
    /// options made from the lower, upper and work directories; append to `a`; read `b`.
    fn write_one_read_the_other(options: impl Fn(&str, &str, &str) -> String) -> String {
        let tmp = tempfile::tempdir().unwrap();
        let dir = |name: &str| tmp.path().join(name);
        for name in ["lower", "upper", "work", "merged"] {
            std::fs::create_dir(dir(name)).unwrap();
        }
        std::fs::write(dir("lower").join("a"), "same\n").unwrap();
        std::fs::hard_link(dir("lower").join("a"), dir("lower").join("b")).unwrap();
        let text = |p: std::path::PathBuf| p.to_string_lossy().into_owned();
        let options = options(&text(dir("lower")), &text(dir("upper")), &text(dir("work")));
        let merged = dir("merged");
        let seen = crate::store::composefs::in_private_mount_ns(|| {
            let options = std::ffi::CString::new(options).unwrap();
            let mounted = rustix::mount::mount(
                "overlay",
                &merged,
                "overlay",
                MountFlags::empty(),
                Some(options.as_c_str()),
            );
            mounted.map_err(|e| crate::Error::io("mount", &e.into(), ""))?;
            use std::io::Write;
            std::fs::OpenOptions::new()
                .append(true)
                .open(merged.join("a"))
                .and_then(|mut f| f.write_all(b"changed\n"))
                .map_err(|e| crate::Error::io("append", &e, ""))?;
            std::fs::read_to_string(merged.join("b")).map_err(|e| crate::Error::io("read", &e, ""))
        });
        seen.unwrap()
    }

    #[test]
    fn a_copy_mounts_volumes_without_propagation() {
        use crate::volume::{Mount, MountSource, Propagation};
        // A Bidirectional bind and a new volume, as `podbag cp` of a stopped container sees them.
        let copied = for_copy(&Mount {
            source: MountSource::Bind {
                path: "/x".into(),
                propagation: Propagation::Bidirectional,
                shallow_ro: true,
            },
            target: "/data".into(),
            read_only: true,
            copy_up: true,
        });
        assert_eq!(
            copied.source,
            MountSource::Bind {
                path: "/x".into(),
                propagation: Propagation::Private,
                shallow_ro: true
            }
        );
        assert!(copied.read_only && !copied.copy_up);
    }

    #[test]
    fn a_copy_keeps_image_mounts() {
        // An image mount needs no propagation: a copy mounts it as the start does.
        let image = crate::volume::ImageView {
            digest: "sha256:ab".into(),
            lower: "/s/images/ab".into(),
            data: Some("/s/objects".into()),
            stage: "/c/image-stage".into(),
        }
        .mount("/img", "data");
        assert_eq!(for_copy(&image), image);
    }
}
