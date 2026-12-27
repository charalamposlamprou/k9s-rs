//! Pulses: a tile per kind (count, a bar of health segments, counts by
//! health), then the last hour's warnings. Counts are kept by each table as
//! batches arrive; a frame only reads them.

use app::App;
use app::layout::pulse_layout;
use app::pulses::{PulsesView, Tile};
use model::columns::cut;
use model::feed::NodeShare;
use model::health::Health;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme::Theme;

const LABEL_WIDTH: usize = 13;
/// In a dense tile, the label and the count.
const DENSE_LABEL: usize = 12;
const DENSE_COUNT: usize = 5;
const BAR_WIDTH: usize = 16;
/// Room kept for the breakdown before the bar shrinks, down to 6 cells.
const BREAKDOWN_ROOM: usize = 22;
const MARKS_WIDTH: usize = 14;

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

pub fn draw(frame: &mut Frame, area: Rect, view: &PulsesView, app: &App, theme: &Theme) {
    let layout = pulse_layout(app.width, app.height, app.chrome(), view.tiles.len());
    let (columns, width) = (layout.columns, layout.tile_width as usize);
    let mut lines: Vec<Line> =
        vec![headline(view, theme), nodes_use(app, area.width as usize, theme)];
    for (r, row) in view.tiles.chunks(columns).enumerate() {
        let mut spans = vec![Span::raw(" ")];
        for (i, tile) in row.iter().enumerate() {
            if i > 0 {
                spans.push(Span::raw(" ".repeat(layout.gap as usize)));
            }
            let focused = view.focus == Some(r * columns + i);
            spans.extend(if layout.dense {
                dense_spans(tile, width, focused, theme)
            } else {
                tile_spans(tile, width, focused, theme)
            });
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
            crate::body::draw_table(frame, table_area, warnings, app.now, &[], theme);
        }
    }
}

/// `2 failing · 3 progressing · 1 node not ready (CronJobs loading…)`, or
/// `All healthy`.
fn headline(view: &PulsesView, theme: &Theme) -> Line<'static> {
    let h = view.headline();
    let mut spans = vec![Span::raw(" ")];
    let mut parts: Vec<(String, ratatui::style::Color)> = Vec::new();
    if h.failing > 0 {
        parts.push((format!("{} failing", h.failing), theme.error));
    }
    if h.progressing > 0 {
        parts.push((format!("{} progressing", h.progressing), theme.warn));
    }
    if h.nodes_not_ready > 0 {
        let s = if h.nodes_not_ready == 1 { "" } else { "s" };
        parts.push((format!("{} node{s} not ready", h.nodes_not_ready), theme.error));
    }
    if parts.is_empty() && h.loading.len() < view.tiles.len() {
        spans.push(Span::styled("All healthy", Theme::bold(theme.ok)));
    }
    for (i, (text, color)) in parts.into_iter().enumerate() {
        if i > 0 {
            spans.push(Span::styled(" · ", Theme::fg(theme.dim)));
        }
        spans.push(Span::styled(text, Theme::bold(color)));
    }
    if !h.loading.is_empty() {
        spans.push(Span::styled(
            format!("  ({} loading…)", h.loading.join(", ")),
            Theme::fg(theme.dim),
        ));
    }
    Line::from(spans)
}

/// `CPU 42% MEM 54% · busiest CPU node-a 90% · MEM node-b 88%`, the names
/// cut to fit; `no metrics-server` without one.
fn nodes_use(app: &App, room: usize, theme: &Theme) -> Line<'static> {
    let Some(u) = &app.usage else {
        let text = if app.usage_known { " no metrics-server" } else { "" };
        return Line::styled(text, Theme::fg(theme.dim));
    };
    let total = format!("CPU {}% MEM {}%", u.cpu, u.mem);
    // ` … · busiest CPU  100% · MEM  100%`: what is left is for the names.
    let left = room.saturating_sub(total.len() + 33);
    let mut spans = vec![Span::raw(" "), Span::styled(total, theme.value())];
    let mut busiest = |what: &str, share: &Option<NodeShare>, name: usize| {
        let Some(NodeShare { node, percent }) = share else { return };
        // A cloud node's name says enough before its domain.
        let short = node.split('.').next().unwrap_or(node);
        spans.push(Span::styled(format!(" · {what} "), Theme::fg(theme.dim)));
        spans.push(Span::styled(format!("{} {percent}%", cut(short, name)), theme.value()));
    };
    busiest("busiest CPU", &u.busiest_cpu, left / 2);
    busiest("MEM", &u.busiest_mem, left / 2);
    Line::from(spans)
}

