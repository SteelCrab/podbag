//! `ps`, `inspect`, `logs`, `rm`, `stop`, `kill`.

use crate::args::{ExecArgs, parse_env, parse_signal};
use crate::image::report;
use podbag::{
    ContainerHandle, ContainerInfo, Error, ErrorKind, ExecOptions, Image, Status, Stream,
};
use std::io::Write;
use std::time::Duration;

pub fn ps(all: bool, quiet: bool) -> i32 {
    let list = match ContainerHandle::list(all) {
        Ok(l) => l,
        Err(e) => return report(&e),
    };
    if quiet {
        list.iter().for_each(|c| println!("{}", &c.id[..12]));
        return 0;
    }
    let now = podbag::state::now();
    let rows: Vec<[String; 7]> = list
        .iter()
        .map(|c| {
            [
                c.id[..12].to_string(),
                short_image(&c.image),
                command(c),
                format!(
                    "{} ago",
                    human_duration(now.saturating_sub(c.state.created))
                ),
                status(c, now),
                ports(c),
                c.name.clone(),
            ]
        })
        .collect();
    print_table(
        &[
            "CONTAINER ID",
            "IMAGE",
            "COMMAND",
            "CREATED",
            "STATUS",
            "PORTS",
            "NAMES",
        ],
        &rows,
    )
    .map_or_else(|e| report(&e), |()| 0)
}

pub fn inspect(target: &str) -> i32 {
    let json = match ContainerHandle::get(target).and_then(|h| h.info()) {
        Ok(info) => serde_json::to_string_pretty(&info),
        // Not a container: maybe an image.
        Err(e) if e.kind == ErrorKind::NotFound => match Image::get(target) {
            Ok(image) => serde_json::to_string_pretty(&image),
            Err(_) => return report(&e),
        },
        Err(e) => return report(&e),
    };
    println!("{}", json.unwrap_or_default());
    0
}

