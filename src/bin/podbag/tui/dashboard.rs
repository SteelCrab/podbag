//! Additional desktop operations on the current terminal, including when an engine is down.
use super::{
    dialog::{Error, Result, Screen},
    preferences, resources, tutorial,
};
use podbag::{
    client::{Choice, Client, Target},
    dashboard::{cli, lab::Lab},
};
use std::path::Path;

pub enum Change {
    None,
    Quit,
    Training(tutorial::Launch),
    Logs {
        id: String,
        name: String,
    },
    Notice(String),
    Engine(Choice),
    Vm(bool),
    Terminal,
    #[cfg(unix)]
    UpgradeTerminal {
        exe: std::path::PathBuf,
        version: Option<String>,
    },
    Pull,
    /// A volume was created: its name.
    Volume(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Kubernetes,
    Migration,
    Tutorials,
    Settings,
}
impl Page {
    pub const ALL: [Self; 4] = [
        Self::Kubernetes,
        Self::Migration,
        Self::Tutorials,
        Self::Settings,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Self::Kubernetes => "nav.kubernetes",
            Self::Migration => "migration.title",
            Self::Tutorials => "nav.tutorials",
            Self::Settings => "nav.settings",
        }
    }
}

pub fn page(
    ui: &mut Screen,
    target: &Target,
    exe: &Path,
    lab: &mut Lab,
    page: Page,
) -> Result<Change> {
    ui.history.visit(super::session::Route::Page(page));
    match page {
        Page::Kubernetes => super::local_kubernetes::open(ui)?,
        Page::Migration => {
            if ui.menu("migration.title", &["settings.engine", "nav.kubernetes"])? == 0 {
                resources::migrate_engine(ui, exe)?
            } else {
                resources::cluster(ui, true)?
            }
        }
        Page::Tutorials => {
            return tutorial::run(ui, lab, None).map(|l| l.map_or(Change::None, Change::Training));
        }
        Page::Settings => return settings(ui, target, exe),
    }
    Ok(Change::None)
}

pub fn open(
    ui: &mut Screen,
    target: &Target,
    exe: &Path,
    lab: &mut Lab,
    runner: &podbag::dashboard::model_runner::ModelRunner,
    image: Option<&super::app::Row>,
) -> Result<Change> {
    let mut keys = vec!["volume.create", "action.pull", "pull.login"];
    keys.extend(Page::ALL.map(Page::label));
    if target.choice == Choice::Podbag {
        keys.insert(2, "import.button")
    }
    if !in_practice() {
        keys.extend([
            "run.button",
            "analysis.scan",
            "image.browse",
            "nav.models",
            "nav.extensions",
        ]);
    }
    let i = ui.menu("col.actions", &keys)?;
    match keys[i] {
        "run.button" => return super::containers::create(ui, target, image),
        "image.browse" => super::images::browse(ui, target, image)?,
        "analysis.scan" => super::containers::scan(ui, target, image)?,
        "nav.models" => super::tools::models(ui, runner)?,
        "nav.extensions" => super::tools::addons(ui, target)?,
        "volume.create" => {
            return resources::volume(ui, &Client::new(target.endpoint.clone()))
                .map(Change::Volume);
        }
        "action.pull" => return Ok(Change::Pull),
        "pull.login" => {
            let registry = resources::registry(ui, exe)?;
            if registry.login_hint().is_none() {
                return Ok(Change::Notice(
                    ui.t("pull.loggedIn").replace("{name}", &registry.label()),
                ));
            }
        }
        "import.button" => return resources::import(ui, exe, target).map(Change::Notice),
        key => {
            let selected = Page::ALL
                .into_iter()
                .find(|p| p.label() == key)
                .ok_or(Error::Back)?;
            return page(ui, target, exe, lab, selected);
        }
    }
    Ok(Change::None)
}

fn in_practice() -> bool {
    std::env::var_os(podbag::volume_lesson::SCOPE).is_some()
}

fn advanced_settings(local: bool, practice: bool) -> Vec<&'static str> {
    if practice {
        return Vec::new();
    }
    let mut keys = vec!["settings.builders", "kube.localTitle"];
    if local {
        keys.extend([
            "engineConfig.title",
            "settings.network",
            "compression.label",
        ]);
        if cfg!(any(target_os = "linux", target_os = "macos")) {
            keys.push("settings.registryProxy");
        }
        if cfg!(target_os = "macos") {
            keys.extend([
                "settings.vmStorage",
                "settings.sharedFolders",
                "settings.syncShares",
            ]);
        }
    }
    keys
}

fn settings_matches(
    rows: &[(String, String)],
    sections: usize,
    query: &str,
) -> Vec<(usize, String)> {
    let query = podbag::dashboard::fold_search(query);
    let query = query.as_str();
    let mut matches: Vec<_> = rows
        .iter()
        .enumerate()
        .filter(|(i, (_, search))| {
            (!query.is_empty() || *i < sections)
                && query.split_whitespace().all(|word| search.contains(word))
        })
        .map(|(i, (label, _))| (i, label.clone()))
        .collect();
    if !query.is_empty() {
        matches.sort_by_key(|(_, label)| {
            let text = podbag::dashboard::fold_search(label);
            if text == query {
                0
            } else if text.starts_with(query) {
                1
            } else if text.contains(query) {
                2
            } else {
                3
            }
        });
    }
    matches
}

