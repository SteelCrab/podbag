//! Terminal lists, editable fields and progress screens for dashboard actions.
use super::preferences::Appearance;
use podbag::client::ApiError;
use ratatui::crossterm::event::{
    self, Event, KeyCode, KeyEventKind, KeyModifiers, MouseButton, MouseEventKind,
};
use ratatui::{
    DefaultTerminal,
    layout::{Constraint, Flex, Layout, Margin, Position, Rect},
    widgets::{List, ListState, Paragraph, Wrap},
};
use std::{
    collections::BTreeSet,
    io::{self, Write},
    sync::mpsc,
    time::{Duration, Instant},
};

pub enum Error {
    Back,
    Navigate(isize),
    Failed(String),
    Io(io::Error),
}
pub type Result<T> = std::result::Result<T, Error>;
impl From<String> for Error {
    fn from(s: String) -> Self {
        Self::Failed(s)
    }
}
impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}
impl From<ApiError> for Error {
    fn from(e: ApiError) -> Self {
        Self::Failed(e.message)
    }
}

pub struct Screen<'a> {
    pub terminal: &'a mut DefaultTerminal,
    pub look: &'a mut Appearance,
    pub history: &'a mut super::session::History,
    pub notices: &'a mut super::session::Notices,
    pub cluster: &'a mut super::local_kubernetes::Job,
}

/// Keep forms readable on a large screen and use all available room on a small one.
pub(super) fn dialog_area(f: &mut ratatui::Frame, theme: super::theme::Theme) -> Rect {
    let area = f.area();
    f.buffer_mut().set_style(area, theme.canvas);
    let [header, body] = Layout::vertical([
        Constraint::Length(u16::from(area.height >= 14)),
        Constraint::Fill(1),
    ])
    .areas(area);
    f.render_widget(Paragraph::new(" podbag ").style(theme.bar), header);
    let body = body.inner(Margin::new(
        u16::from(area.width >= 80),
        u16::from(area.height >= 20),
    ));
    let [panel] = Layout::horizontal([Constraint::Length(body.width.min(108))])
        .flex(Flex::Center)
        .areas(body);
    panel
}

fn input_event() -> Result<Event> {
    loop {
        let e = event::read()?;
        if let Event::Key(k) = &e {
            if k.kind == KeyEventKind::Release {
                continue;
            }
            if k.modifiers.contains(KeyModifiers::ALT)
                && matches!(k.code, KeyCode::Left | KeyCode::Right)
            {
                return Err(Error::Navigate(if k.code == KeyCode::Left {
                    -1
                } else {
                    1
                }));
            }
            if k.code == KeyCode::Esc
                || (k.code == KeyCode::Char('c') && k.modifiers.contains(KeyModifiers::CONTROL))
            {
                return Err(Error::Back);
            }
        }
        return Ok(e);
    }
}

