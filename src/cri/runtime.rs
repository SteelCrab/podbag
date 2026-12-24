//! The CRI runtime service: pod sandboxes and their containers, on podbag's containers.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::grpc::{Code, Status};
use super::mapping::{self, Found, PodView};
use super::pb;
use super::pod::{self, Wanted};
use super::records::{self, Records, now_ns};
use super::service::{Options, status_of};
use crate::containers::{ContainerHandle, ExecOptions};
use crate::paths::Dirs;
use crate::state::{self, Status as RunStatus};
use crate::{Error, ErrorKind};

type Answer<T> = std::result::Result<T, Status>;

/// The most output ExecSync keeps of each stream, as containerd does.
const EXEC_OUTPUT_LIMIT: usize = 16 << 20;

/// The pods and containers of `podbag cri serve`.
pub struct Runtime {
    pub options: Options,
    dirs: Dirs,
    records: Records,
    /// `<runtime>/cri/ns/<sandbox>`: what each pod holds.
    ns_root: PathBuf,
    /// One lock per pod or container, for the calls that change it.
    locks: Mutex<HashMap<String, Arc<Mutex<()>>>>,
    pub events: super::events::Events,
    /// The write side of the input pipes of running containers that take input: held open
    /// from their start, so they see their input end only when it is meant to end.
    stdin: Mutex<HashMap<String, Stdin>>,
}

/// A container's input pipe, while its writer is held.
pub type Stdin = Arc<Mutex<Option<std::fs::File>>>;

fn err(e: Error) -> Status {
    status_of(&e)
}

impl Runtime {
    pub fn new(options: Options) -> crate::Result<Runtime> {
        let dirs = crate::paths::dirs()?;
        let records = Records::new(dirs.data.join("cri"));
        let ns_root = dirs.runtime.join("cri/ns");
        let runtime = Runtime {
            options,
            records,
            ns_root,
            dirs,
            locks: Mutex::new(HashMap::new()),
            events: super::events::Events::default(),
            stdin: Mutex::new(HashMap::new()),
        };
        runtime.settle_lost_pods();
        Ok(runtime)
    }

    /// At the start: the pods that a reboot took are not ready (see `lost`). The kubelet
    /// then stops each one, runs it again, and removes the old one.
    fn settle_lost_pods(&self) {
        for id in self.records.sandbox_ids() {
            let Ok((mut sandbox, _)) = self.records.sandbox(&id) else {
                continue;
            };
            if lost(&mut sandbox, &self.ns_root)
                && let Err(e) = self.records.save_sandbox(&sandbox, None)
            {
                eprintln!("podbag cri: cannot mark pod {id} as not ready: {e}");
            }
        }
    }

    fn lock(&self, id: &str) -> Arc<Mutex<()>> {
        let mut map = self.locks.lock().unwrap_or_else(|e| e.into_inner());
        // Locks of removed objects go once nobody holds them.
        map.retain(|_, l| Arc::strong_count(l) > 1);
        Arc::clone(map.entry(id.to_string()).or_default())
    }

    fn sandbox_id(&self, given: &str) -> Answer<String> {
        Records::resolve(&self.records.sandbox_ids(), given, "pod sandbox").map_err(err)
    }

    fn container_id(&self, given: &str) -> Answer<String> {
        Records::resolve(&self.records.container_ids(), given, "container").map_err(err)
    }

    // ----- Pod sandboxes -----

    pub fn run_pod_sandbox(&self, config: pb::PodSandboxConfig, handler: &str) -> Answer<String> {
        let meta = config.metadata.clone().unwrap_or_default();
        if meta.name.is_empty() {
            return Err(Status::new(Code::InvalidArgument, "the pod has no name"));
        }
        let runtime_handler = self.options.handlers.find(handler).map_err(err)?;
        // One sandbox per pod and attempt.
        for other in self.records.sandbox_ids() {
            if let Ok((_, c)) = self.records.sandbox(&other)
                && c.metadata.as_ref() == Some(&meta)
            {
                return Err(Status::new(
                    Code::AlreadyExists,
                    format!(
                        "pod sandbox {}_{}_{}_{} exists already: {other}",
                        meta.name, meta.namespace, meta.uid, meta.attempt
                    ),
                ));
            }
        }
        let id = crate::id::new_id().map_err(err)?;
        let linux = config.linux.clone().unwrap_or_default();
        let ns = linux
            .security_context
            .as_ref()
            .and_then(|s| s.namespace_options.clone())
            .unwrap_or_default();
        let node = pb::NamespaceMode::Node as i32;
        let host_net = ns.network == node;
        let wanted = Wanted {
            net: !host_net,
            ipc: ns.ipc != node,
            // The host's network comes with the host's name.
            uts: !host_net,
        };
        let hostname = if config.hostname.is_empty() {
            rustix::system::uname()
                .nodename()
                .to_string_lossy()
                .into_owned()
        } else {
            config.hostname.clone()
        };
        let userns = mapping::user_namespace(&ns).map_err(err)?;
        if userns.is_some() && !pod::userns_supported(&crate::store::method::kernel_release()) {
            return Err(err(Error::new(
                ErrorKind::Unsupported,
                "cannot give the pod a user namespace",
                "user namespaces for pods need Linux 6.15 or later",
                "update the kernel, or leave hostUsers out",
            )));
        }
        // An OCI runtime's containers cannot join it: podbag passes no user namespace to the
        // runtime (its handler reports `user_namespaces: false`).
        if userns.is_some() && !runtime_handler.features(true).user_namespaces {
            return Err(err(Error::new(
                ErrorKind::InvalidInput,
                "cannot give the pod a user namespace",
                format!("the runtime handler {handler:?} does not support user namespaces"),
                "use podbag's own handler for pods with hostUsers: false",
            )));
        }
        let sysctls = mapping::pod_sysctls(&linux.sysctls, wanted.net, userns.as_ref());
        // Where SELinux is on: the pod's level, and the file label of its own files.
        let selinux = if crate::linux::lsm::selinux_enabled() {
            let opts = linux
                .security_context
                .as_ref()
                .and_then(|s| s.selinux_options.as_ref());
            Some(self.pod_selinux(opts, &id).map_err(err)?)
        } else {
            None
        };
        let file_label = selinux.as_ref().map(|(_, file)| file.as_str());
        let ns_dir = self.ns_root.join(&id);
        let held = pod::hold(
            &ns_dir,
            wanted,
            &hostname,
            &sysctls,
            file_label,
            userns.as_ref(),
        )
        .map_err(err)?;
        let mut sandbox = records::Sandbox {
            id: id.clone(),
            created: now_ns(),
            ready: true,
            net: held.net.as_ref().map(|p| p.display().to_string()),
            ipc: held.ipc.as_ref().map(|p| p.display().to_string()),
            uts: held.uts.as_ref().map(|p| p.display().to_string()),
            shm: held.shm.as_ref().map(|p| p.display().to_string()),
            selinux_level: selinux.as_ref().map(|(level, _)| level.clone()),
            runtime_handler: handler.to_string(),
            user: held.user.as_ref().map(|p| p.display().to_string()),
            user_maps: held.user.as_ref().and(userns.clone()),
            ..Default::default()
        };
        let undo = |s: &records::Sandbox| {
            if let Some(pid) = s.pid_holder {
                pod::stop_pid(pid);
            }
            pod::release(&ns_dir);
            let _ = self.records.remove_sandbox(&id);
        };
        if ns.pid == pb::NamespaceMode::Pod as i32 {
            match pod::hold_pid(&ns_dir, held.user.as_deref()) {
                Ok(pid) => {
                    sandbox.pid_holder = Some(pid);
                    sandbox.pid = Some(ns_dir.join("pid").display().to_string());
                }
                Err(e) => {
                    undo(&sandbox);
                    return Err(err(e));
                }
            }
        }
        // The pod's own files, mounted into its containers.
        let files = self.records.sandbox_dir(&id);
        let host_resolv = std::fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
        let written = std::fs::create_dir_all(&files)
            .and_then(|()| std::fs::write(files.join("hostname"), format!("{hostname}\n")))
            .and_then(|()| {
                std::fs::write(
                    files.join("resolv.conf"),
                    mapping::resolv_conf(config.dns_config.as_ref(), &host_resolv),
                )
            });
        if let Err(e) = written {
            undo(&sandbox);
            return Err(err(Error::io("cannot write the pod's files", &e, "")));
        }
        if let Some(label) = file_label {
            for name in ["hostname", "resolv.conf"] {
                if let Err(e) = crate::linux::lsm::label_file(&files.join(name), label) {
                    undo(&sandbox);
                    return Err(err(e));
                }
            }
        }
        if let Some(netns) = &sandbox.net {
            match self.network_add(&id, &config, netns) {
                Ok((file, result)) => {
                    sandbox.ips = super::cni::ips(&result);
                    sandbox.cni_file = Some(file);
                    sandbox.cni_result = Some(result);
                }
                Err(e) => {
                    undo(&sandbox);
                    return Err(err(e));
                }
            }
        }
        if let Err(e) = self.records.save_sandbox(&sandbox, Some(&config)) {
            if let (Some(netns), Some(file)) = (&sandbox.net, &sandbox.cni_file) {
                let _ = self.network_del(&id, &config, netns, file, sandbox.cni_result.as_ref());
            }
            undo(&sandbox);
            return Err(err(e));
        }
        Ok(id)
    }

