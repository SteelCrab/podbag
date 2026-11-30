#![cfg(target_os = "linux")]
//! `podbag cri serve` with crictl: an image from a fake registry, a pod on the host's
//! network, a container in it, exec (direct and streamed), logs, stop and removal. As root
//! only (`dev/vm.sh test-root`), with crictl installed; skipped otherwise.

mod common;
use common::registry::{FakeRegistry, TestImage, alpine_layer};
use common::*;
use std::io::Write;
use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

struct Serve {
    child: Child,
    socket: String,
}

impl Drop for Serve {
    fn drop(&mut self) {
        let _ = crictl(&self.socket, &["rmp", "-fa"]);
        // `sudo` passes the signal on to podbag.
        let _ = Command::new("sudo")
            .args(["-n", "pkill", "-TERM", "-f"])
            .arg(format!("cri serve --socket {}", self.socket))
            .status();
        let _ = self.child.wait();
    }
}

fn crictl(socket: &str, args: &[&str]) -> Output {
    Command::new("sudo")
        .args(["-n", "crictl", "--config", "/dev/null", "--timeout", "60s"])
        .arg(format!("--runtime-endpoint=unix://{socket}"))
        .arg(format!("--image-endpoint=unix://{socket}"))
        .args(args)
        .output()
        .unwrap()
}

fn ok(out: &Output) -> String {
    assert!(
        out.status.success(),
        "stdout: {}\nstderr: {}",
        stdout(out),
        stderr(out)
    );
    stdout(out)
}

fn ready() -> bool {
    if !root_mode() {
        eprintln!("skipped: the CRI runs as root (dev/vm.sh test-root)");
        return false;
    }
    let found = Command::new("crictl")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !found {
        eprintln!("skipped: crictl is not installed");
    }
    found
}

/// A running `podbag cri serve` with an image pulled, and a pod configuration.
struct Setup {
    // Dropped in this order: the server (and its pods) before the sandbox.
    serve: Serve,
    _reg: FakeRegistry,
    _sb: Sandbox,
    dir: std::path::PathBuf,
    image: String,
    pod_json: std::path::PathBuf,
}

/// Start `podbag cri serve` in a new sandbox, pull an Alpine image from a fake registry,
/// and write a pod configuration (`uid` "t-1") on the host's network.
fn start() -> Setup {
    let reg = FakeRegistry::start(false);
    let image = format!("{}/test/cri:v1", reg.host);
    reg.push(
        "test/cri",
        "v1",
        &TestImage {
            layers: vec![alpine_layer()],
            config: serde_json::json!({
                "Env": ["PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"],
                "Cmd": ["sh"]
            }),
        },
    );
    let sb = Sandbox::new();
    let dir = sb.tmp.path().join("cri");
    std::fs::create_dir_all(dir.join("net.d")).unwrap();
    std::fs::create_dir_all(dir.join("logs")).unwrap();
    let socket = dir.join("cri.sock").display().to_string();
    let child = sb
        .podbag()
        .args(["cri", "serve", "--socket", &socket, "--cni-conf-dir"])
        .arg(dir.join("net.d"))
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let serve = Serve { child, socket };
    let socket = serve.socket.clone();
    for _ in 0..100 {
        if crictl(&socket, &["version"]).status.success() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    ok(&crictl(&socket, &["pull", &image]));

    let pod_json = dir.join("pod.json");
    std::fs::write(
        &pod_json,
        serde_json::json!({
            "metadata": {"name": "t", "namespace": "default", "uid": "t-1"},
            "labels": {"tier": "test"},
            "log_directory": dir.join("logs"),
            "linux": {"security_context": {"namespace_options": {"network": 2, "pid": 1}}}
        })
        .to_string(),
    )
    .unwrap();
    Setup {
        serve,
        _reg: reg,
        _sb: sb,
        dir,
        image,
        pod_json,
    }
}

/// Run a pod from the setup's configuration with this `uid`; its ID.
fn pod(setup: &Setup, uid: &str) -> String {
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&setup.pod_json).unwrap()).unwrap();
    config["metadata"]["uid"] = uid.into();
    let file = setup.dir.join(format!("pod-{uid}.json"));
    std::fs::write(&file, config.to_string()).unwrap();
    ok(&crictl(
        &setup.serve.socket,
        &["runp", file.to_str().unwrap()],
    ))
}