fn label_style(tile: &Tile, focused: bool, theme: &Theme) -> ratatui::style::Style {
    let lost = tile.view.stale.is_some() && !tile.view.forbidden();
    if focused { theme.cursor() } else { Theme::bold(if lost { theme.error } else { theme.title }) }
}

/// The breakdown's parts that fit after `used` cells of `width`, problems
/// first, then blanks up to `width`.
fn breakdown_spans(
    tile: &Tile,
    mut used: usize,
    width: usize,
    gap: &str,
    theme: &Theme,
) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    for (text, health) in &tile.breakdown {
        let piece = format!("{gap}{text}");
        let len = piece.chars().count();
        if used + len > width {
            break;
        }
        used += len;
        let style =
            if *health == Health::Ok { Theme::fg(theme.dim) } else { theme.health(*health) };
        spans.push(Span::styled(piece, style));
    }
    spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
    spans
}

/// A tile on a small screen: the counts that aren't zero, no bar.
fn dense_spans(tile: &Tile, width: usize, focused: bool, theme: &Theme) -> Vec<Span<'static>> {
    let table = &tile.view.table;
    let label = format!("{:<DENSE_LABEL$}", tile.label);
    let mut spans = vec![Span::styled(label, label_style(tile, focused, theme))];
    let mut used = DENSE_LABEL + DENSE_COUNT;
    let note = if tile.view.forbidden() {
        Some("no access")
    } else if tile.view.loading {
        Some("…")
    } else {
        None
    };
    if let Some(note) = note {
        let text = format!("{note:>DENSE_COUNT$}");
        let fill = width.saturating_sub(DENSE_LABEL + text.chars().count());
        spans.push(Span::styled(text, Theme::fg(theme.dim)));
        spans.push(Span::raw(" ".repeat(fill)));
        return spans;
    }
    spans.push(Span::styled(format!("{:>DENSE_COUNT$}", table.total()), theme.value()));
    let colors = [theme.ok, theme.warn, theme.error, theme.done];
    for ((mark, count), color) in MARKS.iter().zip(table.health_counts()).zip(colors) {
        if count > 0 {
            let text = format!(" {mark}{count}");
            used += text.chars().count();
            spans.push(Span::styled(text, Theme::fg(color)));
        }
    }
    spans.extend(breakdown_spans(tile, used, width, " ", theme));
    spans
}

/// Ok, warning, error, done.
const MARKS: [&str; 4] = ["✓", "◐", "✗", "●"];

fn tile_spans(tile: &Tile, width: usize, focused: bool, theme: &Theme) -> Vec<Span<'static>> {
    let table = &tile.view.table;
    let [ok, warn, error, done] = table.health_counts();
    let label = format!("{:<LABEL_WIDTH$}", tile.label);
    let mut spans = vec![Span::styled(label, label_style(tile, focused, theme))];
    // One bar width for every tile, so the bars line up.
    let bar_width =
        width.saturating_sub(LABEL_WIDTH + 6 + MARKS_WIDTH + BREAKDOWN_ROOM).clamp(6, BAR_WIDTH);
    if tile.view.forbidden() {
        let text = "no access";
        spans.push(Span::styled(text, Theme::fg(theme.dim)));
        spans.push(Span::raw(" ".repeat(width.saturating_sub(LABEL_WIDTH + text.len()))));
        return spans;
    }
    if tile.view.loading {
        spans.push(Span::styled(format!("{:>5} ", "…"), Theme::fg(theme.dim)));
        spans.push(Span::styled("░".repeat(bar_width), Theme::fg(theme.dim)));
        let used = LABEL_WIDTH + 6 + bar_width;
        spans.push(Span::raw(" ".repeat(width.saturating_sub(used))));
        return spans;
    }
    spans.push(Span::styled(format!("{:>5} ", table.total()), theme.value()));
    let counts = [ok, warn, error, done];
    let colors = [theme.ok, theme.warn, theme.error, theme.done];
    for (cells, color) in segments(counts, bar_width).into_iter().zip(colors) {
        if cells > 0 {
            spans.push(Span::styled("▇".repeat(cells), Theme::fg(color)));
        }
    }
    if counts.iter().sum::<usize>() == 0 {
        spans.push(Span::styled("░".repeat(bar_width), Theme::fg(theme.dim)));
    }
    let mut used = LABEL_WIDTH + 6 + bar_width;
    for (mark, (count, color)) in MARKS.iter().zip(counts.iter().zip(colors)) {
        let text = format!(" {mark}{count}");
        used += text.chars().count();
        spans.push(Span::styled(text, Theme::fg(if *count == 0 { theme.dim } else { color })));
    }
    // The breakdown in what room is left, problems first.
    spans.extend(breakdown_spans(tile, used, width, "  ", theme));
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
