//! The Xray view: trees of how objects relate, one line a node, drawn with
//! tree lines, a plain kind tag and each node's state in the table colours.

use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Widget};

use super::explain::wrap;
use super::theme;
use crate::app::XrayView;
use crate::model::xray::{Flat, Node, NodeKind, node};

/// What goes before a node: a tree line per level under the roots.
fn prefix(f: &Flat) -> String {
    let mut s = String::new();
    for (i, last) in f.last.iter().enumerate().skip(1) {
        let end = i == f.last.len() - 1;
        s.push_str(match (end, *last) {
            (true, true) => "└─ ",
            (true, false) => "├─ ",
            (false, true) => "   ",
            (false, false) => "│  ",
        });
    }
    s
}

/// A node's line: `Deployment` (the kind tag, dim), `web` and its state in
/// its health colour, how it's used, `(+)` when folded. On the cursor, all
/// in the cursor's colours.
fn line(f: &Flat, n: &Node, selected: bool) -> Line<'static> {
    let health = theme::health(n.health);
    let pick = |s: Style| if selected { theme::cursor(n.health) } else { s };
    let mut spans = vec![Span::styled(prefix(f), pick(theme::border()))];
    match (&n.kind, n.label.split_once(' ')) {
        (NodeKind::Object(_) | NodeKind::Container { .. }, Some((tag, name))) => {
            spans.push(Span::styled(format!("{tag} "), pick(theme::label())));
            spans.push(Span::styled(name.to_owned(), pick(health)));
        }
        (NodeKind::Note(_), _) if n.health != crate::model::row::Health::Ok => {
            spans.push(Span::styled(n.label.clone(), pick(health)));
        }
        _ => spans.push(Span::styled(n.label.clone(), pick(theme::label()))),
    }
    if !n.state.is_empty() {
        spans.push(Span::styled(format!("  {}", n.state), pick(health)));
    }
    if let Some(how) = &n.how {
        spans.push(Span::styled(format!("  [{how}]"), pick(theme::label())));
    }
    if n.collapsed && !n.children.is_empty() {
        spans.push(Span::styled("  (+)", pick(theme::key())));
    }
    Line::from(spans)
}

pub fn draw(buf: &mut Buffer, area: Rect, view: &mut XrayView) {
    let mut title = vec![Span::styled(format!(" {} ", view.title()), theme::title())];
    if !view.filter.is_empty() {
        title.push(Span::styled(format!("/{} ", view.filter), theme::filter()));
    }
    if view.faults {
        title.push(Span::styled("faults ", theme::warn()));
    }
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
    if view.lines.is_empty() {
        let text = if view.loading {
            "loading…"
        } else if !view.filter.is_empty() || view.faults {
            "nothing matches"
        } else {
            ""
        };
        buf.set_stringn(inner.x, inner.y, text, width, theme::label());
        return;
    }
    // Keep the cursor on screen.
    let height = view.height.max(1);
    view.selected = view.selected.min(view.lines.len() - 1);
    view.top = view.top.min(view.selected).min(view.lines.len().saturating_sub(height));
    if view.selected >= view.top + height {
        view.top = view.selected + 1 - height;
    }
    for (y, (i, f)) in view.lines.iter().enumerate().skip(view.top).take(height).enumerate() {
        let Some(n) = node(&view.roots, &f.node_path) else { continue };
        let selected = i == view.selected;
        let row = Rect { x: inner.x, y: inner.y + y as u16, width: inner.width, height: 1 };
        if selected {
            buf.set_style(row, theme::cursor(n.health));
        }
        buf.set_line(row.x, row.y, &line(f, n, selected), row.width);
    }
}
