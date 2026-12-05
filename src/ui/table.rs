//! The resource table. Drawn straight into the buffer, and only the rows
//! that fit, from cells formatted when the watch delivered them: a frame
//! costs the same with 50 rows or 5,000, and allocates nothing per row.

use std::time::Instant;

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Widget, Wrap};
use unicode_width::UnicodeWidthStr;

use super::theme;
use crate::app::{TableMode, TableView};
use crate::feed::WatchHealth;
use crate::model::age::{self, AgeBuf};
use crate::model::columns::ColKind;
use crate::model::identity::Pill;
use crate::model::table::SortKey;

/// Space between columns.
const GAP: u16 = 2;
/// NAME shrinks with the other columns down to this…
const NAME_FLOOR: u16 = 32;
/// …and, as a last resort, down to this.
const MIN_NAME: u16 = 20;
/// In the picker, the cells of a context's name that stay beside its pill.
const PICKER_NAME: u16 = 16;

/// (header, width, kind, sort key, cell index or None for NAMESPACE/NAME, optional)
type Col<'a> = (&'a str, u16, ColKind, SortKey, Option<usize>, bool);

/// Draws `view` and returns how many rows fit, for paging.
///
/// `now` is for ages; `clock` for which rows changed recently (none
/// before the first tick or rows).
pub fn draw(buf: &mut Buffer, area: Rect, view: &mut TableView, now: i64, clock: Option<Instant>) -> usize {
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
    let body = Rect { x: inner.x + gutter, width: inner.width.saturating_sub(gutter), ..inner };

    let show_ns = view.shows_namespace();
    let cols = &model.columns.columns;
    let widths = model.widths();
    let sort = model.sort();
    let mut layout: Vec<Col> = Vec::with_capacity(cols.len() + 2);
    if show_ns {
        layout.push(("NAMESPACE", widths[0] as u16, ColKind::Text, SortKey::Namespace, None, false));
    }
    // A port-forward's name is what it reaches.
    let name = if view.mode == TableMode::Forwards { "TARGET" } else { "NAME" };
    // +2: room for the sort arrow; an empty table measures no wider than NAME.
    layout.push((name, widths[1].max(name.len() + 2) as u16, ColKind::Text, SortKey::Name, None, false));
    for (i, c) in cols.iter().enumerate() {
        layout.push((c.name.as_str(), widths[i + 2] as u16, c.kind, SortKey::Column(i), Some(i), c.optional));
    }
    // The picker's pills come before each context's name, in the NAME
    // column: wide enough for the longest, and a cell between.
    let pill_w = if view.mode == TableMode::Contexts {
        (0..model.len()).filter_map(|i| model.row(i)?.pill.as_ref().map(pill_text)).map(|t| t.width() as u16).max()
    } else {
        None
    };
    if let Some(w) = pill_w {
        layout[usize::from(show_ns)].1 += w + 1;
    }
    // Too wide? Shrink the widest of NAME (not below NAME_FLOOR) and the
    // text columns (not below their header). If that is not enough, hide
    // optional columns from the right first: they count as hidden on the
    // right, and `→` (an offset past 0) reaches them by scrolling. If even
    // that is not enough, NAME (and NAMESPACE) stay while every other
    // column, at its full width, scrolls sideways from `col_offset`.
    let name_col = usize::from(show_ns);
    let squeeze = |layout: &mut Vec<Col>, fit: bool| -> u16 {
        let mut overflow = layout.iter().map(|c| c.1 + GAP).sum::<u16>().saturating_sub(body.width + GAP);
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
        // The picker's NAME keeps its pill and the end of the context name.
        let floor = pill_w.map_or(NAME_FLOOR, |w| w + 1 + PICKER_NAME);
        let name_floor = layout[name_col].1.min(floor);
        // Scrolling, NAME never shrinks so far that every column fits: the
        // optional columns stay out of sight on the right, to scroll to.
        while overflow > u16::from(!fit) {
            let others_shrink = fit
                && layout
                    .iter()
                    .enumerate()
                    .any(|(i, c)| i != name_col && c.1 > 0 && c.2 == ColKind::Text && c.1 > c.0.len() as u16 + 1);
            let widest = layout
                .iter()
                .enumerate()
                .filter(|(i, c)| match *i {
                    // The picker's NAME gives way last: the other text columns first.
                    i if i == name_col => c.1 > name_floor && !(pill_w.is_some() && others_shrink),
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
    if overflow == 0 && !(dropped && view.col_offset > 0) {
        layout = fitted;
        hidden.1 = dropped;
    } else {
        overflow = squeeze(&mut layout, false);
    }
    let mut col_offset = 0;
    // Headers of the columns cut to the space left: their cells end in `…`.
    let mut cut: Vec<&str> = Vec::new();
    if overflow > 0 {
        let pinned = |l: &[Col]| l[..=name_col].iter().map(|c| c.1 + GAP).sum::<u16>();
        let excess = pinned(&layout).saturating_sub(body.width);
        if excess > 0 {
            layout[name_col].1 = layout[name_col].1.saturating_sub(excess).max(MIN_NAME);
        }
        let avail = body.width.saturating_sub(pinned(&layout));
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
        col_offset = view.col_offset.min(max);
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
    view.col_offset = col_offset;
    view.hidden_cols = hidden;

    let mut age_buf = AgeBuf::default();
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
    if let Some(p) = &view.parent {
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
        let start = if *kind == ColKind::Number { x + w.saturating_sub(label_w) } else { x };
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
    } else if model.loaded() && model.is_empty() && body.height > 1 {
        let what = match (model.filter().is_some() || view.label_filter.is_some(), model.faults_only()) {
            (true, _) => "nothing matches the filter".to_owned(),
            (false, true) => "no faults".to_owned(),
            // A drill-down lists what belongs to its parent, not the namespace.
            (false, false) => match &view.parent {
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
        let mut style = if selected { theme::cursor(row.health) } else { theme::health(row.health) };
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
        let name_style =
            if clock.is_some_and(|c| model.recent(&row.key, c)) { style.patch(theme::changed()) } else { style };
        let mut x = body.x;
        for (i, (_, w, kind, _, cell, _)) in layout.iter().enumerate() {
            if *w == 0 {
                continue;
            }
            let w = (*w).min(body.right().saturating_sub(x));
            if w == 0 {
                break;
            }
            let text: &str = match cell {
                None if show_ns && i == 0 => &row.namespace,
                None => &row.name,
                Some(c) if *kind == ColKind::Age => row.time(*c).map_or("", |t| age::format(t, now, &mut age_buf)),
                Some(c) => row.cells.get(*c).map_or("", String::as_str),
            };
            let start = if *kind == ColKind::Number { x + w.saturating_sub(text.chars().count() as u16) } else { x };
            let style = if cell.is_none() && i == name_col { name_style } else { style };
            let (mut start, mut w_left) = (start, x + w - start);
            if let (Some(pw), Some(pill), true) = (pill_w, &row.pill, cell.is_none() && i == name_col) {
                let shown = pill_text(pill);
                buf.set_stringn(start, y, &shown, w_left as usize, theme::env_pill(pill.env));
                let used = (pw + 1).min(w_left);
                (start, w_left) = (start + used, w_left - used);
            }
            let room = w_left as usize;
            // A context name too long for its cell loses its start: its end
            // is what tells contexts apart.
            if pill_w.is_some() && cell.is_none() && i == name_col && text.chars().count() > room && room > 0 {
                let n = text.chars().count();
                let tail: String = text.chars().skip(n - (room - 1)).collect();
                buf.set_stringn(start, y, format!("…{tail}"), room, style);
                x += w + GAP;
                continue;
            }
            if cut.contains(&layout[i].0) && text.chars().count() > room && room > 0 {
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

/// A context's pill as the header draws it: ` TAG alias `.
fn pill_text(p: &Pill) -> String {
    match &p.tag {
        Some(t) => format!(" {t} {} ", p.alias),
        None => format!(" {} ", p.alias),
    }
}

/// What a table lists, in the plural: "pods", "nodes", "containers".
fn plural(view: &TableView) -> &str {
    match view.mode {
        TableMode::Containers { .. } => "containers",
        TableMode::Contexts => "contexts",
        TableMode::Forwards | TableMode::Resource => &view.kind.plural,
    }
}

/// "pods in shop", "pods in <all>" (all namespaces), "nodes": what a
/// table lists, and where, for a namespaced list.
fn where_(view: &TableView, all: &str) -> String {
    let what = plural(view);
    if view.mode != TableMode::Resource || !view.kind.namespaced {
        return what.to_owned();
    }
    match &view.namespace {
        Some(ns) => format!("{what} in {ns}"),
        None => format!("{what} in {all}"),
    }
}
