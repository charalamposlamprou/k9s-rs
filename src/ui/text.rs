//! YAML and describe.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Widget, Wrap};
use regex::Regex;

use super::theme;
use crate::app::{HelmDoc, TextKind, TextView};

pub fn draw(buf: &mut Buffer, area: Rect, view: &mut TextView) {
    let mut title = vec![Span::styled(format!(" {} ", view.title()), theme::title())];
    if let Some(s) = &view.search {
        let pos = if s.matches.is_empty() { "0/0".into() } else { format!("{}/{}", s.current + 1, s.matches.len()) };
        title.push(Span::styled(format!("</{}> {pos} ", s.raw), theme::filter()));
    }
    let block =
        Block::bordered().border_type(BorderType::Rounded).border_style(theme::border()).title(Line::from(title));
    let inner = block.inner(area);
    block.render(area, buf);
    view.height = inner.height as usize;
    if view.loading && view.lines.is_empty() {
        buf.set_stringn(inner.x, inner.y, "loading…", inner.width as usize, theme::label());
        return;
    }
    if let Some(e) = &view.error {
        buf.set_stringn(inner.x, inner.y, e, inner.width as usize, theme::error());
        return;
    }
    view.scroll(0);
    if std::mem::take(&mut view.reveal_match) {
        view.show_match();
    }
    let yaml = matches!(view.what, TextKind::Yaml { .. } | TextKind::Helm(HelmDoc::Manifest | HelmDoc::Values));
    let describe = view.what == TextKind::Describe;
    let re = view.search.as_ref().map(|s| &s.re);
    let current = view.search.as_ref().and_then(|s| s.matches.get(s.current).copied());
    let lines: Vec<Line> = view
        .lines
        .iter()
        .enumerate()
        .skip(view.top)
        .take(inner.height as usize)
        .map(|(i, l)| line(l, yaml, describe, re, current == Some(i)))
        .collect();
    let mut p = Paragraph::new(lines);
    if view.wrap {
        p = p.wrap(Wrap { trim: false });
    }
    p.render(inner, buf);
}

/// One line: YAML keys and describe states colored, search matches highlighted.
fn line<'a>(text: &'a str, yaml: bool, describe: bool, re: Option<&Regex>, current: bool) -> Line<'a> {
    let base = Style::new();
    let mut spans = Vec::new();
    let mut rest = text;
    if describe {
        return Line::from(highlight_parts(text, describe_parts(text), re, current));
    }
    if yaml {
        let indent = rest.len() - rest.trim_start_matches([' ', '-']).len();
        if let Some(colon) = rest[indent..].find(':').map(|c| c + indent)
            && !rest[indent..colon].contains(['"', '\'', ' '])
            && rest[colon + 1..].chars().next().is_none_or(|c| c == ' ')
        {
            spans.push(Span::raw(&rest[..indent]));
            spans.extend(highlight(&rest[indent..colon], theme::yaml_key(), re, current));
            rest = &rest[colon..];
        }
    }
    spans.extend(highlight(rest, base, re, current));
    Line::from(spans)
}

