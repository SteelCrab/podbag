//! Own one local kind cluster and its kubeconfig.

use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::kubernetes::host_command;

#[derive(Clone, Copy, Default, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Provider {
    #[default]
    Docker,
    Podbag,
    PodbagVm,
}

#[derive(Debug, PartialEq, Eq)]
struct Engine {
    provider: Provider,
    id: String,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    name: String,
    version: Option<String>,
    nodes: u8,
    host: String,
    engine_id: String,
    #[serde(default)]
    provider: Provider,
    ready: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalCluster {
    pub context: String,
    pub version: Option<String>,
    pub nodes: u8,
    pub provider: Provider,
    pub ready: bool,
}

impl From<Record> for LocalCluster {
    fn from(record: Record) -> Self {
        Self {
            context: format!("kind-{}", record.name),
            version: record.version,
            nodes: record.nodes,
            provider: record.provider,
            ready: record.ready,
        }
    }
}

fn directory() -> Result<PathBuf, String> {
    crate::client::ui_dir()
        .map(|dir| dir.join("local-kubernetes"))
        .ok_or_else(|| "Could not find the Podbag configuration folder".into())
}

pub(super) fn kubeconfig() -> Option<PathBuf> {
    let dir = directory().ok()?;
    let config = dir.join("kubeconfig");
    (read(&dir).ok()??.ready && config.is_file()).then_some(config)
}

pub fn status() -> Result<Option<LocalCluster>, String> {
    Ok(read(&directory()?)?.map(LocalCluster::from))
}

pub fn create(version: Option<String>, nodes: u8) -> Result<LocalCluster, String> {
    let version = version.filter(|v| !v.is_empty());
    check_settings(version.as_deref(), nodes)?;
    let provider = if std::env::var("PODBAG_KUBERNETES_NATIVE").as_deref() == Ok("1") {
        Provider::Podbag
    } else {
        Provider::Docker
    };
    create_in(
        &directory()?,
        docker_host()?,
        version,
        nodes,
        provider,
        &run,
    )
}

/// Create using Podbag's own VM, with no dependence on the Docker CLI's context.
pub fn create_on_vm(version: Option<String>, nodes: u8) -> Result<LocalCluster, String> {
    let version = version.filter(|v| !v.is_empty());
    check_settings(version.as_deref(), nodes)?;
    let (_, endpoint) = managed_vm()?;
    create_in(
        &directory()?,
        endpoint.describe(),
        version,
        nodes,
        Provider::PodbagVm,
        &run,
    )
}

fn managed_vm() -> Result<(PathBuf, crate::client::Endpoint), String> {
    if !cfg!(target_os = "macos") {
        return Err("Local Kubernetes in the Podbag VM requires macOS".into());
    }
    let podbag = crate::client::podbag_program();
    let endpoint = crate::client::Endpoint::podbag_default(&podbag)?;
    Ok((podbag, endpoint))
}

fn start_managed_vm(host: &str) -> Result<(), String> {
    let (podbag, endpoint) = managed_vm()?;
    if host != endpoint.describe() {
        return Err("The local cluster belongs to a different Podbag VM".into());
    }
    endpoint.ensure_running(&podbag, true)
}

struct KindHost {
    socket: String,
    #[cfg(target_os = "macos")]
    _proxy: Option<crate::macos::kind::Socket>,
}

impl KindHost {
    fn open(host: &str, provider: Provider) -> Result<Self, String> {
        if provider == Provider::PodbagVm {
            #[cfg(target_os = "macos")]
            {
                let proxy = crate::macos::kind::Socket::open()?;
                return Ok(Self {
                    socket: proxy.host(),
                    _proxy: Some(proxy),
                });
            }
            #[cfg(not(target_os = "macos"))]
            return Err("Local Kubernetes in the Podbag VM requires macOS".into());
        }
        Ok(Self {
            socket: host.into(),
            #[cfg(target_os = "macos")]
            _proxy: None,
        })
    }
}

pub fn reset() -> Result<LocalCluster, String> {
    reset_in(&directory()?, None, &run)
}

pub fn remove() -> Result<(), String> {
    remove_in(&directory()?, None, &run)
}

/// Reset the owned cluster that Desktop showed when the user confirmed the operation.
pub fn reset_context(context: &str) -> Result<LocalCluster, String> {
    reset_in(&directory()?, Some(context), &run)
}

/// Remove the owned cluster that Desktop showed when the user confirmed the operation.
pub fn remove_context(context: &str) -> Result<(), String> {
    remove_in(&directory()?, Some(context), &run)
}

fn reset_in(
    dir: &Path,
    context: Option<&str>,
    run: &impl Fn(&mut Command) -> Result<String, String>,
) -> Result<LocalCluster, String> {
    let _lock = operation(dir)?;
    let mut record = owned(dir, context)?;
    check_engine(&record, run)?;
    let host = KindHost::open(&record.host, record.provider)?;
    record.ready = false;
    save(dir, &record)?;
    delete(dir, &record, &host, run)?;
    provision(dir, record, &host, run)
}

fn remove_in(
    dir: &Path,
    context: Option<&str>,
    run: &impl Fn(&mut Command) -> Result<String, String>,
) -> Result<(), String> {
    let _lock = operation(dir)?;
    let record = owned(dir, context)?;
    check_engine(&record, run)?;
    let host = KindHost::open(&record.host, record.provider)?;
    delete(dir, &record, &host, run)?;
    remove_file(&dir.join("kubeconfig"))?;
    remove_file(&dir.join("cluster.json"))
}

fn read(dir: &Path) -> Result<Option<Record>, String> {
    let raw = match fs::read(dir.join("cluster.json")) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let record: Record = serde_json::from_slice(&raw).map_err(|e| e.to_string())?;
    let valid_name = record.name.strip_prefix("podbag-").is_some_and(|id| {
        id.len() == 12
            && id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    });
    if !valid_name || !local_host(&record.host) {
        return Err("Invalid local cluster ownership record".into());
    }
    Ok(Some(record))
}

fn owned(dir: &Path, context: Option<&str>) -> Result<Record, String> {
    let record = read(dir)?.ok_or("Podbag has no local cluster to manage")?;
    if context.is_some_and(|context| context.strip_prefix("kind-") != Some(record.name.as_str())) {
        return Err("The local cluster changed since it was shown".into());
    }
    Ok(record)
}

fn operation(dir: &Path) -> Result<File, String> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|e| e.to_string())?;
    let lock = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(dir.join("operation.lock"))
        .map_err(|e| e.to_string())?;
    lock.lock()
        .map_err(|e| format!("Local cluster operation is unavailable: {e}"))?;
    Ok(lock)
}

