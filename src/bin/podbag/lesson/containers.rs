use super::practice_command;
use crate::args::Cmd;
use podbag::volume_lesson::{self, containers as lab};
use std::{
    fs,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
};

fn engine_command(root: &Path) -> io::Result<Command> {
    let exe = std::env::current_exe()?;
    let mut cmd = practice_command(&exe, root)?;
    cmd.env_remove(volume_lesson::SCOPE);
    #[cfg(target_os = "macos")]
    {
        // Keep the normal VM and its disk separate. Reuse only the read-only guest files.
        let guest = podbag::macos::host::paths()
            .map_err(io::Error::other)?
            .guest;
        cmd.env("PODBAG_VM_GUEST", guest)
            .env("PODBAG_MAC_HOME", root)
            .env("PODBAG_VM_CPUS", "2")
            .env("PODBAG_VM_MEMORY", "768")
            .env("PODBAG_VM_IDLE", "0");
    }
    Ok(cmd)
}

fn ready(root: &Path) -> io::Result<()> {
    fs::write(root.join("run/container-lab"), [])?;
    let mut out = io::stdout().lock();
    writeln!(out, "{}", root.display())?;
    out.flush()?;
    drop(out);
    let result = io::copy(&mut io::stdin().lock(), &mut io::sink());
    fs::write(root.join("run/closing"), [])?;
    result.map(drop)
}

pub fn workspace() -> io::Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::Builder::new()
        .prefix(lab::PREFIX)
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")?;
    let dir = root.path();
    fs::create_dir(dir.join("bin"))?;
    fs::create_dir(dir.join("run"))?;
    symlink(std::env::current_exe()?, dir.join("bin/podbag"))?;
    let (result, cleanup) = serve(dir)?;
    if let Err(e) = cleanup {
        return Err(io::Error::other(format!(
            "Could not clean {}: {e}",
            root.keep().display()
        )));
    }
    root.close()?;
    result
}

