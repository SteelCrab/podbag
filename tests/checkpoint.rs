#![cfg(target_os = "linux")]
//! `podbag checkpoint`: a running container is saved, and goes on. And `podbag checkpoint
//! check`. The saves need root and CRIU (`dev/ci/setup-cri.sh` installs it).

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

/// What a complete save leaves there.
const SAVED: [&str; 3] = ["checkpoint.json", "checkpoint.lock", "checkpoint.tar"];

/// What names one checkpoint: its record, and its archive (a new one has another inode and
/// time).
fn identity(folder: &Path) -> String {
    let archive = folder.join("checkpoint.tar");
    let stat = ok(&sudo(&[
        "stat",
        "-c",
        "%i %s %y %a %U",
        archive.to_str().unwrap(),
    ]));
    format!("{} {stat}", record(folder))
}

fn record(folder: &Path) -> Value {
    let file = folder.join("checkpoint.json");
    serde_json::from_str(&ok(&sudo(&["cat", file.to_str().unwrap()]))).unwrap()
}

/// The rows of `podbag checkpoint ls`, cut into their cells.
fn listed(sb: &Sandbox) -> Vec<Vec<String>> {
    let table = ok(&podbag(sb, &["checkpoint", "ls"]));
    let cells = |line: &str| -> Vec<String> {
        let cells = line.split("   ").map(str::trim).filter(|c| !c.is_empty());
        cells.map(String::from).collect()
    };
    let mut lines = table.lines().map(cells);
    assert_eq!(
        lines.next().unwrap(),
        ["CONTAINER", "IMAGE", "SAVED", "SIZE", "CRIU", "KERNEL"]
    );
    lines.collect()
}

