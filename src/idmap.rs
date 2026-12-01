//! User and group ID mapping for rootless containers.

use crate::{Error, ErrorKind, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const SUBUID: &str = "/etc/subuid";
const SUBGID: &str = "/etc/subgid";
const WHAT: &str = "cannot map user IDs for the container";

/// A range of subordinate IDs from /etc/subuid or /etc/subgid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubIdRange {
    pub start: u32,
    pub count: u32,
}

/// One line of a user namespace's `uid_map` or `gid_map`: `length` IDs from `container`
/// inside are `host` and up outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdRange {
    pub container: u32,
    pub host: u32,
    pub length: u32,
}

/// The UID and GID maps of a user namespace (a Kubernetes pod with `hostUsers: false`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdMaps {
    pub uids: Vec<IdRange>,
    pub gids: Vec<IdRange>,
}

impl IdMaps {
    /// The highest container GID mapped, if any.
    pub fn top_gid(&self) -> Option<u32> {
        self.gids.iter().map(|r| r.container + (r.length - 1)).max()
    }
}

/// The content of a `uid_map` or `gid_map` file: one `<container> <host> <length>` line per range.
pub fn map_file(ranges: &[IdRange]) -> String {
    ranges
        .iter()
        .map(|r| format!("{} {} {}\n", r.container, r.host, r.length))
        .collect()
}

/// Write the UID and GID maps of the user namespace of process `pid`. The caller is root,
/// so no newuidmap is needed, and `setgroups` stays allowed.
pub fn write_maps(pid: u32, maps: &IdMaps) -> Result<()> {
    for (file, ranges) in [("uid_map", &maps.uids), ("gid_map", &maps.gids)] {
        // The kernel takes a map in one write only.
        std::fs::write(format!("/proc/{pid}/{file}"), map_file(ranges)).map_err(|e| {
            Error::io(
                "cannot map the IDs of the pod's user namespace",
                &e,
                "check that podbag cri serve runs as root",
            )
        })?;
    }
    Ok(())
}

/// A sleeping process in a new user namespace with no maps yet.
#[cfg(all(test, target_os = "linux"))]
fn new_user_ns_sleeper() -> std::process::Child {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new("sleep");
    cmd.arg("60");
    // SAFETY: unshare is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            if libc::unshare(libc::CLONE_NEWUSER) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    // spawn returns once the child has execed sleep, so the namespace exists.
    cmd.spawn().unwrap()
}

/// A user namespace with these maps, kept by the returned open file (tests only).
#[cfg(all(test, target_os = "linux"))]
pub(crate) fn test_user_ns(maps: &IdMaps) -> std::fs::File {
    let mut sleeper = new_user_ns_sleeper();
    let written = write_maps(sleeper.id(), maps);
    let file = std::fs::File::open(format!("/proc/{}/ns/user", sleeper.id()));
    let _ = sleeper.kill();
    let _ = sleeper.wait();
    written.unwrap();
    file.unwrap()
}

/// Find the first `name:start:count` line for this user, by name or by numeric ID.
pub fn parse_subid(content: &str, user: &str, uid: u32) -> Option<SubIdRange> {
    let uid = uid.to_string();
    content.lines().find_map(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            return None;
        }
        let mut parts = line.split(':');
        let (name, start, count) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() || (name != user && name != uid) {
            return None;
        }
        Some(SubIdRange {
            start: start.parse().ok()?,
            count: count.parse().ok()?,
        })
    })
}

/// The user name for a numeric ID in /etc/passwd content.
pub fn user_name(passwd: &str, uid: u32) -> Option<String> {
    let uid = uid.to_string();
    passwd.lines().find_map(|line| {
        let mut parts = line.split(':');
        let name = parts.next()?;
        let _password = parts.next()?;
        (parts.next()? == uid).then(|| name.to_string())
    })
}

