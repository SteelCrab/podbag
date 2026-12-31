//! A client for `criu swrk`: CRIU as a child process that takes RPC requests (CRIU's
//! `rpc.proto` messages) over a socket pair, as runc and libcriu use it.

use super::check::Kernel;
use super::rpc::{CriuFeatures, CriuOpts, CriuReq, CriuReqType, CriuResp};
use crate::linux::Parent;
use crate::{Error, ErrorKind, Result};
use prost::Message;
use std::ffi::CString;
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The largest message CRIU sends (its own receive buffer is the same size).
const MAX_MESSAGE: usize = 40960;

/// Make CRIU's log file `path` (in its work folder) before CRIU runs, with the container's
/// SELinux file `label`. CRIU hands its log to code that runs as the container's processes
/// (a dump's parasite; a restore's restorer, after the label switch), and SELinux lets them
/// write only to files of their own label. CRIU truncates the file and keeps its label.
/// Nothing to do without a label (SELinux off).
pub fn labelled_log(path: &Path, label: Option<&str>) -> Result<()> {
    let Some(label) = label else {
        return Ok(());
    };
    std::fs::File::create(path).map_err(|e| {
        Error::io(
            format!("cannot make {}", path.display()),
            &e,
            "check the free disk space",
        )
    })?;
    crate::linux::lsm::label_file(path, label)
}

/// Where the CRIU binary is: `PODBAG_CRIU`, then `criu` in `PATH`, then the usual places.
pub fn binary() -> Result<PathBuf> {
    let env = std::env::var("PODBAG_CRIU").ok();
    let path = std::env::var("PATH").ok();
    let missing = |why: String| {
        Error::new(
            ErrorKind::MissingRequirement,
            "cannot find CRIU",
            why,
            "install criu 4 (`apt install criu`), or set PODBAG_CRIU to its path",
        )
    };
    let exists = |p: &Path| p.is_file();
    match find_binary(env.as_deref(), path.as_deref(), &exists) {
        Some(found) if exists(&found) => Ok(found),
        Some(set) => Err(missing(format!(
            "PODBAG_CRIU is {}, and there is no such file",
            set.display()
        ))),
        None => Err(missing(
            "no `criu` in PATH, /usr/sbin or /usr/local/sbin".to_string(),
        )),
    }
}

fn find_binary(
    env: Option<&str>,
    path: Option<&str>,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if let Some(set) = env.filter(|s| !s.is_empty()) {
        return Some(PathBuf::from(set));
    }
    path.into_iter()
        .flat_map(|p| p.split(':'))
        .filter(|dir| !dir.is_empty())
        .map(|dir| Path::new(dir).join("criu"))
        .chain(["/usr/sbin/criu", "/usr/local/sbin/criu"].map(PathBuf::from))
        .find(|p| exists(p))
}

/// Maximum tail bytes read from a CRIU log for timeout diagnostics, keeping RSS
/// and CPU bounded even when a debug dump log grows to many megabytes.
const MAX_LOG_EXCERPT_BYTES: u64 = 64 * 1024;

fn log_errors_with_end(log: &str) -> (String, Option<usize>) {
    let mut context = std::collections::VecDeque::with_capacity(6);
    let mut out = Vec::with_capacity(20);
    let mut last_idx = None;
    for (idx, line) in log.lines().enumerate() {
        if line.contains("Error") {
            while let Some((prev_idx, prev)) = context.pop_front() {
                if out.len() == 20 {
                    return (out.join("\n"), last_idx);
                }
                out.push(prev);
                last_idx = Some(prev_idx);
            }
            if out.len() == 20 {
                return (out.join("\n"), last_idx);
            }
            out.push(line);
            last_idx = Some(idx);
            if out.len() == 20 {
                return (out.join("\n"), last_idx);
            }
        } else {
            if context.len() == 5 {
                context.pop_front();
            }
            context.push_back((idx, line));
        }
    }
    (out.join("\n"), last_idx)
}

/// The lines of a CRIU log that explain a failure: each line with `Error` and up to five
/// lines before it, at most 20 lines (as runc's `logCriuErrors`).
pub fn log_errors(log: &str) -> String {
    log_errors_with_end(log).0
}

/// The part of a CRIU log worth reporting when a dump is stopped for running out of
/// time: its error lines followed by the last 20 lines when the log continues past them
/// (so an early recoverable error does not hide where CRIU stalled), or the last 20
/// lines when CRIU logged no error.
pub fn log_excerpt(log: &str) -> String {
    let (errors, last_err_idx) = log_errors_with_end(log);
    let mut tail = std::collections::VecDeque::with_capacity(20);
    for (idx, line) in log.lines().enumerate() {
        if tail.len() == 20 {
            tail.pop_front();
        }
        tail.push_back((idx, line));
    }
    let Some(last_err_idx) = last_err_idx else {
        return tail
            .into_iter()
            .map(|(_, line)| line)
            .collect::<Vec<_>>()
            .join("\n");
    };
    let tail_after: Vec<(usize, &str)> = tail
        .into_iter()
        .filter(|(idx, _)| *idx > last_err_idx)
        .collect();
    let Some(&(first_tail_idx, _)) = tail_after.first() else {
        return errors;
    };
    let tail_text = tail_after
        .into_iter()
        .map(|(_, line)| line)
        .collect::<Vec<_>>()
        .join("\n");
    if first_tail_idx > last_err_idx + 1 {
        format!("{errors}\n...\n{tail_text}")
    } else {
        format!("{errors}\n{tail_text}")
    }
}

