//! The installed Training library and its localized search.
use super::super::dialog::{Error, Result, Screen};
use super::{http, practice};
use crate::preferences::{Appearance, LANGS, file};
use podbag::dashboard::{
    lab::Lab,
    training::{LessonRecord, open_training_guide, volume_tools_lab},
    tutorial::{Installed, parse_pack},
};
use podbag::volume_lesson::{self as lesson, Module, course::Instruction};
use std::{
    collections::BTreeMap,
    fs::File,
    io::Read,
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

pub const HTTP_ID: &str = "volume-api";

fn course_id(id: &str) -> String {
    if id == HTTP_ID {
        format!("course:{id}")
    } else {
        id.into()
    }
}

pub struct Launch {
    pub module: String,
    pub lang: String,
    pub tui: bool,
}

#[derive(Default)]
struct Catalog {
    started: Option<Instant>,
    refreshing: bool,
    revision: u64,
    error: Option<String>,
}

static CATALOG: Mutex<Catalog> = Mutex::new(Catalog {
    started: None,
    refreshing: false,
    revision: 0,
    error: None,
});

fn sync(force: bool) {
    let mut catalog = CATALOG.lock().unwrap();
    if catalog.refreshing
        || (!force
            && catalog
                .started
                .is_some_and(|at| at.elapsed() < Duration::from_secs(60)))
    {
        return;
    }
    catalog.started = Some(Instant::now());
    catalog.refreshing = true;
    catalog.error = None;
    std::thread::spawn(|| {
        let result = lesson::directory()
            .map_err(|e| e.to_string())
            .and_then(|dir| lesson::catalog::sync(&dir));
        let mut catalog = CATALOG.lock().unwrap();
        catalog.refreshing = false;
        catalog.revision += 1;
        catalog.error = match result {
            Err(error) => Some(error),
            Ok(report) if !report.failed.is_empty() => Some(
                report
                    .failed
                    .into_iter()
                    .map(|(id, e)| format!("{id}: {e}"))
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            _ => None,
        };
    });
}

fn label<'a>(step: &'a Instruction, lang: &str) -> &'a str {
    step.names
        .get(lang)
        .or_else(|| step.names.get("en"))
        .unwrap_or(&step.key)
}

fn steps(rec: &LessonRecord, look: &Appearance) -> Vec<Instruction> {
    let builtins: &[(&str, Option<&str>)] = match rec.id.as_str() {
        "volume-basics" => &[
            ("start", None),
            ("create", Some("podbag volume create my-api")),
            ("inspect", None),
            ("remove", None),
            ("verify", Some("podbag volume ls")),
            ("finish", Some("exit")),
        ],
        "container-basics" => &[
            ("start", None),
            (
                "run",
                Some(
                    "podbag run -d --name hello-web --network none docker.io/library/busybox:1.37.0 httpd -f -p 8080",
                ),
            ),
            ("stop", None),
            ("check", Some("podbag ps -a")),
            ("finish", Some("exit")),
        ],
        _ if !rec.steps.is_empty() => &[("start", None)],
        _ => &[],
    };
    let prefix = match rec.id.as_str() {
        "volume-basics" => "practice.",
        "container-basics" => "training.container.",
        _ => "training.course.",
    };
    let mut result = Vec::new();
    for (key, command) in builtins {
        let mut names = BTreeMap::new();
        for lang in LANGS {
            let mut local = look.clone();
            local.language = lang.into();
            names.insert(lang.into(), local.text(&format!("{prefix}{key}")));
        }
        result.push(Instruction {
            key: key.to_string(),
            names,
            command: command.map(str::to_string),
            ui: None,
        });
    }
    result.extend(rec.steps.iter().cloned());
    result
}

struct Entry {
    id: String,
    title: String,
    detail: String,
    fields: String,
    steps: Vec<(String, String, String)>,
}

impl Entry {
    fn lesson(rec: &LessonRecord, look: &Appearance) -> Self {
        let mut fields = rec.id.clone();
        let words = rec.record.words(look.lang());
        for w in rec.record.package.translations.values() {
            fields.push_str(&format!("\n{}\n{}", w.title, w.guide));
            if let Some(i) = &w.intro {
                fields.push_str(&format!("\n{}\n{}", i.title, i.text));
            }
        }
        let steps = steps(rec, look)
            .into_iter()
            .map(|s| {
                let mut fields = s.names.values().cloned().collect::<Vec<_>>();
                fields.push(s.key.clone());
                fields.extend(s.command.iter().cloned());
                if let Some(ui) = &s.ui {
                    fields.extend([ui.action.as_str().into(), ui.name.clone()]);
                }
                let mut name = label(&s, look.lang()).to_owned();
                if let Some(cmd) = s.command {
                    name.push_str(&format!(" · {cmd}"));
                }
                (fields.join("\n").to_lowercase(), name, s.key)
            })
            .collect();
        Self {
            id: course_id(&rec.id),
            title: words.title.clone(),
            detail: look.text(if rec.record.completed {
                "tutorial.complete"
            } else {
                "tutorial.installed"
            }),
            fields: fields.to_lowercase(),
            steps,
        }
    }

