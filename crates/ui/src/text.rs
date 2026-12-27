//! Describe, YAML and help text. Only the lines on screen are styled.

use app::pod_text::{Columns, Piece};
use app::{TextKind, TextView};
use model::health::{Health, condition_health, state_word};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::theme::Theme;
use unicode_width::UnicodeWidthStr;

pub fn lines(view: &TextView, rows: usize, width: usize, theme: &Theme) -> Vec<Line<'static>> {
    if view.loading {
        return vec![Line::styled(" Loading…", Theme::fg(theme.dim))];
    }
    if let Some(e) = &view.error {
        return vec![Line::styled(format!(" {e}"), Theme::fg(theme.error))];
    }
    let width = width.saturating_sub(1);
    if let Some(columns) = view.columns(width) {
        return column_lines(view, &columns, rows, theme);
    }
    let pieces = view.window(view.scroll, rows, width);
    pieces.iter().map(|p| piece_line(view, p, theme)).collect()
}

/// A line, or a piece of a wrapped one, in the colours of its kind of text.
fn piece_line(view: &TextView, piece: &Piece, theme: &Theme) -> Line<'static> {
    let styled = |line: &str| {
        let line = match view.kind {
            TextKind::Describe => describe_line(line, theme),
            TextKind::Yaml | TextKind::Helm => yaml_line(line, theme),
            TextKind::Help | TextKind::Config | TextKind::WhatsNew => help_line(line, theme),
            TextKind::Explain => explain_line(line, theme),
            TextKind::Drift => drift_line(line, theme),
        };
        let spans = line.spans.into_iter();
        let spans: Vec<_> = spans.map(|s| Span::styled(s.content.into_owned(), s.style)).collect();
        Line::from(spans).style(line.style)
    };
    if !piece.wrapped {
        return styled(&piece.text);
    }
    // The rest of a line looks as its end does.
    let whole = styled(&view.lines[piece.line]);
    let text = Line::from(format!(" {}", piece.text)).style(whole.style);
    match (view.kind, whole.spans.last()) {
        // But for state words, coloured one by one.
        (TextKind::Explain | TextKind::Describe, _) if whole.style == Style::default() => {
            let mut spans = vec![Span::raw(" ")];
            spans.extend(words(&piece.text, theme));
            let own = |s: Span<'_>| Span::styled(s.content.into_owned(), s.style);
            Line::from(spans.into_iter().map(own).collect::<Vec<_>>())
        }
        (_, Some(end)) => text.patch_style(end.style),
        _ => text,
    }
}

/// A describe, its columns side by side.
fn column_lines(
    view: &TextView,
    columns: &Columns,
    rows: usize,
    theme: &Theme,
) -> Vec<Line<'static>> {
    // A finished pod isn't ready, and nothing is wrong with that.
    let done = view.lines.iter().any(|l| l.starts_with("Status:") && l.ends_with(" Succeeded"));
    // A resize can leave the scroll past the end.
    let from = view.scroll.min(columns.rows().saturating_sub(rows));
    (from..columns.rows().min(from + rows))
        .map(|row| {
            let mut spans = vec![Span::raw(" ")];
            if let Some(piece) = columns.first.get(row) {
                spans.extend(column_spans(view, piece, done, theme));
            }
            if let Some(piece) = columns.second.get(row) {
                let used = columns.first.get(row).map_or(0, |p| p.text.width());
                spans.push(Span::raw(" ".repeat(columns.second_at.saturating_sub(used))));
                spans.extend(column_spans(view, piece, done, theme));
            }
            Line::from(spans)
        })
        .collect()
}

