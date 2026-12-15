//! Drawing. Reads [`App`]; the only things it writes back are the scroll
//! position and page size, which depend on the terminal's size.

pub mod explain;
pub mod help;
pub mod logs;
pub mod overlay;
pub mod pulses;
pub mod table;
pub mod text;
pub mod theme;
pub mod xray;

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use crate::app::overlay::Overlay;
use crate::app::prompt::PromptKind;
use crate::app::{App, Flash, FlashLevel, HelmDoc, ProgressLine, ServerVersion, TableMode, TextKind, View};
use crate::feed::WatchHealth;

/// Top to bottom: header, prompt, the view, the breadcrumb, progress
/// (only while an action runs), a flash (only while one shows), the key
/// grid. Compact mode drops the header and the grid; fullscreen drops the
/// breadcrumb too.
pub fn draw(frame: &mut Frame, app: &mut App) {
    let fullscreen = app.fullscreen_now();
    let chrome = u16::from(!app.compact && !fullscreen);
    let prompt_h = u16::from(app.prompt.is_some());
    let crumbs_h = u16::from(!fullscreen);
    let progress_h = u16::from(!app.in_flight.is_empty());
    let flash_h = u16::from(app.flash.is_some());
    // The credential plugin's failure: stays until it works.
    let credentials_h = u16::from(credential_line(app).is_some());
    // The key grid: two rows, one on a narrow terminal.
    let keys_h = if chrome > 0 { grid_rows(app, frame.area().width) } else { 0 };
    let [header, prompt, body, crumbs, progress_area, credentials, flash, keys] = Layout::vertical([
        Constraint::Length(chrome),
        Constraint::Length(prompt_h),
        Constraint::Min(0),
        Constraint::Length(crumbs_h),
        Constraint::Length(progress_h),
        Constraint::Length(credentials_h),
        Constraint::Length(flash_h),
        Constraint::Length(keys_h),
    ])
    .areas(frame.area());
    if chrome > 0 {
        draw_header(frame, header, app);
    }
    if prompt_h > 0 {
        draw_prompt(frame, prompt, app);
    }
    let metrics = app.metrics_served();
    let (now, clock, forwards, scoped) = (app.now, app.clock, &app.forwards, app.namespace.as_deref());
    match app.views.last_mut() {
        Some(View::Table(t)) => {
            let page = table::draw(frame.buffer_mut(), body, t, now, clock, forwards, scoped);
            app.page = page;
        }
        Some(View::Text(t)) => text::draw(frame.buffer_mut(), body, t),
        Some(View::Logs(l)) => logs::draw(frame.buffer_mut(), body, l),
        Some(View::Explain(e)) => explain::draw(frame.buffer_mut(), body, e),
        Some(View::Xray(x)) => xray::draw(frame.buffer_mut(), body, x),
        Some(View::Pulses(p)) => pulses::draw(frame.buffer_mut(), body, p, now, metrics, &app.registry),
        None => {
            if let Some(name) = app.waiting_for() {
                let line = Line::styled(crate::app::waiting_text(name), theme::label());
                frame.render_widget(line, Rect { height: body.height.min(1), ..body });
            }
        }
    }
    draw_suggestions(frame, body, app);
    if crumbs_h > 0 {
        draw_crumbs(frame, crumbs, app);
    }
    if let Some(p) = app.progress() {
        draw_progress(frame, progress_area, &p);
    }
    if let Some(line) = credential_line(app) {
        let text = format!(" {} {line}", FlashLevel::Error.marker());
        frame.render_widget(Line::styled(text, theme::error()), credentials);
    }
    if let Some(f) = &app.flash {
        draw_flash(frame, flash, f);
    }
    if chrome > 0 {
        draw_keys(frame, keys, app);
    }
    if let Some(o) = &app.overlay {
        let sections = if matches!(o, Overlay::Help) { help::sections(app) } else { Vec::new() };
        overlay::draw(frame, o, &sections, &app.help, &app.help_scroll, app.newer_release.as_deref());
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
    /// The credential plugin fails: nothing is asked of the cluster until
    /// it works.
    NoCredentials,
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
    // The credential plugin fails: every request fails with it, whatever
    // the watches make of that.
    if credential_line(app).is_some() {
        return Connection::NoCredentials;
    }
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
    /// How far the alias and the namespace may be cut, see [`share`].
    cut: u8,
}

/// How far the alias is cut first…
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
/// the alias is cut from the left; then `⇄ N` goes, the reconnect age
/// goes, and
/// the namespace and the alias are cut further (see [`share`]). The
/// connection symbol and `READONLY` are never cut: whatever is still too
/// wide comes off the left zone's end. Measured in cells.
fn header_line(app: &App, width: usize) -> Line<'static> {
    use crate::model::identity::{self, short_name};
    let alias = identity::alias(&app.info.context, &app.settings);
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
    let new =
        |name: &str| !name.is_empty() && !name.eq_ignore_ascii_case(&alias) && !name.eq_ignore_ascii_case(&ctx_short);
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
            (Connection::Unreachable, false) | (Connection::NoCredentials, false) => Span::styled("✗", theme::error()),
            (Connection::NoCredentials, true) => Span::styled("✗ can't connect", theme::error()),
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
    // The left zone's cells besides the alias and the namespace: the
    // pills' padding and the cell between them.
    let left_rest = 2 + 1 + 2;
    let (alias_w, ns_w) = (alias.width(), ns.width());

    let steps: [fn(&mut Shape); 12] = [
        |_| {},
        |s| s.k8s = false,
        |s| s.cluster = false,
        |s| s.user = false,
        |s| s.pf_errors = false,
        |s| s.words = false,
        |s| s.cut = 1,
        |s| s.pf = false,
        |s| s.age = false,
        |s| s.cut = 2,
        |s| s.cut = 3,
        |s| s.cut = 4,
    ];
    let mut shape =
        Shape { k8s: true, cluster: true, user: true, pf_errors: true, pf: true, words: true, age: true, cut: 0 };
    let mut fit = None;
    for step in steps {
        step(&mut shape);
        let right_w: usize = right(&shape).iter().map(Span::width).sum();
        // At least one cell between the zones.
        let budget = width.saturating_sub(left_rest + 1 + right_w);
        if let Some(cells) = share(budget, alias_w, ns_w, shape.cut) {
            fit = Some(cells);
            break;
        }
    }
    // Still too wide: everything at its last cut, and the left zone's
    // end clipped so the right zone stays whole.
    let (alias_cells, ns_cells) = fit.unwrap_or((alias_w.min(CUT_LAST), ns_w.min(CUT_LAST)));
    let left = vec![
        Span::styled(format!(" {} ", cut_start(&alias, alias_cells)), theme::context_pill()),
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
    let mut spans = vec![Span::styled(sigil, theme::key()), Span::styled(p.input.clone(), theme::value())];
    if p.kind == PromptKind::Command {
        spans.push(Span::styled(p.ghost(), theme::ghost()));
    }
    frame.render_widget(Line::from(spans), area);
    let x = area.x + 2 + p.input.chars().count() as u16;
    frame.set_cursor_position(Position::new(x.min(area.right().saturating_sub(1)), area.y));
}

/// The suggestions, in a box over the top rows of `body` (the area under
/// the prompt line, so never on it or off the screen). It shrinks with the
/// room: a row each, borders included.
fn draw_suggestions(frame: &mut Frame, body: Rect, app: &App) {
    let Some(p) = &app.prompt else { return };
    if p.suggestions.is_empty() || body.height < 3 || body.width < 12 {
        return;
    }
    let rows = p.suggestions.len().min(body.height as usize - 2);
    let width = body.width.min(60);
    let area = Rect { x: body.x, y: body.y, width, height: rows as u16 + 2 };
    frame.render_widget(Clear, area);
    let block = Block::bordered().border_style(theme::border());
    let inner = block.inner(area);
    frame.render_widget(block, area);
    // Keep the highlight in view when the list is cut short.
    let first = p.pick.map_or(0, |i| (i + 1).saturating_sub(rows));
    for (row, (i, s)) in p.suggestions.iter().enumerate().skip(first).take(rows).enumerate() {
        let picked = p.pick == Some(i);
        let (name, hint, tag) = if picked {
            (theme::selected(), theme::selected(), theme::selected())
        } else {
            (theme::value(), theme::ghost(), theme::ghost())
        };
        let tag_text = s.tag.label();
        let room = (inner.width as usize).saturating_sub(tag_text.len() + 2);
        let marker = if picked { "▸ " } else { "  " };
        let mut left = vec![Span::styled(format!("{marker}{}", s.name), name)];
        if !s.hint.is_empty() {
            left.push(Span::styled(format!("  {}", s.hint), hint));
        }
        let left = cut_right(Line::from(left), room);
        let pad = (inner.width as usize).saturating_sub(left.width() + tag_text.len() + 1);
        let mut spans = left.spans;
        spans.push(Span::styled(" ".repeat(pad), name));
        spans.push(Span::styled(format!("{tag_text} "), tag));
        let at = Rect { y: inner.y + row as u16, height: 1, ..inner };
        frame.render_widget(Line::from(spans).style(if picked { theme::selected() } else { Style::new() }), at);
    }
}

/// A line too wide for `width` loses its end, with an ellipsis.
fn cut_right(line: Line<'static>, width: usize) -> Line<'static> {
    if line.width() <= width || width == 0 {
        return line;
    }
    let mut room = width - 1;
    let mut spans = Vec::new();
    for span in line.spans {
        let mut text = String::new();
        for c in span.content.chars() {
            let w = c.width().unwrap_or(0);
            if w > room {
                room = 0;
                break;
            }
            room -= w;
            text.push(c);
        }
        let done = room == 0;
        spans.push(Span::styled(text, span.style));
        if done {
            break;
        }
    }
    spans.push(Span::raw("…"));
    Line::from(spans)
}

/// The namespace keys, when they apply: "<0> all <1> shop <2> default".
fn namespace_keys(app: &App) -> Option<Line<'static>> {
    match app.top() {
        // Pulses switch their scope as a table does.
        Some(View::Pulses(_)) if app.prompt.is_none() => {}
        Some(View::Table(t))
            if t.mode == TableMode::Resource && t.kind.namespaced && t.parent.is_none() && app.prompt.is_none() => {}
        _ => return None,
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

/// The current context's credential plugin failure, while it lasts: what
/// to run (`aws sso login …`) or what the plugin said.
fn credential_line(app: &App) -> Option<&str> {
    app.credentials.as_ref().filter(|c| c.context == app.info.context).map(|c| c.line.as_str())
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

/// A key in the grid (or the one-line bar). On the one-line bar
/// `priority` 0 is never dropped and higher drops first; in the grid it
/// ranks the key's column (see [`place`]).
#[derive(Debug, Clone, PartialEq)]
struct Hint {
    key: String,
    what: String,
    priority: u8,
    /// Changes the cluster: drawn in the error colour, gone in read-only
    /// mode.
    write: bool,
}

/// On the one-line bar: never dropped. In the grid: a column that
/// outranks the version.
const ALWAYS: u8 = 0;
const HIGH: u8 = 1;
const MEDIUM: u8 = 2;
const LOW: u8 = 3;
/// Dropped before everything else; `?` lists these keys too.
const LOWEST: u8 = 4;

fn hint(key: &str, what: &str, priority: u8) -> Hint {
    Hint { key: key.to_owned(), what: what.to_owned(), priority, write: false }
}

/// A key that changes the cluster.
fn write(key: &str, what: &str, priority: u8) -> Hint {
    Hint { write: true, ..hint(key, what, priority) }
}

impl Hint {
    /// On the one-line bar: " <key> what ".
    fn width(&self) -> usize {
        self.key.width() + self.what.width() + 5
    }

    /// In the grid: "<key> what".
    fn cell_width(&self) -> usize {
        self.key.width() + self.what.width() + 3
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

/// The grid's groups, left to right: move/find (0), look, change, help.
const LOOK: usize = 1;
const CHANGE: usize = 2;
const HELP: usize = 3;

/// Under this width the grid is always the single line.
const GRID_MIN_WIDTH: u16 = 60;

/// What stands in for the change group in read-only mode.
const READ_ONLY: &str = "read-only";

/// A column of the grid: one key over another (or over nothing), with
/// the rank it gives way by.
#[derive(Debug, Clone)]
struct Col {
    cells: Vec<Hint>,
    priority: u8,
}

/// A column of `cells`, ranked as given.
fn col(priority: u8, cells: impl IntoIterator<Item = Hint>) -> Col {
    Col { cells: cells.into_iter().collect(), priority }
}

/// `hints` two to a column, in order, each ranked by its best key.
fn pairs(hints: Vec<Hint>) -> Vec<Col> {
    hints.chunks(2).map(|c| col(c.iter().map(|h| h.priority).min().unwrap_or(ALWAYS), c.iter().cloned())).collect()
}

/// The keys valid in the view on top, grouped: move/find, look, change,
/// help. The first column of each group always shows; the look group's
/// follows the row under the cursor, the change group's leads with the
/// kind's own keys.
#[derive(Debug, Default)]
struct KeyGrid {
    /// Row one's keys while a prompt or an overlay has them (an overlay:
    /// none); row two then shows only the version.
    row_one: Option<Vec<Hint>>,
    groups: [Vec<Col>; 4],
    /// The cells the look group's first column takes whatever the row
    /// under the cursor puts there, so nothing else moves.
    slot: usize,
    /// Read-only, and every change key writes: `read-only` stands in the
    /// change group's place (its keys still set the width it takes).
    readonly: bool,
}

impl KeyGrid {
    /// Every key offered, in group order.
    fn hints(&self) -> impl Iterator<Item = &Hint> {
        let groups = self.row_one.is_none().then_some(&self.groups);
        self.row_one.iter().flatten().chain(
            groups
                .into_iter()
                .flat_map(|g| g.iter().enumerate())
                .filter(|(i, _)| !(self.readonly && *i == CHANGE))
                .flat_map(|(_, g)| g)
                .flat_map(|c| &c.cells),
        )
    }

    /// The one-line bar: `:` and `?` first, so a cut-short bar still points
    /// to help, and `q` last.
    fn line(&self) -> Vec<Hint> {
        if let Some(p) = &self.row_one {
            return p.clone();
        }
        let all: Vec<&Hint> = self.hints().collect();
        let pick = |keys: &[&str]| -> Vec<Hint> {
            all.iter().filter(|h| keys.contains(&h.key.as_str())).map(|h| (*h).clone()).collect()
        };
        let mut line = pick(&[":"]);
        // Short, as the line has always said it.
        line.extend(pick(&["?"]).into_iter().map(|h| Hint { what: "help".to_owned(), ..h }));
        line.extend(all.iter().filter(|h| ![":", "?", "q"].contains(&h.key.as_str())).map(|h| (*h).clone()));
        line.extend(pick(&["q"]));
        line
    }
}

/// The look group's first column, which follows the row under the cursor:
/// on a pod (or container) that has restarted `X explain` over `p prev
/// logs` (previous logs only exist after a restart), else `E events` over
/// `X explain`. Also the cells it takes either way.
fn look_slot(pods: bool, restarted: bool, explain: bool) -> Option<(Col, usize)> {
    // An event has no events and nothing to explain.
    if !explain {
        return None;
    }
    let ok = [hint("E", "events", LOW), hint("X", "explain", MEDIUM)];
    let bad = [hint("X", "explain", MEDIUM), hint("p", "prev logs", MEDIUM)];
    let variants = if pods { &[&ok, &bad][..] } else { &[&ok][..] };
    let width = variants.iter().flat_map(|v| v.iter()).map(Hint::cell_width).max().unwrap_or(0);
    Some((col(ALWAYS, if pods && restarted { bad } else { ok }), width))
}

/// A resource table's change group: the kind's first keys (the column
/// that follows the row), then `e edit` over `^d delete`, which outrank
/// the kind's other keys, then `^k kill`, the rarest.
fn change_cols(kk: help::KindKeys) -> Vec<Col> {
    let mut extras: Vec<Vec<Hint>> = Vec::new();
    if kk.drain {
        extras.push(vec![write("r", "drain", MEDIUM), write("u", "cordon", MEDIUM)]);
    }
    if kk.trigger {
        extras.push(vec![write("t", "trigger", MEDIUM)]);
    }
    if kk.argo_app {
        extras.push(vec![write("s", "sync", MEDIUM), write("r", "refresh", MEDIUM)]);
        extras.push(vec![write("t", "terminate", MEDIUM)]);
    }
    if kk.rollout {
        extras.extend(rollout_hints());
    }
    if kk.pvc {
        extras.push(vec![write("b", "browse", MEDIUM)]);
    }
    let mut workload = Vec::new();
    if kk.rollback {
        workload.push(write("^l", "rollback", MEDIUM));
    }
    if kk.scale {
        workload.push(write("s", "scale", MEDIUM));
    }
    if kk.restart {
        workload.push(write("r", "restart", MEDIUM));
    }
    extras.extend(workload.chunks(2).map(<[Hint]>::to_vec));
    let edit = col(HIGH, [write("e", "edit", HIGH), write("^d", "delete", HIGH)]);
    let mut cols = Vec::new();
    let mut extras = extras.into_iter();
    if let Some(first) = extras.next() {
        cols.push(col(ALWAYS, first));
    }
    cols.push(edit);
    cols.extend(extras.map(|e| col(MEDIUM, e)));
    if kk.kill {
        cols.push(col(LOW, [write("^k", "kill", LOW)]));
    }
    cols
}

/// An Argo Rollout's change keys, two to a column: the first column shows
/// first.
fn rollout_hints() -> [Vec<Hint>; 2] {
    [
        vec![write("p", "promote", MEDIUM), write("^p", "full promote", MEDIUM)],
        vec![write("a", "abort", MEDIUM), write("r", "retry", MEDIUM)],
    ]
}

fn key_grid(app: &App) -> KeyGrid {
    let h = |k: &str, w: &str| hint(k, w, HIGH);
    let mut g = KeyGrid::default();
    match app.prompt.as_ref().map(|p| p.kind) {
        Some(PromptKind::Command) => {
            g.row_one = Some(vec![
                h("enter", "run"),
                h("tab", "complete"),
                h("↑↓", "suggestions"),
                hint("esc", "cancel", ALWAYS),
            ]);
        }
        Some(PromptKind::Filter) => {
            g.row_one = Some(vec![h("enter", "keep"), hint("esc", "clear", ALWAYS), h("!x", "invert")]);
        }
        // An overlay shows its own keys: none of the view's under it.
        None if app.overlay.is_some() => g.row_one = Some(Vec::new()),
        None => {}
    }
    let [mv, look, change, help] = &mut g.groups;
    help.push(col(ALWAYS, [hint("?", "all keys", ALWAYS), hint("q", "quit", ALWAYS)]));
    let command = hint(":", "command", ALWAYS);
    match app.top() {
        Some(View::Table(t)) => {
            let (filtered, faults) = (t.model.filter().is_some(), t.model.faults_only());
            let labelled = t.label_filter.is_some();
            let esc = (filtered || labelled || faults || app.views.len() > 1).then_some(if filtered {
                "clear filter"
            } else if labelled {
                "clear labels"
            } else if faults {
                "clear faults"
            } else {
                "back"
            });
            // Refused, its rows are out of sight: no row keys.
            let refused = matches!(t.health, WatchHealth::Forbidden { .. });
            let enter = match &t.mode {
                _ if refused => None,
                TableMode::Contexts => Some("switch"),
                TableMode::Forwards
                | TableMode::AppHistory { .. }
                | TableMode::WorkloadHistory { .. }
                | TableMode::ReleaseHistory { .. } => None,
                TableMode::Releases => Some("history"),
                TableMode::Containers { .. } => Some("logs"),
                TableMode::AppResources { .. } => Some("open"),
                TableMode::Resource => Some(if t.kind.is("", "nodes") { "pods" } else { "open" }),
            };
            // `esc` beside `/`: with `^z`, they outrank the version.
            let mut rest = vec![h("/", "filter")];
            if let Some(e) = esc {
                rest.push(hint("esc", e, ALWAYS));
            }
            rest.push(hint("^z", "faults", ALWAYS));
            match t.hidden_cols {
                (true, true) => rest.push(h("←→", "columns")),
                (false, true) => rest.push(h("→", "more columns")),
                (true, false) => rest.push(h("←", "more columns")),
                (false, false) => {}
            }
            if t.mode == TableMode::Resource && !refused {
                if help::KindKeys::of(&t.kind).owner {
                    rest.push(hint("J", "owner", LOW));
                }
                rest.push(hint("space", "mark", LOWEST));
            }
            // Two revisions marked are compared.
            if matches!(t.mode, TableMode::ReleaseHistory { .. }) && !refused {
                rest.push(hint("space", "mark", MEDIUM));
            }
            match enter {
                Some(e) => mv.push(col(ALWAYS, [h("enter", e), command])),
                None => rest.insert(0, command),
            }
            mv.extend(pairs(rest));
            let restarted = t
                .model
                .column("RESTARTS")
                .and_then(|c| t.model.selected()?.cells.get(c))
                .and_then(|s| s.split_whitespace().next()?.parse::<u32>().ok())
                .is_some_and(|n| n > 0);
            match &t.mode {
                _ if refused => {}
                // The kubeconfig, not the cluster: only `--readonly` refuses it.
                TableMode::Contexts if !app.cli_readonly && !t.model.is_empty() => {
                    change.push(col(ALWAYS, [h("^d", "delete")]))
                }
                TableMode::Contexts => {}
                // Nothing in the cluster changes: read-only keeps it.
                TableMode::Forwards => change.push(col(ALWAYS, [h("^d", "stop")])),
                // Each row is its own object, of any kind: the keys that
                // look at it. Changes are made from its own table, but for
                // a Rollout's: the change group follows the row.
                TableMode::AppResources { .. } => {
                    look.extend([
                        col(ALWAYS, [h("X", "explain"), h("l", "logs")]),
                        col(HIGH, [hint("y", "yaml", HIGH), hint("d", "desc", HIGH)]),
                        col(HIGH, [hint("D", "drift", HIGH), hint("h", "history", MEDIUM)]),
                        col(MEDIUM, [hint("x", "xray", MEDIUM), hint("c", "copy", LOW)]),
                    ]);
                    if t.model.selected().is_some_and(|r| help::local_rollout(r)) {
                        let [first, second] = rollout_hints();
                        change.extend([col(ALWAYS, first), col(MEDIUM, second)]);
                    }
                }
                // A row is a deploy: its links, nothing else.
                TableMode::AppHistory { .. } => {
                    look.push(col(ALWAYS, [h("c", "compare link"), h("C", "commit link")]));
                }
                // A row is a revision: its images, nothing else.
                TableMode::WorkloadHistory { .. } => look.push(col(ALWAYS, [h("c", "copy images")])),
                // A row is a revision: its documents, and its number.
                TableMode::ReleaseHistory { .. } => look.extend([
                    col(ALWAYS, [h("m", "manifest"), h("v", "values")]),
                    col(HIGH, [h("n", "notes"), h("D", "compare")]),
                    col(MEDIUM, [hint("c", "copy revision", MEDIUM)]),
                ]),
                // A row is a release: its history.
                TableMode::Releases => look.push(col(ALWAYS, [h("h", "history"), hint("c", "copy", LOW)])),
                TableMode::Containers { .. } => {
                    let (slot, width) = look_slot(true, restarted, true).expect("explain is on");
                    g.slot = width;
                    look.extend([slot, col(HIGH, [hint("y", "yaml", HIGH), hint("c", "copy", LOW)])]);
                    if !app.readonly {
                        look.push(col(MEDIUM, [hint("s", "shell", MEDIUM)]));
                    }
                }
                TableMode::Resource => {
                    let kk = help::KindKeys::of(&t.kind);
                    if let Some((slot, width)) = look_slot(kk.pods, restarted, kk.explain) {
                        g.slot = width;
                        look.push(slot);
                    }
                    look.push(col(HIGH, [hint("y", "yaml", HIGH), hint("d", "desc", HIGH)]));
                    if kk.pods {
                        let mut logs = vec![hint("l", "logs", MEDIUM)];
                        if !app.readonly {
                            logs.push(hint("s", "shell", MEDIUM));
                        }
                        look.push(col(MEDIUM, logs));
                    }
                    let mut more = Vec::new();
                    if kk.forward {
                        more.push(hint("F", "forward", LOWEST));
                    }
                    if kk.events {
                        more.push(hint("F", "fullscreen", LOWEST));
                    }
                    if kk.history {
                        more.push(hint("h", "history", MEDIUM));
                    }
                    more.push(hint("c", "copy", LOW));
                    // Ranked by its best key: a history.
                    look.push(col(if kk.history { MEDIUM } else { LOW }, more));
                    if kk.xray {
                        look.push(col(MEDIUM, [hint("x", "xray", MEDIUM)]));
                    }
                    change.extend(change_cols(kk));
                }
            }
        }
        Some(View::Text(t)) => {
            let esc = if t.search.is_some() { "clear search" } else { "back" };
            mv.push(col(ALWAYS, [command, hint("esc", esc, ALWAYS)]));
            let mut find = vec![h("/", "search")];
            if t.search.is_some() {
                find.push(h("n/N", "next/prev"));
            }
            mv.push(col(HIGH, find));
            look.push(col(ALWAYS, [h("w", "wrap"), hint("F", "fullscreen", LOWEST)]));
            if let Some(hd) = &t.helm {
                // Read-only: nothing to edit; x and a only change how it shows.
                look.push(col(ALWAYS, [h("x", if hd.reveal { "mask" } else { "reveal" }), h("r", "re-read")]));
                if hd.doc == HelmDoc::Values {
                    look.push(col(HIGH, [h("a", if hd.computed { "user" } else { "computed" })]));
                }
            } else if t.what == TextKind::Drift {
                // Nothing to change: it is fetched again.
                look.push(col(ALWAYS, [h("r", "refresh")]));
            } else if !matches!(t.what, TextKind::WhatsNew | TextKind::CanI) {
                // The config file, not the cluster: read-only keeps it.
                let mut keys = vec![if t.what == TextKind::Config { h("e", "edit") } else { write("e", "edit", HIGH) }];
                if t.target.kind.is("", "secrets") && matches!(t.what, TextKind::Yaml { .. }) {
                    keys.push(h(
                        "x",
                        if matches!(t.what, TextKind::Yaml { reveal: true }) { "mask" } else { "reveal" },
                    ));
                }
                change.push(col(ALWAYS, keys));
            }
        }
        Some(View::Logs(l)) => {
            let esc = if l.filter.is_some() { "clear filter" } else { "back" };
            mv.extend([
                col(ALWAYS, [command, hint("esc", esc, ALWAYS)]),
                col(HIGH, [h("/", "filter"), hint("!", "warn+", MEDIUM)]),
                col(LOW, [hint("0–5", "window", LOW), hint("G", "newest", LOW)]),
            ]);
            if l.is_all() {
                mv.push(col(HIGH, [h("c", "container")]));
            }
            look.extend([
                col(ALWAYS, [h("f", "follow"), h("t", "timestamps")]),
                col(HIGH, [h("w", "wrap"), hint("F", "fullscreen", LOWEST)]),
                col(LOW, [hint("J", "json", LOW)]),
            ]);
        }
        Some(View::Explain(e)) => {
            let recent = e.selected_finding().is_some_and(|f| f.group == crate::model::explain::Group::Evidence);
            let previous = e.selected_finding().is_some_and(|f| f.opens_previous_logs());
            let enter = h(
                "enter",
                if recent {
                    "events"
                } else if previous {
                    "prev logs"
                } else {
                    "describe"
                },
            );
            mv.extend([col(ALWAYS, [enter, command]), col(ALWAYS, [hint("esc", "back", ALWAYS)])]);
            // An Application's `r` refreshes the app, as in its table
            // (read-only, it is the report's).
            let argo_app = e.target.kind.is("argoproj.io", "applications") && !app.readonly;
            // A Rollout's, as in its table: `r` retries it.
            let rollout = e.target.kind.is("argoproj.io", "rollouts") && !app.readonly;
            let mut wrap = vec![h("w", if e.wrap { "clip" } else { "wrap" })];
            if !argo_app && !rollout {
                wrap.push(hint("r", "refresh", LOW));
            }
            let mut last = vec![hint("F", "fullscreen", LOWEST)];
            if help::KindKeys::of(&e.target.kind).history {
                last.insert(0, hint("h", "history", MEDIUM));
            }
            // On a finding about one of an app's resources: its drift.
            if e.drift_evidence().is_some() {
                look.push(col(HIGH, [h("D", "drift")]));
            }
            look.extend([
                col(ALWAYS, [h("l", "logs"), hint("E", "events", LOW)]),
                col(HIGH, wrap),
                col(if last.len() > 1 { MEDIUM } else { LOWEST }, last),
            ]);
            if argo_app {
                change.extend([
                    col(ALWAYS, [write("s", "sync", MEDIUM), write("r", "refresh", MEDIUM)]),
                    col(MEDIUM, [write("t", "terminate", MEDIUM)]),
                ]);
            }
            if rollout {
                let [first, second] = rollout_hints();
                change.extend([col(ALWAYS, first), col(MEDIUM, second)]);
            }
        }
        Some(View::Xray(x)) => {
            let esc = if !x.filter.is_empty() {
                "clear filter"
            } else if x.faults {
                "clear faults"
            } else {
                "back"
            };
            mv.extend([
                col(ALWAYS, [h("enter", "open"), command]),
                col(ALWAYS, [h("space", "fold"), hint("esc", esc, ALWAYS)]),
                col(HIGH, [h("/", "filter"), hint("^z", "faults", ALWAYS)]),
            ]);
            look.extend([
                col(ALWAYS, [h("X", "explain"), h("l", "logs")]),
                col(HIGH, [hint("y", "yaml", HIGH), hint("d", "desc", HIGH)]),
                col(MEDIUM, [hint("r", "refresh", MEDIUM)]),
            ]);
        }
        Some(View::Pulses(_)) => {
            mv.extend([
                col(ALWAYS, [h("enter", "open"), command]),
                col(ALWAYS, [h("←→↑↓", "move"), hint("esc", "back", ALWAYS)]),
            ]);
            look.push(col(HIGH, [hint("r", "refresh", HIGH)]));
        }
        None => mv.push(col(ALWAYS, [command])),
    }
    let writes = |c: &Vec<Col>| c.iter().flat_map(|c| &c.cells).filter(|h| h.write).count();
    let all = change.iter().map(|c| c.cells.len()).sum::<usize>();
    if app.readonly && writes(change) > 0 {
        if writes(change) == all {
            g.readonly = true;
        } else {
            for c in change.iter_mut() {
                c.cells.retain(|h| !h.write);
            }
            change.retain(|c| !c.cells.is_empty());
        }
    }
    g
}

/// Every key `?` lists for the view on top, flat.
pub fn help_for(app: &App) -> Vec<(&'static str, &'static str)> {
    help::flat(app)
}

/// The grid laid out for a width: how many columns of each group show,
/// and whether the version does.
struct Placed {
    shown: [usize; 4],
    version: bool,
    /// The cells (with their gap) each column or version that didn't fit
    /// would have needed.
    refused: Vec<usize>,
}

impl KeyGrid {
    fn col_width(&self, group: usize, at: usize) -> usize {
        let w = self.groups[group][at].cells.iter().map(Hint::cell_width).max().unwrap_or(0);
        if group == LOOK && at == 0 { w.max(self.slot) } else { w }
    }

    fn group_width(&self, group: usize, shown: usize) -> usize {
        let w = (0..shown).map(|c| self.col_width(group, c)).sum::<usize>() + 2 * shown.saturating_sub(1);
        if self.readonly && group == CHANGE { w.max(READ_ONLY.width()) } else { w }
    }

    /// The cells the grid takes: a leading space, the shown groups, ` │ `
    /// between them.
    fn width(&self, shown: &[usize; 4]) -> usize {
        let groups: Vec<usize> = (0..4).filter(|&g| shown[g] > 0).collect();
        1 + groups.iter().map(|&g| self.group_width(g, shown[g])).sum::<usize>() + 3 * groups.len().saturating_sub(1)
    }

    /// Every group's first column and help: what the grid can't do without.
    fn base(&self) -> [usize; 4] {
        std::array::from_fn(|g| usize::from(!self.groups[g].is_empty()))
    }
}

/// Two cells, then the version flush right.
fn version_room(version: &Line) -> usize {
    version.width() + 2
}

/// The version at the bottom right: `v0.13.0`, or with a newer release out
/// `v0.13.0 → v0.14.0`, dim but for the new one, in the accent.
fn version_line(app: &App) -> Line<'static> {
    let current = format!("v{}", overlay::version());
    match &app.newer_release {
        Some(newer) => Line::from(vec![
            Span::styled(format!("{current} → "), theme::label()),
            Span::styled(newer.clone(), theme::live()),
        ]),
        None => Line::from(Span::styled(current, theme::label())),
    }
}

/// Each group's first column and help always show. Then columns are added
/// while they fit, the best ranked first (a tie: the leftmost group), each
/// group's from the left, so they give way from the right; the version
/// ranks after the `ALWAYS` columns. A column that doesn't fit closes its
/// group, and the next best is tried: what's left over is narrower than
/// anything refused, and sits before the version.
fn place(g: &KeyGrid, width: usize, version: &Line) -> Placed {
    let mut p = Placed { shown: g.base(), version: false, refused: Vec::new() };
    let mut closed = [false; 4];
    let mut version_tried = false;
    loop {
        // (priority, after the ALWAYS columns, group); `None`: the version.
        let next = (0..4)
            .filter(|&i| !closed[i] && p.shown[i] > 0 && p.shown[i] < g.groups[i].len())
            // Help shows its first column only, but for one that must show.
            .filter(|&i| i != HELP || g.groups[i][p.shown[i]].priority == ALWAYS)
            .map(|i| ((g.groups[i][p.shown[i]].priority, 0, i), Some(i)))
            .chain((!version_tried).then_some(((ALWAYS, 1, 0), None)))
            .min_by_key(|(rank, _)| *rank);
        let Some((_, pick)) = next else { break };
        let used = g.width(&p.shown) + if p.version { version_room(version) } else { 0 };
        match pick {
            Some(i) => {
                let need = g.col_width(i, p.shown[i]) + 2;
                if used + need <= width {
                    p.shown[i] += 1;
                } else {
                    closed[i] = true;
                    p.refused.push(need);
                }
            }
            None => {
                version_tried = true;
                if used + version_room(version) <= width {
                    p.version = true;
                } else {
                    p.refused.push(version_room(version));
                }
            }
        }
    }
    p
}

/// The grid's two rows; the version at the bottom right.
fn grid_lines(g: &KeyGrid, width: usize, version: &Line<'static>) -> [Line<'static>; 2] {
    let placed = place(g, width, version);
    let shown: Vec<usize> = (0..4).filter(|&i| placed.shown[i] > 0).collect();
    let rows = [0, 1].map(|row| {
        let mut spans = vec![Span::raw(" ")];
        for (at, &group) in shown.iter().enumerate() {
            if at > 0 {
                spans.push(Span::styled(" │ ", theme::border()));
            }
            let n = placed.shown[group];
            if g.readonly && group == CHANGE {
                let text = if row == 0 { READ_ONLY } else { "" };
                spans.push(Span::styled(text, theme::label()));
                spans.push(Span::raw(" ".repeat(g.group_width(group, n) - text.width())));
                continue;
            }
            for c in 0..n {
                if c > 0 {
                    spans.push(Span::raw("  "));
                }
                let used = match g.groups[group][c].cells.get(row) {
                    Some(h) => {
                        // Red says it changes the cluster, nothing else.
                        let (key, what) =
                            if h.write { (theme::error(), theme::error()) } else { (theme::key(), theme::label()) };
                        spans.push(Span::styled(format!("<{}>", h.key), key));
                        spans.push(Span::styled(format!(" {}", h.what), what));
                        h.cell_width()
                    }
                    None => 0,
                };
                spans.push(Span::raw(" ".repeat(g.col_width(group, c) - used)));
            }
        }
        Line::from(spans)
    });
    let [top, mut bottom] = rows;
    if placed.version {
        let pad = width.saturating_sub(g.width(&placed.shown) + version.width());
        bottom.spans.push(Span::raw(" ".repeat(pad)));
        bottom.spans.extend(version.spans.iter().cloned());
    }
    [top, bottom]
}

/// " <key> what " after another, as the one-line bar draws them.
fn hint_line(hints: Vec<Hint>) -> Line<'static> {
    let mut spans = Vec::with_capacity(hints.len() * 2);
    for Hint { key, what, .. } in hints {
        spans.push(Span::styled(format!(" <{key}>"), theme::key()));
        spans.push(Span::styled(format!(" {what} "), theme::label()));
    }
    Line::from(spans)
}

/// `line` with the version at its right end, when there's room.
fn with_version(mut line: Line<'static>, width: usize, version: &Line<'static>) -> Line<'static> {
    let used = line.width();
    if used + version.width() < width {
        let pad = width - used - version.width();
        line.spans.push(Span::raw(" ".repeat(pad)));
        line.spans.extend(version.spans.iter().cloned());
    }
    line
}

/// The grid's rows at `width`: two, or one (the single line) when even
/// each group's first column and help don't fit.
fn grid_rows(app: &App, width: u16) -> u16 {
    let g = key_grid(app);
    if width < GRID_MIN_WIDTH || g.width(&g.base()) > width as usize { 1 } else { 2 }
}

/// The key grid: two rows, or one line on a narrow terminal (one row
/// high). With a prompt or an overlay open, row one has its keys and row
/// two only the version.
fn draw_keys(frame: &mut Frame, area: Rect, app: &App) {
    let g = key_grid(app);
    let width = area.width as usize;
    let version = version_line(app);
    let row = |y: u16| Rect { y: area.y + y, height: 1, ..area };
    if area.height < 2 {
        frame.render_widget(with_version(hint_line(fit_hints(g.line(), width)), width, &version), area);
        return;
    }
    if let Some(p) = &g.row_one {
        frame.render_widget(hint_line(fit_hints(p.clone(), width)), row(0));
        frame.render_widget(with_version(Line::default(), width, &version), row(1));
        return;
    }
    let [top, bottom] = grid_lines(&g, width, &version);
    frame.render_widget(top, row(0));
    frame.render_widget(bottom, row(1));
}

#[cfg(test)]
mod tests;