pub fn logs(target: &str, follow: bool, timestamps: bool) -> i32 {
    let handle = match ContainerHandle::get(target) {
        Ok(h) => h,
        Err(e) => return report(&e),
    };
    let mut follower = match handle.follow_logs() {
        Ok(f) => f,
        Err(e) => return report(&e),
    };
    let mut printer = LogPrinter::new(timestamps);
    let stdout = std::io::stdout();
    let stderr = std::io::stderr();
    let mut output_stream = std::io::BufWriter::new(stdout.lock());
    let mut error_stream = std::io::BufWriter::new(stderr.lock());
    loop {
        // Check before reading, so output written just before the end is still read.
        let running = follow
            && handle
                .info()
                .is_ok_and(|i| i.state.status == Status::Running);
        let lines = match follower.next_lines() {
            Ok(l) => l,
            Err(e) => return report(&e),
        };
        match printer.write(&mut output_stream, &mut error_stream, &lines) {
            Ok(()) => {}
            // The reader is gone (`podbag logs web | head`): nothing more to do.
            Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return 0,
            Err(e) => {
                // Let go of both streams first, so the message is not held behind their
                // buffers.
                drop((output_stream, error_stream));
                match write_log_failure(&mut std::io::stderr().lock(), &e) {
                    Ok(()) => {}
                    // stderr is the stream that failed (`2>/dev/full`): the exit status
                    // still reports the failure.
                    Err(_unwritable_stderr) => {}
                }
                return 1;
            }
        }
        if !running {
            return 0;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Say why the logs could not be written. The message goes to stderr, which may be the
/// stream that failed, so this write can fail too.
fn write_log_failure(error_stream: &mut impl Write, e: &std::io::Error) -> std::io::Result<()> {
    writeln!(error_stream, "podbag: cannot write the logs: {e}")?;
    error_stream.flush()
}

/// Writes stored log records to the stream each came from, after the record's time when
/// `timestamps` is set.
struct LogPrinter {
    timestamps: bool,
    /// For stdout and stderr: whether the next record gets a time. The log splits a line
    /// longer than [`podbag::shim::logbook::MAX_LINE`] into records marked `partial`, and
    /// only the first of them gets the time, so the text of the line stays as it was.
    /// Every other record gets its own, also one without a newline that ended a run.
    at_line_start: [bool; 2],
}

impl LogPrinter {
    fn new(timestamps: bool) -> LogPrinter {
        LogPrinter {
            timestamps,
            at_line_start: [true, true],
        }
    }

    /// Write `lines` and flush both streams. Records that follow each other on one stream
    /// are written together; a stream is flushed before the other one is written to, so
    /// the two keep their order on a shared terminal.
    fn write(
        &mut self,
        output_stream: &mut impl Write,
        error_stream: &mut impl Write,
        lines: &[podbag::LogLine],
    ) -> std::io::Result<()> {
        let mut previous = None;
        for line in lines {
            if previous.is_some_and(|stream| stream != line.stream) {
                match previous {
                    Some(Stream::Stdout) => output_stream.flush()?,
                    Some(Stream::Stderr) => error_stream.flush()?,
                    None => {}
                }
            }
            previous = Some(line.stream);
            let (target, index): (&mut dyn Write, usize) = match line.stream {
                Stream::Stdout => (&mut *output_stream, 0),
                Stream::Stderr => (&mut *error_stream, 1),
            };
            if self.timestamps && self.at_line_start[index] {
                target.write_all(line.time.as_bytes())?;
                target.write_all(b" ")?;
            }
            target.write_all(line.log.as_bytes())?;
            self.at_line_start[index] = !line.partial;
        }
        output_stream.flush()?;
        error_stream.flush()
    }
}

pub fn rm(targets: &[String], force: bool, volumes: bool) -> i32 {
    let remove = |h: &ContainerHandle| {
        let removed = if volumes {
            h.remove_with_volumes(force)
        } else {
            h.remove(force)
        };
        removed.map(|()| println!("{}", h.id()))
    };
    if !force || targets.len() < 2 {
        return each(targets, remove);
    }
    // With several containers to end: all of them first, so that what follows each end
    // (the state, the network address, the cgroup) happens for all at the same time, not
    // for one after another.
    const SIGKILL: i32 = 9;
    let dirs = podbag::paths::dirs().ok();
    let mut lookup = ContainerHandle::lookup().ok();
    // Each container that is there now, and whether it removes itself when it ends
    // (`--rm`): only such a one may be gone before its turn comes.
    let found: Vec<Option<(ContainerHandle, bool)>> = targets
        .iter()
        .map(|t| {
            let handle = lookup.as_mut()?.get(t).ok()?;
            let removes_itself = dirs.as_ref().is_some_and(|d| {
                podbag::state::read_config(d, handle.id()).is_ok_and(|c| c.auto_remove)
            });
            Some((handle, removes_itself))
        })
        .collect();
    for (h, _) in found.iter().flatten() {
        // One that does not run says so when it is removed, below.
        let _ = h.kill(SIGKILL);
    }
    let gone = |h: &ContainerHandle| matches!(ContainerHandle::get(h.id()), Err(e) if e.kind == podbag::ErrorKind::NotFound);
    let mut code = 0;
    let mut done = std::collections::HashSet::new();
    for (t, entry) in targets.iter().zip(&found) {
        let result = match entry {
            Some((h, removes_itself)) if done.insert(h.id().to_string()) => match remove(h) {
                // It removes itself (and its anonymous volumes) now that it has ended,
                // perhaps at this very moment: when it is gone, that is what was asked
                // for. Its own removal gets a moment; then one more try.
                Err(first) if *removes_itself => {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
                    loop {
                        if gone(h) {
                            println!("{}", h.id());
                            break Ok(());
                        }
                        if std::time::Instant::now() >= deadline {
                            break remove(h).map_err(|_| first);
                        }
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                }
                removed => removed,
            },
            // Not there when the command began, or named a second time: the usual answer.
            _ => ContainerHandle::get(t).and_then(|h| remove(&h)),
        };
        if let Err(e) = result {
            code = report(&e);
        }
    }
    code
}

/// `podbag start`: in the background, or with `-a` attached to this terminal (one
/// container); `-i` connects stdin.
pub fn start(targets: &[String], attach: bool, interactive: bool) -> i32 {
    if !attach {
        return each(targets, |h| h.start().map(|()| println!("{}", h.id())));
    }
    if targets.len() != 1 {
        eprintln!("podbag: start -a takes one container");
        return 125;
    }
    let handle = match ContainerHandle::get(&targets[0]) {
        Ok(h) => h,
        Err(e) => {
            eprintln!("podbag: {e}");
            return e.exit_code();
        }
    };
    let tty = podbag::state::read_config(
        &match podbag::paths::dirs() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("podbag: {e}");
                return e.exit_code();
            }
        },
        handle.id(),
    )
    .map(|s| s.tty)
    .unwrap_or(false);
    use podbag::helper::Io;
    let result = crate::run::foreground(tty && interactive, |_| {
        let stdin = if interactive { Io::Inherit } else { Io::Null };
        handle.start_attached(stdin, Io::Inherit, Io::Inherit)
    });
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("podbag: {e}");
            e.exit_code()
        }
    }
}