#[cfg(target_os = "macos")]
fn serve(root: &Path) -> io::Result<(io::Result<()>, io::Result<()>)> {
    let result = engine_command(root)?
        .args(["vm", "start"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .and_then(|status| {
            if !status.success() {
                return Err(io::Error::other("Could not start the practice VM."));
            }
            ready(root)
        });
    let cleanup = engine_command(root)?
        .args(["vm", "stop"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .status()
        .and_then(|status| {
            if status.success() {
                Ok(())
            } else {
                Err(io::Error::other("Could not stop the practice VM."))
            }
        });
    Ok((result, cleanup))
}

#[cfg(not(target_os = "macos"))]
fn serve(root: &Path) -> io::Result<(io::Result<()>, io::Result<()>)> {
    use std::time::{Duration, Instant};
    let socket = root.join("api.sock");
    let mut service = engine_command(root)?
        .args(["system", "service", "--socket"])
        .arg(&socket)
        .args(["--timeout", "0"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    let result = (|| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !socket.exists() {
            if service.try_wait()?.is_some() || Instant::now() >= deadline {
                return Err(io::Error::other("Could not start the practice engine."));
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        ready(root)
    })();
    let cleanup = (|| {
        let client = lab::client(root);
        if socket.exists() {
            for row in client.containers().map_err(io::Error::other)? {
                client
                    .remove(podbag::client::Kind::Containers, &row.id, true)
                    .map_err(io::Error::other)?;
            }
        }
        Ok(())
    })();
    let _ = service.kill();
    service.wait()?;
    #[cfg(target_os = "linux")]
    let cleanup = cleanup.and_then(|()| release_image_mounts(root));
    Ok((result, cleanup))
}

#[cfg(target_os = "linux")]
fn release_image_mounts(root: &Path) -> io::Result<()> {
    let images = root.join("run/images");
    match fs::symlink_metadata(&images) {
        Ok(info) if info.is_dir() => {}
        Ok(_) => {
            return Err(io::Error::other(
                "The practice image mount directory is invalid.",
            ));
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    }
    // The private engine is gone. Its cached EROFS mounts can outlive its containers
    // in this namespace, so release them before removing the workspace.
    for entry in fs::read_dir(images)? {
        let entry = entry?;
        let name = entry.file_name();
        let bytes = name.as_encoded_bytes();
        if bytes.len() == 64
            && bytes.iter().all(u8::is_ascii_hexdigit)
            && entry.file_type()?.is_dir()
        {
            podbag::store::composefs::unmount_shared(&entry.path())?;
        }
    }
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn releases_only_private_image_mount_directories() {
        let workspace = tempfile::tempdir().unwrap();
        let images = workspace.path().join("run/images");
        let image = images.join("a".repeat(64));
        let link = images.join("b".repeat(64));
        let outside = tempfile::tempdir().unwrap();
        release_image_mounts(workspace.path()).unwrap();
        fs::create_dir_all(&image).unwrap();
        fs::write(image.with_extension("lock"), []).unwrap();
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        release_image_mounts(workspace.path()).unwrap();
        assert!(!image.exists());
        assert!(!image.with_extension("lock").exists());
        assert!(link.is_symlink());
        assert!(outside.path().is_dir());
    }
}

pub fn scoped(root: &Path, cmd: Cmd) -> io::Result<i32> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let verify = match cmd {
        Cmd::Run(_)
            if args
                .iter()
                .map(|arg| arg.to_str().unwrap_or(""))
                .eq(lab::START.iter().copied()) =>
        {
            if lab::client(root)
                .containers()
                .map_err(io::Error::other)?
                .iter()
                .any(|c| c.name() == lab::NAME)
            {
                return Err(io::Error::other(
                    "hello-web already exists. Continue in Practice containers.",
                ));
            }
            false
        }
        Cmd::Ps { all, quiet, .. } => all && !quiet,
        _ => {
            return Err(io::Error::other(
                "Use the commands shown in the container lab, or type exit.",
            ));
        }
    };
    // Observe the stopped state before running ps so an overlapping GUI stop
    // cannot finish a check whose output still showed a running container.
    let checked = verify
        && lab::client(root)
            .containers()
            .map_err(io::Error::other)?
            .iter()
            .any(|row| row.name() == lab::NAME && lab::stopped_in_desktop(root, row));
    let status = engine_command(root)?.args(args).status()?;
    if checked && status.success() {
        fs::write(root.join("verified"), [])?;
        eprintln!("Verified. Type exit to finish the lab.");
    }
    Ok(status.code().unwrap_or(1))
}

pub fn course_command(root: &Path) -> io::Result<i32> {
    course_step(root, "podbag", std::env::args_os().skip(1).collect())
}

/// `docker …` in a course's practice shell, sent here by `bin/docker`: the same check as a
/// podbag step, run with the Docker CLI against the session's engine.
pub fn docker_step(root: &Path, args: Vec<std::ffi::OsString>) -> io::Result<i32> {
    course_step(root, "docker", args)
}

/// The Docker CLI on this computer: the first `docker` in PATH after the practice `bin/`.
fn docker_command(root: &Path) -> io::Result<Command> {
    let bin = root.join("bin");
    let path = std::env::var_os("PATH").unwrap_or_default();
    let docker = std::env::split_paths(&path)
        .filter(|dir| *dir != bin)
        .map(|dir| dir.join("docker"))
        .find(|file| file.is_file())
        .ok_or_else(|| io::Error::other("Install the Docker CLI to do this step."))?;
    let mut cmd = Command::new(docker);
    cmd.current_dir(root)
        .env(
            "DOCKER_HOST",
            format!("unix://{}", lab::socket(root).display()),
        )
        .env("DOCKER_CONFIG", root.join("docker"))
        .env_remove("DOCKER_CONTEXT")
        .env_remove("DOCKER_TLS_VERIFY")
        .env_remove("DOCKER_CERT_PATH")
        .env_remove(volume_lesson::SCOPE);
    Ok(cmd)
}

/// Runs the current step's command when ARGS are exactly it, then checks the step.
fn course_step(root: &Path, program: &str, args: Vec<std::ffi::OsString>) -> io::Result<i32> {
    use volume_lesson::course::{Attempt, Output};
    let _lock = Attempt::lock(root)?;
    let mut attempt = Attempt::read(root)?;
    let step = attempt.step()?;
    let line = step
        .command(attempt.port)
        .and_then(|line| shlex::split(&line));
    if !line.as_ref().is_some_and(|line| {
        line.first().is_some_and(|first| first == program)
            && args
                .iter()
                .eq(line.iter().skip(1).map(std::ffi::OsStr::new))
    }) {
        return Err(io::Error::other(
            "Use the command shown for the current Training step, or type exit.",
        ));
    }
    if step.publishes_port() && attempt.refresh_port(root)? {
        return Err(io::Error::other(format!(
            "That port is in use. Copy the updated Training command for port {}.",
            attempt.port
        )));
    }
    let mut engine = if program == "docker" {
        docker_command(root)?
    } else {
        engine_command(root)?
    };
    engine.args(args);
    let (status, output) = match step.output() {
        Output::All => {
            let mut result = engine.output()?;
            io::stdout().write_all(&result.stdout)?;
            io::stderr().write_all(&result.stderr)?;
            result.stdout.extend(result.stderr);
            (result.status, result.stdout)
        }
        Output::Stdout => {
            let result = engine.stderr(Stdio::inherit()).output()?;
            io::stdout().write_all(&result.stdout)?;
            (result.status, result.stdout)
        }
        Output::None => (engine.status()?, Vec::new()),
    };
    if !status.success() {
        return Ok(status.code().unwrap_or(1));
    }
    step.verify_cli(root, attempt.port, &output)?;
    attempt.advance(root)?;
    if attempt.step()?.is_finish() {
        eprintln!("Verified. Type exit to finish the lab.");
    }
    Ok(0)
}
