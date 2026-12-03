//! Podbag Desktop on podbag-ui.
//!
//! `--mock` or `PODBAG_DESKTOP_MOCK=1`: sample data instead of the engine, with the
//! core's `PODBAG_MOCK_*` options (scenario, rows, features, language).
//!
//! `PODBAG_DESKTOP_SHOT=1` (debug builds): a window that floats without taking the
//! focus, and preview commands on stdin, for screenshots.
//!
//! The window runs inside `platform::Native`, which adds the tray (menu bar) item, the
//! macOS app menu, and the close, Dock and quit behavior.

// Release builds on Windows open no console window next to the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::path::PathBuf;
use std::sync::Arc;

use podbag_desktop::platform::{Native, NativeMsg, Sender};
use podbag_desktop::{Desktop, Msg, Options, icons, images};
use podbag_desktop_core::Backend;
use podbag_desktop_core::mock;
use podbag_ui::ui::UiView;
use podbag_ui::{App, Point, Synthetic, WindowOptions};

use podbag_desktop_core::folders::{ID, config_dir, data_dir};

/// Where the earlier, WebView-based app (up to 0.3) kept its page's data. It marks an
/// update from that app, which does not get the first-launch star prompt.
fn webview_data() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let dir = std::env::var_os("HOME").map(|h| {
        PathBuf::from(h)
            .join("Library/WebKit")
            .join(ID)
            .join("WebsiteData")
    });
    #[cfg(windows)]
    let dir = std::env::var_os("LOCALAPPDATA").map(|d| PathBuf::from(d).join(ID));
    #[cfg(not(any(target_os = "macos", windows)))]
    let dir = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .map(|d| d.join(ID));
    dir
}

fn main() -> std::process::ExitCode {
    let terminal_tray = std::env::args_os().any(|a| a == "--tui-tray");
    if terminal_tray && !podbag_desktop::platform::HAS_TRAY {
        eprintln!("This build has no system tray support");
        return std::process::ExitCode::FAILURE;
    }
    if terminal_tray && podbag_desktop_core::system_tray::running().unwrap_or(false) {
        return std::process::ExitCode::SUCCESS;
    }
    let mock = std::env::args().any(|a| a == "--mock")
        || std::env::var("PODBAG_DESKTOP_MOCK").is_ok_and(|v| !v.is_empty() && v != "0");
    // Debug builds: a window that floats without taking the focus, and preview commands
    // on stdin (`nav images`, `theme dark`, `close`, `tray-menu`, …), for screenshots.
    let shot = cfg!(debug_assertions) && std::env::var_os("PODBAG_DESKTOP_SHOT").is_some();
    let app = App::<NativeMsg>::new();
    icons::install();
    images::install();
    let proxy = app.proxy();
    let send: Sender = Arc::new(move |m| {
        proxy.send(m);
    });
    let waker = {
        let send = send.clone();
        move || send(NativeMsg::App(Msg::Wake))
    };
    let (backend, events) = if mock {
        Backend::mock(mock::Options::from_env(), waker.clone())
    } else {
        Backend::real(
            env!("CARGO_PKG_VERSION"),
            config_dir().as_deref(),
            data_dir().as_deref(),
            webview_data().as_deref(),
            waker.clone(),
        )
    };
    if shot {
        let proxy = app.proxy();
        std::thread::spawn(move || {
            for line in std::io::stdin().lines() {
                let Ok(line) = line else { break };
                // `click x y`: a click at a point of the window (logical pixels).
                let sent = match click_at(&line) {
                    Some(at) => proxy.synthetic(Synthetic::Click(at)),
                    None => proxy.send(NativeMsg::App(Msg::Command(line))),
                };
                if !sent {
                    break;
                }
            }
        });
    }
    #[cfg(any(
        target_os = "macos",
        windows,
        all(target_os = "linux", feature = "linux-tray")
    ))]
    {
        let (on_action, on_tray) = (send.clone(), send.clone());
        use podbag_desktop::platform::Action;
        let keys = app.proxy();
        podbag_desktop::tray::forward_events(
            move |a| match a {
                // The app menu's Cut, Copy, Paste and Select All, and their shortcuts.
                Action::Edit(letter) => {
                    keys.synthetic(Synthetic::Key(podbag_ui::KeyPress::shortcut(letter)));
                }
                a => on_action(NativeMsg::Action(a)),
            },
            move || on_tray(NativeMsg::TrayHover),
        );
    }
    let options = Options {
        inline: false,
        monitor: !mock,
        waker: Arc::new(waker),
    };
    let window = WindowOptions {
        title: "Podbag Desktop".into(),
        width: 1200.,
        height: 800.,
        min_size: Some((560., 480.)),
        titlebar_drag: Some(podbag_desktop::shell::TITLEBAR_DRAG),
        activate: !shot && !terminal_tray,
        always_on_top: shot,
        debug: std::env::var_os("PODBAG_DESKTOP_LOG").is_some(),
        icon: Some(images::window_icon()),
        // desktop/linux/podbag-desktop.desktop
        app_id: Some("podbag-desktop".into()),
        ..WindowOptions::default()
    };
    // Runs on the main thread once the event loop runs, as the tray and menus need.
    let mut outcome = std::process::ExitCode::SUCCESS;
    app.run(window, || {
        let mut lease = None;
        let mut existing = false;
        let mut tray = start_tray(&backend);
        if tray.is_some() && (!mock || terminal_tray) {
            let sender = send.clone();
            match podbag_desktop_core::system_tray::register(move || {
                sender(NativeMsg::Action(podbag_desktop::platform::Action::Quit));
            }) {
                Ok(Some(file)) => lease = Some(file),
                Ok(None) => {
                    existing = true;
                    tray = None;
                }
                Err(e) => eprintln!("podbag-desktop: cannot register the tray: {e}"),
            }
        }
        if terminal_tray {
            if lease.is_some() {
                send(NativeMsg::HideToTray);
            } else {
                if !existing {
                    eprintln!("No system tray available in this desktop session");
                    outcome = std::process::ExitCode::FAILURE;
                }
                send(NativeMsg::Action(podbag_desktop::platform::Action::Quit));
            }
        }
        let desktop = Desktop::new(backend, events, options);
        let mut native = Native::new(desktop, send, tray.is_some());
        if let Some(file) = lease {
            native.register_tray(file);
        }
        if let Some(tray) = tray {
            native.set_tray(tray);
        }
        UiView::new(native)
    });
    outcome
}

fn click_at(line: &str) -> Option<Point> {
    let mut words = line.split_whitespace();
    if words.next() != Some("click") {
        return None;
    }
    let x = words.next()?.parse().ok()?;
    let y = words.next()?.parse().ok()?;
    Some(Point::new(x, y))
}

/// The tray item (and on macOS the app menu); None where there is none.
fn start_tray(backend: &Backend) -> Option<Box<dyn podbag_desktop::platform::TrayView>> {
    #[cfg(any(
        target_os = "macos",
        windows,
        all(target_os = "linux", feature = "linux-tray")
    ))]
    match podbag_desktop::tray::TrayHandle::start(&backend.tray()) {
        Ok(tray) => return Some(Box::new(tray)),
        Err(e) => eprintln!("podbag-desktop: no tray item: {e}"),
    }
    let _ = backend;
    None
}
