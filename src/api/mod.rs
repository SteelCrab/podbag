//! The Docker Engine API service: `podbag system service`.
//!
//! Each API connection runs on a thread. Requests use the same state files and locks as
//! the CLI. The optional BuildKit upgrades relay streams to a private worker using an
//! async runtime for each tunnel. The service can exit when idle and start on demand
//! through systemd socket activation.

pub mod build;
#[cfg(target_os = "linux")]
mod buildkit;
pub mod containers;
pub mod create;
pub mod docker;
pub mod events;
pub mod exec;
pub mod http;
pub mod images;
pub mod manage;
pub mod objects;
pub mod router;
pub mod shapes;
pub mod stream;
pub mod system;

use crate::paths::Dirs;
use crate::{Error, ErrorKind, Result};
use http::{HttpError, write_head};
use router::{Ctx, Reply};
use std::io::{BufReader, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A keep-alive connection that sends no request for this long is closed.
const KEEPALIVE_IDLE: Duration = Duration::from_secs(60);

/// The requests being answered now, without the event streams. The macOS VM sleeps only
/// when there are none (see `vm::agent`): an app that only watches the events is not work.
static WORKING: AtomicUsize = AtomicUsize::new(0);

/// How many requests are being answered now, without the event streams.
pub fn working() -> usize {
    WORKING.load(Ordering::SeqCst)
}

/// One request being answered, counted in a counter while it lives.
struct Working(&'static AtomicUsize);

impl Working {
    /// Counted, unless the request only watches.
    fn start(req: &http::Request, counter: &'static AtomicUsize) -> Option<Working> {
        if watches_only(req) {
            return None;
        }
        counter.fetch_add(1, Ordering::SeqCst);
        Some(Working(counter))
    }
}

impl Drop for Working {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// `GET /events`: a stream that a client holds open while it waits for what happens.
fn watches_only(req: &http::Request) -> bool {
    req.method == "GET" && router::strip_version(&req.path) == "/events"
}

fn observing(req: &http::Request) -> bool {
    watches_only(req)
        || (crate::client::observation_path(&req.method, router::strip_version(&req.path))
            && req.header(crate::client::OBSERVE_HEADER) == Some("1"))
}

pub struct ServeOptions {
    pub socket: PathBuf,
    /// End after this long without an open connection; None: run until killed.
    pub timeout: Option<Duration>,
    /// On-demand engine: count operations, allowing observation streams during idle.
    pub sleep_when_idle: bool,
    /// The listening socket from systemd socket activation.
    pub activated: Option<OwnedFd>,
    /// Enable managed BuildKit for Docker Buildx and HTTP v2 builds.
    pub managed_buildkit: bool,
}

/// `<runtime>/docker.sock`: `$XDG_RUNTIME_DIR/podbag/docker.sock` rootless,
/// `/run/podbag/docker.sock` as root.
pub fn default_socket(dirs: &Dirs) -> PathBuf {
    dirs.runtime.join("docker.sock")
}

#[cfg(target_os = "linux")]
pub fn standby_path(socket: &Path) -> PathBuf {
    socket_sidecar(socket, ".standby")
}

#[cfg(target_os = "linux")]
pub fn activity_path(socket: &Path) -> PathBuf {
    socket_sidecar(socket, ".activity")
}

#[cfg(target_os = "linux")]
fn socket_sidecar(socket: &Path, suffix: &str) -> PathBuf {
    let mut path = socket.as_os_str().to_owned();
    path.push(suffix);
    path.into()
}

/// The socket systemd passed (`LISTEN_PID` is this process, `LISTEN_FDS` is 1: fd 3).
/// The variables are removed so that helpers do not see them. Call it before any thread.
pub fn activation_listener() -> Option<OwnedFd> {
    let pid: u32 = std::env::var("LISTEN_PID").ok()?.trim().parse().ok()?;
    if pid != std::process::id() || std::env::var("LISTEN_FDS").ok()?.trim() != "1" {
        return None;
    }
    // SAFETY: called before the service starts threads; nothing else reads the environment.
    unsafe {
        std::env::remove_var("LISTEN_PID");
        std::env::remove_var("LISTEN_FDS");
        std::env::remove_var("LISTEN_FDNAMES");
    }
    // SAFETY: fd 3 is the listening socket systemd passed; we take ownership of it.
    unsafe {
        libc::fcntl(3, libc::F_SETFD, libc::FD_CLOEXEC);
        Some(OwnedFd::from_raw_fd(3))
    }
}

/// systemd units that start the service on the first connection to `socket`.
pub fn units(socket: &Path, exe: &Path, rootless: bool) -> String {
    let mode = if rootless { "0600" } else { "0660" };
    let (dir, ctl, target) = if rootless {
        (
            "~/.config/systemd/user",
            "systemctl --user",
            "default.target",
        )
    } else {
        ("/etc/systemd/system", "sudo systemctl", "multi-user.target")
    };
    format!(
        "# {dir}/podbag.socket\n\
         [Unit]\nDescription=podbag Docker API socket\n\n\
         [Socket]\nListenStream={socket}\nSocketMode={mode}\n\n\
         [Install]\nWantedBy=sockets.target\n\n\
         # {dir}/podbag.service\n\
         [Unit]\nDescription=podbag Docker API (exits when idle)\nRequires=podbag.socket\nAfter=podbag.socket\n\n\
         [Service]\nExecStart={exe} system service\n\
         # Containers started through the service keep running when it stops.\n\
         KillMode=process\n\n\
         [Install]\nWantedBy={target}\n\n\
         # Then:\n#   {ctl} daemon-reload && {ctl} enable --now podbag.socket\n\
         #   export DOCKER_HOST=unix://{socket}\n",
        socket = socket.display(),
        exe = exe.display(),
    )
}

/// Open connections or active requests, and when the last one ended.
struct Activity(Mutex<ActivityState>);

struct ActivityState {
    count: usize,
    last: Instant,
    closing: bool,
}

impl Activity {
    fn new() -> Self {
        Activity(Mutex::new(ActivityState {
            count: 0,
            last: Instant::now(),
            closing: false,
        }))
    }

    fn open(&self) -> Option<Active<'_>> {
        self.opened().then(|| Active(self))
    }

    fn opened(&self) -> bool {
        let mut a = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if a.closing {
            return false;
        }
        a.count += 1;
        true
    }

    fn closed(&self) {
        let mut a = self.0.lock().unwrap_or_else(|p| p.into_inner());
        a.count -= 1;
        a.last = Instant::now();
    }

    fn idle_for(&self) -> Duration {
        let a = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if a.count > 0 {
            Duration::ZERO
        } else {
            a.last.elapsed()
        }
    }

    #[cfg(target_os = "linux")]
    fn close_if_idle(&self, timeout: Duration) -> bool {
        let mut a = self.0.lock().unwrap_or_else(|p| p.into_inner());
        if a.count > 0 || a.last.elapsed() < timeout {
            return false;
        }
        a.closing = true;
        true
    }

    #[cfg(target_os = "linux")]
    fn keep_awake(&self) {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).last = Instant::now();
    }
}

struct Active<'a>(&'a Activity);

