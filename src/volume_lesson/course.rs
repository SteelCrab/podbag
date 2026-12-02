//! Steps and verification for modules that use the practice container engine.
//!
//! A course module is data (`podbag-course-v1`): its steps, the command of each CLI step,
//! and a check from a fixed set of kinds. The learner runs the commands; podbag only reads
//! the practice engine's state to check them.
use super::{Package, containers, gui};
use crate::client::{Client, ContainerSummary, Kind, VolumeSummary};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    fs,
    io::{self, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::Path,
    time::Duration,
};

pub const FORMAT: &str = "podbag-course-v1";
/// v1 with more check kinds, files for the practice directory, and `docker …` steps.
pub const FORMAT_V2: &str = "podbag-course-v2";
const MAX_FILES: usize = 8;
const FILES_LIMIT: usize = 16 * 1024;

/// Both course formats.
pub fn is_course(format: &str) -> bool {
    format == FORMAT || format == FORMAT_V2
}

/// Explicit inspect commands select a resource even when another kind uses the same name.
pub fn inspect_command_kind(command: &str) -> Option<Kind> {
    let mut words = command.split_whitespace();
    match (words.next(), words.next(), words.next()) {
        (Some("podbag" | "docker"), Some("container"), Some("inspect")) => Some(Kind::Containers),
        (Some("podbag" | "docker"), Some("volume"), Some("inspect")) => Some(Kind::Volumes),
        (Some("podbag" | "docker"), Some("network"), Some("inspect")) => Some(Kind::Networks),
        _ => None,
    }
}
/// The check kinds each UI action may complete. podbag-page's dev/docs/training.py
/// mirrors this table; its tests read it from this file, so keep one entry per line.
#[rustfmt::skip]
pub const UI_CHECKS: [(&str, &[&str]); 14] = [
    ("start", &["container-running"]),
    ("stop", &["container-stopped", "container-exited"]),
    ("restart", &["container-restarted", "container-running"]),
    ("pause", &["container-paused"]),
    ("resume", &["container-running", "container-published"]),
    ("remove", &["container-absent"]),
    ("logs", &["output-has-line", "output-contains"]),
    ("inspect", &["output-contains", "output-has-line"]),
    ("pull", &["image-exists"]),
    ("remove-image", &["image-absent"]),
    ("create-volume", &["volume-exists"]),
    ("remove-volume", &["volume-absent"]),
    ("remove-network", &["network-absent"]),
    ("prune", &["containers-empty", "volumes-empty", "image-absent", "network-absent"]),
];
pub const PRUNE_KINDS: [&str; 4] = ["containers", "images", "volumes", "networks"];
/// The browser step's UI action: not a module action.
pub const OPEN_WEB: &str = "open-web";

/// What a learner does in a UI to complete a step. One variant per `UI_CHECKS` row, in
/// the same order.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum UiAction {
    Start,
    Stop,
    Restart,
    Pause,
    Resume,
    Remove,
    Logs,
    Inspect,
    Pull,
    RemoveImage,
    CreateVolume,
    RemoveVolume,
    RemoveNetwork,
    Prune,
}

impl UiAction {
    const ALL: [UiAction; 14] = [
        Self::Start,
        Self::Stop,
        Self::Restart,
        Self::Pause,
        Self::Resume,
        Self::Remove,
        Self::Logs,
        Self::Inspect,
        Self::Pull,
        Self::RemoveImage,
        Self::CreateVolume,
        Self::RemoveVolume,
        Self::RemoveNetwork,
        Self::Prune,
    ];

    pub fn as_str(self) -> &'static str {
        UI_CHECKS[self as usize].0
    }

    pub fn parse(text: &str) -> Option<UiAction> {
        Self::ALL.into_iter().find(|action| action.as_str() == text)
    }

    /// The check kinds this action may complete.
    pub fn checks(self) -> &'static [&'static str] {
        UI_CHECKS[self as usize].1
    }
}

/// A step's UI form: the action and the object it acts on (a name, or for `prune` one
/// of `PRUNE_KINDS`).
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Ui {
    pub action: UiAction,
    pub name: String,
}

impl Ui {
    /// The UI with `{port}` in its name set to PORT.
    pub fn with_port(&self, port: u16) -> Ui {
        Ui {
            action: self.action,
            name: self.name.replace("{port}", &port.to_string()),
        }
    }
}

pub const ACTIVE: &str = "active-course-session";
const MAX_STEPS: usize = 40;

/// How a step is checked. CLI kinds read the practice engine after the learner's command;
/// `desktop-*` kinds are done by an action in Podbag Desktop.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Check {
    NetworkExists {
        name: String,
    },
    NetworkAbsent {
        name: String,
    },
    VolumeExists {
        name: String,
    },
    VolumesEmpty,
    ContainersEmpty,
    ContainerRunning {
        name: String,
    },
    ContainerPublished {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<String>,
    },
    ContainerExited {
        name: String,
        code: i64,
    },
    ContainerAbsent {
        name: String,
    },
    StdoutEquals {
        text: String,
    },
    OutputHasLine {
        text: String,
    },
    Finish,
    // podbag-course-v2
    ImageExists {
        name: String,
    },
    ImageAbsent {
        name: String,
    },
    ContainerCreated {
        name: String,
    },
    ContainerStopped {
        name: String,
    },
    ContainerPaused {
        name: String,
    },
    ContainerHealthy {
        name: String,
    },
    ContainerRestarted {
        name: String,
        count: u32,
    },
    ContainerInNetwork {
        name: String,
        network: String,
    },
    ContainerNotInNetwork {
        name: String,
        network: String,
    },
    VolumeAbsent {
        name: String,
    },
    OutputContains {
        text: String,
    },
    FileExists {
        path: String,
    },
    DesktopInspectExited {
        name: String,
    },
    DesktopPorts {
        name: String,
    },
    DesktopBrowser {
        name: String,
        page: String,
    },
    DesktopStop {
        name: String,
    },
    DesktopInspectVolume {
        name: String,
    },
    DesktopDeleteVolume {
        name: String,
    },
}

impl Check {
    /// The check's kind as written in a module file, like `container-stopped`.
    pub fn kind(&self) -> String {
        let value = serde_json::to_value(self).expect("a check is JSON");
        value["kind"]
            .as_str()
            .expect("a check has a kind")
            .to_owned()
    }

    pub fn in_desktop(&self) -> bool {
        matches!(
            self,
            Self::DesktopInspectExited { .. }
                | Self::DesktopPorts { .. }
                | Self::DesktopBrowser { .. }
                | Self::DesktopStop { .. }
                | Self::DesktopInspectVolume { .. }
                | Self::DesktopDeleteVolume { .. }
        )
    }

    /// The check with `{port}` in its names and texts set to PORT.
    pub fn with_port(&self, port: u16) -> Check {
        let text = serde_json::to_string(self).expect("a check is JSON");
        serde_json::from_str(&text.replace("{port}", &port.to_string())).expect("still a check")
    }

    /// Kinds that need `FORMAT_V2`.
    fn is_v2(&self) -> bool {
        matches!(
            self,
            Self::ImageExists { .. }
                | Self::ImageAbsent { .. }
                | Self::ContainerCreated { .. }
                | Self::ContainerStopped { .. }
                | Self::ContainerPaused { .. }
                | Self::ContainerHealthy { .. }
                | Self::ContainerRestarted { .. }
                | Self::ContainerInNetwork { .. }
                | Self::ContainerNotInNetwork { .. }
                | Self::VolumeAbsent { .. }
                | Self::OutputContains { .. }
                | Self::FileExists { .. }
        )
    }

    /// The names and texts the check compares with.
    fn values(&self) -> Vec<&str> {
        match self {
            Self::ContainerInNetwork { name, network }
            | Self::ContainerNotInNetwork { name, network } => vec![name, network],
            Self::OutputContains { text } => vec![text],
            Self::FileExists { path } => vec![path],
            Self::ImageExists { name }
            | Self::ImageAbsent { name }
            | Self::ContainerCreated { name }
            | Self::ContainerStopped { name }
            | Self::ContainerPaused { name }
            | Self::ContainerHealthy { name }
            | Self::ContainerRestarted { name, .. }
            | Self::VolumeAbsent { name } => vec![name],
            Self::VolumesEmpty | Self::ContainersEmpty | Self::Finish => vec![],
            Self::ContainerPublished { name, page } => std::iter::once(name.as_str())
                .chain(page.as_deref())
                .collect(),
            Self::DesktopBrowser { name, page } => vec![name, page],
            Self::StdoutEquals { text } | Self::OutputHasLine { text } => vec![text],
            Self::NetworkExists { name }
            | Self::NetworkAbsent { name }
            | Self::VolumeExists { name }
            | Self::ContainerRunning { name }
            | Self::ContainerExited { name, .. }
            | Self::ContainerAbsent { name }
            | Self::DesktopInspectExited { name }
            | Self::DesktopPorts { name }
            | Self::DesktopStop { name }
            | Self::DesktopInspectVolume { name }
            | Self::DesktopDeleteVolume { name } => vec![name],
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct StepDef {
    pub key: String,
    pub names: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    pub check: Check,
    /// The UI action that completes the step, for the Desktop and the TUI. Read leniently:
    /// see `lenient_ui` and `drop_foreign_ui`.
    #[serde(
        default,
        deserialize_with = "lenient_ui",
        skip_serializing_if = "Option::is_none"
    )]
    pub ui: Option<Ui>,
}

/// A step's `ui` with an action this app does not know (a later app's) is no `ui`: the
/// step stays a CLI step, and the module still installs. podbag-page refuses one. Only a
/// known action needs `name`.
fn lenient_ui<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Ui>, D::Error> {
    #[derive(Deserialize)]
    struct Raw {
        action: String,
        name: Option<String>,
    }
    let Some(raw) = Option::<Raw>::deserialize(d)? else {
        return Ok(None);
    };
    let Some(action) = UiAction::parse(&raw.action) else {
        return Ok(None);
    };
    let name = raw
        .name
        .ok_or_else(|| serde::de::Error::missing_field("name"))?;
    Ok(Some(Ui { action, name }))
}

/// A step's `ui` whose action does not complete its check (outside `UI_CHECKS`) is no
/// `ui`, as `lenient_ui`: a later app may pair them. podbag-page refuses one.
pub fn drop_foreign_ui(package: &mut Package) {
    for step in &mut package.steps {
        if step
            .ui
            .as_ref()
            .is_some_and(|ui| !ui.action.checks().contains(&step.check.kind().as_str()))
        {
            step.ui = None;
        }
    }
}

/// The steps of a course module, as a practice session keeps them.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Course {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    pub steps: Vec<StepDef>,
    /// Written into the practice directory when the session starts.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub files: BTreeMap<String, String>,
}

fn plain(text: &str) -> bool {
    !text.trim().is_empty() && !text.chars().any(char::is_control)
}

/// Whether COMMAND is one plain podbag command when a learner pastes it into a shell:
/// outside quotes no operators, substitutions, redirections or patterns; inside double
/// quotes no expansions. Single quotes keep everything as text, so `sh -c '…'` for the
/// container stays possible.
fn shell_safe(command: &str) -> bool {
    let command = command.replace("{port}", "8080");
    let mut quote = None;
    for c in command.chars() {
        match quote {
            Some('\'') if c == '\'' => quote = None,
            Some('\'') => {}
            Some(_) if c == '"' => quote = None,
            Some(_) if matches!(c, '$' | '`' | '\\' | '!') => return false,
            Some(_) => {}
            None if c == '\'' || c == '"' => quote = Some(c),
            None if "|&;<>()$`\\*?[]{}~#!".contains(c) => return false,
            None => {}
        }
    }
    quote.is_none()
}

