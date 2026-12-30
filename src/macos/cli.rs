//! The Mac's `podbag`: commands run in the VM. It starts the VM host when none runs,
//! sends the command (see [`crate::vm::proto`]), and passes input, output, the terminal's
//! size and signals until the command's exit code comes back.

use super::host::{Paths, make_run_dir, paths};
use super::settings;
use crate::vm::proto::{CLI_PORT, CliRequest, Frame};
use crate::vm::shares;
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

/// A command for the VM, and what the Mac's side must know of it.
pub struct Forward {
    /// The arguments after `podbag`.
    pub argv: Vec<String>,
    /// It reads stdin (`run -i`, `exec -i`, `start -ai`, `load`): only then is input sent,
    /// and a terminal put in raw mode.
    pub stdin: bool,
    /// Mac paths it names (bind mount sources, files), as given.
    pub paths: Vec<String>,
    /// More environment for the command: a login for its registry ([`crate::image::auth::AUTH_ENV`]).
    /// It goes to the VM in memory, never to its disk.
    pub env: Vec<(String, String)>,
}

/// How long a command waits for a VM: one that stops first (30 s at most), then a new
/// one (the host's boot time, 120 s at most).
const WAIT_FOR_VM: Duration = Duration::from_secs(180);

/// The Mac's settings that mean the same in the VM. Paths and programs
/// (PODBAG_DATA_DIR, PODBAG_BIN, …) are the Mac's own.
const SETTINGS: &[&str] = &[
    "PODBAG_KEEPER",
    "PODBAG_KEEPER_LINGER_MS",
    "PODBAG_IMAGE_MOUNT",
    "PODBAG_STORE_LIMIT",
    "PODBAG_MEMORY_BUDGET",
    "PODBAG_DEFAULT_SUBNET",
    "PODBAG_DEFAULT_IPV6_SUBNET",
    "PODBAG_EMBEDDED_DNS",
    "PODBAG_DNS_FILTER",
    "PODBAG_IMAGE_COMPRESSION",
    "PODBAG_COMPRESS_IDLE_AFTER",
    "PODBAG_PARTIAL_PULL",
];

/// Input sent ahead of what the command took.
const INPUT_WINDOW: u64 = 1 << 20;

/// The Mac's clock, for the VM.
pub fn now() -> (u64, u32) {
    let d = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    (d.as_secs(), d.subsec_nanos())
}

/// A connection to the VM host's `vm.sock`. With `start`, a host is started when none
/// runs, and it waits (until `deadline`) while one starts or stops.
pub fn connect_host(start: bool, deadline: Instant) -> Result<UnixStream, String> {
    let p = paths()?;
    if let Ok(s) = UnixStream::connect(&p.vm_sock) {
        return Ok(s);
    }
    if !start {
        return Err("the VM is not running".into());
    }
    make_run_dir(&p)?;
    // The host this command started, and where its lines in the log begin.
    let mut ours: Option<(std::process::Child, u64)> = None;
    loop {
        if let Ok(s) = UnixStream::connect(&p.vm_sock) {
            return Ok(s);
        }
        match ours.as_mut().map(|(host, at)| (host.try_wait(), *at)) {
            Some((Ok(Some(status)), at)) if !status.success() => {
                return Err(error_since(&p.log, at));
            }
            // It found another host (starting, or stopping): that one is waited for.
            Some((Ok(Some(_)), _)) => ours = None,
            Some(_) => {}
            None => {
                if lock_is_free(&p.lock) {
                    ours = Some(start_host(&p)?);
                }
            }
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "the VM did not start in time; see {} and {}",
                p.log.display(),
                p.console.display()
            ));
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn start_host(p: &Paths) -> Result<(std::process::Child, u64), String> {
    // Appended to: two starting at once must not wipe each other's lines.
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p.log)
        .map_err(|e| format!("{}: {e}", p.log.display()))?;
    let at = log.metadata().map_or(0, |m| m.len());
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("__vm-host")
        .stdin(std::process::Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log);
    // Its own session: a Ctrl+C or hangup meant for this command must not reach it.
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        use std::os::unix::process::CommandExt;
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let host = cmd
        .spawn()
        .map_err(|e| format!("cannot start the VM host: {e}"))?;
    Ok((host, at))
}