impl Drop for Active<'_> {
    fn drop(&mut self) {
        self.0.closed();
    }
}

/// After an upgrade, how long an old service waits without a connection before it ends.
const REPLACED_GRACE: Duration = Duration::from_secs(2);

/// Serve until killed or idle. An on-demand service also exits after its program was
/// replaced and its current work finishes, so the next command starts the new program.
pub fn serve(opts: ServeOptions) -> Result<()> {
    let dirs = crate::paths::dirs()?;
    #[cfg(not(target_os = "linux"))]
    if opts.managed_buildkit {
        return Err(Error::unsupported_os());
    }
    #[cfg(target_os = "linux")]
    let shutdown = opts
        .managed_buildkit
        .then(BuildkitShutdown::install)
        .transpose()?;
    #[cfg(target_os = "linux")]
    let worker = opts
        .managed_buildkit
        .then(|| buildkit::Owner::start(dirs.clone()))
        .transpose()?;
    if crate::swarm::peer::enrolled(&dirs)
        && std::env::var_os("PODBAG_SWARM_EXECUTOR_ONLY").is_none()
        && let Err(e) = crate::swarm::peer::client(&dirs)
    {
        eprintln!("podbag: could not restore Swarm: {e}");
    }
    let on_demand = opts.timeout.is_some() || opts.activated.is_some() || opts.sleep_when_idle;
    let program = on_demand.then(crate::upgrade::ProgramWatch::new).flatten();
    #[cfg(target_os = "linux")]
    let open_lock = |path: &Path| {
        crate::idle::lock_file(path).map_err(|e| {
            Error::io(
                format!("cannot open {}", path.display()),
                &e,
                "check the runtime directory",
            )
        })
    };
    #[cfg(target_os = "linux")]
    let listener_lock = if opts.activated.is_none() {
        let lock = open_lock(&socket_sidecar(&opts.socket, ".listener"))?;
        lock.try_lock().map_err(|e| {
            let error: std::io::Error = e.into();
            if error.kind() == std::io::ErrorKind::WouldBlock {
                return listener_busy(&opts.socket);
            }
            Error::io(
                format!("cannot own {}", opts.socket.display()),
                &error,
                "check whether another podbag service is running",
            )
        })?;
        Some(lock)
    } else {
        None
    };
    #[cfg(target_os = "linux")]
    let idle_lock = opts
        .sleep_when_idle
        .then(|| open_lock(&activity_path(&opts.socket)))
        .transpose()?;
    let (listener, owned_path) = match opts.activated {
        Some(fd) => (UnixListener::from(fd), None),
        None => (bind(&opts.socket)?, Some(opts.socket.clone())),
    };
    listener
        .set_nonblocking(true)
        .map_err(|e| Error::io("cannot set up the API socket", &e, "report this bug"))?;
    #[cfg(target_os = "linux")]
    let _ = std::fs::remove_file(standby_path(&opts.socket));
    let ctx = Ctx::new(dirs);
    #[cfg(target_os = "linux")]
    let ctx = {
        let mut ctx = ctx;
        ctx.buildkit = worker.as_ref().map(buildkit::Owner::client);
        ctx
    };
    let ctx = Arc::new(ctx);
    let activity = Arc::new(Activity::new());
    let requests = opts.sleep_when_idle.then(|| Arc::new(Activity::new()));
    // Containers this service starts must not get a Ctrl+C or hangup meant for it.
    crate::helper::helpers_in_own_group();
    crate::helper::raise_descriptor_limit();
    let result = loop {
        #[cfg(target_os = "linux")]
        if shutdown
            .as_ref()
            .is_some_and(|shutdown| wait_readable(shutdown.read.as_raw_fd(), 0))
        {
            break Ok(());
        }
        if wait_readable(listener.as_raw_fd(), 250) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let (ctx, connections, requests) =
                        (ctx.clone(), activity.clone(), requests.clone());
                    let counted = requests.is_none() && activity.opened();
                    let worker = std::thread::Builder::new().spawn(move || {
                        let _connection = counted.then(|| Active(&connections));
                        serve_connection(stream, &ctx, requests.as_deref());
                    });
                    if counted && worker.is_err() {
                        activity.closed();
                    }
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                    ) => {}
                Err(e)
                    if matches!(
                        e.raw_os_error(),
                        Some(
                            libc::EMFILE
                                | libc::ENFILE
                                | libc::ENOBUFS
                                | libc::ENOMEM
                                | libc::ECONNABORTED
                        )
                    ) =>
                {
                    // Out of descriptors or memory for now: the connection waits in the
                    // backlog until others close.
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e) => {
                    break Err(Error::io(
                        "cannot accept API connections",
                        &e,
                        "restart the service",
                    ));
                }
            }
        }
        let idle = requests.as_deref().unwrap_or(&activity).idle_for();
        let timeout = opts.timeout.filter(|&timeout| idle >= timeout);
        let replaced = idle >= REPLACED_GRACE && program.as_ref().is_some_and(|p| p.replaced());
        if (timeout.is_some() || replaced) && !crate::swarm::busy() {
            #[cfg(target_os = "linux")]
            if let (Some(lock), Some(requests), Some(deadline)) = (
                &idle_lock,
                &requests,
                replaced.then_some(REPLACED_GRACE).or(timeout),
            ) {
                if lock.try_lock().is_err() {
                    continue;
                }
                if !replaced && crate::idle::workloads_busy(&ctx.dirs) {
                    requests.keep_awake();
                } else if cli_idle_for(lock) >= deadline && requests.close_if_idle(deadline) {
                    if !replaced {
                        let _ = std::fs::write(standby_path(&opts.socket), []);
                    }
                    break Ok(());
                }
                let _ = lock.unlock();
                continue;
            }
            break Ok(());
        }
    };
    drop(listener);
    if let Some(path) = owned_path {
        let _ = std::fs::remove_file(path);
    }
    #[cfg(target_os = "linux")]
    drop(listener_lock);
    #[cfg(target_os = "linux")]
    if opts.managed_buildkit {
        ctx.http_builds.stop();
    }
    result
}

