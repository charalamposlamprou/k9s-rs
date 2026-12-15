//! The resource table. Drawn straight into the buffer, and only the rows
//! that fit, from cells formatted when the watch delivered them: a frame
//! costs the same with 50 rows or 5,000, and allocates nothing per row.

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Widget, Wrap};
use unicode_width::UnicodeWidthStr;

use super::theme;
use crate::app::{TableMode, TableView};
use crate::feed::WatchHealth;
use crate::model::age::{self, AgeBuf};
use crate::model::columns::{self, ColKind};
use crate::model::ports::{ForwardInfo, ForwardState};
use crate::model::quantity;
use crate::model::row::{Health, Row};
use crate::model::table::{SortKey, TableModel};

/// Space between columns.
const GAP: u16 = 2;
/// NAME shrinks with the other columns down to this…
const NAME_FLOOR: u16 = 32;
/// …and, as a last resort, down to this.
const MIN_NAME: u16 = 20;
/// In the picker, the column before CONTEXT that marks the current
/// context (and, in the namespaces table, before NAME that marks the
/// scoped namespace; in an app's history, the deploy it is synced to): ` ● `.
const LEAD: u16 = 3;
/// In the picker, FULL NAME shrinks down to this before it goes.
const FULL_NAME_MIN: u16 = 12;
/// After the name of a pod or service a port-forward reaches…
const FORWARDED: &str = " ⇄";
/// …and when one of those forwards fails: the `!` says so without colour.
const FORWARD_FAILING: &str = " ⇄!";

/// (header, width, kind, sort key, cell index or None for NAMESPACE/NAME, optional)
type Col<'a> = (&'a str, u16, ColKind, SortKey, Option<usize>, bool);