/// Whether no VM host holds the lock (none runs, starts or stops).
fn lock_is_free(lock: &Path) -> bool {
    let Ok(f) = std::fs::File::open(lock) else {
        return true;
    };
    // SAFETY: flock on our own descriptor; released when it closes.
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// The last error the VM host wrote after `at` in its log.
fn error_since(log: &Path, at: u64) -> String {
    let text = std::fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(text.get(at as usize..).unwrap_or_default());
    match text.rfind("podbag: ") {
        Some(start) => text[start..]
            .trim()
            .trim_start_matches("podbag: ")
            .to_string(),
        None => format!("the VM host ended; see {}", log.display()),
    }
}

const STORAGE_USAGE: &str = "usage: podbag vm storage [grow GIB|move PATH]";

const SYNC_USAGE: &str = "usage: podbag vm sync list|add NAME PATH|now NAME|remove NAME";

const VM_USAGE: &str = "usage: podbag vm start|stop|restart [--yes]|status [--json]|logs|resources [CPUS MEMORY_MIB]\n       \
                        podbag vm set [--cpus N] [--memory SIZE] [--idle TIME] [--share PATH]... [--no-shares] [--restart] [--yes]\n       \
                        podbag vm sync list|add NAME PATH|now NAME|remove NAME\n       \
                        podbag vm storage [grow GIB|move PATH]";

/// `podbag vm start|stop|restart|status|set|logs|resources`.
pub fn vm_command(args: &[String]) -> i32 {
    let rest = args.get(1..).unwrap_or_default();
    let result = match args.first().map(String::as_str) {
        Some("sync") => return sync_command(rest),
        Some("--help" | "-h" | "help") => {
            println!("{VM_USAGE}");
            Ok(())
        }
        Some("start") => match start() {
            0 => {
                println!("running");
                warn_of_network_conflict();
                Ok(())
            }
            _ => return 1,
        },
        Some("status") if rest.iter().any(|a| a == "--json") => {
            paths().map(|p| println!("{}", status_json(&p)))
        }
        Some("storage") => paths().and_then(|p| storage_command(&p, rest)),
        Some("resources") => {
            super::host::home().and_then(|home| super::resources::command(&home, &args[1..]))
        }
        Some("status") => paths().map(|p| println!("{}", status(&p))),
        Some("stop") => stop(),
        Some("restart") => {
            let yes = rest.iter().any(|a| a == "--yes" || a == "-y");
            restart(yes).map(|()| {
                println!("running");
                warn_of_network_conflict();
            })
        }
        Some("set") => set(rest),
        Some("logs") => paths().and_then(|p| {
            let log = std::fs::read_to_string(&p.console)
                .map_err(|e| format!("{}: {e}", p.console.display()))?;
            print!("{log}");
            Ok(())
        }),
        _ => Err(VM_USAGE.into()),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("podbag: {e}");
            1
        }
    }
}

fn storage_command(p: &Paths, args: &[String]) -> Result<(), String> {
    use super::disk;
    let mut answer = match args {
        [] => disk::status(p)?,
        [cmd, value] if cmd == "grow" => {
            let gib = value
                .parse()
                .map_err(|_| "give the capacity in whole GiB")?;
            disk::grow(p, gib)?
        }
        [cmd, value] if cmd == "move" => disk::relocate(p, Path::new(value))?,
        [help] if matches!(help.as_str(), "-h" | "--help" | "help") => {
            println!("{STORAGE_USAGE}");
            return Ok(());
        }
        _ => return Err(STORAGE_USAGE.into()),
    };
    answer.editable = state(p) == "stopped";
    println!(
        "{}",
        serde_json::to_string(&answer).map_err(|error| error.to_string())?
    );
    Ok(())
}

fn sync_command(args: &[String]) -> i32 {
    if matches!(args, [help] if matches!(help.as_str(), "-h" | "--help" | "help")) {
        println!("{SYNC_USAGE}");
        return 0;
    }
    let mut argv = vec!["__vm-sync".into()];
    argv.extend_from_slice(args);
    let paths = match args {
        [cmd] if cmd == "list" => Vec::new(),
        [cmd, _] if matches!(cmd.as_str(), "now" | "remove") => Vec::new(),
        [cmd, _, given] if cmd == "add" => match sync_source(given) {
            Ok(path) => {
                argv[3] = path.clone();
                vec![path]
            }
            Err(e) => {
                eprintln!("podbag: cannot synchronize {given}: {e}");
                return 1;
            }
        },
        _ => {
            eprintln!("{SYNC_USAGE}");
            return 1;
        }
    };
    forward(Forward {
        argv,
        stdin: false,
        paths,
        env: Vec::new(),
    })
}

/// The canonical source of a new synchronized share. It must be inside a folder that
/// the VM shares now (or at its next start, when it is off).
fn sync_source(given: &str) -> Result<String, String> {
    let path = Path::new(given).canonicalize().map_err(|e| e.to_string())?;
    if !path.is_dir() {
        return Err("it is not a directory".into());
    }
    shares::check_sync_source(&active_shares(&paths()?), &path)?;
    path.into_os_string()
        .into_string()
        .map_err(|_| "the path is not UTF-8".into())
}

/// A round trip to the VM's agent: the VM is up, and works. Its exit code.
/// A round trip to the VM's agent: the VM is up, and works.
fn start() -> i32 {
    forward(Forward {
        argv: vec!["__vm-check".into()],
        stdin: false,
        paths: Vec::new(),
        env: Vec::new(),
    })
}

/// `running`, `standby` (the VM is off, the sockets wait), `starting` or `stopped`,
/// without connecting.
pub fn state(p: &Paths) -> &'static str {
    if lock_is_free(&p.lock) {
        return "stopped";
    }
    match std::fs::read_to_string(&p.state).as_deref().map(str::trim) {
        Ok("running") => "running",
        Ok("stopping") => "stopping",
        Ok("standby") => "standby",
        _ => "starting",
    }
}

