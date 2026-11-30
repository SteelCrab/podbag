//! The runc command line, which crun and runsc share: one call per subcommand.

use std::ffi::OsString;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::spec::OciRuntime;
use crate::{Error, ErrorKind, Result};

/// Calls to the OCI runtime `rt`, which logs to `log` (JSON lines).
pub struct Cli<'a> {
    rt: &'a OciRuntime,
    log: PathBuf,
}

/// Three null streams, for a call that takes no input and gives no output.
fn null() -> [Stdio; 3] {
    [Stdio::null(), Stdio::null(), Stdio::null()]
}

impl<'a> Cli<'a> {
    pub fn new(rt: &'a OciRuntime, log: PathBuf) -> Cli<'a> {
        Cli { rt, log }
    }

    /// `create --bundle B --pid-file P [--console-socket S] <id>`
    pub fn create(
        &self,
        id: &str,
        bundle: &Path,
        pid_file: &Path,
        console: Option<&Path>,
        stdio: [Stdio; 3],
    ) -> Result<()> {
        let mut args: Vec<OsString> = vec![
            "create".into(),
            "--bundle".into(),
            bundle.into(),
            "--pid-file".into(),
            pid_file.into(),
        ];
        if let Some(socket) = console {
            args.extend(["--console-socket".into(), socket.into()]);
        }
        args.push(id.into());
        self.run("create", id, args, stdio)
    }

    /// `exec --detach --pid-file P --process F [--tty --console-socket S] <id>`
    pub fn exec(
        &self,
        id: &str,
        process: &Path,
        pid_file: &Path,
        console: Option<&Path>,
        stdio: [Stdio; 3],
    ) -> Result<()> {
        let mut args: Vec<OsString> = vec![
            "exec".into(),
            "--detach".into(),
            "--pid-file".into(),
            pid_file.into(),
            "--process".into(),
            process.into(),
        ];
        if let Some(socket) = console {
            args.extend(["--tty".into(), "--console-socket".into(), socket.into()]);
        }
        args.push(id.into());
        self.run("exec in", id, args, stdio)
    }

    /// `update --resources F <id>`
    pub fn update(&self, id: &str, resources: &Path) -> Result<()> {
        self.run(
            "update",
            id,
            vec![
                "update".into(),
                "--resources".into(),
                resources.into(),
                id.into(),
            ],
            null(),
        )
    }

    /// `start <id>`
    pub fn start(&self, id: &str) -> Result<()> {
        self.run("start", id, vec!["start".into(), id.into()], null())
    }

    /// `delete --force <id>`; a container the runtime does not know is no error.
    pub fn delete(&self, id: &str) -> Result<()> {
        if !Path::new(&self.rt.root).join(id).exists() {
            return Ok(());
        }
        match self.run(
            "delete",
            id,
            vec!["delete".into(), "--force".into(), id.into()],
            null(),
        ) {
            Err(e) if e.why.contains("does not exist") || e.why.contains("not found") => Ok(()),
            done => done,
        }
    }

    /// `kill <id> <signal number>`
    pub fn kill(&self, id: &str, signal: i32) -> Result<()> {
        self.run(
            "kill",
            id,
            vec!["kill".into(), id.into(), signal.to_string().into()],
            null(),
        )
    }

    /// The runtime with its global flags, then `args`; fails with the runtime's own
    /// message (the last error in its log) when it ends with another code than 0.
    fn run(&self, verb: &str, id: &str, args: Vec<OsString>, stdio: [Stdio; 3]) -> Result<()> {
        let rt = self.rt;
        let mut cmd = Command::new(&rt.path);
        cmd.args(&rt.args)
            .arg("--root")
            .arg(&rt.root)
            .arg("--log")
            .arg(&self.log)
            .args(["--log-format", "json"]);
        if rt.systemd_cgroup {
            cmd.arg("--systemd-cgroup");
        }
        let [stdin, stdout, stderr] = stdio;
        cmd.args(args).stdin(stdin).stdout(stdout).stderr(stderr);
        // The container's processes start from the runtime's signal state: none blocked,
        // none ignored (the keeper ignores SIGHUP, SIGINT and SIGPIPE; the exec helper
        // blocks the signals it forwards).
        // SAFETY: reset_signals makes only async-signal-safe calls.
        unsafe {
            cmd.pre_exec(|| {
                crate::linux::reset_signals();
                Ok(())
            })
        };
        // Only the lines of this call tell why it failed.
        let from = std::fs::metadata(&self.log).map_or(0, |m| m.len());
        let fail = |why: String| {
            Error::new(
                ErrorKind::Runtime,
                format!(
                    "the OCI runtime {} could not {verb} container {}",
                    rt.handler,
                    crate::id::short_id(id)
                ),
                why,
                format!(
                    "check the runtime handler {} in the file given to --runtime-handlers",
                    rt.handler
                ),
            )
        };
        let status = cmd
            .status()
            .map_err(|e| fail(format!("cannot run {}: {e}", rt.path)))?;
        if status.success() {
            return Ok(());
        }
        let code = status
            .code()
            .map_or_else(|| "a signal".to_string(), |c| format!("code {c}"));
        Err(fail(last_error(&self.log, from).unwrap_or_else(|| {
            format!("{} {verb} exited with {code}", rt.path)
        })))
    }
}

/// The message of the last `"level":"error"` line in the log, after byte `from`.
fn last_error(log: &Path, from: u64) -> Option<String> {
    let mut file = std::fs::File::open(log).ok()?;
    file.seek(SeekFrom::Start(from)).ok()?;
    let mut text = String::new();
    file.take(1 << 20).read_to_string(&mut text).ok()?;
    error_in(&text)
}

fn error_in(text: &str) -> Option<String> {
    text.lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|v| v["level"] == "error")
        .filter_map(|v| v["msg"].as_str().map(str::to_string))
        .next_back()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_error_of_the_log_tells_why() {
        let text = concat!(
            "{\"level\":\"info\",\"msg\":\"starting\"}\n",
            "{\"level\":\"error\",\"msg\":\"first\"}\n",
            "not json\n",
            "{\"level\":\"error\",\"msg\":\"exec: \\\"nope\\\": not found\"}\n",
            "{\"level\":\"warning\",\"msg\":\"late\"}\n",
        );
        assert_eq!(error_in(text).as_deref(), Some("exec: \"nope\": not found"));
        assert_eq!(error_in("{\"level\":\"info\",\"msg\":\"x\"}"), None);
    }

    #[test]
    fn a_failed_call_names_the_handler_and_the_code() {
        let dir = tempfile::tempdir().unwrap();
        let rt = OciRuntime {
            handler: "broken".into(),
            path: "/bin/false".into(),
            root: dir.path().display().to_string(),
            args: Vec::new(),
            cgroups_path: String::new(),
            systemd_cgroup: false,
        };
        let cli = Cli::new(&rt, dir.path().join("log.json"));
        let e = cli.start(&"a".repeat(64)).unwrap_err();
        assert_eq!(e.kind, ErrorKind::Runtime);
        assert!(e.what.contains("broken") && e.what.contains("start"), "{e}");
        assert!(e.why.contains("/bin/false start exited with code 1"), "{e}");
        // Nothing to delete: no call at all.
        cli.delete(&"a".repeat(64)).unwrap();
    }
}
