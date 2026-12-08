//! A log view. Only the lines that fit are laid out; with wrapping on,
//! lines are measured from the bottom up while following. In an
//! all-containers view each container's lines start with its name, padded
//! to the longest, in its own colour.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Widget, Wrap};

use super::theme;
use crate::app::views::{Severity, severity};
use crate::app::{LogLine, LogView};

pub fn draw(buf: &mut Buffer, area: Rect, view: &mut LogView) {
    let flag = |on: bool, name: &'static str| {
        Span::styled(format!("{name} "), if on { theme::filter() } else { theme::label() })
    };
    // What changes the lines shown comes first, so a narrow title keeps
    // it; the plain switches go last, and the name gives way to the state.
    let mut title: Vec<Span> = Vec::new();
    // An ended stream has nothing more to follow: neither paused nor
    // following says anything then.
    let ended = view.ended.is_some();
    if !view.follow && !ended {
        title.push(Span::styled("paused · G to follow ", theme::warn()));
        let new = view.new_lines();
        if new > 0 {
            title.push(Span::styled(format!("+{new} new "), theme::warn()));
        }
    }
    if let Some(secs) = view.window {
        title.push(Span::styled(format!("last {} ", LogView::window_label(secs)), theme::filter()));
    }
    if view.severe {
        title.push(Span::styled("warn+ ", theme::filter()));
    }
    if let Some(f) = &view.filter {
        title.push(Span::styled(format!("</{}> ", f.raw), theme::filter()));
    }
    let state: usize = title.iter().map(|s| s.content.chars().count()).sum();
    // Inside the corners, with a space either side of the name.
    let room = (area.width as usize).saturating_sub(2 + state + 2).max(12);
    title.insert(0, Span::styled(format!(" {} ", fit(&view.title(), room)), theme::title()));
    if !ended {
        title.push(flag(view.follow, "follow"));
    }
    title.extend([flag(view.timestamps, "timestamps"), flag(view.wrap, "wrap")]);
    if view.json {
        title.push(flag(true, "json"));
    }
    let block =
        Block::bordered().border_type(BorderType::Rounded).border_style(theme::border()).title(Line::from(title));
    let inner = block.inner(area);
    block.render(area, buf);
    let height = inner.height as usize;
    view.height = height;
    view.width = inner.width as usize;
    if height == 0 {
        return;
    }

    let visible: Vec<(usize, &LogLine)> = view.lines.iter().enumerate().filter(|(_, l)| view.visible(l)).collect();
    // The container's name and two spaces, before its lines.
    let names = view.name_width();
    let prefix = |l: &LogLine| if view.container(l.source).is_some() && !l.named { names + 2 } else { 0 };
    let mut end_note = view.ended.as_ref().map(|e| match e {
        Some(err) => (format!("— stream ended: {err} —"), theme::error()),
        None => ("— end of log —".to_owned(), theme::label()),
    });
    let room = height - usize::from(end_note.is_some());
    let width = inner.width.max(1) as usize;
    let rows_of = |chars: usize| if view.wrap { chars.max(1).div_ceil(width) } else { 1 };
    // Characters a line draws: pretty JSON, or the text as it is.
    let chars = |(i, l): (usize, &LogLine)| {
        prefix(l)
            + match view.pretty(i, l) {
                Some(p) => {
                    let kubelet = if view.timestamps { LogView::timestamp(l).map_or(0, |t| t.len() + 1) } else { 0 };
                    kubelet + p.width(view.timestamps)
                }
                None => text(l, view.timestamps).chars().count(),
            }
    };

    let start = if view.follow {
        // From the bottom up, as many as fit.
        let (mut start, mut used) = (visible.len(), 0);
        while start > 0 && used + rows_of(chars(visible[start - 1])) <= room {
            start -= 1;
            used += rows_of(chars(visible[start]));
        }
        // A line taller than the view still shows, from its top.
        if start == visible.len() && start > 0 {
            start -= 1;
        }
        view.top = start;
        start
    } else {
        view.top.min(visible.len().saturating_sub(1))
    };

    if visible.is_empty() && view.ended.is_none() {
        let what =
            if view.filter.is_some() || view.severe { "no line matches the filter" } else { "waiting for logs…" };
        buf.set_stringn(inner.x, inner.y, what, inner.width as usize, theme::label());
        return;
    }
    // Scrolled up from the end: the end note waits below the last line.
    let room = if end_note.is_some() && !view.follow && start + room < visible.len() {
        end_note = None;
        height
    } else {
        room
    };
    let mut lines: Vec<Line> = visible[start..]
        .iter()
        .take(room)
        .map(|&(i, raw)| {
            let l = raw.as_str();
            let mut line = if let Some(mark) = LogView::mark_text(l) {
                Line::styled(format!("— {mark} —"), theme::label())
            } else if let Some(p) = view.pretty(i, l) {
                let mut spans = Vec::new();
                if view.timestamps {
                    if let Some(ts) = LogView::timestamp(l) {
                        spans.extend([Span::styled(ts.to_owned(), theme::label()), Span::raw(" ")]);
                    }
                    if let Some(ts) = &p.ts {
                        spans.extend([Span::styled(ts.clone(), theme::label()), Span::raw(" ")]);
                    }
                }
                if let Some((level, severity)) = &p.level {
                    let style = match severity {
                        Severity::Error => theme::error(),
                        Severity::Warn => theme::warn(),
                        Severity::Other => theme::label(),
                    };
                    spans.extend([Span::styled(format!("{level:<5}"), style), Span::raw(" ")]);
                }
                spans.push(Span::raw(p.body.clone()));
                Line::from(spans)
            } else if view.timestamps {
                match l.split_once(' ') {
                    Some((ts, rest)) if LogView::message(l) == rest => Line::from(vec![
                        Span::styled(ts, theme::label()),
                        Span::raw(" "),
                        Span::styled(rest, severity_style(rest)),
                    ]),
                    _ => {
                        let message = LogView::message(l);
                        let ts = l.len() - message.len();
                        Line::from(vec![Span::raw(&l[..ts]), Span::styled(message, severity_style(message))])
                    }
                }
            } else {
                let message = LogView::message(l);
                Line::styled(message, severity_style(message))
            };
            if let (Some(name), Some(source), false) = (view.container(raw.source), raw.source, raw.named) {
                let name = Span::styled(format!("{name:<names$}"), theme::container(source));
                line.spans.splice(0..0, [name, Span::raw("  ")]);
            }
            // The last error, jumped to: in the error colour until a key.
            if view.highlight == Some(i) { line.style(theme::error()) } else { line }
        })
        .collect();
    if let Some((note, style)) = end_note {
        lines.push(Line::styled(note, style));
    }
    let mut p = Paragraph::new(lines);
    if view.wrap {
        p = p.wrap(Wrap { trim: false });
    }
    p.render(inner, buf);
}

/// A plain line's colour by the rule `!` uses: errors red, warnings amber.
fn severity_style(message: &str) -> Style {
    match severity(message) {
        Severity::Error => theme::error(),
        Severity::Warn => theme::warn_text(),
        Severity::Other => Style::new(),
    }
}

fn text(line: &str, timestamps: bool) -> &str {
    if timestamps { line } else { LogView::message(line) }
}

/// `s` in at most `room` characters, cut with "…".
fn fit(s: &str, room: usize) -> String {
    if s.chars().count() <= room {
        return s.to_owned();
    }
    let mut cut: String = s.chars().take(room.saturating_sub(1)).collect();
    cut.push('…');
    cut
}
