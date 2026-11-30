//! AppArmor profiles and SELinux labels on the host: loading, checking, and setting them
//! for the next `execve`.

use crate::lsm::{APPARMOR_DEFAULT, apparmor_default_profile, apparmor_loaded, own_profile};
use crate::spec::Security;
use crate::{Error, ErrorKind, Result};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The AppArmor profiles the kernel has loaded, one per line.
const APPARMOR_PROFILES: &str = "/sys/kernel/security/apparmor/profiles";

/// Where `apparmor_parser` may be besides PATH (PATH may be short under a service
/// manager).
const SYSTEM_BIN: [&str; 2] = ["/usr/sbin", "/sbin"];

/// Whether podbag can confine containers with AppArmor here: the kernel has it on (runc
/// checks the same) and `apparmor_parser` is installed (containerd checks that too).
pub fn apparmor_enabled() -> bool {
    let kernel = Path::new("/sys/kernel/security/apparmor").exists()
        && std::fs::read_to_string("/sys/module/apparmor/parameters/enabled")
            .is_ok_and(|v| v.starts_with('Y'));
    let system = SYSTEM_BIN.map(PathBuf::from);
    apparmor_supported(kernel, std::env::var_os("PATH"), &system)
}

fn apparmor_supported(kernel: bool, path: Option<std::ffi::OsString>, system: &[PathBuf]) -> bool {
    kernel && find_parser(path, system).is_some()
}

/// `apparmor_parser` in `path` (a PATH value), else in the folders `system`.
fn find_parser(path: Option<std::ffi::OsString>, system: &[PathBuf]) -> Option<PathBuf> {
    let path = path.unwrap_or_default();
    std::env::split_paths(&path)
        .chain(system.iter().cloned())
        .map(|dir| dir.join("apparmor_parser"))
        .find(|p| p.is_file())
}

/// Make sure the AppArmor profile `name` is loaded. podbag loads its default profile
/// itself, once per process; any other profile must be loaded on the node already.
pub fn ensure_apparmor(name: &str) -> Result<()> {
    if name != APPARMOR_DEFAULT {
        let profiles = std::fs::read_to_string(APPARMOR_PROFILES).map_err(|e| {
            Error::io(
                "cannot read the loaded AppArmor profiles",
                &e,
                "run podbag as root",
            )
        })?;
        if apparmor_loaded(&profiles, name) {
            return Ok(());
        }
        return Err(Error::new(
            ErrorKind::NotFound,
            format!("AppArmor profile {name} is not loaded"),
            format!("{APPARMOR_PROFILES} does not list it"),
            "load it on the node with apparmor_parser",
        ));
    }
    // Only a success is remembered: a failed load is tried again by the next container.
    static LOADED: Mutex<bool> = Mutex::new(false);
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if *loaded {
        return Ok(());
    }
    let label = super::apparmor_label(None);
    let has = |file: &str| Path::new("/etc/apparmor.d").join(file).exists();
    let text = apparmor_default_profile(
        APPARMOR_DEFAULT,
        own_profile(&label),
        has("tunables/global"),
        has("abstractions/base"),
    );
    let what = format!("cannot load the AppArmor profile {APPARMOR_DEFAULT}");
    let next = "check that apparmor_parser works on the node";
    let mut child = std::process::Command::new(apparmor_parser()?)
        .arg("-Kr")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| Error::io(&what, &e, next))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .map_err(|e| Error::io(&what, &e, next))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| Error::io(&what, &e, next))?;
    if !out.status.success() {
        return Err(Error::new(
            ErrorKind::Runtime,
            what,
            format!(
                "apparmor_parser failed ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr).trim()
            ),
            next,
        ));
    }
    *loaded = true;
    Ok(())
}

/// `apparmor_parser` from PATH, else from the system folders.
fn apparmor_parser() -> Result<PathBuf> {
    find_parser(std::env::var_os("PATH"), &SYSTEM_BIN.map(PathBuf::from)).ok_or_else(|| {
        Error::new(
            ErrorKind::MissingRequirement,
            format!("cannot load the AppArmor profile {APPARMOR_DEFAULT}"),
            "apparmor_parser was not found in PATH, /usr/sbin or /sbin",
            "install AppArmor's tools (the apparmor or apparmor-parser package)",
        )
    })
}

/// Write `value` to this thread's attribute `file` under `/proc/thread-self/attr`: one
/// write, as the kernel wants.
fn write_attr(file: &str, value: &str) -> std::io::Result<()> {
    std::fs::OpenOptions::new()
        .write(true)
        .open(format!("/proc/thread-self/attr/{file}"))?
        .write_all(value.as_bytes())
}

/// Whether SELinux is on (enforcing or permissive) on this host, as containerd checks.
pub fn selinux_enabled() -> bool {
    Path::new("/sys/fs/selinux/enforce").exists()
}

