//! A container's own mounts (`-v`, `--tmpfs`, image volumes), made in the container process
//! before `pivot_root`.
//!
//! The image is untrusted: a symbolic link at a mount target may point anywhere. Targets are
//! therefore resolved inside the root filesystem (`openat2` with `RESOLVE_IN_ROOT`), missing
//! parts are created relative to directory descriptors, and mounts are attached to the
//! target's descriptor (`open_tree`, `fsmount`, `move_mount`), never to a path string.

use crate::volume::{Mount, MountSource, NfsOptions};
use crate::{Error, ErrorKind, Result};
use rustix::fs::{AtFlags, FileType, Mode, OFlags, ResolveFlags};
use rustix::mount::{
    FsMountFlags, FsOpenFlags, MountAttrFlags, MountFlags, MoveMountFlags, OpenTreeFlags,
    UnmountFlags,
};
use std::collections::{BTreeMap, VecDeque};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;

/// Make every mount under `root` (the container's root, not yet entered), parents first.
/// `label` is the container's SELinux file label, for the mounts podbag makes (image
/// mounts of composefs images); binds keep the labels of their files.
pub(super) fn mount_all(
    rootless: bool,
    root: &Path,
    mounts: &[Mount],
    prepared: &Detached,
    label: Option<&str>,
) -> Result<()> {
    if mounts.is_empty() {
        return Ok(());
    }
    let root_fd = rustix::fs::open(
        root,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|e| fail("/", e.into()))?;
    let shares = crate::vm::shares::active();
    let mut ordered: Vec<&Mount> = mounts.iter().collect();
    ordered.sort_by_key(|m| m.target.split('/').filter(|p| !p.is_empty()).count());
    for m in ordered {
        mount_one(root_fd.as_fd(), m, shares.as_deref(), prepared, label).map_err(|e| {
            super::userns_denial(rootless, Some(&e), None).unwrap_or_else(|| fail(&m.target, e))
        })?;
    }
    Ok(())
}

fn mount_one(
    root: BorrowedFd<'_>,
    m: &Mount,
    shares: Option<&[std::path::PathBuf]>,
    prepared: &Detached,
    label: Option<&str>,
) -> std::io::Result<()> {
    match &m.source {
        MountSource::Bind {
            propagation: crate::volume::Propagation::Bidirectional,
            shallow_ro,
            ..
        } => {
            let tree = prepared
                .get(&m.target)
                .ok_or_else(|| std::io::Error::other("the shared mount was not prepared"))?;
            attach_clone(root, tree.as_fd(), m, *shallow_ro)
        }
        // Made before the clone, with the pod's IDs: its source may be out of the
        // container's reach.
        MountSource::Bind { .. } | MountSource::Image { .. }
            if let Some(tree) = prepared.get(&m.target) =>
        {
            let is_file = !FileType::from_raw_mode(rustix::fs::fstat(tree)?.st_mode).is_dir();
            let target = open_target(root, &m.target, is_file)?;
            attach(tree.as_fd(), target.as_fd())
        }
        MountSource::Bind {
            path,
            propagation,
            shallow_ro,
        } => {
            let path = Path::new(path);
            // Guest paths outside its system directories are Mac binds, including
            // starts and file copies of containers created before shares changed.
            let shared_source = shares
                .filter(|_| crate::vm::shares::valid_target(path))
                .map(|roots| open_shared_source(path, roots))
                .transpose()?;
            let fd_path = shared_source
                .as_ref()
                .map(|fd| format!("/proc/self/fd/{}", fd.as_raw_fd()));
            let source = fd_path.as_deref().map(Path::new).unwrap_or(path);
            let is_file = !std::fs::metadata(source)?.is_dir();
            let target = open_target(root, &m.target, is_file)?;
            if propagation.is_private() {
                bind(source, target.as_fd(), m.read_only, !shallow_ro)
            } else {
                bind_propagated(source, target.as_fd(), m.read_only, !shallow_ro)
            }
        }
        MountSource::Volume { path, .. } => {
            let target = open_target(root, &m.target, false)?;
            if m.copy_up {
                copy_up(target.as_fd(), Path::new(path))?;
            }
            bind(Path::new(path), target.as_fd(), m.read_only, true)
        }
        MountSource::Nfs { .. } => {
            let target = open_target(root, &m.target, false)?;
            let mount = prepared
                .get(&m.target)
                .ok_or_else(|| std::io::Error::other("NFS mount was not prepared"))?;
            attach(mount.as_fd(), target.as_fd())
        }
        MountSource::Driver { .. } => Err(std::io::Error::other(
            "the volume driver has not supplied a mount path",
        )),
        MountSource::Tmpfs { options } => {
            let target = open_target(root, &m.target, false)?;
            tmpfs(options, m.read_only, target.as_fd())
        }
        MountSource::Image {
            lower,
            data,
            stage,
            sub_path,
            ..
        } => image(
            root,
            &m.target,
            lower,
            data.as_deref(),
            stage,
            sub_path,
            label,
        ),
    }
}

/// Mount attributes of every image mount: the image is only read, and never runs.
const IMAGE_ATTRS: u64 =
    MOUNT_ATTR_RDONLY | MOUNT_ATTR_NOSUID | MOUNT_ATTR_NODEV | MOUNT_ATTR_NOEXEC;

/// An image mount: `sub_path` of the image at the target. A hard-link tree (`data` None)
/// is the image root itself. EROFS metadata needs an overlay with the object store, which
/// is mounted at `stage` for a moment (in this private mount namespace) and cloned. That
/// overlay gets the SELinux file `label`, like the container's root; a tree's files keep
/// the image label `Store::label_image_files` gave them.
fn image(
    root: BorrowedFd<'_>,
    target: &str,
    lower: &str,
    data: Option<&str>,
    stage: &str,
    sub_path: &str,
    label: Option<&str>,
) -> std::io::Result<()> {
    let Some(data) = data else {
        return attach_image(root, target, Path::new(lower), sub_path);
    };
    let options = std::ffi::CString::new(super::rootfs::image_overlay_options(lower, data, label))?;
    rustix::mount::mount(
        "overlay",
        stage,
        "overlay",
        MountFlags::RDONLY | MountFlags::NOSUID | MountFlags::NODEV | MountFlags::NOEXEC,
        options.as_c_str(),
    )?;
    let attached = attach_image(root, target, Path::new(stage), sub_path);
    // The clone stays; the stage is free for the next image mount.
    let unmounted = rustix::mount::unmount(stage, UnmountFlags::DETACH);
    attached?;
    Ok(unmounted?)
}

