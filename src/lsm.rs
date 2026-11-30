//! Linux security modules for containers: AppArmor profiles and SELinux labels. Pure
//! helpers; the host side is in `linux::lsm`.

/// The AppArmor profile of containers that ask for `RuntimeDefault` or for nothing, like
/// Docker's `docker-default` and containerd's `cri-containerd.apparmor.d`.
pub const APPARMOR_DEFAULT: &str = "podbag-default";

/// The text of the default AppArmor profile `name` (containerd's template). `daemon` is
/// podbag's own profile, if it runs under one: the containers take its signals, so that
/// podbag can stop them. They take the signals of runc and crun too (an OCI runtime
/// handler's `kill`): distributions label them `runc` and `crun`, as Docker allows. `tunables` and `base` say whether the node has
/// `tunables/global` and `abstractions/base`: as containerd does, each is included only
/// when it exists, and without the tunables the profile defines `@{PROC}` itself.
pub fn apparmor_default_profile(
    name: &str,
    daemon: Option<&str>,
    tunables: bool,
    base: bool,
) -> String {
    let daemon = daemon
        .map(|d| format!("  signal (receive) peer={d},\n"))
        .unwrap_or_default();
    let head = if tunables {
        "#include <tunables/global>"
    } else {
        "@{PROC}=/proc/"
    };
    let base = if base {
        "  #include <abstractions/base>\n\n"
    } else {
        ""
    };
    format!(
        r#"{head}

profile {name} flags=(attach_disconnected,mediate_deleted) {{
{base}  network,
  capability,
  file,
  umount,
  signal (receive) peer=unconfined,
{daemon}  signal (receive) peer=runc,
  signal (receive) peer=crun,
  signal (send,receive) peer={name},

  deny @{{PROC}}/* w,
  deny @{{PROC}}/{{[^1-9],[^1-9][^0-9],[^1-9s][^0-9y][^0-9s],[^1-9][^0-9][^0-9][^0-9/]*}}/** w,
  deny @{{PROC}}/sys/[^k]** w,
  deny @{{PROC}}/sys/kernel/{{?,??,[^s][^h][^m]**}} w,
  deny @{{PROC}}/sysrq-trigger rwklx,
  deny @{{PROC}}/kcore rwklx,

  deny mount,

  deny /sys/[^f]*/** wklx,
  deny /sys/f[^s]*/** wklx,
  deny /sys/fs/[^c]*/** wklx,
  deny /sys/fs/c[^g]*/** wklx,
  deny /sys/fs/cg[^r]*/** wklx,
  deny /sys/firmware/** rwklx,
  deny /sys/devices/virtual/powercap/** rwklx,
  deny /sys/kernel/security/** rwklx,

  ptrace (trace,read,tracedby,readby) peer={name},
}}
"#
    )
}

/// Whether the AppArmor profile `name` is loaded. `profiles` is the text of
/// `/sys/kernel/security/apparmor/profiles`: lines of `<name> (<mode>)`.
pub fn apparmor_loaded(profiles: &str, name: &str) -> bool {
    profiles
        .lines()
        .filter_map(|l| l.rsplit_once(" ("))
        .any(|(n, _)| n == name)
}

/// The profile of an AppArmor label (`podbag-dev (unconfined)` → `podbag-dev`); `None`
/// for an unconfined process or no AppArmor.
pub fn own_profile(label: &str) -> Option<&str> {
    let name = label.rsplit_once(" (").map_or(label, |(n, _)| n).trim();
    (!name.is_empty() && name != "unconfined").then_some(name)
}

/// The SELinux labels of a container: (process, files). Empty parts take the container
/// defaults, `system_u:system_r:container_t` and `system_u:object_r:container_file_t`;
/// `level` is the MCS level (`s0:c1,c2`).
pub fn selinux_labels(
    user: &str,
    role: &str,
    kind: &str,
    level: &str,
) -> crate::Result<(String, String)> {
    let invalid = |why: String| {
        crate::Error::new(
            crate::ErrorKind::InvalidInput,
            "invalid SELinux options",
            why,
            "give a user, role and type without colons or spaces, and a level such as s0:c1,c2",
        )
    };
    for (name, part) in [("user", user), ("role", role), ("type", kind)] {
        if part.contains(':') || part.contains(char::is_whitespace) {
            return Err(invalid(format!(
                "the {name} {part:?} has a colon or a space"
            )));
        }
    }
    if level.is_empty() || level.contains(char::is_whitespace) {
        return Err(invalid(format!(
            "the level {level:?} is empty or has a space"
        )));
    }
    let or = |part: &str, default: &'static str| {
        if part.is_empty() {
            default.to_string()
        } else {
            part.to_string()
        }
    };
    let user = or(user, "system_u");
    Ok((
        format!(
            "{user}:{}:{}:{level}",
            or(role, "system_r"),
            or(kind, "container_t")
        ),
        format!("{user}:object_r:container_file_t:{level}"),
    ))
}

/// A random MCS level `s0:c<a>,c<b>` (a < b < 1024) that no level in `used` has. `next`
/// gives random numbers. After 1000 tries, the last pair drawn is taken anyway.
pub fn pick_level(used: &[String], mut next: impl FnMut() -> u32) -> String {
    let mut level = "s0:c0,c1".to_string();
    for _ in 0..1000 {
        let (a, b) = (next() % 1024, next() % 1024);
        if a == b {
            continue;
        }
        level = format!("s0:c{},c{}", a.min(b), a.max(b));
        if !used.contains(&level) {
            break;
        }
    }
    level
}

/// Mount options with an SELinux `context=` for `label`; unchanged without a label.
pub fn with_context(options: &str, label: Option<&str>) -> String {
    match label {
        None => options.to_string(),
        Some(l) if options.is_empty() => format!("context=\"{l}\""),
        Some(l) => format!("{options},context=\"{l}\""),
    }
}

/// The SELinux label of image files, which containers may read but not write (as with
/// containerd and Podman).
pub const IMAGE_FILE_LABEL: &str = "system_u:object_r:container_ro_file_t:s0";

/// System folders a volume relabel must never touch (go-selinux's list), and any direct
/// child of `/home`.
const NO_RELABEL: &[&str] = &[
    "/",
    "/bin",
    "/boot",
    "/dev",
    "/etc",
    "/etc/passwd",
    "/etc/pki",
    "/etc/shadow",
    "/home",
    "/lib",
    "/lib64",
    "/media",
    "/opt",
    "/proc",
    "/root",
    "/run",
    "/sbin",
    "/srv",
    "/sys",
    "/tmp",
    "/usr",
    "/var",
    "/var/lib",
    "/var/log",
    "/var/run",
    "/var/spool",
];

/// Whether relabelling `path` (an absolute path) for SELinux is refused: a system folder.
pub fn relabel_refused(path: &std::path::Path) -> bool {
    let text = path.to_string_lossy();
    let trimmed = text.trim_end_matches('/');
    let p = if trimmed.is_empty() { "/" } else { trimmed };
    NO_RELABEL.contains(&p)
        || std::path::Path::new(p).parent() == Some(std::path::Path::new("/home"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ErrorKind;
    use std::path::Path;

    #[test]
    fn system_paths_are_never_relabeled() {
        for p in [
            "/",
            "/etc",
            "/etc/",
            "/usr",
            "/var/lib",
            "/home",
            "/home/alice",
            "/tmp",
        ] {
            assert!(relabel_refused(Path::new(p)), "{p}");
        }
        for p in [
            "/var/lib/kubelet/pods/u/volumes/kubernetes.io~empty-dir/data",
            "/home/alice/data",
            "/srv/x",
        ] {
            assert!(!relabel_refused(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn selinux_labels_fill_in_container_defaults() {
        assert_eq!(
            selinux_labels("", "", "", "s0:c1,c2").unwrap(),
            (
                "system_u:system_r:container_t:s0:c1,c2".into(),
                "system_u:object_r:container_file_t:s0:c1,c2".into()
            )
        );
        assert_eq!(
            selinux_labels("", "", "spc_t", "s0").unwrap().0,
            "system_u:system_r:spc_t:s0"
        );
        assert_eq!(
            selinux_labels("user_u", "", "", "s0").unwrap().1,
            "user_u:object_r:container_file_t:s0"
        );
        for bad in [
            ("a:b", "", "", "s0"),
            ("", "", "x y", "s0"),
            ("", "", "", ""),
        ] {
            assert_eq!(
                selinux_labels(bad.0, bad.1, bad.2, bad.3).unwrap_err().kind,
                ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn levels_are_random_pairs_not_in_use() {
        let seq = |v: Vec<u32>| {
            let mut i = v.into_iter();
            move || i.next().unwrap()
        };
        assert_eq!(pick_level(&[], seq(vec![7, 3])), "s0:c3,c7");
        // An equal pair is drawn again; 1029 % 1024 = 5.
        assert_eq!(pick_level(&[], seq(vec![5, 5, 1029, 2])), "s0:c2,c5");
        assert_eq!(
            pick_level(&["s0:c3,c7".into()], seq(vec![3, 7, 1, 2])),
            "s0:c1,c2"
        );
    }

    #[test]
    fn mount_options_carry_the_context() {
        assert_eq!(
            with_context("mode=0755", Some("u:r:t:s0:c1,c2")),
            "mode=0755,context=\"u:r:t:s0:c1,c2\""
        );
        assert_eq!(with_context("", Some("u:r:t:s0")), "context=\"u:r:t:s0\"");
        assert_eq!(with_context("mode=0755", None), "mode=0755");
    }

    #[test]
    fn default_apparmor_profile_lets_podbag_signal_its_containers() {
        let t = apparmor_default_profile("podbag-default", Some("podbag-dev"), true, true);
        assert!(t.contains("profile podbag-default flags=(attach_disconnected,mediate_deleted) {"));
        for line in [
            "signal (receive) peer=unconfined,",
            "signal (receive) peer=podbag-dev,",
            "signal (receive) peer=runc,",
            "signal (receive) peer=crun,",
            "signal (send,receive) peer=podbag-default,",
            "deny mount,",
            "ptrace (trace,read,tracedby,readby) peer=podbag-default,",
        ] {
            assert!(t.contains(line), "{line}");
        }
        assert!(
            !apparmor_default_profile("podbag-default", None, true, true).contains("peer=None")
        );
    }

    #[test]
    fn default_apparmor_profile_includes_only_what_the_node_has() {
        let all = apparmor_default_profile("podbag-default", None, true, true);
        assert!(all.contains("#include <tunables/global>"));
        assert!(all.contains("  #include <abstractions/base>"));
        assert!(!all.contains("@{PROC}=/proc/"));
        // containerd's fallback when tunables/global is missing: define @{PROC} itself.
        let none = apparmor_default_profile("podbag-default", None, false, false);
        assert!(!none.contains("#include"), "{none}");
        assert!(none.starts_with("@{PROC}=/proc/\n"), "{none}");
        assert!(none.contains("deny @{PROC}/kcore rwklx,"));
    }

    #[test]
    fn loaded_profiles_are_found_by_name() {
        let p = "podbag-default (enforce)\nfoo//bar (complain)\npodbag-dev (unconfined)\n";
        assert!(apparmor_loaded(p, "podbag-default") && apparmor_loaded(p, "foo//bar"));
        assert!(!apparmor_loaded(p, "podbag") && !apparmor_loaded(p, "bar"));
    }

    #[test]
    fn own_profile_of_a_label() {
        assert_eq!(own_profile("podbag-dev (unconfined)"), Some("podbag-dev"));
        assert_eq!(own_profile("unconfined"), None);
        assert_eq!(own_profile(""), None);
    }
}
