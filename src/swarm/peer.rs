//! Client for the SwarmKit node associated with this Podbag store.
use super::{plan, remote};
use crate::client::{ApiError, Client, Endpoint, encode, podbag_program};
use crate::paths::Dirs;
use crate::{Error, ErrorKind, Result};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

pub fn enrolled(dirs: &Dirs) -> bool {
    dirs.data.join("swarmkit/node.json").is_file()
}

pub fn error(e: ApiError) -> Error {
    let kind = match e.status {
        400 => ErrorKind::InvalidInput,
        404 => ErrorKind::NotFound,
        409 => ErrorKind::Conflict,
        _ => ErrorKind::Runtime,
    };
    Error::new(
        kind,
        "Swarm request failed",
        e.message,
        "check the node state and command options",
    )
}

#[cfg(embedded_swarmkit)]
fn companion(dirs: &Dirs) -> std::io::Result<PathBuf> {
    use std::io::Write;
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    let dir = dirs.runtime.join("swarmkit");
    std::fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&dir)?;
    let path = dir.join(concat!("podbag-swarmkit-", env!("PODBAG_SWARMKIT_ID")));
    if !path.is_file() {
        let mut file = tempfile::NamedTempFile::new_in(&dir)?;
        file.write_all(include_bytes!(env!("PODBAG_SWARMKIT_EMBED")))?;
        file.as_file()
            .set_permissions(std::fs::Permissions::from_mode(0o700))?;
        file.persist(&path)?;
    }
    Ok(path)
}

