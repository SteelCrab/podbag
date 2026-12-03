//! From the kubelet's words to podbag's: a CRI container config becomes a podbag container
//! spec. Pure functions; the caller reads the files and the image.

use std::collections::BTreeMap;

use super::pb;
use crate::cgroup::Limits;
use crate::idmap::{IdMaps, IdRange};
use crate::image::Image;
use crate::spec::{ContainerSpec, Device, Namespace, Namespaces, Rootfs, Security};
use crate::volume::{ImageView, Mount, MountSource, Propagation};
use crate::{Error, ErrorKind, Result};

/// Where cgroup v2 is mounted.
const CGROUP_ROOT: &str = "/sys/fs/cgroup";

/// How the kubelet names cgroups.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CgroupDriver {
    Cgroupfs,
    Systemd,
}

/// The cgroup directory of a container of `id` under the kubelet's `parent`: a cgroupfs
/// path (`/kubepods/burstable/pod<uid>`), or a systemd slice
/// (`kubepods-burstable-pod<uid>.slice`, whose path holds every slice above it). Without a
/// parent (a pod made by hand), podbag's own group.
pub fn cgroup_path(driver: CgroupDriver, parent: &str, id: &str) -> Result<String> {
    let root = CGROUP_ROOT;
    let bad = |why: &str| {
        Error::new(
            ErrorKind::InvalidInput,
            format!("invalid cgroup parent {parent:?}"),
            why,
            "check the kubelet's cgroup driver: it must match `podbag cri serve --cgroup-driver`",
        )
    };
    if parent.is_empty() {
        return Ok(format!("{root}/podbag/{id}"));
    }
    if parent.split('/').any(|p| p == "..") {
        return Err(bad("it leaves the cgroup tree"));
    }
    match driver {
        CgroupDriver::Cgroupfs => {
            if parent.ends_with(".slice") && !parent.contains('/') {
                return Err(bad("this is a systemd slice, and the driver is cgroupfs"));
            }
            Ok(format!("{root}/{}/{id}", parent.trim_matches('/')))
        }
        CgroupDriver::Systemd => {
            let Some(name) = parent.strip_suffix(".slice").filter(|n| !n.contains('/')) else {
                return Err(bad(
                    "the systemd driver takes a slice name, like kubepods.slice",
                ));
            };
            Ok(format!("{root}/{}/podbag-{id}.scope", slice_path(name)))
        }
    }
}

/// `linux.cgroupsPath` for an OCI runtime, and whether it takes `--systemd-cgroup`: the
/// same group as [`cgroup_path`]. cgroupfs: the path under the cgroup root; systemd:
/// `<slice>:podbag:<id>` (systemd names the scope `podbag-<id>.scope`). Without a parent,
/// podbag's own group, as a path.
pub fn oci_cgroups_path(driver: CgroupDriver, parent: &str, id: &str) -> Result<(String, bool)> {
    if parent.is_empty() {
        return Ok((format!("/podbag/{id}"), false));
    }
    let path = cgroup_path(driver, parent, id)?;
    Ok(match driver {
        CgroupDriver::Cgroupfs => (path[CGROUP_ROOT.len()..].to_string(), false),
        CgroupDriver::Systemd => (format!("{parent}:podbag:{id}"), true),
    })
}

/// `a-b-c` (a slice name without `.slice`) → `a.slice/a-b.slice/a-b-c.slice`, as systemd
/// nests slices; `-` is the root slice.
fn slice_path(name: &str) -> String {
    if name == "-" || name.is_empty() {
        return String::new();
    }
    let parts: Vec<&str> = name.split('-').collect();
    (1..=parts.len())
        .map(|n| format!("{}.slice", parts[..n].join("-")))
        .collect::<Vec<_>>()
        .join("/")
}

/// The cgroup files for the kubelet's resources (cgroup v2, as runc converts them).
pub fn resource_files(r: &pb::LinuxContainerResources) -> BTreeMap<String, String> {
    let mut files = BTreeMap::new();
    let mut set = |k: &str, v: String| {
        files.insert(k.to_string(), v);
    };
    if r.cpu_shares > 0 {
        set("cpu.weight", cpu_weight(r.cpu_shares as u64).to_string());
    }
    if r.cpu_quota != 0 || r.cpu_period != 0 {
        let period = if r.cpu_period > 0 {
            r.cpu_period
        } else {
            crate::cgroup::CPU_PERIOD as i64
        };
        let quota = if r.cpu_quota > 0 {
            r.cpu_quota.to_string()
        } else {
            "max".to_string()
        };
        set("cpu.max", format!("{quota} {period}"));
    }
    if r.memory_limit_in_bytes > 0 {
        set("memory.max", r.memory_limit_in_bytes.to_string());
        // The kubelet gives memory plus swap; cgroup v2 counts swap alone.
        match r.memory_swap_limit_in_bytes {
            -1 => set("memory.swap.max", "max".into()),
            s if s > 0 => set(
                "memory.swap.max",
                s.saturating_sub(r.memory_limit_in_bytes).max(0).to_string(),
            ),
            _ => {}
        }
    }
    if !r.cpuset_cpus.is_empty() {
        set("cpuset.cpus", r.cpuset_cpus.clone());
    }
    if !r.cpuset_mems.is_empty() {
        set("cpuset.mems", r.cpuset_mems.clone());
    }
    for h in &r.hugepage_limits {
        if !h.page_size.is_empty() && !h.page_size.contains('/') {
            set(&format!("hugetlb.{}.max", h.page_size), h.limit.to_string());
        }
    }
    for (k, v) in &r.unified {
        set(k, v.clone());
    }
    files
}

/// cgroup v1 CPU shares (2–262144) as a cgroup v2 weight (1–10000), runc's formula.
pub fn cpu_weight(shares: u64) -> u64 {
    let shares = shares.clamp(2, 262_144);
    1 + ((shares - 2) * 9999) / 262_142
}

/// The kubelet's resources as podbag limits.
pub fn limits(r: Option<&pb::LinuxContainerResources>) -> Limits {
    Limits {
        files: r.map(resource_files).unwrap_or_default(),
        ..Default::default()
    }
}

/// Where the container's log goes: the pod's log folder and the container's own path.
pub fn log_file(log_directory: &str, log_path: &str) -> Option<String> {
    if log_path.is_empty() {
        return None;
    }
    if log_path.starts_with('/') || log_directory.is_empty() {
        return Some(log_path.to_string());
    }
    Some(format!(
        "{}/{log_path}",
        log_directory.trim_end_matches('/')
    ))
}

/// The pod a container goes into, as the mapping needs it.
#[derive(Debug, Clone, Default)]
pub struct PodView {
    pub hostname: String,
    pub log_directory: String,
    pub cgroup_parent: String,
    /// The pod's network namespace; None: the host's network.
    pub net: Option<String>,
    /// The pod's IPC namespace; None: the host's.
    pub ipc: Option<String>,
    /// The pod's UTS namespace; None: the host's.
    pub uts: Option<String>,
    /// The pod's PID namespace, when its containers share one.
    pub pid: Option<String>,
    /// The pod's own files: `hostname` and `resolv.conf`.
    pub files: String,
    /// The pod's /dev/shm, shared by its containers (none with the host's IPC).
    pub shm: Option<String>,
    pub labels: BTreeMap<String, String>,
    /// The pod's SELinux level, where SELinux is on.
    pub selinux_level: Option<String>,
    /// The pod's user namespace (`hostUsers: false`); None: the host's.
    pub userns: Option<PodUserNs>,
}

/// A pod's user namespace: the file that holds it and its ID maps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodUserNs {
    pub path: String,
    pub maps: IdMaps,
}

/// The most ranges a `uid_map` or `gid_map` takes.
const MAX_RANGES: usize = 340;
/// The host IDs below this belong to the host (the kubelet never maps them to a pod).
const FIRST_POD_HOST_ID: u32 = 65_536;
/// A `uid_map` or `gid_map` is written in one write, shorter than a page: the smallest
/// page Linux has.
const MAP_TEXT_LIMIT: usize = 4096;

/// The user namespace the kubelet asks for (`hostUsers: false`): the pod's mode with its
/// ID maps; None for the node's.
pub fn user_namespace(ns: &pb::NamespaceOption) -> Result<Option<IdMaps>> {
    let Some(opts) = &ns.userns_options else {
        return Ok(None);
    };
    let bad = |why: &str, next: &str| {
        Error::new(
            ErrorKind::InvalidInput,
            "cannot make the pod's user namespace",
            why,
            next,
        )
    };
    match pb::NamespaceMode::try_from(opts.mode) {
        Ok(pb::NamespaceMode::Node) => return Ok(None),
        Ok(pb::NamespaceMode::Pod) => {}
        _ => {
            return Err(bad(
                "user namespaces belong to the pod",
                "use the POD or NODE mode for the user namespace",
            ));
        }
    }
    for (kind, given) in [("UID", &opts.uids), ("GID", &opts.gids)] {
        if given.is_empty() || given.len() > MAX_RANGES {
            return Err(bad(
                &format!("the {kind} mappings must have 1 to {MAX_RANGES} ranges"),
                "check the kubelet's user namespace settings",
            ));
        }
        let fits = |m: &pb::IdMapping| {
            m.length >= 1
                && m.host_id.checked_add(m.length).is_some()
                && m.container_id.checked_add(m.length).is_some()
        };
        if !given.iter().all(fits) {
            return Err(bad(
                &format!("a {kind} mapping is empty or goes past the largest ID"),
                "check the kubelet's user namespace settings",
            ));
        }
        if given.iter().any(|m| m.host_id < FIRST_POD_HOST_ID) {
            return Err(bad(
                &format!(
                    "a {kind} mapping uses host IDs below {FIRST_POD_HOST_ID}, which belong to the host"
                ),
                "map the pod to host IDs from 65536 up, as the kubelet does",
            ));
        }
        if crate::idmap::map_file(&ranges(given)).len() >= MAP_TEXT_LIMIT {
            return Err(bad(
                &format!("the {kind} mappings are longer than the kernel takes in one write"),
                "use fewer ranges",
            ));
        }
        if !given.iter().any(|m| m.container_id == 0) {
            return Err(bad(
                &format!("no {kind} mapping covers container ID 0"),
                "map container ID 0",
            ));
        }
    }
    let node = pb::NamespaceMode::Node as i32;
    if [ns.network, ns.ipc, ns.pid].contains(&node) {
        return Err(bad(
            "a pod with its own user namespace needs its own network, IPC and PID namespaces",
            "leave hostNetwork, hostIPC and hostPID out",
        ));
    }
    Ok(Some(IdMaps {
        uids: ranges(&opts.uids),
        gids: ranges(&opts.gids),
    }))
}