#[test]
fn crictl_runs_a_pod_and_its_container() {
    if !ready() {
        return;
    }
    let setup = start();
    let (socket, dir, image, pod_json) = (
        setup.serve.socket.clone(),
        setup.dir.clone(),
        setup.image.clone(),
        setup.pod_json.clone(),
    );
    let ctr_json = dir.join("ctr.json");
    std::fs::write(
        &ctr_json,
        serde_json::json!({
            "metadata": {"name": "c"},
            "image": {"image": image},
            "labels": {"kind": "worker"},
            "command": ["sh", "-c", "echo started; exec sleep 300"],
            "envs": [{"key": "GREETING", "value": "hello"}],
            "log_path": "c/0.log"
        })
        .to_string(),
    )
    .unwrap();
    let pod = pod(&setup, "t-1");
    let ctr = ok(&crictl(
        &socket,
        &[
            "create",
            &pod,
            ctr_json.to_str().unwrap(),
            pod_json.to_str().unwrap(),
        ],
    ));
    ok(&crictl(&socket, &["start", &ctr]));
    // A pod's label selects it, including an empty pod; container labels are independent.
    let mut empty_config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&pod_json).unwrap()).unwrap();
    empty_config["metadata"]["uid"] = "empty".into();
    empty_config["metadata"]["name"] = "empty".into();
    let empty_file = dir.join("empty.json");
    std::fs::write(&empty_file, empty_config.to_string()).unwrap();
    let empty = ok(&crictl(&socket, &["runp", empty_file.to_str().unwrap()]));
    let list: serde_json::Value = serde_json::from_str(&ok(&crictl(
        &socket,
        &["statsp", "--label", "tier=test", "-o", "json"],
    )))
    .unwrap();
    let pods = list["stats"].as_array().unwrap();
    assert_eq!(pods.len(), 2);
    let populated = pods.iter().find(|p| p["attributes"]["id"] == pod).unwrap();
    let members = populated["linux"]["containers"].as_array().unwrap();
    assert_eq!(members.len(), 1);
    assert_eq!(members[0]["attributes"]["id"], ctr);
    let vacant = pods
        .iter()
        .find(|p| p["attributes"]["id"] == empty)
        .unwrap();
    assert!(
        vacant["linux"]["containers"]
            .as_array()
            .is_none_or(Vec::is_empty)
    );
    for (label, expected) in [("kind=worker", 1), ("kind=other", 0)] {
        let stats: serde_json::Value = serde_json::from_str(&ok(&crictl(
            &socket,
            &["stats", "--pod", &pod, "--label", label, "-o", "json"],
        )))
        .unwrap();
        assert_eq!(stats["stats"].as_array().map_or(0, Vec::len), expected);
    }
    ok(&crictl(&socket, &["stopp", &empty]));
    ok(&crictl(&socket, &["rmp", &empty]));

    assert_eq!(
        ok(&crictl(
            &socket,
            &["exec", "-s", &ctr, "sh", "-c", "echo $GREETING"]
        )),
        "hello"
    );
    // Streamed: through the SPDY server.
    let streamed = crictl(&socket, &["exec", &ctr, "sh", "-c", "echo out; exit 3"]);
    assert_eq!(stdout(&streamed), "out");
    // crictl ends with 1 and names the code.
    assert!(
        stderr(&streamed).contains("command terminated with exit code 3"),
        "{}",
        stderr(&streamed)
    );
    let mut logs = String::new();
    for _ in 0..50 {
        logs = stdout(&crictl(&socket, &["logs", &ctr]));
        if logs.contains("started") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(logs, "started");
    let file = std::fs::read_to_string(dir.join("logs/c/0.log")).unwrap();
    assert!(file.contains(" stdout F started\n"), "{file}");
    assert!(ok(&crictl(&socket, &["inspect", &ctr])).contains("CONTAINER_RUNNING"));
    ok(&crictl(&socket, &["stop", "-t", "1", &ctr]));
    let inspect = ok(&crictl(&socket, &["inspect", &ctr]));
    assert!(inspect.contains("CONTAINER_EXITED"), "{inspect}");
    ok(&crictl(&socket, &["rm", &ctr]));
    ok(&crictl(&socket, &["stopp", &pod]));
    ok(&crictl(&socket, &["rmp", &pod]));
    assert_eq!(ok(&crictl(&socket, &["pods", "-q"])), "");
    // Stopping what is gone succeeds.
    ok(&crictl(&socket, &["stopp", &pod]));
    drop(setup);
}

