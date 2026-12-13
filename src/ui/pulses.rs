//! Pulses (`:pulses`): the headline, the cluster's CPU and memory, a tile per
//! kind counted by health in the tables' colours, and the warnings of the
//! last hour. Tiles wrap by width; what up and down move by is written back
//! to the view.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};
use unicode_width::UnicodeWidthStr;

use super::theme;
use crate::app::{PulseFocus, PulseTile, PulsesView};
use crate::feed::WatchHealth;
use crate::model::age::{self, AgeBuf};
use crate::model::pulses::{NodeUsage, Tally, TileKind, TileState, Warning, headline};
use crate::model::registry::Registry;
use crate::model::row::Health;

/// Between tiles in a row.
const GAP: u16 = 2;
/// A tile is never narrower: `Deployments 120` and a short bar.
const MIN_TILE: u16 = 24;
/// The widest a warning's reason or object column gets.
const REASON_MAX: usize = 28;
const OBJECT_MAX: usize = 40;
/// Room kept for the message before the object column narrows.
const MESSAGE_MIN: usize = 24;

/// `s` cut to `w` columns, ending in `…` when cut.
fn fit(s: &str, w: usize) -> String {
    if s.width() <= w {
        return s.to_owned();
    }
    if w == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + cw > w - 1 {
            break;
        }
        out.push(c);
        used += cw;
    }
    out.push('…');
    out
}

/// `spans` drawn at (x, y), cut with `…` at `w` columns.
fn put(buf: &mut Buffer, x: u16, y: u16, w: u16, spans: Vec<Span<'_>>) {
    let total: usize = spans.iter().map(|s| s.content.width()).sum();
    if total <= w as usize {
        buf.set_line(x, y, &Line::from(spans), w);
        return;
    }
    // Cut the span that crosses the edge; drop the rest.
    let mut left = w as usize;
    let mut cut = Vec::new();
    for s in spans {
        let sw = s.content.width();
        if sw < left {
            left -= sw;
            cut.push(s);
        } else {
            cut.push(Span::styled(fit(&s.content, left), s.style));
            break;
        }
    }
    buf.set_line(x, y, &Line::from(cut), w);
}

/// The headline: each part in its own colour, the worst first (as the
/// model orders them); while nothing is counted yet, `loading…`.
fn headline_line(states: &[(TileKind, TileState)]) -> Line<'static> {
    let counted = states.iter().any(|(_, s)| matches!(s, TileState::Ready(_)));
    let loading = states.iter().any(|(_, s)| *s == TileState::Loading);
    if !counted {
        let text = if loading || states.is_empty() { "loading…" } else { "no access to any of these kinds" };
        return Line::styled(text, theme::label());
    }
    let (text, health) = headline(states);
    let bold = |s: Style| s.add_modifier(Modifier::BOLD);
    let mut spans = Vec::new();
    if health == Health::Ok {
        spans.push(Span::styled(text, bold(theme::ok())));
    } else {
        for (i, part) in text.split(" · ").enumerate() {
            if i > 0 {
                spans.push(Span::styled(" · ", theme::label()));
            }
            let h = if part.ends_with("progressing") { Health::Warn } else { Health::Error };
            spans.push(Span::styled(part.to_owned(), bold(theme::health(h))));
        }
    }
    if loading {
        let names: Vec<&str> =
            states.iter().filter(|(_, s)| *s == TileState::Loading).map(|(k, _)| k.title()).collect();
        let what = match names[..] {
            [one] => one.to_owned(),
            [a, b] => format!("{a} and {b}"),
            _ => format!("{} kinds", names.len()),
        };
        spans.push(Span::styled(format!("  ({what} still loading…)"), theme::label()));
    }
    Line::from(spans)
}

