//! Linux container runtime: namespaces, ID mapping, root filesystem, exec.
//!
//! Everything here runs inside the shim helper process, never in the library caller.

pub mod archive;
pub mod exec;
mod init;
pub mod lsm;
mod mounts;
pub mod net;
pub mod pty;
mod rootfs;
mod security;
pub mod session;
mod spawn;
pub mod userns;

pub(crate) use init::{reset_signals, with_groups};
pub(crate) use mounts::{image_on_host, open_in_image, require_shared};
pub(crate) use rootfs::{kernel_paths, mount_restore_root, overlay_options};
pub(crate) use security::filter as seccomp_filter;
pub(crate) use security::kernel as kernel_version;
pub use spawn::{ContainerStdio, Parent, Spawned, UserNs, spawn, wait};
pub(crate) use spawn::{fork_as, spawn_with_gpu};

use crate::{Error, ErrorKind};

/// Make this process non-dumpable before it joins a less privileged user namespace: the
/// root of that namespace may then not attach to it with ptrace, nor open its /proc files,
/// while it still holds the host's credentials, namespaces and files. Executing the
/// container's command makes it dumpable again.
pub(crate) fn make_undumpable() -> std::io::Result<()> {
    // SAFETY: prctl with integer arguments.
    if unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Explain a rootless setup failure that AppArmor causes.
///
/// On Ubuntu 24.04+, a program without an AppArmor profile that creates a user namespace
/// is moved to the `unprivileged_userns` profile, which denies the capabilities that
/// container setup needs. `os_error` is the failed system call's error, or `None` when a
/// helper tool such as newuidmap failed. `pid` names the process whose label to check;
/// `None` means this process.
pub(crate) fn userns_denial(
    rootless: bool,
    os_error: Option<&std::io::Error>,
    pid: Option<u32>,
) -> Option<Error> {
    let errno = os_error.map(|e| e.raw_os_error().unwrap_or(0));
    if !rootless || !is_apparmor_userns_denial(rootless, errno, &apparmor_label(pid)) {
        return None;
    }
    Some(apparmor_userns_error())
}

fn apparmor_userns_error() -> Error {
    Error::new(
        ErrorKind::MissingRequirement,
        "cannot create an unprivileged user namespace",
        "AppArmor restricts user namespaces for programs without a profile \
         (kernel.apparmor_restrict_unprivileged_userns=1)",
        "install an AppArmor profile for podbag that allows userns (see README, \"AppArmor\"), then run again",
    )
}

/// A failed clone that creates a user namespace. If AppArmor cannot transition an
/// unconfined process to `unprivileged_userns`, clone itself fails and there is no
/// child label to inspect. Only this creation failure uses the parent's label and
/// the restriction sysctl; filesystem permission errors keep their own diagnosis.
pub(crate) fn userns_create_error(rootless: bool, what: &str, e: std::io::Error) -> Error {
    let restricted =
        std::fs::read_to_string("/proc/sys/kernel/apparmor_restrict_unprivileged_userns")
            .is_ok_and(|v| v.trim() == "1");
    if is_apparmor_userns_create_denial(
        rootless,
        e.raw_os_error().unwrap_or(0),
        &apparmor_label(None),
        restricted,
    ) {
        return apparmor_userns_error();
    }
    Error::new(
        ErrorKind::Runtime,
        what,
        e.to_string(),
        "check that user namespaces are enabled: `sysctl user.max_user_namespaces` must be above 0",
    )
}

fn is_apparmor_userns_create_denial(
    rootless: bool,
    errno: i32,
    label: &str,
    restricted: bool,
) -> bool {
    is_apparmor_userns_denial(rootless, Some(errno), label)
        || (rootless
            && matches!(errno, libc::EPERM | libc::EACCES)
            && restricted
            && label.split_whitespace().next() == Some("unconfined"))
}

/// True when the failure is a permission error (or a failed helper tool) in rootless mode
/// and the process runs under AppArmor's `unprivileged_userns` profile.
pub(crate) fn is_apparmor_userns_denial(rootless: bool, errno: Option<i32>, label: &str) -> bool {
    let permission = errno.is_none_or(|e| e == libc::EPERM || e == libc::EACCES);
    rootless && permission && label.split_whitespace().next() == Some("unprivileged_userns")
}

/// The AppArmor label of a process, or "" when AppArmor is not in use.
pub(crate) fn apparmor_label(pid: Option<u32>) -> String {
    let base = pid.map_or_else(|| "/proc/self".to_string(), |p| format!("/proc/{p}"));
    ["attr/apparmor/current", "attr/current"]
        .iter()
        .find_map(|f| std::fs::read_to_string(format!("{base}/{f}")).ok())
        .map(|s| s.trim_end_matches(['\0', '\n']).to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DENIED: &str = "unprivileged_userns (enforce)";

    #[test]
    fn denial_needs_the_unprivileged_userns_label() {
        assert!(is_apparmor_userns_denial(true, Some(libc::EPERM), DENIED));
        assert!(is_apparmor_userns_denial(true, Some(libc::EACCES), DENIED));
        assert!(is_apparmor_userns_denial(true, None, DENIED));
    }

    #[test]
    fn an_installed_profile_is_not_blamed() {
        // With the podbag profile, the process runs under that profile instead.
        assert!(!is_apparmor_userns_denial(
            true,
            Some(libc::EPERM),
            "podbag-dev (unconfined)"
        ));
        assert!(!is_apparmor_userns_denial(
            true,
            Some(libc::EPERM),
            "unconfined"
        ));
        assert!(!is_apparmor_userns_denial(true, None, ""));
    }

    #[test]
    fn other_errors_and_root_mode_are_not_blamed() {
        assert!(!is_apparmor_userns_denial(true, Some(libc::ENOENT), DENIED));
        assert!(!is_apparmor_userns_denial(false, Some(libc::EPERM), DENIED));
    }

    #[test]
    fn clone_denial_can_precede_the_apparmor_transition() {
        for errno in [libc::EPERM, libc::EACCES] {
            assert!(is_apparmor_userns_create_denial(
                true,
                errno,
                "unconfined",
                true
            ));
            assert!(is_apparmor_userns_create_denial(true, errno, DENIED, true));
        }
    }

    #[test]
    fn clone_denial_needs_permission_and_an_apparmor_restriction() {
        for (rootless, errno, label, restricted) in [
            (false, libc::EACCES, "unconfined", true),
            (true, libc::ENOMEM, "unconfined", true),
            (true, libc::EPERM, "unconfined", false),
            (true, libc::EPERM, "", true),
            (true, libc::EPERM, "podbag-dev (unconfined)", true),
        ] {
            assert!(!is_apparmor_userns_create_denial(
                rootless, errno, label, restricted
            ));
        }
    }
}
