//! `podbag __checkpoint <id> '<json>'`: the checkpoint of a running container, in CRI-O's
//! archive layout. The container keeps running.
//!
//! The helper freezes the container's cgroup, has CRIU dump its processes (leaving them
//! running), writes the changes of its root filesystem and the metadata files, thaws it,
//! and tars it all to the location. A failure at any step thaws the container and leaves
//! what was at the location as it was.

use super::archive::{self, ConfigDump, Kind, Namespaces, NetworkAddress, PodbagDump};
use super::criu::{self, Spawn, Swrk};
use super::mounts::{self, ExternalMount};
use super::record::{self, Record, Stamp};
use super::rpc::{CriuCgMode, CriuNetworkLockMethod, CriuOpts, CriuReq, CriuReqType, ExtMountMap};
use crate::cgroup::freezer;
use crate::helper::{StatusChannel, StatusMessage};
use crate::spec::{ContainerSpec, Namespace, Rootfs};
use crate::state::{self, Status};
use crate::volume::MountSource;
use crate::{Error, ErrorKind, Result, paths};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// What `__checkpoint` receives on its command line.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct DumpRequest {
    /// Where the archive goes (an absolute path).
    pub location: String,
    /// Seconds CRIU may take; 0: CRIU's default.
    pub timeout: u32,
    /// When the container was created (nanoseconds since 1970).
    pub created_ns: i64,
    /// The image as the user or the kubelet named it, and its ID.
    pub rootfs_image: String,
    pub rootfs_image_ref: String,
    /// The annotations of `spec.dump`.
    pub annotations: BTreeMap<String, String>,
}

/// Refuse what podbag cannot checkpoint and restore.
pub fn supported(spec: &ContainerSpec, rootless: bool) -> Result<()> {
    let refuse = |why: &str, next: &str| {
        Err(Error::new(
            ErrorKind::Unsupported,
            format!("cannot checkpoint container {}", spec.name),
            why,
            next,
        ))
    };
    if rootless {
        return refuse(
            "podbag checkpoints containers only as root, and this is a rootless container",
            "run the container as root (`sudo podbag run`), then use `sudo podbag checkpoint`",
        );
    }
    if let Some(rt) = &spec.oci {
        return Err(Error::new(
            ErrorKind::Unsupported,
            format!("cannot checkpoint container {}", spec.name),
            format!(
                "it runs with the runtime handler {:?}, an OCI runtime: podbag checkpoints \
                 only the containers of its own runtime handler",
                rt.handler
            ),
            "run the pod with podbag's own runtime handler (no runtimeClassName)",
        ));
    }
    if spec.namespaces.user.is_some() {
        return refuse(
            "its pod has a user namespace of its own (hostUsers: false): CRIU would restore \
             it as a new user namespace, without the pod's, and its idmapped mounts as plain \
             binds",
            "run the pod with hostUsers: true",
        );
    }
    if matches!(spec.rootfs, Rootfs::Dir { .. }) {
        return refuse(
            "its root filesystem is a folder, not an image",
            "make an image of the folder (`podbag image import`) and run the container from it",
        );
    }
    if spec.namespaces.pid != Namespace::Own {
        return refuse(
            "it shares a PID namespace",
            "run the pod without shareProcessNamespace and hostPID",
        );
    }
    if spec.stdin_fifo.is_some() || (spec.interactive && !spec.tty) {
        return refuse(
            "it reads input (stdin)",
            "run it with a terminal (`-it`), or without `-i` (in a pod: without stdin)",
        );
    }
    if !spec.gpu_requests.is_empty() {
        return refuse(
            "it uses GPUs (--gpus): CRIU cannot save what is in a GPU without a plugin of its \
             vendor",
            "run it without --gpus",
        );
    }
    for m in &spec.mounts {
        match &m.source {
            MountSource::Bind { propagation, .. } if !propagation.is_private() => {
                return refuse(
                    &format!("its mount at {} has propagation", m.target),
                    "leave mountPropagation out of the container",
                );
            }
            MountSource::Nfs { .. } | MountSource::Driver { .. } => {
                return refuse(
                    &format!("its mount at {} is an NFS or driver volume", m.target),
                    "keep the data in a local volume or a bind mount",
                );
            }
            _ => {}
        }
    }
    Ok(())
}

/// Refuse a container that is removed when it ends, for a checkpoint in its folder.
pub fn stays(spec: &ContainerSpec) -> Result<()> {
    if !spec.auto_remove {
        return Ok(());
    }
    Err(Error::new(
        ErrorKind::Unsupported,
        format!("cannot checkpoint container {}", spec.name),
        "it was started with --rm: its checkpoint would go with it when it ends",
        "run the container without --rm",
    ))
}

/// The process and the cgroup of a container that can be saved now, or why it cannot:
/// because of its settings, or because of its state.
pub fn ready(
    dirs: &paths::Dirs,
    spec: &ContainerSpec,
    st: &state::State,
) -> Result<(u32, PathBuf)> {
    // SAFETY: geteuid has no preconditions.
    let rootless = unsafe { libc::geteuid() } != 0;
    supported(spec, rootless)?;
    let (Status::Running, Some(pid)) = (st.status, st.pid) else {
        return Err(not_running(spec));
    };
    let Some(cgroup) = &st.cgroup else {
        return Err(Error::new(
            ErrorKind::MissingRequirement,
            format!("cannot checkpoint container {}", spec.name),
            format!(
                "it runs without a cgroup ({}), and podbag must freeze it to save it",
                crate::containers::pause::no_cgroup_reason(dirs, &spec.id)
            ),
            "see README \"Requirements\"",
        ));
    };
    Ok((pid, PathBuf::from(cgroup)))
}