/// The nodes' use: `CPU 42% MEM 54% · busiest CPU node-a 90% · MEM node-b
/// 88%`; without metrics, `no metrics-server`.
fn usage_line(usage: Option<&NodeUsage>, metrics: bool) -> Line<'static> {
    let Some(u) = usage else {
        let text = if metrics { "CPU … MEM …" } else { "no metrics-server" };
        return Line::styled(text, theme::label());
    };
    let (l, v) = (theme::label(), theme::value());
    let mut spans = vec![
        Span::styled("CPU ", l),
        Span::styled(format!("{}%", u.cpu_pct), v),
        Span::styled(" MEM ", l),
        Span::styled(format!("{}%", u.mem_pct), v),
    ];
    match (&u.busiest_cpu, &u.busiest_mem) {
        (Some((c, cp)), Some((m, mp))) if c == m => spans.extend([
            Span::styled(" · busiest ", l),
            Span::raw(c.clone()),
            Span::styled(" CPU ", l),
            Span::styled(format!("{cp}%"), v),
            Span::styled(" MEM ", l),
            Span::styled(format!("{mp}%"), v),
        ]),
        (cpu, mem) => {
            let mut first = true;
            for (what, busiest) in [("CPU", cpu), ("MEM", mem)] {
                let Some((name, p)) = busiest else { continue };
                spans.push(Span::styled(if first { " · busiest " } else { " · " }, l));
                spans.push(Span::styled(format!("{what} "), l));
                spans.push(Span::raw(name.clone()));
                spans.push(Span::styled(format!(" {p}%"), v));
                first = false;
            }
        }
    }
    Line::from(spans)
}

/// The shares of ok, progressing, failing and done, `w` cells wide, each
/// share that has any at least one cell.
fn bar(t: &Tally, w: usize) -> Vec<Span<'static>> {
    let parts = [(t.ok, theme::ok()), (t.warn, theme::health(Health::Warn)), (t.error, theme::health(Health::Error))];
    let parts: Vec<(usize, Style)> =
        parts.into_iter().chain([(t.done, theme::label())]).filter(|(n, _)| *n > 0).collect();
    if parts.is_empty() || w < parts.len() {
        return Vec::new();
    }
    let total = t.total.max(1);
    let mut cells: Vec<usize> = parts.iter().map(|(n, _)| (n * w / total).max(1)).collect();
    // Rounding: the largest share takes up the difference.
    let sum: usize = cells.iter().sum();
    let big = (0..cells.len()).max_by_key(|&i| parts[i].0).unwrap_or(0);
    if sum > w {
        cells[big] = cells[big].saturating_sub(sum - w).max(1);
    } else {
        cells[big] += w - sum;
    }
    parts.iter().zip(cells).map(|((_, style), n)| Span::styled("▇".repeat(n), *style)).collect()
}

/// The counts by health: `✓171 ◐4 ✗3 ●4`, the ones there are.
fn counts(t: &Tally) -> Vec<Span<'static>> {
    let marks = [
        ("✓", t.ok, theme::ok()),
        ("◐", t.warn, theme::health(Health::Warn)),
        ("✗", t.error, theme::health(Health::Error)),
        ("●", t.done, theme::label()),
    ];
    let mut spans = Vec::new();
    for (mark, n, style) in marks {
        if n > 0 {
            if !spans.is_empty() {
                spans.push(Span::raw(" "));
            }
            spans.push(Span::styled(format!("{mark}{n}"), style));
        }
    }
    spans
}

/// Breakdown entries that need a look; the rest (running, bound, synced,
/// active) are benign.
const PROBLEMS: [&str; 7] = ["not ready", "cordoned", "lost", "pending", "out of sync", "suspended", "restarted 1h"];

/// The kind's own breakdown, the ones there are, problems first so a cut
/// tile loses only the benign ones: `pending 4 ↻7/1h running 171`. What the title and the line above already say is left out: a
/// pod's failing and completed are its ✗ and ●, the nodes ready are the
/// total less those not ready.
///
/// Only whole entries that fit in `width` columns; `…` when some don't.
fn extras(kind: TileKind, t: &Tally, width: usize) -> Vec<Span<'static>> {
    let (mut spans, mut used) = (Vec::new(), 0);
    let mut entries: Vec<(&str, usize)> = t.extra.clone();
    // Stable: problems keep the model's order among themselves.
    entries.sort_by_key(|(label, _)| !PROBLEMS.contains(label));
    for (label, n) in entries {
        let said = match kind {
            TileKind::Pods => matches!(label, "failing" | "completed"),
            TileKind::Nodes => label == "ready",
            _ => false,
        };
        if n == 0 || said {
            continue;
        }
        let style = match label {
            "not ready" | "lost" => theme::health(Health::Error),
            "cordoned" | "pending" | "out of sync" | "suspended" | "restarted 1h" => theme::health(Health::Warn),
            _ => theme::value(),
        };
        let entry = if label == "restarted 1h" {
            vec![Span::styled(format!("↻{n}/1h"), style)]
        } else {
            vec![Span::styled(format!("{label} "), theme::label()), Span::styled(n.to_string(), style)]
        };
        let gap = usize::from(!spans.is_empty());
        let entry_w: usize = entry.iter().map(|s| s.content.width()).sum();
        // An entry that does not fit is left out whole, and so are the rest.
        if used + gap + entry_w > width {
            if used < width {
                spans.push(Span::styled(if gap == 1 { " …" } else { "…" }, theme::label()));
            }
            break;
        }
        if gap == 1 {
            spans.push(Span::raw(" "));
        }
        used += gap + entry_w;
        spans.extend(entry);
    }
    spans
}

