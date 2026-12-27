//! The bottom line: one block per view on the stack, the current one orange,
//! and the keys to know, or the flash message, on the right.

use app::{App, Level};
use model::columns::{cut, width};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme::Theme;

pub fn draw(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let crumbs = app.crumbs();
    let mut spans = vec![Span::raw(" ")];
    let mut used = 1;
    for (i, crumb) in crumbs.iter().enumerate() {
        let bg = if i + 1 == crumbs.len() { theme.crumb_current_bg } else { theme.crumb_bg };
        let text = format!("<{crumb}>");
        used += width(&text) + 1;
        spans.push(Span::styled(
            text,
            Style::new().bg(bg).fg(theme.crumb_fg).add_modifier(Modifier::BOLD),
        ));
        spans.push(Span::raw(" "));
    }
    if app.flash.is_none() {
        let mark = if app.readonly { "readonly" } else { "" };
        let mark_width = if mark.is_empty() { 0 } else { width(mark) + 2 };
        let room = (area.width as usize).saturating_sub(used + mark_width + 3);
        // A prompt and a dialog have keys of their own.
        let idle = app.prompt.is_none() && app.dialog.is_none();
        let hints = if idle { fitting(app.footer_hints(), room) } else { vec![] };
        let hints_width = hints_width(&hints);
        let fill = (area.width as usize).saturating_sub(used + mark_width + hints_width + 1);
        spans.push(Span::raw(" ".repeat(fill)));
        spans.extend(hint_spans(&hints, theme));
        if !mark.is_empty() {
            spans.push(Span::raw("  "));
            spans.push(Span::styled(mark, Theme::bold(theme.warn)));
        }
    }
    if let Some(flash) = &app.flash {
        let color = match flash.level {
            Level::Info => theme.title,
            Level::Warn => theme.warn,
            Level::Error => theme.error,
        };
        let room = (area.width as usize).saturating_sub(used + 2);
        let text = cut(&flash.text, room);
        let fill = (area.width as usize).saturating_sub(used + width(&text) + 1);
        spans.push(Span::raw(" ".repeat(fill)));
        spans.push(Span::styled(text, Theme::fg(color)));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

type Hint = (&'static str, &'static str);

/// `<l> logs <esc> back`.
pub(crate) fn hint_spans(hints: &[Hint], theme: &Theme) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (i, (key, label)) in hints.iter().enumerate() {
        let gap = if i > 0 { " " } else { "" };
        spans.push(Span::styled(format!("{gap}<{key}>"), Theme::bold(theme.key)));
        spans.push(Span::styled(format!(" {label}"), Theme::fg(theme.dim)));
    }
    spans
}

fn hints_width(hints: &[Hint]) -> usize {
    let each = hints.iter().map(|(key, label)| width(key) + width(label) + 3).sum::<usize>();
    each + hints.len().saturating_sub(1)
}

/// The hints there is room for; the last, the way back, goes last.
fn fitting(mut hints: Vec<Hint>, room: usize) -> Vec<Hint> {
    while hints_width(&hints) > room && !hints.is_empty() {
        hints.remove(hints.len().saturating_sub(2));
    }
    hints
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_way_back_is_the_last_hint_to_go() {
        let all = vec![("l", "logs"), ("y", "yaml"), ("esc", "back")];
        assert_eq!(hints_width(&all), "<l> logs <y> yaml <esc> back".len());
        assert_eq!(fitting(all.clone(), 28), all);
        assert_eq!(fitting(all.clone(), 27), [("l", "logs"), ("esc", "back")]);
        assert_eq!(fitting(all.clone(), 10), [("esc", "back")]);
        assert_eq!(fitting(all, 9), []);
    }
}