/// What the practice session keeps in its directory: a module file cannot use these names.
const SESSION_NAMES: [&str; 10] = [
    "bin",
    "run",
    "data",
    "config",
    "ui",
    "docker",
    "api.sock",
    "disk.img",
    "console.log",
    "verified",
];

/// A path for a module file: in the practice directory, not over the session's own files.
fn file_path(path: &str) -> bool {
    let first = path.split('/').next().unwrap_or("").to_ascii_lowercase();
    practice_path(path) && !SESSION_NAMES.contains(&first.as_str())
}

/// A docker command that talks to the practice engine: no global options before the
/// command (`-H`, `--context`, `--config` would reach another engine) and no `context`.
fn practice_docker(command: &str) -> bool {
    let mut words = command.split_whitespace().skip(1);
    words
        .next()
        .is_some_and(|word| !word.starts_with('-') && word != "context")
}

/// A relative path in the practice directory: plain names, no `..`.
fn practice_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 200
        && path.split('/').all(|part| {
            !part.is_empty()
                && part != "."
                && part != ".."
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        })
}

fn invalid(why: &str) -> io::Error {
    io::Error::other(format!("Invalid course module: {why}."))
}

/// Refuses a course module the app cannot check safely: see the module format in
/// docs/usage.md.
pub fn validate(package: &Package) -> io::Result<()> {
    let id = package.id.as_deref().unwrap_or("");
    if id.is_empty()
        || id.len() > 40
        || !id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
    {
        return Err(invalid("the id must be 1-40 of a-z, 0-9 and -"));
    }
    if super::reserved(id) {
        return Err(invalid(&format!("the id {id} is taken")));
    }
    if package.port.is_some_and(|port| port < 1024) {
        return Err(invalid("the port must be 1024-65535"));
    }
    if package
        .translations
        .get("en")
        .is_none_or(|words| words.url.is_none())
    {
        return Err(invalid("the English translation needs the guide's url"));
    }
    if package.translations.values().any(|words| {
        words.url.as_deref().is_some_and(|url| {
            !url.starts_with("https://podbag.dev/") || url.chars().any(char::is_whitespace)
        })
    }) {
        return Err(invalid("guide links must be on https://podbag.dev/"));
    }
    let v2 = package.format == FORMAT_V2;
    if !v2 && !package.files.is_empty() {
        return Err(invalid("files need podbag-course-v2"));
    }
    if package.files.len() > MAX_FILES
        || package.files.values().map(String::len).sum::<usize>() > FILES_LIMIT
        || !package.files.keys().all(|path| file_path(path))
        || package.files.values().any(|text| {
            text.chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t')
        })
    {
        return Err(invalid(
            "files are at most 8 plain text files, 16 KiB in all, under the practice directory",
        ));
    }
    if package.port.is_none() && package.files.values().any(|text| text.contains("{port}")) {
        return Err(invalid("files use {port} without a port"));
    }
    if package.steps.is_empty() || package.steps.len() > MAX_STEPS {
        return Err(invalid("a course has 1-40 steps"));
    }
    let mut keys = HashSet::new();
    for step in &package.steps {
        let key_ok = !step.key.is_empty()
            && step.key.len() <= 40
            && step.key.bytes().all(|c| c.is_ascii_alphanumeric());
        if !key_ok || !keys.insert(step.key.as_str()) {
            return Err(invalid(&format!("bad or repeated step key {:?}", step.key)));
        }
        if !step.names.contains_key("en") || !step.names.values().all(|name| plain(name)) {
            return Err(invalid(&format!("step {} needs an English name", step.key)));
        }
        if step.check.is_v2() && !v2 {
            return Err(invalid(&format!(
                "step {} needs podbag-course-v2 for its check",
                step.key
            )));
        }
        if matches!(&step.check, Check::FileExists { path } if !practice_path(path)) {
            return Err(invalid(&format!("step {} checks a path outside", step.key)));
        }
        if package.port.is_none() && step.check.values().iter().any(|v| v.contains("{port}")) {
            return Err(invalid(&format!(
                "step {} uses {{port}} without a port",
                step.key
            )));
        }
        if !step.check.values().into_iter().all(plain) {
            return Err(invalid(&format!(
                "step {} has an empty check value",
                step.key
            )));
        }
        let finish = step.check == Check::Finish;
        let command_ok = match step.command.as_deref() {
            None => step.check.in_desktop(),
            Some("exit") => finish,
            Some(command) => {
                !step.check.in_desktop()
                    && !finish
                    && (command.starts_with("podbag ")
                        || (v2 && command.starts_with("docker ") && practice_docker(command)))
                    && plain(command)
                    && shell_safe(command)
                    && command.len() <= 1000
                    && (package.port.is_some() || !command.contains("{port}"))
            }
        };
        if !command_ok {
            return Err(invalid(&format!(
                "step {} has a command it cannot have",
                step.key
            )));
        }
        if let Some(ui) = &step.ui {
            let name_ok = plain(&ui.name)
                && !ui.name.contains(char::is_whitespace)
                && ui.name.len() <= 200
                && (ui.action != UiAction::Prune || PRUNE_KINDS.contains(&ui.name.as_str()))
                && (package.port.is_some() || !ui.name.contains("{port}"));
            if !name_ok {
                return Err(invalid(&format!(
                    "step {} has a ui it cannot have",
                    step.key
                )));
            }
        }
    }
    let last = package.steps.last().unwrap();
    if last.key != "finish" || last.check != Check::Finish {
        return Err(invalid("the last step is finish, with the command exit"));
    }
    Ok(())
}
const STATE: &str = "run/course.json";

/// What a CLI step's check reads from the learner's command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Output {
    None,
    Stdout,
    /// stdout, then stderr.
    All,
}

impl StepDef {
    /// The command shown and accepted for this step, with the attempt's port.
    pub fn command(&self, port: u16) -> Option<String> {
        self.command
            .as_ref()
            .map(|command| command.replace("{port}", &port.to_string()))
    }

    /// Steps that publish the attempt's port (`127.0.0.1:{port}:…`): a used port changes
    /// the command first. Other uses of `{port}` reach what such a step published.
    pub fn publishes_port(&self) -> bool {
        self.command
            .as_deref()
            .is_some_and(|command| command.contains("127.0.0.1:{port}:"))
    }

    pub fn output(&self) -> Output {
        match self.check {
            Check::StdoutEquals { .. } => Output::Stdout,
            Check::OutputHasLine { .. } | Check::OutputContains { .. } => Output::All,
            _ => Output::None,
        }
    }

    /// A step the learner runs with the Docker CLI (`bin/docker` in the practice directory).
    pub fn is_docker(&self) -> bool {
        self.command
            .as_deref()
            .is_some_and(|command| command.starts_with("docker "))
    }

    pub fn is_finish(&self) -> bool {
        self.check == Check::Finish
    }

    /// What a UI does for this step, with the attempt's port: the module's `ui`, or the
    /// UI form of a desktop-* check ("inspect", "stop", "remove-volume", "open-web").
    pub fn ui_form(&self, port: u16) -> Option<(&'static str, String)> {
        if let Some(ui) = &self.ui {
            return Some((ui.action.as_str(), ui.with_port(port).name));
        }
        match self.check.with_port(port) {
            Check::DesktopInspectExited { name }
            | Check::DesktopPorts { name }
            | Check::DesktopInspectVolume { name } => Some(("inspect", name)),
            Check::DesktopStop { name } => Some(("stop", name)),
            Check::DesktopDeleteVolume { name } => Some(("remove-volume", name)),
            Check::DesktopBrowser { name, .. } => Some((OPEN_WEB, name)),
            _ => None,
        }
    }

    /// Checks the practice engine after the learner ran this step's command.
    pub fn verify_cli(&self, root: &Path, port: u16, output: &[u8]) -> io::Result<()> {
        let client = containers::client(root);
        let containers = || client.containers().map_err(io::Error::other);
        let text = || std::str::from_utf8(output).unwrap_or("");
        let check = self.check.with_port(port);
        let verified = match &check {
            Check::NetworkExists { name } | Check::NetworkAbsent { name } => {
                let listed = client
                    .networks()
                    .map_err(io::Error::other)?
                    .iter()
                    .any(|net| &net.name == name);
                listed == matches!(check, Check::NetworkExists { .. })
            }
            Check::VolumeExists { name } => client
                .volumes()
                .map_err(io::Error::other)?
                .iter()
                .any(|vol| &vol.name == name),
            Check::VolumesEmpty => client.volumes().map_err(io::Error::other)?.is_empty(),
            Check::ContainersEmpty => containers()?.is_empty(),
            Check::ContainerRunning { name } => containers()?
                .iter()
                .any(|row| row.name() == name && row.state == "running"),
            Check::ContainerPublished { name, page } => {
                containers()?
                    .iter()
                    .any(|row| row.name() == name && published(row, port))
                    // A copied page shows the container reached what it needs; it exits
                    // otherwise.
                    && page.as_deref().is_none_or(|page| {
                        wait_for_page(port, page, Duration::from_secs(5)).is_ok()
                    })
            }
            Check::ContainerExited { name, code } => {
                // `run -d` returns after the launch; the wait endpoint gives the real exit code.
                let reply = client
                    .call("POST", &format!("/containers/{name}/wait"), None)
                    .map_err(io::Error::other)?;
                reply["StatusCode"].as_i64() == Some(*code)
            }
            Check::ContainerAbsent { name } => containers()?.iter().all(|row| row.name() != name),
            Check::StdoutEquals { text: expected } => {
                text().trim_end_matches(['\r', '\n']) == expected
            }
            Check::OutputHasLine { text: expected } => {
                text().lines().any(|line| line.trim() == expected)
            }
            Check::ImageExists { name } | Check::ImageAbsent { name } => {
                let found = client
                    .images()
                    .map_err(io::Error::other)?
                    .iter()
                    .any(|image| image.repo_tags.iter().any(|tag| same_image(tag, name)));
                found == matches!(check, Check::ImageExists { .. })
            }
            Check::ContainerCreated { name }
            | Check::ContainerStopped { name }
            | Check::ContainerPaused { name } => {
                let state = match check {
                    Check::ContainerCreated { .. } => "created",
                    Check::ContainerStopped { .. } => "exited",
                    _ => "paused",
                };
                // `kill` and `pause` return before the state changes.
                poll(Duration::from_secs(10), || {
                    containers()
                        .ok()?
                        .iter()
                        .any(|row| row.name() == name && row.state == state)
                        .then_some(())
                })
            }
            Check::ContainerHealthy { name } => poll(Duration::from_secs(30), || {
                let detail = client.inspect(Kind::Containers, name).ok()?;
                (detail["State"]["Health"]["Status"] == "healthy").then_some(())
            }),
            Check::ContainerRestarted { name, count } => poll(Duration::from_secs(20), || {
                let detail = client.inspect(Kind::Containers, name).ok()?;
                (detail["RestartCount"].as_u64()? >= u64::from(*count)).then_some(())
            }),
            Check::ContainerInNetwork { name, network }
            | Check::ContainerNotInNetwork { name, network } => {
                let detail = client
                    .inspect(Kind::Containers, name)
                    .map_err(io::Error::other)?;
                let attached = detail["NetworkSettings"]["Networks"]
                    .as_object()
                    .is_some_and(|networks| networks.contains_key(network));
                attached == matches!(check, Check::ContainerInNetwork { .. })
            }
            Check::VolumeAbsent { name } => client
                .volumes()
                .map_err(io::Error::other)?
                .iter()
                .all(|vol| &vol.name != name),
            Check::OutputContains { text: expected } => text().contains(expected.as_str()),
            // validate() keeps the path inside the practice directory.
            Check::FileExists { path } => root.join(path).is_file(),
            Check::Finish
            | Check::DesktopInspectExited { .. }
            | Check::DesktopPorts { .. }
            | Check::DesktopBrowser { .. }
            | Check::DesktopStop { .. }
            | Check::DesktopInspectVolume { .. }
            | Check::DesktopDeleteVolume { .. } => false,
        };
        if verified { Ok(()) } else { Err(unmet()) }
    }
}

