//! Exercise the native local cluster controls against the mock engine.

use podbag_desktop::views::{local_kubernetes as local, settings_search};
use podbag_desktop::{Desktop, Msg, Options, Page, dialogs};
use podbag_desktop_core::Backend;
use podbag_desktop_core::kubernetes::{Provider, Runtime};
use podbag_desktop_core::mock::{Calls, Options as MockOptions};
use podbag_ui::testing::Harness;
use podbag_ui::ui::UiView;
use podbag_ui::{Id, KeyPress, ModifiersState, Synthetic};

type Window = Harness<UiView<Desktop>>;

fn window(platform: &'static str, calls: &Calls, incomplete: bool) -> Window {
    podbag_desktop::icons::install();
    let opts = MockOptions {
        platform: Some(platform),
        instant: true,
        calls: calls.clone(),
        local_kube_incomplete: incomplete,
        ..MockOptions::default()
    };
    let (backend, events) = Backend::mock(opts, || {});
    let app = Desktop::new(backend, events, Options::inline());
    Harness::new(UiView::new(app), 1200., 1000.)
}

fn app(w: &Window) -> &Desktop {
    &w.view().app
}

fn settle(w: &mut Window) {
    w.message(Msg::Wake);
    w.repaint();
}

fn write(w: &mut Window, id: Id, text: &str) {
    w.click_id(id);
    let select = if cfg!(target_os = "macos") {
        ModifiersState::SUPER
    } else {
        ModifiersState::CONTROL
    };
    w.press_key(KeyPress::char("a").with_mods(select));
    w.input(Synthetic::Text(text.into()));
}

#[test]
fn macos_lifecycle_defaults_to_the_podbag_vm_and_maintains_contexts() {
    let calls = Calls::default();
    let mut w = window("macos", &calls, false);
    w.view_mut().app.go(Page::Kubernetes);
    settle(&mut w);
    assert_eq!(app(&w).page, Page::Kubernetes);
    open_installer(&mut w);
    assert!(w.shows("Install local Kubernetes"));
    assert!(calls.of("kube_list").is_empty());
    write(&mut w, local::VERSION, "v1.35.8");
    write(&mut w, local::NODES, "2");
    w.click_id(local::CREATE);
    settle(&mut w);
    assert!(!w.shows("Creating cluster…"));

    let cluster = app(&w).local_kube.cluster().unwrap();
    assert_eq!(cluster.provider, Provider::PodbagVm);
    assert_eq!(cluster.nodes, 2);
    assert_eq!(cluster.version.as_deref(), Some("v1.35.8"));
    assert!(cluster.ready);
    let context = cluster.context.clone();
    assert_eq!(app(&w).kube.context.as_deref(), Some(context.as_str()));
    assert!(app(&w).kube.contexts.contains(&context));
    assert_eq!(calls.of("local_kube_create"), ["true 2 v1.35.8 containerd"]);

    assert!(w.shows("Cluster created"));

    w.click_id(dialogs::YES);
    settle(&mut w);
    w.click_id(local::OPEN);
    settle(&mut w);
    assert!(w.shows("Manage local cluster"));
    w.view_mut().app.set_kube_context(Some("staging".into()));
    settle(&mut w);
    w.click_id(local::RESET);
    assert!(w.shows("Its workloads and stored data will be deleted."));
    w.click_id(dialogs::CANCEL);
    assert!(calls.of("local_kube_reset").is_empty());
    w.click_id(local::RESET);
    w.click_id(dialogs::YES);
    settle(&mut w);
    assert_eq!(calls.of("local_kube_reset"), [context.as_str()]);
    assert_eq!(app(&w).kube.context.as_deref(), Some("staging"));
    assert!(app(&w).local_kube.cluster().unwrap().ready);

    w.view_mut().app.set_kube_context(Some(context.clone()));
    settle(&mut w);
    w.click_id(local::REMOVE);
    w.click_id(dialogs::YES);
    settle(&mut w);
    assert_eq!(calls.of("local_kube_remove"), [context.as_str()]);
    assert!(app(&w).local_kube.cluster().is_none());
    assert!(app(&w).kube.context.is_none());
    assert!(!app(&w).kube.contexts.contains(&context));
    assert!(app(&w).kube.contexts.iter().any(|c| c == "staging"));
}

/// Open the local cluster window with the page's button.
fn open_installer(w: &mut Window) {
    w.click_id(local::OPEN);
    settle(w);
}

/// Choose item `n` of the select `id`.
fn choose(w: &mut Window, id: Id, n: usize) {
    w.click_id(id);
    w.click_id(id.with(("item", n)));
}

