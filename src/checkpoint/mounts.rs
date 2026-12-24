//! The container's mounts that CRIU must treat as external: binds from the host, found by
//! comparing the container's `/proc/<pid>/mountinfo` with the host's.

use crate::{Error, ErrorKind, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// One line of `/proc/<pid>/mountinfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MountInfo {
    /// The mount ID.
    pub id: u32,
    /// The parent mount's ID.
    pub parent: u32,
    /// The device (`major:minor`) of the file system.
    pub dev: (u32, u32),
    /// The path in the file system that is mounted here.
    pub root: String,
    /// Where it is mounted.
    pub mount_point: String,
    /// The file system type.
    pub fs_type: String,
}

/// A mount of the checkpointed container that came from outside (podbag.json).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ExternalMount {
    /// The mount's path in the container (CRIU's `ext_mnt` key).
    pub key: String,
    /// Where it came from on the host at the dump.
    pub source: String,
    /// It is a directory (else a file).
    pub dir: bool,
    /// The container's settings asked for it (a mount target or a device).
    pub from_spec: bool,
}

/// Read mountinfo text. Lines that do not parse are skipped.
pub fn parse(text: &str) -> Vec<MountInfo> {
    text.lines().filter_map(parse_line).collect()
}

fn parse_line(line: &str) -> Option<MountInfo> {
    let fields: Vec<&str> = line.split(' ').collect();
    let dash = fields.iter().position(|f| *f == "-")?;
    let (major, minor) = fields.get(2)?.split_once(':')?;
    Some(MountInfo {
        id: fields.first()?.parse().ok()?,
        parent: fields.get(1)?.parse().ok()?,
        dev: (major.parse().ok()?, minor.parse().ok()?),
        root: unescape(fields.get(3)?),
        mount_point: unescape(fields.get(4)?),
        fs_type: fields.get(dash + 1)?.to_string(),
    })
}