#[cfg(target_os = "linux")]
fn cli_idle_for(lock: &std::fs::File) -> Duration {
    lock.metadata()
        .and_then(|metadata| metadata.modified())
        .map_or(Duration::MAX, |last| last.elapsed().unwrap_or_default())
}

#[cfg(target_os = "linux")]
#[derive(Default)]
struct HttpBuilds {
    active: Mutex<HttpBuildState>,
    finished: std::sync::Condvar,
}

#[cfg(target_os = "linux")]
#[derive(Default)]
struct HttpBuildState {
    stopping: bool,
    clients: std::collections::HashMap<i32, UnixStream>,
}

#[cfg(target_os = "linux")]
struct HttpBuild<'a> {
    builds: &'a HttpBuilds,
    socket: i32,
}

#[cfg(target_os = "linux")]
impl HttpBuilds {
    fn enter(&self, client: &UnixStream) -> std::io::Result<HttpBuild<'_>> {
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        if active.stopping {
            return Err(std::io::Error::other("the BuildKit service is stopping"));
        }
        let client = client.try_clone()?;
        let socket = client.as_raw_fd();
        active.clients.insert(socket, client);
        Ok(HttpBuild {
            builds: self,
            socket,
        })
    }

    fn stop(&self) {
        let mut active = self.active.lock().unwrap_or_else(|p| p.into_inner());
        active.stopping = true;
        // Unblock both context uploads and writes to clients who stopped reading progress.
        for client in active.clients.values() {
            let _ = client.shutdown(std::net::Shutdown::Both);
        }
        drop(
            self.finished
                .wait_while(active, |active| !active.clients.is_empty())
                .unwrap_or_else(|p| p.into_inner()),
        );
    }

    fn stopping(&self) -> bool {
        self.active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .stopping
    }
}