#[cfg(not(embedded_swarmkit))]
fn companion(_: &Dirs) -> std::io::Result<PathBuf> {
    Ok(std::env::var_os("PODBAG_SWARMKIT_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| podbag_program().with_file_name("podbag-swarmkit")))
}

fn invoke(dirs: &Dirs) -> Result<Command> {
    let binary = companion(dirs)
        .map_err(|e| Error::io("cannot prepare SwarmKit", &e, "check the runtime directory"))?;
    let mut cmd = Command::new(binary);
    cmd.env_remove("PODBAG_LEGACY_SWARM_SOCKET")
        .env_remove("DOCKER_CONTEXT");
    cmd.arg(&dirs.data).arg(&dirs.runtime).arg(podbag_program());
    Ok(cmd)
}

pub fn command(dirs: &Dirs, name: &str, args: &[String], legacy: bool) -> Result<()> {
    let mut cmd = invoke(dirs)?;
    if name == "service"
        && let Some(auth) = crate::image::auth::front_end_logins()
    {
        cmd.env("PODBAG_SWARM_CLI_AUTH", auth);
    }
    if legacy {
        let endpoint = Endpoint::Socket {
            path: crate::api::default_socket(dirs),
            own: true,
        };
        endpoint
            .ensure_running(&podbag_program(), false)
            .map_err(|why| {
                Error::new(
                    ErrorKind::Runtime,
                    "cannot start Podbag API",
                    why,
                    "check the API socket",
                )
            })?;
        cmd.env(
            "PODBAG_LEGACY_SWARM_SOCKET",
            crate::api::default_socket(dirs),
        );
    }
    run(cmd.arg(name).args(args))
}

fn run(cmd: &mut Command) -> Result<()> {
    let status = cmd.status().map_err(|e| Error::io("cannot start Podbag SwarmKit", &e,
        "install the bundled Linux release or build the companion as described in docs/usage.md"))?;
    if status.success() {
        return Ok(());
    }
    Err(Error::new(
        ErrorKind::Runtime,
        "Swarm command failed",
        status.to_string(),
        "see the command output above",
    ))
}

pub fn client(dirs: &Dirs) -> Result<Client> {
    let ep = Endpoint::Socket {
        path: dirs.runtime.join("swarmkit/api.sock"),
        own: false,
    };
    if !ep.listening() {
        run(invoke(dirs)?.arg("ensure"))?;
    }
    Ok(Client::new(ep))
}

#[cfg(target_os = "linux")]
pub(crate) fn standalone_network(dirs: &Dirs, network: &str) -> Result<bool> {
    if !enrolled(dirs) {
        return Ok(false);
    }
    match crate::network::get_in(dirs, network) {
        Ok(_) => Ok(false),
        Err(e) if e.kind == ErrorKind::NotFound => Ok(true),
        Err(e) => Err(e),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn attach(
    dirs: &Dirs,
    id: &str,
    name: &str,
    network: &str,
    aliases: &[String],
    addresses: crate::network::FixedAddresses,
    existing: bool,
) -> Result<PathBuf> {
    let addresses: Vec<String> = addresses
        .ipv4
        .iter()
        .map(ToString::to_string)
        .chain(addresses.ipv6.iter().map(ToString::to_string))
        .collect();
    let record = client(dirs)?.call("POST",&format!("/podbag/attachments/{id}"),
        Some(&json!({"Network":network,"Name":name,"Aliases":aliases,"Addresses":addresses,"Existing":existing}))).map_err(error)?;
    let key = record["Sandbox"]
        .as_str()
        .filter(|key| key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Internal,
                "invalid network sandbox",
                "missing sandbox ID",
                "inspect the Swarm node",
            )
        })?;
    Ok(dirs
        .runtime
        .join("swarmkit/libnetwork/netns")
        .join(&key[..12]))
}

/// The address assigned to the primary overlay, as recorded by the Swarm allocator.
#[cfg(target_os = "linux")]
pub(crate) fn primary_ipv4(dirs: &Dirs, id: &str) -> Result<Option<std::net::Ipv4Addr>> {
    if !dirs.data.join("swarmkit/attachments").join(id).is_dir() {
        return Ok(None);
    }
    let records = client(dirs)?
        .call("GET", &format!("/podbag/attachments/{id}"), None)
        .map_err(error)?;
    let primary = records.as_array().and_then(|records| {
        records
            .iter()
            .find(|r| r["Primary"] == true)
            .or_else(|| records.first())
    });
    Ok(primary
        .and_then(|r| r["Addresses"].as_array())
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find_map(|cidr| cidr.split('/').next()?.parse().ok()))
}

/// Move existing standalone endpoints to the new container namespace before its
/// first instruction. The private peer reads a namespace chosen by this shim.
#[cfg(target_os = "linux")]
pub(crate) fn restore_endpoints(dirs: &Dirs, id: &str, pid: u32) -> Result<()> {
    if !dirs.data.join("swarmkit/attachments").join(id).is_dir() {
        return Ok(());
    }
    let peer = client(dirs)?;
    let path = dirs
        .runtime
        .join("swarmkit")
        .join(format!("{id}.starting-netns"));
    let link = || std::os::unix::fs::symlink(format!("/proc/{pid}/ns/net"), &path);
    // The container start lock permits only one shim. Replace a link left by a crash.
    let make = match link() {
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            std::fs::remove_file(&path).and_then(|()| link())
        }
        other => other,
    };
    make.map_err(|e| {
        Error::io(
            "cannot publish container network namespace",
            &e,
            "check the runtime directory",
        )
    })?;
    let result = peer
        .call(
            "PUT",
            &format!("/podbag/attachments/{id}"),
            Some(&json!({})),
        )
        .map_err(error);
    let removed = std::fs::remove_file(path);
    result?;
    removed.map_err(|e| {
        Error::io(
            "cannot release container namespace reference",
            &e,
            "check the runtime directory",
        )
    })
}

#[cfg(target_os = "linux")]
pub(crate) fn detach(dirs: &Dirs, id: &str, network: Option<&str>) -> Result<()> {
    if dirs.data.join("swarmkit/attachments").join(id).is_dir() {
        client(dirs)?
            .call(
                "DELETE",
                &format!("/podbag/attachments/{id}"),
                Some(&json!({"Network":network.unwrap_or("")})),
            )
            .map_err(error)?;
    } else if network.is_some() {
        return Err(Error::new(
            ErrorKind::NotFound,
            "container has no overlay attachment",
            id,
            "inspect its network settings",
        ));
    }
    Ok(())
}

fn converge(client: &Client, id: &str, count: u64) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(120);
    loop {
        let obj = client
            .call("GET", &format!("/services/{}", encode(id)), None)
            .map_err(error)?;
        let status = &obj["ServiceStatus"];
        if status["DesiredTasks"].as_u64() == Some(count)
            && status["RunningTasks"].as_u64() == Some(count)
        {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err(Error::new(
                ErrorKind::Runtime,
                format!("service {id} has not converged"),
                format!(
                    "requested {count} replicas, running {}",
                    status["RunningTasks"]
                ),
                "inspect the service tasks on the manager",
            ));
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

pub fn service_create(dirs: &Dirs, name: &str, replicas: u64, image: &str) -> Result<()> {
    let client = client(dirs)?;
    let spec = json!({"Name": name, "TaskTemplate": {"ContainerSpec":{"Image": image}},
        "Mode":{"Replicated":{"Replicas":replicas}}});
    let response = client
        .call("POST", "/services/create", Some(&spec))
        .map_err(error)?;
    let id = response["ID"].as_str().ok_or_else(|| {
        Error::new(
            ErrorKind::Internal,
            "missing service ID",
            response.to_string(),
            "inspect the manager",
        )
    })?;
    println!("{id}");
    converge(&client, id, replicas)
}

pub fn service_scale(dirs: &Dirs, key: &str, replicas: u64) -> Result<()> {
    let client = client(dirs)?;
    let service = client
        .call("GET", &format!("/services/{}", encode(key)), None)
        .map_err(error)?;
    let mut spec = service["Spec"].clone();
    if !spec["Mode"]["Replicated"].is_object() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("cannot scale {key}"),
            "only replicated services have a replica count",
            "choose a replicated service",
        ));
    }
    spec["Mode"]["Replicated"]["Replicas"] = json!(replicas);
    let id = service["ID"].as_str().unwrap_or(key);
    let path = format!(
        "/services/{}/update?version={}",
        encode(id),
        service["Version"]["Index"]
    );
    client.call("POST", &path, Some(&spec)).map_err(error)?;
    converge(&client, id, replicas)?;
    println!("{key} scaled to {replicas}");
    Ok(())
}

