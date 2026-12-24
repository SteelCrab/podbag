#![cfg(target_os = "linux")]
//! `podbag checkpoint`: a running container is saved, and goes on. `podbag restore`: a
//! stopped container goes on from there. And `podbag checkpoint check`. The saves and
//! restores need root and CRIU (`dev/ci/setup-cri.sh` installs it).

mod common;
use common::*;
use serde_json::Value;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

/// For what takes a moment, on a busy host too.
const LIMIT: Duration = Duration::from_secs(60);

const IMAGE: &str = "checkpoint-fixture:local";

/// Prints a number that only the memory of the shell knows.
const COUNT: &str = "i=0; while :; do i=$((i+1)); echo $i; sleep 0.05; done";

/// [`COUNT`] without other programs: a pause can stop a shell while it starts one, and a
/// container that is paused like that is not saved.
const COUNT_ALONE: &str =
    "mkfifo /f; exec 3<>/f; i=0; while :; do i=$((i+1)); echo $i; read -t 1 x <&3; done";

fn ready() -> bool {
    if !root_mode() {
        eprintln!("skipped: only root can checkpoint (PODBAG_TEST_ROOT=1)");
        return false;
    }
    let criu = Command::new("sudo")
        .args(["-n", "criu", "--version"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !criu {
        eprintln!("skipped: criu is not installed");
    }
    criu
}

fn podbag(sb: &Sandbox, args: &[&str]) -> Output {
    sb.podbag().args(args).output().unwrap()
}

fn ok(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(out));
    stdout(out)
}

/// A sandbox with an image: a checkpoint needs a container of one.
fn sandbox() -> Sandbox {
    let sb = Sandbox::new();
    let tar = sb.tmp.path().join("image.tar");
    ok(&Command::new("tar")
        .args(["-C", &rootfs(), "-cf"])
        .arg(&tar)
        .arg(".")
        .output()
        .unwrap());
    ok(&podbag(
        &sb,
        &["image", "import", tar.to_str().unwrap(), IMAGE],
    ));
    sb
}

/// `run -d --name <name> <options...> <image> sh -c <script>`.
fn start(sb: &Sandbox, name: &str, options: &[&str], script: &str) {
    let mut args = vec!["run", "-d", "--name", name];
    args.extend_from_slice(options);
    args.extend_from_slice(&[IMAGE, "sh", "-c", script]);
    ok(&podbag(sb, &args));
}

fn inspect(sb: &Sandbox, c: &str) -> Value {
    serde_json::from_str(&ok(&podbag(sb, &["inspect", c]))).unwrap()
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The last number of a [`COUNT`] container.
fn count(sb: &Sandbox, c: &str) -> u64 {
    let logs = ok(&podbag(sb, &["logs", c]));
    logs.lines().last().map_or(0, |n| n.parse().unwrap())
}

/// The container goes on: it counts up, and never started again from 1.
fn counts_on(sb: &Sandbox, c: &str) {
    let now = count(sb, c);
    wait_until("the container does not go on", || count(sb, c) > now + 2);
    let logs = ok(&podbag(sb, &["logs", c]));
    assert_eq!(logs.lines().filter(|l| *l == "1").count(), 1);
}

/// As root: the files are root's.
fn sudo(args: &[&str]) -> Output {
    Command::new("sudo").arg("-n").args(args).output().unwrap()
}

fn folder(sb: &Sandbox, c: &str) -> PathBuf {
    let id = inspect(sb, c)["id"].as_str().unwrap().to_string();
    sb.data().join("containers").join(id)
}

/// The files of a save in the container's folder.
fn saved(folder: &Path) -> Vec<String> {
    let names = ok(&sudo(&["ls", folder.to_str().unwrap()]));
    names
        .lines()
        .filter(|n| n.starts_with("checkpoint"))
        .map(String::from)
        .collect()
}

fn exists(path: &Path) -> bool {
    sudo(&["test", "-e", path.to_str().unwrap()])
        .status
        .success()
}

/// What names one archive: a new one has another inode and time.
fn identity(folder: &Path) -> String {
    let archive = folder.join("checkpoint.tar");
    ok(&sudo(&[
        "stat",
        "-c",
        "%i %s %y %a %U",
        archive.to_str().unwrap(),
    ]))
}

fn names(folder: &Path) -> Vec<String> {
    let archive = folder.join("checkpoint.tar");
    let list = ok(&sudo(&["tar", "-tf", archive.to_str().unwrap()]));
    list.lines()
        .map(|n| n.trim_start_matches("./").to_string())
        .collect()
}

/// `podbag.json` of the archive: what podbag itself needs for a restore.
fn podbag_json(folder: &Path) -> Value {
    let archive = folder.join("checkpoint.tar");
    let names = ok(&sudo(&["tar", "-tf", archive.to_str().unwrap()]));
    let name = names.lines().find(|n| n.ends_with("podbag.json")).unwrap();
    let json = sudo(&["tar", "-xOf", archive.to_str().unwrap(), name]);
    serde_json::from_str(&ok(&json)).unwrap()
}

/// CRIU after `first`, a line of shell. Returns the path for `PODBAG_CRIU`.
fn criu_after(sb: &Sandbox, name: &str, first: &str) -> String {
    let path = sb.tmp.path().join(name);
    let script = format!("#!/bin/sh\n{first}\nexec criu \"$@\"\n");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path.display().to_string()
}

/// A CRIU that does not start while the file `hold` is there. Returns its path and `hold`.
fn held_criu(sb: &Sandbox) -> (String, PathBuf) {
    let hold = sb.tmp.path().join("hold");
    let wait = format!("while [ -e '{}' ]; do sleep 0.05; done", hold.display());
    (criu_after(sb, "held", &wait), hold)
}

/// `podbag checkpoint <args...>` with this CRIU.
fn checkpoint_with(sb: &Sandbox, criu: &str, args: &[&str]) -> Command {
    checkpoint_in(sb, &format!("PODBAG_CRIU={criu}"), args)
}

/// `podbag checkpoint <args...>` with this variable (`NAME=value`) in its environment.
fn checkpoint_in(sb: &Sandbox, variable: &str, args: &[&str]) -> Command {
    let mut cmd = Command::new("sudo");
    cmd.args(["-n", "env"])
        .arg(format!("PODBAG_DATA_DIR={}", sb.data().display()))
        .arg(format!("PODBAG_RUNTIME_DIR={}", sb.runtime().display()))
        .arg(variable)
        .args([BIN, "checkpoint"])
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

fn is_running(sb: &Sandbox, c: &str) {
    assert_eq!(inspect(sb, c)["state"]["status"], "running");
    assert!(!is_frozen(sb, c));
}

fn cgroup(sb: &Sandbox, c: &str) -> String {
    let state = &inspect(sb, c)["state"];
    state["cgroup"].as_str().unwrap().to_string()
}

fn is_frozen(sb: &Sandbox, c: &str) -> bool {
    let events = std::fs::read_to_string(format!("{}/cgroup.events", cgroup(sb, c))).unwrap();
    events.contains("frozen 1")
}

/// The container is paused, and does nothing.
fn is_paused(sb: &Sandbox, c: &str) {
    assert_eq!(inspect(sb, c)["state"]["paused"], true);
    assert!(is_frozen(sb, c));
    let at = count(sb, c);
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(count(sb, c), at, "it runs");
}

#[test]
fn a_running_container_is_saved_and_goes_on() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let volume = sb.tmp.path().join("volume");
    std::fs::create_dir(&volume).unwrap();
    let mount = format!("{}:/data", volume.display());
    start(
        &sb,
        "web",
        &["-v", &mount],
        &format!("echo inside >/etc/mine; echo outside >/data/theirs; rm /etc/motd; {COUNT}"),
    );
    wait_until("no output", || count(&sb, "web") > 2);
    let folder = folder(&sb, "web");

    // By name, then by the start of its ID: the output is what the user gave.
    assert_eq!(ok(&podbag(&sb, &["checkpoint", "web"])), "web");
    counts_on(&sb, "web");
    is_running(&sb, "web");
    assert_eq!(saved(&folder), ["checkpoint.lock", "checkpoint.tar"]);
    let first = identity(&folder);
    assert!(first.ends_with(" 600 root"), "{first}");
    let id = folder.file_name().unwrap().to_str().unwrap()[..12].to_string();
    assert_eq!(ok(&podbag(&sb, &["checkpoint", &id])), id);
    counts_on(&sb, "web");
    assert_ne!(identity(&folder), first);
    assert_eq!(saved(&folder), ["checkpoint.lock", "checkpoint.tar"]);

    let names = names(&folder);
    for name in [
        "checkpoint/inventory.img",
        "config.dump",
        "spec.dump",
        "dump.log",
        "podbag.json",
        "rootfs-diff.tar",
        "deleted.files",
    ] {
        assert!(names.iter().any(|n| n == name), "no {name} in {names:?}");
    }
    // The changed files are in it, and the volume's are not.
    let archive = folder.join("checkpoint.tar");
    let changed = Command::new("sh")
        .args([
            "-c",
            "sudo -n tar -xOf \"$1\" rootfs-diff.tar | tar -t",
            "_",
        ])
        .arg(&archive)
        .output()
        .unwrap();
    let changed = ok(&changed);
    assert!(changed.contains("etc/mine"), "{changed}");
    assert!(!changed.contains("theirs"), "{changed}");

    let dump = podbag_json(&folder);
    assert_eq!(
        dump["namespaces"],
        serde_json::json!({"net": "own", "ipc": "own", "uts": "own"})
    );
    let networks = dump["networks"].as_array().unwrap();
    assert_eq!(networks.len(), 1, "{dump}");
    assert_eq!(networks[0]["ipv4"], inspect(&sb, "web")["state"]["ip"]);

    // The save goes with the container.
    ok(&podbag(&sb, &["rm", "-f", "web"]));
    assert!(
        !sudo(&["test", "-e", folder.to_str().unwrap()])
            .status
            .success()
    );
}

/// Not a test of its own: `threads_of_glibc_are_saved` runs it in a container.
#[test]
fn threads_in_a_container() {
    if std::env::var_os("PODBAG_TEST_THREADS").is_none() {
        return;
    }
    for _ in 0..6 {
        std::thread::spawn(|| {
            loop {
                std::thread::park();
            }
        });
    }
    let mut i = 0;
    loop {
        i += 1;
        // Not `println`, which the test harness captures.
        writeln!(std::io::stdout(), "{i}").unwrap();
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// This test binary, which is a program for containers too.
fn me() -> String {
    std::env::current_exe().unwrap().display().to_string()
}

/// The options that give a container these programs of this host, with their libraries.
fn host_programs(programs: &[&str]) -> Vec<String> {
    let libraries = ok(&Command::new("ldd").args(programs).output().unwrap());
    let libraries = libraries
        .split_whitespace()
        .filter(|w| w.starts_with('/') && !w.ends_with(':'));
    let paths: std::collections::BTreeSet<&str> =
        programs.iter().copied().chain(libraries).collect();
    let mount = |path: &str| ["-v".to_string(), format!("{path}:{path}:ro")];
    paths.into_iter().flat_map(mount).collect()
}

/// glibc 2.42 and later makes a guard region for the stack of each thread, and CRIU 4.2 with
/// its page map cache fails for about one in five such processes. The program is this test
/// binary, with the libraries of this host.
#[test]
fn threads_of_glibc_are_saved() {
    if !ready() {
        return;
    }
    let mut options = host_programs(&[&me()]);
    options.extend(["-e".to_string(), "PODBAG_TEST_THREADS=1".to_string()]);
    let options: Vec<&str> = options.iter().map(String::as_str).collect();
    let sb = sandbox();
    let run = format!("{} --exact threads_in_a_container --nocapture", me());
    let script = format!("for n in $(seq 11); do {run} >/dev/null & done; {run} | grep '^[0-9]'");
    for c in ["a", "b"] {
        start(&sb, c, &options, &script);
        wait_until("no output", || count(&sb, c) > 2);
        ok(&podbag(&sb, &["checkpoint", c]));
        counts_on(&sb, c);
        ok(&podbag(&sb, &["rm", "-f", c]));
    }
}

/// What a server on `port` of this host says.
fn answer(port: u16) -> String {
    use std::io::Read;
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut got = String::new();
    if let Ok(mut s) = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2)) {
        s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        // An error is no answer: the caller tries again.
        let _ = s.read_to_string(&mut got);
    }
    got
}

#[test]
fn a_published_port_answers_after_the_save() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let port = free_port();
    start(
        &sb,
        "web",
        &["-p", &format!("127.0.0.1:{port}:80")],
        "n=0; while :; do n=$((n+1)); echo \"answer $n\" | nc -l -p 80; done",
    );
    let before = number(port);
    ok(&podbag(&sb, &["checkpoint", "web"]));
    assert!(number(port) > before, "the server started again");
    is_running(&sb, "web");
    let dump = podbag_json(&folder(&sb, "web"));
    assert_eq!(dump["namespaces"]["net"], "own");
}

#[test]
fn a_shell_on_a_terminal_goes_on() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let mut cmd = sb.podbag();
    cmd.args(["run", "-it", "--name", "sh", IMAGE, "sh"]);
    let (mut run, mut term) = on_terminal(cmd, 24, 80);
    read_until(&mut term, "# ", LIMIT);
    term.write_all(b"kept=4; echo is-$((kept+1))\r").unwrap();
    read_until(&mut term, "is-5", LIMIT);

    ok(&podbag(&sb, &["checkpoint", "sh"]));
    let dump = podbag_json(&folder(&sb, "sh"));
    assert_eq!(dump["tty"], true, "{dump}");
    // CRIU cannot save this shell while a program is in its foreground: a clear refusal.
    let before = identity(&folder(&sb, "sh"));
    term.write_all(b"echo in-$((kept+5)); cat\r").unwrap();
    read_until(&mut term, "in-9", LIMIT);
    term.write_all(b"front\r").unwrap();
    read_until(&mut term, "front\r\nfront", LIMIT);
    let out = podbag(&sb, &["checkpoint", "sh"]);
    assert_eq!(out.status.code(), Some(125));
    assert!(stderr(&out).contains("/dev/tty"), "{}", stderr(&out));
    assert_eq!(identity(&folder(&sb, "sh")), before);
    term.write_all(b"\x04").unwrap();
    // The attached terminal is still there, and so is the shell's memory.
    term.write_all(b"echo now-$((kept+2)); exit 7\r").unwrap();
    read_until(&mut term, "now-6", LIMIT);
    let mut code = None;
    wait_until("the shell does not end", || {
        code = run.try_wait().unwrap().map(|s| s.code());
        code.is_some()
    });
    assert_eq!(code, Some(Some(7)));
}