    /// The SELinux level of new pod `id` and its file label, checked against the policy.
    /// The level is the pod's own, else a random one no other pod has.
    fn pod_selinux(
        &self,
        opts: Option<&pb::SeLinuxOption>,
        id: &str,
    ) -> crate::Result<(String, String)> {
        let used: Vec<String> = self
            .records
            .sandbox_ids()
            .into_iter()
            .filter(|other| other != id)
            .filter_map(|other| self.records.sandbox(&other).ok())
            .filter_map(|(s, _)| s.selinux_level)
            .collect();
        let mut random = std::fs::File::open("/dev/urandom")
            .map_err(|e| Error::io("cannot read /dev/urandom", &e, ""))?;
        let next = || {
            use std::io::Read;
            let mut b = [0u8; 4];
            // A failed read leaves zeros: an equal pair, drawn again.
            let _ = random.read_exact(&mut b);
            u32::from_ne_bytes(b)
        };
        let level = mapping::pod_selinux_level(opts, &used, next);
        let user = opts.map_or("", |o| o.user.as_str());
        let (_, file) = crate::lsm::selinux_labels(user, "", "", &level)?;
        crate::linux::lsm::check_selinux_context(&file)?;
        Ok((level, file))
    }

    fn attachment(
        &self,
        id: &str,
        config: &pb::PodSandboxConfig,
        netns: &str,
    ) -> super::cni::Attachment {
        let meta = config.metadata.clone().unwrap_or_default();
        super::cni::Attachment {
            container_id: id.to_string(),
            netns: netns.to_string(),
            ifname: "eth0".into(),
            args: super::cni::pod_args(&meta.namespace, &meta.name, id, &meta.uid),
            ports: config
                .port_mappings
                .iter()
                .map(|p| super::cni::PortMapping {
                    host_port: p.host_port,
                    container_port: p.container_port,
                    protocol: match pb::Protocol::try_from(p.protocol) {
                        Ok(pb::Protocol::Udp) => "udp",
                        Ok(pb::Protocol::Sctp) => "sctp",
                        _ => "tcp",
                    }
                    .into(),
                    host_ip: p.host_ip.clone(),
                })
                .collect(),
        }
    }

    fn network_add(
        &self,
        id: &str,
        config: &pb::PodSandboxConfig,
        netns: &str,
    ) -> crate::Result<(String, serde_json::Value)> {
        let conf = super::cni::load(&self.options.cni_conf_dir)?;
        let a = self.attachment(id, config, netns);
        let result = super::cni::add(&conf, &a, &self.options.cni_bin_dirs)?;
        Ok((conf.file.display().to_string(), result))
    }

    fn network_del(
        &self,
        id: &str,
        config: &pb::PodSandboxConfig,
        netns: &str,
        file: &str,
        result: Option<&serde_json::Value>,
    ) -> crate::Result<()> {
        // The configuration the network was made with; the current one when that is gone.
        let conf = match std::fs::read_to_string(file) {
            Ok(text) => super::cni::parse(&text, Path::new(file))?,
            Err(_) => super::cni::load(&self.options.cni_conf_dir)?,
        };
        let a = self.attachment(id, config, netns);
        super::cni::del(&conf, &a, result, &self.options.cni_bin_dirs)
    }

    pub fn stop_pod_sandbox(&self, given: &str) -> Answer<()> {
        // Stopping what is gone already succeeds.
        let Ok(id) = self.sandbox_id(given) else {
            return Ok(());
        };
        let lock = self.lock(&id);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (mut sandbox, config) = self.records.sandbox(&id).map_err(err)?;
        for c in self.containers_of(&id) {
            self.stop_container_now(&c, Duration::ZERO)?;
        }
        if let (Some(netns), Some(file)) = (sandbox.net.clone(), sandbox.cni_file.clone()) {
            // A namespace that is gone (a reboot took it) is named "", as the CNI
            // specification says: the plugins then release what is left, the address.
            let netns = if Path::new(&netns).exists() {
                netns
            } else {
                String::new()
            };
            self.network_del(&id, &config, &netns, &file, sandbox.cni_result.as_ref())
                .map_err(err)?;
            sandbox.cni_file = None;
            sandbox.cni_result = None;
        }
        if let Some(pid) = sandbox.pid_holder.take() {
            pod::stop_pid(pid);
            sandbox.pid = None;
        }
        pod::release_net(&self.ns_root.join(&id));
        sandbox.net = None;
        sandbox.ready = false;
        self.records.save_sandbox(&sandbox, None).map_err(err)
    }

    pub fn remove_pod_sandbox(&self, given: &str) -> Answer<()> {
        let Ok(id) = self.sandbox_id(given) else {
            return Ok(());
        };
        self.stop_pod_sandbox(&id)?;
        let lock = self.lock(&id);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        for c in self.containers_of(&id) {
            self.remove_container(&c)?;
        }
        pod::release(&self.ns_root.join(&id));
        self.records.remove_sandbox(&id).map_err(err)
    }

    /// The IDs of a pod's containers.
    fn containers_of(&self, sandbox: &str) -> Vec<String> {
        self.records
            .container_ids()
            .into_iter()
            .filter(|c| {
                self.records
                    .container(c)
                    .is_ok_and(|(r, _)| r.sandbox == sandbox)
            })
            .collect()
    }