fn not_running(spec: &ContainerSpec) -> Error {
    Error::new(
        ErrorKind::Conflict,
        format!("cannot checkpoint container {}", spec.name),
        "it is not running: only a running container has processes to save",
        "start it first",
    )
}

/// Signals that end the command that started the helper. The terminal sends them to the
/// helper and to CRIU too, where they must not end anything half-way: the container would
/// stay frozen, or go on with CRIU's code in its processes. They are held (CRIU inherits
/// that). The helper looks for them between its steps ([`check_stopped`]), and while CRIU
/// works ([`stop_signal`]).
const HELD: [i32; 4] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP, libc::SIGQUIT];

/// Hold the [`HELD`] signals, but not one that the caller ignores (`nohup`): that one must
/// not stop the helper either.
fn hold_signals() {
    // SAFETY: ignoring a signal has no memory effects. CRIU inherits it: a dump that is
    // given up ends with a failed write (see `Swrk::fail_dump`), not with this signal.
    unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
    let ignored = |signal: i32| {
        // SAFETY: sigaction only fills the zeroed action, which is read after that.
        unsafe {
            let mut now: libc::sigaction = std::mem::zeroed();
            libc::sigaction(signal, std::ptr::null(), &mut now) == 0
                && now.sa_sigaction == libc::SIG_IGN
        }
    };
    let held: Vec<i32> = HELD.into_iter().filter(|s| !ignored(*s)).collect();
    crate::signals::block(&held);
}

/// A descriptor that is readable while one of the [`HELD`] signals waits.
fn stop_signal() -> Result<OwnedFd> {
    // SAFETY: the set is made by sigemptyset; signalfd reads it and gives a new descriptor
    // that nothing else owns, or -1.
    let fd = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        for signal in HELD {
            libc::sigaddset(&mut set, signal);
        }
        libc::signalfd(-1, &set, libc::SFD_CLOEXEC)
    };
    if fd < 0 {
        return Err(Error::io(
            "cannot watch for signals",
            &std::io::Error::last_os_error(),
            "check the open file limit (`ulimit -n`)",
        ));
    }
    // SAFETY: the descriptor made above.
    Ok(unsafe { OwnedFd::from_raw_fd(fd) })
}

/// An error when one of the [`HELD`] signals has come.
fn check_stopped(name: &str) -> Result<()> {
    // SAFETY: sigpending fills the set, which is only read after that.
    let stopped = unsafe {
        let mut set: libc::sigset_t = std::mem::zeroed();
        libc::sigpending(&mut set) == 0 && HELD.iter().any(|s| libc::sigismember(&set, *s) == 1)
    };
    if !stopped {
        return Ok(());
    }
    Err(Error::new(
        ErrorKind::Runtime,
        format!("cannot checkpoint container {name}"),
        "it was interrupted",
        "try again: the container is as it was, and so is an older checkpoint",
    ))
}

/// An error when the save of container `name` must end now: one of the [`HELD`] signals has
/// come, or its time is over. (CRIU has a watch of its own, see [`Swrk::set_deadline`].)
fn check_time(name: &str, until: Instant) -> Result<()> {
    check_stopped(name)?;
    if Instant::now() < until {
        return Ok(());
    }
    Err(Error::new(
        ErrorKind::Runtime,
        criu::TOO_SLOW,
        format!("the files of container {name} were not written in the time allowed"),
        "give it a longer timeout",
    ))
}

/// The helper's entry point: reports `done` or `failed` on the status channel.
pub fn dump_main(id: &str, json: &str) -> i32 {
    hold_signals();
    let mut status = StatusChannel::take();
    match run(id, json) {
        Ok(()) => {
            status.report(&StatusMessage::Done {
                output: serde_json::Value::Null,
            });
            0
        }
        Err(e) => status.fail(e),
    }
}

/// Removes the staging directory when the dump ends, whatever happened.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Seconds a checkpoint may take when no timeout is given.
pub const DEFAULT_TIMEOUT: u32 = 120;

/// How long the caller waits beyond the helper's own limit before it stops the helper.
pub const MARGIN: Duration = Duration::from_secs(30);

/// How long CRIU and the rest of the dump may take, for a request's `timeout` (seconds; 0:
/// the default).
pub fn limit(timeout: u32) -> Duration {
    Duration::from_secs(u64::from(if timeout > 0 {
        timeout
    } else {
        DEFAULT_TIMEOUT
    }))
}

/// Run `wait` (which returns when the process `pid` has ended) with a watchdog that kills
/// the process after `limit`. Returns what `wait` returned, and whether it was killed.
pub fn run_with_deadline<T>(pid: u32, limit: Duration, wait: impl FnOnce() -> T) -> (T, bool) {
    // A pidfd names this process even after it was reaped: no other gets the signal.
    // SAFETY: pidfd_open has no memory arguments; a new descriptor or -1 comes back.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    // SAFETY: a fresh descriptor that nothing else owns.
    let pidfd = (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd as i32) });
    let (done, ended) = std::sync::mpsc::channel::<()>();
    let watchdog = std::thread::spawn(move || {
        let late = matches!(
            ended.recv_timeout(limit),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        if late && let Some(pidfd) = &pidfd {
            // SAFETY: a signal through a pidfd we own; no memory arguments but a null info.
            unsafe {
                libc::syscall(
                    libc::SYS_pidfd_send_signal,
                    pidfd.as_raw_fd(),
                    libc::SIGKILL,
                    std::ptr::null::<libc::siginfo_t>(),
                    0,
                )
            };
        }
        late
    });
    let out = wait();
    drop(done);
    (out, watchdog.join().unwrap_or(false))
}

