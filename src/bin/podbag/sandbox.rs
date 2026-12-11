//! Isolated coding workspaces from directories and Git snapshots.

#[cfg(target_os = "linux")]
mod git;
#[cfg(target_os = "linux")]
mod mcp;

use crate::args::{SandboxCmd, SandboxCreateArgs};
use podbag::archive::PutOptions;
use podbag::network::NetworkMode;
use podbag::sandbox::{
    COMMIT_LABEL, GitSource, IMAGE_LABEL, LABEL, REF_LABEL, REPO_LABEL, Status, Summary,
};
use podbag::{Container, ContainerHandle, Error, ErrorKind, ExecOptions, Image, Result};
use std::fs::File;
use std::io::{self, Seek};
use std::path::Path;

const WORKSPACE: &str = "/workspace";

pub fn command(cmd: SandboxCmd) -> i32 {
    match execute(cmd) {
        Ok(code) => code,
        Err(error) => crate::image::report(&error),
    }
}

fn execute(cmd: SandboxCmd) -> Result<i32> {
    match cmd {
        SandboxCmd::Mcp(args) => {
            #[cfg(target_os = "linux")]
            mcp::run(args).map_err(|e| {
                Error::new(
                    ErrorKind::Runtime,
                    "cannot serve sandbox MCP",
                    e.to_string(),
                    "check the selected workspace or repository",
                )
            })?;
            #[cfg(not(target_os = "linux"))]
            {
                let _ = args;
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "MCP needs the Podbag Linux engine",
                    "the command did not reach the Linux guest",
                    "start the Podbag guest",
                ));
            }
        }
        SandboxCmd::List { json } => list(json)?,
        SandboxCmd::Branches { repo, json } => branches(Path::new(&repo), json)?,
        SandboxCmd::Create(args) => println!("{}", create(args)?.id()),
        SandboxCmd::Exec {
            interactive,
            name,
            command,
        } => {
            let sandbox = lookup(&name)?;
            let options = ExecOptions {
                interactive,
                workdir: Some(WORKSPACE.into()),
                ..Default::default()
            };
            return crate::run::foreground(false, |_| sandbox.exec_inherit(&command, &options));
        }
        SandboxCmd::Export { name } => {
            let (_, mut archive) = lookup(&name)?.copy_out(WORKSPACE)?;
            io::copy(&mut archive, &mut io::stdout().lock()).map_err(|error| {
                Error::io(
                    "cannot export the sandbox workspace",
                    &error,
                    "check stdout",
                )
            })?;
        }
        SandboxCmd::Patch { name } => {
            let (sandbox, spec) = lookup_with_config(&name)?;
            #[cfg(target_os = "linux")]
            git::write_patch(&sandbox, &spec.labels, &mut io::stdout().lock())?;
            #[cfg(not(target_os = "linux"))]
            {
                let _ = (sandbox, spec);
                return Err(Error::new(
                    ErrorKind::Unsupported,
                    "Git patch export needs the Podbag Linux engine",
                    "the command did not reach the Linux guest",
                    "start the Podbag guest and try again",
                ));
            }
        }
        SandboxCmd::Start { name } => lookup(&name)?.start()?,
        SandboxCmd::Stop { name } => {
            lookup(&name)?.stop_configured(None)?;
        }
        SandboxCmd::Rm { force, name } => lookup(&name)?.remove_with_volumes(force)?,
    }
    Ok(0)
}

