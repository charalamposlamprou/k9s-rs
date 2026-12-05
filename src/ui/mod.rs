//! Drawing. Reads [`App`]; the only things it writes back are the scroll
//! position and page size, which depend on the terminal's size.

pub mod explain;
pub mod help;
pub mod logs;
pub mod overlay;
pub mod table;
pub mod text;
pub mod theme;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::overlay::Overlay;
use crate::app::prompt::PromptKind;
use crate::app::{App, Flash, FlashLevel, ProgressLine, ServerVersion, TableMode, TextKind, View};
use crate::feed::WatchHealth;

/// Top to bottom: header, prompt, the view, the breadcrumb, progress
/// (only while an action runs), a flash (only while one shows), the hint
/// bar. Compact mode drops the header and the hints; fullscreen drops the
/// breadcrumb too.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let fullscreen = app.fullscreen_now();
    let chrome = u16::from(!app.compact && !fullscreen);
    let prompt_h = u16::from(app.prompt.is_some());
    let crumbs_h = u16::from(!fullscreen);
    let progress_h = u16::from(!app.in_flight.is_empty());
    let flash_h = u16::from(app.flash.is_some());
    let [header, prompt, body, crumbs, progress_area, flash, hints] = Layout::vertical([
        Constraint::Length(chrome),
        Constraint::Length(prompt_h),
        Constraint::Min(0),
        Constraint::Length(crumbs_h),
        Constraint::Length(progress_h),
        Constraint::Length(flash_h),
        Constraint::Length(chrome),
    ])
    .areas(frame.area());
    if chrome > 0 {
        draw_header(frame, header, app);
    }
    if prompt_h > 0 {
        draw_prompt(frame, prompt, app);
    }
    let (now, clock) = (app.now, app.clock);
    match app.top_mut() {
        Some(View::Table(t)) => {
            let page = table::draw(frame.buffer_mut(), body, t, now, clock);
            app.page = page;
        }
        Some(View::Text(t)) => text::draw(frame.buffer_mut(), body, t),
        Some(View::Logs(l)) => logs::draw(frame.buffer_mut(), body, l),
        Some(View::Explain(e)) => explain::draw(frame.buffer_mut(), body, e),
        None => {
            if let Some(name) = app.waiting_for() {
                let line = Line::styled(crate::app::waiting_text(name), theme::label());
                frame.render_widget(line, Rect { height: body.height.min(1), ..body });
            }
        }
    }
    if crumbs_h > 0 {
        draw_crumbs(frame, crumbs, app);
    }
    if let Some(p) = app.progress() {
        draw_progress(frame, progress_area, &p);
    }
    if let Some(f) = &app.flash {
        draw_flash(frame, flash, f);
    }
    if chrome > 0 {
        draw_hints(frame, hints, fit_hints(hints_for(app), hints.width as usize));
    }
    if let Some(o) = &app.overlay {
        let sections = if matches!(o, Overlay::Help) { help::sections(app) } else { Vec::new() };
        overlay::draw(frame, o, &sections, &app.help, &app.help_scroll);
    }
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    const OWN: &str = concat!("v", env!("CARGO_PKG_VERSION"), " ");
    let width = area.width as usize;
    // At least one space between the fields and the version.
    let (line, own) = header_line(app, width.saturating_sub(OWN.len() + 1), width);
    frame.render_widget(line, area);
    if own {
        let w = (OWN.len() as u16).min(area.width);
        let right = Rect { x: area.right() - w, width: w, ..area };
        frame.render_widget(Line::styled(OWN, theme::label()).alignment(Alignment::Right), right);
    }
}