/// The CRIU dump log still staged by a stopped helper, as a bounded excerpt for the
/// failure report. Read it before [`clean_after_helper`] removes the work folder:
/// afterwards the log is gone. Returns `Ok("")` when the file exists and is empty,
/// or `Err` when the data directory or log file cannot be read.
pub fn staged_dump_log(id: &str) -> std::result::Result<String, String> {
    let dirs = paths::dirs().map_err(|err| format!("could not resolve data dirs: {err}"))?;
    let log = super::work_path(&dirs, id).join(archive::DUMP_LOG);
    criu::read_log_excerpt(&log).map_err(|err| format!("could not read {}: {err}", log.display()))
}

/// After a helper that did not clean up (stopped at its deadline, or killed): thaw the
/// container (or freeze it again when it is paused), and remove the half-written archive and
/// the work folder.
pub fn clean_after_helper(id: &str, location: &str) {
    let Ok(dirs) = paths::dirs() else { return };
    // The helper is gone, so another command holds the lock, if one does. It puts the freezer
    // right itself (`wait_for_save`), and a new save starts afresh. A `stop` that waited for
    // the helper has the lock for a moment only.
    let deadline = Instant::now() + Duration::from_secs(2);
    let _lock = loop {
        match super::try_lock(&dirs, id) {
            Ok(Some(lock)) => break lock,
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) | Err(_) => return,
        }
    };
    settle(&dirs, id);
    let _ = std::fs::remove_file(format!("{location}.part"));
    let _ = std::fs::remove_dir_all(super::work_path(&dirs, id));
    record::settle(&dirs, id);
}

/// Put the freezer as the container's state says. Only for the holder of the checkpoint lock,
/// after a save that may have been killed.
pub fn settle(dirs: &paths::Dirs, id: &str) {
    if let Ok(st) = state::read_state(dirs, id)
        && let Some(cgroup) = &st.cgroup
    {
        // The next command that gets the lock tries again.
        let _ = settle_group(Path::new(cgroup), st.paused);
    }
}

/// Freeze the group when the container is `paused`, else thaw it. CRIU thaws the group while
/// it works, and freezes it again only when it ends in order: a CRIU that crashed or was
/// killed leaves a paused container running. A helper killed in the middle of a freeze leaves
/// `cgroup.freeze` at 1 before the kernel says `frozen 1`: both must be right.
fn settle_group(cgroup: &Path, paused: bool) -> std::io::Result<()> {
    let asked =
        std::fs::read_to_string(cgroup.join("cgroup.freeze")).is_ok_and(|v| v.trim() == "1");
    match freezer::frozen(cgroup) {
        // The container has ended, and its group went with it.
        None => Ok(()),
        Some(frozen) if frozen == paused && asked == paused => Ok(()),
        Some(_) => freezer::set(cgroup, paused, freezer::LIMIT),
    }
}

/// Thaws the container when the dump ends, if this helper froze it.
struct Frozen(Option<PathBuf>);

impl Frozen {
    fn thaw(&mut self) -> Result<()> {
        if let Some(dir) = self.0.take() {
            freezer::set(&dir, false, freezer::LIMIT).map_err(|e| {
                Error::io(
                    "cannot thaw the container after its checkpoint",
                    &e,
                    format!("write 0 to {}/cgroup.freeze", dir.display()),
                )
            })?;
        }
        Ok(())
    }
}

impl Drop for Frozen {
    fn drop(&mut self) {
        let _ = self.thaw();
    }
}

/// Freeze the container at a moment when CRIU can stop each of its threads: none waits in
/// `vfork` (see [`freezer::in_vfork`]). That wait is short, so let the container run on for a
/// moment and freeze it again, for at most `limit`.
fn freeze(cgroup: &Path, name: &str, limit: Duration) -> Result<Frozen> {
    let started = std::time::Instant::now();
    let mut pause = Duration::from_millis(1);
    loop {
        freezer::set(cgroup, true, freezer::LIMIT)
            .map_err(|e| Error::io(format!("cannot freeze container {name}"), &e, "try again"))?;
        let mut frozen = Frozen(Some(cgroup.to_path_buf()));
        if !waits_in_vfork(cgroup, name)? {
            return Ok(frozen);
        }
        frozen.thaw()?;
        if started.elapsed() >= limit {
            return Err(in_vfork(name, "try again"));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(20));
    }
}

fn waits_in_vfork(cgroup: &Path, name: &str) -> Result<bool> {
    freezer::in_vfork(cgroup).map_err(|e| {
        Error::io(
            format!("cannot read the processes of container {name}"),
            &e,
            "check that the container is still running",
        )
    })
}

/// Why CRIU cannot save the container as it is frozen now.
fn in_vfork(name: &str, fix: &str) -> Error {
    Error::new(
        ErrorKind::Conflict,
        format!("cannot checkpoint container {name}"),
        "one of its processes waits for a child that has not started its program yet (vfork)",
        fix,
    )
}

/// The run of the container that is saved.
struct Running {
    pid: u32,
    /// Readable once the process `pid` has ended.
    process: OwnedFd,
    cgroup: PathBuf,
    paused: bool,
}

