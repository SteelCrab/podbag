//! podbag on Windows: every command runs in podbag's WSL2 distribution (see `crate::wsl`),
//! which podbag.exe sets up the first time it is needed and updates when its own version
//! changes. Experimental: built and unit-tested, not yet tried on a Windows machine.

use crate::wsl::{self, DISTRO, ENGINE};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, SystemTime};

pub const IDLE_MONITOR: &str = "__wsl-idle-monitor";
const NO_WINDOW: u32 = 0x0800_0000;

/// The Linux engine for the distribution (`--features embed-linux`, PODBAG_LINUX_BIN).
#[cfg(feature = "embed-linux")]
static LINUX: &[u8] = include_bytes!(env!("PODBAG_LINUX_BIN"));
#[cfg(not(feature = "embed-linux"))]
static LINUX: &[u8] = &[];

const VERSION: &str = env!("CARGO_PKG_VERSION");

const NO_ENGINE: &str = "this podbag.exe carries no Linux engine for WSL: download a \
                         release build, or build with `--features embed-linux` and \
                         PODBAG_LINUX_BIN set to a static Linux podbag";

/// Run a podbag command in the distribution; its exit code.
/// `env` is more environment for it (a login for its registry): it reaches the engine
/// through WSLENV, in memory, never on the distribution's disk.
pub fn forward(argv: &[String], env: &[(String, String)]) -> i32 {
    let _activity = match Activity::start() {
        Ok(activity) => activity,
        Err(e) => {
            eprintln!("podbag: {e}");
            return 125;
        }
    };
    let mut cmd = wsl();
    share_env(&mut cmd, true, env);
    cmd.args(["-d", DISTRO]);
    // The engine starts where the command was given, so relative paths mean the same.
    if let Ok(dir) = std::env::current_dir() {
        if wsl::wsl_path(&dir.to_string_lossy()).is_ok_and(|p| p.starts_with("/mnt/")) {
            cmd.arg("--cd").arg(&dir);
        }
    }
    cmd.args(["--exec", ENGINE]).args(argv);
    exit_code(cmd.status())
}

fn share_env(cmd: &mut Command, active: bool, env: &[(String, String)]) {
    let inherited = std::env::var("WSLENV").unwrap_or_default();
    let mut shared: Vec<_> = inherited.split(':').filter(|s| !s.is_empty()).collect();
    for (key, value) in std::iter::once((wsl::COMMAND_ENV, if active { "1" } else { "0" })).chain(
        env.iter()
            .map(|(key, value)| (key.as_str(), value.as_str())),
    ) {
        cmd.env(key, value);
        if !shared.iter().any(|s| s.split('/').next() == Some(key)) {
            shared.push(key);
        }
    }
    cmd.env("WSLENV", shared.join(":"));
}

fn exit_code(status: io::Result<std::process::ExitStatus>) -> i32 {
    match status {
        Ok(s) => s.code().unwrap_or(125),
        Err(e) => {
            eprintln!("podbag: cannot run wsl.exe: {e}");
            125
        }
    }
}

/// Background dashboard connections may enter a running distribution. Hold the host
/// lock until the guest has opened its socket so the launch cannot race idle shutdown.
pub fn forward_observer() -> i32 {
    let connect = || -> Result<_, String> {
        let lifecycle = state_lock("lifecycle.lock")?;
        // Wait for the lifecycle decision before deciding whether WSL is offline.
        lifecycle.lock_shared().map_err(|e| e.to_string())?;
        if !running()? || !current_engine() {
            return Err("Podbag is offline".into());
        }
        let mut cmd = wsl();
        share_env(&mut cmd, false, &[]);
        let mut child = cmd
            .args([
                "-d",
                DISTRO,
                "--exec",
                ENGINE,
                "system",
                "dial-stdio",
                "--observe",
            ])
            .creation_flags(NO_WINDOW)
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let connected = child
            .stderr
            .take()
            .is_some_and(|stderr| ready(stderr, Duration::from_secs(12)));
        if !connected {
            let _ = child.kill();
            let _ = child.wait();
            return Err("cannot connect to the Podbag engine".into());
        }
        Ok(child)
    };
    match connect() {
        Ok(mut child) => exit_code(child.wait()),
        Err(e) => {
            eprintln!("podbag: {e}");
            1
        }
    }
}

fn state_lock(name: &str) -> Result<File, String> {
    crate::idle::lock_file(&home().join(name)).map_err(|e| format!("cannot open {name}: {e}"))
}

fn lifecycle() -> Result<File, String> {
    let file = state_lock("lifecycle.lock")?;
    file.lock().map_err(|e| e.to_string())?;
    Ok(file)
}

fn idle_state() -> PathBuf {
    home().join("idle-state")
}