fn ranges(given: &[pb::IdMapping]) -> Vec<IdRange> {
    given
        .iter()
        .map(|m| IdRange {
            container: m.container_id,
            host: m.host_id,
            length: m.length,
        })
        .collect()
}

/// What the caller found out for the container: the PID namespace of a target container,
/// the files it names.
#[derive(Debug, Clone, Default)]
pub struct Found {
    /// `/proc/<pid>/ns/pid` of the container a `TARGET` PID namespace names.
    pub target_pid_ns: Option<String>,
    /// The text of the `Localhost` seccomp profile file.
    pub seccomp_profile: Option<String>,
    /// AppArmor is enabled on the node, and its parser installed.
    pub apparmor: bool,
    /// SELinux is enabled on the node.
    pub selinux: bool,
}

/// The settings of a podbag container for the kubelet's container `config` in `pod`, on
/// `image`. `rootfs` and `digest` come from the store, and so does `volumes`: one view
/// per mount of `config` that names an image (an image volume), in their order.
#[allow(clippy::too_many_arguments)]
pub fn container_spec(
    id: &str,
    name: &str,
    config: &pb::ContainerConfig,
    pod: &PodView,
    image: &Image,
    rootfs: Rootfs,
    digest: String,
    volumes: &[ImageView],
    driver: CgroupDriver,
    found: &Found,
) -> Result<ContainerSpec> {
    let linux = config.linux.clone().unwrap_or_default();
    let sc = linux.security_context.clone().unwrap_or_default();
    let nonempty = |v: &Vec<String>| (!v.is_empty()).then(|| v.clone());
    let command = crate::container::command_line(
        &image.config,
        nonempty(&config.command).as_deref(),
        nonempty(&config.args).as_deref(),
    )?;
    let mut env = image.config.env.clone();
    env.extend(config.envs.iter().map(|kv| {
        (
            kv.key.clone(),
            String::from_utf8_lossy(&kv.value).into_owned(),
        )
    }));
    let workdir = Some(config.working_dir.clone())
        .filter(|w| !w.is_empty())
        .or_else(|| image.config.workdir.clone());

    let security = security(&sc, linux.resources.as_ref(), pod, found)?;
    let user = user(&sc, image.config.user.as_deref())?;

    let ns_opts = sc.namespace_options.clone().unwrap_or_default();
    let pid = match pb::NamespaceMode::try_from(ns_opts.pid).unwrap_or(pb::NamespaceMode::Container)
    {
        pb::NamespaceMode::Node => Namespace::Host,
        pb::NamespaceMode::Pod => match &pod.pid {
            Some(path) => Namespace::Join { path: path.clone() },
            None => Namespace::Own,
        },
        pb::NamespaceMode::Target => match &found.target_pid_ns {
            Some(path) => Namespace::Join { path: path.clone() },
            None => {
                return Err(Error::new(
                    ErrorKind::NotFound,
                    "cannot share the target's PID namespace",
                    format!("container {} does not run", ns_opts.target_id),
                    "start the target container first",
                ));
            }
        },
        pb::NamespaceMode::Container => Namespace::Own,
    };
    let join = |path: &Option<String>| match path {
        Some(p) => Namespace::Join { path: p.clone() },
        None => Namespace::Host,
    };
    let (network, net) = match &pod.net {
        Some(p) => (
            crate::network::NetworkMode::None,
            Namespace::Join { path: p.clone() },
        ),
        None => (crate::network::NetworkMode::Host, Namespace::Own),
    };
    let pod_maps = pod.userns.as_ref().map(|u| &u.maps);
    if let Some(own) = user_namespace(&ns_opts)?
        && pod_maps != Some(&own)
    {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "cannot give the container its own user namespace",
            "a container shares the user namespace of its pod, with the same mappings",
            "set hostUsers on the pod, not on the container",
        ));
    }
    let namespaces = Namespaces {
        net,
        ipc: join(&pod.ipc),
        uts: join(&pod.uts),
        pid,
        user: pod.userns.as_ref().map(|u| u.path.clone()),
    };

    let mut mounts: Vec<Mount> = Vec::new();
    let given = |target: &str| config.mounts.iter().any(|m| m.container_path == target);
    let bind = |path: String, target: &str, read_only: bool| Mount {
        source: MountSource::Bind {
            path,
            propagation: Propagation::Private,
            shallow_ro: false,
        },
        target: target.to_string(),
        read_only,
        copy_up: false,
    };
    for (file, target) in [
        ("hostname", "/etc/hostname"),
        ("resolv.conf", "/etc/resolv.conf"),
    ] {
        if !given(target) {
            mounts.push(bind(
                format!("{}/{file}", pod.files),
                target,
                security.read_only_rootfs,
            ));
        }
    }
    if let (Some(shm), false) = (&pod.shm, given("/dev/shm")) {
        mounts.push(bind(shm.clone(), "/dev/shm", false));
    }
    let mut views = volumes.iter();
    for m in &config.mounts {
        if m.image.is_some() {
            mounts.push(image_mount(m, views.next())?);
            continue;
        }
        if m.container_path.is_empty() || m.host_path.is_empty() {
            continue;
        }
        let private = m.propagation == pb::MountPropagation::PropagationPrivate as i32;
        if m.recursive_read_only && !(m.readonly && private) {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("cannot mount {} recursively read-only", m.container_path),
                "a recursive read-only mount must be read-only, without propagation",
                "set readOnly, and leave mountPropagation out",
            ));
        }
        let mapped = !m.uid_mappings.is_empty() || !m.gid_mappings.is_empty();
        let matches_pod = |maps: &IdMaps| {
            ranges(&m.uid_mappings) == maps.uids && ranges(&m.gid_mappings) == maps.gids
        };
        match pod_maps {
            None if mapped => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!("cannot map the IDs of {}", m.container_path),
                    "the pod has no user namespace of its own",
                    "set hostUsers: false on the pod, or leave the mount's mappings out",
                ));
            }
            Some(maps) if mapped && !matches_pod(maps) => {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!("cannot map the IDs of {}", m.container_path),
                    "a mount's mappings must be the pod's",
                    "use the pod's user namespace mappings for the mount",
                ));
            }
            Some(_) if !private => {
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    format!("cannot mount {} with propagation", m.container_path),
                    "in a pod with its own user namespace (hostUsers: false) a mount is a private copy with the pod's IDs: it neither receives the host's mounts nor sends its own (HostToContainer, Bidirectional)",
                    "leave mountPropagation out, or run the pod with hostUsers: true",
                ));
            }
            _ => {}
        }
        let propagation = match pb::MountPropagation::try_from(m.propagation) {
            Ok(pb::MountPropagation::PropagationHostToContainer) => Propagation::HostToContainer,
            Ok(pb::MountPropagation::PropagationBidirectional) => Propagation::Bidirectional,
            _ => Propagation::Private,
        };
        mounts.push(Mount {
            source: MountSource::Bind {
                path: m.host_path.clone(),
                propagation,
                shallow_ro: m.readonly && !m.recursive_read_only,
            },
            target: m.container_path.clone(),
            read_only: m.readonly,
            copy_up: false,
        });
    }
    let devices = config
        .devices
        .iter()
        .map(|d| Device {
            host: d.host_path.clone(),
            container: if d.container_path.is_empty() {
                d.host_path.clone()
            } else {
                d.container_path.clone()
            },
            access: if d.permissions.is_empty() {
                "rwm".into()
            } else {
                d.permissions.clone()
            },
        })
        .collect();

    let mut labels = pod.labels.clone();
    labels.extend(config.labels.iter().map(|(k, v)| (k.clone(), v.clone())));
    Ok(ContainerSpec {
        id: id.to_string(),
        rootfs,
        command,
        env,
        workdir,
        hostname: if pod.hostname.is_empty() {
            crate::id::short_id(id).to_string()
        } else {
            pod.hostname.clone()
        },
        user,
        image: Some(digest),
        image_name: Some(image.name.clone()),
        name: name.to_string(),
        auto_remove: false,
        tty: config.tty,
        interactive: config.stdin,
        detach: true,
        labels,
        limits: limits(linux.resources.as_ref()),
        cgroup: crate::cgroup::Placement::Exact {
            path: cgroup_path(driver, &pod.cgroup_parent, id)?,
        },
        security,
        mounts,
        network,
        publish: Vec::new(),
        aliases: Vec::new(),
        extra_hosts: Vec::new(),
        dns: Default::default(),
        stop_timeout: None,
        restart: Default::default(),
        health: None,
        console_size: None,
        extra_networks: Vec::new(),
        fixed_addresses: Default::default(),
        namespaces,
        devices,
        device_rules: Vec::new(),
        gpu_requests: Vec::new(),
        log_config: Default::default(),
        cri_log: log_file(&pod.log_directory, &config.log_path),
        stdin_fifo: None,
        oci: None,
        restore: None,
    })
}