impl Running {
    /// Whether it has ended, or does so in a moment: its last processes can still be on
    /// their way when CRIU misses the first one.
    fn ended(&self) -> bool {
        let mut watch = libc::pollfd {
            fd: self.process.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: one pollfd, which lives for the call.
        unsafe { libc::poll(&mut watch, 1, 200) == 1 }
    }
}

fn run(id: &str, json: &str) -> Result<()> {
    let started = Instant::now();
    crate::id::check(id)?;
    let dirs = paths::dirs()?;
    let request: DumpRequest = serde_json::from_str(json).map_err(|e| {
        Error::new(
            ErrorKind::Internal,
            "cannot read a checkpoint request",
            e.to_string(),
            "report this bug",
        )
    })?;
    let spec = state::read_config(&dirs, id)?;
    let Some(_lock) = super::try_lock(&dirs, id)? else {
        return Err(Error::new(
            ErrorKind::Conflict,
            format!("cannot checkpoint container {}", spec.name),
            "another podbag command is saving, pausing, stopping or connecting it",
            "try again when that command has ended",
        ));
    };
    // Again: a network can have been connected before the lock was taken, and none can be now.
    let spec = state::read_config(&dirs, id)?;
    let st = state::read_state(&dirs, id)?;
    let (pid, cgroup) = ready(&dirs, &spec, &st)?;
    criu::binary()?;
    let process = rustix::process::Pid::from_raw(pid as i32)
        .ok_or(rustix::io::Errno::SRCH)
        .and_then(|p| rustix::process::pidfd_open(p, rustix::process::PidfdFlags::empty()));
    let running = Running {
        pid,
        process: match process {
            Ok(fd) => fd,
            Err(rustix::io::Errno::SRCH) => return Err(not_running(&spec)),
            Err(e) => {
                return Err(Error::io(
                    format!("cannot watch container {}", spec.name),
                    &e.into(),
                    "check the open file limit (`ulimit -n`)",
                ));
            }
        },
        cgroup,
        paused: st.paused,
    };
    let kept_log = dirs.container_dir(id).join(FAILED_LOG);
    match save(&dirs, &spec, &running, &request, started, &kept_log) {
        // Whatever failed: this is why, and CRIU's log says nothing about it.
        Err(_) if running.ended() => {
            let _ = std::fs::remove_file(&kept_log);
            Err(Error::new(
                ErrorKind::Conflict,
                format!("cannot checkpoint container {}", spec.name),
                "it ended while it was saved",
                "start it, then try again",
            ))
        }
        saved => saved,
    }
}

/// Save the container to the location of `request`. CRIU's log of a failed dump goes to
/// `kept_log`.
fn save(
    dirs: &paths::Dirs,
    spec: &ContainerSpec,
    running: &Running,
    request: &DumpRequest,
    started: Instant,
    kept_log: &Path,
) -> Result<()> {
    let (id, pid, cgroup) = (spec.id.as_str(), running.pid, running.cgroup.as_path());
    let Rootfs::Overlay { upper, lower, .. } = &spec.rootfs else {
        unreachable!("supported() refuses a folder rootfs");
    };
    let until = started + limit(request.timeout);
    let check = || check_time(&spec.name, until);

    // 2. The staging directory.
    let work = super::work_path(dirs, id);
    let _ = std::fs::remove_dir_all(&work);
    let out = Path::new(&request.location);
    let own = out == super::archive_path(dirs, id);
    // What a crash of the host left of the container's own archive: this helper has the
    // lock, so nobody writes it.
    if own {
        let _ = std::fs::remove_file(format!("{}.part", request.location));
        record::settle(dirs, id);
    }
    let staging = Staging(work);
    let io_fail = |what: &str| {
        let what = what.to_string();
        move |e: std::io::Error| Error::io(what.clone(), &e, "check the free disk space")
    };
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&staging.0)
            .map_err(io_fail("cannot make the checkpoint's work folder"))?;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(staging.0.join(archive::CHECKPOINT_DIR))
            .map_err(io_fail("cannot make the checkpoint's work folder"))?;
    }

    let label = spec.security.mount_label.as_deref();
    criu::labelled_log(&staging.0.join(archive::DUMP_LOG), label)?;

    // 3. What the restore needs: stdio, external mounts, namespaces.
    let gone = |e: std::io::Error| {
        Error::io(
            format!("cannot read the processes of container {}", spec.name),
            &e,
            "check that the container is still running",
        )
    };
    let descriptors = (0..3)
        .map(|n| {
            std::fs::read_link(format!("/proc/{pid}/fd/{n}"))
                .map(|p| p.to_string_lossy().into_owned())
                .map_err(gone)
        })
        .collect::<Result<Vec<String>>>()?;
    let theirs = std::fs::read_to_string(format!("/proc/{pid}/mountinfo")).map_err(gone)?;
    let ours = std::fs::read_to_string("/proc/self/mountinfo").map_err(gone)?;
    // Image volumes come from the new container's settings at a restore, as binds.
    let images: Vec<&str> = spec
        .mounts
        .iter()
        .filter(|m| matches!(m.source, MountSource::Image { .. }))
        .map(|m| m.target.as_str())
        .collect();
    let externals: Vec<ExternalMount> =
        mounts::externals(&mounts::parse(&theirs), &mounts::parse(&ours), &images)?
            .into_iter()
            .map(|(key, source)| ExternalMount {
                from_spec: spec.mounts.iter().any(|m| m.target == key)
                    || spec.devices.iter().any(|d| d.container == key),
                dir: if source.is_empty() {
                    std::fs::metadata(format!("/proc/{pid}/root{key}"))
                } else {
                    std::fs::metadata(&source)
                }
                .is_ok_and(|m| m.is_dir()),
                key,
                source,
            })
            .collect();
    let namespaces = Namespaces::of(spec);
    // A pod's network namespace, or the container's own: CRIU must not save its links and
    // addresses, which come from outside. (The host's is CRIU's own too.)
    let net_inode = match (&spec.namespaces.net, namespaces.net) {
        (Namespace::Join { path }, _) => Some(path.clone()),
        (_, Kind::Own) => Some(format!("/proc/{pid}/ns/net")),
        _ => None,
    }
    .map(|path| rustix::fs::stat(path.as_str()).map(|s| s.st_ino))
    .transpose()
    .map_err(|e| gone(e.into()))?;
    let networks = addresses(dirs, spec)?;

    // 4. Freeze. A paused container is frozen already, unless a save of it was killed. (A
    // killed save can also leave a running container frozen: this one thaws it.)
    check()?;
    let stay_paused = || {
        settle_group(cgroup, true).map_err(|e| {
            Error::io(
                format!("cannot keep container {} paused", spec.name),
                &e,
                "run `podbag unpause`, then `podbag pause`",
            )
        })
    };
    let mut frozen = if running.paused {
        stay_paused()?;
        if waits_in_vfork(cgroup, &spec.name)? {
            return Err(in_vfork(&spec.name, "unpause the container, and try again"));
        }
        Frozen(None)
    } else {
        let left = until.saturating_duration_since(Instant::now());
        freeze(cgroup, &spec.name, left.min(freezer::LIMIT))?
    };

    // 5. CRIU's dump.
    let open_dir = |p: &Path| {
        std::fs::File::open(p).map_err(io_fail("cannot open the checkpoint's work folder"))
    };
    let images = open_dir(&staging.0.join(archive::CHECKPOINT_DIR))?;
    let work_dir = open_dir(&staging.0)?;
    let opts = CriuOpts {
        images_dir_fd: images.as_raw_fd(),
        work_dir_fd: Some(work_dir.as_raw_fd()),
        log_file: Some(archive::DUMP_LOG.to_string()),
        log_level: Some(4),
        pid: Some(pid as i32),
        leave_running: Some(true),
        manage_cgroups: Some(true),
        manage_cgroups_mode: Some(CriuCgMode::Soft as i32),
        freeze_cgroup: Some(cgroup.display().to_string()),
        ext_mnt: externals
            .iter()
            .map(|m| ExtMountMap {
                key: m.key.clone(),
                val: m.key.clone(),
            })
            .collect(),
        external: net_inode
            .map(|ino| format!("net[{ino}]:extRootNetNS"))
            .into_iter()
            .collect(),
        tcp_established: Some(true),
        network_lock: Some(CriuNetworkLockMethod::Skip as i32),
        file_locks: Some(true),
        orphan_pts_master: Some(spec.tty),
        timeout: (request.timeout > 0).then_some(request.timeout),
        ..Default::default()
    };
    let mut swrk = Swrk::start(Spawn {
        parent: crate::linux::Parent::Caller,
        cgroup: None,
        inherit: Vec::new(),
    })?;
    swrk.set_deadline(until);
    swrk.stop_on(stop_signal()?);
    let dumped = swrk.call(
        &CriuReq {
            r#type: CriuReqType::Dump as i32,
            opts: Some(opts),
            ..Default::default()
        },
        &staging.0.join(archive::DUMP_LOG),
        &mut |_, _| Ok(()),
    );
    swrk.end();
    if running.paused {
        stay_paused()?;
    }
    check_stopped(&spec.name)?;
    if let Err(e) = dumped {
        // The staging directory goes with its log: keep that one for the user.
        let kept = std::fs::rename(staging.0.join(archive::DUMP_LOG), kept_log).is_ok();
        return Err(explained(e, spec, kept.then_some(kept_log)));
    }
    let _ = std::fs::remove_file(kept_log);

    // 6. The container's log so far.
    if let Some(log) = spec.cri_log.as_deref().filter(|l| Path::new(l).is_file()) {
        std::fs::copy(log, staging.0.join(archive::LOG_FILE))
            .map_err(io_fail("cannot copy the container's log"))?;
    }

    // 7. The changes of its root filesystem.
    let diff = std::fs::File::create(staging.0.join(archive::ROOTFS_DIFF))
        .map_err(io_fail("cannot write the root filesystem's changes"))?;
    let mut diff = std::io::BufWriter::new(archive::Checked {
        out: diff,
        check: &check,
    });
    let deleted = crate::build::layer::write_diff(
        Path::new(upper),
        Path::new(&format!("/proc/{pid}/root")),
        Path::new(lower),
        crate::build::layer::XattrSpace::Trusted,
        &mut diff,
    )
    .and_then(|d| std::io::Write::flush(&mut diff).map(|()| d))
    .map_err(|e| {
        let failed = io_fail("cannot write the root filesystem's changes");
        check().err().unwrap_or_else(|| failed(e))
    })?;
    drop(diff);
    if !deleted.is_empty() {
        write_json(&staging.0.join(archive::DELETED_FILES), &deleted)?;
    }

    // 8. Thaw.
    frozen.thaw()?;
    check()?;

    // 9. The metadata.
    let saved_ns = crate::cri::records::now_ns();
    let config = ConfigDump {
        id: id.to_string(),
        name: spec.name.clone(),
        rootfs_image: request.rootfs_image.clone(),
        rootfs_image_ref: request.rootfs_image_ref.clone(),
        rootfs_image_name: spec.image_name.clone().unwrap_or_default(),
        runtime: "podbag".to_string(),
        created_time: archive::time_of(request.created_ns),
        checkpointed_time: archive::time_of(saved_ns),
        restored_time: archive::ZERO_TIME.to_string(),
        restored: false,
    };
    write_json(&staging.0.join(archive::CONFIG_DUMP), &config)?;
    write_json(
        &staging.0.join(archive::SPEC_DUMP),
        &archive::spec_dump(spec, &request.annotations),
    )?;
    let podbag = PodbagDump {
        version: 1,
        tty: spec.tty,
        descriptors,
        namespaces,
        mounts: externals,
        networks,
    };
    write_json(&staging.0.join(archive::PODBAG_DUMP), &podbag)?;

    // 10. The archive. The container's own one gets a record.
    if !own {
        return archive::write(&staging.0, out, &check);
    }
    let criu = criu::logged_version(&staging.0.join(archive::DUMP_LOG));
    let kernel = rustix::system::uname()
        .release()
        .to_string_lossy()
        .into_owned();
    let written = archive::write_then(&staging.0, out, &check, &|archive| {
        let record = Record {
            saved: u64::try_from(saved_ns / 1_000_000_000).unwrap_or(0),
            image: config.rootfs_image_name.clone(),
            criu: criu.clone(),
            kernel: kernel.clone(),
            archive: Stamp::of(archive),
        };
        record::write_next(dirs, id, &record)
    });
    record::settle(dirs, id);
    written
}

