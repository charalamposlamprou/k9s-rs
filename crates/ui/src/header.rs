//! The 7-row header: the context block, the namespaces, the view's actions
//! (in two columns when there are many), the global keys and the logo. When
//! the width runs short they give way in order: the logo, the second column
//! of actions, the global keys, the actions, then the context block shrinks to Context,
//! Cluster and K8s Rev.

use app::App;
use model::columns::{cut, width};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::Paragraph;

use crate::theme::Theme;

const LABEL_WIDTH: usize = 10;
const MAX_VALUE_WIDTH: usize = 24;
const GAP: usize = 2;
/// Blank column on the left edge.
const MARGIN: usize = 1;
const MAX_HINTS: usize = 6;
/// After the context when every watch has lost the server.
const UNREACHABLE: &str = " ✗ unreachable";

const LOGO: [&str; 4] = [
    "  _   ___",
    " | |_/ _ \\ ___   _ _ ___",
    " | / /\\_, (_-<__| '_(_-<",
    " |_\\_\\ /_//__/__|_| /__/",
];

/// One column of `<key> label` hints.
struct Hints {
    entries: Vec<(String, String)>,
    key_color: ratatui::style::Color,
}

impl Hints {
    fn key_width(&self) -> usize {
        self.entries.iter().map(|(k, _)| width(k) + 2).max().unwrap_or(0)
    }

    fn width(&self) -> usize {
        let labels = self.entries.iter().map(|(_, l)| width(l)).max().unwrap_or(0);
        if self.entries.is_empty() { 0 } else { self.key_width() + 1 + labels + GAP }
    }

    fn line(&self, row: usize) -> Line<'static> {
        let Some((key, label)) = self.entries.get(row) else {
            return Line::default();
        };
        let key = format!("<{key}>");
        let pad = self.key_width() - width(&key) + 1;
        Line::from(vec![
            Span::styled(key, Theme::fg(self.key_color)),
            Span::raw(" ".repeat(pad)),
            Span::raw(label.clone()),
        ])
    }
}

pub fn draw(frame: &mut Frame, area: Rect, app: &App, theme: &Theme) {
    let available = area.width as usize;
    let mut context = context_rows(app);
    let marker = if app.unreachable() { width(UNREACHABLE) } else { 0 };
    let value_width =
        context.iter().map(|(_, v)| width(v)).max().unwrap_or(0).min(MAX_VALUE_WIDTH + marker);
    let mut context_width = MARGIN + LABEL_WIDTH + value_width + GAP;

    let namespaces = Hints { entries: namespace_hints(app), key_color: theme.namespace };
    let mut first = owned(app.view_hints());
    let mut second = first.split_off(first.len().min(MAX_HINTS));
    second.truncate(MAX_HINTS);
    let actions = Hints { entries: first, key_color: theme.key };
    let more = Hints { entries: second, key_color: theme.key };
    let globals = Hints { entries: owned(app.global_hints()), key_color: theme.key };
    let logo_width = LOGO.iter().map(|l| width(l)).max().unwrap_or(0) + 1;

    let mut show_logo = true;
    let mut columns = vec![namespaces, actions, more, globals];
    let used = |ctx: usize, cols: &[Hints], logo: bool| {
        ctx + cols.iter().map(Hints::width).sum::<usize>() + if logo { logo_width } else { 0 }
    };
    while used(context_width, &columns, show_logo) > available {
        if show_logo {
            show_logo = false;
        } else if columns.len() == 4 {
            columns.remove(2);
        } else if columns.len() > 1 {
            columns.pop();
        } else {
            context.retain(|(label, _)| matches!(*label, "Context:" | "Cluster:" | "K8s Rev:"));
            let room = available.saturating_sub(columns[0].width() + MARGIN + LABEL_WIDTH + GAP);
            context_width = MARGIN + LABEL_WIDTH + value_width.min(room) + GAP;
            break;
        }
    }

    let mut x = area.x;
    let mut put = |frame: &mut Frame, w: usize, lines: Vec<Line<'static>>| {
        let w = (w as u16).min(area.right().saturating_sub(x));
        frame.render_widget(
            Paragraph::new(lines),
            Rect { x, y: area.y, width: w, height: area.height },
        );
        x += w;
    };

    let value_room = context_width - MARGIN - LABEL_WIDTH - GAP;
    let lines = context
        .iter()
        .map(|(label, value)| {
            let mut spans = vec![
                Span::raw(" ".repeat(MARGIN)),
                Span::styled(format!("{label:<LABEL_WIDTH$}"), Theme::fg(theme.label)),
            ];
            // The context's marker keeps its own colour, and the name is cut
            // rather than the marker.
            match value.strip_suffix(UNREACHABLE) {
                Some(context) => {
                    let room = value_room.saturating_sub(width(UNREACHABLE));
                    spans.push(Span::styled(cut(context, room), theme.value()));
                    spans.push(Span::styled(UNREACHABLE, Theme::bold(theme.error)));
                }
                None => spans.push(Span::styled(cut(value, value_room), theme.value())),
            }
            Line::from(spans)
        })
        .collect();
    put(frame, context_width, lines);
    for column in &columns {
        let lines = (0..MAX_HINTS).map(|i| column.line(i)).collect();
        put(frame, column.width(), lines);
    }
    if show_logo {
        let lines: Vec<Line> =
            LOGO.iter().map(|l| Line::styled(*l, Theme::bold(theme.logo))).collect();
        let logo_area = Rect {
            x: area.right().saturating_sub(logo_width as u16),
            y: area.y,
            width: logo_width as u16,
            height: area.height,
        };
        frame.render_widget(Paragraph::new(lines), logo_area);
    }
}

fn context_rows(app: &App) -> Vec<(&'static str, String)> {
    let or_na = |s: &str| {
        if s.is_empty() { "n/a".to_string() } else { s.to_string() }
    };
    let usage = |pick: fn(&model::feed::Usage) -> u8| {
        app.usage.as_ref().map_or_else(|| "n/a".to_string(), |u| format!("{}%", pick(u)))
    };
    let mut context = or_na(&app.context_label(&app.info.context));
    if !app.forwards.is_empty() {
        context.push_str(&format!(" ⇄ {}", app.forwards.len()));
    }
    if app.unreachable() {
        context.push_str(UNREACHABLE);
    }
    vec![
        ("Context:", context),
        ("Cluster:", or_na(&app.info.cluster)),
        ("User:", or_na(&app.info.user)),
        (
            "k9s-rs:",
            match &app.newer {
                Some(newer) => format!("{} → {newer}", or_na(&app.version)),
                None => or_na(&app.version),
            },
        ),
        ("K8s Rev:", or_na(&app.info.server_version)),
        ("CPU:", usage(|u| u.cpu)),
        ("MEM:", usage(|u| u.mem)),
    ]
}

fn namespace_hints(app: &App) -> Vec<(String, String)> {
    let mut hints = vec![("0".to_string(), "all".to_string())];
    for (i, ns) in app.favourites.iter().enumerate().take(MAX_HINTS - 1) {
        hints.push(((i + 1).to_string(), ns.clone()));
    }
    hints
}

fn owned(hints: Vec<(&str, &str)>) -> Vec<(String, String)> {
    hints.into_iter().map(|(k, l)| (k.to_string(), l.to_string())).collect()
}