/// Host CLI commands are allowed to run concurrently. The monitor can only stop the
/// distribution with the exclusive lock. Record both entry and a normal exit so a
/// client that terminates its transport still renews the idle deadline.
struct Activity(File);

impl Activity {
    fn start() -> Result<Self, String> {
        let activity = state_lock("activity.lock")?;
        activity.lock_shared().map_err(|e| e.to_string())?;
        let _lifecycle = lifecycle()?;
        ensure()?;
        let _ = activity.set_modified(SystemTime::now());
        let timeout = crate::idle::vm_timeout();
        // Even with sleep disabled, a Windows client must keep detached workloads alive.
        if let Err(e) = std::fs::write(idle_state(), timeout.as_secs().to_string())
            .map_err(|e| e.to_string())
            .and_then(|()| start_monitor())
        {
            eprintln!("podbag: cannot start the WSL sleep monitor: {e}");
        }
        Ok(Activity(activity))
    }
}

impl Drop for Activity {
    fn drop(&mut self) {
        let _ = self.0.set_modified(SystemTime::now());
    }
}

fn start_monitor() -> Result<(), String> {
    let lock = state_lock("monitor.lock")?;
    if lock.try_lock().is_err() {
        return Ok(());
    }
    let exe = monitor_program().map_err(|e| e.to_string())?;
    drop(lock);
    spawn_monitor(&exe).map_err(|e| e.to_string())
}

/// The monitor must not inherit any handles. Redirecting its standard streams alone
/// can leave a calling program's stdout or stderr pipe open for the monitor's lifetime.
fn spawn_monitor(exe: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
    };

    let application: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let mut command = vec![u16::from(b'"')];
    command.extend(exe.as_os_str().encode_wide());
    command.extend(format!("\" {IDLE_MONITOR}\0").encode_utf16());
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..STARTUPINFOW::default()
    };
    let mut process = PROCESS_INFORMATION::default();
    // SAFETY: both strings are terminated, and CreateProcessW writes to the command
    // buffer and process information. Inheritance is disabled, with no console window.
    let created = unsafe {
        CreateProcessW(
            application.as_ptr(),
            command.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &startup,
            &mut process,
        )
    };
    if created == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateProcessW succeeded and returned two handles owned by us.
    unsafe {
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
    }
    Ok(())
}

/// A monitor can live for the lifetime of a workload. Its own copy lets the CLI and MSI
/// replace their installed executable while the monitor is running.
fn monitor_program() -> io::Result<PathBuf> {
    let directory = home();
    let path = directory.join("idle-monitor.exe");
    let mut source = File::open(std::env::current_exe()?)?;
    let metadata = source.metadata()?;
    let modified = metadata.modified()?;
    if !path
        .metadata()
        .is_ok_and(|copy| copy.len() == metadata.len() && copy.modified().ok() == Some(modified))
    {
        let mut staged = tempfile::NamedTempFile::new_in(&directory)?;
        io::copy(&mut source, staged.as_file_mut())?;
        staged.as_file().set_modified(modified)?;
        staged.persist(&path)?;
    }
    Ok(path)
}

pub fn idle_monitor() -> Result<(), String> {
    let monitor = state_lock("monitor.lock")?;
    if monitor.try_lock().is_err() {
        return Ok(());
    }
    let activity = state_lock("activity.lock")?;
    let mut last_active = None;
    let mut guest = {
        let _lifecycle = lifecycle()?;
        if idle_timeout().is_none() {
            drop(monitor);
            return Ok(());
        }
        match Keepalive::start() {
            Ok(guest) => guest,
            Err(error) => {
                drop(monitor);
                return Err(error);
            }
        }
    };
    loop {
        std::thread::sleep(Duration::from_secs(1));
        match activity.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                last_active = Some(std::time::Instant::now());
                continue;
            }
            Err(e) => return Err(e.to_string()),
        }
        let _lifecycle = lifecycle()?;
        let Some(timeout) = idle_timeout() else {
            drop(monitor);
            return Ok(());
        };
        if guest.0.try_wait().map_err(|e| e.to_string())?.is_some() {
            // A direct WSL stop or crash must not be able to wake itself again.
            if !running()? {
                let _ = std::fs::remove_file(idle_state());
                drop(monitor);
                return Ok(());
            }
            guest = Keepalive::start()?;
        }
        let elapsed = activity
            .metadata()
            .and_then(|m| m.modified())
            .map_err(|e| e.to_string())?;
        let idle_for = elapsed
            .elapsed()
            .unwrap_or_default()
            .min(last_active.map_or(Duration::MAX, |last| last.elapsed()));
        let due = timeout > 0 && idle_for >= Duration::from_secs(timeout);
        if due && sleep().unwrap_or(false) {
            std::fs::write(idle_state(), "standby").map_err(|e| e.to_string())?;
            // Let the next active command start a monitor as soon as it gets its lock.
            drop(monitor);
            return Ok(());
        }
        activity.unlock().map_err(|e| e.to_string())?;
        drop(_lifecycle);
        if due {
            std::thread::sleep(Duration::from_secs(4));
        }
    }
}