/// CRIU's log of the last dump that failed, in the container's folder.
const FAILED_LOG: &str = "checkpoint.log";

/// A failed dump's error for the user: a known cause in words, or where CRIU's log (`kept`)
/// is now.
fn explained(e: Error, spec: &ContainerSpec, kept: Option<&Path>) -> Error {
    if e.why.contains("External socket is used") {
        return Error::new(
            ErrorKind::Conflict,
            format!("cannot checkpoint container {}", spec.name),
            "a process outside the container is connected to a Unix socket of a process in \
             it: a `podbag exec` session (such as an attached tmux), or a program of the host",
            "end that session or connection, then try again",
        );
    }
    if e.why.contains("ctty inheritance detected") {
        return Error::new(
            ErrorKind::Unsupported,
            format!("cannot checkpoint container {}", spec.name),
            "a shell in it has opened /dev/tty, and CRIU cannot save that while the shell runs \
             a program in the foreground, or runs in tmux or screen. Alpine's `sh` is such a \
             shell",
            "end the program in the foreground, or use `bash` as that shell, then try again",
        );
    }
    match kept {
        // The caller tells a timeout by its words.
        Some(log) if e.what != criu::TOO_SLOW => Error {
            next: format!("see {}", log.display()),
            ..e
        },
        _ => e,
    }
}

