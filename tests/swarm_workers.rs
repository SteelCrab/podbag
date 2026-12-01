#![cfg(target_os = "linux")]
//! Opt-in Swarm tests with isolated Podbag engines and private OpenSSH servers.

mod common;
use common::api::{Service, docker_out, wait_for};
use common::registry::{FakeRegistry, TestImage, alpine_layer};
use common::{BIN, Sandbox, network_turn, root_mode, stderr, stdout};
use std::fs;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command, Output, Stdio};
use std::time::Duration;

fn checked(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}\n{}",
        stdout(&output),
        stderr(&output)
    );
    stdout(&output)
}

struct SshWorker {
    daemon: Child,
    files: tempfile::TempDir,
    config: PathBuf,
}

impl SshWorker {
    fn start(worker: &Service, alias: &str) -> Self {
        let files = tempfile::tempdir().unwrap();
        let path = files.path();
        for key in ["host", "client"] {
            checked(
                Command::new("ssh-keygen")
                    .args(["-q", "-t", "ed25519", "-N", "", "-f"])
                    .arg(path.join(key))
                    .output()
                    .unwrap(),
            );
        }
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let known = format!(
            "[127.0.0.1]:{port} {}",
            fs::read_to_string(path.join("host.pub")).unwrap()
        );
        fs::write(path.join("known_hosts"), known).unwrap();
        fs::copy(path.join("client.pub"), path.join("authorized_keys")).unwrap();
        let allowed = path.join("allowed");
        fs::write(&allowed, "").unwrap();
        let command = format!(
            "test -e {} || exit 1\nexec {} system dial-stdio --socket {}\n",
            shlex::try_quote(allowed.to_str().unwrap()).unwrap(),
            shlex::try_quote(BIN).unwrap(),
            shlex::try_quote(worker.socket.to_str().unwrap()).unwrap(),
        );
        fs::write(path.join("connect"), command).unwrap();
        let server = format!(
            "ListenAddress 127.0.0.1\nPort {port}\nHostKey {dir}/host\nPidFile {dir}/pid\nAuthorizedKeysFile {dir}/authorized_keys\nStrictModes no\nLogLevel ERROR\nPermitRootLogin prohibit-password\nPasswordAuthentication no\nKbdInteractiveAuthentication no\nUsePAM no\nForceCommand /bin/sh {dir}/connect\n",
            dir = path.display(),
        );
        fs::write(path.join("sshd.conf"), server).unwrap();
        let config = path.join("ssh.conf");
        let client = format!(
            "Host {alias}\n  HostName 127.0.0.1\n  User root\n  Port {port}\n  IdentityFile {dir}/client\n  UserKnownHostsFile {dir}/known_hosts\n  IdentitiesOnly yes\n",
            dir = path.display(),
        );
        fs::write(&config, client).unwrap();
        let daemon = Command::new("sudo")
            .args(["-n", "/usr/sbin/sshd", "-D", "-e", "-f"])
            .arg(path.join("sshd.conf"))
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let ssh = Self {
            daemon,
            files,
            config,
        };
        assert!(wait_for(Duration::from_secs(5), || {
            TcpStream::connect(("127.0.0.1", port)).is_ok()
        }));
        ssh
    }

    fn set_reachable(&self, reachable: bool) {
        let marker = self.files.path().join("allowed");
        if reachable {
            fs::write(marker, "").unwrap();
        } else {
            fs::remove_file(marker).unwrap();
        }
    }
}

impl Drop for SshWorker {
    fn drop(&mut self) {
        // SAFETY: this is our own unreaped sudo process, which forwards the signal.
        unsafe { libc::kill(self.daemon.id() as i32, libc::SIGTERM) };
        let _ = self.daemon.wait();
    }
}