fn settings(ui: &mut Screen, target: &Target, exe: &Path) -> Result<Change> {
    let mut keys = vec![
        "settings.engine",
        "settings.updates",
        "settings.language",
        "settings.theme",
        "settings.launchAtLogin",
        "status.terminal",
        "settings.notifications",
        "settings.terminalCommand",
        "terminal.systemTray",
        "terminal.newWindow",
        "settings.about",
        "star.open",
    ];
    if cfg!(any(target_os = "macos", windows)) && target.choice == Choice::Podbag {
        keys.insert(1, "settings.vm")
    }
    keys.extend(advanced_settings(
        target.choice == Choice::Podbag,
        in_practice(),
    ));
    let sections = keys.len();
    keys.extend([
        "notifications.status",
        "notifications.history",
        "update.check",
        "update.install",
    ]);
    if keys.contains(&"settings.vm")
        && cli::vm_status(exe).is_ok_and(|vm| vm["resourcesEditable"] == true)
    {
        keys.extend(["settings.cpus", "vm.memory", "vm.idleSeconds"]);
    }
    if keys.contains(&"settings.network") {
        keys.extend(super::settings::NETWORK_FIELDS);
    }
    let rows: Vec<_> = keys
        .iter()
        .map(|key| {
            let label = ui.t(key);
            let terms = match *key {
                "engineConfig.title" => "engineConfig",
                "compression.label" => "compression",
                "settings.launchAtLogin" => "startup",
                "vm.memory" => "memory",
                "vm.idleSeconds" => "idle",
                "notifications.status" | "notifications.history" => "notifications",
                "update.install" | "update.check" => "updates",
                "terminal.newWindow" | "status.terminal" => "terminalCommand",
                _ => key.strip_prefix("settings.").unwrap_or(""),
            };
            let mut search = label.to_lowercase();
            if !terms.is_empty() {
                search.push(' ');
                search.push_str(
                    &ui.t(&format!("settings.search.terms.{terms}"))
                        .to_lowercase(),
                );
            }
            if *key == "kube.localTitle" {
                for k in ["nav.kubernetes", "kube.localNodes", "kube.localVersion"] {
                    search.push(' ');
                    search.push_str(&ui.t(k).to_lowercase());
                }
            }
            if super::settings::NETWORK_FIELDS.contains(key) {
                search.push(' ');
                search.push_str(&ui.t("settings.network").to_lowercase());
            }
            (label, podbag::dashboard::fold_search(&search))
        })
        .collect();
    let i = ui.pick_live(&ui.t("nav.settings"), |q| {
        Ok(settings_matches(&rows, sections, q))
    })?;
    let key = keys[i];
    match key {
        "settings.engine" => {
            if ui.menu("settings.engine", &["engine.connect", "action.inspect"])? == 0 {
                return Ok(Change::Engine(resources::engine(
                    ui,
                    "settings.engine",
                    None,
                )?));
            }
            let c = Client::new(target.endpoint.clone());
            let info = ui.work(&ui.t("settings.engine"), |_| {
                c.version().map_err(|e| e.message)
            })?;
            ui.message(&target.endpoint.describe(), &info.to_string())?;
        }
        "settings.builders" => super::tools::buildx(ui, target)?,
        "engineConfig.title" => super::settings::config(ui, exe)?,
        "settings.network" => super::settings::network(ui, exe, None)?,
        field if super::settings::NETWORK_FIELDS.contains(&field) => {
            super::settings::network(ui, exe, Some(field))?
        }
        "kube.localTitle" => super::local_kubernetes::local_page(ui, true)?,
        "settings.terminalCommand" => super::native::terminal_command(ui, exe)?,
        "terminal.systemTray" => super::native::tray(ui, exe)?,
        "terminal.newWindow" => super::native::open_terminal(ui)?,
        "settings.notifications" | "notifications.status" | "notifications.history" => {
            super::session::notifications(ui, key)?
        }
        "update.check" | "update.install" => return super::native::updates_at(ui, exe, Some(key)),
        "settings.cpus" | "vm.memory" | "vm.idleSeconds" => return vm(ui, exe, Some(key)),
        "settings.registryProxy" => super::settings::proxy(ui, exe)?,
        "compression.label" => super::settings::compression(ui, exe)?,
        "settings.vmStorage" => super::settings::storage(ui, exe)?,
        "settings.sharedFolders" => super::settings::shares(ui, exe)?,
        "settings.syncShares" => super::settings::sync(ui, exe)?,
        "settings.vm" => return vm(ui, exe, None),
        "settings.updates" => return updates(ui, exe),
        "settings.language" => preferences::appearance(ui, true)?,
        "settings.theme" => preferences::appearance(ui, false)?,
        "settings.launchAtLogin" => preferences::startup(ui, exe)?,
        "status.terminal" => return Ok(Change::Terminal),
        "star.open" => {
            open::that("https://github.com/SteelCrab/podbag").map_err(|e| e.to_string())?
        }
        _ => ui.message(
            &format!("podbag {}", env!("CARGO_PKG_VERSION")),
            &ui.t("settings.aboutText"),
        )?,
    }
    Ok(Change::None)
}