/// The container's address on each of its bridge networks, its primary network first.
fn addresses(dirs: &paths::Dirs, spec: &ContainerSpec) -> Result<Vec<NetworkAddress>> {
    let address = |network: &str| {
        crate::network::endpoints(dirs, network)?
            .into_iter()
            .find(|(id, _, _)| *id == spec.id)
            .map(|(_, _, ip)| NetworkAddress {
                network: network.to_string(),
                ipv4: ip.ipv4,
                ipv6: ip.ipv6,
            })
            .ok_or_else(|| {
                Error::new(
                    ErrorKind::Conflict,
                    format!("cannot checkpoint container {}", spec.name),
                    format!("it has no address on its network {network}"),
                    "try again, or restart the container",
                )
            })
    };
    spec.bridge_networks().into_iter().map(address).collect()
}

fn write_json(path: &Path, value: &impl Serialize) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(|e| {
        Error::new(
            ErrorKind::Internal,
            "cannot encode the checkpoint's metadata",
            e.to_string(),
            "report this bug",
        )
    })?;
    std::fs::write(path, bytes).map_err(|e| {
        Error::io(
            format!("cannot write {}", path.display()),
            &e,
            "check the free disk space",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::{Mount, Propagation};

    fn cri_like() -> ContainerSpec {
        let mut spec = crate::spec::spec_fixture();
        spec.rootfs = Rootfs::Overlay {
            lower: "/l".into(),
            upper: "/u".into(),
            work: "/w".into(),
            merged: "/m".into(),
            data: None,
        };
        spec.mounts = vec![Mount {
            source: MountSource::Bind {
                path: "/srv".into(),
                propagation: Propagation::Private,
                shallow_ro: false,
            },
            target: "/data".into(),
            read_only: false,
            copy_up: false,
        }];
        spec
    }

    #[test]
    fn the_watchdog_kills_a_helper_past_its_deadline() {
        let mut child = std::process::Command::new("sleep")
            .arg("600")
            .spawn()
            .unwrap();
        let start = std::time::Instant::now();
        let (status, fired) =
            run_with_deadline(child.id(), Duration::from_millis(200), || child.wait());
        assert!(fired);
        assert!(!status.unwrap().success());
        assert!(start.elapsed() < Duration::from_secs(5));
        // In time: no signal.
        let mut quick = std::process::Command::new("true").spawn().unwrap();
        let (status, fired) =
            run_with_deadline(quick.id(), Duration::from_secs(10), || quick.wait());
        assert!(!fired);
        assert!(status.unwrap().success());
    }

    /// A process in a cgroup of its own, in `vfork`: its child starts no program for a while.
    struct InVfork {
        cgroup: PathBuf,
        pid: libc::pid_t,
    }

    impl InVfork {
        fn start(name: &str, wait: Duration) -> std::io::Result<InVfork> {
            use std::io::{Error, Write};
            let cgroup = Path::new(crate::cgroup::ROOT)
                .join(format!("podbag-test-{name}-{}", std::process::id()));
            let wait = libc::timespec {
                tv_sec: wait.as_secs() as libc::time_t,
                tv_nsec: wait.subsec_nanos().into(),
            };
            let (go, mut tell) = std::io::pipe()?;
            // SAFETY: the child and its own child make only system calls, and never return.
            let pid = unsafe { libc::fork() };
            if pid == 0 {
                // SAFETY: as above; the pointers are to values that live on this stack.
                unsafe {
                    // Not before this process is in its cgroup.
                    let mut byte = 0u8;
                    libc::read(go.as_raw_fd(), (&raw mut byte).cast(), 1);
                    let flags = libc::CLONE_VFORK | libc::SIGCHLD;
                    if libc::syscall(libc::SYS_clone, flags, 0, 0, 0, 0) == 0 {
                        libc::nanosleep(&wait, std::ptr::null_mut());
                        libc::_exit(0);
                    }
                    loop {
                        libc::pause();
                    }
                }
            }
            if pid < 0 {
                return Err(Error::last_os_error());
            }
            let started = InVfork { cgroup, pid };
            std::fs::create_dir(&started.cgroup)?;
            std::fs::write(started.cgroup.join("cgroup.procs"), pid.to_string())?;
            tell.write_all(b"1")?;
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            // Not `in_vfork`: that is for a frozen group, and this process still runs.
            let stat = format!("/proc/{pid}/stat");
            while !std::fs::read_to_string(&stat)?.contains(") D ") {
                if std::time::Instant::now() >= deadline {
                    return Err(Error::other("the process did not get to vfork"));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Ok(started)
        }
    }

    impl Drop for InVfork {
        fn drop(&mut self) {
            // SAFETY: signals and waits for the child this value started, once.
            unsafe {
                libc::kill(self.pid, libc::SIGKILL);
                libc::waitpid(self.pid, std::ptr::null_mut(), 0);
            }
            // Its own child can still be there.
            if let Err(e) = std::fs::write(self.cgroup.join("cgroup.kill"), "1") {
                eprintln!("cannot kill {}: {e}", self.cgroup.display());
            }
            for _ in 0..500 {
                if std::fs::remove_dir(&self.cgroup).is_ok() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            eprintln!("cannot remove {}", self.cgroup.display());
        }
    }

    #[test]
    #[ignore = "needs root: dev/root-lib-tests.sh"]
    fn a_freeze_waits_until_no_process_is_in_vfork_as_root() -> Result<()> {
        let io = |e: std::io::Error| Error::io("cannot test the freezer", &e, "run it as root");
        let wait = Duration::from_millis(200);
        let test = InVfork::start("vfork", wait).map_err(io)?;
        // Frozen now, it stays in vfork for good: its child cannot go on.
        freezer::set(&test.cgroup, true, freezer::LIMIT).map_err(io)?;
        std::thread::sleep(wait * 2);
        assert!(freezer::in_vfork(&test.cgroup).map_err(io)?);
        freezer::set(&test.cgroup, false, freezer::LIMIT).map_err(io)?;

        let mut frozen = freeze(&test.cgroup, "web", freezer::LIMIT)?;
        assert_eq!(freezer::frozen(&test.cgroup), Some(true));
        assert!(!freezer::in_vfork(&test.cgroup).map_err(io)?);
        frozen.thaw()?;
        assert_eq!(freezer::frozen(&test.cgroup), Some(false));
        Ok(())
    }

    #[test]
    #[ignore = "needs root: dev/root-lib-tests.sh"]
    fn a_freeze_gives_up_on_a_long_vfork_and_thaws_as_root() -> Result<()> {
        let io = |e: std::io::Error| Error::io("cannot test the freezer", &e, "run it as root");
        let test = InVfork::start("long-vfork", Duration::from_secs(60)).map_err(io)?;
        let started = std::time::Instant::now();
        let Err(e) = freeze(&test.cgroup, "web", Duration::from_millis(100)) else {
            panic!("froze a container that is in vfork");
        };
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(e.kind, ErrorKind::Conflict);
        assert!(e.why.contains("vfork"), "{e}");
        assert_eq!(freezer::frozen(&test.cgroup), Some(false));
        Ok(())
    }

    #[test]
    fn a_failed_dump_says_why_or_where_the_log_is() {
        let spec = cri_like();
        let failed = |what: &str, why: &str| Error::new(ErrorKind::Runtime, what, why, "see /w");
        let log = Path::new("/c/checkpoint.log");
        for (line, words) in [
            (
                "Error (criu/sk-unix.c:927): unix: External socket is used",
                "exec",
            ),
            (
                "tty: ctty inheritance detected sid/pgrp 1, no PTY",
                "/dev/tty",
            ),
        ] {
            let e = explained(failed("CRIU failed", line), &spec, Some(log));
            assert!(e.why.contains(words), "{e:?}");
        }
        let e = explained(failed("CRIU failed", "Error: other"), &spec, Some(log));
        assert_eq!(
            (e.why.as_str(), e.next.as_str()),
            ("Error: other", "see /c/checkpoint.log")
        );
        // The caller looks for these words.
        let late = failed(criu::TOO_SLOW, "late");
        assert_eq!(explained(late, &spec, Some(log)).next, "see /w");
    }

    #[test]
    fn a_helper_killed_mid_freeze_leaves_no_freeze_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let cg = tmp.path();
        // The freeze was asked for, and the kernel has not finished it.
        std::fs::write(cg.join("cgroup.freeze"), "1\n").unwrap();
        std::fs::write(cg.join("cgroup.events"), "populated 1\nfrozen 0\n").unwrap();
        settle_group(cg, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(cg.join("cgroup.freeze")).unwrap(),
            "0"
        );
    }

    #[test]
    fn a_save_ends_when_its_time_is_over() {
        let now = Instant::now();
        assert!(check_time("web", now + Duration::from_secs(60)).is_ok());
        let e = check_time("web", now).unwrap_err();
        // The caller tells a timeout by these words.
        assert_eq!(e.what, criu::TOO_SLOW);
    }

    #[test]
    fn a_paused_container_is_frozen_again() {
        let tmp = tempfile::tempdir().unwrap();
        let cg = tmp.path();
        // Its group is gone: the container has ended.
        settle_group(cg, true).unwrap();
        assert!(!cg.join("cgroup.freeze").exists());
        // A CRIU that was killed left it running. A thread plays the kernel, as below.
        std::fs::write(cg.join("cgroup.freeze"), "0").unwrap();
        std::fs::write(cg.join("cgroup.events"), "populated 1\nfrozen 0\n").unwrap();
        let (events, next) = (cg.join("cgroup.events"), cg.join("next"));
        let flip = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            std::fs::write(&next, "populated 1\nfrozen 1\n").unwrap();
            std::fs::rename(next, events).unwrap();
        });
        settle_group(cg, true).unwrap();
        flip.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(cg.join("cgroup.freeze")).unwrap(),
            "1"
        );
    }

    #[test]
    fn a_timed_out_checkpoint_thaws_unless_paused() {
        let tmp = tempfile::tempdir().unwrap();
        let cg = tmp.path();
        // A fake frozen group. Paused by the user: it stays frozen.
        std::fs::write(cg.join("cgroup.freeze"), "1").unwrap();
        std::fs::write(cg.join("cgroup.events"), "populated 1\nfrozen 1\n").unwrap();
        settle_group(cg, true).unwrap();
        assert_eq!(
            std::fs::read_to_string(cg.join("cgroup.freeze")).unwrap(),
            "1"
        );
        // Not paused: thawed. A thread flips cgroup.events as the kernel would: at once
        // (a write in place shows an empty file for a moment).
        let (events, next) = (cg.join("cgroup.events"), cg.join("next"));
        let flip = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            std::fs::write(&next, "populated 1\nfrozen 0\n").unwrap();
            std::fs::rename(next, events).unwrap();
        });
        settle_group(cg, false).unwrap();
        flip.join().unwrap();
        assert_eq!(
            std::fs::read_to_string(cg.join("cgroup.freeze")).unwrap(),
            "0"
        );
    }

    #[test]
    fn supported_refuses_what_criu_cannot_restore() {
        assert!(supported(&cri_like(), false).is_ok());
        let refused = |change: &dyn Fn(&mut ContainerSpec), rootless: bool| {
            let mut spec = cri_like();
            change(&mut spec);
            supported(&spec, rootless).map_err(|e| e.kind)
        };
        let no = Err(ErrorKind::Unsupported);
        assert_eq!(refused(&|_| {}, true), no);
        assert_eq!(
            refused(&|s| s.rootfs = Rootfs::Dir { path: "/r".into() }, false),
            no
        );
        assert_eq!(
            refused(
                &|s| s.namespaces.pid = Namespace::Join {
                    path: "/proc/1/ns/pid".into()
                },
                false
            ),
            no
        );
        assert_eq!(refused(&|s| s.namespaces.pid = Namespace::Host, false), no);
        assert_eq!(
            refused(&|s| s.stdin_fifo = Some("/x/stdin".into()), false),
            no
        );
        assert_eq!(refused(&|s| s.interactive = true, false), no);
        assert_eq!(
            refused(&|s| s.gpu_requests = vec!["all".parse().unwrap()], false),
            no
        );
        assert_eq!(
            refused(
                &|s| s.mounts[0].source = MountSource::Bind {
                    path: "/srv".into(),
                    propagation: Propagation::HostToContainer,
                    shallow_ro: false,
                },
                false
            ),
            no
        );
        assert_eq!(
            refused(
                &|s| s.mounts[0].source = MountSource::Driver {
                    name: "v".into(),
                    driver: "d".into(),
                },
                false
            ),
            no
        );
        // An image volume is external: it comes from the new container at a restore.
        assert!(
            refused(
                &|s| s.mounts[0].source = MountSource::Image {
                    digest: "sha256:1".into(),
                    lower: "/l".into(),
                    data: None,
                    stage: "/s".into(),
                    sub_path: String::new(),
                },
                false
            )
            .is_ok()
        );
        // A pod with a user namespace of its own.
        assert_eq!(
            refused(
                &|s| s.namespaces.user = Some("/run/podbag/cri/ns/p/user".into()),
                false
            ),
            no
        );
        // A container of an OCI runtime handler: the error names the handler.
        let mut oci = cri_like();
        oci.oci = Some(crate::spec::OciRuntime {
            handler: "runc".into(),
            path: "/usr/sbin/runc".into(),
            root: "/run/x".into(),
            args: Vec::new(),
            cgroups_path: String::new(),
            systemd_cgroup: false,
        });
        let err = supported(&oci, false).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Unsupported);
        assert!(err.why.contains("\"runc\""), "{err:?}");
        // A terminal with input is the terminal's: it can be checkpointed.
        assert!(
            refused(
                &|s| {
                    s.interactive = true;
                    s.tty = true;
                },
                false
            )
            .is_ok()
        );
    }
}