    pub fn pod_sandbox_status(
        &self,
        given: &str,
        verbose: bool,
    ) -> Answer<pb::PodSandboxStatusResponse> {
        let id = self.sandbox_id(given)?;
        let (s, config) = self.records.sandbox(&id).map_err(err)?;
        let ns = config
            .linux
            .as_ref()
            .and_then(|l| l.security_context.as_ref())
            .and_then(|s| s.namespace_options.clone())
            .unwrap_or_default();
        let mut info = HashMap::new();
        if verbose {
            info.insert(
                "info".to_string(),
                serde_json::json!({
                    "netns": s.net,
                    "ipc": s.ipc,
                    "uts": s.uts,
                    "pidHolder": s.pid_holder,
                    "user": s.user,
                    "cniFile": s.cni_file,
                    "cniResult": s.cni_result,
                })
                .to_string(),
            );
        }
        Ok(pb::PodSandboxStatusResponse {
            status: Some(pb::PodSandboxStatus {
                id: s.id.clone(),
                metadata: config.metadata.clone(),
                state: sandbox_state(&s),
                created_at: s.created,
                network: Some(pb::PodSandboxNetworkStatus {
                    ip: s.ips.first().cloned().unwrap_or_default(),
                    additional_ips: s
                        .ips
                        .iter()
                        .skip(1)
                        .map(|ip| pb::PodIp { ip: ip.clone() })
                        .collect(),
                }),
                linux: Some(pb::LinuxPodSandboxStatus {
                    namespaces: Some(pb::Namespace {
                        options: Some(pb::NamespaceOption {
                            network: ns.network,
                            pid: ns.pid,
                            ipc: ns.ipc,
                            userns_options: ns.userns_options.clone(),
                            ..Default::default()
                        }),
                    }),
                }),
                labels: config.labels.clone(),
                annotations: config.annotations.clone(),
                runtime_handler: s.runtime_handler.clone(),
            }),
            info,
            containers_statuses: Vec::new(),
            timestamp: now_ns(),
        })
    }

    pub fn list_pod_sandbox(
        &self,
        filter: Option<pb::PodSandboxFilter>,
    ) -> Answer<Vec<pb::PodSandbox>> {
        let filter = filter.unwrap_or_default();
        let mut out = Vec::new();
        for id in self.records.sandbox_ids() {
            if !id.starts_with(&filter.id) {
                continue;
            }
            let Ok((s, config)) = self.records.sandbox(&id) else {
                continue;
            };
            let state = sandbox_state(&s);
            if filter.state.as_ref().is_some_and(|f| f.state != state) {
                continue;
            }
            if !mapping::matches_labels(&config.labels, &filter.label_selector) {
                continue;
            }
            out.push(pb::PodSandbox {
                runtime_handler: s.runtime_handler,
                id: s.id,
                metadata: config.metadata,
                state,
                created_at: s.created,
                labels: config.labels,
                annotations: config.annotations,
            });
        }
        Ok(out)
    }

    // ----- Containers -----

    pub fn create_container(
        &self,
        sandbox_given: &str,
        config: pb::ContainerConfig,
    ) -> Answer<String> {
        let sandbox_id = self.sandbox_id(sandbox_given)?;
        let lock = self.lock(&sandbox_id);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (sandbox, pod_config) = self.records.sandbox(&sandbox_id).map_err(err)?;
        if !sandbox.ready {
            return Err(Status::new(
                Code::FailedPrecondition,
                format!("pod sandbox {sandbox_id} is not ready"),
            ));
        }
        let meta = config.metadata.clone().unwrap_or_default();
        if meta.name.is_empty() {
            return Err(Status::new(
                Code::InvalidArgument,
                "the container has no name",
            ));
        }
        let wanted = config
            .image
            .as_ref()
            .map(|i| i.image.clone())
            .unwrap_or_default();
        // An archive's path as the image: a restore, on the image the archive was made on.
        let archive = crate::checkpoint::restore::archive_path(&wanted);
        let checkpoint = match &archive {
            Some(path) => {
                // Opened once and checked as opened: what is read is what was checked.
                let file = crate::checkpoint::restore::open_trusted(path).map_err(err)?;
                let meta = crate::checkpoint::archive::read_meta(&file, path).map_err(err)?;
                crate::checkpoint::restore::stdio_inherits(&meta.podbag.descriptors, [-1; 3])
                    .map_err(err)?;
                Some((file, meta))
            }
            None => None,
        };
        let image = match &checkpoint {
            Some((_, m)) => super::service::find_image(&m.config.rootfs_image_ref)
                .or_else(|_| super::service::find_image(&m.config.rootfs_image_name))
                .map_err(|_| {
                    Status::new(
                        Code::NotFound,
                        format!(
                            "image {:?} of the checkpoint not found: pull {} first",
                            m.config.rootfs_image_name, m.config.rootfs_image_name
                        ),
                    )
                })?,
            None => super::service::find_image(&wanted)?,
        };
        // The images of its image volumes, in the order of their mounts.
        let volumes = config
            .mounts
            .iter()
            .filter_map(|m| m.image.as_ref())
            .map(|spec| super::service::find_image(&spec.image))
            .collect::<Result<Vec<_>, _>>()?;
        let name = mapping::container_name(&pod_config.metadata.clone().unwrap_or_default(), &meta);
        let ns = config
            .linux
            .as_ref()
            .and_then(|l| l.security_context.as_ref())
            .and_then(|s| s.namespace_options.clone())
            .unwrap_or_default();
        let mut found = Found::default();
        if ns.pid == pb::NamespaceMode::Target as i32 {
            let target = self.container_id(&ns.target_id)?;
            if let Ok(st) = state::reconcile(&self.dirs, &target)
                && let (RunStatus::Running, Some(pid)) = (st.status, st.pid)
            {
                found.target_pid_ns = Some(format!("/proc/{pid}/ns/pid"));
            }
        }
        let sc = config
            .linux
            .as_ref()
            .and_then(|l| l.security_context.clone())
            .unwrap_or_default();
        // As containerd does, the profile is read now; privileged containers have none.
        if !sc.privileged
            && let mapping::SeccompChoice::Localhost(path) =
                mapping::seccomp_choice(&sc).map_err(err)?
        {
            let text = std::fs::read_to_string(&path).map_err(|e| {
                let mut error = Error::io(
                    format!("cannot read the seccomp profile {path}"),
                    &e,
                    "put the profile on the node, under the kubelet's seccomp folder",
                );
                if e.kind() == std::io::ErrorKind::NotFound {
                    error.kind = ErrorKind::NotFound;
                }
                err(error)
            })?;
            found.seccomp_profile = Some(text);
        }
        found.apparmor = crate::linux::lsm::apparmor_enabled();
        found.selinux = crate::linux::lsm::selinux_enabled();
        let linux = pod_config.linux.clone().unwrap_or_default();
        let userns = sandbox.user_namespace().map_err(err)?;
        let view = PodView {
            hostname: std::fs::read_to_string(
                self.records.sandbox_dir(&sandbox_id).join("hostname"),
            )
            .map(|h| h.trim().to_string())
            .unwrap_or_default(),
            log_directory: pod_config.log_directory.clone(),
            cgroup_parent: linux.cgroup_parent.clone(),
            net: sandbox.net.clone(),
            ipc: sandbox.ipc.clone(),
            uts: sandbox.uts.clone(),
            pid: sandbox.pid.clone(),
            files: self.records.sandbox_dir(&sandbox_id).display().to_string(),
            shm: sandbox.shm.clone(),
            labels: Default::default(),
            selinux_level: sandbox.selinux_level.clone(),
            userns,
        };
        let id = crate::id::new_id().map_err(err)?;
        let driver = self.options.cgroup_driver;
        let oci = self
            .options
            .handlers
            .find(&sandbox.runtime_handler)
            .map_err(|e| {
                Status::new(
                    Code::FailedPrecondition,
                    format!(
                        "pod sandbox {sandbox_id} uses runtime handler {:?}: {e}",
                        sandbox.runtime_handler
                    ),
                )
            })?
            .oci_runtime(&self.dirs.runtime, driver, &linux.cgroup_parent, &id)
            .map_err(err)?;
        // Without a log file from the kubelet (crictl may give none), one of its own: attach
        // reads the output from it.
        let log =
            mapping::log_file(&pod_config.log_directory, &config.log_path).unwrap_or_else(|| {
                let own = self.dirs.container_dir(&id).join("console.log");
                own.display().to_string()
            });
        // Input without a terminal comes through a named pipe (attach writes to it). A
        // restored container reads none.
        let fifo = (config.stdin && !config.tty && checkpoint.is_none()).then(|| {
            self.dirs
                .container_dir(&id)
                .join("stdin")
                .display()
                .to_string()
        });
        let made = crate::container::create_on_image(
            &self.dirs,
            &image,
            &id,
            &volumes,
            |rootfs, digest, views| {
                let mut spec = mapping::container_spec(
                    &id, &name, &config, &view, &image, rootfs, digest, &views, driver, &found,
                )?;
                spec.stdin_fifo = fifo.clone();
                spec.cri_log = Some(log.clone());
                spec.oci = oci.clone();
                let dir = self.dirs.container_dir(&id);
                let restore = checkpoint.as_ref().map(|(_, m)| (&m.podbag, dir.as_path()));
                prepare_spec(&mut spec, &config.mounts, restore, found.apparmor)?;
                Ok(spec)
            },
        )
        .and_then(|()| match (&archive, &checkpoint) {
            (Some(path), Some((file, _))) => self.unpack_checkpoint(file, path, &id, &log),
            _ => Ok(()),
        })
        .and_then(|()| match &fifo {
            Some(path) => rustix::fs::mkfifoat(
                rustix::fs::CWD,
                path.as_str(),
                rustix::fs::Mode::from_raw_mode(0o600),
            )
            .map_err(|e| Error::io("cannot make the container's input pipe", &e.into(), "")),
            None => Ok(()),
        });
        if let Err(e) = made {
            let _ = state::remove_container_dir(&self.dirs, &id);
            return Err(match e.kind {
                ErrorKind::Conflict => Status::new(Code::AlreadyExists, e.to_string()),
                _ => err(e),
            });
        }
        let record = records::Container {
            id: id.clone(),
            sandbox: sandbox_id,
            created: now_ns(),
            // A restored container's image is the archive's base image.
            image: if checkpoint.is_some() {
                image.name.clone()
            } else {
                wanted
            },
            image_ref: image.digest.clone(),
            log_path: mapping::log_file(&pod_config.log_directory, &config.log_path),
            resources: config.linux.as_ref().and_then(|l| l.resources.clone()),
            start_error: None,
        };
        // Each image volume names the digest of its image, as the image of the container
        // does: crictl and the kubelet see which image a volume uses.
        // `volumes` follows the image mounts only, not the other mounts between them.
        let mut config = config;
        let image_mounts = config.mounts.iter_mut().filter_map(|m| m.image.as_mut());
        for (spec, volume) in image_mounts.zip(&volumes) {
            spec.image_ref = volume.digest.clone();
        }
        if let Err(e) = self.records.save_container(&record, Some(&config)) {
            let _ = ContainerHandle::from_id(id.clone()).remove(true);
            return Err(err(e));
        }
        self.events
            .send(&id, pb::ContainerEventType::ContainerCreatedEvent);
        Ok(id)
    }

