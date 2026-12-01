#![cfg(target_os = "linux")]
//! `podbag cri serve` with crictl: an image from a fake registry, a pod on the host's
//! network, a container in it, exec (direct and streamed), logs, stop and removal. As root
//! only (`dev/vm.sh test-root`), with crictl installed; skipped otherwise.

mod common;
use common::registry::{FakeRegistry, TarEntry, TestImage, alpine_layer, layer};
use common::*;
use std::io::Write;
use std::path::{Path, PathBuf};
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
    reg: FakeRegistry,
    sb: Sandbox,
    /// The sandbox's `cri` folder: the socket, `net.d`, `logs` and configurations.
    dir: PathBuf,
    image: String,
    pod_json: PathBuf,
}

/// Start `podbag cri serve` in a new sandbox, pull an Alpine image from a fake registry,
/// and write a pod configuration (`uid` "t-1") on the host's network.
fn start() -> Setup {
    start_in(Sandbox::new())
}

/// The sandbox's folder for `start_in` (the setup's `dir`).
fn cri_dir(sb: &Sandbox) -> PathBuf {
    sb.tmp.path().join("cri")
}

/// `start` in a sandbox of the caller's.
fn start_in(sb: Sandbox) -> Setup {
    start_with(sb, &[])
}

/// `start_in`, with `extra` arguments for `cri serve` (such as `--runtime-handlers`).
fn start_with(sb: Sandbox, extra: &[&str]) -> Setup {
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
    let dir = cri_dir(&sb);
    std::fs::create_dir_all(dir.join("net.d")).unwrap();
    std::fs::create_dir_all(dir.join("logs")).unwrap();
    let socket = dir.join("cri.sock").display().to_string();
    let child = sb
        .podbag()
        .args(["cri", "serve", "--socket", &socket, "--cni-conf-dir"])
        .arg(dir.join("net.d"))
        .args(extra)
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
        reg,
        sb,
        dir,
        image,
        pod_json,
    }
}

/// Write `handlers` as the file for `--runtime-handlers` in the sandbox's `cri` folder;
/// its path.
fn handlers_file(sb: &Sandbox, handlers: serde_json::Value) -> String {
    let dir = cri_dir(sb);
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("handlers.json");
    std::fs::write(&file, handlers.to_string()).unwrap();
    file.display().to_string()
}

/// Run a pod from the setup's configuration with this `uid`; its ID.
fn pod(setup: &Setup, uid: &str) -> String {
    pod_with(setup, uid, |_| {}).0
}

/// Run a pod from the setup's configuration with this `uid`, changed by `edit`; its ID and
/// its configuration file (for `create`).
fn pod_with(
    setup: &Setup,
    uid: &str,
    edit: impl FnOnce(&mut serde_json::Value),
) -> (String, PathBuf) {
    pod_on(setup, "", uid, edit)
}

/// `pod_with` on the runtime handler `handler` ("" is podbag's default).
fn pod_on(
    setup: &Setup,
    handler: &str,
    uid: &str,
    edit: impl FnOnce(&mut serde_json::Value),
) -> (String, PathBuf) {
    let (out, file) = runp(setup, handler, uid, edit);
    (ok(&out), file)
}

/// `crictl runp` (with `--runtime handler` unless "") of the setup's pod configuration with
/// this `uid`, changed by `edit`: crictl's output and the configuration file.
fn runp(
    setup: &Setup,
    handler: &str,
    uid: &str,
    edit: impl FnOnce(&mut serde_json::Value),
) -> (Output, PathBuf) {
    let mut config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&setup.pod_json).unwrap()).unwrap();
    config["metadata"]["uid"] = uid.into();
    edit(&mut config);
    let file = setup.dir.join(format!("pod-{uid}.json"));
    std::fs::write(&file, config.to_string()).unwrap();
    let mut args = vec!["runp"];
    if !handler.is_empty() {
        args.extend(["--runtime", handler]);
    }
    args.push(file.to_str().unwrap());
    (crictl(&setup.serve.socket, &args), file)
}

/// `crictl create` of a container with `config` (its `metadata.name` names the file) in
/// `pod`, run from `pod_json`; crictl's output.
fn create(setup: &Setup, pod: &str, pod_json: &Path, config: serde_json::Value) -> Output {
    let name = config["metadata"]["name"].as_str().unwrap();
    let file = setup.dir.join(format!("ctr-{name}.json"));
    std::fs::write(&file, config.to_string()).unwrap();
    crictl(
        &setup.serve.socket,
        &[
            "create",
            pod,
            file.to_str().unwrap(),
            pod_json.to_str().unwrap(),
        ],
    )
}

/// Run a pod (`name`, `uid` "<name>-1") and a container in it with `linux` settings and
/// `command`: the pod and the container, or the error output of the step that failed.
fn run_container(
    setup: &Setup,
    name: &str,
    linux: serde_json::Value,
    command: &[&str],
) -> Result<(String, String), String> {
    let (pod, pod_json) = pod_with(setup, &format!("{name}-1"), |c| {
        c["metadata"]["name"] = name.into();
    });
    let step = |out: Output| {
        if out.status.success() {
            Ok(stdout(&out))
        } else {
            Err(format!("{}\n{}", stdout(&out), stderr(&out)))
        }
    };
    let ctr = step(create(
        setup,
        &pod,
        &pod_json,
        serde_json::json!({
            "metadata": {"name": "c"},
            "image": {"image": setup.image},
            "command": command,
            "linux": linux,
            "log_path": format!("{name}/0.log")
        }),
    ))?;
    step(crictl(&setup.serve.socket, &["start", &ctr]))?;
    Ok((pod, ctr))
}

/// Push and pull an image for image mounts: `data/hello.txt`, an executable
/// `data/run.sh`, and a link `link` to `/data`. Returns its reference.
fn volume_image(setup: &Setup) -> String {
    setup.reg.push(
        "test/vol",
        "v1",
        &TestImage {
            layers: vec![layer(&[
                TarEntry::file("data/hello.txt", b"hello\n"),
                TarEntry::File {
                    path: "data/run.sh".into(),
                    data: b"#!/bin/sh\necho ran\n".to_vec(),
                    mode: 0o755,
                    uid: 0,
                    gid: 0,
                },
                TarEntry::Symlink {
                    path: "link".into(),
                    target: "/data".into(),
                },
            ])],
            config: serde_json::json!({}),
        },
    );
    let vol = format!("{}/test/vol:v1", setup.reg.host);
    ok(&crictl(&setup.serve.socket, &["pull", &vol]));
    vol
}