/// Read at most the last [`MAX_LOG_EXCERPT_BYTES`] of a CRIU log file and extract
/// an excerpt for failure diagnostics. Returns `Err` when the file cannot be opened
/// or read so callers can distinguish an unreadable log from an empty one.
pub fn read_log_excerpt(path: &Path) -> std::io::Result<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let truncated = len > MAX_LOG_EXCERPT_BYTES;
    let mut starts_mid_line = false;
    let window_bytes: Vec<u8> = if truncated {
        // Seek one byte earlier than the tail window so we know whether the window
        // begins at a line boundary (preceded by `\n`) or in the middle of a line.
        let seek_back = MAX_LOG_EXCERPT_BYTES + 1;
        file.seek(SeekFrom::End(-(seek_back as i64)))?;
        let mut buf = Vec::with_capacity(seek_back as usize);
        file.take(seek_back).read_to_end(&mut buf)?;
        if let Some((&prev, rest)) = buf.split_first() {
            starts_mid_line = prev != b'\n';
            rest.to_vec()
        } else {
            buf
        }
    } else {
        let mut buf = Vec::with_capacity(len as usize);
        file.take(MAX_LOG_EXCERPT_BYTES).read_to_end(&mut buf)?;
        buf
    };
    let text = String::from_utf8_lossy(&window_bytes);
    let slice = if starts_mid_line {
        // Drop the partial first line unless doing so would leave nothing in a
        // nonempty tail window (for example a single line longer than the window).
        match text.split_once('\n') {
            Some((_, rest)) if !rest.is_empty() => rest,
            _ => text.as_ref(),
        }
    } else {
        text.as_ref()
    };
    Ok(log_excerpt(slice))
}

/// The version of the CRIU that wrote this log: one of its first lines says it, so a save
/// does not start one more CRIU for [`version`]. None when the log does not have it.
pub fn logged_version(log: &Path) -> Option<String> {
    use std::io::{BufRead, Read};
    let start = std::fs::File::open(log).ok()?.take(MAX_LOG_EXCERPT_BYTES);
    std::io::BufReader::new(start)
        .lines()
        .map_while(std::io::Result::ok)
        .find_map(|line| {
            let (_, version) = line.split_once(" Version: ")?;
            version.split_whitespace().next().map(String::from)
        })
}

/// How to start `criu swrk`.
pub struct Spawn<'a> {
    /// Whose child CRIU is: ours, or our parent's (`CLONE_PARENT`, for a restored process
    /// that the keeper must reap).
    pub parent: Parent,
    /// The cgroup CRIU starts in (`CLONE_INTO_CGROUP`).
    pub cgroup: Option<BorrowedFd<'a>>,
    /// Descriptors placed at these numbers (4 and up) in CRIU, for `inherit_fd`.
    pub inherit: Vec<(i32, BorrowedFd<'a>)>,
}

/// What an error says when CRIU, or a checkpoint, took longer than allowed.
pub const TOO_SLOW: &str = "the checkpoint did not finish in time";

/// How long CRIU may take to undo a dump that is given up, before it is killed. Less than
/// `dump::MARGIN`: the caller waits for this.
const UNDO: Duration = Duration::from_secs(10);

/// A running `criu swrk`.
pub struct Swrk {
    socket: OwnedFd,
    pid: u32,
    parent: Parent,
    /// When CRIU must have answered; past it, the request is given up.
    deadline: Option<Instant>,
    /// The request is given up when this turns readable.
    stop: Option<OwnedFd>,
    undo: Duration,
}

/// What [`Swrk::call`] waits for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Event {
    /// CRIU sent something, or ended.
    Message,
    /// The deadline has passed.
    Late,
    /// The caller wants it to stop.
    Stopped,
}

impl Swrk {
    /// Start `criu swrk 3`, its end of the socket pair at descriptor 3. A CRIU that is our
    /// child ends with us (`PR_SET_PDEATHSIG`): a killed helper leaves no CRIU behind.
    pub fn start(how: Spawn<'_>) -> Result<Swrk> {
        Swrk::start_binary(&binary()?, how)
    }