#[cfg(target_os = "linux")]
impl Drop for HttpBuild<'_> {
    fn drop(&mut self) {
        let mut active = self.builds.active.lock().unwrap_or_else(|p| p.into_inner());
        active.clients.remove(&self.socket);
        self.builds.finished.notify_all();
    }
}

#[cfg(target_os = "linux")]
struct BuildkitShutdown {
    read: OwnedFd,
    _write: OwnedFd,
}

#[cfg(target_os = "linux")]
impl BuildkitShutdown {
    const SIGNALS: [i32; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];

    fn install() -> Result<Self> {
        use rustix::pipe::{PipeFlags, pipe_with};
        let (read, write) =
            pipe_with(PipeFlags::CLOEXEC | PipeFlags::NONBLOCK).map_err(|error| {
                Error::io(
                    "cannot monitor BuildKit service shutdown",
                    &error.into(),
                    "check the process descriptor limit",
                )
            })?;
        crate::signals::notify_pipe(write.as_raw_fd(), &Self::SIGNALS);
        Ok(Self {
            read,
            _write: write,
        })
    }
}

#[cfg(target_os = "linux")]
impl Drop for BuildkitShutdown {
    fn drop(&mut self) {
        crate::signals::restore_default(&Self::SIGNALS);
    }
}