/// Mounts the test made on the host, taken down (recursively, last first) when it ends.
struct HostMounts(Vec<PathBuf>);

impl Drop for HostMounts {
    fn drop(&mut self) {
        for path in self.0.iter().rev() {
            let _ = Command::new("sudo")
                .args(["-n", "umount", "-R"])
                .arg(path)
                .status();
        }
    }
}

impl HostMounts {
    /// Bind `path` onto itself with this propagation (`--make-shared`, `--make-private`).
    fn bind(&mut self, path: &Path, propagation: &str) {
        let sudo = |args: &[&str]| {
            let status = Command::new("sudo")
                .arg("-n")
                .args(args)
                .arg(path)
                .status()
                .unwrap();
            assert!(status.success(), "{args:?} {}", path.display());
        };
        std::fs::create_dir_all(path).unwrap();
        sudo(&["mount", "--bind", path.to_str().unwrap()]);
        self.0.push(path.to_path_buf());
        sudo(&["mount", propagation]);
    }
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

/// A Bidirectional mount sends the container's mounts to the host and to a HostToContainer
/// reader of the same path; a source that is not shared is refused at start.
#[test]
fn crictl_bidirectional_mounts_reach_the_host() {
    if !ready() {
        return;
    }
    let sb = Sandbox::new();
    let dir = cri_dir(&sb);
    let (shared, private) = (dir.join("shared"), dir.join("private"));
    // Dropped after the setup: the server (and its containers) go first.
    let mut host = HostMounts(Vec::new());
    host.bind(&shared, "--make-shared");
    host.bind(&private, "--make-private");
    let setup = start_in(sb);
    let socket = setup.serve.socket.clone();
    let (pod, pod_json) = pod_with(&setup, "bidir-1", |c| {
        c["linux"]["security_context"]["privileged"] = true.into();
    });
    let start = |name: &str,
                 host_path: &Path,
                 propagation: u8,
                 privileged: bool,
                 command: &[&str]| {
        let id = ok(&create(
            &setup,
            &pod,
            &pod_json,
            serde_json::json!({
                "metadata": {"name": name},
                "image": {"image": setup.image},
                "command": command,
                "mounts": [{"container_path": "/data", "host_path": host_path, "propagation": propagation}],
                "linux": {"security_context": {"privileged": privileged}},
                "log_path": format!("{name}/0.log")
            }),
        ));
        (id.clone(), crictl(&socket, &["start", &id]))
    };
    let (reader, started) = start("reader", &shared, 1, false, &["sleep", "300"]);
    ok(&started);
    let (writer, started) = start(
        "writer",
        &shared,
        2,
        true,
        &[
            "sh",
            "-c",
            "mkdir -p /data/inner && mount -t tmpfs tmpfs /data/inner && echo hello >/data/inner/file && exec sleep 300",
        ],
    );
    ok(&started);

    let file = shared.join("inner/file");
    let mut seen = String::new();
    for _ in 0..50 {
        seen = std::fs::read_to_string(&file).unwrap_or_default();
        if seen == "hello\n" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(seen, "hello\n", "the host never saw the container's mount");
    assert_eq!(
        ok(&crictl(
            &socket,
            &["exec", "-s", &reader, "cat", "/data/inner/file"]
        )),
        "hello"
    );
    // No container's root (or anything else of its setup) reached the host.
    let data = setup.sb.data().display().to_string();
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    let leaked: Vec<&str> = info
        .lines()
        .filter(|l| {
            l.contains(" - overlay ") && l.split(' ').nth(4).is_some_and(|p| p.starts_with(&data))
        })
        .collect();
    assert!(leaked.is_empty(), "{leaked:?}");

    let (_, started) = start("blocked", &private, 2, true, &["sleep", "300"]);
    assert!(!started.status.success());
    assert!(
        stderr(&started).contains("which is not shared"),
        "{}",
        stderr(&started)
    );

    ok(&crictl(&socket, &["stop", "-t", "1", &writer]));
    ok(&crictl(&socket, &["rm", &writer]));
    // The mount stays on the host, as with runc.
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello\n");
    drop(setup);
    drop(host);
}

/// A Kubernetes image volume: an image mounted read-only and noexec, whole or a part
/// (a folder through a link, a file), and kept while a container uses it. With composefs
/// and with hard-link trees.
#[test]
fn crictl_mounts_an_image_read_only() {
    if !ready() {
        return;
    }
    for sb in [
        Sandbox::new(),
        Sandbox::with_env("PODBAG_IMAGE_MOUNT", "hardlink"),
    ] {
        let method = sb
            .env
            .iter()
            .find(|(k, _)| k == "PODBAG_IMAGE_MOUNT")
            .map_or("default", |(_, v)| v.as_str())
            .to_string();
        let setup = start_in(sb);
        let socket = setup.serve.socket.clone();
        let vol = volume_image(&setup);
        let pod = pod(&setup, "img-1");
        let make = |name: &str, mounts: serde_json::Value| {
            create(
                &setup,
                &pod,
                &setup.pod_json,
                serde_json::json!({
                    "metadata": {"name": name},
                    "image": {"image": setup.image},
                    "command": ["sleep", "300"],
                    "mounts": mounts,
                }),
            )
        };
        // A host path first: the kubelet sends mounts in the pod's order, mixed.
        let host = setup.dir.join("host");
        std::fs::create_dir_all(&host).unwrap();
        let ctr = ok(&make(
            "c",
            serde_json::json!([
                {"container_path": "/host", "host_path": host},
                {"container_path": "/img", "image": {"image": vol}},
                {"container_path": "/sub", "image": {"image": vol}, "image_sub_path": "link"},
                {"container_path": "/hello", "image": {"image": vol},
                    "image_sub_path": "data/hello.txt"},
            ]),
        ));
        ok(&crictl(&socket, &["start", &ctr]));
        let exec = |cmd: &str| stdout(&crictl(&socket, &["exec", "-s", &ctr, "sh", "-c", cmd]));
        for file in ["/img/data/hello.txt", "/sub/hello.txt", "/hello"] {
            assert_eq!(exec(&format!("cat {file}")), "hello", "{method}: {file}");
        }
        let touched = exec("touch /img/x 2>&1; echo rc=$?");
        assert!(
            touched.contains("Read-only file system"),
            "{method}: {touched}"
        );
        let ran = exec("/img/data/run.sh; echo rc=$?");
        assert!(ran.contains("rc=126"), "{method}: {ran}");
        let line = exec("grep ' /img ' /proc/mounts");
        assert!(
            line.contains("ro,") && line.contains("noexec"),
            "{method}: {line}"
        );

        let info: serde_json::Value =
            serde_json::from_str(&ok(&crictl(&socket, &["inspecti", "-o", "json", &vol]))).unwrap();
        let digest = info["status"]["id"].as_str().unwrap().to_string();
        let inspect = ok(&crictl(&socket, &["inspect", "-o", "json", &ctr]));
        let status: serde_json::Value = serde_json::from_str(&inspect).unwrap();
        // Each image mount names the digest of its own image.
        let refs: Vec<&str> = status["status"]["mounts"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|m| m["image"].is_object())
            .map(|m| m["image"]["imageRef"].as_str().unwrap_or(""))
            .collect();
        assert_eq!(refs, [digest.as_str(); 3], "{method}: {inspect}");

        let refused = crictl(&socket, &["rmi", &vol]);
        assert!(
            !refused.status.success(),
            "{method}: rmi of a mounted image"
        );
        assert!(stderr(&refused).contains("uses it"), "{}", stderr(&refused));

        ok(&crictl(&socket, &["stop", "-t", "1", &ctr]));
        ok(&crictl(&socket, &["rm", &ctr]));
        ok(&crictl(&socket, &["rmi", &vol]));
        let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
        assert!(!mountinfo.contains("image-stage"), "{method}: {mountinfo}");

        ok(&crictl(&socket, &["pull", &vol]));
        let out = make(
            "m",
            serde_json::json!([
                {"container_path": "/x", "image": {"image": vol}, "image_sub_path": "missing"},
            ]),
        );
        assert!(!out.status.success(), "{method}: a missing sub path");
        assert!(stderr(&out).contains("missing"), "{}", stderr(&out));

        ok(&crictl(&socket, &["stopp", &pod]));
        ok(&crictl(&socket, &["rmp", &pod]));
        drop(setup);
    }
}

/// A Bidirectional bind and an image mount in one container: both work while it runs, and
/// a copy out of the stopped container (`docker cp`, through podbag's API) reads both.
#[test]
fn crictl_mixes_a_bidirectional_bind_and_an_image_mount() {
    if !ready() {
        return;
    }
    let sb = Sandbox::new();
    let shared = cri_dir(&sb).join("shared");
    // Dropped after the setup: the server (and its containers) go first.
    let mut host = HostMounts(Vec::new());
    host.bind(&shared, "--make-shared");
    std::fs::write(shared.join("top.txt"), "from the host\n").unwrap();
    let setup = start_in(sb);
    let socket = setup.serve.socket.clone();
    let vol = volume_image(&setup);
    let (pod, pod_json) = pod_with(&setup, "mixed-1", |c| {
        c["linux"]["security_context"]["privileged"] = true.into();
    });
    let ctr = ok(&create(
        &setup,
        &pod,
        &pod_json,
        serde_json::json!({
            "metadata": {"name": "mixed"},
            "image": {"image": setup.image},
            "command": [
                "sh",
                "-c",
                "mkdir -p /data/inner && mount -t tmpfs tmpfs /data/inner && echo hello >/data/inner/file && exec sleep 300",
            ],
            "mounts": [
                {"container_path": "/data", "host_path": shared, "propagation": 2},
                {"container_path": "/img", "image": {"image": vol}},
            ],
            "linux": {"security_context": {"privileged": true}},
        }),
    ));
    ok(&crictl(&socket, &["start", &ctr]));

    let file = shared.join("inner/file");
    let mut seen = String::new();
    for _ in 0..50 {
        seen = std::fs::read_to_string(&file).unwrap_or_default();
        if seen == "hello\n" {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(seen, "hello\n", "the host never saw the container's mount");
    let exec = |cmd: &str| ok(&crictl(&socket, &["exec", "-s", &ctr, "sh", "-c", cmd]));
    assert_eq!(exec("cat /img/data/hello.txt"), "hello");
    assert_eq!(exec("cat /data/top.txt"), "from the host");
    let line = exec("grep ' /img ' /proc/mounts");
    assert!(line.contains("ro,") && line.contains("noexec"), "{line}");

    // A copy out of the stopped container mounts both again, without propagation.
    ok(&crictl(&socket, &["stop", "-t", "1", &ctr]));
    let api = common::api::Service::start(&setup.sb, &["--timeout", "0"]);
    for (path, text) in [
        ("/img/data/hello.txt", "hello\n"),
        ("/data/top.txt", "from the host\n"),
    ] {
        let (body, head) = common::api::curl(
            &api.socket,
            &[&format!("/containers/{ctr}/archive?path={path}")],
        );
        assert!(head.contains(" 200 "), "{path}: {head}\n{body}");
        assert!(body.contains(text), "{path}: {body:?}");
    }
    drop(api);
    ok(&crictl(&socket, &["rm", &ctr]));
    drop(setup);
    drop(host);
}

#[test]
fn crictl_applies_a_localhost_seccomp_profile() {
    if !ready() {
        return;
    }
    let setup = start();
    let (socket, dir) = (setup.serve.socket.clone(), setup.dir.clone());
    let deny_mkdir = dir.join("deny-mkdir.json");
    std::fs::write(
        &deny_mkdir,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["mkdir","mkdirat"],"action":"SCMP_ACT_ERRNO","errnoRet":1}]}"#,
    )
    .unwrap();
    let localhost = |path: &Path| serde_json::json!({"profile_type": 2, "localhost_ref": path.display().to_string()});
    let sleeper = ["sh", "-c", "mkdir /tmp/a 2>&1; exec sleep 300"];
    let (_, ctr) = run_container(
        &setup,
        "seccomp-a",
        serde_json::json!({"security_context": {"seccomp": localhost(&deny_mkdir)}}),
        &sleeper,
    )
    .unwrap();
    let mut logs = String::new();
    for _ in 0..50 {
        logs = stdout(&crictl(&socket, &["logs", &ctr]));
        if logs.contains("Operation not permitted") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert!(logs.contains("Operation not permitted"), "{logs}");
    let denied = crictl(&socket, &["exec", "-s", &ctr, "mkdir", "/tmp/b"]);
    assert!(!denied.status.success());
    assert!(
        format!("{}{}", stdout(&denied), stderr(&denied)).contains("Operation not permitted"),
        "{}",
        stderr(&denied)
    );
    ok(&crictl(&socket, &["exec", "-s", &ctr, "touch", "/tmp/c"]));
    // Streamed, and on a terminal (as `kubectl exec` and `kubectl exec -it` run them).
    let streamed = crictl(&socket, &["exec", &ctr, "mkdir", "/tmp/d"]);
    assert!(!streamed.status.success());
    assert!(
        format!("{}{}", stdout(&streamed), stderr(&streamed)).contains("Operation not permitted"),
        "{}",
        stderr(&streamed)
    );
    let (mut exec, mut term) = on_terminal(
        crictl_command(&socket, &["exec", "-it", &ctr, "sh"]),
        30,
        100,
    );
    term.write_all(b"mkdir /tmp/e || echo denied-$((6*7))\r")
        .unwrap();
    let seen = read_until(&mut term, "denied-42", Duration::from_secs(10));
    assert!(seen.contains("Operation not permitted"), "{seen:?}");
    term.write_all(b"exit\r").unwrap();
    assert_eq!(
        wait_with_timeout(&mut exec, Duration::from_secs(10)),
        Some(0)
    );

    // Without no_new_privs the profile applies before the user switch, as with runc.
    let deny_switch = dir.join("deny-switch.json");
    std::fs::write(
        &deny_switch,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["setresuid","setresgid","setgroups"],"action":"SCMP_ACT_ERRNO","errnoRet":1}]}"#,
    )
    .unwrap();
    let as_user = |no_new_privs: bool| {
        serde_json::json!({"security_context": {
            "seccomp": localhost(&deny_switch),
            "run_as_user": {"value": 1000},
            "no_new_privs": no_new_privs,
        }})
    };
    let err = run_container(&setup, "seccomp-b", as_user(false), &["sleep", "300"]).unwrap_err();
    assert!(
        err.contains("seccomp profile") && err.contains("setresuid"),
        "{err}"
    );
    run_container(&setup, "seccomp-c", as_user(true), &["sleep", "300"]).unwrap();

    let err = run_container(
        &setup,
        "seccomp-d",
        serde_json::json!({"security_context": {"seccomp": localhost(Path::new("/nonexistent.json"))}}),
        &["sleep", "300"],
    )
    .unwrap_err();
    assert!(err.contains("cannot read the seccomp profile"), "{err}");
    drop(setup);
}