/// The header's fields, dropping the least important ones (user, then
/// cluster, then the server version) until the rest fit in `room`, the
/// width left beside k9s-rs's own version. Still too wide, the context is
/// cut from the start (down to [`CTX_MIN`] cells), then the own version
/// (`false`) and the brand give way, then the context is cut further and
/// at last dropped: the namespace always shows.
fn header_line(app: &App, room: usize, width: usize) -> (Line<'static>, bool) {
    let info = &app.info;
    // Every watch retrying means the cluster is gone, even if the version
    // answered once.
    // Only transport failures count (a 403 means it answered), and the
    // contexts and port-forwards tables are never watched.
    let mut tables = app
        .views
        .iter()
        .filter_map(|v| match v {
            View::Table(t) if !matches!(t.mode, TableMode::Contexts | TableMode::Forwards) => Some(t),
            _ => None,
        })
        .peekable();
    let all_reconnecting = tables.peek().is_some()
        && tables.all(|t| matches!(t.health, WatchHealth::Reconnecting { unreachable: true, .. }));
    let version = match &app.server_version {
        _ if all_reconnecting => Span::styled("unreachable", theme::error()),
        ServerVersion::Loading => Span::styled("…", theme::label()),
        ServerVersion::Known(v) => Span::styled(v.clone(), theme::value()),
        ServerVersion::Failed(_) => Span::styled("unreachable", theme::error()),
        ServerVersion::NoContext => Span::styled("—", theme::label()),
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
    // `ctx`: the context's value, `None` to drop it.
    let build = |min_priority: u8, ctx: Option<&str>, brand: bool| {
        let mut spans = Vec::new();
        if brand {
            spans.extend([Span::styled(" k9s-rs ", theme::brand()), Span::raw(" ")]);
        }
        // Up front, so even a very narrow terminal shows them.
        if let Some((text, color)) = &app.settings.badge {
            spans.push(Span::styled(format!("[{text}]"), theme::badge(*color)));
            spans.push(Span::raw(" "));
        }
        if app.readonly {
            spans.push(Span::styled("READONLY", theme::warn()));
            spans.push(Span::raw("  "));
        }
        if !app.forwards.is_empty() {
            spans.push(Span::styled("pf ", theme::label()));
            spans.push(Span::styled(app.forwards.len().to_string(), theme::value()));
            spans.push(Span::raw("  "));
        }
        for (label, value, _) in fields.iter().filter(|f| f.2 >= min_priority && f.1.width() > 0) {
            let value = match (*label, ctx) {
                ("ctx", None) => continue,
                ("ctx", Some(c)) => Span::styled(c.to_owned(), value.style),
                _ => value.clone(),
            };
            spans.push(Span::styled(*label, theme::label()));
            spans.push(Span::raw(" "));
            spans.push(value);
            spans.push(Span::styled(" │ ", theme::border()));
        }
        spans.pop();
        Line::from(spans)
    };
    let ctx = info.context.as_str();
    if let Some(line) = (0..=3).map(|p| build(p, Some(ctx), true)).find(|l| l.width() <= room) {
        return (line, true);
    }
    // The context, cut from the start to fit `target`, if that leaves at
    // least `min` cells of it: its end tells clusters apart.
    let ctx_w = ctx.width();
    let fit = |brand: bool, target: usize, min: usize| {
        let over = build(3, Some(ctx), brand).width().saturating_sub(target);
        let cells = ctx_w.checked_sub(over)?;
        (over == 0 || cells >= min.min(ctx_w)).then(|| build(3, Some(&cut_start(ctx, cells)), brand))
    };
    let line = fit(true, room, CTX_MIN)
        .or_else(|| fit(true, width, CTX_MIN))
        .or_else(|| fit(false, width, CTX_MIN))
        .or_else(|| fit(false, width, CTX_LAST))
        .unwrap_or_else(|| build(3, None, false));
    // The version too, whenever it still fits.
    let own = line.width() <= room;
    (line, own)
}

/// How far the header cuts the context before the version and the brand
/// give way…
const CTX_MIN: usize = 16;
/// …and how far after, before the context is dropped.
const CTX_LAST: usize = 4;

/// "…cluster/prod-eu": `s` cut from the start to at most `cells` screen
/// cells, keeping its end.
fn cut_start(s: &str, cells: usize) -> String {
    if s.width() <= cells {
        return s.to_owned();
    }
    let mut room = cells.saturating_sub(1);
    let mut tail: Vec<char> = Vec::new();
    for c in s.chars().rev() {
        let w = c.width().unwrap_or(0);
        if w > room {
            break;
        }
        room -= w;
        tail.push(c);
    }
    std::iter::once('…').chain(tail.into_iter().rev()).collect()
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

/// The namespace keys, when they apply: "<0> all <1> shop <2> default".
fn namespace_keys(app: &App) -> Option<Line<'static>> {
    let Some(View::Table(t)) = app.top() else { return None };
    if t.mode != TableMode::Resource || !t.kind.namespaced || t.parent.is_some() || app.prompt.is_some() {
        return None;
    }
    let mut spans = vec![Span::styled("<0>", theme::key()), Span::styled(" all ", theme::label())];
    for (i, ns) in app.favorites.iter().enumerate() {
        let current = app.namespace.as_deref() == Some(ns.as_str());
        spans.push(Span::styled(format!(" <{}>", i + 1), theme::key()));
        spans.push(Span::styled(format!(" {ns} "), if current { theme::value() } else { theme::label() }));
    }
    Some(Line::from(spans))
}

/// The breadcrumb, with the namespace keys on the right. On a narrow
/// line the keys give way, the last favorite first: the breadcrumb says
/// where you are.
fn draw_crumbs(frame: &mut Frame, area: Rect, app: &App) {
    let mut spans = vec![Span::raw(" ")];
    for (i, v) in app.views.iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" › ", theme::border()));
        }
        let style = if i + 1 == app.views.len() { theme::title() } else { theme::label() };
        spans.push(Span::styled(v.title(), style));
    }
    let crumbs = Line::from(spans);
    let room = (area.width as usize).saturating_sub(crumbs.width() + 1);
    let area = match namespace_keys(app) {
        Some(mut keys) => {
            while keys.width() > room && keys.spans.len() > 2 {
                keys.spans.truncate(keys.spans.len() - 2);
            }
            if keys.width() > room {
                area
            } else {
                let w = keys.width() as u16;
                let [left, right] = Layout::horizontal([Constraint::Min(0), Constraint::Length(w)]).areas(area);
                frame.render_widget(keys, right);
                left
            }
        }
        None => area,
    };
    frame.render_widget(cut_left(crumbs, area.width as usize), area);
}

