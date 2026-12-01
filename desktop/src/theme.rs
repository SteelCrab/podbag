//! Podbag Desktop's colors: the framework's light and dark
//! palettes, and the colored squares of the settings.

use podbag_desktop_core::ThemePreference;
use podbag_ui::ui::Theme;
use podbag_ui::{Color, rgb, rgba};

pub fn is_dark(pref: ThemePreference, system_dark: bool) -> bool {
    match pref {
        ThemePreference::Dark => true,
        ThemePreference::Light => false,
        ThemePreference::System => system_dark,
    }
}

pub fn theme(pref: ThemePreference, system_dark: bool) -> Theme {
    if is_dark(pref, system_dark) {
        Theme::dark()
    } else {
        Theme::light()
    }
}

pub struct Titlebar {
    pub left: Color,
    pub right: Color,
    pub controls: Theme,
}

pub fn titlebar(base: Theme, dark: bool) -> Titlebar {
    let white = rgb(0xffffff);
    let controls = Theme {
        ink: white,
        ink2: white,
        hover: rgba(0x37145e, 0.42),
        line: rgba(0xffffff, 0.30),
        accent: white,
        accent_soft: white,
        accent_text: rgb(0x55218f),
        red: white,
        red_soft: rgb(0xb42732),
        ..base
    };
    if dark {
        Titlebar {
            left: rgb(0x281c32),
            right: rgb(0x503269),
            controls: Theme {
                ink: rgb(0xf6edff),
                ink2: rgb(0xe6daef),
                hover: rgba(0xe1c5f8, 0.14),
                line: rgba(0xe1c5f8, 0.24),
                accent: rgb(0xefdbff),
                accent_soft: rgb(0xcdb4e4),
                accent_text: rgb(0x392149),
                ..controls
            },
        }
    } else {
        Titlebar {
            left: rgb(0x552695),
            right: rgb(0x8343cc),
            controls,
        }
    }
}

/// The icon square of a setting.
pub fn setting_color(key: &str) -> Color {
    rgb(match key {
        "startup" => 0x24846c,
        "language" => 0x3379bd,
        "theme" => 0x8254b2,
        "engine" => 0x516887,
        "vm" => 0xa76528,
        "updates" => 0x316fb9,
        "terminalCommand" => 0x3d7a55,
        _ => 0x677382,
    })
}
