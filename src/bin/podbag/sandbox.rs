//! A sandbox is a container with restricted defaults and a copy of one workspace.

use crate::args::{SandboxCmd, SandboxCreateArgs};
use podbag::archive::PutOptions;
use podbag::network::NetworkMode;
use podbag::{Container, ContainerHandle, Error, ErrorKind, ExecOptions, Image, Result};
use std::fs::File;
use std::io::{self, Seek};
use std::path::Path;

const LABEL: &str = "io.podbag.sandbox";
const WORKSPACE: &str = "/workspace";

pub fn command(cmd: SandboxCmd) -> i32 {
    match execute(cmd) {
        Ok(code) => code,
        Err(error) => crate::image::report(&error),
    }
}

fn execute(cmd: SandboxCmd) -> Result<i32> {
    match cmd {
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
        SandboxCmd::Start { name } => lookup(&name)?.start()?,
        SandboxCmd::Stop { name } => {
            lookup(&name)?.stop_configured(None)?;
        }
        SandboxCmd::Rm { force, name } => lookup(&name)?.remove_with_volumes(force)?,
    }
    Ok(0)
}

fn lookup(name: &str) -> Result<ContainerHandle> {
    let handle = ContainerHandle::get(name)?;
    let config = podbag::state::read_config(&podbag::paths::dirs()?, handle.id())?;
    if config.labels.get(LABEL).is_some_and(|value| value == "1") {
        return Ok(handle);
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
    let mut archive = pack_workspace(Path::new(&args.workspace))?;
    let image = match Image::get(&args.image) {
        Ok(image) => image,
        Err(error) if error.kind == ErrorKind::NotFound => Image::pull_with_progress(&args.image)?,
        Err(error) => return Err(error),
    };
    let network = if args.network {
        NetworkMode::default()
    } else {
        NetworkMode::None
    };
    let sandbox = Container::from_image(&image)
        .name(args.name)
        .label(LABEL, "1")
        .entrypoint(["/bin/sh", "-c"])
        .command(["exec sleep infinity"])
        .workdir(WORKSPACE)
        .user("0:0")
        .network(network)
        .no_new_privileges(true)
        .cap_drop("ALL")
        .memory(memory)
        .cpus(args.cpus)
        .pids_limit(args.pids_limit)
        .create()?;
    let result = sandbox
        .copy_in(
            "/",
            &mut archive,
            &PutOptions {
                no_overwrite_dir_non_dir: true,
                ..Default::default()
            },
        )
        .and_then(|()| sandbox.start());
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
