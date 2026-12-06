//! Confirmations, pickers and help, drawn over the view.

use std::cell::Cell;

use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};

use super::help::Section;
use super::theme;
use crate::app::overlay::{Confirm, HelpState, Input, Overlay, Picker};

/// `newer`: a newer release than this one, which the help title names.
pub fn draw(
    frame: &mut Frame,
    overlay: &Overlay,
    sections: &[Section],
    help: &HelpState,
    scroll: &Cell<u16>,
    newer: Option<&str>,
) {
    match overlay {
        Overlay::Confirm(c) => confirm(frame, c),
        Overlay::Pick(p) => picker(frame, p),
        Overlay::Input(i) => input(frame, i),
        Overlay::Help => help_box(frame, sections, help, scroll, newer),
    }
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let [r] = Layout::vertical([Constraint::Length(height.min(area.height))]).flex(Flex::Center).areas(area);
    let [r] = Layout::horizontal([Constraint::Length(width.min(area.width))]).flex(Flex::Center).areas(r);
    r
}

fn boxed(title: &str, danger: bool) -> Block<'_> {
    Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(if danger { theme::warn() } else { theme::title() })
        .title(Span::styled(format!(" {title} "), if danger { theme::warn() } else { theme::title() }))
}

fn confirm(frame: &mut Frame, c: &Confirm) {
    // A guardrail's "type <name> to confirm:", with what's typed so far.
    let ask = c.typed.as_ref().map(|t| format!("type {t} to confirm: "));
    let ask_w = ask.as_ref().map_or(0, |a| a.chars().count() + c.input.chars().count() + 1);
    let width = c.lines.iter().map(|l| l.chars().count()).chain([ask_w]).max().unwrap_or(20).clamp(30, 76) as u16 + 4;
    let inner_w = (width.min(frame.area().width) as usize).saturating_sub(2).max(1);
    // Brackets as well as color, so focus shows on any terminal.
    let button = |label: &str, focused: bool| {
        if focused {
            Span::styled(format!("[ {label} ]"), theme::selected())
        } else {
            Span::styled(format!("  {label}  "), theme::label())
        }
    };
    let mut lines: Vec<Line> = c.lines.iter().map(|l| Line::raw(l.as_str())).collect();
    let above = Paragraph::new(lines.clone()).wrap(Wrap { trim: false }).line_count(inner_w as u16);
    lines.push(Line::raw(""));
    // Wrapped by hand, a character at a time, so the cursor's place is known.
    let mut cursor = None;
    if let Some(ask) = &ask {
        let text: Vec<(char, bool)> =
            ask.chars().map(|ch| (ch, false)).chain(c.input.chars().map(|ch| (ch, true))).collect();
        for chunk in text.chunks(inner_w) {
            let (label, value): (String, String) = (
                chunk.iter().filter(|(_, v)| !v).map(|(ch, _)| ch).collect(),
                chunk.iter().filter(|(_, v)| *v).map(|(ch, _)| ch).collect(),
            );
            lines.push(Line::from(vec![Span::styled(label, theme::label()), Span::styled(value, theme::value())]));
        }
        cursor = Some((above + 1 + text.len() / inner_w, text.len() % inner_w));
        lines.push(Line::raw(""));
    }
    lines.push(
        Line::from(vec![button("Cancel", !c.focus_yes), Span::raw("   "), button(&c.yes, c.focus_yes)]).centered(),
    );
    let p = Paragraph::new(lines).wrap(Wrap { trim: false });
    // The wrapped lines, a blank one under the buttons, and the border.
    let area = centered(frame.area(), width, p.line_count(inner_w as u16) as u16 + 3);
    frame.render_widget(Clear, area);
    let block = boxed(&c.title, true);
    let inner = block.inner(area);
    frame.render_widget(p.block(block), area);
    if let Some((row, col)) = cursor {
        let (x, y) = (inner.x + col as u16, inner.y + row as u16);
        frame.set_cursor_position((x.min(inner.right().saturating_sub(1)), y.min(inner.bottom().saturating_sub(1))));
    }
}

fn picker(frame: &mut Frame, p: &Picker) {
    let width =
        p.items.iter().map(|i| i.chars().count()).chain([p.title.chars().count()]).max().unwrap_or(20) as u16 + 6;
    let area = centered(frame.area(), width, p.items.len() as u16 + 2);
    frame.render_widget(Clear, area);
    let lines: Vec<Line> = p
        .items
        .iter()
        .enumerate()
        .map(|(i, item)| {
            let style = if i == p.selected { theme::selected() } else { Default::default() };
            Line::styled(format!(" {item} "), style)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).block(boxed(&p.title, false)), area);
}

