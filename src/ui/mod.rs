//! Drawing. Reads [`App`]; the only things it writes back are the scroll
//! position and page size, which depend on the terminal's size.

pub mod explain;
pub mod logs;
pub mod overlay;
pub mod table;
pub mod text;
pub mod theme;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Position, Rect};
use ratatui::text::{Line, Span};

use crate::app::prompt::PromptKind;
use crate::app::{App, Flash, FlashLevel, ServerVersion, TableMode, TextKind, View};
use crate::feed::WatchHealth;

/// Top to bottom: header, prompt, the view, the breadcrumb, a flash (only
/// while one shows), the hint bar. Compact mode drops the header and the
/// hints; fullscreen drops the breadcrumb too.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let fullscreen = app.fullscreen_now();
    let chrome = u16::from(!app.compact && !fullscreen);
    let prompt_h = u16::from(app.prompt.is_some());
    let crumbs_h = u16::from(!fullscreen);
    let flash_h = u16::from(app.flash.is_some());
    let [header, prompt, body, crumbs, flash, hints] = Layout::vertical([
        Constraint::Length(chrome),
        Constraint::Length(prompt_h),
        Constraint::Min(0),
        Constraint::Length(crumbs_h),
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
    let now = app.now;
    match app.top_mut() {
        Some(View::Table(t)) => {
            let page = table::draw(frame.buffer_mut(), body, t, now);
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
    if let Some(f) = &app.flash {
        draw_flash(frame, flash, f);
    }
    if chrome > 0 {
        draw_hints(frame, hints, fit_hints(hints_for(app), hints.width as usize));
    }
    if let Some(o) = &app.overlay {
        overlay::draw(frame, o, &help_for(app), &app.help_scroll);
    }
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
    let build = |min_priority: u8| {
        let mut spans = vec![Span::styled(" k9s-rs ", theme::brand()), Span::raw(" ")];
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
    frame.render_widget(crumbs, area);
}

/// "✓ deleted 5 pods", "! read-only mode…", "✗ forbidden": the marker says
/// the level, so it never rests on colour alone.
fn draw_flash(frame: &mut Frame, area: Rect, f: &Flash) {
    let style = match f.level {
        FlashLevel::Info => theme::info(),
        FlashLevel::Warn => theme::warn(),
        FlashLevel::Error => theme::error(),
    };
    frame.render_widget(Line::styled(format!(" {} {}", f.level.marker(), f.text), style), area);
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
            match &t.mode {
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
                    if t.kind.is("", "pods") || t.kind.is("", "services") {
                        hints.push(hp("F", "port-forward", LOWEST));
                    }
                    hints.push(hp("space", "mark", LOWEST));
                    if t.kind.is("", "pods") {
                        hints.push(h("l", "logs"));
                    }
                    if !app.readonly {
                        hints.extend([h("e", "edit"), h("^d", "delete"), h("^k", "kill")]);
                        if t.kind.is("", "pods") {
                            hints.push(h("s", "shell"));
                        } else if t.kind.group == "apps" && t.kind.plural != "daemonsets" {
                            hints.push(hp("s", "scale", LOW));
                        }
                        if t.kind.is("", "nodes") {
                            hints.extend([hp("u", "cordon", MEDIUM), hp("r", "drain", MEDIUM)]);
                        }
                        if t.kind.is("batch", "cronjobs") {
                            hints.push(hp("t", "trigger", LOW));
                        }
                        if t.kind.is("apps", "deployments") {
                            hints.push(hp("^l", "rollback", MEDIUM));
                        }
                        if t.kind.group == "apps" && t.kind.plural != "replicasets" {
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
    if matches!(app.top(), Some(View::Table(_))) {
        hints.push(hp("^z", "faults", LOW));
    }
    if matches!(app.top(), Some(View::Text(_) | View::Logs(_) | View::Explain(_))) {
        hints.push(hp("F", "fullscreen", LOWEST));
    }
    hints.push(hp("q", "quit", ALWAYS));
    hints
}

/// Every key of the view on top, for `?`.
pub fn help_for(app: &App) -> Vec<(&'static str, &'static str)> {
    let mut keys = vec![
        (":", "command: a resource (:po shop /web app=web: ns, /filter, label selector; all), :ctx, :skin, :q"),
        ("/", "filter (search in YAML/describe); !x inverts"),
        ("/-l sel", "filter by label selector, applied on enter (/-l app=web,tier!=db)"),
        ("/-f text", "fuzzy filter on names: the letters in order (/-f wb1 finds web-1)"),
        ("esc", "clear the filter, then labels, then faults, then back"),
        ("j k ↑ ↓", "move"),
        ("pgup pgdn ^b ^f", "page"),
        ("g G", "top, bottom"),
    ];
    let forwards = matches!(app.top(), Some(View::Table(t)) if t.mode == TableMode::Forwards);
    let events =
        matches!(app.top(), Some(View::Table(t)) if t.mode == TableMode::Resource && t.kind.plural == "events");
    match app.top() {
        _ if forwards => keys.push(("^d", "stop the selected port-forward (nothing in the cluster changes)")),
        Some(View::Table(_)) | None => keys.extend([
            ("enter", "open: pods of a workload or namespace, containers of a pod, logs of a container"),
            ("y", "YAML"),
            ("d", "describe"),
            ("X", "explain: what is wrong with the object, worst first"),
            ("E", "events of the selected object"),
            ("J", "jump to the controller that owns the object (pod to replicaset, replicaset to deployment)"),
            ("c", "copy the selected name to the clipboard"),
            if events {
                ("F", "fullscreen: the events alone (esc or F again restores)")
            } else {
                ("F", "port-forward a pod's or service's port to 127.0.0.1; :pf lists them")
            },
            ("l p", "logs, previous logs (pods and containers)"),
            ("[ ]", "back, forward through the commands you typed"),
            ("-", "the view you were on before"),
            ("space", "mark the row and move down; ^space marks a range, ^\\ clears the marks"),
            ("^z", "show only rows that need attention"),
            ("0 1-9", "all namespaces, a namespace from the hint bar"),
            ("N A S P", "sort by name, age, status, namespace (again: reverse)"),
        ]),
        _ => {}
    }
    if !app.readonly && !forwards {
        match app.top() {
            Some(View::Table(_)) | None => keys.extend([
                ("e", "edit in $KUBE_EDITOR / $EDITOR"),
                ("^d", "delete the marked rows, or the selected one (asks first)"),
                ("^k", "kill: delete with grace period 0 (asks first)"),
                ("s", "shell in a pod or container; scale a deployment, statefulset, replicaset"),
                ("r", "restart a deployment, statefulset, daemonset; drain a node (asks first)"),
                ("u", "cordon or uncordon a node (asks first)"),
                ("t", "trigger a cronjob now (asks first)"),
                ("^l", "roll a deployment back to its previous revision (asks first)"),
            ]),
            Some(View::Text(_)) => keys.push(("e", "edit")),
            _ => {}
        }
    }
    match app.top() {
        Some(View::Table(_)) | None => {}
        Some(View::Text(_)) => {
            keys.extend([("n N", "next, previous match"), ("w", "wrap lines"), ("x", "reveal or mask a Secret")])
        }
        Some(View::Logs(_)) => keys.extend([("f", "follow (G too)"), ("t", "timestamps"), ("w", "wrap lines")]),
        Some(View::Explain(_)) => keys.extend([
            ("enter", "describe the object a finding points at"),
            ("l", "logs (the previous ones for a crash loop)"),
            ("E", "events behind a finding"),
            ("r", "refresh the report"),
            ("w", "clip or wrap the details"),
        ]),
    }
    if matches!(app.top(), Some(View::Text(_) | View::Logs(_) | View::Explain(_))) {
        keys.push(("F", "fullscreen: the view alone (esc or F again restores)"));
    }
    keys.extend([
        ("^e", "compact: hide the header and the hint bar (again: show them)"),
        ("?", "this help"),
        ("q ^c", "quit"),
    ]);
    keys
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