/// The lines a tile has something on: its title, its counts by health
/// and its breakdown, the ones there are.
fn tile_lines(kind: TileKind, state: &TileState) -> u16 {
    match state {
        TileState::Ready(t) if t.total > 0 => {
            1 + u16::from(!counts(t).is_empty()) + u16::from(!extras(kind, t, usize::MAX).is_empty())
        }
        _ => 1,
    }
}

/// One tile at `area`: its title with the total and a bar, its counts by
/// health, its breakdown (as many of these lines as `area` has).
fn tile(buf: &mut Buffer, area: Rect, pulse: &PulseTile, state: &TileState, now: i64) {
    let (kind, health) = (pulse.kind, &pulse.feed.health);
    let w = area.width as usize;
    let mut title = vec![Span::styled(pulse.title(), theme::header()), Span::raw(" ")];
    match state {
        TileState::Loading => title.push(Span::styled("…", theme::label())),
        TileState::Forbidden => title.push(Span::styled("no access", theme::label())),
        TileState::Ready(t) if t.total == 0 => title.push(Span::styled("0", theme::label())),
        TileState::Ready(t) => title.push(Span::styled(t.total.to_string(), theme::value())),
    }
    // The tables' stale marker: the rows stay, the watch retries.
    if let WatchHealth::Reconnecting { since, .. } = health {
        let mut b = AgeBuf::default();
        title.push(Span::styled(format!(" ⟳ {}", age::format(*since, now, &mut b)), theme::warn()));
    }
    let TileState::Ready(t) = state else {
        put(buf, area.x, area.y, area.width, title);
        return;
    };
    let used: usize = title.iter().map(|s| s.content.width()).sum();
    if t.total > 0 && used + 4 <= w {
        title.push(Span::raw(" "));
        title.extend(bar(t, w - used - 1));
    }
    put(buf, area.x, area.y, area.width, title);
    if area.height > 1 {
        put(buf, area.x, area.y + 1, area.width, counts(t));
    }
    if area.height > 2 {
        put(buf, area.x, area.y + 2, area.width, extras(kind, t, area.width as usize));
    }
}

/// The warnings' header: `Warnings (last hour)` and how many, or why none.
fn warnings_header(view: &PulsesView, list: &[Warning], now: i64) -> Line<'static> {
    let mut spans = vec![Span::styled("Warnings (last hour)", theme::header())];
    let e = &view.events;
    if matches!(e.health, WatchHealth::Forbidden { .. }) {
        spans.push(Span::styled("  no access", theme::label()));
    } else if !e.model.loaded() {
        spans.push(Span::styled("  …", theme::label()));
    } else if list.is_empty() {
        spans.push(Span::styled("  none", theme::label()));
    } else {
        spans.push(Span::styled(format!("  {}", list.len()), theme::count()));
    }
    if let WatchHealth::Reconnecting { since, .. } = &e.health {
        let mut b = AgeBuf::default();
        spans.push(Span::styled(format!("  ⟳ reconnecting {}", age::format(*since, now, &mut b)), theme::warn()));
    }
    Line::from(spans)
}

/// `kind/name`, or `kind/ns/name` across all namespaces for a namespaced
/// kind (a node's events are in `default`, but a node is in none).
fn object(w: &Warning, all: bool, registry: &Registry) -> String {
    match w.object.split_once('/') {
        Some((kind, name)) if all && !w.namespace.is_empty() && namespaced(registry, kind) => {
            format!("{kind}/{}/{name}", w.namespace)
        }
        _ => w.object.clone(),
    }
}

/// Whether `kind` (as OBJECT writes it, `pod`) is namespaced; an unknown
/// kind is taken to be.
fn namespaced(registry: &Registry, kind: &str) -> bool {
    registry.lookup(kind).is_none_or(|k| k.namespaced)
}

