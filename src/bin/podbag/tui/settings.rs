//! Settings for the selected local Podbag engine and its macOS virtual machine.
use super::dialog::{Error, Result, Screen};
use podbag::config::{DnsFilter, Edit};
use podbag::dashboard::cli::{self, EngineConfigRequest, VmSettings, VmStorageEdit};
use podbag::image::proxy::Mode;
use podbag::network::NetworkPreferences;
use std::path::Path;

pub fn config(ui: &mut Screen, exe: &Path) -> Result<()> {
    let key = "engineConfig.title";
    let file = ui
        .work(&ui.t(key), |_| {
            cli::engine_config(exe, EngineConfigRequest::Read)
        })?
        .ok_or_else(|| Error::Failed("Engine returned no configuration document".into()))?;
    let original = file.text;
    let mut text = original.clone().unwrap_or_default();
    let crlf = text.contains("\r\n") && !text.replace("\r\n", "").contains('\n');
    loop {
        let keys = [
            "engineConfig.edit",
            "engineConfig.check",
            "settings.apply",
            "action.back",
        ];
        let rows = keys.map(|k| ui.t(k));
        let choice = ui.pick(&file.path.display().to_string(), &rows)?;
        let request = match choice {
            0 => {
                let initial = if crlf {
                    text.replace("\r\n", "\n")
                } else {
                    text.clone()
                };
                text = ui.input(&ui.t("engineConfig.contents"), &initial, false, true)?;
                if crlf {
                    text = text.replace('\n', "\r\n");
                }
                continue;
            }
            1 => EngineConfigRequest::Check { text: text.clone() },
            2 => {
                ui.confirm(&file.path.display().to_string(), "settings.apply")?;
                EngineConfigRequest::Save {
                    edit: Edit {
                        original: original.clone(),
                        text: text.clone(),
                    },
                }
            }
            _ => return Ok(()),
        };
        match ui.work(&ui.t("engineConfig.loading"), |_| {
            cli::engine_config(exe, request)
        }) {
            Ok(_) if choice == 2 => return ui.message(&ui.t(key), &ui.t("engineConfig.saved")),
            Ok(_) => ui.message(&ui.t(key), &ui.t("engineConfig.valid"))?,
            Err(Error::Failed(e)) => ui.outcome(&ui.t("error.title"), &e, true)?,
            Err(e) => return Err(e),
        }
    }
}

pub const NETWORK_FIELDS: [&str; 5] = [
    "networkSettings.ipv4Subnet",
    "networkSettings.dualStack",
    "networkSettings.ipv6Subnet",
    "networkSettings.embeddedDns",
    "networkSettings.dnsFilter",
];
pub fn network(ui: &mut Screen, exe: &Path, mut focus: Option<&str>) -> Result<()> {
    let key = "settings.network";
    let read = || cli::network_settings(exe, None, None);
    let mut state = ui.work(&ui.t(key), |_| read())?;
    let parse = |state: &serde_json::Value| -> std::result::Result<NetworkPreferences, String> {
        serde_json::from_value(state["preferences"].clone()).map_err(|e| e.to_string())
    };
    let mut values = parse(&state)?;
    loop {
        let revision = state["revision"]
            .as_str()
            .ok_or_else(|| Error::Failed("Missing network settings revision".into()))?;
        let overrides = state["overrides"].as_array();
        let editable =
            |name: &str| !overrides.is_some_and(|v| v.iter().any(|s| s.as_str() == Some(name)));
        let field = focus.take();
        match if field.is_some() {
            1
        } else {
            ui.menu(
                key,
                &[
                    "action.inspect",
                    "engineConfig.edit",
                    "settings.apply",
                    "networkSettings.reloadSaved",
                ],
            )?
        } {
            0 => {
                ui.json(key, &state)?;
                continue;
            }
            2 => {
                ui.confirm(
                    &serde_json::to_string_pretty(&values).map_err(|e| e.to_string())?,
                    "settings.apply",
                )?;
                match ui.work(&ui.t("networkSettings.saving"), |_| {
                    cli::network_settings(exe, Some(values.clone()), Some(revision))
                }) {
                    Ok(saved) => return ui.json("networkSettings.saved", &saved),
                    Err(Error::Failed(e)) => ui.outcome(&ui.t("error.title"), &e, true)?,
                    Err(e) => return Err(e),
                }
                continue;
            }
            3 => {
                state = ui.work(&ui.t(key), |_| read())?;
                values = parse(&state)?;
                continue;
            }
            _ => {}
        }
        if field.is_none_or(|k| k == NETWORK_FIELDS[0]) && editable("PODBAG_DEFAULT_SUBNET") {
            values.default_subnet =
                ui.field("networkSettings.ipv4Subnet", &values.default_subnet)?;
        }
        if field.is_none_or(|k| k == NETWORK_FIELDS[1] || k == NETWORK_FIELDS[2])
            && editable("PODBAG_DEFAULT_IPV6_SUBNET")
        {
            let dual = if field == Some(NETWORK_FIELDS[2]) {
                true
            } else {
                ui.yes_no(
                    "networkSettings.dualStack",
                    values.default_ipv6_subnet.is_some(),
                )?
            };
            values.default_ipv6_subnet = if dual {
                Some(
                    ui.field(
                        "networkSettings.ipv6Subnet",
                        values
                            .default_ipv6_subnet
                            .as_deref()
                            .unwrap_or("fd77:706f:6462::/64"),
                    )?,
                )
            } else {
                None
            };
        }
        if field.is_none_or(|k| k == NETWORK_FIELDS[3]) && editable("PODBAG_EMBEDDED_DNS") {
            values.embedded_dns = ui.yes_no("networkSettings.embeddedDns", values.embedded_dns)?;
        }
        if field.is_none_or(|k| k == NETWORK_FIELDS[4])
            && values.embedded_dns
            && editable("PODBAG_DNS_FILTER")
        {
            let options = [DnsFilter::None, DnsFilter::Ipv4, DnsFilter::Ipv6];
            let rows = [
                "networkSettings.filterNone",
                "networkSettings.filterA",
                "networkSettings.filterAAAA",
            ]
            .iter()
            .zip(options)
            .map(|(key, val)| {
                format!(
                    "{} {}",
                    if val == values.dns_filter { "✓" } else { " " },
                    ui.t(key)
                )
            })
            .collect::<Vec<_>>();
            values.dns_filter = options[ui.pick(&ui.t("networkSettings.dnsFilter"), &rows)?];
        }
    }
}

