//! The resource table. Drawn straight into the buffer, and only the rows
//! that fit, from cells formatted when the watch delivered them: a frame
//! costs the same with 50 rows or 5,000, and allocates nothing per row.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};

use super::theme;
use crate::app::TableView;
use crate::model::age::{self, AgeBuf};
use crate::model::columns::ColKind;
use crate::model::table::SortKey;

/// Space between columns.
const GAP: u16 = 2;
/// NAME is cut no shorter than this to fit other columns.
const MIN_NAME: u16 = 20;

/// Draws `view` and returns how many rows fit, for paging.
pub fn draw(buf: &mut Buffer, area: Rect, view: &mut TableView, now: i64) -> usize {
    // Rows below the border and the header line.
    let height = area.height.saturating_sub(3) as usize;
    let offset = view.model.scroll(height);
    let model = &view.model;
    let count = if model.loaded() { model.len().to_string() } else { "…".into() };
    let title = Line::from(vec![
        Span::styled(format!(" {}", view.title()), theme::title()),
        Span::styled(format!("[{count}] "), theme::count()),
    ]);
    let block = Block::bordered().border_type(BorderType::Rounded).border_style(theme::border()).title(title);
    let inner = block.inner(area);
    block.render(area, buf);
    if inner.height == 0 || inner.width == 0 {
        return 0;
    }

    let show_ns = view.shows_namespace();
    let cols = &model.columns.columns;
    let widths = model.widths();
    let sort = model.sort();
    // (header, width, kind, sort key, cell index); cell index None = ns/name.
    let mut layout: Vec<(&str, u16, ColKind, SortKey, Option<usize>)> = Vec::with_capacity(cols.len() + 2);
    if show_ns {
        layout.push(("NAMESPACE", widths[0] as u16, ColKind::Text, SortKey::Namespace, None));
    }
    layout.push(("NAME", widths[1] as u16, ColKind::Text, SortKey::Name, None));
    for (i, c) in cols.iter().enumerate() {
        layout.push((c.name.as_str(), widths[i + 2] as u16, c.kind, SortKey::Column(i), Some(i)));
    }
    // NAME keeps its natural width, and gives way (down to MIN_NAME) when
    // the columns don't fit.
    let name_col = usize::from(show_ns);
    let total: u16 = layout.iter().map(|c| c.1 + GAP).sum();
    if total > inner.width {
        let natural = layout[name_col].1;
        let floor = natural.min(MIN_NAME);
        layout[name_col].1 = natural.saturating_sub(total - inner.width).max(floor);
    }

    // Header.
    let mut x = inner.x;
    for (name, w, kind, key, _) in &layout {
        let w = (*w).min(inner.right().saturating_sub(x));
        if w == 0 {
            break;
        }
        let arrow = if sort.key == *key { if sort.desc { "↓" } else { "↑" } } else { "" };
        let (style, arrow_style) = (theme::header(), theme::sort_arrow());
        let label_w = name.len() as u16 + arrow.chars().count() as u16;
        let start = if *kind == ColKind::Number { x + w.saturating_sub(label_w) } else { x };
        let (end, _) = buf.set_stringn(start, inner.y, name, w as usize, style);
        buf.set_stringn(end, inner.y, arrow, (x + w).saturating_sub(end) as usize, arrow_style);
        x += w + GAP;
    }

    let cursor = model.cursor();
    let mut age_buf = AgeBuf::default();
    if let Some(err) = &view.error {
        let y = inner.y + 1;
        if inner.height > 1 && model.is_empty() {
            buf.set_stringn(inner.x, y, err, inner.width as usize, theme::error());
        }
    } else if model.loaded() && model.is_empty() && inner.height > 1 {
        buf.set_stringn(inner.x, inner.y + 1, "no resources", inner.width as usize, theme::label());
    }
    for (line, pos) in (offset..model.len().min(offset + height)).enumerate() {
        let Some(row) = model.row(pos) else { break };
        let y = inner.y + 1 + line as u16;
        let selected = pos == cursor;
        let style = if selected { theme::selected() } else { theme::health(row.health) };
        if selected {
            buf.set_style(Rect::new(inner.x, y, inner.width, 1), style);
        }
        let mut x = inner.x;
        for (i, (_, w, kind, _, cell)) in layout.iter().enumerate() {
            let w = (*w).min(inner.right().saturating_sub(x));
            if w == 0 {
                break;
            }
            let text: &str = match cell {
                None if show_ns && i == 0 => &row.namespace,
                None => &row.name,
                Some(_) if *kind == ColKind::Age => row.created.map_or("", |t| age::format(t, now, &mut age_buf)),
                Some(c) => row.cells.get(*c).map_or("", String::as_str),
            };
            let start = if *kind == ColKind::Number { x + w.saturating_sub(text.chars().count() as u16) } else { x };
            buf.set_stringn(start, y, text, (x + w - start) as usize, style);
            x += w + GAP;
        }
    }
    height
}