/// `s`'s first `cols` columns (`from_end`: its last), whole characters only.
fn take_cols(s: &str, cols: usize, from_end: bool) -> String {
    let mut out: Vec<char> = Vec::new();
    let mut used = 0;
    let chars: Box<dyn Iterator<Item = char>> = if from_end { Box::new(s.chars().rev()) } else { Box::new(s.chars()) };
    for c in chars {
        let cw = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
        if used + cw > cols {
            break;
        }
        used += cw;
        out.push(c);
    }
    if from_end {
        out.reverse();
    }
    out.into_iter().collect()
}

/// The object in `width` columns. Generated names differ at the end, so
/// when it doesn't fit the namespace goes first, then the middle of the
/// name (`pod/coredns…cf-sz5zb`), never its end.
fn fit_object(w: &Warning, all: bool, registry: &Registry, width: usize) -> String {
    let full = object(w, all, registry);
    if full.width() <= width {
        return full;
    }
    let (kind, name) = w.object.split_once('/').unwrap_or(("", w.object.as_str()));
    let lead = if kind.is_empty() { String::new() } else { format!("{kind}/") };
    let room = width.saturating_sub(lead.width());
    if name.width() <= room {
        return format!("{lead}{name}");
    }
    if room < 3 {
        return fit(&full, width);
    }
    // A third of the room for the start, the rest for the end.
    let head = (room - 1) / 3;
    let tail = room.saturating_sub(1 + head);
    format!("{lead}{}…{}", take_cols(name, head, false), take_cols(name, tail, true))
}

/// `BackOff ×12`, or the reason alone for one.
fn reason(w: &Warning) -> (String, String) {
    let times = if w.count > 1 { format!(" ×{}", w.count) } else { String::new() };
    (w.reason.clone(), times)
}

/// The warnings from `area`'s top, as many as fit, scrolled to the focus.
fn warnings(buf: &mut Buffer, area: Rect, view: &PulsesView, list: &[Warning], registry: &Registry, now: i64) {
    let rows = area.height as usize;
    if rows == 0 || list.is_empty() {
        return;
    }
    let focus = match view.focus {
        PulseFocus::Warning(j) => Some(j.min(list.len() - 1)),
        PulseFocus::Tile(_) => None,
    };
    let first = focus.map_or(0, |j| (j + 1).saturating_sub(rows));
    let shown = &list[first..list.len().min(first + rows)];
    let all = view.scope.is_none();
    let objects: Vec<String> = shown.iter().map(|w| object(w, all, registry)).collect();
    let reasons: Vec<(String, String)> = shown.iter().map(reason).collect();
    let mut ages = Vec::new();
    for w in shown {
        let mut b = AgeBuf::default();
        ages.push(age::format(w.last_seen, now, &mut b).to_owned());
    }
    let width = area.width as usize;
    let age_w = ages.iter().map(|a| a.width()).max().unwrap_or(0);
    let reason_w = reasons.iter().map(|(r, t)| r.width() + t.width()).max().unwrap_or(0).min(REASON_MAX);
    let mut object_w = objects.iter().map(|o| o.width()).max().unwrap_or(0).min(OBJECT_MAX);
    // reason, 2, object, 2, message, 1, age
    let fixed = reason_w + 2 + 2 + 1 + age_w;
    object_w = object_w.min(width.saturating_sub(fixed + MESSAGE_MIN)).max(object_w.min(12));
    let message_w = width.saturating_sub(fixed + object_w);
    for (i, w) in shown.iter().enumerate() {
        let y = area.y + i as u16;
        let selected = focus == Some(first + i);
        let pick = |s: Style| if selected { theme::cursor(Health::Warn) } else { s };
        let (r, times) = &reasons[i];
        let mut head = vec![Span::styled(r.clone(), pick(theme::warn_text()))];
        if !times.is_empty() {
            head.push(Span::styled(times.clone(), pick(theme::count())));
        }
        let head_w: usize = head.iter().map(|s| s.content.width()).sum();
        let pad = |n: usize| " ".repeat(n);
        let mut spans = Vec::new();
        if head_w > reason_w {
            spans.push(Span::styled(fit(&format!("{r}{times}"), reason_w), pick(theme::warn_text())));
        } else {
            spans.extend(head);
            spans.push(Span::raw(pad(reason_w - head_w)));
        }
        spans.push(Span::raw("  "));
        let obj = fit_object(w, all, registry, object_w);
        let obj_pad = object_w.saturating_sub(obj.width());
        spans.push(Span::styled(obj, pick(Style::new())));
        spans.push(Span::raw(pad(obj_pad + 2)));
        let msg = fit(w.message.lines().next().unwrap_or(""), message_w);
        let msg_pad = message_w.saturating_sub(msg.width());
        spans.push(Span::styled(msg, pick(theme::label())));
        spans.push(Span::raw(pad(msg_pad + 1 + age_w - ages[i].width())));
        spans.push(Span::styled(ages[i].clone(), pick(theme::label())));
        if selected {
            buf.set_style(Rect { y, height: 1, ..area }, theme::cursor(Health::Warn));
            // The tables' cursor bar, on the border.
            buf.set_string(area.x.saturating_sub(1), y, "▌", theme::cursor_bar());
        }
        put(buf, area.x, y, area.width, spans);
    }
}

