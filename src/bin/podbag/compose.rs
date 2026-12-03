//! Run the local Docker Compose plugin against Podbag's socket.

use podbag::client::choice::find_docker_cli;
use std::ffi::OsString;
use std::os::unix::process::CommandExt;
use std::process::Command;

pub fn run(args: Vec<OsString>) -> i32 {
    let Some(docker) = find_docker_cli() else {
        eprintln!("podbag: install the Docker CLI with the Compose plugin to use this command");
        return 127;
    };
    let socket = match crate::dockerctx::podbag_socket() {
        Ok(socket) => socket,
        Err(error) => {
            eprintln!("podbag: {error}");
            return 1;
        }
    };
    let mut host = OsString::from("unix://");
    host.push(socket);
    // Keep the calling terminal and let Compose receive signals and set the exit status.
    let error = Command::new(&docker)
        .arg("--host")
        .arg(host)
        .arg("compose")
        .args(args)
        .env_remove("DOCKER_HOST")
        .env_remove("DOCKER_CONTEXT")
        .env_remove("DOCKER_TLS")
        .env_remove("DOCKER_TLS_VERIFY")
        .env_remove("DOCKER_CERT_PATH")
        .exec();
    eprintln!("podbag: cannot run {} compose: {error}", docker.display());
    126
}
