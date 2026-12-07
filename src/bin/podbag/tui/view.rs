//! Drawing the TUI: the engine and tabs at the top, the list with the selected object's
//! details, a message line and the keys at the bottom. Help, questions and prompts are
//! pop-ups; inspect and logs take the whole body. It fits 80×24. Where things are drawn
//! is kept in [`App::areas`], for the mouse.

use super::app::{App, Mode, Tone};
use super::icons;
use super::mouse::{Areas, hint_key};
use super::pull::PullForm;
use super::theme::Theme;
use podbag::client::{Kind, short_id};
use ratatui::Frame;
use ratatui::buffer::Buffer;
use ratatui::layout::{Alignment, Constraint, Layout, Margin, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Cell, Clear, Padding, Paragraph, Row, Table, TableState, Wrap};

pub fn draw(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let theme = app.appearance.palette();
    f.buffer_mut().set_style(area, theme.canvas);
    app.areas = Areas::default();
    let wide = area.width >= 96 && area.height >= 24;
    let gutter = u16::from(wide);
    let [header, workspace, keys] = Layout::vertical([
        Constraint::Length(if wide && area.height >= 34 { 3 } else { 1 }),
        Constraint::Fill(1),
        Constraint::Length(1),
    ])
    .areas(area);
    draw_header(f, app, header);
    let workspace = workspace.inner(Margin::new(gutter, 0));
    let show_pages = !app.appearance.sidebar && area.width >= 56 && area.height >= 20;
    let pages = if show_pages {
        shortcut_bar(
            workspace.width,
            theme,
            super::dashboard::Page::available()
                .map(|(n, p)| (format!("F{n}"), app.appearance.text(p.label()), p)),
        )
    } else {
        Vec::new()
    };
    let [tabs, body, navigation, message] = Layout::vertical([
        Constraint::Length(if wide { icons::RESOURCE_HEIGHT + 2 } else { 1 }),
        Constraint::Fill(1),
        Constraint::Length(bar_height(&pages)),
        Constraint::Length(1),
    ])
    .areas(workspace);
    if wide {
        draw_cards(f, app, tabs);
    } else {
        draw_tabs(f, app, tabs);
    }
    paint_shortcuts(f, navigation, pages, &mut app.areas.pages);
    let body = if let Some(info) = app.vm_info.as_ref() {
        let summary = vm_summary(info, &app.appearance);
        if summary.is_empty() {
            body
        } else {
            let [card, rest] =
                Layout::vertical([Constraint::Length(1), Constraint::Min(1)]).areas(body);
            f.render_widget(
                Paragraph::new(summary).style(Style::new().fg(theme.accent)),
                card,
            );
            rest
        }
    } else {
        body
    };
    let body = match training_parts(app) {
        Some(parts) => {
            // As tall as the wrapped hint needs, but the lists keep 3 rows.
            let height = parts.height(body.width).min(body.height.saturating_sub(3));
            let [body, panel] =
                Layout::vertical([Constraint::Min(3), Constraint::Length(height)]).areas(body);
            parts.draw(f, panel, theme);
            body
        }
        None => body,
    };
    let body = if app.appearance.sidebar && body.width >= 56 {
        let width = app
            .appearance
            .sidebar_width
            .clamp(14, 36)
            .min(body.width / 3);
        let [nav, body] =
            Layout::horizontal([Constraint::Length(width), Constraint::Fill(1)]).areas(body);
        draw_sidebar(f, app, nav);
        body
    } else {
        body
    };
    let body = draw_workflows(f, app, body);
    match &app.mode {
        Mode::Text { .. } => draw_text(f, app, body),
        _ => draw_list(f, app, body),
    }
    draw_message(f, app, message);
    draw_keys(f, app, keys);
    match app.mode.clone() {
        Mode::Help => draw_help(f, app),
        Mode::Confirm { question, .. } => draw_confirm(f, app, question),
        Mode::Input { prompt, text, .. } => {
            popup(
                f,
                theme,
                &prompt,
                vec![Line::from(vec![
                    Span::raw(text),
                    Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED)),
                ])],
            );
        }
        Mode::Pull(form) => draw_pull(f, app, &form),
        _ => {}
    }
}

/// The training panel: the step before, the current step, what to press (wrapped, so
/// the key at its end and a long command show whole), and the next step.
struct TrainingParts<'a> {
    title: String,
    above: Vec<Line<'a>>,
    hint: Paragraph<'a>,
    below: Vec<Line<'a>>,
}

impl TrainingParts<'_> {
    /// The hint is indented by 2 inside the borders.
    const INDENT: u16 = 2;

    fn hint_rows(&self, inner_width: u16) -> u16 {
        let width = inner_width.saturating_sub(Self::INDENT).max(1);
        u16::try_from(self.hint.line_count(width)).unwrap_or(u16::MAX)
    }

    /// The rows the whole panel needs at WIDTH, borders included.
    fn height(&self, width: u16) -> u16 {
        let lines = self.above.len() + self.below.len();
        (2 + lines as u16).saturating_add(self.hint_rows(width.saturating_sub(2)))
    }

    /// Row by row from the top: in a short AREA the next step goes first, then the hint's end.
    fn draw(self, f: &mut Frame, area: Rect, theme: Theme) {
        let block = Block::bordered()
            .style(theme.surface)
            .border_style(Style::new().fg(theme.edge))
            .title_style(theme.title())
            .title(self.title.clone());
        let inner = block.inner(area);
        f.render_widget(block, area);
        let rows = self.hint_rows(inner.width);
        let mut y = inner.y;
        let mut row = |f: &mut Frame, height: u16, indent: u16, widget: Paragraph| {
            let rect = Rect::new(
                inner.x + indent,
                y,
                inner.width.saturating_sub(indent),
                height,
            );
            f.render_widget(widget, rect.intersection(inner));
            y = y.saturating_add(height);
        };
        for line in self.above {
            row(f, 1, 0, Paragraph::new(line));
        }
        row(f, rows, Self::INDENT, self.hint);
        for line in self.below {
            row(f, 1, 0, Paragraph::new(line));
        }
    }
}

fn training_parts(app: &App) -> Option<TrainingParts<'static>> {
    let panel = app.training.as_ref()?;
    let look = &app.appearance;
    let lang = look.lang();
    let theme = look.palette();
    let mut above = Vec::new();
    if let Some(index) = panel.current.checked_sub(1) {
        above.push(Line::styled(
            format!("✓ {}", panel.name(index, lang)),
            Style::new().fg(theme.good),
        ));
    }
    above.push(Line::styled(
        format!(
            "▶ {}/{} {}",
            panel.current + 1,
            panel.steps.len(),
            panel.name(panel.current, lang)
        ),
        Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
    ));
    let below = if panel.current + 1 < panel.steps.len() {
        vec![Line::styled(
            format!("○ {}", panel.name(panel.current + 1, lang)),
            Style::new().fg(theme.muted),
        )]
    } else {
        Vec::new()
    };
    let hint = Paragraph::new(super::training::hint(look, panel, &app.lists))
        .style(Style::new().fg(theme.warn))
        .wrap(Wrap { trim: true });
    Some(TrainingParts {
        title: format!(" {} · {} ", look.text("training.title"), panel.title),
        above,
        hint,
        below,
    })
}