fn idle_timeout() -> Option<u64> {
    std::fs::read_to_string(idle_state()).ok()?.parse().ok()
}

/// WSL may automatically terminate a distribution with no Windows client, even
/// when detached Linux processes still run. Keep a client until Podbag can sleep.
struct Keepalive(std::process::Child);

impl Keepalive {
    fn start() -> Result<Self, String> {
        let mut child = wsl()
            .args(["-d", DISTRO, "--exec", ENGINE, wsl::KEEPALIVE])
            .creation_flags(NO_WINDOW)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        if child
            .stdout
            .take()
            .is_some_and(|stdout| ready(stdout, Duration::from_secs(60)))
        {
            Ok(Self(child))
        } else {
            let _ = child.kill();
            let _ = child.wait();
            Err("cannot keep the Podbag WSL distribution running".into())
        }
    }
}

impl Drop for Keepalive {
    fn drop(&mut self) {
        drop(self.0.stdin.take());
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn sleep() -> Result<bool, String> {
    if !running()? {
        return Ok(true);
    }
    let mut probe = wsl()
        .args(["-d", DISTRO, "--exec", ENGINE, wsl::IDLE_PROBE])
        .creation_flags(NO_WINDOW)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let idle = probe
        .stdout
        .take()
        .is_some_and(|stdout| ready(stdout, Duration::from_secs(5)));
    let stopped = idle && run_quiet(&["--terminate", DISTRO]).is_ok();
    drop(probe.stdin.take());
    if !idle {
        let _ = probe.kill();
    }
    let _ = probe.wait();
    Ok(stopped)
}

fn ready(mut pipe: impl Read + Send + 'static, timeout: Duration) -> bool {
    let (send, receive) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut buffer = [0; 256];
        while let Ok(count) = pipe.read(&mut buffer) {
            if count == 0 || buffer[..count].contains(&wsl::OBSERVER_READY) {
                let _ = send.send(count > 0);
                break;
            }
        }
    });
    receive.recv_timeout(timeout).unwrap_or(false)
}

/// `podbag vm start|status [--json]|stop|restart|rm`. WSL's resources (CPUs, memory) are
/// global, in `.wslconfig`: podbag does not change them, so there is no `vm set` here.
pub fn vm_command(args: &[String]) -> i32 {
    let json = args.iter().skip(1).any(|a| a == "--json");
    let start = || {
        let _activity = Activity::start()?;
        run_quiet(&["-d", DISTRO, "--exec", ENGINE, "--version"])?;
        println!("running");
        Ok(())
    };
    const USAGE: &str = "usage: podbag vm start|status [--json]|stop|restart|rm";
    let done = match args.first().map(String::as_str) {
        Some("--help" | "-h" | "help") => {
            println!("{USAGE}");
            Ok(())
        }
        Some("start") => start(),
        Some("status") if json => status().map(|s| println!("{}", status_json(s))),
        Some("status") => status().map(|s| println!("{s}")),
        Some("stop") => stop(),
        // Containers in the distribution stop with it.
        Some("restart") => stop().and_then(|()| start()),
        Some("rm") => remove(),
        Some("set") => Err(
            "WSL's CPUs and memory are set for all its distributions in \
                            %UserProfile%\\.wslconfig; podbag does not change them"
                .into(),
        ),
        _ => {
            eprintln!("{USAGE}");
            return 2;
        }
    };
    match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("podbag: {e}");
            1
        }
    }
}

/// `podbag vm status --json` on Windows: the state only.
pub fn status_json(state: &str) -> serde_json::Value {
    serde_json::json!({
        "platform": "windows",
        "state": state,
        "resourcesEditable": false,
    })
}

pub fn status() -> Result<&'static str, String> {
    if !names(false)?.iter().any(|n| n == DISTRO) {
        return Ok("not set up");
    }
    Ok(if running()? {
        "running"
    } else if std::fs::read_to_string(idle_state()).ok().as_deref() == Some("standby") {
        "standby"
    } else {
        "stopped"
    })
}

fn running() -> Result<bool, String> {
    names(true).map(|names| names.iter().any(|name| name == DISTRO))
}

fn stop() -> Result<(), String> {
    let _lifecycle = lifecycle()?;
    if running()? {
        run_quiet(&["--terminate", DISTRO])?;
    }
    let _ = std::fs::remove_file(idle_state());
    Ok(())
}