fn wait_readable(fd: i32, millis: i32) -> bool {
    let mut p = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: one valid pollfd.
    unsafe { libc::poll(&mut p, 1, millis) > 0 }
}

/// Listen on `path`: a leftover socket nobody answers on is replaced; a live one, or a
/// path that is not a socket, is an error.
fn bind(path: &Path) -> Result<UnixListener> {
    let fail = |what: String, e: std::io::Error| {
        Error::io(
            what,
            &e,
            "check the runtime directory, or give another socket with --socket",
        )
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| fail(format!("cannot create {}", parent.display()), e))?;
    }
    if let Ok(meta) = std::fs::symlink_metadata(path) {
        use std::os::unix::fs::FileTypeExt;
        if !meta.file_type().is_socket() {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                "cannot start the podbag API service",
                format!("{} exists and is not a socket", path.display()),
                "remove it, or give another socket with --socket",
            ));
        }
        if UnixStream::connect(path).is_ok() {
            return Err(listener_busy(path));
        }
        std::fs::remove_file(path)
            .map_err(|e| fail(format!("cannot remove the stale {}", path.display()), e))?;
    }
    let listener = UnixListener::bind(path)
        .map_err(|e| fail(format!("cannot listen on {}", path.display()), e))?;
    // SAFETY: geteuid has no preconditions.
    let mode = if unsafe { libc::geteuid() } == 0 {
        0o660
    } else {
        0o600
    };
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| fail(format!("cannot set the mode of {}", path.display()), e))?;
    Ok(listener)
}

fn listener_busy(path: &Path) -> Error {
    Error::new(
        ErrorKind::InvalidInput,
        "cannot start the podbag API service",
        format!("another service already listens on {}", path.display()),
        "use that service, stop it, or give another socket with --socket",
    )
}

/// Serve requests on one connection until it closes, streams or is hijacked.
pub(crate) fn handle_connection(stream: UnixStream, ctx: &Ctx) {
    serve_connection(stream, ctx, None);
}