impl Screen<'_> {
    pub(super) fn next_event(&self) -> Result<Event> {
        loop {
            match input_event() {
                Err(Error::Navigate(step)) if !self.history.can_step(step) => continue,
                other => return other,
            }
        }
    }
    pub fn visit_training(&mut self, id: &str) {
        self.history
            .visit(super::session::Route::Training(id.into()));
    }
    pub fn t(&self, key: &str) -> String {
        self.look.text(key)
    }
    pub fn field(&mut self, key: &str, initial: &str) -> Result<String> {
        self.input(&self.t(key), initial, false, false)
    }
    pub fn yes_no(&mut self, key: &str, current: bool) -> Result<bool> {
        let keys = if current {
            ["terminal.yes", "terminal.no"]
        } else {
            ["terminal.no", "terminal.yes"]
        };
        Ok(keys[self.menu(key, &keys)?] == "terminal.yes")
    }
    pub fn json(&mut self, key: &str, value: &impl serde::Serialize) -> Result<()> {
        let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
        self.message(&self.t(key), &text)
    }
    pub fn menu(&mut self, title: &str, keys: &[&str]) -> Result<usize> {
        let rows = keys.iter().map(|k| self.t(k)).collect::<Vec<_>>();
        self.pick(&self.t(title), &rows)
    }
    pub fn pick(&mut self, title: &str, rows: &[String]) -> Result<usize> {
        Ok(self.select(title, rows, false)?[0])
    }
    pub fn select(&mut self, title: &str, rows: &[String], multi: bool) -> Result<Vec<usize>> {
        self.select_rows(
            || title.to_owned(),
            multi,
            false,
            |q| {
                Ok(rows
                    .iter()
                    .enumerate()
                    .filter(|(_, row)| {
                        let text = row.to_lowercase();
                        q.split_whitespace().all(|word| text.contains(word))
                    })
                    .map(|(i, row)| (i, row.clone()))
                    .collect())
            },
        )
    }

    /// A searchable picker whose rows may change while it is open.
    pub fn pick_live(
        &mut self,
        title: &str,
        rows: impl FnMut(&str) -> Result<Vec<(usize, String)>>,
    ) -> Result<usize> {
        Ok(self.select_rows(|| title.to_owned(), false, true, rows)?[0])
    }

    /// A searchable picker whose title and rows may change while it is open.
    pub fn pick_live_title(
        &mut self,
        title: impl FnMut() -> String,
        rows: impl FnMut(&str) -> Result<Vec<(usize, String)>>,
    ) -> Result<usize> {
        Ok(self.select_rows(title, false, true, rows)?[0])
    }

    fn select_rows(
        &mut self,
        mut title: impl FnMut() -> String,
        multi: bool,
        live: bool,
        mut rows: impl FnMut(&str) -> Result<Vec<(usize, String)>>,
    ) -> Result<Vec<usize>> {
        let mut cursor = 0usize;
        let mut query = String::new();
        let mut chosen = BTreeSet::new();
        let mut state = ListState::default();
        let mut last_click = None;
        let mut list_area = Rect::default();
        let mut accept = Rect::default();
        let mut back = Rect::default();
        let theme = self.look.palette();
        loop {
            let current_title = title();
            let visible = rows(&query.to_lowercase())?;
            cursor = cursor.min(visible.len().saturating_sub(1));
            state.select((!visible.is_empty()).then_some(cursor));
            let hints = if multi {
                "↑↓  Space ✓   "
            } else {
                "↑↓   "
            };
            let items: Vec<_> = visible
                .iter()
                .map(|(i, s)| {
                    if !multi {
                        s.to_string()
                    } else {
                        format!("{} {s}", if chosen.contains(i) { "[×]" } else { "[ ]" })
                    }
                })
                .collect();
            self.terminal.draw(|f| {
                let panel = dialog_area(f, theme);
                let [body, foot] =
                    Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(panel);
                let heading = Paragraph::new(current_title.as_str())
                    .wrap(Wrap { trim: false })
                    .style(theme.title());
                let height = heading
                    .line_count(body.width.saturating_sub(4).max(1))
                    .min(u16::MAX as usize) as u16;
                let (block, body) = if height > 1 {
                    let [top, list] = Layout::vertical([
                        Constraint::Length(height.min(body.height / 2).max(1)),
                        Constraint::Fill(1),
                    ])
                    .areas(body);
                    f.render_widget(heading, top);
                    (theme.panel(), list)
                } else {
                    (theme.dialog(&current_title), body)
                };
                list_area = block.inner(body);
                if items.is_empty() {
                    f.render_widget(
                        Paragraph::new(self.look.text("empty.search").replace("{q}", &query))
                            .block(block),
                        body,
                    )
                } else {
                    f.render_stateful_widget(
                        List::new(items)
                            .block(block)
                            .highlight_symbol("› ")
                            .highlight_style(theme.selected),
                        body,
                        &mut state,
                    )
                }
                let controls = ["Enter ↵", "Esc ←"];
                let hints = format!(" {hints}");
                let width = |text: &str| ratatui::text::Span::raw(text).width() as u16;
                accept = Rect::new(foot.x + width(&hints), foot.y, width(controls[0]), 1)
                    .intersection(foot);
                back =
                    Rect::new(accept.right() + 3, foot.y, width(controls[1]), 1).intersection(foot);
                f.render_widget(
                    Paragraph::new(format!(
                        "{hints}{}   {}   / {query}",
                        controls[0], controls[1]
                    ))
                    .style(theme.bar),
                    foot,
                );
            })?;
            if live && !event::poll(Duration::from_millis(800))? {
                continue;
            }
            let code = match self.next_event()? {
                Event::Key(key) => {
                    last_click = None;
                    key.code
                }
                Event::Paste(s) => {
                    query.push_str(&s);
                    cursor = 0;
                    last_click = None;
                    continue;
                }
                Event::Mouse(mouse) => {
                    let pos = Position::new(mouse.column, mouse.row);
                    match mouse.kind {
                        MouseEventKind::Down(MouseButton::Left) if accept.contains(pos) => {
                            KeyCode::Enter
                        }
                        MouseEventKind::Down(MouseButton::Left) if back.contains(pos) => {
                            return Err(Error::Back);
                        }
                        MouseEventKind::ScrollDown | MouseEventKind::ScrollUp
                            if list_area.contains(pos) =>
                        {
                            last_click = None;
                            if mouse.kind == MouseEventKind::ScrollDown {
                                KeyCode::Down
                            } else {
                                KeyCode::Up
                            }
                        }
                        MouseEventKind::Down(MouseButton::Left) if list_area.contains(pos) => {
                            let row = state.offset() + usize::from(pos.y - list_area.y);
                            let Some((id, _)) = visible.get(row) else {
                                continue;
                            };
                            cursor = row;
                            if multi {
                                KeyCode::Char(' ')
                            } else {
                                let now = Instant::now();
                                let twice = last_click.is_some_and(|(prev, time)| {
                                    prev == *id
                                        && now.duration_since(time) <= super::mouse::DOUBLE_CLICK
                                });
                                last_click = Some((*id, now));
                                if twice { KeyCode::Enter } else { continue }
                            }
                        }
                        _ => continue,
                    }
                }
                _ => continue,
            };
            match code {
                KeyCode::Up => cursor = cursor.saturating_sub(1),
                KeyCode::Down => cursor = cursor.saturating_add(1),
                KeyCode::PageUp => cursor = cursor.saturating_sub(10),
                KeyCode::PageDown => cursor = cursor.saturating_add(10),
                KeyCode::Home => cursor = 0,
                KeyCode::End => cursor = usize::MAX,
                KeyCode::Backspace => {
                    query.pop();
                    cursor = 0
                }
                KeyCode::Char(' ') if multi => {
                    if let Some((i, _)) = visible.get(cursor)
                        && !chosen.remove(i)
                    {
                        chosen.insert(*i);
                    }
                }
                KeyCode::Enter if multi && !chosen.is_empty() => {
                    return Ok(chosen.into_iter().collect());
                }
                KeyCode::Enter => {
                    if let Some((i, _)) = visible.get(cursor) {
                        return Ok(vec![*i]);
                    }
                }
                KeyCode::Char(c) => {
                    query.push(c);
                    cursor = 0
                }
                _ => {}
            }
        }
    }
    pub fn confirm(&mut self, title: &str, action: &str) -> Result<()> {
        let choices = [self.t("action.cancel"), self.t(action)];
        if self.pick(title, &choices)? == 1 {
            Ok(())
        } else {
            Err(Error::Back)
        }
    }
    pub fn input(
        &mut self,
        title: &str,
        initial: &str,
        secret: bool,
        multiline: bool,
    ) -> Result<String> {
        let mut value: Vec<char> = initial.chars().collect();
        let mut cursor = value.len();
        let theme = self.look.palette();
        loop {
            let mut display: String = value
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let ch = if secret { '•' } else { *c };
                    if i == cursor {
                        format!("▏{ch}")
                    } else {
                        ch.to_string()
                    }
                })
                .collect();
            if cursor == value.len() {
                display.push('▏')
            }
            let hint = if multiline {
                "Ctrl+S ↵   Esc ←"
            } else {
                "Enter ↵   Esc ←"
            };
            self.terminal.draw(|f| {
                let panel = dialog_area(f, theme);
                let [body, foot] =
                    Layout::vertical([Constraint::Fill(1), Constraint::Length(1)]).areas(panel);
                let block = theme.dialog(title);
                let inner = block.inner(body);
                let before: String = value[..cursor].iter().collect();
                let height = Paragraph::new(before)
                    .wrap(Wrap { trim: false })
                    .line_count(inner.width.max(1));
                f.render_widget(
                    Paragraph::new(display)
                        .block(block)
                        .wrap(Wrap { trim: false })
                        .scroll((
                            height
                                .saturating_sub(inner.height as usize)
                                .min(u16::MAX as usize) as u16,
                            0,
                        )),
                    body,
                );
                f.render_widget(Paragraph::new(format!(" {hint}")).style(theme.bar), foot);
            })?;
            match self.next_event()? {
                Event::Key(k) => match k.code {
                    KeyCode::Enter if !multiline => return Ok(value.iter().collect()),
                    KeyCode::Char('s')
                        if multiline && k.modifiers.contains(KeyModifiers::CONTROL) =>
                    {
                        return Ok(value.iter().collect());
                    }
                    KeyCode::Enter => {
                        value.insert(cursor, '\n');
                        cursor += 1
                    }
                    KeyCode::Backspace if cursor > 0 => {
                        cursor -= 1;
                        value.remove(cursor);
                    }
                    KeyCode::Delete if cursor < value.len() => {
                        value.remove(cursor);
                    }
                    KeyCode::Left => cursor = cursor.saturating_sub(1),
                    KeyCode::Right => cursor = (cursor + 1).min(value.len()),
                    KeyCode::Home => cursor = 0,
                    KeyCode::End => cursor = value.len(),
                    KeyCode::Char('u') if k.modifiers.contains(KeyModifiers::CONTROL) => {
                        value.clear();
                        cursor = 0
                    }
                    KeyCode::Char(c)
                        if !k
                            .modifiers
                            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT) =>
                    {
                        value.insert(cursor, c);
                        cursor += 1
                    }
                    _ => {}
                },
                Event::Paste(s) => {
                    for c in s
                        .chars()
                        .filter(|c| !c.is_control() || (multiline && *c == '\n'))
                    {
                        value.insert(cursor, c);
                        cursor += 1
                    }
                }
                _ => {}
            }
        }
    }
    pub fn outcome(&mut self, title: &str, body: &str, error: bool) -> Result<()> {
        self.notices
            .record(super::now(), &format!("{title} · {body}"), error);
        self.message(title, body)
    }
    pub fn message(&mut self, title: &str, body: &str) -> Result<()> {
        self.message_with_copy(title, body, body)
    }

    pub fn message_with_copy(&mut self, title: &str, body: &str, copy: &str) -> Result<()> {
        let mut scroll = 0u16;
        let hint = format!(" ↑↓   y {}   Enter ↵   Esc ← ", self.t("action.copy"));
        loop {
            self.terminal.draw(|f| {
                let theme = self.look.palette();
                let area = dialog_area(f, theme);
                let block = theme.dialog(title).title_bottom(hint.as_str());
                let rect = block.inner(area);
                let p = Paragraph::new(body).wrap(Wrap { trim: false });
                scroll = scroll.min(
                    p.line_count(rect.width.max(1))
                        .saturating_sub(rect.height as usize)
                        .min(u16::MAX as usize) as u16,
                );
                f.render_widget(p.block(block).scroll((scroll, 0)), area);
            })?;
            if let Event::Key(k) = self.next_event()? {
                match k.code {
                    KeyCode::Char('y') => {
                        let mut out = io::stdout().lock();
                        write!(
                            out,
                            "\x1b]52;c;{}\x07",
                            podbag::base64::encode(copy.as_bytes())
                        )?;
                        out.flush()?;
                    }
                    KeyCode::Enter | KeyCode::Char('q') => return Ok(()),
                    KeyCode::Down => scroll = scroll.saturating_add(1),
                    KeyCode::Up => scroll = scroll.saturating_sub(1),
                    KeyCode::PageDown => scroll = scroll.saturating_add(10),
                    KeyCode::PageUp => scroll = scroll.saturating_sub(10),
                    _ => {}
                }
            }
        }
    }
    pub fn work<T: Send>(
        &mut self,
        title: &str,
        task: impl FnOnce(&dyn Fn(&str)) -> std::result::Result<T, String> + Send,
    ) -> Result<T> {
        self.run_work(title, None, task)
    }

    pub fn work_until<T: Send>(
        &mut self,
        title: &str,
        cancel: Option<&dyn Fn()>,
        task: impl FnOnce(&dyn Fn(&str)) -> std::result::Result<T, String> + Send,
    ) -> Result<T> {
        let title = if cancel.is_some() {
            format!("{title}   Esc · {}", self.t("models.stop"))
        } else {
            title.to_owned()
        };
        self.run_work(&title, cancel, task)
    }

    fn run_work<T: Send>(
        &mut self,
        title: &str,
        cancel: Option<&dyn Fn()>,
        task: impl FnOnce(&dyn Fn(&str)) -> std::result::Result<T, String> + Send,
    ) -> Result<T> {
        std::thread::scope(|scope| {
            let (tx, rx) = mpsc::channel();
            let job = scope.spawn(move || {
                task(&|s| {
                    let _ = tx.send(s.to_owned());
                })
            });
            let mut phase = String::new();
            let mut cancelled = false;
            loop {
                self.terminal.draw(|f| {
                    let theme = self.look.palette();
                    let area = dialog_area(f, theme);
                    f.render_widget(
                        Paragraph::new(phase.as_str())
                            .wrap(Wrap { trim: false })
                            .block(theme.dialog(title)),
                        area,
                    )
                })?;
                if let Some(stop) = cancel
                    && !cancelled
                    && event::poll(Duration::ZERO)?
                    && let Event::Key(key) = event::read()?
                    && key.kind != KeyEventKind::Release
                    && (key.code == KeyCode::Esc
                        || (key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL)))
                {
                    stop();
                    cancelled = true;
                }
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(s) => phase = self.t(&s),
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                }
            }
            if cancelled {
                return Err(Error::Back);
            }
            job.join()
                .map_err(|_| Error::Failed("Dashboard operation failed".into()))?
                .map_err(Error::from)
        })
    }
}