#[test]
fn containers_without_a_bridge_are_saved() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    for (network, net) in [("none", "own"), ("host", "host")] {
        start(&sb, network, &["--network", network], COUNT);
        wait_until("no output", || count(&sb, network) > 2);
        assert_eq!(ok(&podbag(&sb, &["checkpoint", network])), network);
        counts_on(&sb, network);
        let dump = podbag_json(&folder(&sb, network));
        assert_eq!(
            dump["namespaces"],
            serde_json::json!({"net": net, "ipc": "own", "uts": "own"})
        );
        assert!(dump.get("networks").is_none(), "{dump}");
    }
}

#[test]
fn an_open_exec_session_goes_on() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(&sb, "c", &[], COUNT);
    let mut session = sb
        .podbag()
        .args(["exec", "-i", "c", "sh", "-c"])
        .arg("echo open; read line; echo got $line; read more; echo end")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = std::io::BufReader::new(session.stdout.take().unwrap());
    let mut line = || {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut out, &mut line).unwrap();
        line
    };
    assert_eq!(line(), "open\n");
    ok(&podbag(&sb, &["checkpoint", "c"]));
    let mut stdin = session.stdin.take().unwrap();
    stdin.write_all(b"after\n").unwrap();
    assert_eq!(line(), "got after\n");
    drop(stdin);
    assert_eq!(line(), "end\n");
    assert!(session.wait().unwrap().success());
    counts_on(&sb, "c");
}

#[test]
fn a_paused_container_stays_paused() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(&sb, "c", &[], COUNT_ALONE);
    wait_until("no output", || count(&sb, "c") > 1);
    ok(&podbag(&sb, &["pause", "c"]));
    ok(&podbag(&sb, &["checkpoint", "c"]));
    is_paused(&sb, "c");

    // CRIU thaws the container while it works. One that crashes then:
    let folder = folder(&sb, "c");
    let before = identity(&folder);
    let thaw = format!("echo 0 >{}/cgroup.freeze", cgroup(&sb, "c"));
    let crash = criu_after(&sb, "crash", &format!("{thaw}; exit 1"));
    let out = checkpoint_with(&sb, &crash, &["c"]).output().unwrap();
    assert_eq!(out.status.code(), Some(125));
    is_paused(&sb, "c");
    // One that is killed with podbag's helper:
    let (_, hold) = held_criu(&sb);
    std::fs::write(&hold, "").unwrap();
    let wait = format!(
        "{thaw}; while [ -e '{}' ]; do sleep 0.05; done",
        hold.display()
    );
    let held = criu_after(&sb, "thawed", &wait);
    let save = checkpoint_with(&sb, &held, &["c"]).spawn().unwrap();
    let helper = helper_of(&folder);
    wait_until("CRIU did not thaw it", || !is_frozen(&sb, "c"));
    ok(&sudo(&["kill", "-KILL", &helper]));
    let out = save.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(125));
    is_paused(&sb, "c");
    // And one that does not end in time.
    let out = checkpoint_with(&sb, &held, &["--timeout", "1", "c"])
        .output()
        .unwrap();
    assert!(stderr(&out).contains("did not finish in time"));
    is_paused(&sb, "c");
    assert_eq!(identity(&folder), before);

    ok(&podbag(&sb, &["unpause", "c"]));
    counts_on(&sb, "c");
}

/// A shell waits for each child until it has started its program (vfork). CRIU cannot stop a
/// shell that is frozen at that moment: a save freezes the container again, but podbag does
/// not run a paused one.
#[test]
fn a_container_paused_while_it_starts_a_program_is_refused() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let busy = "while :; do /bin/true; done &".repeat(3);
    start(&sb, "c", &[], &format!("{busy} {COUNT}"));
    wait_until("no output", || count(&sb, "c") > 2);
    // About every second pause comes at such a moment.
    let refused = (0..40).any(|_| {
        ok(&podbag(&sb, &["pause", "c"]));
        let out = podbag(&sb, &["checkpoint", "c"]);
        if out.status.success() {
            ok(&podbag(&sb, &["unpause", "c"]));
            return false;
        }
        let said = stderr(&out);
        assert!(said.contains("vfork"), "{said}");
        assert!(said.contains("unpause the container"), "{said}");
        true
    });
    assert!(refused, "no pause came in a vfork");
    is_paused(&sb, "c");
    ok(&podbag(&sb, &["unpause", "c"]));
    ok(&podbag(&sb, &["checkpoint", "c"]));
    counts_on(&sb, "c");
}