/// A Kubernetes image volume: `view` is the image of mount `m`. It is always read-only and
/// noexec, whatever the kubelet's `readonly` says.
fn image_mount(m: &pb::Mount, view: Option<&ImageView>) -> Result<Mount> {
    let what = || format!("cannot mount {}", m.container_path);
    // Not skipped, as other mounts without a target are: the views follow image mounts.
    if m.container_path.is_empty() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "cannot mount an image volume",
            "the mount has no container path",
            "give the volume mount a mountPath",
        ));
    }
    if !m.host_path.is_empty() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            what(),
            "a mount names both a host path and an image",
            "give one of them",
        ));
    }
    let sub = &m.image_sub_path;
    if sub.starts_with('/') || sub.split('/').any(|part| part == "..") {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            what(),
            "the image sub path must be relative, without ..",
            "check the volume mount's subPath",
        ));
    }
    let view = view.ok_or_else(|| {
        Error::new(
            ErrorKind::Internal,
            what(),
            "no image was found for this image volume",
            "report this bug",
        )
    })?;
    Ok(view.mount(&m.container_path, sub))
}

/// The user to run as: the kubelet's user (a name or a uid), else the image's; with the
/// kubelet's group, else the one the user part gives.
pub fn user(
    sc: &pb::LinuxContainerSecurityContext,
    image_user: Option<&str>,
) -> Result<Option<String>> {
    let given = if !sc.run_as_username.is_empty() {
        Some(sc.run_as_username.clone())
    } else {
        sc.run_as_user.as_ref().map(|uid| uid.value.to_string())
    };
    match (given, &sc.run_as_group) {
        (Some(u), Some(g)) => Ok(Some(format!("{u}:{}", g.value))),
        (None, Some(_)) => Err(Error::new(
            ErrorKind::InvalidInput,
            "cannot set the container's group",
            "a group is given without a user",
            "give runAsUser too",
        )),
        (Some(u), None) => Ok(Some(u)),
        (None, None) => Ok(image_user.filter(|u| !u.is_empty()).map(str::to_string)),
    }
}

/// The seccomp profile a container asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SeccompChoice {
    Unconfined,
    RuntimeDefault,
    /// A profile file on the node: an absolute path.
    Localhost(String),
}

/// The seccomp profile of the security context: its `seccomp` field, else the deprecated
/// `seccomp_profile_path`.
#[allow(deprecated)]
pub fn seccomp_choice(sc: &pb::LinuxContainerSecurityContext) -> Result<SeccompChoice> {
    use pb::security_profile::ProfileType;
    let invalid = |why: String| {
        Error::new(
            ErrorKind::InvalidInput,
            "cannot apply the seccomp profile",
            why,
            "give the absolute path of a profile file on the node",
        )
    };
    let local = |path: &str| {
        if path.starts_with('/') {
            Ok(SeccompChoice::Localhost(path.to_string()))
        } else {
            Err(invalid(format!(
                "the profile path {path:?} is not absolute"
            )))
        }
    };
    match &sc.seccomp {
        Some(p) => match ProfileType::try_from(p.profile_type) {
            Ok(ProfileType::RuntimeDefault) => Ok(SeccompChoice::RuntimeDefault),
            Ok(ProfileType::Unconfined) => Ok(SeccompChoice::Unconfined),
            Ok(ProfileType::Localhost) => local(&p.localhost_ref),
            _ => Err(Error::new(
                ErrorKind::Unsupported,
                "cannot apply the seccomp profile",
                "podbag cannot pull seccomp profiles (the OCI profile type)",
                "use a Localhost profile file on the node, RuntimeDefault or Unconfined",
            )),
        },
        None => match sc.seccomp_profile_path.as_str() {
            "runtime/default" | "docker/default" => Ok(SeccompChoice::RuntimeDefault),
            "unconfined" | "" => Ok(SeccompChoice::Unconfined),
            other => match other.strip_prefix("localhost/") {
                Some(path) => local(path),
                None => Err(invalid(format!("unknown seccomp profile {other:?}"))),
            },
        },
    }
}

/// The AppArmor profile a container asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppArmorChoice {
    RuntimeDefault,
    Unconfined,
    /// A profile loaded on the node, by name.
    Localhost(String),
}

/// The AppArmor profile of the security context: its `apparmor` field, else the
/// deprecated `apparmor_profile`; `None` when it asks for none.
#[allow(deprecated)]
pub fn apparmor_choice(sc: &pb::LinuxContainerSecurityContext) -> Result<Option<AppArmorChoice>> {
    use pb::security_profile::ProfileType;
    let invalid = |why: String| {
        Error::new(
            ErrorKind::InvalidInput,
            "cannot apply the AppArmor profile",
            why,
            "use RuntimeDefault, Unconfined, or Localhost with the name of a loaded profile",
        )
    };
    let local = |name: &str| match name.strip_prefix("localhost/").unwrap_or(name) {
        "" => Err(invalid("a Localhost profile needs a name".into())),
        name => Ok(Some(AppArmorChoice::Localhost(name.to_string()))),
    };
    match &sc.apparmor {
        Some(p) => match ProfileType::try_from(p.profile_type) {
            Ok(ProfileType::RuntimeDefault) => Ok(Some(AppArmorChoice::RuntimeDefault)),
            Ok(ProfileType::Unconfined) => Ok(Some(AppArmorChoice::Unconfined)),
            Ok(ProfileType::Localhost) => local(&p.localhost_ref),
            _ => Err(invalid(
                "AppArmor profiles are RuntimeDefault, Unconfined or Localhost".into(),
            )),
        },
        None => match sc.apparmor_profile.as_str() {
            "" => Ok(None),
            "runtime/default" => Ok(Some(AppArmorChoice::RuntimeDefault)),
            "unconfined" => Ok(Some(AppArmorChoice::Unconfined)),
            other if other.starts_with("localhost/") => local(other),
            other => Err(invalid(format!("unknown AppArmor profile {other:?}"))),
        },
    }
}

/// The AppArmor profile of a container, as containerd chooses it: where AppArmor is on,
/// podbag's default unless the container asks otherwise, and none for a privileged
/// container that names no profile. Where it is off, a profile asked for is refused.
fn apparmor_profile(
    sc: &pb::LinuxContainerSecurityContext,
    enabled: bool,
) -> Result<Option<String>> {
    let choice = apparmor_choice(sc)?;
    if !enabled {
        let asked = match &choice {
            None | Some(AppArmorChoice::Unconfined) => return Ok(None),
            Some(AppArmorChoice::RuntimeDefault) => "RuntimeDefault",
            Some(AppArmorChoice::Localhost(name)) => name.as_str(),
        };
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!("cannot apply the AppArmor profile {asked}"),
            "AppArmor is not enabled on this node",
            "ask for no AppArmor profile, or enable AppArmor on the node",
        ));
    }
    Ok(match choice {
        Some(AppArmorChoice::Unconfined) => None,
        None | Some(AppArmorChoice::RuntimeDefault) if sc.privileged => None,
        None | Some(AppArmorChoice::RuntimeDefault) => {
            Some(crate::lsm::APPARMOR_DEFAULT.to_string())
        }
        Some(AppArmorChoice::Localhost(name)) => Some(name),
    })
}

/// The SELinux level of a new pod: its own, else a random one that no pod in `used` has.
pub fn pod_selinux_level(
    opts: Option<&pb::SeLinuxOption>,
    used: &[String],
    next: impl FnMut() -> u32,
) -> String {
    match opts.map(|o| o.level.as_str()).filter(|l| !l.is_empty()) {
        Some(level) => level.to_string(),
        None => crate::lsm::pick_level(used, next),
    }
}