    fn http(rec: &Installed, look: &Appearance) -> Self {
        let mut text = HTTP_ID.to_string();
        for w in rec.pack.translations.values() {
            text.push_str(&format!(
                "\n{}\n{}\n{}\n{}\n{}\n{}",
                w.title, w.goal, w.create, w.write, w.serve, w.request
            ));
        }
        Self {
            id: HTTP_ID.into(),
            title: rec.pack.words(look.lang()).title.clone(),
            detail: look.text(if rec.complete {
                "tutorial.complete"
            } else {
                "tutorial.installed"
            }),
            fields: text.to_lowercase(),
            steps: Vec::new(),
        }
    }

    fn progress(&self, active: Option<&(String, String)>, look: &Appearance) -> String {
        let Some((_, stage)) = active.filter(|(id, _)| id == &self.id) else {
            return self.detail.clone();
        };
        let key = if stage == "restart" { "stop" } else { stage };
        if let Some(index) = self
            .steps
            .iter()
            .position(|(_, _, step)| step == key)
            .filter(|i| *i > 0)
        {
            look.text("training.progress.steps")
                .replace("{n}", &index.to_string())
                .replace("{total}", &self.steps.len().saturating_sub(1).to_string())
        } else {
            look.text("practice.current")
        }
    }

    fn row(&self, query: &str, progress: &str) -> Option<String> {
        let mut hit = None;
        for word in query.split_whitespace() {
            if self.fields.contains(word) || progress.to_lowercase().contains(word) {
                continue;
            }
            let (_, name, _) = self
                .steps
                .iter()
                .find(|(fields, _, _)| fields.contains(word))?;
            hit.get_or_insert(name);
        }
        Some(format!(
            "{} · {}",
            self.title,
            hit.map(String::as_str).unwrap_or(progress)
        ))
    }
}

