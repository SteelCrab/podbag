//! The window on the mock backend, driven through the headless harness: navigation,
//! container actions, dialogs, the pull panel, languages, search and logs.

use podbag_desktop::app::{KubeKind, Tab};
use podbag_desktop::icons::Icon;
use podbag_desktop::views::{detail, pull, resources, settings, settings_search, training};
use podbag_desktop::{Desktop, Options, Page, dialogs, shell};
use podbag_desktop_core::mock::{Options as MockOptions, Scenario};
use podbag_desktop_core::{Backend, Event, Kind};
use podbag_ui::testing::Harness;
use podbag_ui::ui::UiView;
use podbag_ui::{Id, KeyPress, ModifiersState, NamedKey, Synthetic};

type H = Harness<UiView<Desktop>>;

/// The window as it opens (on Migrate, the start page).
fn start_window(opts: MockOptions) -> H {
    podbag_desktop::icons::install();
    let opts = MockOptions {
        instant: true,
        all_features: true,
        ..opts
    };
    let (backend, events) = Backend::mock(opts, || {});
    let app = Desktop::new(backend, events, Options::inline());
    Harness::new(UiView::new(app), 1200., 800.)
}

/// The window on Containers.
fn window_with(opts: MockOptions) -> H {
    let mut h = start_window(opts);
    h.view_mut().app.go(Page::Containers);
    h.repaint();
    h
}

fn window() -> H {
    window_with(MockOptions::default())
}

fn app(h: &H) -> &Desktop {
    &h.view().app
}

fn row(kind: Kind, i: usize) -> Id {
    resources::table_id(kind).with(("row", i))
}

/// Run what the backend reported (the window gets a wake-up for it).
fn wake(h: &mut H) {
    h.message(podbag_desktop::Msg::Wake);
}

fn container_state(h: &H, name: &str) -> String {
    let c = app(h).lists.containers.iter().find(|c| c.name() == name);
    c.map(|c| c.state.clone()).unwrap_or_default()
}

fn type_text(h: &mut H, text: &str) {
    h.input(Synthetic::Text(text.into()));
}

fn key(h: &mut H, k: NamedKey) {
    h.press_key(KeyPress::named(k));
}

#[test]
fn terraform_runs_the_selected_project_from_the_sidebar() {
    let mut h = window();
    let nav = shell::nav_id(Page::Terraform);
    let row = h.hitbox(nav).expect("Terraform sidebar item");
    assert!(h.scene().layers.iter().flat_map(|l| &l.icons).any(|i| {
        i.icon == Icon::Terraform.id() && row.contains(podbag_ui::Point::new(i.rect.x, i.rect.y))
    }));
    h.click_id(nav);
    h.click_id(Id::of("tf-path"));
    type_text(&mut h, "/tmp/example project");
    for action in ["init", "validate", "plan"] {
        h.click_id(Id::of(("terraform", action)));
        wake(&mut h);
        assert!(h.shows(&format!("terraform {action} · /tmp/example project")));
        for value in ["657.12 MiB", "328.64 MiB", "328.48 MiB", "50.0%"] {
            assert!(h.shows(value), "missing mirror metric: {value}");
        }
    }
}