/// An image mount for an OCI runtime, made on the host: `sub_path` of the image of
/// `source` attached read-only and noexec at `name` in the folder `dir` (made as a
/// folder or a file), as `image` makes it in a container. The runtime binds it.
pub(crate) fn image_on_host(
    dir: &Path,
    name: &str,
    source: &MountSource,
    label: Option<&str>,
) -> std::io::Result<()> {
    let MountSource::Image {
        lower,
        data,
        stage,
        sub_path,
        ..
    } = source
    else {
        return Err(std::io::Error::other("not an image mount"));
    };
    let root = rustix::fs::open(
        dir,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    image(
        root.as_fd(),
        name,
        lower,
        data.as_deref(),
        stage,
        sub_path,
        label,
    )
}

/// Clone `sub_path` of the mounted image root onto the target, read-only and noexec.
fn attach_image(
    root: BorrowedFd<'_>,
    target: &str,
    image_root: &Path,
    sub_path: &str,
) -> std::io::Result<()> {
    let source = open_in_image(image_root, sub_path)?;
    let is_file =
        FileType::from_raw_mode(rustix::fs::fstat(&source)?.st_mode) != FileType::Directory;
    let target = open_target(root, target, is_file)?;
    let tree = rustix::mount::open_tree(
        &source,
        "",
        OpenTreeFlags::OPEN_TREE_CLONE
            | OpenTreeFlags::OPEN_TREE_CLOEXEC
            | OpenTreeFlags::AT_EMPTY_PATH
            | OpenTreeFlags::AT_RECURSIVE,
    )?;
    set_attrs(tree.as_fd(), true, IMAGE_ATTRS, None)?;
    attach(tree.as_fd(), target.as_fd())
}

/// `sub_path` (the root when empty) inside the image at `root`, as an `O_PATH` descriptor.
/// The image is untrusted: its links resolve as if `root` were `/`, and never leave it.
pub(crate) fn open_in_image(root: &Path, sub_path: &str) -> std::io::Result<OwnedFd> {
    let root = rustix::fs::open(
        root,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let sub_path = if sub_path.is_empty() { "." } else { sub_path };
    Ok(rustix::fs::openat2(
        &root,
        sub_path,
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::IN_ROOT | ResolveFlags::NO_MAGICLINKS,
    )?)
}

/// Mounts opened or made before the container is cloned, by target: NFS exports, peer
/// copies of Bidirectional binds, and, in a pod's user namespace, bind and image mounts
/// with the pod's IDs.
pub(super) type Detached = BTreeMap<String, OwnedFd>;

/// Detached mounts made before the container is cloned, while this process is still root
/// of the host: the container only attaches them.
#[derive(Default)]
pub(super) struct Prepared {
    /// The container's root filesystem, with the pod's IDs; None: mounted in the container.
    pub(super) root: Option<PreparedRoot>,
    /// Mounts by target (see `Detached`).
    pub(super) mounts: Detached,
}

/// A container's root filesystem made before the clone, and where it goes.
pub(super) struct PreparedRoot {
    /// The detached mount.
    pub(super) tree: OwnedFd,
    /// The folder it is attached to (`merged`).
    pub(super) at: OwnedFd,
}

/// Open detached mounts before cloning the container. The only attachment is in the
/// container's private mount namespace.
///
/// NFS exports are opened in the engine's network namespace. Bidirectional binds are
/// copied here, in the host's mount namespace, because the container makes its `/` rslave
/// before its own mounts are made: after that no mount in it is a peer of the host's.
pub(super) fn prepare_detached(rootless: bool, mounts: &[Mount]) -> Result<Detached> {
    let mut prepared = BTreeMap::new();
    for mount in mounts {
        match &mount.source {
            MountSource::Nfs { name, options } => {
                crate::volume::require_rootful("native NFS mounts", rootless)?;
                let fd = open_nfs(options, mount.read_only).map_err(|e| {
                    Error::new(
                        ErrorKind::Runtime,
                        format!("cannot mount NFS volume {name} at {}", mount.target),
                        e.to_string(),
                        "check the NFS server, export, client kernel support and mount options",
                    )
                })?;
                prepared.insert(mount.target.clone(), fd);
            }
            MountSource::Bind {
                path,
                propagation: crate::volume::Propagation::Bidirectional,
                ..
            } => {
                crate::volume::require_rootful("mounts with Bidirectional propagation", rootless)?;
                prepared.insert(mount.target.clone(), clone_shared(path, &mount.target)?);
            }
            _ => {}
        }
    }
    Ok(prepared)
}

/// A detached recursive copy of the mount tree at `path`. A copy of a shared mount joins
/// its peer group, so mounts made below it later pass both ways. `path` must be on a
/// shared mount: podbag never changes the propagation of the host's mounts.
fn clone_shared(path: &str, target: &str) -> Result<OwnedFd> {
    let source = shared_source(path, target)?;
    rustix::mount::open_tree(
        &source,
        "",
        OpenTreeFlags::OPEN_TREE_CLONE
            | OpenTreeFlags::OPEN_TREE_CLOEXEC
            | OpenTreeFlags::AT_RECURSIVE
            | OpenTreeFlags::AT_EMPTY_PATH,
    )
    .map_err(|e| fail(target, e.into()))
}

/// Check that `path`, the host path of a Bidirectional mount at `target`, is on a shared
/// mount. An OCI runtime would make the mount anyway, cut off from the host (containerd
/// checks this too).
pub(crate) fn require_shared(path: &str, target: &str) -> Result<()> {
    shared_source(path, target).map(drop)
}

/// `path` opened (`O_PATH`) after a check that it is on a shared mount.
fn shared_source(path: &str, target: &str) -> Result<OwnedFd> {
    // Follows links, like the kubelet's view of the path.
    let source = rustix::fs::open(path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty())
        .map_err(|e| fail(target, e.into()))?;
    let id = rustix::fs::statx(
        &source,
        "",
        AtFlags::EMPTY_PATH,
        rustix::fs::StatxFlags::MNT_ID,
    )
    .map_err(|e| fail(target, e.into()))?
    .stx_mnt_id;
    let info = std::fs::read_to_string("/proc/self/mountinfo").map_err(|e| fail(target, e))?;
    match sharing(&info, id) {
        None => Err(fail(
            target,
            std::io::Error::other(format!(
                "the mount of {path} is not in /proc/self/mountinfo"
            )),
        )),
        Some((point, false)) => Err(Error::new(
            ErrorKind::InvalidInput,
            format!("cannot mount {path} at {target} with Bidirectional propagation"),
            format!("{path} is on the mount {point}, which is not shared"),
            format!(
                "make that mount shared on the host (`mount --make-shared {point}`), or use HostToContainer propagation"
            ),
        )),
        Some((_, true)) => Ok(source),
    }
}

/// The mount point (raw, with its octal escapes) of the mountinfo line for mount `id`, and
/// whether that mount is shared (a `shared:` tag among its optional fields).
fn sharing(mountinfo: &str, id: u64) -> Option<(&str, bool)> {
    mountinfo.lines().find_map(|line| {
        let mut fields = line.split(' ');
        if fields.next()?.parse::<u64>().ok()? != id {
            return None;
        }
        let point = fields.nth(3)?;
        let shared = fields
            .skip(1)
            .take_while(|f| *f != "-")
            .any(|f| f.starts_with("shared:"));
        Some((point, shared))
    })
}

/// Copies of the bind mounts whose source is a folder or a file, which show the IDs of the
/// user namespace `userns` (idmapped mounts). Made in the host's user namespace: idmapping
/// needs its privileges. Device nodes and other sources are left out. A bind with
/// propagation is refused: an idmapped copy is private, and would take the place of a
/// Bidirectional bind's peer copy (the CRI server refuses these at create already).
pub(super) fn prepare_idmapped(
    userns: BorrowedFd<'_>,
    mounts: &[Mount],
) -> Result<BTreeMap<String, OwnedFd>> {
    let mut prepared = BTreeMap::new();
    for mount in mounts {
        let MountSource::Bind {
            path,
            shallow_ro,
            propagation,
        } = &mount.source
        else {
            continue;
        };
        if !propagation.is_private() {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("cannot mount {path} at {} with propagation", mount.target),
                "in a pod's user namespace a bind is a private copy with the pod's IDs",
                "leave the propagation out, or run the container without the pod's user namespace",
            ));
        }
        let mapped = std::fs::metadata(path).and_then(|meta| {
            if !(meta.is_dir() || meta.is_file()) {
                return Ok(None);
            }
            let tree = idmapped_tree(Path::new(path), userns, true)?;
            if mount.read_only {
                set_attrs(tree.as_fd(), !shallow_ro, MOUNT_ATTR_RDONLY, None)?;
            }
            Ok(Some(tree))
        });
        match mapped {
            Ok(Some(tree)) => {
                prepared.insert(mount.target.clone(), tree);
            }
            Ok(None) => {}
            Err(e) => {
                return Err(Error::new(
                    ErrorKind::Runtime,
                    format!("cannot map the IDs of {path} for {}", mount.target),
                    e.to_string(),
                    "keep the volume on a filesystem with idmapped mounts (ext4, xfs, btrfs, tmpfs) and use Linux 6.15 or later",
                ));
            }
        }
    }
    Ok(prepared)
}