/// Arguments for newuidmap/newgidmap: container ID 0 is the caller, IDs from 1 are the range.
pub fn newidmap_args(pid: u32, host_id: u32, range: SubIdRange) -> Vec<String> {
    [pid, 0, host_id, 1, 1, range.start, range.count]
        .iter()
        .map(u32::to_string)
        .collect()
}

/// The name looked up in /etc/subuid and /etc/subgid: the /etc/passwd name, else `$USER`
/// (directory users such as LDAP are not in /etc/passwd), else the numeric ID.
pub fn current_user(passwd: Option<&str>, env_user: Option<&str>, uid: u32) -> String {
    passwd
        .and_then(|p| user_name(p, uid))
        .or_else(|| env_user.filter(|u| !u.is_empty()).map(String::from))
        .unwrap_or_else(|| uid.to_string())
}

/// `current_user` for this process.
pub fn this_user(uid: u32) -> String {
    current_user(
        std::fs::read_to_string("/etc/passwd").ok().as_deref(),
        std::env::var("USER").ok().as_deref(),
        uid,
    )
}

/// Write the UID and GID maps of process `pid` with newuidmap and newgidmap.
pub fn apply_id_maps(pid: u32, uid: u32, gid: u32) -> Result<()> {
    let user = this_user(uid);

    let newuidmap = find_in_path("newuidmap")?;
    let newgidmap = find_in_path("newgidmap")?;
    let uid_range = read_range(SUBUID, &user, uid)?;
    let gid_range = read_range(SUBGID, &user, uid)?;

    // The two maps do not depend on each other: both tools run at the same time (each
    // is a setuid program that takes about a millisecond to start).
    let uids = start_tool(&newuidmap, &newidmap_args(pid, uid, uid_range));
    let gids = start_tool(&newgidmap, &newidmap_args(pid, gid, gid_range));
    // Both are collected, also when the first failed: no child is left behind.
    let uids = uids.and_then(|child| end_tool(&newuidmap, child));
    let gids = gids.and_then(|child| end_tool(&newgidmap, child));
    uids.and(gids)
}

/// Check that newuidmap and newgidmap can be found, before work that would be wasted
/// without them.
pub fn require_tools() -> Result<()> {
    find_in_path("newuidmap")?;
    find_in_path("newgidmap").map(|_| ())
}

fn find_in_path(tool: &str) -> Result<PathBuf> {
    let path = std::env::var("PATH").unwrap_or_default();
    std::env::split_paths(&path)
        .map(|dir| dir.join(tool))
        .find(|p| p.is_file())
        .ok_or_else(|| {
            Error::new(
                ErrorKind::MissingRequirement,
                WHAT,
                format!("{tool} was not found in PATH"),
                "install the uidmap package (Debian/Ubuntu) or shadow-utils (Fedora)",
            )
        })
}

fn read_range(file: &str, user: &str, uid: u32) -> Result<SubIdRange> {
    let content = std::fs::read_to_string(file).unwrap_or_default();
    parse_subid(&content, user, uid).ok_or_else(|| {
        Error::new(
            ErrorKind::MissingRequirement,
            WHAT,
            format!("{file} has no entry for user {user}"),
            format!("sudo usermod --add-subuids 100000-165535 --add-subgids 100000-165535 {user}"),
        )
    })
}

fn start_tool(tool: &PathBuf, args: &[String]) -> Result<std::process::Child> {
    std::process::Command::new(tool)
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| {
            Error::io(
                WHAT,
                &e,
                format!("check that {} can be run", tool.display()),
            )
        })
}