#[test]
fn sandbox_guide_can_be_skipped_reopened_and_completed() {
    let mut h = window();
    let nav = shell::nav_id(Page::Sandboxes);
    let open = Id::of("sandbox-guide-open");
    let next = Id::of("sandbox-guide-next");
    let skip = Id::of("sandbox-guide-skip");
    h.click_id(nav);
    assert!(h.shows("Store shared files once"));
    let playback = Id::of("sandbox-guide-playback");
    let glyph_visible = |h: &H, icon: Icon| {
        let rect = h.hitbox(playback).unwrap();
        h.scene().layers.iter().flat_map(|l| &l.icons).any(|i| {
            i.icon == icon.id() && rect.contains(podbag_ui::Point::new(i.rect.x, i.rect.y))
        })
    };
    assert!(glyph_visible(&h, Icon::Pause));
    h.click_id(playback);
    assert!(glyph_visible(&h, Icon::Start));
    h.click_id(playback);
    assert!(glyph_visible(&h, Icon::Pause));
    assert!(!app(&h).api.settings().sandbox_guide_seen);
    h.click_id(skip);
    assert!(app(&h).api.settings().sandbox_guide_seen);
    assert!(h.hitbox(Id::of("sandbox-new")).is_some());
    h.click_id(shell::nav_id(Page::Containers));
    h.click_id(nav);
    assert!(h.hitbox(skip).is_none());
    h.resize(560., 520.);
    h.click_id(open);
    assert!(h.shows("Store shared files once"));
    h.click_id(next);
    assert!(h.shows("Create a branch workspace"));
    h.click_id(Id::of("sandbox-guide-back"));
    assert!(h.shows("Store shared files once"));
    h.click_id(next);
    h.click_id(next);
    assert!(h.shows("Connect your agent with MCP"));
    assert!(h.hitbox(skip).is_some());
    h.click_id(next);
    assert!(h.hitbox(Id::of("sandbox-repo")).is_some());
    assert!(
        app(&h)
            .api
            .sandbox_list(app(&h).session)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn sandbox_guide_finishes_offline_and_stays_closed_in_a_new_window() {
    let mut h = window_with(MockOptions {
        scenario: Scenario::Offline,
        ..MockOptions::default()
    });
    h.view_mut().app.go(Page::Sandboxes);
    h.repaint();
    for _ in 0..3 {
        h.click_id(Id::of("sandbox-guide-next"));
    }
    assert!(app(&h).api.settings().sandbox_guide_seen);
    assert!(h.hitbox(Id::of("sandbox-new")).is_none());
    let backend = app(&h).api.clone();
    let mut reopened = Desktop::new(backend, std::sync::mpsc::channel().1, Options::inline());
    reopened.go(Page::Sandboxes);
    let mut h = Harness::new(UiView::new(reopened), 730., 600.);
    assert!(h.hitbox(Id::of("sandbox-guide-next")).is_none());
    h.click_id(Id::of("sandbox-guide-open"));
    assert!(h.shows("Store shared files once"));
}

#[test]
fn sandbox_creation_keeps_the_form_visible_and_prevents_duplicate_submissions() {
    use std::time::{Duration, Instant};
    let opts = MockOptions {
        instant: true,
        all_features: true,
        ..MockOptions::default()
    };
    let gate = opts.sandbox_create_gate.clone();
    let (backend, events) = Backend::mock(opts, || {});
    podbag_desktop::icons::install();
    let mut d = Desktop::new(
        backend,
        events,
        Options {
            inline: false,
            ..Options::inline()
        },
    );
    d.go(Page::Sandboxes);
    let mut h = Harness::new(UiView::new(d), 780., 700.);
    let until = |h: &mut H, id: Id| {
        let deadline = Instant::now() + Duration::from_secs(5);
        while h.hitbox(id).is_none() {
            assert!(Instant::now() < deadline, "missing control {id:?}");
            std::thread::sleep(Duration::from_millis(5));
            wake(h);
        }
    };
    let new = Id::of("sandbox-new");
    h.click_id(Id::of("sandbox-guide-skip"));
    until(&mut h, new);
    h.click_id(new);
    h.click_id(Id::of("sandbox-repo"));
    type_text(&mut h, &std::env::temp_dir().to_string_lossy());
    h.click_id(Id::of("sandbox-branches"));
    let main = Id::of(("sandbox-branch", "main"));
    until(&mut h, main);
    h.click_id(main);
    gate.close();
    h.click_id(Id::of("sandbox-create"));
    assert!(h.shows("Creating sandbox"));
    assert!(h.shows("git-main"));
    assert!(h.hitbox(Id::of("sandbox-create")).is_none());
    assert!(h.shows("Workspace name"));
    assert!(h.hitbox(Id::of("sandbox-new")).is_none());
    gate.open();
    until(
        &mut h,
        Id::of(("sandbox-row", "sandbox-git-main")).with("copy-mcp"),
    );
    assert!(!h.shows("Creating sandbox"));
}

#[test]
fn git_sandboxes_keep_branches_and_actions_independent() {
    let mut h = window();
    h.resize(1280., 1000.);
    let nav = shell::nav_id(Page::Sandboxes);
    let nav_rect = h.hitbox(nav).expect("Git sandbox sidebar item");
    assert!(h.scene().layers.iter().flat_map(|l| &l.icons).any(|i| {
        i.icon == Icon::GitSandbox.id()
            && nav_rect.contains(podbag_ui::Point::new(i.rect.x, i.rect.y))
    }));
    h.click_id(nav);
    wake(&mut h);
    h.click_id(Id::of("sandbox-guide-skip"));
    let enter = |h: &mut H, id: Id, text: &str| {
        h.click_id(id);
        let command = if cfg!(target_os = "macos") {
            ModifiersState::SUPER
        } else {
            ModifiersState::CONTROL
        };
        h.press_key(KeyPress::char("a").with_mods(command));
        if text.is_empty() {
            key(h, NamedKey::Backspace);
        } else {
            type_text(h, text);
        }
    };
    let repo = std::env::temp_dir();
    assert!(h.hitbox(Id::of("sandbox-repo")).is_none());
    h.click_id(Id::of("sandbox-new"));
    enter(&mut h, Id::of("sandbox-repo"), &repo.to_string_lossy());
    h.click_id(Id::of("sandbox-new"));
    assert!(h.hitbox(Id::of("sandbox-repo")).is_none());
    for branch in ["feature/search", "feature/cache"] {
        h.click_id(Id::of("sandbox-new"));
        h.click_id(Id::of("sandbox-branches"));
        wake(&mut h);
        if branch == "feature/search" {
            let current = h
                .hitbox(Id::of(("sandbox-branch", "main")))
                .expect("current branch");
            for glyph in [Icon::GitSandbox, Icon::Check] {
                assert!(
                    h.scene()
                        .layers
                        .iter()
                        .flat_map(|l| &l.icons)
                        .any(|i| i.icon == glyph.id()
                            && current.contains(podbag_ui::Point::new(i.rect.x, i.rect.y)))
                );
            }
        }
        enter(
            &mut h,
            podbag_desktop::views::sandboxes::BRANCH_SEARCH,
            branch,
        );
        h.click_id(Id::of(("sandbox-branch", branch)));
        assert!(h.shows("Paste into your agent app’s MCP server settings or ask your agent to register it. Then reload the settings."));
        h.click_id(Id::of("sandbox-copy-repo-mcp"));
        let config: serde_json::Value =
            serde_json::from_str(&h.clipboard().read().unwrap()).unwrap();
        let (_, server) = config["mcpServers"]
            .as_object()
            .unwrap()
            .iter()
            .next()
            .unwrap();
        assert_eq!(
            server["args"],
            serde_json::json!(["sandbox", "mcp", "--repo", repo])
        );
        h.click_id(Id::of("sandbox-create"));
        wake(&mut h);
        assert!(!h.shows("Creating sandbox"));
        assert!(h.shows(branch), "{branch} in the list");
    }
    let alpha = Id::of(("sandbox-row", "sandbox-git-feature-search"));
    let beta = Id::of(("sandbox-row", "sandbox-git-feature-cache"));
    assert!(h.hitbox(alpha.with("shell")).is_none());
    assert!(h.hitbox(beta.with("shell")).is_some());
    assert!(h.hitbox(Id::of("sandbox-repo")).is_none());
    h.press_key(KeyPress::shortcut('f'));
    assert_eq!(h.focused(), Some(Id::of("sandbox-filter")));
    type_text(&mut h, "feature/search");
    assert!(h.hitbox(alpha.with("shell")).is_some());
    assert!(h.hitbox(beta).is_none());
    enter(&mut h, Id::of("sandbox-filter"), "no-matching-branch");
    assert!(h.hitbox(alpha.with("shell")).is_none());
    assert!(h.hitbox(beta.with("shell")).is_none());
    enter(&mut h, Id::of("sandbox-filter"), "");
    h.click_id(beta);

    h.click_id(beta.with("action.stop"));
    wake(&mut h);
    h.click_id(alpha);
    assert!(h.hitbox(alpha.with("shell")).is_some());
    for (row, name) in [(beta, "git-feature-cache"), (alpha, "git-feature-search")] {
        h.click_id(row);
        assert!(h.shows("Paste into your agent app’s MCP server settings or ask your agent to register it. Then reload the settings."));
        h.click_id(row.with("copy-mcp"));
        let config: serde_json::Value =
            serde_json::from_str(&h.clipboard().read().unwrap()).unwrap();
        let server = &config["mcpServers"][format!("podbag-{name}")];
        assert_eq!(server["type"], "stdio");
        assert!(server["command"].as_str().is_some_and(|s| !s.is_empty()));
        assert_eq!(
            server["args"],
            serde_json::json!(["sandbox", "mcp", "--sandbox", format!("sandbox-{name}")])
        );
    }
    let check_workspace = |h: &H, selected: &str| {
        let left = h.hitbox(alpha).expect("visible workspace list").x;
        let texts: Vec<_> = h
            .scene()
            .layers
            .iter()
            .flat_map(|l| &l.texts)
            .filter(|draw| draw.x >= left)
            .collect();
        for state in ["Running", "Stopped"] {
            assert_eq!(
                texts
                    .iter()
                    .filter(|draw| draw.layout.text() == state)
                    .count(),
                1,
                "one status label per workspace"
            );
        }
        let refs: Vec<_> = texts
            .iter()
            .filter(|draw| draw.layout.text() == selected)
            .collect();
        assert_eq!(refs.len(), 2, "selected reference in the list and details");
        for draw in refs {
            assert!(
                h.scene().layers.iter().flat_map(|l| &l.icons).any(|icon| {
                    icon.icon == Icon::GitSandbox.id()
                        && (0.0..10.0).contains(&(draw.x - icon.rect.right()))
                        && (icon.rect.y - draw.y).abs() < 10.
                }),
                "branch icon next to {selected}"
            );
        }
    };
    check_workspace(&h, "feature/search");
    h.resize(780., 1000.);
    h.click_id(beta);
    check_workspace(&h, "feature/cache");
    assert!(h.hitbox(beta.with("action.start")).is_some());
    assert!(h.hitbox(beta.with("shell")).is_none());
    assert!(h.hitbox(beta.with("patch")).is_some());

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let patch = repo.join(format!(
        "podbag-sandbox-test-{}-{now}.patch",
        std::process::id()
    ));
    h.click_id(beta.with("patch"));
    enter(&mut h, dialogs::INPUT, &patch.to_string_lossy());
    h.click_id(dialogs::YES);
    wake(&mut h);
    let saved = std::fs::read_to_string(&patch).expect("saved Git patch");
    std::fs::remove_file(&patch).unwrap();
    assert!(saved.starts_with("base-commit: 00000002"));

    h.click_id(beta.with("rename"));
    enter(&mut h, dialogs::INPUT, "git-feature-search");
    h.click_id(dialogs::YES);
    wake(&mut h);
    assert!(h.shows("A sandbox with that name already exists."));
    enter(&mut h, dialogs::INPUT, "renamed-cache");
    h.click_id(dialogs::YES);
    wake(&mut h);
    assert!(h.shows("renamed-cache"));
    assert!(h.hitbox(beta.with("action.start")).is_some());
    h.click_id(beta.with("copy-mcp"));
    assert!(
        h.clipboard()
            .read()
            .unwrap()
            .contains("sandbox-git-feature-cache")
    );
    h.click_id(beta.with("remove"));
    assert!(h.shows("Remove renamed-cache and its private changes?"));
    h.click_id(dialogs::YES);
    wake(&mut h);
    assert!(h.shows("feature/search"));
    assert!(h.hitbox(beta.with("action.start")).is_none());
    h.click_id(Id::of("sandbox-new"));
    h.click_id(Id::of("sandbox-options"));
    enter(&mut h, Id::of("sandbox-name"), "git-feature-search");
    h.click_id(Id::of("sandbox-create"));
    wake(&mut h);
    assert!(h.shows("A sandbox with that name already exists."));
    assert!(!h.shows("Creating sandbox"));
    assert!(h.hitbox(Id::of("sandbox-create")).is_some());
}

#[test]
fn scrolling_ten_workspaces_keeps_the_selected_actions_in_view() {
    use podbag_desktop_core::sandbox::{DEFAULT_IMAGE, GitCreate};
    use podbag_ui::{Point, ScrollDelta};

    let mut h = window();
    for index in 0..10 {
        let app = app(&h);
        app.api
            .sandbox_create(
                app.session,
                &GitCreate {
                    name: format!("agent-{index}"),
                    repo: std::env::temp_dir(),
                    reference: format!("feature/task-{index}"),
                    image: DEFAULT_IMAGE.into(),
                },
            )
            .unwrap();
    }
    h.view_mut().app.go(Page::Sandboxes);
    h.resize(1200., 610.);
    wake(&mut h);
    h.repaint();
    h.click_id(Id::of("sandbox-guide-skip"));
    let first = Id::of(("sandbox-row", "sandbox-agent-0"));
    let last = Id::of(("sandbox-row", "sandbox-agent-9"));
    let shell = h
        .hitbox(first.with("shell"))
        .expect("first workspace actions");
    let r = h.hitbox(first).expect("first workspace row");
    h.input(Synthetic::Scroll(
        Point::new(r.x + 14., r.y + 12.),
        ScrollDelta::Lines(0., -20.),
    ));
    h.repaint();
    assert_eq!(h.hitbox(first.with("shell")), Some(shell));
    h.click_id(last);
    assert!(h.hitbox(last.with("shell")).is_some());
    assert!(h.hitbox(first.with("shell")).is_none());
}

#[test]
fn every_view_is_reached_from_the_sidebar_and_history_goes_back() {
    let h = start_window(MockOptions::default());
    assert_eq!(app(&h).page, Page::Migrate, "Migrate is the start page");
    let mut h = window();
    assert!(app(&h).loaded, "the mock's lists load at start");
    assert_eq!(app(&h).page, Page::Containers);
    // Training lists the synced modules; the whole sidebar fits a taller window.
    h.resize(1200., 1100.);
    for page in [
        Page::Images,
        Page::Volumes,
        Page::Networks,
        Page::Sandboxes,
        Page::Terraform,
        Page::Models,
        Page::Training,
        Page::Migrate,
        Page::Kubernetes,
        Page::Settings,
        Page::Containers,
    ] {
        h.click_id(shell::nav_id(page));
        assert_eq!(app(&h).page, page, "{page:?}");
        if page == Page::Kubernetes {
            // The clusters: the first opens its resources.
            h.click_id(podbag_desktop::views::kubernetes::cluster_row(0));
        }
    }
    // Kubernetes and its resources.
    h.click_id(shell::nav_id(Page::Kubernetes));
    assert!(app(&h).kube_expanded);
    h.click_id(shell::kube_nav_id(KubeKind::Services));
    assert_eq!(app(&h).kube.kind, KubeKind::Services);
    assert!(!app(&h).kube.items.is_empty(), "the mock has services");
    // The top bar's settings, then back and forward.
    h.click_id(shell::TOP_SETTINGS);
    assert_eq!(app(&h).page, Page::Settings);
    h.click_id(shell::NAV_BACK);
    assert_eq!(app(&h).page, Page::Kubernetes);
    assert_eq!(app(&h).kube.kind, KubeKind::Services);
    // The sidebar item showed the clusters.
    h.click_id(shell::NAV_BACK);
    assert!(app(&h).kube.overview);
    h.click_id(shell::NAV_FORWARD);
    assert_eq!(app(&h).kube.kind, KubeKind::Services);
    // The keyboard: Cmd/Ctrl+[ or Alt+Left goes back too.
    let back = if cfg!(target_os = "macos") {
        KeyPress::char("[").with_mods(ModifiersState::SUPER)
    } else {
        KeyPress::named(NamedKey::ArrowLeft).with_mods(ModifiersState::ALT)
    };
    h.press_key(back);
    assert!(app(&h).kube.overview);
}

#[test]
fn a_container_stops_and_starts_again() {
    let mut h = window();
    assert_eq!(app(&h).lists.containers[0].name(), "web");
    assert_eq!(container_state(&h, "web"), "running");
    h.click_id(row(Kind::Containers, 0).with("stop"));
    assert_eq!(container_state(&h, "web"), "exited");
    assert!(!app(&h).busy.contains(&app(&h).lists.containers[0].id));
    h.click_id(row(Kind::Containers, 0).with("start"));
    assert_eq!(container_state(&h, "web"), "running");
}

#[test]
fn remove_asks_first_and_force_removes_a_running_container() {
    let mut h = window();
    let before = app(&h).lists.containers.len();
    // A stopped one: Cancel keeps it.
    let worker = app(&h)
        .lists
        .containers
        .iter()
        .position(|c| c.name() == "worker")
        .unwrap();
    h.click_id(row(Kind::Containers, worker).with("remove"));
    assert!(app(&h).dialog.is_some());
    assert_eq!(h.focused(), Some(dialogs::CANCEL), "Cancel has the focus");
    // Enter on the focused Cancel closes it.
    key(&mut h, NamedKey::Enter);
    assert!(app(&h).dialog.is_none());
    assert_eq!(app(&h).lists.containers.len(), before);
    // Again, and Remove.
    h.click_id(row(Kind::Containers, worker).with("remove"));
    h.click_id(dialogs::YES);
    assert!(app(&h).dialog.is_none());
    assert_eq!(app(&h).lists.containers.len(), before - 1);
    assert!(
        app(&h)
            .lists
            .containers
            .iter()
            .all(|c| c.name() != "worker")
    );
    // A running one is removed with force.
    h.click_id(row(Kind::Containers, 0).with("remove"));
    h.click_id(dialogs::YES);
    assert!(app(&h).lists.containers.iter().all(|c| c.name() != "web"));
}

#[test]
fn rename_keeps_tab_in_the_dialog_and_escape_closes_it() {
    let mut h = window();
    h.click_id(row(Kind::Containers, 0));
    assert_eq!(app(&h).detail.as_ref().map(|d| d.tab), Some(Tab::Info));
    h.click_id(detail::ACTIONS.with("rename"));
    assert!(app(&h).dialog.is_some());
    assert_eq!(
        h.focused(),
        Some(dialogs::INPUT),
        "the input has the focus once"
    );
    // Tab goes round the dialog's widgets only.
    let mut seen = Vec::new();
    for _ in 0..6 {
        h.tab();
        seen.push(h.focused().unwrap());
    }
    for id in &seen {
        assert!(
            [dialogs::INPUT, dialogs::CANCEL, dialogs::YES].contains(id),
            "{id:?} is outside the dialog"
        );
    }
    assert!(seen.contains(&dialogs::INPUT) && seen.contains(&dialogs::YES));
    h.shift_tab();
    assert!(app(&h).dialog.is_some());
    // Escape closes it; the page stays.
    key(&mut h, NamedKey::Escape);
    assert!(app(&h).dialog.is_none());
    assert!(app(&h).detail.is_some(), "Escape closed only the dialog");
    // Again: type a name and press Enter.
    h.click_id(detail::ACTIONS.with("rename"));
    type_text(&mut h, "frontend");
    key(&mut h, NamedKey::Enter);
    assert!(app(&h).dialog.is_none());
    assert_eq!(app(&h).lists.containers[0].name(), "frontend");
    // A name in use: the dialog stays with the error.
    h.click_id(detail::ACTIONS.with("rename"));
    type_text(&mut h, "db");
    key(&mut h, NamedKey::Enter);
    match &app(&h).dialog {
        Some(dialogs::Dialog::Ask { error, .. }) => assert!(error.contains("in use"), "{error}"),
        _ => panic!("the dialog closed"),
    }
    key(&mut h, NamedKey::Escape);
    // Escape on the page closes the details.
    key(&mut h, NamedKey::Escape);
    assert!(app(&h).detail.is_none());
}

#[test]
fn an_image_alias_opens_its_shared_image_from_the_filtered_list() {
    let mut h = window_with(MockOptions {
        scenario: Scenario::ImageTags,
        ..Default::default()
    });
    h.click_id(shell::nav_id(Page::Images));
    assert!(h.shows("kindest/node"));
    assert!(h.shows("stable"));
    let image = app(&h)
        .lists
        .images
        .iter()
        .find(|i| i.repo_tags.iter().any(|s| s == "nginx-site:stable"))
        .unwrap();
    let id = image.id.clone();
    h.click_id(resources::search_id(Kind::Images));
    type_text(&mut h, "nginx-site:stable");
    assert_eq!(app(&h).tables[1].count(), 1);
    h.click_id(row(Kind::Images, 0));
    assert_eq!(app(&h).detail.as_ref().unwrap().id, id);
}

#[test]
fn a_pull_runs_to_done() {
    let mut h = window();
    h.click_id(shell::nav_id(Page::Images));
    let before = app(&h).lists.images.len();
    h.click_id(Id::of("pull"));
    assert!(app(&h).pull.is_some());
    assert_eq!(h.focused(), Some(pull::INPUT));
    // A search, then a result, its tag, and the pull.
    type_text(&mut h, "nginx");
    let p = app(&h).pull.as_ref().unwrap();
    assert!(!p.results.is_empty(), "Docker Hub results");
    key(&mut h, NamedKey::ArrowDown);
    key(&mut h, NamedKey::Enter);
    assert_eq!(app(&h).pull.as_ref().unwrap().step, pull::Step::Tag);
    assert_eq!(h.focused(), Some(pull::TAG));
    // Escape steps back to the search.
    key(&mut h, NamedKey::Escape);
    assert_eq!(app(&h).pull.as_ref().unwrap().step, pull::Step::Search);
    // A full reference pulls at once.
    let input = &mut h.view_mut().app.pull.as_mut().unwrap().input;
    input.set_content("");
    type_text(&mut h, "busybox:1.37");
    key(&mut h, NamedKey::Enter);
    wake(&mut h);
    let p = app(&h).pull.as_ref().unwrap();
    assert_eq!(p.step, pull::Step::Done);
    assert_eq!(p.result, Some(Ok("busybox:1.37".to_string())));
    assert!(p.lines.len() > 3, "progress lines: {:?}", p.lines);
    assert_eq!(h.focused(), Some(pull::CLOSE));
    assert_eq!(app(&h).lists.images.len(), before + 1);
    key(&mut h, NamedKey::Enter);
    assert!(app(&h).pull.is_none(), "Enter on Close closes the panel");
}

#[test]
fn the_language_switches_to_korean_and_back() {
    let mut h = window();
    h.click_id(shell::nav_id(Page::Settings));
    h.click_id(settings::LANGUAGE);
    // The menu: system, then en, ko, …
    h.click_id(settings::LANGUAGE.with(("item", 2usize)));
    assert_eq!(app(&h).tr.lang, "ko");
    assert_eq!(app(&h).t("nav.containers"), "컨테이너");
    assert_eq!(app(&h).api.settings().language, "ko", "saved");
    h.click_id(settings::LANGUAGE);
    h.click_id(settings::LANGUAGE.with(("item", 1usize)));
    assert_eq!(app(&h).tr.lang, "en");
    assert_eq!(app(&h).t("nav.containers"), "Containers");
}

#[test]
fn search_filters_the_list_and_ctrl_f_focuses_it() {
    let mut h = window();
    let search = resources::search_id(Kind::Containers);
    h.press_key(KeyPress::shortcut('f'));
    assert_eq!(h.focused(), Some(search));
    type_text(&mut h, "postgres");
    assert!(h.hitbox(row(Kind::Containers, 0)).is_some());
    assert!(h.hitbox(row(Kind::Containers, 1)).is_none(), "one row left");
    h.click_id(row(Kind::Containers, 0));
    let id = app(&h).detail.as_ref().map(|d| d.id.clone()).unwrap();
    assert!(id.starts_with("b2c3"), "the db container: {id}");
    assert!(h.hitbox(shell::TOP_SEARCH).is_none());
    key(&mut h, NamedKey::Escape);
    h.click_id(shell::TOP_SEARCH);
    assert_eq!(h.focused(), Some(search));
    type_text(&mut h, "zzz");
    assert!(
        h.hitbox(row(Kind::Containers, 0)).is_none(),
        "nothing matches"
    );
}

#[test]
fn search_shortcut_focuses_settings_and_training() {
    let mut h = window();

    h.click_id(shell::nav_id(Page::Settings));
    h.press_key(KeyPress::shortcut('k'));
    assert_eq!(h.focused(), Some(settings_search::SEARCH));
    type_text(&mut h, "Check for updates");
    assert!(h.shows("Check for updates"));

    h.click_id(shell::nav_id(Page::Training));
    h.press_key(KeyPress::shortcut('k'));
    assert_eq!(h.focused(), Some(training::SEARCH));
    type_text(&mut h, "volume");
    assert_eq!(app(&h).training.search.content(), "volume");
}

#[test]
fn logs_follow_and_wrap() {
    let mut h = window();
    h.click_id(row(Kind::Containers, 0).with("logs"));
    assert_eq!(app(&h).detail.as_ref().map(|d| d.tab), Some(Tab::Logs));
    wake(&mut h);
    assert!(!app(&h).logs.lines.is_empty(), "the sample lines came");
    assert!(app(&h).logs.follow && app(&h).logs.wrap);
    h.click_id(detail::FOLLOW);
    assert!(!app(&h).logs.follow);
    h.click_id(detail::WRAP);
    assert!(!app(&h).logs.wrap);
    // Lines from another stream are not shown.
    let n = app(&h).logs.lines.len();
    let session = app(&h).session;
    app(&h).api.events().send(Event::Logs {
        session,
        generation: 999,
        lines: vec!["other".into()],
    });
    wake(&mut h);
    assert_eq!(app(&h).logs.lines.len(), n);
    // The Info tab.
    h.click_id(detail::TABS.with(0usize));
    assert_eq!(app(&h).detail.as_ref().map(|d| d.tab), Some(Tab::Info));
}

#[test]
fn events_of_an_old_engine_session_are_dropped() {
    let mut h = window();
    let old = app(&h).session;
    h.view_mut().app.switch_engine("docker").unwrap();
    wake(&mut h);
    assert_ne!(app(&h).session, old);
    let live = app(&h).live;
    app(&h).api.events().send(Event::Live {
        session: old,
        on: !live,
    });
    wake(&mut h);
    assert_eq!(app(&h).live, live, "an old session's event changed nothing");
}

#[test]
fn windows_vm_actions_confirm_before_stopping_workloads() {
    let mut h = window_with(MockOptions {
        platform: Some("windows"),
        language: Some("en".into()),
        ..MockOptions::default()
    });
    h.click_id(shell::nav_id(Page::Settings));
    h.click_id(settings::section_id("vm"));
    for action in ["stop", "restart"] {
        h.click_id(Id::of(("vm-settings", action)));
        assert!(h.shows("Any running containers in this VM will stop."));
        assert!(matches!(&app(&h).dialog, Some(dialogs::Dialog::Confirm {
            then: dialogs::Then::Vm(pending), ..
        }) if *pending == action));
        h.click_id(dialogs::CANCEL);
        assert_eq!(app(&h).api.vm_status().unwrap().unwrap().state, "running");
    }
    h.click_id(Id::of(("vm-settings", "stop")));
    h.click_id(dialogs::YES);
    assert_eq!(app(&h).api.vm_status().unwrap().unwrap().state, "stopped");
}

#[test]
fn vm_stop_uses_the_reported_container_count() {
    let mut h = window();
    h.view_mut().app.vm.as_mut().unwrap().containers = Some(3);
    h.view_mut().app.vm_action("stop");
    h.repaint();
    assert!(h.shows("Stop the VM? Containers that will stop: 3."));
    h.click_id(dialogs::CANCEL);
    h.view_mut().app.vm.as_mut().unwrap().containers = Some(0);
    h.view_mut().app.vm_action("stop");
    assert!(app(&h).dialog.is_none());
    assert_eq!(app(&h).api.vm_status().unwrap().unwrap().state, "stopped");
}

#[test]
fn offline_and_stopped_vm_pages_offer_their_way_out() {
    let mut h = window_with(MockOptions {
        scenario: Scenario::VmStopped,
        ..MockOptions::default()
    });
    assert!(!app(&h).reachable());
    assert!(h.hitbox(Id::of("offline-start")).is_some());
    h.click_id(Id::of("offline-start"));
    assert!(app(&h).reachable(), "Start VM started it");
    assert!(app(&h).loaded);

    let h = window_with(MockOptions {
        scenario: Scenario::Offline,
        ..MockOptions::default()
    });
    assert!(!app(&h).reachable());
    assert!(h.hitbox(Id::of("offline-retry")).is_some());
    assert!(
        h.hitbox(Id::of("offline-code")).is_some(),
        "a command to copy"
    );
}

#[test]
fn tab_goes_through_the_sidebar_then_the_toolbar_then_the_rows() {
    let mut h = window();
    let mut order = Vec::new();
    for _ in 0..40 {
        h.tab();
        order.push(h.focused().unwrap());
    }
    let at = |id: Id| order.iter().position(|x| *x == id).unwrap();
    let containers = at(shell::nav_id(Page::Containers));
    let settings = at(shell::nav_id(Page::Settings));
    let search = at(resources::search_id(Kind::Containers));
    let first_row = at(row(Kind::Containers, 0));
    let stop = at(row(Kind::Containers, 0).with("stop"));
    assert!(at(shell::SIDEBAR_TOGGLE) < containers);
    assert!(containers < settings && settings < search);
    assert!(search < first_row && first_row < stop);
    // Enter on a row's name opens it.
    while h.focused() != Some(row(Kind::Containers, 0)) {
        h.tab();
    }
    key(&mut h, NamedKey::Enter);
    assert!(app(&h).detail.is_some());
}

#[test]
fn the_sidebar_collapses_to_a_rail_and_back() {
    let mut h = window();
    assert!(!app(&h).collapsed());
    h.click_id(shell::SIDEBAR_TOGGLE);
    assert!(app(&h).collapsed());
    assert!(app(&h).api.settings().sidebar_collapsed, "saved");
    h.click_id(shell::SIDEBAR_TOGGLE);
    assert!(!app(&h).collapsed());
    // Dragging the divider resizes it.
    let r = h.hitbox(shell::SPLITTER).unwrap();
    let from = podbag_ui::Point::new(r.x + 4., 300.);
    h.drag(from, podbag_ui::Point::new(from.x + 60., 300.));
    assert_eq!(app(&h).settings.sidebar_width, 276);
}
