//! The `:` and `/` prompt: a bordered input under the header with the
//! completion greyed after the cursor, and for commands a bordered list of
//! suggestions over the top of the body.

use app::{App, PromptMode};
use model::columns::{cut, width};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::theme::Theme;

const MAX_SUGGESTIONS: usize = 8;

pub fn draw(frame: &mut Frame, area: Rect, body: Rect, app: &App, theme: &Theme) {
    let Some(prompt) = &app.prompt else { return };
    let (sigil, color) = match prompt.mode {
        PromptMode::Command => (":", theme.title),
        PromptMode::Filter => ("/", theme.label),
    };
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Theme::fg(color));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let mut spans = vec![
        Span::raw(" "),
        Span::styled(sigil, Theme::bold(color)),
        Span::styled(prompt.input.clone(), theme.value()),
    ];
    if let Some(ghost) = app.ghost() {
        spans.push(Span::styled(ghost, Theme::fg(theme.dim)));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), inner);
    let x = inner.x + 2 + width(&prompt.input) as u16;
    if x < inner.right() {
        frame.set_cursor_position((x, inner.y));
    }

    if prompt.mode == PromptMode::Command && !prompt.suggestions.is_empty() {
        draw_suggestions(frame, body, app, theme);
    }
}

fn draw_suggestions(frame: &mut Frame, body: Rect, app: &App, theme: &Theme) {
    let Some(prompt) = &app.prompt else { return };
    let shown = prompt.suggestions.len().min(MAX_SUGGESTIONS);
    // Keep the selected suggestion in the window.
    let start = prompt.selected.saturating_sub(shown - 1);
    let items = &prompt.suggestions[start..start + shown];

    let name_w = items
        .iter()
        .map(|s| width(&s.suggestion.name))
        .max()
        .unwrap_or(0);
    let alias_w = items
        .iter()
        .map(|s| s.suggestion.alias.as_deref().map_or(0, width))
        .max()
        .unwrap_or(0);
    let kind_w = items
        .iter()
        .map(|s| width(&s.suggestion.kind))
        .max()
        .unwrap_or(0);
    let count_w = items
        .iter()
        .map(|s| s.count.map_or(0, |c| c.to_string().len()))
        .max()
        .unwrap_or(0);
    let line_w = 1 + name_w + 2 + alias_w + 2 + kind_w + 2 + count_w + 1;
    // Inside the body box, clear of its border and title.
    let room = Rect {
        x: body.x + 2,
        y: body.y + 1,
        width: body.width.saturating_sub(4),
        height: body.height.saturating_sub(2),
    };
    let box_w = ((line_w + 2) as u16).min(room.width);
    let box_h = ((shown + 2) as u16).min(room.height);
    if box_h < 3 {
        return;
    }
    let area = Rect {
        width: box_w,
        height: box_h,
        ..room
    };
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Theme::fg(theme.border));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);

    let room = inner.width as usize;
    let lines: Vec<Line> = items
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let alias = s.suggestion.alias.as_deref().unwrap_or("");
            let count = s.count.map(|c| c.to_string()).unwrap_or_default();
            let text = format!(
                " {:name_w$}  {:alias_w$}  {:kind_w$}  {:>count_w$} ",
                s.suggestion.name, alias, s.suggestion.kind, count
            );
            let text = cut(&text, room);
            if start + i == prompt.selected {
                let fill = room.saturating_sub(width(&text));
                Line::styled(format!("{text}{}", " ".repeat(fill)), theme.cursor())
            } else {
                Line::from(vec![
                    Span::styled(format!(" {:name_w$}  ", s.suggestion.name), theme.value()),
                    Span::styled(format!("{alias:alias_w$}  "), Theme::fg(theme.key)),
                    Span::styled(
                        format!("{:kind_w$}  ", s.suggestion.kind),
                        Theme::fg(theme.title),
                    ),
                    Span::styled(format!("{count:>count_w$} "), Theme::fg(theme.dim)),
                ])
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}