#[test]
fn macos_runtime_select_creates_a_podbag_cluster() {
    let calls = Calls::default();
    let mut w = window("macos", &calls, false);
    w.view_mut().app.go(Page::Kubernetes);
    settle(&mut w);
    open_installer(&mut w);
    assert!(w.hitbox(local::RUNTIME).is_some());
    assert!(!w.shows("Experimental. Each creation downloads the system images (about 560 MB)."));
    choose(&mut w, local::RUNTIME, 1);
    settle(&mut w);
    assert!(w.shows("Experimental. Each creation downloads the system images (about 560 MB)."));
    w.click_id(local::CREATE);
    settle(&mut w);
    assert_eq!(calls.of("local_kube_create"), ["true 1 - podbag"]);
    let cluster = app(&w).local_kube.cluster().unwrap();
    assert_eq!(cluster.runtime, Runtime::Podbag);
    w.click_id(dialogs::YES);
    settle(&mut w);
    w.view_mut().app.go(Page::Settings);
    settle(&mut w);
    w.click_id(settings_search::SEARCH);
    w.input(Synthetic::Text("Kubernetes".into()));
    w.click_id(settings_search::result_id("kube.localTitle"));
    settle(&mut w);
    // The runtime row: the installer form (with "containerd" in its select) is closed.
    assert!(w.shows("Pod runtime"));
    assert!(!w.shows("containerd"));
}

#[test]
fn macos_runtime_select_needs_the_vm() {
    let calls = Calls::default();
    let mut w = window("macos", &calls, false);
    w.view_mut().app.go(Page::Kubernetes);
    settle(&mut w);
    open_installer(&mut w);
    choose(&mut w, local::RUNTIME, 1);
    settle(&mut w);
    choose(&mut w, local::PROVIDER, 1);
    settle(&mut w);
    assert!(w.shows("Choose the Podbag virtual machine to use the Podbag runtime."));
    assert!(!w.shows("Experimental. Each creation downloads the system images (about 560 MB)."));
    w.click_id(local::CREATE);
    settle(&mut w);
    assert_eq!(calls.of("local_kube_create"), ["false 1 - containerd"]);
    assert_eq!(
        app(&w).local_kube.cluster().unwrap().runtime,
        Runtime::Containerd
    );
}

#[test]
fn settings_search_finds_windows_docker_fallback_and_rejects_zero_nodes() {
    let calls = Calls::default();
    let mut w = window("windows", &calls, false);
    w.view_mut().app.go(Page::Settings);
    settle(&mut w);
    w.click_id(settings_search::SEARCH);
    w.input(Synthetic::Text("Kubernetes".into()));
    w.click_id(settings_search::result_id("kube.localTitle"));
    settle(&mut w);
    assert!(app(&w).open_sections.contains(local::SECTION));
    w.click_id(local::OPEN);
    settle(&mut w);
    assert!(w.hitbox(local::PROVIDER).is_none());
    assert!(w.hitbox(local::RUNTIME).is_none());
    assert!(w.shows("Use a separate local Docker engine running Linux containers."));
    assert!(w.shows("Desktop packages include kind."));
    assert!(w.shows("add kind to your PATH"));
    write(&mut w, local::NODES, "0");
    assert!(w.hitbox(local::CREATE).is_none());
    write(&mut w, local::NODES, "1");
    w.click_id(local::CREATE);
    settle(&mut w);
    assert_eq!(
        app(&w).local_kube.cluster().unwrap().provider,
        Provider::Docker
    );
    assert_eq!(calls.of("local_kube_create"), ["false 1 - containerd"]);
}

#[test]
fn failed_creation_shows_owned_incomplete_cluster_and_allows_reset() {
    let calls = Calls::default();
    let mut w = window("linux", &calls, true);
    w.view_mut().app.go(Page::Kubernetes);
    settle(&mut w);
    open_installer(&mut w);
    w.click_id(local::CREATE);
    settle(&mut w);
    let cluster = app(&w).local_kube.cluster().unwrap();
    assert!(!cluster.ready);
    assert!(app(&w).kube.context.is_none());
    assert!(!app(&w).kube.contexts.contains(&cluster.context));
    assert!(w.shows("Setup incomplete"));
    assert!(w.shows("The local cluster did not reach readiness"));
    assert!(!w.shows("Creating cluster…"));
    assert!(w.hitbox(local::CREATE).is_none());
    w.click_id(local::REMOVE);
    w.click_id(dialogs::CANCEL);
    settle(&mut w);
    assert!(calls.of("local_kube_remove").is_empty());
    w.click_id(local::RESET);
    w.click_id(dialogs::YES);
    settle(&mut w);
    let cluster = app(&w).local_kube.cluster().unwrap();
    assert!(cluster.ready);
    assert!(app(&w).kube.contexts.contains(&cluster.context));
    assert!(w.shows("Cluster created"));
}

#[test]
fn closing_the_installer_leaves_setup_available_without_listing_resources() {
    let calls = Calls::default();
    let mut w = window("macos", &calls, false);
    w.view_mut().app.go(Page::Kubernetes);
    settle(&mut w);
    assert!(w.view().app.dialog.is_none());
    open_installer(&mut w);
    assert!(w.hitbox(local::CREATE).is_some());
    w.click_id(dialogs::CANCEL);
    settle(&mut w);
    assert!(w.hitbox(local::OPEN).is_some());
    assert!(calls.of("kube_list").is_empty());
    assert!(app(&w).kube.contexts.iter().any(|c| c == "staging"));
}