/// Check that SELinux knows `label`: the policy must define its user, role, type and
/// categories.
pub fn check_selinux_context(label: &str) -> Result<()> {
    let checked = std::fs::OpenOptions::new()
        .write(true)
        .open("/sys/fs/selinux/context")
        .and_then(|mut f| f.write_all(label.as_bytes()));
    match checked {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EINVAL) => Err(Error::new(
            ErrorKind::InvalidInput,
            format!("SELinux does not know the label {label}"),
            "the policy has no such user, role, type or level",
            "check seLinuxOptions, and that the container-selinux policy is installed",
        )),
        Err(e) => Err(Error::io(
            format!("cannot check the SELinux label {label}"),
            &e,
            "run podbag as root",
        )),
    }
}

/// The `security.selinux` attribute name.
const SELINUX_XATTR: &std::ffi::CStr = c"security.selinux";

/// Give `path` (not what a symlink points to) the SELinux file label `label`.
pub fn label_file(path: &Path, label: &str) -> Result<()> {
    rustix::fs::lsetxattr(
        path,
        SELINUX_XATTR,
        label.as_bytes(),
        rustix::fs::XattrFlags::empty(),
    )
    .map_err(|e| {
        Error::io(
            format!("cannot label {} for SELinux", path.display()),
            &e.into(),
            "check that the filesystem supports SELinux labels",
        )
    })
}

/// Give `path` and everything in it the SELinux file label `label`, for a volume the
/// kubelet asks to relabel. Symlinks are labelled themselves, never what they point to.
/// System folders are refused. A filesystem without labels is left as it is.
pub fn relabel(path: &Path, label: &str) -> Result<()> {
    let refused = |p: &Path| {
        Error::new(
            ErrorKind::InvalidInput,
            format!("cannot relabel {} for SELinux", p.display()),
            "it is a system folder",
            "mount a folder of its own",
        )
    };
    if crate::lsm::relabel_refused(path) {
        return Err(refused(path));
    }
    // The top path as the kubelet gives it may be a link: its target is relabelled.
    let top = std::fs::canonicalize(path).map_err(|e| {
        Error::io(
            format!("cannot relabel {} for SELinux", path.display()),
            &e,
            "check that the volume's folder exists",
        )
    })?;
    if crate::lsm::relabel_refused(&top) {
        return Err(refused(&top));
    }
    label_tree(&top, label)
}

/// Give one file of an image the SELinux label containers read images with
/// (`container_ro_file_t`). Their reads are checked against the container's label, not
/// podbag's. A file labelled already, or a filesystem without labels, is left as it is.
pub fn label_image_file(path: &Path) -> Result<()> {
    match set_label(path, crate::lsm::IMAGE_FILE_LABEL) {
        Ok(()) | Err(rustix::io::Errno::NOTSUP) => Ok(()),
        Err(e) => Err(relabel_error(path, e)),
    }
}

/// Give `top` and everything in it the label `label`, without following symlinks. A
/// filesystem without labels is left as it is.
fn label_tree(top: &Path, label: &str) -> Result<()> {
    match set_label(top, label) {
        Err(rustix::io::Errno::NOTSUP) => return Ok(()),
        other => other.map_err(|e| relabel_error(top, e))?,
    }
    // A file (the kubelet's /etc/hosts, a termination log) is labelled alone.
    let mut folders = if top.is_dir() {
        vec![top.to_path_buf()]
    } else {
        Vec::new()
    };
    while let Some(dir) = folders.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|e| {
            Error::io(
                format!("cannot relabel {} for SELinux", dir.display()),
                &e,
                "check that podbag can read the folder",
            )
        })?;
        for entry in entries {
            let entry = entry.map_err(|e| {
                Error::io(
                    format!("cannot relabel {} for SELinux", dir.display()),
                    &e,
                    "check that podbag can read the folder",
                )
            })?;
            let p = entry.path();
            set_label(&p, label).map_err(|e| relabel_error(&p, e))?;
            // file_type does not follow symlinks.
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                folders.push(p);
            }
        }
    }
    Ok(())
}

/// Set the label of `path` itself, when it has another one.
fn set_label(path: &Path, label: &str) -> rustix::io::Result<()> {
    let mut buf = [0u8; 256];
    if let Ok(n) = rustix::fs::lgetxattr(path, SELINUX_XATTR, &mut buf[..])
        && buf[..n].strip_suffix(&[0]).unwrap_or(&buf[..n]) == label.as_bytes()
    {
        return Ok(());
    }
    rustix::fs::lsetxattr(
        path,
        SELINUX_XATTR,
        label.as_bytes(),
        rustix::fs::XattrFlags::empty(),
    )
}

fn relabel_error(path: &Path, e: rustix::io::Errno) -> Error {
    Error::io(
        format!("cannot relabel {} for SELinux", path.display()),
        &e.into(),
        "check that the filesystem supports SELinux labels",
    )
}

