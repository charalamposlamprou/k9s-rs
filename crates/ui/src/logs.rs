//! The log view. Only the lines on screen are styled: following, the screen
//! is filled from the newest line upwards; paused, from the scroll position
//! down. Wrapped lines take as many rows as they need.

use app::LogView;
use model::columns::{cut, width};
use model::logs::{LogLevel, LogLine, pretty_json};
use ratatui::text::{Line, Span};
use unicode_width::UnicodeWidthChar;

use crate::theme::Theme;

pub fn title(view: &LogView, theme: &Theme) -> Line<'static> {
    let mut spans = vec![
        Span::raw(" "),
        Span::styled("Logs", Theme::bold(theme.title)),
        Span::styled("(", Theme::fg(theme.title)),
        Span::styled(format!("{}/{}", view.namespace, view.pod), Theme::bold(theme.namespace)),
        Span::styled(format!(":{}", view.shown()), Theme::bold(theme.title)),
        Span::styled(")", Theme::fg(theme.title)),
    ];
    if let Some(workload) = &view.workload {
        // Never fewer than there are without saying so.
        let pods = match (workload.followed(), workload.total()) {
            (n, all) if n < all => format!("[{n} of {all} pods]"),
            (1, _) => "[1 pod]".into(),
            (n, _) => format!("[{n} pods]"),
        };
        spans.push(Span::styled(pods, Theme::fg(theme.label)));
    }
    let mut flags = Vec::new();
    // A previous run is a finished log: nothing to follow.
    if view.follow && !view.previous {
        flags.push("follow");
    }
    if view.wrap {
        flags.push("wrap");
    }
    if view.json {
        flags.push("json");
    }
    if view.timestamps {
        flags.push("timestamps");
    }
    if view.previous {
        flags.push("previous");
    }
    let window = view.since.map(|(_, label)| format!("last {label}"));
    if let Some(window) = &window {
        flags.push(window);
    }
    for flag in flags {
        spans.push(Span::styled(format!("[{flag}]"), theme.value()));
    }
    if !view.buffer.filter_text().is_empty() {
        spans.push(Span::styled(
            format!(" </{}>", view.buffer.filter_text()),
            Theme::fg(theme.label),
        ));
    }
    if view.buffer.errors_only() {
        spans.push(Span::styled(" <!>", Theme::fg(theme.warn)));
    }
    if view.stale.is_some() {
        spans.push(Span::styled(" [stale]", Theme::bold(theme.error)));
    } else if view.ended {
        spans.push(Span::styled(" [ended]", Theme::fg(theme.dim)));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

pub fn lines(view: &LogView, rows: usize, cols: usize, theme: &Theme) -> Vec<Line<'static>> {
    if view.buffer.visible_len() == 0 {
        let note = match &view.stale {
            Some(reason) => reason.clone(),
            None if !view.buffer.is_empty() => "No lines match".into(),
            None if view.ended => "No log lines".into(),
            None => "Waiting for log lines…".into(),
        };
        return vec![Line::styled(format!(" {note}"), Theme::fg(theme.dim))];
    }
    // One cell of margin on the left.
    let cols = cols.saturating_sub(1).max(1);
    let len = view.buffer.visible_len();
    let mut out: Vec<Line> = Vec::with_capacity(rows);
    if view.follow {
        // Newest last: walk back until the screen is full.
        let mut i = len;
        while i > 0 && out.len() < rows {
            i -= 1;
            let line = view.buffer.visible(i).expect("index in range");
            let mut wrapped = render(line, view, cols, theme);
            let take = rows - out.len();
            if wrapped.len() > take {
                wrapped.drain(..wrapped.len() - take);
            }
            wrapped.extend(out);
            out = wrapped;
        }
    } else {
        let mut i = view.scroll;
        while i < len && out.len() < rows {
            let line = view.buffer.visible(i).expect("index in range");
            out.extend(render(line, view, cols, theme));
            i += 1;
        }
        out.truncate(rows);
    }
    out
}

/// One log line as one row, or several when wrapping.
fn render(line: &LogLine, view: &LogView, cols: usize, theme: &Theme) -> Vec<Line<'static>> {
    // `J`: a JSON line as LEVEL message key=value, worked out for the lines
    // on screen only.
    if line.note {
        return vec![Line::styled(format!(" {}", cut(&line.text, cols)), Theme::fg(theme.dim))];
    }
    let pretty = view.json.then(|| pretty_json(&line.text)).flatten().map(|t| line.with_text(t));
    let line = pretty.as_ref().unwrap_or(line);
    let mut parts: Vec<(String, ratatui::style::Style)> = Vec::new();
    // In a view of several containers, each line starts with its own,
    // padded and in that container's colour.
    if let Some(source) = &line.source {
        let (width, index) = match (&view.workload, &line.pod) {
            (Some(workload), Some(pod)) => (workload.mark_width, workload.colour(pod)),
            _ => (
                view.containers.iter().map(|c| width(c)).max().unwrap_or(0),
                view.containers.iter().position(|c| c == source).unwrap_or(0),
            ),
        };
        let colors = [theme.title, theme.namespace, theme.key, theme.label, theme.ok];
        parts.push((format!("{source:<width$} "), Theme::bold(colors[index % colors.len()])));
    }
    if view.timestamps
        && let Some(ts) = &line.timestamp
    {
        parts.push((format!("{ts} "), Theme::fg(theme.dim)));
    }
    match line.level {
        Some((level, start, end)) => {
            let color = match level {
                LogLevel::Error => theme.error,
                LogLevel::Warn => theme.warn,
                LogLevel::Info => theme.ok,
                LogLevel::Debug => theme.dim,
            };
            parts.push((line.text[..start].to_string(), Default::default()));
            parts.push((line.text[start..end].to_string(), Theme::bold(color)));
            parts.push((line.text[end..].to_string(), Default::default()));
        }
        None => parts.push((line.text.clone(), Default::default())),
    }
    if !view.wrap {
        let mut room = cols;
        let mut spans = vec![Span::raw(" ")];
        for (text, style) in parts {
            if room == 0 {
                break;
            }
            let piece = cut(&text, room);
            room = room.saturating_sub(width(&piece));
            spans.push(Span::styled(piece, style));
        }
        return vec![Line::from(spans)];
    }
    // Wrap by display width, keeping each part's style.
    let mut rows = vec![vec![Span::raw(" ")]];
    let mut used = 0;
    for (text, style) in parts {
        let mut piece = String::new();
        for c in text.chars() {
            let w = c.width().unwrap_or(0);
            if used + w > cols {
                rows.last_mut()
                    .expect("a row")
                    .push(Span::styled(std::mem::take(&mut piece), style));
                rows.push(vec![Span::raw(" ")]);
                used = 0;
            }
            piece.push(c);
            used += w;
        }
        if !piece.is_empty() {
            rows.last_mut().expect("a row").push(Span::styled(piece, style));
        }
    }
    rows.into_iter().map(Line::from).collect()
}
