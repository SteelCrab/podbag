//! The app around the window, on the mock backend: the mouse's side buttons, closing
//! to the tray and reopening, the tray's actions and texts, launch at login.

use std::sync::{Arc, Mutex};

use podbag_desktop::platform::{Action, Native, NativeMsg, TrayView};
use podbag_desktop::views::settings;
use podbag_desktop::{Desktop, Msg, Options, Page, shell};
use podbag_desktop_core::mock::Options as MockOptions;
use podbag_desktop_core::{Backend, TrayModel};
use podbag_ui::NavButton;
use podbag_ui::testing::Harness;
use podbag_ui::ui::UiView;

type H = Harness<UiView<Native>>;

/// The tray's texts as last shown.
#[derive(Clone, Default)]
struct FakeTray(Arc<Mutex<Vec<TrayModel>>>);

impl TrayView for FakeTray {
    fn show(&mut self, model: &TrayModel) {
        self.0.lock().unwrap().push(model.clone());
    }
}

impl FakeTray {
    fn last(&self) -> TrayModel {
        self.0.lock().unwrap().last().cloned().expect("shown")
    }
}

fn window(hide_on_close: bool) -> (H, FakeTray) {
    podbag_desktop::icons::install();
    let opts = MockOptions {
        instant: true,
        all_features: true,
        ..MockOptions::default()
    };
    let (backend, events) = Backend::mock(opts, || {});
    let desktop = Desktop::new(backend, events, Options::inline());
    let mut native = Native::new(desktop, Arc::new(|_| {}), hide_on_close);
    let tray = FakeTray::default();
    native.set_tray(Box::new(tray.clone()));
    (Harness::new(UiView::new(native), 1200., 800.), tray)
}

fn app(h: &H) -> &Desktop {
    &h.view().app.desktop
}

#[test]
fn side_buttons_go_back_and_forward() {
    let (mut h, _) = window(true);
    let start = app(&h).page;
    for page in [Page::Images, Page::Volumes] {
        h.click_id(shell::nav_id(page));
    }
    h.nav(NavButton::Back);
    assert_eq!(app(&h).page, Page::Images);
    h.nav(NavButton::Back);
    assert_eq!(app(&h).page, start);
    // Nothing further back.
    h.nav(NavButton::Back);
    assert_eq!(app(&h).page, start);
    h.nav(NavButton::Forward);
    h.nav(NavButton::Forward);
    assert_eq!(app(&h).page, Page::Volumes);
}

#[test]
fn side_buttons_leave_an_open_dialog_alone() {
    let (mut h, _) = window(true);
    h.click_id(shell::nav_id(Page::Images));
    h.view_mut().app.desktop.open_pull();
    h.repaint();
    h.nav(NavButton::Back);
    assert_eq!(app(&h).page, Page::Images);
}

#[test]
fn closing_hides_to_the_tray_and_the_dock_brings_it_back() {
    let (mut h, _) = window(true);
    h.close_window();
    assert!(!h.quit_requested());
    assert!(!h.window_visible());
    assert!(app(&h).hidden);
    h.reopen();
    assert!(h.window_visible());
    assert!(!app(&h).hidden);
}

#[test]
fn closing_quits_without_a_tray() {
    let (mut h, _) = window(false);
    h.close_window();
    assert!(h.quit_requested());
}

#[test]
fn client_titlebar_keeps_window_buttons_and_keyboard_focus_visible_in_both_themes() {
    use podbag_ui::{WindowFrame, layer, rgb};

    use podbag_desktop_core::ThemePreference::{Dark, Light, System};

    for (preference, system_dark, dark) in [
        (System, false, false),
        (System, true, true),
        (Dark, false, true),
        (Light, true, false),
    ] {
        let (mut h, _) = window(true);
        h.set_dark(system_dark);
        h.view_mut().app.desktop.set_theme(preference);
        h.set_window_frame(WindowFrame::Client { maximized: false });

        let (left, right, ink, focus) = if dark {
            (0x281c32, 0x503269, 0xe6daef, 0xefdbff)
        } else {
            (0x552695, 0x8343cc, 0xffffff, 0xffffff)
        };
        let background = h.scene().layers[layer::BASE]
            .quads
            .iter()
            .find(|quad| quad.gradient_end.is_some())
            .unwrap();
        assert_eq!(
            (background.color, background.gradient_end),
            (rgb(left), Some(rgb(right)))
        );
        let buttons = &h.scene().layers[layer::WINDOW_CONTROLS].icons;
        assert_eq!(buttons.len(), 3);
        assert!(buttons.iter().all(|button| button.color == rgb(ink)));

        h.tab();
        assert_eq!(h.focused(), Some(shell::SIDEBAR_TOGGLE));
        let ring = h.scene().layers[layer::BASE].overlay.last().unwrap();
        assert_eq!(ring.border_color, rgb(focus));
    }
}

