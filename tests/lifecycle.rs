#![cfg(target_os = "linux")]
//! Container life: background runs, state, logs, names, removal, stop, kill, exec, terminals.

mod common;
use common::*;
use std::time::{Duration, Instant};

fn podbag(sb: &Sandbox, args: &[&str]) -> std::process::Output {
    sb.podbag().args(args).output().unwrap()
}

fn ok(out: &std::process::Output) -> String {
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(out));
    stdout(out)
}

/// `run -d --rootfs <alpine> <options...> <command...>`; returns the container ID.
fn start(sb: &Sandbox, options: &[&str], command: &[&str]) -> String {
    let mut args = vec!["run", "-d"];
    args.extend_from_slice(options);
    let rootfs = rootfs();
    args.extend_from_slice(&["--rootfs", &rootfs]);
    args.extend_from_slice(command);
    ok(&podbag(sb, &args))
}

fn inspect(sb: &Sandbox, c: &str) -> serde_json::Value {
    serde_json::from_str(&ok(&podbag(sb, &["inspect", c]))).unwrap()
}

fn wait_for_status(sb: &Sandbox, c: &str, status: &str) -> serde_json::Value {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let info = inspect(sb, c);
        if info["state"]["status"] == status {
            return info;
        }
        assert!(
            Instant::now() < deadline,
            "container never became {status}: {info}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn detached_run_prints_the_id_and_keeps_running() {
    let sb = Sandbox::new();
    let t = Instant::now();
    let id = start(&sb, &[], &["sleep", "3"]);
    assert!(
        t.elapsed() < Duration::from_secs(2),
        "run -d waited for the container"
    );
    assert_eq!(id.len(), 64, "{id}");
    let info = inspect(&sb, &id);
    assert_eq!(info["state"]["status"], "running", "{info}");
    assert_eq!(info["name"], id[..12]);
    let info = wait_for_status(&sb, &id, "exited");
    assert_eq!(info["state"]["exit_code"], 0);
}

#[test]
fn logs_show_detached_output_in_order() {
    let sb = Sandbox::new();
    let id = start(
        &sb,
        &[],
        &[
            "sh",
            "-c",
            "echo one; sleep 0.2; echo two >&2; sleep 0.2; echo three",
        ],
    );
    wait_for_status(&sb, &id, "exited");
    let out = podbag(&sb, &["logs", &id]);
    assert_eq!(stdout(&out), "one\nthree");
    assert_eq!(stderr(&out).trim(), "two");
}

#[test]
fn foreground_output_is_also_logged() {
    let sb = Sandbox::new();
    assert_eq!(
        ok(&podbag(
            &sb,
            &["run", "--name", "fg", "--rootfs", &rootfs(), "echo", "hi"]
        )),
        "hi"
    );
    assert_eq!(ok(&podbag(&sb, &["logs", "fg"])), "hi");
}

#[test]
fn exited_container_stays_without_rm() {
    let sb = Sandbox::new();
    let out = podbag(
        &sb,
        &[
            "run",
            "--name",
            "three",
            "--rootfs",
            &rootfs(),
            "sh",
            "-c",
            "exit 3",
        ],
    );
    assert_eq!(out.status.code(), Some(3));
    let info = inspect(&sb, "three");
    assert_eq!(
        (
            info["state"]["status"].clone(),
            info["state"]["exit_code"].clone()
        ),
        ("exited".into(), 3.into())
    );
}

#[test]
fn rm_flag_removes_the_container() {
    let sb = Sandbox::new();
    ok(&podbag(
        &sb,
        &[
            "run",
            "--rm",
            "--name",
            "gone",
            "--rootfs",
            &rootfs(),
            "true",
        ],
    ));
    let out = podbag(&sb, &["inspect", "gone"]);
    assert_eq!(out.status.code(), Some(125));
    assert!(
        stderr(&out).contains("cannot find container gone"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn ps_lists_running_and_all() {
    let sb = Sandbox::new();
    let running = start(&sb, &["--name", "busy"], &["sleep", "5"]);
    ok(&podbag(
        &sb,
        &["run", "--name", "done", "--rootfs", &rootfs(), "true"],
    ));
    let ps = ok(&podbag(&sb, &["ps"]));
    assert!(
        ps.lines().next().unwrap().starts_with("CONTAINER ID"),
        "{ps}"
    );
    assert!(
        ps.contains("busy") && ps.contains(&running[..12]) && ps.contains("Up "),
        "{ps}"
    );
    assert!(!ps.contains("done"), "{ps}");
    let all = ok(&podbag(&sb, &["ps", "-a"]));
    assert!(all.contains("done") && all.contains("Exited (0)"), "{all}");
    let quiet = ok(&podbag(&sb, &["ps", "-a", "-q"]));
    assert_eq!(quiet.lines().count(), 2, "{quiet}");
    ok(&podbag(&sb, &["rm", "-f", "busy"]));
}

#[test]
fn duplicate_names_are_rejected() {
    let sb = Sandbox::new();
    ok(&podbag(
        &sb,
        &["run", "--name", "web", "--rootfs", &rootfs(), "true"],
    ));
    let out = podbag(
        &sb,
        &["run", "--name", "web", "--rootfs", &rootfs(), "true"],
    );
    assert_eq!(out.status.code(), Some(125));
    assert!(
        stderr(&out).contains("the name web is in use"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn rm_refuses_a_running_container_without_force() {
    let sb = Sandbox::new();
    start(&sb, &["--name", "live"], &["sleep", "10"]);
    let out = podbag(&sb, &["rm", "live"]);
    assert_eq!(out.status.code(), Some(125));
    assert!(stderr(&out).contains("is running"), "{}", stderr(&out));
    ok(&podbag(&sb, &["rm", "-f", "live"]));
    assert_eq!(podbag(&sb, &["inspect", "live"]).status.code(), Some(125));
}

#[test]
fn rm_removes_an_exited_container_and_its_files() {
    let sb = Sandbox::new();
    ok(&podbag(
        &sb,
        &["run", "--name", "x", "--rootfs", &rootfs(), "true"],
    ));
    ok(&podbag(&sb, &["rm", "x"]));
    let left: Vec<_> = std::fs::read_dir(sb.data().join("containers"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn logs_follow_ends_when_the_container_exits() {
    let sb = Sandbox::new();
    let id = start(&sb, &[], &["sh", "-c", "echo a; sleep 1; echo b"]);
    let t = Instant::now();
    let out = podbag(&sb, &["logs", "-f", &id]);
    assert_eq!(stdout(&out), "a\nb");
    assert!(t.elapsed() < Duration::from_secs(10));
}

/// A stored time, `2026-12-11T00:00:00.123456789Z`, and the text after it.
fn split_time(line: &str) -> Result<(&str, &str), String> {
    let (time, text) = line
        .split_once(' ')
        .ok_or_else(|| format!("no time in {line:?}"))?;
    let rfc3339 = time.len() >= 20 && time.as_bytes()[10] == b'T' && time.ends_with('Z');
    if !rfc3339 {
        return Err(format!("{time:?} is not an RFC 3339 UTC time"));
    }
    Ok((time, text))
}

/// A running `podbag logs -f`, its stdout and stderr read line by line on threads of their
/// own, so that the test can give up at a deadline instead of waiting forever.
struct Follower {
    child: std::process::Child,
    output_lines: std::sync::mpsc::Receiver<std::io::Result<String>>,
    error_lines: std::sync::mpsc::Receiver<std::io::Result<String>>,
    deadline: Instant,
}

/// Send the lines read from `stream` until it ends.
fn read_lines(
    stream: impl std::io::Read + Send + 'static,
) -> std::sync::mpsc::Receiver<std::io::Result<String>> {
    use std::io::BufRead;
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stream).lines() {
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    receiver
}

impl Follower {
    fn spawn(sb: &Sandbox, args: &[&str], timeout: Duration) -> std::io::Result<Follower> {
        let mut child = sb
            .podbag()
            .args(args)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        let missing = || std::io::Error::other("the child has no pipe");
        let output_lines = read_lines(child.stdout.take().ok_or_else(missing)?);
        let error_lines = read_lines(child.stderr.take().ok_or_else(missing)?);
        Ok(Follower {
            child,
            output_lines,
            error_lines,
            deadline: Instant::now() + timeout,
        })
    }

    /// Stop the follower and wait for it to end, then fail with what was missing.
    fn give_up(&mut self, missing: &str) -> String {
        let killed = self.child.kill();
        let waited = self.child.wait();
        format!("no {missing} from podbag logs -f in time (kill: {killed:?}, wait: {waited:?})")
    }

    /// The next stdout line; `what` names it in the failure.
    fn output_line(&mut self, what: &str) -> Result<String, String> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        match self.output_lines.recv_timeout(left) {
            Ok(line) => line.map_err(|e| format!("reading {what}: {e}")),
            Err(_) => Err(self.give_up(what)),
        }
    }

    /// Every line still to come on stdout and stderr, and the exit status, once the
    /// follower ends by itself.
    fn finish(mut self) -> Result<(Vec<String>, Vec<String>, Option<i32>), String> {
        let mut streams = [Vec::new(), Vec::new()];
        for (index, name) in [(0, "end of stdout"), (1, "end of stderr")] {
            loop {
                let left = self.deadline.saturating_duration_since(Instant::now());
                let lines = if index == 0 {
                    &self.output_lines
                } else {
                    &self.error_lines
                };
                match lines.recv_timeout(left) {
                    Ok(line) => streams[index].push(line.map_err(|e| e.to_string())?),
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        let got = format!("{:?}", streams);
                        return Err(format!("{}; got {got}", self.give_up(name)));
                    }
                }
            }
        }
        let code = loop {
            match self.child.try_wait().map_err(|e| e.to_string())? {
                Some(status) => break status.code(),
                None if Instant::now() >= self.deadline => return Err(self.give_up("exit")),
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let [output, errors] = streams;
        Ok((output, errors, code))
    }
}

#[test]
fn logs_timestamps_start_each_line_with_its_time() -> Result<(), Box<dyn std::error::Error>> {
    let sb = Sandbox::new();
    // A line longer than one 16 KiB log record, one on stderr, then a line written only
    // once `logs -f` has printed what came before.
    // (The file goes to a tmpfs: the shared root filesystem must not keep it.)
    let id = start(
        &sb,
        &["--tmpfs", "/mnt"],
        &[
            "sh",
            "-c",
            "head -c 20000 /dev/zero | tr '\\0' x; echo; echo b >&2; \
             while [ ! -e /mnt/go ]; do sleep 0.05; done; echo c",
        ],
    );
    let mut logs = Follower::spawn(
        &sb,
        &["logs", "-f", "--timestamps", &id],
        Duration::from_secs(30),
    )?;
    let long_line = logs.output_line("first line (20000 x)")?;
    let (first_time, text) = split_time(&long_line)?;
    assert_eq!(text, "x".repeat(20000), "one time for the whole line");

    // Output comes before the state says running, and exec needs that state.
    wait_for_status(&sb, &id, "running");
    ok(&podbag(&sb, &["exec", &id, "touch", "/mnt/go"]));
    let (rest, error_lines, code) = logs.finish()?;
    assert_eq!(code, Some(0), "{error_lines:?}");
    let later: Vec<_> = rest
        .iter()
        .map(|l| split_time(l))
        .collect::<Result<_, _>>()?;
    assert_eq!(later.len(), 1, "{rest:?}");
    assert_eq!(later[0].1, "c");
    assert!(first_time < later[0].0, "{first_time} then {}", later[0].0);
    let errors: Vec<_> = error_lines
        .iter()
        .map(|l| split_time(l))
        .collect::<Result<_, _>>()?;
    assert_eq!(errors.len(), 1, "{error_lines:?}");
    assert_eq!(errors[0].1, "b");

    // Without the option the text is as the container wrote it.
    assert_eq!(
        stdout(&podbag(&sb, &["logs", &id])),
        format!("{}\nc", "x".repeat(20000))
    );
    Ok(())
}

#[test]
fn logs_timestamps_give_each_run_its_time() -> Result<(), Box<dyn std::error::Error>> {
    let sb = Sandbox::new();
    // The output of each run ends without a newline.
    let rootfs = rootfs();
    ok(&podbag(
        &sb,
        &["run", "--name", "r", "--rootfs", &rootfs, "printf", "ready"],
    ));
    assert_eq!(ok(&podbag(&sb, &["start", "-a", "r"])), "ready");
    wait_for_status(&sb, "r", "exited");

    assert_eq!(ok(&podbag(&sb, &["logs", "r"])), "readyready");
    let stamped = ok(&podbag(&sb, &["logs", "-t", "r"]));
    let times: Vec<&str> = stamped
        .split_terminator("ready")
        .map(|time| time.strip_suffix(' ').ok_or(format!("{stamped:?}")))
        .collect::<Result<_, _>>()?;
    assert_eq!(times.len(), 2, "a time for each run: {stamped:?}");
    for time in &times {
        split_time(&format!("{time} ready"))?;
    }
    assert!(times[0] < times[1], "{stamped:?}");
    Ok(())
}

#[test]
fn logs_timestamps_give_each_run_its_time_at_the_record_limit()
-> Result<(), Box<dyn std::error::Error>> {
    const LIMIT: usize = podbag::shim::logbook::MAX_LINE;
    let rootfs = rootfs();
    for size in [LIMIT - 1, LIMIT, LIMIT + 1, 2 * LIMIT, 2 * LIMIT + 1] {
        let sb = Sandbox::new();
        // The output of each run is one line without a newline.
        let print = format!("head -c {size} /dev/zero | tr '\\000' A");
        ok(&podbag(
            &sb,
            &[
                "run", "--name", "r", "--rootfs", &rootfs, "sh", "-c", &print,
            ],
        ));
        ok(&podbag(&sb, &["start", "-a", "r"]));
        wait_for_status(&sb, "r", "exited");

        let run = "A".repeat(size);
        let plain = ok(&podbag(&sb, &["logs", "r"]));
        assert!(
            plain == run.repeat(2),
            "{size} bytes a run: {}",
            plain.len()
        );
        let stamped = ok(&podbag(&sb, &["logs", "-t", "r"]));
        let times: Vec<&str> = stamped
            .split_terminator(&run)
            .map(|time| time.strip_suffix(' ').ok_or("no time before a run"))
            .collect::<Result<_, _>>()
            .map_err(|e| format!("{size} bytes a run: {e}"))?;
        assert_eq!(times.len(), 2, "a time for each run of {size} bytes");
        for time in &times {
            split_time(&format!("{time} A"))?;
        }
        assert!(times[0] < times[1], "{size} bytes a run: {times:?}");
    }
    Ok(())
}

#[test]
fn logs_keep_a_full_record_before_later_output_of_the_other_stream()
-> Result<(), Box<dyn std::error::Error>> {
    const LIMIT: usize = podbag::shim::logbook::MAX_LINE;
    let sb = Sandbox::new();
    let rootfs = rootfs();
    let print =
        format!("head -c {LIMIT} /dev/zero | tr '\\000' A; sleep 0.3; echo WARN >&2; sleep 0.2");
    ok(&podbag(
        &sb,
        &[
            "run", "--name", "o", "--rootfs", &rootfs, "sh", "-c", &print,
        ],
    ));
    wait_for_status(&sb, "o", "exited");

    let last = podbag(&sb, &["logs", "--tail", "1", "o"]);
    assert_eq!(stderr(&last), "WARN\n");
    assert_eq!(ok(&last).len(), 0, "stdout came before");

    // Both streams in one pipe, as `logs 2>&1`.
    let (mut reader, writer) = std::io::pipe()?;
    let mut child = {
        let mut command = sb.podbag();
        command
            .args(["logs", "o"])
            .stdout(writer.try_clone()?)
            .stderr(writer);
        command.spawn()?
    };
    let mut both = String::new();
    std::io::Read::read_to_string(&mut reader, &mut both)?;
    assert!(child.wait()?.success());
    assert!(both == format!("{}WARN\n", "A".repeat(LIMIT)), "order");
    Ok(())
}

#[test]
fn logs_report_write_failures_but_allow_closed_pipes() -> Result<(), Box<dyn std::error::Error>> {
    use std::fs::OpenOptions;
    let sb = Sandbox::new();
    let rootfs = rootfs();
    ok(&podbag(
        &sb,
        &[
            "run",
            "--name",
            "w",
            "--rootfs",
            &rootfs,
            "sh",
            "-c",
            "echo out; echo err >&2",
        ],
    ));
    let full = || OpenOptions::new().write(true).open("/dev/full");
    for options in [&["logs"][..], &["logs", "-t"][..]] {
        let args: Vec<&str> = options.iter().copied().chain(["w"]).collect();
        // stdout fails: the message goes to stderr.
        let out = sb.podbag().args(&args).stdout(full()?).output()?;
        let error_text = stderr(&out);
        assert_eq!(out.status.code(), Some(1), "{args:?}: {error_text}");
        assert!(
            error_text.contains("podbag: cannot write the logs"),
            "{args:?}: {error_text}"
        );
        // stderr fails: the message cannot be written either, the status stays.
        let out = sb.podbag().args(&args).stderr(full()?).output()?;
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        // Both fail.
        let out = sb
            .podbag()
            .args(&args)
            .stdout(full()?)
            .stderr(full()?)
            .output()?;
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        // The reader is gone.
        let (reader, writer) = std::io::pipe()?;
        drop(reader);
        let out = sb.podbag().args(&args).stdout(writer).output()?;
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
    }
    Ok(())
}

fn exit_code(sb: &Sandbox, c: &str) -> serde_json::Value {
    wait_for_status(sb, c, "exited")["state"]["exit_code"].clone()
}

#[test]
fn stop_ends_a_container_that_handles_sigterm() {
    let sb = Sandbox::new();
    start(
        &sb,
        &["--name", "polite"],
        &[
            "sh",
            "-c",
            "trap 'exit 0' TERM; while true; do sleep 0.1; done",
        ],
    );
    let t = Instant::now();
    ok(&podbag(&sb, &["stop", "-t", "5", "polite"]));
    assert!(
        t.elapsed() < Duration::from_secs(4),
        "stop took {:?}",
        t.elapsed()
    );
    assert_eq!(exit_code(&sb, "polite"), 0);
}

#[test]
fn stop_escalates_to_sigkill_after_the_timeout() {
    let sb = Sandbox::new();
    start(
        &sb,
        &["--name", "stubborn"],
        &["sh", "-c", "trap '' TERM; while true; do sleep 0.1; done"],
    );
    let t = Instant::now();
    ok(&podbag(&sb, &["stop", "-t", "1", "stubborn"]));
    let took = t.elapsed();
    assert!(
        took >= Duration::from_secs(1) && took < Duration::from_secs(5),
        "stop took {took:?}"
    );
    assert_eq!(exit_code(&sb, "stubborn"), 137);
}

#[test]
fn kill_sends_the_named_signal() {
    let sb = Sandbox::new();
    start(
        &sb,
        &["--name", "k"],
        &[
            "sh",
            "-c",
            "trap 'exit 42' USR1; while true; do sleep 0.1; done",
        ],
    );
    std::thread::sleep(Duration::from_millis(300));
    ok(&podbag(&sb, &["kill", "-s", "USR1", "k"]));
    assert_eq!(exit_code(&sb, "k"), 42);
}

// Rootless: a container process running as another user (a subordinate ID) cannot be
// signaled from the host user; the shim must do it from inside the user namespace.
#[test]
fn stop_reaches_a_non_root_container_user() {
    let sb = Sandbox::new();
    start(
        &sb,
        &["--name", "guest", "-u", "405"],
        &[
            "sh",
            "-c",
            "trap 'exit 7' TERM; while true; do sleep 0.1; done",
        ],
    );
    std::thread::sleep(Duration::from_millis(300));
    ok(&podbag(&sb, &["stop", "-t", "5", "guest"]));
    assert_eq!(exit_code(&sb, "guest"), 7);
}

#[test]
fn ps_marks_a_container_with_a_dead_shim_as_exited() {
    let sb = Sandbox::new();
    start(&sb, &["--name", "orphan"], &["sleep", "30"]);
    let shim = inspect(&sb, "orphan")["state"]["shim_pid"]
        .as_u64()
        .unwrap()
        .to_string();
    let killer = if root_mode() {
        vec!["sudo", "-n", "kill", "-KILL", &shim]
    } else {
        vec!["kill", "-KILL", &shim]
    };
    assert!(
        std::process::Command::new(killer[0])
            .args(&killer[1..])
            .status()
            .unwrap()
            .success()
    );
    let info = wait_for_status(&sb, "orphan", "exited");
    assert!(info["state"]["exit_code"].is_null(), "{info}");
    assert!(ok(&podbag(&sb, &["ps", "-a"])).contains("Exited (?)"));
    ok(&podbag(&sb, &["rm", "orphan"]));
}

fn running(sb: &Sandbox, name: &str, options: &[&str]) -> String {
    let mut opts = vec!["--name", name];
    opts.extend_from_slice(options);
    let id = start(sb, &opts, &["sleep", "30"]);
    std::thread::sleep(Duration::from_millis(200));
    id
}

#[test]
fn exec_runs_in_the_container_namespaces() {
    let sb = Sandbox::new();
    let id = running(&sb, "ns", &[]);
    assert_eq!(ok(&podbag(&sb, &["exec", "ns", "hostname"])), id[..12]);
    assert_eq!(
        ok(&podbag(
            &sb,
            &["exec", "ns", "sh", "-c", "tr '\\0' ' ' < /proc/1/cmdline"]
        )),
        "sleep 30"
    );
    assert!(ok(&podbag(&sb, &["exec", "ns", "cat", "/etc/alpine-release"])).starts_with('3'));
    ok(&podbag(&sb, &["rm", "-f", "ns"]));
}

#[test]
fn exec_uses_container_env_and_user_flag() {
    let sb = Sandbox::new();
    running(&sb, "env", &["-e", "FOO=bar", "-w", "/tmp"]);
    assert_eq!(
        ok(&podbag(
            &sb,
            &["exec", "env", "sh", "-c", "echo $FOO; id -u; pwd"]
        )),
        "bar\n0\n/tmp"
    );
    assert_eq!(
        ok(&podbag(&sb, &["exec", "-u", "405", "env", "id", "-u"])),
        "405"
    );
    assert_eq!(
        ok(&podbag(
            &sb,
            &[
                "exec",
                "-e",
                "A=1",
                "-w",
                "/etc",
                "env",
                "sh",
                "-c",
                "echo $A; pwd"
            ]
        )),
        "1\n/etc"
    );
    ok(&podbag(&sb, &["rm", "-f", "env"]));
}

#[test]
fn exec_exit_code_propagates() {
    let sb = Sandbox::new();
    running(&sb, "codes", &[]);
    assert_eq!(
        podbag(&sb, &["exec", "codes", "sh", "-c", "exit 5"])
            .status
            .code(),
        Some(5)
    );
    let out = podbag(&sb, &["exec", "codes", "/no/such"]);
    assert_eq!(out.status.code(), Some(127), "{}", stderr(&out));
    ok(&podbag(&sb, &["rm", "-f", "codes"]));
}

#[test]
fn exec_does_not_stop_the_container() {
    let sb = Sandbox::new();
    running(&sb, "stay", &[]);
    ok(&podbag(&sb, &["exec", "stay", "true"]));
    assert_eq!(inspect(&sb, "stay")["state"]["status"], "running");
    ok(&podbag(&sb, &["rm", "-f", "stay"]));
}

#[test]
fn exec_into_a_stopped_container_fails() {
    let sb = Sandbox::new();
    ok(&podbag(
        &sb,
        &["run", "--name", "over", "--rootfs", &rootfs(), "true"],
    ));
    let out = podbag(&sb, &["exec", "over", "true"]);
    assert_eq!(out.status.code(), Some(125));
    assert!(stderr(&out).contains("is not running"), "{}", stderr(&out));
}

// Every run option must also apply to background containers.
#[test]
fn detached_run_keeps_every_option() {
    let sb = Sandbox::new();
    start(
        &sb,
        &[
            "--name",
            "opts",
            "-u",
            "405",
            "-e",
            "X=1",
            "-w",
            "/tmp",
            "--hostname",
            "hh",
        ],
        &["sh", "-c", "id -u; echo $X; pwd; hostname"],
    );
    wait_for_status(&sb, "opts", "exited");
    assert_eq!(ok(&podbag(&sb, &["logs", "opts"])), "405\n1\n/tmp\nhh");
}

#[test]
fn tty_gives_the_container_a_terminal() {
    let sb = Sandbox::new();
    let out = podbag(&sb, &["run", "--rm", "-t", "--rootfs", &rootfs(), "tty"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(stdout(&out), "/dev/pts/0");
}

#[test]
fn exec_tty_gives_a_terminal() {
    let sb = Sandbox::new();
    running(&sb, "termy", &[]);
    let out = podbag(&sb, &["exec", "-t", "termy", "tty"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(stdout(&out).starts_with("/dev/pts/"), "{}", stdout(&out));
    ok(&podbag(&sb, &["rm", "-f", "termy"]));
}

#[test]
fn tty_output_is_one_stream_in_logs() {
    let sb = Sandbox::new();
    ok(&podbag(
        &sb,
        &[
            "run",
            "-t",
            "--name",
            "one",
            "--rootfs",
            &rootfs(),
            "sh",
            "-c",
            "echo out; echo err >&2",
        ],
    ));
    let out = podbag(&sb, &["logs", "one"]);
    assert_eq!(stdout(&out).replace('\r', ""), "out\nerr");
    assert_eq!(stderr(&out), "");
}

#[test]
fn tty_console_is_the_container_terminal() {
    let sb = Sandbox::new();
    let out = podbag(
        &sb,
        &[
            "run",
            "--rm",
            "-t",
            "--rootfs",
            &rootfs(),
            "sh",
            "-ec",
            "test -c /dev/console; echo console-output > /dev/console",
        ],
    );
    assert_eq!(ok(&out), "console-output");
}

// Review fixes.

// A normal desktop user's runtime directory (/run/user/1000/podbag) left no room in the
// 108-byte socket address for the container's control socket.
#[test]
fn runs_with_a_long_runtime_dir() {
    let mut sb = Sandbox::new();
    let long = sb.tmp.path().join("r".repeat(80));
    sb.env
        .push(("PODBAG_RUNTIME_DIR".into(), long.display().to_string()));
    let out = sb.run(&["true"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    start(&sb, &["--name", "far"], &["sleep", "30"]);
    ok(&podbag(&sb, &["kill", "far"]));
    wait_for_status(&sb, "far", "exited");
}

fn kill_as_owner(pid: &str) {
    let mut cmd = if root_mode() {
        let mut c = std::process::Command::new("sudo");
        c.args(["-n", "kill"]);
        c
    } else {
        std::process::Command::new("kill")
    };
    assert!(cmd.args(["-KILL", pid]).status().unwrap().success());
}

// PR_SET_PDEATHSIG is cleared when the container switches to another user, so a killed
// shim used to leave a non-root container running with nothing to stop it.
#[test]
fn killed_shim_takes_a_non_root_container_with_it() {
    let sb = Sandbox::new();
    start(&sb, &["--name", "orphan", "-u", "405"], &["sleep", "30"]);
    let st = inspect(&sb, "orphan")["state"].clone();
    let (shim, pid) = (st["shim_pid"].to_string(), st["pid"].as_u64().unwrap());
    kill_as_owner(&shim);
    let deadline = Instant::now() + Duration::from_secs(5);
    while std::path::Path::new(&format!("/proc/{pid}")).exists() {
        assert!(
            Instant::now() < deadline,
            "container process {pid} outlived its shim"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Run podbag with a new terminal as its controlling terminal, like a user's shell does.
fn on_podbag_terminal(sb: &Sandbox, args: &[&str]) -> (std::process::Child, std::fs::File) {
    let mut cmd = sb.podbag();
    cmd.args(args);
    on_terminal(cmd, 24, 80)
}

fn wait_with_timeout(child: &mut std::process::Child, timeout: Duration) -> Option<i32> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(st) = child.try_wait().unwrap() {
            return st.code();
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("podbag did not end within {timeout:?}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// With -t but no -i the terminal stays in normal mode, so Ctrl+C becomes SIGINT for the
// caller's process group, which the container (in its own session) is not part of.
#[test]
fn tty_without_i_passes_ctrl_c() {
    use std::io::Write;
    let sb = Sandbox::new();
    let script = "trap 'echo got-int; exit 3' INT; echo ready; while :; do sleep 0.1; done";
    let (mut child, mut term) = on_podbag_terminal(
        &sb,
        &[
            "run",
            "--rm",
            "-t",
            "--rootfs",
            &rootfs(),
            "sh",
            "-c",
            script,
        ],
    );
    read_until(&mut term, "ready", Duration::from_secs(10));
    term.write_all(b"\x03").unwrap();
    read_until(&mut term, "got-int", Duration::from_secs(5));
    assert_eq!(
        wait_with_timeout(&mut child, Duration::from_secs(5)),
        Some(3)
    );
}

// The caller's terminal must not be the container's controlling terminal: through
// /dev/tty a container could read it, or push keystrokes into the user's shell (TIOCSTI).
#[test]
fn container_cannot_reach_the_callers_terminal() {
    let sb = Sandbox::new();
    let probe = "if (: </dev/tty) 2>/dev/null; then echo tty-open; else echo tty-closed; fi";
    let (mut child, mut term) = on_podbag_terminal(
        &sb,
        &["run", "--rm", "--rootfs", &rootfs(), "sh", "-c", probe],
    );
    let seen = read_until(&mut term, "tty-", Duration::from_secs(10));
    wait_with_timeout(&mut child, Duration::from_secs(5));
    assert!(!seen.contains("tty-open"), "run: {seen:?}");

    running(&sb, "probe", &[]);
    let (mut child, mut term) = on_podbag_terminal(&sb, &["exec", "probe", "sh", "-c", probe]);
    let seen = read_until(&mut term, "tty-", Duration::from_secs(10));
    wait_with_timeout(&mut child, Duration::from_secs(5));
    assert!(!seen.contains("tty-open"), "exec: {seen:?}");
    ok(&podbag(&sb, &["rm", "-f", "probe"]));
}

/// Wait until a container started in the background reaches "running".
fn wait_until_running(sb: &Sandbox, name: &str) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while podbag(sb, &["inspect", name]).status.code() != Some(0) {
        assert!(Instant::now() < deadline, "container {name} never appeared");
        std::thread::sleep(Duration::from_millis(50));
    }
    wait_for_status(sb, name, "running");
}

fn timed_stop(sb: &Sandbox, name: &str) -> Duration {
    let begin = Instant::now();
    let out = podbag(sb, &["stop", "-t", "2", name]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    begin.elapsed()
}

// The shim wrote stdin into the terminal with a blocking write. A container that does not
// read its input then froze the shim: no output, no stop, no kill.
#[test]
fn stdin_flood_does_not_block_stop() {
    use std::io::Write;
    use std::process::Stdio;
    let sb = Sandbox::new();
    let mut cli = sb
        .podbag()
        .args([
            "run",
            "--rm",
            "-i",
            "-t",
            "--name",
            "flood",
            "--rootfs",
            &rootfs(),
            "sleep",
            "30",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = cli.stdin.take().unwrap();
    std::thread::spawn(move || {
        let line = [b'x'; 1023]
            .iter()
            .chain(b"\n")
            .copied()
            .collect::<Vec<u8>>();
        for _ in 0..1024 {
            if stdin.write_all(&line).is_err() {
                break;
            }
        }
    });
    wait_until_running(&sb, "flood");
    std::thread::sleep(Duration::from_millis(500));
    let took = timed_stop(&sb, "flood");
    assert!(took < Duration::from_secs(6), "stop took {took:?}");
    wait_with_timeout(&mut cli, Duration::from_secs(10));
}

// A caller that stops reading output (a stalled pipe, or Ctrl+S) must not stop the shim
// from serving stop and kill.
#[test]
fn slow_reader_does_not_block_stop() {
    use std::process::Stdio;
    let sb = Sandbox::new();
    let mut cli = sb
        .podbag()
        .args(["run", "--name", "slow", "--rootfs", &rootfs(), "sh", "-c"])
        .arg("while :; do echo 0123456789012345678901234567890123456789; done")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    wait_until_running(&sb, "slow");
    std::thread::sleep(Duration::from_secs(1));
    let took = timed_stop(&sb, "slow");
    assert!(took < Duration::from_secs(6), "stop took {took:?}");
    let _ = cli.kill();
    drop(cli.stdout.take());
    let _ = cli.wait();
    wait_for_status(&sb, "slow", "exited");
    ok(&podbag(&sb, &["rm", "slow"]));
}

/// A free-looking local port for this test process.
fn port(offset: u16) -> String {
    (41000 + (std::process::id() % 2000) as u16 + offset).to_string()
}

#[test]
fn create_then_start_runs_the_container() {
    let sb = Sandbox::new();
    let rootfs = rootfs();
    let id = ok(&podbag(
        &sb,
        &[
            "create", "--name", "c", "--rootfs", &rootfs, "sh", "-c", "echo hi",
        ],
    ));
    assert_eq!(id.len(), 64, "{id}");
    let ps = ok(&podbag(&sb, &["ps", "-a"]));
    assert!(
        ps.lines()
            .any(|l| l.contains("Created") && l.ends_with(" c")),
        "{ps}"
    );
    assert!(
        !ok(&podbag(&sb, &["ps"])).contains(" c\n"),
        "created is not running"
    );
    let out = podbag(&sb, &["start", "-a", "c"]);
    assert_eq!(ok(&out), "hi");
    let info = wait_for_status(&sb, "c", "exited");
    assert_eq!(info["state"]["exit_code"], 0);
}

#[test]
fn run_and_create_apply_env_files_before_explicit_env() -> Result<(), Box<dyn std::error::Error>> {
    let sb = Sandbox::new();
    let first_path = sb.tmp.path().join("first config.env");
    let second_path = sb.tmp.path().join("second config.env");
    std::fs::write(
        &first_path,
        "# test settings\r\n\r\nMODE=dev\r\nVALUE= say hello=world \r\nEMPTY=\r\nORDER=first\r\n",
    )?;
    std::fs::write(&second_path, "MODE=staging\nORDER=second\n")?;
    let last_file = format!("--env-file={}", second_path.display());
    let rootfs = rootfs();
    let script = r#"printf '<%s>\n' "$MODE" "$VALUE" "${EMPTY-unset}" "$ORDER""#;
    let expected = "<test>\n< say hello=world >\n<>\n<second>";

    let mut options = vec![
        "--network",
        "none",
        "--rootfs",
        &rootfs,
        "-e",
        "MODE=test",
        "--env-file",
        first_path.to_str().ok_or("non-UTF-8 test path")?,
        &last_file,
        "sh",
        "-c",
        script,
    ];
    let mut run = vec!["run", "--rm"];
    run.extend_from_slice(&options);
    assert_eq!(ok(&podbag(&sb, &run)), expected);
    options.insert(0, "create");
    let id = ok(&podbag(&sb, &options));
    assert_eq!(ok(&podbag(&sb, &["start", "-a", &id])), expected);
    Ok(())
}

#[test]
fn an_exited_container_starts_again() {
    let sb = Sandbox::new();
    let id = start(
        &sb,
        // /mnt exists in the shared rootfs: a new mount point would be made in it.
        &["--name", "r", "-v", "runs:/mnt"],
        &["sh", "-c", "echo run >> /mnt/runs; cat /mnt/runs | wc -l"],
    );
    wait_for_status(&sb, &id, "exited");
    let out = podbag(&sb, &["start", "-a", "r"]);
    assert_eq!(ok(&out), "2");
    let logs = ok(&podbag(&sb, &["logs", "r"]));
    assert_eq!(logs, "1\n2", "both runs are in the log");
    assert_eq!(inspect(&sb, "r")["id"], id.as_str());
}

#[test]
fn restart_stops_and_starts() {
    let sb = Sandbox::new();
    start(&sb, &["--name", "s"], &["sleep", "60"]);
    let first = inspect(&sb, "s")["state"]["started"].as_u64().unwrap();
    std::thread::sleep(Duration::from_millis(1100));
    ok(&podbag(&sb, &["restart", "-t", "1", "s"]));
    let info = inspect(&sb, "s");
    assert_eq!(info["state"]["status"], "running", "{info}");
    assert!(info["state"]["started"].as_u64().unwrap() > first, "{info}");
    ok(&podbag(&sb, &["rm", "-f", "s"]));
}

#[test]
fn a_failed_start_keeps_the_created_container() {
    let sb = Sandbox::new();
    let rootfs = rootfs();
    let publish = format!("127.0.0.1:{}:80", port(0));
    for name in ["p1", "p2"] {
        ok(&podbag(
            &sb,
            &[
                "create", "--name", name, "-p", &publish, "--rootfs", &rootfs, "sleep", "30",
            ],
        ));
    }
    ok(&podbag(&sb, &["start", "p1"]));
    let second = podbag(&sb, &["start", "p2"]);
    assert_ne!(second.status.code(), Some(0), "the port is taken");
    let ps = ok(&podbag(&sb, &["ps", "-a"]));
    assert!(
        ps.lines()
            .any(|l| l.contains("Created") && l.ends_with(" p2")),
        "{ps}"
    );
    // `run` still leaves nothing behind when its start fails.
    let before = ps.lines().count();
    let run = podbag(
        &sb,
        &[
            "run", "-d", "-p", &publish, "--rootfs", &rootfs, "sleep", "30",
        ],
    );
    assert_ne!(run.status.code(), Some(0));
    assert_eq!(ok(&podbag(&sb, &["ps", "-a"])).lines().count(), before);
    ok(&podbag(&sb, &["rm", "-f", "p1", "p2"]));
}

#[test]
fn start_waits_for_the_last_shim_to_finish() {
    let sb = Sandbox::new();
    let run = |args: &[&str]| {
        let out = sb.podbag().args(args).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{args:?}: {}", stderr(&out));
        stdout(&out)
    };
    let id = run(&[
        "run",
        "-d",
        "--name",
        "ss",
        "--rootfs",
        &rootfs(),
        "sleep",
        "300",
    ]);
    run(&["stop", "-t", "1", "ss"]);
    // The last run's shim answers `stop` before it lets go of its lock (as root, cgroup
    // cleanup can take a second). A flock plays that shim here.
    let lock = sb.data().join("containers").join(&id).join("shim.lock");
    let marker = sb.tmp.path().join("locked");
    let script = format!("touch {}; sleep 0.8", marker.display());
    let mut holder = if root_mode() {
        let mut c = std::process::Command::new("sudo");
        c.args(["-n", "flock"]);
        c
    } else {
        std::process::Command::new("flock")
    }
    .arg(&lock)
    .args(["-c", &script])
    .spawn()
    .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !marker.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(marker.exists(), "flock did not take the lock");
    let out = sb.podbag().args(["start", "ss"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let _ = holder.wait();
    let ps = run(&["ps"]);
    assert!(
        ps.lines()
            .any(|l| l.split_whitespace().last() == Some("ss")),
        "{ps}"
    );
    // A container that really runs is refused at once, without waiting.
    let begun = std::time::Instant::now();
    let out = sb.podbag().args(["start", "ss"]).output().unwrap();
    assert_ne!(out.status.code(), Some(0));
    assert!(stderr(&out).contains("already running"), "{}", stderr(&out));
    assert!(begun.elapsed() < std::time::Duration::from_secs(3));
    run(&["rm", "-f", "ss"]);
}

#[test]
fn rm_f_of_a_container_that_removes_itself_succeeds() {
    // `--rm` removes the container when it ends; `rm -f` ends it and removes it too. Two
    // removers must not make `rm -f` fail.
    let sb = Sandbox::new();
    for round in 0..20 {
        let out = sb
            .podbag()
            .args(["run", "-d", "--rm", "--rootfs", &rootfs(), "sleep", "300"])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let id = stdout(&out);
        let out = sb.podbag().args(["rm", "-f", &id]).output().unwrap();
        assert_eq!(
            out.status.code(),
            Some(0),
            "round {round}: {}",
            stderr(&out)
        );
    }
}

#[test]
fn rm_f_ends_every_container_before_it_removes_the_first() {
    let _turn = network_turn();
    // With many containers on one command line, all of them end at about the same
    // moment; one after another, each would wait for the removal of those before it.
    let sb = Sandbox::new();
    // On a network: what follows a container's end there (its address, the others'
    // name lists) is the slow part.
    ok(&podbag(&sb, &["network", "create", "many"]));
    let count = 100;
    let names: Vec<String> = (0..count).map(|i| format!("many{i}")).collect();
    let mut pids = Vec::new();
    for name in &names {
        start(
            &sb,
            &["--network", "many", "--name", name],
            &["sleep", "300"],
        );
        pids.push(inspect(&sb, name)["state"]["pid"].as_u64().unwrap());
    }
    let mut rm = sb
        .podbag()
        .args(["rm", "-f"])
        .args(&names)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    // When does each container's process go away, and when is half of the containers
    // removed? One after another, the other half would still run at that moment. (Ended
    // all at once, the kernel needs some tens of milliseconds to take them all down.)
    let records = sb.data().join("containers");
    let left = || std::fs::read_dir(&records).map_or(0, |d| d.count());
    let mut gone: Vec<Option<Instant>> = vec![None; pids.len()];
    let mut half_removed = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while gone.iter().any(Option::is_none) || half_removed.is_none() {
        assert!(Instant::now() < deadline, "containers were left");
        for (seen, pid) in gone.iter_mut().zip(&pids) {
            if seen.is_none() && !std::path::Path::new(&format!("/proc/{pid}")).exists() {
                *seen = Some(Instant::now());
            }
        }
        if half_removed.is_none() && left() <= count / 2 {
            half_removed = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_micros(500));
    }
    assert_eq!(rm.wait().unwrap().code(), Some(0));
    let first = gone.iter().flatten().min().unwrap();
    let last = gone.iter().flatten().max().unwrap();
    eprintln!(
        "the last of {count} containers ended {:?} after the first",
        last.duration_since(*first)
    );
    assert!(
        *last <= half_removed.unwrap(),
        "containers still ran when half of them were removed"
    );
    assert!(stdout(&podbag(&sb, &["ps", "-aq"])).is_empty());
    ok(&podbag(&sb, &["network", "rm", "many"]));
}

#[test]
fn rm_f_of_many_reports_each_and_removes_the_rest() {
    let sb = Sandbox::new();
    let running = start(
        &sb,
        &["--network", "none", "--name", "up"],
        &["sleep", "300"],
    );
    let stopped = start(&sb, &["--network", "none", "--name", "down"], &["true"]);
    wait_for_status(&sb, "down", "exited");
    // A running one, one that has ended, a name nobody has, and one name twice.
    let out = podbag(&sb, &["rm", "-f", "up", "nope", "down", "up"]);
    assert_eq!(out.status.code(), Some(125), "{}", stderr(&out));
    assert_eq!(
        stdout(&out),
        format!("{}\n{}", running.trim(), stopped.trim())
    );
    let err = stderr(&out);
    assert!(err.contains("cannot find container nope"), "{err}");
    assert!(err.contains("cannot find container up"), "{err}");
    assert!(stdout(&podbag(&sb, &["ps", "-aq"])).is_empty());
}

#[test]
fn rm_f_of_many_takes_a_container_that_removes_itself() {
    // All named containers are ended first; one with `--rm` is then gone before its
    // turn comes. That is what was asked for, not an error.
    let sb = Sandbox::new();
    for round in 0..5 {
        let own = start(
            &sb,
            &["--network", "none", "--rm", "--name", "self"],
            &["sleep", "300"],
        );
        let other = start(
            &sb,
            &["--network", "none", "--name", "other"],
            &["sleep", "300"],
        );
        let out = podbag(&sb, &["rm", "-f", "other", "self"]);
        assert_eq!(
            out.status.code(),
            Some(0),
            "round {round}: {}",
            stderr(&out)
        );
        assert_eq!(stdout(&out), format!("{}\n{}", other.trim(), own.trim()));
        assert!(stdout(&podbag(&sb, &["ps", "-aq"])).is_empty());
    }
}

#[test]
fn rm_fv_of_many_reports_volumes_it_could_not_remove() {
    let sb = Sandbox::new();
    for name in ["a", "b"] {
        start(
            &sb,
            &["--network", "none", "--name", name, "-v", "/mnt"],
            &["sleep", "300"],
        );
    }
    // The volumes cannot be removed: their lock is not a file any more.
    let lock = sb.data().join("volumes").join(".lock");
    let script = format!("rm -f '{0}' && mkdir '{0}'", lock.display());
    let broke = if root_mode() {
        std::process::Command::new("sudo")
            .args(["-n", "sh", "-c", &script])
            .status()
    } else {
        std::process::Command::new("sh")
            .args(["-c", &script])
            .status()
    };
    assert!(broke.unwrap().success());
    let out = podbag(&sb, &["rm", "-f", "-v", "a", "b"]);
    // The containers are gone; that their volumes stayed is said, for each.
    assert_ne!(out.status.code(), Some(0), "the failure was not reported");
    let err = stderr(&out);
    assert_eq!(err.matches(".lock").count(), 2, "{err}");
    assert!(stdout(&podbag(&sb, &["ps", "-aq"])).is_empty());
}

/// Wait up to `secs` for `f` to give a value.
fn wait_until<T>(secs: u64, what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(v) = f() {
            return v;
        }
        assert!(
            Instant::now() < deadline,
            "{what} did not happen in {secs} s"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn restarts(info: &serde_json::Value) -> u64 {
    info["restart_count"].as_u64().unwrap_or(0)
}

#[test]
fn a_container_that_fails_is_started_again() {
    let sb = Sandbox::new();
    // Fails twice, then succeeds: a count in a volume survives the restarts. (On /mnt,
    // which the shared root filesystem has: a new mount point would be made in it.)
    let c = start(
        &sb,
        &["--restart", "on-failure", "-v", "count:/mnt"],
        &[
            "sh",
            "-c",
            "n=$(( $(cat /mnt/n 2>/dev/null || echo 0) + 1 )); echo $n > /mnt/n; [ $n -ge 3 ]",
        ],
    );
    let info = wait_until(20, "a successful run", || {
        let i = inspect(&sb, &c);
        (i["state"]["status"] == "exited" && i["state"]["exit_code"] == 0).then_some(i)
    });
    assert_eq!(restarts(&info), 2, "{info}");
    ok(&podbag(&sb, &["rm", &c]));
}

#[test]
fn on_failure_gives_up_after_its_limit() {
    let sb = Sandbox::new();
    let c = start(&sb, &["--restart", "on-failure:2"], &["false"]);
    wait_until(20, "two restarts", || {
        let i = inspect(&sb, &c);
        (restarts(&i) == 2 && i["state"]["status"] == "exited").then_some(())
    });
    // A third would come 400 ms after the last end.
    std::thread::sleep(Duration::from_millis(1500));
    let info = inspect(&sb, &c);
    assert_eq!(restarts(&info), 2, "{info}");
    assert_eq!(info["state"]["status"], "exited", "{info}");
    assert_eq!(info["state"]["exit_code"], 1, "{info}");
    ok(&podbag(&sb, &["rm", &c]));
}

#[test]
fn always_starts_a_clean_exit_again() {
    let sb = Sandbox::new();
    let c = start(&sb, &["--restart", "always"], &["true"]);
    wait_until(20, "two restarts", || {
        (restarts(&inspect(&sb, &c)) >= 2).then_some(())
    });
    ok(&podbag(&sb, &["rm", "-f", &c]));
    std::thread::sleep(Duration::from_millis(1500));
    assert!(ok(&podbag(&sb, &["ps", "-aq"])).is_empty());
}

#[test]
fn a_stopped_container_stays_stopped() {
    let sb = Sandbox::new();
    let c = start(&sb, &["--restart", "always"], &["sleep", "300"]);
    wait_for_status(&sb, &c, "running");
    ok(&podbag(&sb, &["stop", "-t", "1", &c]));
    std::thread::sleep(Duration::from_millis(1500));
    let info = inspect(&sb, &c);
    assert_eq!(info["state"]["status"], "exited", "{info}");
    assert_eq!(restarts(&info), 0, "{info}");
    // Started again by the user, then killed: it stays stopped too.
    ok(&podbag(&sb, &["start", &c]));
    wait_for_status(&sb, &c, "running");
    ok(&podbag(&sb, &["kill", &c]));
    wait_for_status(&sb, &c, "exited");
    std::thread::sleep(Duration::from_millis(1500));
    let info = inspect(&sb, &c);
    assert_eq!(info["state"]["status"], "exited", "{info}");
    assert_eq!(restarts(&info), 0, "{info}");
    ok(&podbag(&sb, &["rm", &c]));
}

#[test]
fn stop_during_the_delay_ends_the_restarts() {
    let sb = Sandbox::new();
    let c = start(&sb, &["--restart", "always"], &["sh", "-c", "exit 3"]);
    // The delay is 800 ms by now.
    wait_until(20, "three restarts", || {
        (restarts(&inspect(&sb, &c)) >= 3).then_some(())
    });
    ok(&podbag(&sb, &["stop", &c]));
    // A start that was under way when the stop came ends by itself.
    std::thread::sleep(Duration::from_millis(500));
    let before = restarts(&inspect(&sb, &c));
    std::thread::sleep(Duration::from_millis(2500));
    let info = inspect(&sb, &c);
    assert_eq!(restarts(&info), before, "{info}");
    assert_eq!(info["state"]["status"], "exited", "{info}");
    ok(&podbag(&sb, &["rm", &c]));
}

/// Processes of this machine whose command line has every one of `words`.
fn processes_with(words: &[&str]) -> Vec<String> {
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        let line = String::from_utf8_lossy(&cmdline).replace('\0', " ");
        if words.iter().all(|w| line.contains(w)) {
            found.push(line);
        }
    }
    found
}

#[test]
fn rm_during_the_delay_removes_it_for_good() {
    let sb = Sandbox::new();
    let c = start(&sb, &["--restart", "always"], &["sh", "-c", "exit 3"]);
    wait_until(20, "three restarts", || {
        (restarts(&inspect(&sb, &c)) >= 3).then_some(())
    });
    // It may be starting at this moment: -f.
    ok(&podbag(&sb, &["rm", "-f", &c]));
    std::thread::sleep(Duration::from_millis(2500));
    assert!(ok(&podbag(&sb, &["ps", "-aq"])).is_empty());
    let left = processes_with(&["__restart", &c]);
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_failing_container_is_not_started_in_a_busy_loop() {
    let sb = Sandbox::new();
    let c = start(&sb, &["--restart", "always"], &["false"]);
    std::thread::sleep(Duration::from_secs(3));
    // 100, 200, 400, 800, 1600 ms between them: about four in three seconds.
    let n = restarts(&inspect(&sb, &c));
    assert!((2..=6).contains(&n), "{n} restarts in 3 s");
    ok(&podbag(&sb, &["rm", "-f", &c]));
}

#[test]
fn restart_and_rm_do_not_go_together() {
    let sb = Sandbox::new();
    let rootfs = rootfs();
    let both = podbag(
        &sb,
        &[
            "run",
            "--rm",
            "--restart",
            "always",
            "--rootfs",
            &rootfs,
            "true",
        ],
    );
    assert_eq!(both.status.code(), Some(125), "{}", stderr(&both));
    assert!(stderr(&both).contains("--rm"), "{}", stderr(&both));
    let odd = podbag(
        &sb,
        &[
            "run",
            "-d",
            "--restart",
            "sometimes",
            "--rootfs",
            &rootfs,
            "true",
        ],
    );
    assert_eq!(odd.status.code(), Some(125), "{}", stderr(&odd));
    assert!(stderr(&odd).contains("restart"), "{}", stderr(&odd));
    assert!(ok(&podbag(&sb, &["ps", "-aq"])).is_empty());
}

fn health(info: &serde_json::Value) -> String {
    info["health"]["status"].as_str().unwrap_or("").to_string()
}

#[test]
fn a_healthy_container_says_so() {
    let sb = Sandbox::new();
    let c = start(
        &sb,
        &["--health-cmd", "true", "--health-interval", "1s"],
        &["sleep", "300"],
    );
    // Starting until its first check.
    assert_eq!(health(&inspect(&sb, &c)), "starting");
    wait_until(15, "healthy", || {
        (health(&inspect(&sb, &c)) == "healthy").then_some(())
    });
    let ps = ok(&podbag(&sb, &["ps"]));
    assert!(ps.contains("(healthy)"), "{ps}");
    ok(&podbag(&sb, &["rm", "-f", &c]));
}

#[test]
fn an_unhealthy_container_says_so_after_its_retries() {
    let sb = Sandbox::new();
    let c = start(
        &sb,
        &[
            "--health-cmd",
            "exit 1",
            "--health-interval",
            "1s",
            "--health-retries",
            "2",
        ],
        &["sleep", "300"],
    );
    let info = wait_until(20, "unhealthy", || {
        let i = inspect(&sb, &c);
        (health(&i) == "unhealthy").then_some(i)
    });
    assert_eq!(info["health"]["failing_streak"], 2, "{info}");
    let ps = ok(&podbag(&sb, &["ps"]));
    assert!(ps.contains("(unhealthy)"), "{ps}");
    ok(&podbag(&sb, &["rm", "-f", &c]));
}

#[test]
fn a_start_period_forgives_early_failures() {
    let sb = Sandbox::new();
    // Fails for its first two seconds; with one retry it would be unhealthy at once.
    // (The file goes to a tmpfs: the shared root filesystem must not keep it.)
    let c = start(
        &sb,
        &[
            "--tmpfs",
            "/mnt",
            "--health-cmd",
            "test -e /mnt/ready",
            "--health-interval",
            "500ms",
            "--health-retries",
            "1",
            "--health-start-period",
            "6s",
            "--health-start-interval",
            "500ms",
        ],
        &["sh", "-c", "sleep 2; touch /mnt/ready; sleep 300"],
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let info = loop {
        let i = inspect(&sb, &c);
        assert_ne!(health(&i), "unhealthy", "{i}");
        if health(&i) == "healthy" {
            break i;
        }
        assert!(Instant::now() < deadline, "never healthy: {i}");
        std::thread::sleep(Duration::from_millis(100));
    };
    let log = info["health"]["log"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(log.iter().any(|p| p["exit_code"] != 0), "{info}");
    ok(&podbag(&sb, &["rm", "-f", &c]));
}

#[test]
fn a_probe_that_hangs_is_ended_at_its_timeout() {
    let sb = Sandbox::new();
    let c = start(
        &sb,
        &[
            "--health-cmd",
            "sleep 60",
            "--health-interval",
            "1s",
            "--health-timeout",
            "1s",
        ],
        &["sleep", "300"],
    );
    let info = wait_until(20, "two probes that ran too long", || {
        let i = inspect(&sb, &c);
        (i["health"]["log"].as_array().map_or(0, Vec::len) >= 2).then_some(i)
    });
    let probe = &info["health"]["log"][0];
    assert_eq!(probe["exit_code"], -1, "{info}");
    assert!(
        probe["output"].as_str().unwrap_or("").contains("timeout"),
        "{info}"
    );
    // The checks that ran too long do not stay: one at a time at most.
    let left = ok(&podbag(
        &sb,
        &["exec", &c, "sh", "-c", "pgrep -f '^sleep 60$' | wc -l"],
    ));
    assert!(left.trim().parse::<u32>().unwrap() <= 1, "{left}");
    ok(&podbag(&sb, &["rm", "-f", &c]));
}

#[test]
fn no_probe_outlives_its_container() {
    let sb = Sandbox::new();
    let c = start(
        &sb,
        &[
            "--health-cmd",
            "sleep 30",
            "--health-interval",
            "1s",
            "--health-timeout",
            "20s",
        ],
        &["sleep", "300"],
    );
    wait_until(15, "a probe", || {
        (!processes_with(&["__health", &c]).is_empty()).then_some(())
    });
    ok(&podbag(&sb, &["rm", "-f", &c]));
    std::thread::sleep(Duration::from_millis(1500));
    let left: Vec<String> = processes_with(&["__health", &c])
        .into_iter()
        .chain(processes_with(&["__exec", &c]))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn rm_f_waits_for_a_start_in_progress() {
    let sb = Sandbox::new();
    let c = start(&sb, &[], &["true"]);
    wait_for_status(&sb, &c, "exited");
    let full = inspect(&sb, &c)["id"].as_str().unwrap().to_string();
    // A start under way holds the lock: the record must stay until it lets go.
    let mut holder = hold_shim_lock(&sb, &full, "1.5");
    let began = Instant::now();
    let rm = podbag(&sb, &["rm", "-f", &c]);
    assert_eq!(rm.status.code(), Some(0), "{}", stderr(&rm));
    assert!(
        began.elapsed() >= Duration::from_millis(1000),
        "removed while a start held the lock ({:?})",
        began.elapsed()
    );
    let _ = holder.wait();
    assert!(ok(&podbag(&sb, &["ps", "-aq"])).is_empty());
}

#[test]
fn a_restart_that_meets_a_stop_does_not_start() {
    let sb = Sandbox::new();
    let c = start(&sb, &["--restart", "always"], &["sleep", "300"]);
    wait_for_status(&sb, &c, "running");
    ok(&podbag(&sb, &["stop", "-t", "0", &c]));
    wait_for_status(&sb, &c, "exited");
    // A restarter that decided to start it (no mark then) waits for the lock...
    let full = inspect(&sb, &c)["id"].as_str().unwrap().to_string();
    let mark = sb.data().join("containers").join(&full).join("stopped");
    if root_mode() {
        let _ = std::process::Command::new("sudo")
            .args(["-n", "rm", "-f"])
            .arg(&mark)
            .status();
    } else {
        let _ = std::fs::remove_file(&mark);
    }
    let mut holder = hold_shim_lock(&sb, &full, "1");
    let mut restarter = sb.podbag().args(["__restart", &full]).spawn().unwrap();
    std::thread::sleep(Duration::from_millis(400));
    // ...while the user stops it.
    mark_stopped(&sb, &full);
    let _ = holder.wait();
    let _ = restarter.wait();
    std::thread::sleep(Duration::from_millis(500));
    let info = inspect(&sb, &c);
    assert_eq!(info["state"]["status"], "exited", "{info}");
    ok(&podbag(&sb, &["rm", "-f", &c]));
}

#[test]
fn a_start_does_not_meet_the_last_runs_scope() {
    // Without the keeper, rootless, each run of a container gets a systemd scope; the last
    // run's scope can still be there for a moment when the next run starts.
    if root_mode() || std::env::var("PODBAG_TEST_KEEPER").as_deref() != Ok("0") {
        return;
    }
    let sb = Sandbox::new();
    let c = start(&sb, &["--memory", "64m"], &["true"]);
    wait_for_status(&sb, &c, "exited");
    let full = inspect(&sb, &c)["id"].as_str().unwrap().to_string();
    // A unit with the name a scope of the last run would have.
    let mut squatter = std::process::Command::new("systemd-run")
        .args(["--user", "--scope", "--quiet", "--collect"])
        .arg(format!("--unit=podbag-{full}"))
        .args(["sleep", "5"])
        .spawn()
        .unwrap();
    std::thread::sleep(Duration::from_millis(500));
    ok(&podbag(&sb, &["start", &c]));
    let _ = squatter.kill();
    let _ = squatter.wait();
    ok(&podbag(&sb, &["rm", "-f", &c]));
}
