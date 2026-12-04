//! Confirmations, pickers and help, drawn over the view.

use std::cell::Cell;

use ratatui::Frame;
use ratatui::layout::{Constraint, Flex, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};

use super::theme;
use crate::app::overlay::{Confirm, Input, Overlay, Picker};

pub fn draw(frame: &mut Frame, overlay: &Overlay, help: &[(&str, &str)], scroll: &Cell<u16>) {
    match overlay {
        Overlay::Confirm(c) => confirm(frame, c),
        Overlay::Pick(p) => picker(frame, p),
        Overlay::Input(i) => input(frame, i),
        Overlay::Help => help_box(frame, help, scroll),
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

fn help_box(frame: &mut Frame, help: &[(&str, &str)], scroll: &Cell<u16>) {
    let key_w = help.iter().map(|(k, _)| k.chars().count()).max().unwrap_or(4);
    let width = help.iter().map(|(_, d)| d.chars().count()).max().unwrap_or(20) + key_w + 6;
    let area = centered(frame.area(), width as u16, help.len() as u16 + 2);
    frame.render_widget(Clear, area);
    let lines: Vec<Line> = help
        .iter()
        .map(|(k, d)| Line::from(vec![Span::styled(format!(" {k:>key_w$}  "), theme::key()), Span::raw(*d)]))
        .collect();
    // Too tall for the screen: j and k scroll it.
    let hidden = (help.len() as u16).saturating_sub(area.height.saturating_sub(2));
    let offset = scroll.get().min(hidden);
    scroll.set(offset);
    let title = if hidden > 0 { "keys (j k scroll, esc to close)" } else { "keys (esc to close)" };
    frame.render_widget(Paragraph::new(lines).scroll((offset, 0)).block(boxed(title, false)), area);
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