pub fn proxy(ui: &mut Screen, exe: &Path) -> Result<()> {
    let key = "settings.registryProxy";
    let mut settings = ui.work(&ui.t(key), |_| cli::registry_proxy(exe, None))?;
    let modes = [Mode::Inherited, Mode::Direct, Mode::Manual];
    let rows = [
        "settings.registryProxyInherited",
        "settings.registryProxyDirect",
        "settings.registryProxyManual",
    ]
    .iter()
    .zip(modes)
    .map(|(k, mode)| {
        format!(
            "{} {}",
            if mode == settings.mode { "✓" } else { " " },
            ui.t(k)
        )
    })
    .collect::<Vec<_>>();
    settings.mode = modes[ui.pick(&ui.t(key), &rows)?];
    if settings.mode == Mode::Manual {
        settings.url = ui.field("settings.registryProxyUrl", &settings.url)?;
        settings.bypass = ui.field("settings.registryProxyBypass", &settings.bypass)?;
    }
    ui.confirm(&ui.t(key), "settings.apply")?;
    let result = ui.work(&ui.t(key), |_| cli::registry_proxy(exe, Some(settings)))?;
    ui.json("settings.registryProxySaved", &result)
}

pub fn compression(ui: &mut Screen, exe: &Path) -> Result<()> {
    let key = "compression.label";
    if cfg!(any(target_os = "macos", windows)) && cli::vm_status(exe)?["state"] != "running" {
        return ui.message(&ui.t(key), &ui.t("action.startVm"));
    }
    let current = ui.work(&ui.t(key), |_| cli::compression(exe, None))?;
    let mode = if ui.yes_no(key, current["mode"] == "idle")? {
        "idle"
    } else {
        "off"
    };
    let saved = ui.work(&ui.t(key), |_| cli::compression(exe, Some(mode)))?;
    ui.json(key, &saved)
}

pub fn storage(ui: &mut Screen, exe: &Path) -> Result<()> {
    let key = "settings.vmStorage";
    let disk = ui.work(&ui.t(key), |_| cli::vm_storage(exe, None))?;
    let reason = if !disk.editable {
        Some("settings.vmStorageStop")
    } else if !disk.exists {
        Some(if disk.configured {
            "settings.vmStorageMissing"
        } else {
            "settings.vmStorageInitialize"
        })
    } else if disk.filesystem_bytes.is_none() {
        Some("settings.vmStorageUnreadable")
    } else {
        None
    };
    if let Some(reason) = reason {
        return ui.json(reason, &disk);
    }
    let edit = match ui.menu(
        key,
        &[
            "action.inspect",
            "settings.vmStorageGrow",
            "settings.vmStorageMove",
        ],
    )? {
        0 => return ui.json(key, &disk),
        1 => {
            let gib = ui
                .field("settings.vmStorageNewCapacity", "")?
                .trim()
                .parse()
                .map_err(|_| Error::Failed("Invalid disk capacity".into()))?;
            VmStorageEdit::Grow { gib }
        }
        _ => VmStorageEdit::Move {
            path: ui.field("settings.vmStorageNewPath", "")?,
        },
    };
    let change = match &edit {
        VmStorageEdit::Grow { gib } => format!("{} → {gib} GiB", disk.path.display()),
        VmStorageEdit::Move { path } => format!("{} → {path}", disk.path.display()),
    };
    ui.confirm(&change, "settings.apply")?;
    let result = ui.work(&ui.t("settings.vmStorageWorking"), |_| {
        cli::vm_storage(exe, Some(edit))
    })?;
    ui.json("settings.vmStorageSaved", &result)
}