#[test]
fn crictl_applies_apparmor_profiles() {
    if !ready() {
        return;
    }
    let enabled = std::fs::read_to_string("/sys/module/apparmor/parameters/enabled")
        .is_ok_and(|v| v.starts_with('Y'));
    if !enabled {
        eprintln!("skipped: AppArmor is off");
        return;
    }
    let setup = start();
    let (socket, dir) = (setup.serve.socket.clone(), setup.dir.clone());

    /// A loaded test profile, unloaded at the end, also on failure.
    struct Loaded(std::path::PathBuf);
    impl Drop for Loaded {
        fn drop(&mut self) {
            let _ = Command::new("sudo")
                .args(["-n", "apparmor_parser", "-R"])
                .arg(&self.0)
                .status();
        }
    }
    let file = dir.join("podbag-test-deny-tmp");
    std::fs::write(
        &file,
        "profile podbag-test-deny-tmp flags=(attach_disconnected) {\n  file,\n  signal,\n  \
         capability,\n  network,\n  umount,\n  deny /tmp/** w,\n}\n",
    )
    .unwrap();
    let loaded = Command::new("sudo")
        .args(["-n", "apparmor_parser", "-r"])
        .arg(&file)
        .status()
        .unwrap();
    assert!(loaded.success());
    let _loaded = Loaded(file);

    let looping = [
        "sh",
        "-c",
        "trap \"exit 0\" TERM; while :; do sleep 1; done",
    ];
    let apparmor = |t: i32, r: &str| serde_json::json!({"security_context": {"apparmor": {"profile_type": t, "localhost_ref": r}}});
    let label = |ctr: &str, file: &str| ok(&crictl(&socket, &["exec", "-s", ctr, "cat", file]));
    // Without a profile of its own, a container keeps podbag's label: `unconfined`, or a
    // profile in unconfined mode (`podbag-dev (unconfined)` in the test VM).
    let unconfined = |l: String| l == "unconfined" || l.ends_with(" (unconfined)");
    let stops_at_once = |ctr: &str| {
        let start = std::time::Instant::now();
        ok(&crictl(&socket, &["stop", "-t", "20", ctr]));
        let took = start.elapsed();
        assert!(took < std::time::Duration::from_secs(5), "{took:?}");
    };

    let (_, ctr) = run_container(&setup, "aa-default", serde_json::json!({}), &looping).unwrap();
    assert_eq!(
        label(&ctr, "/proc/1/attr/current"),
        "podbag-default (enforce)"
    );
    assert_eq!(
        label(&ctr, "/proc/self/attr/current"),
        "podbag-default (enforce)"
    );
    stops_at_once(&ctr);

    let (_, ctr) = run_container(
        &setup,
        "aa-local",
        apparmor(2, "podbag-test-deny-tmp"),
        &looping,
    )
    .unwrap();
    let denied = crictl(&socket, &["exec", "-s", &ctr, "touch", "/tmp/x"]);
    assert!(!denied.status.success());
    assert!(
        format!("{}{}", stdout(&denied), stderr(&denied)).contains("Permission denied"),
        "{}",
        stderr(&denied)
    );
    stops_at_once(&ctr);

    let (_, ctr) = run_container(&setup, "aa-none", apparmor(1, ""), &looping).unwrap();
    assert!(unconfined(label(&ctr, "/proc/1/attr/current")));

    // Privileged containers run without AppArmor unless they name a profile.
    let (_, ctr) = run_container(
        &setup,
        "aa-privileged",
        serde_json::json!({"security_context": {"privileged": true}}),
        &looping,
    )
    .unwrap();
    assert!(unconfined(label(&ctr, "/proc/1/attr/current")));

    let err = run_container(
        &setup,
        "aa-missing",
        apparmor(2, "podbag-test-missing"),
        &looping,
    )
    .unwrap_err();
    assert!(err.contains("is not loaded"), "{err}");
    drop(setup);
}