/// Spans in a row from `area`'s left: where each one is.
fn place(area: Rect, spans: &[Span]) -> Vec<Rect> {
    let mut x = area.x;
    spans
        .iter()
        .map(|s| {
            let w = (s.width() as u16).min((area.x + area.width).saturating_sub(x));
            let r = Rect::new(x, area.y, w, 1);
            x += w;
            r
        })
        .collect()
}

/// podbag, the engine (click or E to switch), the VM's state, where the `docker`
/// command goes (click or D to switch), and whether events come.
fn draw_header(f: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.appearance.palette();
    f.buffer_mut().set_style(area, theme.bar);
    let look = &app.appearance;
    let state = if app.engine_sleeping || app.windows_standby() {
        look.text("vm.state.standby")
    } else if app.vm_asleep() {
        look.text("terminal.offline")
    } else if app.live {
        look.text("terminal.live")
    } else {
        look.text("terminal.polling")
    };
    let line = Rect::new(area.x, area.y + area.height / 2, area.width, 1).intersection(area);
    let [left, right] = Layout::horizontal([
        Constraint::Fill(1),
        Constraint::Length((Span::raw(&state).width() as u16 + 4).min(line.width / 2)),
    ])
    .areas(line);
    let dim = Style::new().fg(Color::Rgb(203, 193, 220));
    let brand = if area.width >= 96 {
        concat!(" podbag ", env!("CARGO_PKG_VERSION"), " ")
    } else {
        " podbag "
    };
    let mut spans = vec![
        Span::styled(brand, theme.bar.add_modifier(Modifier::BOLD)),
        Span::styled(format!("  {} ", look.text("settings.engine")), dim),
        Span::styled(app.engine.clone(), theme.bar.add_modifier(Modifier::BOLD)),
        Span::styled(" (E)", dim),
    ];
    if let Some(vm) = app.vm
        && app.vm_info.is_none()
    {
        let color = if vm == "running" {
            Color::Rgb(143, 224, 190)
        } else {
            Color::Rgb(218, 206, 230)
        };
        spans.push(Span::styled("  VM ", dim));
        spans.push(Span::styled(
            vm_state_text(vm, &app.appearance),
            Style::new().fg(color),
        ));
    }
    let docker_at = spans.len() + 1;
    if let Some(d) = &app.docker {
        spans.push(Span::styled("  docker → ", dim));
        spans.push(Span::styled(
            d.name.clone(),
            theme.bar.add_modifier(Modifier::BOLD),
        ));
    }
    let places = place(left, &spans);
    app.areas.engine = places.get(2).copied();
    app.areas.docker = app
        .docker
        .as_ref()
        .and_then(|_| places.get(docker_at).copied());
    f.render_widget(Paragraph::new(Line::from(spans)), left);
    let asleep = app.vm_asleep() || app.engine_sleeping;
    let dot = if app.live && !asleep { "●" } else { "○" };
    let color = if asleep {
        Color::Rgb(246, 197, 122)
    } else if app.live {
        Color::Rgb(143, 224, 190)
    } else {
        Color::Rgb(218, 206, 230)
    };
    f.render_widget(
        Paragraph::new(Line::styled(
            format!("{dot} {state} "),
            Style::new().fg(color),
        ))
        .alignment(Alignment::Right),
        right,
    );
}

fn resource_count(app: &App, kind: Kind) -> Option<usize> {
    (app.loaded && !app.vm_asleep() && app.lists.errors[super::app::tab_index(kind)].is_none())
        .then(|| app.count(kind))
}

fn resource_name(app: &App, kind: Kind) -> String {
    app.appearance.text(&format!("nav.{}", kind.segment()))
}

fn draw_cards(f: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.appearance.palette();
    let cards = Layout::horizontal([Constraint::Fill(1); 4])
        .spacing(1)
        .split(area);
    for (i, k) in Kind::ALL.into_iter().enumerate() {
        let card = cards[i];
        let active = k == app.tab;
        let number = resource_count(app, k).map_or_else(|| "—".into(), |n| n.to_string());
        let mut block = theme
            .panel()
            .title_bottom(Line::from(format!(" [{}] ", i + 1)).right_aligned());
        if active {
            block = block
                .border_type(ratatui::widgets::BorderType::Thick)
                .style(theme.selected)
                .border_style(Style::new().fg(theme.accent))
                .title_style(theme.selected);
        }
        let inner = block.inner(card);
        f.render_widget(block, card);
        let name = resource_name(app, k);
        let style = if active {
            theme.selected
        } else {
            theme.surface.fg(theme.accent)
        };
        let paper = style.bg.unwrap_or(Color::Reset);
        let ink = style.fg.unwrap_or(theme.accent);
        let inner = inner.inner(Margin::new(u16::from(inner.width >= 24), 0));
        let name_width = Span::raw(&name).width() as u16;
        let content = if inner.width > icons::RESOURCE_WIDTH + name_width {
            let [art, text] = Layout::horizontal([
                Constraint::Length(icons::RESOURCE_WIDTH),
                Constraint::Fill(1),
            ])
            .spacing(1)
            .areas(inner);
            icons::resource(f, app, art, k, ink, paper);
            text
        } else {
            inner
        };
        let content = Rect::new(
            content.x,
            content.y + (content.height.saturating_sub(2)) / 2,
            content.width,
            2,
        )
        .intersection(content);
        f.render_widget(
            Paragraph::new(vec![
                Line::styled(number, Style::new().fg(ink).add_modifier(Modifier::BOLD)),
                Line::from(name),
            ]),
            content,
        );
        app.areas.tabs.push((card, k));
    }
}

fn draw_tabs(f: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.appearance.palette();
    let labels = Kind::ALL.map(|k| resource_name(app, k));
    let cells = Layout::horizontal([Constraint::Fill(1); 4]).split(area);
    for (i, k) in Kind::ALL.into_iter().enumerate() {
        let name = &labels[i];
        let count = resource_count(app, k)
            .map(|n| format!(" {n}"))
            .unwrap_or_default();
        let mut label = format!(" {} {name}{count}", i + 1);
        if Span::raw(&label).width() > usize::from(cells[i].width) {
            label = format!("{} {name}", i + 1);
        }
        let style = if k == app.tab {
            theme.selected.add_modifier(Modifier::UNDERLINED)
        } else {
            theme.surface
        };
        f.render_widget(Paragraph::new(label).style(style), cells[i]);
        app.areas.tabs.push((cells[i], k));
    }
}