fn running(manager: &Sandbox, service: &Service) -> Vec<(String, String)> {
    checked(docker_out(
        manager,
        service,
        &[
            "service",
            "ps",
            "pinned",
            "--format",
            "{{.Node}}|{{.Image}}|{{.CurrentState}}",
        ],
    ))
    .lines()
    .filter_map(|line| {
        let mut parts = line.split('|');
        let node = parts.next()?;
        let image = parts.next()?;
        parts
            .next()?
            .starts_with("Running")
            .then(|| (node.to_owned(), image.to_owned()))
    })
    .collect()
}

fn status(manager: &Sandbox, service: &Service) -> String {
    checked(docker_out(
        manager,
        service,
        &[
            "service",
            "inspect",
            "pinned",
            "--format",
            "{{.UpdateStatus.State}}",
        ],
    ))
}

#[test]
fn pinned_workers_roll_and_roll_back_over_real_ssh() {
    if std::env::var("PODBAG_TEST_SWARM_SSH").as_deref() != Ok("1") || !root_mode() {
        eprintln!("set PODBAG_TEST_SWARM_SSH=1 and PODBAG_TEST_ROOT=1 to run the OpenSSH fixture");
        return;
    }
    let _turn = network_turn();
    let registry = FakeRegistry::start(false);
    for tag in ["one", "two"] {
        registry.push(
            "app",
            tag,
            &TestImage {
                layers: vec![alpine_layer()],
                config: serde_json::json!({"Cmd": ["sh", "-c", "trap 'exit 0' TERM; while true; do sleep 1; done"]}),
            },
        );
    }
    let one = format!("{}/app:one", registry.host);
    let two = format!("{}/app:two", registry.host);
    let worker = Sandbox::new();
    let worker_service = Service::start(&worker, &["--timeout", "0"]);
    let ssh = SshWorker::start(&worker_service, "rollout-worker");
    let manager = Sandbox::new();
    let mut service = Service::start(&manager, &["--timeout", "0"]);
    checked(docker_out(&manager, &service, &["swarm", "init"]));
    let worker_id = checked(
        manager
            .podbag()
            .args([
                "swarm",
                "worker-add",
                "rollout-worker",
                "rollout-worker",
                "--ssh-config",
                ssh.config.to_str().unwrap(),
            ])
            .output()
            .unwrap(),
    );
    let constraint = format!("node.id=={worker_id}");
    checked(docker_out(
        &manager,
        &service,
        &[
            "service",
            "create",
            "--detach=true",
            "--name",
            "pinned",
            "--replicas",
            "2",
            "--constraint",
            &constraint,
            "--update-parallelism",
            "1",
            "--update-delay",
            "3s",
            "--update-monitor",
            "1s",
            "--rollback-monitor",
            "1s",
            "--stop-grace-period",
            "1s",
            &one,
        ],
    ));
    assert!(wait_for(Duration::from_secs(15), || running(
        &manager, &service
    )
    .len()
        == 2));
    let rejected = docker_out(
        &manager,
        &service,
        &[
            "service",
            "update",
            "--detach=true",
            "--image",
            &two,
            "--update-order",
            "start-first",
            "pinned",
        ],
    );
    assert!(!rejected.status.success());
    let message = stderr(&rejected);
    assert!(message.contains("stop-first"), "{message}");
    let old = running(&manager, &service);
    assert_eq!(old.len(), 2);
    assert!(old.iter().all(|(_, image)| image.starts_with(&one)));
    checked(docker_out(
        &manager,
        &service,
        &[
            "service",
            "update",
            "--detach=true",
            "--image",
            &two,
            "pinned",
        ],
    ));
    assert!(wait_for(Duration::from_secs(15), || {
        let tasks = running(&manager, &service);
        tasks.len() == 2
            && tasks.iter().all(|(node, _)| node == "rollout-worker")
            && tasks
                .iter()
                .filter(|(_, image)| image.starts_with(&two))
                .count()
                == 1
    }));
    println!(
        "PASS: stop-first rollout replaced one pinned replica at a time on its original SSH worker"
    );

    ssh.set_reachable(false);
    drop(service);
    service = Service::start(&manager, &["--timeout", "0"]);
    assert_eq!(status(&manager, &service), "updating");
    assert!(checked(manager.podbag().args(["ps", "-aq"]).output().unwrap()).is_empty());
    ssh.set_reachable(true);
    assert!(wait_for(Duration::from_secs(25), || status(
        &manager, &service
    ) == "completed"));
    let tasks = running(&manager, &service);
    assert_eq!(tasks.len(), 2);
    assert!(
        tasks
            .iter()
            .all(|(node, image)| node == "rollout-worker" && image.starts_with(&two))
    );
    println!(
        "PASS: manager restart and SSH disconnection kept the rollout revision and replica placement"
    );

    checked(docker_out(
        &manager,
        &service,
        &["service", "rollback", "--detach=true", "pinned"],
    ));
    assert!(wait_for(Duration::from_secs(20), || status(
        &manager, &service
    ) == "rollback_completed"));
    assert!(
        running(&manager, &service)
            .iter()
            .all(|(_, image)| image.starts_with(&one))
    );
    checked(docker_out(
        &manager,
        &service,
        &[
            "service",
            "update",
            "--detach=true",
            "--entrypoint",
            "/bin/false",
            "--restart-condition",
            "none",
            "pinned",
        ],
    ));
    assert!(wait_for(Duration::from_secs(20), || status(
        &manager, &service
    ) == "paused"));
    assert_eq!(running(&manager, &service).len(), 1);
    checked(docker_out(
        &manager,
        &service,
        &["service", "rollback", "--detach=true", "pinned"],
    ));
    assert!(wait_for(Duration::from_secs(20), || status(
        &manager, &service
    ) == "rollback_completed"));
    let tasks = running(&manager, &service);
    assert_eq!(tasks.len(), 2);
    assert!(
        tasks
            .iter()
            .all(|(node, image)| node == "rollout-worker" && image.starts_with(&one))
    );
    println!(
        "PASS: manual rollback and rollback after a failed replica restored both pinned slots"
    );

    checked(docker_out(&manager, &service, &["service", "rm", "pinned"]));
    assert!(checked(worker.podbag().args(["ps", "-aq"]).output().unwrap()).is_empty());
    checked(docker_out(&manager, &service, &["node", "rm", &worker_id]));
    checked(docker_out(
        &manager,
        &service,
        &["swarm", "leave", "--force"],
    ));
    println!("PASS: service removal and worker unenrollment left no tasks");
}