/// Undo the kernel's octal escapes (`\040` space, `\011` tab, `\012` newline, `\134` `\`).
fn unescape(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut rest = field;
    while let Some(at) = rest.find('\\') {
        out.push_str(&rest[..at]);
        let code = rest.get(at + 1..at + 4);
        match code.and_then(|c| u8::from_str_radix(c, 8).ok()) {
            Some(b) => {
                out.push(b as char);
                rest = &rest[at + 4..];
            }
            None => {
                out.push('\\');
                rest = &rest[at + 1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// File systems that CRIU makes again itself.
const OWN_TYPES: &[&str] = &["proc", "sysfs", "devpts", "mqueue", "cgroup2", "cgroup"];

/// The container's mounts that are binds from the host: `(container path, host path)`, in
/// mount order. The container's own file systems (its root, proc, sysfs, its own tmpfs
/// mounts, …) are left to CRIU. The mounts at the paths in `given` (image volumes) are
/// external too, and a restore takes them from the new container's settings: one whose
/// file system is mounted nowhere on the host (a composefs image) gets an empty host path.
pub fn externals(
    container: &[MountInfo],
    host: &[MountInfo],
    given: &[&str],
) -> Result<Vec<(String, String)>> {
    let mut found: Vec<(String, String)> = Vec::new();
    for m in container {
        if m.mount_point == "/" || OWN_TYPES.contains(&m.fs_type.as_str()) {
            continue;
        }
        let from = host
            .iter()
            .filter(|h| h.dev == m.dev && under(&m.root, &h.root))
            .max_by_key(|h| h.root.len());
        let Some(from) = from else {
            if given.contains(&m.mount_point.as_str()) {
                found.push((m.mount_point.clone(), String::new()));
                continue;
            }
            if m.fs_type == "tmpfs" {
                continue;
            }
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("cannot checkpoint a mount at {}", m.mount_point),
                "its file system is mounted nowhere on the host",
                "run the container without this mount",
            ));
        };
        let rest = m.root[from.root.len()..].trim_start_matches('/');
        let source = if rest.is_empty() {
            from.mount_point.clone()
        } else {
            Path::new(&from.mount_point)
                .join(rest)
                .to_string_lossy()
                .into_owned()
        };
        if found.iter().any(|(key, _)| *key == m.mount_point) {
            return Err(Error::new(
                ErrorKind::Unsupported,
                format!("two mounts at {}", m.mount_point),
                "CRIU names external mounts by their path in the container",
                "run the container with one mount at this path",
            ));
        }
        found.push((m.mount_point.clone(), source));
    }
    Ok(found)
}

/// `path` is `prefix` or below it, by whole path components.
fn under(path: &str, prefix: &str) -> bool {
    prefix == "/"
        || path == prefix
        || path
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A CRI container's mountinfo (`crictl exec … cat /proc/1/mountinfo`), trimmed, with a
    /// kubelet service-account token volume and a masked /proc/kcore.
    const CONTAINER: &str = "\
757 616 0:120 / / rw,relatime - overlay overlay rw,lowerdir=/run/podbag/images/bd44::/var/lib/podbag/store/objects,upperdir=/var/lib/podbag/containers/884e/upper,workdir=/var/lib/podbag/containers/884e/work
758 757 0:123 / /proc rw,nosuid,nodev,noexec,relatime - proc proc rw
759 758 0:7 /null /proc/kcore rw,nosuid - devtmpfs devtmpfs rw,size=5466888k,nr_inodes=1366722,mode=755,inode64
760 757 0:124 / /dev rw,nosuid,relatime - tmpfs tmpfs rw,mode=755,inode64
761 760 0:7 /null /dev/null rw,nosuid - devtmpfs devtmpfs rw,size=5466888k,nr_inodes=1366722,mode=755,inode64
766 760 0:7 /tty /dev/tty rw,nosuid - devtmpfs devtmpfs rw,size=5466888k,nr_inodes=1366722,mode=755,inode64
767 760 0:125 / /dev/pts rw,nosuid,noexec,relatime - devpts devpts rw,mode=620,ptmxmode=666
768 760 0:126 / /dev/shm rw,nosuid,nodev,relatime - tmpfs shm rw,inode64
769 760 0:64 / /dev/mqueue rw,nosuid,nodev,noexec,relatime - mqueue mqueue rw
770 757 0:27 / /sys ro,nosuid,nodev,noexec,relatime - sysfs sysfs rw
771 770 0:127 / /sys/fs/cgroup ro,nosuid,nodev,noexec,relatime - tmpfs tmpfs rw,size=0k,mode=755,inode64
772 771 0:31 /podbag/884e /sys/fs/cgroup ro,nosuid,nodev,noexec,relatime - cgroup2 cgroup2 rw,nsdelegate,memory_recursiveprot
773 757 253:1 /srv/data /data rw,relatime - ext4 /dev/vda1 rw,discard,errors=remount-ro,commit=30
774 757 253:1 /var/lib/podbag/containers/884e/hosts /etc/hosts rw,relatime - ext4 /dev/vda1 rw,discard,errors=remount-ro,commit=30
775 757 253:1 /var/lib/podbag/cri/sandboxes/9793/hostname /etc/hostname rw,relatime - ext4 /dev/vda1 rw,discard,errors=remount-ro,commit=30
777 757 253:1 /var/lib/podbag/cri/sandboxes/9793/resolv.conf /etc/resolv.conf rw,relatime - ext4 /dev/vda1 rw,discard,errors=remount-ro,commit=30
778 768 0:77 / /dev/shm rw,nosuid,nodev,noexec,relatime - tmpfs shm rw,size=65536k,inode64
779 757 0:90 / /var/run/secrets/kubernetes.io/serviceaccount ro,relatime - tmpfs tmpfs rw,size=12176k,inode64,noswap
";

    /// The host's /proc/self/mountinfo, trimmed.
    const HOST: &str = "\
35 49 0:30 / /run rw,nosuid,nodev shared:13 - tmpfs tmpfs rw,size=2442344k,mode=755,inode64
49 1 253:1 / / rw,relatime shared:1 - ext4 /dev/vda1 rw,discard,errors=remount-ro,commit=30
42 49 0:7 / /dev rw,nosuid shared:2 - devtmpfs devtmpfs rw,size=5466888k,nr_inodes=1366722,mode=755,inode64
43 42 0:28 / /dev/shm rw,nosuid,nodev shared:3 - tmpfs tmpfs rw,inode64,usrquota
44 42 0:29 / /dev/pts rw,nosuid,noexec,relatime shared:4 - devpts devpts rw,gid=5,mode=600,ptmxmode=000
45 49 0:27 / /sys rw,nosuid,nodev,noexec,relatime shared:5 - sysfs sysfs rw
48 45 0:31 / /sys/fs/cgroup rw,nosuid,nodev,noexec,relatime shared:7 - cgroup2 cgroup2 rw,nsdelegate,memory_recursiveprot
54 49 0:26 / /proc rw,nosuid,nodev,noexec,relatime shared:12 - proc proc rw
33 42 0:25 / /dev/mqueue rw,nosuid,nodev,noexec,relatime shared:16 - mqueue mqueue rw
37 49 0:37 / /tmp rw,nosuid,nodev shared:19 - tmpfs tmpfs rw,nr_inodes=1048576,inode64,usrquota
120 35 0:5 ipc:[4026532484] /run/podbag/cri/ns/9793/ipc rw shared:47 - nsfs nsfs rw
336 35 0:77 / /run/podbag/cri/ns/9793/shm rw,nosuid,nodev,noexec,relatime shared:301 - tmpfs shm rw,size=65536k,inode64
345 35 7:0 / /run/podbag/images/bd44 ro,relatime shared:309 - erofs /dev/loop0 ro,user_xattr,acl
401 49 0:90 / /var/lib/kubelet/pods/u/volumes/kubernetes.io~projected/token rw,relatime shared:400 - tmpfs tmpfs rw,size=12176k,inode64,noswap
";

    fn found() -> Vec<(String, String)> {
        externals(&parse(CONTAINER), &parse(HOST), &[]).unwrap()
    }

    fn source(key: &str) -> Option<String> {
        found().into_iter().find(|(k, _)| k == key).map(|(_, s)| s)
    }

    #[test]
    fn masked_files_come_from_dev_null() {
        assert_eq!(source("/proc/kcore").as_deref(), Some("/dev/null"));
        assert_eq!(source("/dev/tty").as_deref(), Some("/dev/tty"));
    }

    #[test]
    fn pod_files_come_from_their_host_paths() {
        assert_eq!(
            source("/etc/hostname").as_deref(),
            Some("/var/lib/podbag/cri/sandboxes/9793/hostname")
        );
        assert_eq!(source("/data").as_deref(), Some("/srv/data"));
        assert_eq!(
            source("/dev/shm").as_deref(),
            Some("/run/podbag/cri/ns/9793/shm")
        );
    }

    #[test]
    fn kubelet_volumes_on_tmpfs_are_external() {
        assert_eq!(
            source("/var/run/secrets/kubernetes.io/serviceaccount").as_deref(),
            Some("/var/lib/kubelet/pods/u/volumes/kubernetes.io~projected/token")
        );
    }

    #[test]
    fn own_mounts_are_left_to_criu() {
        let keys: Vec<String> = found().into_iter().map(|(k, _)| k).collect();
        for own in [
            "/",
            "/proc",
            "/dev",
            "/dev/pts",
            "/dev/mqueue",
            "/sys",
            "/sys/fs/cgroup",
        ] {
            assert!(!keys.iter().any(|k| k == own), "{own} in {keys:?}");
        }
        // The pod's /dev/shm covers the container's own: one key.
        assert_eq!(keys.iter().filter(|k| *k == "/dev/shm").count(), 1);
    }

    #[test]
    fn escapes_are_read() {
        let m = parse("1 0 0:1 /x\\134y /a\\040b rw - tmpfs tmpfs rw");
        assert_eq!(m[0].mount_point, "/a b");
        assert_eq!(m[0].root, "/x\\y");
        assert_eq!(m[0].dev, (0, 1));
        assert_eq!(m[0].fs_type, "tmpfs");
    }

    #[test]
    fn a_mount_from_nowhere_is_refused() {
        let container = parse("2 1 8:3 / /mnt rw - ext4 /dev/sdz rw");
        let err = externals(&container, &parse(HOST), &[]).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(err.what.contains("/mnt"), "{err:?}");
    }

    #[test]
    fn image_volumes_are_external_even_when_mounted_nowhere() {
        // A composefs image volume: an overlay that is attached in the container only.
        let container = parse(
            "2 1 0:130 / /img ro,nosuid,nodev,noexec - overlay overlay ro,lowerdir=x\n\
             3 1 253:1 /var/lib/podbag/store/trees/ab/data /data ro - ext4 /dev/vda1 rw",
        );
        assert_eq!(
            externals(&container, &parse(HOST), &["/img", "/data"]).unwrap(),
            [
                ("/img".to_string(), String::new()),
                (
                    "/data".to_string(),
                    "/var/lib/podbag/store/trees/ab/data".to_string()
                ),
            ]
        );
        // Not an image volume: still refused.
        assert!(externals(&container, &parse(HOST), &["/data"]).is_err());
    }
}