/// Draws `view` and returns how many rows fit, for paging.
///
/// `now` is for ages; `clock` for which rows changed recently (none
/// before the first tick or rows); `forwards` to mark the pods and
/// services they reach.
pub fn draw(
    buf: &mut Buffer,
    area: Rect,
    view: &mut TableView,
    now: i64,
    clock: Option<Instant>,
    forwards: &[ForwardInfo],
    scoped: Option<&str>,
) -> usize {
    // Rows below the border and the header line.
    let height = area.height.saturating_sub(3) as usize;
    let offset = view.model.scroll(height);
    let model = &view.model;
    let narrowed = model.filter().is_some() || model.faults_only();
    let refused = matches!(view.health, WatchHealth::Forbidden { .. });
    let count = match (model.loaded(), narrowed) {
        // Final, not loading: and rows from before are out of sight.
        _ if refused => "no access".to_owned(),
        (false, _) => "…".to_owned(),
        (true, true) => format!("{}/{}", model.len(), model.total()),
        (true, false) => model.len().to_string(),
    };
    let marked = model.marked_count();
    let inner = Block::bordered().inner(area);
    // One column for the mark, only while something is marked.
    let gutter = u16::from(marked > 0);
    let picker = view.mode == TableMode::Contexts;
    // The namespaces table marks the namespace the app is scoped to, in
    // the same lead; `scoped` is app state, so it is matched as drawn.
    let namespaces = view.mode == TableMode::Resource && view.kind.is("", "namespaces");
    // A history marks the deploy an app is synced to, or the revision a
    // workload or release runs, the same way.
    let history = view.mode.is_history();
    let lead = if picker || namespaces || history { LEAD } else { 0 };
    let body = Rect { x: inner.x + gutter + lead, width: inner.width.saturating_sub(gutter + lead), ..inner };

    let show_ns = view.shows_namespace();
    let sort = model.sort();
    let forward_mark = forward_marks(view, forwards);
    // NAME is as wide as a marked name with its mark, so the mark never
    // takes the name's place.
    let marked_name = match &forward_mark {
        Some(mark) => model.rows().iter().filter_map(|r| Some(r.name.width() + mark(r)?.width())).max().unwrap_or(0),
        None => 0,
    };
    // An event's name is a generated id: OBJECT says what it is about. A
    // deploy's or revision's is its REVISION, shown there.
    let hide_name = (view.mode == TableMode::Resource && view.kind.is("", "events")) || view.mode.is_history();
    let (layout, cut, col_offset, hidden) = if picker {
        (picker_layout(model, body.width), Vec::new(), 0, (false, false))
    } else {
        fit_columns(model, &view.mode, body.width, show_ns, view.col_offset, marked_name, hide_name)
    };
    view.col_offset = col_offset;
    view.hidden_cols = hidden;
    // NAME's place: after NAMESPACE, and after an app's resources' KIND.
    let name_col = layout.iter().position(|c| c.3 == SortKey::Name).unwrap_or(0);

    let mut age_buf = AgeBuf::default();
    let mut restart_buf = String::new();
    let mut metric_buf = String::new();
    let mut op_buf = String::new();
    // The cell that flashes for a changed row: NAME, or with NAME hidden
    // (events) the first column in sight.
    let flash_col = if layout.get(name_col).is_some_and(|c| c.1 == 0) {
        layout.iter().position(|c| c.1 > 0).unwrap_or(name_col)
    } else {
        name_col
    };
    let mut title = vec![
        Span::styled(format!(" {}", view.base_title()), theme::title()),
        Span::styled(format!("[{count}]"), theme::count()),
    ];
    // Columns scrolled out of sight: ‹ on the left, › on the right.
    let arrows = format!("{}{}", if hidden.0 { "‹" } else { "" }, if hidden.1 { "›" } else { "" });
    title.push(Span::styled(format!("{}{arrows} ", if arrows.is_empty() { "" } else { " " }), theme::count()));
    // A sort on a column that is out of sight still shows.
    if let Some((name, ..)) = layout.iter().find(|c| c.3 == sort.key && c.1 == 0) {
        let arrow = if sort.desc { "↓" } else { "↑" };
        title.push(Span::styled(format!("{arrow}{} ", name.to_lowercase()), theme::sort_arrow()));
    }
    // An app's history names its app, whatever it was opened from.
    let parent = match &view.mode {
        TableMode::AppHistory { app } => Some(&app.name),
        _ => view.parent.as_ref(),
    };
    if let Some(p) = parent {
        title.push(Span::styled(format!("{p} "), theme::label()));
    }
    if marked > 0 {
        title.push(Span::styled(format!("[{marked} marked] "), theme::marker()));
    }
    if model.faults_only() {
        title.push(Span::styled("[faults] ", theme::warn()));
    }
    if let Some(l) = &view.label_filter {
        title.push(Span::styled(format!("<-l {l}> "), theme::filter()));
    }
    if let Some(f) = model.filter() {
        title.push(Span::styled(format!("</{}> ", f.raw), theme::filter()));
    }
    // Rows stay up while the watch retries, so say they may be stale.
    let reconnecting = matches!(view.health, WatchHealth::Reconnecting { .. });
    if let WatchHealth::Reconnecting { since, .. } = &view.health {
        title.push(Span::styled(format!("⟳ reconnecting {} ", age::format(*since, now, &mut age_buf)), theme::warn()));
    }
    let title = Line::from(title);
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(theme::border()).title(title);
    block.render(area, buf);
    if inner.height == 0 || inner.width == 0 {
        return 0;
    }
    // Header.
    let mut x = body.x;
    for (name, w, kind, key, _, _) in &layout {
        if *w == 0 {
            continue;
        }
        let w = (*w).min(body.right().saturating_sub(x));
        if w == 0 {
            break;
        }
        let arrow = if sort.key == *key { if sort.desc { "↓" } else { "↑" } } else { "" };
        let (style, arrow_style) = (theme::header(), theme::sort_arrow());
        let label_w = name.len() as u16 + arrow.chars().count() as u16;
        let start = if kind.right() { x + w.saturating_sub(label_w) } else { x };
        // A cut column's header is cut the same way.
        let label: std::borrow::Cow<str> = if cut.contains(name) && name.chars().count() > w as usize && w > 1 {
            format!("{}…", name.chars().take(w as usize - 1).collect::<String>()).into()
        } else {
            (*name).into()
        };
        let (end, _) = buf.set_stringn(start, body.y, label, w as usize, style);
        buf.set_stringn(end, body.y, arrow, (x + w).saturating_sub(end) as usize, arrow_style);
        x += w + GAP;
    }

    let cursor = model.cursor();
    if let WatchHealth::Forbidden { message } = &view.health {
        // Nothing to show, and nothing to retry about: say what was refused.
        if body.height > 1 {
            let refused = format!("no access: list {}", where_(view, "all namespaces"));
            buf.set_stringn(body.x, body.y + 1, refused, body.width as usize, theme::error());
        }
        // The server's reason, wrapped over the rows left: its end (the
        // namespace, the API group) is what says what to ask for.
        if body.height > 2 && !message.trim().is_empty() {
            let dim = theme::label().add_modifier(Modifier::DIM);
            let rest = Rect { y: body.y + 2, height: body.height - 2, ..body };
            Paragraph::new(message.trim()).style(dim).wrap(Wrap { trim: true }).render(rest, buf);
        }
        return height;
    }
    if let (WatchHealth::Reconnecting { error, .. }, true) = (&view.health, model.is_empty()) {
        if body.height > 1 {
            buf.set_stringn(body.x, body.y + 1, error, body.width as usize, theme::error());
        }
    } else if !model.loaded() && body.height > 1 {
        let secs = match (clock, view.opened) {
            (Some(now), Some(opened)) => now.saturating_duration_since(opened).as_secs(),
            _ => 0,
        };
        let text = format!("loading {}… {secs}s", plural(view));
        let rows = body.height - 1;
        let w = (text.chars().count() as u16).min(body.width);
        let x = body.x + (body.width - w) / 2;
        let y = body.y + 1 + (rows - 1) / 2;
        buf.set_stringn(x, y, text, w as usize, theme::label().add_modifier(Modifier::DIM));
    } else if picker && model.is_empty() && model.filter().is_none() && body.height > 1 {
        // Nothing to pick from: why, and how to add a context.
        let why = view.note.as_deref().unwrap_or("no contexts");
        buf.set_stringn(body.x, body.y + 1, why, body.width as usize, theme::warn());
        if body.height > 2 {
            let how = format!("add one with: {}", crate::cluster::kube::ADD_CONTEXT);
            buf.set_stringn(body.x, body.y + 2, how, body.width as usize, theme::label().add_modifier(Modifier::DIM));
        }
    } else if model.loaded() && model.is_empty() && body.height > 1 {
        let what = match (model.filter().is_some() || view.label_filter.is_some(), model.faults_only()) {
            (true, _) => "nothing matches the filter".to_owned(),
            (false, true) => "no faults".to_owned(),
            // A drill-down lists what belongs to its parent, not the namespace.
            (false, false) => match &view.parent {
                _ if matches!(view.mode, TableMode::AppHistory { .. }) => "no deploys recorded yet".to_owned(),
                _ if view.mode.is_history() => "no revisions found".to_owned(),
                _ if view.mode == TableMode::Releases => format!("no {}", where_(view, "any namespace")),
                Some(p) => format!("no {} for {p}", plural(view)),
                None => format!("no {}", where_(view, "any namespace")),
            },
        };
        buf.set_stringn(body.x, body.y + 1, what, body.width as usize, theme::label());
    }
    for (line, pos) in (offset..model.len().min(offset + height)).enumerate() {
        let Some(row) = model.row(pos) else { break };
        let y = body.y + 1 + line as u16;
        let selected = pos == cursor;
        // The cursor row keeps its health colour, on a tint.
        // A restart in the last RECENT_RESTART warns, though the row is
        // healthy: drawn only, so `row.health` (and the faults filter) stay.
        let restarted = row.last_restart();
        let health = match restarted {
            Some(t) if row.health == Health::Ok && now - t < crate::model::pod_status::RECENT_RESTART => Health::Warn,
            _ => row.health,
        };
        let mut style = if selected { theme::cursor(health) } else { theme::health(health) };
        if reconnecting {
            // Dimmed, but a selection keeps its colors.
            style =
                if selected { style.add_modifier(Modifier::DIM) } else { theme::label().add_modifier(Modifier::DIM) };
        }
        // While reconnecting, the bar and the mark dim with the row.
        let dim = |s: ratatui::style::Style| if reconnecting { s.add_modifier(Modifier::DIM) } else { s };
        if selected {
            buf.set_style(Rect::new(inner.x, y, inner.width, 1), style);
            // The bar takes the left border's place on the cursor row, so
            // it costs no column; a mark keeps its own gutter next to it.
            buf.set_string(area.x, y, "▌", dim(theme::cursor_bar()));
        }
        if model.is_marked(row) {
            let mark = if selected { dim(theme::cursor_tint(theme::marker())) } else { theme::marker() };
            buf.set_string(inner.x, y, "●", mark);
        }
        // The current context (picker), namespace or deploy: marked in the lead, and bold. A
        // history's is `◆`, so it never reads as a mark (`●`, in the gutter).
        if ((picker || history) && row.current) || (namespaces && scoped == Some(row.name.as_str())) {
            if inner.width > gutter + 1 {
                let mark = if selected { dim(theme::cursor_tint(theme::marker())) } else { theme::marker() };
                buf.set_string(body.x - LEAD + 1, y, if history { "◆" } else { "●" }, mark);
            }
            style = style.add_modifier(Modifier::BOLD);
        }
        let name_style =
            if clock.is_some_and(|c| model.recent(&row.key, c)) { style.patch(theme::changed()) } else { style };
        let mut x = body.x;
        for (i, (name, w, kind, key, cell, _)) in layout.iter().enumerate() {
            if *w == 0 {
                continue;
            }
            let w = (*w).min(body.right().saturating_sub(x));
            if w == 0 {
                break;
            }
            let text: &str = match cell {
                None if *key == SortKey::Namespace => &row.namespace,
                None => &row.name,
                Some(c) if *kind == ColKind::Age => {
                    let creation = model.columns.columns[*c].is_creation();
                    match row.time(*c, creation) {
                        Some(t) => age::format(t, now, &mut age_buf),
                        None if creation => "",
                        // A time the row says it doesn't know (a Helm record that didn't decode).
                        None if row.cells.get(*c).is_some_and(|s| s == "-") => "-",
                        None => "<none>",
                    }
                }
                Some(c) if *kind == ColKind::Op => {
                    match columns::split_op(row.cells.get(*c).map_or("", String::as_str)) {
                        Some((phase, t)) => {
                            op_buf.clear();
                            op_buf.push_str(phase);
                            op_buf.push(' ');
                            op_buf.push_str(age::format(t, now, &mut age_buf));
                            &op_buf
                        }
                        None => "-",
                    }
                }
                Some(_) if kind.is_metric() => {
                    metric_buf.clear();
                    match model.metric(row, *kind) {
                        Some(v) => match kind {
                            ColKind::Cpu => quantity::write_cpu(&mut metric_buf, v),
                            ColKind::Mem => quantity::write_mem(&mut metric_buf, v),
                            _ => quantity::write_percent(&mut metric_buf, v),
                        },
                        None => metric_buf.push('-'),
                    }
                    &metric_buf
                }
                Some(c) if *name == "RESTARTS" => {
                    let count = row.cells.get(*c).map_or("", String::as_str);
                    match restarted.filter(|_| !count.is_empty()) {
                        Some(t) => {
                            restart_buf.clear();
                            restart_buf.push_str(count);
                            restart_buf.push_str(" (");
                            restart_buf.push_str(age::format(t, now, &mut age_buf));
                            restart_buf.push_str(" ago)");
                            &restart_buf
                        }
                        None => count,
                    }
                }
                Some(c) => row.cells.get(*c).map_or("", String::as_str),
            };
            let start = if kind.right() { x + w.saturating_sub(text.chars().count() as u16) } else { x };
            let style = if i == flash_col { name_style } else { style };
            if picker {
                // A pair's marker is a note, not data: dim, like FULL NAME.
                let style = if *name == "FROM" { style.add_modifier(Modifier::DIM) } else { style };
                picker_cell(buf, (x, y, w), row, *cell, i + 1 == layout.len(), style);
                x += w + GAP;
                continue;
            }
            let room = (x + w - start) as usize;
            let mark = match &forward_mark {
                Some(mark) if cell.is_none() && i == name_col => mark(row),
                _ => None,
            };
            if let Some(mark) = mark {
                // The name, cut with `…` to what the mark leaves, then the mark.
                let name_room = room.saturating_sub(mark.width());
                let end = if text.width() > name_room && name_room > 0 {
                    let mut head = String::new();
                    let mut left = name_room - 1;
                    for c in text.chars() {
                        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
                        if cw > left {
                            break;
                        }
                        left -= cw;
                        head.push(c);
                    }
                    head.push('…');
                    buf.set_stringn(start, y, head, name_room, style).0
                } else {
                    buf.set_stringn(start, y, text, name_room, style).0
                };
                let mut mark_style = if mark == FORWARD_FAILING { theme::warn() } else { theme::marker() };
                if selected {
                    mark_style = dim(theme::cursor_tint(mark_style));
                } else if reconnecting {
                    mark_style = mark_style.add_modifier(Modifier::DIM);
                }
                buf.set_stringn(end, y, mark, (x + w).saturating_sub(end) as usize, mark_style);
            } else if cut.contains(&layout[i].0) && text.chars().count() > room && room > 0 {
                let head: String = text.chars().take(room - 1).collect();
                buf.set_stringn(start, y, format!("{head}…"), room, style);
            } else {
                buf.set_stringn(start, y, text, room, style);
            }
            x += w + GAP;
        }
    }
    height
}