#[test]
fn what_cannot_be_saved_is_refused() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let refused = |c: &str, why: &str| {
        let out = podbag(&sb, &["checkpoint", c]);
        assert_eq!(out.status.code(), Some(125), "{c}");
        let said = stderr(&out);
        assert!(said.contains(why), "{c}: {said}");
        assert_eq!(said.matches(why).count(), 1, "said twice: {said}");
        assert_eq!(stdout(&out), "");
    };
    refused("nobody", "nobody");

    start(&sb, "input", &["-i"], COUNT);
    refused("input", "it reads input (stdin)");
    start(&sb, "temporary", &["--rm"], COUNT);
    refused("temporary", "it was started with --rm");
    for c in ["input", "temporary"] {
        is_running(&sb, c);
        let left = saved(&folder(&sb, c));
        assert!(!left.contains(&"checkpoint.tar".to_string()), "{left:?}");
    }

    ok(&podbag(&sb, &["create", "--name", "new", IMAGE, "true"]));
    refused("new", "it is not running");
    start(&sb, "stopped", &[], COUNT);
    ok(&podbag(&sb, &["checkpoint", "stopped"]));
    let folder = folder(&sb, "stopped");
    let before = identity(&folder);
    ok(&podbag(&sb, &["stop", "-t", "0", "stopped"]));
    refused("stopped", "it is not running");
    // The save of a container that has ended stays.
    assert_eq!(identity(&folder), before);
}

#[test]
fn a_rootless_container_is_refused() {
    if root_mode() {
        return;
    }
    let sb = Sandbox::new();
    let rootfs = rootfs();
    // With the cgroup of a systemd user session, where there is one, and without.
    for c in ["session", "alone"] {
        let run = |args: &[&str]| {
            let mut cmd = sb.podbag();
            if c == "alone" {
                cmd.env_remove("XDG_RUNTIME_DIR")
                    .env_remove("DBUS_SESSION_BUS_ADDRESS");
            }
            cmd.args(args).output().unwrap()
        };
        ok(&run(&[
            "run",
            "-d",
            "--name",
            c,
            "--network",
            "none",
            "--rootfs",
            &rootfs,
            "sleep",
            "300",
        ]));
        let out = run(&["checkpoint", c]);
        assert_eq!(out.status.code(), Some(125));
        let said = stderr(&out);
        assert!(said.contains("only as root"), "{c}: {said}");
        assert!(said.contains("sudo podbag checkpoint"), "{c}: {said}");
        let out = run(&["restore", c]);
        assert_eq!(out.status.code(), Some(125));
        let said = stderr(&out);
        assert!(said.contains("only as root"), "{c}: {said}");
    }
}

/// What `podbag checkpoint check` prints for an item: its level, its text and its fix.
fn verdict<'a>(text: &'a str, name: &str) -> (&'a str, &'a str, &'a str) {
    let mut lines = text.lines();
    for line in lines.by_ref() {
        let (level, rest) = line.split_once(' ').unwrap();
        if let Some(detail) = rest.trim_start().strip_prefix(name) {
            let fix = lines.next().unwrap_or_default().trim_start();
            return (
                level,
                detail.trim_start(),
                fix.strip_prefix("fix: ").unwrap_or_default(),
            );
        }
    }
    panic!("no {name} in:\n{text}")
}

const KERNEL_ITEMS: [&str; 5] = [
    "kernel",
    "unix sockets",
    "tcp sockets",
    "udp sockets",
    "packet sockets",
];

#[test]
fn the_check_passes_where_containers_are_saved() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let text = ok(&podbag(&sb, &["checkpoint", "check"]));
    let programs = ["root", "cgroup v2", "criu", "tar and gzip"];
    for name in programs.iter().chain(&KERNEL_ITEMS) {
        assert_eq!(verdict(&text, name).0, "ok", "{name}: {text}");
    }
    assert!(text.ends_with("podbag can save containers here"), "{text}");

    start(&sb, "web", &[], COUNT);
    let text = ok(&podbag(&sb, &["checkpoint", "check", "web"]));
    assert_eq!(
        verdict(&text, "container"),
        ("ok", "web runs, and no setting blocks a save", "")
    );
    assert!(text.ends_with("podbag can save web"), "{text}");
    // It only looks.
    is_running(&sb, "web");
    assert!(saved(&folder(&sb, "web")).is_empty());
    ok(&podbag(&sb, &["checkpoint", "web"]));

    // Without a folder for CRIU's log podbag cannot ask CRIU. A save has a folder of its own.
    let run = |args: &[&str]| {
        checkpoint_in(&sb, "TMPDIR=/nowhere", args)
            .output()
            .unwrap()
    };
    let text = ok(&run(&["check", "web"]));
    let (level, detail, fix) = verdict(&text, "kernel");
    assert_eq!(level, "warn", "{text}");
    assert!(
        detail.contains("cannot make a folder for CRIU's log"),
        "{text}"
    );
    assert!(fix.contains("set TMPDIR"), "{text}");
    ok(&run(&["web"]));
}

/// CRIU packs the tmpfs that each container has with GNU `tar` and `gzip`.
#[test]
fn the_check_finds_that_tar_or_gzip_is_missing() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(&sb, "web", &[], COUNT);
    let bin = sb.tmp.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let path = format!("PATH={}", bin.display());
    let add = |program: &str| {
        let real = ok(&sudo(&["sh", "-c", "command -v \"$0\"", program]));
        std::os::unix::fs::symlink(real, bin.join(program)).unwrap();
    };
    let run = |args: &[&str]| checkpoint_in(&sb, &path, args).output().unwrap();
    for (program, why) in [("criu", "no `tar` in PATH"), ("tar", "gzip")] {
        add(program);
        let out = run(&["check", "web"]);
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        let text = stdout(&out);
        let (level, detail, fix) = verdict(&text, "tar and gzip");
        assert_eq!(level, "fail", "{text}");
        assert!(detail.contains(why), "{text}");
        assert!(fix.contains("install GNU tar and gzip"), "{text}");
        assert_eq!(verdict(&text, "kernel").0, "ok", "{text}");
        // It is right: the container has no --tmpfs, and the save fails.
        assert_eq!(run(&["web"]).status.code(), Some(125));
        is_running(&sb, "web");
    }
    add("gzip");
    let text = ok(&run(&["check", "web"]));
    assert_eq!(verdict(&text, "tar and gzip").0, "ok", "{text}");
    ok(&run(&["web"]));
}

/// The check and the save must give the same reason.
#[test]
fn the_check_says_what_blocks_a_container() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(&sb, "input", &["-i"], COUNT);
    start(&sb, "temporary", &["--rm"], COUNT);
    ok(&podbag(&sb, &["create", "--name", "new", IMAGE, "true"]));
    let rootfs = rootfs();
    ok(&podbag(
        &sb,
        &[
            "run", "-d", "--name", "files", "--rootfs", &rootfs, "sleep", "300",
        ],
    ));
    for (c, why, next) in [
        ("input", "it reads input (stdin)", "without `-i`"),
        ("temporary", "it was started with --rm", "without --rm"),
        ("new", "it is not running", "start it"),
        ("files", "its root filesystem is a folder", "image import"),
    ] {
        let out = podbag(&sb, &["checkpoint", "check", c]);
        assert_eq!(out.status.code(), Some(1), "{c}: {}", stderr(&out));
        let text = stdout(&out);
        let (level, detail, fix) = verdict(&text, "container");
        assert_eq!(level, "fail", "{text}");
        assert!(detail.starts_with(&format!("{c}: {why}")), "{text}");
        assert!(fix.contains(next), "{text}");
        assert_eq!(verdict(&text, "kernel").0, "ok", "{text}");
        assert!(text.contains(&format!("podbag cannot save {c} until")));
        let said = stderr(&podbag(&sb, &["checkpoint", c]));
        assert!(said.contains(why), "{c}: {said}");
    }
    let out = podbag(&sb, &["checkpoint", "check", "nobody"]);
    assert_eq!(out.status.code(), Some(125));
    assert!(stderr(&out).contains("nobody"));
    assert_eq!(stdout(&out), "");
}