fn save(dir: &Path, record: &Record) -> Result<(), String> {
    let mut file = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    serde_json::to_writer(file.as_file_mut(), record).map_err(|e| e.to_string())?;
    file.persist(dir.join("cluster.json"))
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn create_in(
    dir: &Path,
    host: String,
    version: Option<String>,
    nodes: u8,
    provider: Provider,
    run: &impl Fn(&mut Command) -> Result<String, String>,
) -> Result<LocalCluster, String> {
    let _lock = operation(dir)?;
    if read(dir)?.is_some() {
        return Err("Podbag already manages a local cluster".into());
    }
    if provider == Provider::PodbagVm {
        start_managed_vm(&host)?;
    }
    let engine = engine(&host, provider, run)?;
    let kind_host = KindHost::open(&host, engine.provider)?;
    let name_file = tempfile::Builder::new()
        .prefix("podbag-")
        .rand_bytes(12)
        .tempfile_in(dir)
        .map_err(|e| e.to_string())?;
    let name = name_file
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .to_ascii_lowercase();
    let record = Record {
        name,
        version,
        nodes,
        host,
        engine_id: engine.id,
        provider: engine.provider,
        ready: false,
    };

    let clusters = run(kind(&kind_host.socket)?.args(["get", "clusters"]))?;
    if clusters.lines().any(|line| line.trim() == record.name) {
        return Err("A cluster already has the generated name. Try again.".into());
    }
    // Claim the unique name before starting kind. A failed or interrupted creation
    // can then be reset or removed safely with the same private kubeconfig.
    save(dir, &record)?;
    provision(dir, record, &kind_host, run)
}

fn provision(
    dir: &Path,
    mut record: Record,
    host: &KindHost,
    run: &impl Fn(&mut Command) -> Result<String, String>,
) -> Result<LocalCluster, String> {
    use std::io::Write;
    let mut config = tempfile::NamedTempFile::new_in(dir).map_err(|e| e.to_string())?;
    config
        .write_all(node_config(record.nodes, record.provider).as_bytes())
        .map_err(|e| e.to_string())?;
    let mut command = kind(&host.socket)?;
    command.args(["create", "cluster", "--name", &record.name, "--wait", "5m"]);
    command.arg("--config").arg(config.path());
    command.arg("--kubeconfig").arg(dir.join("kubeconfig"));
    if let Some(version) = &record.version {
        command.args(["--image", &format!("kindest/node:{version}")]);
    }
    #[cfg(all(test, target_os = "macos"))]
    let capture = record.provider == Provider::PodbagVm
        && std::env::var_os("PODBAG_TEST_KIND_DIAGNOSTICS").is_some();
    #[cfg(all(test, target_os = "macos"))]
    if capture {
        command.arg("--retain");
    }
    let created = run(&mut command);
    #[cfg(all(test, target_os = "macos"))]
    if capture && created.is_err() {
        tests::report_failed_kind_cluster(&host.socket, &record.name, record.nodes);
    }
    created?;
    if !dir.join("kubeconfig").is_file() {
        return Err("kind returned without creating a kubeconfig".into());
    }
    record.ready = true;
    save(dir, &record)?;
    Ok(record.into())
}

fn check_engine(
    record: &Record,
    run: &impl Fn(&mut Command) -> Result<String, String>,
) -> Result<(), String> {
    if record.provider == Provider::PodbagVm {
        start_managed_vm(&record.host)?;
    }
    let current = engine(&record.host, record.provider, run)?;
    if current.id != record.engine_id || current.provider != record.provider {
        return Err("The local cluster belongs to a different Docker engine".into());
    }
    Ok(())
}

fn delete(
    dir: &Path,
    record: &Record,
    host: &KindHost,
    run: &impl Fn(&mut Command) -> Result<String, String>,
) -> Result<(), String> {
    run(kind(&host.socket)?
        .args(["delete", "cluster", "--name", &record.name, "--kubeconfig"])
        .arg(dir.join("kubeconfig")))?;
    Ok(())
}

fn remove_file(path: &Path) -> Result<(), String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

fn check_settings(version: Option<&str>, nodes: u8) -> Result<(), String> {
    if nodes == 0 {
        return Err("Choose at least one node".into());
    }
    if let Some(version) = version {
        let valid = version.strip_prefix("v1.").is_some_and(|parts| {
            let Some((minor, patch)) = parts.split_once('.') else {
                return false;
            };
            [minor, patch].iter().all(|part| {
                !part.is_empty() && part.len() <= 3 && part.bytes().all(|c| c.is_ascii_digit())
            })
        });
        if !valid {
            return Err("Use a Kubernetes version such as v1.35.0".into());
        }
    }
    Ok(())
}

fn node_config(nodes: u8, provider: Provider) -> String {
    let mut config = "kind: Cluster\napiVersion: kind.x-k8s.io/v1alpha4\nnetworking:\n  apiServerAddress: 127.0.0.1\nnodes:\n".to_owned();
    for index in 0..nodes {
        config.push_str(if index == 0 {
            "- role: control-plane\n"
        } else {
            "- role: worker\n"
        });
        if provider != Provider::Docker {
            config.push_str("  extraMounts:\n  - hostPath: /dev/kmsg\n    containerPath: /dev/kmsg\n    readOnly: true\n");
        }
    }
    if provider == Provider::Podbag {
        config.push_str("kubeadmConfigPatches:\n- |\n  kind: KubeletConfiguration\n  protectKernelDefaults: true\n");
    }
    if provider == Provider::PodbagVm {
        // Nested VM startup can exceed kubeadm's health check and API call budgets.
        // Kind skips the versioned patch when it generates an older kubeadm config.
        config.push_str(concat!(
            "kubeadmConfigPatches:\n- |\n",
            "  apiVersion: kubeadm.k8s.io/v1beta4\n",
            "  kind: InitConfiguration\n",
            "  timeouts:\n",
            "    controlPlaneComponentHealthCheck: 8m0s\n",
            "    kubernetesAPICall: 4m0s\n",
        ));
    }
    config
}

fn docker_host() -> Result<String, String> {
    if std::env::var_os("DOCKER_CONTEXT").is_none_or(|s| s.is_empty())
        && let Ok(host) = std::env::var("DOCKER_HOST")
        && !host.is_empty()
    {
        return Ok(host);
    }
    Ok(run(host_command("docker")?.args([
        "context",
        "inspect",
        "--format",
        "{{ (index .Endpoints \"docker\").Host }}",
    ]))?
    .trim()
    .into())
}

fn local_host(host: &str) -> bool {
    host.strip_prefix("unix://")
        .is_some_and(|path| Path::new(path).is_absolute())
        || host
            .strip_prefix("npipe:////./pipe/")
            .is_some_and(|name| !name.is_empty())
}

fn engine(
    host: &str,
    requested: Provider,
    run: &impl Fn(&mut Command) -> Result<String, String>,
) -> Result<Engine, String> {
    if !local_host(host) {
        return Err("Select a local Docker engine before creating a cluster".into());
    }
    let output = run(docker_command("docker", host)?.args([
        "info", "--format", r#"{"os":{{json .OSType}},"id":{{json .ID}},"name":{{json .Name}},"root":{{json .DockerRootDir}},"cgroup":{{json .CgroupVersion}},"security":{{json .SecurityOptions}}}"#,
    ]))?;
    let info: serde_json::Value = serde_json::from_str(&output)
        .map_err(|e| format!("Could not read the local engine information: {e}"))?;
    let id = info["id"].as_str().filter(|s| !s.is_empty());
    if info["os"] != "linux" || id.is_none() {
        return Err("kind needs a local engine running Linux containers".into());
    }
    let id = id.unwrap_or_default();
    if id != "podbag" {
        if requested == Provider::PodbagVm {
            return Err("The selected VM socket does not belong to Podbag".into());
        }
        return Ok(Engine {
            provider: Provider::Docker,
            id: id.into(),
        });
    }
    match requested {
        Provider::Podbag if cfg!(target_os = "linux") => {}
        Provider::PodbagVm if cfg!(target_os = "macos") => {}
        _ if cfg!(target_os = "linux") => {
            return Err("Select a separate Docker engine or set PODBAG_KUBERNETES_NATIVE=1 for rootful Linux Podbag".into());
        }
        _ if cfg!(target_os = "macos") => {
            return Err("Select the Podbag VM or a separate local Docker engine".into());
        }
        _ => return Err("Select a separate local Docker engine".into()),
    }
    let security = info["security"].as_array();
    if info["cgroup"] != "2"
        || security.is_none_or(|options| options.iter().any(|v| v == "name=rootless"))
    {
        return Err("Local Kubernetes needs a rootful Podbag engine with cgroup v2".into());
    }
    let root = info["root"]
        .as_str()
        .filter(|s| Path::new(s).is_absolute())
        .ok_or("Podbag did not report its local data directory")?;
    let name = info["name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("Podbag did not report its host name")?;
    Ok(Engine {
        provider: requested,
        id: serde_json::json!(["podbag", name, root]).to_string(),
    })
}

fn docker_command(program: &str, host: &str) -> Result<Command, String> {
    let mut command = host_command(program)?;
    command.env("DOCKER_HOST", host);
    for var in [
        "DOCKER_CONTEXT",
        "DOCKER_TLS",
        "DOCKER_TLS_VERIFY",
        "DOCKER_CERT_PATH",
        "DOCKER_API_VERSION",
    ] {
        command.env_remove(var);
    }
    Ok(command)
}

fn kind(host: &str) -> Result<Command, String> {
    let mut command = docker_command("kind", host)?;
    command.env("KIND_EXPERIMENTAL_PROVIDER", "docker");
    command.env_remove("KIND_EXPERIMENTAL_DOCKER_NETWORK");
    Ok(command)
}

fn run(command: &mut Command) -> Result<String, String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let output = command.output().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            format!("Install {program} on the desktop host and try again")
        } else {
            format!("{program}: {e}")
        }
    })?;
    if !output.status.success() {
        let error = String::from_utf8_lossy(&output.stderr);
        return Err(format!("{program} ({}): {}", output.status, error.trim()));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    const TEST_HOST: &str = if cfg!(windows) {
        "npipe:////./pipe/podbag-kind-test"
    } else {
        "unix:///test/docker.sock"
    };

    #[test]
    fn creates_resets_and_removes_only_the_owned_cluster() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("managed");
        let external = root.path().join("external-config");
        fs::write(&external, "external kubeconfig").unwrap();
        let calls = RefCell::new(Vec::new());
        let engine = Cell::new("engine-one");
        let run = |command: &mut Command| {
            let program = command.get_program().to_str().unwrap();
            let env = command
                .get_envs()
                .collect::<std::collections::BTreeMap<_, _>>();
            assert_eq!(env[std::ffi::OsStr::new("DOCKER_HOST")].unwrap(), TEST_HOST);
            assert_eq!(env[std::ffi::OsStr::new("DOCKER_CONTEXT")], None);
            let args = command
                .get_args()
                .map(|s| s.to_str().unwrap())
                .collect::<Vec<_>>();
            calls.borrow_mut().push(format!("{program} {}", args[0]));
            if program == "docker" {
                assert_eq!(args[0], "info");
                return Ok(serde_json::json!({"os":"linux", "id":engine.get()}).to_string());
            }
            assert_eq!(
                env[std::ffi::OsStr::new("KIND_EXPERIMENTAL_PROVIDER")].unwrap(),
                "docker"
            );
            if args[0] == "get" {
                assert_eq!(args, ["get", "clusters"]);
                return Ok("unowned\n".into());
            }
            let record = owned(&dir, None).unwrap();
            assert_eq!(args[1..4], ["cluster", "--name", &record.name]);
            let kubeconfig = args[args.iter().position(|&a| a == "--kubeconfig").unwrap() + 1];
            assert_eq!(Path::new(kubeconfig), dir.join("kubeconfig"));
            match args[0] {
                "create" => {
                    assert!(
                        args.windows(2)
                            .any(|pair| pair == ["--image", "kindest/node:v1.35.8"])
                    );
                    let config = args[args.iter().position(|&a| a == "--config").unwrap() + 1];
                    let config = fs::read_to_string(config).unwrap();
                    assert!(config.contains("apiServerAddress: 127.0.0.1"));
                    assert_eq!(config.matches("role: control-plane").count(), 1);
                    assert_eq!(config.matches("role: worker").count(), 2);
                    fs::write(kubeconfig, "local kubeconfig").unwrap();
                }
                "delete" => fs::remove_file(kubeconfig).unwrap(),
                other => panic!("unexpected kind operation {other}"),
            }
            Ok(String::new())
        };
        assert!(remove_in(&dir, None, &run).is_err());
        assert!(calls.borrow().is_empty());
        let created = create_in(
            &dir,
            TEST_HOST.into(),
            Some("v1.35.8".into()),
            3,
            Provider::Docker,
            &run,
        )
        .unwrap();
        assert!(created.ready);
        let stale = Some("kind-podbag-othercluster");
        let err = reset_in(&dir, stale, &run).unwrap_err();
        assert!(err.contains("changed since it was shown"), "{err}");
        let err = remove_in(&dir, stale, &run).unwrap_err();
        assert!(err.contains("changed since it was shown"), "{err}");
        engine.set("engine-two");
        let err = reset_in(&dir, None, &run).unwrap_err();
        assert!(err.contains("different Docker engine"), "{err}");
        assert!(dir.join("kubeconfig").exists());
        engine.set("engine-one");
        let reset = reset_in(&dir, Some(&created.context), &run).unwrap();
        assert_eq!(reset.context, created.context);
        assert!(reset.ready);
        remove_in(&dir, Some(&created.context), &run).unwrap();
        assert!(read(&dir).unwrap().is_none());
        assert!(!dir.join("kubeconfig").exists());
        assert_eq!(fs::read_to_string(external).unwrap(), "external kubeconfig");
        assert_eq!(
            calls.into_inner(),
            [
                "docker info",
                "kind get",
                "kind create",
                "docker info",
                "docker info",
                "kind delete",
                "kind create",
                "docker info",
                "kind delete"
            ]
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(dir.metadata().unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn interrupted_creation_keeps_a_recoverable_ownership_record() {
        let dir = tempfile::tempdir().unwrap();
        let run = |command: &mut Command| match command.get_args().next().unwrap().to_str().unwrap()
        {
            "info" => Ok(serde_json::json!({"os":"linux", "id":"engine-one"}).to_string()),
            "get" => Ok("".into()),
            "create" => Err("kind exited".into()),
            other => panic!("unexpected operation {other}"),
        };
        assert_eq!(
            create_in(
                dir.path(),
                TEST_HOST.into(),
                None,
                1,
                Provider::Docker,
                &run
            )
            .err()
            .as_deref(),
            Some("kind exited")
        );
        let record = owned(dir.path(), None).unwrap();
        assert!(!record.ready);
        assert_eq!(record.engine_id, "engine-one");
    }

    #[test]
    fn rejects_remote_endpoints_and_invalid_settings() {
        assert!(!local_host("ssh://example.com"));
        assert!(!local_host("tcp://127.0.0.1:2375"));
        assert!(!local_host("unix://relative.sock"));
        for version in ["v1", "1.1.1", "v2.1.1", "v1.35.8:other", "v1.35.8\n"] {
            assert!(check_settings(Some(version), 1).is_err(), "{version}");
        }
        assert!(check_settings(None, 0).is_err());
        assert!(check_settings(Some("v1.35.8"), 5).is_ok());
    }

    #[test]
    fn native_kind_requires_explicit_rootful_linux_and_mounts_kmsg_read_only() {
        let info = serde_json::json!({
            "os":"linux", "id":"podbag", "name":"test-guest", "root":"/srv/podbag",
            "cgroup":"2", "security":["name=cgroupns"],
        });
        let query = |_: &mut Command| Ok(info.to_string());
        assert!(engine(TEST_HOST, Provider::Docker, &query).is_err());
        let mut rootless = info.clone();
        rootless["security"] = serde_json::json!(["name=rootless"]);
        assert!(engine(TEST_HOST, Provider::Podbag, &|_| Ok(rootless.to_string())).is_err());
        let mut old_cgroup = info.clone();
        old_cgroup["cgroup"] = "1".into();
        assert!(engine(TEST_HOST, Provider::Podbag, &|_| Ok(old_cgroup.to_string())).is_err());
        if cfg!(target_os = "linux") {
            let native = engine(TEST_HOST, Provider::Podbag, &query).unwrap();
            assert_eq!(native.provider, Provider::Podbag);
            assert_eq!(native.id, r#"["podbag","test-guest","/srv/podbag"]"#);
        }
        let native = node_config(2, Provider::Podbag);
        assert_eq!(native.matches("hostPath: /dev/kmsg").count(), 2);
        assert_eq!(native.matches("readOnly: true").count(), 2);
        assert!(native.contains("protectKernelDefaults: true"));
        assert!(!node_config(2, Provider::Docker).contains("/dev/kmsg"));
        let vm = node_config(1, Provider::PodbagVm);
        assert_eq!(vm.matches("hostPath: /dev/kmsg").count(), 1);
        assert!(!vm.contains("protectKernelDefaults"));
        if !cfg!(target_os = "macos") {
            let failure = create_on_vm(None, 1).unwrap_err();
            assert!(failure.contains("requires macOS"));
        }
    }

    #[test]
    fn only_managed_kind_uses_the_v1beta4_bootstrap_timeouts() {
        let config = node_config(2, Provider::PodbagVm);
        assert!(config.contains(concat!(
            "apiVersion: kubeadm.k8s.io/v1beta4\n  kind: InitConfiguration\n  timeouts:\n",
            "    controlPlaneComponentHealthCheck: 8m0s\n    kubernetesAPICall: 4m0s\n",
        )));
        for provider in [Provider::Podbag, Provider::Docker] {
            let config = node_config(2, provider);
            assert!(!config.contains("controlPlaneComponentHealthCheck"));
            assert!(!config.contains("kubernetesAPICall"));
        }
    }

    #[test]
    fn kind_creates_and_resets_a_real_cluster() {
        let Ok(version) = std::env::var("PODBAG_TEST_KIND_VERSION") else {
            return;
        };
        check_settings(Some(&version), 2).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let result = (|| -> Result<(), String> {
            let cluster = create_in(
                dir.path(),
                docker_host()?,
                Some(version),
                2,
                Provider::Docker,
                &run,
            )?;
            let config = dir.path().join("kubeconfig");
            let nodes = || -> Result<usize, String> {
                let output = run(host_command("kubectl")?
                    .arg("--kubeconfig")
                    .arg(&config)
                    .args(["get", "nodes", "-o", "name"]))?;
                Ok(output.lines().count())
            };
            if nodes()? != 2 {
                return Err("kind did not create both nodes".into());
            }
            if reset_in(dir.path(), None, &run)?.context != cluster.context || nodes()? != 2 {
                return Err("kind did not recreate the same cluster and nodes".into());
            }
            Ok(())
        })();
        let cleanup = read(dir.path())
            .unwrap()
            .map(|_| remove_in(dir.path(), None, &run));
        result.unwrap();
        if let Some(cleanup) = cleanup {
            cleanup.unwrap();
        }
        assert!(read(dir.path()).unwrap().is_none());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn kind_failure_diagnostics_keep_stderr_and_omit_credentials() {
        let output = Command::new("/bin/sh")
            .args(["-c", "printf '%s\n' 'stdout' 'abcdef.0123456789abcdef' '-----BEGIN PRIVATE KEY-----' 'private data' '-----END PRIVATE KEY-----'; printf '%s\n' 'stderr' 'Authorization: Bearer supplied' >&2"])
            .output()
            .unwrap();
        assert_eq!(
            kind_diagnostic_output(&output),
            "stdout\n[credential omitted]\n[credential omitted]\nstderr\n[credential omitted]\n"
        );
    }

    #[cfg(target_os = "macos")]
    fn kind_diagnostic_text(bytes: &[u8]) -> String {
        let mut text = String::new();
        let mut pem = false;
        for line in String::from_utf8_lossy(bytes).lines() {
            if line.contains("-----BEGIN ") {
                pem = true;
                text.push_str("[credential omitted]\n");
            }
            if pem {
                pem = !line.contains("-----END ");
                continue;
            }
            let lower = line.to_ascii_lowercase().replace('"', "");
            let bootstrap_token = line
                .split(|c: char| !c.is_ascii_alphanumeric() && c != '.')
                .any(|word| {
                    word.trim_matches('.')
                        .split_once('.')
                        .is_some_and(|(id, secret)| {
                            id.len() == 6
                                && secret.len() == 16
                                && id
                                    .bytes()
                                    .chain(secret.bytes())
                                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                        })
                });
            if bootstrap_token
                || [
                    "authorization:",
                    "authorization=",
                    "bearer ",
                    "client-key-data:",
                    "client-key-data=",
                    "token:",
                    "token=",
                ]
                .iter()
                .any(|field| lower.contains(field))
            {
                text.push_str("[credential omitted]\n");
            } else {
                text.push_str(line);
                text.push('\n');
            }
        }
        text
    }

    #[cfg(target_os = "macos")]
    fn kind_diagnostic_output(output: &std::process::Output) -> String {
        [
            kind_diagnostic_text(&output.stdout),
            kind_diagnostic_text(&output.stderr),
        ]
        .concat()
    }

    #[cfg(target_os = "macos")]
    pub(super) fn report_failed_kind_cluster(host: &str, name: &str, nodes: u8) {
        let control = format!("{name}-control-plane");
        let command = |node: &str, args: &[&str]| -> Result<Command, String> {
            let mut cmd = docker_command("docker", host)?;
            cmd.args(["exec", "--privileged", node]).args(args);
            Ok(cmd)
        };
        let report = |node: &str, args: &[&str]| {
            eprintln!("== {} on {node}", args.join(" "));
            match command(node, args).and_then(|mut cmd| cmd.output().map_err(|e| e.to_string())) {
                Ok(output) => {
                    eprintln!("{}", kind_diagnostic_output(&output).trim_end());
                    if !output.status.success() {
                        eprintln!("diagnostic command failed ({})", output.status);
                    }
                }
                Err(error) => eprintln!("{}", kind_diagnostic_text(error.as_bytes()).trim_end()),
            }
        };

        report(
            &control,
            &[
                "journalctl",
                "--no-pager",
                "--lines=100",
                "--unit=kubelet",
                "--unit=containerd",
            ],
        );
        if nodes > 1 {
            report(
                &format!("{name}-worker"),
                &["journalctl", "--no-pager", "--lines=80", "--unit=kubelet"],
            );
        }
        report(&control, &["crictl", "ps", "--all"]);
        report(
            &control,
            &[
                "kubectl",
                "--kubeconfig=/etc/kubernetes/admin.conf",
                "--request-timeout=3s",
                "get",
                "csr",
                "--no-headers",
                "--output=custom-columns=APPROVAL:.status.conditions[*].type,REASON:.status.conditions[*].reason",
            ],
        );
        report(
            &control,
            &[
                "cat",
                "/proc/pressure/cpu",
                "/proc/pressure/memory",
                "/proc/pressure/io",
            ],
        );
        report(
            &control,
            &["df", "-h", "/var/lib/containerd", "/var/lib/kubelet"],
        );
        for component in [
            "kube-controller-manager",
            "kube-scheduler",
            "etcd",
            "kube-apiserver",
        ] {
            let ids = command(
                &control,
                &["crictl", "ps", "--all", "--name", component, "--quiet"],
            )
            .and_then(|mut cmd| run(&mut cmd));
            match ids {
                Ok(ids) => {
                    for id in ids.lines().take(2) {
                        eprintln!("== {component}");
                        report(&control, &["crictl", "logs", "--tail=60", id]);
                    }
                }
                Err(error) => eprintln!(
                    "{component} logs: {}",
                    kind_diagnostic_text(error.as_bytes()).trim_end()
                ),
            }
        }
    }

    fn wait_for_kind_ready(
        count: u8,
        timeout: std::time::Duration,
        kubectl: impl Fn(&[&str]) -> Result<String, String>,
    ) -> Result<(), String> {
        use std::time::{Duration, Instant};

        let deadline = Instant::now() + timeout;
        let get = |path: &str, window: Duration, clipped: &mut bool| {
            let remaining = deadline.saturating_duration_since(Instant::now());
            let request_timeout = remaining.min(window).as_millis();
            if request_timeout == 0 {
                return Ok(None);
            }
            kubectl(&[
                "get",
                &format!("--raw={path}"),
                &format!("--request-timeout={request_timeout}ms"),
            ])
            .map(Some)
            .map_err(|error| {
                *clipped = remaining < window;
                format!("{path}: {error}")
            })
        };
        let check = |window, clipped: &mut bool| {
            let Some(response) = get("/api/v1/nodes", window, clipped)? else {
                return Ok(None);
            };
            let value: serde_json::Value = serde_json::from_str(&response)
                .map_err(|error| format!("invalid Kubernetes node list: {error}"))?;
            let nodes = value["items"]
                .as_array()
                .ok_or("the Kubernetes node list is missing items")?;
            if nodes.len() != usize::from(count) {
                return Err(format!(
                    "found {} Kubernetes nodes, expected {count}",
                    nodes.len()
                ));
            }
            let mut ready = Vec::with_capacity(nodes.len());
            for node in nodes {
                let name = node["metadata"]["name"]
                    .as_str()
                    .ok_or("a Kubernetes node is missing its name")?;
                if !node["status"]["conditions"]
                    .as_array()
                    .is_some_and(|conditions| {
                        conditions.iter().any(|condition| {
                            condition["type"] == "Ready" && condition["status"] == "True"
                        })
                    })
                {
                    return Err(format!("Kubernetes node {name} is not Ready"));
                }
                ready.push(name);
            }
            let Some(response) = get("/readyz", window, clipped)? else {
                return Ok(None);
            };
            if response.trim() != "ok" {
                return Err(format!("/readyz returned {response:?}"));
            }
            Ok(Some(ready.join(", ")))
        };

        let mut last = None;
        let mut last_short = None;
        let mut window = Duration::from_secs(3);
        let mut interval = Duration::from_millis(250);
        while Instant::now() < deadline {
            let mut clipped = false;
            match check(window, &mut clipped) {
                Ok(Some(nodes)) if Instant::now() < deadline => {
                    println!("Kubernetes API and all {count} nodes Ready: {nodes}");
                    return Ok(());
                }
                Ok(_) => break,
                // A shortened final retry can time out even when earlier probes responded.
                Err(error) if clipped && last.is_some() => last_short = Some(error),
                Err(error) => {
                    last = Some(error);
                    last_short = None;
                }
            }
            std::thread::sleep(interval.min(deadline.saturating_duration_since(Instant::now())));
            window = (window * 2).min(Duration::from_secs(10));
            interval = (interval * 2).min(Duration::from_secs(3));
        }
        let last = last
            .as_deref()
            .unwrap_or("no probe completed before the deadline");
        let shortened = last_short
            .filter(|error| error != last)
            .map_or_else(String::new, |error| format!("; shortened request: {error}"));
        Err(format!(
            "Kubernetes readiness timed out after {timeout:?}: {last}{shortened}"
        ))
    }

    fn kind_nodes(ready: &[bool]) -> String {
        let items: Vec<_> = ready
            .iter()
            .enumerate()
            .map(|(index, ready)| {
                serde_json::json!({
                    "metadata": {"name": format!("node-{index}")},
                    "status": {"conditions": [
                        {"type": "Ready", "status": if *ready { "True" } else { "False" }}
                    ]}
                })
            })
            .collect();
        serde_json::json!({ "items": items }).to_string()
    }

    #[test]
    fn kind_readiness_waits_for_both_nodes_and_recovers_after_api_failure() {
        let nodes = Cell::new(0);
        let api = Cell::new(0);
        wait_for_kind_ready(2, std::time::Duration::from_secs(5), |args| {
            assert_eq!(args[0], "get");
            let request_timeout: u64 = args[2]
                .strip_prefix("--request-timeout=")
                .unwrap()
                .strip_suffix("ms")
                .unwrap()
                .parse()
                .unwrap();
            assert!((1..=10_000).contains(&request_timeout));
            match args[1] {
                "--raw=/api/v1/nodes" => {
                    let attempt = nodes.replace(nodes.get() + 1);
                    Ok(kind_nodes(match attempt {
                        0 => &[true],
                        1 => &[true, false],
                        _ => &[true, true],
                    }))
                }
                "--raw=/readyz" if api.replace(api.get() + 1) == 0 => {
                    Err("kubectl: HTTP 500: etcd failed".into())
                }
                "--raw=/readyz" => Ok("ok\n".into()),
                _ => panic!("unexpected kubectl request: {args:?}"),
            }
        })
        .unwrap();
        assert_eq!((nodes.get(), api.get()), (4, 2));
    }

    #[test]
    fn kind_readiness_retries_a_slow_api_with_a_larger_request_window() {
        let next = Cell::new(0);
        wait_for_kind_ready(2, std::time::Duration::from_secs(20), |args| {
            let call = next.replace(next.get() + 1);
            match (call, args[1], args[2]) {
                (0, "--raw=/api/v1/nodes", "--request-timeout=3000ms")
                | (1, "--raw=/api/v1/nodes", "--request-timeout=6000ms") => {
                    Err("waiting for response headers".into())
                }
                (2, "--raw=/api/v1/nodes", "--request-timeout=10000ms") => {
                    Ok(kind_nodes(&[true, true]))
                }
                (3, "--raw=/readyz", "--request-timeout=10000ms") => Ok("ok\n".into()),
                _ => panic!("unexpected kubectl request: {args:?}"),
            }
        })
        .unwrap();
        assert_eq!(next.get(), 4);
    }

    #[test]
    fn kind_readiness_times_out_and_keeps_the_api_error() {
        let error = wait_for_kind_ready(2, std::time::Duration::from_millis(80), |args| match args
            [1]
        {
            "--raw=/api/v1/nodes" => Ok(kind_nodes(&[true, true])),
            "--raw=/readyz" => Err("kubectl: HTTP 500: etcd failed".into()),
            _ => panic!("unexpected kubectl request: {args:?}"),
        })
        .unwrap_err();
        assert!(error.contains("readiness timed out"), "{error}");
        assert!(
            error.contains("/readyz: kubectl: HTTP 500: etcd failed"),
            "{error}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "boots an isolated Podbag VM and needs kind, kubectl, and the Docker CLI"]
    fn macos_desktop_manages_kind_in_its_private_vm() {
        let home =
            PathBuf::from(std::env::var_os("PODBAG_MAC_HOME").expect("use a private VM home"));
        let standard_home = PathBuf::from(std::env::var_os("HOME").unwrap()).join(".podbag");
        assert_ne!(
            home.canonicalize().unwrap(),
            standard_home.canonicalize().unwrap_or(standard_home)
        );
        assert!(std::env::var_os("PODBAG_UI_DIR").is_some_and(|value| !value.is_empty()));
        let external = PathBuf::from(
            std::env::var_os("KUBECONFIG").expect("use a private external kubeconfig"),
        );
        let original = fs::read(&external).unwrap();
        assert!(status().unwrap().is_none());
        let check = |context: &str| -> Result<(), String> {
            let config = kubeconfig().ok_or("the cluster did not create a private kubeconfig")?;
            let kubectl = |args: &[&str]| {
                run(host_command("kubectl")?
                    .arg("--kubeconfig")
                    .arg(&config)
                    .args(args))
            };
            // On hosted Intel runners, the nested guest's API and worker network can
            // still be initializing three minutes after Kind creates the nodes.
            let seconds = if cfg!(target_arch = "x86_64") {
                360
            } else {
                60
            };
            wait_for_kind_ready(2, std::time::Duration::from_secs(seconds), kubectl)?;
            if !super::super::kubernetes::kube_contexts()?
                .iter()
                .any(|name| name == context)
            {
                return Err("Desktop could not discover the managed context".into());
            }
            Ok(())
        };
        let verify = |context: &str| {
            let result = check(context);
            if result.is_err() && std::env::var_os("PODBAG_TEST_KIND_DIAGNOSTICS").is_some() {
                let report = || -> Result<(), String> {
                    let record = owned(&directory()?, Some(context))?;
                    let socket = KindHost::open(&record.host, record.provider)?;
                    report_failed_kind_cluster(&socket.socket, &record.name, record.nodes);
                    Ok(())
                };
                if let Err(error) = report() {
                    eprintln!(
                        "Kind diagnostics unavailable: {}",
                        kind_diagnostic_text(error.as_bytes()).trim_end()
                    );
                }
            }
            result
        };
        let result = (|| -> Result<(), String> {
            let created = create_on_vm(Some("v1.36.4".into()), 2)?;
            assert_eq!(created.provider, Provider::PodbagVm);
            let record = owned(&directory()?, Some(&created.context))?;
            let node = format!("{}-control-plane", record.name);
            let socket = KindHost::open(&record.host, record.provider)?;
            let kubeadm = run(docker_command("docker", &socket.socket)?.args([
                "exec",
                &node,
                "cat",
                "/kind/kubeadm.conf",
            ]))?;
            for setting in [
                "controlPlaneComponentHealthCheck: 8m0s",
                "kubernetesAPICall: 4m0s",
            ] {
                if !kubeadm.lines().any(|line| line.trim() == setting) {
                    return Err(format!("Kind skipped kubeadm setting `{setting}`"));
                }
                println!("Kind applied {setting}");
            }
            verify(&created.context)?;
            println!("Desktop created the two-node cluster in its own VM.");
            let reset = reset()?;
            assert_eq!(reset.context, created.context);
            verify(&reset.context)?;
            println!("Desktop reset the same cluster.");
            Ok(())
        })();
        let cleanup =
            status().and_then(|cluster| if cluster.is_some() { remove() } else { Ok(()) });
        if let Err(error) = &cleanup {
            eprintln!(
                "Could not remove the private Kind cluster: {}",
                kind_diagnostic_text(error.as_bytes()).trim_end()
            );
        }
        result.unwrap();
        cleanup.unwrap();
        assert!(status().unwrap().is_none());
        assert!(!directory().unwrap().join("kubeconfig").exists());
        assert_eq!(fs::read(external).unwrap(), original);
        println!("Desktop removed the cluster and preserved the external kubeconfig.");
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "requires a prepared rootful Podbag engine, kind, and a private PODBAG_UI_DIR"]
    fn linux_desktop_manages_a_real_native_kind_cluster() {
        assert!(std::env::var_os("PODBAG_UI_DIR").is_some_and(|v| !v.is_empty()));
        assert_eq!(
            std::env::var("PODBAG_KUBERNETES_NATIVE").as_deref(),
            Ok("1")
        );
        assert_eq!(
            engine(&docker_host().unwrap(), Provider::Podbag, &run)
                .unwrap()
                .provider,
            Provider::Podbag
        );
        assert!(status().unwrap().is_none());
        let version =
            std::env::var("PODBAG_TEST_KIND_VERSION").unwrap_or_else(|_| "v1.35.8".into());
        let count = std::env::var("PODBAG_TEST_KIND_NODES")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(2);
        let result = (|| -> Result<(), String> {
            let created = create(Some(version), count)?;
            let config = kubeconfig().ok_or("the cluster did not create a private kubeconfig")?;
            let kubectl = |args: &[&str]| -> Result<String, String> {
                run(host_command("kubectl")?
                    .arg("--kubeconfig")
                    .arg(&config)
                    .args(args))
            };
            let verify = || wait_for_kind_ready(count, std::time::Duration::from_secs(60), kubectl);
            verify()?;
            println!("Desktop created a cluster on the native Podbag socket.");
            if reset()?.context != created.context {
                return Err("reset changed the owned cluster context".into());
            }
            verify()?;
            println!("Desktop reset the same cluster and its nodes.");
            Ok(())
        })();
        let cleanup = status().unwrap().map(|_| remove());
        result.unwrap();
        if let Some(cleanup) = cleanup {
            cleanup.unwrap();
        }
        assert!(status().unwrap().is_none());
        assert!(!directory().unwrap().join("kubeconfig").exists());
        println!("Desktop removed its cluster and private kubeconfig.");
    }
}