/// `crictl` with the setup's socket, as a command to run on a terminal.
fn crictl_command(socket: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new("sudo");
    cmd.args(["-n", "crictl", "--config", "/dev/null", "--timeout", "60s"])
        .arg(format!("--runtime-endpoint=unix://{socket}"))
        .arg(format!("--image-endpoint=unix://{socket}"))
        .args(args);
    cmd
}

/// Wait for `child` to end; its exit code. Killed and a panic after `timeout`.
fn wait_with_timeout(child: &mut Child, timeout: Duration) -> Option<i32> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            return st.code();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the command did not end within {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn crictl_attaches_to_a_terminal() {
    if !ready() {
        return;
    }
    let setup = start();
    let socket = setup.serve.socket.clone();
    let pod = pod(&setup, "a-1");
    let ctr_json = setup.dir.join("term.json");
    std::fs::write(
        &ctr_json,
        serde_json::json!({
            "metadata": {"name": "term"},
            "image": {"image": setup.image},
            "command": ["sh"],
            "stdin": true,
            "stdin_once": true,
            "tty": true,
            "log_path": "t/0.log"
        })
        .to_string(),
    )
    .unwrap();
    let ctr = ok(&crictl(
        &socket,
        &[
            "create",
            &pod,
            ctr_json.to_str().unwrap(),
            setup.pod_json.to_str().unwrap(),
        ],
    ));
    ok(&crictl(&socket, &["start", &ctr]));

    // Input, output and the terminal's size.
    let (mut child, mut term) =
        on_terminal(crictl_command(&socket, &["attach", "-it", &ctr]), 30, 100);
    term.write_all(b"\r").unwrap();
    read_until(&mut term, "# ", Duration::from_secs(10));
    term.write_all(b"echo hi-$((6*7))\r").unwrap();
    read_until(&mut term, "hi-42", Duration::from_secs(10));
    term.write_all(b"stty size\r").unwrap();
    read_until(&mut term, "30 100", Duration::from_secs(10));

    // Leaving keeps the container running.
    child.kill().unwrap();
    let _ = child.wait();
    drop(term);
    std::thread::sleep(Duration::from_secs(1));
    let inspect = ok(&crictl(&socket, &["inspect", &ctr]));
    assert!(inspect.contains("CONTAINER_RUNNING"), "{inspect}");

    // A new attach reaches the same terminal.
    let (mut child, mut term) =
        on_terminal(crictl_command(&socket, &["attach", "-it", &ctr]), 30, 100);
    term.write_all(b"echo back-$((6*7))\r").unwrap();
    read_until(&mut term, "back-42", Duration::from_secs(10));

    // Exec with a terminal still works.
    let (mut exec, mut exec_term) = on_terminal(
        crictl_command(&socket, &["exec", "-it", &ctr, "sh"]),
        30,
        100,
    );
    exec_term
        .write_all(b"stty size; echo exec-$((6*7))\r")
        .unwrap();
    let seen = read_until(&mut exec_term, "exec-42", Duration::from_secs(10));
    assert!(seen.contains("30 100"), "{seen:?}");
    exec_term.write_all(b"exit\r").unwrap();
    assert_eq!(
        wait_with_timeout(&mut exec, Duration::from_secs(10)),
        Some(0)
    );

    // The container ends while attached: the client ends normally.
    term.write_all(b"exit\r").unwrap();
    assert_eq!(
        wait_with_timeout(&mut child, Duration::from_secs(10)),
        Some(0)
    );
    let mut inspect = String::new();
    for _ in 0..50 {
        inspect = ok(&crictl(&socket, &["inspect", &ctr]));
        if inspect.contains("CONTAINER_EXITED") {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(inspect.contains("CONTAINER_EXITED"), "{inspect}");
    // The log has the session.
    let log = std::fs::read_to_string(setup.dir.join("logs/t/0.log")).unwrap();
    assert!(log.contains("hi-42"), "{log}");

    // A container that has ended: a clear error at once.
    let mut late = crictl_command(&socket, &["attach", "-it", &ctr]);
    late.stdin(Stdio::null());
    let started = Instant::now();
    let out = late.output().unwrap();
    assert!(!out.status.success(), "{}", stdout(&out));
    assert!(started.elapsed() < Duration::from_secs(10));
    assert!(stderr(&out).contains("not running"), "{}", stderr(&out));
    drop(setup);
}
