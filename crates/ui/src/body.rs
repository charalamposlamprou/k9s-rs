//! The body box, with the view's title centred on its top border, and the
//! table drawn inside it.

use app::{App, TableView, TextKind, TextView, View};
use model::columns::{GAP, Layout, cut, fit_from, width};
use model::table::format_age;
use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Paragraph};

use crate::theme::Theme;

pub fn draw(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let title = match app.top() {
        Some(View::Table(t)) => table_title(t, app.now, theme),
        Some(View::Text(t)) => text_title(t, theme),
        Some(View::Logs(l)) => crate::logs::title(l, theme),
        Some(View::Pulses(p)) => crate::pulses::title(p, theme),
        Some(View::Xray(x)) => crate::xray::title(x, theme),
        None => Line::default(),
    };
    let block = Block::new()
        .borders(Borders::ALL)
        .border_type(BorderType::Plain)
        .border_style(Theme::fg(theme.border))
        .title(title)
        .title_alignment(Alignment::Center);
    let inner = block.inner(area);
    frame.render_widget(block, area);
    match app.top() {
        Some(View::Table(t)) => {
            // Pods and services with a port-forward are marked ⇄.
            let service = t.kind().is_some_and(|k| k.plural == "services");
            let forwarded: Vec<(String, String)> = app
                .forwards
                .iter()
                .filter(|f| f.service == service)
                .map(|f| (f.namespace.clone(), f.pod.clone()))
                .collect();
            draw_table(frame, inner, t, app.now, &forwarded, theme);
            draw_faults(frame, inner, t, theme)
        }
        Some(View::Text(t)) => draw_text(frame, inner, t, theme),
        Some(View::Logs(l)) => {
            let lines = crate::logs::lines(l, inner.height as usize, inner.width as usize, theme);
            frame.render_widget(Paragraph::new(lines), inner);
        }
        Some(View::Pulses(p)) => crate::pulses::draw(frame, inner, p, app, theme),
        Some(View::Xray(x)) => crate::xray::draw(frame, inner, x, theme),
        None => {}
    }
}