/// The count and the size of the checkpoints in `podbag system df`.
fn disk_use(sb: &Sandbox) -> (String, String) {
    let table = ok(&podbag(sb, &["system", "df"]));
    let row = table.lines().find(|l| l.starts_with("Checkpoints"));
    let cells: Vec<&str> = row.unwrap().split_whitespace().collect();
    (cells[1].to_string(), cells[2].to_string())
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
    assert_eq!(saved(&folder), SAVED);
    let first = identity(&folder);
    assert!(first.ends_with(" 600 root"), "{first}");
    let id = folder.file_name().unwrap().to_str().unwrap()[..12].to_string();
    assert_eq!(ok(&podbag(&sb, &["checkpoint", &id])), id);
    counts_on(&sb, "web");
    assert_ne!(identity(&folder), first);
    assert_eq!(saved(&folder), SAVED);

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

/// glibc 2.42 and later makes a guard region for the stack of each thread, and CRIU 4.2 with
/// its page map cache fails for about one in five such processes. The program is this test
/// binary, with the libraries of this host.
#[test]
fn threads_of_glibc_are_saved() {
    if !ready() {
        return;
    }
    let me = std::env::current_exe().unwrap();
    let libraries = ok(&Command::new("ldd").arg(&me).output().unwrap());
    let mut options = vec![
        "-e".to_string(),
        "PODBAG_TEST_THREADS=1".to_string(),
        "-v".to_string(),
        format!("{}:/threads:ro", me.display()),
    ];
    for path in libraries.split_whitespace().filter(|w| w.starts_with('/')) {
        options.extend(["-v".to_string(), format!("{path}:{path}:ro")]);
    }
    let options: Vec<&str> = options.iter().map(String::as_str).collect();
    let sb = sandbox();
    let run = "/threads --exact threads_in_a_container --nocapture";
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
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    start(
        &sb,
        "web",
        &["-p", &format!("127.0.0.1:{port}:80")],
        "n=0; while :; do n=$((n+1)); echo \"answer $n\" | nc -l -p 80; done",
    );
    let number = || {
        let mut n = 0;
        wait_until("the port does not answer", || {
            let got = answer(port);
            n = got
                .trim()
                .strip_prefix("answer ")
                .map_or(0, |n| n.parse::<u64>().unwrap());
            n > 0
        });
        n
    };
    let before = number();
    ok(&podbag(&sb, &["checkpoint", "web"]));
    assert!(number() > before, "the server started again");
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
        [
            "checkpoint.json",
            "checkpoint.lock",
            "checkpoint.log",
            "checkpoint.tar"
        ]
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
    assert_eq!(saved(&folder), SAVED);
}

#[test]
fn checkpoints_are_listed_and_removed() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    assert!(listed(&sb).is_empty());
    assert_eq!(disk_use(&sb), ("0".to_string(), "0B".to_string()));
    // A container can have the name of a command.
    for c in ["ls", "web"] {
        start(&sb, c, &["--network", "none"], COUNT);
        wait_until("no output", || count(&sb, c) > 2);
        assert_eq!(ok(&podbag(&sb, &["checkpoint", "--", c])), c);
    }

    // The two saves can have the same second: then the names decide.
    let rows = listed(&sb);
    let criu = ok(&Command::new("criu").arg("--version").output().unwrap());
    let criu = criu.lines().next().unwrap().trim_start_matches("Version: ");
    let kernel = ok(&Command::new("uname").arg("-r").output().unwrap());
    assert_eq!(rows.len(), 2, "{rows:?}");
    for row in &rows {
        assert_eq!(row.len(), 6, "{row:?}");
        assert!(row[1].ends_with(IMAGE), "{row:?}");
        assert!(row[2].ends_with(" ago"), "{row:?}");
        assert_eq!(row[4], criu);
        assert_eq!(row[5], kernel);
    }
    let names = ok(&podbag(&sb, &["checkpoint", "ls", "-q"]));
    let names: Vec<&str> = names.lines().collect();
    assert_eq!(names, [&rows[0][0], &rows[1][0]]);
    assert!(names.contains(&"ls") && names.contains(&"web"));
    assert_eq!(disk_use(&sb).0, "2");

    // The new name, and nothing of a container that is gone.
    ok(&podbag(&sb, &["rename", "web", "front"]));
    ok(&podbag(&sb, &["rm", "-f", "ls"]));
    let rows = listed(&sb);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0][0], "front");
    assert_eq!(disk_use(&sb), ("1".to_string(), rows[0][3].clone()));

    // While it runs, the checkpoint is a copy.
    let refused = |args: &[&str], why: &str| {
        let out = podbag(&sb, args);
        assert_eq!(out.status.code(), Some(125), "{args:?}");
        let said = stderr(&out);
        assert!(said.contains(why), "{said}");
    };
    let remove = ["checkpoint", "rm", "front"];
    let folder = folder(&sb, "front");
    assert_eq!(ok(&podbag(&sb, &remove)), "front");
    assert_eq!(saved(&folder), ["checkpoint.lock"]);
    assert!(listed(&sb).is_empty());
    counts_on(&sb, "front");
    refused(&remove, "it has no checkpoint");

    // Once it has ended, the checkpoint is all that is left of its memory.
    ok(&podbag(&sb, &["checkpoint", "front"]));
    let before = identity(&folder);
    ok(&podbag(&sb, &["stop", "-t", "0", "front"]));
    refused(&remove, "the only copy of its memory");
    assert_eq!(identity(&folder), before);
    // After one that fails, the next one still goes.
    refused(&["checkpoint", "rm", "-f", "nobody", "front"], "nobody");
    assert!(listed(&sb).is_empty());
    refused(&["checkpoint", "rm", "-f", "front"], "it has no checkpoint");
}

/// The files of a save that was killed can be as big as the container's memory, and no list
/// shows them.
#[test]
fn a_removal_takes_what_a_killed_save_left() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(&sb, "c", &["--network", "none"], COUNT);
    wait_until("no output", || count(&sb, "c") > 2);
    let folder = folder(&sb, "c");
    let refused = |why: &str| {
        let out = podbag(&sb, &["checkpoint", "rm", "c"]);
        assert_eq!(out.status.code(), Some(125));
        let said = stderr(&out);
        assert!(said.contains(why), "{said}");
    };
    refused("it has no checkpoint");
    assert!(saved(&folder).is_empty());

    // The first save, killed with the command that watches it.
    let (criu, hold) = held_criu(&sb);
    std::fs::write(&hold, "").unwrap();
    let mut save = checkpoint_with(&sb, &criu, &["c"]).spawn().unwrap();
    let helper = freezer_of(&sb, "c");
    ok(&sudo(&["kill", "-KILL", &parent_of(&helper), &helper]));
    assert!(!save.wait().unwrap().success());
    std::fs::remove_file(&hold).unwrap();
    assert_eq!(saved(&folder), ["checkpoint.lock", "checkpoint.work"]);
    assert!(listed(&sb).is_empty());
    assert_eq!(ok(&podbag(&sb, &["checkpoint", "rm", "c"])), "c");
    assert_eq!(saved(&folder), ["checkpoint.lock"]);
    counts_on(&sb, "c");
    refused("it has no checkpoint");

    // The host went down in a later save: the files go, and the only copy of the memory stays.
    ok(&podbag(&sb, &["checkpoint", "c"]));
    let before = identity(&folder);
    ok(&podbag(&sb, &["stop", "-t", "0", "c"]));
    let script = "mkdir checkpoint.work && echo x > checkpoint.work/pages-1.img \
                  && echo x > checkpoint.tar.part";
    let script = format!("cd '{}' && {script}", folder.display());
    ok(&sudo(&["sh", "-ec", &script]));
    refused("the only copy of its memory");
    assert_eq!(saved(&folder), SAVED);
    assert_eq!(identity(&folder), before);
}

