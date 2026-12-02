//! Drawing. Reads [`App`]; the only things it writes back are the scroll
//! position and page size, which depend on the terminal's size.

pub mod table;
pub mod theme;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::text::{Line, Span};

use crate::app::prompt::PromptKind;
use crate::app::{App, ServerVersion, View};

pub fn draw(frame: &mut Frame, app: &mut App) {
    let prompt_h = u16::from(app.prompt.is_some());
    let [header, prompt, body, crumbs, hints] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(prompt_h),
        Constraint::Min(0),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());
    draw_header(frame, header, app);
    if prompt_h > 0 {
        draw_prompt(frame, prompt, app);
    }
    let now = app.now;
    if let Some(View::Table(t)) = app.top_mut() {
        let page = table::draw(frame.buffer_mut(), body, t, now);
        app.page = page;
    }
    draw_crumbs(frame, crumbs, app);
    draw_hints(frame, hints, &hints_for(app));
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    const OWN: &str = concat!("v", env!("CARGO_PKG_VERSION"), " ");
    let [left, right] = Layout::horizontal([Constraint::Min(0), Constraint::Length(OWN.len() as u16)]).areas(area);
    frame.render_widget(header_line(app, left.width as usize), left);
    frame.render_widget(Line::styled(OWN, theme::label()).alignment(Alignment::Right), right);
}

/// The header's fields, dropping the least important ones (user, then
/// cluster) until the rest fit in `width`.
fn header_line(app: &App, width: usize) -> Line<'static> {
    let info = &app.info;
    let version = match &app.server_version {
        ServerVersion::Loading => Span::styled("…", theme::label()),
        ServerVersion::Known(v) => Span::styled(v.clone(), theme::value()),
        ServerVersion::Failed(_) => Span::styled("unreachable", theme::error()),
    };
    let ns = app.namespace.clone().unwrap_or_else(|| "all".into());
    // (label, value, priority: lower is dropped first)
    let fields = [
        ("ctx", Span::styled(info.context.clone(), theme::value()), 3),
        ("cluster", Span::styled(info.cluster.clone(), theme::value()), 1),
        ("user", Span::styled(info.user.clone(), theme::value()), 0),
        ("k8s", version, 2),
        ("ns", Span::styled(ns, theme::value()), 3),
    ];
    let build = |min_priority: u8| {
        let mut spans = vec![Span::styled(" k9s-rs ", theme::brand()), Span::raw(" ")];
        // Up front, so even a very narrow terminal shows it.
        if app.readonly {
            spans.push(Span::styled("READONLY", theme::warn()));
            spans.push(Span::raw("  "));
        }
        for (label, value, _) in fields.iter().filter(|f| f.2 >= min_priority) {
            spans.push(Span::styled(*label, theme::label()));
            spans.push(Span::raw(" "));
            spans.push(value.clone());
            spans.push(Span::styled(" │ ", theme::border()));
        }
        spans.pop();
        Line::from(spans)
    };
    (0..3).map(build).find(|line| line.width() <= width).unwrap_or_else(|| build(3))
}

fn draw_prompt(frame: &mut Frame, area: Rect, app: &App) {
    let Some(p) = &app.prompt else { return };
    let sigil = if p.kind == PromptKind::Filter { " /" } else { " :" };
    let mut spans = vec![
        Span::styled(sigil, theme::key()),
        Span::styled(p.input.clone(), theme::value()),
        Span::styled(p.ghost().to_owned(), theme::ghost()),
    ];
    let others: Vec<&str> =
        p.suggestions.iter().enumerate().filter(|(i, _)| *i != p.pick).map(|(_, s)| s.as_str()).take(8).collect();
    if !others.is_empty() {
        spans.push(Span::styled(format!("    {}", others.join("  ")), theme::label()));
    }
    frame.render_widget(Line::from(spans), area);
    let x = area.x + 2 + p.input.chars().count() as u16;
    frame.set_cursor_position(Position::new(x.min(area.right().saturating_sub(1)), area.y));
}

fn draw_crumbs(frame: &mut Frame, area: Rect, app: &App) {
    if let Some(f) = &app.flash {
        let style = if f.error { theme::error() } else { theme::warn() };
        frame.render_widget(Line::styled(format!(" {}", f.text), style), area);
        return;
    }
    let mut spans = vec![Span::raw(" ")];
    for (i, v) in app.views.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" › ", theme::border()));
        }
        let View::Table(t) = v;
        let style = if i + 1 == app.views.len() { theme::title() } else { theme::label() };
        spans.push(Span::styled(t.title(), style));
    }
    frame.render_widget(Line::from(spans), area);
}

fn hints_for(app: &App) -> Vec<(String, String)> {
    let h = |k: &str, w: &str| (k.to_owned(), w.to_owned());
    match app.prompt.as_ref().map(|p| p.kind) {
        Some(PromptKind::Command) => {
            return vec![h("enter", "run"), h("tab", "complete"), h("↑↓", "suggestions"), h("esc", "cancel")];
        }
        Some(PromptKind::Filter) => return vec![h("enter", "keep"), h("esc", "clear"), h("!x", "invert")],
        None => {}
    }
    let mut hints = vec![h(":", "command"), h("/", "filter")];
    let filtered = matches!(app.top(), Some(View::Table(t)) if t.model.filter().is_some());
    if filtered || app.views.len() > 1 {
        hints.push(h("esc", if filtered { "clear filter" } else { "back" }));
    }
    let namespaced = matches!(app.top(), Some(View::Table(t)) if t.kind.namespaced);
    if namespaced {
        hints.push(h("0", "all"));
        for (i, ns) in app.favorites.iter().enumerate() {
            hints.push(((i + 1).to_string(), ns.clone()));
        }
    }
    hints.push(h("q", "quit"));
    hints
}

fn draw_hints(frame: &mut Frame, area: Rect, hints: &[(String, String)]) {
    let mut spans = Vec::with_capacity(hints.len() * 2);
    for (key, what) in hints {
        spans.push(Span::styled(format!(" <{key}>"), theme::key()));
        spans.push(Span::styled(format!(" {what} "), theme::label()));
    }
    frame.render_widget(Line::from(spans), area);
}

#[cfg(test)]
mod tests;