fn unmet() -> io::Error {
    io::Error::other("The practice result did not match this step.")
}

#[derive(Serialize, Clone)]
pub struct Instruction {
    pub key: String,
    pub names: BTreeMap<String, String>,
    pub command: Option<String>,
    /// The step's module `ui`, with the course's port.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui: Option<Ui>,
}

/// The steps as Training lists them, with the course's own port.
pub fn instructions(course: &Course) -> Vec<Instruction> {
    let port = course.port.unwrap_or(0);
    course
        .steps
        .iter()
        .map(|step| Instruction {
            key: step.key.clone(),
            names: step.names.clone(),
            command: step.command(port),
            ui: step.ui.as_ref().map(|ui| ui.with_port(port)),
        })
        .collect()
}

/// A course attempt in a practice session. It keeps its own copy of the course, so a
/// module update during the session does not change its steps.
#[derive(Deserialize, Serialize)]
pub struct Attempt {
    module: String,
    index: usize,
    pub port: u16,
    course: Course,
}

impl Attempt {
    pub fn start(root: &Path, course: &Course) -> io::Result<()> {
        let port = match course.port {
            Some(preferred) => available_port(preferred)?,
            None => 0,
        };
        prepare(root, course, port)?;
        Self {
            module: course.id.clone(),
            index: 0,
            port,
            course: course.clone(),
        }
        .save(root)
    }

    pub fn active(root: &Path) -> bool {
        root.join(STATE).is_file()
    }

    fn save(&self, root: &Path) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(root.join("run"))?;
        serde_json::to_writer(file.as_file_mut(), self)?;
        file.persist(root.join(STATE))?;
        Ok(())
    }

    pub fn read(root: &Path) -> io::Result<Self> {
        Ok(serde_json::from_slice(&fs::read(root.join(STATE))?)?)
    }

    pub fn lock(root: &Path) -> io::Result<fs::File> {
        let file = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(root.join("run/course.lock"))?;
        file.lock()?;
        Ok(file)
    }

    pub fn index(&self) -> usize {
        self.index
    }

    pub fn steps(&self) -> &[StepDef] {
        &self.course.steps
    }

    pub fn module(&self) -> &str {
        &self.module
    }

    pub fn step(&self) -> io::Result<StepDef> {
        self.course
            .steps
            .get(self.index)
            .cloned()
            .ok_or_else(|| io::Error::other("Invalid Training step."))
    }

    pub fn advance(&mut self, root: &Path) -> io::Result<()> {
        self.index += 1;
        self.save(root)
    }

    pub fn refresh_port(&mut self, root: &Path) -> io::Result<bool> {
        if TcpListener::bind((Ipv4Addr::LOCALHOST, self.port)).is_ok() {
            return Ok(false);
        }
        self.port = available_port(self.port)?;
        self.save(root)?;
        Ok(true)
    }
}

/// Asks READY every half second until it answers or WITHIN has gone.
fn poll(within: Duration, mut ready: impl FnMut() -> Option<()>) -> bool {
    let deadline = std::time::Instant::now() + within;
    loop {
        if ready().is_some() {
            return true;
        }
        if std::time::Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// An image name as the engine lists it: `busybox` is `docker.io/library/busybox:latest`.
fn normal_image(name: &str) -> String {
    let name = name
        .strip_prefix("docker.io/")
        .or_else(|| name.strip_prefix("index.docker.io/"))
        .map(|rest| rest.strip_prefix("library/").unwrap_or(rest))
        .unwrap_or(name);
    let last = name.rsplit('/').next().unwrap_or(name);
    if last.contains(':') || last.contains('@') {
        name.to_owned()
    } else {
        format!("{name}:latest")
    }
}

/// Image names compare as the engine lists them (`busybox` = docker.io/library/busybox:latest).
pub fn same_image(a: &str, b: &str) -> bool {
    normal_image(a) == normal_image(b)
}

/// The script that sends `docker …` in the practice shell to `podbag lab docker-step`.
const DOCKER_WRAPPER: &str = "#!/bin/sh\nexec \"$PODBAG_BIN\" lab docker-step \"$@\"\n";

/// Writes the course's files, and the docker wrapper when a step uses the Docker CLI.
fn prepare(root: &Path, course: &Course, port: u16) -> io::Result<()> {
    for (path, text) in &course.files {
        // Folder by folder, never through a link, and never over a file that is there.
        let mut folder = root.to_path_buf();
        let parts: Vec<_> = path.split('/').collect();
        for part in &parts[..parts.len() - 1] {
            folder.push(part);
            match fs::symlink_metadata(&folder) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(io::Error::other(format!("{path}: not a folder"))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => fs::create_dir(&folder)?,
                Err(e) => return Err(e),
            }
        }
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(folder.join(parts[parts.len() - 1]))?;
        file.write_all(text.replace("{port}", &port.to_string()).as_bytes())?;
    }
    if course.steps.iter().any(StepDef::is_docker) {
        fs::create_dir_all(root.join("bin"))?;
        let wrapper = root.join("bin/docker");
        fs::write(&wrapper, DOCKER_WRAPPER)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755))?;
        }
    }
    Ok(())
}

fn available_port(preferred: u16) -> io::Result<u16> {
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, preferred))
        .or_else(|_| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)))?;
    Ok(socket.local_addr()?.port())
}

fn published(row: &ContainerSummary, port: u16) -> bool {
    row.state == "running"
        && row.ports.iter().any(|p| {
            p.public_port == port
                && p.private_port == 8080
                && p.kind == "tcp"
                && p.ip == "127.0.0.1"
        })
}

/// check_page until it passes or WITHIN has gone: a new container's server starts a
/// moment after its published port does.
fn wait_for_page(port: u16, expected: &str, within: Duration) -> io::Result<()> {
    let deadline = std::time::Instant::now() + within;
    loop {
        match check_page(port, expected) {
            Err(e) if std::time::Instant::now() >= deadline => return Err(e),
            Err(_) => std::thread::sleep(Duration::from_millis(200)),
            ok => return ok,
        }
    }
}

fn check_page(port: u16, expected: &str) -> io::Result<()> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let timeout = Duration::from_secs(2);
    let mut connection = TcpStream::connect_timeout(&address, timeout)?;
    connection.set_read_timeout(Some(timeout))?;
    connection.set_write_timeout(Some(timeout))?;
    connection.write_all(b"GET / HTTP/1.0\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut reply = String::new();
    connection.take(8192).read_to_string(&mut reply)?;
    let matched = reply.split_once("\r\n\r\n").is_some_and(|(head, body)| {
        head.lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            == Some("200")
            && body.trim() == expected
    });
    if matched {
        Ok(())
    } else {
        Err(io::Error::other(
            "The published page did not return the expected content.",
        ))
    }
}

#[derive(Serialize)]
pub struct Snapshot {
    module: String,
    session: String,
    stage: String,
    command: Option<String>,
    containers: Vec<ContainerSummary>,
    volumes: Vec<VolumeSummary>,
    detail: Option<serde_json::Value>,
    /// The current step's module `ui`, with the attempt's port.
    ui: Option<Ui>,
    /// Log text after a logs step.
    text: Option<String>,
    web: Option<Web>,
    stop: Option<String>,
    inspect_container: Option<String>,
    remove_volume: Option<String>,
}

#[derive(Serialize)]
struct Web {
    container: String,
    port: u16,
    ready: bool,
    url: String,
}

/// Desktop's view of the practice session, after doing ACTION when the current step allows it.
pub fn view(
    library: &Path,
    action: &str,
    expected: Option<&str>,
    target: &str,
) -> io::Result<Option<Snapshot>> {
    let Some((session, root)) =
        gui::session_root(library, ACTIVE, containers::PREFIX, action, expected)?
    else {
        return Ok(None);
    };
    if !Attempt::active(&root) || root.join("run/closing").exists() {
        return if action == "status" {
            Ok(None)
        } else {
            Err(io::Error::other("The practice session has ended."))
        };
    }
    let _lock = if action == "status" {
        None
    } else {
        Some(Attempt::lock(&root)?)
    };
    let mut attempt = Attempt::read(&root)?;
    let client = containers::client(&root);
    let rows = client.containers().map_err(io::Error::other)?;
    let volumes = client.volumes().map_err(io::Error::other)?;
    let row = |name: &str| {
        rows.iter()
            .find(|row| row.name() == name)
            .ok_or_else(|| io::Error::other("The practice container was not found."))
    };
    let step = attempt.step()?;
    let port = attempt.port;
    let check = step.check.with_port(port);
    // The desktop-* arms match the container ID (or the volume name) Desktop sends, do
    // the step's engine action, then share desktop_check with ui_step.
    let shown = match (action, &check) {
        ("status", _) => Shown::default(),
        // A step with a module `ui`: Desktop sends the name. The action and the name must
        // match before anything changes on the engine. An inspect of another listed volume
        // only shows it, below.
        _ if step.ui.as_ref().is_some_and(|ui| {
            ui.action.as_str() == action
                && !(ui.action == UiAction::Inspect
                    && ui.with_port(port).name != target
                    && volumes.iter().any(|v| v.name == target))
        }) =>
        {
            expects(&step, port, action, target)?;
            perform(&client, action, target)?;
            ui_step(&root, &mut attempt, action, target, None, None)?
        }
        ("inspect-failed", Check::DesktopInspectExited { name })
        | ("ports", Check::DesktopPorts { name })
            if row(name)?.id == target =>
        {
            let shown = desktop_check(&client, port, &check)?;
            attempt.advance(&root)?;
            shown
        }
        ("open-web" | "show-web", Check::DesktopBrowser { name, .. })
            if row(name)?.id == target =>
        {
            let shown = desktop_check(&client, port, &check)?;
            if action == "open-web" {
                attempt.advance(&root)?;
            }
            shown
        }
        ("stop", Check::DesktopStop { name }) if row(name)?.id == target => {
            client
                .container_action(target, "stop")
                .map_err(io::Error::other)?;
            let shown = desktop_check(&client, port, &check)?;
            attempt.advance(&root)?;
            shown
        }
        ("inspect", Check::DesktopInspectVolume { name }) if name == target => {
            let shown = desktop_check(&client, port, &check)?;
            attempt.advance(&root)?;
            shown
        }
        // Any listed volume may be inspected; only the step's own advances.
        ("inspect" | "inspect-volume", _) if volumes.iter().any(|v| v.name == target) => Shown {
            detail: Some(
                client
                    .inspect(Kind::Volumes, target)
                    .map_err(io::Error::other)?,
            ),
            text: None,
        },
        ("remove", Check::DesktopDeleteVolume { name }) if name == target => {
            client
                .remove(Kind::Volumes, target, false)
                .map_err(io::Error::other)?;
            let shown = desktop_check(&client, port, &check)?;
            attempt.advance(&root)?;
            shown
        }
        _ => {
            return Err(io::Error::other(
                "This action is unavailable for the current practice step.",
            ));
        }
    };
    Ok(Some(snapshot(&root, session, &attempt, shown)?))
}