/// Draws `view`; `metrics` is whether the cluster serves usage (for what
/// the nodes' line says before or without a sample); `registry` says which
/// kinds have no namespace.
pub fn draw(buf: &mut Buffer, area: Rect, view: &mut PulsesView, now: i64, metrics: bool, registry: &Registry) {
    let title = Line::from(Span::styled(format!(" {} ", view.title()), theme::title()));
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(theme::border()).title(title);
    let inner = block.inner(area);
    block.render(area, buf);
    if inner.width == 0 || inner.height == 0 {
        return;
    }
    let states = view.states(now);
    let list = view.warnings(now);
    let n = states.len().max(1) as u16;
    let per_row = ((inner.width + GAP) / (MIN_TILE + GAP)).clamp(1, n);
    view.per_row = per_row as usize;
    let tile_w = (inner.width - GAP * (per_row - 1)) / per_row;
    let tile_rows = n.div_ceil(per_row);

    let mut y = inner.y;
    let bottom = inner.bottom();
    let line = |buf: &mut Buffer, y: &mut u16, l: Line| {
        if *y < bottom {
            buf.set_line(inner.x, *y, &l, inner.width);
            *y += 1;
        }
    };
    line(buf, &mut y, headline_line(&states));
    // The nodes' use, under the headline, once they are counted.
    let nodes = states.iter().find_map(|(k, s)| match s {
        TileState::Ready(t) if *k == TileKind::Nodes => Some(t),
        _ => None,
    });
    if let Some(t) = nodes {
        line(buf, &mut y, usage_line(t.usage.as_ref(), metrics));
    }
    y += 1;
    // Each row of tiles as tall as its tallest tile; a blank line between
    // rows when there is room for it and the start of the warnings.
    let heights: Vec<u16> = states
        .chunks(per_row as usize)
        .map(|row| row.iter().map(|(k, s)| tile_lines(*k, s)).max().unwrap_or(1))
        .collect();
    let tiles_h: u16 = heights.iter().sum();
    let full = tiles_h + (tile_rows - 1) + 1 + 1 + 2;
    let row_gap = u16::from(y + full <= bottom);
    let mut tops = Vec::with_capacity(heights.len());
    let mut top = y;
    for h in &heights {
        tops.push(top);
        top += h + row_gap;
    }
    for (i, ((_, state), t)) in states.iter().zip(&view.tiles).enumerate() {
        let (row, col) = (i / per_row as usize, i as u16 % per_row);
        let ty = tops[row];
        if ty >= bottom {
            break;
        }
        let x = inner.x + col * (tile_w + GAP);
        let rect = Rect { x, y: ty, width: tile_w, height: heights[row].min(bottom - ty) };
        tile(buf, rect, t, state, now);
        if view.focus == PulseFocus::Tile(i) {
            buf.set_style(rect, theme::cursor_tint(Style::new()));
            for dy in 0..rect.height {
                buf.set_string(x - 1, ty + dy, "▌", theme::cursor_bar());
            }
        }
    }
    y = top - row_gap + 1;
    if y >= bottom {
        return;
    }
    line(buf, &mut y, warnings_header(view, &list, now));
    if y < bottom {
        let rest = Rect { x: inner.x, y, width: inner.width, height: bottom - y };
        warnings(buf, rest, view, &list, registry, now);
    }
}