fn install(ui: &mut Screen, http_path: &Path) -> Result<String> {
    let name = ui.field("tutorial.choose", "")?;
    let path = Path::new(name.trim());
    let path = path
        .strip_prefix("~")
        .ok()
        .and_then(|rest| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(rest)))
        .unwrap_or_else(|| path.to_owned());
    let mut bytes = Vec::new();
    File::open(&path)?
        .take((lesson::LIMIT + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > lesson::LIMIT {
        return Err(ui.t("tutorial.invalid").into());
    }
    if let Ok(pack) = parse_pack(&bytes) {
        ui.confirm(&pack.words(ui.look.lang()).title, "tutorial.install")?;
        Installed::install(http_path, pack)?;
        return Ok(HTTP_ID.into());
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| ui.t("tutorial.invalid"))?;
    let pack =
        lesson::parse_package(text).map_err(|e| format!("{} {e}", ui.t("tutorial.invalid")))?;
    if !lesson::catalog::usable_here(&pack, cfg!(windows)) {
        return Err(ui.t("learning.unsupported").into());
    }
    let id = Module::of(&pack)?.id().to_owned();
    let title = &pack
        .translations
        .get(ui.look.lang())
        .unwrap_or(&pack.translations["en"])
        .title;
    ui.confirm(title, "tutorial.install")?;
    volume_tools_lab("install", Some(text), None)?;
    Ok(course_id(&id))
}

fn library(ui: &mut Screen, path: &Path) -> Result<String> {
    let look = ui.look.clone();
    let page = look.text("training.modules");
    let guide = if look.lang() == "en" {
        "https://podbag.dev/blog/".into()
    } else {
        format!("https://podbag.dev/{}/blog/", look.lang())
    };
    loop {
        let mut revision = None;
        let mut entries = Vec::new();
        let mut polled = None;
        let mut active = None;
        let menu = [
            look.text("tutorial.choose"),
            guide.clone(),
            look.text("action.refresh"),
            look.text("training.containers"),
            look.text("practice.volumes"),
        ];
        let i = ui.pick_live(&page, |query| {
            let catalog = CATALOG.lock().unwrap();
            let current = catalog.revision;
            let busy = catalog.refreshing;
            let error = catalog.error.clone();
            drop(catalog);
            let mut changed = false;
            if polled.is_none_or(|at: Instant| at.elapsed() >= Duration::from_millis(750)) {
                let next = practice::active().map(|(id, stage)| (course_id(&id), stage));
                changed = active.is_some() && next.is_none();
                active = next;
                polled = Some(Instant::now());
            }
            if revision != Some(current) || changed {
                entries.clear();
                if let Some(rec) = Installed::load(path)? {
                    entries.push(Entry::http(&rec, &look));
                }
                entries.extend(
                    volume_tools_lab("status", None, None)?
                        .iter()
                        .map(|rec| Entry::lesson(rec, &look)),
                );
                revision = Some(current);
            }
            let mut rows = Vec::new();
            for (i, entry) in menu.iter().enumerate() {
                if query
                    .split_whitespace()
                    .all(|word| entry.to_lowercase().contains(word))
                {
                    let mut name = entry.clone();
                    if i == 2 {
                        if busy {
                            name.push_str(" …");
                        } else if let Some(err) = &error {
                            name.push_str(&format!(" · {err}"));
                        }
                    }
                    rows.push((i, name));
                }
            }
            rows.extend(entries.iter().enumerate().filter_map(|(i, entry)| {
                Some((
                    menu.len() + i,
                    entry.row(query, &entry.progress(active.as_ref(), &look))?,
                ))
            }));
            Ok(rows)
        })?;
        match i {
            0 => return install(ui, path),
            1 => {
                open::that_detached(&guide).map_err(|e| e.to_string())?;
            }
            2 => sync(true),
            3 | 4 => match practice::browse(ui, i == 4, None) {
                Err(Error::Back) | Ok(()) => {}
                Err(e) => return Err(e),
            },
            _ => return Ok(entries[i - menu.len()].id.clone()),
        }
    }
}

pub fn run(ui: &mut Screen, lab: &mut Lab, module: Option<&str>) -> Result<Option<Launch>> {
    // This page opens a module's real library only from the dashboard outside a practice shell.
    if std::env::var_os(lesson::SCOPE).is_some() {
        return Err(ui.t("learning.inSession").into());
    }
    let path = file("volume-api-tutorial.json")?;
    sync(false);
    let mut next = module.map(str::to_owned);
    loop {
        let id = match next.take() {
            Some(id) => id,
            None => library(ui, &path)?,
        };
        if id == HTTP_ID
            && let Some(rec) = Installed::load(&path)?
        {
            http(ui, lab, &path, rec)?;
        } else if let Some(launch) = detail(ui, id.strip_prefix("course:").unwrap_or(&id))? {
            return Ok(Some(launch));
        }
    }
}

fn detail(ui: &mut Screen, id: &str) -> Result<Option<Launch>> {
    ui.visit_training(&course_id(id));
    let lang = ui.look.lang().to_owned();
    let flavor = practice::Flavor::for_module(id);
    loop {
        let Some(rec) = volume_tools_lab("summary", None, Some(id))?
            .into_iter()
            .next()
        else {
            return Ok(None);
        };
        let words = rec.record.words(&lang);
        let steps = steps(&rec, ui.look);
        let state = flavor.status()?;
        let stage = if flavor.belongs(&state, &rec.id) {
            state["stage"].as_str()
        } else {
            None
        };
        let mut rows = Vec::new();
        let mut actions = Vec::new();
        let mut add = |action, label: String| {
            actions.push(action);
            rows.push(label);
        };
        if stage.is_some() {
            if flavor != practice::Flavor::Volumes {
                add("containers", ui.t("training.containers"));
            }
            if flavor != practice::Flavor::Containers {
                add("volumes", ui.t("practice.volumes"));
            }
        } else if !lesson::catalog::usable_here(&rec.record.package, cfg!(windows)) {
            add("unsupported", ui.t("learning.unsupported"));
        } else {
            if !rec.steps.is_empty() {
                add("tui", format!("{} · TUI", ui.t("lab.start")));
            }
            if flavor != practice::Flavor::Course || !rec.steps.is_empty() {
                add("cli", format!("{} · CLI", ui.t("lab.start")));
            }
        }
        add("progress", ui.t("training.progress"));
        add(
            "instructions",
            words
                .intro
                .as_ref()
                .map(|intro| intro.title.clone())
                .unwrap_or_else(|| ui.t("learning.instructions")),
        );
        if rec.record.guide_url(&lang).is_some() {
            add("guide", ui.t("training.guide"));
        }
        add("refresh", ui.t("action.refresh"));
        add("remove", ui.t("tutorial.uninstall"));
        add("back", ui.t("action.back"));
        let status = if let Some(stage) = stage {
            steps
                .iter()
                .find(|s| s.key == stage)
                .map(|s| label(s, &lang))
                .unwrap_or(stage)
                .to_owned()
        } else {
            ui.t(if rec.record.completed {
                "tutorial.complete"
            } else {
                "tutorial.installed"
            })
        };
        let title = format!("{} · {status}\n{}", words.title, words.guide);
        let choice = match ui.pick(&title, &rows) {
            Ok(i) => actions[i],
            Err(Error::Back) => return Ok(None),
            Err(e) => return Err(e),
        };
        match choice {
            "back" => return Ok(None),
            "unsupported" => ui.message(&words.title, &ui.t("learning.unsupported"))?,
            "refresh" => {
                if flavor == practice::Flavor::Course && rec.steps.is_empty() {
                    ui.work(&ui.t("action.refresh"), |_| {
                        volume_tools_lab("sync", None, None)
                    })?;
                }
            }
            track @ ("cli" | "tui") => {
                let tui = track == "tui";
                return Ok(Some(Launch {
                    module: rec.id.clone(),
                    lang,
                    tui,
                }));
            }
            "guide" => open_training_guide(&rec.id, &lang)?,
            a @ ("containers" | "volumes") => {
                match practice::browse(ui, a == "volumes", Some(&rec.id)) {
                    Err(Error::Back) | Ok(()) => {}
                    Err(e) => return Err(e),
                }
            }
            "instructions" => {
                let mut text = words.guide.clone();
                if let Some(intro) = &words.intro {
                    text.push_str(&format!("\n\n{}\n{}", intro.title, intro.text));
                }
                ui.message(&words.title, &text)?;
            }
            "progress" => {
                let current = steps.iter().position(|s| {
                    Some(s.key.as_str())
                        == stage
                            .map(|key| if key == "restart" { "stop" } else { key })
                            .or(if rec.record.completed {
                                None
                            } else {
                                Some("start")
                            })
                });
                let mut lines = Vec::new();
                for (i, step) in steps.iter().enumerate() {
                    let mark = if Some(i) == current {
                        "▶"
                    } else if current.is_some_and(|c| i < c)
                        || (stage.is_none() && rec.record.completed)
                    {
                        "✓"
                    } else {
                        "·"
                    };
                    let mut line = format!("{mark} {}", label(step, &lang));
                    if let Some(cmd) = state["command"]
                        .as_str()
                        .filter(|_| Some(i) == current)
                        .or(step.command.as_deref())
                    {
                        line.push_str(&format!("\n  {cmd}"));
                    }
                    if let Some(form) = &step.ui {
                        line.push_str(&format!("\n  {} {}", form.action.as_str(), form.name));
                    }
                    lines.push(line);
                }
                let body = if lines.is_empty() {
                    status
                } else {
                    lines.join("\n")
                };
                ui.message(&ui.t("training.progress"), &body)?;
            }
            "remove" => {
                ui.confirm(&ui.t("tutorial.removeNote"), "tutorial.uninstall")?;
                volume_tools_lab("remove", None, Some(&rec.id))?;
                return Ok(None);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_matches_words_across_languages_and_shows_the_step_command() {
        let pack = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/training/web-service-recovery.podbag"
        ));
        let dir = tempfile::tempdir().unwrap();
        let module = lesson::install(dir.path(), pack).unwrap();
        let record = lesson::read(dir.path(), &module).unwrap().unwrap();
        let rec = LessonRecord {
            id: module.id().into(),
            steps: lesson::course::instructions(&record.course().unwrap()),
            record,
        };
        let look = Appearance {
            language: "en".into(),
            ..Appearance::default()
        };
        let entry = Entry::lesson(&rec, &look);
        let line = entry
            .row("해결하기 missing site_title", &entry.detail)
            .unwrap();
        assert!(
            line.contains("Run the server with a missing setting") && line.contains("podbag run"),
            "{line}"
        );
        assert!(entry.row("site_title unknown_key", &entry.detail).is_none());
        let progress = entry.progress(Some(&(rec.id.clone(), "runFailed".into())), &look);
        assert!(progress.starts_with("In progress · 1/"), "{progress}");
    }

    #[test]
    fn course_with_json_lab_id_has_a_distinct_history_entry() {
        assert_ne!(course_id(HTTP_ID), HTTP_ID);
        assert_eq!(course_id("container-basics"), "container-basics");
    }
}