/// The archive and its record are two files: a save can end between them.
#[test]
fn a_checkpoint_is_listed_whatever_became_of_its_record() {
    if !ready() {
        return;
    }
    let sb = sandbox();
    start(&sb, "c", &["--network", "none"], COUNT);
    wait_until("no output", || count(&sb, "c") > 2);
    ok(&podbag(&sb, &["checkpoint", "c"]));
    let folder = folder(&sb, "c");
    let old = record(&folder);
    let shell = |script: &str| {
        let script = format!("cd '{}' && {script}", folder.display());
        ok(&sudo(&["sh", "-ec", &script]));
    };

    // The host went down when the new archive was in its place, and its record was not. (The
    // record is about the CRIU of the save: a second one, which can hang, does not start.)
    shell("cp checkpoint.json old");
    let ran = sb.tmp.path().join("ran");
    let once = criu_after(&sb, "once", &format!("mkdir '{}' || exit 1", ran.display()));
    ok(&checkpoint_with(&sb, &once, &["c"]).output().unwrap());
    let new = record(&folder);
    assert_ne!(new["archive"], old["archive"]);
    let known = listed(&sb).remove(0);
    shell("mv checkpoint.json checkpoint.json.part && mv old checkpoint.json");
    assert_eq!(listed(&sb)[0][3..], known[3..]);
    // A save that fails after that leaves the pair.
    let broken = criu_after(&sb, "broken", "exit 1");
    let out = checkpoint_with(&sb, &broken, &["c"]).output().unwrap();
    assert_eq!(out.status.code(), Some(125));
    assert_eq!(record(&folder), new);

    // No record: the archive is listed with what is known.
    shell("rm checkpoint.json");
    let bare = listed(&sb).remove(0);
    assert_eq!(bare[..2], known[..2]);
    assert_eq!(bare[3], known[3]);
    assert_eq!(bare[4..], ["-", "-"]);
    ok(&podbag(&sb, &["checkpoint", "c"]));
    assert_eq!(listed(&sb)[0][4..], known[4..]);
    assert!(saved(&folder).contains(&"checkpoint.json".to_string()));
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
    assert_eq!(saved(&folder), SAVED);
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
    wait_until("it does not end", || {
        inspect(&sb, "c")["state"]["status"] == "exited"
    });
    std::fs::remove_file(&hold).unwrap();
    let out = save.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(125));
    let said = stderr(&out);
    assert!(said.contains("it ended while it was saved"), "{said}");
    assert_eq!(identity(&folder), before);
    assert_eq!(saved(&folder), SAVED);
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
    assert_eq!(saved(&folder), SAVED);

    // The last one is listed meanwhile, and a removal takes the new one with it.
    std::fs::write(&hold, "").unwrap();
    let next = checkpoint_with(&sb, &criu, &["c"]).spawn().unwrap();
    helper_of(&folder);
    assert_eq!(listed(&sb).len(), 1);
    let mut remove = sb
        .podbag()
        .args(["checkpoint", "rm", "c"])
        .stdout(Stdio::null())
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    assert!(
        remove.try_wait().unwrap().is_none(),
        "the removal did not wait"
    );
    std::fs::remove_file(&hold).unwrap();
    assert_eq!(ok(&next.wait_with_output().unwrap()), "c");
    assert!(remove.wait().unwrap().success());
    assert_eq!(saved(&folder), ["checkpoint.lock"]);
    counts_on(&sb, "c");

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
