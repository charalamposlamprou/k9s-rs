use std::sync::Arc;

use super::*;
use crate::app::{AppEvent, ServerVersion};
use crate::cluster::fake::FakeCluster;
use crate::model::row::Row;
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;

/// 2026-01-01T00:00:00Z; "now" is a day and an hour later.
const T0: i64 = 1_767_225_600;

fn render_at(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| draw(f, app)).unwrap();
    // Strip the version, so a release bump doesn't break snapshots.
    term.backend().to_string().replace(concat!("v", env!("CARGO_PKG_VERSION")), "vX.Y.Z")
}

fn render(app: &mut App) -> String {
    render_at(app, 100, 10)
}

fn app(ns: &str, readonly: bool) -> App {
    let mut app = App::new(FakeCluster::info(), ns.into(), readonly);
    app.start();
    app.now = T0 + 25 * 3600;
    app
}

fn pods(app: &mut App, pods: &[(&str, &str, i64)]) {
    let rows = pods
        .iter()
        .map(|(ns, name, age)| {
            Arc::new(Row {
                key: format!("{ns}/{name}"),
                namespace: ns.to_string(),
                name: name.to_string(),
                cells: vec![String::new()].into(),
                created: Some(T0 + 25 * 3600 - age),
                ..Row::default()
            })
        })
        .collect();
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        None => panic!(),
    };
    app.update(AppEvent::Rows { view: id, rows });
}

fn keys(app: &mut App, s: &str) {
    for c in s.chars() {
        let code = if c == '\n' { KeyCode::Enter } else { KeyCode::Char(c) };
        app.update(AppEvent::Input(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))));
    }
}

#[test]
fn header_shows_connection() {
    let mut app = app("shop", false);
    app.server_version = ServerVersion::Known("v1.35.0".into());
    insta::assert_snapshot!(render(&mut app));
}

#[test]
fn header_flags_readonly_and_unreachable() {
    let mut app = app("default", true);
    app.server_version = ServerVersion::Failed("connection refused".into());
    insta::assert_snapshot!(render(&mut app));
}

#[test]
fn narrow_header_drops_user_then_cluster() {
    let mut app = app("shop", false);
    app.server_version = ServerVersion::Known("v1.35.0".into());
    let mut first_line = |w| render_at(&mut app, w, 6).lines().next().unwrap().to_owned();
    assert!(first_line(100).contains("user kind-dev"));
    let mid = first_line(80);
    assert!(!mid.contains("user") && mid.contains("cluster") && mid.contains("ns shop"), "{mid}");
    let narrow = first_line(60);
    assert!(!narrow.contains("cluster") && narrow.contains("ns shop"), "{narrow}");
}

#[test]
fn pod_table_with_selection() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "api-7f9c", 3 * 86400), ("shop", "db-0", 5 * 3600 + 120)]);
    keys(&mut app, "j");
    insta::assert_snapshot!(render(&mut app));
}

#[test]
fn all_namespaces_adds_the_namespace_column() {
    let mut app = app("shop", false);
    keys(&mut app, ":po all\n");
    pods(&mut app, &[("shop", "web-1", 45), ("kube-system", "coredns-abc", 86400)]);
    insta::assert_snapshot!(render(&mut app));
}

#[test]
fn prompt_with_completion() {
    let mut app = app("shop", false);
    keys(&mut app, ":de");
    insta::assert_snapshot!(render(&mut app));
}

#[test]
fn loading_and_watch_error() {
    let mut app = app("shop", false);
    let loading = render(&mut app);
    assert!(loading.contains("pods(shop)[…]"), "{loading}");
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        None => panic!(),
    };
    app.update(AppEvent::WatchError { view: id, error: "pods is forbidden".into() });
    assert!(render(&mut app).contains("pods is forbidden"));
}

#[test]
fn only_visible_rows_are_drawn_and_cursor_scrolls_into_view() {
    let mut app = app("shop", false);
    let names: Vec<String> = (0..500).map(|i| format!("pod-{i:03}")).collect();
    let list: Vec<(&str, &str, i64)> = names.iter().map(|n| ("shop", n.as_str(), 60)).collect();
    pods(&mut app, &list);
    keys(&mut app, "G");
    let screen = render(&mut app);
    assert!(screen.contains("pod-499") && !screen.contains("pod-000"), "{screen}");
    assert_eq!(app.page, 4);
}
