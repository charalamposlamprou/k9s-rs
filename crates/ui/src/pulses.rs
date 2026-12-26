//! Pulses: a tile per kind (count, a bar of health segments, counts by
//! health), then the last hour's warnings. Counts are kept by each table as
//! batches arrive; a frame only reads them.

use app::layout::{TILE_GAP, TILE_WIDTH, pulse_columns};
use app::pulses::{PulsesView, Tile};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme::Theme;

const LABEL_WIDTH: usize = 13;
const BAR_WIDTH: usize = 16;

pub fn title(view: &PulsesView, theme: &Theme) -> Line<'static> {
    Line::from(vec![
        Span::raw(" "),
        Span::styled("Pulses", Theme::bold(theme.title)),
        Span::styled("(", Theme::fg(theme.title)),
        Span::styled(
            view.namespace.clone().unwrap_or_else(|| "all".into()),
            Theme::bold(theme.namespace),
        ),
        Span::styled(") ", Theme::fg(theme.title)),
    ])
}

pub fn draw(frame: &mut Frame, area: Rect, view: &PulsesView, now: i64, theme: &Theme) {
    let columns = pulse_columns(frame.area().width);
    let mut lines: Vec<Line> = Vec::new();
    for row in view.tiles.chunks(columns) {
        let mut spans = vec![Span::raw(" ")];
        for (i, tile) in row.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(" ".repeat(TILE_GAP as usize)));
            }
            spans.extend(tile_spans(tile, theme));
        }
        lines.push(Line::from(spans));
    }
    let tile_lines = lines.len() as u16;
    let warnings = &view.warnings;
    lines.push(Line::default());
    let mut heading = vec![
        Span::raw(" "),
        Span::styled("Warnings", Theme::bold(theme.title)),
        Span::styled("(last hour)", Theme::fg(theme.title)),
        Span::styled(format!("[{}]", warnings.table.len()), theme.value()),
    ];
    if warnings.stale.is_some() {
        heading.push(Span::styled(" [stale]", Theme::bold(theme.error)));
    }
    lines.push(Line::from(heading));
    frame.render_widget(Paragraph::new(lines), area);

    let top = tile_lines + 2;
    if area.height > top {
        let table_area = Rect { y: area.y + top, height: area.height - top, ..area };
        if warnings.table.total() == 0 && !warnings.loading {
            let quiet = Line::styled(" No warnings", Theme::fg(theme.dim));
            frame.render_widget(Paragraph::new(quiet), table_area);
        } else {
            crate::body::draw_table(frame, table_area, warnings, now, &[], theme);
        }
    }
}

fn tile_spans(tile: &Tile, theme: &Theme) -> Vec<Span<'static>> {
    let table = &tile.view.table;
    let [ok, warn, error, done] = table.health_counts();
    let label_color = if tile.view.stale.is_some() { theme.error } else { theme.title };
    let mut spans =
        vec![Span::styled(format!("{:<LABEL_WIDTH$}", tile.label), Theme::bold(label_color))];
    if tile.view.loading {
        spans.push(Span::styled(format!("{:>5} ", "…"), Theme::fg(theme.dim)));
        spans.push(Span::styled("░".repeat(BAR_WIDTH), Theme::fg(theme.dim)));
        let used = LABEL_WIDTH + 6 + BAR_WIDTH;
        spans.push(Span::raw(" ".repeat(TILE_WIDTH as usize - used)));
        return spans;
    }
    spans.push(Span::styled(format!("{:>5} ", table.total()), theme.value()));
    let counts = [ok, warn, error, done];
    let colors = [theme.ok, theme.warn, theme.error, theme.done];
    for (cells, color) in segments(counts, BAR_WIDTH).into_iter().zip(colors) {
        if cells > 0 {
            spans.push(Span::styled("▇".repeat(cells), Theme::fg(color)));
        }
    }
    if counts.iter().sum::<usize>() == 0 {
        spans.push(Span::styled("░".repeat(BAR_WIDTH), Theme::fg(theme.dim)));
    }
    let mut used = LABEL_WIDTH + 6 + BAR_WIDTH;
    for (mark, (count, color)) in ["✓", "◐", "✗", "●"].iter().zip(counts.iter().zip(colors))
    {
        let text = format!(" {mark}{count}");
        used += text.chars().count();
        spans.push(Span::styled(text, Theme::fg(if *count == 0 { theme.dim } else { color })));
    }
    spans.push(Span::raw(" ".repeat((TILE_WIDTH as usize).saturating_sub(used))));
    spans
}

/// Cells per health in a bar `width` wide, in proportion, every non-zero
/// count getting at least one cell.
pub fn segments(counts: [usize; 4], width: usize) -> [usize; 4] {
    let total: usize = counts.iter().sum();
    if total == 0 {
        return [0; 4];
    }
    let mut cells = counts.map(|c| if c == 0 { 0 } else { (c * width / total).max(1) });
    // Hand out or take back cells, largest counts first, to fill exactly.
    let mut order: Vec<usize> = (0..4).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(counts[i]));
    while cells.iter().sum::<usize>() < width {
        let i = order.iter().copied().find(|&i| counts[i] > 0).expect("a non-zero count");
        cells[i] += 1;
    }
    while cells.iter().sum::<usize>() > width {
        let Some(i) = order.iter().copied().find(|&i| cells[i] > 1) else { break };
        cells[i] -= 1;
    }
    cells
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_fill_the_bar_in_proportion() {
        assert_eq!(segments([43, 1, 2, 2], 16), [13, 1, 1, 1]);
        assert_eq!(segments([3, 0, 0, 0], 16), [16, 0, 0, 0]);
        assert_eq!(segments([1, 1, 1, 1], 16), [4, 4, 4, 4]);
        assert_eq!(segments([0, 0, 0, 0], 16), [0, 0, 0, 0]);
        assert_eq!(segments([1000, 1, 0, 0], 16).iter().sum::<usize>(), 16);
    }
}