#[test]
fn the_check_says_what_the_system_lacks() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let failed = |criu: &str| {
        let out = checkpoint_with(&sb, criu, &["check"]).output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        stdout(&out)
    };
    let text = failed("/nowhere/criu");
    let (level, detail, fix) = verdict(&text, "criu");
    assert_eq!(level, "fail", "{text}");
    assert!(detail.contains("PODBAG_CRIU is /nowhere/criu"), "{text}");
    assert!(fix.contains("apt install criu"), "{text}");
    assert_eq!(verdict(&text, "kernel").0, "n/a", "{text}");
    // The kernel's own answers need no CRIU.
    for name in &KERNEL_ITEMS[1..] {
        assert_eq!(verdict(&text, name).0, "ok", "{text}");
    }
    assert!(text.contains("podbag cannot save containers here until"));

    // A CRIU that answers a request with version 3.19 (a `criu_resp` message).
    let answer = r"\010\012\020\001\122\004\010\003\020\023";
    let old = format!("dd bs=4096 count=1 <&3 >/dev/null 2>&1; printf '{answer}' >&3; exit");
    let text = failed(&criu_after(&sb, "old", &old));
    let (level, detail, fix) = verdict(&text, "criu");
    assert_eq!(level, "fail", "{text}");
    assert!(detail.starts_with("3.19 ("), "{text}");
    assert!(detail.ends_with("podbag needs 4 or later"), "{text}");
    assert!(fix.contains("criu 4"), "{text}");
    // A program that is not CRIU.
    let text = failed(&criu_after(&sb, "other", "exit"));
    assert_eq!(verdict(&text, "criu").0, "fail", "{text}");

    // CRIU's own check fails where /proc/sys is read-only: it says what it needs.
    let run = "mount --bind /proc/sys /proc/sys && mount -o remount,ro,bind /proc/sys && \
               exec \"$0\" checkpoint check";
    let out = Command::new("sudo")
        .args(["-n", "env"])
        .arg(format!("PODBAG_DATA_DIR={}", sb.data().display()))
        .arg(format!("PODBAG_RUNTIME_DIR={}", sb.runtime().display()))
        .args(["unshare", "-m", "sh", "-c", run, BIN])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let text = stdout(&out);
    assert_eq!(verdict(&text, "criu").0, "ok", "{text}");
    let (level, detail, fix) = verdict(&text, "kernel");
    assert_eq!(level, "fail", "{text}");
    assert!(detail.starts_with("CRIU's check failed: "), "{text}");
    assert!(detail.contains("ns_last_pid"), "{text}");
    assert!(fix.contains("criu check"), "{text}");
}

#[test]
fn the_check_without_root() {
    if root_mode() {
        return;
    }
    let sb = Sandbox::new();
    let out = sb.podbag().args(["checkpoint", "check"]).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let text = stdout(&out);
    let (level, detail, fix) = verdict(&text, "root");
    assert_eq!(level, "fail", "{text}");
    assert!(detail.contains("only as root"), "{text}");
    assert!(fix.contains("sudo podbag checkpoint"), "{text}");
    // CRIU answers only to root, and the kernel answers to all.
    assert_eq!(verdict(&text, "memory tracking").0, "n/a", "{text}");
    assert_eq!(verdict(&text, "unix sockets").0, "ok", "{text}");
}

#[test]
fn a_failed_save_keeps_the_old_one() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    // 30 MB in the memory of the shell.
    start(
        &sb,
        "c",
        &[],
        &format!("x=$(head -c 30000000 /dev/zero | tr '\\0' x); {COUNT}"),
    );
    wait_until("no output", || count(&sb, "c") > 2);
    ok(&podbag(&sb, &["checkpoint", "c"]));
    let folder = folder(&sb, "c");
    let before = identity(&folder);

    // CRIU fails while it writes the memory, as on a full disk.
    let full = criu_after(&sb, "full", "ulimit -f 8192");
    let out = checkpoint_with(&sb, &full, &["c"]).output().unwrap();
    assert_eq!(out.status.code(), Some(125));
    let said = stderr(&out);
    assert!(said.contains("CRIU failed"), "{said}");
    let log = folder.join("checkpoint.log");
    assert!(said.contains(log.to_str().unwrap()), "{said}");
    counts_on(&sb, "c");
    is_running(&sb, "c");
    assert_eq!(identity(&folder), before);
    assert_eq!(
        saved(&folder),
        ["checkpoint.lock", "checkpoint.log", "checkpoint.tar"]
    );

    // No CRIU there.
    let out = checkpoint_with(&sb, "/nowhere/criu", &["c"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(125));
    let said = stderr(&out);
    assert!(said.contains("PODBAG_CRIU is /nowhere/criu"), "{said}");

    // Too slow: the same.
    let slow = criu_after(&sb, "slow", "sleep 3");
    let out = checkpoint_with(&sb, &slow, &["--timeout", "1", "c"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(125));
    let said = stderr(&out);
    assert!(said.contains("did not finish in time"), "{said}");
    counts_on(&sb, "c");
    is_running(&sb, "c");
    assert_eq!(identity(&folder), before);

    ok(&podbag(&sb, &["checkpoint", "c"]));
    counts_on(&sb, "c");
    assert_ne!(identity(&folder), before);
    assert_eq!(saved(&folder), ["checkpoint.lock", "checkpoint.tar"]);
}

/// The helper of a save that has started.
fn helper_of(folder: &Path) -> String {
    let id = folder.file_name().unwrap().to_str().unwrap();
    let mut pid = String::new();
    wait_until("no save started", || {
        let found = Command::new("pgrep")
            .args(["-o", "-f", &format!("__checkpoint {id}")])
            .output()
            .unwrap();
        pid = stdout(&found);
        let work = folder.join("checkpoint.work/checkpoint");
        !pid.is_empty()
            && sudo(&["test", "-d", work.to_str().unwrap()])
                .status
                .success()
    });
    pid
}

/// [`helper_of`], once the container is frozen.
fn freezer_of(sb: &Sandbox, c: &str) -> String {
    let helper = helper_of(&folder(sb, c));
    wait_until("the container is not frozen", || is_frozen(sb, c));
    helper
}

/// The command that watches the helper.
fn parent_of(helper: &str) -> String {
    let parent = Command::new("ps")
        .args(["-o", "ppid=", "-p", helper])
        .output()
        .unwrap();
    ok(&parent).trim().to_string()
}

#[test]
fn a_stopped_save_leaves_the_container_running() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(&sb, "c", &[], COUNT);
    wait_until("no output", || count(&sb, "c") > 2);
    ok(&podbag(&sb, &["checkpoint", "c"]));
    let folder = folder(&sb, "c");
    let before = identity(&folder);
    let (criu, hold) = held_criu(&sb);
    for signal in ["-INT", "-TERM", "-KILL"] {
        std::fs::write(&hold, "").unwrap();
        let save = checkpoint_with(&sb, &criu, &["c"]).spawn().unwrap();
        ok(&sudo(&["kill", signal, &freezer_of(&sb, "c")]));
        std::fs::remove_file(&hold).unwrap();
        let out = save.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(125), "{signal}: {}", stderr(&out));
        counts_on(&sb, "c");
        is_running(&sb, "c");
        assert_eq!(identity(&folder), before, "{signal}");
        let left = saved(&folder);
        assert!(!left.contains(&"checkpoint.work".to_string()), "{left:?}");
        assert!(
            !left.contains(&"checkpoint.tar.part".to_string()),
            "{left:?}"
        );
    }

    // Killed with the command that watches it: nobody thaws the container, but the next save.
    std::fs::write(&hold, "").unwrap();
    let mut save = checkpoint_with(&sb, &criu, &["c"]).spawn().unwrap();
    let helper = freezer_of(&sb, "c");
    ok(&sudo(&["kill", "-KILL", &parent_of(&helper), &helper]));
    assert!(!save.wait().unwrap().success());
    std::fs::remove_file(&hold).unwrap();
    assert!(is_frozen(&sb, "c"));
    ok(&podbag(&sb, &["checkpoint", "c"]));
    counts_on(&sb, "c");
    is_running(&sb, "c");
    assert_eq!(saved(&folder), ["checkpoint.lock", "checkpoint.tar"]);
}

/// A save that was killed, with the command that watches it, leaves the container frozen:
/// a stop must still let it handle the signal.
#[test]
fn a_stop_after_a_killed_save_lets_the_container_end_itself() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let (criu, hold) = held_criu(&sb);
    start(&sb, "c", &[], &format!("{HANDLER} {COUNT_ALONE}"));
    wait_until("no output", || count(&sb, "c") > 1);
    // The watching command killed too, or alive and in a race with the stop that waits.
    for alone in [false, true] {
        std::fs::write(&hold, "").unwrap();
        let mut save = checkpoint_with(&sb, &criu, &["c"]).spawn().unwrap();
        let helper = freezer_of(&sb, "c");
        let mut stop = sb.podbag().args(["stop", "-t", "5", "c"]).spawn().unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(stop.try_wait().unwrap().is_none(), "the stop did not wait");
        let mut killed = vec!["kill".to_string(), "-KILL".to_string()];
        if !alone {
            killed.push(parent_of(&helper));
        }
        killed.push(helper);
        ok(&sudo(
            &killed.iter().map(String::as_str).collect::<Vec<_>>(),
        ));
        assert!(!save.wait().unwrap().success());
        std::fs::remove_file(&hold).unwrap();
        assert!(stop.wait().unwrap().success());
        let state = &inspect(&sb, "c")["state"];
        assert_eq!(state["exit_code"], 0, "it was killed");
        let logs = ok(&podbag(&sb, &["logs", "c"]));
        assert_eq!(logs.lines().last(), Some("flushed"));
        if !alone {
            ok(&podbag(&sb, &["start", "c"]));
            wait_until("no output", || {
                ok(&podbag(&sb, &["logs", "c"])).lines().last() != Some("flushed")
            });
        }
    }
}

