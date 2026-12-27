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
/// Before the prompt's `:` or `/`.
const MARK: &str = " > ";
const HEADER: [&str; 5] = ["RESOURCE", "ALIAS", "KIND", "GROUP", "COUNT"];
const KEYS: [(&str, &str); 4] =
    [("tab", "complete"), ("↑↓", "choose"), ("enter", "open"), ("esc", "cancel")];

pub fn draw(frame: &mut Frame, area: Rect, body: Rect, app: &App, theme: &Theme) {
    let Some(prompt) = &app.prompt else { return };
    let (sigil, color) = match prompt.mode {
        PromptMode::Command => (":", theme.title),
        PromptMode::Filter => ("/", theme.label),
    };
    let block = Block::new().borders(Borders::ALL).border_style(Theme::fg(color));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let mut spans = vec![
        Span::styled(MARK, Theme::bold(theme.label)),
        Span::styled(sigil, Theme::bold(color)),
        Span::styled(prompt.input.clone(), theme.value()),
    ];
    if let Some(ghost) = app.ghost() {
        spans.push(Span::styled(ghost, Theme::fg(theme.dim)));
    }
    frame.render_widget(Paragraph::new(Line::from(spans)), inner);
    let x = inner.x + (width(MARK) + 1 + width(&prompt.input)) as u16;
    if x < inner.right() {
        frame.set_cursor_position((x, inner.y));
    }

    if prompt.mode == PromptMode::Command && !prompt.suggestions.is_empty() {
        draw_suggestions(frame, body, app, theme);
    }
}

fn draw_suggestions(frame: &mut Frame, body: Rect, app: &App, theme: &Theme) {
    let Some(prompt) = &app.prompt else { return };
    // Inside the body box, clear of its border and title.
    let room = Rect {
        x: body.x + 2,
        y: body.y + 1,
        width: body.width.saturating_sub(4),
        height: body.height.saturating_sub(2),
    };
    // Recent commands and namespaces have no kind to put under a header.
    let kinds = prompt.suggestions.iter().any(|s| !s.suggestion.group.is_empty());
    // A low screen keeps its lines for the suggestions.
    let extra = if room.height < 8 { 0 } else { 1 + kinds as usize };
    let lines_room = (room.height as usize).saturating_sub(2 + extra);
    let shown = prompt.suggestions.len().min(MAX_SUGGESTIONS).min(lines_room);
    if shown == 0 {
        return;
    }
    // Keep the selected suggestion in the window.
    let start = prompt.selected.saturating_sub(shown - 1);
    let rows: Vec<[String; 5]> = prompt.suggestions[start..start + shown]
        .iter()
        .map(|p| {
            let s = &p.suggestion;
            let count = p.count.map(|c| c.to_string()).unwrap_or_default();
            [
                s.name.clone(),
                s.alias.clone().unwrap_or_default(),
                s.kind.clone(),
                s.group.clone(),
                count,
            ]
        })
        .collect();
    let header = (kinds && extra > 1).then(|| HEADER.map(String::from));
    let widths: [usize; 5] = std::array::from_fn(|i| {
        rows.iter().chain(&header).map(|r| width(&r[i])).max().unwrap_or(0)
    });
    // A column nothing is in takes no room.
    let cell = |row: &[String; 5], i: usize| match widths[i] {
        0 => String::new(),
        // Counts line up at the right.
        w if i == 4 => format!("{}{}  ", " ".repeat(w - width(&row[i])), row[i]),
        w => format!("{}{}  ", row[i], " ".repeat(w - width(&row[i]))),
    };
    let keys = crate::crumbs::hint_spans(&KEYS, theme);
    let keys_width = keys.iter().map(|s| width(&s.content)).sum::<usize>() + 2;
    let line_width = widths.iter().filter(|w| **w > 0).map(|w| w + 2).sum::<usize>();
    let area = Rect {
        width: (line_width.max(if extra > 0 { keys_width } else { 0 }) as u16 + 2).min(room.width),
        height: (shown + extra + 2) as u16,
        ..room
    };
    let block = Block::new().borders(Borders::ALL).border_style(Theme::fg(theme.border));
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);

    let text = |row: &[String; 5]| format!(" {}", (0..5).map(|i| cell(row, i)).collect::<String>());
    let mut lines: Vec<Line> = Vec::new();
    lines.extend(header.iter().map(|h| Line::styled(text(h), Theme::fg(theme.dim))));
    for (i, row) in rows.iter().enumerate() {
        if start + i == prompt.selected {
            let text = cut(text(row).trim_end(), inner.width as usize);
            let fill = (inner.width as usize).saturating_sub(width(&text));
            lines.push(Line::styled(format!("{text}{}", " ".repeat(fill)), theme.cursor()));
            continue;
        }
        let styles = [
            theme.value(),
            Theme::fg(theme.key),
            Theme::fg(theme.title),
            Theme::fg(theme.dim),
            Theme::fg(theme.value),
        ];
        let mut spans = vec![Span::raw(" ")];
        spans.extend((0..5).map(|i| Span::styled(cell(row, i), styles[i])));
        lines.push(Line::from(spans));
    }
    if extra > 0 {
        let mut spans = vec![Span::raw(" ")];
        spans.extend(keys);
        lines.push(Line::from(spans));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}
