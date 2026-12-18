//! Local cluster setup, installation progress and lifecycle controls.

use std::time::{Duration, Instant};

use podbag_desktop_core::kubernetes::{
    ClusterState, LocalAction, LocalCluster, Provider, Runtime, podbag_runtime_possible,
};
use podbag_ui::ui::Ui;
use podbag_ui::widgets::button::{self, Kind};
use podbag_ui::widgets::dialog::dialog;
use podbag_ui::widgets::scroll::{ScrollState, scroll_view};
use podbag_ui::widgets::select::{Item, select};
use podbag_ui::widgets::text_field::text_field;
use podbag_ui::{Id, Rect, TextInput};

use crate::app::Desktop;
use crate::dialogs::{Dialog, Then};
use crate::icons::Icon;
use crate::views::blocks::{Buttons, heading, input, small, spawn};
use crate::views::{field, fields, settings::form_field};

pub const SECTION: &str = "localKubernetes";
pub const OPEN: Id = Id(0x6b75_6265_1000);
pub const PROVIDER: Id = Id(0x6b75_6265_1001);
pub const VERSION: Id = Id(0x6b75_6265_1002);
pub const NODES: Id = Id(0x6b75_6265_1003);
pub const CREATE: Id = Id(0x6b75_6265_1004);
pub const RESET: Id = Id(0x6b75_6265_1005);
pub const REMOVE: Id = Id(0x6b75_6265_1006);
pub const REFRESH: Id = Id(0x6b75_6265_1007);
pub const RUNTIME: Id = Id(0x6b75_6265_1009);

type Status = Result<Option<LocalCluster>, String>;

pub struct State {
    status: Option<Status>,
    busy: Option<&'static str>,
    creation_started: Option<Instant>,
    error: Option<String>,
    provider: usize,
    /// 0: containerd, 1: Podbag.
    runtime: usize,
    version: TextInput,
    nodes: TextInput,
}

impl Default for State {
    fn default() -> Self {
        let mut nodes = input(NODES, "");
        nodes.set_content("1");
        Self {
            status: None,
            busy: None,
            creation_started: None,
            error: None,
            provider: 0,
            runtime: 0,
            version: input(VERSION, ""),
            nodes,
        }
    }
}

impl State {
    pub fn cluster(&self) -> Option<&LocalCluster> {
        self.status.as_ref()?.as_ref().ok()?.as_ref()
    }

    /// The label of the change that runs (creation, reset, removal), not of a status check.
    pub fn change_running(&self) -> Option<&'static str> {
        self.busy.filter(|key| *key != "engine.checking")
    }
}

fn ready_key(cluster: &LocalCluster) -> &'static str {
    match cluster.state {
        ClusterState::Ready => "kube.localProvisioned",
        ClusterState::Incomplete => "kube.localIncomplete",
        ClusterState::Stopped => "kube.localStopped",
        ClusterState::Missing => "kube.localMissing",
        ClusterState::Unreachable => "kube.unreachable",
    }
}

pub fn summary(d: &Desktop) -> String {
    d.local_kube
        .cluster()
        .map_or_else(String::new, |c| d.t(ready_key(c)))
}

pub fn refresh(d: &mut Desktop) {
    if d.local_kube.busy.is_some() {
        return;
    }
    d.local_kube.busy = Some("engine.checking");
    spawn(
        d,
        |api| api.local_kube_status(),
        |d, status| {
            let resources_were_enabled = d.kube_resources_enabled();
            if d.local_kube.status.as_ref() != Some(&status) {
                d.local_kube.error = None;
            }
            if let Ok(next) = &status
                && let Some(previous) = d.local_kube.cluster()
                && !next
                    .as_ref()
                    .is_some_and(|c| c.ready && c.context == previous.context)
            {
                let previous = previous.context.clone();
                d.kube.contexts.retain(|name| name != &previous);
                if d.kube.context.as_ref() == Some(&previous) {
                    d.kube.browse_existing = false;
                }
            }
            d.local_kube.status = Some(status);
            d.local_kube.busy = None;
            if !d.kube.browse_existing {
                let context = d
                    .local_kube
                    .cluster()
                    .filter(|c| c.ready)
                    .map(|c| c.context.clone());
                if d.kube.context != context || (!resources_were_enabled && context.is_some()) {
                    d.kube.context = context;
                    d.kube_reload();
                }
            }
        },
    );
}