/// The files are written after CRIU has ended: a save ends in time there, too.
#[test]
fn a_save_of_big_files_can_be_stopped() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    // All of it is a hole. To write it takes 10 seconds and more, but a stopped save writes
    // only a small part.
    start(&sb, "c", &[], &format!("truncate -s 20G /big; {COUNT}"));
    wait_until("no output", || count(&sb, "c") > 2);
    let folder = folder(&sb, "c");
    let intact = |what: &str, since: Instant| {
        let took = since.elapsed();
        assert!(took < Duration::from_secs(6), "{what}: {took:?}");
        counts_on(&sb, "c");
        is_running(&sb, "c");
        let left = saved(&folder);
        for name in ["checkpoint.tar", "checkpoint.tar.part", "checkpoint.work"] {
            assert!(!left.contains(&name.to_string()), "{what}: {left:?}");
        }
    };

    let criu = criu_after(&sb, "plain", ":");
    let save = checkpoint_with(&sb, &criu, &["c"]).spawn().unwrap();
    let helper = helper_of(&folder);
    let files = folder.join("checkpoint.work/rootfs-diff.tar");
    wait_until("no files were saved", || {
        sudo(&["test", "-s", files.to_str().unwrap()])
            .status
            .success()
    });
    let since = Instant::now();
    ok(&sudo(&["kill", "-INT", &helper]));
    let out = save.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(125));
    let said = stderr(&out);
    assert!(said.contains("it was interrupted"), "{said}");
    intact("interrupted", since);

    // Most of the time goes before the files.
    let late = criu_after(&sb, "late", "sleep 1.5");
    let since = Instant::now();
    let out = checkpoint_with(&sb, &late, &["--timeout", "2", "c"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(125));
    let said = stderr(&out);
    assert!(said.contains("did not finish in time"), "{said}");
    intact("too slow", since);
}

/// CRIU waits for `tar`, which packs the files of a tmpfs for a long time.
#[test]
fn a_save_of_a_big_tmpfs_can_be_stopped() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let fill = "head -c 300000000 /dev/urandom >/m/f";
    start(&sb, "c", &["--tmpfs", "/m"], &format!("{fill}; {COUNT}"));
    wait_until("no output", || count(&sb, "c") > 2);
    let started = Instant::now();
    let out = podbag(&sb, &["checkpoint", "--timeout", "2", "c"]);
    assert_eq!(out.status.code(), Some(125));
    assert!(stderr(&out).contains("did not finish in time"));
    // A CRIU that does not end by itself is killed after 10 seconds.
    let took = started.elapsed();
    assert!(took < Duration::from_secs(11), "{took:?}");
    counts_on(&sb, "c");
    is_running(&sb, "c");
}

/// What handles a signal: prints `flushed`, and ends with code 0.
const HANDLER: &str = "trap 'echo flushed; exit 0' TERM;";

#[test]
fn a_stop_waits_for_the_save() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let (criu, hold) = held_criu(&sb);
    for (c, paused) in [("running", false), ("paused", true)] {
        start(&sb, c, &[], &format!("{HANDLER} {COUNT_ALONE}"));
        wait_until("no output", || count(&sb, c) > 1);
        if paused {
            ok(&podbag(&sb, &["pause", c]));
        }
        std::fs::write(&hold, "").unwrap();
        let save = checkpoint_with(&sb, &criu, &[c]).spawn().unwrap();
        freezer_of(&sb, c);
        let mut stop = sb
            .podbag()
            .args(["stop", "-t", "2", c])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        // Longer than the time that the container gets to end.
        std::thread::sleep(Duration::from_secs(4));
        assert!(stop.try_wait().unwrap().is_none(), "the stop did not wait");
        assert!(is_frozen(&sb, c));
        std::fs::remove_file(&hold).unwrap();
        assert_eq!(ok(&save.wait_with_output().unwrap()), c);
        assert!(stop.wait().unwrap().success());
        let state = &inspect(&sb, c)["state"];
        assert_eq!(state["status"], "exited");
        assert_eq!(state["exit_code"], 0, "{c}: it was killed");
        let logs = ok(&podbag(&sb, &["logs", c]));
        assert_eq!(logs.lines().last(), Some("flushed"), "{c}");
    }
}

#[test]
fn a_container_that_ends_during_its_save() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(&sb, "c", &[], COUNT);
    wait_until("no output", || count(&sb, "c") > 2);
    ok(&podbag(&sb, &["checkpoint", "c"]));
    let folder = folder(&sb, "c");
    let before = identity(&folder);
    let (criu, hold) = held_criu(&sb);
    std::fs::write(&hold, "").unwrap();
    let save = checkpoint_with(&sb, &criu, &["c"]).spawn().unwrap();
    freezer_of(&sb, "c");
    // SIGKILL does not wait.
    ok(&podbag(&sb, &["kill", "c"]));
    has_ended(&sb, "c");
    std::fs::remove_file(&hold).unwrap();
    let out = save.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(125));
    let said = stderr(&out);
    assert!(said.contains("it ended while it was saved"), "{said}");
    assert_eq!(identity(&folder), before);
    assert_eq!(saved(&folder), ["checkpoint.lock", "checkpoint.tar"]);
}

#[test]
fn one_save_at_a_time() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(&sb, "c", &[], COUNT);
    wait_until("no output", || count(&sb, "c") > 2);
    let folder = folder(&sb, "c");
    let (criu, hold) = held_criu(&sb);
    std::fs::write(&hold, "").unwrap();
    let first = checkpoint_with(&sb, &criu, &["c"]).spawn().unwrap();
    freezer_of(&sb, "c");

    let second = podbag(&sb, &["checkpoint", "c"]);
    assert_eq!(second.status.code(), Some(125));
    let said = stderr(&second);
    assert!(said.contains("another podbag command is saving"), "{said}");
    // A pause waits for the save, which would thaw the container.
    let mut pause = sb.podbag().args(["pause", "c"]).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        pause.try_wait().unwrap().is_none(),
        "the pause did not wait"
    );
    // So does a new network: the checkpoint names the networks that the processes had.
    ok(&podbag(&sb, &["network", "create", "back"]));
    let mut connect = sb
        .podbag()
        .args(["network", "connect", "back", "c"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        connect.try_wait().unwrap().is_none(),
        "the network did not wait"
    );
    std::fs::remove_file(&hold).unwrap();
    assert!(pause.wait().unwrap().success());
    assert_eq!(ok(&first.wait_with_output().unwrap()), "c");
    assert!(connect.wait().unwrap().success());
    let networks = &podbag_json(&folder)["networks"];
    assert_eq!(networks.as_array().unwrap().len(), 1, "{networks}");
    let at = count(&sb, "c");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(count(&sb, "c"), at, "the save took the pause away");
    ok(&podbag(&sb, &["unpause", "c"]));
    counts_on(&sb, "c");
    assert_eq!(saved(&folder), ["checkpoint.lock", "checkpoint.tar"]);

    // `rm -f` ends the container and the save: nothing of either is left.
    std::fs::write(&hold, "").unwrap();
    let last = checkpoint_with(&sb, &criu, &["c"]).spawn().unwrap();
    freezer_of(&sb, "c");
    let mut remove = sb.podbag().args(["rm", "-f", "c"]).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(500));
    std::fs::remove_file(&hold).unwrap();
    assert!(remove.wait().unwrap().success());
    last.wait_with_output().unwrap();
    assert!(
        !sudo(&["test", "-e", folder.to_str().unwrap()])
            .status
            .success()
    );
}

/// The lines of the container's log.
fn log(sb: &Sandbox, c: &str) -> Vec<String> {
    let logs = ok(&podbag(sb, &["logs", c]));
    logs.lines().map(String::from).collect()
}

/// `podbag checkpoint` of a [`COUNT`] container. Returns what it prints next after a restore:
/// it may print a little between the command and the moment when it is frozen.
fn save(sb: &Sandbox, c: &str) -> std::ops::RangeInclusive<u64> {
    let first = count(sb, c) + 1;
    ok(&podbag(sb, &["checkpoint", c]));
    first..=count(sb, c) + 1
}

/// `podbag restore` of a [`COUNT`] container: it goes on after its last [`save`].
fn restored(sb: &Sandbox, c: &str, next: &std::ops::RangeInclusive<u64>) {
    let before = log(sb, c).len();
    assert_eq!(ok(&podbag(sb, &["restore", c])), c);
    wait_until("it does not go on", || log(sb, c).len() > before + 2);
    let after: Vec<u64> = log(sb, c)[before..]
        .iter()
        .map(|n| n.parse().unwrap())
        .collect();
    assert!(next.contains(&after[0]), "{after:?} after {next:?}");
    assert!(after.is_sorted_by(|a, b| a + 1 == *b), "{after:?}");
    is_running(sb, c);
}

fn has_ended(sb: &Sandbox, c: &str) {
    wait_until("it does not end", || {
        inspect(sb, c)["state"]["status"] == "exited"
    });
}

/// What the restore works with in the container's folder: nothing is left of it.
fn no_rest(folder: &Path) {
    let names = ok(&sudo(&["ls", folder.to_str().unwrap()]));
    assert!(!names.contains("restore"), "{names}");
}

/// What a line of shell in the container prints.
fn exec(sb: &Sandbox, c: &str, script: &str) -> String {
    ok(&podbag(sb, &["exec", c, "sh", "-c", script]))
}