fn column_spans(view: &TextView, piece: &Piece, done: bool, theme: &Theme) -> Vec<Span<'static>> {
    let text = piece.text.as_str();
    let value = Theme::fg(theme.value);
    if piece.wrapped {
        return vec![Span::styled(text.to_string(), value)];
    }
    let indent = text.len() - text.trim_start().len();
    if text.ends_with(':') && indent == 0 {
        return vec![Span::styled(text.to_string(), Theme::bold(theme.title))];
    }
    if piece.aside {
        return aside_spans(text, done, theme);
    }
    // A container's name.
    let of_containers = || {
        let above = view.lines[..piece.line].iter().rev();
        above.into_iter().find(|l| !l.starts_with(' ')).is_some_and(|l| l.ends_with("Containers:"))
    };
    if text.ends_with(':') && indent == 2 && of_containers() {
        return vec![Span::styled(text.to_string(), theme.value())];
    }
    // A node's resources.
    if text.starts_with("  Name ") && text.ends_with("  Allocatable") {
        return vec![Span::styled(text.to_string(), Theme::fg(theme.dim))];
    }
    // The second and later environment variables are under the first.
    let (key, rest) = match key_split(text) {
        Some((key, rest)) if !key.contains('=') => (key, rest),
        _ => ("", text),
    };
    let word = rest.trim_start();
    // A state is as bad as its reason, on the next line.
    let reason = || {
        let next = view.lines.get(piece.line + 1)?.trim_start().strip_prefix("Reason:")?;
        state_word(next.trim())
    };
    let style = match key.trim() {
        "Name:" => value,
        // `Ready,SchedulingDisabled`: the last says more.
        "Status:" => {
            let last = word.rsplit(',').next().unwrap_or(word);
            state_word(last).map_or(value, |h| state(h, theme))
        }
        "Replicas:" => ready_style(word, value, theme),
        "State:" if word == "Running" => state(Health::Ok, theme),
        "State:" => state(reason().unwrap_or(Health::Warn), theme),
        "Ready:" if word == "True" => state(Health::Ok, theme),
        "Ready:" if word == "False" && !done => state(Health::Error, theme),
        "Exit Code:" if word != "0" => state(Health::Error, theme),
        "Restart Count:" if word != "0" => state(Health::Warn, theme),
        // Where a variable comes from, not its value.
        "Env:" | "" if word.contains("=<") && word.ends_with('>') => Theme::fg(theme.dim),
        _ => state_word(word).filter(|_| !done).map_or(value, |h| state(h, theme)),
    };
    vec![
        Span::styled(key.to_string(), Theme::fg(theme.title)),
        Span::styled(rest.to_string(), style),
    ]
}

/// `1/2 ready, …`: orange when some are missing, red when all are.
fn ready_style(text: &str, value: Style, theme: &Theme) -> Style {
    let counts = text.split_once(' ').and_then(|(first, _)| first.split_once('/'));
    match counts.and_then(|(a, b)| Some((a.parse::<u64>().ok()?, b.parse::<u64>().ok()?))) {
        Some((ready, want)) if ready >= want => value,
        Some((0, _)) => state(Health::Error, theme),
        Some(_) => state(Health::Warn, theme),
        None => value,
    }
}

/// Conditions, volumes and events: headers and ages dim, a false condition
/// and a warning coloured.
fn aside_spans(text: &str, done: bool, theme: &Theme) -> Vec<Span<'static>> {
    let value = Theme::fg(theme.value);
    let cells = cells(text);
    let words: Vec<&str> = cells.iter().map(|c| c.trim()).collect();
    let styles: [Style; 4] = match words.as_slice() {
        ["Type", ..] => [Theme::fg(theme.dim); 4],
        [_, "False" | "Unknown", ..] if done => [value; 4],
        [kind, status @ ("True" | "False" | "Unknown"), ..] => {
            [value, state(condition_health(kind, status), theme), value, value]
        }
        ["Warning", _, _, ..] => {
            let warn = Theme::fg(theme.warn);
            [warn, warn, Theme::fg(theme.dim), value]
        }
        ["Normal", _, _, ..] => [value, value, Theme::fg(theme.dim), value],
        _ => [value; 4],
    };
    let style = |i: usize| styles[i.min(3)];
    cells.iter().enumerate().map(|(i, c)| Span::styled(c.to_string(), style(i))).collect()
}

/// The columns of a table line, each with the spaces before it.
fn cells(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    while start < text.len() {
        let lead = text[start..].len() - text[start..].trim_start().len();
        let end = text[start + lead..].find("  ").map_or(text.len(), |i| start + lead + i);
        out.push(&text[start..end]);
        start = end;
    }
    out
}

fn state(health: Health, theme: &Theme) -> Style {
    match health {
        Health::Error => Theme::bold(theme.error),
        other => theme.health(other),
    }
}

/// `Key:   value`: the key aqua, state words in the value coloured.
fn describe_line<'a>(line: &'a str, theme: &Theme) -> Line<'a> {
    let mut spans = vec![Span::raw(" ")];
    let rest = match key_split(line) {
        Some((key, rest)) => {
            spans.push(Span::styled(key, Theme::fg(theme.title)));
            rest
        }
        None => line,
    };
    spans.extend(words(rest, theme));
    Line::from(spans)
}