fn enroll(manager: &Sandbox, name: &str, worker: &SshWorker) -> String {
    checked(
        manager
            .podbag()
            .args([
                "swarm",
                "worker-add",
                name,
                name,
                "--ssh-config",
                worker.config.to_str().unwrap(),
            ])
            .output()
            .unwrap(),
    )
}

fn containers(engine: &Sandbox, service: &Service, name: &str) -> Vec<String> {
    checked(docker_out(
        engine,
        service,
        &[
            "ps",
            "--all",
            "--filter",
            &format!("label=com.docker.swarm.service.name={name}"),
            "--format",
            "{{.ID}} {{.State}}",
        ],
    ))
    .lines()
    .map(str::to_owned)
    .collect()
}

#[test]
fn a_partitioned_drain_keeps_its_slots_while_other_workers_recover() {
    if std::env::var("PODBAG_TEST_SWARM_SSH").as_deref() != Ok("1") || !root_mode() {
        eprintln!("set PODBAG_TEST_SWARM_SSH=1 and PODBAG_TEST_ROOT=1 to run the OpenSSH fixture");
        return;
    }
    let _turn = network_turn();
    let registry = FakeRegistry::start(false);
    registry.push(
        "app",
        "drain",
        &TestImage {
            layers: vec![alpine_layer()],
            config: serde_json::json!({"Cmd": ["sleep", "600"]}),
        },
    );
    let manager = Sandbox::new();
    let mut api = Service::start(&manager, &["--timeout", "0"]);
    checked(docker_out(&manager, &api, &["swarm", "init"]));
    let workers = ["alpha", "beta", "gamma"].map(|name| {
        let engine = Sandbox::new();
        let service = Service::start(&engine, &["--timeout", "0"]);
        let ssh = SshWorker::start(&service, name);
        let id = enroll(&manager, name, &ssh);
        (engine, service, ssh, id)
    });
    checked(docker_out(
        &manager,
        &api,
        &[
            "service",
            "create",
            "--detach=true",
            "--name",
            "pool",
            "--replicas",
            "3",
            "--constraint",
            "node.role==worker",
            "--stop-grace-period",
            "1s",
            &format!("{}/app:drain", registry.host),
        ],
    ));
    let slots = |index: usize| {
        let (engine, service, _, _) = &workers[index];
        let mut names: Vec<String> = checked(docker_out(
            engine,
            service,
            &[
                "ps",
                "--filter",
                "label=com.docker.swarm.service.name=pool",
                "--format",
                "{{.Names}}",
            ],
        ))
        .lines()
        .map(|name| name.rsplit_once('.').unwrap().0.to_owned())
        .collect();
        names.sort();
        names
    };
    assert_eq!(slots(0), ["pool.1"]);
    assert_eq!(slots(1), ["pool.2"]);
    assert_eq!(slots(2), ["pool.3"]);
    workers[0].2.set_reachable(false);
    for (_, _, _, id) in &workers[..2] {
        checked(docker_out(
            &manager,
            &api,
            &["node", "update", "--availability", "drain", id],
        ));
    }
    // Beta acknowledged its release even though alpha could not.
    assert!(slots(1).is_empty());
    assert_eq!(slots(2), ["pool.2", "pool.3"]);

    let (gamma, gamma_api, _, _) = &workers[2];
    let lost = containers(gamma, gamma_api, "pool");
    checked(docker_out(
        gamma,
        gamma_api,
        &["rm", "-f", lost[0].split_whitespace().next().unwrap()],
    ));
    drop(api);
    api = Service::start(&manager, &["--timeout", "0"]);
    checked(docker_out(&manager, &api, &["service", "ps", "pool"]));
    assert_eq!(slots(2), ["pool.2", "pool.3"]);
    assert_eq!(slots(0), ["pool.1"]);

    workers[0].2.set_reachable(true);
    checked(docker_out(&manager, &api, &["service", "ps", "pool"]));
    assert!(slots(0).is_empty());
    assert_eq!(slots(2), ["pool.1", "pool.2", "pool.3"]);
    checked(docker_out(&manager, &api, &["service", "rm", "pool"]));
}