/// Say so when the Mac routes the running VM's network somewhere else than to the VM.
fn warn_of_network_conflict() {
    if let Some(conflict) = paths().ok().and_then(|p| network_conflict(&p)) {
        eprintln!("podbag: {}", conflict.message());
    }
}

/// The conflict the running VM's host last saw between the VM's network and the Mac's.
fn network_conflict(p: &Paths) -> Option<super::network::Conflict> {
    running_info(p)?.network_conflict
}

/// What tells the VM's `podbag check` about the VM's network: only the Mac knows whether
/// it routes that network to the VM.
fn network_facts(p: &Paths) -> Vec<(String, String)> {
    let Some(info) = running_info(p) else {
        return Vec::new();
    };
    let mut facts = Vec::new();
    if let Some(network) = info.network {
        facts.push((crate::envcheck::VM_NETWORK.to_string(), network));
    }
    if let Some(conflict) = info.network_conflict {
        facts.push((
            crate::envcheck::VM_NETWORK_CONFLICT.to_string(),
            format!("{}\t{}", conflict.detail(), conflict.fix),
        ));
    }
    facts
}

/// What the running VM's host wrote (None when no VM runs).
fn running_info(p: &Paths) -> Option<settings::Running> {
    if state(p) != "running" {
        return None;
    }
    serde_json::from_slice(&std::fs::read(&p.running).ok()?).ok()
}

/// The containers that run in the VM, as its host last counted them.
pub fn running_containers(p: &Paths) -> u64 {
    running_info(p).and_then(|r| r.containers).unwrap_or(0)
}

/// `podbag vm status --json`, for apps: the state, the settings in use and those of the
/// next start, the limits of this Mac, the disk, and what the running VM does. It reads
/// files only: it wakes no VM and keeps none up.
pub fn status_json(p: &Paths) -> serde_json::Value {
    let mac = settings::Mac::this();
    let saved = settings::load(&p.home);
    let env = |k: &str| std::env::var(k).ok();
    let (next, overridden) = settings::effective(&saved, &env, &mac);
    let state = match state(p) {
        "stopping" => "stopped",
        s => s,
    };
    let info = running_info(p);
    let in_use = info.as_ref().and_then(|i| i.resources);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let disk = super::disk::status(p).ok().filter(|info| info.exists);
    let shared_next = saved.shared_paths();
    let shared_in_use = info
        .as_ref()
        .map(|i| i.shared_paths.clone().unwrap_or_else(shares::defaults));
    let pending = in_use.is_some_and(|u| u.cpus != next.cpus || u.memory_mib != next.memory_mib)
        || shared_in_use
            .as_ref()
            .is_some_and(|paths| paths != &shared_next);
    serde_json::json!({
        "platform": "macos",
        "state": state,
        "resourcesEditable": true,
        "inUse": in_use,
        "next": next,
        "saved": saved,
        "overriddenBy": overridden,
        "pending": pending,
        "sharedPaths": {"next": shared_next, "inUse": shared_in_use},
        "limits": {
            "cpusMin": 1,
            "cpusMax": mac.cpus,
            "memoryMinMiB": settings::MEMORY_MIN_MIB,
            "memoryMaxMiB": mac.memory_max_mib(),
            "macMemoryMiB": mac.memory_mib,
        },
        "uptimeSeconds": info
            .as_ref()
            .filter(|i| i.started > 0)
            .map(|i| now.saturating_sub(i.started)),
        "containers": info.as_ref().and_then(|i| i.containers),
        "cpuPercent": info.as_ref().and_then(|i| i.cpu_percent),
        "memoryUsedMiB": info.as_ref().and_then(|i| i.memory_used_mib),
        "memoryTotalMiB": info.as_ref().and_then(|i| i.memory_total_mib),
        "network": info.as_ref().and_then(|i| i.network.clone()),
        "networkConflict": info.as_ref().and_then(|i| i.network_conflict.clone()),
        "disk": disk,
    })
}

fn interactive() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
}

/// "1 container runs" or "3 containers run".
fn containers_run(n: u64) -> String {
    if n == 1 {
        "1 container runs".into()
    } else {
        format!("{n} containers run")
    }
}

/// A restart stops the containers that run: asked first (or `--yes`).
fn confirm_restart(p: &Paths, yes: bool) -> Result<(), String> {
    let n = running_containers(p);
    if n == 0 || yes {
        return Ok(());
    }
    let what = containers_run(n);
    if !interactive() {
        return Err(format!(
            "{what} in the VM, and a restart stops them; add --yes to restart anyway"
        ));
    }
    eprint!("{what} in the VM. A restart stops them. Restart? [y/N] ");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let _ = std::io::stdin().read_line(&mut line);
    if matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        Ok(())
    } else {
        Err("the VM was not restarted".into())
    }
}

/// `podbag vm restart`: power the VM off and start it again with the saved settings.
/// Running containers stop (asked first, unless `yes`). A VM that is off just starts.
pub fn restart(yes: bool) -> Result<(), String> {
    let p = paths()?;
    if state(&p) == "running" {
        confirm_restart(&p, yes)?;
        stop()?;
    }
    match start() {
        0 => Ok(()),
        _ => Err("the VM did not start again".into()),
    }
}