/// Image mounts with the pod's IDs, made before the clone while this process is root of
/// the host: in the pod's user namespace the container cannot mount an overlay on EROFS
/// metadata (composefs needs `trusted.*` xattrs), and an overlay mount itself cannot be
/// idmapped before Linux 7.3. Read-only, nosuid, nodev and noexec, like `image`; the
/// composefs overlay gets the SELinux file `label`, as `image` gives it.
pub(super) fn prepare_images(
    userns: BorrowedFd<'_>,
    mounts: &[Mount],
    label: Option<&str>,
) -> Result<Detached> {
    let mut prepared = BTreeMap::new();
    for mount in mounts {
        let MountSource::Image {
            digest,
            lower,
            data,
            stage,
            sub_path,
        } = &mount.source
        else {
            continue;
        };
        let tree = idmapped_image(userns, lower, data.as_deref(), stage, sub_path, label).map_err(
            |e| {
                Error::new(
                    ErrorKind::Runtime,
                    format!("cannot map the IDs of image {digest} for {}", mount.target),
                    e.to_string(),
                    "use Linux 6.15 or later",
                )
            },
        )?;
        prepared.insert(mount.target.clone(), tree);
    }
    Ok(prepared)
}

/// `sub_path` of an image as a detached mount with the IDs of `userns`. A hard-link tree is
/// cloned and idmapped. EROFS metadata is idmapped, and an overlay with the object store
/// (which only supplies contents) is made from it, as the container's root is; it is
/// attached at `stage` for a moment to take the sub path.
fn idmapped_image(
    userns: BorrowedFd<'_>,
    lower: &str,
    data: Option<&str>,
    stage: &str,
    sub_path: &str,
    label: Option<&str>,
) -> std::io::Result<OwnedFd> {
    let clone = |source: &OwnedFd| {
        rustix::mount::open_tree(
            source,
            "",
            OpenTreeFlags::OPEN_TREE_CLONE
                | OpenTreeFlags::OPEN_TREE_CLOEXEC
                | OpenTreeFlags::AT_EMPTY_PATH
                | OpenTreeFlags::AT_RECURSIVE,
        )
    };
    let Some(data) = data else {
        let tree = clone(&open_in_image(Path::new(lower), sub_path)?)?;
        set_attrs(tree.as_fd(), true, MOUNT_ATTR_IDMAP, Some(userns))?;
        set_attrs(tree.as_fd(), true, IMAGE_ATTRS, None)?;
        return Ok(tree);
    };
    let layer = idmapped_tree(Path::new(lower), userns, false)?;
    let fs = rustix::mount::fsopen("overlay", FsOpenFlags::FSOPEN_CLOEXEC)?;
    rustix::mount::fsconfig_set_string(&fs, "source", "overlay")?;
    rustix::mount::fsconfig_set_fd(&fs, "lowerdir+", layer.as_fd())?;
    rustix::mount::fsconfig_set_string(&fs, "datadir+", data)?;
    rustix::mount::fsconfig_set_string(&fs, "metacopy", "on")?;
    rustix::mount::fsconfig_set_string(&fs, "redirect_dir", "on")?;
    if let Some(label) = label {
        rustix::mount::fsconfig_set_string(&fs, "context", label)?;
    }
    rustix::mount::fsconfig_create(&fs)?;
    let overlay = rustix::mount::fsmount(
        &fs,
        FsMountFlags::FSMOUNT_CLOEXEC,
        MountAttrFlags::MOUNT_ATTR_RDONLY
            | MountAttrFlags::MOUNT_ATTR_NOSUID
            | MountAttrFlags::MOUNT_ATTR_NODEV
            | MountAttrFlags::MOUNT_ATTR_NOEXEC,
    )?;
    let at = rustix::fs::open(
        stage,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    attach(overlay.as_fd(), at.as_fd())?;
    let tree = open_in_image(Path::new(stage), sub_path).and_then(|source| {
        let tree = clone(&source)?;
        set_attrs(tree.as_fd(), true, IMAGE_ATTRS, None)?;
        Ok(tree)
    });
    // The clone stays; the stage is free for the next image mount.
    let unmounted = rustix::mount::unmount(stage, UnmountFlags::DETACH);
    let tree = tree?;
    unmounted?;
    Ok(tree)
}

/// A detached copy of the mount at `path` (with the mounts below it when `recursive`)
/// that shows the IDs of the user namespace `userns`.
pub(super) fn idmapped_tree(
    path: &Path,
    userns: BorrowedFd<'_>,
    recursive: bool,
) -> std::io::Result<OwnedFd> {
    let mut flags = OpenTreeFlags::OPEN_TREE_CLONE | OpenTreeFlags::OPEN_TREE_CLOEXEC;
    if recursive {
        flags |= OpenTreeFlags::AT_RECURSIVE;
    }
    let tree = rustix::mount::open_tree(rustix::fs::CWD, path, flags)?;
    set_attrs(tree.as_fd(), recursive, MOUNT_ATTR_IDMAP, Some(userns))?;
    Ok(tree)
}

fn open_nfs(options: &NfsOptions, read_only: bool) -> std::io::Result<OwnedFd> {
    let addr = options.resolve_address()?.to_string();
    let fs = rustix::mount::fsopen(options.fs_type(), FsOpenFlags::FSOPEN_CLOEXEC)?;
    rustix::mount::fsconfig_set_string(&fs, "source", options.source().as_str())?;
    rustix::mount::fsconfig_set_string(&fs, "addr", addr.as_str())?;
    if options.fs_type() == "nfs4" {
        // The descriptor API does not infer the NFS version from the filesystem alias.
        rustix::mount::fsconfig_set_string(&fs, "vers", "4")?;
    }
    let mut attrs = MountAttrFlags::empty();
    for option in options.parameters() {
        if set_mount_attr(&mut attrs, option) {
            continue;
        }
        match option.split_once('=') {
            Some(("addr", _)) => {}
            Some(("source", _)) => return Err(rustix::io::Errno::INVAL.into()),
            Some((key, value)) => rustix::mount::fsconfig_set_string(&fs, key, value)?,
            None => rustix::mount::fsconfig_set_flag(&fs, option)?,
        }
    }
    if read_only {
        attrs |= MountAttrFlags::MOUNT_ATTR_RDONLY;
    }
    rustix::mount::fsconfig_create(&fs)?;
    Ok(rustix::mount::fsmount(
        &fs,
        FsMountFlags::FSMOUNT_CLOEXEC,
        attrs,
    )?)
}

/// Apply a mount option that is a per-mount attribute, not a filesystem parameter (the
/// filesystem context rejects these). Returns false for every other option.
fn set_mount_attr(attrs: &mut MountAttrFlags, option: &str) -> bool {
    // The access-time mode is one field: the last of these options wins.
    let atime = |attrs: &mut MountAttrFlags, mode: MountAttrFlags| {
        *attrs -= MountAttrFlags::MOUNT_ATTR__ATIME;
        *attrs |= mode;
    };
    match option {
        "ro" => *attrs |= MountAttrFlags::MOUNT_ATTR_RDONLY,
        "rw" => *attrs -= MountAttrFlags::MOUNT_ATTR_RDONLY,
        "nosuid" => *attrs |= MountAttrFlags::MOUNT_ATTR_NOSUID,
        "suid" => *attrs -= MountAttrFlags::MOUNT_ATTR_NOSUID,
        "nodev" => *attrs |= MountAttrFlags::MOUNT_ATTR_NODEV,
        "dev" => *attrs -= MountAttrFlags::MOUNT_ATTR_NODEV,
        "noexec" => *attrs |= MountAttrFlags::MOUNT_ATTR_NOEXEC,
        "exec" => *attrs -= MountAttrFlags::MOUNT_ATTR_NOEXEC,
        "noatime" => atime(attrs, MountAttrFlags::MOUNT_ATTR_NOATIME),
        "relatime" | "atime" => atime(attrs, MountAttrFlags::MOUNT_ATTR_RELATIME),
        "strictatime" => atime(attrs, MountAttrFlags::MOUNT_ATTR_STRICTATIME),
        "nodiratime" => *attrs |= MountAttrFlags::MOUNT_ATTR_NODIRATIME,
        "diratime" => *attrs -= MountAttrFlags::MOUNT_ATTR_NODIRATIME,
        _ => return false,
    }
    true
}

fn open_shared_source(path: &Path, roots: &[std::path::PathBuf]) -> std::io::Result<OwnedFd> {
    let (root, tail) = roots
        .iter()
        .find_map(|root| path.strip_prefix(root).ok().map(|tail| (root, tail)))
        .ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "{} is outside the Mac folders shared with the VM",
                    path.display()
                ),
            )
        })?;
    let flags = OFlags::PATH | OFlags::CLOEXEC;
    let root = rustix::fs::open(
        root,
        flags | OFlags::DIRECTORY | OFlags::NOFOLLOW,
        Mode::empty(),
    )?;
    if tail.as_os_str().is_empty() {
        return Ok(root);
    }
    Ok(rustix::fs::openat2(
        root,
        tail,
        flags,
        Mode::empty(),
        ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS,
    )?)
}

