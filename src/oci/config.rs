//! The bundle's `config.json` (OCI runtime spec 1.0.2) for a podbag container spec.
//!
//! podbag keeps what it does for its own containers: Docker's capabilities, the seccomp
//! profile (podbag's deny list, or a `Localhost` profile), the AppArmor profile and the
//! SELinux labels, its masked kernel paths, the same /dev, /proc and /sys, and the same
//! cgroup v2 files. No `process.rlimits` (the container inherits the starter's limits, as
//! podbag's own do), no `linux.sysctl` (they are the pod's).

use std::collections::BTreeMap;

use serde_json::{Value, json};

use crate::credentials::Credentials;
use crate::network::NetworkMode;
use crate::spec::{ContainerSpec, Namespace, OciRuntime};
use crate::volume::{MountSource, Propagation};
use crate::{Error, ErrorKind, Result};

/// The OCI runtime spec version podbag writes.
const OCI_VERSION: &str = "1.0.2";

/// The config for `spec`, with its root filesystem mounted at `root` and the user
/// resolved as `creds`. `swap`: the kernel has swap accounting. `images`: where podbag
/// mounted each image mount on the host, by target.
pub fn bundle_config(
    spec: &ContainerSpec,
    rt: &OciRuntime,
    root: &str,
    creds: &Credentials,
    swap: bool,
    images: &BTreeMap<String, String>,
) -> Result<Value> {
    let keep = kept_capabilities(spec)?;
    let mut linux = json!({
        "namespaces": namespaces(spec),
        "cgroupsPath": rt.cgroups_path,
        "resources": resources(spec, swap)?,
    });
    if let Some(propagation) = rootfs_propagation(spec) {
        linux["rootfsPropagation"] = json!(propagation);
    }
    if let Some(label) = &spec.security.mount_label {
        linux["mountLabel"] = json!(label);
    }
    let (masked, read_only) = crate::linux::kernel_paths(&spec.security);
    let absolute =
        |list: Vec<String>| -> Vec<String> { list.into_iter().map(|p| format!("/{p}")).collect() };
    linux["maskedPaths"] = json!(absolute(masked));
    linux["readonlyPaths"] = json!(absolute(read_only));
    if let Some(seccomp) = seccomp(spec, keep, crate::seccomp::native())? {
        linux["seccomp"] = seccomp;
    }
    let mut config = json!({
        "ociVersion": OCI_VERSION,
        "process": process(spec, creds, keep),
        "root": {"path": root, "readonly": spec.security.read_only_rootfs},
        "mounts": mounts(spec, images)?,
        "linux": linux,
    });
    if spec.namespaces.uts != Namespace::Host {
        config["hostname"] = json!(spec.hostname);
    }
    Ok(config)
}

/// The capabilities the container keeps: all of them when privileged.
fn kept_capabilities(spec: &ContainerSpec) -> Result<u64> {
    if spec.security.privileged {
        return Ok((1u64 << (crate::caps::LAST + 1)) - 1);
    }
    crate::caps::effective(&spec.security.cap_add, &spec.security.cap_drop)
}

fn process(spec: &ContainerSpec, creds: &Credentials, keep: u64) -> Value {
    let creds = crate::linux::with_groups(creds.clone(), &spec.security);
    let caps = crate::caps::names(keep);
    let env: Vec<String> = spec
        .effective_env(&creds.home)
        .into_iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect();
    let mut process = json!({
        "terminal": spec.tty,
        "user": {"uid": creds.uid, "gid": creds.gid, "additionalGids": creds.groups},
        "args": spec.command,
        "env": env,
        "cwd": spec.workdir.as_deref().unwrap_or("/"),
        "capabilities": {"bounding": caps, "effective": caps, "permitted": caps},
        "noNewPrivileges": spec.security.no_new_privileges,
        "oomScoreAdj": spec.security.oom_score_adj.unwrap_or(0),
    });
    // The CRI mapping decided them (privileged containers: only a Localhost AppArmor
    // profile, no SELinux label); the runtime applies them, to execs too.
    if let Some(profile) = &spec.security.apparmor_profile {
        process["apparmorProfile"] = json!(profile);
    }
    if let Some(label) = &spec.security.selinux_label {
        process["selinuxLabel"] = json!(label);
    }
    process
}

