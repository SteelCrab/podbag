//! Security settings applied in the container process (and in commands `exec` starts)
//! after it entered the container's root and before it becomes the container user.

use super::init::os_error;
use crate::seccomp::Program;
use crate::spec::Security;
use crate::{Error, ErrorKind, Result};

/// A container's processes get an OOM score adjustment of 0, as with Docker, whatever the
/// process that started them has: in the macOS VM the agent keeps -1000 so that an OOM kill
/// never takes it, and a child inherits the value. Raising it needs no privilege; a failure
/// leaves the inherited value, which is 0 outside the VM.
/// A caller (the kubelet) may ask for another value; lowering it below the inherited one
/// needs CAP_SYS_RESOURCE, which root mode has here.
pub(super) fn set_oom_score(wanted: Option<i32>) {
    let path = "/proc/self/oom_score_adj";
    let value = wanted.unwrap_or(0).clamp(-1000, 1000).to_string();
    if std::fs::read_to_string(path).is_ok_and(|v| v.trim() != value) {
        let _ = std::fs::write(path, value);
    }
}

/// This process's OOM score adjustment.
pub(super) fn oom_score() -> Option<i32> {
    std::fs::read_to_string("/proc/self/oom_score_adj")
        .ok()?
        .trim()
        .parse()
        .ok()
}

/// Shrink the capability bounding set to the container's set, turn on no_new_privs when
/// asked, and install the seccomp filter unless it is off. Runs as root of the container,
/// which holds CAP_SETPCAP and CAP_SYS_ADMIN (seccomp needs one of that or no_new_privs).
///
/// As with runc, with no_new_privs the filter starts right before `execve`: the result is
/// that filter, for the caller to install with [`install_seccomp`]. Without it, the filter
/// starts here, before the switch to the container user, and the result is `None`.
pub(super) fn apply(sec: &Security) -> Result<Option<Program>> {
    set_oom_score(sec.oom_score_adj);
    // Privileged: every capability the kernel has, whatever else was asked.
    let keep = if sec.privileged {
        u64::MAX
    } else {
        crate::caps::effective(&sec.cap_add, &sec.cap_drop)?
    };
    for cap in 0..64u32 {
        if keep & (1u64 << cap) != 0 {
            continue;
        }
        // SAFETY: prctl with integer arguments has no memory preconditions.
        if unsafe { libc::prctl(libc::PR_CAPBSET_DROP, cap as libc::c_ulong, 0, 0, 0) } != 0 {
            let e = std::io::Error::last_os_error();
            // Numbers above the kernel's last capability do not exist: nothing to drop.
            if e.raw_os_error() == Some(libc::EINVAL) {
                continue;
            }
            return Err(os_error(
                "cannot drop the container's capabilities",
                e,
                "report this bug",
            ));
        }
    }
    clear_inherited_capabilities()?;
    if sec.no_new_privileges {
        // SAFETY: as above.
        if unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) } != 0 {
            return Err(os_error(
                "cannot set no_new_privs",
                std::io::Error::last_os_error(),
                "report this bug",
            ));
        }
    }
    match filter(sec, keep)? {
        Some(program) if !sec.no_new_privileges => {
            install_seccomp(&program)?;
            Ok(None)
        }
        late => Ok(late),
    }
}

/// The seccomp filter of a container that keeps the capabilities `keep`: its profile, or
/// the default filter; `None` when seccomp is off or the container is privileged.
pub(crate) fn filter(sec: &Security, keep: u64) -> Result<Option<Program>> {
    if !sec.seccomp || sec.privileged {
        return Ok(None);
    }
    let arch = crate::seccomp::native().ok_or_else(|| {
        Error::new(
            ErrorKind::Unsupported,
            "cannot apply the seccomp filter",
            "podbag has no filter for this CPU type",
            "run with --security-opt seccomp=unconfined",
        )
    })?;
    Ok(Some(match &sec.seccomp_profile {
        Some(profile) => crate::seccomp::profile::compile(profile, arch, keep, kernel())?,
        None => Program {
            insns: crate::seccomp::deny_filter(arch, keep),
            flags: 0,
        },
    }))
}

/// The running kernel's version; (0, 0) when it cannot be read.
pub(crate) fn kernel() -> (u32, u32) {
    crate::envcheck::parse_kernel(&rustix::system::uname().release().to_string_lossy())
        .unwrap_or((0, 0))
}

/// Explain a failed switch to the container user when a seccomp profile that starts
/// before it may have refused the calls.
pub(super) fn after_seccomp(sec: &Security, e: Error) -> Error {
    if sec.seccomp_profile.is_none() || sec.no_new_privileges || sec.privileged {
        return e;
    }
    Error {
        why: format!("the seccomp profile refused it: {}", e.why),
        next: "the seccomp profile applies before podbag switches to the container user (as with runc): \
               allow setgroups, setresgid and setresuid in it, or set allowPrivilegeEscalation: false"
            .into(),
        ..e
    }
}