fn fail(target: &str, e: std::io::Error) -> Error {
    Error::new(
        ErrorKind::Runtime,
        format!("cannot mount {target} in the container"),
        e.to_string(),
        "check the source path and that the target can be a directory in the image",
    )
}

/// How many symbolic links one target may pass through, like the kernel's limit.
const MAX_LINKS: u32 = 40;

/// Open the target inside `root`, creating what is missing (directories, or an empty file
/// as the last part when `file`). Symbolic links are followed as the container will see
/// them: an absolute link starts again at `root`, and `..` never leaves it.
fn open_target(root: BorrowedFd<'_>, target: &str, file: bool) -> std::io::Result<OwnedFd> {
    let mut todo: VecDeque<String> = target
        .split('/')
        .filter(|p| !p.is_empty())
        .map(String::from)
        .collect();
    // The resolved path so far: real directories only.
    let mut done: Vec<String> = Vec::new();
    let mut links = 0;
    while let Some(part) = todo.pop_front() {
        let last = todo.is_empty();
        match part.as_str() {
            "." => continue,
            ".." => {
                done.pop();
                continue;
            }
            _ => {}
        }
        let parent = open_resolved(root, &done, true)?;
        match rustix::fs::statat(&parent, part.as_str(), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => match FileType::from_raw_mode(st.st_mode) {
                FileType::Symlink => {
                    links += 1;
                    if links > MAX_LINKS {
                        return Err(rustix::io::Errno::LOOP.into());
                    }
                    let to = rustix::fs::readlinkat(&parent, part.as_str(), Vec::new())?;
                    let to = to.to_string_lossy().into_owned();
                    if to.starts_with('/') {
                        done.clear();
                    }
                    for p in to.split('/').filter(|p| !p.is_empty()).rev() {
                        todo.push_front(p.to_string());
                    }
                    continue;
                }
                FileType::Directory => {}
                _ if last && file => {}
                _ => return Err(rustix::io::Errno::NOTDIR.into()),
            },
            Err(rustix::io::Errno::NOENT) => {
                if last && file {
                    rustix::fs::openat(
                        &parent,
                        part.as_str(),
                        OFlags::CREATE | OFlags::WRONLY | OFlags::CLOEXEC,
                        Mode::from_raw_mode(0o644),
                    )?;
                } else {
                    match rustix::fs::mkdirat(&parent, part.as_str(), Mode::from_raw_mode(0o755)) {
                        Ok(()) | Err(rustix::io::Errno::EXIST) => {}
                        Err(e) => return Err(e.into()),
                    }
                }
            }
            Err(e) => return Err(e.into()),
        }
        done.push(part);
        if matches!(done[0].as_str(), "proc" | "sys") {
            return Err(refused(target, &done));
        }
    }
    if done.is_empty() {
        return Err(refused(target, &done));
    }
    let fd = open_resolved(root, &done, !file)?;
    // The names were checked; also check what the descriptor really is.
    const PROC_SUPER_MAGIC: i64 = 0x9fa0;
    const SYSFS_MAGIC: i64 = 0x6265_6572;
    let fs = rustix::fs::fstatfs(&fd)?;
    if matches!(fs.f_type as i64, PROC_SUPER_MAGIC | SYSFS_MAGIC) {
        return Err(refused(target, &done));
    }
    Ok(fd)
}