/// `podbag vm set`: check and save the VM's settings; they apply at its next start
/// (`--restart`: now).
fn set(args: &[String]) -> Result<(), String> {
    let p = paths()?;
    let mut saved = settings::read(&p.home)?;
    let mut changes = settings::Saved::default();
    let (mut restart_now, mut yes, mut changed) = (false, false, false);
    let mut new_shares = Vec::new();
    let mut no_shares = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (a, None),
        };
        let mut value = || -> Result<String, String> {
            if let Some(v) = &inline {
                return Ok(v.clone());
            }
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| format!("{name} needs a value\n{VM_USAGE}"))
        };
        match name {
            "--cpus" => {
                let v = value()?;
                let n = v
                    .trim()
                    .parse()
                    .map_err(|_| format!("--cpus: {v:?} is not a number"))?;
                changes.cpus = Some(n);
                changed = true;
            }
            "--memory" => {
                changes.memory_mib = Some(settings::parse_memory(&value()?)?);
                changed = true;
            }
            "--idle" => {
                changes.idle_seconds = Some(settings::parse_idle(&value()?)?);
                changed = true;
            }
            "--share" => {
                new_shares.push(PathBuf::from(value()?));
                changed = true;
            }
            "--no-shares" if inline.is_none() => {
                no_shares = true;
                changed = true;
            }
            "--restart" => restart_now = true,
            "--yes" | "-y" => yes = true,
            _ => return Err(format!("unknown option {a}\n{VM_USAGE}")),
        }
        i += 1;
    }
    if !changed {
        return Err(format!("nothing to set\n{VM_USAGE}"));
    }
    if no_shares && !new_shares.is_empty() {
        return Err("--no-shares cannot be used with --share".into());
    }
    let shares_changed = no_shares || !new_shares.is_empty();
    if shares_changed {
        saved.shared_paths = Some(settings::normalize_shares(&new_shares)?);
    }
    let mac = settings::Mac::this();
    settings::validate(&changes, &mac)?;
    saved.cpus = changes.cpus.or(saved.cpus);
    saved.memory_mib = changes.memory_mib.or(saved.memory_mib);
    saved.idle_seconds = changes.idle_seconds.or(saved.idle_seconds);
    // Asked before anything is saved: a "no" changes nothing.
    if restart_now && state(&p) == "running" {
        confirm_restart(&p, yes)?;
    }
    settings::save(&p.home, &saved)?;
    let env = |k: &str| std::env::var(k).ok();
    let (next, overridden) = settings::effective(&saved, &env, &mac);
    let idle = match next.idle_seconds {
        0 => "never".to_string(),
        s => format!("after {}", settings::idle_text(s)),
    };
    println!(
        "Saved: {} CPUs, {} memory, power off when idle: {idle}.",
        next.cpus,
        settings::memory_text(next.memory_mib),
    );
    if shares_changed {
        let paths = saved.shared_paths();
        if paths.is_empty() {
            println!("Shared folders: none");
        } else {
            println!("Shared folders:");
            for path in paths {
                println!("  {}", path.display());
            }
        }
    }
    for v in overridden {
        println!("{v} is set here, and it wins over the saved value.");
    }
    if restart_now {
        return restart(true);
    }
    if state(&p) == "running" {
        println!(
            "The VM uses them at its next start. To use them now: podbag vm restart \
             (running containers stop)."
        );
    } else {
        println!("The VM uses them at its next start.");
    }
    Ok(())
}

/// After `podbag upgrade`: the guest is in the program, so a running VM restarts to run
/// the new one. Not while containers run: then the user is told how and when.
pub fn after_upgrade() {
    let Ok(p) = paths() else { return };
    if state(&p) != "running" {
        return;
    }
    let n = running_containers(&p);
    if n > 0 {
        println!(
            "{} in the VM, which runs the old version until it restarts. `podbag vm \
             restart` restarts it now (the containers stop). Otherwise it powers off when \
             idle, and the next command starts the new version.",
            containers_run(n)
        );
        return;
    }
    println!("Restarting the VM with the new version.");
    if let Err(e) = restart(true) {
        eprintln!("podbag: {e}");
    }
}

/// `podbag vm status`: `running` or `stopped`. It does not connect, so it wakes no VM.
pub fn vm_status() -> Result<&'static str, String> {
    paths().map(|p| status(&p))
}

/// What an app shows of the VM: `running`, `standby` (the sleep mode: the VM is off, and
/// the sockets wait for the next command) or `stopped`. A VM that starts is not up yet:
/// `stopped`, as `podbag vm status` says. It does not connect, so it wakes no VM.
pub fn vm_state() -> Result<&'static str, String> {
    paths().map(|p| shown_state(state(&p)))
}