pub fn shares(ui: &mut Screen, exe: &Path) -> Result<()> {
    let key = "settings.sharedFolders";
    let state = cli::vm_status(exe)?;
    let next = state["sharedPaths"]["next"]
        .as_array()
        .ok_or_else(|| Error::Failed("Shared folders are unavailable".into()))?;
    let mut paths: Vec<String> = next
        .iter()
        .filter_map(|p| p.as_str().map(str::to_owned))
        .collect();
    loop {
        let mut rows = vec![ui.t("settings.apply"), ui.t("settings.addSharedFolder")];
        rows.extend(paths.iter().cloned());
        match ui.pick(&ui.t(key), &rows)? {
            0 => break,
            1 => {
                let path = ui.field("settings.addSharedFolder", "")?;
                if !Path::new(&path).is_absolute() {
                    ui.message(&ui.t(key), &ui.t("settings.sharedFolderAbsolute"))?;
                } else if !paths.contains(&path) {
                    paths.push(path);
                }
            }
            i => {
                ui.confirm(&paths[i - 2], "settings.removeSharedFolder")?;
                paths.remove(i - 2);
            }
        }
    }
    let restart = state["state"] == "running"
        && ui.menu(
            "settings.vmApplyTitle",
            &["settings.nextStart", "settings.restartNow"],
        )? == 1;
    let mut summary = paths.join("\n");
    if restart {
        summary.push_str(&format!(
            "\n{}",
            ui.t("settings.vmApplyWarn")
                .replace("{n}", &state["containers"].to_string())
        ));
    }
    ui.confirm(&format!("{} · {summary}", ui.t(key)), "settings.apply")?;
    let settings = VmSettings {
        shared_paths: Some(paths),
        restart,
        ..VmSettings::default()
    };
    let output = ui.work(&ui.t(key), |_| cli::vm_set(exe, &settings))?;
    ui.message(&ui.t(key), &output)
}

pub fn sync(ui: &mut Screen, exe: &Path) -> Result<()> {
    let key = "settings.syncShares";
    if cli::vm_status(exe)?["state"] != "running" {
        return ui.message(&ui.t(key), &ui.t("settings.syncStartVm"));
    }
    loop {
        let list = ui.work(&ui.t(key), |_| cli::vm_sync(exe, "list", None, None))?;
        let shares = list
            .as_array()
            .ok_or_else(|| Error::Failed("Invalid synchronized share list".into()))?;
        let mut rows = vec![ui.t("settings.syncAdd")];
        rows.extend(shares.iter().map(|s| {
            format!(
                "{} · {}",
                s["name"].as_str().unwrap_or(""),
                s["source"].as_str().unwrap_or("")
            )
        }));
        let i = ui.pick(&ui.t(key), &rows)?;
        if i == 0 {
            let name = ui.field("settings.syncName", "")?;
            let source = ui.field("settings.syncPath", "")?;
            ui.confirm(&format!("{name} · {source}"), "settings.syncAdd")?;
            ui.work(&ui.t(key), |_| {
                cli::vm_sync(exe, "add", Some(&name), Some(&source))
            })?;
        } else {
            let share = &shares[i - 1];
            let name = share["name"]
                .as_str()
                .ok_or_else(|| Error::Failed("Missing share name".into()))?;
            let action = match ui.menu(
                key,
                &["action.inspect", "settings.syncNow", "settings.syncRemove"],
            )? {
                0 => {
                    ui.json(key, share)?;
                    continue;
                }
                1 => "now",
                _ => {
                    ui.confirm(
                        &ui.t("settings.syncRemoveNote").replace("{name}", name),
                        "settings.syncRemove",
                    )?;
                    "remove"
                }
            };
            ui.work(&ui.t(key), |_| cli::vm_sync(exe, action, Some(name), None))?;
        }
    }
}