/// `linux.rootfsPropagation`, as containerd sets it: `rshared` with a Bidirectional mount
/// (else its mounts could not reach the host's peer group), `rslave` with a
/// HostToContainer one.
fn rootfs_propagation(spec: &ContainerSpec) -> Option<&'static str> {
    let has = |wanted: Propagation| {
        spec.mounts.iter().any(|m| {
            matches!(&m.source, MountSource::Bind { propagation, .. } if *propagation == wanted)
        })
    };
    if has(Propagation::Bidirectional) {
        Some("rshared")
    } else if has(Propagation::HostToContainer) {
        Some("rslave")
    } else {
        None
    }
}

fn mount(destination: &str, kind: &str, source: &str, options: &[&str]) -> Value {
    json!({"destination": destination, "type": kind, "source": source, "options": options})
}

/// The `process` of an exec in the container whose config is `config`: the container's
/// own (user, capabilities, …) with `command`, the environment with `options.env` set
/// over it, and the working directory and terminal of `options`.
pub fn exec_process(
    config: &Value,
    command: &[String],
    options: &crate::containers::ExecOptions,
) -> Result<Value> {
    if options.user.is_some() {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "cannot run a command as another user in a container of an OCI runtime",
            "the runtime runs it as the container's user",
            "leave the user out",
        ));
    }
    let mut process = config["process"].clone();
    let mut env: Vec<String> = process["env"]
        .as_array()
        .map(|list| {
            list.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    for (key, value) in &options.env {
        let line = format!("{key}={value}");
        let prefix = format!("{key}=");
        match env.iter_mut().find(|e| e.starts_with(&prefix)) {
            Some(slot) => *slot = line,
            None => env.push(line),
        }
    }
    process["args"] = json!(command);
    process["env"] = json!(env);
    process["terminal"] = json!(options.tty);
    if let Some(dir) = &options.workdir {
        process["cwd"] = json!(dir);
    }
    Ok(process)
}

/// The kernel's file systems, as podbag mounts them, then the spec's mounts in order. An
/// image mount is a bind of the host folder `images` names for its target.
fn mounts(spec: &ContainerSpec, images: &BTreeMap<String, String>) -> Result<Vec<Value>> {
    let privileged = spec.security.privileged;
    let ro = |options: &[&'static str]| -> Vec<&'static str> {
        let mut o = options.to_vec();
        if !privileged {
            o.push("ro");
        }
        o
    };
    let mut out = vec![
        mount("/proc", "proc", "proc", &["nosuid", "noexec", "nodev"]),
        mount(
            "/dev",
            "tmpfs",
            "tmpfs",
            &["nosuid", "strictatime", "mode=755", "size=65536k"],
        ),
        mount(
            "/dev/pts",
            "devpts",
            "devpts",
            &[
                "nosuid",
                "noexec",
                "newinstance",
                "ptmxmode=0666",
                "mode=0620",
                "gid=5",
            ],
        ),
    ];
    if !spec.mounts.iter().any(|m| m.target == "/dev/shm") {
        out.push(mount(
            "/dev/shm",
            "tmpfs",
            "shm",
            &["nosuid", "noexec", "nodev", "mode=1777", "size=65536k"],
        ));
    }
    out.push(mount(
        "/dev/mqueue",
        "mqueue",
        "mqueue",
        &["nosuid", "noexec", "nodev"],
    ));
    out.push(mount(
        "/sys",
        "sysfs",
        "sysfs",
        &ro(&["nosuid", "noexec", "nodev"]),
    ));
    out.push(mount(
        "/sys/fs/cgroup",
        "cgroup",
        "cgroup",
        &ro(&["nosuid", "noexec", "nodev", "relatime"]),
    ));
    for m in &spec.mounts {
        out.push(match &m.source {
            MountSource::Bind {
                path, propagation, ..
            } => {
                let mut options = vec![
                    "rbind",
                    match propagation {
                        Propagation::Private => "rprivate",
                        Propagation::HostToContainer => "rslave",
                        Propagation::Bidirectional => "rshared",
                    },
                ];
                if m.read_only {
                    options.push("ro");
                }
                mount(&m.target, "bind", path, &options)
            }
            MountSource::Tmpfs { options } => {
                let mut list: Vec<&str> = options.split(',').filter(|o| !o.is_empty()).collect();
                list.extend(["nosuid", "nodev"]);
                if m.read_only {
                    list.push("ro");
                }
                mount(&m.target, "tmpfs", "tmpfs", &list)
            }
            MountSource::Image { .. } if images.contains_key(&m.target) => mount(
                &m.target,
                "bind",
                &images[&m.target],
                &["rbind", "rprivate", "ro", "nosuid", "nodev", "noexec"],
            ),
            _ => {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!("cannot mount {} with an OCI runtime", m.target),
                    "podbag passes only bind, tmpfs and image mounts to an OCI runtime",
                    "use a host path, a tmpfs or an image, or podbag's own runtime",
                ));
            }
        });
    }
    Ok(out)
}