/// ` Pods(shop)[12] `, or ` Pods(shop)[5/12] </web> ` when filtered.
fn table_title(view: &TableView, now: i64, theme: &Theme) -> Line<'static> {
    let name = match &view.source {
        app::Source::Kind { kind, .. } => kind.display(),
        app::Source::Contexts => "Contexts".to_string(),
        app::Source::Containers { pod, .. } => format!("Containers({pod})"),
        app::Source::Forwards => "PortForwards".to_string(),
        app::Source::Helm { .. } => "Helm".to_string(),
        app::Source::AppHistory { app, .. } => format!("History(app/{})", app.name),
        app::Source::AppResources { app, resources, .. } => match &resources.remote {
            Some(cluster) => format!("Resources({}) in {cluster}", app.name),
            None => format!("Resources({})", app.name),
        },
        app::Source::CanI { checks, .. } => {
            format!("CanI({})", checks.first().map(|c| c.resource.as_str()).unwrap_or_default())
        }
        app::Source::HelmHistory { name, .. } => format!("History(helm/{name})"),
        app::Source::History { object, .. } => {
            format!(
                "History({}/{})",
                object.kind.split('.').next().unwrap_or_default(),
                object.name
            )
        }
    };
    let mut spans = vec![Span::raw(" "), Span::styled(name, Theme::bold(theme.title))];
    if let Some(ns) = view.namespace() {
        spans.push(Span::styled("(", Theme::fg(theme.title)));
        spans.push(Span::styled(ns.to_string(), Theme::bold(theme.namespace)));
        spans.push(Span::styled(")", Theme::fg(theme.title)));
    }
    let table = &view.table;
    let filtered = !table.filter_text().is_empty() || table.faults_only();
    let count = if filtered {
        format!("[{}/{}]", table.len(), table.total())
    } else {
        format!("[{}]", table.total())
    };
    spans.push(Span::styled(count, theme.value()));
    if !table.filter_text().is_empty() {
        spans.push(Span::styled(format!(" </{}>", table.filter_text()), Theme::fg(theme.label)));
    }
    if table.faults_only() {
        spans.push(Span::styled(" <faults>", Theme::fg(theme.warn)));
    }
    if let app::Source::Kind { about: Some(about), .. } = &view.source {
        spans.push(Span::styled(format!(" <{about}>"), Theme::fg(theme.namespace)));
    }
    if let app::Source::Kind { scope, .. } = &view.source
        && let Some(labels) = &scope.labels
    {
        spans.push(Span::styled(format!(" <-l {labels}>"), Theme::fg(theme.label)));
    }
    if view.forbidden() {
        spans.push(Span::styled(" [no access]", Theme::bold(theme.error)));
    } else if view.stale.is_some() {
        let since = view.stale_since.map(|s| format_age(now - s)).unwrap_or_default();
        spans.push(Span::styled(format!(" ⟳ reconnecting {since}"), Theme::bold(theme.warn)));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

fn text_title(view: &TextView, theme: &Theme) -> Line<'static> {
    let name = match view.kind {
        TextKind::Describe => "Describe",
        TextKind::Yaml => "YAML",
        TextKind::Help => "Help",
        TextKind::Explain => "Explain",
        TextKind::Helm => "Helm",
        TextKind::Config => "Config",
        TextKind::Drift => "Drift",
        TextKind::WhatsNew => "WhatsNew",
    };
    if let Some(helm) = &view.helm {
        let style = if helm.reveal { Theme::bold(theme.warn) } else { Theme::bold(theme.title) };
        return Line::from(vec![Span::raw(" "), Span::styled(helm.title(), style), Span::raw(" ")]);
    }
    let mut spans = vec![Span::raw(" "), Span::styled(name, Theme::bold(theme.title))];
    if let Some(object) = &view.object {
        let path = match &object.namespace {
            Some(ns) => format!("{ns}/{}", object.name),
            None => object.name.clone(),
        };
        spans.push(Span::styled("(", Theme::fg(theme.title)));
        spans.push(Span::styled(path, Theme::bold(theme.namespace)));
        spans.push(Span::styled(")", Theme::fg(theme.title)));
    }
    if view.decoded {
        spans.push(Span::styled(" [decoded]", Theme::bold(theme.warn)));
    }
    spans.push(Span::raw(" "));
    Line::from(spans)
}