/// Set the AppArmor profile and the SELinux label the next `execve` gives the process.
/// Call it while `/proc` is the host's, before entering the container's root.
pub(crate) fn set_exec_labels(sec: &Security) -> Result<()> {
    if let Some(profile) = &sec.apparmor_profile {
        let value = format!("exec {profile}");
        let written = match write_attr("apparmor/exec", &value) {
            // Kernels before 5.8 have only the shared file.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => write_attr("exec", &value),
            other => other,
        };
        written.map_err(|e| {
            Error::io(
                format!("cannot apply the AppArmor profile {profile}"),
                &e,
                "check that the profile is loaded on the node",
            )
        })?;
    }
    if let Some(label) = &sec.selinux_label {
        write_attr("exec", label).map_err(|e| {
            Error::io(
                format!("cannot apply the SELinux label {label}"),
                &e,
                "check seLinuxOptions, and that the container-selinux policy is installed",
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;

    #[test]
    fn apparmor_needs_the_kernel_and_its_parser() {
        let tmp = tempfile::tempdir().unwrap();
        let (with, without) = (tmp.path().join("with"), tmp.path().join("without"));
        std::fs::create_dir_all(&with).unwrap();
        std::fs::create_dir_all(&without).unwrap();
        std::fs::write(with.join("apparmor_parser"), "").unwrap();
        let path = |d: &Path| Some(d.as_os_str().to_owned());
        // In PATH, or in a system folder.
        assert!(apparmor_supported(true, path(&with), &[]));
        assert!(apparmor_supported(true, None, std::slice::from_ref(&with)));
        // No parser (as containerd: AppArmor is then unsupported), or the kernel's is off.
        assert!(!apparmor_supported(
            true,
            path(&without),
            std::slice::from_ref(&without)
        ));
        assert!(!apparmor_supported(false, path(&with), &[]));
    }

    #[test]
    #[ignore]
    fn default_apparmor_profile_loads_as_root() {
        if !apparmor_enabled() {
            eprintln!("skipped: AppArmor is off");
            return;
        }
        ensure_apparmor(crate::lsm::APPARMOR_DEFAULT).unwrap();
        let p = std::fs::read_to_string("/sys/kernel/security/apparmor/profiles").unwrap();
        assert!(crate::lsm::apparmor_loaded(&p, "podbag-default"));
        assert_eq!(
            ensure_apparmor("podbag-no-such-profile").unwrap_err().kind,
            ErrorKind::NotFound
        );
    }

    /// The SELinux label of `path` itself, if it has one.
    fn label_of(path: &Path) -> Option<String> {
        let mut buf = vec![0u8; 256];
        let n = rustix::fs::lgetxattr(path, SELINUX_XATTR, &mut buf[..]).ok()?;
        Some(
            String::from_utf8_lossy(&buf[..n])
                .trim_end_matches('\0')
                .to_string(),
        )
    }

    #[test]
    #[ignore]
    fn relabel_labels_every_file_but_not_symlink_targets_as_root() {
        // On disk, not tmpfs: the test folder is under the target directory.
        let base = std::env::current_exe().unwrap();
        let tmp = tempfile::tempdir_in(base.parent().unwrap()).unwrap();
        let (a, outside) = (tmp.path().join("a"), tmp.path().join("outside"));
        std::fs::create_dir_all(a.join("b")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(a.join("f"), "f").unwrap();
        std::fs::write(a.join("b/g"), "g").unwrap();
        std::fs::write(outside.join("target"), "t").unwrap();
        std::os::unix::fs::symlink(outside.join("target"), a.join("link")).unwrap();
        let label = "system_u:object_r:container_file_t:s0:c1,c2";
        relabel(&a, label).unwrap();
        for p in [
            &a,
            &a.join("f"),
            &a.join("b"),
            &a.join("b/g"),
            &a.join("link"),
        ] {
            assert_eq!(label_of(p).as_deref(), Some(label), "{}", p.display());
        }
        assert_ne!(label_of(&outside.join("target")).as_deref(), Some(label));
        let file = tmp.path().join("hosts");
        std::fs::write(&file, "127.0.0.1 localhost\n").unwrap();
        relabel(&file, label).unwrap();
        assert_eq!(label_of(&file).as_deref(), Some(label));
        assert_eq!(
            relabel(Path::new("/etc"), label).unwrap_err().kind,
            ErrorKind::InvalidInput
        );
    }

    #[test]
    #[ignore]
    fn image_files_get_the_read_only_label_as_root() {
        let base = std::env::current_exe().unwrap();
        let tmp = tempfile::tempdir_in(base.parent().unwrap()).unwrap();
        let file = tmp.path().join("a8ff.0.0.644");
        std::fs::write(&file, "data").unwrap();
        label_image_file(&file).unwrap();
        assert_eq!(
            label_of(&file).as_deref(),
            Some(crate::lsm::IMAGE_FILE_LABEL)
        );
        // Again: nothing to change.
        label_image_file(&file).unwrap();
    }
}