    fn start_binary(binary: &Path, how: Spawn<'_>) -> Result<Swrk> {
        use rustix::net::{AddressFamily, SocketFlags, SocketType, socketpair};
        let (ours, theirs) = socketpair(
            AddressFamily::UNIX,
            SocketType::SEQPACKET,
            SocketFlags::CLOEXEC,
            None,
        )
        .map_err(|e| {
            Error::io(
                "cannot start CRIU",
                &e.into(),
                "check the open file limit (`ulimit -n`)",
            )
        })?;
        let program = CString::new(binary.as_os_str().as_encoded_bytes()).map_err(|_| {
            Error::new(
                ErrorKind::InvalidInput,
                "cannot start CRIU",
                format!("its path {} has a NUL byte", binary.display()),
                "set PODBAG_CRIU to a plain path",
            )
        })?;
        let null = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/null")
            .map_err(|e| Error::io("cannot start CRIU", &e, "check /dev/null"))?;
        let mut places: Vec<(i32, RawFd)> = vec![(3, theirs.as_raw_fd())];
        places.extend(how.inherit.iter().map(|(n, fd)| (*n, fd.as_raw_fd())));
        if places.len() > MAX_PLACES {
            return Err(Error::new(
                ErrorKind::Internal,
                "cannot start CRIU",
                format!("{} descriptors to pass, at most {MAX_PLACES}", places.len()),
                "report this bug",
            ));
        }
        let env = environment();
        let mut env: Vec<_> = env.iter().map(|v| v.as_ptr()).collect();
        env.push(std::ptr::null());
        let die_with = (how.parent == Parent::Caller).then(std::process::id);
        let pid = crate::linux::fork_as(how.cgroup, how.parent)
            .map_err(|e| Error::io("cannot start CRIU", &e, "check the process limit"))?;
        if pid == 0 {
            // The child: only async-signal-safe calls until execve.
            child(&program, &env, null.as_raw_fd(), &places, die_with);
        }
        Ok(Swrk {
            socket: ours,
            pid,
            parent: how.parent,
            deadline: None,
            stop: None,
            undo: UNDO,
        })
    }

    /// From now on, give a request up when CRIU has not answered by `at`.
    pub fn set_deadline(&mut self, at: Instant) {
        self.deadline = Some(at);
    }

    /// From now on, give a request up when `stop` turns readable.
    pub fn stop_on(&mut self, stop: OwnedFd) {
        self.stop = Some(stop);
    }

    /// Make CRIU's next write to a file fail, and end the program that it waits for. A dump
    /// then ends with an error, and CRIU takes its code out of the processes it dumps and
    /// lets them go on. A killed CRIU does not: its code could stay in a process, which then
    /// crashes. (The caller of a dump ignores SIGXFSZ, and so does CRIU: the write fails, and
    /// no signal ends CRIU.)
    fn fail_dump(&self) {
        let limit = |resource, bytes| {
            let limit = libc::rlimit {
                rlim_cur: bytes,
                rlim_max: bytes,
            };
            // SAFETY: prlimit reads the limit, which lives for the call. Where it fails, CRIU
            // is killed a little later.
            unsafe {
                libc::prlimit(
                    self.pid as libc::pid_t,
                    resource,
                    &limit,
                    std::ptr::null_mut(),
                )
            };
        };
        // CRIU 4.2 crashes when the write that fails is the first one of its code for a
        // process. That process is still as it was, but the core dump would take seconds. The
        // kernel makes none at a limit of 1, also where a program gets it (0 is not enough).
        limit(libc::RLIMIT_CORE, 1);
        limit(libc::RLIMIT_FSIZE, 0);
        self.kill_children();
    }

    /// Kill the programs that CRIU runs: `tar` packs the files of a tmpfs, which takes long,
    /// and CRIU waits for it. (`gzip`, which `tar` runs, ends with it.)
    fn kill_children(&self) {
        let list = format!("/proc/{0}/task/{0}/children", self.pid);
        // An error: CRIU has ended.
        let children = std::fs::read_to_string(list).unwrap_or_default();
        for child in children.split_whitespace().filter_map(|c| c.parse().ok()) {
            // SAFETY: a signal to a child of CRIU, which still has to wait for it.
            unsafe { libc::kill(child, libc::SIGKILL) };
        }
    }

    /// The error of a request that was given up because of `why`.
    fn given_up(why: Event, log: &Path) -> Error {
        if why == Event::Stopped {
            return Error::new(
                ErrorKind::Runtime,
                "CRIU was stopped",
                "the checkpoint was interrupted",
                "try again",
            );
        }
        // Capture a bounded excerpt of the dump log now: the caller removes the staging
        // directory (and this log with it) before reporting the failure.
        let why = match read_log_excerpt(log) {
            Ok(excerpt) if !excerpt.is_empty() => {
                format!("CRIU did not answer in the time allowed, and was stopped:\n{excerpt}")
            }
            Ok(_) => "CRIU did not answer in the time allowed, and was stopped \
                      (dump log was empty)"
                .to_string(),
            Err(err) => format!(
                "CRIU did not answer in the time allowed, and was stopped \
                 (could not read dump log: {err})"
            ),
        };
        Error::new(
            ErrorKind::Runtime,
            TOO_SLOW,
            why,
            "give it a longer timeout",
        )
    }