fn branches(repo: &Path, json: bool) -> Result<()> {
    #[cfg(target_os = "linux")]
    {
        let branches = git::branches(repo)?;
        if json {
            println!("{}", serde_json::json!(branches));
        } else {
            for branch in branches.choices() {
                let selected = branches.current.as_deref().unwrap_or("HEAD") == branch;
                println!("{} {branch}", if selected { "*" } else { " " });
            }
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (repo, json);
        Err(Error::new(
            ErrorKind::Unsupported,
            "Git branch discovery needs the Podbag Linux engine",
            "the command did not reach the Linux guest",
            "start the Podbag guest and try again",
        ))
    }
}

fn summaries(include: impl Fn(&str, Option<&str>) -> bool) -> Result<Vec<Summary>> {
    let dirs = podbag::paths::dirs()?;
    let mut list: Vec<_> = ContainerHandle::list(true)?
        .into_iter()
        .filter_map(|c| {
            let spec = podbag::state::read_config(&dirs, &c.id).ok()?;
            let labels = &spec.labels;
            if !labels.get(LABEL).is_some_and(|value| value == "1") {
                return None;
            }
            let git = labels
                .get(COMMIT_LABEL)
                .filter(|s| !s.is_empty())
                .map(|commit| GitSource {
                    repo: labels.get(REPO_LABEL).cloned().unwrap_or_default(),
                    reference: labels.get(REF_LABEL).cloned().unwrap_or_default(),
                    commit: commit.clone(),
                });
            if !include(&c.id, git.as_ref().map(|g| g.repo.as_str())) {
                return None;
            }
            let status = match c.state.status {
                podbag::Status::Created => Status::Created,
                podbag::Status::Running if c.state.paused => Status::Paused,
                podbag::Status::Running => Status::Running,
                podbag::Status::Exited => Status::Stopped,
            };
            Some(Summary {
                id: c.id,
                name: c.name,
                image: labels.get(IMAGE_LABEL).cloned().unwrap_or(c.image),
                status,
                git,
            })
        })
        .collect();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(list)
}

fn list(json: bool) -> Result<()> {
    let list = summaries(|_, _| true)?;
    if json {
        let stdout = &mut io::stdout().lock();
        serde_json::to_writer(&mut *stdout, &list).map_err(|e| {
            Error::new(
                ErrorKind::Runtime,
                "cannot write sandbox list",
                e.to_string(),
                "check stdout",
            )
        })?;
        use io::Write;
        writeln!(stdout).map_err(|e| Error::io("cannot write sandbox list", &e, "check stdout"))?;
    } else {
        let rows: Vec<_> = list
            .iter()
            .map(|s| {
                [
                    s.name.clone(),
                    s.git
                        .as_ref()
                        .map_or("—", GitSource::display_ref)
                        .to_owned(),
                    s.git
                        .as_ref()
                        .map_or("—", GitSource::short_commit)
                        .to_owned(),
                    s.status.name().to_owned(),
                    s.image.clone(),
                ]
            })
            .collect();
        crate::container::print_table(&["NAME", "REF", "COMMIT", "STATUS", "IMAGE"], &rows)
            .map_err(|e| Error::io("cannot write sandbox list", &e, "check stdout"))?;
    }
    Ok(())
}

fn lookup(name: &str) -> Result<ContainerHandle> {
    lookup_with_config(name).map(|(handle, _)| handle)
}

fn lookup_with_config(name: &str) -> Result<(ContainerHandle, podbag::spec::ContainerSpec)> {
    let handle = ContainerHandle::get(name)?;
    let config = podbag::state::read_config(&podbag::paths::dirs()?, handle.id())?;
    if config.labels.get(LABEL).is_some_and(|value| value == "1") {
        return Ok((handle, config));
    }
    Err(Error::new(
        ErrorKind::InvalidInput,
        format!("{name} is not a Podbag sandbox"),
        "the container was not created as a sandbox",
        "use a name or ID from podbag sandbox create",
    ))
}

fn create(args: SandboxCreateArgs) -> Result<ContainerHandle> {
    let memory = podbag::cgroup::parse_memory(&args.memory)?;
    let mut archive = args
        .workspace
        .as_deref()
        .map(Path::new)
        .map(pack_workspace)
        .transpose()?;
    #[cfg(target_os = "linux")]
    let snapshot = args
        .repo
        .as_deref()
        .map(|repo| {
            git::Snapshot::resolve(Path::new(repo), args.reference.as_deref().unwrap_or("HEAD"))
        })
        .transpose()?;
    let image = match Image::get(&args.image) {
        Ok(image) => image,
        Err(error) if error.kind == ErrorKind::NotFound => Image::pull_with_progress(&args.image)?,
        Err(error) => return Err(error),
    };
    #[cfg(target_os = "linux")]
    let image = match &snapshot {
        Some(snapshot) => snapshot.image(&image)?,
        None => image,
    };
    let network = if args.network {
        NetworkMode::default()
    } else {
        NetworkMode::None
    };
    let sandbox = Container::from_image(&image)
        .name(args.name)
        .label(LABEL, "1")
        .label(IMAGE_LABEL, args.image)
        .entrypoint(["/bin/sh", "-c"])
        .command(["exec sleep infinity"])
        .workdir(WORKSPACE)
        .user("0:0")
        .network(network)
        .no_new_privileges(true)
        .cap_drop("ALL")
        .memory(memory)
        .cpus(args.cpus)
        .pids_limit(args.pids_limit);
    #[cfg(target_os = "linux")]
    let sandbox = git::label(sandbox, snapshot.as_ref());
    let sandbox = sandbox.create()?;
    let result = (|| {
        if let Some(archive) = &mut archive {
            sandbox.copy_in(
                "/",
                archive,
                &PutOptions {
                    no_overwrite_dir_non_dir: true,
                    ..Default::default()
                },
            )?;
        }
        sandbox.start()
    })();
    if let Err(error) = result {
        if let Err(cleanup) = sandbox.remove_with_volumes(true) {
            eprintln!(
                "podbag: could not remove sandbox {}: {cleanup}",
                sandbox.id()
            );
        }
        return Err(error);
    }
    Ok(sandbox)
}

fn pack_workspace(path: &Path) -> Result<File> {
    let directory = path.canonicalize().map_err(|error| {
        Error::io(
            "cannot open the sandbox workspace",
            &error,
            "check --workspace",
        )
    })?;
    if !directory.is_dir() {
        return Err(Error::new(
            ErrorKind::InvalidInput,
            format!("{} is not a directory", path.display()),
            "the sandbox needs a workspace directory",
            "give a directory to --workspace",
        ));
    }
    let pack = || -> io::Result<File> {
        let mut archive = tempfile::tempfile()?;
        let mut tar = tar::Builder::new(&mut archive);
        tar.follow_symlinks(false);
        tar.append_dir_all("workspace", directory)?;
        tar.into_inner()?;
        archive.rewind()?;
        Ok(archive)
    };
    pack().map_err(|error| {
        Error::io(
            "cannot copy the sandbox workspace",
            &error,
            "check that the workspace is readable and temporary storage has space",
        )
    })
}