fn help_box(frame: &mut Frame, sections: &[Section], help: &HelpState, scroll: &Cell<u16>, newer: Option<&str>) {
    let all = || sections.iter().flat_map(|s| s.keys.iter());
    let key_w = all().map(|(k, _)| k.chars().count()).max().unwrap_or(4);
    let width = all().map(|(_, d)| d.chars().count()).max().unwrap_or(20) + key_w + 6;
    let total = sections.iter().map(|s| s.keys.len() + 1).sum::<usize>();
    let searching = help.typing || !help.query.is_empty();
    // Sized for every line, so it doesn't shrink while a search narrows them;
    // the search line adds one row.
    let area = centered(frame.area(), width.max(40) as u16, (total + 2 + usize::from(searching)) as u16);
    frame.render_widget(Clear, area);

    let query = help.query.to_lowercase();
    let mut lines: Vec<Line> = Vec::new();
    let mut titles: Vec<usize> = Vec::new();
    for s in sections {
        let shown: Vec<_> = s
            .keys
            .iter()
            .filter(|(k, d)| query.is_empty() || k.to_lowercase().contains(&query) || d.to_lowercase().contains(&query))
            .collect();
        if shown.is_empty() {
            continue;
        }
        titles.push(lines.len());
        lines.push(Line::styled(format!(" {}", s.title), theme::title()));
        for (k, d) in shown {
            lines.push(Line::from(vec![Span::styled(format!(" {k:>key_w$}  "), theme::key()), Span::raw(*d)]));
        }
    }
    if lines.is_empty() {
        lines.push(Line::styled(" no key matches", theme::label()));
    }

    let keys = if total + 2 > area.height as usize {
        "(/ search, ] [ sections, j k scroll, esc to close)"
    } else {
        "(/ search, ] [ sections, esc to close)"
    };
    let full = match newer {
        Some(v) => format!("keys · k9s-rs {} → {v}", version()),
        None => format!("keys · k9s-rs {}", version()),
    };
    // The version goes first when the title doesn't fit: never the way out.
    // Two cells of padding and two of border around it.
    let title = if full.chars().count() + 1 + keys.chars().count() + 4 <= area.width as usize {
        format!("{full} {keys}")
    } else {
        format!("keys {keys}")
    };
    let block = boxed(&title, false);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let body_h = inner.height.saturating_sub(u16::from(searching));
    let body = Rect { height: body_h, ..inner };
    // `]` and `[` were pressed since the last draw: move to a section title.
    let mut offset = scroll.get() as usize;
    let jump = help.jump.take();
    for _ in 0..jump.unsigned_abs() {
        offset = if jump > 0 {
            titles.iter().copied().find(|t| *t > offset).unwrap_or(offset)
        } else {
            titles.iter().copied().rev().find(|t| *t < offset).unwrap_or(offset)
        };
    }
    // Too tall for the screen: j and k scroll it.
    let hidden = lines.len().saturating_sub(body_h as usize);
    let offset = offset.min(hidden);
    scroll.set(offset as u16);
    frame.render_widget(Paragraph::new(lines).scroll((offset as u16, 0)), body);
    if searching {
        let row = Rect { y: inner.y + body_h, height: inner.height.min(1), ..inner };
        let mut spans = vec![Span::styled("/ ", theme::label()), Span::styled(help.query.as_str(), theme::value())];
        if !help.typing {
            spans.push(Span::styled("  (esc clears)", theme::label()));
        }
        frame.render_widget(Line::from(spans), row);
        if help.typing {
            let x = row.x + 2 + help.query.chars().count() as u16;
            frame.set_cursor_position((x.min(row.right().saturating_sub(1)), row.y));
        }
    }
}

fn input(frame: &mut Frame, i: &Input) {
    let error_w = i.error.as_ref().map_or(0, |e| e.chars().count());
    let width = i.title.chars().count().max(error_w).max(30) as u16 + 6;
    let area = centered(frame.area(), width, 5 + u16::from(i.error.is_some()));
    frame.render_widget(Clear, area);
    let mut lines = vec![Line::from(vec![
        Span::styled(format!("{}: ", i.label), theme::label()),
        Span::styled(i.input.as_str(), theme::value()),
    ])];
    if let Some(e) = &i.error {
        lines.push(Line::styled(e.as_str(), theme::error()));
    }
    lines.push(Line::styled("enter to continue, esc to cancel", theme::label()));
    let block = boxed(&i.title, false);
    let inner = block.inner(area);
    frame.render_widget(Paragraph::new(lines).block(block), area);
    let x = inner.x + i.label.chars().count() as u16 + 2 + i.input.chars().count() as u16;
    frame.set_cursor_position((x.min(inner.right().saturating_sub(1)), inner.y));
}

/// The version the help title and the key grid show. Pinned in tests to a
/// realistic (if long) one, so widths are honest and a release doesn't
/// move anything.
#[cfg(not(test))]
pub(crate) fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
pub(crate) fn version() -> &'static str {
    "10.10.10"
}