/// A target whose links lead to the root, /proc or /sys, which cannot hold a mount.
fn refused(target: &str, resolved: &[String]) -> std::io::Error {
    std::io::Error::other(format!(
        "{target} leads to /{} in the image, which cannot hold a mount",
        resolved.join("/")
    ))
}

/// Open a path that has no symbolic links left, inside `root` (both checked by the kernel).
fn open_resolved(root: BorrowedFd<'_>, parts: &[String], dir: bool) -> std::io::Result<OwnedFd> {
    let path = if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    };
    let mut flags = OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    if dir {
        flags |= OFlags::DIRECTORY;
    }
    let resolve = ResolveFlags::IN_ROOT | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    Ok(rustix::fs::openat2(
        root,
        path.as_str(),
        flags,
        Mode::empty(),
        resolve,
    )?)
}

/// Bind `source` (recursively) onto the target descriptor, read-only if asked.
fn bind(
    source: &Path,
    target: BorrowedFd<'_>,
    read_only: bool,
    recursive: bool,
) -> std::io::Result<()> {
    let tree = rustix::mount::open_tree(
        rustix::fs::CWD,
        source,
        OpenTreeFlags::OPEN_TREE_CLONE
            | OpenTreeFlags::OPEN_TREE_CLOEXEC
            | OpenTreeFlags::AT_RECURSIVE,
    )?;
    if read_only {
        set_read_only(tree.as_fd(), recursive)?;
    }
    attach(tree.as_fd(), target)
}

/// A bind mount that keeps receiving the host's mounts below `source`: made with
/// mount(2), so the new mount is a slave of the host's mount (the root is a slave, see
/// `enter_rootfs`), not a private copy as with `open_tree`. The target descriptor names the
/// place; it was resolved inside the root.
fn bind_propagated(
    source: &Path,
    target: BorrowedFd<'_>,
    read_only: bool,
    recursive: bool,
) -> std::io::Result<()> {
    let at = format!("/proc/self/fd/{}", target.as_raw_fd());
    // Where the descriptor is, before the mount covers it: reopened below for the new mount.
    let place = std::fs::read_link(&at)?;
    rustix::mount::mount_bind_recursive(source, at.as_str())?;
    if read_only {
        let mounted = rustix::fs::open(
            &place,
            OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        )?;
        set_read_only(mounted.as_fd(), recursive)?;
    }
    Ok(())
}

/// Attach a peer copy of a shared host mount (from `prepare_detached`) at the target. The
/// copy keeps its peer group, so mounts below it pass both ways.
fn attach_clone(
    root: BorrowedFd<'_>,
    tree: BorrowedFd<'_>,
    m: &Mount,
    shallow_ro: bool,
) -> std::io::Result<()> {
    let is_file = FileType::from_raw_mode(rustix::fs::fstat(tree)?.st_mode) != FileType::Directory;
    let target = open_target(root, &m.target, is_file)?;
    if m.read_only {
        set_read_only(tree, !shallow_ro)?;
    }
    attach(tree, target.as_fd())
}

/// A new tmpfs with `options` (file system options and mount flags), attached to the target.
fn tmpfs(options: &str, read_only: bool, target: BorrowedFd<'_>) -> std::io::Result<()> {
    let fs = rustix::mount::fsopen("tmpfs", FsOpenFlags::FSOPEN_CLOEXEC)?;
    // Shown as the device in /proc/mounts, as with Docker.
    rustix::mount::fsconfig_set_string(&fs, "source", "tmpfs")?;
    let mut attrs = MountAttrFlags::empty();
    if read_only {
        attrs |= MountAttrFlags::MOUNT_ATTR_RDONLY;
    }
    for option in options.split(',').filter(|o| !o.is_empty()) {
        match option {
            "ro" => attrs |= MountAttrFlags::MOUNT_ATTR_RDONLY,
            "rw" => attrs -= MountAttrFlags::MOUNT_ATTR_RDONLY,
            "nosuid" => attrs |= MountAttrFlags::MOUNT_ATTR_NOSUID,
            "suid" => attrs -= MountAttrFlags::MOUNT_ATTR_NOSUID,
            "nodev" => attrs |= MountAttrFlags::MOUNT_ATTR_NODEV,
            "dev" => attrs -= MountAttrFlags::MOUNT_ATTR_NODEV,
            "noexec" => attrs |= MountAttrFlags::MOUNT_ATTR_NOEXEC,
            "exec" => attrs -= MountAttrFlags::MOUNT_ATTR_NOEXEC,
            _ => match option.split_once('=') {
                Some((key, value)) => rustix::mount::fsconfig_set_string(&fs, key, value)?,
                None => return Err(rustix::io::Errno::INVAL.into()),
            },
        }
    }
    rustix::mount::fsconfig_create(&fs)?;
    let mount = rustix::mount::fsmount(&fs, FsMountFlags::FSMOUNT_CLOEXEC, attrs)?;
    attach(mount.as_fd(), target)
}

pub(super) fn attach(mount: BorrowedFd<'_>, target: BorrowedFd<'_>) -> std::io::Result<()> {
    Ok(rustix::mount::move_mount(
        mount,
        "",
        target,
        "",
        MoveMountFlags::MOVE_MOUNT_F_EMPTY_PATH | MoveMountFlags::MOVE_MOUNT_T_EMPTY_PATH,
    )?)
}

const MOUNT_ATTR_RDONLY: u64 = 0x1;
const MOUNT_ATTR_NOSUID: u64 = 0x2;
const MOUNT_ATTR_NODEV: u64 = 0x4;
const MOUNT_ATTR_NOEXEC: u64 = 0x8;
const MOUNT_ATTR_IDMAP: u64 = 0x0010_0000;