pub(crate) fn draw_table(
    frame: &mut Frame,
    area: Rect,
    view: &TableView,
    now: i64,
    forwarded: &[(String, String)],
    theme: &Theme,
) {
    if area.height == 0 || area.width < 2 {
        return;
    }
    let table = &view.table;
    // One cell on the left for the mark.
    let room = area.width as usize - 1;
    let sort = table.sort();
    let names: Vec<String> = table
        .columns()
        .iter()
        .enumerate()
        .map(|(i, name)| match sort.filter(|s| s.column == i) {
            Some(s) => format!("{name}{}", if s.descending { '↓' } else { '↑' }),
            None => name.clone(),
        })
        .collect();
    let layout = fit_from(&names, table.widths(), room, table.col_offset());
    let mut lines = Vec::with_capacity(area.height as usize);

    // The mark column shows `‹` when columns are scrolled away on the left.
    let mut header = vec![if layout.skipped {
        Span::styled("‹", Theme::bold(theme.key))
    } else {
        Span::raw(" ")
    }];
    for (i, col) in layout.columns.iter().enumerate() {
        let name = cut(&names[col.index], col.width);
        header.push(Span::styled(pad(&name, col.width, &layout, i), theme.value()));
    }
    if layout.hidden {
        header.push(Span::raw(" ".repeat(GAP)));
        header.push(Span::styled("›", Theme::bold(theme.key)));
    }
    lines.push(Line::from(header));

    let lost = view.stale.is_some() && !view.forbidden();
    if view.forbidden() {
        // The server's reason, in full.
        let reason = view.stale.as_deref().unwrap_or_default();
        let room = (area.width as usize).saturating_sub(2).max(10);
        for chunk in wrap(reason, room) {
            lines.push(Line::styled(format!(" {chunk}"), Theme::fg(theme.error)));
        }
    } else if table.is_empty() {
        let note = if view.loading {
            "Loading…"
        } else if table.total() > 0 {
            "No rows match"
        } else {
            "No resources"
        };
        lines.push(Line::styled(format!(" {note}"), Theme::fg(theme.dim)));
    }
    let cursor = table.selected().map(|r| r.uid.as_str());
    for row in table.visible() {
        let selected = cursor == Some(row.uid.as_str());
        let marked = table.is_marked(&row.uid);
        // A watch that lost the server keeps its last rows, dimmed.
        let style = if selected {
            theme.cursor()
        } else if lost {
            Theme::fg(theme.dim)
        } else {
            theme.health(row.health)
        };
        let mut text = String::with_capacity(room + 1);
        text.push(if marked { '✓' } else { ' ' });
        for (i, col) in layout.columns.iter().enumerate() {
            let age = match row.created {
                Some(created) if now > 0 && table.age_column() == Some(col.index) => {
                    Some(format_age(now - created))
                }
                _ => None,
            };
            let mut cell = age
                .as_deref()
                .or(row.cells.get(col.index).map(String::as_str))
                .unwrap_or("")
                .to_string();
            let name_column = table.columns().get(col.index).is_some_and(|c| c == "NAME");
            if name_column
                && forwarded
                    .iter()
                    .any(|(ns, name)| *name == row.name && Some(ns) == row.namespace.as_ref())
            {
                cell.push_str(" ⇄");
            }
            text.push_str(&pad(&cut(&cell, col.width), col.width, &layout, i));
        }
        let line = if selected {
            // The cursor row fills the whole width.
            let fill = (area.width as usize).saturating_sub(width(&text));
            text.push_str(&" ".repeat(fill));
            Line::styled(text, style)
        } else if marked {
            Line::styled(text, style.add_modifier(ratatui::style::Modifier::BOLD))
        } else {
            Line::styled(text, style)
        };
        lines.push(line);
    }
    frame.render_widget(Paragraph::new(lines), area);
}

/// With a row to spare under the table, how many rows are faults and the
/// keys to pick some: `<ctrl-z> faults: 2 of 12  </> filter <space> mark`.
fn draw_faults(frame: &mut Frame, area: Rect, view: &TableView, theme: &Theme) {
    let table = &view.table;
    let used = 1 + table.visible().count().max(1);
    if view.kind().is_none() || table.total() == 0 || area.height as usize <= used + 1 {
        return;
    }
    let (faults, total) = (table.faults(), table.total());
    let color = if faults > 0 { theme.warn } else { theme.dim };
    let key = if table.faults_only() { ("ctrl-z", "all rows, ") } else { ("ctrl-z", "") };
    let mut spans = vec![Span::raw(" ")];
    spans.extend(crate::crumbs::hint_spans(&[key], theme));
    spans.push(Span::styled(format!("faults: {faults} of {total}"), Theme::fg(color)));
    spans.push(Span::raw("  "));
    spans.extend(crate::crumbs::hint_spans(&[("/", "filter"), ("space", "mark")], theme));
    let area = Rect { y: area.bottom() - 1, height: 1, ..area };
    frame.render_widget(Paragraph::new(Line::from(spans)), area);
}

/// `text` broken into lines of at most `width` characters, at spaces where
/// it can.
fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// A cell padded to its column, with the gap after all but the last.
fn pad(cell: &str, col_width: usize, layout: &Layout, i: usize) -> String {
    let gap = if i + 1 < layout.columns.len() { GAP } else { 0 };
    let fill = (col_width + gap).saturating_sub(width(cell));
    format!("{cell}{}", " ".repeat(fill))
}

fn draw_text(frame: &mut Frame, area: Rect, view: &TextView, theme: &Theme) {
    let lines = crate::text::lines(view, area.height as usize, area.width as usize, theme);
    frame.render_widget(Paragraph::new(lines), area);
}