/// The SELinux labels of a container in `pod` (process, files), where SELinux is on: the
/// container's options over the defaults, with the pod's level unless it has its own.
/// None for a privileged container, or one in a pod without a level.
fn selinux_labels(
    sc: &pb::LinuxContainerSecurityContext,
    pod: &PodView,
    enabled: bool,
) -> Result<(Option<String>, Option<String>)> {
    let Some(pod_level) = pod
        .selinux_level
        .as_deref()
        .filter(|_| enabled && !sc.privileged)
    else {
        return Ok((None, None));
    };
    let o = sc.selinux_options.clone().unwrap_or_default();
    let level = if o.level.is_empty() {
        pod_level
    } else {
        o.level.as_str()
    };
    let (process, file) = crate::lsm::selinux_labels(&o.user, &o.role, &o.r#type, level)?;
    Ok((Some(process), Some(file)))
}

/// The security settings for the kubelet's security context, for a container in `pod`.
/// A `Localhost` seccomp profile comes as text in `found`.
pub fn security(
    sc: &pb::LinuxContainerSecurityContext,
    resources: Option<&pb::LinuxContainerResources>,
    pod: &PodView,
    found: &Found,
) -> Result<Security> {
    let caps = sc.capabilities.clone().unwrap_or_default();
    let (seccomp, seccomp_profile) = match seccomp_choice(sc)? {
        SeccompChoice::Unconfined => (false, None),
        SeccompChoice::RuntimeDefault => (true, None),
        // Privileged containers have no filter.
        SeccompChoice::Localhost(_) if sc.privileged => (true, None),
        SeccompChoice::Localhost(path) => {
            let text = found.seccomp_profile.as_deref().ok_or_else(|| {
                Error::new(
                    ErrorKind::Internal,
                    format!("cannot apply the seccomp profile {path}"),
                    "the profile file was not read",
                    "report this bug",
                )
            })?;
            let profile = crate::seccomp::profile::parse(text).map_err(|e| Error {
                what: format!("cannot use the seccomp profile {path}"),
                ..e
            })?;
            (true, Some(profile))
        }
    };
    let (selinux_label, mount_label) = selinux_labels(sc, pod, found.selinux)?;
    let list = |v: &Vec<String>| v.clone();
    Ok(Security {
        cap_add: list(&caps.add_capabilities),
        cap_drop: list(&caps.drop_capabilities),
        no_new_privileges: sc.no_new_privs,
        seccomp,
        privileged: sc.privileged,
        groups: sc
            .supplemental_groups
            .iter()
            .filter_map(|&g| u32::try_from(g).ok())
            .collect(),
        own_group_too: true,
        oom_score_adj: resources
            .map(|r| r.oom_score_adj)
            .filter(|&v| v != 0)
            .map(|v| v.clamp(-1000, 1000) as i32),
        read_only_rootfs: sc.readonly_rootfs,
        // The kubelet sends the default lists itself, and none for an unmasked /proc.
        masked_paths: (!sc.privileged).then(|| sc.masked_paths.clone()),
        readonly_paths: (!sc.privileged).then(|| sc.readonly_paths.clone()),
        seccomp_profile,
        apparmor_profile: apparmor_profile(sc, found.apparmor)?,
        selinux_label,
        mount_label,
    })
}

/// A podbag container name for a kubelet container: unique per pod, name and attempt, as
/// the CRI wants. The parts are DNS labels, which podbag names allow.
pub fn container_name(pod: &pb::PodSandboxMetadata, c: &pb::ContainerMetadata) -> String {
    let clean = |s: &str| -> String {
        s.chars()
            .map(|ch| {
                if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
                    ch
                } else {
                    '-'
                }
            })
            .collect()
    };
    format!(
        "k8s_{}_{}_{}_{}_{}",
        clean(&c.name),
        clean(&pod.name),
        clean(&pod.namespace),
        clean(&pod.uid),
        c.attempt
    )
}

/// The kernel settings of a pod, sorted: the kubelet's, and in a network of the pod's own
/// what containerd sets by default: any user may bind low ports and ping (non-root DNS
/// servers such as CoreDNS bind port 53).
/// In a pod with its own user namespace, ping is open to the groups it maps (the kernel
/// refuses groups the writer's namespace does not map).
pub fn pod_sysctls(
    given: &std::collections::HashMap<String, String>,
    own_net: bool,
    userns: Option<&IdMaps>,
) -> Vec<(String, String)> {
    let mut out: BTreeMap<String, String> =
        given.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    if own_net {
        let top_gid = userns.and_then(IdMaps::top_gid).unwrap_or(2_147_483_647);
        for (k, v) in [
            ("net.ipv4.ip_unprivileged_port_start", "0".to_string()),
            ("net.ipv4.ping_group_range", format!("0 {top_gid}")),
        ] {
            out.entry(k.to_string()).or_insert(v);
        }
    }
    out.into_iter().collect()
}

/// The text of a pod's /etc/resolv.conf: the kubelet's DNS settings, or the host's file.
pub fn resolv_conf(dns: Option<&pb::DnsConfig>, host: &str) -> String {
    let Some(dns) =
        dns.filter(|d| !d.servers.is_empty() || !d.searches.is_empty() || !d.options.is_empty())
    else {
        return host.to_string();
    };
    let mut out = String::new();
    if !dns.searches.is_empty() {
        out.push_str(&format!("search {}\n", dns.searches.join(" ")));
    }
    for s in &dns.servers {
        out.push_str(&format!("nameserver {s}\n"));
    }
    if !dns.options.is_empty() {
        out.push_str(&format!("options {}\n", dns.options.join(" ")));
    }
    out
}

/// Whether `labels` has every pair of `selector`.
pub fn matches_labels<'a>(
    labels: impl IntoIterator<Item = (&'a String, &'a String)> + Clone,
    selector: &std::collections::HashMap<String, String>,
) -> bool {
    selector.iter().all(|(k, v)| {
        labels
            .clone()
            .into_iter()
            .any(|(lk, lv)| lk == k && lv == v)
    })
}