fn updates(ui: &mut Screen, exe: &Path) -> Result<Change> {
    super::native::updates_at(ui, exe, None)
}

fn vm(ui: &mut Screen, exe: &Path, field: Option<&str>) -> Result<Change> {
    let state = ui.work(&ui.t("settings.vm"), |_| cli::vm_status(exe))?;
    let running = state["state"] == "running";
    let mut keys = vec!["action.inspect"];
    match state["state"].as_str() {
        Some("running") => keys.extend(["action.stopVm", "action.restartVm"]),
        Some("starting" | "standby") => keys.push("action.stopVm"),
        _ => keys.push("action.startVm"),
    }
    if state["resourcesEditable"] == true {
        keys.push("settings.apply")
    }
    let i = if let Some(field) = field {
        keys.iter()
            .position(|k| *k == "settings.apply")
            .ok_or_else(|| Error::Failed(ui.t(field)))?
    } else {
        ui.menu("settings.vm", &keys)?
    };
    let action = match keys[i] {
        "action.inspect" => {
            ui.message(
                &ui.t("settings.vm"),
                &serde_json::to_string_pretty(&state).map_err(|e| e.to_string())?,
            )?;
            return Ok(Change::None);
        }
        "settings.apply" => {
            let next = if state["next"].is_object() {
                &state["next"]
            } else {
                &state["inUse"]
            };
            let mut number = |label: &str, field: &str, unit: &str| -> Result<u64> {
                let title = format!("{} ({unit})", ui.t(label));
                ui.input(
                    &title,
                    &next[field]
                        .as_u64()
                        .map(|n| n.to_string())
                        .unwrap_or_default(),
                    false,
                    false,
                )?
                .trim()
                .parse()
                .map_err(|_| Error::Failed(format!("Invalid value for {title}")))
            };
            let cpus = (if field.is_none_or(|k| k == "settings.cpus") {
                Some(number("settings.cpus", "cpus", "vCPU")?)
            } else {
                None
            })
            .map(u32::try_from)
            .transpose()
            .map_err(|_| Error::Failed("Invalid CPU count".into()))?;
            let memory_mib = if field.is_none_or(|f| f == "vm.memory") {
                Some(number("vm.memory", "memoryMiB", "MiB")?)
            } else {
                None
            };
            let idle_seconds = if field.is_none_or(|f| f == "vm.idleSeconds") {
                Some(number("vm.idleSeconds", "idleSeconds", "s")?)
            } else {
                None
            };
            let restart = running
                && ui.menu(
                    "settings.vmApplyTitle",
                    &["settings.nextStart", "settings.restartNow"],
                )? == 1;
            let values = cli::VmSettings {
                cpus,
                memory_mib,
                idle_seconds,
                restart,
                ..cli::VmSettings::default()
            };
            ui.confirm(
                &format!(
                    "{} · {}",
                    [
                        cpus.map(|n| format!("{n} vCPU")),
                        memory_mib.map(|n| format!("{n} MiB")),
                        idle_seconds.map(|n| format!("{n}s"))
                    ]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" · "),
                    ui.t(if restart {
                        "settings.restartNow"
                    } else {
                        "settings.nextStart"
                    })
                ),
                "settings.apply",
            )?;
            let result = ui.work(&ui.t("settings.apply"), |_| cli::vm_set(exe, &values))?;
            ui.message(&ui.t("settings.vm"), &result)?;
            return Ok(if restart {
                Change::Vm(true)
            } else {
                Change::None
            });
        }
        "action.startVm" => "start",
        "action.stopVm" => "stop",
        _ => "restart",
    };
    if action != "start" {
        let n = state["containers"].as_u64().unwrap_or(0);
        ui.confirm(
            &ui.t(if action == "stop" {
                "confirm.stopVm"
            } else {
                "confirm.restartVm"
            })
            .replace("{n}", &n.to_string()),
            keys[i],
        )?;
    }
    ui.work(&ui.t(keys[i]), |_| cli::vm_action(exe, action))?;
    Ok(Change::Vm(action != "stop"))
}

#[cfg(test)]
mod search_tests {
    use super::*;
    #[test]
    fn exact_control_precedes_a_synonym_and_accents_are_optional() {
        let rows = vec![
            ("Shell".into(), "terminal command".into()),
            ("Terminal command".into(), "terminal command".into()),
            (
                "Mémoire".into(),
                podbag::dashboard::fold_search("Mémoire RAM"),
            ),
        ];
        assert_eq!(settings_matches(&rows, 2, "terminal command")[0].0, 1);
        assert_eq!(settings_matches(&rows, 2, "memoire")[0].0, 2);
        assert_eq!(settings_matches(&rows, 2, "RAM")[0].0, 2);
        assert_eq!(settings_matches(&rows, 2, "").len(), 2);
    }
}