/// The title and group headings bold, `✗ ! i` marks in their colours,
/// details plain, the evidence dim.
fn explain_line<'a>(line: &'a str, theme: &Theme) -> Line<'a> {
    let mark = |m: &'static str, color| {
        let rest = &line[line.find(m).map_or(0, |i| i + m.len())..];
        Line::from(vec![
            Span::raw("   "),
            Span::styled(m.trim(), Theme::bold(color)),
            Span::raw(" "),
            Span::raw(rest),
        ])
    };
    if line.starts_with("  ✗ ") {
        return mark("✗ ", theme.error);
    }
    if line.starts_with("  ! ") {
        return mark("! ", theme.warn);
    }
    if line.starts_with("  i ") {
        return Line::styled(format!(" {line}"), Theme::fg(theme.dim));
    }
    // The title line, group headings (`Containers (1)`) and the evidence's.
    let heading = !line.is_empty() && !line.starts_with(' ') && line.ends_with(')');
    if line.starts_with("explain ") || heading {
        return Line::styled(format!(" {line}"), Theme::bold(theme.title));
    }
    Line::from(vec![Span::raw(" ")].into_iter().chain(words(line, theme)).collect::<Vec<_>>())
}

/// `-` what Argo CD applied, `+` what is live, the title and paths bold.
fn drift_line<'a>(line: &'a str, theme: &Theme) -> Line<'a> {
    if line.starts_with("- ") {
        return Line::styled(format!(" {line}"), Theme::fg(theme.error));
    }
    if line.starts_with("+ ") {
        return Line::styled(format!(" {line}"), Theme::fg(theme.ok));
    }
    if !line.is_empty() && !line.starts_with(' ') {
        return Line::styled(format!(" {line}"), Theme::bold(theme.title));
    }
    Line::raw(format!(" {line}"))
}

fn yaml_line<'a>(line: &'a str, theme: &Theme) -> Line<'a> {
    if line.trim_start().starts_with('#') {
        return Line::styled(format!(" {line}"), Theme::fg(theme.dim));
    }
    match key_split(line) {
        Some((key, rest)) => Line::from(vec![
            Span::raw(" "),
            Span::styled(key, Theme::fg(theme.title)),
            Span::styled(rest, theme.value()),
        ]),
        None => Line::from(vec![Span::raw(" "), Span::styled(line, theme.value())]),
    }
}

fn help_line<'a>(line: &'a str, theme: &Theme) -> Line<'a> {
    if !line.starts_with(' ') && !line.is_empty() {
        return Line::styled(format!(" {line}"), Theme::bold(theme.label));
    }
    let keys_end = line.trim_start().find("  ").map(|i| i + line.len() - line.trim_start().len());
    match keys_end {
        Some(end) => Line::from(vec![
            Span::raw(" "),
            Span::styled(&line[..end], Theme::fg(theme.key)),
            Span::raw(&line[end..]),
        ]),
        None => Line::raw(format!(" {line}")),
    }
}

/// Splits `  key: value` after the colon. Keys have no spaces after their
/// indent, except kubectl-style titles (`Restart Count:`); `- ` list marks
/// stay with the key.
fn key_split(line: &str) -> Option<(&str, &str)> {
    let colon = line.find(':')?;
    let key = &line[..colon];
    let after = &line[colon + 1..];
    if key.trim().is_empty() || !(after.is_empty() || after.starts_with(' ')) {
        return None;
    }
    if key.trim_start().trim_start_matches("- ").chars().any(|c| c == ':' || c == '"') {
        return None;
    }
    Some((&line[..=colon], after))
}

/// The value with state words coloured.
fn words<'a>(text: &'a str, theme: &Theme) -> Vec<Span<'a>> {
    let mut spans = Vec::new();
    let mut plain_start = 0;
    let mut i = 0;
    let bytes = text.as_bytes();
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
                i += 1;
            }
            if let Some(health) = state_word(&text[start..i]) {
                if plain_start < start {
                    spans.push(Span::styled(&text[plain_start..start], theme.value()));
                }
                spans.push(Span::styled(&text[start..i], theme.health(health)));
                plain_start = i;
            }
        } else {
            i += 1;
        }
    }
    if plain_start < text.len() {
        spans.push(Span::styled(&text[plain_start..], theme.value()));
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_split_at_the_first_colon_followed_by_space() {
        assert_eq!(key_split("Name:         web"), Some(("Name:", "         web")));
        assert_eq!(key_split("  Restart Count:  0"), Some(("  Restart Count:", "  0")));
        assert_eq!(key_split("spec:"), Some(("spec:", "")));
        assert_eq!(key_split("  - image: nginx:1.27"), Some(("  - image:", " nginx:1.27")));
        assert_eq!(key_split("http://example.com"), None);
        assert_eq!(key_split("  Normal  Pulled  5m"), None);
    }
}