fn remove() -> Result<(), String> {
    let _lifecycle = lifecycle()?;
    if names(false)?.iter().any(|n| n == DISTRO) {
        run_quiet(&["--unregister", DISTRO])?;
    }
    let home = home();
    let _ = std::fs::remove_file(idle_state());
    let _ = std::fs::remove_file(home.join("version"));
    let _ = std::fs::remove_dir_all(home.join("wsl"));
    println!("removed podbag's WSL distribution, with its images and containers");
    Ok(())
}

/// Set up the distribution, or bring its engine to this version.
fn ensure() -> Result<(), String> {
    let stamp = home().join("version");
    if !names(false)?.iter().any(|n| n == DISTRO) {
        return install(&stamp);
    }
    if !current_engine() {
        return update(&stamp);
    }
    Ok(())
}

fn current_engine() -> bool {
    std::fs::read_to_string(home().join("version"))
        .ok()
        .as_deref()
        == Some(VERSION)
}

fn install(stamp: &Path) -> Result<(), String> {
    if LINUX.is_empty() {
        return Err(NO_ENGINE.into());
    }
    let home = home();
    let dir = home.join("wsl");
    std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    let tar = home.join("rootfs.tar");
    let bytes = wsl::distro_tar(LINUX, VERSION).map_err(|e| e.to_string())?;
    std::fs::write(&tar, bytes).map_err(|e| format!("cannot write {}: {e}", tar.display()))?;
    eprintln!("podbag: setting up its WSL distribution (once)");
    let out = wsl()
        .arg("--import")
        .arg(DISTRO)
        .arg(&dir)
        .arg(&tar)
        .args(["--version", "2"])
        .output();
    let _ = std::fs::remove_file(&tar);
    let out = out.map_err(|e| format!("cannot run wsl.exe: {e}"))?;
    if !out.status.success() {
        return Err(format!("wsl --import failed: {}", text(&out)));
    }
    std::fs::write(stamp, VERSION).map_err(|e| format!("cannot write {}: {e}", stamp.display()))
}

fn update(stamp: &Path) -> Result<(), String> {
    if LINUX.is_empty() {
        return Err(NO_ENGINE.into());
    }
    let mut child = wsl()
        .args(["-d", DISTRO, "--exec", ENGINE, "__install-self", ENGINE])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run wsl.exe: {e}"))?;
    // Written and closed before waiting: the engine reads to the end first.
    let written = child.stdin.take().map(|mut i| i.write_all(LINUX));
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if written.is_some_and(|w| w.is_err()) || !out.status.success() {
        return Err(format!(
            "cannot update the engine in podbag's WSL distribution ({}); `podbag vm rm` \
             removes the distribution, with its images and containers, and the next \
             command sets it up again",
            text(&out)
        ));
    }
    run_quiet(&[
        "-d",
        DISTRO,
        "--cd",
        "/",
        "--exec",
        ENGINE,
        wsl::INSTALL_DRIVE_MOUNT,
    ])?;
    std::fs::write(stamp, VERSION).map_err(|e| format!("cannot write {}: {e}", stamp.display()))
}

/// The names of WSL distributions (`running`: of those running).
fn names(running: bool) -> Result<Vec<String>, String> {
    let mut c = wsl();
    c.arg("--list");
    if running {
        c.arg("--running");
    }
    let out = c
        .arg("--quiet")
        .creation_flags(NO_WINDOW)
        .output()
        .map_err(|e| {
            format!(
                "cannot run wsl.exe ({e}): podbag needs WSL 2; install it with `wsl --install` \
             in an administrator terminal, then restart Windows"
            )
        })?;
    // With no distribution at all, wsl.exe says so and fails.
    Ok(if out.status.success() {
        wsl::distro_names(&out.stdout)
    } else {
        Vec::new()
    })
}

fn wsl() -> Command {
    let mut c = Command::new("wsl.exe");
    c.env("WSL_UTF8", "1");
    c
}

fn run_quiet(args: &[&str]) -> Result<(), String> {
    let out = wsl()
        .args(args)
        .creation_flags(NO_WINDOW)
        .output()
        .map_err(|e| format!("cannot run wsl.exe: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!("wsl.exe {}: {}", args.join(" "), text(&out)))
    }
}

fn text(out: &Output) -> String {
    let mut s = wsl::decode(&out.stderr);
    s.push(' ');
    s.push_str(&wsl::decode(&out.stdout));
    s.trim().to_string()
}

/// `%LOCALAPPDATA%\podbag`: the distribution's disk and the version of its engine.
fn home() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE").map(|p| PathBuf::from(p).join("AppData").join("Local"))
        })
        .unwrap_or_else(|| PathBuf::from("."))
        .join("podbag")
}