/// The annotations of a checkpoint's `spec.dump`: CRI-O's keys, with
/// `io.container.manager=cri-o`, because checkpointctl names the container, its pod and
/// namespace only for the managers it knows. The archive has CRI-O's layout.
pub fn checkpoint_annotations(
    record: &super::records::Container,
    config: &pb::ContainerConfig,
    sandbox: &super::records::Sandbox,
    pod: &pb::PodSandboxConfig,
) -> BTreeMap<String, String> {
    let meta = config.metadata.clone().unwrap_or_default();
    let pod_meta = pod.metadata.clone().unwrap_or_default();
    let name = serde_json::Value::String(meta.name.clone());
    let mut out = BTreeMap::from([
        ("io.container.manager", "cri-o".to_string()),
        (
            "io.kubernetes.cri-o.Metadata",
            format!(r#"{{"name":{name},"attempt":{}}}"#, meta.attempt),
        ),
        (
            "io.kubernetes.cri-o.Created",
            crate::checkpoint::archive::time_of(record.created),
        ),
        ("io.kubernetes.cri-o.SandboxID", sandbox.id.clone()),
        ("io.kubernetes.cri-o.ContainerID", record.id.clone()),
        ("io.kubernetes.cri-o.Image", record.image.clone()),
        ("io.kubernetes.cri-o.ImageRef", record.image_ref.clone()),
        ("io.kubernetes.cri-o.TTY", config.tty.to_string()),
        ("io.kubernetes.pod.name", pod_meta.name),
        ("io.kubernetes.pod.namespace", pod_meta.namespace),
        ("io.kubernetes.pod.uid", pod_meta.uid),
        ("io.kubernetes.container.name", meta.name),
    ]);
    if let Some(ip) = sandbox.ips.first() {
        out.insert("io.kubernetes.cri-o.IP.0", ip.clone());
    }
    if let Some(log) = &record.log_path {
        out.insert("io.kubernetes.cri-o.LogPath", log.clone());
    }
    out.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::idmap::IdRange;

    #[test]
    fn oci_cgroup_paths_for_both_drivers() {
        use CgroupDriver::*;
        assert_eq!(
            oci_cgroups_path(Cgroupfs, "/kubepods/burstable/pod1", "c1").unwrap(),
            ("/kubepods/burstable/pod1/c1".into(), false)
        );
        assert_eq!(
            oci_cgroups_path(Systemd, "kubepods-burstable-pod1.slice", "c1").unwrap(),
            ("kubepods-burstable-pod1.slice:podbag:c1".into(), true)
        );
        // Without a parent: podbag's own group, as for its own containers.
        assert_eq!(
            oci_cgroups_path(Systemd, "", "c1").unwrap(),
            ("/podbag/c1".into(), false)
        );
        assert!(oci_cgroups_path(Cgroupfs, "/a/../b", "c1").is_err());
        assert!(oci_cgroups_path(Systemd, "/not/a/slice", "c1").is_err());
    }
    use crate::image::ImageConfig;

    #[test]
    fn checkpoint_annotations_name_the_pod_and_container() {
        let record = super::super::records::Container {
            id: "ctr".into(),
            sandbox: "sb".into(),
            created: 1_700_000_000_000_000_000,
            image: "busybox:1.36".into(),
            image_ref: "sha256:1".into(),
            ..Default::default()
        };
        let config = pb::ContainerConfig {
            metadata: Some(pb::ContainerMetadata {
                name: "c".into(),
                attempt: 2,
            }),
            ..Default::default()
        };
        let sandbox = super::super::records::Sandbox {
            id: "sb".into(),
            ips: vec!["10.42.0.5".into()],
            ..Default::default()
        };
        let pod = pb::PodSandboxConfig {
            metadata: Some(pb::PodSandboxMetadata {
                name: "p".into(),
                namespace: "ns".into(),
                uid: "uid-1".into(),
                attempt: 0,
            }),
            ..Default::default()
        };
        let a = checkpoint_annotations(&record, &config, &sandbox, &pod);
        assert_eq!(a["io.container.manager"], "cri-o");
        assert_eq!(
            a["io.kubernetes.cri-o.Metadata"],
            "{\"name\":\"c\",\"attempt\":2}"
        );
        assert_eq!(a["io.kubernetes.cri-o.IP.0"], "10.42.0.5");
        assert_eq!(a["io.kubernetes.pod.namespace"], "ns");
        assert_eq!(a["io.kubernetes.pod.name"], "p");
        assert_eq!(a["io.kubernetes.container.name"], "c");
        assert!(!a.contains_key("io.kubernetes.cri-o.LogPath"));
    }

    #[test]
    fn cgroup_paths_for_both_drivers() {
        let id = "c".repeat(64);
        assert_eq!(
            cgroup_path(CgroupDriver::Cgroupfs, "/kubepods/burstable/pod12", &id).unwrap(),
            format!("/sys/fs/cgroup/kubepods/burstable/pod12/{id}")
        );
        assert_eq!(
            cgroup_path(CgroupDriver::Cgroupfs, "kubepods/besteffort/podab/", &id).unwrap(),
            format!("/sys/fs/cgroup/kubepods/besteffort/podab/{id}")
        );
        assert_eq!(
            cgroup_path(CgroupDriver::Systemd, "kubepods-burstable-pod12.slice", &id).unwrap(),
            format!(
                "/sys/fs/cgroup/kubepods.slice/kubepods-burstable.slice/\
                 kubepods-burstable-pod12.slice/podbag-{id}.scope"
            )
        );
        assert_eq!(
            cgroup_path(CgroupDriver::Systemd, "kubepods.slice", &id).unwrap(),
            format!("/sys/fs/cgroup/kubepods.slice/podbag-{id}.scope")
        );
        assert_eq!(
            cgroup_path(CgroupDriver::Cgroupfs, "", &id).unwrap(),
            format!("/sys/fs/cgroup/podbag/{id}")
        );
        for (driver, bad) in [
            (CgroupDriver::Cgroupfs, "kubepods.slice"),
            (CgroupDriver::Cgroupfs, "/kubepods/../.."),
            (CgroupDriver::Systemd, "/kubepods/burstable"),
        ] {
            assert_eq!(
                cgroup_path(driver, bad, &id).unwrap_err().kind,
                ErrorKind::InvalidInput,
                "{bad}"
            );
        }
    }

    #[test]
    fn resources_become_cgroup_v2_files() {
        let r = pb::LinuxContainerResources {
            cpu_period: 100_000,
            cpu_quota: 50_000,
            cpu_shares: 512,
            memory_limit_in_bytes: 128 << 20,
            memory_swap_limit_in_bytes: 128 << 20,
            cpuset_cpus: "0-1".into(),
            hugepage_limits: vec![pb::HugepageLimit {
                page_size: "2MB".into(),
                limit: 0,
            }],
            unified: [("memory.high".to_string(), "100000000".to_string())].into(),
            ..Default::default()
        };
        let f = resource_files(&r);
        assert_eq!(f["cpu.weight"], "20");
        assert_eq!(f["cpu.max"], "50000 100000");
        assert_eq!(f["memory.max"], "134217728");
        assert_eq!(f["memory.swap.max"], "0");
        assert_eq!(f["cpuset.cpus"], "0-1");
        assert!(!f.contains_key("cpuset.mems"));
        assert_eq!(f["hugetlb.2MB.max"], "0");
        assert_eq!(f["memory.high"], "100000000");
        let l = limits(Some(&r));
        assert_eq!(
            l.controllers(),
            ["cpu", "cpuset", "hugetlb", "memory"].map(String::from)
        );
        // Shares alone: no cpu.max. No quota with a period: no limit.
        let only = resource_files(&pb::LinuxContainerResources {
            cpu_shares: 2,
            cpu_period: 100_000,
            ..Default::default()
        });
        assert_eq!(only["cpu.weight"], "1");
        assert_eq!(only["cpu.max"], "max 100000");
        assert!(resource_files(&Default::default()).is_empty());
        assert_eq!(cpu_weight(1024), 39);
        assert_eq!(cpu_weight(262_144), 10_000);
    }

    #[test]
    fn log_files_join_the_pod_folder() {
        assert_eq!(
            log_file("/var/log/pods/ns_web_1", "nginx/0.log").as_deref(),
            Some("/var/log/pods/ns_web_1/nginx/0.log")
        );
        assert_eq!(log_file("/x/", "/abs.log").as_deref(), Some("/abs.log"));
        assert_eq!(log_file("", "rel.log").as_deref(), Some("rel.log"));
        assert_eq!(log_file("/x", ""), None);
    }

    #[test]
    fn users_come_from_the_kubelet_or_the_image() {
        let sc =
            |user: Option<i64>, name: &str, group: Option<i64>| pb::LinuxContainerSecurityContext {
                run_as_user: user.map(|value| pb::Int64Value { value }),
                run_as_username: name.into(),
                run_as_group: group.map(|value| pb::Int64Value { value }),
                ..Default::default()
            };
        let u = |s, image| user(&s, image).unwrap();
        assert_eq!(u(sc(None, "", None), Some("nginx")), Some("nginx".into()));
        assert_eq!(u(sc(None, "", None), None), None);
        assert_eq!(
            u(sc(Some(1000), "", None), Some("nginx")),
            Some("1000".into())
        );
        assert_eq!(u(sc(None, "app", Some(5)), None), Some("app:5".into()));
        assert_eq!(u(sc(Some(7), "", Some(8)), None), Some("7:8".into()));
        // A group needs the kubelet's user, as with containerd.
        for image in [Some("web:web"), None] {
            assert_eq!(
                user(&sc(None, "", Some(8)), image).unwrap_err().kind,
                ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    #[allow(deprecated)]
    fn seccomp_profiles_come_from_the_field_or_the_old_path() {
        use pb::security_profile::ProfileType;
        let field = |t: ProfileType, r: &str| pb::LinuxContainerSecurityContext {
            seccomp: Some(pb::SecurityProfile {
                profile_type: t as i32,
                localhost_ref: r.into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let path = |p: &str| pb::LinuxContainerSecurityContext {
            seccomp_profile_path: p.into(),
            ..Default::default()
        };
        let local = |p: &str| SeccompChoice::Localhost(p.into());
        assert_eq!(
            seccomp_choice(&field(ProfileType::RuntimeDefault, "")).unwrap(),
            SeccompChoice::RuntimeDefault
        );
        assert_eq!(
            seccomp_choice(&field(ProfileType::Unconfined, "")).unwrap(),
            SeccompChoice::Unconfined
        );
        assert_eq!(
            seccomp_choice(&field(
                ProfileType::Localhost,
                "/var/lib/kubelet/seccomp/p.json"
            ))
            .unwrap(),
            local("/var/lib/kubelet/seccomp/p.json")
        );
        assert_eq!(
            seccomp_choice(&field(ProfileType::Localhost, "rel.json"))
                .unwrap_err()
                .kind,
            ErrorKind::InvalidInput
        );
        assert_eq!(
            seccomp_choice(&field(ProfileType::Oci, ""))
                .unwrap_err()
                .kind,
            ErrorKind::Unsupported
        );
        for (old, expected) in [
            ("runtime/default", SeccompChoice::RuntimeDefault),
            ("docker/default", SeccompChoice::RuntimeDefault),
            ("unconfined", SeccompChoice::Unconfined),
            ("", SeccompChoice::Unconfined),
            ("localhost//p.json", local("/p.json")),
        ] {
            assert_eq!(seccomp_choice(&path(old)).unwrap(), expected, "{old}");
        }
        for bad in ["localhost/rel", "bogus"] {
            assert_eq!(
                seccomp_choice(&path(bad)).unwrap_err().kind,
                ErrorKind::InvalidInput,
                "{bad}"
            );
        }
        let both = pb::LinuxContainerSecurityContext {
            seccomp_profile_path: "unconfined".into(),
            ..field(ProfileType::RuntimeDefault, "")
        };
        assert_eq!(
            seccomp_choice(&both).unwrap(),
            SeccompChoice::RuntimeDefault
        );
    }

    #[test]
    fn security_contexts_map() {
        let profile = |t: pb::security_profile::ProfileType| pb::SecurityProfile {
            profile_type: t as i32,
            ..Default::default()
        };
        let sc = pb::LinuxContainerSecurityContext {
            capabilities: Some(pb::Capability {
                add_capabilities: vec!["NET_ADMIN".into()],
                drop_capabilities: vec!["ALL".into()],
                ..Default::default()
            }),
            supplemental_groups: vec![10, 20],
            no_new_privs: true,
            readonly_rootfs: true,
            masked_paths: vec!["/proc/kcore".into()],
            seccomp: Some(profile(pb::security_profile::ProfileType::RuntimeDefault)),
            ..Default::default()
        };
        let r = pb::LinuxContainerResources {
            oom_score_adj: 1000,
            ..Default::default()
        };
        let none_found = Found::default();
        let pod = PodView::default();
        let s = security(&sc, Some(&r), &pod, &none_found).unwrap();
        assert_eq!(s.cap_add, ["NET_ADMIN"]);
        assert_eq!(s.cap_drop, ["ALL"]);
        assert_eq!(s.groups, [10, 20]);
        assert!(s.no_new_privileges && s.seccomp && s.read_only_rootfs);
        assert!(s.seccomp_profile.is_none());
        assert_eq!(s.oom_score_adj, Some(1000));
        assert_eq!(s.masked_paths, Some(vec!["/proc/kcore".to_string()]));
        assert_eq!(s.readonly_paths, Some(vec![]));
        let none = security(&Default::default(), None, &pod, &none_found).unwrap();
        assert!(
            !none.seccomp,
            "no profile is unconfined, as with containerd"
        );
        let local = pb::LinuxContainerSecurityContext {
            seccomp: Some(pb::SecurityProfile {
                profile_type: pb::security_profile::ProfileType::Localhost as i32,
                localhost_ref: "/var/lib/kubelet/seccomp/p.json".into(),
                ..Default::default()
            }),
            ..Default::default()
        };
        let with_file = |text: &str| Found {
            seccomp_profile: Some(text.into()),
            ..Default::default()
        };
        let s = security(
            &local,
            None,
            &pod,
            &with_file(r#"{"defaultAction":"SCMP_ACT_ALLOW"}"#),
        )
        .unwrap();
        assert!(s.seccomp);
        assert_eq!(
            s.seccomp_profile.unwrap().default_action,
            crate::seccomp::profile::Action::Allow
        );
        let e = security(&local, None, &pod, &with_file("nope")).unwrap_err();
        assert_eq!(e.kind, ErrorKind::InvalidInput);
        assert!(
            e.what.contains("/var/lib/kubelet/seccomp/p.json"),
            "{}",
            e.what
        );
        assert_eq!(
            security(&local, None, &pod, &none_found).unwrap_err().kind,
            ErrorKind::Internal
        );
        let privileged_local = pb::LinuxContainerSecurityContext {
            privileged: true,
            ..local.clone()
        };
        let s = security(
            &privileged_local,
            None,
            &pod,
            &with_file(r#"{"defaultAction":"SCMP_ACT_ALLOW"}"#),
        )
        .unwrap();
        assert_eq!(s.seccomp_profile, None);
        let privileged = pb::LinuxContainerSecurityContext {
            privileged: true,
            masked_paths: vec!["/proc/kcore".into()],
            ..Default::default()
        };
        assert_eq!(
            security(&privileged, None, &pod, &none_found)
                .unwrap()
                .masked_paths,
            None
        );
    }

    #[test]
    #[allow(deprecated)]
    fn apparmor_profiles_follow_the_host() {
        use pb::security_profile::ProfileType::{self, Localhost, Oci, RuntimeDefault, Unconfined};
        /// What the container asks for: the field, the deprecated string, or nothing.
        enum Ask {
            Field(ProfileType, &'static str),
            Old(&'static str),
            Nothing,
        }
        use Ask::{Field, Nothing, Old};
        let map = |ask: &Ask, apparmor: bool, privileged: bool| {
            let mut sc = pb::LinuxContainerSecurityContext {
                privileged,
                ..Default::default()
            };
            match ask {
                Field(t, r) => {
                    sc.apparmor = Some(pb::SecurityProfile {
                        profile_type: *t as i32,
                        localhost_ref: r.to_string(),
                        ..Default::default()
                    })
                }
                Old(s) => sc.apparmor_profile = s.to_string(),
                Nothing => {}
            }
            let found = Found {
                apparmor,
                ..Default::default()
            };
            security(&sc, None, &PodView::default(), &found)
                .map(|s| s.apparmor_profile)
                .map_err(|e| e.kind)
        };
        let def = Ok(Some("podbag-default".to_string()));
        let web = Ok(Some("web".to_string()));
        type Row = (
            Ask,
            bool,
            bool,
            std::result::Result<Option<String>, ErrorKind>,
        );
        let rows: Vec<Row> = vec![
            // AppArmor on: the default profile unless the container asks otherwise.
            (Nothing, true, false, def.clone()),
            (Old(""), true, false, def.clone()),
            (Old("runtime/default"), true, false, def.clone()),
            (Field(RuntimeDefault, ""), true, false, def.clone()),
            (Field(Unconfined, ""), true, false, Ok(None)),
            (Old("unconfined"), true, false, Ok(None)),
            (Field(Localhost, "web"), true, false, web.clone()),
            (Field(Localhost, "localhost/web"), true, false, web.clone()),
            (Old("localhost/web"), true, false, web.clone()),
            (
                Field(Localhost, ""),
                true,
                false,
                Err(ErrorKind::InvalidInput),
            ),
            (Field(Oci, ""), true, false, Err(ErrorKind::InvalidInput)),
            (Old("bogus"), true, false, Err(ErrorKind::InvalidInput)),
            // Privileged: no profile, unless one is named (as containerd).
            (Nothing, true, true, Ok(None)),
            (Field(RuntimeDefault, ""), true, true, Ok(None)),
            (Field(Unconfined, ""), true, true, Ok(None)),
            (Field(Localhost, "web"), true, true, web.clone()),
            // AppArmor off: nothing asked runs without it; a profile asked for is refused.
            (Nothing, false, false, Ok(None)),
            (Old(""), false, false, Ok(None)),
            (Field(Unconfined, ""), false, false, Ok(None)),
            (Nothing, false, true, Ok(None)),
            (
                Field(RuntimeDefault, ""),
                false,
                false,
                Err(ErrorKind::Unsupported),
            ),
            (
                Old("runtime/default"),
                false,
                false,
                Err(ErrorKind::Unsupported),
            ),
            (
                Field(Localhost, "web"),
                false,
                false,
                Err(ErrorKind::Unsupported),
            ),
            (
                Field(RuntimeDefault, ""),
                false,
                true,
                Err(ErrorKind::Unsupported),
            ),
        ];
        for (i, (ask, apparmor, privileged, expected)) in rows.iter().enumerate() {
            assert_eq!(&map(ask, *apparmor, *privileged), expected, "row {i}");
        }
    }

    #[test]
    fn selinux_labels_apply_only_where_selinux_is_on() {
        let map = |selinux: bool,
                   privileged: bool,
                   level: Option<&str>,
                   options: Option<pb::SeLinuxOption>| {
            let sc = pb::LinuxContainerSecurityContext {
                privileged,
                selinux_options: options,
                ..Default::default()
            };
            let pod = PodView {
                selinux_level: level.map(str::to_string),
                ..Default::default()
            };
            let found = Found {
                selinux,
                ..Default::default()
            };
            let s = security(&sc, None, &pod, &found).unwrap();
            (s.selinux_label, s.mount_label)
        };
        let labels = |process: &str, file: &str| (Some(process.into()), Some(file.into()));
        assert_eq!(map(false, false, Some("s0:c1,c2"), None), (None, None));
        assert_eq!(
            map(true, false, Some("s0:c1,c2"), None),
            labels(
                "system_u:system_r:container_t:s0:c1,c2",
                "system_u:object_r:container_file_t:s0:c1,c2"
            )
        );
        let own_level = pb::SeLinuxOption {
            level: "s0:c5,c6".into(),
            ..Default::default()
        };
        assert_eq!(
            map(true, false, Some("s0:c1,c2"), Some(own_level)),
            labels(
                "system_u:system_r:container_t:s0:c5,c6",
                "system_u:object_r:container_file_t:s0:c5,c6"
            )
        );
        let spc = pb::SeLinuxOption {
            r#type: "spc_t".into(),
            ..Default::default()
        };
        assert_eq!(
            map(true, false, Some("s0:c1,c2"), Some(spc)),
            labels(
                "system_u:system_r:spc_t:s0:c1,c2",
                "system_u:object_r:container_file_t:s0:c1,c2"
            )
        );
        assert_eq!(map(true, true, Some("s0:c1,c2"), None), (None, None));
        // A pod made by an older podbag has no level: its containers stay unlabelled.
        assert_eq!(map(true, false, None, None), (None, None));
    }

    #[test]
    fn pod_levels_come_from_the_pod_or_are_random() {
        let seq = |v: Vec<u32>| {
            let mut i = v.into_iter();
            move || i.next().unwrap()
        };
        let own = pb::SeLinuxOption {
            level: "s0:c9,c10".into(),
            ..Default::default()
        };
        assert_eq!(pod_selinux_level(Some(&own), &[], seq(vec![])), "s0:c9,c10");
        assert_eq!(pod_selinux_level(None, &[], seq(vec![4, 2])), "s0:c2,c4");
        let empty = pb::SeLinuxOption::default();
        assert_eq!(
            pod_selinux_level(Some(&empty), &["s0:c2,c4".into()], seq(vec![4, 2, 8, 9])),
            "s0:c8,c9"
        );
    }

    #[test]
    fn pods_with_their_own_network_may_use_low_ports_and_ping() {
        let none = std::collections::HashMap::new();
        assert_eq!(
            pod_sysctls(&none, true, None),
            [
                (
                    "net.ipv4.ip_unprivileged_port_start".to_string(),
                    "0".to_string()
                ),
                ("net.ipv4.ping_group_range".into(), "0 2147483647".into()),
            ]
        );
        assert!(pod_sysctls(&none, false, None).is_empty());
        let given: std::collections::HashMap<String, String> = [
            (
                "net.ipv4.ip_unprivileged_port_start".to_string(),
                "1024".to_string(),
            ),
            ("kernel.shm_rmid_forced".into(), "1".into()),
        ]
        .into();
        assert_eq!(
            pod_sysctls(&given, true, None),
            [
                ("kernel.shm_rmid_forced".to_string(), "1".to_string()),
                ("net.ipv4.ip_unprivileged_port_start".into(), "1024".into()),
                ("net.ipv4.ping_group_range".into(), "0 2147483647".into()),
            ]
        );
    }

    fn ids(host: u32) -> pb::IdMapping {
        pb::IdMapping {
            host_id: host,
            container_id: 0,
            length: 65_536,
        }
    }

    fn userns_option(mode: pb::NamespaceMode, ranges: Vec<pb::IdMapping>) -> pb::NamespaceOption {
        pb::NamespaceOption {
            userns_options: Some(pb::UserNamespace {
                mode: mode as i32,
                uids: ranges.clone(),
                gids: ranges,
            }),
            ..Default::default()
        }
    }

    const POD: IdRange = IdRange {
        container: 0,
        host: 2_621_440,
        length: 65_536,
    };

    #[test]
    fn user_namespaces_come_from_the_pod_mode_with_mappings() {
        use pb::NamespaceMode::*;
        assert_eq!(
            user_namespace(&pb::NamespaceOption::default()).unwrap(),
            None
        );
        assert_eq!(user_namespace(&userns_option(Node, vec![])).unwrap(), None);
        let maps = user_namespace(&userns_option(Pod, vec![ids(2_621_440)]))
            .unwrap()
            .unwrap();
        assert_eq!(maps.uids, vec![POD]);
        assert_eq!(maps.gids, vec![POD]);
        let refused = |o: pb::NamespaceOption| user_namespace(&o).unwrap_err().kind;
        assert_eq!(refused(userns_option(Pod, vec![])), ErrorKind::InvalidInput);
        assert_eq!(
            refused(userns_option(Container, vec![ids(65_536)])),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            refused(userns_option(Pod, vec![ids(u32::MAX - 10)])),
            ErrorKind::InvalidInput
        );
        let mut no_root = userns_option(Pod, vec![ids(65_536)]);
        no_root.userns_options.as_mut().unwrap().uids[0].container_id = 1;
        assert_eq!(refused(no_root), ErrorKind::InvalidInput);
        let host_net = pb::NamespaceOption {
            network: Node as i32,
            ..userns_option(Pod, vec![ids(65_536)])
        };
        assert_eq!(refused(host_net), ErrorKind::InvalidInput);
    }

    #[test]
    fn a_pods_ids_stay_clear_of_the_hosts_low_ids() {
        use pb::NamespaceMode::Pod;
        let refused = |o: pb::NamespaceOption| user_namespace(&o).unwrap_err().kind;
        // Host root, and the IDs below 65536 that the kubelet keeps for the host.
        assert_eq!(
            refused(userns_option(Pod, vec![ids(0)])),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            refused(userns_option(Pod, vec![ids(1000)])),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            refused(userns_option(Pod, vec![ids(65_535)])),
            ErrorKind::InvalidInput
        );
        let mut gids_low = userns_option(Pod, vec![ids(65_536)]);
        gids_low.userns_options.as_mut().unwrap().gids[0].host_id = 0;
        assert_eq!(refused(gids_low), ErrorKind::InvalidInput);
        assert!(user_namespace(&userns_option(Pod, vec![ids(65_536)])).is_ok());
    }

    #[test]
    fn a_pods_id_maps_fit_one_write() {
        use pb::NamespaceMode::Pod;
        // 200 ranges of 25 characters a line: more than a page of 4096 bytes.
        let many: Vec<pb::IdMapping> = (0..200u32)
            .map(|i| pb::IdMapping {
                container_id: if i == 0 { 0 } else { 4_000_000_000 + i * 10 },
                host_id: 4_000_000_000 + i * 10,
                length: 10,
            })
            .collect();
        assert!(crate::idmap::map_file(&ranges(&many)).len() > 4096);
        assert_eq!(
            user_namespace(&userns_option(Pod, many)).unwrap_err().kind,
            ErrorKind::InvalidInput
        );
    }

    #[test]
    fn a_user_namespace_pod_pings_with_its_own_groups() {
        let maps = IdMaps {
            uids: vec![POD],
            gids: vec![POD],
        };
        let ping = |s: Vec<(String, String)>| {
            s.into_iter()
                .find(|(k, _)| k == "net.ipv4.ping_group_range")
                .map(|(_, v)| v)
        };
        let none = std::collections::HashMap::new();
        assert_eq!(
            ping(pod_sysctls(&none, true, Some(&maps))).as_deref(),
            Some("0 65535")
        );
        assert_eq!(
            ping(pod_sysctls(&none, true, None)).as_deref(),
            Some("0 2147483647")
        );
    }

    #[test]
    fn a_container_joins_the_pods_user_namespace_and_its_mounts_match() {
        let maps = IdMaps {
            uids: vec![POD],
            gids: vec![POD],
        };
        let userns_pod = PodView {
            userns: Some(PodUserNs {
                path: "/run/podbag/cri/ns/p/user".into(),
                maps,
            }),
            ..pod()
        };
        let config = |mapped: u32, propagation: pb::MountPropagation| pb::ContainerConfig {
            mounts: vec![pb::Mount {
                container_path: "/data".into(),
                host_path: "/srv/data".into(),
                uid_mappings: vec![ids(mapped)],
                gid_mappings: vec![ids(mapped)],
                propagation: propagation as i32,
                ..Default::default()
            }],
            ..Default::default()
        };
        let spec = |config: &pb::ContainerConfig, pod: &PodView| {
            container_spec(
                &"d".repeat(64),
                "k8s_c",
                config,
                pod,
                &image(),
                rootfs(),
                "sha256:ab".into(),
                &[],
                CgroupDriver::Cgroupfs,
                &Found::default(),
            )
        };
        let private = pb::MountPropagation::PropagationPrivate;
        let ok = spec(&config(2_621_440, private), &userns_pod).unwrap();
        assert_eq!(
            ok.namespaces.user.as_deref(),
            Some("/run/podbag/cri/ns/p/user")
        );
        let kind = |r: Result<ContainerSpec>| r.unwrap_err().kind;
        assert_eq!(
            kind(spec(&config(65_536, private), &userns_pod)),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            kind(spec(&config(2_621_440, private), &pod())),
            ErrorKind::InvalidInput
        );
        assert_eq!(
            kind(spec(
                &config(2_621_440, pb::MountPropagation::PropagationHostToContainer),
                &userns_pod
            )),
            ErrorKind::Unsupported
        );
        let bidirectional = spec(
            &config(2_621_440, pb::MountPropagation::PropagationBidirectional),
            &userns_pod,
        )
        .unwrap_err();
        assert_eq!(bidirectional.kind, ErrorKind::Unsupported);
        assert!(
            bidirectional.why.contains("hostUsers: false"),
            "{bidirectional:?}"
        );
        let mut other = config(2_621_440, private);
        other.linux = Some(pb::LinuxContainerConfig {
            security_context: Some(pb::LinuxContainerSecurityContext {
                namespace_options: Some(userns_option(pb::NamespaceMode::Pod, vec![ids(65_536)])),
                ..Default::default()
            }),
            ..Default::default()
        });
        assert_eq!(kind(spec(&other, &userns_pod)), ErrorKind::InvalidInput);
    }

    #[test]
    fn resolv_conf_from_dns_settings_or_the_host() {
        let dns = pb::DnsConfig {
            servers: vec!["10.43.0.10".into()],
            searches: vec![
                "default.svc.cluster.local".into(),
                "svc.cluster.local".into(),
            ],
            options: vec!["ndots:5".into()],
        };
        assert_eq!(
            resolv_conf(Some(&dns), "nameserver 1.1.1.1\n"),
            "search default.svc.cluster.local svc.cluster.local\nnameserver 10.43.0.10\noptions ndots:5\n"
        );
        assert_eq!(resolv_conf(None, "host\n"), "host\n");
        assert_eq!(resolv_conf(Some(&Default::default()), "host\n"), "host\n");
    }

    #[test]
    fn names_are_unique_per_pod_name_and_attempt() {
        let pod = pb::PodSandboxMetadata {
            name: "web-7d4".into(),
            uid: "a1b2".into(),
            namespace: "default".into(),
            attempt: 0,
        };
        let c = pb::ContainerMetadata {
            name: "nginx".into(),
            attempt: 2,
        };
        let name = container_name(&pod, &c);
        assert_eq!(name, "k8s_nginx_web-7d4_default_a1b2_2");
        crate::container::check_name(&name).unwrap();
    }

    fn pod() -> PodView {
        PodView {
            hostname: "web".into(),
            log_directory: "/var/log/pods/x".into(),
            cgroup_parent: "/kubepods/pod1".into(),
            net: Some("/run/podbag/cri/ns/p/net".into()),
            ipc: Some("/run/podbag/cri/ns/p/ipc".into()),
            uts: Some("/run/podbag/cri/ns/p/uts".into()),
            pid: None,
            files: "/var/lib/podbag/cri/sandboxes/p".into(),
            shm: Some("/run/podbag/cri/ns/p/shm".into()),
            labels: BTreeMap::new(),
            selinux_level: None,
            userns: None,
        }
    }

    fn image() -> Image {
        Image {
            name: "docker.io/library/nginx:1".into(),
            digest: "sha256:ab".into(),
            size: 1,
            config: ImageConfig {
                entrypoint: vec!["/docker-entrypoint.sh".into()],
                cmd: vec!["nginx".into(), "-g".into(), "daemon off;".into()],
                env: vec![("PATH".into(), "/bin".into()), ("A".into(), "1".into())],
                workdir: Some("/srv".into()),
                user: Some("101".into()),
                ..Default::default()
            },
        }
    }

    fn rootfs() -> Rootfs {
        Rootfs::Dir { path: "/r".into() }
    }

    #[test]
    fn a_container_joins_its_pod_and_gets_its_files() {
        let id = "d".repeat(64);
        let config = pb::ContainerConfig {
            metadata: Some(pb::ContainerMetadata {
                name: "nginx".into(),
                attempt: 0,
            }),
            args: vec!["nginx-debug".into()],
            envs: vec![pb::KeyValue {
                key: "A".into(),
                value: b"2".to_vec(),
            }],
            mounts: vec![
                pb::Mount {
                    container_path: "/etc/hosts".into(),
                    host_path: "/var/lib/kubelet/pods/x/etc-hosts".into(),
                    ..Default::default()
                },
                pb::Mount {
                    container_path: "/data".into(),
                    host_path: "/srv/data".into(),
                    readonly: true,
                    propagation: pb::MountPropagation::PropagationHostToContainer as i32,
                    ..Default::default()
                },
            ],
            devices: vec![pb::Device {
                host_path: "/dev/fuse".into(),
                ..Default::default()
            }],
            log_path: "nginx/0.log".into(),
            labels: [(
                "io.kubernetes.container.name".to_string(),
                "nginx".to_string(),
            )]
            .into(),
            ..Default::default()
        };
        let spec = container_spec(
            &id,
            "k8s_nginx",
            &config,
            &pod(),
            &image(),
            rootfs(),
            "sha256:ab".into(),
            &[],
            CgroupDriver::Cgroupfs,
            &Found::default(),
        )
        .unwrap();
        spec.validate().unwrap();
        assert_eq!(spec.command, ["/docker-entrypoint.sh", "nginx-debug"]);
        assert!(spec.env.contains(&("A".into(), "2".into())));
        assert_eq!(spec.workdir.as_deref(), Some("/srv"));
        assert_eq!(spec.user.as_deref(), Some("101"));
        assert_eq!(spec.hostname, "web");
        assert!(spec.detach && !spec.auto_remove);
        assert_eq!(spec.network, crate::network::NetworkMode::None);
        assert_eq!(
            spec.namespaces.net,
            Namespace::Join {
                path: "/run/podbag/cri/ns/p/net".into()
            }
        );
        assert_eq!(spec.namespaces.pid, Namespace::Own);
        let targets: Vec<&str> = spec.mounts.iter().map(|m| m.target.as_str()).collect();
        assert_eq!(
            targets,
            [
                "/etc/hostname",
                "/etc/resolv.conf",
                "/dev/shm",
                "/etc/hosts",
                "/data"
            ]
        );
        assert!(matches!(
            &spec.mounts[4].source,
            MountSource::Bind {
                propagation: Propagation::HostToContainer,
                ..
            }
        ));
        assert!(spec.mounts[4].read_only);
        assert_eq!(spec.devices[0].container, "/dev/fuse");
        assert_eq!(spec.devices[0].access, "rwm");
        assert_eq!(spec.cri_log.as_deref(), Some("/var/log/pods/x/nginx/0.log"));
        assert_eq!(
            spec.cgroup,
            crate::cgroup::Placement::Exact {
                path: format!("/sys/fs/cgroup/kubepods/pod1/{id}")
            }
        );
        assert_eq!(spec.labels["io.kubernetes.container.name"], "nginx");
    }

    fn view(digest: &str) -> ImageView {
        ImageView {
            digest: digest.into(),
            lower: "/s/images/bb".into(),
            data: None,
            stage: "/c/image-stage".into(),
        }
    }

    fn image_mount(target: &str, sub_path: &str) -> pb::Mount {
        pb::Mount {
            container_path: target.into(),
            image: Some(pb::ImageSpec {
                image: "sha256:bb".into(),
                ..Default::default()
            }),
            image_sub_path: sub_path.into(),
            ..Default::default()
        }
    }

    fn spec_with_mounts(mounts: Vec<pb::Mount>, views: &[ImageView]) -> Result<ContainerSpec> {
        let config = pb::ContainerConfig {
            command: vec!["sh".into()],
            mounts,
            ..Default::default()
        };
        container_spec(
            &"a".repeat(64),
            "n",
            &config,
            &pod(),
            &image(),
            rootfs(),
            "sha256:ab".into(),
            views,
            CgroupDriver::Cgroupfs,
            &Found::default(),
        )
    }

    #[test]
    fn image_mounts_become_read_only_image_views() {
        let views = [view("sha256:bb"), view("sha256:bb")];
        let spec = spec_with_mounts(
            vec![image_mount("/img", ""), image_mount("/conf", "etc")],
            &views,
        )
        .unwrap();
        spec.validate().unwrap();
        let last = &spec.mounts[spec.mounts.len() - 2..];
        let got: Vec<(&str, &str, bool)> = last
            .iter()
            .map(|m| match &m.source {
                MountSource::Image { sub_path, .. } => {
                    (m.target.as_str(), sub_path.as_str(), m.read_only)
                }
                other => panic!("not an image mount: {other:?}"),
            })
            .collect();
        assert_eq!(got, [("/img", "", true), ("/conf", "etc", true)]);
    }

    #[test]
    fn bad_image_mounts_are_refused() {
        let views = [view("sha256:bb")];
        let both = pb::Mount {
            host_path: "/x".into(),
            ..image_mount("/img", "")
        };
        for (mount, views, kind) in [
            (both, &views[..], ErrorKind::InvalidInput),
            (
                image_mount("/img", "/etc"),
                &views[..],
                ErrorKind::InvalidInput,
            ),
            (
                image_mount("/img", "a/../.."),
                &views[..],
                ErrorKind::InvalidInput,
            ),
            (image_mount("/img", ""), &[][..], ErrorKind::Internal),
            (image_mount("", ""), &views[..], ErrorKind::InvalidInput),
        ] {
            let what = format!("{mount:?}");
            assert_eq!(
                spec_with_mounts(vec![mount], views).unwrap_err().kind,
                kind,
                "{what}"
            );
        }
    }

    #[test]
    fn recursive_read_only_mounts_need_read_only_and_no_propagation() {
        let id = "f".repeat(64);
        let with = |m: pb::Mount| {
            let config = pb::ContainerConfig {
                command: vec!["sh".into()],
                mounts: vec![m],
                ..Default::default()
            };
            container_spec(
                &id,
                "n",
                &config,
                &pod(),
                &image(),
                rootfs(),
                "sha256:ab".into(),
                &[],
                CgroupDriver::Cgroupfs,
                &Found::default(),
            )
        };
        let mount =
            |readonly: bool, recursive: bool, propagation: pb::MountPropagation| pb::Mount {
                container_path: "/data".into(),
                host_path: "/srv".into(),
                readonly,
                recursive_read_only: recursive,
                propagation: propagation as i32,
                ..Default::default()
            };
        let private = pb::MountPropagation::PropagationPrivate;
        let spec = with(mount(true, true, private)).unwrap();
        let last = spec.mounts.last().unwrap();
        assert!(last.read_only);
        assert!(matches!(
            last.source,
            MountSource::Bind {
                shallow_ro: false,
                ..
            }
        ));
        let spec = with(mount(true, false, private)).unwrap();
        let last = spec.mounts.last().unwrap();
        assert!(matches!(
            last.source,
            MountSource::Bind {
                shallow_ro: true,
                ..
            }
        ));
        for bad in [
            mount(false, true, private),
            mount(true, true, pb::MountPropagation::PropagationHostToContainer),
        ] {
            assert_eq!(with(bad).unwrap_err().kind, ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn host_namespaces_and_shared_pids() {
        let id = "e".repeat(64);
        let mut view = pod();
        view.net = None;
        view.ipc = None;
        view.uts = None;
        view.shm = None;
        view.pid = Some("/run/podbag/cri/ns/p/pid".into());
        let config = |mode: pb::NamespaceMode| pb::ContainerConfig {
            command: vec!["sleep".into()],
            linux: Some(pb::LinuxContainerConfig {
                security_context: Some(pb::LinuxContainerSecurityContext {
                    namespace_options: Some(pb::NamespaceOption {
                        pid: mode as i32,
                        target_id: "t".into(),
                        ..Default::default()
                    }),
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        };
        let spec_for = |mode, found: &Found| {
            container_spec(
                &id,
                "n",
                &config(mode),
                &view,
                &image(),
                rootfs(),
                "sha256:ab".into(),
                &[],
                CgroupDriver::Cgroupfs,
                found,
            )
        };
        let spec = spec_for(pb::NamespaceMode::Pod, &Found::default()).unwrap();
        spec.validate().unwrap();
        assert_eq!(spec.network, crate::network::NetworkMode::Host);
        assert_eq!(spec.namespaces.ipc, Namespace::Host);
        assert_eq!(spec.namespaces.uts, Namespace::Host);
        assert_eq!(
            spec.namespaces.pid,
            Namespace::Join {
                path: "/run/podbag/cri/ns/p/pid".into()
            }
        );
        assert_eq!(spec.command, ["sleep"], "a command drops the image's Cmd");
        assert!(!spec.mounts.iter().any(|m| m.target == "/dev/shm"));
        let host = spec_for(pb::NamespaceMode::Node, &Found::default()).unwrap();
        assert_eq!(host.namespaces.pid, Namespace::Host);
        assert_eq!(
            spec_for(pb::NamespaceMode::Target, &Found::default())
                .unwrap_err()
                .kind,
            ErrorKind::NotFound
        );
        let target = spec_for(
            pb::NamespaceMode::Target,
            &Found {
                target_pid_ns: Some("/proc/9/ns/pid".into()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            target.namespaces.pid,
            Namespace::Join {
                path: "/proc/9/ns/pid".into()
            }
        );
    }

    #[test]
    fn label_selectors_need_every_pair() {
        let labels: BTreeMap<String, String> =
            [("a".to_string(), "1".to_string()), ("b".into(), "2".into())].into();
        let sel = |pairs: &[(&str, &str)]| {
            pairs
                .iter()
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect::<std::collections::HashMap<_, _>>()
        };
        assert!(matches_labels(&labels, &sel(&[])));
        assert!(matches_labels(&labels, &sel(&[("a", "1"), ("b", "2")])));
        assert!(!matches_labels(&labels, &sel(&[("a", "2")])));
        assert!(!matches_labels(&labels, &sel(&[("c", "1")])));
    }
}
