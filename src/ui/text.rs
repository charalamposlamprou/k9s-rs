//! YAML and describe.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph, Widget, Wrap};
use regex::Regex;

use super::theme;
use crate::app::{TextKind, TextView};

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
    let yaml = matches!(view.what, TextKind::Yaml { .. });
    let re = view.search.as_ref().map(|s| &s.re);
    let current = view.search.as_ref().and_then(|s| s.matches.get(s.current).copied());
    let lines: Vec<Line> = view
        .lines
        .iter()
        .enumerate()
        .skip(view.top)
        .take(inner.height as usize)
        .map(|(i, l)| line(l, yaml, re, current == Some(i)))
        .collect();
    let mut p = Paragraph::new(lines);
    if view.wrap {
        p = p.wrap(Wrap { trim: false });
    }
    p.render(inner, buf);
}

/// One line: YAML keys colored, search matches highlighted.
fn line<'a>(text: &'a str, yaml: bool, re: Option<&Regex>, current: bool) -> Line<'a> {
    let base = Style::new();
    let mut spans = Vec::new();
    let mut rest = text;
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