fn serve_connection(stream: UnixStream, ctx: &Ctx, activity: Option<&Activity>) {
    let _ = stream.set_read_timeout(Some(KEEPALIVE_IDLE));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    loop {
        let mut _active = None;
        #[cfg(target_os = "linux")]
        let mut _wsl = None;
        let mut unavailable = None;
        let req = match http::read_request_with(&mut reader, |request| {
            if !observing(request) {
                if let Some(activity) = activity {
                    _active = activity.open();
                    if _active.is_none() {
                        unavailable = Some("Podbag is entering sleep mode".to_string());
                    }
                }
                #[cfg(target_os = "linux")]
                if unavailable.is_none() && crate::wsl::managed_engine() {
                    match crate::wsl::protect_work() {
                        Ok(lease) => _wsl = Some(lease),
                        Err(e) => {
                            unavailable = Some(format!("cannot protect the Podbag request: {e}"))
                        }
                    }
                }
            }
            unavailable.is_some() || router::streams_body(request)
        }) {
            Ok(Some(r)) => r,
            Ok(None) | Err(HttpError::Io(_)) => return,
            Err(HttpError::Bad(why)) => {
                let _ = write_fixed(&mut writer, false, router::message(400, why), &[]);
                return;
            }
        };
        let head_only = req.method == "HEAD";
        if let Some(message) = unavailable {
            let reply = router::message(503, message);
            let _ = write_fixed(
                &mut writer,
                head_only,
                reply,
                &[("Connection", "close".into())],
            );
            return;
        }
        // Until the reply is done (a stream, or a hijacked connection, ends with it).
        let _working = Working::start(&req, &WORKING);
        // Drop any extracted context in the reply before allowing shutdown to finish.
        #[cfg(target_os = "linux")]
        let _build;
        let mut reply = router::route(&req, ctx);
        #[cfg(target_os = "linux")]
        if let Reply::WithManagedBuild(run) = reply {
            _build = match ctx.http_builds.enter(&writer) {
                Ok(build) => build,
                Err(error) => {
                    let reply =
                        router::message(503, format!("cannot start a BuildKit build: {error}"));
                    let _ = write_fixed(
                        &mut writer,
                        head_only,
                        reply,
                        &[("Connection", "close".into())],
                    );
                    return;
                }
            };
            reply = Reply::WithBody(run);
        }
        // A body left unread for its handler: the handler reads it (an empty one when the
        // request gives no length), or it is skipped. What follows it cannot be told from a
        // new request, so the connection then closes.
        let streamed = req.framing != http::Framing::None || matches!(reply, Reply::WithBody(_));
        if streamed {
            if req
                .header("expect")
                .is_some_and(|v| v.eq_ignore_ascii_case("100-continue"))
            {
                let _ = writer.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
            }
            let mut body = http::BodyReader::new(&mut reader, req.framing);
            if let Reply::WithBody(run) = reply {
                reply = run(&mut body);
            }
            // The rest, up to a limit, so that a client still sending reads the reply.
            let _ = std::io::copy(&mut body.take(DRAIN_LIMIT), &mut std::io::sink());
        }
        let mut headers = Vec::new();
        while let Reply::Headed(more, inner) = reply {
            headers.extend(more);
            reply = *inner;
        }
        if streamed {
            headers.push(("Connection", "close".to_string()));
        }
        match reply {
            Reply::Hijack { content_type, run } => {
                let head = router::Upgrade {
                    upgrade: req.wants_upgrade(),
                    content_type,
                };
                let leftover = reader.buffer().to_vec();
                let stream = reader.into_inner();
                let _ = stream.set_read_timeout(None);
                run(stream, leftover, head);
                return;
            }
            Reply::Chunked { content_type, body } => {
                let mut extra = vec![
                    ("Content-Type", content_type.to_string()),
                    ("Transfer-Encoding", "chunked".to_string()),
                    ("Connection", "close".to_string()),
                ];
                extra.extend(headers.into_iter().filter(|(k, _)| *k != "Connection"));
                if write_head(&mut writer, 200, &extra).is_ok() && !head_only {
                    let mut chunks = std::io::BufWriter::with_capacity(
                        64 * 1024,
                        http::ChunkedWriter::new(&mut writer),
                    );
                    if body(&mut chunks).is_ok() && chunks.flush().is_ok() {
                        if let Ok(mut inner) = chunks.into_inner() {
                            let _ = inner.finish();
                        }
                    }
                }
                return;
            }
            Reply::Stream { content_type, body } => {
                let mut extra = vec![
                    ("Content-Type", content_type.to_string()),
                    ("Connection", "close".to_string()),
                ];
                extra.extend(headers.into_iter().filter(|(k, _)| *k != "Connection"));
                if write_head(&mut writer, 200, &extra).is_ok() && !head_only {
                    let _ = body(&mut writer);
                }
                return;
            }
            reply => {
                if write_fixed(&mut writer, head_only, reply, &headers).is_err()
                    || !req.keep_alive()
                    || streamed
                {
                    return;
                }
            }
        }
    }
}

/// How much of an unread request body is skipped before the reply.
const DRAIN_LIMIT: u64 = 1024 * 1024;