fn shown_state(state: &'static str) -> &'static str {
    match state {
        "starting" | "stopping" => "stopped",
        state => state,
    }
}

/// Keeps an idle shutdown from starting while a status probe connects to the running VM.
pub struct ProbeGuard(#[allow(dead_code)] std::fs::File);

/// Acquire a shared probe lock if the managed VM is currently running and not shutting down.
pub fn try_probe_running() -> Option<ProbeGuard> {
    let p = paths().ok()?;
    try_probe_running_in(&p)
}

fn try_probe_running_in(p: &Paths) -> Option<ProbeGuard> {
    if state(p) != "running" {
        return None;
    }
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&p.probe_lock)
        .ok()?;
    // SAFETY: shared flock on our own descriptor; released when ProbeGuard drops.
    if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } != 0 {
        return None;
    }
    if state(p) != "running" {
        return None;
    }
    Some(ProbeGuard(lock))
}

/// `running` or `stopped`, from the host's state file and its lock: without connecting,
/// since a connection keeps the VM up.
fn status(p: &Paths) -> &'static str {
    let up = std::fs::read_to_string(&p.state).is_ok_and(|s| s.trim() == "running");
    if up && !lock_is_free(&p.lock) {
        "running"
    } else {
        "stopped"
    }
}

/// The process a pid file names: never 0, 1 or a negative number, which `kill` takes
/// for a process group, init, or every process of the user.
fn pid_from(text: &str) -> Option<libc::pid_t> {
    text.trim()
        .parse()
        .ok()
        .filter(|pid: &libc::pid_t| *pid > 1)
}