    /// CRIU's process ID.
    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Send one request and wait for its answer. Notifications on the way go to `notify`
    /// (the script name, and the descriptor that came with it) and are acknowledged.
    /// `log` is CRIU's log file, read for the error lines when it fails.
    pub fn call(
        &mut self,
        req: &CriuReq,
        log: &Path,
        notify: &mut dyn FnMut(&str, Option<OwnedFd>) -> Result<()>,
    ) -> Result<CriuResp> {
        let failed = |why: String| {
            let lines = std::fs::read_to_string(log).unwrap_or_default();
            let errors = log_errors(&lines);
            Error::new(
                ErrorKind::Runtime,
                "CRIU failed",
                if errors.is_empty() {
                    why
                } else {
                    format!("{why}: {errors}")
                },
                format!("see {}", log.display()),
            )
        };
        self.send(req)?;
        let mut deadline = self.deadline;
        let mut given_up = None;
        loop {
            match (self.next_event(deadline, given_up.is_none())?, given_up) {
                (Event::Message, _) => {}
                (why, None) => {
                    self.fail_dump();
                    deadline = Some(Instant::now() + self.undo);
                    given_up = Some(why);
                    continue;
                }
                (_, Some(why)) => {
                    self.kill_children();
                    // SAFETY: a signal to the CRIU this Swrk started.
                    unsafe { libc::kill(self.pid as libc::pid_t, libc::SIGKILL) };
                    return Err(Self::given_up(why, log));
                }
            }
            let (resp, fd) = match (self.receive(), given_up) {
                (Ok(Some(message)), _) => message,
                (_, Some(why)) => return Err(Self::given_up(why, log)),
                (Ok(None), None) => {
                    return Err(failed("criu ended without an answer".to_string()));
                }
                (Err(e), None) => return Err(e),
            };
            if resp.r#type == CriuReqType::Notify as i32 {
                let script = resp
                    .notify
                    .as_ref()
                    .and_then(|n| n.script.clone())
                    .unwrap_or_default();
                notify(&script, fd)?;
                self.send(&CriuReq {
                    r#type: CriuReqType::Notify as i32,
                    notify_success: Some(true),
                    ..Default::default()
                })?;
                continue;
            }
            if resp.r#type != req.r#type {
                continue;
            }
            // Even a success: a file of it may be cut short.
            if let Some(why) = given_up {
                return Err(Self::given_up(why, log));
            }
            if !resp.success {
                let why = match (&resp.cr_errmsg, resp.cr_errno) {
                    (Some(m), _) if !m.is_empty() => m.clone(),
                    (_, Some(n)) => format!("errno {n}"),
                    _ => "it reported a failure".to_string(),
                };
                return Err(failed(why));
            }
            return Ok(resp);
        }
    }

    fn send(&self, req: &CriuReq) -> Result<()> {
        rustix::net::send(
            &self.socket,
            &req.encode_to_vec(),
            rustix::net::SendFlags::empty(),
        )
        .map(drop)
        .map_err(|e| {
            Error::io(
                "cannot talk to CRIU",
                &e.into(),
                "check that criu still runs",
            )
        })
    }

    /// Wait for a message of CRIU, for the `deadline` if there is one, and with `may_stop`
    /// for the caller's wish to stop.
    fn next_event(&self, deadline: Option<Instant>, may_stop: bool) -> Result<Event> {
        let watch = |fd: RawFd| libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        loop {
            let ms = deadline.map_or(-1, |at| {
                let left = at.saturating_duration_since(Instant::now());
                i32::try_from(left.as_millis()).unwrap_or(i32::MAX)
            });
            // poll skips a descriptor of -1.
            let stop = self.stop.as_ref().filter(|_| may_stop);
            let mut fds = [
                watch(self.socket.as_raw_fd()),
                watch(stop.map_or(-1, |s| s.as_raw_fd())),
            ];
            // SAFETY: an array of pollfd that lives for the call, and its length.
            match unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) } {
                0 => return Ok(Event::Late),
                n if n > 0 && fds[0].revents != 0 => return Ok(Event::Message),
                n if n > 0 => return Ok(Event::Stopped),
                _ => {
                    let e = std::io::Error::last_os_error();
                    if e.kind() != std::io::ErrorKind::Interrupted {
                        return Err(Error::io("cannot talk to CRIU", &e, "try again"));
                    }
                }
            }
        }
    }

    /// One message from CRIU and the descriptor that came with it; `None` at the end.
    fn receive(&self) -> Result<Option<(CriuResp, Option<OwnedFd>)>> {
        use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, recvmsg};
        let mut buf = vec![0u8; MAX_MESSAGE];
        let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
        let mut control = RecvAncillaryBuffer::new(&mut space);
        let got = loop {
            let mut iov = [std::io::IoSliceMut::new(&mut buf)];
            match recvmsg(
                &self.socket,
                &mut iov,
                &mut control,
                RecvFlags::CMSG_CLOEXEC,
            ) {
                Err(rustix::io::Errno::INTR) => continue,
                other => break other,
            }
        }
        .map_err(|e| {
            Error::io(
                "cannot talk to CRIU",
                &e.into(),
                "check that criu still runs",
            )
        })?;
        let mut fd = None;
        for message in control.drain() {
            if let RecvAncillaryMessage::ScmRights(fds) = message {
                for received in fds {
                    fd.get_or_insert(received);
                }
            }
        }
        if got.bytes == 0 {
            return Ok(None);
        }
        let resp = CriuResp::decode(&buf[..got.bytes]).map_err(|e| {
            Error::new(
                ErrorKind::Runtime,
                "cannot read CRIU's answer",
                e.to_string(),
                "check that criu is version 4",
            )
        })?;
        Ok(Some((resp, fd)))
    }

    /// Close the connection (CRIU exits) and reap CRIU when it is our child.
    pub fn end(self) {
        drop(self.socket);
        if self.parent == Parent::Caller {
            let _ = crate::linux::wait(self.pid);
        }
    }
}

