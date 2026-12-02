//! Read-only destinations and recent task results for one terminal session.
use super::{
    app::Effect,
    dashboard::Page,
    dialog::{Result, Screen},
};
use podbag::{client::Kind, dashboard::kubernetes::Resource};
use std::collections::VecDeque;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    List(Kind),
    Inspect(Kind, String, String, bool),
    Logs(String, String),
    Page(Page),
    Training(String),
    Kube {
        context: String,
        all: bool,
        kind: Resource,
    },
    Object {
        context: String,
        namespace: String,
        kind: Resource,
        name: String,
    },
}

pub struct History {
    entries: Vec<Route>,
    index: usize,
}
impl History {
    pub fn new(kind: Kind) -> Self {
        Self {
            entries: vec![Route::List(kind)],
            index: 0,
        }
    }
    pub fn visit(&mut self, route: Route) {
        if self.entries[self.index] == route {
            return;
        }
        self.entries.truncate(self.index + 1);
        if self.entries.len() == 100 {
            self.entries.remove(0);
        }
        self.entries.push(route);
        self.index = self.entries.len() - 1;
    }
    pub fn can_step(&self, delta: isize) -> bool {
        self.index
            .saturating_add_signed(delta)
            .min(self.entries.len() - 1)
            != self.index
    }
    pub fn step(&mut self, delta: isize) -> Option<Route> {
        let next = self
            .index
            .saturating_add_signed(delta)
            .min(self.entries.len() - 1);
        if next == self.index {
            return None;
        }
        self.index = next;
        Some(self.entries[next].clone())
    }
}

impl Route {
    pub fn from_effect(effect: &Effect) -> Option<Self> {
        match effect {
            Effect::Page(p) => Some(Self::Page(*p)),
            Effect::Inspect {
                kind,
                id,
                name,
                running,
            } => Some(Self::Inspect(*kind, id.clone(), name.clone(), *running)),
            Effect::Logs { id, name } => Some(Self::Logs(id.clone(), name.clone())),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct Notices {
    entries: VecDeque<(i64, String, bool)>,
}
impl Notices {
    pub fn record(&mut self, time: i64, text: &str, error: bool) {
        if self.entries.len() == 50 {
            self.entries.pop_front();
        }
        self.entries.push_back((time, text.into(), error));
    }
}

pub fn notifications(ui: &mut Screen, focus: &str) -> Result<()> {
    let mut first = match focus {
        "notifications.status" => Some(0),
        "notifications.history" => Some(1),
        _ => None,
    };
    loop {
        let rows = [
            ui.t("notifications.status")
                + if ui.look.routine_notices {
                    " ✓"
                } else {
                    " ☐"
                },
            ui.t("notifications.history"),
            ui.t("notifications.clear"),
        ];
        match if let Some(i) = first.take() {
            i
        } else {
            ui.pick(&ui.t("settings.notifications"), &rows)?
        } {
            0 => *ui.look = crate::preferences::Appearance::set_notices(!ui.look.routine_notices)?,
            1 => {
                let mut rows = Vec::new();
                for (time, text, error) in ui.notices.entries.iter().rev() {
                    let stamp = podbag::client::time::rfc3339((*time).max(0) as u64, 0);
                    let stamp = stamp.replace(".000000000Z", "Z");
                    let status = if *error {
                        ui.t("notifications.error")
                    } else {
                        "✓".into()
                    };
                    rows.push(format!("{stamp}  {status}  {text}"));
                }
                if rows.is_empty() {
                    rows.push(ui.t("notifications.empty"));
                }
                ui.message(&ui.t("notifications.history"), &rows.join("\n"))?;
            }
            _ => ui.notices.entries.clear(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn branching_history_replays_only_readable_destinations() {
        let mut h = History::new(Kind::Images);
        h.visit(Route::Page(Page::Tutorials));
        h.visit(Route::Training("example".into()));
        assert_eq!(h.step(-1), Some(Route::Page(Page::Tutorials)));
        assert_eq!(h.step(1), Some(Route::Training("example".into())));
        h.step(-1);
        h.visit(Route::List(Kind::Containers));
        assert_eq!(h.step(1), None);
        assert!(Route::from_effect(&Effect::Prune(Kind::Images)).is_none());
    }
    #[test]
    fn fifty_results_are_retained_while_routine_messages_are_hidden() {
        let mut app = super::super::App::new("test".into(), String::new());
        app.appearance.routine_notices = false;
        for n in 0..53 {
            app.say(n.to_string(), false);
        }
        assert!(app.message.is_none());
        app.say("error", true);
        assert_eq!(app.message, Some(("error".into(), true)));
        assert_eq!(app.notices.entries.len(), 50);
        assert_eq!(app.notices.entries.front().unwrap().1, "4");
    }
}
