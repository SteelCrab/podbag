//! Native CLI commands for the Swarm engine.
use crate::args::{ServiceCmd, SwarmCmd};
use podbag::swarm::{Engine, peer, plan, remote};
use podbag::{Error, ErrorKind, Result};
use serde_json::json;

pub fn manage(cmd: SwarmCmd) -> Result<()> {
    let dirs = podbag::paths::dirs()?;
    let engine = Engine::new(&dirs);
    let (command, options) = match cmd {
        SwarmCmd::Ca(options) => ("ca", options),
        SwarmCmd::Init(options) => ("init", options),
        SwarmCmd::Join(options) => ("join", options),
        SwarmCmd::JoinToken(options) => ("join-token", options),
        SwarmCmd::Leave(options) => ("leave", options),
        SwarmCmd::Unlock(options) => ("unlock", options),
        SwarmCmd::UnlockKey(options) => ("unlock-key", options),
        SwarmCmd::Update(options) => ("update", options),
        SwarmCmd::WorkerAdd {
            name,
            destination,
            ssh_config,
        } => {
            let config = ssh_config
                .map(|path| {
                    std::fs::canonicalize(path)
                        .map(|path| path.to_string_lossy().into_owned())
                        .map_err(|e| {
                            Error::io(
                                "cannot open SSH configuration",
                                &e,
                                "give an existing OpenSSH configuration file",
                            )
                        })
                })
                .transpose()?;
            let id = if peer::enrolled(&dirs) {
                peer::worker_add(&dirs, &name, &destination, config.as_deref())?
            } else {
                remote::add(&engine, &name, &destination, config)?
            };
            println!("{id}");
            return Ok(());
        }
    };
    let legacy = engine.cluster()?.is_some() || engine.store.membership()?.is_some();
    let mut args = vec![command.to_owned()];
    args.extend(options.args);
    peer::command(&dirs, "swarm", &args, legacy)
}

pub fn group(group: &str, options: crate::args::SwarmOptions) -> Result<()> {
    if group == "service"
        && let Some(cmd) = options.basic_service()
    {
        return service(cmd);
    }
    let dirs = podbag::paths::dirs()?;
    let engine = Engine::new(&dirs);
    let legacy = engine.cluster()?.is_some() || engine.store.membership()?.is_some();
    peer::command(&dirs, group, &options.args, legacy || group == "network")
}

fn service(cmd: ServiceCmd) -> Result<()> {
    let dirs = podbag::paths::dirs()?;
    if peer::enrolled(&dirs) {
        return match cmd {
            ServiceCmd::Create {
                name,
                replicas,
                image,
            } => peer::service_create(&dirs, &name, replicas, &image),
            ServiceCmd::Scale {
                target: (key, replicas),
            } => peer::service_scale(&dirs, &key, replicas),
        };
    }
    let engine = Engine::new(&dirs);
    let (output, warnings) = match cmd {
        ServiceCmd::Create {
            name,
            replicas,
            image,
        } => engine.create_service(&json!({
            "Name": name,
            "Mode": {"Replicated": {"Replicas": replicas}},
            "TaskTemplate": {"ContainerSpec": {"Image": image}}
        }))?,
        ServiceCmd::Scale {
            target: (key, replicas),
        } => {
            let mut service = engine.find_service(&key)?;
            if !matches!(
                plan::mode_of(&service.spec),
                Some(plan::Mode::Replicated(_))
            ) {
                return Err(Error::new(
                    ErrorKind::InvalidInput,
                    format!("cannot scale {key}"),
                    "only replicated services have a replica count",
                    "choose a replicated service",
                ));
            }
            service.spec["Mode"]["Replicated"]["Replicas"] = json!(replicas);
            let warnings =
                engine.update_service(&service.id, Some(service.version), &service.spec, false)?;
            (format!("{} scaled to {replicas}", service.name()), warnings)
        }
    };
    for warning in warnings {
        eprintln!("podbag: warning: {warning}");
    }
    println!("{output}");
    Ok(())
}
