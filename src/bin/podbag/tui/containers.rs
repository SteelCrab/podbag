//! Create a container on the selected engine, and inspect a selected image with Trivy.
use super::app::Row;
use super::dashboard::Change;
use super::dialog::{Error, Result, Screen};
use podbag::client::{Client, PublishedPort, RESTART_POLICIES, RunSpec, Target, VolumeMount};
use podbag::dashboard::{image_analysis, run};

fn number(text: &str) -> Result<u16> {
    text.trim()
        .parse::<u16>()
        .ok()
        .filter(|v| *v > 0)
        .ok_or_else(|| Error::Failed("run.error.port".into()))
}

fn edit_ports(ui: &mut Screen, ports: &mut Vec<PublishedPort>) -> Result<()> {
    loop {
        let mut rows = vec![ui.t("action.back"), ui.t("run.addPort")];
        rows.extend(
            ports
                .iter()
                .map(|p| format!("{}:{}/{}", p.host, p.container, p.protocol)),
        );
        match ui.pick(&ui.t("run.ports"), &rows)? {
            0 => return Ok(()),
            1 => {
                let host = ui.field("run.hostPort", "")?;
                let host = if host.trim().is_empty() {
                    0
                } else {
                    number(&host)?
                };
                let container = number(&ui.field("run.containerPort", "")?)?;
                let protocol = ["tcp", "udp"][ui.menu("run.protocol", &["tcp", "udp"])?].into();
                ports.push(PublishedPort {
                    host,
                    container,
                    protocol,
                });
            }
            index => {
                ui.confirm(&rows[index], "run.removeRow")?;
                ports.remove(index - 2);
            }
        }
    }
}

fn edit_volumes(ui: &mut Screen, volumes: &mut Vec<VolumeMount>) -> Result<()> {
    loop {
        let mut rows = vec![ui.t("action.back"), ui.t("run.addVolume")];
        rows.extend(volumes.iter().map(|v| {
            format!(
                "{} → {} ({})",
                v.source,
                v.target,
                if v.read_only { "ro" } else { "rw" }
            )
        }));
        match ui.pick(&ui.t("run.volumes"), &rows)? {
            0 => return Ok(()),
            1 => {
                let source = ui.field("run.volumeSource", "")?;
                let target = ui.field("run.volumeTarget", "")?;
                let read_only = ui.yes_no("run.readOnly", false)?;
                volumes.push(VolumeMount {
                    source,
                    target,
                    read_only,
                });
            }
            index => {
                ui.confirm(&rows[index], "run.removeRow")?;
                volumes.remove(index - 2);
            }
        }
    }
}

pub fn create(ui: &mut Screen, target: &Target, selected: Option<&Row>) -> Result<Change> {
    let client = Client::new(target.endpoint.clone());
    let mut spec = RunSpec {
        image: ui.field("run.image", selected.map_or("", |r| &r.name))?,
        ..RunSpec::default()
    };
    let mut command = String::new();
    loop {
        let keys = [
            "run.button",
            "run.image",
            "run.name",
            "run.ports",
            "run.env",
            "run.volumes",
            "run.command",
            "run.restart",
            "run.autoRemove",
        ];
        let name = if spec.name.is_empty() {
            ui.t("run.optional")
        } else {
            spec.name.clone()
        };
        let values = [
            String::new(),
            spec.image.clone(),
            name,
            spec.ports.len().to_string(),
            spec.env.len().to_string(),
            spec.volumes.len().to_string(),
            command.clone(),
            if spec.restart.is_empty() {
                "no".into()
            } else {
                spec.restart.clone()
            },
            ui.t(if spec.auto_remove {
                "terminal.yes"
            } else {
                "terminal.no"
            }),
        ];
        let rows: Vec<_> = keys
            .iter()
            .zip(values)
            .map(|(k, v)| {
                if v.is_empty() {
                    ui.t(k)
                } else {
                    format!("{} · {v}", ui.t(k))
                }
            })
            .collect();
        let key = keys[ui.pick(&ui.t("run.title"), &rows)?];
        let edited: Result<()> = (|| {
            match key {
                "run.button" => {
                    spec.command = run::split_command(&command)
                        .ok_or_else(|| Error::Failed("run.error.command".into()))?;
                    spec.check()?;
                }
                "run.image" => spec.image = ui.field(key, &spec.image)?,
                "run.name" => spec.name = ui.field(key, &spec.name)?,
                "run.ports" => edit_ports(ui, &mut spec.ports)?,
                "run.env" => {
                    let env = ui.input(
                        &format!("{} (KEY=VALUE)", ui.t(key)),
                        &spec.env.join("\n"),
                        false,
                        true,
                    )?;
                    spec.env = env
                        .lines()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect();
                }
                "run.volumes" => edit_volumes(ui, &mut spec.volumes)?,
                "run.command" => command = ui.field(key, &command)?,
                "run.restart" => {
                    spec.restart = RESTART_POLICIES[ui.menu(key, &RESTART_POLICIES)?].into()
                }
                _ => spec.auto_remove = ui.yes_no(key, spec.auto_remove)?,
            }
            Ok(())
        })();
        match edited {
            Ok(()) if key == "run.button" => {
                match ui.work(&ui.t(key), |progress| {
                    run::run(
                        &client,
                        target,
                        &spec,
                        podbag::client::registry_auth,
                        progress,
                    )
                }) {
                    Ok(id) => {
                        let name = if spec.name.trim().is_empty() {
                            id.clone()
                        } else {
                            spec.name
                        };
                        return Ok(Change::Logs { id, name });
                    }
                    Err(Error::Failed(msg)) => ui.outcome(&ui.t("error.title"), &msg, true)?,
                    Err(err) => return Err(err),
                }
            }
            Ok(()) | Err(Error::Back) => {}
            Err(Error::Failed(msg)) => ui.outcome(&ui.t("error.title"), &ui.t(&msg), true)?,
            Err(err) => return Err(err),
        }
    }
}

