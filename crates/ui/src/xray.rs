//! The Xray tree: each line its tree prefix, kind, name, state coloured by
//! health and how it is used; the cursor line highlighted.

use app::xray::XrayView;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme::Theme;

/// What the reason a tree isn't current is cut to, in the title.
const STALE_WIDTH: usize = 30;

pub fn title(view: &XrayView, theme: &Theme) -> Line<'static> {
    let mut spans = vec![
        Span::raw(" "),
        Span::styled(format!("Xray({})", view.title()), Theme::bold(theme.title)),
    ];
    if let Some(ns) = &view.namespace {
        spans.push(Span::styled("(", Theme::fg(theme.title)));
        spans.push(Span::styled(ns.clone(), Theme::bold(theme.namespace)));
        spans.push(Span::styled(")", Theme::fg(theme.title)));
    }
    if !view.filter.is_empty() {
        spans.push(Span::styled(format!(" </{}>", view.filter), Theme::fg(theme.label)));
    }
    if view.faults {
        spans.push(Span::styled(" <faults>", Theme::fg(theme.warn)));
    }
    if let Some(why) = &view.stale {
        let why = model::columns::cut(why, STALE_WIDTH);
        spans.push(Span::styled(format!(" ⟳ not current: {why}"), Theme::bold(theme.warn)));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

pub fn draw(frame: &mut Frame, area: Rect, view: &XrayView, theme: &Theme) {
    if view.loading {
        frame.render_widget(Paragraph::new(Line::styled(" Loading…", Theme::fg(theme.dim))), area);
        return;
    }
    if let Some(e) = &view.error {
        frame.render_widget(
            Paragraph::new(Line::styled(format!(" {e}"), Theme::fg(theme.error))),
            area,
        );
        return;
    }
    if view.shown_len() == 0 && view.filter.is_empty() && !view.faults {
        let text = match &view.namespace {
            Some(ns) => format!(" Nothing in {ns}. `:xray {} all` looks everywhere.", view.title()),
            None => " Nothing to show.".to_string(),
        };
        frame.render_widget(Paragraph::new(Line::styled(text, Theme::fg(theme.dim))), area);
        return;
    }
    let rows = area.height as usize;
    let lines: Vec<Line> = view
        .shown()
        .enumerate()
        .skip(view.scroll)
        .take(rows)
        .map(|(i, (node, prefix))| {
            if i == view.selected {
                let mut text = format!(" {prefix}{} {} {}", node.kind, node.name, node.info);
                if let Some(how) = &node.how {
                    text.push_str(&format!(" [{how}]"));
                }
                let fill = (area.width as usize).saturating_sub(model::columns::width(&text));
                text.push_str(&" ".repeat(fill));
                return Line::styled(text, theme.cursor());
            }
            let mut spans = vec![Span::styled(format!(" {prefix}"), Theme::fg(theme.border))];
            if !node.kind.is_empty() {
                spans.push(Span::styled(format!("{} ", node.kind), Theme::fg(theme.label)));
            }
            spans.push(Span::styled(node.name.clone(), Theme::bold(theme.value)));
            if !node.info.is_empty() {
                spans.push(Span::styled(format!("  {}", node.info), theme.health(node.health)));
            }
            if let Some(how) = &node.how {
                spans.push(Span::styled(format!("  [{how}]"), Theme::fg(theme.dim)));
            }
            Line::from(spans)
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), area);
}