#[test]
fn distributed_replicas_move_only_after_the_old_worker_confirms_removal() {
    if std::env::var("PODBAG_TEST_SWARM_SSH").as_deref() != Ok("1") || !root_mode() {
        eprintln!("set PODBAG_TEST_SWARM_SSH=1 and PODBAG_TEST_ROOT=1 to run the OpenSSH fixture");
        return;
    }
    let _turn = network_turn();
    let registry = FakeRegistry::start(false);
    registry.push("app", "handoff", &TestImage {
        layers: vec![alpine_layer()],
        config: serde_json::json!({"Cmd": ["sh", "-c", "trap 'exit 0' TERM; while true; do sleep 1; done"]}),
    });
    let image = format!("{}/app:handoff", registry.host);
    registry.push("app", "updated", &TestImage {
        layers: vec![alpine_layer()],
        config: serde_json::json!({"Cmd": ["sh", "-c", "trap 'exit 0' TERM; while true; do sleep 2; done"]}),
    });
    let updated = format!("{}/app:updated", registry.host);
    let alpha = Sandbox::new();
    let beta = Sandbox::new();
    let alpha_service = Service::start(&alpha, &["--timeout", "0"]);
    let beta_service = Service::start(&beta, &["--timeout", "0"]);
    let alpha_ssh = SshWorker::start(&alpha_service, "handoff-alpha");
    let beta_ssh = SshWorker::start(&beta_service, "handoff-beta");
    let manager = Sandbox::new();
    let mut service = Service::start(&manager, &["--timeout", "0"]);
    checked(docker_out(&manager, &service, &["swarm", "init"]));
    let alpha_id = enroll(&manager, "handoff-alpha", &alpha_ssh);
    let beta_id = enroll(&manager, "handoff-beta", &beta_ssh);
    checked(docker_out(
        &manager,
        &service,
        &[
            "service",
            "create",
            "--detach=true",
            "--name",
            "pool",
            "--replicas",
            "2",
            "--constraint",
            "node.role==worker",
            "--stop-grace-period",
            "1s",
            "--update-monitor",
            "3s",
            "--rollback-monitor",
            "1s",
            &image,
        ],
    ));
    let alpha_initial = containers(&alpha, &alpha_service, "pool");
    let beta_initial = containers(&beta, &beta_service, "pool");
    assert_eq!(alpha_initial.len(), 1);
    assert_eq!(beta_initial.len(), 1);
    let pool_status = |service: &Service| {
        checked(docker_out(
            &manager,
            service,
            &[
                "service",
                "inspect",
                "pool",
                "--format",
                "{{.UpdateStatus.State}}",
            ],
        ))
    };
    checked(docker_out(
        &manager,
        &service,
        &[
            "service",
            "update",
            "--detach=true",
            "--image",
            &updated,
            "pool",
        ],
    ));
    let alpha_worker = (&alpha, &alpha_service, &alpha_initial, &alpha_ssh);
    let beta_worker = (&beta, &beta_service, &beta_initial, &beta_ssh);
    let (first, next) = if alpha_id < beta_id {
        (alpha_worker, beta_worker)
    } else {
        (beta_worker, alpha_worker)
    };
    let (first_engine, first_service, first_before, _) = first;
    let (next_engine, next_service, next_before, next_ssh) = next;
    assert!(wait_for(Duration::from_secs(15), || {
        let tasks = containers(first_engine, first_service, "pool");
        tasks.len() == 1 && tasks[0].ends_with(" running") && &tasks != first_before
    }));
    next_ssh.set_reachable(false);
    drop(service);
    service = Service::start(&manager, &["--timeout", "0"]);
    assert_eq!(pool_status(&service), "updating");
    assert_eq!(&containers(next_engine, next_service, "pool"), next_before);
    next_ssh.set_reachable(true);
    assert!(wait_for(Duration::from_secs(25), || pool_status(&service)
        == "completed"));
    println!("PASS: a manager restart resumed the same distributed revision on reconnect");
    let alpha_updated = containers(&alpha, &alpha_service, "pool");
    let beta_updated = containers(&beta, &beta_service, "pool");
    for (before, after) in [
        (alpha_initial, &alpha_updated),
        (beta_initial, &beta_updated),
    ] {
        assert_eq!(after.len(), 1);
        assert!(after[0].ends_with(" running"));
        assert_ne!(&before, after);
    }
    checked(docker_out(
        &manager,
        &service,
        &["service", "update", "--detach=true", "--rollback", "pool"],
    ));
    assert!(wait_for(Duration::from_secs(25), || pool_status(&service)
        == "rollback_completed"));
    assert_eq!(containers(&alpha, &alpha_service, "pool").len(), 1);
    let original_beta = containers(&beta, &beta_service, "pool");
    assert_eq!(original_beta.len(), 1);
    assert_ne!(original_beta, beta_updated);
    assert_ne!(containers(&alpha, &alpha_service, "pool"), alpha_updated);
    println!("PASS: distributed rollout and rollback kept exactly one replica on each SSH worker");

    checked(docker_out(
        &manager,
        &service,
        &["node", "update", "--availability", "drain", &alpha_id],
    ));
    let availability = checked(docker_out(
        &manager,
        &service,
        &[
            "node",
            "inspect",
            "--format",
            "{{.Spec.Availability}}",
            &alpha_id,
        ],
    ));
    assert_eq!(availability, "drain");
    assert!(containers(&alpha, &alpha_service, "pool").is_empty());
    let both_beta = containers(&beta, &beta_service, "pool");
    assert_eq!(both_beta.len(), 2);
    assert!(
        both_beta
            .iter()
            .all(|container| container.ends_with(" running"))
    );
    assert!(both_beta.contains(&original_beta[0]));
    println!("PASS: draining a reachable worker removed its container before replacing its slot");

    checked(docker_out(
        &manager,
        &service,
        &["node", "update", "--availability", "active", &alpha_id],
    ));
    assert!(containers(&alpha, &alpha_service, "pool").is_empty());
    beta_ssh.set_reachable(false);
    checked(docker_out(
        &manager,
        &service,
        &["node", "update", "--availability", "drain", &beta_id],
    ));
    assert_eq!(containers(&beta, &beta_service, "pool"), both_beta);
    assert!(containers(&alpha, &alpha_service, "pool").is_empty());

    drop(service);
    service = Service::start(&manager, &["--timeout", "0"]);
    checked(docker_out(&manager, &service, &["service", "ps", "pool"]));
    assert_eq!(containers(&beta, &beta_service, "pool"), both_beta);
    assert!(containers(&alpha, &alpha_service, "pool").is_empty());
    let status = checked(docker_out(
        &manager,
        &service,
        &[
            "node",
            "inspect",
            "--format",
            "{{.Spec.Availability}} {{.Status.State}}",
            &beta_id,
        ],
    ));
    assert_eq!(status, "drain down");
    println!("PASS: a partition plus manager restart kept both slots reserved on the old worker");

    beta_ssh.set_reachable(true);
    checked(docker_out(&manager, &service, &["service", "ps", "pool"]));
    assert!(containers(&beta, &beta_service, "pool").is_empty());
    let both_alpha = containers(&alpha, &alpha_service, "pool");
    assert_eq!(both_alpha.len(), 2);
    assert!(
        both_alpha
            .iter()
            .all(|container| container.ends_with(" running"))
    );
    checked(docker_out(&manager, &service, &["node", "rm", &beta_id]));
    assert_eq!(containers(&alpha, &alpha_service, "pool"), both_alpha);
    println!(
        "PASS: reconnection cleaned up both old containers and moved the slots to the other worker"
    );

    checked(docker_out(
        &manager,
        &service,
        &["node", "update", "--availability", "drain", &alpha_id],
    ));
    assert!(containers(&alpha, &alpha_service, "pool").is_empty());
    checked(docker_out(
        &manager,
        &service,
        &["node", "update", "--availability", "active", &alpha_id],
    ));
    let restarted = containers(&alpha, &alpha_service, "pool");
    assert_eq!(restarted.len(), 2);
    assert!(
        restarted
            .iter()
            .all(|container| container.ends_with(" running") && !both_alpha.contains(container))
    );
    println!("PASS: drained slots waited for a destination and resumed with a newer assignment");

    checked(docker_out(
        &manager,
        &service,
        &[
            "service",
            "create",
            "--detach=true",
            "--name",
            "local",
            "--stop-grace-period",
            "1s",
            &image,
        ],
    ));
    assert_eq!(containers(&manager, &service, "local").len(), 1);
    assert!(containers(&alpha, &alpha_service, "local").is_empty());
    checked(docker_out(&manager, &service, &["service", "rm", "local"]));
    checked(docker_out(&manager, &service, &["service", "rm", "pool"]));
    checked(docker_out(&manager, &service, &["node", "rm", &alpha_id]));
    println!(
        "PASS: an unconstrained service stayed on the manager and the workers unenrolled cleanly"
    );
}