#[test]
fn client_caption_fits_the_minimum_width_and_uses_the_system_close_policy() {
    use podbag_ui::WindowFrame;

    for hide_on_close in [false, true] {
        let (mut h, _) = window(hide_on_close);
        h.resize(560., 480.);
        h.set_window_frame(WindowFrame::Client { maximized: false });
        assert!(h.hitbox(shell::TOP_UPDATES).is_none());
        h.view_mut().app.desktop.command("check updates");
        h.message(NativeMsg::App(Msg::Wake));
        h.repaint();

        let drag = h.hitbox(shell::TITLEBAR_DRAG).unwrap();
        assert!(drag.w > 0.);
        let mut right = drag.right();
        for id in [
            podbag_desktop::views::notifications::OPEN,
            shell::TOP_SETTINGS,
            shell::TOP_UPDATES,
            shell::WINDOW_MINIMIZE,
            shell::WINDOW_MAXIMIZE,
            shell::WINDOW_CLOSE,
        ] {
            let rect = h.hitbox(id).unwrap();
            assert!(rect.x >= right && rect.right() <= 560.);
            right = rect.right();
        }
        h.click_id(shell::WINDOW_MAXIMIZE);
        assert_eq!(h.window_frame(), WindowFrame::Client { maximized: true });
        h.click_id(shell::WINDOW_MAXIMIZE);
        assert_eq!(h.window_frame(), WindowFrame::Client { maximized: false });
        h.click_id(shell::TOP_UPDATES);
        assert!(app(&h).open_sections.contains("updates"));
        h.click_id(shell::WINDOW_CLOSE);
        assert_eq!(h.quit_requested(), !hide_on_close);
        if hide_on_close {
            assert!(!h.window_visible());
            h.reopen();
            assert!(h.window_visible());
        }
    }
}

#[test]
fn client_window_controls_work_above_a_modal() {
    use podbag_ui::WindowFrame;

    let (mut h, _) = window(true);
    h.set_window_frame(WindowFrame::Client { maximized: false });
    h.view_mut().app.desktop.open_pull();
    h.repaint();
    h.click_id(shell::WINDOW_MAXIMIZE);
    assert_eq!(h.window_frame(), WindowFrame::Client { maximized: true });
    assert!(app(&h).in_dialog());
    let minimize = h.hitbox(shell::WINDOW_MINIMIZE).unwrap().center(0., 0.);
    let hit = h.scene().hit(podbag_ui::Point::new(minimize.x, minimize.y));
    assert_eq!(hit.map(|hit| hit.id), Some(shell::WINDOW_MINIMIZE));
    h.tab();
    assert!(
        ![
            shell::WINDOW_MINIMIZE,
            shell::WINDOW_MAXIMIZE,
            shell::WINDOW_CLOSE
        ]
        .contains(&h.focused().unwrap())
    );
    h.click_id(shell::WINDOW_CLOSE);
    assert!(!h.window_visible());
    assert!(!h.quit_requested());
}

#[test]
fn tray_items_open_the_window_where_they_say() {
    let (mut h, _) = window(true);
    h.close_window();
    h.message(NativeMsg::Action(Action::Settings));
    assert!(h.window_visible());
    assert_eq!(app(&h).page, Page::Settings);

    h.close_window();
    h.message(NativeMsg::Action(Action::Update));
    assert!(h.window_visible());
    assert_eq!(app(&h).page, Page::Settings);
    assert!(app(&h).open_sections.contains("updates"));

    h.click_id(shell::nav_id(Page::Images));
    h.close_window();
    h.message(NativeMsg::Action(Action::Open));
    assert!(h.window_visible());
    assert_eq!(app(&h).page, Page::Images);

    h.message(NativeMsg::Action(Action::Quit));
    assert!(h.quit_requested());
}

#[test]
fn the_tray_shows_the_cores_texts_and_follows_changes() {
    let (mut h, tray) = window(true);
    let shown = tray.last();
    assert_eq!(shown, app(&h).api.tray());
    assert!(shown.engine.contains("podbag"), "{shown:?}");
    // A change the core reports (here: another language) reaches the tray.
    h.view_mut().app.desktop.set_language("ko");
    h.message(NativeMsg::App(Msg::Wake));
    let after = tray.last();
    assert_ne!(after.quit, shown.quit);
    assert_eq!(after, app(&h).api.tray());
}

#[test]
fn the_window_stops_polling_while_hidden() {
    let (mut h, _) = window(true);
    h.close_window();
    // Hidden, the timers do nothing and ask for no wake-up soon.
    h.timer();
    assert!(app(&h).hidden);
    assert!(h.wake_at().is_none());
    h.message(NativeMsg::Action(Action::Open));
    assert!(!app(&h).hidden);
    assert!(h.wake_at().is_some());
}

#[test]
fn a_hidden_update_schedules_its_quit_without_reopening() {
    let (mut h, _) = window(true);
    h.close_window();
    h.timer();
    assert!(h.wake_at().is_none());

    let delay = std::time::Duration::from_secs(60);
    let before = std::time::Instant::now();
    h.view_mut().app.desktop.quit_soon(delay);
    h.message(NativeMsg::App(Msg::Wake));
    let due = h
        .wake_at()
        .expect("the hidden update must wake the event loop");
    assert!((before + delay..=std::time::Instant::now() + delay).contains(&due));
    assert!(!h.window_visible());
}

#[test]
fn quit_soon_ends_the_app_after_the_delay() {
    let (mut h, _) = window(true);
    h.view_mut()
        .app
        .desktop
        .quit_soon(std::time::Duration::from_millis(0));
    h.close_window();
    h.timer();
    assert!(h.quit_requested());
}

#[test]
fn launch_at_login_checkbox_switches_the_entry() {
    let (mut h, _) = window(true);
    h.click_id(shell::nav_id(Page::Settings));
    assert_eq!(app(&h).api.launch_at_login(), Ok(false));
    h.click_id(settings::LAUNCH);
    assert_eq!(app(&h).api.launch_at_login(), Ok(true));
    h.click_id(settings::LAUNCH);
    assert_eq!(app(&h).api.launch_at_login(), Ok(false));
}