pub fn change(d: &mut Desktop, action: LocalAction) {
    if d.local_kube.busy.is_some() {
        return;
    }
    let (progress, removed) = match &action {
        LocalAction::Create { .. } => ("kube.localCreating", None),
        LocalAction::Reset(_) => ("kube.localResetting", None),
        LocalAction::Remove(context) => ("kube.localRemoving", Some(context.clone())),
    };
    let creating = matches!(action, LocalAction::Create { .. });
    d.local_kube.busy = Some(progress);
    d.local_kube.creation_started = removed.is_none().then(Instant::now);
    d.local_kube.error = None;
    spawn(
        d,
        move |api| match api.local_kube_change(action) {
            Ok(cluster) => (Ok(cluster), None),
            Err(e) => (api.local_kube_status(), Some(e)),
        },
        move |d, (status, error)| {
            d.local_kube.busy = None;
            d.local_kube.creation_started = None;
            d.local_kube.status = Some(status);
            if error.is_none() {
                if let Some(removed) = removed {
                    d.kube.contexts.retain(|name| name != &removed);
                    if d.kube.context.as_ref() == Some(&removed) {
                        d.kube.context = None;
                        d.kube.browse_existing = false;
                    }
                } else if creating || !d.kube.browse_existing {
                    d.kube.browse_existing = false;
                    d.kube.context = d.local_kube.cluster().map(|c| c.context.clone());
                }
                d.kube_reload();
            }
            d.local_kube.error = error;
        },
    );
}

pub fn body(d: &mut Desktop, ui: &mut Ui, x: f32, y0: f32, w: f32) -> f32 {
    let t = ui.theme;
    let mut y = y0;
    if d.local_kube.status.is_none() && d.local_kube.busy.is_none() {
        refresh(d);
    }
    if let Some(cluster) = d.local_kube.cluster().cloned() {
        let engine = match cluster.provider {
            Provider::Docker => d.t("kube.localDockerEngine"),
            Provider::Podbag => "Podbag".into(),
            Provider::PodbagVm => d.t("kube.localPodbagVm"),
        };
        let runtime = match cluster.runtime {
            Runtime::Containerd => "containerd",
            Runtime::Podbag => "Podbag",
        };
        let rows = [
            field(d.t("kube.cluster"), cluster.context.clone(), true),
            field(d.t("settings.engine"), engine, false),
            field(d.t("kube.localRuntime"), runtime.to_owned(), false),
            field(
                d.t("kube.localVersion"),
                cluster
                    .version
                    .clone()
                    .unwrap_or_else(|| d.t("kube.localDefault")),
                false,
            ),
            field(d.t("kube.localNodes"), cluster.nodes.to_string(), false),
            field(d.t("settings.vmState"), d.t(ready_key(&cluster)), false),
        ];
        y += fields(ui, OPEN.with("summary"), x, y, w, &rows, "") + 12.;
        y += cluster_actions(d, ui, Rect::new(x, y, w, 32.), &cluster.context, false) + 8.;
    }
    if d.local_kube.creation_started.is_some()
        || (d.local_kube.cluster().is_none() && d.local_kube.status.is_some())
    {
        let key = d.local_kube.busy.unwrap_or("kube.installTitle");
        let mut row = Buttons::new(x, y, w);
        if row.add(
            ui,
            OPEN,
            &d.t(key),
            Some(Icon::Kubernetes),
            Kind::Normal,
            true,
        ) {
            open_installer(d);
        }
        y += row.height(y) + 8.;
    }
    if let Some(progress) = d.local_kube.busy {
        if d.local_kube.creation_started.is_none() {
            y += small(ui, x, y, w, &d.t(progress), t.ink2);
        }
    } else if let Some(error) = d.local_kube.error.as_ref().or_else(|| {
        d.local_kube
            .status
            .as_ref()
            .and_then(|status| status.as_ref().err())
    }) {
        y += small(ui, x, y, w, error, t.red) + 10.;
        let label = d.t("action.refresh");
        let bw = button::width(ui, &label, None, false);
        if button::button(
            ui,
            REFRESH,
            Rect::new(x, y, bw, 34.),
            &label,
            None,
            Kind::Normal,
            true,
        ) {
            refresh(d);
        }
        y += 42.;
    }
    y - y0
}