fn draw_workflows(f: &mut Frame, app: &mut App, area: Rect) -> Rect {
    use ratatui::crossterm::event::KeyCode;
    if !matches!(app.mode, Mode::List)
        || app.training.is_some()
        || area.height < 9
        || area.width < 36
    {
        return area;
    }
    let mut actions = Vec::new();
    let mut add = |key: KeyCode, label: &str| {
        actions.push((key.to_string(), app.appearance.text(label), key.into()));
    };
    if !app.vm_asleep() {
        match app.tab {
            Kind::Images => add(KeyCode::Char('p'), "action.pull"),
            Kind::Volumes => add(KeyCode::Char('v'), "volume.create"),
            _ => {}
        }
    }
    for (c, label, _) in app.workflows() {
        add(KeyCode::Char(c), label);
    }
    if !app.vm_asleep()
        && matches!(app.tab, Kind::Networks | Kind::Volumes)
        && app.current().is_some()
    {
        add(KeyCode::Char('i'), "action.inspect");
    }
    if !app.vm_asleep() || app.windows_standby() {
        add(KeyCode::F(5), "action.refresh");
    }
    let buttons = shortcut_bar(area.width, app.appearance.palette(), actions);
    let [bar, rest] = Layout::vertical([
        Constraint::Length(bar_height(&buttons)),
        Constraint::Fill(1),
    ])
    .areas(area);
    paint_shortcuts(f, bar, buttons, &mut app.areas.tools);
    rest
}

/// Measure complete labels in terminal cells, wrapping buttons and their hit areas together.
struct Shortcut<T> {
    rect: Rect,
    label: Line<'static>,
    target: T,
}

fn shortcut_bar<T>(
    width: u16,
    theme: Theme,
    items: impl IntoIterator<Item = (String, String, T)>,
) -> Vec<Shortcut<T>> {
    let (mut x, mut y) = (0u16, 0u16);
    items
        .into_iter()
        .map(|(key, name, target)| {
            let label = Line::from(vec![
                Span::styled(format!(" {key} "), theme.title()),
                Span::raw(format!("{name} ")),
            ])
            .style(theme.surface);
            let length = label.width().min(width as usize) as u16;
            if x != 0 && x.saturating_add(length) > width {
                x = 0;
                y += 1;
            }
            let rect = Rect::new(x, y, length, 1);
            x = x.saturating_add(length).saturating_add(1);
            Shortcut {
                rect,
                label,
                target,
            }
        })
        .collect()
}

fn bar_height<T>(items: &[Shortcut<T>]) -> u16 {
    items.last().map_or(0, |item| item.rect.bottom())
}

fn paint_shortcuts<T>(
    f: &mut Frame,
    area: Rect,
    items: Vec<Shortcut<T>>,
    hits: &mut Vec<(Rect, T)>,
) {
    for item in items {
        let r = item.rect;
        let rect = Rect::new(area.x + r.x, area.y + r.y, r.width, 1).intersection(area);
        if !rect.is_empty() {
            f.render_widget(Paragraph::new(item.label), rect);
            hits.push((rect, item.target));
        }
    }
}

fn draw_sidebar(f: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.appearance.palette();
    let block = theme.panel();
    let inner = block.inner(area);
    f.render_widget(block, area);
    for (index, kind) in Kind::ALL.into_iter().enumerate() {
        let row = Rect::new(inner.x, inner.y + index as u16, inner.width, 1).intersection(inner);
        let style = if kind == app.tab {
            theme.selected
        } else {
            theme.surface
        };
        f.render_widget(
            Paragraph::new(format!("{} {}", index + 1, resource_name(app, kind))).style(style),
            row,
        );
        app.areas.tabs.push((row, kind));
    }
    for (index, (key, page)) in super::dashboard::Page::available().enumerate() {
        let row =
            Rect::new(inner.x, inner.y + 5 + index as u16, inner.width, 1).intersection(inner);
        f.render_widget(
            Paragraph::new(format!("F{} {}", key, app.appearance.text(page.label()))),
            row,
        );
        app.areas.pages.push((row, page));
    }
}

/// Source cell, heading and space for each visible column.
fn columns(
    kind: Kind,
    width: u16,
    inspector: bool,
) -> &'static [(usize, &'static str, Constraint)] {
    use Constraint::{Fill, Length};
    match (kind, width) {
        (Kind::Containers, 0..=58) => &[(0, "col.name", Fill(3)), (2, "detail.status", Fill(2))],
        (Kind::Containers, _) => &[
            (0, "col.name", Fill(2)),
            (1, "col.image", Fill(3)),
            (2, "detail.status", Fill(4)),
            (3, "col.ports", Fill(3)),
        ],
        (Kind::Images, 0..=58) => &[(0, "col.name", Fill(3)), (2, "col.size", Fill(2))],
        (Kind::Images, 59..=95) if inspector => &[
            (0, "col.name", Fill(3)),
            (2, "col.size", Length(10)),
            (3, "col.created", Fill(1)),
        ],
        (Kind::Images, _) => &[
            (0, "col.name", Fill(4)),
            (1, "col.id", Length(12)),
            (2, "col.size", Length(16)),
            (3, "col.created", Fill(2)),
        ],
        (Kind::Volumes, 0..=44) => &[(0, "col.name", Fill(3)), (1, "col.driver", Fill(2))],
        (Kind::Volumes, _) => &[
            (0, "col.name", Fill(3)),
            (1, "col.driver", Length(8)),
            (2, "col.created", Fill(2)),
        ],
        (Kind::Networks, 0..=58) => &[(0, "col.name", Fill(3)), (1, "col.driver", Fill(2))],
        (Kind::Networks, _) => &[
            (0, "col.name", Fill(2)),
            (1, "col.driver", Length(8)),
            (2, "col.subnet", Fill(2)),
            (3, "col.id", Length(12)),
        ],
    }
}