/// The host (or its standby) powers the VM off and ends: SIGTERM, which wakes no VM.
fn stop() -> Result<(), String> {
    let p = paths()?;
    if lock_is_free(&p.lock) {
        return Ok(());
    }
    let named = |p: &Paths| {
        std::fs::read_to_string(&p.pid)
            .ok()
            .and_then(|s| pid_from(&s))
    };
    // The host, and the standby it may start meanwhile, end; a host that a command starts
    // meanwhile (it never begins as a standby) is left alone. Powering off takes 30
    // seconds at most.
    let deadline = Instant::now() + Duration::from_secs(40);
    let unnamed = Instant::now();
    let mut signalled: Vec<libc::pid_t> = Vec::new();
    loop {
        if lock_is_free(&p.lock) {
            return Ok(());
        }
        // The pid first, then the state: the host and its standby write the state first, so
        // a new pid is never seen with an older state.
        let pid = named(&p);
        let standby = std::fs::read_to_string(&p.state).is_ok_and(|s| s.trim() == "standby");
        match pid {
            Some(pid) if signalled.contains(&pid) => {}
            Some(pid) if signalled.is_empty() || standby => {
                // SAFETY: a signal to the VM host or its standby: it holds the lock, so the
                // pid file is its own.
                unsafe { libc::kill(pid, libc::SIGTERM) };
                signalled.push(pid);
            }
            Some(_) => return Ok(()),
            // Between a host that ended and the standby it started, which names itself in a
            // moment. A host that never names itself is asked on its socket.
            None if signalled.is_empty() && unnamed.elapsed() > Duration::from_secs(1) => {
                if let Ok(mut s) = UnixStream::connect(&p.vm_sock) {
                    let _ = s.write_all(b"STOP\n");
                    let _ = s.read_to_end(&mut Vec::new());
                }
                return Ok(());
            }
            None => {}
        }
        if Instant::now() >= deadline {
            return Err("the VM host did not stop within 40 seconds".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A Mac path needs the same file or directory in the VM. The spelling must also
/// be under a mounted root, since Mac-only aliases such as /tmp are not mounted.
fn check_paths(paths: &[String], cwd: &Path, roots: &[PathBuf]) -> Result<(), String> {
    for given in paths {
        let path = cwd.join(given);
        if !roots.iter().any(|root| path.starts_with(root)) || !shares::contains(roots, &path) {
            let hint = if roots == shares::defaults() {
                "the VM sees only /Users unless other folders are shared"
            } else {
                "the path is outside the Mac folders shared with the VM"
            };
            return Err(format!(
                "cannot use {given}: {hint}\n  fix:   use the original shared path, share the folder, or use a named volume"
            ));
        }
    }
    Ok(())
}

fn active_shares(p: &Paths) -> Vec<PathBuf> {
    running_info(p).map_or_else(
        || settings::load(&p.home).shared_paths(),
        |info| info.shared_paths.unwrap_or_else(shares::defaults),
    )
}

/// Why a connection did not get a command into the VM.
enum Failed {
    /// The host was stopping (or went away) before it took the command: the next host
    /// gets it.
    NotTaken,
    Error(String),
}

/// Run `podbag <argv>` in the VM; returns its exit code.
pub fn forward(f: Forward) -> i32 {
    // SAFETY: isatty has no memory arguments.
    let tty = unsafe { libc::isatty(0) == 1 && libc::isatty(1) == 1 };
    let p = match paths() {
        Ok(p) => p,
        Err(e) => {
            eprintln!("podbag: {e}");
            return 125;
        }
    };
    let here = std::env::current_dir().unwrap_or_else(|_| "/".into());
    let real = shares::resolve(&here).unwrap_or(here);
    if let Err(e) = check_paths(&f.paths, &real, &active_shares(&p)) {
        eprintln!("podbag: {e}");
        return 125;
    }
    let deadline = Instant::now() + WAIT_FOR_VM;
    loop {
        let result = connect_host(true, deadline)
            .map_err(Failed::Error)
            .and_then(|stream| run_remote(stream, &f, tty, &real, &p));
        match result {
            Ok(ended) => {
                if ended.unreachable {
                    warn_of_network_conflict();
                }
                return ended.code;
            }
            Err(Failed::NotTaken) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(Failed::NotTaken) => {
                eprintln!("podbag: no VM took the command in time");
                return 125;
            }
            Err(Failed::Error(e)) => {
                eprintln!("podbag: {e}");
                return 125;
            }
        }
    }
}

fn window_size() -> (u16, u16) {
    // SAFETY: TIOCGWINSZ fills a winsize.
    unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(1, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_row > 0 {
            (ws.ws_row, ws.ws_col)
        } else {
            (24, 80)
        }
    }
}

/// The terminal in raw mode until dropped: the VM's terminal does the line editing.
struct Raw(libc::termios);

impl Raw {
    fn enter() -> Option<Raw> {
        // SAFETY: termios calls on stdin with structs we own.
        unsafe {
            let mut saved: libc::termios = std::mem::zeroed();
            if libc::tcgetattr(0, &mut saved) != 0 {
                return None;
            }
            let mut raw = saved;
            libc::cfmakeraw(&mut raw);
            libc::tcsetattr(0, libc::TCSANOW, &raw);
            Some(Raw(saved))
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // SAFETY: restores what `enter` read.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, &self.0) };
    }
}

extern "C" fn nothing(_: libc::c_int) {}

/// Signals another process (or the terminal, outside raw mode) sends this command go to
/// the VM's; a terminal's new size too.
fn take_signals(tty: bool) -> Vec<i32> {
    let mut signals = vec![libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];
    if tty {
        signals.push(libc::SIGWINCH);
        // SAFETY: an empty handler. macOS drops a blocked signal whose action is to ignore
        // it (SIGWINCH's default) instead of keeping it for sigwait.
        unsafe { libc::signal(libc::SIGWINCH, nothing as *const () as libc::sighandler_t) };
    }
    crate::signals::block(&signals);
    signals
}

/// The connection's sending side, shared by the threads that send.
#[derive(Clone)]
struct Out(Arc<Mutex<UnixStream>>);

impl Out {
    fn send(&self, f: Frame) -> std::io::Result<()> {
        let mut w = self.0.lock().unwrap_or_else(|p| p.into_inner());
        f.write_to(&mut *w)
    }
}

/// Input sent and not yet taken by the command.
#[derive(Default)]
struct Window(Mutex<u64>, Condvar);

/// How a command in the VM ended.
struct Ended {
    code: i32,
    /// It could not reach a registry.
    unreachable: bool,
}

fn run_remote(
    mut stream: UnixStream,
    f: &Forward,
    tty: bool,
    cwd: &Path,
    p: &Paths,
) -> Result<Ended, Failed> {
    // A host that is stopping closes without `OK`: the command never reached its VM. One
    // whose VM cannot start says why (`ERR …`).
    stream
        .write_all(format!("PORT {CLI_PORT}\n").as_bytes())
        .map_err(|_| Failed::NotTaken)?;
    let mut answer = Vec::new();
    let mut byte = [0u8; 1];
    while answer.len() < 4096 {
        match stream.read(&mut byte) {
            Ok(1) if byte[0] == b'\n' => break,
            Ok(1) => answer.push(byte[0]),
            _ => return Err(Failed::NotTaken),
        }
    }
    let answer = String::from_utf8_lossy(&answer);
    if let Some(why) = answer.strip_prefix("ERR ") {
        return Err(Failed::Error(
            why.trim_start_matches("podbag: ").replace('\t', "\n"),
        ));
    }
    if answer != "OK" {
        return Err(Failed::NotTaken);
    }
    // The host may have switched to a new VM while this request was in the queue.
    let roots = active_shares(p);
    check_paths(&f.paths, cwd, &roots).map_err(Failed::Error)?;
    let cwd = if roots.iter().any(|root| cwd.starts_with(root)) {
        cwd
    } else {
        Path::new("/")
    };
    let io = |e: std::io::Error| Failed::Error(format!("the connection to the VM failed: {e}"));
    let (rows, cols) = if tty { window_size() } else { (24, 80) };
    let req = CliRequest {
        argv: f.argv.clone(),
        env: std::env::vars()
            .filter(|(k, _)| SETTINGS.contains(&k.as_str()))
            .chain(f.env.iter().cloned())
            .chain(
                f.argv
                    .first()
                    .filter(|command| *command == "check")
                    .map(|_| network_facts(p))
                    .unwrap_or_default(),
            )
            .collect(),
        cwd: cwd.to_string_lossy().into_owned(),
        paths: f.paths.clone(),
        tty,
        rows,
        cols,
        time: now(),
    };
    let mut line = serde_json::to_string(&req).map_err(|e| Failed::Error(e.to_string()))?;
    line.push('\n');
    stream.write_all(line.as_bytes()).map_err(io)?;
    // Blocked before any thread starts, so only the signal thread takes them.
    let signals = take_signals(tty);
    let raw = if tty && f.stdin { Raw::enter() } else { None };
    let out = Out(Arc::new(Mutex::new(stream.try_clone().map_err(io)?)));
    let window = Arc::new(Window::default());
    if f.stdin {
        let (out, window) = (out.clone(), window.clone());
        std::thread::spawn(move || send_input(&out, &window));
    } else if !tty {
        // The command has no input: it sees its end at once.
        let _ = out.send(Frame::StdinEnd);
    }
    {
        let out = out.clone();
        std::thread::spawn(move || {
            loop {
                let sig = wait_for(&signals);
                let frame = if sig == libc::SIGWINCH {
                    let (rows, cols) = window_size();
                    Frame::Resize { rows, cols }
                } else {
                    Frame::Signal(sig)
                };
                if out.send(frame).is_err() {
                    break;
                }
            }
        });
    }
    let result = take_output(&mut stream, &window);
    drop(raw);
    // Whatever made it end, the VM's command learns it: an early end is a hangup there.
    let _ = stream.shutdown(std::net::Shutdown::Both);
    result
}

/// The Mac's stdin to the VM, at most a window ahead of what the command took.
fn send_input(out: &Out, window: &Window) {
    let mut buf = vec![0u8; 64 * 1024];
    let mut stdin = std::io::stdin().lock();
    loop {
        match stdin.read(&mut buf) {
            Ok(0) | Err(_) => {
                let _ = out.send(Frame::StdinEnd);
                return;
            }
            Ok(n) => {
                let mut ahead = window.0.lock().unwrap_or_else(|p| p.into_inner());
                while *ahead >= INPUT_WINDOW {
                    ahead = window.1.wait(ahead).unwrap_or_else(|p| p.into_inner());
                }
                *ahead += n as u64;
                drop(ahead);
                if out.send(Frame::Stdin(buf[..n].to_vec())).is_err() {
                    return;
                }
            }
        }
    }
}

/// Whether the end of a command's error output says that it could not reach a registry.
fn unreachable_registry(tail: &[u8]) -> bool {
    String::from_utf8_lossy(tail).contains(crate::image::registry::CHECK_THE_NETWORK)
}

/// How much of the error output's end is kept to recognize a registry that was not
/// reached.
const ERROR_TAIL: usize = 512;

/// The command's output and exit code. A reader that went away (`| head`) ends this
/// command as it would end a local one: exit code 141, as from SIGPIPE.
fn take_output(stream: &mut UnixStream, window: &Window) -> Result<Ended, Failed> {
    let mut out = std::io::stdout().lock();
    let mut err = std::io::stderr();
    let mut tail: Vec<u8> = Vec::new();
    let ended = |code, tail: &[u8]| Ended {
        code,
        unreachable: code != 0 && unreachable_registry(tail),
    };
    loop {
        match Frame::read_from(stream) {
            Ok(Some(Frame::Stdout(d))) => {
                if out.write_all(&d).and_then(|()| out.flush()).is_err() {
                    return Ok(ended(128 + libc::SIGPIPE, &[]));
                }
            }
            Ok(Some(Frame::Stderr(d))) => {
                let _ = err.write_all(&d);
                tail.extend_from_slice(&d);
                let extra = tail.len().saturating_sub(ERROR_TAIL);
                tail.drain(..extra);
            }
            Ok(Some(Frame::StdinTaken(n))) => {
                let mut ahead = window.0.lock().unwrap_or_else(|p| p.into_inner());
                *ahead = ahead.saturating_sub(u64::from(n));
                window.1.notify_all();
            }
            Ok(Some(Frame::Exit(code))) => return Ok(ended(code, &tail)),
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => {
                return Err(Failed::Error(
                    "the VM ended the command without an exit code".into(),
                ));
            }
        }
    }
}

/// The next of `signals` (blocked in every thread).
fn wait_for(signals: &[i32]) -> i32 {
    // SAFETY: a sigset on the stack with the signals blocked by `take_signals`.
    unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for &s in signals {
            libc::sigaddset(&mut set, s);
        }
        let mut sig = 0;
        libc::sigwait(&set, &mut sig);
        sig
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paths_under_users_are_mounted() {
        let paths = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let home = std::env::var("HOME").unwrap();
        let home = Path::new(&home);
        assert!(
            check_paths(
                &paths(&["./src", "x/y", "/Users"]),
                home,
                &shares::defaults()
            )
            .is_ok()
        );
        assert!(check_paths(&paths(&["./src"]), Path::new("/tmp"), &shares::defaults()).is_err());
        assert!(check_paths(&paths(&["/opt/x"]), home, &shares::defaults()).is_err());
        let up = "../".repeat(home.components().count());
        assert!(check_paths(&paths(&[&format!("{up}tmp")]), home, &shares::defaults()).is_err());
        assert!(
            check_paths(
                &paths(&[&format!("{}/a/../../../../tmp", home.display())]),
                home,
                &shares::defaults(),
            )
            .is_err()
        );
    }

    #[test]
    fn links_out_of_users_are_followed() {
        let dir = tempfile::tempdir_in(std::env::var("HOME").unwrap()).unwrap();
        let link = dir.path().join("out");
        std::os::unix::fs::symlink("/tmp", &link).unwrap();
        let paths = vec![link.join("new-file").display().to_string()];
        assert!(check_paths(&paths, dir.path(), &shares::defaults()).is_err());
        let paths = vec![dir.path().join("new/deeper").display().to_string()];
        assert!(check_paths(&paths, dir.path(), &shares::defaults()).is_ok());
    }
}

#[cfg(test)]
mod network_tests {
    use super::*;

    #[test]
    fn a_registry_that_was_not_reached_is_known_by_the_end_of_the_errors() {
        // What the VM's `podbag pull` printed on the runner of issue 224.
        let pull = b"podbag: cannot reach registry mirror.gcr.io\n  cause: io: Network \
                     unreachable (os error 101)\n  fix:   check the network connection\n";
        assert!(unreachable_registry(pull));
        assert!(!unreachable_registry(b"podbag: no such image: alpine\n"));
        assert!(!unreachable_registry(b""));
    }

    #[test]
    fn check_gets_the_network_and_its_conflict_from_the_running_vm() {
        let dir = tempfile::tempdir().unwrap();
        let p = super::super::host::paths_in(dir.path().to_path_buf());
        // No VM runs: nothing to say.
        assert!(network_facts(&p).is_empty());
        assert!(network_conflict(&p).is_none());

        // A running VM: its host holds the lock and wrote what it saw.
        std::fs::create_dir_all(&p.run).unwrap();
        let lock = std::fs::File::create(&p.lock).unwrap();
        // SAFETY: flock on our own descriptor.
        assert_eq!(unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX) }, 0);
        std::fs::write(&p.state, "running").unwrap();
        let seen = settings::Running {
            network: Some("192.168.64.0/24".into()),
            network_conflict: Some(super::super::network::Conflict {
                network: "192.168.64.0/24".into(),
                via: "en0, 192.168.64.4/24".into(),
                fix: "podbag vm restart".into(),
            }),
            ..Default::default()
        };
        std::fs::write(&p.running, serde_json::to_string(&seen).unwrap()).unwrap();
        assert_eq!(
            network_facts(&p),
            [
                (
                    "PODBAG_VM_NETWORK".to_string(),
                    "192.168.64.0/24".to_string()
                ),
                (
                    "PODBAG_VM_NETWORK_CONFLICT".to_string(),
                    "192.168.64.0/24 is also a network of the Mac (en0, 192.168.64.4/24): \
                     the VM cannot reach the internet\tpodbag vm restart"
                        .to_string()
                ),
            ]
        );
        let json = status_json(&p);
        assert_eq!(json["network"], "192.168.64.0/24");
        assert_eq!(json["networkConflict"]["via"], "en0, 192.168.64.4/24");
        assert!(
            network_conflict(&p)
                .unwrap()
                .message()
                .starts_with("the VM cannot reach the internet\n  cause: its network")
        );
    }
}

#[cfg(test)]
mod pid_tests {
    use super::*;

    #[test]
    fn an_app_sees_the_sleep_mode_and_no_starting_vm() {
        assert_eq!(shown_state("running"), "running");
        assert_eq!(shown_state("standby"), "standby");
        assert_eq!(shown_state("starting"), "stopped");
        assert_eq!(shown_state("stopping"), "stopped");
        assert_eq!(shown_state("stopped"), "stopped");
    }

    #[test]
    fn probe_guard_coordinates_with_idle_shutdown() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let p = super::super::host::paths_in(dir.path().to_path_buf());
        std::fs::create_dir_all(&p.run)?;
        let host_lock = std::fs::File::create(&p.lock)?;
        // SAFETY: flock on our own descriptor.
        assert_eq!(
            unsafe { libc::flock(host_lock.as_raw_fd(), libc::LOCK_EX) },
            0
        );
        std::fs::write(&p.state, "running")?;

        // While a probe holds its shared lock, idle shutdown defers instead of racing.
        let probe = try_probe_running_in(&p).ok_or("expected probe guard for running VM")?;
        assert!(super::super::host::try_begin_idle_stop(&p).is_none());
        assert_eq!(state(&p), "running");
        drop(probe);

        // Once idle shutdown begins, state is `stopping` and new probes do not connect.
        let idle = super::super::host::try_begin_idle_stop(&p)
            .ok_or("expected idle shutdown to acquire probe lock")?;
        assert_eq!(state(&p), "stopping");
        assert_eq!(shown_state(state(&p)), "stopped");
        assert!(try_probe_running_in(&p).is_none());

        // Transitioning to standby keeps probes from waking the VM.
        super::super::host::write_whole(&p.state, "standby");
        drop(idle);
        assert_eq!(state(&p), "standby");
        assert!(try_probe_running_in(&p).is_none());
        Ok(())
    }

    #[test]
    fn a_pid_file_names_one_process() {
        assert_eq!(pid_from("123\n"), Some(123));
        // kill(0) and kill(-1) would reach the process group or every process.
        for bad in ["0", "-1", "1", "", "x", "-42"] {
            assert_eq!(pid_from(bad), None, "{bad:?}");
        }
    }
}
