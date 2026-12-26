//! The confirm dialog, centred over the body: what will happen, the input
//! when the answer must be typed, and the keys.

use app::App;
use model::columns::{cut, width};
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::style::Modifier;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use crate::theme::Theme;

const MAX_WIDTH: u16 = 70;

pub fn draw(frame: &mut Frame, body: Rect, app: &App, theme: &Theme) {
    let Some(dialog) = &app.dialog else { return };
    let mut lines: Vec<Line> =
        dialog.lines.iter().map(|l| Line::styled(l.clone(), theme.value())).collect();
    lines.push(Line::default());
    if dialog.typed() {
        let ok = dialog.ready();
        lines.push(Line::from(vec![
            Span::styled("> ", Theme::bold(theme.key)),
            Span::styled(dialog.input.clone(), {
                let style = Theme::bold(if ok { theme.ok } else { theme.value });
                // A prefilled value shows as selected: typing replaces it.
                if dialog.prefilled { style.add_modifier(Modifier::REVERSED) } else { style }
            }),
        ]));
        lines.push(Line::default());
        lines.push(keys(&[("enter", dialog.verb()), ("esc", "Cancel")], theme));
    } else {
        lines.push(keys(&[("y", dialog.verb()), ("n", "Cancel")], theme));
    }

    let content = lines.iter().map(|l| l.width()).max().unwrap_or(0) as u16;
    let w = (content + 4).clamp(30, MAX_WIDTH).min(body.width);
    let h = (lines.len() as u16 + 2).min(body.height);
    let area = Rect {
        x: body.x + (body.width - w) / 2,
        y: body.y + (body.height - h) / 2,
        width: w,
        height: h,
    };
    let room = w.saturating_sub(4) as usize;
    let lines: Vec<Line> = lines
        .into_iter()
        .map(|l| {
            if l.width() <= room {
                return l;
            }
            let text: String = l.spans.iter().map(|s| s.content.as_ref()).collect();
            Line::styled(cut(&text, room), l.style)
        })
        .collect();
    let color = if dialog.destructive() { theme.error } else { theme.warn };
    let block = Block::new()
        .borders(Borders::ALL)
        .border_style(Theme::fg(color))
        .title(Span::styled(format!(" {} ", dialog.title), Theme::bold(color)))
        .title_alignment(Alignment::Center);
    let inner = block.inner(area);
    frame.render_widget(Clear, area);
    frame.render_widget(block, area);
    let text_area = Rect { x: inner.x + 1, width: inner.width.saturating_sub(2), ..inner };
    frame.render_widget(Paragraph::new(lines), text_area);
    if dialog.typed() {
        let y = text_area.y + dialog.lines.len() as u16 + 1;
        let x = text_area.x + 2 + width(&dialog.input) as u16;
        if y < text_area.bottom() && x < text_area.right() {
            frame.set_cursor_position((x, y));
        }
    }
}

fn keys(keys: &[(&str, &str)], theme: &Theme) -> Line<'static> {
    let mut spans = Vec::new();
    for (key, label) in keys {
        spans.push(Span::styled(format!("<{key}>"), Theme::fg(theme.key)));
        spans.push(Span::raw(format!(" {label}  ")));
    }
    Line::from(spans)
}
