//! The resource views of a running training session. All reads and actions use its registered engine.
use super::super::dialog::{Result, Screen};
use crate::preferences::Appearance;
use podbag::{
    client::Kind, dashboard::training::practice_volumes,
    volume_lesson::course::inspect_command_kind,
};
use serde_json::Value;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Containers,
    Volumes,
    Course,
    Offline,
}

impl Flavor {
    pub fn for_module(id: &str) -> Self {
        match id {
            "container-basics" => Self::Containers,
            "volume-basics" => Self::Volumes,
            "tui-volumes" => Self::Offline,
            _ => Self::Course,
        }
    }
    pub fn status(self) -> std::result::Result<Value, String> {
        if self == Self::Offline {
            return Ok(Value::Null);
        }
        self.request("status", None, None)
    }
    pub fn belongs(self, state: &Value, id: &str) -> bool {
        state["session"].is_string() && (self != Self::Course || state["module"] == id)
    }
    fn request(
        self,
        action: &str,
        session: Option<&str>,
        target: Option<&str>,
    ) -> std::result::Result<Value, String> {
        practice_volumes(
            action,
            session,
            target,
            self == Self::Containers,
            self == Self::Course,
        )
    }
}

/// The module whose practice shell owns the shared registration lock.
pub fn active() -> Option<(String, String)> {
    for (flavor, builtin) in [
        (Flavor::Course, ""),
        (Flavor::Containers, "container-basics"),
        (Flavor::Volumes, "volume-basics"),
    ] {
        if let Ok(state) = flavor.status()
            && let Some(stage) = state["stage"].as_str()
        {
            return Some((
                state["module"].as_str().unwrap_or(builtin).into(),
                stage.into(),
            ));
        }
    }
    None
}

enum Row {
    Read(Value),
    Action(String, String),
    Text(String),
    Back,
}

fn action_label(look: &Appearance, action: &str, name: &str) -> String {
    let key = match action {
        "open-web" => "training.openBrowser",
        "ports" => "training.viewPorts",
        "inspect-volume" | "inspect-failed" | "inspect" => "action.inspect",
        "remove" | "remove-volume" | "remove-image" | "remove-network" => "action.remove",
        "create-volume" => "volume.create",
        "resume" => "action.resume",
        "logs" => "action.logs",
        "start" => "action.start",
        "stop" => "action.stop",
        "restart" => "action.restart",
        "pause" => "action.pause",
        "pull" => "action.pull",
        "prune" => "action.prune",
        _ => action,
    };
    format!("{} · {name}", look.text(key))
}

fn rows(state: &Value, flavor: Flavor, volumes: bool, look: &Appearance) -> Vec<(String, Row)> {
    let mut rows = Vec::new();
    let stage = state["stage"].as_str().unwrap_or("");
    if !state["session"].is_string() {
        rows.push((look.text("learning.noSession"), Row::Back));
        return rows;
    }
    let kind = if volumes { "volumes" } else { "containers" };
    let entries = state[kind]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let mut add = |label, action| rows.push((label, action));
    let ui_action = state["ui"]["action"].as_str().unwrap_or("");
    let ui_name = state["ui"]["name"].as_str().unwrap_or("");
    let inspect_kind = state["command"].as_str().and_then(inspect_command_kind);
    let volume_step = match ui_action {
        "inspect" => inspect_kind == Some(Kind::Volumes),
        "prune" => ui_name == "volumes",
        "create-volume" | "remove-volume" => true,
        _ => false,
    };
    if !ui_action.is_empty() && volume_step == volumes {
        add(
            action_label(look, ui_action, ui_name),
            Row::Action(ui_action.into(), ui_name.into()),
        );
    }
    for entry in entries {
        if volumes {
            let Some(name) = entry["Name"].as_str() else {
                continue;
            };
            let inspect = if inspect_kind.is_some_and(|k| k != Kind::Volumes) {
                "inspect-volume"
            } else {
                "inspect"
            };
            add(
                format!("{} · {}", name, entry["Driver"].as_str().unwrap_or("")),
                Row::Action(inspect.into(), name.into()),
            );
            let removable = if flavor == Flavor::Course {
                state["remove_volume"] == name
            } else {
                name != "my-api" || stage == "remove"
            };
            if removable {
                add(
                    action_label(look, "remove", name),
                    Row::Action("remove".into(), name.into()),
                );
            }
        } else {
            let Some(id) = entry["Id"].as_str() else {
                continue;
            };
            let name = entry["Names"]
                .get(0)
                .and_then(Value::as_str)
                .unwrap_or(id)
                .trim_start_matches('/');
            let action = if state["inspect_container"] == name {
                Some("inspect-failed")
            } else {
                None
            };
            let detail = action.map_or_else(
                || Row::Read(entry.clone()),
                |a| Row::Action(a.into(), id.into()),
            );
            add(
                format!("{name} · {}", entry["Status"].as_str().unwrap_or("")),
                detail,
            );
            if state["stop"] == name
                || (flavor == Flavor::Containers && name == "hello-web" && stage == "stop")
            {
                add(
                    action_label(look, "stop", name),
                    Row::Action("stop".into(), id.into()),
                );
            }
            if state["web"]["container"] == name {
                let action = if state["web"]["ready"] == true {
                    "open-web"
                } else {
                    "ports"
                };
                add(
                    action_label(look, action, name),
                    Row::Action(action.into(), id.into()),
                );
            }
        }
    }
    let command = state["command"].as_str().unwrap_or("");
    let module = state["module"].as_str().unwrap_or("");
    let progress = [module, stage, command]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    add(
        format!("{} · {progress}", look.text("training.progress")),
        Row::Text(progress),
    );
    add(look.text("action.back"), Row::Back);
    rows
}