fn cluster_actions(d: &mut Desktop, ui: &mut Ui, r: Rect, context: &str, installer: bool) -> f32 {
    let enabled = d.local_kube.busy.is_none();
    let mut row = Buttons::new(r.x, r.y, r.w);
    let reset = row.add(
        ui,
        RESET,
        &d.t("kube.localReset"),
        None,
        Kind::Normal,
        enabled,
    );
    let remove = row.add(
        ui,
        REMOVE,
        &d.t("action.remove"),
        None,
        Kind::Danger,
        enabled,
    );
    if reset || remove {
        let (action, prompt, button) = if reset {
            (
                LocalAction::Reset(context.to_owned()),
                "kube.localResetConfirm",
                "kube.localReset",
            )
        } else {
            (
                LocalAction::Remove(context.to_owned()),
                "kube.localRemoveConfirm",
                "action.remove",
            )
        };
        d.open_dialog(Dialog::confirm(
            &d.tr,
            d.t(prompt),
            Some(d.t(button)),
            Then::LocalCluster { action, installer },
        ));
    }
    row.height(r.y)
}

pub fn open_installer(d: &mut Desktop) {
    refresh(d);
    d.open_dialog(Dialog::LocalInstaller(ScrollState::default()));
}

/// The label of the cluster list's button, and whether it adds a cluster: Podbag keeps
/// one local cluster, so with one the button manages it. A running change shows instead.
pub fn open_label(d: &Desktop) -> (String, bool) {
    match d.local_kube.change_running() {
        Some(progress) => (d.t(progress), false),
        None if d.local_kube.cluster().is_some() => (d.t("kube.manageLocal"), false),
        None => (d.t("kube.add"), true),
    }
}

/// Ask for the status once, when none is known.
pub fn ensure_status(d: &mut Desktop) {
    if d.local_kube.status.is_none() && d.local_kube.busy.is_none() {
        refresh(d);
    }
}