/// Empty the ambient and inheritable sets. The bounding set does not limit them, and for
/// root they become permitted at execve: a caller's inheritable CAP_SYS_ADMIN (pam_cap,
/// AmbientCapabilities=, capsh) would otherwise reach the container. A new user namespace
/// starts with both empty; root mode inherits the caller's.
fn clear_inherited_capabilities() -> Result<()> {
    let fail = |what: &str| os_error(what, std::io::Error::last_os_error(), "report this bug");
    // SAFETY: prctl with integer arguments has no memory preconditions.
    let rc = unsafe {
        libc::prctl(
            libc::PR_CAP_AMBIENT,
            libc::PR_CAP_AMBIENT_CLEAR_ALL as libc::c_ulong,
            0,
            0,
            0,
        )
    };
    if rc != 0 {
        return Err(fail("cannot clear the ambient capabilities"));
    }
    #[repr(C)]
    struct Header {
        version: u32,
        pid: i32,
    }
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    struct Data {
        effective: u32,
        permitted: u32,
        inheritable: u32,
    }
    const VERSION_3: u32 = 0x2008_0522;
    let mut header = Header {
        version: VERSION_3,
        pid: 0,
    };
    let mut data = [Data::default(); 2];
    // SAFETY: header and data are the sizes capget and capset expect for version 3.
    unsafe {
        if libc::syscall(
            libc::SYS_capget,
            &mut header as *mut Header,
            data.as_mut_ptr(),
        ) != 0
        {
            return Err(fail("cannot read the capabilities"));
        }
        for d in &mut data {
            d.inheritable = 0;
        }
        if libc::syscall(libc::SYS_capset, &mut header as *mut Header, data.as_ptr()) != 0 {
            return Err(fail("cannot clear the inheritable capabilities"));
        }
    }
    Ok(())
}

/// Install `program` for this process with `seccomp(2)`.
pub(super) fn install_seccomp(program: &Program) -> Result<()> {
    /// `struct sock_fprog`.
    #[repr(C)]
    struct Fprog {
        len: libc::c_ushort,
        filter: *const crate::seccomp::Insn,
    }
    let fprog = Fprog {
        len: program.insns.len() as libc::c_ushort,
        filter: program.insns.as_ptr(),
    };
    const SECCOMP_SET_MODE_FILTER: libc::c_ulong = 1;
    // SAFETY: fprog points to `program`, which outlives the call; the kernel copies it.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_seccomp,
            SECCOMP_SET_MODE_FILTER,
            program.flags as libc::c_ulong,
            &fprog as *const Fprog,
        )
    };
    if rc != 0 {
        return Err(os_error(
            "cannot apply the seccomp filter",
            std::io::Error::last_os_error(),
            "check that the kernel has seccomp, or run with --security-opt seccomp=unconfined",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use crate::seccomp::{Arch, native, profile};

    /// A profile that allows every call of `arch` but `mkdir`/`mkdirat` (EPERM), and
    /// `personality` only with one argument value.
    fn big_profile(arch: Arch) -> profile::Profile {
        let names: Vec<String> = crate::seccomp::syscall_table(arch)
            .iter()
            .map(|(n, _)| n.to_string())
            .filter(|n| !["mkdir", "mkdirat", "personality"].contains(&n.as_str()))
            .collect();
        profile::parse(&format!(
            r#"{{"defaultAction":"SCMP_ACT_ERRNO","defaultErrnoRet":38,"syscalls":[
                {{"names":{},"action":"SCMP_ACT_ALLOW"}},
                {{"names":["mkdir","mkdirat"],"action":"SCMP_ACT_ERRNO","errnoRet":1}},
                {{"names":["personality"],"action":"SCMP_ACT_ALLOW",
                  "args":[{{"index":0,"value":4294967295,"op":"SCMP_CMP_EQ"}}]}}]}}"#,
            serde_json::to_string(&names).unwrap()
        ))
        .unwrap()
    }

    #[test]
    fn compiled_profiles_load_in_the_kernel() {
        let arch = native().unwrap();
        let program =
            profile::compile(&big_profile(arch), arch, crate::caps::DEFAULT, (6, 8)).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let target = std::ffi::CString::new(dir.path().join("d").to_str().unwrap()).unwrap();
        // SAFETY: the child only makes system calls and exits; it allocates nothing.
        let pid = unsafe { libc::fork() };
        assert!(pid >= 0);
        if pid == 0 {
            // SAFETY: integer prctl; the install reads `program`, built before fork.
            let ok = unsafe {
                libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0
                    && super::install_seccomp(&program).is_ok()
                    && libc::mkdir(target.as_ptr(), 0o755) != 0
                    && *libc::__errno_location() == libc::EPERM
                    && libc::getpid() > 0
            };
            // SAFETY: _exit ends the child without running the parent's destructors.
            unsafe { libc::_exit(if ok { 0 } else { 1 }) };
        }
        let mut status = 0;
        // SAFETY: waits for the child forked above.
        assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
        assert_eq!(status, 0, "the child failed");
    }
}