pub fn scan(ui: &mut Screen, target: &Target, selected: Option<&Row>) -> Result<()> {
    let client = Client::new(target.endpoint.clone());
    let (id, name) = match selected {
        Some(row) => (row.id.clone(), row.name.clone()),
        None => {
            let images = ui.work(&ui.t("nav.images"), |_| {
                client.images().map_err(|e| e.message)
            })?;
            if images.is_empty() {
                return ui.message(&ui.t("analysis.scan"), &ui.t("empty.images.title"));
            }
            let names = images
                .iter()
                .map(|i| format!("{} · {}", i.name(), podbag::client::short_id(&i.id)))
                .collect::<Vec<_>>();
            let i = ui.pick(&ui.t("run.image"), &names)?;
            (images[i].id.clone(), names[i].clone())
        }
    };
    ui.confirm(
        &format!("{name} · {}", ui.t("analysis.hint")),
        "analysis.scan",
    )?;
    let cache = image_analysis::cache_dir()
        .ok_or_else(|| Error::Failed("analysis.error.workspace".into()))?;
    let report = ui.work(&ui.t("analysis.scanning"), |_| {
        image_analysis::analyze(&client, &id, &cache).map_err(|e| e.key().to_owned())
    })?;
    let counts = [
        ui.t("analysis.findings")
            .replace("{n}", &report.findings.len().to_string()),
        ui.t("analysis.packages")
            .replace("{n}", &report.packages.len().to_string()),
    ];
    let summary = image_analysis::Severity::ALL
        .into_iter()
        .zip(report.severity_counts())
        .map(|(severity, n)| format!("{} {n}", ui.t(severity.key())))
        .collect::<Vec<_>>()
        .join(" · ");
    let title = format!("{name}\n{summary}");
    loop {
        let index = ui.pick(&title, &counts)?;
        let rows: Vec<_> = if index == 0 {
            report
                .findings
                .iter()
                .map(|f| {
                    format!(
                        "{} · {} · {} {} · {} {} · {}",
                        ui.t(f.severity.key()),
                        f.advisory,
                        f.package,
                        f.installed,
                        ui.t("analysis.fixed"),
                        f.fixed,
                        f.target
                    )
                })
                .collect()
        } else {
            report
                .packages
                .iter()
                .map(|p| format!("{} {} · {}", p.name, p.version, p.target))
                .collect()
        };
        if rows.is_empty() {
            ui.message(
                &counts[index],
                &ui.t(if index == 0 {
                    "analysis.noFindings"
                } else {
                    "analysis.noPackages"
                }),
            )?;
        } else {
            match ui.pick(&counts[index], &rows) {
                Ok(i) => ui.message(&counts[index], &rows[i])?,
                Err(Error::Back) => continue,
                Err(e) => return Err(e),
            }
        }
    }
}