/// mount_setattr(AT_EMPTY_PATH | AT_RECURSIVE, MOUNT_ATTR_RDONLY) on a detached tree.
fn set_read_only(tree: BorrowedFd<'_>, recursive: bool) -> std::io::Result<()> {
    set_attrs(tree, recursive, MOUNT_ATTR_RDONLY, None)
}

/// mount_setattr(AT_EMPTY_PATH [| AT_RECURSIVE]) setting `attr_set` on a detached tree;
/// `userns` goes with `MOUNT_ATTR_IDMAP`.
fn set_attrs(
    tree: BorrowedFd<'_>,
    recursive: bool,
    attr_set: u64,
    userns: Option<BorrowedFd<'_>>,
) -> std::io::Result<()> {
    let recursive = if recursive { libc::AT_RECURSIVE } else { 0 };
    #[repr(C)]
    struct MountAttr {
        attr_set: u64,
        attr_clr: u64,
        propagation: u64,
        userns_fd: u64,
    }
    let attr = MountAttr {
        attr_set,
        attr_clr: 0,
        propagation: 0,
        userns_fd: userns.map_or(0, |fd| fd.as_raw_fd() as u64),
    };
    // SAFETY: a valid descriptor, an empty NUL-terminated path, and a correctly sized struct.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_mount_setattr,
            tree.as_raw_fd(),
            c"".as_ptr(),
            (libc::AT_EMPTY_PATH | recursive) as libc::c_uint,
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

/// Fill an empty volume with the image's files at the target (Docker's first-use copy):
/// owners, modes and symbolic links are kept; device files and sockets are skipped.
/// Another container may share the volume and plant links in it at any moment, so the
/// copy works through directory descriptors and never follows or overwrites anything
/// in the volume.
fn copy_up(target: BorrowedFd<'_>, volume: &Path) -> std::io::Result<()> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let to = rustix::fs::open(volume, flags, Mode::empty())?;
    if has_entries(to.as_fd())? {
        return Ok(()); // Filled meanwhile, or not new.
    }
    let from = rustix::fs::openat(target, ".", flags, Mode::empty())?;
    copy_tree(from.as_fd(), to.as_fd())?;
    let st = rustix::fs::fstat(&from)?;
    set_owner_and_mode(to.as_fd(), &st)
}

fn has_entries(dir: BorrowedFd<'_>) -> std::io::Result<bool> {
    let mut entries = rustix::fs::Dir::read_from(dir)?;
    while let Some(entry) = entries.read() {
        let name = entry?.file_name().to_bytes().to_vec();
        if name != b"." && name != b".." {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Copy the contents of directory `from` into directory `to`. A name that already exists
/// in `to` is skipped, not entered or overwritten.
fn copy_tree(from: BorrowedFd<'_>, to: BorrowedFd<'_>) -> std::io::Result<()> {
    use rustix::io::Errno;
    let open_dir = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mut entries = rustix::fs::Dir::read_from(from)?;
    while let Some(entry) = entries.read() {
        let entry = entry?;
        let name = entry.file_name();
        if name == c"." || name == c".." {
            continue;
        }
        let st = rustix::fs::statat(from, name, AtFlags::SYMLINK_NOFOLLOW)?;
        match FileType::from_raw_mode(st.st_mode) {
            FileType::Symlink => {
                let link = rustix::fs::readlinkat(from, name, Vec::new())?;
                match rustix::fs::symlinkat(link.as_c_str(), to, name) {
                    Err(Errno::EXIST) => continue,
                    r => r?,
                }
                // SAFETY: a valid directory descriptor and a NUL-terminated name.
                let rc = unsafe {
                    libc::fchownat(
                        to.as_raw_fd(),
                        name.as_ptr(),
                        st.st_uid,
                        st.st_gid,
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
                if rc != 0 {
                    return Err(std::io::Error::last_os_error());
                }
            }
            FileType::Directory => {
                match rustix::fs::mkdirat(to, name, Mode::from_raw_mode(0o700)) {
                    Err(Errno::EXIST) => continue,
                    r => r?,
                }
                let sub_from = rustix::fs::openat(from, name, open_dir, Mode::empty())?;
                let sub_to = rustix::fs::openat(to, name, open_dir, Mode::empty())?;
                copy_tree(sub_from.as_fd(), sub_to.as_fd())?;
                set_owner_and_mode(sub_to.as_fd(), &st)?;
            }
            FileType::RegularFile => {
                let create = OFlags::CREATE
                    | OFlags::EXCL
                    | OFlags::WRONLY
                    | OFlags::NOFOLLOW
                    | OFlags::CLOEXEC;
                let dst = match rustix::fs::openat(to, name, create, Mode::from_raw_mode(0o600)) {
                    Err(Errno::EXIST) => continue,
                    r => r?,
                };
                let src = rustix::fs::openat(
                    from,
                    name,
                    OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                    Mode::empty(),
                )?;
                let mut out = std::fs::File::from(dst);
                std::io::copy(&mut std::fs::File::from(src), &mut out)?;
                set_owner_and_mode(out.as_fd(), &st)?;
            }
            _ => continue,
        }
    }
    Ok(())
}

/// Owner first, then mode: changing the owner clears set-user-ID bits.
fn set_owner_and_mode(fd: BorrowedFd<'_>, st: &rustix::fs::Stat) -> std::io::Result<()> {
    // SAFETY: plain system calls on a valid descriptor.
    unsafe {
        if libc::fchown(fd.as_raw_fd(), st.st_uid, st.st_gid) != 0
            || libc::fchmod(fd.as_raw_fd(), st.st_mode & 0o7777) != 0
        {
            return Err(std::io::Error::last_os_error());
        }
    }
    Ok(())
}

/// Run `f` in a new thread whose file system IDs are `id` (user and group): it acts on
/// files as that host user, without capabilities (tests only).
#[cfg(test)]
pub(super) fn as_fs_ids<T: Send>(id: u32, f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|s| {
        s.spawn(|| {
            // SAFETY: raw setfsgid and setfsuid change only this thread's credentials.
            unsafe {
                libc::syscall(libc::SYS_setfsgid, id);
                libc::syscall(libc::SYS_setfsuid, id);
            }
            f()
        })
        .join()
        .unwrap()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    const HOST: u32 = 2_621_440;

    fn pod_maps() -> crate::idmap::IdMaps {
        let range = crate::idmap::IdRange {
            container: 0,
            host: HOST,
            length: 65_536,
        };
        crate::idmap::IdMaps {
            uids: vec![range],
            gids: vec![range],
        }
    }

    #[test]
    #[ignore = "needs root: dev/vm.sh test-root"]
    fn an_idmapped_bind_shows_and_writes_container_ids_as_root() {
        let userns = crate::idmap::test_user_ns(&pod_maps());
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let dir = |name: &str| tmp.path().join(name);
        for name in ["folder", "tmpfs", "at", "ro"] {
            std::fs::create_dir(dir(name)).unwrap();
        }
        crate::store::composefs::in_private_mount_ns(|| {
            rustix::mount::mount(
                "tmpfs",
                dir("tmpfs"),
                "tmpfs",
                rustix::mount::MountFlags::empty(),
                Some(c"mode=0755"),
            )
            .unwrap();
            for src in [dir("folder"), dir("tmpfs")] {
                std::fs::write(src.join("f"), "f\n").unwrap();
                std::fs::write(src.join("g"), "g\n").unwrap();
                std::os::unix::fs::chown(src.join("g"), Some(1000), Some(1000)).unwrap();
                let mount = |read_only| Mount {
                    source: MountSource::Bind {
                        path: src.to_string_lossy().into_owned(),
                        propagation: crate::volume::Propagation::Private,
                        shallow_ro: false,
                    },
                    target: "/data".into(),
                    read_only,
                    copy_up: false,
                };
                let prepared = prepare_idmapped(userns.as_fd(), &[mount(false)]).unwrap();
                attach(prepared["/data"].as_fd(), open_dir(&dir("at")).as_fd()).unwrap();
                let at = dir("at");
                assert_eq!(std::fs::metadata(at.join("f")).unwrap().uid(), HOST);
                assert_eq!(std::fs::metadata(at.join("g")).unwrap().uid(), HOST + 1000);
                as_fs_ids(HOST, || std::fs::write(at.join("new"), "new\n")).unwrap();
                assert_eq!(std::fs::metadata(src.join("new")).unwrap().uid(), 0);
                rustix::mount::unmount(&at, rustix::mount::UnmountFlags::DETACH).unwrap();

                let prepared = prepare_idmapped(userns.as_fd(), &[mount(true)]).unwrap();
                attach(prepared["/data"].as_fd(), open_dir(&dir("ro")).as_fd()).unwrap();
                let refused = std::fs::write(dir("ro").join("other"), "x").unwrap_err();
                assert_eq!(refused.raw_os_error(), Some(libc::EROFS));
                rustix::mount::unmount(dir("ro"), rustix::mount::UnmountFlags::DETACH).unwrap();
            }
            Ok(())
        })
        .unwrap();
    }

    fn open_dir(path: &Path) -> OwnedFd {
        rustix::fs::open(path, OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty()).unwrap()
    }

    /// The path a descriptor names, read back from /proc.
    fn path_of(fd: &OwnedFd) -> std::path::PathBuf {
        std::fs::read_link(format!("/proc/self/fd/{}", fd.as_raw_fd())).unwrap()
    }

    /// Links in an untrusted image resolve inside it, never on the host.
    #[test]
    fn open_in_image_stays_in_the_image() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("data")).unwrap();
        std::fs::write(root.join("data/hello.txt"), "hello\n").unwrap();
        std::os::unix::fs::symlink("/data", root.join("abs")).unwrap();
        std::os::unix::fs::symlink("../../../..", root.join("up")).unwrap();
        std::os::unix::fs::symlink("/", root.join("etc")).unwrap();

        assert_eq!(path_of(&open_in_image(&root, "").unwrap()), root);
        assert_eq!(path_of(&open_in_image(&root, "up").unwrap()), root);
        assert_eq!(
            path_of(&open_in_image(&root, "abs/hello.txt").unwrap()),
            root.join("data/hello.txt")
        );
        assert_eq!(path_of(&open_in_image(&root, "etc").unwrap()), root);
        assert_eq!(
            open_in_image(&root, "missing").unwrap_err().kind(),
            std::io::ErrorKind::NotFound
        );
    }

    /// Another container sharing the volume planted links where the copy will write.
    #[test]
    fn copy_does_not_follow_links_in_the_volume() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
        std::fs::create_dir_all(src.join("d")).unwrap();
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(src.join("name"), "img").unwrap();
        std::fs::write(src.join("d/f"), "inner").unwrap();
        std::fs::set_permissions(src.join("name"), std::fs::Permissions::from_mode(0o4755))
            .unwrap();
        let outside = tmp.path().join("outside");
        std::fs::write(&outside, "orig").unwrap();
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o600)).unwrap();
        let outdir = tmp.path().join("outdir");
        std::fs::create_dir(&outdir).unwrap();
        std::os::unix::fs::symlink(&outside, dst.join("name")).unwrap();
        std::os::unix::fs::symlink(&outdir, dst.join("d")).unwrap();

        copy_tree(open_dir(&src).as_fd(), open_dir(&dst).as_fd()).unwrap();

        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "orig");
        let mode = std::fs::metadata(&outside).unwrap().permissions().mode() & 0o7777;
        assert_eq!(mode, 0o600);
        assert!(!outdir.join("f").exists(), "wrote through a planted link");
    }

    /// The filesystem context rejects access-time options, so they must become attributes.
    #[test]
    fn access_time_options_are_mount_attributes() {
        let attrs = |options: &[&str]| {
            let mut attrs = MountAttrFlags::empty();
            for option in options {
                assert!(set_mount_attr(&mut attrs, option), "{option}");
            }
            attrs
        };
        assert_eq!(attrs(&["noatime"]), MountAttrFlags::MOUNT_ATTR_NOATIME);
        assert_eq!(
            attrs(&["noatime", "strictatime"]),
            MountAttrFlags::MOUNT_ATTR_STRICTATIME
        );
        assert_eq!(attrs(&["strictatime", "relatime"]), MountAttrFlags::empty());
        assert_eq!(attrs(&["noatime", "atime"]), MountAttrFlags::empty());
        assert_eq!(
            attrs(&["nosuid", "nodiratime", "noatime"]),
            MountAttrFlags::MOUNT_ATTR_NOSUID
                | MountAttrFlags::MOUNT_ATTR_NODIRATIME
                | MountAttrFlags::MOUNT_ATTR_NOATIME
        );
        assert_eq!(attrs(&["nodiratime", "diratime"]), MountAttrFlags::empty());
        let mut other = MountAttrFlags::empty();
        assert!(!set_mount_attr(&mut other, "vers=4"));
        assert!(!set_mount_attr(&mut other, "hard"));
    }

    #[test]
    fn copy_keeps_files_links_and_modes() {
        let tmp = tempfile::tempdir().unwrap();
        let (src, dst) = (tmp.path().join("src"), tmp.path().join("dst"));
        std::fs::create_dir_all(src.join("d")).unwrap();
        std::fs::create_dir(&dst).unwrap();
        std::fs::write(src.join("d/f"), "inner").unwrap();
        std::fs::set_permissions(src.join("d/f"), std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink("d/f", src.join("link")).unwrap();

        copy_tree(open_dir(&src).as_fd(), open_dir(&dst).as_fd()).unwrap();

        assert_eq!(std::fs::read_to_string(dst.join("d/f")).unwrap(), "inner");
        let mode = std::fs::metadata(dst.join("d/f"))
            .unwrap()
            .permissions()
            .mode()
            & 0o7777;
        assert_eq!(mode, 0o640);
        assert_eq!(
            std::fs::read_link(dst.join("link")).unwrap(),
            Path::new("d/f")
        );
    }

    fn bidirectional(path: &str, target: &str) -> Mount {
        Mount {
            source: MountSource::Bind {
                path: path.into(),
                propagation: crate::volume::Propagation::Bidirectional,
                shallow_ro: false,
            },
            target: target.into(),
            read_only: false,
            copy_up: false,
        }
    }

    #[test]
    fn sharing_finds_the_mount_point_and_whether_it_is_shared() {
        let info = "\
22 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw
40 22 0:35 / /var/lib/kubelet rw,relatime shared:12 master:3 - tmpfs tmpfs rw
41 22 0:36 / /mnt/slave rw,relatime master:5 - tmpfs tmpfs rw
42 22 0:37 / /mnt/private rw,relatime - tmpfs tmpfs rw
43 22 0:38 / /mnt/a\\040b rw shared:7 - tmpfs tmpfs rw";
        assert_eq!(sharing(info, 22), Some(("/", true)));
        assert_eq!(sharing(info, 40), Some(("/var/lib/kubelet", true)));
        assert_eq!(sharing(info, 41), Some(("/mnt/slave", false)));
        assert_eq!(sharing(info, 42), Some(("/mnt/private", false)));
        assert_eq!(sharing(info, 43), Some(("/mnt/a\\040b", true)));
        assert_eq!(sharing(info, 4), None);
    }

    #[test]
    fn bidirectional_mounts_need_a_rootful_engine() {
        let err = prepare_detached(true, &[bidirectional("/tmp", "/data")]).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Unsupported);
    }

    /// Unmounts its paths (lazily, in order) when the test ends, even if it fails.
    struct Unmount(Vec<std::path::PathBuf>);

    impl Drop for Unmount {
        fn drop(&mut self) {
            for path in &self.0 {
                let _ = rustix::mount::unmount(path, rustix::mount::UnmountFlags::DETACH);
            }
        }
    }

    /// A directory bound onto itself, with its own propagation (the test's mount, not the
    /// host's).
    fn own_mount(path: &Path, propagation: rustix::mount::MountPropagationFlags) {
        std::fs::create_dir_all(path).unwrap();
        rustix::mount::mount_bind(path, path).unwrap();
        rustix::mount::mount_change(path, propagation).unwrap();
    }

    fn mount_points() -> Vec<String> {
        std::fs::read_to_string("/proc/self/mountinfo")
            .unwrap()
            .lines()
            .filter_map(|line| line.split(' ').nth(4).map(String::from))
            .collect()
    }

    #[test]
    #[ignore = "needs root: dev/vm.sh test-root"]
    fn a_bidirectional_clone_sends_mounts_to_the_host_as_root() {
        use rustix::mount::{MountFlags, MountPropagationFlags};
        let tmp = tempfile::tempdir().unwrap();
        let (src, stage) = (tmp.path().join("src"), tmp.path().join("stage"));
        std::fs::create_dir(&stage).unwrap();
        let _guard = Unmount(vec![src.join("inner"), src.clone()]);
        own_mount(&src, MountPropagationFlags::SHARED);

        let detached =
            prepare_detached(false, &[bidirectional(src.to_str().unwrap(), "/data")]).unwrap();

        // The container's order: its own namespace, `/` rslave, a staging mount, then the
        // copy attached inside it.
        std::thread::scope(|s| {
            s.spawn(|| {
                // SAFETY: a mount namespace only; no descriptor table is unshared.
                unsafe { rustix::thread::unshare_unsafe(rustix::thread::UnshareFlags::NEWNS) }
                    .unwrap();
                rustix::mount::mount_change(
                    "/",
                    MountPropagationFlags::REC | MountPropagationFlags::DOWNSTREAM,
                )
                .unwrap();
                rustix::mount::mount("tmpfs", &stage, "tmpfs", MountFlags::empty(), None).unwrap();
                let data = stage.join("data");
                std::fs::create_dir(&data).unwrap();
                let at = rustix::fs::open(
                    &data,
                    OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
                    Mode::empty(),
                )
                .unwrap();
                attach(detached["/data"].as_fd(), at.as_fd()).unwrap();
                let inner = data.join("inner");
                std::fs::create_dir(&inner).unwrap();
                rustix::mount::mount("tmpfs", &inner, "tmpfs", MountFlags::empty(), None).unwrap();
                std::fs::write(inner.join("file"), "hello").unwrap();
                // No unmount here: it would propagate to the host. The namespace goes
                // with the thread, and that does not propagate.
            })
            .join()
            .unwrap();
        });

        assert_eq!(
            std::fs::read_to_string(src.join("inner/file")).unwrap(),
            "hello"
        );
        let stage = stage.to_str().unwrap();
        assert!(
            !mount_points().iter().any(|p| p == stage),
            "the staging mount reached the host"
        );
    }

    #[test]
    #[ignore = "needs root: dev/vm.sh test-root"]
    fn a_bidirectional_mount_needs_a_shared_source_as_root() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("p");
        let _guard = Unmount(vec![p.clone()]);
        own_mount(&p, rustix::mount::MountPropagationFlags::PRIVATE);

        let err =
            prepare_detached(false, &[bidirectional(p.to_str().unwrap(), "/data")]).unwrap_err();

        assert_eq!(err.kind, ErrorKind::InvalidInput);
        let text = err.to_string();
        assert!(text.contains("which is not shared"), "{text}");
        assert!(text.contains(p.to_str().unwrap()), "{text}");
    }

    #[test]
    fn idmapped_binds_refuse_propagation() {
        let userns = std::fs::File::open("/proc/self/ns/user").unwrap();
        let tmp = tempfile::tempdir().unwrap();
        for propagation in [
            crate::volume::Propagation::Bidirectional,
            crate::volume::Propagation::HostToContainer,
        ] {
            let m = Mount {
                source: MountSource::Bind {
                    path: tmp.path().display().to_string(),
                    propagation,
                    shallow_ro: false,
                },
                target: "/data".into(),
                read_only: false,
                copy_up: false,
            };
            // Refused before any idmapping: a peer copy of the same target is never
            // replaced by a private one.
            let Err(err) = prepare_idmapped(userns.as_fd(), &[m]) else {
                panic!("a bind with propagation was idmapped");
            };
            assert_eq!(err.kind, ErrorKind::Unsupported, "{err:?}");
            assert!(err.what.contains("/data with propagation"), "{err:?}");
        }
    }
}