/// A reply with a known length, with `headers` too.
fn write_fixed(
    w: &mut impl Write,
    head_only: bool,
    reply: Reply,
    headers: &[(&'static str, String)],
) -> std::io::Result<()> {
    let (status, content_type, body) = match reply {
        Reply::Json(s, v) => (
            s,
            Some("application/json"),
            serde_json::to_vec(&v).unwrap_or_default(),
        ),
        Reply::Text(s, t) => (s, Some("text/plain; charset=utf-8"), t.into_bytes()),
        Reply::Empty(s) => (s, None, Vec::new()),
        Reply::Stream { .. }
        | Reply::Chunked { .. }
        | Reply::Hijack { .. }
        | Reply::Headed(..)
        | Reply::WithBody(_) => unreachable!("handled by the caller"),
        #[cfg(target_os = "linux")]
        Reply::WithManagedBuild(_) => unreachable!("handled by the caller"),
    };
    let mut extra: Vec<(&str, String)> = headers.to_vec();
    if let Some(ct) = content_type {
        extra.push(("Content-Type", ct.to_string()));
    }
    if status != 204 && status != 304 {
        extra.push(("Content-Length", body.len().to_string()));
    }
    write_head(w, status, &extra)?;
    if !head_only {
        w.write_all(&body)?;
    }
    w.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::os::unix::net::UnixStream;

    #[test]
    fn keep_alive_serves_two_requests_on_one_connection() {
        let tmp = tempfile::tempdir().unwrap();
        let ctx = std::sync::Arc::new(router::Ctx::for_test(tmp.path()));
        let (mut client, server) = UnixStream::pair().unwrap();
        let worker = std::thread::spawn(move || handle_connection(server, &ctx));
        client
            .write_all(b"HEAD /_ping HTTP/1.1\r\nHost: d\r\n\r\nGET /v1.47/_ping HTTP/1.1\r\nHost: d\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut out = String::new();
        client.read_to_string(&mut out).unwrap();
        worker.join().unwrap();
        let first = out.find("HTTP/1.1 200 OK").unwrap();
        let second = out[first + 1..].find("HTTP/1.1 200 OK").unwrap() + first + 1;
        let head = &out[..second];
        assert!(head.contains("Api-Version: 1.47"), "{out}");
        assert!(!head.ends_with("OK\r\n\r\nOK"), "HEAD has no body: {out}");
        assert!(out[second..].ends_with("\r\n\r\nOK"), "{out}");
    }

    fn request(head: &str) -> http::Request {
        http::read_request(&mut BufReader::new(head.as_bytes()))
            .unwrap()
            .unwrap()
    }

    #[test]
    fn a_request_is_work_until_answered_and_the_event_stream_is_not() {
        static COUNTER: AtomicUsize = AtomicUsize::new(0);
        for head in [
            "GET /events HTTP/1.1\r\nHost: d\r\n\r\n",
            "GET /v1.47/events?filters=%7B%7D HTTP/1.1\r\nHost: d\r\n\r\n",
        ] {
            assert!(Working::start(&request(head), &COUNTER).is_none(), "{head}");
        }
        let build = Working::start(
            &request("POST /build HTTP/1.1\r\nHost: d\r\n\r\n"),
            &COUNTER,
        );
        let ping = Working::start(
            &request("GET /v1.47/_ping HTTP/1.1\r\nHost: d\r\n\r\n"),
            &COUNTER,
        );
        assert_eq!(COUNTER.load(Ordering::SeqCst), 2);
        drop(ping);
        assert_eq!(COUNTER.load(Ordering::SeqCst), 1);
        drop(build);
        assert_eq!(COUNTER.load(Ordering::SeqCst), 0);
        // Not the events of something else, nor another method.
        assert!(!watches_only(&request(
            "GET /containers/x/events HTTP/1.1\r\nHost: d\r\n\r\n"
        )));
        assert!(!watches_only(&request(
            "POST /events HTTP/1.1\r\nHost: d\r\nContent-Length: 0\r\n\r\n"
        )));
    }
}
