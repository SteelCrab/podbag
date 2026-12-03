//! Shared terminal surfaces, focus and status colors.
use super::preferences::Appearance;
use ratatui::style::{Color, Modifier, Style};
use ratatui::widgets::{Block, BorderType, Padding};

#[derive(Clone, Copy)]
pub(super) struct Theme {
    pub canvas: Style,
    pub surface: Style,
    pub bar: Style,
    pub selected: Style,
    pub accent: Color,
    pub muted: Color,
    pub edge: Color,
    pub good: Color,
    pub warn: Color,
    pub bad: Color,
}

impl Appearance {
    pub(super) fn palette(&self) -> Theme {
        use Color::{Reset, Rgb};
        let (bg, fg, surface, accent, muted, edge, good, warn, bad) = match self.theme.as_str() {
            "light" => (
                Rgb(245, 244, 249),
                Rgb(44, 37, 66),
                Rgb(255, 255, 255),
                Rgb(96, 58, 164),
                Rgb(94, 91, 113),
                Rgb(168, 156, 190),
                Rgb(23, 110, 86),
                Rgb(145, 89, 14),
                Rgb(160, 52, 67),
            ),
            "dark" => (
                Rgb(22, 21, 32),
                Rgb(236, 232, 246),
                Rgb(31, 29, 43),
                Rgb(197, 170, 255),
                Rgb(170, 163, 186),
                Rgb(90, 81, 110),
                Rgb(118, 216, 177),
                Rgb(246, 197, 122),
                Rgb(255, 151, 165),
            ),
            // Let the terminal choose the paper and ink in system mode.
            _ => (
                Reset,
                Reset,
                Reset,
                Rgb(151, 118, 201),
                Rgb(129, 124, 142),
                Rgb(128, 116, 148),
                Color::Green,
                Color::Yellow,
                Color::Red,
            ),
        };
        Theme {
            canvas: Style::new().fg(fg).bg(bg),
            surface: Style::new().fg(fg).bg(surface),
            bar: Style::new().fg(Rgb(242, 237, 255)).bg(Rgb(54, 43, 76)),
            selected: Style::new()
                .fg(Rgb(251, 246, 255))
                .bg(Rgb(87, 62, 123))
                .add_modifier(Modifier::BOLD),
            accent,
            muted,
            edge,
            good,
            warn,
            bad,
        }
    }
}

impl Theme {
    pub fn title(self) -> Style {
        Style::new().fg(self.accent).add_modifier(Modifier::BOLD)
    }

    pub fn panel(self) -> Block<'static> {
        Block::bordered()
            .border_type(BorderType::Rounded)
            .style(self.surface)
            .border_style(Style::new().fg(self.edge))
            .title_style(self.title())
    }

    pub fn dialog(self, title: &str) -> Block<'static> {
        self.panel()
            .title(format!(" {title} "))
            .padding(Padding::horizontal(1))
    }
}