/// `podbag restart`.
pub fn restart(targets: &[String], seconds: Option<i64>) -> i32 {
    each(targets, |h| {
        h.restart_configured(seconds)
            .map(|()| println!("{}", h.id()))
    })
}

pub fn stop(targets: &[String], seconds: Option<i64>) -> i32 {
    each(targets, |h| {
        h.stop_configured(seconds).map(|_| println!("{}", h.id()))
    })
}

pub fn kill(targets: &[String], signal: &str) -> i32 {
    let Some(sig) = parse_signal(signal) else {
        return report(&Error::new(
            ErrorKind::InvalidInput,
            format!("invalid signal {signal}"),
            "use a name like TERM or KILL, or a number",
            "run `kill -l` for the list",
        ));
    };
    each(targets, |h| h.kill(sig).map(|()| println!("{}", h.id())))
}

pub fn exec(a: ExecArgs) -> i32 {
    let (target, command) = a
        .args
        .split_first()
        .expect("clap requires a container and a command");
    let options = ExecOptions {
        env: a
            .env
            .iter()
            .filter_map(|e| parse_env(e, |k| std::env::var(k).ok()))
            .collect(),
        workdir: a.workdir,
        user: a.user,
        tty: a.tty,
        interactive: a.interactive,
        size: None,
    };
    let forwarded = [libc::SIGINT, libc::SIGQUIT, libc::SIGTERM, libc::SIGHUP];
    podbag::signals::block(&forwarded);
    let result = ContainerHandle::get(target).and_then(|h| {
        let _raw = (a.tty && a.interactive)
            .then(crate::run::raw_terminal)
            .flatten();
        let running = h.exec_inherit(command, &options)?;
        running.forward_signals(&forwarded);
        running.wait()
    });
    match result {
        Ok(code) => code,
        Err(e) => {
            podbag::signals::ignore(&forwarded);
            report(&e)
        }
    }
}

/// Apply `f` to each container; report errors and keep going, like Docker.
fn each(targets: &[String], f: impl Fn(&ContainerHandle) -> podbag::Result<()>) -> i32 {
    let mut code = 0;
    // One look at the container list for all of them.
    let mut lookup = ContainerHandle::lookup().ok();
    for t in targets {
        let handle = match &mut lookup {
            Some(lookup) => lookup.get(t),
            None => ContainerHandle::get(t),
        };
        if let Err(e) = handle.and_then(|h| f(&h)) {
            code = report(&e);
        }
    }
    code
}

pub(crate) fn short_image(image: &str) -> String {
    image
        .strip_prefix("docker.io/library/")
        .or_else(|| image.strip_prefix("docker.io/"))
        .unwrap_or(image)
        .to_string()
}

