//! Manage the same local cluster as Desktop, independently of the browsing context.
use super::dialog::{Error, Result, Screen};
use podbag::dashboard::local_kubernetes::{
    self as local, ClusterState, LocalAction, LocalCluster, Runtime,
};

use ratatui::{crossterm::event, widgets::Paragraph};
use std::{
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[derive(Default)]
pub struct Job {
    worker: Option<JoinHandle<std::result::Result<Option<LocalCluster>, String>>>,
    started: Option<Instant>,
    progress: &'static str,
    result: Option<std::result::Result<Option<LocalCluster>, String>>,
    pub announced: bool,
}
impl Job {
    pub fn active(&self) -> bool {
        self.worker.is_some()
    }
    fn start(&mut self, action: LocalAction, progress: &'static str) {
        if self.active() || self.result.is_some() {
            return;
        }
        self.worker = Some(std::thread::spawn(move || local::change(action)));
        self.started = Some(Instant::now());
        self.progress = progress;
        self.announced = false;
    }
    pub fn poll(&mut self) {
        if self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            self.result = self
                .worker
                .take()
                .map(|w| w.join().unwrap_or_else(|_| Err("error.title".into())));
        }
    }
    pub fn notice(&mut self, look: &super::preferences::Appearance) -> Option<(String, bool)> {
        self.poll();
        if self.announced {
            return None;
        }
        let result = self.result.as_ref()?;
        self.announced = true;
        Some(match result {
            Ok(Some(c)) => (
                format!("{} · {}", look.text("kube.localProvisioned"), c.context),
                false,
            ),
            Ok(None) => (look.text("kube.localRemoved"), false),
            Err(e) => (look.text(e), true),
        })
    }
}

pub fn progress(ui: &mut Screen) -> Result<()> {
    loop {
        ui.cluster.poll();
        if let Some(result) = ui.cluster.result.take() {
            let already = ui.cluster.announced;
            let (title, body, error) = match result {
                Ok(Some(c)) => (ui.t("kube.localProvisioned"), c.context, false),
                Ok(None) => (ui.t("kube.localTitle"), ui.t("kube.localRemoved"), false),
                Err(e) => (ui.t("error.title"), ui.t(&e), true),
            };
            if !already {
                ui.notices
                    .record(super::now(), &format!("{title} · {body}"), error);
            }
            return ui.message(&title, &body);
        }
        if !ui.cluster.active() {
            return Ok(());
        }
        let elapsed = ui
            .cluster
            .started
            .map(|t| t.elapsed().as_secs())
            .unwrap_or(0);
        let title = ui.t(ui.cluster.progress);
        let hint = ui.t("terminal.background");
        ui.terminal.draw(|f| {
            let theme = ui.look.palette();
            let area = super::dialog::dialog_area(f, theme);
            f.render_widget(
                Paragraph::new(format!("{title}   {}:{:02}", elapsed / 60, elapsed % 60))
                    .block(theme.dialog(&title).title_bottom(hint.as_str())),
                area,
            )
        })?;
        if event::poll(Duration::from_millis(100))? {
            ui.next_event()?;
        }
    }
}

pub fn open(ui: &mut Screen) -> Result<()> {
    local_page(ui, false)
}

pub fn local_page(ui: &mut Screen, direct: bool) -> Result<()> {
    loop {
        if ui.cluster.active() || ui.cluster.result.is_some() {
            if !direct && ui.menu("nav.kubernetes", &[ui.cluster.progress, "kube.resources"])? == 1
            {
                return super::resources::cluster(ui, false);
            }
            progress(ui)?;
            if direct {
                return Ok(());
            }
            continue;
        }
        let saved = local::saved();
        let local_key = if matches!(saved, Ok(None)) {
            "kube.installTitle"
        } else {
            "kube.manageLocal"
        };
        if !direct && ui.menu("nav.kubernetes", &[local_key, "kube.resources"])? == 1 {
            return super::resources::cluster(ui, false);
        }
        let (action, progress) = match saved? {
            None => (create_form(ui)?, "kube.localCreating"),
            Some(cluster) => manage(ui, cluster)?,
        };
        ui.cluster.start(action, progress);
        self::progress(ui)?;
        if direct {
            return Ok(());
        }
    }
}