/// The most descriptors CRIU inherits (the socket included).
const MAX_PLACES: usize = 16;

/// CRIU's environment: ours, and `CRIU_PMC_OFF`, which turns its cache of page maps off. With
/// the cache, CRIU 4.2 ends with `BUG at criu/pagemap-cache.c` for many processes that have
/// guard regions in their memory. glibc 2.42 and later makes one for the stack of each thread.
fn environment() -> Vec<CString> {
    use std::os::unix::ffi::OsStrExt;
    const NO_CACHE: &str = "CRIU_PMC_OFF";
    std::env::vars_os()
        .filter(|(name, _)| name != NO_CACHE)
        .chain([(NO_CACHE.into(), "1".into())])
        // Never an error: a variable of a process has no NUL byte.
        .filter_map(|(name, value)| {
            CString::new([name.as_bytes(), b"=", value.as_bytes()].concat()).ok()
        })
        .collect()
}

/// The forked child: descriptors in place, then `criu swrk 3`. `env` ends with a null.
fn child(
    program: &CString,
    env: &[*const libc::c_char],
    null: RawFd,
    places: &[(i32, RawFd)],
    die_with: Option<u32>,
) -> ! {
    // Move every source above all the numbers in play first, so no dup2 overwrites a
    // source. No allocation here: the parent may have had other threads.
    let above = places
        .iter()
        .map(|(to, from)| (*to).max(*from).max(null))
        .max()
        .unwrap_or(2)
        + 1;
    let mut moved = [(0, 0); MAX_PLACES];
    // SAFETY: the forked child of a fork; these are plain system calls on descriptors this
    // process owns, and execve takes NUL-terminated strings that live until it runs, in
    // arrays that end with a null.
    unsafe {
        if places.len() > MAX_PLACES {
            libc::_exit(127);
        }
        if let Some(parent) = die_with
            && (libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0
                || libc::getppid() as u32 != parent)
        {
            libc::_exit(127);
        }
        for (slot, (to, from)) in moved.iter_mut().zip(places) {
            let high = libc::fcntl(*from, libc::F_DUPFD_CLOEXEC, above);
            if high < 0 {
                libc::_exit(127);
            }
            *slot = (*to, high);
        }
        for (to, from) in [(0, null), (1, null), (2, null)]
            .iter()
            .chain(&moved[..places.len()])
        {
            if libc::dup2(*from, *to) < 0 {
                libc::_exit(127);
            }
        }
        let args = [
            c"criu".as_ptr(),
            c"swrk".as_ptr(),
            c"3".as_ptr(),
            std::ptr::null(),
        ];
        libc::execve(program.as_ptr(), args.as_ptr(), env.as_ptr());
        libc::_exit(127);
    }
}

/// Send one request to a CRIU that ends after it. `log`: where the request has CRIU write
/// its log.
fn ask(request: &CriuReq, log: &Path) -> Result<CriuResp> {
    let mut swrk = Swrk::start(Spawn {
        parent: Parent::Caller,
        cgroup: None,
        inherit: Vec::new(),
    })?;
    let answer = swrk.call(request, log, &mut |_, _| Ok(()));
    swrk.end();
    answer
}

/// CRIU's own check of this kernel (`criu check`). An error: CRIU was not asked.
pub fn check() -> Result<Kernel> {
    const LOG: &str = "check.log";
    let failed = |e: std::io::Error| {
        Error::io(
            "cannot make a folder for CRIU's log",
            &e,
            "check the free disk space, or set TMPDIR to another folder",
        )
    };
    let folder = tempfile::tempdir().map_err(failed)?;
    let dir = std::fs::File::open(folder.path()).map_err(failed)?;
    let log = folder.path().join(LOG);
    let checked = ask(
        &CriuReq {
            r#type: CriuReqType::Check as i32,
            opts: Some(CriuOpts {
                // Not used for a check, but some versions want it.
                images_dir_fd: dir.as_raw_fd(),
                work_dir_fd: Some(dir.as_raw_fd()),
                log_file: Some(LOG.to_string()),
                log_level: Some(4),
                ..Default::default()
            }),
            ..Default::default()
        },
        &log,
    );
    // Without a log the answer has to do: a version that writes none is no error.
    let log = std::fs::read(&log).unwrap_or_default();
    Ok(Kernel::from_answer(
        checked.map(drop),
        &String::from_utf8_lossy(&log),
    ))
}