/// What an empty list says.
fn empty_text(app: &App) -> Vec<Line<'static>> {
    let theme = app.appearance.palette();
    if app.engine_sleeping || app.windows_standby() {
        return vec![
            Line::styled(app.appearance.text("vm.state.standby"), theme.title()),
            Line::from(format!("F5 · {}", app.appearance.text("action.start"))),
        ];
    }
    if app.vm_asleep() {
        return vec![
            Line::styled(app.appearance.text("terminal.vmUnavailable"), theme.title()),
            Line::from(format!("F9 · {}", app.appearance.text("nav.settings"))),
        ];
    }
    if let Some(error) = &app.lists.errors[super::app::tab_index(app.tab)] {
        return vec![
            Line::styled(error.clone(), Style::new().fg(theme.bad)),
            Line::from(format!("F5 · {}", app.appearance.text("action.retry"))),
        ];
    }
    if !app.loaded {
        return vec![Line::from(app.appearance.text("engine.checking"))];
    }
    if !app.search.is_empty() {
        return vec![Line::from(
            app.appearance
                .text("empty.search")
                .replace("{q}", &app.search),
        )];
    }
    let hint = Style::new().fg(theme.accent);
    // The command of the engine shown.
    let cli = if app.engine == "podbag" {
        "podbag"
    } else {
        "docker"
    };
    match app.tab {
        Kind::Containers => vec![
            Line::from(app.appearance.text("empty.containers.title")),
            Line::from(""),
            Line::styled(
                format!("  {cli} run -d --name web -p 8080:80 nginx:alpine"),
                hint,
            ),
        ],
        Kind::Images => vec![Line::from(app.appearance.text("empty.images.title"))],
        Kind::Volumes => vec![
            Line::from(app.appearance.text("empty.volumes.title")),
            Line::from(""),
            Line::styled(format!("  {cli} volume create data"), hint),
        ],
        Kind::Networks => vec![
            Line::from(app.appearance.text("empty.networks.title")),
            Line::from(""),
            Line::styled(format!("  {cli} network create app"), hint),
        ],
    }
}

fn draw_list(f: &mut Frame, app: &mut App, area: Rect) {
    let rows = app.rows(app.tab);
    let theme = app.appearance.palette();
    let split = area.width >= 102 && area.height >= 13;
    let (list_area, details_area) = if split
        && (!rows.is_empty()
            || app
                .vm_info
                .as_ref()
                .is_some_and(|v| app.vm_asleep() && v["next"].is_object()))
    {
        let [list, detail] = Layout::horizontal([
            Constraint::Fill(1),
            Constraint::Length((area.width / 3).min(48)),
        ])
        .spacing(1)
        .areas(area);
        (list, Some(detail))
    } else if area.height >= 14 && !rows.is_empty() {
        let [list, detail] =
            Layout::vertical([Constraint::Fill(1), Constraint::Length(7)]).areas(area);
        (list, Some(detail))
    } else {
        (area, None)
    };
    let block = theme
        .panel()
        .title(format!(" {} ", resource_name(app, app.tab)));
    let inner = block.inner(list_area);
    f.render_widget(block, list_area);
    if rows.is_empty() {
        let lines = empty_text(app);
        let asleep = app.vm_asleep();
        let link_width = lines.last().map_or(0, Line::width) as u16;
        let text = Paragraph::new(lines).wrap(Wrap { trim: false });
        let height = text.line_count(inner.width.max(1)).min(u16::MAX as usize) as u16;
        let has_logo = asleep
            && inner.width >= icons::BAG_WIDTH
            && inner.height >= height.saturating_add(icons::BAG_HEIGHT + 3);
        let art_height = if has_logo { icons::BAG_HEIGHT + 1 } else { 0 };
        let inset = inner
            .height
            .saturating_sub(height.saturating_add(art_height))
            / 2;
        if has_logo {
            let art = Rect::new(inner.x, inner.y + inset, inner.width, icons::BAG_HEIGHT);
            icons::bag(
                f,
                app,
                art,
                theme.accent,
                theme.surface.bg.unwrap_or(Color::Reset),
            );
        }
        let start = inset + art_height;
        let rect = Rect::new(inner.x, inner.y + start, inner.width, inner.height - start);
        f.render_widget(text.alignment(Alignment::Center), rect);
        if asleep && height <= rect.height && link_width <= rect.width {
            let button = Rect::new(
                rect.x + (rect.width - link_width) / 2,
                rect.y + height - 1,
                link_width,
                1,
            );
            app.areas
                .pages
                .push((button, super::dashboard::Page::Settings));
        }
        if let (Some(detail), Some(info)) = (details_area, &app.vm_info) {
            draw_vm_settings(f, app, info, detail);
        }
        return;
    }
    let columns = columns(app.tab, inner.width, split);
    let header = Row::new(
        columns
            .iter()
            .map(|(_, key, _)| Cell::from(app.appearance.text(key).to_uppercase())),
    )
    .style(Style::new().fg(theme.muted).add_modifier(Modifier::BOLD));
    let body = rows.iter().map(|r| {
        let style = match r.tone {
            Tone::Running => Style::new().fg(theme.good),
            Tone::Stopped => Style::new().fg(theme.muted),
            Tone::Other => Style::new().fg(theme.warn),
            Tone::Normal => Style::new(),
        };
        Row::new(columns.iter().map(|&(i, _, _)| {
            let cell = Cell::from(r.cells[i].as_str());
            if app.tab == Kind::Containers && i == 2 {
                cell.style(style)
            } else {
                cell
            }
        }))
    });
    let table = Table::new(body, columns.iter().map(|(_, _, width)| *width))
        .header(header)
        .column_spacing(1)
        .highlight_symbol("▸ ")
        .row_highlight_style(theme.selected);
    let selected = app.selected_index();
    let mut state = TableState::default().with_selected(Some(selected));
    f.render_stateful_widget(table, inner, &mut state);
    // Under the header row.
    let rows_area = Rect {
        y: inner.y + 1,
        height: inner.height.saturating_sub(1),
        ..inner
    };
    app.areas.rows = Some((rows_area, state.offset()));
    if let (Some(area), Some(row)) = (details_area, rows.get(selected)) {
        draw_details(f, app, &row.id, &row.name, area, split);
    }
}

/// Render the same data as stacked fields in the inspector or a compact key/value list.
fn draw_fields(
    f: &mut Frame,
    app: &App,
    title: &str,
    fields: Vec<(&str, String)>,
    area: Rect,
    stacked: bool,
) {
    let theme = app.appearance.palette();
    let block = theme
        .panel()
        .title(format!(" {title} "))
        .padding(Padding::horizontal(1));
    let inner = block.inner(area);
    let mut lines = Vec::new();
    let spacious = stacked && usize::from(inner.height) >= fields.len() * 3;
    for (key, value) in fields {
        let label = app.appearance.text(key);
        let value = if value.is_empty() {
            "—".into()
        } else {
            value
        };
        if stacked {
            lines.push(Line::styled(label, Style::new().fg(theme.muted)));
            lines.push(Line::from(value));
            if spacious {
                lines.push(Line::from(""));
            }
        } else {
            lines.push(Line::from(vec![
                Span::styled(format!("{label:<9} "), Style::new().fg(theme.muted)),
                Span::raw(value),
            ]));
        }
    }
    let text = Paragraph::new(lines).block(block);
    f.render_widget(
        if stacked {
            text.wrap(Wrap { trim: false })
        } else {
            text
        },
        area,
    );
}