pub fn worker_add(
    dirs: &Dirs,
    name: &str,
    destination: &str,
    config: Option<&str>,
) -> Result<String> {
    if !plan::valid_name(name) {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            "invalid worker name",
            name,
            "give a valid node name",
        ));
    }
    let manager = client(dirs)?;
    let worker = Client::new(remote::ssh_endpoint(destination, config)?);
    let swarm = manager.call("GET", "/swarm", None).map_err(error)?;
    let own = manager.call("GET", "/nodes/self", None).map_err(error)?;
    let info = || worker.call("GET", "/info", None).map_err(error);
    if info()?["Swarm"]["LocalNodeState"] == "inactive" {
        let join = json!({"ListenAddr":"0.0.0.0:2377","RemoteAddrs":[own["ManagerStatus"]["Addr"]],"JoinToken": swarm["JoinTokens"]["Worker"]});
        worker
            .call("POST", "/swarm/join", Some(&join))
            .map_err(error)?;
    }
    let info = info()?;
    let id = info["Swarm"]["NodeID"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| {
            Error::new(
                ErrorKind::Conflict,
                "worker has no node ID",
                destination,
                "check its membership",
            )
        })?;
    let node = manager
        .call("GET", &format!("/nodes/{}", encode(id)), None)
        .map_err(error)?;
    if node["Spec"]["Role"] != "worker" {
        return Err(Error::new(
            ErrorKind::Conflict,
            "node is not a worker",
            id,
            "choose a worker node",
        ));
    }
    let mut spec: Value = node["Spec"].clone();
    spec["Name"] = json!(name);
    manager
        .call(
            "POST",
            &format!(
                "/nodes/{}/update?version={}",
                encode(id),
                node["Version"]["Index"]
            ),
            Some(&spec),
        )
        .map_err(error)?;
    Ok(id.to_owned())
}