#[test]
fn desktop_observes_terminal_changes_and_releases_a_removed_managed_context() {
    use podbag_desktop_core::kubernetes::{LocalAction, Runtime};
    let (backend, events) = Backend::mock(
        MockOptions {
            platform: Some("macos"),
            instant: true,
            ..Default::default()
        },
        || {},
    );
    let mut w = Harness::new(
        UiView::new(Desktop::new(backend.clone(), events, Options::inline())),
        1200.,
        1000.,
    );
    let cluster = backend
        .local_kube_change(LocalAction::Create {
            version: None,
            nodes: 1,
            managed_vm: true,
            runtime: Runtime::Containerd,
        })
        .unwrap()
        .unwrap();
    w.view_mut().app.go(Page::Kubernetes);
    settle(&mut w);
    assert_eq!(
        app(&w).kube.context.as_deref(),
        Some(cluster.context.as_str())
    );
    w.view_mut()
        .app
        .set_kube_context(Some(cluster.context.clone()));
    backend
        .local_kube_change(LocalAction::Remove(cluster.context.clone()))
        .unwrap();
    local::open_installer(&mut w.view_mut().app);
    settle(&mut w);
    assert!(app(&w).local_kube.cluster().is_none());
    assert!(app(&w).kube.context.is_none());
    assert!(!app(&w).kube.contexts.contains(&cluster.context));
    assert!(w.hitbox(local::CREATE).is_some());
}

#[test]
fn ready_cluster_reloads_resources_when_the_selected_context_is_unchanged() {
    use podbag_desktop_core::kubernetes::LocalAction;

    let calls = Calls::default();
    let (backend, events) = Backend::mock(
        MockOptions {
            instant: true,
            calls: calls.clone(),
            local_kube_incomplete: true,
            ..Default::default()
        },
        || {},
    );
    assert!(
        backend
            .local_kube_change(LocalAction::Create {
                version: None,
                nodes: 1,
                managed_vm: false,
                runtime: Runtime::Containerd,
            })
            .is_err()
    );
    let context = backend.local_kube_status().unwrap().unwrap().context;
    let mut w = Harness::new(
        UiView::new(Desktop::new(backend.clone(), events, Options::inline())),
        1200.,
        1000.,
    );
    w.view_mut().app.go(Page::Kubernetes);
    settle(&mut w);
    // An unsuccessful reset can leave the managed context selected.
    w.view_mut().app.kube.context = Some(context.clone());
    assert!(!app(&w).kube_resources_enabled());
    let lists = calls.of("kube_list").len();
    assert!(app(&w).kube_counts.is_empty());

    backend
        .local_kube_change(LocalAction::Reset(context.clone()))
        .unwrap();
    local::refresh(&mut w.view_mut().app);
    settle(&mut w);
    assert_eq!(app(&w).kube.context.as_ref(), Some(&context));
    assert_eq!(calls.of("kube_list").len(), lists + 1);
    assert!(app(&w).kube_counts.contains_key("pods"));
    local::refresh(&mut w.view_mut().app);
    settle(&mut w);
    assert_eq!(calls.of("kube_list").len(), lists + 1);
}

#[test]
fn stopped_and_missing_local_clusters_show_their_live_state() -> Result<(), String> {
    use podbag_desktop::views::kubernetes as kube;
    use podbag_desktop_core::kubernetes::{ClusterState, LocalAction};

    for (live_state, expected_label) in [
        (ClusterState::Stopped, "Cluster stopped"),
        (ClusterState::Missing, "Cluster missing"),
        (ClusterState::Unreachable, "Not reachable"),
    ] {
        let (backend, events) = Backend::mock(
            MockOptions {
                platform: Some("linux"),
                instant: true,
                local_kube_state: Some(live_state),
                ..Default::default()
            },
            || {},
        );
        backend.local_kube_change(LocalAction::Create {
            version: None,
            nodes: 1,
            managed_vm: false,
            runtime: Runtime::Containerd,
        })?;
        let mut w = Harness::new(
            UiView::new(Desktop::new(backend, events, Options::inline())),
            1200.,
            1000.,
        );
        w.view_mut().app.go(Page::Kubernetes);
        settle(&mut w);

        let cluster = app(&w)
            .local_kube
            .cluster()
            .ok_or_else(|| format!("missing local cluster for state {live_state:?}"))?;
        assert!(!cluster.ready);
        assert_eq!(cluster.state, live_state);
        let rows = kube::clusters(app(&w));
        let row = rows
            .first()
            .ok_or_else(|| format!("missing Kubernetes cluster row for state {live_state:?}"))?;
        assert!(row.local);
        assert!(!row.ready);
        assert_eq!(row.state, expected_label);

        open_installer(&mut w);
        assert!(w.shows(expected_label));
        assert!(!w.shows("Cluster created"));
        assert!(w.hitbox(local::RESET).is_some());
        assert!(w.hitbox(local::REMOVE).is_some());
    }
    Ok(())
}
