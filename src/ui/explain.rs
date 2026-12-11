//! The explain view: a headline, then findings under group headings, worst first in each.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};

use super::theme;
use crate::app::ExplainView;
use crate::model::explain::{Finding, Severity};

/// Columns a detail is indented by: under the title, past the mark.
pub(crate) const INDENT: usize = 2;

/// A finding's mark: `✗` an error, `!` a warning, `i` information.
pub(crate) fn mark(severity: Severity) -> &'static str {
    match severity {
        Severity::Error => "✗",
        Severity::Warn => "!",
        Severity::Info => "i",
    }
}

pub fn draw(buf: &mut Buffer, area: Rect, view: &mut ExplainView) {
    let mut title = vec![Span::styled(format!(" {} ", view.title()), theme::title())];
    if view.loading {
        title.push(Span::styled("loading… ", theme::label()));
    }
    let block =
        Block::bordered().border_type(BorderType::Rounded).border_style(theme::border()).title(Line::from(title));
    let inner = block.inner(area);
    block.render(area, buf);
    view.height = inner.height as usize;
    let width = inner.width as usize;
    if let Some(e) = &view.error {
        for (y, line) in wrap(e, width).into_iter().take(inner.height as usize).enumerate() {
            buf.set_stringn(inner.x, inner.y + y as u16, line, width, theme::error());
        }
        return;
    }
    if view.findings.is_empty() {
        if view.loading {
            buf.set_stringn(inner.x, inner.y, "loading…", width, theme::label());
        }
        return;
    }

    // The headline is always shown; the findings scroll under it.
    let mut y = 0;
    if !view.headline.is_empty() {
        let line = Span::styled(view.headline.as_str(), Style::new().add_modifier(Modifier::BOLD));
        buf.set_stringn(inner.x, inner.y, line.content.as_ref(), width, line.style);
        y = 2;
    }
    let avail = view.height.saturating_sub(y);
    let blocks: Vec<Vec<String>> = view.findings.iter().map(|f| detail_lines(f, width, view.wrap)).collect();
    // The heading of a group is drawn above its first finding, and above the first one in view.
    let heads = |i: usize, top: usize| i == top || view.findings[i].group != view.findings[i - 1].group;
    let heading = |i: usize| (!view.findings[i].group.heading().is_empty()).then_some(view.findings[i].group.heading());
    let cost = |i: usize, top: usize| 1 + blocks[i].len() + usize::from(heads(i, top) && heading(i).is_some());
    // Keep the selection on screen: scroll up to it, or down until it fits.
    view.selected = view.selected.min(blocks.len() - 1);
    view.top = view.top.min(view.selected);
    while view.top < view.selected && (view.top..=view.selected).map(|i| cost(i, view.top)).sum::<usize>() > avail {
        view.top += 1;
    }

    let top = view.top;
    'blocks: for (i, (finding, details)) in view.findings.iter().zip(&blocks).enumerate().skip(top) {
        let selected = i == view.selected;
        let row = |y: usize| Rect { x: inner.x, y: inner.y + y as u16, width: inner.width, height: 1 };
        if y >= view.height {
            break;
        }
        if heads(i, top) && heading(i).is_some() {
            let heading = Span::styled(finding.group.heading(), theme::title());
            buf.set_line(inner.x, inner.y + y as u16, &Line::from(heading), inner.width);
            y += 1;
            if y >= view.height {
                break;
            }
        }
        let style = match finding.severity {
            Severity::Error => theme::error(),
            Severity::Warn => theme::warn(),
            Severity::Info => theme::label(),
        };
        let mark = mark(finding.severity);
        let mark_style = if selected { theme::selected() } else { style };
        let title_style = if selected { theme::selected() } else { Style::new() }.add_modifier(Modifier::BOLD);
        if selected {
            buf.set_style(row(y), theme::selected());
        }
        let line = Line::from(vec![
            Span::styled(mark, mark_style),
            Span::raw(" "),
            Span::styled(finding.title.as_str(), title_style),
        ]);
        buf.set_line(inner.x, inner.y + y as u16, &line, inner.width);
        y += 1;
        for d in details {
            if y >= view.height {
                break 'blocks;
            }
            let line = Line::from(vec![Span::raw(" ".repeat(INDENT)), Span::styled(d.as_str(), theme::label())]);
            buf.set_line(inner.x, inner.y + y as u16, &line, inner.width);
            y += 1;
        }
    }
}

/// The lines of a finding's detail: wrapped to the width, or all on one
/// (clipped by the drawing). Empty for a finding without one.
fn detail_lines(f: &Finding, width: usize, wrapped: bool) -> Vec<String> {
    if f.detail.trim().is_empty() {
        return Vec::new();
    }
    if wrapped {
        wrap(&f.detail, width.saturating_sub(INDENT))
    } else {
        vec![f.detail.split_whitespace().collect::<Vec<_>>().join(" ")]
    }
}

/// `text` broken into lines of at most `width` characters: at spaces where
/// it can be, inside a word where it can't. Newlines stay, and a line's
/// indent starts each line it is broken into.
pub(crate) fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.lines() {
        let indent = match para.trim().is_empty() {
            true => "",
            false => &para[..para.len() - para.trim_start_matches(' ').len()],
        };
        let width = width.saturating_sub(indent.len()).max(1);
        let mut line = indent.to_owned();
        let mut len = 0;
        for word in para.split_whitespace() {
            let word_len = word.chars().count();
            if len > 0 && len + 1 + word_len <= width {
                line.push(' ');
                line.push_str(word);
                len += 1 + word_len;
                continue;
            }
            if len > 0 {
                out.push(std::mem::replace(&mut line, indent.to_owned()));
            }
            let mut rest: Vec<char> = word.chars().collect();
            while rest.len() > width {
                out.push(format!("{indent}{}", rest.drain(..width).collect::<String>()));
            }
            len = rest.len();
            line.extend(rest);
        }
        out.push(line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_breaks_at_spaces_and_inside_long_words() {
        assert_eq!(wrap("aaa bbb ccc", 7), ["aaa bbb", "ccc"]);
        assert_eq!(wrap("abcdefghij kl", 4), ["abcd", "efgh", "ij", "kl"]);
        assert_eq!(wrap("one\n\ntwo", 10), ["one", "", "two"]);
        assert_eq!(wrap("", 10), Vec::<String>::new());
    }

    #[test]
    fn wrap_keeps_a_lines_indent_on_each_of_its_lines() {
        // An app's deep explain is indented under the resource's health message.
        assert_eq!(
            wrap("top\n  title here\n    aaa bbb ccc", 9),
            ["top", "  title", "  here", "    aaa", "    bbb", "    ccc"]
        );
    }
}