    /// Unpack a checkpoint archive into the new container's `restore` folder, and start
    /// its log with the old container's (as CRI-O does). The archive is only read.
    fn unpack_checkpoint(
        &self,
        file: &std::fs::File,
        archive: &Path,
        id: &str,
        log: &str,
    ) -> crate::Result<()> {
        use crate::checkpoint::archive;
        let dir = self.dirs.container_dir(id).join("restore");
        archive::unpack(file, archive, &dir)?;
        let old_log = dir.join(archive::LOG_FILE);
        let log = Path::new(log);
        if old_log.is_file() && !log.exists() {
            let copied = log
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::copy(&old_log, log).map(drop));
            copied.map_err(|e| {
                Error::io(
                    format!("cannot write {}", log.display()),
                    &e,
                    "check that the pod's log folder is writable",
                )
            })?;
        }
        Ok(())
    }

    pub fn start_container(&self, given: &str) -> Answer<()> {
        let id = self.container_id(given)?;
        let lock = self.lock(&id);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let (mut record, _) = self.records.container(&id).map_err(err)?;
        let (sandbox, _) = self.records.sandbox(&record.sandbox).map_err(err)?;
        if !sandbox.ready {
            return Err(Status::new(
                Code::FailedPrecondition,
                format!("pod sandbox {} is not ready", record.sandbox),
            ));
        }
        let st = state::reconcile(&self.dirs, &id).map_err(err)?;
        if st.status != RunStatus::Created || record.start_error.is_some() {
            return Err(Status::new(
                Code::FailedPrecondition,
                format!("container {id} is not in the created state"),
            ));
        }
        let fifo = self.dirs.container_dir(&id).join("stdin");
        if fifo.exists() {
            let writer = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&fifo)
                .map_err(|e| err(Error::io("cannot open the container's input pipe", &e, "")))?;
            self.stdin
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(id.clone(), Arc::new(Mutex::new(Some(writer))));
        }
        if let Err(e) = ContainerHandle::from_id(id.clone()).start() {
            record.start_error = Some((now_ns(), e.to_string()));
            let _ = self.records.save_container(&record, None);
            self.events
                .send(&id, pb::ContainerEventType::ContainerStoppedEvent);
            return Err(err(e));
        }
        self.events
            .send(&id, pb::ContainerEventType::ContainerStartedEvent);
        Ok(())
    }

    pub fn stop_container(&self, given: &str, timeout: i64) -> Answer<()> {
        // Stopping what is gone already succeeds.
        let Ok(id) = self.container_id(given) else {
            return Ok(());
        };
        self.stop_container_now(&id, Duration::from_secs(timeout.max(0) as u64))
    }

    /// The stop signal, then SIGKILL after `timeout` when it still runs.
    fn stop_container_now(&self, id: &str, timeout: Duration) -> Answer<()> {
        let st = match state::reconcile(&self.dirs, id) {
            Ok(st) => st,
            Err(e) if e.kind == ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(err(e)),
        };
        if st.status != RunStatus::Running {
            return Ok(());
        }
        let handle = ContainerHandle::from_id(id.to_string());
        if !timeout.is_zero() {
            let signal = self
                .records
                .container(id)
                .map(|(_, c)| stop_signal(c.stop_signal))
                .unwrap_or(libc::SIGTERM);
            if handle.kill(signal).is_ok()
                && let Ok(Some(_)) = handle.wait_up_to(timeout)
            {
                self.events
                    .send(id, pb::ContainerEventType::ContainerStoppedEvent);
                return Ok(());
            }
        }
        let _ = handle.kill(libc::SIGKILL);
        match handle.wait_up_to(Duration::from_secs(30)) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return Err(Status::new(
                    Code::DeadlineExceeded,
                    format!("container {id} did not end after SIGKILL"),
                ));
            }
            Err(e) if e.kind == ErrorKind::NotFound => {}
            Err(_) => {}
        }
        self.events
            .send(id, pb::ContainerEventType::ContainerStoppedEvent);
        Ok(())
    }

    /// Checkpoint a running container to `location` (an archive in CRI-O's layout); the
    /// container keeps running. No event: the CRI has none for it.
    pub fn checkpoint_container(&self, given: &str, location: &str, timeout: i64) -> Answer<()> {
        let id = self.container_id(given)?;
        let lock = self.lock(&id);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let st = state::reconcile(&self.dirs, &id).map_err(err)?;
        if st.status != RunStatus::Running {
            return Err(Status::new(
                Code::FailedPrecondition,
                format!("container {id} is not running"),
            ));
        }
        if !Path::new(location).is_absolute() {
            return Err(Status::new(
                Code::InvalidArgument,
                "the checkpoint location must be an absolute path",
            ));
        }
        let (record, config) = self.records.container(&id).map_err(err)?;
        let (sandbox, pod_config) = self.records.sandbox(&record.sandbox).map_err(err)?;
        #[cfg(target_os = "linux")]
        {
            let request = crate::checkpoint::dump::DumpRequest {
                location: location.to_string(),
                timeout: u32::try_from(timeout.max(0)).unwrap_or(u32::MAX),
                created_ns: record.created,
                rootfs_image: record.image.clone(),
                rootfs_image_ref: record.image_ref.clone(),
                annotations: mapping::checkpoint_annotations(
                    &record,
                    &config,
                    &sandbox,
                    &pod_config,
                ),
            };
            ContainerHandle::from_id(id)
                .checkpoint(&request)
                .map_err(|e| {
                    // Into the server's log as well as the answer.
                    eprintln!("podbag: {e}");
                    match e.what.as_str() {
                        crate::checkpoint::criu::TOO_SLOW => {
                            Status::new(Code::DeadlineExceeded, e.to_string())
                        }
                        _ => err(e),
                    }
                })
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (timeout, config, sandbox, pod_config);
            Err(err(Error::unsupported_os()))
        }
    }

    pub fn remove_container(&self, given: &str) -> Answer<()> {
        // Removing what is gone already succeeds.
        let Ok(id) = self.container_id(given) else {
            return Ok(());
        };
        let lock = self.lock(&id);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        self.stop_container_now(&id, Duration::ZERO)?;
        match ContainerHandle::from_id(id.clone()).remove(true) {
            Ok(()) => {}
            Err(e) if e.kind == ErrorKind::NotFound => {}
            Err(e) => return Err(err(e)),
        }
        self.stdin
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&id);
        self.records.remove_container(&id).map_err(err)?;
        self.events
            .send(&id, pb::ContainerEventType::ContainerDeletedEvent);
        Ok(())
    }

    pub fn container_status(
        &self,
        given: &str,
        verbose: bool,
    ) -> Answer<pb::ContainerStatusResponse> {
        let id = self.container_id(given)?;
        let status = self.status_of(&id)?;
        let mut info = HashMap::new();
        if verbose {
            let st = state::read_state(&self.dirs, &id).ok();
            let spec = state::read_config(&self.dirs, &id).ok();
            info.insert(
                "info".to_string(),
                serde_json::json!({
                    "pid": st.as_ref().and_then(|s| s.pid),
                    "cgroup": st.as_ref().and_then(|s| s.cgroup.clone()),
                    "sandboxID": self.records.container(&id).ok().map(|(r, _)| r.sandbox),
                    "config": spec,
                })
                .to_string(),
            );
        }
        Ok(pb::ContainerStatusResponse {
            status: Some(status),
            info,
        })
    }

    pub(crate) fn status_of(&self, id: &str) -> Answer<pb::ContainerStatus> {
        let (record, config) = self.records.container(id).map_err(err)?;
        let st = state::reconcile(&self.dirs, id).ok();
        let secs = |s: Option<u64>| s.map_or(0, |s| s as i64 * 1_000_000_000);
        let (state, exit, reason, message, started, finished) = match (&st, &record.start_error) {
            (Some(s), Some((at, why))) if s.status == RunStatus::Created => (
                pb::ContainerState::ContainerExited,
                128,
                "StartError".to_string(),
                why.clone(),
                0,
                *at,
            ),
            (Some(s), _) => {
                let state = match s.status {
                    RunStatus::Created => pb::ContainerState::ContainerCreated,
                    RunStatus::Running => pb::ContainerState::ContainerRunning,
                    RunStatus::Exited => pb::ContainerState::ContainerExited,
                };
                let code = s.exit_code.unwrap_or(0);
                let reason = match (s.status, s.oom, code) {
                    (RunStatus::Exited, Some(_), _) => "OOMKilled",
                    (RunStatus::Exited, None, 0) => "Completed",
                    (RunStatus::Exited, None, _) => "Error",
                    _ => "",
                };
                let finished = match s.status {
                    RunStatus::Exited => secs(s.finished).max(secs(s.started)),
                    _ => 0,
                };
                (
                    state,
                    code,
                    reason.to_string(),
                    String::new(),
                    secs(s.started),
                    finished,
                )
            }
            (None, _) => (
                pb::ContainerState::ContainerUnknown,
                0,
                String::new(),
                String::new(),
                0,
                0,
            ),
        };
        Ok(pb::ContainerStatus {
            id: id.to_string(),
            metadata: config.metadata.clone(),
            state: state as i32,
            created_at: record.created,
            started_at: started,
            finished_at: finished,
            exit_code: exit,
            image: Some(pb::ImageSpec {
                image: record.image.clone(),
                ..Default::default()
            }),
            image_ref: record.image_ref.clone(),
            reason,
            message,
            labels: config.labels.clone(),
            annotations: config.annotations.clone(),
            mounts: config.mounts.clone(),
            log_path: record.log_path.clone().unwrap_or_default(),
            resources: Some(pb::ContainerResources {
                linux: record.resources.clone(),
                windows: None,
            }),
            image_id: record.image_ref.clone(),
            user: None,
            stop_signal: config.stop_signal,
        })
    }

    pub fn list_containers(
        &self,
        filter: Option<pb::ContainerFilter>,
    ) -> Answer<Vec<pb::Container>> {
        let filter = filter.unwrap_or_default();
        let mut out = Vec::new();
        for id in self.records.container_ids() {
            if !id.starts_with(&filter.id) {
                continue;
            }
            let Ok((record, config)) = self.records.container(&id) else {
                continue;
            };
            if !record.sandbox.starts_with(&filter.pod_sandbox_id) {
                continue;
            }
            if !mapping::matches_labels(&config.labels, &filter.label_selector) {
                continue;
            }
            let Ok(status) = self.status_of(&id) else {
                continue;
            };
            if filter
                .state
                .as_ref()
                .is_some_and(|f| f.state != status.state)
            {
                continue;
            }
            out.push(pb::Container {
                id,
                pod_sandbox_id: record.sandbox,
                metadata: config.metadata,
                image: status.image,
                image_ref: status.image_ref,
                state: status.state,
                created_at: status.created_at,
                labels: config.labels,
                annotations: config.annotations,
                image_id: status.image_id,
            });
        }
        Ok(out)
    }

    pub fn update_container_resources(
        &self,
        given: &str,
        resources: Option<pb::LinuxContainerResources>,
    ) -> Answer<()> {
        let id = self.container_id(given)?;
        let lock = self.lock(&id);
        let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
        let Some(resources) = resources else {
            return Ok(());
        };
        let (mut record, _) = self.records.container(&id).map_err(err)?;
        let files = mapping::resource_files(&resources);
        let st = state::reconcile(&self.dirs, &id).map_err(err)?;
        if let (RunStatus::Running, Some(path)) = (st.status, &st.cgroup) {
            // An OCI runtime's container: through the runtime, which keeps its own record.
            let spec = state::read_config(&self.dirs, &id).ok();
            match spec.as_ref().and_then(|s| Some((s, s.oci.as_ref()?))) {
                Some((spec, rt)) => {
                    crate::oci::run::update(&self.dirs, spec, rt, &files).map_err(err)?
                }
                None => crate::cgroup::write_files(Path::new(path), &files).map_err(err)?,
            }
        }
        // The next start (and the status) use them too.
        let _ = state::change_settings(&self.dirs, &id, |spec| {
            spec.limits.files.extend(files.clone());
            Ok(())
        });
        record.resources = Some(resources);
        self.records.save_container(&record, None).map_err(err)
    }

    pub fn reopen_container_log(&self, given: &str) -> Answer<()> {
        let id = self.container_id(given)?;
        let st = state::reconcile(&self.dirs, &id).map_err(err)?;
        if st.status != RunStatus::Running {
            return Err(Status::new(
                Code::FailedPrecondition,
                format!("container {id} is not running"),
            ));
        }
        let (record, _) = self.records.container(&id).map_err(err)?;
        if let Some(path) = record.log_path {
            // The writer finds the new file at its next line.
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|e| err(Error::io(format!("cannot open {path}"), &e, "")))?;
        }
        Ok(())
    }

    pub fn exec_sync(
        &self,
        given: &str,
        cmd: Vec<String>,
        timeout: i64,
    ) -> Answer<pb::ExecSyncResponse> {
        use std::io::Read;
        let id = self.container_id(given)?;
        if cmd.is_empty() {
            return Err(Status::new(Code::InvalidArgument, "no command to run"));
        }
        let pipe = || {
            rustix::pipe::pipe_with(rustix::pipe::PipeFlags::CLOEXEC)
                .map_err(|e| err(Error::io("cannot run the command", &e.into(), "")))
        };
        let (out_r, out_w) = pipe()?;
        let (err_r, err_w) = pipe()?;
        let running = ContainerHandle::from_id(id.clone())
            .exec_with(
                &cmd,
                &ExecOptions::default(),
                std::process::Stdio::null(),
                std::process::Stdio::from(out_w),
                std::process::Stdio::from(err_w),
                None,
            )
            .map_err(err)?;
        let read = |fd: std::os::fd::OwnedFd| {
            std::thread::spawn(move || {
                let mut file = std::fs::File::from(fd);
                let mut kept = Vec::new();
                let mut buf = [0u8; 16 * 1024];
                loop {
                    match file.read(&mut buf) {
                        Ok(0) | Err(_) => return kept,
                        Ok(n) => {
                            let room = EXEC_OUTPUT_LIMIT.saturating_sub(kept.len());
                            kept.extend_from_slice(&buf[..n.min(room)]);
                        }
                    }
                }
            })
        };
        let (out, errs) = (read(out_r), read(err_r));
        let helper = running.helper_pid();
        let command = running.command_pid();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(running.wait());
        });
        let code = if timeout > 0 {
            match rx.recv_timeout(Duration::from_secs(timeout as u64)) {
                Ok(r) => r,
                Err(_) => {
                    // The command first: one an OCI runtime started does not die with the
                    // helper. (podbag's own does; its PID is gone or the same command.)
                    for pid in command.into_iter().chain([helper]) {
                        // SAFETY: kill has no memory arguments.
                        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
                    }
                    let _ = rx.recv();
                    let _ = (out.join(), errs.join());
                    return Err(Status::new(
                        Code::DeadlineExceeded,
                        format!("command {cmd:?} timed out after {timeout}s"),
                    ));
                }
            }
        } else {
            rx.recv().unwrap_or(Ok(-1))
        };
        let code = code.map_err(err)?;
        Ok(pb::ExecSyncResponse {
            stdout: out.join().unwrap_or_default(),
            stderr: errs.join().unwrap_or_default(),
            exit_code: code,
        })
    }

    // ----- Stats -----

    pub fn container_stats(&self, given: &str) -> Answer<pb::ContainerStats> {
        let id = self.container_id(given)?;
        let (_, config) = self.records.container(&id).map_err(err)?;
        Ok(self.stats_for_container(&id, config))
    }

    fn stats_for_container(&self, id: &str, config: pb::ContainerConfig) -> pb::ContainerStats {
        let st = state::reconcile(&self.dirs, id).ok();
        let cgroup = st.as_ref().and_then(|s| s.cgroup.clone());
        let now = now_ns();
        let usage = cgroup
            .as_deref()
            .map(super::stats::read)
            .unwrap_or_default();
        let upper = self.dirs.container_dir(id).join("upper");
        let (bytes, inodes) = super::stats::disk_usage(&upper);
        pb::ContainerStats {
            attributes: Some(pb::ContainerAttributes {
                id: id.to_owned(),
                metadata: config.metadata,
                labels: config.labels,
                annotations: config.annotations,
            }),
            cpu: Some(usage.cpu(now)),
            memory: Some(usage.memory(now)),
            writable_layer: Some(pb::FilesystemUsage {
                timestamp: now,
                fs_id: Some(pb::FilesystemIdentifier {
                    mountpoint: self.dirs.data.display().to_string(),
                }),
                used_bytes: Some(pb::UInt64Value { value: bytes }),
                inodes_used: Some(pb::UInt64Value { value: inodes }),
            }),
            swap: Some(usage.swap(now)),
            io: None,
        }
    }

    pub fn list_container_stats(
        &self,
        filter: Option<pb::ContainerStatsFilter>,
    ) -> Answer<Vec<pb::ContainerStats>> {
        let filter = filter.unwrap_or_default();
        let mut out = Vec::new();
        for id in self.records.container_ids() {
            if !id.starts_with(&filter.id) {
                continue;
            }
            let Ok((record, config)) = self.records.container(&id) else {
                continue;
            };
            if record.sandbox.starts_with(&filter.pod_sandbox_id)
                && mapping::matches_labels(&config.labels, &filter.label_selector)
            {
                out.push(self.stats_for_container(&id, config));
            }
        }
        Ok(out)
    }

    pub fn pod_sandbox_stats(&self, given: &str) -> Answer<pb::PodSandboxStats> {
        let id = self.sandbox_id(given)?;
        let (s, config) = self.records.sandbox(&id).map_err(err)?;
        let containers = self.list_container_stats(Some(pb::ContainerStatsFilter {
            pod_sandbox_id: id,
            ..Default::default()
        }))?;
        Ok(self.stats_for_sandbox(s, config, containers))
    }

    fn stats_for_sandbox(
        &self,
        s: records::Sandbox,
        config: pb::PodSandboxConfig,
        containers: Vec<pb::ContainerStats>,
    ) -> pb::PodSandboxStats {
        let now = now_ns();
        let parent = config
            .linux
            .as_ref()
            .map(|l| l.cgroup_parent.clone())
            .unwrap_or_default();
        let usage = mapping::cgroup_path(self.options.cgroup_driver, &parent, "x")
            .ok()
            .and_then(|p| Path::new(&p).parent().map(Path::to_path_buf))
            .filter(|_| !parent.is_empty())
            .map(|p| super::stats::read(&p.display().to_string()))
            .unwrap_or_default();
        let network = s.net.as_deref().map(|ns| super::stats::network(ns, now));
        pb::PodSandboxStats {
            attributes: Some(pb::PodSandboxAttributes {
                id: s.id,
                metadata: config.metadata,
                labels: config.labels,
                annotations: config.annotations,
            }),
            linux: Some(pb::LinuxPodSandboxStats {
                cpu: Some(usage.cpu(now)),
                memory: Some(usage.memory(now)),
                network,
                process: Some(pb::ProcessUsage {
                    timestamp: now,
                    process_count: usage.pids.map(|value| pb::UInt64Value { value }),
                }),
                containers,
                io: None,
            }),
            windows: None,
        }
    }

    pub fn list_pod_sandbox_stats(
        &self,
        filter: Option<pb::PodSandboxStatsFilter>,
    ) -> Answer<Vec<pb::PodSandboxStats>> {
        let filter = filter.unwrap_or_default();
        let mut pods = BTreeMap::new();
        for id in self.records.sandbox_ids() {
            if !id.starts_with(&filter.id) {
                continue;
            }
            let Ok((pod, config)) = self.records.sandbox(&id) else {
                continue;
            };
            if mapping::matches_labels(&config.labels, &filter.label_selector) {
                pods.insert(id, (pod, config, Vec::new()));
            }
        }
        if pods.is_empty() {
            return Ok(Vec::new());
        }
        // Read each container once per request, even when kubelet asks about every pod.
        for id in self.records.container_ids() {
            if let Ok((record, config)) = self.records.container(&id)
                && let Some((_, _, members)) = pods.get_mut(&record.sandbox)
            {
                members.push(self.stats_for_container(&id, config));
            }
        }
        Ok(pods
            .into_values()
            .map(|(pod, config, members)| self.stats_for_sandbox(pod, config, members))
            .collect())
    }

    /// The main process of a running container (for streaming).
    pub fn running_pid(&self, given: &str) -> Answer<(String, u32)> {
        let id = self.container_id(given)?;
        let st = state::reconcile(&self.dirs, &id).map_err(err)?;
        match (st.status, st.pid) {
            (RunStatus::Running, Some(pid)) => Ok((id, pid)),
            _ => Err(Status::new(
                Code::FailedPrecondition,
                format!("container {id} is not running"),
            )),
        }
    }

    /// The network namespace of a ready pod (for port forwarding); None: the host's.
    pub fn sandbox_netns(&self, given: &str) -> Answer<(String, Option<String>)> {
        let id = self.sandbox_id(given)?;
        let (s, _) = self.records.sandbox(&id).map_err(err)?;
        if !s.ready {
            return Err(Status::new(
                Code::FailedPrecondition,
                format!("pod sandbox {id} is not ready"),
            ));
        }
        Ok((id, s.net))
    }

    /// The input pipe of a running container that takes input.
    pub fn stdin_of(&self, id: &str) -> Option<Stdin> {
        self.stdin
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(id)
            .cloned()
    }

    /// Where a container's log is: the kubelet's file, or one of its own.
    pub fn log_path(&self, id: &str) -> Option<String> {
        let own = self.dirs.container_dir(id).join("console.log");
        let (record, _) = self.records.container(id).ok()?;
        Some(record.log_path.unwrap_or_else(|| own.display().to_string()))
    }

    /// The pod of a container.
    pub fn sandbox_of(&self, id: &str) -> Option<String> {
        self.records.container(id).ok().map(|(r, _)| r.sandbox)
    }

    /// A container's config, as the kubelet gave it.
    pub fn container_config(&self, given: &str) -> Answer<(String, pb::ContainerConfig)> {
        let id = self.container_id(given)?;
        let (_, config) = self.records.container(&id).map_err(err)?;
        Ok((id, config))
    }
}