fn draw_vm_settings(f: &mut Frame, app: &App, info: &serde_json::Value, area: Rect) {
    let next = &info["next"];
    let mut fields = Vec::new();
    if let Some(n) = next["cpus"].as_u64() {
        fields.push(("vm.cpu", format!("{n} vCPU")));
    }
    if let Some(n) = next["memoryMiB"].as_u64() {
        fields.push(("vm.memory", format!("{n} MiB")));
    }
    if let Some(n) = next["idleSeconds"].as_u64() {
        fields.push(("vm.idleSeconds", format!("{n} s")));
    }
    draw_fields(
        f,
        app,
        &app.appearance.text("terminal.nextStart"),
        fields,
        area,
        true,
    );
}

fn draw_details(f: &mut Frame, app: &App, id: &str, name: &str, area: Rect, stacked: bool) {
    let lines = match app.tab {
        Kind::Containers => {
            let Some(c) = app.lists.containers.iter().find(|c| c.id == id) else {
                return;
            };
            vec![
                ("col.id", short_id(&c.id).to_string()),
                ("col.image", c.image.clone()),
                ("detail.command", c.command.clone()),
                ("col.created", super::app::ago(app.now, c.created)),
                ("col.ports", c.ports_text()),
            ]
        }
        Kind::Images => {
            // A training-mode row's ID is one of the image's tags.
            let tagged = |i: &&podbag::client::ImageSummary| i.repo_tags.iter().any(|t| t == id);
            let Some(i) = app.lists.images.iter().find(|i| i.id == id || tagged(i)) else {
                return;
            };
            vec![
                ("col.id", i.id.clone()),
                ("detail.tags", super::images::reference_summary(i, "")),
                (
                    "detail.used",
                    app.lists
                        .containers
                        .iter()
                        .filter(|c| c.image == i.id || i.repo_tags.contains(&c.image))
                        .map(|c| c.name())
                        .collect::<Vec<_>>()
                        .join(", "),
                ),
                (
                    "col.size",
                    super::images::compression(&app.appearance, i)
                        .unwrap_or_else(|| super::app::size(i.size)),
                ),
                ("col.created", super::app::ago(app.now, i.created)),
            ]
        }
        Kind::Volumes => {
            let Some(v) = app.lists.volumes.iter().find(|v| v.name == id) else {
                return;
            };
            vec![
                ("col.name", v.name.clone()),
                ("col.driver", v.driver.clone()),
                ("detail.path", v.mountpoint.clone()),
                ("col.created", v.created_at.clone()),
            ]
        }
        Kind::Networks => {
            let Some(n) = app.lists.networks.iter().find(|n| n.id == id) else {
                return;
            };
            vec![
                ("col.id", n.id.clone()),
                ("col.driver", n.driver.clone()),
                ("col.subnet", n.subnet().to_string()),
                (
                    "detail.gateway",
                    n.ipam
                        .config
                        .first()
                        .map(|c| c.gateway.clone())
                        .unwrap_or_default(),
                ),
                ("detail.scope", n.scope.clone()),
            ]
        }
    };
    draw_fields(f, app, name, lines, area, stacked);
}

/// The VM's state in the user's language: `standby` is the sleep mode.
fn vm_state_text(state: &str, look: &super::preferences::Appearance) -> String {
    look.text(&format!(
        "vm.state.{}",
        if state == "not set up" {
            "notSetUp"
        } else {
            state
        }
    ))
}

fn vm_summary(info: &serde_json::Value, look: &super::preferences::Appearance) -> String {
    let mut fields = Vec::new();
    if let Some(state) = info["state"].as_str() {
        fields.push(format!("VM · {}", vm_state_text(state, look)));
    }
    if let Some(n) = info["containers"].as_u64() {
        fields.push(format!("{} {n}", look.text("vm.containers")));
    }
    if let Some(p) = info["cpuPercent"].as_f64() {
        fields.push(format!("CPU {p:.1}%"));
    }
    if let (Some(used), Some(total)) = (
        info["memoryUsedMiB"].as_u64(),
        info["memoryTotalMiB"].as_u64(),
    ) {
        fields.push(format!("{} {used}/{total} MiB", look.text("vm.memory")));
    }
    fields.join("  ·  ")
}

fn draw_text(f: &mut Frame, app: &mut App, area: Rect) {
    let Mode::Text {
        title,
        lines,
        scroll,
        logs,
        follow,
    } = &app.mode
    else {
        return;
    };
    let theme = app.appearance.palette();
    let block = theme.panel().title(format!(" {title} "));
    let inner = block.inner(area);
    let page = usize::from(inner.height).max(1);
    if *logs && app.log_wrap && !lines.is_empty() {
        let width = inner.width.max(1);
        let height = |s: &str| {
            Paragraph::new(s)
                .wrap(Wrap { trim: false })
                .line_count(width)
                .max(1)
        };
        app.visual_lines = lines.iter().map(|s| height(s)).sum();
        let last = app.visual_lines.saturating_sub(page);
        let mut offset = if *follow { last } else { (*scroll).min(last) };
        let mut visible = Vec::new();
        let mut used = 0;
        for line in lines {
            let n = height(line);
            if visible.is_empty() && offset >= n {
                offset -= n;
                continue;
            }
            used += if visible.is_empty() { n - offset } else { n };
            visible.push(Line::from(line.as_str()));
            if used >= page {
                break;
            }
        }
        f.render_widget(
            Paragraph::new(visible)
                .wrap(Wrap { trim: false })
                .scroll((offset.min(u16::MAX as usize) as u16, 0))
                .block(block),
            area,
        );
        app.page = page;
        return;
    }
    let last = lines.len().saturating_sub(page);
    let start = if *follow { last } else { (*scroll).min(last) };
    let shown: Vec<Line> = if lines.is_empty() && *logs {
        vec![Line::styled(
            app.appearance.text("detail.noLogs"),
            Style::new().fg(theme.muted),
        )]
    } else {
        lines
            .iter()
            .skip(start)
            .take(page)
            .map(|l| Line::from(l.clone()))
            .collect()
    };
    f.render_widget(Paragraph::new(shown).block(block), area);
    app.page = page;
}