pub fn browse(ui: &mut Screen, volumes: bool, module: Option<&str>) -> Result<()> {
    let look = ui.look.clone();
    let title = look.text(if volumes {
        "practice.volumes"
    } else {
        "training.containers"
    });
    loop {
        let mut shown = Vec::new();
        let mut flavor = Flavor::Course;
        let mut state = Value::Null;
        let mut last = None;
        let i = ui.pick_live(&title, |query| {
            if last.is_none_or(|at: std::time::Instant| {
                at.elapsed() >= std::time::Duration::from_millis(750)
            }) {
                flavor = module.map(Flavor::for_module).unwrap_or(Flavor::Course);
                state = flavor.status()?;
                if let Some(id) = module {
                    if !flavor.belongs(&state, id) {
                        state = Value::Null;
                    }
                } else if state.is_null() {
                    flavor = if volumes {
                        Flavor::Volumes
                    } else {
                        Flavor::Containers
                    };
                    state = flavor.status()?;
                }
                shown = rows(&state, flavor, volumes, &look);
                last = Some(std::time::Instant::now());
            }
            Ok(shown
                .iter()
                .enumerate()
                .filter_map(|(i, (label, _))| {
                    let text = label.to_lowercase();
                    query
                        .split_whitespace()
                        .all(|word| text.contains(word))
                        .then(|| (i, label.clone()))
                })
                .collect())
        })?;
        match shown.swap_remove(i).1 {
            Row::Back => return Ok(()),
            Row::Read(value) => ui.json("action.inspect", &value)?,
            Row::Text(text) => ui.message(&title, &text)?,
            Row::Action(action, target) => {
                let session = state["session"]
                    .as_str()
                    .ok_or_else(|| ui.t("learning.noSession"))?;
                if matches!(
                    action.as_str(),
                    "remove" | "remove-volume" | "remove-image" | "remove-network" | "prune"
                ) {
                    ui.confirm(
                        &target,
                        if action == "prune" {
                            "action.prune"
                        } else {
                            "action.remove"
                        },
                    )?;
                }
                let result = flavor.request(&action, Some(session), Some(&target))?;
                if let Some(text) = result["text"].as_str() {
                    ui.message(&title, text)?;
                } else if !result["detail"].is_null() {
                    ui.json("action.inspect", &result["detail"])?;
                } else if action == "ports" && !result["web"].is_null() {
                    ui.json("training.viewPorts", &result["web"])?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn current_practice_step_uses_its_registered_object_and_expected_target() {
        let state = json!({"module":"course","session":"practice-1","stage":"visit","web":{"container":"web","port":8090,"ready":true},
            "containers":[{"Id":"c1","Names":["/web"]},{"Id":"c2","Names":["/other"]}],
            "volumes":[{"Name":"web","Driver":"local"}]});
        let look = Appearance::default();
        let containers = rows(&state, Flavor::Course, false, &look);
        let actions: Vec<_> = containers
            .iter()
            .filter_map(|(_, row)| match row {
                Row::Action(a, t) => Some((a.as_str(), t.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(actions, [("open-web", "c1")]);
        assert!(Flavor::Course.belongs(&state, "course"));
        assert!(!Flavor::Course.belongs(&state, "another-course"));
        assert!(
            rows(&state, Flavor::Course, true, &look)
                .iter()
                .all(|(_, row)| !matches!(row,Row::Action(a,_) if a=="open-web"))
        );
    }

    #[test]
    fn other_volume_inspection_cannot_advance_a_network_step() {
        let state = json!({"module":"course","session":"practice-1","stage":"inspect","command":"podbag network inspect demo",
            "ui":{"action":"inspect","name":"demo"},"volumes":[{"Name":"demo"}]});
        let rows = rows(&state, Flavor::Course, true, &Appearance::default());
        assert!(
            rows.iter()
                .any(|(_, r)| matches!(r,Row::Action(a,n) if a=="inspect-volume" && n=="demo"))
        );
        assert!(
            !rows
                .iter()
                .any(|(_, r)| matches!(r,Row::Action(a,_) if a=="inspect"))
        );
    }
}