/// The host paths of the mounts the kubelet asks to relabel for SELinux (`selinux_relabel`).
/// As with containerd, other host paths keep the host's labels, Bidirectional ones too;
/// image mounts have no host path and get the container's file label as a mount option.
fn relabelled(mounts: &[pb::Mount]) -> impl Iterator<Item = &str> {
    mounts
        .iter()
        .filter(|m| m.selinux_relabel && !m.host_path.is_empty())
        .map(|m| m.host_path.as_str())
}

/// Make a folder (root's, mode 0755) at each host path that is not there, as containerd and
/// CRI-O do: the kubelet makes none for a `hostPath` volume without a type, and a mount
/// without a source fails at the start. The mounts are those `mapping::container_spec`
/// takes: with a host path and a target, not of an image.
fn create_host_paths(mounts: &[pb::Mount]) -> crate::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    let binds = mounts
        .iter()
        .filter(|m| m.image.is_none() && !m.container_path.is_empty() && !m.host_path.is_empty())
        .map(|m| Path::new(&m.host_path));
    for path in binds.filter(|path| !path.exists()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(path)
            .map_err(|e| {
                Error::io(
                    format!("cannot make the folder {} for a mount", path.display()),
                    &e,
                    "check that the host path can be made on the node",
                )
            })?;
    }
    Ok(())
}