fn namespaces(spec: &ContainerSpec) -> Vec<Value> {
    let entry = |kind: &str, ns: &Namespace| match ns {
        Namespace::Own => Some(json!({"type": kind})),
        Namespace::Join { path } => Some(json!({"type": kind, "path": path})),
        Namespace::Host => None,
    };
    let ns = &spec.namespaces;
    let network = if spec.network == NetworkMode::Host {
        None
    } else {
        match &ns.net {
            Namespace::Join { path } => Some(json!({"type": "network", "path": path})),
            _ => Some(json!({"type": "network"})),
        }
    };
    [
        entry("pid", &ns.pid),
        network,
        entry("ipc", &ns.ipc),
        entry("uts", &ns.uts),
        Some(json!({"type": "mount"})),
        Some(json!({"type": "cgroup"})),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// `linux.resources`: the device rules and the cgroup v2 files podbag writes for its own
/// containers. Also what `update` takes.
pub fn resources(spec: &ContainerSpec, swap: bool) -> Result<Value> {
    let devices: Vec<Value> = if spec.security.privileged {
        vec![json!({"allow": true, "access": "rwm"})]
    } else {
        std::iter::once(json!({"allow": false, "access": "rwm"}))
            .chain(
                crate::cgroup::device_rules(&spec.devices, &spec.device_rules)?
                    .iter()
                    .map(|r| r.oci()),
            )
            .collect()
    };
    let mut files: BTreeMap<String, String> = crate::cgroup::resources::settings(&spec.limits)
        .into_iter()
        .map(|s| (s.file.to_string(), s.value))
        .collect();
    files.extend(
        spec.limits
            .files
            .iter()
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    Ok(json!({"devices": devices, "unified": unified(&files, swap)}))
}

/// The cgroup files for `linux.resources.unified`. Without swap accounting
/// (`swap` false), the `memory.swap.*` files are left out: podbag's own containers skip
/// them, and a runtime would fail on them.
pub fn unified(files: &BTreeMap<String, String>, swap: bool) -> BTreeMap<String, String> {
    files
        .iter()
        .filter(|(k, _)| swap || !k.starts_with("memory.swap."))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// The container's seccomp profile for the runtime: a `Localhost` profile as it applies
/// to this container, else podbag's default filter as an OCI profile: its deny list, then
/// its argument rules (no AF_VSOCK sockets; without CAP_SYS_ADMIN, no new namespaces by
/// clone, and clone3 answers ENOSYS so that the C library falls back to clone). None when
/// seccomp is off (`Unconfined`) or the container is privileged. Refused when podbag has
/// no filter for this CPU (`arch` is `None`), as in podbag's own runtime, rather than
/// running the container unconfined.
fn seccomp(
    spec: &ContainerSpec,
    keep: u64,
    arch: Option<crate::seccomp::Arch>,
) -> Result<Option<Value>> {
    use crate::seccomp::{self, Arch};
    if !spec.security.seccomp || spec.security.privileged {
        return Ok(None);
    }
    let arch = arch.ok_or_else(|| {
        Error::new(
            ErrorKind::Unsupported,
            "cannot apply the seccomp filter",
            "podbag has no filter for this CPU type",
            "run with --security-opt seccomp=unconfined",
        )
    })?;
    if let Some(profile) = &spec.security.seccomp_profile {
        let kernel = crate::linux::kernel_version();
        return seccomp::profile::to_oci(profile, arch, keep, kernel).map(Some);
    }
    let errno = |names: &[&str], ret: u32| json!({"names": names, "action": "SCMP_ACT_ERRNO", "errnoRet": ret});
    let mut syscalls = vec![errno(&seccomp::denied_names(arch, keep), 1)];
    let mut vsock = errno(&["socket"], 1);
    vsock["args"] = json!([{"index": 0, "value": seccomp::AF_VSOCK, "op": "SCMP_CMP_EQ"}]);
    syscalls.push(vsock);
    if keep & seccomp::SYS_ADMIN == 0 {
        for bit in 0..32 {
            let flag = 1u32 << bit;
            if seccomp::NAMESPACE_FLAGS & flag == 0 {
                continue;
            }
            let mut rule = errno(&["clone"], 1);
            rule["args"] = json!([{
                "index": 0, "value": flag, "valueTwo": flag, "op": "SCMP_CMP_MASKED_EQ"
            }]);
            syscalls.push(rule);
        }
        syscalls.push(errno(&["clone3"], libc::ENOSYS as u32));
    }
    Ok(Some(json!({
        "defaultAction": "SCMP_ACT_ALLOW",
        "architectures": [match arch {
            Arch::X86_64 => "SCMP_ARCH_X86_64",
            Arch::Aarch64 => "SCMP_ARCH_AARCH64",
        }],
        "syscalls": syscalls,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{Namespaces, spec_fixture};
    use crate::volume::Mount;

    fn rt() -> OciRuntime {
        OciRuntime {
            handler: "runc".into(),
            path: "/usr/sbin/runc".into(),
            root: "/run/podbag/oci/runc".into(),
            args: Vec::new(),
            cgroups_path: "/kubepods/pod1/c1".into(),
            systemd_cgroup: false,
        }
    }

    fn root_user() -> Credentials {
        Credentials {
            uid: 0,
            gid: 0,
            groups: Vec::new(),
            home: "/root".into(),
        }
    }

    /// A container of a pod with its own network, IPC and UTS namespaces, as the CRI
    /// makes it.
    fn pod_spec() -> ContainerSpec {
        let mut spec = spec_fixture();
        spec.command = vec!["sh".into(), "-c".into(), "echo hi".into()];
        spec.env = vec![("GREETING".into(), "hello".into())];
        spec.hostname = "web-0".into();
        spec.network = NetworkMode::None;
        spec.security.own_group_too = true;
        let join = |kind: &str| Namespace::Join {
            path: format!("/run/podbag/cri/ns/p/{kind}"),
        };
        spec.namespaces = Namespaces {
            net: join("net"),
            ipc: join("ipc"),
            uts: join("uts"),
            pid: Namespace::Own,
            user: None,
        };
        spec
    }

    fn config(spec: &ContainerSpec) -> Value {
        bundle_config(spec, &rt(), "/merged", &root_user(), true, &BTreeMap::new()).unwrap()
    }

    fn sorted(v: &Value) -> Vec<String> {
        let mut list: Vec<String> = v
            .as_array()
            .unwrap()
            .iter()
            .map(|x| x.to_string())
            .collect();
        list.sort();
        list
    }

    #[test]
    fn a_pod_container_joins_the_pods_namespaces() {
        let c = config(&pod_spec());
        let expected = json!([
            {"type": "pid"},
            {"type": "network", "path": "/run/podbag/cri/ns/p/net"},
            {"type": "ipc", "path": "/run/podbag/cri/ns/p/ipc"},
            {"type": "uts", "path": "/run/podbag/cri/ns/p/uts"},
            {"type": "mount"},
            {"type": "cgroup"}
        ]);
        assert_eq!(sorted(&c["linux"]["namespaces"]), sorted(&expected));
        assert_eq!(c["ociVersion"], "1.0.2");
        assert_eq!(c["hostname"], "web-0");
        assert_eq!(c["linux"]["cgroupsPath"], "/kubepods/pod1/c1");
        assert_eq!(c["root"], json!({"path": "/merged", "readonly": false}));
        assert_eq!(c["process"]["args"], json!(["sh", "-c", "echo hi"]));
        assert!(
            c["process"]["env"]
                .as_array()
                .unwrap()
                .contains(&json!("GREETING=hello"))
        );
        assert_eq!(
            c["process"]["user"],
            json!({"uid": 0, "gid": 0, "additionalGids": [0]})
        );
        assert_eq!(c["process"]["cwd"], "/");
        assert!(c["process"].get("rlimits").is_none());
    }

    #[test]
    fn host_namespaces_are_left_out_with_the_hostname() {
        let mut spec = pod_spec();
        spec.network = NetworkMode::Host;
        spec.namespaces = Namespaces {
            net: Namespace::Own,
            ipc: Namespace::Host,
            uts: Namespace::Host,
            pid: Namespace::Own,
            user: None,
        };
        let c = config(&spec);
        let kinds: Vec<&str> = c["linux"]["namespaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["type"].as_str().unwrap())
            .collect();
        assert_eq!(kinds, ["pid", "mount", "cgroup"]);
        assert!(c.get("hostname").is_none());
    }

    #[test]
    fn security_maps_to_capabilities_seccomp_and_kernel_paths() {
        let spec = pod_spec();
        let c = config(&spec);
        assert_eq!(
            c["process"]["capabilities"]["bounding"],
            json!(crate::caps::names(crate::caps::DEFAULT))
        );
        let names = |c: &Value| -> Vec<String> {
            c["linux"]["seccomp"]["syscalls"][0]["names"]
                .as_array()
                .unwrap()
                .iter()
                .map(|n| n.as_str().unwrap().to_string())
                .collect()
        };
        assert!(names(&c).contains(&"mount".to_string()));
        assert!(names(&c).contains(&"keyctl".to_string()));
        assert_eq!(c["linux"]["seccomp"]["defaultAction"], "SCMP_ACT_ALLOW");
        assert_eq!(c["linux"]["seccomp"]["syscalls"][0]["errnoRet"], 1);
        assert!(
            c["linux"]["maskedPaths"]
                .as_array()
                .unwrap()
                .contains(&json!("/proc/kcore"))
        );
        // podbag's argument rules follow the deny list.
        let rules = c["linux"]["seccomp"]["syscalls"]
            .as_array()
            .unwrap()
            .clone();
        let with_name = |rules: &[Value], name: &str| -> Vec<Value> {
            rules
                .iter()
                .filter(|r| r["names"] == json!([name]))
                .cloned()
                .collect()
        };
        assert_eq!(
            with_name(&rules, "socket"),
            [json!({
                "names": ["socket"], "action": "SCMP_ACT_ERRNO", "errnoRet": 1,
                "args": [{"index": 0, "value": 40, "op": "SCMP_CMP_EQ"}]
            })]
        );
        let clone_flags: Vec<u64> = with_name(&rules, "clone")
            .iter()
            .map(|r| {
                assert_eq!(
                    (r["action"].clone(), r["errnoRet"].clone()),
                    (json!("SCMP_ACT_ERRNO"), json!(1))
                );
                let arg = &r["args"][0];
                assert_eq!(
                    (arg["index"].clone(), arg["op"].clone()),
                    (json!(0), json!("SCMP_CMP_MASKED_EQ"))
                );
                assert_eq!(arg["value"], arg["valueTwo"], "{r}");
                arg["value"].as_u64().unwrap()
            })
            .collect();
        // NEWNS, NEWCGROUP, NEWUTS, NEWIPC, NEWUSER, NEWPID, NEWNET: one rule each.
        assert_eq!(
            clone_flags,
            [
                0x0002_0000,
                0x0200_0000,
                0x0400_0000,
                0x0800_0000,
                0x1000_0000,
                0x2000_0000,
                0x4000_0000
            ]
        );
        assert_eq!(
            with_name(&rules, "clone3"),
            [json!({"names": ["clone3"], "action": "SCMP_ACT_ERRNO", "errnoRet": 38})]
        );
        let mut admin = spec.clone();
        admin.security.cap_add = vec!["SYS_ADMIN".into()];
        let a = config(&admin);
        assert!(!names(&a).contains(&"mount".to_string()));
        assert!(names(&a).contains(&"keyctl".to_string()));
        // CAP_SYS_ADMIN lifts the namespace rules, not the AF_VSOCK one.
        let admin_rules = a["linux"]["seccomp"]["syscalls"]
            .as_array()
            .unwrap()
            .clone();
        assert!(with_name(&admin_rules, "clone").is_empty());
        assert!(with_name(&admin_rules, "clone3").is_empty());
        assert_eq!(with_name(&admin_rules, "socket").len(), 1);

        let mut privileged = spec.clone();
        privileged.security.privileged = true;
        let p = config(&privileged);
        assert!(p["linux"].get("seccomp").is_none());
        assert_eq!(
            p["process"]["capabilities"]["bounding"]
                .as_array()
                .unwrap()
                .len(),
            crate::caps::LAST as usize + 1
        );
        assert_eq!(p["linux"]["maskedPaths"], json!([]));
        let sys = p["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["destination"] == "/sys")
            .unwrap();
        assert!(!sys["options"].as_array().unwrap().contains(&json!("ro")));
        assert_eq!(
            p["linux"]["resources"]["devices"],
            json!([{"allow": true, "access": "rwm"}])
        );
        assert_eq!(
            c["linux"]["resources"]["devices"],
            json!([{"allow": false, "access": "rwm"}])
        );
    }

    #[test]
    fn mounts_keep_their_order_propagation_and_read_only() {
        let mut spec = pod_spec();
        let bind = |path: &str, target: &str, propagation, read_only| Mount {
            source: MountSource::Bind {
                path: path.into(),
                propagation,
                shallow_ro: read_only,
            },
            target: target.into(),
            read_only,
            copy_up: false,
        };
        spec.mounts = vec![
            bind("/srv/a", "/a", Propagation::HostToContainer, true),
            bind("/run/podbag/shm", "/dev/shm", Propagation::Private, false),
            Mount {
                source: MountSource::Tmpfs {
                    options: "size=1m".into(),
                },
                target: "/scratch".into(),
                read_only: false,
                copy_up: false,
            },
        ];
        let c = config(&spec);
        let list = c["mounts"].as_array().unwrap();
        let destinations: Vec<&str> = list
            .iter()
            .map(|m| m["destination"].as_str().unwrap())
            .collect();
        assert_eq!(
            destinations,
            [
                "/proc",
                "/dev",
                "/dev/pts",
                "/dev/mqueue",
                "/sys",
                "/sys/fs/cgroup",
                "/a",
                "/dev/shm",
                "/scratch"
            ]
        );
        assert_eq!(list[6]["options"], json!(["rbind", "rslave", "ro"]));
        assert_eq!(list[6]["type"], "bind");
        assert_eq!(list[6]["source"], "/srv/a");
        assert_eq!(list[7]["options"], json!(["rbind", "rprivate"]));
        assert_eq!(list[8]["options"], json!(["size=1m", "nosuid", "nodev"]));
        // A HostToContainer mount makes the root rslave, as containerd does.
        assert_eq!(c["linux"]["rootfsPropagation"], "rslave");
        // Without a mount there, /dev/shm is a tmpfs of its own.
        spec.mounts.clear();
        let c = config(&spec);
        assert!(c["linux"].get("rootfsPropagation").is_none());
        assert!(
            c["mounts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["destination"] == "/dev/shm" && m["type"] == "tmpfs")
        );
    }

    #[test]
    fn a_bidirectional_mount_makes_the_root_shared() {
        let mut spec = pod_spec();
        spec.security.privileged = true;
        let bind = |target: &str, propagation| Mount {
            source: MountSource::Bind {
                path: format!("/srv{target}"),
                propagation,
                shallow_ro: false,
            },
            target: target.into(),
            read_only: false,
            copy_up: false,
        };
        spec.mounts = vec![
            bind("/slave", Propagation::HostToContainer),
            bind("/shared", Propagation::Bidirectional),
        ];
        let c = config(&spec);
        let list = c["mounts"].as_array().unwrap();
        let shared = list.iter().find(|m| m["destination"] == "/shared").unwrap();
        assert_eq!(shared["options"], json!(["rbind", "rshared"]));
        assert_eq!(c["linux"]["rootfsPropagation"], "rshared");
    }

    #[test]
    fn an_image_mount_binds_the_host_folder_podbag_mounted() {
        let mut spec = pod_spec();
        let view = crate::volume::ImageView {
            digest: "sha256:ab".into(),
            lower: "/s/images/ab".into(),
            data: None,
            stage: "/c/image-stage".into(),
        };
        spec.mounts = vec![view.mount("/img", "data")];
        let images = BTreeMap::from([("/img".to_string(), "/c/oci/images/0".to_string())]);
        let c = bundle_config(&spec, &rt(), "/merged", &root_user(), true, &images).unwrap();
        let img = c["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["destination"] == "/img")
            .unwrap()
            .clone();
        assert_eq!(
            img,
            json!({"destination": "/img", "type": "bind", "source": "/c/oci/images/0",
                   "options": ["rbind", "rprivate", "ro", "nosuid", "nodev", "noexec"]})
        );
        // An image mount podbag did not mount is refused.
        let refused = bundle_config(
            &spec,
            &rt(),
            "/merged",
            &root_user(),
            true,
            &BTreeMap::new(),
        );
        assert_eq!(refused.unwrap_err().kind, ErrorKind::Unsupported);
    }

    #[test]
    fn security_profiles_and_labels_reach_the_runtime() {
        let Some(arch) = crate::seccomp::native() else {
            return;
        };
        let mut spec = pod_spec();
        let profile = crate::seccomp::profile::parse(
            r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["mkdir","mkdirat"],"action":"SCMP_ACT_ERRNO","errnoRet":1}]}"#,
        )
        .unwrap();
        spec.security.seccomp_profile = Some(profile.clone());
        spec.security.apparmor_profile = Some("podbag-test".into());
        spec.security.selinux_label = Some("system_u:system_r:container_t:s0:c1,c2".into());
        spec.security.mount_label = Some("system_u:object_r:container_file_t:s0:c1,c2".into());
        let c = config(&spec);
        let keep = kept_capabilities(&spec).unwrap();
        let wanted = crate::seccomp::profile::to_oci(&profile, arch, keep, (0, 0)).unwrap();
        assert_eq!(c["linux"]["seccomp"], wanted);
        assert_eq!(
            c["linux"]["seccomp"]["syscalls"][0]["names"],
            json!(["mkdir", "mkdirat"])
        );
        assert_eq!(c["process"]["apparmorProfile"], "podbag-test");
        assert_eq!(
            c["process"]["selinuxLabel"],
            "system_u:system_r:container_t:s0:c1,c2"
        );
        assert_eq!(
            c["linux"]["mountLabel"],
            "system_u:object_r:container_file_t:s0:c1,c2"
        );
        // An exec gets the same labels (its process is the container's).
        let p = exec_process(&c, &["id".to_string()], &Default::default()).unwrap();
        assert_eq!(p["apparmorProfile"], "podbag-test");
        assert_eq!(p["selinuxLabel"], "system_u:system_r:container_t:s0:c1,c2");
        // Unconfined: no profile; a privileged container gets none either.
        let mut unconfined = spec.clone();
        unconfined.security.seccomp = false;
        assert!(config(&unconfined)["linux"].get("seccomp").is_none());
        let mut privileged = spec.clone();
        privileged.security.privileged = true;
        assert!(config(&privileged)["linux"].get("seccomp").is_none());
        // Without labels or a profile, none of the fields.
        let plain = config(&pod_spec());
        assert!(plain["process"].get("apparmorProfile").is_none());
        assert!(plain["process"].get("selinuxLabel").is_none());
        assert!(plain["linux"].get("mountLabel").is_none());
    }

    #[test]
    fn seccomp_without_a_filter_for_the_cpu_is_refused() -> Result<()> {
        let spec = pod_spec();
        let keep = kept_capabilities(&spec)?;
        // RuntimeDefault and a Localhost profile alike: no filter, no container.
        match seccomp(&spec, keep, None) {
            Err(refused) => {
                assert_eq!(refused.kind, ErrorKind::Unsupported);
                assert_eq!(refused.why, "podbag has no filter for this CPU type");
            }
            Ok(profile) => {
                panic!("RuntimeDefault profile unexpectedly succeeded: {profile:?}")
            }
        }
        let mut localhost = spec.clone();
        localhost.security.seccomp_profile = Some(crate::seccomp::profile::parse(
            r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["mkdir","mkdirat"],"action":"SCMP_ACT_ERRNO","errnoRet":1}]}"#,
        )?);
        match seccomp(&localhost, keep, None) {
            Err(refused) => assert_eq!(refused.kind, ErrorKind::Unsupported),
            Ok(profile) => {
                panic!("Localhost profile unexpectedly succeeded: {profile:?}")
            }
        }
        // Unconfined and privileged containers still get no profile.
        let mut unconfined = spec.clone();
        unconfined.security.seccomp = false;
        assert!(seccomp(&unconfined, keep, None)?.is_none());
        let mut privileged = spec;
        privileged.security.privileged = true;
        assert!(seccomp(&privileged, keep, None)?.is_none());
        Ok(())
    }

    #[test]
    fn an_exec_keeps_the_containers_process_settings() {
        let mut spec = pod_spec();
        spec.env.push(("A".into(), "1".into()));
        let c = config(&spec);
        let options = crate::containers::ExecOptions {
            env: vec![("A".into(), "2".into()), ("B".into(), "3".into())],
            tty: true,
            ..Default::default()
        };
        let p = exec_process(&c, &["id".to_string(), "-u".to_string()], &options).unwrap();
        assert_eq!(p["args"], json!(["id", "-u"]));
        assert_eq!(p["user"], c["process"]["user"]);
        assert_eq!(p["capabilities"], c["process"]["capabilities"]);
        assert_eq!(p["terminal"], true);
        assert_eq!(p["cwd"], "/");
        let env = p["env"].as_array().unwrap();
        assert!(env.contains(&json!("A=2")) && env.contains(&json!("B=3")));
        assert!(!env.contains(&json!("A=1")));
        assert!(env.contains(&json!("GREETING=hello")));
        let as_other = crate::containers::ExecOptions {
            user: Some("nobody".into()),
            ..Default::default()
        };
        assert_eq!(
            exec_process(&c, &["id".to_string()], &as_other)
                .unwrap_err()
                .kind,
            ErrorKind::Unsupported
        );
    }

    #[test]
    fn unified_drops_swap_files_without_swap_accounting() {
        let files = BTreeMap::from([
            ("memory.max".to_string(), "64".to_string()),
            ("memory.swap.max".to_string(), "0".to_string()),
        ]);
        assert_eq!(unified(&files, true), files);
        assert_eq!(
            unified(&files, false).keys().collect::<Vec<_>>(),
            ["memory.max"]
        );
    }

    #[test]
    fn resources_carry_the_limits_as_cgroup_files() {
        let mut spec = pod_spec();
        spec.limits.memory = Some(64 << 20);
        spec.limits.files.insert("cpu.weight".into(), "20".into());
        let r = resources(&spec, false).unwrap();
        assert_eq!(
            r["unified"],
            json!({"memory.max": "67108864", "cpu.weight": "20"})
        );
    }
}