/// A describe line cut into runs, each with its style: the field name, then
/// failing states, healthy states and a non-zero exit code by token. An
/// Events row of type Warning is warn throughout. The runs join to `text`.
fn describe_parts(text: &str) -> Vec<(&str, Style)> {
    let plain = Style::new();
    let indent = text.len() - text.trim_start().len();
    let body = &text[indent..];
    if body.starts_with("Warning ") && body.contains("  ") {
        return vec![(text, theme::warn())];
    }
    let mut out = Vec::new();
    let mut start = 0;
    let mut keyed = false;
    if let Some(colon) = body.find(':').filter(|&c| {
        let key = &body[..c];
        key.starts_with(|ch: char| ch.is_alphanumeric())
            && key.chars().all(|ch| ch.is_alphanumeric() || matches!(ch, ' ' | '-' | '_' | '.' | '/'))
            && !key.contains("  ")
            && body[c + 1..].chars().next().is_none_or(|ch| ch == ' ')
    }) {
        start = indent + colon;
        keyed = true;
        out.push((&text[..indent], plain));
        out.push((&text[indent..start], theme::yaml_key()));
    }
    // Words, with their byte ranges.
    let mut words: Vec<(usize, usize)> = Vec::new();
    let mut from = None;
    for (i, ch) in text[start + usize::from(keyed)..].char_indices().map(|(i, c)| (i + start + usize::from(keyed), c)) {
        match (ch.is_whitespace(), from) {
            (false, None) => from = Some(i),
            (true, Some(f)) => {
                words.push((f, i));
                from = None;
            }
            _ => {}
        }
    }
    if let Some(f) = from {
        words.push((f, text.len()));
    }
    let core = |(a, b): (usize, usize)| {
        let w = &text[a..b];
        let t = w.trim_start_matches('(');
        let a = a + (w.len() - t.len());
        let t = t.trim_end_matches([',', ')', ':']);
        (a, a + t.len())
    };
    // Only words in a value position count: a field's first value word or
    // anything in parentheses, and a Conditions row's status column. Free
    // text (an event's message) stays plain.
    let status_col =
        if keyed { None } else { body.find("  ").map(|g| indent + g + body[g..].len() - body[g..].trim_start().len()) };
    // In a node's Conditions, `True` is the trouble for these types.
    let inverted =
        !keyed && body.split_whitespace().next().is_some_and(|t| t.ends_with("Pressure") || t == "NetworkUnavailable");
    let lower_ok = keyed && &text[indent..start] == "Ready";
    let mut depth = 0usize;
    let mut at = start;
    let mut i = 0;
    while i < words.len() {
        let (a, b) = core(words[i]);
        let word = &text[a..b];
        let mut end = b;
        depth += text[words[i].0..words[i].1].matches('(').count();
        let in_value = depth > 0 || (keyed && i == 0) || status_col == Some(words[i].0);
        depth = depth.saturating_sub(text[words[i].0..words[i].1].matches(')').count());
        let style = match word {
            _ if !in_value => None,
            _ if trouble(word) => Some(theme::error()),
            "Running" => Some(theme::ok()),
            "True" => Some(if inverted { theme::error() } else { theme::ok() }),
            "False" => Some(if inverted { theme::ok() } else { theme::error() }),
            // A container's `Ready: false`; other lowercase booleans (a node's
            // `Unschedulable: false`) are not a health signal.
            "true" if lower_ok => Some(theme::ok()),
            "false" if lower_ok => Some(theme::error()),
            "exit" if i + 2 < words.len() && &text[words[i + 1].0..words[i + 1].1] == "code" => {
                let (na, nb) = core(words[i + 2]);
                let n = &text[na..nb];
                if !n.is_empty() && n.bytes().all(|d| d.is_ascii_digit()) && n.bytes().any(|d| d != b'0') {
                    end = nb;
                    i += 2;
                    depth = depth.saturating_sub(text[words[i].0..words[i].1].matches(')').count());
                    Some(theme::error())
                } else {
                    None
                }
            }
            _ => None,
        };
        if let Some(style) = style {
            out.push((&text[at..a], plain));
            out.push((&text[a..end], style));
            at = end;
        }
        i += 1;
    }
    out.push((&text[at..], plain));
    out
}

/// A word that is a failing state: a pod phase or a container reason, with
/// an init container's `Init:` prefix.
fn trouble(word: &str) -> bool {
    matches!(
        word.strip_prefix("Init:").unwrap_or(word),
        "CrashLoopBackOff"
            | "Error"
            | "OOMKilled"
            | "ImagePullBackOff"
            | "ErrImagePull"
            | "Failed"
            | "Evicted"
            | "CreateContainerConfigError"
            | "InvalidImageName"
            | "ContainerCannotRun"
    )
}

/// `parts` (which join to `text`) with the search matches over the whole
/// line on top, so a match may cross from one style into another.
fn highlight_parts<'a>(
    text: &'a str,
    parts: Vec<(&'a str, Style)>,
    re: Option<&Regex>,
    current: bool,
) -> Vec<Span<'a>> {
    let Some(re) = re else { return parts.into_iter().map(|(t, s)| Span::styled(t, s)).collect() };
    let matches: Vec<(usize, usize)> =
        re.find_iter(text).filter(|m| !m.is_empty()).map(|m| (m.start(), m.end())).collect();
    let hit = if current { theme::match_current() } else { theme::match_other() };
    let mut out = Vec::new();
    let mut pos = 0;
    for (part, style) in parts {
        let end = pos + part.len();
        let mut at = pos;
        while at < end {
            // Inside a match, or before the next one that starts in this part.
            if let Some(&(_, e)) = matches.iter().find(|&&(s, e)| s <= at && at < e) {
                let to = e.min(end);
                out.push(Span::styled(&text[at..to], hit));
                at = to;
            } else {
                let to = matches.iter().map(|&(s, _)| s).find(|&s| s > at && s < end).unwrap_or(end);
                out.push(Span::styled(&text[at..to], style));
                at = to;
            }
        }
        pos = end;
    }
    out
}

fn highlight<'a>(text: &'a str, style: Style, re: Option<&Regex>, current: bool) -> Vec<Span<'a>> {
    let Some(re) = re else { return vec![Span::styled(text, style)] };
    let mut out = Vec::new();
    let mut last = 0;
    for m in re.find_iter(text).filter(|m| !m.is_empty()) {
        out.push(Span::styled(&text[last..m.start()], style));
        out.push(Span::styled(m.as_str(), if current { theme::match_current() } else { theme::match_other() }));
        last = m.end();
    }
    out.push(Span::styled(&text[last..], style));
    out
}
