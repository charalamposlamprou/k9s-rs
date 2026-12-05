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
use ratatui::layout::{Constraint, Layout, Position, Rect};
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
    let (now, clock, forwards) = (app.now, app.clock, &app.forwards);
    match app.views.last_mut() {
        Some(View::Table(t)) => {
            let page = table::draw(frame.buffer_mut(), body, t, now, clock, forwards);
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
    frame.render_widget(header_line(app, area.width as usize), area);
}

/// How the cluster answers, for the header's right zone.
enum Connection {
    Live,
    /// The top view's watch, since when (Unix seconds).
    Reconnecting(i64),
    Unreachable,
    /// Nothing has answered yet.
    Connecting,
    /// The `:ctx` picker, before any context.
    NoContext,
}

/// The connection as the watches see it. The server version only speaks
/// while no table has rows yet: a version call that failed before the
/// watches connected says nothing about them now.
fn connection(app: &App) -> Connection {
    // Only transport failures count (a 403 means it answered), and the
    // contexts and port-forwards tables are never watched.
    let watched = || {
        app.views.iter().filter_map(|v| match v {
            View::Table(t) if !matches!(t.mode, TableMode::Contexts | TableMode::Forwards) => Some(t),
            _ => None,
        })
    };
    // Every watch retrying means the cluster is gone, even if the version
    // answered once.
    let all_reconnecting = watched().next().is_some()
        && watched().all(|t| matches!(t.health, WatchHealth::Reconnecting { unreachable: true, .. }));
    let any_rows = watched().any(|t| t.model.loaded());
    if all_reconnecting {
        return Connection::Unreachable;
    }
    if app.server_version == ServerVersion::NoContext {
        return Connection::NoContext;
    }
    // The nearest watched table speaks for the cluster: the top view's
    // own, or for a view with no watch (`:ctx`, `:pf`, YAML, describe,
    // logs, explain) the one below it. With none, the version decides.
    if let Some(t) = watched().next_back() {
        match t.health {
            WatchHealth::Reconnecting { since, .. } => return Connection::Reconnecting(since),
            WatchHealth::Live if t.model.loaded() => return Connection::Live,
            _ => {}
        }
    }
    match &app.server_version {
        ServerVersion::Failed(_) if !any_rows => Connection::Unreachable,
        ServerVersion::Loading if !any_rows => Connection::Connecting,
        _ => Connection::Live,
    }
}

/// "1.31" from "v1.31.4-eks-1234"; anything else unchanged.
fn major_minor(version: &str) -> String {
    let v = version.trim_start_matches('v');
    let mut parts = v.splitn(3, '.');
    match (parts.next(), parts.next()) {
        (Some(major), Some(minor)) if !major.is_empty() => {
            let minor: String = minor.chars().take_while(char::is_ascii_digit).collect();
            if minor.is_empty() { v.to_owned() } else { format!("{major}.{minor}") }
        }
        _ => v.to_owned(),
    }
}

/// What the header shows at a given width; each give-way step turns one
/// thing off or shorter.
#[derive(Clone, Copy)]
struct Shape {
    k8s: bool,
    cluster: bool,
    user: bool,
    /// `· E error` after the forwards' `⇄ N`.
    pf_errors: bool,
    pf: bool,
    words: bool,
    /// The reconnect age beside `⟳`.
    age: bool,
    short_tag: bool,
    /// How far the alias and the namespace may be cut, see [`share`].
    cut: u8,
}

/// How far the alias is cut before the TAG shortens…
const ALIAS_MIN: usize = 12;
/// …the namespace, once `pf` and the reconnect age are gone…
const NS_MIN: usize = 8;
/// …the alias after it…
const ALIAS_FLOOR: usize = 6;
/// …and both, in turn, at last: `…x`.
const CUT_LAST: usize = 2;

/// The cells the alias and the namespace get within `budget`, cutting
/// only as far as `cut` allows, in order: 1, the alias to [`ALIAS_MIN`]
/// (a shorter alias by up to two cells); 2, the namespace to [`NS_MIN`];
/// 3, the alias to [`ALIAS_FLOOR`]; 4, the longer of the two, a cell at a
/// time, to [`CUT_LAST`]. `None`: they don't fit.
fn share(budget: usize, alias_w: usize, ns_w: usize, cut: u8) -> Option<(usize, usize)> {
    let (mut a, mut n) = (alias_w, ns_w);
    let mut over = (a + n).saturating_sub(budget);
    let take = |v: &mut usize, floor: usize, over: &mut usize| {
        let d = v.saturating_sub(floor).min(*over);
        *v -= d;
        *over -= d;
    };
    let early = if alias_w > ALIAS_MIN { ALIAS_MIN } else { alias_w.saturating_sub(2).max(ALIAS_FLOOR) };
    if cut >= 1 {
        take(&mut a, early, &mut over);
    }
    if cut >= 2 {
        take(&mut n, NS_MIN, &mut over);
    }
    if cut >= 3 {
        take(&mut a, ALIAS_FLOOR, &mut over);
    }
    while cut >= 4 && over > 0 && (a > CUT_LAST || n > CUT_LAST) {
        if (a >= n && a > CUT_LAST) || n <= CUT_LAST {
            a -= 1;
        } else {
            n -= 1;
        }
        over -= 1;
    }
    (over == 0).then_some((a, n))
}

/// The first `cells` screen cells of `spans`.
fn clip(spans: Vec<Span<'static>>, mut cells: usize) -> Vec<Span<'static>> {
    let mut out = Vec::new();
    for span in spans {
        let w = span.width();
        if w <= cells {
            cells -= w;
            out.push(span);
            continue;
        }
        let mut text = String::new();
        for c in span.content.chars() {
            let cw = c.width().unwrap_or(0);
            if cw > cells {
                break;
            }
            cells -= cw;
            text.push(c);
        }
        out.push(Span::styled(text, span.style));
        break;
    }
    out
}

/// The header: where you are on the left (the context pill, the namespace
/// pill), the state on the right. As the width shrinks, the k8s version,
/// the cluster and the user give way, `⇄ N · E errors` loses its error
/// words (staying in the warn colour), the connection drops to its symbol,
/// the alias is cut from the left, `STAGING` becomes `STG`; then `⇄ N`
/// goes, the reconnect age goes, and
/// the namespace and the alias are cut further (see [`share`]). The
/// connection symbol and `READONLY` are never cut: whatever is still too
/// wide comes off the left zone's end. Measured in cells.
fn header_line(app: &App, width: usize) -> Line<'static> {
    use crate::model::identity::{self, short_name};
    let pill = identity::pill(&app.info.context, &app.settings);
    let ns = app.namespace.as_deref().unwrap_or("all");
    let conn = connection(app);
    let k8s = match &app.server_version {
        ServerVersion::Known(v) => Some(major_minor(v)),
        _ => None,
    };
    // The user and the cluster, only where they say something new.
    let ctx_short = short_name(&app.info.context);
    let user_short = short_name(&app.info.user);
    let cluster_short = short_name(&app.info.cluster);
    let new = |name: &str| {
        !name.is_empty() && !name.eq_ignore_ascii_case(&pill.alias) && !name.eq_ignore_ascii_case(&ctx_short)
    };
    let user = new(&user_short).then_some(user_short.as_str());
    let cluster =
        (new(&cluster_short) && !cluster_short.eq_ignore_ascii_case(&user_short)).then_some(cluster_short.as_str());
    let forwards = app.forwards.len();
    let failing =
        app.forwards.iter().filter(|f| matches!(f.state, crate::model::ports::ForwardState::Error(_))).count();

    let right = |s: &Shape| {
        let mut items: Vec<Vec<Span<'static>>> = Vec::new();
        let mut age_buf = crate::model::age::AgeBuf::default();
        items.push(vec![match (&conn, s.words) {
            (Connection::Live, true) => Span::styled("● live", theme::live()),
            (Connection::Live, false) => Span::styled("●", theme::live()),
            (Connection::Reconnecting(since), words) => {
                let word = if words { " reconnecting" } else { "" };
                let age = if s.age { crate::model::age::format(*since, app.now, &mut age_buf) } else { "" };
                let sep = if age.is_empty() { "" } else { " " };
                Span::styled(format!("⟳{word}{sep}{age}"), theme::warn())
            }
            (Connection::Unreachable, true) => Span::styled("✗ unreachable", theme::error()),
            (Connection::Unreachable, false) => Span::styled("✗", theme::error()),
            (Connection::Connecting, true) => Span::styled("○ connecting", theme::label()),
            (Connection::NoContext, true) => Span::styled("○ no context", theme::label()),
            (Connection::Connecting | Connection::NoContext, false) => Span::styled("○", theme::label()),
        }]);
        if app.readonly {
            items.push(vec![Span::styled("READONLY", theme::warn())]);
        }
        if forwards > 0 && s.pf {
            let text = match failing {
                0 => format!("⇄ {forwards}"),
                _ if !s.pf_errors => format!("⇄ {forwards}"),
                1 => format!("⇄ {forwards} · 1 error"),
                n => format!("⇄ {forwards} · {n} errors"),
            };
            let style = if failing > 0 { theme::warn() } else { theme::live() };
            items.push(vec![Span::styled(text, style)]);
        }
        for (shown, label, value) in [(s.user, "user", user), (s.cluster, "cluster", cluster)] {
            if let (true, Some(v)) = (shown, value) {
                items.push(vec![
                    Span::styled(format!("{label} "), theme::label()),
                    Span::styled(v.to_owned(), theme::value()),
                ]);
            }
        }
        if let (true, Some(v)) = (s.k8s, &k8s) {
            items.push(vec![Span::styled(format!("k8s {v}"), theme::label())]);
        }
        let mut spans = Vec::new();
        for (i, item) in items.into_iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw("  "));
            }
            spans.extend(item);
        }
        spans
    };
    let tag = |s: &Shape| match pill.tag.as_deref() {
        Some("STAGING") if s.short_tag => Some("STG"),
        t => t,
    };
    // The left zone's cells besides the alias and the namespace: the
    // pills' padding, the TAG and the cell between them.
    let left_rest = |s: &Shape| 2 + tag(s).map_or(0, |t| t.width() + 1) + 1 + 2;
    let (alias_w, ns_w) = (pill.alias.width(), ns.width());

    let steps: [fn(&mut Shape); 13] = [
        |_| {},
        |s| s.k8s = false,
        |s| s.cluster = false,
        |s| s.user = false,
        |s| s.pf_errors = false,
        |s| s.words = false,
        |s| s.cut = 1,
        |s| s.short_tag = true,
        |s| s.pf = false,
        |s| s.age = false,
        |s| s.cut = 2,
        |s| s.cut = 3,
        |s| s.cut = 4,
    ];
    let mut shape = Shape {
        k8s: true,
        cluster: true,
        user: true,
        pf_errors: true,
        pf: true,
        words: true,
        age: true,
        short_tag: false,
        cut: 0,
    };
    let mut fit = None;
    for step in steps {
        step(&mut shape);
        let right_w: usize = right(&shape).iter().map(Span::width).sum();
        // At least one cell between the zones.
        let budget = width.saturating_sub(left_rest(&shape) + 1 + right_w);
        if let Some(cells) = share(budget, alias_w, ns_w, shape.cut) {
            fit = Some(cells);
            break;
        }
    }
    // Still too wide: everything at its last cut, and the left zone's
    // end clipped so the right zone stays whole.
    let (alias_cells, ns_cells) = fit.unwrap_or((alias_w.min(CUT_LAST), ns_w.min(CUT_LAST)));
    let text = match tag(&shape) {
        Some(t) => format!(" {t} {} ", cut_start(&pill.alias, alias_cells)),
        None => format!(" {} ", cut_start(&pill.alias, alias_cells)),
    };
    let left = vec![
        Span::styled(text, theme::env_pill(pill.env)),
        Span::raw(" "),
        Span::styled(format!(" {} ", cut_start(ns, ns_cells)), theme::ns_pill()),
    ];
    let right = right(&shape);
    let right_w: usize = right.iter().map(Span::width).sum();
    let mut spans = clip(left, width.saturating_sub(right_w + 1));
    let left_w: usize = spans.iter().map(Span::width).sum();
    spans.push(Span::raw(" ".repeat(width.saturating_sub(left_w + right_w).max(1))));
    spans.extend(right);
    Line::from(spans)
}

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
                        h("enter", if t.kind.is("", "nodes") { "pods" } else { "open" }),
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
            if t.what == TextKind::Config {
                hints.push(h("e", "edit"));
            }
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
        // Right after `enter` (or `/`): the latest of a priority goes
        // first, so it outlasts the write keys but not `/` or `enter`. On a
        // narrow bar it gives way; the title's › still says so.
        if let Some(c) = columns {
            let at = hints.iter().position(|x| x.key == "enter").or_else(|| hints.iter().position(|x| x.key == "/"));
            hints.insert(at.map_or(hints.len(), |i| i + 1), c);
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