#[test]
fn crictl_picks_a_runtime_handler_per_pod() {
    if !ready() {
        return;
    }
    let sb = Sandbox::new();
    let file = handlers_file(
        &sb,
        serde_json::json!({"handlers": [{"name": "alias", "kind": "podbag"}]}),
    );
    let setup = start_with(sb, &["--runtime-handlers", &file]);
    let socket = setup.serve.socket.clone();
    let info: serde_json::Value =
        serde_json::from_str(&ok(&crictl(&socket, &["info", "-o", "json"]))).unwrap();
    let names: Vec<&str> = info["runtimeHandlers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| h["name"].as_str().unwrap_or(""))
        .collect();
    assert_eq!(names, ["", "alias"]);
    let (pod, _) = pod_on(&setup, "alias", "a-1", |c| {
        c["metadata"]["name"] = "a".into();
    });
    let status: serde_json::Value =
        serde_json::from_str(&ok(&crictl(&socket, &["inspectp", &pod]))).unwrap();
    assert_eq!(status["status"]["runtimeHandler"], "alias");
    let listed = ok(&crictl(&socket, &["pods", "-o", "json"]));
    assert!(listed.contains(r#""runtimeHandler": "alias""#), "{listed}");
    let (refused, _) = runp(&setup, "nope", "b-1", |c| {
        c["metadata"]["name"] = "b".into();
    });
    assert!(!refused.status.success());
    let why = stderr(&refused);
    assert!(
        why.contains("no runtime handler") && why.contains("nope"),
        "{why}"
    );
    drop(setup);
}

/// The packaged runc (Ubuntu's is in /usr/sbin); another one in PATH only as a fallback.
fn runc() -> Option<String> {
    if let Ok(path) = std::env::var("PODBAG_TEST_RUNC") {
        return Some(path);
    }
    for path in ["/usr/sbin/runc", "/usr/bin/runc"] {
        if std::path::Path::new(path).exists() {
            return Some(path.to_string());
        }
    }
    let out = Command::new("which").arg("runc").output().ok()?;
    let path = stdout(&out);
    (out.status.success() && path.starts_with('/')).then_some(path)
}

/// `start_with` in `sb` with two OCI handlers: `runc` (runc behind a wrapper that logs each
/// call to the returned file: proof of what went through the runtime) and `broken`
/// (`/bin/false`). Also runc's path. None (and a note) without runc.
fn start_oci(sb: Sandbox) -> Option<(Setup, String, PathBuf)> {
    let Some(runc) = runc() else {
        eprintln!("skipped: runc is not installed");
        return None;
    };
    let dir = cri_dir(&sb);
    std::fs::create_dir_all(&dir).unwrap();
    let calls = dir.join("runc-calls.log");
    let wrapper = dir.join("runc-logged");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\necho \"$*\" >> {}\nexec {runc} \"$@\"\n",
            calls.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let file = handlers_file(
        &sb,
        serde_json::json!({"handlers": [
            {"name": "runc", "kind": "oci", "path": wrapper},
            {"name": "broken", "kind": "oci", "path": "/bin/false"}
        ]}),
    );
    let setup = start_with(sb, &["--runtime-handlers", &file]);
    Some((setup, runc, calls))
}

/// A container configuration on the setup's image (`GREETING=hello` in its environment).
fn oci_ctr(image: &str, name: &str, command: &[&str], tty: bool) -> serde_json::Value {
    serde_json::json!({
        "metadata": {"name": name},
        "image": {"image": image},
        "command": command,
        "envs": [{"key": "GREETING", "value": "hello"}],
        "log_path": format!("{name}/0.log"),
        "tty": tty
    })
}

fn mounted(id: &str) -> bool {
    std::fs::read_to_string("/proc/self/mountinfo")
        .unwrap()
        .lines()
        .any(|l| l.contains(id))
}

/// Wait up to 10 s for `what`.
fn wait_for(what: &dyn Fn() -> bool) -> bool {
    for _ in 0..100 {
        if what() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

#[test]
fn crictl_runs_containers_with_an_oci_runtime() {
    if !ready() {
        return;
    }
    let Some((setup, runc, calls)) = start_oci(Sandbox::new()) else {
        return;
    };
    let (socket, dir, image) = (
        setup.serve.socket.clone(),
        setup.dir.clone(),
        setup.image.clone(),
    );
    let cri = |args: &[&str]| crictl(&socket, args);
    let inspect = |ctr: &str| -> serde_json::Value {
        serde_json::from_str(&ok(&cri(&["inspect", "-o", "json", ctr]))).unwrap()
    };
    let runc_list = |root: &str| {
        ok(&Command::new("sudo")
            .args(["-n", &runc, "--root", root, "list", "-q"])
            .output()
            .unwrap())
    };
    let new_ctr = |pod: &str, pod_json: &Path, config: serde_json::Value| {
        ok(&create(&setup, pod, pod_json, config))
    };

    // 1. A pod on runc, and a container that runs.
    let (pod, pod_json) = pod_on(&setup, "runc", "oci-1", |c| {
        c["metadata"]["name"] = "oci".into();
    });
    let first = new_ctr(
        &pod,
        &pod_json,
        oci_ctr(
            &image,
            "first",
            &[
                "sh",
                "-c",
                "trap 'exit 143' TERM; echo started; sleep 300 & wait",
            ],
            false,
        ),
    );
    ok(&cri(&["start", &first]));

    // 2. The runtime made it; the keeper is its parent.
    let info = inspect(&first);
    assert_eq!(info["info"]["config"]["oci"]["handler"], "runc", "{info}");
    let pid = info["info"]["pid"].as_u64().unwrap();
    assert!(pid > 0);
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
    let after_name = &stat[stat.rfind(')').unwrap() + 2..];
    let ppid = after_name.split(' ').nth(1).unwrap();
    let parent = std::fs::read_to_string(format!("/proc/{ppid}/cmdline")).unwrap();
    assert!(parent.contains("__keeper"), "{parent:?}");

    // 3. The runtime knows it.
    let root = info["info"]["config"]["oci"]["root"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(runc_list(&root).contains(&first), "{}", runc_list(&root));

    // 4. Its output reaches the logs.
    wait_for(&|| stdout(&cri(&["logs", &first])).contains("started"));
    let logs = stdout(&cri(&["logs", &first]));
    assert_eq!(logs, "started");
    let log_file = std::fs::read_to_string(dir.join("logs/first/0.log")).unwrap();
    assert!(log_file.contains(" stdout F started\n"), "{log_file}");

    // 5. Its root is mounted on the host while it runs.
    assert!(mounted(&first));

    // Exec: direct, streamed, with a timeout, and under the exec helper.
    assert_eq!(
        ok(&cri(&["exec", "-s", &first, "sh", "-c", "echo $GREETING"])),
        "hello"
    );
    let streamed = cri(&["exec", &first, "sh", "-c", "echo out; exit 3"]);
    assert_eq!(stdout(&streamed), "out");
    assert!(
        stderr(&streamed).contains("command terminated with exit code 3"),
        "{}",
        stderr(&streamed)
    );
    let late = cri(&["exec", "-s", "--timeout", "1", &first, "sleep", "47"]);
    assert!(!late.status.success());
    assert!(
        stderr(&late).contains("timed out") || stderr(&late).contains("DeadlineExceeded"),
        "{}",
        stderr(&late)
    );
    std::thread::sleep(std::time::Duration::from_secs(1));
    let left = Command::new("pgrep")
        .args(["-f", "sleep 47"])
        .output()
        .unwrap();
    assert_eq!(stdout(&left), "", "the timed-out command still runs");
    let slow = {
        let socket = socket.clone();
        let first = first.clone();
        std::thread::spawn(move || crictl(&socket, &["exec", "-s", &first, "sleep", "5"]))
    };
    let mut sleeper = String::new();
    for _ in 0..50 {
        let found = Command::new("pgrep")
            .args(["-xf", "sleep 5"])
            .output()
            .unwrap();
        sleeper = stdout(&found);
        if !sleeper.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let sleeper = sleeper
        .lines()
        .next()
        .expect("the exec's sleep 5 runs")
        .to_string();
    let stat = std::fs::read_to_string(format!("/proc/{sleeper}/stat")).unwrap();
    let ppid = stat[stat.rfind(')').unwrap() + 2..]
        .split(' ')
        .nth(1)
        .unwrap()
        .to_string();
    let parent = std::fs::read_to_string(format!("/proc/{ppid}/cmdline")).unwrap();
    assert!(parent.contains("__exec"), "{parent:?}");
    ok(&slow.join().unwrap());

    // Resources: an update through the runtime; statistics from its cgroup.
    ok(&cri(&["update", "--memory", "67108864", &first]));
    let cgroup = inspect(&first)["info"]["cgroup"]
        .as_str()
        .unwrap()
        .to_string();
    let max = std::fs::read_to_string(format!("{cgroup}/memory.max")).unwrap();
    assert_eq!(max.trim(), "67108864");
    let stats: serde_json::Value =
        serde_json::from_str(&ok(&cri(&["stats", "-o", "json", "--id", &first]))).unwrap();
    let working_set = &stats["stats"][0]["memory"]["workingSetBytes"]["value"];
    assert!(
        working_set
            .as_str()
            .map_or(working_set.as_u64(), |s| s.parse().ok())
            > Some(0),
        "{stats}"
    );

    // 6. A container that ends at once: its code arrives.
    let quick = new_ctr(
        &pod,
        &pod_json,
        oci_ctr(&image, "quick", &["sh", "-c", "exit 7"], false),
    );
    ok(&cri(&["start", &quick]));
    assert!(
        wait_for(&|| {
            let s = inspect(&quick);
            s["status"]["state"] == "CONTAINER_EXITED" && s["status"]["exitCode"] == 7
        }),
        "{}",
        inspect(&quick)
    );

    // 7. A terminal.
    let tty = new_ctr(
        &pod,
        &pod_json,
        oci_ctr(&image, "tty", &["sh", "-c", "tty; exec sleep 300"], true),
    );
    ok(&cri(&["start", &tty]));
    assert!(
        wait_for(&|| stdout(&cri(&["logs", &tty])).contains("/dev/pts/0")),
        "{}",
        stdout(&cri(&["logs", &tty]))
    );

    // The runtime's processes start with no signal blocked or ignored (the keeper ignores
    // some, the exec helper blocks some).
    let signals = |status: &str| -> Vec<String> {
        status
            .lines()
            .filter(|l| l.starts_with("SigBlk:") || l.starts_with("SigIgn:"))
            .map(str::to_string)
            .collect()
    };
    let clean = ["SigBlk:\t0000000000000000", "SigIgn:\t0000000000000000"];
    let init = ok(&cri(&["exec", "-s", &tty, "cat", "/proc/1/status"]));
    assert_eq!(signals(&init), clean, "{init}");
    let own = ok(&cri(&["exec", "-s", &tty, "cat", "/proc/self/status"]));
    assert_eq!(signals(&own), clean, "{own}");

    // 8. Stop (the signal goes through the runtime) and removal.
    ok(&cri(&["stop", "-t", "5", &first]));
    let stopped = inspect(&first);
    assert_eq!(stopped["status"]["state"], "CONTAINER_EXITED", "{stopped}");
    assert_eq!(stopped["status"]["exitCode"], 143, "{stopped}");
    ok(&cri(&["rm", &first]));
    assert!(!runc_list(&root).contains(&first));
    assert!(!mounted(&first));

    // RuntimeDefault seccomp: the runtime loads podbag's profile; without it, no filter.
    let mut filtered = oci_ctr(&image, "filtered", &["sleep", "300"], false);
    filtered["linux"] = serde_json::json!({"security_context": {"seccomp": {"profile_type": 0}}});
    let filtered = new_ctr(&pod, &pod_json, filtered);
    ok(&cri(&["start", &filtered]));
    let status = ok(&cri(&["exec", "-s", &filtered, "cat", "/proc/1/status"]));
    assert!(status.contains("Seccomp:\t2\n"), "{status}");
    let unfiltered = ok(&cri(&["exec", "-s", &tty, "cat", "/proc/1/status"]));
    assert!(unfiltered.contains("Seccomp:\t0\n"), "{unfiltered}");
    let unshare = cri(&["exec", "-s", &filtered, "unshare", "-n", "true"]);
    assert!(!unshare.status.success());
    let why = format!("{}{}", stdout(&unshare), stderr(&unshare));
    assert!(why.contains("Operation not permitted"), "{why}");

    // 9. A pod that shares one PID namespace: its containers join it.
    let (shared, shared_json) = pod_on(&setup, "runc", "shared-1", |c| {
        c["metadata"]["name"] = "shared".into();
        c["linux"]["security_context"]["namespace_options"]["pid"] = 0.into();
    });
    let member = new_ctr(
        &shared,
        &shared_json,
        oci_ctr(&image, "member", &["sleep", "300"], false),
    );
    ok(&cri(&["start", &member]));
    let one = ok(&cri(&["exec", "-s", &member, "cat", "/proc/1/cmdline"]));
    assert!(one.contains("__pause"), "{one:?}");

    // 10. A runtime that fails: the start fails and names it; nothing stays mounted.
    let (broken_pod, broken_json) = pod_on(&setup, "broken", "broken-1", |c| {
        c["metadata"]["name"] = "broken".into();
    });
    let doomed = new_ctr(
        &broken_pod,
        &broken_json,
        oci_ctr(&image, "doomed", &["true"], false),
    );
    let failed = cri(&["start", &doomed]);
    assert!(!failed.status.success());
    assert!(stderr(&failed).contains("broken"), "{}", stderr(&failed));
    let status = inspect(&doomed);
    assert_eq!(status["status"]["reason"], "StartError", "{status}");
    assert!(!mounted(&doomed));

    // 11. Removing every pod leaves the runtime nothing. (The server goes first; the
    // sandbox, with the call log, stays to the end.)
    let Setup { serve, .. } = setup;
    drop(serve);
    assert_eq!(runc_list(&root), "");
    assert!(!mounted(&tty) && !mounted(&member));

    // Every step went through runc: start, signals, exec, updates and removal.
    let log = std::fs::read_to_string(&calls).unwrap();
    let missing: Vec<&str> = [
        "create --bundle",
        "start ",
        "kill ",
        "exec --detach",
        "update --resources",
        "delete --force",
    ]
    .into_iter()
    .filter(|call| {
        !log.lines()
            .any(|l| l.contains(&format!("--log-format json {call}")))
    })
    .collect();
    assert!(missing.is_empty(), "runc never ran {missing:?}:\n{log}");
}

/// An OCI runtime's containers with the other features: a Localhost seccomp profile,
/// AppArmor profiles, a Bidirectional mount, an image volume, and attach to a terminal.
#[test]
fn crictl_runs_oci_containers_with_profiles_mounts_and_a_terminal() {
    if !ready() {
        return;
    }
    let sb = Sandbox::new();
    let dir = cri_dir(&sb);
    let (shared, private) = (dir.join("shared"), dir.join("private"));
    // Dropped after the setup: the server (and its containers) go first.
    let mut host = HostMounts(Vec::new());
    host.bind(&shared, "--make-shared");
    host.bind(&private, "--make-private");
    let Some((setup, _, calls)) = start_oci(sb) else {
        return;
    };
    let socket = setup.serve.socket.clone();
    let cri = |args: &[&str]| crictl(&socket, args);
    let vol = volume_image(&setup);
    let (pod, pod_json) = pod_on(&setup, "runc", "mix-1", |c| {
        c["metadata"]["name"] = "mix".into();
        c["linux"]["security_context"]["privileged"] = true.into();
    });
    let looping = [
        "sh",
        "-c",
        "trap \"exit 0\" TERM; while :; do sleep 1; done",
    ];
    // A container with `extra` settings: its ID, or the error output of the failed step.
    let run = |name: &str, command: &[&str], extra: serde_json::Value| {
        let mut config = oci_ctr(&setup.image, name, command, false);
        for (key, value) in extra.as_object().unwrap() {
            config[key] = value.clone();
        }
        let out = create(&setup, &pod, &pod_json, config);
        if !out.status.success() {
            return Err(stderr(&out));
        }
        let id = stdout(&out);
        let out = cri(&["start", &id]);
        if !out.status.success() {
            return Err(stderr(&out));
        }
        Ok(id)
    };
    let exec = |ctr: &str, cmd: &str| {
        let out = cri(&["exec", "-s", ctr, "sh", "-c", cmd]);
        format!("{}{}", stdout(&out), stderr(&out))
    };

    // A Localhost seccomp profile: the runtime gets it; mkdir is refused, in the
    // container's first process and in an exec.
    let deny_mkdir = dir.join("deny-mkdir.json");
    std::fs::write(
        &deny_mkdir,
        r#"{"defaultAction":"SCMP_ACT_ALLOW","syscalls":[{"names":["mkdir","mkdirat"],"action":"SCMP_ACT_ERRNO","errnoRet":1}]}"#,
    )
    .unwrap();
    let profiled = run(
        "seccomp",
        &["sh", "-c", "mkdir /tmp/a 2>&1; exec sleep 300"],
        serde_json::json!({"linux": {"security_context": {"seccomp":
            {"profile_type": 2, "localhost_ref": deny_mkdir.display().to_string()}}}}),
    )
    .unwrap();
    assert!(
        wait_for(&|| stdout(&cri(&["logs", &profiled])).contains("Operation not permitted")),
        "{}",
        stdout(&cri(&["logs", &profiled]))
    );
    let denied = exec(&profiled, "mkdir /tmp/b; echo rc=$?");
    assert!(
        denied.contains("Operation not permitted") && denied.contains("rc=1"),
        "{denied}"
    );
    assert_eq!(exec(&profiled, "touch /tmp/c; echo rc=$?"), "rc=0");
    let status = exec(&profiled, "cat /proc/1/status");
    assert!(status.contains("Seccomp:\t2\n"), "{status}");

    // AppArmor (where it is on): RuntimeDefault is podbag's profile, Localhost a loaded one;
    // the container's first process and its execs run under it.
    let apparmor = std::fs::read_to_string("/sys/module/apparmor/parameters/enabled")
        .is_ok_and(|v| v.starts_with('Y'));
    if apparmor {
        /// A loaded test profile, unloaded at the end, also on failure.
        struct Loaded(PathBuf);
        impl Drop for Loaded {
            fn drop(&mut self) {
                let _ = Command::new("sudo")
                    .args(["-n", "apparmor_parser", "-R"])
                    .arg(&self.0)
                    .status();
            }
        }
        let file = dir.join("podbag-test-oci-deny-tmp");
        std::fs::write(
            &file,
            "profile podbag-test-oci-deny-tmp flags=(attach_disconnected) {\n  file,\n  signal,\n  \
             capability,\n  network,\n  umount,\n  deny /tmp/** w,\n}\n",
        )
        .unwrap();
        let loaded = Command::new("sudo")
            .args(["-n", "apparmor_parser", "-r"])
            .arg(&file)
            .status()
            .unwrap();
        assert!(loaded.success());
        let _loaded = Loaded(file);
        let profile = |t: i32, r: &str| {
            serde_json::json!({"linux": {"security_context": {"apparmor":
                {"profile_type": t, "localhost_ref": r}}}})
        };
        let default = run("aa-default", &looping, profile(0, "")).unwrap();
        assert_eq!(
            exec(&default, "cat /proc/1/attr/current"),
            "podbag-default (enforce)"
        );
        assert_eq!(
            exec(&default, "cat /proc/self/attr/current"),
            "podbag-default (enforce)"
        );
        let local = run("aa-local", &looping, profile(2, "podbag-test-oci-deny-tmp")).unwrap();
        assert_eq!(
            exec(&local, "cat /proc/1/attr/current"),
            "podbag-test-oci-deny-tmp (enforce)"
        );
        let touched = exec(&local, "touch /tmp/x; echo rc=$?");
        assert!(touched.contains("Permission denied"), "{touched}");
        // runc's `kill` (labelled `runc` on Ubuntu) reaches a confined container: the stop
        // signal ends it at once.
        for ctr in [&default, &local] {
            let started = Instant::now();
            ok(&cri(&["stop", "-t", "20", ctr]));
            let took = started.elapsed();
            assert!(took < Duration::from_secs(5), "{ctr}: {took:?}");
        }
        let missing = run("aa-missing", &looping, profile(2, "podbag-test-missing")).unwrap_err();
        assert!(missing.contains("is not loaded"), "{missing}");
    } else {
        eprintln!("AppArmor is off: its checks are skipped");
    }

    // A Bidirectional mount: the container's mount below it reaches the host; a source
    // that is not shared is refused; nothing the runtime mounts on the root leaks out.
    let bidir = |name: &str, host_path: &Path, command: &[&str]| {
        run(
            name,
            command,
            serde_json::json!({
                "mounts": [{"container_path": "/data", "host_path": host_path, "propagation": 2}],
                "linux": {"security_context": {"privileged": true}}
            }),
        )
    };
    let writer = bidir(
        "writer",
        &shared,
        &[
            "sh",
            "-c",
            "mkdir -p /data/inner && mount -t tmpfs tmpfs /data/inner && echo hello >/data/inner/file && exec sleep 300",
        ],
    )
    .unwrap();
    let file = shared.join("inner/file");
    assert!(
        wait_for(&|| std::fs::read_to_string(&file).unwrap_or_default() == "hello\n"),
        "the host never saw the container's mount"
    );
    let info = std::fs::read_to_string("/proc/self/mountinfo").unwrap();
    let point = |l: &str| l.split(' ').nth(4).unwrap_or("").to_string();
    let roots: Vec<String> = info
        .lines()
        .filter(|l| l.contains(" - overlay ") && l.contains(&writer))
        .map(point)
        .collect();
    assert!(!roots.is_empty(), "the root is mounted on the host: {info}");
    let leaked: Vec<&str> = info
        .lines()
        .filter(|l| {
            let p = point(l);
            roots.iter().any(|r| p.starts_with(&format!("{r}/")))
        })
        .collect();
    assert!(leaked.is_empty(), "{leaked:?}");
    let blocked = bidir("blocked", &private, &["sleep", "300"]).unwrap_err();
    assert!(blocked.contains("which is not shared"), "{blocked}");
    ok(&cri(&["stop", "-t", "1", &writer]));
    ok(&cri(&["rm", &writer]));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello\n");

    // An image volume: podbag mounts it on the host, read-only and noexec, and the runtime
    // binds it; its mounts go with the container.
    let img = run(
        "img",
        &["sleep", "300"],
        serde_json::json!({"mounts": [
            {"container_path": "/img", "image": {"image": vol}},
            {"container_path": "/hello", "image": {"image": vol}, "image_sub_path": "data/hello.txt"}
        ]}),
    )
    .unwrap();
    assert_eq!(exec(&img, "cat /img/data/hello.txt"), "hello");
    assert_eq!(exec(&img, "cat /hello"), "hello");
    let touched = exec(&img, "touch /img/x 2>&1; echo rc=$?");
    assert!(touched.contains("Read-only file system"), "{touched}");
    let ran = exec(&img, "/img/data/run.sh; echo rc=$?");
    assert!(ran.contains("rc=126"), "{ran}");
    let line = exec(&img, "grep ' /img ' /proc/mounts");
    assert!(line.contains("ro,") && line.contains("noexec"), "{line}");
    ok(&cri(&["stop", "-t", "1", &img]));
    ok(&cri(&["rm", &img]));
    assert!(!mounted(&img));

    // Attach to a terminal: input, size changes and output; leaving keeps it running.
    let mut term_config = oci_ctr(&setup.image, "term", &["sh"], true);
    term_config["stdin"] = true.into();
    term_config["stdin_once"] = true.into();
    let term_ctr = ok(&create(&setup, &pod, &pod_json, term_config));
    ok(&cri(&["start", &term_ctr]));
    let (mut child, mut term) = on_terminal(
        crictl_command(&socket, &["attach", "-it", &term_ctr]),
        30,
        100,
    );
    term.write_all(b"\r").unwrap();
    read_until(&mut term, "# ", Duration::from_secs(10));
    term.write_all(b"echo hi-$((6*7))\r").unwrap();
    read_until(&mut term, "hi-42", Duration::from_secs(10));
    term.write_all(b"stty size\r").unwrap();
    read_until(&mut term, "30 100", Duration::from_secs(10));
    child.kill().unwrap();
    let _ = child.wait();
    drop(term);
    std::thread::sleep(Duration::from_secs(1));
    let inspect = ok(&cri(&["inspect", &term_ctr]));
    assert!(inspect.contains("CONTAINER_RUNNING"), "{inspect}");
    let (mut child, mut term) = on_terminal(
        crictl_command(&socket, &["attach", "-it", &term_ctr]),
        40,
        120,
    );
    term.write_all(b"stty size; echo back-$((6*7))\r").unwrap();
    let seen = read_until(&mut term, "back-42", Duration::from_secs(10));
    assert!(seen.contains("40 120"), "{seen:?}");
    term.write_all(b"exit\r").unwrap();
    assert_eq!(
        wait_with_timeout(&mut child, Duration::from_secs(10)),
        Some(0)
    );
    assert!(
        wait_for(&|| ok(&cri(&["inspect", &term_ctr])).contains("CONTAINER_EXITED")),
        "{}",
        ok(&cri(&["inspect", &term_ctr]))
    );

    // All of it went through runc.
    let log = std::fs::read_to_string(&calls).unwrap();
    for ctr in [&profiled, &writer, &img, &term_ctr] {
        assert!(
            log.lines()
                .any(|l| l.contains("create --bundle") && l.contains(ctr.as_str())),
            "{ctr}: {log}"
        );
    }
    drop(setup);
    drop(host);
}