fn draw_message(f: &mut Frame, app: &App, area: Rect) {
    let theme = app.appearance.palette();
    let line = if let Mode::Search = app.mode {
        Line::from(vec![
            Span::styled("/", Style::new().fg(theme.accent)),
            Span::raw(app.search.clone()),
            Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED)),
        ])
    } else if let Some(busy) = &app.busy {
        Line::styled(format!("… {busy}"), Style::new().fg(theme.warn))
    } else if let Some((text, error)) = &app.message {
        let color = if *error { theme.bad } else { theme.good };
        Line::styled(text.clone(), Style::new().fg(color))
    } else if !app.vm_asleep()
        && !app.engine_sleeping
        && let Some(text) = &app.list_error
    {
        Line::styled(text.clone(), Style::new().fg(theme.bad))
    } else if !app.search.is_empty() {
        Line::from(vec![
            Span::styled("Search: ", Style::new().fg(theme.muted)),
            Span::raw(app.search.clone()),
        ])
    } else if let Some(v) = &app.update {
        Line::styled(
            format!(
                "{} · a",
                app.appearance
                    .text("update.available")
                    .replace("{version}", v)
            ),
            Style::new().fg(theme.warn),
        )
    } else {
        Line::styled(app.endpoint.clone(), Style::new().fg(theme.muted))
    };
    f.render_widget(Paragraph::new(line), area);
}