#[test]
fn a_restored_container_goes_on() {
    if !ready() {
        return;
    }
    // With the keeper, and with a shim of its own.
    for keeper in ["1", "0"] {
        let sb = {
            let mut sb = sandbox();
            sb.env.push(("PODBAG_KEEPER".into(), keeper.into()));
            sb
        };
        let volume = sb.tmp.path().join("volume");
        std::fs::create_dir(&volume).unwrap();
        let mount = format!("{}:/data", volume.display());
        let files = "echo 1 >/kept; echo 1 >/changed; echo 1 >/data/theirs; rm /etc/motd; \
                     mkfifo /pipe; ln -f /etc/passwd /etc/group; echo 1 >/m/tmp; \
                     rm -r /var/cache /usr/share; mkdir -p /usr/share/apk; chmod 4711 /kept";
        start(
            &sb,
            "web",
            &["-v", &mount, "--tmpfs", "/m", "--hostname", "here"],
            &format!("{files}; {COUNT}"),
        );
        wait_until("no output", || count(&sb, "web") > 2);
        let look = "cat /kept /changed /m/tmp; hostname; stat -c '%A %h' /kept /pipe /etc/group; \
                    cd /; find /usr/share /var /etc/motd 2>&1 || :";
        let files = exec(&sb, "web", look);
        assert!(
            files.starts_with("1\n1\n1\nhere\n-rws--x--x 1\nprw"),
            "{files}"
        );
        let next = save(&sb, "web");
        let folder = folder(&sb, "web");
        let archive = identity(&folder);
        let old = inspect(&sb, "web");

        exec(
            &sb,
            "web",
            "echo 2 >/changed; echo 2 >/data/theirs; echo 2 >/new; rm /kept /m/tmp; mkdir /etc/motd",
        );
        // The save is not given up by the stop.
        ok(&podbag(&sb, &["stop", "-t", "0", "web"]));
        restored(&sb, "web", &next);
        assert_eq!(exec(&sb, "web", look), files);
        assert_eq!(
            exec(&sb, "web", "ls /new 2>&1 || :"),
            "ls: /new: No such file or directory"
        );
        // A volume is not in a checkpoint.
        assert_eq!(exec(&sb, "web", "cat /data/theirs"), "2");
        let new = inspect(&sb, "web");
        for (key, of) in [
            ("id", ""),
            ("name", ""),
            ("ip", "state"),
            ("created", "state"),
        ] {
            let value = |v: &Value| {
                if of.is_empty() {
                    v[key].clone()
                } else {
                    v[of][key].clone()
                }
            };
            assert!(!value(&old).is_null());
            assert_eq!(value(&old), value(&new), "{key}");
        }
        assert_ne!(old["state"]["pid"], new["state"]["pid"]);
        assert_eq!(new["restart_count"], 0);
        no_rest(&folder);

        // For one start: the next one runs the command. The checkpoint stays.
        exec(&sb, "web", "echo later >/later");
        ok(&podbag(&sb, &["stop", "-t", "0", "web"]));
        ok(&podbag(&sb, &["start", "web"]));
        wait_until("it did not start again", || {
            log(&sb, "web").iter().filter(|n| *n == "1").count() == 2
        });
        assert_eq!(exec(&sb, "web", "cat /later"), "later");
        assert_eq!(identity(&folder), archive);
        // A container that ended by itself, or was killed, goes on, too.
        ok(&podbag(&sb, &["kill", "web"]));
        has_ended(&sb, "web");
        restored(&sb, "web", &next);
        assert_eq!(exec(&sb, "web", look), files);
        // What runs now can be saved again.
        let next = save(&sb, "web");
        ok(&podbag(&sb, &["stop", "-t", "0", "web"]));
        restored(&sb, "web", &next);
        no_rest(&folder);
    }
}

/// Not a test of its own: a server for containers. It listens on its address, not on all
/// addresses, and only its memory knows how often it has answered.
#[test]
fn server_in_a_container() {
    if std::env::var_os("PODBAG_TEST_SERVER").is_none() {
        return;
    }
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
    socket.connect("192.0.2.1:9").unwrap();
    let own = socket.local_addr().unwrap().ip();
    let listener = std::net::TcpListener::bind((own, 80)).unwrap();
    for (n, client) in (1..).zip(listener.incoming()) {
        // A client that left is no reason to end.
        let _ = writeln!(client.unwrap(), "answer {n}");
    }
}

/// A free port of this host.
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

/// The number that a server at `port` of this host says.
fn number(port: u16) -> u64 {
    let mut n = 0;
    wait_until("the port does not answer", || {
        let got = answer(port);
        n = got
            .trim()
            .strip_prefix("answer ")
            .map_or(0, |n| n.parse().unwrap());
        n > 0
    });
    n
}

#[test]
fn a_restored_server_answers_at_its_old_address() {
    if !ready() {
        return;
    }
    for dns in ["0", "1"] {
        let mut sb = sandbox();
        sb.env.push(("PODBAG_EMBEDDED_DNS".into(), dns.into()));
        ok(&podbag(&sb, &["network", "create", "front"]));
        ok(&podbag(&sb, &["network", "create", "back"]));
        let (port, me) = (free_port(), me());
        let publish = format!("127.0.0.1:{port}:80");
        let mut options = vec!["run", "-d", "--name", "web", "-p", &publish];
        options.extend(["--network", "front", "-e", "PODBAG_TEST_SERVER=1"]);
        let programs = host_programs(&[&me]);
        options.extend(programs.iter().map(String::as_str));
        options.extend([
            IMAGE,
            &me,
            "--exact",
            "server_in_a_container",
            "--nocapture",
        ]);
        // Its address is not the first one that is free after its stop.
        start(&sb, "other", &["--network", "front"], "sleep 1000");
        ok(&podbag(&sb, &options));
        ok(&podbag(&sb, &["network", "connect", "back", "web"]));
        start(&sb, "peer", &["--network", "front"], "sleep 1000");
        assert_eq!(number(port), 1);
        assert_eq!(number(port), 2);
        ok(&podbag(&sb, &["checkpoint", "web"]));
        let ip = inspect(&sb, "web")["state"]["ip"].clone();
        assert_eq!(number(port), 3);
        ok(&podbag(&sb, &["rm", "-f", "other"]));
        ok(&podbag(&sb, &["stop", "-t", "0", "web"]));

        assert_eq!(ok(&podbag(&sb, &["restore", "web"])), "web");
        assert_eq!(number(port), 3);
        assert_eq!(number(port), 4);
        assert_eq!(inspect(&sb, "web")["state"]["ip"], ip);
        // The names of the network work in both directions.
        let get = "nc -w 5 web 80 </dev/null";
        assert_eq!(exec(&sb, "peer", get), "answer 5");
        exec(
            &sb,
            "web",
            "ping -c 1 -W 5 peer && ping -c 1 -W 5 127.0.0.1",
        );
        let resolver = exec(&sb, "web", "cat /etc/resolv.conf");
        assert_eq!(resolver.contains("127.0.0.11"), dns == "1", "{resolver}");
        if dns == "1" {
            exec(&sb, "web", "nslookup peer 127.0.0.11");
            exec(&sb, "peer", "nslookup web 127.0.0.11");
        }
        // Both networks are there.
        let links = exec(&sb, "web", "ls /sys/class/net");
        assert!(links.contains("eth0") && links.contains("eth1"), "{links}");
    }
}

