//! Drawing. Reads [`App`], never changes it.

pub mod theme;

use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Paragraph};

use crate::app::{App, ServerVersion};

pub fn draw(frame: &mut Frame, app: &App) {
    let [header, body, hints] =
        Layout::vertical([Constraint::Length(1), Constraint::Min(0), Constraint::Length(1)]).areas(frame.area());
    draw_header(frame, header, app);
    draw_body(frame, body, app);
    draw_hints(frame, hints, &[("q", "quit")]);
}

fn draw_header(frame: &mut Frame, area: Rect, app: &App) {
    const OWN: &str = concat!("v", env!("CARGO_PKG_VERSION"), " ");
    let [left, right] = Layout::horizontal([Constraint::Min(0), Constraint::Length(OWN.len() as u16)]).areas(area);
    frame.render_widget(header_line(app, left.width as usize), left);
    frame.render_widget(Line::styled(OWN, theme::label()).alignment(Alignment::Right), right);
}

/// The header's fields, dropping the least important ones (user, then
/// cluster) until the rest fit in `width`.
fn header_line(app: &App, width: usize) -> Line<'static> {
    let info = &app.info;
    let version = match &app.server_version {
        ServerVersion::Loading => Span::styled("…", theme::label()),
        ServerVersion::Known(v) => Span::styled(v.clone(), theme::value()),
        ServerVersion::Failed(_) => Span::styled("unreachable", theme::error()),
    };
    // (label, value, priority: lower is dropped first)
    let fields = [
        ("ctx", Span::styled(info.context.clone(), theme::value()), 3),
        ("cluster", Span::styled(info.cluster.clone(), theme::value()), 1),
        ("user", Span::styled(info.user.clone(), theme::value()), 0),
        ("k8s", version, 2),
        ("ns", Span::styled(app.namespace.clone(), theme::value()), 3),
    ];
    let build = |min_priority: u8| {
        let mut spans = vec![Span::styled(" k9s-rs ", theme::brand()), Span::raw(" ")];
        // Up front, so even a very narrow terminal shows it.
        if app.readonly {
            spans.push(Span::styled("READONLY", theme::warn()));
            spans.push(Span::raw("  "));
        }
        for (label, value, _) in fields.iter().filter(|f| f.2 >= min_priority) {
            spans.push(Span::styled(*label, theme::label()));
            spans.push(Span::raw(" "));
            spans.push(value.clone());
            spans.push(Span::styled(" │ ", theme::border()));
        }
        spans.pop();
        Line::from(spans)
    };
    (0..3).map(build).find(|line| line.width() <= width).unwrap_or_else(|| build(3))
}

fn draw_body(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(theme::border())
        .title(Span::styled(" overview ", theme::title()));
    let row = |label: &'static str, value: String| {
        Line::from(vec![Span::styled(format!("{label:>9}  "), theme::label()), Span::raw(value)])
    };
    let mut lines = vec![row("server", app.info.server.clone()), row("namespace", app.namespace.clone())];
    if let ServerVersion::Failed(e) = &app.server_version {
        lines.push(Line::from(vec![
            Span::styled(format!("{:>9}  ", "error"), theme::label()),
            Span::styled(e.clone(), theme::error()),
        ]));
    }
    frame.render_widget(Paragraph::new(lines).block(block), area);
}

fn draw_hints(frame: &mut Frame, area: Rect, hints: &[(&'static str, &'static str)]) {
    let mut spans = Vec::with_capacity(hints.len() * 3);
    for (key, what) in hints {
        spans.push(Span::styled(format!(" <{key}>"), theme::key()));
        spans.push(Span::styled(format!(" {what} "), theme::label()));
    }
    frame.render_widget(Line::from(spans), area);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::fake::FakeCluster;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn render(app: &App) -> String {
        render_at(app, 100)
    }

    fn render_at(app: &App, width: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, 8)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        // Strip the version, so a release bump doesn't break the snapshot.
        term.backend().to_string().replace(concat!("v", env!("CARGO_PKG_VERSION")), "vX.Y.Z")
    }

    #[test]
    fn header_shows_connection() {
        let mut app = App::new(FakeCluster::info(), "shop".into(), false);
        app.server_version = ServerVersion::Known("v1.35.0".into());
        insta::assert_snapshot!(render(&app));
    }

    #[test]
    fn header_flags_readonly_and_unreachable() {
        let mut app = App::new(FakeCluster::info(), "default".into(), true);
        app.server_version = ServerVersion::Failed("connection refused".into());
        insta::assert_snapshot!(render(&app));
    }

    #[test]
    fn narrow_header_drops_user_then_cluster() {
        let mut app = App::new(FakeCluster::info(), "shop".into(), false);
        app.server_version = ServerVersion::Known("v1.35.0".into());
        let first_line = |w| render_at(&app, w).lines().next().unwrap().to_owned();
        assert!(first_line(100).contains("user kind-dev"));
        let mid = first_line(80);
        assert!(!mid.contains("user") && mid.contains("cluster") && mid.contains("ns shop"), "{mid}");
        let narrow = first_line(60);
        assert!(!narrow.contains("cluster") && narrow.contains("ns shop"), "{narrow}");
    }
}