/// The hints that fit WIDTH columns. `? help` and `q quit` stay at the end: the middle
/// hints go first, from the end of the middle, then the first hint.
fn fit_hints(mut hints: Vec<(&'static str, String)>, width: usize) -> Vec<(&'static str, String)> {
    let wide = |hints: &[(&str, String)]| {
        let words: usize = hints
            .iter()
            .map(|(k, what)| Span::raw(*k).width() + 1 + Span::raw(what.as_str()).width())
            .sum();
        words + hints.len().saturating_sub(1)
    };
    let tail = hints
        .iter()
        .rev()
        .take_while(|(k, _)| matches!(*k, "?" | "q"))
        .count();
    // The last hint before the tail: the end of the middle, and at last the first hint.
    while wide(&hints) > width && hints.len() > tail {
        hints.remove(hints.len() - tail - 1);
    }
    hints
}

fn draw_keys(f: &mut Frame, app: &mut App, area: Rect) {
    let theme = app.appearance.palette();
    let wide = f.area().width >= 96;
    if wide {
        f.buffer_mut().set_style(area, theme.bar);
    }
    let area = area.inner(Margin::new(u16::from(wide), 0));
    let mut spans = Vec::new();
    let hints = fit_hints(
        app.key_help()
            .into_iter()
            .map(|(k, what)| (k, app.appearance.hint(what)))
            .collect(),
        usize::from(area.width),
    );
    for (n, (k, what)) in hints.iter().enumerate() {
        if n > 0 {
            spans.push(Span::raw(" "));
        }
        spans.push(Span::styled(
            *k,
            if wide {
                Style::new()
                    .fg(Color::Rgb(219, 194, 255))
                    .add_modifier(Modifier::BOLD)
            } else {
                theme.title()
            },
        ));
        spans.push(Span::raw(format!(" {what}")));
    }
    let places = place(area, &spans);
    // Each hint is a gap (but the first), its key and its words.
    let mut at = 0;
    for (n, (k, _)) in hints.iter().enumerate() {
        if n > 0 {
            at += 1;
        }
        let (key, words) = (places[at], places[at + 1]);
        at += 2;
        if let Some(event) = hint_key(k) {
            app.areas
                .keys
                .push((key.union(words).intersection(area), event));
        }
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// The pull form: where from, the login there, the host and name, search results.
fn draw_pull(f: &mut Frame, app: &App, form: &PullForm) {
    let theme = app.appearance.palette();
    let dim = Style::new().fg(theme.muted);
    let cursor = Span::styled(" ", Style::new().add_modifier(Modifier::REVERSED));
    let local = |english: &str, key: &str| {
        if app.appearance.lang() == "en" {
            english.to_owned()
        } else {
            app.appearance.text(key)
        }
    };
    let label = |t: &str| Span::styled(format!("{t:<7}"), dim);
    let field = |name: &str, text: &str, typing: bool| {
        let mut spans = vec![label(name), Span::raw(text.to_string())];
        if typing {
            spans.push(cursor.clone());
        }
        Line::from(spans)
    };
    let place = form.place();
    let login = match app.logins.get(&place) {
        None => Span::styled(local("Checking the login…", "engine.checking"), dim),
        Some(None) => Span::styled(local("Not logged in", "terminal.noAccount"), dim),
        Some(Some(user)) => Span::styled(
            local("Logged in as {user}", "terminal.account").replace("{user}", user),
            Style::new().fg(theme.good),
        ),
    };
    let mut lines = vec![
        Line::from(vec![
            label(&local("From", "pull.location")),
            Span::styled(
                place.label(),
                Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
            ),
            Span::styled("  (Tab / F2)", dim),
        ]),
        Line::from(vec![label(&local("Login", "pull.user")), login]),
    ];
    if place.needs_host() {
        lines.push(field(
            &local("Host", "settings.socket"),
            &form.host,
            form.on_host,
        ));
    }
    lines.push(field(
        &local("Image", "col.image"),
        &form.name,
        !form.on_host,
    ));
    if let Some(hint) = place.login_hint() {
        lines.push(Line::from(""));
        lines.push(Line::styled(app.appearance.text("pull.login"), dim));
        // `aws ecr … | docker login …` on two lines.
        for part in hint.split(" | ") {
            lines.push(Line::styled(format!("  {part}"), dim));
        }
    }
    if let Some(e) = &form.error {
        lines.push(Line::from(""));
        lines.push(Line::styled(e.clone(), Style::new().fg(theme.bad)));
    } else if !form.found.is_empty() {
        lines.push(Line::from(""));
        for (i, r) in form.found.iter().enumerate() {
            let chosen = form.chosen == Some(i);
            let style = if chosen { theme.selected } else { Style::new() };
            let about: String = r.about.chars().take(50).collect();
            lines.push(Line::from(vec![
                Span::styled(format!("{:<28}", r.name), style),
                Span::styled(format!(" {about}"), dim),
            ]));
        }
    } else if app.can_search && place == podbag::client::Location::DockerHub {
        lines.push(Line::from(""));
        lines.push(Line::styled(
            local("Type a name to search Docker Hub.", "pull.hint"),
            dim,
        ));
    }
    popup(f, theme, &app.appearance.text("action.pull"), lines);
}

/// A question, with Yes and No to click.
fn draw_confirm(f: &mut Frame, app: &mut App, question: String) {
    let theme = app.appearance.palette();
    let button = theme.selected;
    let buttons = vec![
        Span::raw("  "),
        Span::styled(format!(" {} ", app.appearance.text("terminal.yes")), button),
        Span::raw("   "),
        Span::styled(
            format!(" {} ", app.appearance.text("terminal.no")),
            Style::new().add_modifier(Modifier::REVERSED),
        ),
    ];
    let rect = popup(
        f,
        theme,
        &app.appearance.text("confirm.title"),
        vec![
            Line::from(question),
            Line::from(""),
            Line::from(buttons.clone()),
        ],
    );
    // Inside the border, on the third line.
    let line = Rect::new(rect.x + 1, rect.y + 3, rect.width.saturating_sub(2), 1);
    if line.y < rect.y + rect.height.saturating_sub(1) {
        let places = place(line, &buttons);
        app.areas.yes = Some(places[1]);
        app.areas.no = Some(places[3]);
    }
}

fn draw_help(f: &mut Frame, app: &App) {
    let theme = app.appearance.palette();
    let key = |k: &str, what: &str| {
        Line::from(vec![
            Span::styled(
                format!(" {k:<13}"),
                Style::new().fg(theme.accent).add_modifier(Modifier::BOLD),
            ),
            Span::raw(what.to_string()),
        ])
    };
    let name = |key: &str| app.appearance.text(key);
    let mut lines = vec![
        key(
            "1–4, Tab",
            &Kind::ALL
                .map(|k| name(&format!("nav.{}", k.segment())))
                .join(" / "),
        ),
        key(
            "Alt+← / →",
            &format!("{} / {}", name("action.back"), name("action.forward")),
        ),
        key("/  Esc", &name("search.placeholder")),
        key("⏎ i", &name("action.inspect")),
        key("a / F2", &name("col.actions")),
        key("F5", &name("action.refresh")),
        key(
            "F6–F9",
            &super::dashboard::Page::available()
                .take(4)
                .map(|(_, p)| name(p.label()))
                .collect::<Vec<_>>()
                .join(" / "),
        ),
        key(
            "b  [ ]",
            &format!("{} / {}", name("sidebar.show"), name("sidebar.resize")),
        ),
        key(
            "E",
            &format!("{} · podbag / Docker", name("settings.engine")),
        ),
        key(
            "s x r",
            &["action.start", "action.stop", "action.restart"]
                .map(name)
                .join(" / "),
        ),
        key(
            "l / w",
            &format!("{} / {}", name("action.logs"), name("action.wrap")),
        ),
        key("N", &name("notifications.history")),
        key(
            "p  d  c",
            &["action.pull", "action.remove", "action.prune"]
                .map(name)
                .join(" / "),
        ),
        key("v", &name("volume.create")),
    ];
    let extra_pages = super::dashboard::Page::available()
        .skip(4)
        .map(|(_, page)| name(page.label()))
        .collect::<Vec<_>>();
    if !extra_pages.is_empty() {
        lines.insert(7, key("F10–F12", &extra_pages.join(" / ")));
    }
    if app.shell {
        lines.push(key(
            "e / t",
            &format!("{} / {}", name("action.shell"), name("terminal.newWindow")),
        ));
    }
    if app.features.pause {
        lines.push(key(
            "p",
            &["action.pause", "action.resume"].map(name).join(" / "),
        ));
    }
    if app.features.rename {
        lines.push(key("n", &name("action.rename")));
    }
    if app.docker.is_some() {
        lines.push(key("D", &name("docker.command")));
    }
    lines.push(key("m", &name("terminal.mouse")));
    lines.push(key("q", &name("tray.quit")));
    popup(f, theme, &name("terminal.keys"), lines);
}

/// A box in the middle of the screen; where it is.
fn popup(f: &mut Frame, theme: Theme, title: &str, lines: Vec<Line>) -> Rect {
    let area = f.area();
    let width = lines
        .iter()
        .map(Line::width)
        .max()
        .unwrap_or(0)
        .max(title.chars().count() + 4)
        .max(30) as u16
        + 4;
    let width = width.min(area.width.saturating_sub(2));
    let height = (lines.len() as u16 + 2).min(area.height.saturating_sub(2));
    let rect = Rect {
        x: area.x + (area.width.saturating_sub(width)) / 2,
        y: area.y + (area.height.saturating_sub(height)) / 2,
        width,
        height,
    };
    let block = theme.panel().title(format!(" {title} "));
    f.render_widget(Clear, rect);
    f.render_widget(Paragraph::new(lines).block(block), rect);
    rect
}

/// A drawn screen as text, one line per row.
pub fn buffer_text(buf: &Buffer) -> String {
    let a = buf.area;
    (a.y..a.y + a.height)
        .map(|y| {
            (a.x..a.x + a.width)
                .map(|x| buf[(x, y)].symbol())
                .collect::<String>()
                .trim_end()
                .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(all(test, unix))]
mod tests {
    use super::super::app::tests::{code, key, sample};
    use super::super::app::{Effect, Msg};
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use ratatui::crossterm::event::KeyCode;

    fn screen(app: &mut App, w: u16, h: u16) -> String {
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| draw(f, app)).unwrap();
        buffer_text(t.backend().buffer())
    }

    #[test]
    fn hints_that_do_not_fit_go_from_the_middle() {
        let hints = |v: &[(&'static str, &str)]| -> Vec<(&'static str, String)> {
            v.iter().map(|(k, w)| (*k, w.to_string())).collect()
        };
        let (a, t, s, x) = (
            ("a", "actions"),
            (":", "training"),
            ("s", "start"),
            ("x", "stop"),
        );
        let (help, quit) = (("?", "help"), ("q", "quit"));
        let all = hints(&[a, t, s, x, help, quit]);
        // 49 columns in all.
        assert_eq!(fit_hints(all.clone(), 49), all);
        assert_eq!(fit_hints(all.clone(), 48), hints(&[a, t, s, help, quit]));
        assert_eq!(fit_hints(all.clone(), 41), hints(&[a, t, help, quit]));
        assert_eq!(fit_hints(all.clone(), 33), hints(&[a, help, quit]));
        // Help and quit always stay.
        assert_eq!(fit_hints(all.clone(), 22), hints(&[help, quit]));
        assert_eq!(fit_hints(all.clone(), 5), hints(&[help, quit]));
        // Wide letters count twice.
        let wide = hints(&[("a", "작업"), help, quit]);
        assert_eq!(fit_hints(wide.clone(), 20), wide);
        assert_eq!(fit_hints(wide.clone(), 19), hints(&[help, quit]));
        // Without help and quit (search): the end of the line goes first.
        let search = hints(&[("Enter", "done"), ("Esc", "clear"), ("↑↓", "move")]);
        assert_eq!(fit_hints(search.clone(), 28), search);
        assert_eq!(
            fit_hints(search.clone(), 27),
            hints(&[("Enter", "done"), ("Esc", "clear")])
        );
    }

    #[test]
    fn containers_at_80_by_24() {
        let mut app = sample();
        let s = screen(&mut app, 80, 24);
        for want in [
            "podbag",
            "1 Containers 2",
            "2 Images 1",
            "4 Networks 2",
            "NAME",
            "web",
            "nginx:alpine",
            "Up 2 minutes",
            "8080->80/tcp",
            "Exited (0) 1 hour ago",
            "a1b2c3d4e5f6",
            "polling",
        ] {
            assert!(s.contains(want), "{want:?} missing in\n{s}");
        }
        // The whole key line fits.
        let keys = s.lines().last().unwrap();
        assert!(
            keys.contains("s start") && keys.ends_with("q quit"),
            "{keys}"
        );
        assert_eq!(s.lines().count(), 24);
    }

    #[test]
    fn every_tab_draws() {
        let mut app = sample();
        app.on_key(key('2'));
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("alpine:latest") && s.contains("8MB"), "{s}");
        assert!(s.contains("p pull"), "{s}");
        app.on_key(key('3'));
        assert!(screen(&mut app, 80, 24).contains("pgdata"));
        app.on_key(key('4'));
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("bridge") && s.contains("app"), "{s}");
    }

    #[test]
    fn empty_lists_say_what_to_do() {
        let mut app = sample();
        app.lists.containers.clear();
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("No containers yet"), "{s}");
        assert!(s.contains("podbag run -d"), "{s}");
        // With Docker, the docker command.
        app.engine = "Docker".into();
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("  docker run -d"), "{s}");
        app.engine = "podbag".into();
        app.search = "zzz".into();
        app.lists = sample().lists;
        assert!(screen(&mut app, 80, 24).contains("Nothing matches"));
    }

    #[test]
    fn questions_help_and_prompts() {
        let mut app = sample();
        app.on_key(key('d'));
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("Stop and remove container web?"), "{s}");
        assert!(s.contains("y yes"), "{s}");
        app.on_key(code(KeyCode::Esc));
        app.on_key(key('?'));
        let s = screen(&mut app, 80, 24);
        assert!(
            s.contains("Keys") && s.contains("Start / Stop / Restart"),
            "{s}"
        );
        assert!(!s.contains("Pause / Resume"), "{s}");
        app.on_key(key('x'));
        app.on_key(key('2'));
        app.on_key(key('p'));
        assert!(screen(&mut app, 80, 24).contains("Pull image"));
    }

    #[test]
    fn logs_and_inspect_take_the_body() {
        let mut app = sample();
        let generation = app.open_logs("web");
        assert!(screen(&mut app, 80, 24).contains("No output yet"));
        for n in 0..100 {
            app.on_msg(Msg::LogLine(generation, format!("request {n}")));
        }
        let s = screen(&mut app, 80, 24);
        assert!(s.contains("Logs: web") && s.contains("request 99"), "{s}");
        assert!(!s.contains("request 50"), "{s}");
        assert_eq!(app.on_key(code(KeyCode::Esc)), Effect::CloseLogs);
        app.on_msg(Msg::Inspector(
            app.detail_serial,
            "Inspect: web".into(),
            vec!["{".into(), "  \"Id\": \"a1b2\"".into(), "}".into()],
        ));
        let s = screen(&mut app, 80, 24);
        assert!(
            s.contains("Inspect: web") && s.contains("\"Id\": \"a1b2\""),
            "{s}"
        );
    }

    #[test]
    fn wrapped_logs_follow_the_last_visual_row_and_fit_after_a_resize() {
        let mut app = sample();
        let token = app.open_logs("web");
        app.on_msg(Msg::LogLine(token, format!("{}END", "한글 ".repeat(140))));
        app.on_key(code(KeyCode::Char('w')));
        let text = screen(&mut app, 44, 12);
        assert!(text.contains("END"), "{text}");
        app.on_key(code(KeyCode::Home));
        let text = screen(&mut app, 60, 12);
        assert!(text.contains("한") && text.contains("글"), "{text}");
        assert!(!text.contains("END"));
        app.on_key(code(KeyCode::End));
        assert!(screen(&mut app, 60, 12).contains("END"));
        app.on_key(code(KeyCode::Char('f')));
        assert!(matches!(app.mode, Mode::Text { follow: false, .. }));
    }

    #[test]
    fn vm_card_omits_missing_telemetry_and_localizes_memory() {
        let look = super::super::preferences::Appearance {
            language: "ko".into(),
            ..Default::default()
        };
        let info = serde_json::json!({"state":"running","containers":2,"cpuPercent":12.5,"memoryUsedMiB":42,"memoryTotalMiB":128});
        let card = vm_summary(&info, &look);
        assert!(
            card.contains("12.5%")
                && card.contains("42/128 MiB")
                && card.contains(&look.text("vm.containers"))
        );
        assert!(!vm_summary(&serde_json::json!({"state":"stopped"}), &look).contains('%'));
    }

    #[test]
    fn a_vm_that_powered_off_when_idle_is_in_sleep_mode() {
        let mut app = sample();
        app.appearance.language = "en".into();
        app.vm = Some("standby");
        app.vm_info = None;
        let s = screen(&mut app, 100, 24);
        assert!(s.contains("VM Sleep mode"), "{s}");
        assert!(!s.contains("standby"), "{s}");
        app.vm = Some("stopped");
        let s = screen(&mut app, 100, 24);
        assert!(s.contains("VM Stopped") && !s.contains("Sleep mode"), "{s}");
        let ko = super::super::preferences::Appearance {
            language: "ko".into(),
            ..Default::default()
        };
        assert_eq!(vm_state_text("standby", &ko), "수면 모드");
        let card = vm_summary(&serde_json::json!({"state":"standby"}), &ko);
        assert_eq!(card, "VM · 수면 모드");
    }

    #[test]
    fn passive_list_errors_disappear_during_sleep_and_reconnection() {
        use super::super::app::{Lists, Msg};

        let mut app = sample();
        app.vm = Some("running");
        app.on_msg(Msg::ObservedLists(Err("connection closed".into())));
        assert!(screen(&mut app, 100, 24).contains("connection closed"));
        app.vm = Some("standby");
        assert!(!screen(&mut app, 100, 24).contains("connection closed"));
        app.vm = Some("running");
        app.on_msg(Msg::ObservedLists(Ok(Lists::default())));
        assert!(!screen(&mut app, 100, 24).contains("connection closed"));
        app.vm = Some("standby");
        app.on_msg(Msg::Lists(Err("cannot start VM".into())));
        assert!(screen(&mut app, 100, 24).contains("cannot start VM"));
    }

    #[test]
    fn small_terminals_still_draw() {
        let mut app = sample();
        let s = screen(&mut app, 40, 10);
        assert!(s.contains("web"), "{s}");
    }
}