/// Check a new container's mapped spec, and do on the host what it needs: load its
/// AppArmor profile, make the host paths that are missing, relabel its volumes. `restore`
/// is the archive's `podbag.json` and the container's folder when it is restored from a
/// checkpoint; a restore is checked first, so a refused one changes nothing on the host.
fn prepare_spec(
    spec: &mut crate::spec::ContainerSpec,
    mounts: &[pb::Mount],
    restore: Option<(&crate::checkpoint::archive::PodbagDump, &Path)>,
    apparmor: bool,
) -> crate::Result<()> {
    use crate::checkpoint::restore as rst;
    if let Some((dump, dir)) = restore {
        rst::check_target(spec)?;
        rst::check_namespaces(dump, spec)?;
        let given = rst::with_image_binds(spec, dir);
        rst::plan_mounts(dump, &rst::with_start_files(&given, dir))?;
    }
    // The image and its EROFS metadata are mounted: a missing sub path fails now, with the
    // kubelet's CreateContainerError, not at start.
    for m in &spec.mounts {
        check_sub_path(m)?;
    }
    // Compile the profile now, so that a bad one fails here, not at the start.
    if spec.security.seccomp_profile.is_some() {
        let keep = crate::caps::effective(&spec.security.cap_add, &spec.security.cap_drop)?;
        crate::linux::seccomp_filter(&spec.security, keep)?;
    }
    if let Some(profile) = &spec.security.apparmor_profile {
        crate::linux::lsm::ensure_apparmor(profile)?;
    }
    for label in [&spec.security.selinux_label, &spec.security.mount_label]
        .into_iter()
        .flatten()
    {
        crate::linux::lsm::check_selinux_context(label)?;
    }
    create_host_paths(mounts)?;
    // Volumes the kubelet asks to relabel get the container's file label.
    if let Some(label) = &spec.security.mount_label {
        for path in relabelled(mounts) {
            crate::linux::lsm::relabel(Path::new(path), label)?;
        }
    }
    if let Some((dump, dir)) = restore {
        // The restored processes keep the AppArmor profile they had, most often podbag's
        // default, whatever this container asks for.
        if apparmor {
            crate::linux::lsm::ensure_apparmor(crate::lsm::APPARMOR_DEFAULT)?;
        }
        spec.tty = dump.tty;
        spec.interactive = false;
        spec.restore = Some(crate::spec::RestoreFrom {
            dir: dir.join("restore").display().to_string(),
        });
    }
    Ok(())
}