/// " …ml shop/web-1": a line too wide for `width` loses its start, after
/// the leading space, so its end (the current view) still shows.
fn cut_left(line: Line<'static>, width: usize) -> Line<'static> {
    let total = line.width();
    if total <= width || width < 3 {
        return line;
    }
    // Drop `over` cells after the leading space, and one more for "…".
    let mut over = total - width + 1;
    let mut spans = line.spans.into_iter();
    let mut out = vec![spans.next().unwrap_or_default(), Span::styled("…", theme::border())];
    for span in spans {
        if over == 0 {
            out.push(span);
            continue;
        }
        let mut chars = span.content.chars();
        // A wide character half in the cut goes whole.
        for c in chars.by_ref() {
            over = over.saturating_sub(c.width().unwrap_or(0));
            if over == 0 {
                break;
            }
        }
        let rest: String = chars.collect();
        if !rest.is_empty() {
            out.push(Span::styled(rest, span.style));
        }
    }
    Line::from(out)
}

/// "✓ deleted 5 pods", "! read-only mode…", "✗ forbidden": the marker says
/// the level, so it never rests on colour alone.
fn draw_flash(frame: &mut Frame, area: Rect, f: &Flash) {
    let style = match f.level {
        FlashLevel::Info => theme::info(),
        FlashLevel::Warn => theme::warn(),
        FlashLevel::Error => theme::error(),
    };
    // A result from a context since left says where it happened.
    let origin = f.origin.as_ref().map(|c| format!(" [{c}]")).unwrap_or_default();
    frame.render_widget(Line::styled(format!("{origin} {} {}", f.level.marker(), f.text), style), area);
}

/// "⠹ draining node-a · evicted 7/11 · 14s": the spinner stands out, the
/// rest reads like a flash that hasn't landed yet. Too long, the text is
/// cut (with "…") so the time and the count still show.
fn draw_progress(frame: &mut Frame, area: Rect, p: &ProgressLine) {
    // " ⠹ " before the text.
    let room = (area.width as usize).saturating_sub(3 + p.tail.chars().count());
    let text = if p.text.chars().count() > room {
        let mut cut: String = p.text.chars().take(room.saturating_sub(1)).collect();
        cut.push('…');
        cut
    } else {
        p.text.to_owned()
    };
    let line = Line::from(vec![
        Span::raw(" "),
        Span::styled(p.frame.to_string(), theme::key()),
        Span::styled(format!(" {text}"), theme::value()),
        Span::styled(p.tail.clone(), theme::value()),
    ]);
    frame.render_widget(line, area);
}

/// A hint-bar entry; `priority` 0 is never dropped, higher drops first.
#[derive(Debug, Clone, PartialEq)]
struct Hint {
    key: String,
    what: String,
    priority: u8,
}

const ALWAYS: u8 = 0;
const HIGH: u8 = 1;
const MEDIUM: u8 = 2;
const LOW: u8 = 3;
/// Dropped before everything else; `?` lists these keys too.
const LOWEST: u8 = 4;

impl Hint {
    fn width(&self) -> usize {
        // " <key> what "
        self.key.chars().count() + self.what.chars().count() + 5
    }
}

/// Drop the lowest-priority hints (the latest first within a priority) until
/// the bar fits `width`; the rest keep their order.
fn fit_hints(mut hints: Vec<Hint>, width: usize) -> Vec<Hint> {
    let mut total: usize = hints.iter().map(Hint::width).sum();
    while total > width {
        let Some(worst) = hints.iter().map(|h| h.priority).max().filter(|p| *p > ALWAYS) else { break };
        let i = hints.iter().rposition(|h| h.priority == worst).expect("max exists");
        total -= hints.remove(i).width();
    }
    hints
}

fn hints_for(app: &App) -> Vec<Hint> {
    let hp = |k: &str, w: &str, priority: u8| Hint { key: k.to_owned(), what: w.to_owned(), priority };
    let h = |k: &str, w: &str| hp(k, w, HIGH);
    match app.prompt.as_ref().map(|p| p.kind) {
        Some(PromptKind::Command) => {
            return vec![h("enter", "run"), h("tab", "complete"), h("↑↓", "suggestions"), hp("esc", "cancel", ALWAYS)];
        }
        Some(PromptKind::Filter) => return vec![h("enter", "keep"), hp("esc", "clear", ALWAYS), h("!x", "invert")],
        None => {}
    }
    // `?` early: when the bar is cut short, help still shows the rest.
    let search = if matches!(app.top(), Some(View::Text(_))) { "search" } else { "filter" };
    let mut hints = vec![hp(":", "command", ALWAYS), hp("?", "help", ALWAYS)];
    if !matches!(app.top(), Some(View::Explain(_))) {
        hints.push(h("/", search));
    }
    match app.top() {
        Some(View::Table(t)) => {
            let (filtered, faults) = (t.model.filter().is_some(), t.model.faults_only());
            let labelled = t.label_filter.is_some();
            if filtered || labelled || faults || app.views.len() > 1 {
                hints.push(hp(
                    "esc",
                    if filtered {
                        "clear filter"
                    } else if labelled {
                        "clear labels"
                    } else if faults {
                        "clear faults"
                    } else {
                        "back"
                    },
                    ALWAYS,
                ));
            }
            // Refused, its rows are out of sight: no row keys.
            let refused = matches!(t.health, WatchHealth::Forbidden { .. });
            match &t.mode {
                _ if refused => {}
                TableMode::Contexts => hints.push(h("enter", "switch")),
                TableMode::Forwards => hints.push(h("^d", "stop")),
                TableMode::Containers { .. } => {
                    hints.extend([
                        h("enter", "logs"),
                        hp("y", "yaml", MEDIUM),
                        hp("X", "explain", MEDIUM),
                        hp("E", "events", LOW),
                        hp("c", "copy", LOW),
                    ]);
                    if !app.readonly {
                        hints.push(h("s", "shell"));
                    }
                }
                TableMode::Resource => {
                    hints.extend([
                        h("enter", "open"),
                        hp("y", "yaml", MEDIUM),
                        hp("d", "describe", MEDIUM),
                        hp("X", "explain", MEDIUM),
                        hp("E", "events", LOW),
                        hp("c", "copy", LOW),
                        hp("J", "owner", LOW),
                    ]);
                    // Lowest, so it goes before `^z` on a narrow bar; `?` lists it.
                    let kk = help::KindKeys::of(&t.kind);
                    if kk.forward {
                        hints.push(hp("F", "port-forward", LOWEST));
                    }
                    if kk.events {
                        hints.push(hp("F", "fullscreen", LOWEST));
                    }
                    hints.push(hp("space", "mark", LOWEST));
                    if kk.pods {
                        hints.push(h("l", "logs"));
                    }
                    if !app.readonly {
                        hints.extend([h("e", "edit"), h("^d", "delete"), h("^k", "kill")]);
                        if kk.pods {
                            hints.push(h("s", "shell"));
                        } else if kk.scale {
                            hints.push(hp("s", "scale", LOW));
                        }
                        if kk.drain {
                            hints.extend([hp("u", "cordon", MEDIUM), hp("r", "drain", MEDIUM)]);
                        }
                        if kk.trigger {
                            hints.push(hp("t", "trigger", LOW));
                        }
                        if kk.rollback {
                            hints.push(hp("^l", "rollback", MEDIUM));
                        }
                        if kk.restart {
                            hints.push(hp("r", "restart", LOW));
                        }
                    }
                }
            }
        }
        Some(View::Text(t)) => {
            if t.search.is_some() {
                hints.push(h("n/N", "next/prev"));
            }
            hints.extend([h("w", "wrap"), hp("esc", if t.search.is_some() { "clear search" } else { "back" }, ALWAYS)]);
            if t.target.kind.is("", "secrets") && matches!(t.what, TextKind::Yaml { .. }) {
                hints.push(h("x", if matches!(t.what, TextKind::Yaml { reveal: true }) { "mask" } else { "reveal" }));
            }
        }
        Some(View::Logs(l)) => {
            hints.extend([h("f", "follow"), h("t", "timestamps"), h("w", "wrap")]);
            hints.push(hp("esc", if l.filter.is_some() { "clear filter" } else { "back" }, ALWAYS));
        }
        Some(View::Explain(e)) => hints.extend([
            h("enter", "describe"),
            h("l", "logs"),
            hp("E", "events", LOW),
            hp("r", "refresh", LOW),
            h("w", if e.wrap { "clip" } else { "wrap" }),
            hp("esc", "back", ALWAYS),
        ]),
        None => {}
    }
    if let Some(View::Table(t)) = app.top() {
        let columns = match t.hidden_cols {
            (true, true) => Some(h("←→", "columns")),
            (false, true) => Some(h("→", "more columns")),
            (true, false) => Some(h("←", "more columns")),
            (false, false) => None,
        };
        // Right after `enter`, then `/`: the latest of a priority goes
        // first, so it outlasts the write keys and `/` (at 80 columns there
        // is room for only one of the two, and `?` lists `/`), not `enter`.
        if let Some(c) = columns {
            let slash = hints.iter().position(|x| x.key == "/").map(|i| hints.remove(i));
            let at = hints.iter().position(|x| x.key == "enter").map_or(hints.len(), |i| i + 1);
            hints.splice(at..at, std::iter::once(c).chain(slash));
        }
        hints.push(hp("^z", "faults", ALWAYS));
    }
    if matches!(app.top(), Some(View::Text(_) | View::Logs(_) | View::Explain(_))) {
        hints.push(hp("F", "fullscreen", LOWEST));
    }
    hints.push(hp("q", "quit", ALWAYS));
    hints
}

/// Every key `?` lists for the view on top, flat.
pub fn help_for(app: &App) -> Vec<(&'static str, &'static str)> {
    help::flat(app)
}

fn draw_hints(frame: &mut Frame, area: Rect, hints: Vec<Hint>) {
    let mut spans = Vec::with_capacity(hints.len() * 2);
    for Hint { key, what, .. } in hints {
        spans.push(Span::styled(format!(" <{key}>"), theme::key()));
        spans.push(Span::styled(format!(" {what} "), theme::label()));
    }
    frame.render_widget(Line::from(spans), area);
}

#[cfg(test)]
mod tests;