fn setup_form(d: &mut Desktop, ui: &mut Ui, r: Rect) -> f32 {
    let (x, mut y, w) = (r.x, r.y, r.w);
    let t = ui.theme;
    let platform = d.engine.as_ref().map(|e| e.platform);
    let mac = platform.map_or(cfg!(target_os = "macos"), |p| p == "macos");
    let linux = platform.map_or(cfg!(target_os = "linux"), |p| p == "linux");
    let prerequisites = if mac {
        "kube.localPrerequisitesMac"
    } else if linux {
        "kube.localPrerequisites"
    } else {
        "kube.localPrerequisitesDocker"
    };
    y += small(ui, x, y, w, &d.t(prerequisites), t.ink2) + 4.;
    y += small(ui, x, y, w, &d.t("kube.localKindPrerequisite"), t.ink2) + 12.;
    if mac {
        let options = [d.t("kube.localPodbagVm"), d.t("kube.localDockerEngine")];
        let items = options.each_ref().map(|s| Item::Option(s.as_str()));
        let rect = form_field(ui, x, &mut y, w, &d.t("settings.engine"));
        if let Some(next) = select(ui, PROVIDER, rect, &items, d.local_kube.provider, true) {
            d.local_kube.provider = next;
        }
    }
    // Podbag as the pod runtime needs Podbag's engine: the VM on macOS, or on Linux the
    // native engine that PODBAG_KUBERNETES_NATIVE=1 chose.
    let runtime_shown = mac || (linux && podbag_runtime_possible(false));
    let runtime_enabled = runtime_shown && (!mac || d.local_kube.provider == 0);
    let podbag_runtime = runtime_enabled && d.local_kube.runtime == 1;
    if runtime_shown {
        let podbag = d.t("kube.localRuntimePodbag");
        let items = [Item::Option("containerd"), Item::Option(podbag.as_str())];
        let rect = form_field(ui, x, &mut y, w, &d.t("kube.localRuntime"));
        let shown = usize::from(podbag_runtime);
        if let Some(next) = select(ui, RUNTIME, rect, &items, shown, runtime_enabled) {
            d.local_kube.runtime = next;
        }
        let note = if !runtime_enabled {
            Some("kube.localRuntimeNeedsVm")
        } else if podbag_runtime {
            Some("kube.localRuntimeNote")
        } else {
            None
        };
        if let Some(note) = note {
            y += small(ui, x, y, w, &d.t(note), t.ink2) + 8.;
        }
    }
    let rect = form_field(ui, x, &mut y, w, &d.t("kube.localVersion"));
    let placeholder = d.t("kube.localDefault");
    d.local_kube.version.set_placeholder(&placeholder);
    text_field(ui, &mut d.local_kube.version, rect, None, true);
    let nodes_label = format!("{} (1–255)", d.t("kube.localNodes"));
    let rect = form_field(ui, x, &mut y, w, &nodes_label);
    text_field(ui, &mut d.local_kube.nodes, rect, None, true);
    let nodes = d
        .local_kube
        .nodes
        .content()
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|&n| n > 0);
    let label = d.t("kube.localCreate");
    let bw = button::width(ui, &label, None, false);
    if button::button(
        ui,
        CREATE,
        Rect::new(x, y, bw, 34.),
        &label,
        None,
        Kind::Primary,
        nodes.is_some(),
    ) && let Some(nodes) = nodes
    {
        let version = d.local_kube.version.content().trim();
        let version = (!version.is_empty()).then(|| version.to_owned());
        let managed_vm = mac && d.local_kube.provider == 0;
        change(
            d,
            LocalAction::Create {
                version,
                nodes,
                managed_vm,
                runtime: if podbag_runtime {
                    Runtime::Podbag
                } else {
                    Runtime::Containerd
                },
            },
        );
    }

    y + 34. - r.y
}

pub fn installer(d: &mut Desktop, ui: &mut Ui, scroll: &mut ScrollState) -> bool {
    let mut close = false;
    let escape = dialog(ui, OPEN.with("installer"), 504., |ui, r| {
        let t = ui.theme;
        let mark = Rect::new(r.x, r.y, 34., 34.);
        ui.p.rounded(mark, 9., t.accent_soft);
        ui.p.icon(Icon::Kubernetes.id(), mark.center(22., 22.), t.accent_text);
        heading(
            ui,
            r.x + 44.,
            r.y + 5.,
            r.w - 80.,
            &d.t(
                if d.local_kube.cluster().is_some_and(|c| c.ready) && d.local_kube.busy.is_none() {
                    "kube.manageLocal"
                } else {
                    "kube.installTitle"
                },
            ),
            18.,
        );
        close = button::icon_button(
            ui,
            crate::dialogs::CANCEL,
            Rect::new(r.right() - 30., r.y, 30., 30.),
            Icon::Close.id(),
            &d.t("pull.close"),
            button::IconKind::Plain,
            true,
        );
        let y = r.y + 50.;
        let available = (ui.bounds().h - 150.).max(80.);
        let height = if scroll.content_height() > 0. {
            scroll.content_height().min(available)
        } else {
            available.min(320.)
        };
        scroll_view(
            ui,
            OPEN.with("content"),
            Rect::new(r.x, y, r.w, height),
            scroll,
            |ui, area| {
                let mut y = area.y;
                let x = area.x;
                let w = area.w - 8.;
                if let Some(started) = d.local_kube.creation_started {
                    y += installation_progress(d, ui, area, started);
                } else if let Some(progress) = d.local_kube.busy {
                    y += small(ui, x, y, w, &d.t(progress), t.ink2);
                } else {
                    if let Some(cluster) = d.local_kube.cluster().cloned() {
                        y += heading(ui, x, y, w, &d.t(ready_key(&cluster)), 16.) + 4.;
                        y += small(ui, x, y, w, &cluster.context, t.ink2) + 14.;
                        if cluster.ready {
                            let mut row = Buttons::new(x, y, w);
                            if row.add(
                                ui,
                                crate::dialogs::YES,
                                &d.t("kube.viewResources"),
                                None,
                                Kind::Primary,
                                true,
                            ) {
                                d.kube.context = Some(cluster.context.clone());
                                d.kube.browse_existing = false;
                                d.show_kube_resources();
                                close = true;
                            }
                            y += row.height(y) + 8.;
                        }
                        y +=
                            cluster_actions(d, ui, Rect::new(x, y, w, 32.), &cluster.context, true);
                        close |= d.dialog.is_some();
                    } else if matches!(d.local_kube.status, Some(Ok(None))) {
                        y += setup_form(d, ui, Rect::new(x, y, w, area.h));
                    } else {
                        let mut row = Buttons::new(x, y, w);
                        if row.add(ui, REFRESH, &d.t("action.retry"), None, Kind::Normal, true) {
                            refresh(d);
                        }
                        y += row.height(y);
                    }
                    if let Some(error) = d
                        .local_kube
                        .error
                        .as_ref()
                        .or_else(|| d.local_kube.status.as_ref()?.as_ref().err())
                    {
                        y += 10.;
                        y += small(ui, x, y, w, error, t.red);
                    }
                }
                y - area.y + 4.
            },
        );
        50. + scroll.content_height().min(available)
    });
    close || escape
}