/// The columns of a resource table, fitted to `width`: (columns, headers
/// of the columns cut to the space left, column offset, hidden on the
/// left/right).
fn fit_columns<'a>(
    model: &'a TableModel,
    mode: &TableMode,
    width: u16,
    show_ns: bool,
    want_offset: usize,
    marked_name: usize,
    hide_name: bool,
) -> (Vec<Col<'a>>, Vec<&'a str>, usize, (bool, bool)) {
    let cols = &model.columns.columns;
    let widths = model.widths();
    let mut layout: Vec<Col> = Vec::with_capacity(cols.len() + 2);
    let col = |i: usize, c: &'a columns::Column| {
        (c.name.as_str(), widths[i + 2] as u16, c.kind, SortKey::Column(i), Some(i), c.optional)
    };
    // An app's resources are of any kind: KIND leads, pinned with NAME.
    let lead = usize::from(matches!(mode, TableMode::AppResources { .. }) && !cols.is_empty());
    layout.extend(cols[..lead].iter().enumerate().map(|(i, c)| col(i, c)));
    if show_ns {
        layout.push(("NAMESPACE", widths[0] as u16, ColKind::Text, SortKey::Namespace, None, false));
    }
    // A port-forward's name is what it reaches.
    let name = if *mode == TableMode::Forwards { "TARGET" } else { "NAME" };
    // +2: room for the sort arrow; an empty table measures no wider than NAME.
    let name_w = if hide_name { 0 } else { widths[1].max(marked_name).max(name.len() + 2) };
    layout.push((name, name_w as u16, ColKind::Text, SortKey::Name, None, false));
    layout.extend(cols.iter().enumerate().skip(lead).map(|(i, c)| col(i, c)));
    // Too wide? Shrink the widest of NAME (not below NAME_FLOOR) and the
    // text columns (not below their header). If that is not enough, hide
    // optional columns from the right first: they count as hidden on the
    // right, and `→` (an offset past 0) reaches them by scrolling. If even
    // that is not enough, NAME (and NAMESPACE) stay while every other
    // column, at its full width, scrolls sideways from `col_offset`.
    let name_col = lead + usize::from(show_ns);
    let squeeze = |layout: &mut Vec<Col>, fit: bool| -> u16 {
        let mut overflow =
            layout.iter().filter(|c| c.1 > 0).map(|c| c.1 + GAP).sum::<u16>().saturating_sub(width + GAP);
        if fit {
            for i in (name_col + 1..layout.len()).rev() {
                if overflow == 0 {
                    break;
                }
                if layout[i].1 > 0 && layout[i].5 {
                    overflow = overflow.saturating_sub(layout[i].1 + GAP);
                    layout[i].1 = 0;
                }
            }
        }
        let name_floor = layout[name_col].1.min(NAME_FLOOR);
        // Scrolling, NAME never shrinks so far that every column fits: the
        // optional columns stay out of sight on the right, to scroll to.
        while overflow > u16::from(!fit) {
            let widest = layout
                .iter()
                .enumerate()
                .filter(|(i, c)| match *i {
                    i if i == name_col => c.1 > name_floor,
                    _ => fit && c.1 > 0 && c.2 == ColKind::Text && c.1 > c.0.len() as u16 + 1,
                })
                .max_by_key(|(_, c)| c.1)
                .map(|(i, _)| i);
            let Some(i) = widest else { break };
            layout[i].1 -= 1;
            overflow -= 1;
        }
        overflow
    };
    // (hidden on the left, hidden on the right)
    let mut hidden = (false, false);
    let mut fitted = layout.clone();
    let mut overflow = squeeze(&mut fitted, true);
    // Optional columns hidden to fit: hidden on the right.
    let dropped = fitted.iter().zip(&layout).any(|(f, l)| f.1 == 0 && l.1 > 0);
    if overflow == 0 && !(dropped && want_offset > 0) {
        layout = fitted;
        hidden.1 = dropped;
    } else {
        overflow = squeeze(&mut layout, false);
    }
    let mut col_offset = 0;
    // Headers of the columns cut to the space left: their cells end in `…`.
    let mut cut: Vec<&str> = Vec::new();
    if overflow > 0 {
        let pinned = |l: &[Col]| l[..=name_col].iter().filter(|c| c.1 > 0).map(|c| c.1 + GAP).sum::<u16>();
        let excess = pinned(&layout).saturating_sub(width);
        if excess > 0 {
            layout[name_col].1 = layout[name_col].1.saturating_sub(excess).max(if hide_name { 0 } else { MIN_NAME });
        }
        let avail = width.saturating_sub(pinned(&layout));
        // A column wider than the space left is cut, so it can be reached.
        for c in &mut layout[name_col + 1..] {
            if c.1 > avail {
                c.1 = avail;
                cut.push(c.0);
            }
        }
        let tail: Vec<usize> = (name_col + 1..layout.len()).filter(|&i| layout[i].1 > 0).collect();
        let span =
            |from: usize, to: usize| tail[from..to].iter().map(|&i| layout[i].1 + GAP).sum::<u16>().saturating_sub(GAP);
        // The furthest the view can scroll: the last column fills the edge.
        let max = (0..tail.len()).find(|&k| span(k, tail.len()) <= avail).unwrap_or(tail.len().saturating_sub(1));
        col_offset = want_offset.min(max);
        let mut end = col_offset;
        while end < tail.len() && span(col_offset, end + 1) <= avail {
            end += 1;
        }
        // Pinned columns that fill the width leave nothing to scroll to:
        // no arrow, as only a wider terminal helps.
        hidden = (col_offset > 0, end < tail.len());
        // The next column, cut into the space left (with "…"), rather than
        // a blank edge.
        let used = if end > col_offset { span(col_offset, end) + GAP } else { 0 };
        let left = avail.saturating_sub(used);
        if end < tail.len() && left >= 2 {
            let i = tail[end];
            layout[i].1 = left;
            cut.push(layout[i].0);
            end += 1;
        }
        for (n, &i) in tail.iter().enumerate() {
            if n < col_offset || n >= end {
                layout[i].1 = 0;
            }
        }
    }
    (layout, cut, col_offset, hidden)
}