/// Does ACTION on NAME with the practice engine, as Desktop's buttons ask. logs, inspect
/// and open-web change nothing (the check reads them). Unknown: "Unknown practice action."
pub fn perform(client: &Client, action: &str, name: &str) -> io::Result<()> {
    let done = match action {
        "start" | "stop" | "restart" | "pause" => client.container_action(name, action),
        "resume" => client.container_action(name, "unpause"),
        "remove" => {
            let busy = client
                .containers()
                .map_err(io::Error::other)?
                .iter()
                .any(|row| {
                    row.name() == name && matches!(row.state.as_str(), "running" | "paused")
                });
            client.remove(Kind::Containers, name, busy)
        }
        "pull" => client.pull(name, |_| {}),
        // By name: removes only that tag.
        "remove-image" => client.remove(Kind::Images, name, false),
        "create-volume" => client.create_volume(name),
        "remove-volume" => client.remove(Kind::Volumes, name, false),
        "remove-network" => client.remove(Kind::Networks, name, false),
        "prune" => {
            let Some(kind) = Kind::ALL.into_iter().find(|kind| kind.segment() == name) else {
                return Err(io::Error::other("Unknown practice action."));
            };
            client.prune(kind).map(drop)
        }
        "logs" | "inspect" | OPEN_WEB => Ok(()),
        _ => return Err(io::Error::other("Unknown practice action.")),
    };
    done.map_err(io::Error::other)
}

/// What the check read and the UI may show: inspect JSON, log text.
#[derive(Default)]
struct Shown {
    detail: Option<serde_json::Value>,
    text: Option<String>,
}

/// The session as a UI shows it after a step: the current step and the practice objects.
fn snapshot(root: &Path, session: String, attempt: &Attempt, shown: Shown) -> io::Result<Snapshot> {
    let client = containers::client(root);
    let step = attempt.step()?;
    let check = step.check.with_port(attempt.port);
    let web = match &check {
        Check::DesktopPorts { name } | Check::DesktopBrowser { name, .. } => Some(Web {
            container: name.clone(),
            port: attempt.port,
            ready: matches!(check, Check::DesktopBrowser { .. }),
            url: format!("http://127.0.0.1:{}/", attempt.port),
        }),
        _ => None,
    };
    let named = |wanted: fn(&Check) -> Option<&String>| wanted(&check).cloned();
    Ok(Snapshot {
        stop: named(|c| match c {
            Check::DesktopStop { name } => Some(name),
            _ => None,
        }),
        inspect_container: named(|c| match c {
            Check::DesktopInspectExited { name } => Some(name),
            _ => None,
        }),
        remove_volume: named(|c| match c {
            Check::DesktopDeleteVolume { name } => Some(name),
            _ => None,
        }),
        command: step.command(attempt.port),
        ui: step.ui.as_ref().map(|ui| ui.with_port(attempt.port)),
        stage: step.key,
        module: attempt.module.clone(),
        session,
        containers: client.containers().map_err(io::Error::other)?,
        volumes: client.volumes().map_err(io::Error::other)?,
        detail: shown.detail,
        text: shown.text,
        web,
    })
}

/// Ok when ACTION on NAME is STEP's UI form with PORT (`same_image` for `pull` and
/// `remove-image`, exact otherwise); else the step's own action and name. The TUI asks it
/// before an action of the step's kind runs.
pub fn expects(step: &StepDef, port: u16, action: &str, name: &str) -> io::Result<()> {
    let Some((expected_action, expected_name)) = step.ui_form(port) else {
        return Err(io::Error::other(
            "This step is done with its command in the training shell.",
        ));
    };
    let same_name = if matches!(expected_action, "pull" | "remove-image") {
        same_image(&expected_name, name)
    } else {
        expected_name == name
    };
    if expected_action == action && same_name {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "This step is {expected_action} {expected_name}."
        )))
    }
}

/// The one check of a desktop-* step after its UI action. Desktop's `view` and `ui_step`
/// both call it, so the two UIs share one rule (unmet: "The practice result did not match
/// this step."):
/// desktop-inspect-exited → the row is `exited`; desktop-ports → `published(row, port)`;
/// desktop-inspect-volume → the volume is listed (`detail` = its inspect JSON);
/// desktop-stop → poll 10 s for `exited` (as `ContainerStopped`); desktop-delete-volume →
/// the volume is not listed; desktop-browser → `published` and `check_page`.
fn desktop_check(client: &Client, port: u16, check: &Check) -> io::Result<Shown> {
    let rows = || client.containers().map_err(io::Error::other);
    let row_is = |name: &str, ok: &dyn Fn(&ContainerSummary) -> bool| -> io::Result<bool> {
        Ok(rows()?.iter().any(|row| row.name() == name && ok(row)))
    };
    let listed = |name: &str| -> io::Result<bool> {
        Ok(client
            .volumes()
            .map_err(io::Error::other)?
            .iter()
            .any(|vol| vol.name == name))
    };
    let mut shown = Shown::default();
    let verified = match check {
        Check::DesktopInspectExited { name } => row_is(name, &|row| row.state == "exited")?,
        Check::DesktopPorts { name } => row_is(name, &|row| published(row, port))?,
        Check::DesktopInspectVolume { name } => {
            let found = listed(name)?;
            if found {
                shown.detail = Some(
                    client
                        .inspect(Kind::Volumes, name)
                        .map_err(io::Error::other)?,
                );
            }
            found
        }
        // `stop` may return before the state changes.
        Check::DesktopStop { name } => poll(Duration::from_secs(10), || {
            row_is(name, &|row| row.state == "exited")
                .ok()?
                .then_some(())
        }),
        Check::DesktopDeleteVolume { name } => !listed(name)?,
        Check::DesktopBrowser { name, page } => {
            let up = row_is(name, &|row| published(row, port))?;
            if up {
                check_page(port, page).map_err(|e| {
                    io::Error::other(format!("Check the published page and try again: {e}"))
                })?;
            }
            up
        }
        _ => false,
    };
    if verified { Ok(shown) } else { Err(unmet()) }
}

/// The inspect details of NAME: a container, else a volume, else a network.
fn inspect_named(client: &Client, name: &str) -> io::Result<serde_json::Value> {
    let kind = if client
        .containers()
        .map_err(io::Error::other)?
        .iter()
        .any(|row| row.name() == name)
    {
        Kind::Containers
    } else if client
        .volumes()
        .map_err(io::Error::other)?
        .iter()
        .any(|vol| vol.name == name)
    {
        Kind::Volumes
    } else if client
        .networks()
        .map_err(io::Error::other)?
        .iter()
        .any(|net| net.name == name)
    {
        Kind::Networks
    } else {
        return Err(unmet());
    };
    client.inspect(kind, name).map_err(io::Error::other)
}

/// Under the caller's lock: when the current step's UI form is ACTION on NAME, check it on
/// the practice engine and advance. SEEN: the inspect details the UI showed, which an
/// inspect step checks instead of inspecting again.
fn ui_step(
    root: &Path,
    attempt: &mut Attempt,
    action: &str,
    name: &str,
    seen: Option<serde_json::Value>,
    open_web: Option<fn(u16) -> io::Result<()>>,
) -> io::Result<Shown> {
    let step = attempt.step()?;
    let port = attempt.port;
    expects(&step, port, action, name)?;
    let client = containers::client(root);
    let shown = match step.ui.as_ref().map(|ui| ui.action) {
        None => desktop_check(&client, port, &step.check.with_port(port))?,
        Some(UiAction::Logs) => {
            let lines = client
                .logs(name, 1000, false)
                .map_err(io::Error::other)?
                .collect::<io::Result<Vec<_>>>()?;
            let text = lines.join("\n");
            step.verify_cli(root, port, text.as_bytes())?;
            Shown {
                text: Some(text),
                ..Shown::default()
            }
        }
        Some(UiAction::Inspect) => {
            // The details the UI showed (the TUI's), or a fresh inspect (Desktop's).
            let detail = match seen {
                Some(detail) => detail,
                None => match step.command.as_deref().and_then(inspect_command_kind) {
                    Some(kind) => client.inspect(kind, name).map_err(io::Error::other)?,
                    None => inspect_named(&client, name)?,
                },
            };
            let text = serde_json::to_string_pretty(&detail)?;
            step.verify_cli(root, port, text.as_bytes())?;
            Shown {
                detail: Some(detail),
                ..Shown::default()
            }
        }
        Some(_) => {
            step.verify_cli(root, port, b"")?;
            Shown::default()
        }
    };
    if action == OPEN_WEB
        && let Some(open) = open_web
    {
        open(port)?;
    }
    attempt.advance(root)?;
    Ok(shown)
}

/// A UI did ACTION on NAME: under the course lock, check and advance.
pub fn ui_action(root: &Path, action: &str, name: &str) -> io::Result<Snapshot> {
    locked_ui_step(root, None, action, name, None, None)?
        .ok_or_else(|| io::Error::other("Invalid Training step."))
}

/// A UI action the TUI reports once it has worked: ACTION on NAME, done for the step
/// with key STEP.
#[derive(Clone, Debug)]
pub struct UiReport {
    pub step: String,
    pub action: String,
    pub name: String,
    /// The inspect details the UI showed: an inspect step checks them.
    pub seen: Option<serde_json::Value>,
}

/// As `ui_action`, while the attempt is still at REPORT's step. Ok(None): another report
/// for that step has advanced it (two inspects before the first report), and nothing changes.
pub fn ui_report(root: &Path, report: &UiReport) -> io::Result<Option<Snapshot>> {
    ui_report_with_browser(root, report, None)
}

/// After the browser step's HTTP response and container match, hand the verified loopback
/// port to the browser. A failed handoff leaves the attempt at the same step.
pub fn ui_report_with_browser(
    root: &Path,
    report: &UiReport,
    open_web: Option<fn(u16) -> io::Result<()>>,
) -> io::Result<Option<Snapshot>> {
    locked_ui_step(
        root,
        Some(&report.step),
        &report.action,
        &report.name,
        report.seen.clone(),
        open_web,
    )
}