fn end_tool(tool: &PathBuf, child: std::process::Child) -> Result<()> {
    let out = child.wait_with_output().map_err(|e| {
        Error::io(
            WHAT,
            &e,
            format!("check that {} can be run", tool.display()),
        )
    })?;
    if out.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let why = if stderr.is_empty() {
        format!("{} exited with {}", tool.display(), out.status)
    } else {
        stderr
    };
    Err(Error::new(
        ErrorKind::Runtime,
        WHAT,
        why,
        "check the ranges for your user in /etc/subuid and /etc/subgid; they must not overlap other ranges",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const POD: IdRange = IdRange {
        container: 0,
        host: 2_621_440,
        length: 65_536,
    };

    #[test]
    fn map_files_list_one_range_per_line() {
        assert_eq!(map_file(&[POD]), "0 2621440 65536\n");
        let two = [
            IdRange {
                container: 0,
                host: 1000,
                length: 1,
            },
            IdRange {
                container: 1,
                host: 100_000,
                length: 65_536,
            },
        ];
        assert_eq!(map_file(&two), "0 1000 1\n1 100000 65536\n");
    }

    #[test]
    fn the_top_group_is_the_highest_mapped_container_gid() {
        let maps = IdMaps {
            uids: vec![POD],
            gids: vec![POD],
        };
        assert_eq!(maps.top_gid(), Some(65_535));
        assert_eq!(IdMaps::default().top_gid(), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "needs root: dev/vm.sh test-root"]
    fn write_maps_maps_a_new_user_namespace_as_root() {
        let maps = IdMaps {
            uids: vec![POD],
            gids: vec![POD],
        };
        let mut sleeper = new_user_ns_sleeper();
        let written = write_maps(sleeper.id(), &maps);
        let read = |file: &str| {
            std::fs::read_to_string(format!("/proc/{}/{file}", sleeper.id()))
                .unwrap()
                .split_whitespace()
                .map(String::from)
                .collect::<Vec<_>>()
        };
        let (uids, gids) = (read("uid_map"), read("gid_map"));
        let _ = sleeper.kill();
        let _ = sleeper.wait();
        written.unwrap();
        assert_eq!(uids, ["0", "2621440", "65536"]);
        assert_eq!(gids, ["0", "2621440", "65536"]);
    }

    #[test]
    fn the_user_comes_from_passwd_then_user_then_the_id() {
        let passwd = "root:x:0:0::/root:/bin/sh\nana:x:1000:1000::/home/ana:/bin/sh\n";
        assert_eq!(current_user(Some(passwd), Some("other"), 1000), "ana");
        // Directory users (LDAP, SSSD) are not in /etc/passwd.
        assert_eq!(
            current_user(Some(passwd), Some("ldapuser"), 5000),
            "ldapuser"
        );
        assert_eq!(current_user(None, Some(""), 5000), "5000");
        assert_eq!(current_user(None, None, 5000), "5000");
    }

    const SUBUID: &str = "# comment\n\nroot:100000:65536\nbroken-line\nalice:165536:65536\n1001:300000:1000\nalice:900000:10\n";

    #[test]
    fn parse_subid_matches_by_name_and_takes_the_first_entry() {
        assert_eq!(
            parse_subid(SUBUID, "alice", 1000),
            Some(SubIdRange {
                start: 165536,
                count: 65536
            })
        );
    }

    #[test]
    fn parse_subid_matches_by_numeric_uid() {
        assert_eq!(
            parse_subid(SUBUID, "someone", 1001),
            Some(SubIdRange {
                start: 300000,
                count: 1000
            })
        );
    }

    #[test]
    fn parse_subid_returns_none_without_an_entry() {
        assert_eq!(parse_subid(SUBUID, "nobody", 4242), None);
        assert_eq!(parse_subid("alice:abc:10\nalice:1:\n", "alice", 1000), None);
    }

    #[test]
    fn user_name_reads_passwd() {
        let passwd = "root:x:0:0:root:/root:/bin/bash\nalice:x:1000:1000::/home/alice:/bin/bash\n";
        assert_eq!(user_name(passwd, 1000), Some("alice".to_string()));
        assert_eq!(user_name(passwd, 7), None);
    }

    #[test]
    fn newidmap_args_map_root_to_the_caller_and_the_rest_to_the_range() {
        assert_eq!(
            newidmap_args(
                4321,
                1000,
                SubIdRange {
                    start: 165536,
                    count: 65536
                }
            ),
            ["4321", "0", "1000", "1", "1", "165536", "65536"]
        );
    }
}