/// The picker's columns: CONTEXT (the alias), then
/// NAMESPACE, CLUSTER, FROM (a pair's marker) and FULL NAME, as wide as their content; a column
/// with nothing in it (no context needs its full name) is left out. Too
/// wide, FULL NAME gives way first (cut, then gone), then CLUSTER and
/// NAMESPACE (cut down to their header, then gone), and CONTEXT last.
/// Nothing scrolls sideways.
fn picker_layout(model: &TableModel, width: u16) -> Vec<Col<'_>> {
    let rows = model.rows();
    // +2: room for the sort arrow.
    let ctx_w =
        rows.iter().map(|r| r.alias.as_ref().unwrap_or(&r.name).width()).max().unwrap_or(0).max("CONTEXT".len() + 2);
    let mut layout: Vec<Col> = vec![("CONTEXT", ctx_w as u16, ColKind::Text, SortKey::Name, None, false)];
    for (i, c) in model.columns.columns.iter().enumerate() {
        let content = rows.iter().map(|r| r.cells.get(i).map_or(0, |s| s.width())).max().unwrap_or(0);
        let w = if content == 0 { 0 } else { content.max(c.name.len()) as u16 };
        layout.push((c.name.as_str(), w, c.kind, SortKey::Column(i), Some(i), false));
    }
    let over = |l: &[Col]| {
        l.iter().filter(|c| c.1 > 0).map(|c| c.1 + GAP).sum::<u16>().saturating_sub(GAP).saturating_sub(width)
    };
    let full = layout.len() - 1;
    let excess = over(&layout);
    if excess > 0 && layout[full].1 > 0 {
        let w = layout[full].1.saturating_sub(excess);
        layout[full].1 = if w >= FULL_NAME_MIN { w } else { 0 };
    }
    while over(&layout) > 0 {
        let widest = (1..full).filter(|&i| layout[i].1 > layout[i].0.len() as u16).max_by_key(|&i| layout[i].1);
        let Some(i) = widest else { break };
        layout[i].1 -= 1;
    }
    for i in (1..full).rev() {
        if over(&layout) == 0 {
            break;
        }
        layout[i].1 = 0;
    }
    layout[0].1 = layout[0].1.min(width);
    layout
}