fn create_form(ui: &mut Screen) -> Result<LocalAction> {
    let managed_vm = cfg!(target_os = "macos")
        && ui.menu(
            "settings.engine",
            &["kube.localPodbagVm", "kube.localDockerEngine"],
        )? == 0;
    let runtime = if local::podbag_runtime_possible(managed_vm)
        && ui.menu(
            "kube.localRuntime",
            &["kube.localRuntimeContainerd", "kube.localRuntimePodbag"],
        )? == 1
    {
        Runtime::Podbag
    } else {
        Runtime::Containerd
    };
    let version_label = format!(
        "{} ({})",
        ui.t("kube.localVersion"),
        ui.t("kube.localDefault")
    );
    let version = ui.input(&version_label, "", false, false)?;
    let version = version.trim();
    let nodes_label = format!("{} (1–255)", ui.t("kube.localNodes"));
    let nodes = ui.input(&nodes_label, "1", false, false)?;
    let nodes = nodes
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|n| *n > 0)
        .ok_or_else(|| Error::Failed(nodes_label.clone()))?;
    let version_text = if version.is_empty() {
        ui.t("kube.localDefault")
    } else {
        version.to_owned()
    };
    let mut summary = format!(
        "{} · {}: {nodes} · {version_text}",
        ui.t("kube.installTitle"),
        ui.t("kube.localNodes")
    );
    if runtime == Runtime::Podbag {
        summary = format!("{summary} · {}", ui.t("kube.localRuntimePodbag"));
    }
    ui.confirm(&summary, "kube.localCreate")?;
    Ok(LocalAction::Create {
        version: (!version.is_empty()).then(|| version.to_owned()),
        nodes,
        managed_vm,
        runtime,
    })
}

fn manage(ui: &mut Screen, mut cluster: LocalCluster) -> Result<(LocalAction, &'static str)> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut checking = cluster.state != ClusterState::Incomplete;
    if checking {
        std::thread::spawn(move || {
            let _ = tx.send(local::status());
        });
    }
    let checking_label = ui.t("engine.checking");
    let ready_label = ui.t("kube.localProvisioned");
    let incomplete_label = ui.t("kube.localIncomplete");
    let stopped_label = ui.t("kube.localStopped");
    let missing_label = ui.t("kube.localMissing");
    let unreachable_label = ui.t("kube.unreachable");
    let nodes_label = ui.t("kube.localNodes");
    let runtime_label = ui.t("kube.localRuntime");
    let actions = ["action.inspect", "kube.localReset", "action.remove"];
    let rows = actions.map(|key| ui.t(key));
    let i = loop {
        let selected = ui.pick_live_title(
            || {
                if checking && let Ok(result) = rx.try_recv() {
                    checking = false;
                    if let Ok(Some(live)) = result {
                        cluster = live;
                    }
                }
                let state = if checking {
                    checking_label.as_str()
                } else {
                    match cluster.state {
                        ClusterState::Ready => ready_label.as_str(),
                        ClusterState::Incomplete => incomplete_label.as_str(),
                        ClusterState::Stopped => stopped_label.as_str(),
                        ClusterState::Missing => missing_label.as_str(),
                        ClusterState::Unreachable => unreachable_label.as_str(),
                    }
                };
                let mut title = format!(
                    "{} · {} · {}: {}",
                    cluster.context, state, nodes_label, cluster.nodes
                );
                if cluster.runtime == Runtime::Podbag {
                    title = format!("{title} · {runtime_label}: Podbag");
                }
                title
            },
            |q| {
                Ok(rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| {
                        let text = row.to_lowercase();
                        q.split_whitespace().all(|word| text.contains(word))
                    })
                    .map(|(i, row)| (i, row.clone()))
                    .collect())
            },
        )?;
        if selected != 0 {
            break selected;
        }
        ui.json("kube.localTitle", &cluster)?;
    };
    let (action, confirm, progress) = if i == 1 {
        (
            LocalAction::Reset(cluster.context.clone()),
            "kube.localResetConfirm",
            "kube.localResetting",
        )
    } else {
        (
            LocalAction::Remove(cluster.context.clone()),
            "kube.localRemoveConfirm",
            "kube.localRemoving",
        )
    };
    ui.confirm(
        &format!("{} · {}", cluster.context, ui.t(confirm)),
        actions[i],
    )?;
    Ok((action, progress))
}