fn installation_progress(d: &Desktop, ui: &mut Ui, area: Rect, started: Instant) -> f32 {
    let now = ui.now();
    let elapsed = now.saturating_duration_since(started);
    let w = area.w - 8.;
    let y = area.y + 182.;
    harbor(
        ui,
        Rect::new(area.x, area.y, w, 166.),
        elapsed.as_secs_f32(),
    );
    ui.repaint_at(now + Duration::from_millis(40));
    let seconds = elapsed.as_secs();
    let timer = format!("{}:{:02}", seconds / 60, seconds % 60);
    let layout = ui.p.layout(&timer, ui.style().with_size(13.).mono(), None);
    ui.p.draw_text(&layout, area.x + w - layout.width, y + 3., ui.theme.ink2);
    let message = d.t(d.local_kube.busy.unwrap_or("kube.localCreating"));
    let y = y + heading(ui, area.x, y, w - layout.width - 12., &message, 17.) + 5.;
    y + small(
        ui,
        area.x,
        y,
        w,
        &d.t("kube.installBackground"),
        ui.theme.ink2,
    ) - area.y
}

/// A gantry shuttles a container across the quay while the backend creates the cluster.
fn harbor(ui: &mut Ui, r: Rect, seconds: f32) {
    use podbag_ui::rgb;
    let navy = rgb(0x14283e);
    let steel = rgb(0x395570);
    let amber = rgb(0xf7bd66);
    let teal = rgb(0x69d5c0);
    ui.p.rounded(r, 10., navy);
    let cx = r.x + r.w / 2.;
    let dock = r.y + 135.;
    let span = (r.w * 0.25).min(104.);
    let left = cx - span;
    let right = cx + span;
    let moon = Rect::new(r.right() - 56., r.y + 16., 20., 20.);
    ui.p.rounded(moon, 10., rgb(0xffdb98));
    for (i, height) in [18., 27., 14., 40., 25., 46., 19., 35., 28., 16.]
        .iter()
        .enumerate()
    {
        let width = (r.w - 24.) / 10.;
        ui.p.fill(
            Rect::new(
                r.x + 12. + i as f32 * width,
                dock - height,
                width - 3.,
                *height,
            ),
            rgb(0x213b53),
        );
    }
    ui.p.fill(Rect::new(r.x + 12., dock, r.w - 24., 3.), steel);
    for i in 0..9 {
        let x = r.x + 14. + (r.w - 48.) * i as f32 / 9.;
        let y = dock + 10. + 5. * (i % 2) as f32;
        ui.p.rounded(
            Rect::new(x + 2. * (seconds + i as f32).sin(), y, 17., 1.5),
            1.,
            steel,
        );
    }
    let rail = r.y + 36.;
    let tower = left - 16.;
    ui.p.fill(Rect::new(tower, rail, 6., dock - rail), amber);
    ui.p.fill(Rect::new(tower - 6., dock - 4., 18., 4.), amber);
    ui.p.rounded(
        Rect::new(tower - 15., rail, right - tower + 36., 7.),
        2.,
        amber,
    );
    ui.p.rounded(Rect::new(tower - 15., rail + 7., 19., 12.), 2., steel);
    for i in 0..5 {
        ui.p.fill(Rect::new(tower, rail + 21. + i as f32 * 14., 6., 3.), steel);
    }
    // Load, lift, traverse, lower, release and return along the same rail.
    let phase = (seconds / 5.6).fract();
    let ease = |start: f32, end: f32| {
        let u = ((phase - start) / (end - start)).clamp(0., 1.);
        u * u * (3. - 2. * u)
    };
    let dx = ease(0.19, 0.51) - ease(0.75, 0.97);
    let hook_x = left + 26. + (right - left - 26.) * dx;
    let lift = 32. * ease(0.02, 0.19) - 14. * ease(0.51, 0.63) + 14. * ease(0.65, 0.75)
        - 32. * ease(0.97, 1.);
    let hook_y = dock - 22. - lift;
    ui.p.rounded(
        Rect::new(hook_x - 8., rail + 3., 16., 9.),
        3.,
        rgb(0xe68b4e),
    );
    for offset in [-5., 5.] {
        ui.p.fill(
            Rect::new(hook_x + offset, rail + 12., 1.5, hook_y - rail - 12.),
            steel,
        );
    }
    ui.p.rounded(Rect::new(hook_x - 12., hook_y, 24., 3.), 1.5, amber);
    let mut container = |x: f32, y: f32, color: podbag_ui::Color| {
        ui.p.rounded(Rect::new(x - 17., y, 34., 18.), 2., color);
        for n in 0..6 {
            ui.p.fill(
                Rect::new(x - 13. + n as f32 * 5., y + 3., 1.5, 12.),
                navy.with_alpha(0.35),
            );
        }
    };
    container(right - 36., dock - 18., rgb(0x578eb2));
    container(right, dock - 18., rgb(0xd78c56));
    if phase < 0.65 {
        container(hook_x, hook_y + 3., teal);
    } else {
        container(right, dock - 37., teal.with_alpha(1. - ease(0.90, 1.)));
        container(left + 26., dock - 19., teal.with_alpha(ease(0.90, 1.)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Msg, Options, Page, dialogs};
    use podbag_desktop_core::{Backend, mock};
    use podbag_ui::testing::Harness;
    use podbag_ui::ui::UiView;

    #[test]
    fn reopening_the_installer_shows_the_running_operation() {
        crate::icons::install();
        let (backend, events) = Backend::mock(
            mock::Options {
                instant: true,
                platform: Some("macos"),
                ..Default::default()
            },
            || {},
        );
        let mut app = Desktop::new(backend, events, Options::inline());
        app.go(Page::Kubernetes);
        let mut w = Harness::new(UiView::new(app), 1000., 740.);
        w.message(Msg::Wake);
        w.repaint();
        w.click_id(OPEN);
        w.message(Msg::Wake);
        w.repaint();
        assert!(w.hitbox(CREATE).is_some());
        let local = &mut w.view_mut().app.local_kube;
        local.busy = Some("kube.localCreating");
        local.creation_started = Some(Instant::now() - Duration::from_secs(8));
        w.repaint();
        assert!(w.shows("Creating cluster…"));
        assert!(w.hitbox(CREATE).is_none());
        w.click_id(dialogs::CANCEL);
        w.repaint();
        assert!(w.view().app.dialog.is_none());
        w.click_id(OPEN);
        w.repaint();
        assert!(w.shows("You can close this window"));
        assert!(w.hitbox(CREATE).is_none());
    }
}