/// Run `tar` as CRIU does to pack a tmpfs, but without files. This also runs `gzip`, and fails
/// with another tar than GNU tar. An error says why.
pub fn packs() -> std::result::Result<(), String> {
    use std::process::{Command, Stdio};
    // From `tmpfs_dump` in CRIU 4.2.
    const OPTIONS: &str = "--create --gzip --no-unquote --no-wildcards --one-file-system \
                           --check-links --preserve-permissions --sparse --numeric-owner";
    let out = Command::new("tar")
        .args(OPTIONS.split(' '))
        .args(["--files-from", "/dev/null"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => "no `tar` in PATH".to_string(),
            _ => format!("cannot run `tar`: {e}"),
        })?;
    if out.status.success() {
        return Ok(());
    }
    // The first line has the reason, `gzip: not found` for example.
    let said = String::from_utf8_lossy(&out.stderr);
    Err(match said.lines().next() {
        Some(line) => format!("`tar` failed: {}", line.trim()),
        None => format!("`tar` failed: {}", out.status),
    })
}

/// Whether CRIU can ask this kernel which memory has changed since an earlier dump.
pub fn tracks_memory() -> Result<bool> {
    let request = CriuReq {
        r#type: CriuReqType::FeatureCheck as i32,
        features: Some(CriuFeatures {
            mem_track: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    let answer = ask(&request, Path::new("/dev/null"))?;
    Ok(answer.features.is_some_and(|f| f.mem_track()))
}

/// The CRIU version, `major.minor[.sublevel]`.
pub fn version() -> Result<String> {
    let answer = ask(
        &CriuReq {
            r#type: CriuReqType::Version as i32,
            ..Default::default()
        },
        Path::new("/dev/null"),
    );
    let v = answer?.version.ok_or_else(|| {
        Error::new(
            ErrorKind::Runtime,
            "cannot read the CRIU version",
            "CRIU sent none",
            "install criu 4",
        )
    })?;
    Ok(match v.sublevel {
        Some(s) => format!("{}.{}.{s}", v.major_number, v.minor_number),
        None => format!("{}.{}", v.major_number, v.minor_number),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs root: dev/root-lib-tests.sh"]
    fn criu_logs_get_the_container_file_label_as_root() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("dump.log");
        labelled_log(&log, None).unwrap();
        assert!(!log.exists());
        let label = "system_u:object_r:container_file_t:s0:c1,c2";
        labelled_log(&log, Some(label)).unwrap();
        let mut buf = [0u8; 128];
        let n = rustix::fs::lgetxattr(&log, c"security.selinux", &mut buf).unwrap();
        assert_eq!(&buf[..n], label.as_bytes());
    }

    #[test]
    fn log_errors_keeps_errors_and_what_led_to_them() {
        let mut lines: Vec<String> = (1..=10).map(|i| format!("(00.0) line {i}")).collect();
        lines[7] = "(00.1) Error (criu/mount.c:1): no mapping for /etc/hosts".to_string();
        let out = log_errors(&lines.join("\n"));
        assert_eq!(out, lines[2..8].join("\n"));
    }

    #[test]
    fn the_log_says_which_criu_wrote_it() {
        let tmp = tempfile::tempdir().unwrap();
        let log = tmp.path().join("dump.log");
        let version_in = |text: &str| {
            std::fs::write(&log, text).unwrap();
            logged_version(&log)
        };
        let id = "(00.000000) CRIU run id = d5ad5454-274e-4fea-8d40-d624c88c0f9b\n";
        let of = |version: &str| format!("{id}(00.000058) Version: {version}\n(00.000064) Running");
        assert_eq!(version_in(&of("4.2 (gitid 0)")).as_deref(), Some("4.2"));
        assert_eq!(
            version_in(&of("4.1.1 (gitid v4.1.1)")).as_deref(),
            Some("4.1.1")
        );
        for unknown in ["", id, &of("")] {
            assert_eq!(version_in(unknown), None);
        }
        std::fs::remove_file(&log).unwrap();
        assert_eq!(logged_version(&log), None);
    }

    #[test]
    fn log_excerpt_prefers_errors_and_falls_back_to_the_tail() {
        // No error (CRIU stopped mid-dump): the last lines, at most 20.
        let log = (1..=30)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(
            log_excerpt(&log),
            (11..=30)
                .map(|i| format!("line {i}"))
                .collect::<Vec<_>>()
                .join("\n")
        );
        // With an error near the end: the error lines plus any trailing lines without duplication.
        let mut lines: Vec<String> = (1..=10).map(|i| format!("line {i}")).collect();
        lines[7] = "Error (criu/mount.c:1): no mapping".to_string();
        let excerpt = log_excerpt(&lines.join("\n"));
        assert_eq!(excerpt, lines[2..10].join("\n"));
        assert_eq!(log_excerpt(""), "");
    }

    #[test]
    fn log_excerpt_appends_tail_after_early_recoverable_error() {
        let mut lines: Vec<String> = (1..=60).map(|i| format!("step {i}")).collect();
        lines[2] = "Error (criu/files.c:1): recoverable probe error".to_string();
        let excerpt = log_excerpt(&lines.join("\n"));
        assert!(excerpt.contains("recoverable probe error"));
        assert!(excerpt.contains("\n...\n"));
        assert!(excerpt.contains("step 41"));
        assert!(excerpt.ends_with("step 60"));

        // When the error is already on the final line, do not repeat it.
        let mut end_err: Vec<String> = (1..=30).map(|i| format!("step {i}")).collect();
        end_err[29] = "Error (criu/cr-dump.c:2): fatal at end".to_string();
        assert_eq!(log_excerpt(&end_err.join("\n")), end_err[24..30].join("\n"));
    }

    #[test]
    fn read_log_excerpt_bounds_large_files_and_distinguishes_empty_from_missing() {
        let tmp = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("failed to create tempdir: {err}"),
        };
        let missing = tmp.path().join("missing.log");
        match read_log_excerpt(&missing) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            other => panic!("expected NotFound for missing log, got {other:?}"),
        }

        let empty = tmp.path().join("empty.log");
        if let Err(err) = std::fs::write(&empty, b"") {
            panic!("failed to write empty log: {err}");
        }
        match read_log_excerpt(&empty) {
            Ok(excerpt) => assert_eq!(excerpt, ""),
            Err(err) => panic!("expected Ok empty excerpt, got {err}"),
        }

        // Write > 2x MAX_LOG_EXCERPT_BYTES so the reader seeks to the tail and
        // never loads the whole file into memory.
        let big = tmp.path().join("big.log");
        let mut content = String::new();
        for i in 1..=5000 {
            content.push_str(&format!(
                "(00.000) dump step {i:05}: padding-padding-padding\n"
            ));
        }
        assert!(content.len() as u64 > MAX_LOG_EXCERPT_BYTES * 2);
        if let Err(err) = std::fs::write(&big, &content) {
            panic!("failed to write big log: {err}");
        }
        let excerpt = match read_log_excerpt(&big) {
            Ok(text) => text,
            Err(err) => panic!("expected Ok excerpt for big log, got {err}"),
        };
        let excerpt_lines: Vec<&str> = excerpt.lines().collect();
        assert_eq!(excerpt_lines.len(), 20);
        assert!(
            excerpt_lines
                .first()
                .is_some_and(|line| line.contains("dump step 04981"))
        );
        assert!(
            excerpt_lines
                .last()
                .is_some_and(|line| line.contains("dump step 05000"))
        );
    }

    #[test]
    fn read_log_excerpt_preserves_complete_error_at_window_boundary() {
        let tmp = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("failed to create tempdir: {err}"),
        };
        let path = tmp.path().join("boundary-error.log");
        let error_line = "Error (criu/cr-dump.c:99): exact boundary failure\n";
        let trailing_len = MAX_LOG_EXCERPT_BYTES as usize - error_line.len();
        let mut tail = String::with_capacity(MAX_LOG_EXCERPT_BYTES as usize);
        tail.push_str(error_line);
        while tail.len() + 20 <= MAX_LOG_EXCERPT_BYTES as usize {
            tail.push_str("after-error line...\n");
        }
        let rem = MAX_LOG_EXCERPT_BYTES as usize - tail.len();
        if rem > 0 {
            tail.push_str(&"x".repeat(rem - 1));
            tail.push('\n');
        }
        assert_eq!(tail.len(), MAX_LOG_EXCERPT_BYTES as usize);
        assert!(trailing_len > 0);

        // Prepend a complete line ending in '\n' so error_line starts at exact -64 KiB.
        let mut full = String::from("prefix line before window\n");
        full.push_str(&tail);
        if let Err(err) = std::fs::write(&path, &full) {
            panic!("failed to write boundary-error log: {err}");
        }

        let excerpt = match read_log_excerpt(&path) {
            Ok(text) => text,
            Err(err) => panic!("expected Ok excerpt for boundary-error log, got {err}"),
        };
        assert!(
            excerpt.contains("exact boundary failure"),
            "complete error line at tail boundary was dropped: {excerpt:?}"
        );
    }

    #[test]
    fn read_log_excerpt_never_returns_empty_for_nonempty_single_long_line() {
        let tmp = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(err) => panic!("failed to create tempdir: {err}"),
        };
        for (name, trailing_nl) in [("long-with-nl.log", true), ("long-no-nl.log", false)] {
            let path = tmp.path().join(name);
            let mut content = "A".repeat(MAX_LOG_EXCERPT_BYTES as usize + 128);
            content.push_str("Error: tail-marker");
            if trailing_nl {
                content.push('\n');
            }
            if let Err(err) = std::fs::write(&path, &content) {
                panic!("failed to write {name}: {err}");
            }
            let excerpt = match read_log_excerpt(&path) {
                Ok(text) => text,
                Err(err) => panic!("expected Ok excerpt for {name}, got {err}"),
            };
            assert!(
                !excerpt.is_empty(),
                "nonempty file {name} produced an empty excerpt"
            );
            assert!(
                excerpt.contains("tail-marker"),
                "expected tail marker in excerpt for {name}"
            );
        }
    }

    #[test]
    fn find_binary_prefers_the_setting_then_path() {
        let exists = |p: &Path| p == Path::new("/opt/criu") || p == Path::new("/b/criu");
        assert_eq!(
            find_binary(Some("/opt/criu"), Some("/a:/b"), &exists),
            Some(PathBuf::from("/opt/criu"))
        );
        assert_eq!(
            find_binary(None, Some("/a:/b"), &exists),
            Some(PathBuf::from("/b/criu"))
        );
        assert_eq!(find_binary(None, Some("/a:/b"), &|_| false), None);
    }

    #[test]
    fn a_criu_that_does_not_answer_is_stopped_at_the_deadline() {
        let tmp = tempfile::tempdir().unwrap();
        let mut swrk = fake_criu(tmp.path(), "exec sleep 600");
        let pid = swrk.pid();
        swrk.undo = Duration::from_millis(100);
        let start = Instant::now();
        swrk.set_deadline(start + Duration::from_millis(300));
        let err = swrk
            .call(
                &CriuReq {
                    r#type: CriuReqType::Version as i32,
                    ..Default::default()
                },
                Path::new("/dev/null"),
                &mut |_, _| Ok(()),
            )
            .unwrap_err();
        assert_eq!(err.what, TOO_SLOW);
        assert!(start.elapsed() < Duration::from_secs(5));
        swrk.end();
        // Reaped by end(): gone.
        // SAFETY: signal 0 only asks whether the process exists.
        assert_ne!(unsafe { libc::kill(pid as libc::pid_t, 0) }, 0);
    }

    /// A shell script in place of CRIU.
    fn fake_criu(dir: &Path, script: &str) -> Swrk {
        let (text, fake) = (dir.join("text"), dir.join("criu"));
        std::fs::write(&text, format!("#!/bin/sh\n{script}\n")).unwrap();
        // Another program writes the file: a child of another test could hold ours open, and
        // the kernel runs no file that is open for writing.
        let mut install = std::process::Command::new("install");
        install.args(["-m", "755"]).arg(&text).arg(&fake);
        assert!(install.status().unwrap().success());
        let how = Spawn {
            parent: Parent::Caller,
            cgroup: None,
            inherit: Vec::new(),
        };
        Swrk::start_binary(&fake, how).unwrap()
    }

    #[test]
    fn criu_runs_without_its_page_map_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out");
        let swrk = fake_criu(
            tmp.path(),
            &format!("echo \"$CRIU_PMC_OFF $PATH\" >{}", out.display()),
        );
        swrk.end();
        // The rest of the environment is ours.
        let ours = std::env::var("PATH").unwrap();
        assert_eq!(
            std::fs::read_to_string(&out).unwrap(),
            format!("1 {ours}\n")
        );
    }

    /// `script` gets a request, and is told to stop once `out` is there: it must then make
    /// the folder `out.undone`, and end by itself.
    fn undoes(script: impl Fn(&str) -> String) {
        // SAFETY: ignoring a signal; a fake CRIU inherits it, as the real one does.
        unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
        let tmp = tempfile::tempdir().unwrap();
        let out = tmp.path().join("out");
        let mut swrk = fake_criu(tmp.path(), &script(out.to_str().unwrap()));
        let (stop, now) = rustix::pipe::pipe().unwrap();
        swrk.stop_on(stop);
        let tell = std::thread::spawn({
            let out = out.clone();
            move || {
                while !out.exists() {
                    std::thread::sleep(Duration::from_millis(10));
                }
                rustix::io::write(&now, b"x").unwrap();
                now
            }
        });
        let request = CriuReq {
            r#type: CriuReqType::Version as i32,
            ..Default::default()
        };
        let err = swrk
            .call(&request, Path::new("/dev/null"), &mut |_, _| Ok(()))
            .unwrap_err();
        tell.join().unwrap();
        assert_eq!(err.why, "the checkpoint was interrupted");
        swrk.end();
        assert!(tmp.path().join("out.undone").is_dir(), "it was killed");
    }

    #[test]
    fn a_criu_that_is_told_to_stop_ends_by_itself() {
        // It writes a file until that fails, and undoes its work then.
        undoes(|out| {
            format!("while echo x >>{out}; do sleep 0.02; done 2>/dev/null; mkdir {out}.undone")
        });
        // It waits for a program (`tar`), and writes nothing itself.
        undoes(|out| format!("echo x >{out}; sleep 600; mkdir {out}.undone"));
    }

    #[test]
    #[ignore = "needs root and criu: dev/root-lib-tests.sh"]
    fn criu_answers_a_version_request_as_root() {
        let v = version().unwrap();
        assert!(v.starts_with("4."), "{v}");
    }
}