/// A cell of the picker, at (x, y, width). CONTEXT is the alias in the
/// row's style, which loses its start if it must. FULL NAME is dim and loses its start too: its end
/// tells contexts apart. The others lose their end.
fn picker_cell(buf: &mut Buffer, (x, y, w): (u16, u16, u16), row: &Row, cell: Option<usize>, last: bool, style: Style) {
    let Some(c) = cell else {
        let alias = row.alias.as_deref().unwrap_or(&row.name);
        buf.set_stringn(x, y, super::cut_start(alias, w as usize), w as usize, style);
        return;
    };
    let text = row.cells.get(c).map_or("", String::as_str);
    let room = w as usize;
    if last {
        buf.set_stringn(x, y, super::cut_start(text, room), room, style.add_modifier(Modifier::DIM));
    } else if text.width() > room && room > 0 {
        let head: String = text.chars().take(room - 1).collect();
        buf.set_stringn(x, y, format!("{head}…"), room, style);
    } else {
        buf.set_stringn(x, y, text, room, style);
    }
}

/// In a pod or service table with forwards: what marks a row's name,
/// if anything. A pod is marked by the forwards started on it, a service
/// by those started on it.
fn forward_marks<'f>(
    view: &TableView,
    forwards: &'f [ForwardInfo],
) -> Option<impl Fn(&Row) -> Option<&'static str> + use<'f>> {
    let service = match view.mode {
        TableMode::Resource if view.kind.is("", "pods") => false,
        TableMode::Resource if view.kind.is("", "services") => true,
        _ => return None,
    };
    if forwards.is_empty() {
        return None;
    }
    Some(move |row: &Row| {
        let mut reaching = forwards.iter().filter(|f| f.kind.is(service, &row.namespace, &row.name)).peekable();
        reaching.peek()?;
        let failing = reaching.any(|f| matches!(f.state, ForwardState::Error(_)));
        Some(if failing { FORWARD_FAILING } else { FORWARDED })
    })
}

/// What a table lists, in the plural: "pods", "nodes", "containers".
fn plural(view: &TableView) -> &str {
    match view.mode {
        TableMode::Containers { .. } => "containers",
        TableMode::AppResources { .. } => "resources",
        TableMode::AppHistory { .. } => "deploys",
        TableMode::WorkloadHistory { .. } | TableMode::ReleaseHistory { .. } => "revisions",
        TableMode::Releases => "releases",
        TableMode::Contexts => "contexts",
        TableMode::Forwards | TableMode::Resource => &view.kind.plural,
    }
}

/// "pods in shop", "pods in <all>" (all namespaces), "nodes": what a
/// table lists, and where, for a namespaced list.
fn where_(view: &TableView, all: &str) -> String {
    let what = plural(view);
    if !matches!(view.mode, TableMode::Resource | TableMode::Releases) || !view.kind.namespaced {
        return what.to_owned();
    }
    match &view.namespace {
        Some(ns) => format!("{what} in {ns}"),
        None => format!("{what} in {all}"),
    }
}