/// An image mount's sub path must exist in its image (the CRI asks runtimes to fail).
/// The image's lower layer (its tree, or its mounted EROFS metadata) holds every folder
/// and file name, so no overlay is needed to look.
fn check_sub_path(m: &crate::volume::Mount) -> crate::Result<()> {
    let crate::volume::MountSource::Image {
        digest,
        lower,
        sub_path,
        ..
    } = &m.source
    else {
        return Ok(());
    };
    if sub_path.is_empty() {
        return Ok(());
    }
    crate::linux::open_in_image(Path::new(lower), sub_path)
        .map(drop)
        .map_err(|_| {
            Error::new(
                ErrorKind::NotFound,
                format!("cannot mount image {digest} at {}", m.target),
                format!("{sub_path} does not exist in the image"),
                "check the volume mount's subPath",
            )
        })
}

/// Whether a reboot took the pod: its record on the disk says "ready", and what it held is
/// gone. A reboot empties the runtime folder, and with it the pod's folder; where the
/// folder outlives a reboot, the files in it hold no namespace any more. Such a pod is not
/// ready, and nothing holds its PID namespace: the PID in the record may be another
/// process's by now.
fn lost(sandbox: &mut records::Sandbox, ns_root: &Path) -> bool {
    let held = [&sandbox.net, &sandbox.ipc, &sandbox.uts, &sandbox.user];
    let whole = ns_root.join(&sandbox.id).is_dir()
        && held.into_iter().flatten().all(|file| holds_namespace(file));
    if !sandbox.ready || whole {
        return false;
    }
    sandbox.ready = false;
    sandbox.pid_holder = None;
    sandbox.pid = None;
    true
}