fn command(c: &ContainerInfo) -> String {
    let full = c.command.join(" ");
    let short: String = full.chars().take(20).collect();
    if full.chars().count() > 20 {
        format!("\"{short}…\"")
    } else {
        format!("\"{full}\"")
    }
}

/// Docker's PORTS column: `0.0.0.0:8080->80/tcp`, while the container runs.
fn ports(c: &ContainerInfo) -> String {
    if c.state.status != Status::Running {
        return String::new();
    }
    c.state
        .ports
        .iter()
        .map(|p| {
            let proto = match p.proto {
                podbag::network::Proto::Tcp => "tcp",
                podbag::network::Proto::Udp => "udp",
            };
            format!(
                "{}:{}->{}/{proto}",
                p.host_ip, p.host_port, p.container_port
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn status(c: &ContainerInfo, now: u64) -> String {
    match c.state.status {
        Status::Created => "Created".to_string(),
        Status::Running => format!(
            "Up {}{}",
            human_duration(now.saturating_sub(c.state.started.unwrap_or(now))),
            if c.state.paused {
                " (Paused)"
            } else {
                c.health.as_ref().map_or("", |h| h.status.ps_suffix())
            }
        ),
        Status::Exited => {
            let code = c.state.exit_code.map_or("?".to_string(), |c| c.to_string());
            let ago = human_duration(now.saturating_sub(c.state.finished.unwrap_or(now)));
            match c.state.oom {
                Some(reason) => format!("Exited ({code}, out of memory: {reason}) {ago} ago"),
                None => format!("Exited ({code}) {ago} ago"),
            }
        }
    }
}

/// Docker's wording for a duration in seconds.
pub(crate) fn human_duration(secs: u64) -> String {
    match secs {
        0 => "Less than a second".to_string(),
        1 => "1 second".to_string(),
        2..60 => format!("{secs} seconds"),
        60..120 => "About a minute".to_string(),
        120..3600 => format!("{} minutes", secs / 60),
        3600..7200 => "About an hour".to_string(),
        7200..172_800 => format!("{} hours", secs / 3600),
        _ => format!("{} days", secs / 86_400),
    }
}

/// The container tables: cells separated by three spaces.
pub(crate) fn print_table<const N: usize>(
    header: &[&str; N],
    rows: &[[String; N]],
) -> podbag::Result<()> {
    crate::table::print_table(header, rows, "   ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use podbag::LogLine;

    fn line(stream: Stream, time: &str, log: &str) -> LogLine {
        LogLine {
            log: log.into(),
            stream,
            time: time.into(),
            partial: false,
        }
    }

    /// The first records of a line split at the log's record limit.
    fn split(stream: Stream, time: &str, log: &str) -> LogLine {
        LogLine {
            partial: true,
            ..line(stream, time, log)
        }
    }

    /// A stream that refuses every write, like `/dev/full`.
    struct Full;

    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// What `printer` writes for each batch, on stdout and on stderr.
    fn written(
        printer: &mut LogPrinter,
        batches: &[&[LogLine]],
    ) -> std::io::Result<(Vec<u8>, Vec<u8>)> {
        let (mut output_stream, mut error_stream) = (Vec::new(), Vec::new());
        for batch in batches {
            printer.write(&mut output_stream, &mut error_stream, batch)?;
        }
        Ok((output_stream, error_stream))
    }

    fn sample() -> Vec<LogLine> {
        vec![
            line(Stream::Stdout, "2026-12-11T00:00:00.123456789Z", "ready\n"),
            line(Stream::Stderr, "2026-12-11T00:00:01.5Z", "warn\r\n"),
            line(Stream::Stdout, "2026-12-11T00:00:02Z", "no newline"),
        ]
    }

    #[test]
    fn logs_keep_their_text_by_default() -> std::io::Result<()> {
        let (output_stream, error_stream) = written(&mut LogPrinter::new(false), &[&sample()])?;
        assert_eq!(output_stream, b"ready\nno newline");
        assert_eq!(error_stream, b"warn\r\n");
        Ok(())
    }

    #[test]
    fn logs_with_timestamps_start_each_line_with_its_stored_time() -> std::io::Result<()> {
        let (output_stream, error_stream) = written(&mut LogPrinter::new(true), &[&sample()])?;
        assert_eq!(
            output_stream,
            b"2026-12-11T00:00:00.123456789Z ready\n2026-12-11T00:00:02Z no newline"
        );
        assert_eq!(error_stream, b"2026-12-11T00:00:01.5Z warn\r\n");
        Ok(())
    }

    #[test]
    fn a_line_split_into_records_gets_one_time() -> std::io::Result<()> {
        // A line longer than the log's record limit is stored as several records; on
        // stderr the line goes on between them, and under --follow across batches.
        let head = "x".repeat(podbag::shim::logbook::MAX_LINE);
        let first = [
            split(Stream::Stdout, "2026-12-11T00:00:00Z", &head),
            line(Stream::Stderr, "2026-12-11T00:00:01Z", "between\n"),
        ];
        let second = [
            line(Stream::Stdout, "2026-12-11T00:00:02Z", "tail\n"),
            line(Stream::Stdout, "2026-12-11T00:00:03Z", "next\n"),
        ];
        let (output_stream, error_stream) =
            written(&mut LogPrinter::new(true), &[&first, &second])?;
        let expected = format!("2026-12-11T00:00:00Z {head}tail\n2026-12-11T00:00:03Z next\n");
        assert_eq!(output_stream, expected.as_bytes());
        assert_eq!(error_stream, b"2026-12-11T00:00:01Z between\n");
        Ok(())
    }

    #[test]
    fn output_without_a_newline_from_each_run_gets_its_own_time() -> std::io::Result<()> {
        // `printf ready`, run twice: each run's last output is a record of its own.
        let runs = [
            line(Stream::Stdout, "2026-12-11T00:00:00Z", "ready"),
            line(Stream::Stdout, "2026-12-11T00:00:05Z", "ready"),
        ];
        let (output_stream, _) = written(&mut LogPrinter::new(true), &[&runs])?;
        assert_eq!(
            output_stream,
            b"2026-12-11T00:00:00Z ready2026-12-11T00:00:05Z ready"
        );
        let (output_stream, _) = written(&mut LogPrinter::new(false), &[&runs])?;
        assert_eq!(output_stream, b"readyready");
        Ok(())
    }

    #[test]
    fn write_errors_reach_the_caller() {
        for stream in [Stream::Stdout, Stream::Stderr] {
            let records = [line(stream, "2026-12-11T00:00:00Z", "ready\n")];
            let (mut output_stream, mut error_stream) = (Vec::new(), Vec::new());
            let result = match stream {
                Stream::Stdout => {
                    LogPrinter::new(true).write(&mut Full, &mut error_stream, &records)
                }
                Stream::Stderr => {
                    LogPrinter::new(true).write(&mut output_stream, &mut Full, &records)
                }
            };
            assert!(
                matches!(&result, Err(e) if e.kind() == std::io::ErrorKind::StorageFull),
                "{stream:?}: {result:?}"
            );
        }
    }

    #[test]
    fn the_failure_message_returns_its_own_write_error() -> std::io::Result<()> {
        let failure = std::io::Error::from(std::io::ErrorKind::StorageFull);
        let mut error_stream = Vec::new();
        write_log_failure(&mut error_stream, &failure)?;
        assert_eq!(
            String::from_utf8_lossy(&error_stream),
            format!("podbag: cannot write the logs: {failure}\n")
        );
        let result = write_log_failure(&mut Full, &failure);
        assert!(
            matches!(&result, Err(e) if e.kind() == std::io::ErrorKind::StorageFull),
            "{result:?}"
        );
        Ok(())
    }
}