/// Not a test of its own: `a_restored_terminal_can_be_attached` runs it as root.
#[test]
fn attached_to_a_terminal() {
    use std::io::Read;
    let Ok(container) = std::env::var("PODBAG_TEST_ATTACH") else {
        return;
    };
    let handle = podbag::ContainerHandle::get(&container).unwrap();
    let (mut output, input) = handle.attach_terminal().unwrap();
    let mut input = std::fs::File::from(input);
    let mut say = |line: &str, until: &str| {
        input.write_all(line.as_bytes()).unwrap();
        let mut got = String::new();
        while !got.contains(until) {
            let mut buf = [0; 1024];
            let n = output.read(&mut buf).unwrap();
            assert!(n > 0, "no {until:?} in {got:?}");
            got.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
    };
    say("echo now-$((kept+2))\r", "now-6");
    // The terminal has the size of the new client.
    handle.resize(33, 101).unwrap();
    say("stty size\r", "33 101");
    // Keys that send signals work: it is the terminal of the shell still.
    say("sleep 1000\r", "sleep 1000\r\n");
    std::thread::sleep(Duration::from_millis(300));
    say("\x03", "# ");
    say("exit 7\r", "exit 7");
}

#[test]
fn a_restored_terminal_can_be_attached() {
    if !ready() {
        return;
    }
    for keeper in ["1", "0"] {
        let mut sb = sandbox();
        sb.env.push(("PODBAG_KEEPER".into(), keeper.into()));
        let mut cmd = sb.podbag();
        cmd.args(["run", "-it", "--name", "sh", IMAGE, "sh"]);
        let (mut run, mut term) = on_terminal(cmd, 24, 80);
        read_until(&mut term, "# ", LIMIT);
        term.write_all(b"kept=4; echo is-$((kept+1))\r").unwrap();
        read_until(&mut term, "is-5", LIMIT);
        ok(&podbag(&sb, &["checkpoint", "sh"]));
        ok(&podbag(&sb, &["kill", "sh"]));
        run.wait().unwrap();
        has_ended(&sb, "sh");

        assert_eq!(ok(&podbag(&sb, &["restore", "sh"])), "sh");
        let mut attach = Command::new("sudo");
        attach
            .args(["-n", "env", "PODBAG_TEST_ATTACH=sh"])
            .arg(format!("PODBAG_DATA_DIR={}", sb.data().display()))
            .arg(format!("PODBAG_RUNTIME_DIR={}", sb.runtime().display()))
            .args([&me(), "--exact", "attached_to_a_terminal", "--nocapture"]);
        ok(&attach.output().unwrap());
        wait_until("the shell does not end", || {
            inspect(&sb, "sh")["state"]["exit_code"] == 7
        });
        assert!(log(&sb, "sh").iter().any(|l| l.contains("now-6")));
    }
}

#[test]
fn a_restored_tmux_session_goes_on() {
    if !ready() {
        return;
    }
    let (tmux, bash) = ("/usr/bin/tmux", "/usr/bin/bash");
    if !Path::new(tmux).exists() || !Path::new(bash).exists() {
        eprintln!("skipped: tmux and bash are not installed here");
        return;
    }
    let sb = sandbox();
    let mut options = host_programs(&[tmux, bash]);
    for dir in ["/usr/share/terminfo", "/lib/terminfo", "/usr/lib/locale"] {
        if Path::new(dir).exists() {
            options.extend(["-v".to_string(), format!("{dir}:{dir}:ro")]);
        }
    }
    // CRIU cannot save the `sh` of Alpine in tmux.
    for env in ["LANG=C.UTF-8", "SHELL=/usr/bin/bash"] {
        options.extend(["-e".to_string(), env.to_string()]);
    }
    let options: Vec<&str> = options.iter().map(String::as_str).collect();
    let session = "tmux new-session -d -s main -x 80 -y 24; exec sleep 1000";
    start(&sb, "t", &options, session);
    let tmux = |args: &[&str]| {
        let mut all = vec!["exec", "t", "tmux"];
        all.extend_from_slice(args);
        podbag(&sb, &all)
    };
    let screen = || stdout(&tmux(&["capture-pane", "-p", "-t", "main"]));
    let sees = |what: &str| wait_until(what, || screen().contains(what));
    wait_until("no session", || tmux(&["has-session"]).status.success());
    ok(&tmux(&[
        "send-keys",
        "-t",
        "main",
        "kept=41; echo is-$((kept+1))",
        "Enter",
    ]));
    sees("is-42");
    // A program in the foreground of the shell in tmux.
    ok(&tmux(&["send-keys", "-t", "main", "cat", "Enter"]));
    wait_until("cat does not start", || {
        let command = "#{pane_current_command}";
        stdout(&tmux(&["display", "-p", "-t", "main", command])) == "cat"
    });
    ok(&tmux(&["send-keys", "-t", "main", "line", "Enter"]));
    sees("line\nline");
    ok(&podbag(&sb, &["checkpoint", "t"]));
    ok(&tmux(&["kill-server"]));
    ok(&podbag(&sb, &["stop", "-t", "0", "t"]));

    ok(&podbag(&sb, &["restore", "t"]));
    sees("is-42");
    ok(&tmux(&["send-keys", "-t", "main", "more", "Enter"]));
    sees("more\nmore");
    ok(&tmux(&[
        "send-keys",
        "-t",
        "main",
        "C-d",
        "echo now-$((kept+2))",
        "Enter",
    ]));
    sees("now-43");
    // A client on a terminal of its own.
    let mut cmd = sb.podbag();
    cmd.args(["exec", "-it", "-e", "TERM=xterm", "t"])
        .args(["tmux", "attach", "-t", "main"]);
    let (mut client, mut term) = on_terminal(cmd, 24, 80);
    read_until(&mut term, "now-43", LIMIT);
    term.write_all(b"\x02d").unwrap();
    read_until(&mut term, "detached", LIMIT);
    assert!(client.wait().unwrap().success());
}

#[test]
fn containers_without_a_bridge_are_restored() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let port = free_port();
    for network in ["none", "host"] {
        // Its own loopback works, or the host's.
        let serve = format!("while :; do echo here | nc -l -s 127.0.0.1 -p {port}; done &");
        start(
            &sb,
            network,
            &["--network", network],
            &format!("{serve} {COUNT}"),
        );
        wait_until("no output", || count(&sb, network) > 2);
        let next = save(&sb, network);
        ok(&podbag(&sb, &["stop", "-t", "0", network]));
        restored(&sb, network, &next);
        let get = format!("nc -w 5 127.0.0.1 {port} </dev/null");
        assert_eq!(exec(&sb, network, &get), "here");
        if network == "host" {
            // The loop starts the next `nc` in a moment.
            wait_until("no answer", || answer(port).trim() == "here");
        } else {
            assert_eq!(answer(port), "");
        }
        let links = exec(&sb, network, "ls /sys/class/net");
        assert_eq!(links == "lo", network == "none", "{links}");
        ok(&podbag(&sb, &["rm", "-f", network]));
    }
}

/// `podbag restore <container>` with this CRIU.
fn restore_with(sb: &Sandbox, criu: &str, c: &str) -> Command {
    let mut cmd = sb.podbag();
    // The first is `-n env`: this goes to podbag.
    let args: Vec<_> = cmd.get_args().map(|a| a.to_owned()).collect();
    cmd = Command::new("sudo");
    cmd.args(&args[..2])
        .arg(format!("PODBAG_CRIU={criu}"))
        .args(&args[2..])
        .args(["restore", c])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd
}

#[test]
fn a_failed_restore_leaves_the_container_as_it_was() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    ok(&podbag(&sb, &["network", "create", "front"]));
    let port = free_port();
    let volume = sb.tmp.path().join("volume");
    std::fs::create_dir(&volume).unwrap();
    std::fs::write(volume.join("open"), "1").unwrap();
    let (publish, mount) = (
        format!("127.0.0.1:{port}:80"),
        format!("{}:/data", volume.display()),
    );
    start(
        &sb,
        "c",
        &["-p", &publish, "--network", "front", "-v", &mount],
        &format!("exec 4</data/open; {COUNT}"),
    );
    wait_until("no output", || count(&sb, "c") > 2);
    let next = save(&sb, "c");
    let folder = folder(&sb, "c");
    let archive = identity(&folder);
    exec(&sb, "c", "echo after >/after; rm /etc/motd");
    let ip = inspect(&sb, "c")["state"]["ip"]
        .as_str()
        .unwrap()
        .to_string();
    ok(&podbag(&sb, &["stop", "-t", "0", "c"]));
    let state = inspect(&sb, "c");
    let changes = ok(&podbag(&sb, &["diff", "c"]));
    assert!(
        changes.contains("A /after") && changes.contains("D /etc/motd"),
        "{changes}"
    );
    let refused = |out: &Output, why: &[&str]| {
        assert_eq!(out.status.code(), Some(125));
        assert_eq!(stdout(out), "");
        let said = stderr(out);
        for why in why {
            assert!(said.contains(why), "no {why:?} in {said}");
        }
        assert_eq!(inspect(&sb, "c"), state);
        assert_eq!(ok(&podbag(&sb, &["diff", "c"])), changes);
        assert_eq!(identity(&folder), archive);
        let names = ok(&sudo(&["ls", folder.to_str().unwrap()]));
        assert!(names.lines().any(|n| n == "stopped"), "{names}");
        assert!(!names.contains("restore.work"), "{names}");
    };

    // CRIU fails, at once and in the middle.
    let crash = criu_after(&sb, "crash", "exit 1");
    let out = restore_with(&sb, &crash, "c").output().unwrap();
    refused(&out, &["cannot restore container c", "CRIU"]);
    std::fs::write(volume.join("open"), "another size").unwrap();
    let out = podbag(&sb, &["restore", "c"]);
    let log = folder.join("restore.log");
    refused(
        &out,
        &[
            "another size than at the checkpoint",
            log.to_str().unwrap(),
            "as it was",
        ],
    );
    assert!(
        sudo(&["test", "-s", log.to_str().unwrap()])
            .status
            .success()
    );
    std::fs::write(volume.join("open"), "1").unwrap();
    // There is none.
    let out = restore_with(&sb, "/nowhere/criu", "c").output().unwrap();
    refused(&out, &["PODBAG_CRIU is /nowhere/criu"]);
    // Its port is taken.
    let taken = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
    refused(
        &podbag(&sb, &["restore", "c"]),
        &[&port.to_string(), "in use"],
    );
    drop(taken);
    // Its address is.
    start(
        &sb,
        "other",
        &["--network", "front", "--ip", &ip],
        "sleep 1000",
    );
    refused(
        &podbag(&sb, &["restore", "c"]),
        &[&ip, "container other", "network front"],
    );
    ok(&podbag(&sb, &["rm", "-f", "other"]));

    // After all that it can be restored, and started.
    restored(&sb, "c", &next);
    no_rest(&folder);
    ok(&podbag(&sb, &["stop", "-t", "0", "c"]));
    ok(&podbag(&sb, &["start", "c"]));
    wait_until("it does not start", || log_ones(&sb, "c") == 2);
}

/// How often a [`COUNT`] container began.
fn log_ones(sb: &Sandbox, c: &str) -> usize {
    log(sb, c).iter().filter(|n| *n == "1").count()
}

