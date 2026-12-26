//! Describe, YAML and help text. Only the lines on screen are styled.

use app::{TextKind, TextView};
use model::health::state_word;
use ratatui::text::{Line, Span};

use crate::theme::Theme;

pub fn lines<'a>(view: &'a TextView, rows: usize, theme: &Theme) -> Vec<Line<'a>> {
    if view.loading {
        return vec![Line::styled(" Loading…", Theme::fg(theme.dim))];
    }
    if let Some(e) = &view.error {
        return vec![Line::styled(format!(" {e}"), Theme::fg(theme.error))];
    }
    view.shown_lines(view.scroll, rows)
        .into_iter()
        .map(|line| match view.kind {
            TextKind::Describe => describe_line(line, theme),
            TextKind::Yaml => yaml_line(line, theme),
            TextKind::Help => help_line(line, theme),
            TextKind::Explain => explain_line(line, theme),
            TextKind::Helm => yaml_line(line, theme),
            TextKind::Config | TextKind::WhatsNew => help_line(line, theme),
            TextKind::Drift => drift_line(line, theme),
        })
        .collect()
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