/// Under the course lock: `ui_step` (with SEEN) when the attempt is at step STEP (any step
/// for None).
fn locked_ui_step(
    root: &Path,
    step: Option<&str>,
    action: &str,
    name: &str,
    seen: Option<serde_json::Value>,
    open_web: Option<fn(u16) -> io::Result<()>>,
) -> io::Result<Option<Snapshot>> {
    if !Attempt::active(root) || root.join("run/closing").exists() {
        return Err(io::Error::other("The practice session has ended."));
    }
    let _lock = Attempt::lock(root)?;
    let mut attempt = Attempt::read(root)?;
    if let Some(key) = step
        && attempt.step()?.key != key
    {
        return Ok(None);
    }
    let shown = ui_step(root, &mut attempt, action, name, seen, open_web)?;
    let session = root
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    snapshot(root, session, &attempt, shown).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::client::fake::{Answer, FakeEngine, json as reply, small_engine};
    use serde_json::json;

    fn fixture(id: &str) -> Course {
        let text = match id {
            "web-basics" => include_str!("../../tests/fixtures/training/web-basics.podbag"),
            "web-service-recovery" => {
                include_str!("../../tests/fixtures/training/web-service-recovery.podbag")
            }
            "container-network" => {
                include_str!("../../tests/fixtures/training/container-network.podbag")
            }
            "volume-persistence" => {
                include_str!("../../tests/fixtures/training/volume-persistence.podbag")
            }
            _ => unreachable!(),
        };
        crate::volume_lesson::parse_package(text)
            .unwrap()
            .course()
            .unwrap()
    }

    fn step(course: &Course, key: &str) -> StepDef {
        course.steps.iter().find(|s| s.key == key).unwrap().clone()
    }

    /// An attempt at INDEX of COURSE, in a new session directory.
    fn attempt_at(course: &Course, index: usize) -> (tempfile::TempDir, Attempt) {
        let dir = tempfile::tempdir().unwrap();
        let attempt = attempt_in(dir.path(), course, index);
        (dir, attempt)
    }

    /// An attempt at INDEX of COURSE in ROOT, with its run/ folder.
    fn attempt_in(root: &Path, course: &Course, index: usize) -> Attempt {
        fs::create_dir(root.join("run")).unwrap();
        Attempt::start(root, course).unwrap();
        let mut attempt = Attempt::read(root).unwrap();
        attempt.index = index;
        attempt.save(root).unwrap();
        attempt
    }

    #[test]
    fn recovery_steps_require_the_missing_title_message() {
        let dir = tempfile::tempdir().unwrap();
        let logs = step(&fixture("web-service-recovery"), "readRecoveryLogs");
        assert_eq!(logs.output(), Output::All);
        assert!(
            logs.verify_cli(dir.path(), 0, b"SITE_TITLE is required\n")
                .is_ok()
        );
        assert!(
            logs.verify_cli(dir.path(), 0, b"Listening on 8080\n")
                .is_err()
        );
    }

    #[test]
    fn network_steps_have_unique_keys_and_the_shown_commands() {
        let steps = instructions(&fixture("container-network"));
        let keys: Vec<_> = steps.iter().map(|step| step.key.as_str()).collect();
        assert_eq!(
            keys,
            [
                "createNetwork",
                "runApi",
                "callByName",
                "runFront",
                "ports",
                "browser",
                "stop",
                "remove",
                "removeApi",
                "deleteNetwork",
                "finish",
            ]
        );
        let command = |key| {
            steps
                .iter()
                .find(|step| step.key == key)
                .and_then(|step| step.command.clone())
                .unwrap()
        };
        assert_eq!(command("createNetwork"), "podbag network create lab-net");
        assert!(command("runApi").starts_with("podbag run -d --name api --network lab-net "));
        assert!(!command("runApi").contains("127.0.0.1:"));
        assert_eq!(
            command("callByName"),
            "podbag run --rm --network lab-net docker.io/library/busybox:1.37.0 wget -qO- http://api:8080/"
        );
        assert!(
            command("runFront").contains("--name web --network lab-net -p 127.0.0.1:18083:8080 ")
        );
        assert!(command("runFront").contains("wget -qO /www/index.html http://api:8080/"));
        assert_eq!(command("remove"), "podbag rm web");
        assert_eq!(command("removeApi"), "podbag rm -f api");
        assert_eq!(command("deleteNetwork"), "podbag network rm lab-net");
        let names = &steps[0].names;
        assert_eq!(names["ko"], "CLI에서 네트워크 만들기");
    }

    #[test]
    fn calling_by_name_needs_the_api_page() {
        let dir = tempfile::tempdir().unwrap();
        let call = step(&fixture("container-network"), "callByName");
        assert_eq!(call.output(), Output::Stdout);
        assert!(call.verify_cli(dir.path(), 0, b"Hello from api\n").is_ok());
        assert!(
            call.verify_cli(dir.path(), 0, b"Hello from api\r\n")
                .is_ok()
        );
        assert!(
            call.verify_cli(dir.path(), 0, b"wget: bad address 'api:8080'\n")
                .is_err()
        );
        assert!(call.verify_cli(dir.path(), 0, b"").is_err());
    }

    #[test]
    fn a_used_port_updates_the_front_command() {
        let course = fixture("container-network");
        let (dir, mut attempt) = attempt_at(&course, 3);
        let root = dir.path();
        let reserved = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        attempt.port = reserved.local_addr().unwrap().port();
        attempt.save(root).unwrap();
        let front = attempt.step().unwrap();
        assert_eq!(front.key, "runFront");
        // course_command refreshes the port of these steps before the learner's command runs.
        assert!(front.publishes_port());
        assert!(!step(&course, "runApi").publishes_port());
        assert!(!step(&course, "callByName").publishes_port());
        assert_eq!(front.output(), Output::None);
        assert!(attempt.refresh_port(root).unwrap());
        let stored = Attempt::read(root).unwrap();
        assert_ne!(stored.port, reserved.local_addr().unwrap().port());
        assert!(
            stored
                .step()
                .unwrap()
                .command(stored.port)
                .unwrap()
                .contains(&format!("127.0.0.1:{}:8080", stored.port))
        );
    }

    #[test]
    fn a_used_port_updates_the_command_in_this_attempt() {
        let (dir, mut attempt) = attempt_at(&fixture("web-basics"), 0);
        let root = dir.path();
        let reserved = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        attempt.port = reserved.local_addr().unwrap().port();
        attempt.save(root).unwrap();
        assert!(attempt.refresh_port(root).unwrap());
        assert_ne!(attempt.port, reserved.local_addr().unwrap().port());
        let stored = Attempt::read(root).unwrap();
        assert_eq!(stored.port, attempt.port);
        assert!(
            stored
                .step()
                .unwrap()
                .command(stored.port)
                .unwrap()
                .contains(&format!("127.0.0.1:{}:8080", attempt.port))
        );
    }

    #[test]
    fn a_session_keeps_its_course_copy() {
        let library = tempfile::tempdir().unwrap();
        let library = library.path();
        let text = include_str!("../../tests/fixtures/training/web-basics.podbag");
        let module = crate::volume_lesson::install(library, text).unwrap();
        let installed = crate::volume_lesson::read(library, &module)
            .unwrap()
            .unwrap();
        let session = tempfile::tempdir().unwrap();
        fs::create_dir(session.path().join("run")).unwrap();
        Attempt::start(session.path(), &installed.course().unwrap()).unwrap();
        // A sync replaces the installed module while the session runs.
        crate::volume_lesson::install(library, &text.replace("\"runWeb\"", "\"runServer\""))
            .unwrap();
        let stored = Attempt::read(session.path()).unwrap();
        assert_eq!(stored.step().unwrap().key, "runWeb");
        assert!(!stored.step().unwrap().is_finish());
    }

    /// The web-basics fixture with UI set on step KEY, parsed as a module file.
    fn with_ui(text: &str, key: &str, ui: serde_json::Value) -> io::Result<Package> {
        let mut module: serde_json::Value = serde_json::from_str(text).unwrap();
        let step = module["steps"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|step| step["key"] == key)
            .unwrap();
        step["ui"] = ui;
        crate::volume_lesson::parse_package(&module.to_string())
    }

    #[test]
    fn the_ui_table_is_the_specs() {
        assert_eq!(UI_CHECKS.len(), 14);
        for (name, checks) in UI_CHECKS {
            let action = UiAction::parse(name).unwrap();
            assert_eq!(action.as_str(), name);
            assert_eq!(action.checks(), checks);
        }
        // Every variant, in the table's order, with serde's name equal to the table's.
        let all = [
            UiAction::Start,
            UiAction::Stop,
            UiAction::Restart,
            UiAction::Pause,
            UiAction::Resume,
            UiAction::Remove,
            UiAction::Logs,
            UiAction::Inspect,
            UiAction::Pull,
            UiAction::RemoveImage,
            UiAction::CreateVolume,
            UiAction::RemoveVolume,
            UiAction::RemoveNetwork,
            UiAction::Prune,
        ];
        assert_eq!(all.map(UiAction::as_str), UI_CHECKS.map(|(name, _)| name));
        for action in all {
            assert_eq!(serde_json::to_value(action).unwrap(), action.as_str());
        }
        assert_eq!(
            UiAction::Stop.checks(),
            ["container-stopped", "container-exited"]
        );
        assert_eq!(
            UiAction::Resume.checks(),
            ["container-running", "container-published"]
        );
        assert_eq!(UiAction::parse("kill"), None);
        assert_eq!(
            Check::ContainerStopped { name: "web".into() }.kind(),
            "container-stopped"
        );
    }

    #[test]
    fn a_step_may_name_its_ui() {
        let web = include_str!("../../tests/fixtures/training/web-basics.podbag");
        let package = with_ui(
            web,
            "remove",
            json!({"action": "remove", "name": "lab-web"}),
        )
        .unwrap();
        let step = package.steps.iter().find(|s| s.key == "remove").unwrap();
        assert_eq!(
            step.ui,
            Some(Ui {
                action: UiAction::Remove,
                name: "lab-web".into()
            })
        );
        // Without ui, nothing is written: the file stays as released apps read it.
        let run = package.steps.iter().find(|s| s.key == "runWeb").unwrap();
        assert!(serde_json::to_value(run).unwrap().get("ui").is_none());
        assert_eq!(package.format, FORMAT); // a v1 module may have ui
        let ui = Ui {
            action: UiAction::Remove,
            name: "app-{port}".into(),
        };
        assert_eq!(ui.with_port(8080).name, "app-8080");
    }

    #[test]
    fn ui_follows_the_rules() {
        let web = include_str!("../../tests/fixtures/training/web-basics.podbag");
        let volumes = include_str!("../../tests/fixtures/training/volume-persistence.podbag"); // no port
        // Package has no Debug: .err().unwrap(), not unwrap_err().
        let refused = |text, key, ui| with_ui(text, key, ui).err().unwrap().to_string();
        let rule = "has a ui it cannot have";
        assert!(refused(web, "remove", json!({"action": "remove", "name": " "})).contains(rule));
        assert!(
            refused(
                web,
                "remove",
                json!({"action": "remove", "name": "lab web"})
            )
            .contains(rule)
        );
        assert!(
            refused(
                volumes,
                "checkVolumes",
                json!({"action": "prune", "name": "things"})
            )
            .contains(rule)
        );
        assert!(
            refused(
                volumes,
                "removeWriter",
                json!({"action": "remove", "name": "app-{port}"})
            )
            .contains(rule)
        );
        assert!(refused(web, "remove", json!({"action": "remove"})).contains("name"));
        assert!(
            with_ui(
                volumes,
                "checkVolumes",
                json!({"action": "prune", "name": "volumes"})
            )
            .is_ok()
        );
    }

    #[test]
    fn a_ui_this_app_does_not_know_leaves_a_cli_step() {
        // A later app's action, or a pairing outside UI_CHECKS: the module installs and the
        // step has no ui (podbag-page refuses them when a module is written).
        let web = include_str!("../../tests/fixtures/training/web-basics.podbag");
        let ui_of = |key: &str, ui| {
            let package = with_ui(web, key, ui).unwrap_or_else(|e| panic!("{key}: {e}"));
            let step = package.steps.into_iter().find(|s| s.key == key).unwrap();
            (step.ui, step.command)
        };
        let (ui, command) = ui_of("remove", json!({"action": "future-thing", "name": "x"}));
        assert_eq!((ui, command.as_deref()), (None, Some("podbag rm lab-web")));
        // A later app's action may need no name.
        assert_eq!(ui_of("remove", json!({"action": "future-thing"})).0, None);
        // runApi is container-running: stop does not complete it.
        let network = include_str!("../../tests/fixtures/training/container-network.podbag");
        let package = with_ui(network, "runApi", json!({"action": "stop", "name": "api"})).unwrap();
        let run = package.steps.iter().find(|s| s.key == "runApi").unwrap();
        assert_eq!(
            (&run.ui, run.check.kind().as_str()),
            (&None, "container-running")
        );
        assert_eq!(
            ui_of("remove", json!({"action": "stop", "name": "lab-web"})).0,
            None
        );
        assert_eq!(
            ui_of("stop", json!({"action": "stop", "name": "lab-web"})).0,
            None
        ); // desktop-stop
        // It installs.
        let mut module: serde_json::Value = serde_json::from_str(web).unwrap();
        module["steps"][4]["ui"] = json!({"action": "future-thing", "name": "x"});
        let dir = tempfile::tempdir().unwrap();
        let installed = crate::volume_lesson::install(dir.path(), &module.to_string()).unwrap();
        let record = crate::volume_lesson::read(dir.path(), &installed)
            .unwrap()
            .unwrap();
        assert_eq!(record.package.steps[4].key, "remove");
        assert_eq!(record.package.steps[4].ui, None);
    }

    fn cli_step(command: &str, check: Check) -> StepDef {
        StepDef {
            key: "step".into(),
            names: BTreeMap::from([("en".into(), "A step".into())]),
            command: Some(command.into()),
            check,
            ui: None,
        }
    }

    #[test]
    fn output_contains_reads_stdout_and_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let step = cli_step(
            "docker ps -a",
            Check::OutputContains {
                text: "CONTAINER ID".into(),
            },
        );
        assert_eq!(step.output(), Output::All);
        assert!(
            step.verify_cli(dir.path(), 0, b"CONTAINER ID   IMAGE\n")
                .is_ok()
        );
        assert!(step.verify_cli(dir.path(), 0, b"Cannot connect\n").is_err());
        assert!(step.is_docker());
        assert!(!cli_step("podbag ps", Check::ContainersEmpty).is_docker());
    }

    #[test]
    fn file_exists_looks_in_the_practice_directory() {
        let dir = tempfile::tempdir().unwrap();
        let step = cli_step(
            "podbag export app -o out/app.tar",
            Check::FileExists {
                path: "out/app.tar".into(),
            },
        );
        assert!(step.verify_cli(dir.path(), 0, b"").is_err());
        fs::create_dir(dir.path().join("out")).unwrap();
        fs::write(dir.path().join("out/app.tar"), b"tar").unwrap();
        assert!(step.verify_cli(dir.path(), 0, b"").is_ok());
    }

    #[test]
    fn a_session_writes_its_files_and_the_docker_wrapper() {
        let mut course = fixture("web-basics");
        course.files = BTreeMap::from([
            ("Dockerfile".into(), "FROM busybox:1.37.0\n".into()),
            ("site/index.html".into(), "Hello\n".into()),
        ]);
        let (dir, _) = attempt_at(&course, 0);
        let root = dir.path();
        assert_eq!(
            fs::read_to_string(root.join("Dockerfile")).unwrap(),
            "FROM busybox:1.37.0\n"
        );
        assert_eq!(
            fs::read_to_string(root.join("site/index.html")).unwrap(),
            "Hello\n"
        );
        assert!(
            !root.join("bin/docker").exists(),
            "no docker steps, no wrapper"
        );

        course.steps[0].command = Some("docker ps".into());
        let (dir, _) = attempt_at(&course, 0);
        let wrapper = fs::read_to_string(dir.path().join("bin/docker")).unwrap();
        assert!(wrapper.contains("lab docker-step"), "{wrapper}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(dir.path().join("bin/docker"))
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o111, 0o111);
        }
    }

    #[test]
    fn image_names_match_with_or_without_the_registry() {
        assert!(same_image(
            "busybox:1.37.0",
            "docker.io/library/busybox:1.37.0"
        ));
        assert!(same_image(
            "docker.io/library/busybox:1.37.0",
            "busybox:1.37.0"
        ));
        assert!(same_image(
            "127.0.0.1:5000/my/app:1",
            "127.0.0.1:5000/my/app:1"
        ));
        assert!(!same_image("busybox:1.36.0", "busybox:1.37.0"));
        assert!(!same_image("my/busybox:1.37.0", "busybox:1.37.0"));
    }

    #[test]
    fn only_publishing_steps_refresh_the_port() {
        let check = || Check::ContainersEmpty;
        assert!(
            cli_step("podbag run -d -p 127.0.0.1:{port}:5000 registry", check()).publishes_port()
        );
        assert!(
            !cli_step("podbag push 127.0.0.1:{port}/training/busybox:1", check()).publishes_port()
        );
        assert!(
            !cli_step(
                "podbag tag busybox 127.0.0.1:{port}/training/busybox:1",
                check()
            )
            .publishes_port()
        );
    }

    #[test]
    fn the_port_reaches_check_values_and_files() {
        let image = Check::ImageExists {
            name: "127.0.0.1:{port}/training/busybox:1".into(),
        };
        assert_eq!(
            image.with_port(18105),
            Check::ImageExists {
                name: "127.0.0.1:18105/training/busybox:1".into()
            }
        );
        let mut course = fixture("web-basics");
        course.files = BTreeMap::from([(
            "compose.yaml".into(),
            "ports: [\"127.0.0.1:{port}:8080\"]\n".into(),
        )]);
        let (dir, attempt) = attempt_at(&course, 0);
        assert_eq!(
            fs::read_to_string(dir.path().join("compose.yaml")).unwrap(),
            format!("ports: [\"127.0.0.1:{}:8080\"]\n", attempt.port)
        );
    }

    #[cfg(unix)]
    #[test]
    fn files_never_replace_what_is_there() {
        let mut course = fixture("web-basics");
        course.files = BTreeMap::from([("notes.txt".into(), "from the module\n".into())]);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("run")).unwrap();
        let outside = tempfile::NamedTempFile::new().unwrap();
        fs::write(outside.path(), "keep me").unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("notes.txt")).unwrap();
        assert!(Attempt::start(root, &course).is_err());
        assert_eq!(fs::read_to_string(outside.path()).unwrap(), "keep me");

        // Nor through a linked folder.
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::create_dir(root.join("run")).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), root.join("site")).unwrap();
        course.files = BTreeMap::from([("site/index.html".into(), "x".into())]);
        assert!(Attempt::start(root, &course).is_err());
        assert!(!elsewhere.path().join("index.html").exists());
    }

    #[test]
    fn the_practice_socket_matches_the_engine() {
        let root = Path::new("/p");
        let socket = containers::socket(root);
        if cfg!(target_os = "macos") {
            assert_eq!(socket, root.join("run/docker.sock"));
        } else {
            assert_eq!(socket, root.join("api.sock"));
        }
    }

    /// A server that drops the first FAILS connections, then serves the api page.
    fn late_server(fails: usize) -> (u16, std::thread::JoinHandle<()>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for (n, stream) in listener.incoming().enumerate() {
                let mut stream = stream.unwrap();
                if n < fails {
                    continue;
                }
                let mut request = [0; 128];
                let _ = stream.read(&mut request).unwrap();
                write!(stream, "HTTP/1.0 200 OK\r\n\r\nHello from api\n").unwrap();
                return;
            }
        });
        (port, server)
    }

    #[test]
    fn the_front_check_waits_for_the_copied_page() {
        // The published port answers before httpd in the container does.
        let (port, server) = late_server(2);
        assert!(wait_for_page(port, "Hello from api", Duration::from_secs(5)).is_ok());
        server.join().unwrap();
        // web never got the page from api: the step fails.
        let (port, _server) = late_server(usize::MAX);
        let started = std::time::Instant::now();
        assert!(wait_for_page(port, "Hello from api", Duration::from_millis(600)).is_err());
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn opening_the_page_checks_the_status_and_body() {
        for (status, body, expected) in [
            ("200 OK", "My Podbag site\n", true),
            ("404 Not Found", "My Podbag site\n", false),
            ("200 OK", "An unrelated service\n", false),
        ] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = std::thread::spawn(move || {
                let (mut stream, _) = listener.accept().unwrap();
                let mut request = [0; 128];
                let _ = stream.read(&mut request).unwrap();
                write!(stream, "HTTP/1.0 {status}\r\n\r\n{body}").unwrap();
            });
            assert_eq!(check_page(port, "My Podbag site").is_ok(), expected);
            server.join().unwrap();
        }
    }

    /// A session of COURSE at step KEY; its practice socket leads to a fake engine.
    #[cfg(unix)]
    fn practice(
        course: &Course,
        key: &str,
        answer: impl Fn(&str, &str) -> Answer + Send + Sync + 'static,
    ) -> (tempfile::TempDir, FakeEngine) {
        let index = course.steps.iter().position(|s| s.key == key).unwrap();
        let (dir, _) = attempt_at(course, index);
        let engine = FakeEngine::start(answer);
        std::os::unix::fs::symlink(engine.socket(), containers::socket(dir.path())).unwrap();
        (dir, engine)
    }

    /// small_engine, but GET /containers/json lists ROWS and GET /images/json lists IMAGES.
    #[cfg(unix)]
    fn engine(
        rows: serde_json::Value,
        images: serde_json::Value,
    ) -> impl Fn(&str, &str) -> Answer + Send + Sync + 'static {
        move |method: &str, path: &str| match (method, path.split('?').next().unwrap_or(path)) {
            ("GET", "/containers/json") => reply(200, rows.clone()),
            ("GET", "/images/json") => reply(200, images.clone()),
            _ => small_engine(method, path),
        }
    }

    #[cfg(unix)]
    fn row(name: &str, state: &str) -> serde_json::Value {
        json!({"Id": format!("id-{name}"), "Names": [format!("/{name}")], "Image": "busybox",
            "State": state, "Status": state, "Ports": []})
    }

    /// COURSE with `ui` {ACTION, NAME} on step KEY (no validation: the engine tests need none).
    fn ui_on(mut course: Course, key: &str, action: UiAction, name: &str) -> Course {
        let step = course.steps.iter_mut().find(|s| s.key == key).unwrap();
        step.ui = Some(Ui {
            action,
            name: name.into(),
        });
        course
    }

    /// web-basics with ui {remove, lab-web} on "remove".
    #[cfg(unix)]
    fn web_basics_with_ui() -> Course {
        ui_on(fixture("web-basics"), "remove", UiAction::Remove, "lab-web")
    }

    /// COURSE with its first step replaced by a CLI step KEY: COMMAND, CHECK and `ui` {ACTION, NAME}.
    #[cfg(unix)]
    fn first_step(
        mut course: Course,
        key: &str,
        command: &str,
        check: Check,
        action: UiAction,
        name: &str,
    ) -> Course {
        course.steps[0] = StepDef {
            key: key.into(),
            ui: Some(Ui {
                action,
                name: name.into(),
            }),
            ..cli_step(command, check)
        };
        course
    }

    /// A logs body as the engine streams it: per line [1, 0, 0, 0], the length as u32 BE, the
    /// line (as small_engine builds its logs).
    #[cfg(unix)]
    fn log_frames(lines: &[&str]) -> Vec<u8> {
        let mut raw = Vec::new();
        for line in lines {
            raw.extend([1u8, 0, 0, 0]);
            raw.extend((line.len() as u32).to_be_bytes());
            raw.extend(line.as_bytes());
        }
        raw
    }

    #[cfg(unix)]
    #[test]
    fn ui_action_checks_the_engine_then_advances() {
        let course = web_basics_with_ui();
        let (dir, _engine) = practice(&course, "remove", engine(json!([]), json!([])));
        ui_action(dir.path(), "remove", "lab-web").unwrap();
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "finish"
        );
    }

    #[cfg(unix)]
    #[test]
    fn ui_action_refuses_other_steps_and_names() {
        let course = web_basics_with_ui();
        let (dir, _e) = practice(&course, "runWeb", engine(json!([]), json!([])));
        assert_eq!(
            ui_action(dir.path(), "remove", "lab-web")
                .err()
                .unwrap()
                .to_string(),
            "This step is done with its command in the training shell."
        );
        let (dir, _e) = practice(&course, "remove", engine(json!([]), json!([])));
        for (action, name) in [("remove", "web"), ("stop", "lab-web")] {
            assert_eq!(
                ui_action(dir.path(), action, name)
                    .err()
                    .unwrap()
                    .to_string(),
                "This step is remove lab-web."
            );
        }
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "remove"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_unmet_check_does_not_advance() {
        let (dir, _e) = practice(
            &web_basics_with_ui(),
            "remove",
            engine(json!([row("lab-web", "exited")]), json!([])),
        );
        assert_eq!(
            ui_action(dir.path(), "remove", "lab-web")
                .err()
                .unwrap()
                .to_string(),
            "The practice result did not match this step."
        );
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "remove"
        );
    }

    #[cfg(unix)]
    #[test]
    fn logs_and_inspect_read_what_the_ui_shows() {
        let recovery = ui_on(
            fixture("web-service-recovery"),
            "readRecoveryLogs",
            UiAction::Logs,
            "lab-web",
        );
        let logs = |line: &'static str| {
            move |method: &str, path: &str| -> Answer {
                if path.split('?').next() == Some("/containers/lab-web/logs") {
                    (
                        200,
                        "application/vnd.docker.multiplexed-stream",
                        log_frames(&[line]),
                    )
                } else {
                    small_engine(method, path)
                }
            }
        };
        let (dir, _e) = practice(&recovery, "readRecoveryLogs", logs("Listening on 8080\n"));
        assert_eq!(
            ui_action(dir.path(), "logs", "lab-web")
                .err()
                .unwrap()
                .to_string(),
            "The practice result did not match this step."
        );
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "readRecoveryLogs"
        );
        let (dir, _e) = practice(
            &recovery,
            "readRecoveryLogs",
            logs("SITE_TITLE is required\n"),
        );
        ui_action(dir.path(), "logs", "lab-web").unwrap();
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "removeFailed"
        );

        // inspect: the check reads the inspect JSON, pretty-printed, as the UI shows it.
        let course = first_step(
            fixture("web-basics"),
            "inspectApp",
            "podbag inspect app",
            Check::OutputContains {
                text: "\"Status\": \"running\"".into(),
            },
            UiAction::Inspect,
            "app",
        );
        let state = |status: &'static str| {
            let lists = engine(json!([row("app", "running")]), json!([]));
            move |method: &str, path: &str| -> Answer {
                if (method, path) == ("GET", "/containers/app/json") {
                    reply(200, json!({"Id": "id-app", "State": {"Status": status}}))
                } else {
                    lists(method, path)
                }
            }
        };
        let (dir, _e) = practice(&course, "inspectApp", state("exited"));
        assert_eq!(
            ui_action(dir.path(), "inspect", "app")
                .err()
                .unwrap()
                .to_string(),
            "The practice result did not match this step."
        );
        let (dir, _e) = practice(&course, "inspectApp", state("running"));
        ui_action(dir.path(), "inspect", "app").unwrap();
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "ports"
        );
    }

    #[cfg(unix)]
    #[test]
    fn image_names_match_like_the_cli() {
        let full = "docker.io/library/busybox:1.37.0";
        let course = first_step(
            fixture("web-basics"),
            "pull",
            &format!("podbag pull {full}"),
            Check::ImageExists { name: full.into() },
            UiAction::Pull,
            full,
        );
        let images = || json!([{"Id": "sha256:1", "RepoTags": [full]}]);
        let (dir, _e) = practice(&course, "pull", engine(json!([]), images()));
        assert_eq!(
            ui_action(dir.path(), "pull", "busybox:1.36.0")
                .err()
                .unwrap()
                .to_string(),
            format!("This step is pull {full}.")
        );
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "pull"
        );
        // The short name, as a learner types it in the TUI's pull form.
        ui_action(dir.path(), "pull", "busybox:1.37.0").unwrap();
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "ports"
        );
        // Not pulled yet: the name matches, the check does not.
        let (dir, _e) = practice(&course, "pull", engine(json!([]), json!([])));
        assert_eq!(
            ui_action(dir.path(), "pull", full)
                .err()
                .unwrap()
                .to_string(),
            "The practice result did not match this step."
        );
    }

    #[cfg(unix)]
    #[test]
    fn ui_names_use_the_attempts_port() {
        let name = "127.0.0.1:{port}/training/busybox:1";
        let mut course = first_step(
            fixture("web-basics"),
            "pullBack",
            &format!("podbag pull {name}"),
            Check::ImageExists { name: name.into() },
            UiAction::Pull,
            name,
        );
        course.port = Some(18105);
        let (dir, _e) = practice(
            &course,
            "pullBack",
            engine(
                json!([]),
                json!([{"Id": "sha256:1", "RepoTags": ["127.0.0.1:18999/training/busybox:1"]}]),
            ),
        );
        let mut attempt = Attempt::read(dir.path()).unwrap();
        attempt.port = 18999; // as refresh_port does when 18105 is taken
        attempt.save(dir.path()).unwrap();
        assert_eq!(
            ui_action(dir.path(), "pull", "127.0.0.1:18105/training/busybox:1")
                .err()
                .unwrap()
                .to_string(),
            "This step is pull 127.0.0.1:18999/training/busybox:1."
        );
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "pullBack"
        );
        ui_action(dir.path(), "pull", "127.0.0.1:18999/training/busybox:1").unwrap();
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "ports"
        );
    }

    #[cfg(unix)]
    #[test]
    fn desktop_steps_have_a_ui_form() {
        let course = fixture("web-basics");
        assert_eq!(
            step(&course, "stop").ui_form(0),
            Some(("stop", "lab-web".into()))
        );
        assert_eq!(
            step(&course, "ports").ui_form(0),
            Some(("inspect", "lab-web".into()))
        );
        assert_eq!(
            step(&course, "browser").ui_form(0),
            Some((OPEN_WEB, "lab-web".into()))
        );
        assert_eq!(step(&course, "runWeb").ui_form(0), None);
        let volumes = fixture("volume-persistence");
        assert_eq!(
            step(&volumes, "inspect").ui_form(0),
            Some(("inspect", "training-data".into()))
        );
        assert_eq!(
            step(&volumes, "delete").ui_form(0),
            Some(("remove-volume", "training-data".into()))
        );
        // The TUI's stop does a desktop-stop step.
        let (dir, _e) = practice(
            &course,
            "stop",
            engine(json!([row("lab-web", "exited")]), json!([])),
        );
        ui_action(dir.path(), "stop", "lab-web").unwrap();
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "remove"
        );
    }
    #[cfg(unix)]
    #[test]
    fn perform_sends_each_actions_request() {
        let engine = FakeEngine::start(small_engine); // web running, job exited
        let c = &engine.client;
        let sent = |action, name| {
            let before = engine.requests().len();
            perform(c, action, name).unwrap();
            engine.requests()[before..].to_vec()
        };
        assert!(sent("start", "job").contains(&"POST /containers/job/start".to_string()));
        assert!(sent("resume", "web").contains(&"POST /containers/web/unpause".to_string()));
        assert!(sent("remove", "web").contains(&"DELETE /containers/web?force=1".to_string()));
        assert!(sent("remove", "job").contains(&"DELETE /containers/job".to_string()));
        assert_eq!(
            sent("remove-image", "my-busybox:1"),
            ["DELETE /images/my-busybox:1"]
        );
        assert!(sent("create-volume", "x")[0].starts_with("POST /volumes/create"));
        assert_eq!(sent("remove-volume", "pgdata"), ["DELETE /volumes/pgdata"]);
        assert_eq!(sent("remove-network", "app"), ["DELETE /networks/app"]);
        assert!(sent("prune", "volumes")[0].starts_with("POST /volumes/prune"));
        assert!(sent("pull", "busybox:1.37.0")[0].starts_with("POST /images/create?fromImage="));
        for quiet in ["logs", "inspect", OPEN_WEB] {
            assert!(sent(quiet, "web").is_empty());
        }
        assert_eq!(
            perform(c, "kill", "web").unwrap_err().to_string(),
            "Unknown practice action."
        );
    }

    /// A Desktop session as `view` finds it.
    #[cfg(unix)]
    struct Desktop {
        library: tempfile::TempDir,
        _session: tempfile::TempDir,
        id: String,
        engine: FakeEngine,
    }

    /// A practice session of COURSE at step KEY in /tmp, where `view` looks, made active in
    /// a new library; its practice socket leads to a fake engine that ANSWER answers.
    #[cfg(unix)]
    fn desktop(
        course: &Course,
        key: &str,
        answer: impl Fn(&str, &str) -> Answer + Send + Sync + 'static,
    ) -> Desktop {
        let index = course.steps.iter().position(|s| s.key == key).unwrap();
        let session = tempfile::Builder::new()
            .prefix(containers::PREFIX)
            .tempdir_in("/tmp")
            .unwrap();
        attempt_in(session.path(), course, index);
        let id = session
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        let library = tempfile::tempdir().unwrap();
        fs::write(library.path().join(ACTIVE), &id).unwrap();
        let engine = FakeEngine::start(answer);
        std::os::unix::fs::symlink(engine.socket(), containers::socket(session.path())).unwrap();
        Desktop {
            library,
            _session: session,
            id,
            engine,
        }
    }

    #[cfg(unix)]
    #[test]
    fn failed_browser_handoff_keeps_the_verified_step() {
        let page = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = page.local_addr().unwrap().port();
        let mut web = row("lab-web", "running");
        web["Ports"] =
            json!([{"IP":"127.0.0.1","PrivatePort":8080,"PublicPort":port,"Type":"tcp"}]);
        let course = fixture("web-basics");
        let d = desktop(&course, "browser", lists(json!([web]), &[]));
        let root = d._session.path();
        let mut attempt = Attempt::read(root).unwrap();
        attempt.port = port;
        attempt.save(root).unwrap();
        // The single response must be consumed by the course's content check.
        let server = std::thread::spawn(move || {
            let (mut connection, _) = page.accept().unwrap();
            connection
                .set_read_timeout(Some(Duration::from_secs(2)))
                .unwrap();
            let mut request = [0; 256];
            let size = connection.read(&mut request).unwrap();
            assert!(request[..size].starts_with(b"GET / "));
            connection
                .write_all(b"HTTP/1.0 200 OK\r\n\r\nPodbag Training")
                .unwrap();
        });
        let report = UiReport {
            step: "browser".into(),
            action: OPEN_WEB.into(),
            name: "lab-web".into(),
            seen: None,
        };
        let error = ui_report_with_browser(
            root,
            &report,
            Some(|_| Err(io::Error::other("browser handoff failed"))),
        )
        .err()
        .unwrap();
        assert_eq!(error.to_string(), "browser handoff failed");
        server.join().unwrap();
        assert_eq!(stage(&d), "browser");
    }

    /// `view` as Desktop calls it, its snapshot as JSON.
    #[cfg(unix)]
    fn shown(d: &Desktop, action: &str, target: &str) -> io::Result<serde_json::Value> {
        view(
            d.library.path(),
            action,
            (action != "status").then_some(d.id.as_str()),
            target,
        )
        .map(|s| serde_json::to_value(s.unwrap()).unwrap())
    }

    #[cfg(unix)]
    #[test]
    fn desktop_does_a_ui_step_and_shows_it() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let course = ui_on(fixture("web-basics"), "remove", UiAction::Remove, "lab-web");
        let gone = Arc::new(AtomicBool::new(false));
        let deleted = gone.clone();
        let d = desktop(
            &course,
            "remove",
            move |method: &str, path: &str| -> Answer {
                if method == "DELETE" && path.starts_with("/containers/lab-web") {
                    deleted.store(true, Ordering::SeqCst);
                }
                let rows = if deleted.load(Ordering::SeqCst) {
                    json!([])
                } else {
                    json!([row("lab-web", "exited")])
                };
                engine(rows, json!([]))(method, path)
            },
        );
        let status = shown(&d, "status", "").unwrap();
        assert_eq!(status["ui"], json!({"action": "remove", "name": "lab-web"}));
        assert_eq!(status["stage"], "remove");
        // A wrong name is refused before the engine is asked to do anything.
        assert_eq!(
            shown(&d, "remove", "web").err().unwrap().to_string(),
            "This step is remove lab-web."
        );
        assert!(
            !d.engine.requests().iter().any(|r| r.starts_with("DELETE")),
            "{:?}",
            d.engine.requests()
        );
        assert!(!gone.load(Ordering::SeqCst));
        let after = shown(&d, "remove", "lab-web").unwrap();
        assert_eq!(after["stage"], "finish");
        assert!(
            d.engine
                .requests()
                .contains(&"DELETE /containers/lab-web".to_string())
        );
    }

    #[cfg(unix)]
    #[test]
    fn desktop_logs_show_the_text() {
        let course = ui_on(
            fixture("web-service-recovery"),
            "readRecoveryLogs",
            UiAction::Logs,
            "lab-web",
        );
        let d = desktop(
            &course,
            "readRecoveryLogs",
            |method: &str, path: &str| -> Answer {
                if path.split('?').next() == Some("/containers/lab-web/logs") {
                    (
                        200,
                        "application/vnd.docker.multiplexed-stream",
                        log_frames(&["SITE_TITLE is required\n"]),
                    )
                } else {
                    engine(json!([row("lab-web", "exited")]), json!([]))(method, path)
                }
            },
        );
        let after = shown(&d, "logs", "lab-web").unwrap();
        assert!(
            after["text"]
                .as_str()
                .unwrap()
                .contains("SITE_TITLE is required"),
            "{after}"
        );
        assert_eq!(after["stage"], "removeFailed");
        // logs changes nothing on the engine.
        assert!(
            d.engine.requests().iter().all(|r| r.starts_with("GET ")),
            "{:?}",
            d.engine.requests()
        );
    }

    #[cfg(unix)]
    #[test]
    fn ui_action_refuses_an_ended_session() {
        let ended = "The practice session has ended.";
        let (dir, _e) = practice(
            &web_basics_with_ui(),
            "remove",
            engine(json!([]), json!([])),
        );
        fs::write(dir.path().join("run/closing"), "").unwrap();
        assert_eq!(
            ui_action(dir.path(), "remove", "lab-web")
                .err()
                .unwrap()
                .to_string(),
            ended
        );
        assert_eq!(
            Attempt::read(dir.path()).unwrap().step().unwrap().key,
            "remove"
        );
        let (dir, _e) = practice(
            &web_basics_with_ui(),
            "remove",
            engine(json!([]), json!([])),
        );
        fs::remove_file(dir.path().join(STATE)).unwrap();
        assert_eq!(
            ui_action(dir.path(), "remove", "lab-web")
                .err()
                .unwrap()
                .to_string(),
            ended
        );
    }

    #[test]
    fn instructions_carry_the_ui_with_the_port() {
        let course = ui_on(
            fixture("container-network"),
            "deleteNetwork",
            UiAction::RemoveNetwork,
            "lab-net",
        );
        // An unvalidated name with {port}: course.port is 18083.
        let course = ui_on(course, "removeApi", UiAction::Remove, "app-{port}");
        let steps = instructions(&course);
        assert_eq!(steps[9].key, "deleteNetwork");
        assert_eq!(
            steps[9].ui,
            Some(Ui {
                action: UiAction::RemoveNetwork,
                name: "lab-net".into()
            })
        );
        assert_eq!(steps[8].key, "removeApi");
        assert_eq!(steps[8].ui.as_ref().unwrap().name, "app-18083");
        assert_eq!(steps[0].ui, None);
        assert!(serde_json::to_value(&steps[0]).unwrap().get("ui").is_none());
    }
    const UNMET: &str = "The practice result did not match this step.";

    /// `engine` with ROWS, and GET /volumes listing the volumes VOLUMES.
    #[cfg(unix)]
    fn lists(
        rows: serde_json::Value,
        volumes: &[&str],
    ) -> impl Fn(&str, &str) -> Answer + Send + Sync + 'static {
        let volumes: Vec<_> = volumes.iter().map(|name| json!({"Name": name})).collect();
        let volumes = json!({ "Volumes": volumes });
        let rest = engine(rows, json!([]));
        move |method: &str, path: &str| {
            if (method, path.split('?').next().unwrap_or(path)) == ("GET", "/volumes") {
                reply(200, volumes.clone())
            } else {
                rest(method, path)
            }
        }
    }

    /// BEFORE answers until a METHOD request on a path that starts with PREFIX; AFTER then.
    #[cfg(unix)]
    fn changes_on(
        method: &'static str,
        prefix: &'static str,
        before: impl Fn(&str, &str) -> Answer + Send + Sync + 'static,
        after: impl Fn(&str, &str) -> Answer + Send + Sync + 'static,
    ) -> impl Fn(&str, &str) -> Answer + Send + Sync + 'static {
        use std::sync::atomic::{AtomicBool, Ordering};
        let changed = AtomicBool::new(false);
        move |m: &str, path: &str| {
            if m == method && path.starts_with(prefix) {
                changed.store(true, Ordering::SeqCst);
            }
            if changed.load(Ordering::SeqCst) {
                after(m, path)
            } else {
                before(m, path)
            }
        }
    }

    /// The current step of D's session.
    #[cfg(unix)]
    fn stage(d: &Desktop) -> String {
        shown(d, "status", "").unwrap()["stage"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    #[cfg(unix)]
    #[test]
    fn desktop_stop_stops_then_checks() {
        let course = fixture("web-basics");
        let running = || lists(json!([row("lab-web", "running")]), &[]);
        let exited = lists(json!([row("lab-web", "exited")]), &[]);
        let d = desktop(
            &course,
            "stop",
            changes_on("POST", "/containers/id-lab-web/stop", running(), exited),
        );
        assert_eq!(shown(&d, "stop", "id-lab-web").unwrap()["stage"], "remove");
        assert!(
            d.engine
                .requests()
                .contains(&"POST /containers/id-lab-web/stop".to_string())
        );
        // It never stops: after the 10 s poll the step is unmet and stays.
        let d = desktop(&course, "stop", running());
        assert_eq!(
            shown(&d, "stop", "id-lab-web").err().unwrap().to_string(),
            UNMET
        );
        assert_eq!(stage(&d), "stop");
    }

    #[cfg(unix)]
    #[test]
    fn desktop_inspect_failed_needs_the_exited_container() {
        let course = fixture("web-service-recovery");
        let d = desktop(
            &course,
            "inspectFailed",
            lists(json!([row("lab-web", "exited")]), &[]),
        );
        assert_eq!(
            shown(&d, "inspect-failed", "id-lab-web").unwrap()["stage"],
            "readRecoveryLogs"
        );
        let d = desktop(
            &course,
            "inspectFailed",
            lists(json!([row("lab-web", "running")]), &[]),
        );
        assert_eq!(
            shown(&d, "inspect-failed", "id-lab-web")
                .err()
                .unwrap()
                .to_string(),
            UNMET
        );
        assert_eq!(stage(&d), "inspectFailed");
    }

    #[cfg(unix)]
    #[test]
    fn desktop_inspect_volume_shows_it_and_advances() {
        let course = fixture("volume-persistence");
        let d = desktop(&course, "inspect", lists(json!([]), &["training-data"]));
        let after = shown(&d, "inspect", "training-data").unwrap();
        assert_eq!(after["stage"], "delete");
        assert!(after["detail"].is_object(), "{after}");
        // Not listed: the arm takes the step's name, the check refuses it.
        let d = desktop(&course, "inspect", lists(json!([]), &[]));
        assert_eq!(
            shown(&d, "inspect", "training-data")
                .err()
                .unwrap()
                .to_string(),
            UNMET
        );
        assert_eq!(stage(&d), "inspect");
    }

    #[cfg(unix)]
    #[test]
    fn desktop_remove_volume_removes_then_checks() {
        let course = fixture("volume-persistence");
        let listed = || lists(json!([]), &["training-data"]);
        let d = desktop(
            &course,
            "delete",
            changes_on(
                "DELETE",
                "/volumes/training-data",
                listed(),
                lists(json!([]), &[]),
            ),
        );
        assert_eq!(
            shown(&d, "remove", "training-data").unwrap()["stage"],
            "checkVolumes"
        );
        assert!(
            d.engine
                .requests()
                .contains(&"DELETE /volumes/training-data".to_string())
        );
        // The engine keeps it: the step is unmet and stays.
        let d = desktop(&course, "delete", listed());
        assert_eq!(
            shown(&d, "remove", "training-data")
                .err()
                .unwrap()
                .to_string(),
            UNMET
        );
        assert_eq!(stage(&d), "delete");
    }

    #[cfg(unix)]
    #[test]
    fn desktop_inspects_other_volumes_during_an_inspect_step() {
        let course = first_step(
            fixture("web-basics"),
            "inspectApp",
            "podbag inspect app",
            Check::OutputContains {
                text: "\"Status\": \"running\"".into(),
            },
            UiAction::Inspect,
            "app",
        );
        let rest = lists(json!([row("app", "running")]), &["pgdata"]);
        let d = desktop(&course, "inspectApp", move |method: &str, path: &str| {
            if (method, path) == ("GET", "/containers/app/json") {
                reply(200, json!({"Id": "id-app", "State": {"Status": "running"}}))
            } else {
                rest(method, path)
            }
        });
        // Another volume: its detail, and the step stays.
        let other = shown(&d, "inspect", "pgdata").unwrap();
        assert_eq!(other["stage"], "inspectApp");
        assert!(other["detail"].is_object(), "{other}");
        // The step's own name does the step.
        assert_eq!(shown(&d, "inspect", "app").unwrap()["stage"], "ports");
    }

    #[cfg(unix)]
    #[test]
    fn desktop_inspects_the_network_when_a_volume_has_the_same_name() {
        let course = first_step(
            fixture("web-basics"),
            "inspectNetwork",
            "podbag network inspect training-data",
            Check::OutputContains {
                text: "10.89.0.0/24".into(),
            },
            UiAction::Inspect,
            "training-data",
        );
        let rest = lists(json!([]), &["training-data"]);
        let d = desktop(
            &course,
            "inspectNetwork",
            move |method: &str, path: &str| {
                if (method, path) == ("GET", "/networks/training-data") {
                    reply(
                        200,
                        json!({"Name":"training-data","IPAM":{"Config":[{"Subnet":"10.89.0.0/24"}]}}),
                    )
                } else {
                    rest(method, path)
                }
            },
        );
        let volume = shown(&d, "inspect-volume", "training-data").unwrap();
        assert_eq!(volume["stage"], "inspectNetwork");
        assert!(volume["detail"].is_object());
        let network = shown(&d, "inspect", "training-data").unwrap();
        assert_eq!(network["stage"], "ports");
        assert_eq!(
            network["detail"]["IPAM"]["Config"][0]["Subnet"],
            "10.89.0.0/24"
        );
    }
}