/// The process that has this lock in the container's folder, not a child of it.
fn holder(folder: &Path, lock: &str) -> String {
    let holders = sudo(&["fuser", folder.join(lock).to_str().unwrap()]);
    stdout(&holders)
        .split_whitespace()
        .min_by_key(|pid| pid.parse::<u32>().unwrap())
        .unwrap_or_default()
        .to_string()
}

/// The process that restores a container, once it waits for its CRIU, the program `criu`.
fn restorer(folder: &Path, criu: &str) -> String {
    let mut pid = String::new();
    wait_until("no restore started", || {
        // CRIU is a child of the restorer, or of its keeper: the restorer has the lock.
        let running = Command::new("pgrep").args(["-f", criu]).output().unwrap();
        if stdout(&running).is_empty() || !exists(&folder.join("restore.work/upper")) {
            return false;
        }
        pid = holder(folder, "shim.lock");
        !pid.is_empty()
    });
    pid
}

#[test]
fn a_restore_that_is_killed_can_be_repeated() {
    if !ready() {
        return;
    }
    for keeper in [true, false] {
        let mut sb = sandbox();
        let own = if keeper { "1" } else { "0" };
        sb.env.push(("PODBAG_KEEPER".into(), own.into()));
        start(&sb, "c", &[], COUNT);
        wait_until("no output", || count(&sb, "c") > 2);
        let next = save(&sb, "c");
        let folder = folder(&sb, "c");
        exec(&sb, "c", "echo after >/after");
        ok(&podbag(&sb, &["stop", "-t", "0", "c"]));
        let (criu, hold) = held_criu(&sb);
        let kill = |command_too: bool| {
            std::fs::write(&hold, "").unwrap();
            let restore = restore_with(&sb, &criu, "c").spawn().unwrap();
            let restorer = restorer(&folder, &criu);
            if command_too {
                ok(&sudo(&[
                    "kill",
                    "-KILL",
                    &holder(&folder, "checkpoint.lock"),
                ]));
            }
            ok(&sudo(&["kill", "-KILL", &restorer]));
            std::fs::remove_file(&hold).unwrap();
            let out = restore.wait_with_output().unwrap();
            assert!(!out.status.success());
            // The command puts the old files back; without it, the next one does.
            assert_eq!(exists(&folder.join("restore.work")), command_too);
            assert_eq!(inspect(&sb, "c")["state"]["status"], "exited");
        };
        // Whatever comes next finds the files as they were.
        for command_too in [false, true] {
            kill(command_too);
            let changes = ok(&podbag(&sb, &["diff", "c"]));
            assert!(changes.contains("A /after"), "{changes}");
            no_rest(&folder);
        }
        kill(true);
        ok(&podbag(&sb, &["start", "c"]));
        wait_until("it does not start", || log_ones(&sb, "c") == 2);
        assert_eq!(exec(&sb, "c", "cat /after"), "after");
        no_rest(&folder);
        ok(&podbag(&sb, &["stop", "-t", "0", "c"]));
        kill(true);
        restored(&sb, "c", &next);
        exec(&sb, "c", "test ! -e /after");
        no_rest(&folder);
        // One that goes while it is half restored leaves nothing.
        let cgroup = cgroup(&sb, "c");
        ok(&podbag(&sb, &["stop", "-t", "0", "c"]));
        kill(true);
        assert!(Path::new(&cgroup).exists());
        ok(&podbag(&sb, &["rm", "c"]));
        assert!(!exists(&folder));
        assert!(!Path::new(&cgroup).exists());
    }
}

#[test]
fn a_stop_and_a_removal_wait_for_the_restore() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(&sb, "c", &[], &format!("{HANDLER} {COUNT_ALONE}"));
    wait_until("no output", || count(&sb, "c") > 1);
    ok(&podbag(&sb, &["checkpoint", "c"]));
    ok(&podbag(&sb, &["kill", "c"]));
    has_ended(&sb, "c");
    let (criu, hold) = held_criu(&sb);
    std::fs::write(&hold, "").unwrap();
    let restore = restore_with(&sb, &criu, "c").spawn().unwrap();
    restorer(&folder(&sb, "c"), &criu);
    let mut stop = sb
        .podbag()
        .args(["stop", "c"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    // Nothing else starts it meanwhile, or restores it a second time.
    let out = podbag(&sb, &["start", "c"]);
    assert_eq!(out.status.code(), Some(125));
    assert!(stderr(&out).contains("already running"), "{}", stderr(&out));
    assert!(stop.try_wait().unwrap().is_none(), "the stop did not wait");
    std::fs::remove_file(&hold).unwrap();
    assert_eq!(ok(&restore.wait_with_output().unwrap()), "c");
    assert!(stop.wait().unwrap().success());
    let state = &inspect(&sb, "c")["state"];
    assert_eq!(
        (&state["status"], &state["exit_code"]),
        (&"exited".into(), &0.into())
    );
    assert_eq!(log(&sb, "c").last().unwrap(), "flushed");

    // `rm -f` waits, too, and longer than for a start (10 seconds). Then it ends the container.
    std::fs::write(&hold, "").unwrap();
    let restore = restore_with(&sb, &criu, "c").spawn().unwrap();
    let folder = folder(&sb, "c");
    restorer(&folder, &criu);
    let mut remove = sb.podbag().args(["rm", "-f", "c"]).spawn().unwrap();
    std::thread::sleep(Duration::from_secs(11));
    assert!(remove.try_wait().unwrap().is_none(), "rm did not wait");
    std::fs::remove_file(&hold).unwrap();
    assert!(remove.wait().unwrap().success());
    restore.wait_with_output().unwrap();
    assert!(!exists(&folder));
}

#[test]
fn what_cannot_be_restored_is_refused() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let refused = |c: &str, why: &str, fix: &str| {
        let out = podbag(&sb, &["restore", c]);
        assert_eq!(out.status.code(), Some(125), "{c}");
        let said = stderr(&out);
        assert!(said.contains(why) && said.contains(fix), "{c}: {said}");
        assert_eq!(stdout(&out), "");
    };
    refused("nobody", "nobody", "podbag ps -a");
    start(&sb, "c", &[], COUNT_ALONE);
    wait_until("no output", || count(&sb, "c") > 1);
    refused("c", "it is running", "podbag stop c");
    ok(&podbag(&sb, &["pause", "c"]));
    refused("c", "it is paused", "podbag stop c");
    ok(&podbag(&sb, &["unpause", "c"]));
    counts_on(&sb, "c");
    ok(&podbag(&sb, &["stop", "-t", "0", "c"]));
    refused("c", "it has no checkpoint", "podbag checkpoint c");
    ok(&podbag(&sb, &["create", "--name", "new", IMAGE, "true"]));
    refused("new", "it has no checkpoint", "podbag checkpoint new");
}

/// CRIU runs as root, and makes the restored processes.
#[test]
fn a_restored_process_has_its_old_rights() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    let cases: [(&str, &[&str]); 4] = [
        ("user", &["--user", "1000:1000", "-w", "/tmp"]),
        ("less", &["--cap-drop", "ALL", "--read-only"]),
        ("new", &["--security-opt", "no-new-privileges", "-m", "64m"]),
        ("all", &["--privileged"]),
    ];
    for (c, options) in cases {
        start(&sb, c, options, COUNT);
        wait_until("no output", || count(&sb, c) > 2);
        let look = "grep -E '^(Uid|Gid|Groups|Cap|NoNew|Seccomp)' /proc/1/status; \
                    readlink /proc/1/cwd; tr '\\0' '\\n' </proc/1/environ; \
                    cat /sys/fs/cgroup/memory.max; touch /new 2>&1 || :; \
                    head -c 1 /dev/kmsg 2>&1 | head -c 40; \
                    awk '{ print $5, $6, $9 }' /proc/1/mountinfo | sort";
        let before = exec(&sb, c, look);
        assert!(before.contains("CapEff:"), "{before}");
        let next = save(&sb, c);
        ok(&podbag(&sb, &["stop", "-t", "0", c]));
        restored(&sb, c, &next);
        assert_eq!(exec(&sb, c, look), before, "{c}");
        ok(&podbag(&sb, &["rm", "-f", c]));
    }
}

/// The restart policy and the health check of a restored container work as after a start.
#[test]
fn a_restored_container_is_watched() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(
        &sb,
        "c",
        &[
            "--restart=on-failure:3",
            "--health-cmd=test -e /healthy",
            "--health-interval=200ms",
            "--health-retries=1",
        ],
        &format!("touch /healthy; {COUNT}"),
    );
    let health = |wanted: &str| {
        wait_until(wanted, || inspect(&sb, "c")["health"]["status"] == wanted);
    };
    wait_until("no output", || count(&sb, "c") > 2);
    health("healthy");
    let next = save(&sb, "c");
    ok(&podbag(&sb, &["stop", "-t", "0", "c"]));
    restored(&sb, "c", &next);
    health("healthy");
    exec(&sb, "c", "rm /healthy");
    health("unhealthy");
    // It ends by itself: its command runs again, with the files that it has now.
    let pid = inspect(&sb, "c")["state"]["pid"].to_string();
    ok(&sudo(&["kill", "-KILL", &pid]));
    wait_until("it does not start again", || log_ones(&sb, "c") == 2);
    wait_until("no count", || inspect(&sb, "c")["restart_count"] == 1);
    health("healthy");
}