/// Whether the file at `path` is a namespace's (a bind mount of one holds it there).
fn holds_namespace(path: &str) -> bool {
    rustix::fs::statfs(path).is_ok_and(|s| s.f_type as i64 == libc::NSFS_MAGIC as i64)
}

fn sandbox_state(s: &records::Sandbox) -> i32 {
    if s.ready {
        pb::PodSandboxState::SandboxReady as i32
    } else {
        pb::PodSandboxState::SandboxNotready as i32
    }
}

/// The signal a CRI stop signal names; SIGTERM by default.
pub fn stop_signal(signal: i32) -> i32 {
    let name = pb::Signal::try_from(signal)
        .map(|s| s.as_str_name())
        .unwrap_or("RUNTIME_DEFAULT");
    match name {
        "SIGINT" => libc::SIGINT,
        "SIGQUIT" => libc::SIGQUIT,
        "SIGKILL" => libc::SIGKILL,
        "SIGHUP" => libc::SIGHUP,
        "SIGUSR1" => libc::SIGUSR1,
        "SIGUSR2" => libc::SIGUSR2,
        "SIGWINCH" => libc::SIGWINCH,
        "SIGSTOP" => libc::SIGSTOP,
        "SIGPWR" => libc::SIGPWR,
        _ => libc::SIGTERM,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_restore_changes_nothing_on_the_host() {
        use crate::checkpoint::archive::{Kind, Namespaces, PodbagDump};
        let tmp = tempfile::tempdir().unwrap();
        let volume = tmp.path().join("volume");
        std::fs::create_dir(&volume).unwrap();
        let label = |p: &Path| {
            let mut buf = [0u8; 256];
            rustix::fs::lgetxattr(p, c"security.selinux", &mut buf)
                .map(|n| buf[..n].to_vec())
                .ok()
        };
        let before = label(&volume);
        let mut spec = crate::spec::spec_fixture();
        spec.namespaces.user = Some("/run/podbag/cri/ns/p/user".into());
        spec.security.selinux_label = Some("system_u:system_r:container_t:s0:c1,c2".into());
        spec.security.mount_label = Some("system_u:object_r:container_file_t:s0:c1,c2".into());
        let mounts = [pb::Mount {
            container_path: "/data".into(),
            host_path: volume.display().to_string(),
            selinux_relabel: true,
            ..Default::default()
        }];
        let dump = PodbagDump {
            version: 1,
            tty: false,
            descriptors: Vec::new(),
            namespaces: Namespaces {
                net: Kind::Pod,
                ipc: Kind::Pod,
                uts: Kind::Pod,
            },
            mounts: Vec::new(),
            networks: Vec::new(),
        };
        // The restore's refusal comes first: no SELinux check, no relabel.
        let err = prepare_spec(&mut spec, &mounts, Some((&dump, tmp.path())), false).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Unsupported, "{err:?}");
        assert!(err.why.contains("hostUsers: false"), "{err:?}");
        assert_eq!(label(&volume), before);
        assert!(spec.restore.is_none());
    }

    #[test]
    fn a_ready_pod_that_holds_its_namespaces_no_more_is_lost() {
        let tmp = tempfile::tempdir().unwrap();
        let pod = |id: &str, net: &str, ready: bool| records::Sandbox {
            id: id.into(),
            ready,
            net: Some(net.into()),
            pid: Some(tmp.path().join(id).join("pid").display().to_string()),
            pid_holder: Some(4242),
            ..Default::default()
        };
        // A namespace's file, as a pod's bind mount is one.
        let ns = "/proc/self/ns/net";
        // Its folder and what it holds are there (the server alone started again): the
        // pod is as it was.
        std::fs::create_dir(tmp.path().join("held")).unwrap();
        let mut held = pod("held", ns, true);
        assert!(!lost(&mut held, tmp.path()));
        assert_eq!(held, pod("held", ns, true));
        // The folder is gone: not ready, and nothing to end at the old PID. The network's
        // name stays, for the plugins' DEL.
        let mut gone = pod("gone", ns, true);
        assert!(lost(&mut gone, tmp.path()));
        assert!(!gone.ready);
        assert_eq!((gone.pid_holder, gone.pid.as_deref()), (None, None));
        assert_eq!(gone.net.as_deref(), Some(ns));
        // The folder outlived the reboot, the mounts in it did not: plain files.
        let plain = tmp.path().join("unbound/net");
        std::fs::create_dir(tmp.path().join("unbound")).unwrap();
        std::fs::write(&plain, "").unwrap();
        let mut unbound = pod("unbound", plain.to_str().unwrap(), true);
        assert!(lost(&mut unbound, tmp.path()));
        assert!(!unbound.ready);
        // A stopped pod changes no more.
        let mut stopped = pod("stopped", ns, false);
        assert!(!lost(&mut stopped, tmp.path()));
        assert_eq!(stopped, pod("stopped", ns, false));
    }

    #[test]
    fn only_mounts_asking_for_it_are_relabelled() {
        let bidirectional = |relabel: bool| pb::Mount {
            container_path: "/data".into(),
            host_path: "/var/lib/kubelet/shared".into(),
            propagation: pb::MountPropagation::PropagationBidirectional as i32,
            selinux_relabel: relabel,
            ..Default::default()
        };
        let image = pb::Mount {
            container_path: "/img".into(),
            image: Some(pb::ImageSpec {
                image: "sha256:ab".into(),
                ..Default::default()
            }),
            selinux_relabel: true,
            ..Default::default()
        };
        // A Bidirectional host path keeps the host's labels unless the kubelet asks; an
        // image mount is never relabelled (its overlay gets a context= instead).
        assert_eq!(
            relabelled(&[bidirectional(false), image.clone()]).count(),
            0
        );
        assert_eq!(
            relabelled(&[bidirectional(true), image]).collect::<Vec<_>>(),
            ["/var/lib/kubelet/shared"]
        );
    }

    #[test]
    fn a_missing_host_path_becomes_a_folder() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let bind = |host: &Path, target: &str| pb::Mount {
            container_path: target.into(),
            host_path: host.display().to_string(),
            ..Default::default()
        };
        let (missing, file) = (tmp.path().join("not/there"), tmp.path().join("file"));
        let unused = tmp.path().join("unused");
        std::fs::write(&file, "kept").unwrap();
        let image = pb::Mount {
            container_path: "/img".into(),
            image: Some(pb::ImageSpec::default()),
            ..Default::default()
        };
        create_host_paths(&[
            bind(&missing, "/data"),
            bind(&file, "/file"),
            // A mount without a target is not mounted: nothing is made for it.
            bind(&unused, ""),
            image,
        ])
        .unwrap();
        let made = std::fs::metadata(&missing).unwrap();
        assert!(made.is_dir());
        assert_eq!(made.permissions().mode() & 0o7777, 0o755);
        // What is there stays as it is, a file too.
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "kept");
        assert!(!unused.exists());
        // A path below a file cannot be made: the kubelet gets the reason.
        let err = create_host_paths(&[bind(&file.join("below"), "/data")]).unwrap_err();
        assert!(err.what.contains("/file/below"), "{err:?}");
    }
}
