use std::sync::Arc;

use super::*;
use crate::app::{AppEvent, ServerVersion};
use crate::cluster::fake::FakeCluster;
use crate::feed::WatchHealth;
use crate::model::row::{Health, Row};
use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};

/// 2026-01-01T00:00:00Z; "now" is a day and an hour later.
const T0: i64 = 1_767_225_600;

fn render_at(app: &mut App, width: u16, height: u16) -> String {
    let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
    term.draw(|f| draw(f, app)).unwrap();
    term.backend().to_string()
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
        .enumerate()
        .map(|(i, (ns, name, age))| {
            let (status, health) =
                if name.contains("crash") { ("CrashLoopBackOff", Health::Error) } else { ("Running", Health::Ok) };
            let cells: Vec<String> = vec![
                "1/1".into(),
                status.into(),
                (i % 3).to_string(),
                format!("10.0.0.{i}"),
                "node-a".into(),
                String::new(),
            ];
            Arc::new(Row {
                key: format!("{ns}/{name}"),
                namespace: ns.to_string(),
                name: name.to_string(),
                cells: cells.into(),
                created: Some(T0 + 25 * 3600 - age),
                health,
                ..Row::default()
            })
        })
        .collect();
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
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
fn picker_shows_contexts_without_claiming_unreachable() {
    let mut app = App::picker(
        FakeCluster::new().contexts_list(),
        false,
        Some("no context named \"x\"".into()),
        Default::default(),
    );
    app.start();
    insta::assert_snapshot!(render(&mut app));
}

#[test]
fn narrow_header_drops_the_version_then_cluster_then_user() {
    let mut app = eks_prod();
    let full = header_at(&mut app, 120);
    assert!(full.contains("user ops-readonly  cluster payments-main  k8s 1.31\""), "{full}");
    let mid = header_at(&mut app, 96);
    assert!(!mid.contains("k8s") && mid.contains("cluster payments-main"), "{mid}");
    let narrow = header_at(&mut app, 76);
    assert!(!narrow.contains("cluster") && narrow.contains("user ops-readonly"), "{narrow}");
}

#[test]
fn pod_table_with_selection() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "api-7f9c", 3 * 86400), ("shop", "db-0", 5 * 3600 + 120)]);
    keys(&mut app, "j");
    insta::assert_snapshot!(render(&mut app));
}

#[test]
fn marked_rows_get_a_gutter_and_the_title_counts_them() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "api-7f9c", 3 * 86400), ("shop", "db-0", 5 * 3600 + 120)]);
    keys(&mut app, " ");
    keys(&mut app, " ");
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
    press(&mut app, KeyCode::Down);
    let screen = render_at(&mut app, 120, 40);
    assert_eq!(screen.matches('▸').count(), 1, "the highlighted row carries a marker: {screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn a_namespace_word_completes_with_the_ghost_and_the_list() {
    let mut app = app("shop", false);
    let context = app.info.context.clone();
    let names = ["kube-system", "api-gateway", "apps", "shop"].map(String::from).into();
    keys(&mut app, ":pods ap");
    app.update(AppEvent::Namespaces { context, result: Ok(names) });
    insta::assert_snapshot!(render_at(&mut app, 120, 40));
}

#[test]
fn the_ghost_is_dim_and_the_typed_text_is_not() {
    let mut app = app("shop", false);
    keys(&mut app, ":dep");
    let mut term = Terminal::new(TestBackend::new(60, 10)).unwrap();
    term.draw(|f| draw(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    let line: String = (0..60).map(|x| buf[(x, 1)].symbol()).collect();
    let at = line.find("dep").expect("the prompt is on row 1") as u16;
    assert!(line.contains(":deployments"), "{line}");
    assert_eq!(buf[(at + 3, 1)].fg, theme::ghost().fg.unwrap());
    assert_ne!(buf[(at, 1)].fg, buf[(at + 3, 1)].fg);
}

#[test]
fn prompt_list_at_80x24() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "api-7f9c", 3 * 86400)]);
    keys(&mut app, ":s");
    insta::assert_snapshot!(render_at(&mut app, 80, 24));
}

#[test]
fn prompt_list_shrinks_and_never_leaves_its_place() {
    for (w, h) in [(80, 24), (40, 10), (20, 6), (12, 5), (80, 4)] {
        let mut app = app("shop", false);
        keys(&mut app, ":s");
        let screen = render_at(&mut app, w, h);
        let lines: Vec<&str> = screen.lines().map(|l| l.trim_matches('"')).collect();
        assert_eq!(lines.len(), h as usize, "{w}x{h}");
        assert!(lines.iter().all(|l| l.chars().count() == w as usize), "{w}x{h}: {screen}");
        let prompt = lines.iter().position(|l| l.starts_with(" :s")).unwrap_or_else(|| panic!("{w}x{h}: {screen}"));
        // The greyed rest of the top match may follow, but no box covers the line.
        assert!(!lines[prompt].contains(['│', '┌']), "the prompt line is not covered at {w}x{h}: {screen}");
    }
}

#[test]
fn an_empty_prompt_lists_recent_commands() {
    let mut app = app("shop", false);
    keys(&mut app, ":svc\n");
    keys(&mut app, ":");
    let screen = render_at(&mut app, 80, 24);
    assert!(screen.contains("svc") && screen.contains("recent"), "{screen}");
}

#[test]
fn loading_and_watch_error() {
    let mut app = app("shop", false);
    let loading = render(&mut app);
    assert!(loading.contains("pods(shop)[…]"), "{loading}");
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let health =
        WatchHealth::Reconnecting { since: app.now - 5, error: "pods is forbidden".into(), unreachable: false };
    app.update(AppEvent::WatchHealth { view: id, health });
    assert!(render(&mut app).contains("pods is forbidden"));
}

#[test]
fn reconnecting_badge() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "api-7f9c", 3 * 86400)]);
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let health =
        WatchHealth::Reconnecting { since: app.now - 12, error: "connection refused".into(), unreachable: true };
    app.update(AppEvent::WatchHealth { view: id, health });
    let out = render(&mut app);
    assert!(out.contains("⟳ reconnecting 12s"), "{out}");
    assert!(out.contains("web-1"), "rows stay");
    insta::assert_snapshot!(out);
}

#[test]
fn header_unreachable_when_all_views_reconnecting() {
    let mut app = app("shop", false);
    app.server_version = ServerVersion::Known("v1.35.0".into());
    assert!(render(&mut app).contains("k8s 1.35"));
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let health = WatchHealth::Reconnecting { since: app.now - 3, error: "refused".into(), unreachable: true };
    app.update(AppEvent::WatchHealth { view: id, health });
    let out = render(&mut app);
    assert!(out.lines().next().unwrap().contains("✗ unreachable"), "{out}");
}

fn table_id(app: &App, mode_is_contexts: bool) -> crate::app::ViewId {
    app.views
        .iter()
        .find_map(|v| match v {
            View::Table(t) if (t.mode == TableMode::Contexts) == mode_is_contexts => Some(t.id),
            _ => None,
        })
        .unwrap()
}

#[test]
fn header_is_not_unreachable_when_the_server_answered_no() {
    let mut app = app("shop", false);
    app.server_version = ServerVersion::Known("v1.35.0".into());
    let id = table_id(&app, false);
    let health =
        WatchHealth::Reconnecting { since: app.now - 3, error: "pods is forbidden".into(), unreachable: false };
    app.update(AppEvent::WatchHealth { view: id, health });
    let out = render(&mut app);
    let header = out.lines().next().unwrap();
    assert!(header.contains("k8s 1.35") && !header.contains("unreachable"), "{out}");
}

#[test]
fn a_contexts_table_on_the_stack_does_not_hide_unreachable() {
    let mut app = app("shop", false);
    app.contexts = FakeCluster::new().contexts_list();
    app.server_version = ServerVersion::Known("v1.35.0".into());
    keys(&mut app, ":ctx\n");
    let id = table_id(&app, false);
    let health = WatchHealth::Reconnecting { since: app.now - 3, error: "refused".into(), unreachable: true };
    app.update(AppEvent::WatchHealth { view: id, health });
    assert!(app.views.iter().any(|v| matches!(v, View::Table(t) if t.mode == TableMode::Contexts)));
    assert!(render(&mut app).lines().next().unwrap().contains("✗ unreachable"));
}

#[test]
fn rows_are_dimmed_while_reconnecting() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "api-7f9c", 3 * 86400)]);
    // The row under the cursor keeps its colors; look at the other one.
    let cell_of = |app: &mut App, name: &str| {
        let mut term = Terminal::new(TestBackend::new(100, 10)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        let buf = term.backend().buffer().clone();
        let (x, y) = (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
            .find(|&(x, y)| (0..name.len() as u16).all(|i| buf[(x + i, y)].symbol() == &name[i as usize..=i as usize]))
            .expect(name);
        let c = &buf[(x, y)];
        (c.style().add_modifier, c.fg)
    };
    let (live_mod, _) = cell_of(&mut app, "web-1");
    assert!(!live_mod.contains(ratatui::style::Modifier::DIM));
    let id = table_id(&app, false);
    let health = WatchHealth::Reconnecting { since: app.now - 3, error: "refused".into(), unreachable: true };
    app.update(AppEvent::WatchHealth { view: id, health });
    let (dim_mod, dim_fg) = cell_of(&mut app, "web-1");
    assert!(dim_mod.contains(ratatui::style::Modifier::DIM), "{dim_mod:?}");
    assert_eq!(dim_fg, theme::label().fg.unwrap());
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
    assert_eq!(app.page, 3);
}

#[test]
fn filter_shows_in_title_and_counts() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "web-2", 45), ("shop", "db-crash", 600)]);
    keys(&mut app, "/web");
    let screen = render(&mut app);
    assert!(screen.contains("pods(shop)[2/3] </web>"), "{screen}");
    assert!(screen.contains(" /web"), "the prompt line: {screen}");
    keys(&mut app, "\n");
    insta::assert_snapshot!(render(&mut app));
}

#[test]
fn faults_title() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "web-2", 45), ("shop", "db-crash", 600)]);
    let before = render(&mut app);
    assert!(before.contains("pods(shop)[3]"), "{before}");
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL))));
    let screen = render(&mut app);
    assert!(screen.contains("pods(shop)[1/3] [faults]"), "{screen}");
    insta::assert_snapshot!(screen);
    keys(&mut app, "/web");
    keys(&mut app, "\n");
    let screen = render(&mut app);
    assert!(screen.contains("nothing matches the filter"), "{screen}");
}

#[test]
fn no_faults_says_so() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL))));
    let screen = render(&mut app);
    assert!(screen.contains("no faults"), "{screen}");
}

#[test]
fn hints_list_namespaces() {
    let mut app = app("shop", false);
    let screen = render_at(&mut app, 120, 6);
    let crumbs = screen.lines().rev().nth(2).unwrap();
    assert!(crumbs.contains("pods(shop)"), "{crumbs}");
    assert!(crumbs.contains("<0> all") && crumbs.contains("<1> shop") && crumbs.contains("<2> default"), "{crumbs}");
}

#[test]
fn narrow_terminal_shrinks_other_columns_before_name() {
    let mut app = app("shop", false);
    keys(&mut app, ":po all\n");
    pods(&mut app, &[("load-07", "pending-869d7449dc-2abcd", 45), ("load-07", "pending-869d7449dc-2wxyz", 45)]);
    let screen = render_at(&mut app, 80, 9);
    assert!(screen.contains("pending-869d7449dc-2abcd") && screen.contains("pending-869d7449dc-2wxyz"), "{screen}");
    assert!(screen.contains("AGE"), "AGE still fits: {screen}");
    assert!(screen.contains("STATUS") && !screen.contains("NODE"), "optional columns go first: {screen}");
}

fn press(app: &mut App, code: KeyCode) -> Vec<crate::app::Effect> {
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))))
}

#[test]
fn yaml_view_with_search() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let effects = press(&mut app, KeyCode::Char('y'));
    let crate::app::Effect::Fetch { view, .. } = effects[0] else { panic!() };
    let yaml = "apiVersion: v1\nkind: Pod\nmetadata:\n  name: web-1\n  namespace: shop\nspec:\n  nodeName: node-a\n";
    app.update(AppEvent::Text { view, text: Ok(yaml.into()) });
    keys(&mut app, "/node\n");
    insta::assert_snapshot!(render(&mut app));
}

#[test]
fn logs_follow_the_newest_lines() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let effects = press(&mut app, KeyCode::Char('l'));
    let crate::app::Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    let lines = (0..50).map(|i| format!("2026-01-01T00:00:{:02}.000000000Z line {i}", i % 60)).collect();
    app.update(AppEvent::LogLines { view, lines });
    let screen = render(&mut app);
    assert!(screen.contains("line 49") && !screen.contains("line 40 "), "{screen}");
    assert!(!screen.contains("2026-01-01T"), "timestamps hidden by default: {screen}");
    keys(&mut app, "t");
    assert!(render(&mut app).contains("2026-01-01T00:00:49"));
    app.update(AppEvent::LogEnded { view, error: None });
    insta::assert_snapshot!(render(&mut app));
}

#[test]
fn previous_logs_say_how_the_container_ended_and_show_the_last_error() {
    let mut app = app("shop", false);
    app.now = 1_796_558_400; // 2026-12-06T12:00:00Z
    pods(&mut app, &[("shop", "web-1", 45)]);
    let effects = press(&mut app, KeyCode::Char('p'));
    let crate::app::Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    let mut lines: Vec<String> =
        (0..30).map(|i| format!("2026-12-06T07:18:{i:02}.000000000Z level=info msg=step{i}")).collect();
    lines[20] = "2026-12-06T07:18:20.000000000Z level=fatal msg=\"server.secretkey is missing\"".into();
    app.update(AppEvent::LogLines { view, lines });
    let info = crate::model::pod_status::LastTermination {
        exit_code: 20,
        signal: None,
        reason: Some("Error".into()),
        finished_at: Some("2026-12-06T07:18:23Z".parse().unwrap()),
    };
    app.update(AppEvent::LastTermination { view, info });
    render_at(&mut app, 120, 14);
    app.update(AppEvent::LogEnded { view, error: None });
    let screen = render_at(&mut app, 120, 14);
    assert!(screen.contains("(previous · exited 20 Error 07:18:23Z)"), "{screen}");
    assert!(screen.contains("server.secretkey is missing"), "{screen}");
    let title = screen.lines().nth(1).unwrap();
    assert!(!title.contains("paused") && !title.contains("follow"), "ended: nothing to follow\n{title}");
    insta::assert_snapshot!(screen);
}

#[test]
fn logs_show_a_marker_where_the_stream_was_reopened() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let effects = press(&mut app, KeyCode::Char('l'));
    let crate::app::Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    app.update(AppEvent::LogLines { view, lines: vec!["2026-01-01T00:00:01.000000000Z before".into()] });
    app.update(AppEvent::LogResumed { view });
    app.update(AppEvent::LogLines { view, lines: vec!["2026-01-01T00:00:02.000000000Z after".into()] });
    let screen = render(&mut app);
    assert!(screen.contains("— reconnected —") && !screen.contains('\u{1}'), "{screen}");
    keys(&mut app, "t");
    assert!(render(&mut app).contains("— reconnected —"));
}

#[test]
fn logs_show_a_notice_when_the_container_is_down() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let effects = press(&mut app, KeyCode::Char('l'));
    let crate::app::Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    app.update(AppEvent::LogLines { view, lines: vec!["2026-01-01T00:00:01.000000000Z before".into()] });
    app.update(AppEvent::LogNotice { view, text: "container exited (Error, code 1); waiting for restart".into() });
    app.update(AppEvent::LogLines { view, lines: vec!["2026-01-01T00:00:02.000000000Z after".into()] });
    let screen = render(&mut app);
    assert!(screen.contains("— container exited (Error, code 1); waiting for restart —"), "{screen}");
    assert!(!screen.contains('\u{1}'));
    let (b, n, a) = (screen.find("before"), screen.find("container exited"), screen.find("after"));
    assert!(b < n && n < a, "{screen}");
}

fn open_logs_with(app: &mut App, n: usize) -> crate::app::ViewId {
    pods(app, &[("shop", "web-1", 45)]);
    let effects = press(app, KeyCode::Char('l'));
    let crate::app::Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    let lines = (0..n).map(|i| format!("2026-01-01T00:00:{:02}.000000000Z line {i}", i % 60)).collect();
    app.update(AppEvent::LogLines { view, lines });
    view
}

#[test]
fn paused_logs_count_the_new_lines() {
    let mut app = app("shop", false);
    let view = open_logs_with(&mut app, 30);
    render_at(&mut app, 100, 14);
    keys(&mut app, "k");
    let before = render_at(&mut app, 100, 14);
    let lines = (30..33).map(|i| format!("2026-01-01T00:00:{i:02}.000000000Z line {i}")).collect();
    app.update(AppEvent::LogLines { view, lines });
    let screen = render_at(&mut app, 100, 14);
    assert!(screen.contains("paused · G to follow") && screen.contains("+3 new"), "{screen}");
    let body = |s: &str| s.lines().filter(|l| l.contains("line ")).map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(body(&before), body(&screen), "the paused view doesn't move");
    insta::assert_snapshot!(screen);
    keys(&mut app, "G");
    let screen = render_at(&mut app, 100, 14);
    assert!(screen.contains("line 32") && !screen.contains("paused"), "{screen}");
}

#[test]
fn logs_in_a_time_window() {
    let mut app = app("shop", false);
    open_logs_with(&mut app, 3);
    let effects = press(&mut app, KeyCode::Char('2'));
    let Some(crate::app::Effect::Logs { view, .. }) =
        effects.iter().find(|e| matches!(e, crate::app::Effect::Logs { .. })).cloned()
    else {
        panic!("{effects:?}")
    };
    let lines = (0..3).map(|i| format!("2026-01-01T00:01:{i:02}.000000000Z recent {i}")).collect();
    app.update(AppEvent::LogLines { view, lines });
    let screen = render_at(&mut app, 100, 14);
    assert!(screen.contains("— last 5m —") && !screen.contains("line 0"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn logs_with_the_warn_filter() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let effects = press(&mut app, KeyCode::Char('l'));
    let crate::app::Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    let lines = [
        "INFO starting",
        "WARN cache cold",
        r#"{"level":"error","msg":"db down"}"#,
        r#"{"level":"info","msg":"error budget fine"}"#,
        "a terror story",
        "panic: nil map",
        "errand done",
    ];
    let lines = lines.iter().enumerate().map(|(i, l)| format!("2026-01-01T00:00:{i:02}.000000000Z {l}")).collect();
    app.update(AppEvent::LogLines { view, lines });
    keys(&mut app, "!");
    let screen = render_at(&mut app, 100, 14);
    assert!(
        screen.contains("warn+")
            && !screen.contains("starting")
            && !screen.contains("errand")
            && !screen.contains("terror"),
        "{screen}"
    );
    insta::assert_snapshot!(screen);
}

#[test]
fn a_narrow_log_title_keeps_pause_window_and_warn() {
    let mut app = app("shop", false);
    open_logs_with(&mut app, 0);
    let effects = press(&mut app, KeyCode::Char('2'));
    let Some(crate::app::Effect::Logs { view, .. }) =
        effects.iter().find(|e| matches!(e, crate::app::Effect::Logs { .. })).cloned()
    else {
        panic!("{effects:?}")
    };
    if let Some(crate::app::View::Logs(l)) = app.views.last_mut() {
        l.target.pod = "my-deploy-5d8f7c9b6-abcde".into();
        l.target.container = Some("application".into());
    }
    let lines = (0..30).map(|i| format!("2026-01-01T00:01:{i:02}.000000000Z ERROR {i}")).collect();
    app.update(AppEvent::LogLines { view, lines });
    keys(&mut app, "!");
    render_at(&mut app, 80, 24);
    keys(&mut app, "k");
    let lines = (30..42).map(|i| format!("2026-01-01T00:01:{i:02}.000000000Z ERROR {i}")).collect();
    app.update(AppEvent::LogLines { view, lines });
    let screen = render_at(&mut app, 80, 24);
    let title = screen.lines().find(|l| l.contains("logs shop/")).unwrap();
    for part in ["paused · G to follow", "+12 new", "last 5m", "warn+"] {
        assert!(title.contains(part), "{part} in {title}");
    }
}

#[test]
fn a_paused_wrapped_log_does_not_move() {
    let mut app = app("shop", false);
    let view = open_logs_with(&mut app, 0);
    let long = |i: usize| format!("2026-01-01T00:00:{:02}.000000000Z line {i} {}", i % 60, "x".repeat(150));
    app.update(AppEvent::LogLines { view, lines: (0..20).map(long).collect() });
    keys(&mut app, "w");
    let following = render_at(&mut app, 100, 14);
    keys(&mut app, "k");
    let paused = render_at(&mut app, 100, 14);
    app.update(AppEvent::LogLines { view, lines: (20..25).map(long).collect() });
    let later = render_at(&mut app, 100, 14);
    let body = |s: &str| s.lines().filter(|l| l.contains('x')).map(str::to_owned).collect::<Vec<_>>();
    assert_eq!(body(&following), body(&paused), "pausing doesn't move a wrapped view");
    assert_eq!(body(&paused), body(&later), "new lines don't move it either");
    assert!(later.contains("+5 new"), "{later}");
}

#[test]
fn confirm_dialog_starts_on_cancel() {
    let mut app = app("shop", false);
    keys(&mut app, ":secret\n");
    pods(&mut app, &[("shop", "db", 45)]);
    keys(&mut app, "yx");
    insta::assert_snapshot!(render_at(&mut app, 100, 14));
}

#[test]
fn a_type_name_guardrail_asks_for_the_name_in_the_dialog() {
    use crate::config::{GuardRule, Guardrail};
    let mut app = app("shop", false);
    app.settings.guardrails = vec![Guardrail {
        contexts: Vec::new(),
        namespaces: Vec::new(),
        resources: Vec::new(),
        actions: Vec::new(),
        rule: GuardRule::TypeName,
        reason: None,
    }];
    pods(&mut app, &[("shop", "web-1", 45)]);
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))));
    keys(&mut app, "web");
    insta::assert_snapshot!(render_at(&mut app, 100, 14));
}

#[test]
fn a_long_name_to_type_wraps_inside_the_dialog() {
    use crate::config::{GuardRule, Guardrail};
    let mut app = app("shop", false);
    app.settings.guardrails = vec![Guardrail {
        contexts: Vec::new(),
        namespaces: Vec::new(),
        resources: Vec::new(),
        actions: Vec::new(),
        rule: GuardRule::TypeName,
        reason: None,
    }];
    let name = format!("web-{}", "x".repeat(90));
    pods(&mut app, &[("shop", &name, 45)]);
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))));
    keys(&mut app, &name[..80]);
    insta::assert_snapshot!(render_at(&mut app, 100, 20));
}

#[test]
fn help_lists_the_views_keys() {
    let mut app = app("shop", false);
    keys(&mut app, "?");
    let screen = render_at(&mut app, 120, 70);
    assert!(
        screen.contains("keys · k9s-rs 10.10.10 (/ search, ] [ sections, esc to close)")
            && screen.contains("describe")
            && screen.contains("sort by name"),
        "{screen}"
    );
}

#[test]
fn help_scrolls_when_the_screen_is_too_short() {
    let mut app = app("shop", false);
    keys(&mut app, "?");
    let top = render_at(&mut app, 120, 24);
    assert!(top.contains("j k scroll") && top.contains("describe") && !top.contains("sort by name"), "{top}");
    keys(&mut app, "j".repeat(50).as_str());
    let end = render_at(&mut app, 120, 24);
    assert!(end.contains("a color skin") && end.contains("quit") && !end.contains("open: pods of"), "{end}");
    // The Logs section grew a line and Commands several (:diff, :whatsnew,
    // :can-i, :xray) and Pods one (x), so more steps up than it once took.
    keys(&mut app, "kkkkkkkk");
    let up = render_at(&mut app, 120, 24);
    assert!(up.contains("sort by name"), "k scrolls back up: {up}");
}

#[test]
fn readonly_hides_write_keys() {
    let mut app = app("shop", true);
    let screen = render_at(&mut app, 160, 6);
    let hints = grid(&screen);
    assert!(
        hints.contains("<y> yaml") && !hints.contains("delete") && !hints.contains("kill") && !hints.contains("edit"),
        "{hints}"
    );
    let mut app = app_rw();
    let hints = grid(&render_at(&mut app, 160, 6));
    assert!(hints.contains("<^d> delete") && hints.contains("<^k> kill") && hints.contains("<s> shell"), "{hints}");
}

fn app_rw() -> App {
    app("shop", false)
}

#[test]
fn every_view_offers_help() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    for k in ["", "y", "\u{1b}l"] {
        for c in k.chars() {
            let code = if c == '\u{1b}' { KeyCode::Esc } else { KeyCode::Char(c) };
            app.update(AppEvent::Input(Event::Key(KeyEvent::new(code, KeyModifiers::NONE))));
        }
        let hints = grid(&render_at(&mut app, 100, 6));
        assert!(hints.contains("<?> all keys"), "after {k:?}: {hints}");
    }
}

#[test]
fn no_view_yet_draws_the_frame_without_a_body() {
    let mut app = App::new(FakeCluster::info(), "shop".into(), false);
    app.start_view.resource = Some("ct".into());
    app.start();
    assert!(app.views.is_empty());
    let out = render(&mut app);
    assert!(out.lines().nth(1).unwrap().contains("waiting for discovery to find \"ct\"…"), "body text: {out}");
    insta::assert_snapshot!(out);
}

fn top_id(app: &App) -> crate::app::ViewId {
    match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!("no table on top"),
    }
}

#[test]
fn progress_line_sits_above_the_flash_and_counts_the_rest() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let t0 = std::time::Instant::now();
    app.update(AppEvent::Tick(t0));
    app.update(AppEvent::Progress { id: 1, text: "deleting 0/5 pods".into() });
    app.update(AppEvent::Progress { id: 2, text: "draining node-a".into() });
    app.update(AppEvent::Progress {
        id: 2, text: "draining node-a · evicted 7/11 · 2 refused (429), retrying".into()
    });
    app.update(AppEvent::Tick(t0 + std::time::Duration::from_secs(14)));
    // A tick reads the wall clock for ages: back to the fixed one.
    app.now = T0 + 25 * 3600;
    app.flash_info("copied web-1");
    let out = render(&mut app);
    let lines: Vec<&str> = out.lines().collect();
    let n = lines.len();
    assert!(
        lines[n - 4].contains("⠼ draining node-a · evicted 7/11 · 2 refused (429), retrying · 14s · +1 more"),
        "{out}"
    );
    assert!(lines[n - 3].contains("✓ copied web-1"), "{out}");
    insta::assert_snapshot!(out);
    // Done: the line goes, and the table gets its row back.
    app.update(AppEvent::Finished { context: "kind-dev".into(), id: 1, result: Ok("deleted 5 pods".into()) });
    app.update(AppEvent::Finished {
        context: "kind-dev".into(),
        id: 2,
        result: Err("drained node-a: evicted 9; 2 failed".into()),
    });
    let out = render(&mut app);
    assert!(!out.contains('⠼') && !out.contains("draining node-a ·"), "{out}");
}

#[test]
fn a_loading_table_says_so_and_for_how_long() {
    let mut app = app("shop", false);
    let t0 = std::time::Instant::now();
    app.update(AppEvent::Tick(t0));
    app.update(AppEvent::Tick(t0 + std::time::Duration::from_secs(3)));
    let out = render(&mut app);
    assert!(out.contains("loading pods… 3s"), "{out}");
    insta::assert_snapshot!(out);
}

#[test]
fn an_empty_table_says_what_is_empty_and_where() {
    let mut app = app("shop", false);
    pods(&mut app, &[]);
    let out = render(&mut app);
    assert!(out.contains("no pods in shop"), "{out}");
    insta::assert_snapshot!(out);
    keys(&mut app, ":po all\n");
    pods(&mut app, &[]);
    assert!(render(&mut app).contains("no pods in any namespace"));
    // Narrowed: the filter says why.
    keys(&mut app, "/web\n");
    assert!(render(&mut app).contains("nothing matches the filter"));
}

#[test]
fn an_empty_cluster_scoped_table_has_no_namespace_to_name() {
    let mut app = app("shop", false);
    keys(&mut app, ":nodes\n");
    app.update(AppEvent::Rows { view: top_id(&app), rows: Vec::new(), relist: true, at: std::time::Instant::now() });
    let out = render(&mut app);
    assert!(out.contains("no nodes") && !out.contains("no nodes in"), "{out}");
    insta::assert_snapshot!(out);
}

#[test]
fn a_forbidden_list_says_no_access_without_reconnecting_or_unreachable() {
    let mut app = app("shop", false);
    app.server_version = ServerVersion::Known("v1.35.0".into());
    let message =
        "pods is forbidden: User \"dev\" cannot list resource \"pods\" in API group \"\" in the namespace \"shop\"";
    app.update(AppEvent::WatchHealth {
        view: top_id(&app),
        health: WatchHealth::Forbidden { message: message.into() },
    });
    let out = render_at(&mut app, 140, 10);
    assert!(out.contains("no access: list pods in shop"), "{out}");
    assert!(out.contains(message), "the server's reason: {out}");
    assert!(!out.contains("reconnecting") && !out.contains("loading"), "{out}");
    let header = out.lines().next().unwrap();
    assert!(header.contains("● live") && !header.contains("unreachable"), "a refusal isn't unreachable: {out}");
    insta::assert_snapshot!(out);
    keys(&mut app, ":po all\n");
    app.update(AppEvent::WatchHealth { view: top_id(&app), health: WatchHealth::Forbidden { message: "no".into() } });
    assert!(render(&mut app).contains("no access: list pods in all namespaces"));
    keys(&mut app, ":nodes\n");
    app.update(AppEvent::WatchHealth { view: top_id(&app), health: WatchHealth::Forbidden { message: "no".into() } });
    let out = render(&mut app);
    assert!(out.contains("no access: list nodes") && !out.contains("nodes in"), "{out}");
}

/// The table body's text, each line stripped of its borders and joined
/// with spaces.
fn body_text(screen: &str) -> String {
    screen
        .lines()
        .map(|l| l.strip_prefix('"').and_then(|l| l.strip_suffix('"')).unwrap_or(l))
        .map(|l| l.trim_matches(|c| c == '│' || c == ' '))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn a_long_refusal_wraps_dim_and_the_title_says_no_access_at_80_columns() {
    let mut app = app("kube-system", false);
    let message = "pods is forbidden: User \"system:serviceaccount:dev:viewer\" cannot list resource \"pods\" \
                   in API group \"\" in the namespace \"kube-system\"";
    assert!(message.len() > 120);
    app.update(AppEvent::WatchHealth {
        view: top_id(&app),
        health: WatchHealth::Forbidden { message: message.into() },
    });
    let mut term = Terminal::new(TestBackend::new(80, 24)).unwrap();
    term.draw(|f| draw(f, &mut app)).unwrap();
    let screen = term.backend().to_string();
    assert!(body_text(&screen).contains(message), "the whole reason: {screen}");
    let title = screen.lines().nth(1).unwrap();
    assert!(title.contains("pods(kube-system)[no access]") && !title.contains('…'), "{title}");
    // Dim, under the error line.
    let buf = term.backend().buffer();
    let y = (0..24).find(|&y| buf[(1, y)].symbol() == "p" && buf[(2, y)].symbol() == "o" && y > 3).expect(&screen);
    assert!(buf[(1, y)].modifier.contains(Modifier::DIM), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn a_table_refused_after_loading_counts_no_rows_and_draws_none() {
    let mut app = app("shop", false);
    three_pods(&mut app);
    app.update(AppEvent::WatchHealth { view: top_id(&app), health: WatchHealth::Forbidden { message: "no".into() } });
    let out = render(&mut app);
    assert!(title_line(&out).contains("pods(shop)[no access]"), "{out}");
    assert!(!out.contains("web-1") && !out.contains("[3]"), "{out}");
}

#[test]
fn a_long_progress_line_keeps_its_time_and_count_at_80_columns() {
    let mut app = app("shop", false);
    let node = "ip-10-0-123-45.eu-west-1.compute.internal"; // 40+ characters
    assert!(node.len() >= 40);
    app.update(AppEvent::Progress { id: 1, text: "deleting 0/5 pods".into() });
    app.update(AppEvent::Progress {
        id: 2,
        text: format!("draining {node} · evicted 7/11 · 2 refused (429), retrying"),
    });
    let out = render_at(&mut app, 80, 12);
    let line = out.lines().rev().nth(2).unwrap();
    assert!(line.contains(&format!("draining {node}")), "{out}");
    assert!(line.contains("… · 0s · +1 more"), "{out}");
    insta::assert_snapshot!(out);
    // A short one isn't cut.
    let mut app = app_with_progress("restarting deployment shop/web…");
    let out = render_at(&mut app, 80, 12);
    assert!(out.contains(" ⠋ restarting deployment shop/web… · 0s "), "{out}");
}

fn app_with_progress(text: &str) -> App {
    let mut app = app("shop", false);
    app.update(AppEvent::Progress { id: 1, text: text.into() });
    app
}

#[test]
fn a_result_from_another_context_names_it_before_the_marker() {
    let mut app = app("shop", false);
    app.update(AppEvent::Finished {
        id: 1,
        context: "staging".into(),
        result: Ok("restarting deployment shop/web".into()),
    });
    let out = render(&mut app);
    assert!(out.contains(" [staging] ✓ restarting deployment shop/web"), "{out}");
}

#[test]
fn an_empty_drilled_view_names_what_it_was_opened_from() {
    let mut app = app("shop", false);
    let id = top_id(&app);
    if let Some(View::Table(t)) = app.top_mut() {
        t.parent = Some("deployment/web".into());
    }
    app.update(AppEvent::Rows { view: id, rows: Vec::new(), relist: true, at: std::time::Instant::now() });
    let out = render(&mut app);
    assert!(out.contains("no pods for deployment/web") && !out.contains("no pods in"), "{out}");
}

#[test]
fn a_403_without_a_message_has_no_blank_reason_line() {
    let mut app = app("shop", false);
    app.update(AppEvent::WatchHealth { view: top_id(&app), health: WatchHealth::Forbidden { message: " ".into() } });
    let out = render(&mut app);
    let lines: Vec<&str> = out.lines().collect();
    let at = lines.iter().position(|l| l.contains("no access: list pods in shop")).expect(&out);
    assert!(lines[at + 1].trim_matches(|c| c == '"' || c == '│' || c == ' ').is_empty(), "{out}");
    assert!(!out.contains("loading"), "{out}");
}

fn explain_app(findings: Vec<crate::model::explain::Finding>) -> App {
    explain_app_of("web-crash", "Pod/web-crash is CrashLoopBackOff (0/1 ready)", findings)
}

fn explain_app_of(pod: &str, headline: &str, findings: Vec<crate::model::explain::Finding>) -> App {
    use crate::app::Effect;
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", pod, 45)]);
    let effects = press(&mut app, KeyCode::Char('X'));
    let Effect::Explain { view, .. } = effects[0] else { panic!("{effects:?}") };
    app.update(AppEvent::Explained { view, headline: headline.into(), report: Ok(findings) });
    app
}

fn findings() -> Vec<crate::model::explain::Finding> {
    use crate::model::explain::{Evidence, Finding, Severity};
    let f = |severity, title: &str, detail: &str| Finding {
        severity,
        title: title.into(),
        detail: detail.into(),
        evidence: Evidence::None,
        group: crate::model::explain::Group::Containers,
        restart: false,
        note: false,
    };
    vec![
        f(
            Severity::Error,
            "app: CrashLoopBackOff",
            "back-off 5m0s restarting failed container=app pod=web-crash_shop; the container exited with code 1 after starting up",
        ),
        f(Severity::Warn, "readiness probe failing", "Readiness probe failed: HTTP probe failed with statuscode: 503"),
        f(Severity::Info, "image pulled", ""),
    ]
}

#[test]
fn explain_view() {
    let mut app = explain_app(findings());
    insta::assert_snapshot!(render_at(&mut app, 70, 14));
}

#[test]
fn explain_view_clips_details_to_one_line() {
    let mut app = explain_app(findings());
    keys(&mut app, "wj");
    insta::assert_snapshot!(render_at(&mut app, 70, 12));
}

fn badimage_findings() -> Vec<crate::model::explain::Finding> {
    use crate::model::explain::{Evidence, Finding, Group, Severity};
    let events = Evidence::Events { namespace: Some("shop".into()), uid: "u".into(), label: "pod/web-badimage".into() };
    let evidence = |title: &str, detail: &str| Finding {
        severity: Severity::Info,
        title: title.into(),
        detail: detail.into(),
        evidence: events.clone(),
        group: Group::Evidence,
        restart: false,
        note: false,
    };
    vec![
        Finding {
            severity: Severity::Error,
            title: "web: image can't be pulled".into(),
            detail: "Back-off pulling image \"nginx:nope\"".into(),
            evidence: Evidence::None,
            group: Group::Containers,
            restart: false,
            note: false,
        },
        evidence("08:00:12  BackOff", "Back-off pulling image \"nginx:nope\""),
        evidence("07:59:58  Failed", "Error: ImagePullBackOff"),
        evidence("07:59:31  Failed", "Failed to pull image \"nginx:nope\": not found"),
    ]
}

#[test]
fn explain_view_of_a_bad_image_pod_shows_headline_groups_and_evidence() {
    let mut app =
        explain_app_of("web-badimage", "Pod/web-badimage is ImagePullBackOff (0/1 ready)", badimage_findings());
    let screen = render_at(&mut app, 70, 19);
    assert!(screen.contains("explain pod/web-badimage · 1 finding"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn explain_view_of_a_recently_restarted_pod_counts_it_and_enter_opens_previous_logs() {
    use crate::model::explain::{Evidence, Finding, Group, Severity};
    let restart = Finding {
        severity: Severity::Warn,
        title: "dex: restarted 4s ago (Error, exit code 1)".into(),
        detail: "Previous run ended 07:18:23 UTC after 3m2s".into(),
        evidence: Evidence::Container {
            namespace: "shop".into(),
            pod: "dex-0".into(),
            container: "dex".into(),
            previous: true,
            uid: Some("u".into()),
        },
        group: Group::Containers,
        restart: true,
        note: false,
    };
    let mut app = explain_app_of("dex-0", "Pod/dex-0 is Running (1/1 ready)", vec![restart]);
    let screen = render_at(&mut app, 70, 12);
    assert!(screen.contains("explain pod/dex-0 · 1 finding"), "{screen}");
    assert!(screen.contains("<enter> prev logs"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn explain_view_of_an_older_restart_is_info_without_a_finding_count() {
    use crate::model::explain::{Evidence, Finding, Group, Severity};
    let restart = Finding {
        severity: Severity::Info,
        title: "dex: last restarted 72m ago (Error, exit code 20)".into(),
        detail: "Previous run ended 18:43:00 UTC after 90s\nlast output: level=error msg=\"connection refused\"".into(),
        evidence: Evidence::Container {
            namespace: "argocd".into(),
            pod: "dex-0".into(),
            container: "dex".into(),
            previous: true,
            uid: Some("u".into()),
        },
        group: Group::Containers,
        restart: true,
        note: false,
    };
    let mut app = explain_app_of("dex-0", "Pod/dex-0 is Running (1/1 ready)", vec![restart]);
    let screen = render_at(&mut app, 70, 12);
    assert!(screen.contains("explain pod/dex-0 · no findings"), "{screen}");
    assert!(screen.contains("<enter> prev logs") && !screen.contains("No problems found"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn explain_view_of_a_pod_that_overcame_a_warning_shows_it_as_evidence() {
    use crate::model::explain::{Evidence, Finding, Group, Severity};
    let ok = Finding {
        severity: Severity::Info,
        title: "No problems found".into(),
        detail: String::new(),
        evidence: Evidence::None,
        group: Group::Healthy,
        restart: false,
        note: false,
    };
    let past = Finding {
        severity: Severity::Info,
        title: "16:13:20  FailedScheduling".into(),
        detail: "0/3 nodes are available: 1 node(s) had untolerated taint.".into(),
        evidence: Evidence::Events {
            namespace: Some("argocd".into()),
            uid: "u".into(),
            label: "pod/argocd-application-controller-0".into(),
        },
        group: Group::Evidence,
        restart: false,
        note: false,
    };
    let mut app = explain_app_of(
        "argocd-application-controller-0",
        "Pod/argocd-application-controller-0 is Running (1/1 ready) on local-k8s-cluster-worker2",
        vec![ok, past],
    );
    let screen = render_at(&mut app, 90, 12);
    assert!(screen.contains("explain pod/argocd-application-controller-0 · no findings"), "{screen}");
    assert!(screen.contains("on local-k8s-cluster-worker2") && screen.contains("No problems found"), "{screen}");
    assert!(screen.contains("Recent evidence") && screen.contains("FailedScheduling"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn explain_view_of_a_healthy_object_has_no_empty_headings() {
    use crate::model::explain::{Evidence, Finding, Group, Severity};
    let ok = Finding {
        severity: Severity::Info,
        title: "No problems found".into(),
        detail: String::new(),
        evidence: Evidence::None,
        group: Group::Healthy,
        restart: false,
        note: false,
    };
    let mut app = explain_app_of("web-ok", "Deployment/web is Ready (3/3)", vec![ok]);
    let screen = render_at(&mut app, 70, 10);
    assert!(screen.contains("Deployment/web is Ready (3/3)") && screen.contains("No problems found"), "{screen}");
    assert!(screen.contains("no findings") && !screen.contains("0 findings"), "{screen}");
    insta::assert_snapshot!(screen);
    for heading in ["Containers", "Recent evidence", "Volumes", "Scheduling", "rollout", "Other"] {
        assert!(!screen.contains(heading), "{heading} in {screen}");
    }
}

#[test]
fn explain_view_scrolls_with_the_headline_and_a_heading_kept() {
    let mut app =
        explain_app_of("web-badimage", "Pod/web-badimage is ImagePullBackOff (0/1 ready)", badimage_findings());
    keys(&mut app, "G");
    // Headline (2 rows), heading, one evidence line: the last entry stays in view under its heading.
    let screen = render_at(&mut app, 70, 10);
    assert!(screen.contains("Pod/web-badimage is") && screen.contains("Recent evidence"), "{screen}");
    assert!(screen.contains("07:59:31"), "{screen}");
}

fn finding_in(
    group: crate::model::explain::Group,
    severity: crate::model::explain::Severity,
    title: &str,
    detail: &str,
) -> crate::model::explain::Finding {
    use crate::model::explain::{Evidence, Finding, Group};
    let evidence = match group {
        Group::Evidence => {
            Evidence::Events { namespace: Some("faults".into()), uid: "u".into(), label: "pod/x".into() }
        }
        _ => Evidence::None,
    };
    Finding { severity, title: title.into(), detail: detail.into(), evidence, group, restart: false, note: false }
}

#[test]
fn explain_view_of_a_pod_too_big_for_any_node_shows_the_numbers() {
    use crate::model::explain::{Group, Severity};
    let findings = vec![
        finding_in(
            Group::Scheduling,
            Severity::Error,
            "can't be scheduled",
            "0/1 nodes are available: 1 Insufficient cpu, 1 Insufficient memory.\n\
             requests cpu 64, memory 512Gi; largest node allows cpu 8, memory 7.6Gi",
        ),
        finding_in(Group::Evidence, Severity::Info, "08:00:12  FailedScheduling (see above)", ""),
    ];
    let mut app = explain_app_of("too-big", "Pod/too-big is Pending (0/1 ready)", findings);
    let screen = render_at(&mut app, 80, 14);
    assert!(screen.contains("(see above)"), "{screen}");
    assert!(screen.contains("largest node allows cpu 8, memory 7.6Gi"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn explain_view_of_a_failing_liveness_probe_shows_what_it_checks() {
    use crate::model::explain::{Group, Severity};
    let findings = vec![
        finding_in(
            Group::Containers,
            Severity::Warn,
            "liveness probe failing",
            "Liveness probe failed (no output)\nchecks: exec false every 3s, fails after 1",
        ),
        finding_in(Group::Evidence, Severity::Info, "08:00:12  Unhealthy (see above)", ""),
        finding_in(
            Group::Evidence,
            Severity::Info,
            "08:00:03  BackOff",
            "Back-off restarting failed container app in pod liveness-failing_faults",
        ),
    ];
    let mut app = explain_app_of("liveness-failing", "Pod/liveness-failing is Running (1/1 ready)", findings);
    let screen = render_at(&mut app, 80, 17);
    assert!(screen.contains("checks: exec false every 3s, fails after 1"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn explain_view_loading_and_failed() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let effects = press(&mut app, KeyCode::Char('X'));
    let crate::app::Effect::Explain { view, .. } = effects[0] else { panic!("{effects:?}") };
    let screen = render_at(&mut app, 70, 8);
    assert!(screen.contains("explain pod/web-1") && screen.contains("loading…"), "{screen}");
    app.update(AppEvent::Explained { view, headline: String::new(), report: Err("pods \"web-1\" not found".into()) });
    let screen = render_at(&mut app, 70, 8);
    assert!(screen.contains("pods \"web-1\" not found") && !screen.contains("loading"), "{screen}");
}

#[test]
fn explain_view_scrolls_to_keep_the_selection_visible() {
    let mut app = explain_app(findings());
    // Only one line fits under the headline and a heading: the selection must stay on screen.
    keys(&mut app, "G");
    let screen = render_at(&mut app, 70, 10);
    assert!(screen.contains("image pulled") && !screen.contains("app: CrashLoopBackOff"), "{screen}");
    keys(&mut app, "g");
    assert!(render_at(&mut app, 70, 10).contains("app: CrashLoopBackOff"));
}

#[test]
fn explain_hints_and_help() {
    let mut app = explain_app(findings());
    let hints = grid(&render_at(&mut app, 120, 8));
    for want in ["<enter> describe", "<l> logs", "<E> events", "<r> refresh", "<w> clip", "<esc> back"] {
        assert!(hints.contains(want), "{want} in {hints}");
    }
    keys(&mut app, "w");
    let hints = grid(&render_at(&mut app, 120, 8));
    assert!(hints.contains("<w> wrap"), "{hints}");
    keys(&mut app, "?");
    let screen = render_at(&mut app, 120, 30);
    assert!(screen.contains("refresh the report") && screen.contains("events behind a finding"), "{screen}");
    let mut app = app_rw();
    pods(&mut app, &[("shop", "web-1", 45)]);
    let hints = grid(&render_at(&mut app, 200, 6));
    assert!(hints.contains("<d> desc") && hints.contains("<X> explain"), "{hints}");
}

#[test]
fn explain_enter_hint_says_events_on_a_recent_evidence_row() {
    let mut app = explain_app_of("web-badimage", "Pod/web-badimage is ImagePullBackOff", badimage_findings());
    let hints = grid(&render_at(&mut app, 120, 8));
    assert!(hints.contains("<enter> describe"), "{hints}");
    keys(&mut app, "j");
    let hints = grid(&render_at(&mut app, 120, 8));
    assert!(hints.contains("<enter> events") && !hints.contains("<enter> describe"), "{hints}");
    keys(&mut app, "?");
    let screen = render_at(&mut app, 120, 30);
    assert!(screen.contains("a restart: its previous logs; a recent-evidence row"), "{screen}");
}

#[test]
fn explain_view_highlights_the_selected_title() {
    let mut app = explain_app(findings());
    keys(&mut app, "j");
    let mut term = Terminal::new(TestBackend::new(70, 12)).unwrap();
    term.draw(|f| draw(f, &mut app)).unwrap();
    let buf = term.backend().buffer();
    // Rows: header, border, then finding 1 (3 lines wrapped), finding 2 title.
    let bg = |y: u16| buf[(10, y)].bg;
    assert_eq!(bg(5), crate::ui::theme::selected().bg.unwrap(), "the second finding's title");
    assert_ne!(bg(2), bg(5));
    assert_ne!(bg(6), bg(5), "its detail is not highlighted");
}

#[test]
fn fit_hints_drops_lowest_priority_latest_first_and_keeps_order() {
    let hint = |k: &str, p: u8| hint(k, "xx", p);
    let all = vec![hint(":", 0), hint("a", 1), hint("b", 3), hint("c", 2), hint("d", 3), hint("q", 0)];
    let keys = |v: Vec<Hint>| v.into_iter().map(|h| h.key).collect::<Vec<_>>();
    let w = all[0].width(); // every hint is 8 wide
    assert_eq!(keys(fit_hints(all.clone(), w * 6)), [":", "a", "b", "c", "d", "q"]);
    assert_eq!(keys(fit_hints(all.clone(), w * 5)), [":", "a", "b", "c", "q"]);
    assert_eq!(keys(fit_hints(all.clone(), w * 4)), [":", "a", "c", "q"]);
    assert_eq!(keys(fit_hints(all.clone(), w * 3)), [":", "a", "q"]);
    assert_eq!(keys(fit_hints(all.clone(), 1)), [":", "q"]);
}

#[test]
fn esc_survives_an_80_column_hint_bar_in_explain_logs_and_text_views() {
    let mut explain = explain_app(findings());
    let screen = render_at(&mut explain, 80, 14);
    assert!(screen.contains("<esc> back"), "explain: {screen}");

    let mut logs = app("shop", false);
    pods(&mut logs, &[("shop", "web-1", 45)]);
    let effects = press(&mut logs, KeyCode::Char('l'));
    let crate::app::Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    logs.update(AppEvent::LogLines { view, lines: vec!["a line".into()] });
    keys(&mut logs, "/li\n");
    let screen = render_at(&mut logs, 80, 10);
    assert!(screen.contains("<esc> clear filter"), "logs: {screen}");

    let mut text = app_with_yaml_search();
    let screen = render_at(&mut text, 80, 10);
    assert!(screen.contains("<esc> clear search"), "text: {screen}");
}

fn app_with_yaml_search() -> App {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let effects = press(&mut app, KeyCode::Char('y'));
    let crate::app::Effect::Fetch { view, .. } = effects[0] else { panic!() };
    app.update(AppEvent::Text { view, text: Ok("kind: Pod\nspec:\n  nodeName: node-a\n".into()) });
    keys(&mut app, "/node\n");
    app
}

#[test]
fn esc_is_never_dropped_even_on_a_tiny_bar() {
    let mut app = explain_app(findings());
    let hints = fit_hints(key_grid(&app).line(), 30);
    assert!(hints.iter().any(|h| h.key == "esc"), "{hints:?}");
    keys(&mut app, "/");
    let hints = fit_hints(key_grid(&app).line(), 10);
    assert!(hints.iter().any(|h| h.key == "esc"), "{hints:?}");
}

#[test]
fn containers_table_hints_offer_events() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let row = Row {
        key: "shop/web-1".into(),
        namespace: "shop".into(),
        name: "web-1".into(),
        containers: vec!["app".into()].into(),
        ..Row::default()
    };
    app.update(AppEvent::Rows { view: id, rows: vec![Arc::new(row)], relist: true, at: std::time::Instant::now() });
    press(&mut app, KeyCode::Enter);
    let hints = key_grid(&app).line();
    assert!(hints.iter().any(|h| h.key == "E" && h.what == "events"), "{hints:?}");
    assert!(render_at(&mut app, 160, 10).contains("<E> events"));
}

#[test]
fn label_and_fuzzy_filters_show_in_the_title() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "web-2", 45), ("shop", "db-crash", 600)]);
    keys(&mut app, "/-l app=web\n");
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "web-2", 45)]);
    keys(&mut app, "/-f w2\n");
    let screen = render(&mut app);
    assert!(screen.contains("<-l app=web> </-f w2>"), "{screen}");
    assert!(screen.contains("<esc> clear filter"), "{screen}");
    insta::assert_snapshot!(screen);
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))));
    let screen = render(&mut app);
    assert!(screen.contains("<esc> clear labels") && !screen.contains("</-f"), "{screen}");
}

#[test]
fn table_hints_offer_owner_and_copy() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let hints = key_grid(&app).line();
    assert!(hints.iter().any(|h| h.key == "J" && h.what == "owner" && h.priority == LOW), "{hints:?}");
    assert!(hints.iter().any(|h| h.key == "c" && h.what == "copy" && h.priority == LOW), "{hints:?}");
    let screen = render_at(&mut app, 200, 8);
    assert!(grid(&screen).contains("<J> owner"), "{screen}");
    insta::assert_snapshot!(grid(&screen));
    keys(&mut app, "?");
    let help = render_at(&mut app, 120, 30);
    assert!(help.contains("jump to the controller") && help.contains("copy the selected name"), "{help}");
}

#[test]
fn help_describes_the_command_arguments_and_the_dash_key() {
    let app = app("default", false);
    let help = help_for(&app);
    let colon =
        help.iter().filter(|(k, _)| k.starts_with(':')).map(|(k, d)| format!("{k} {d}")).collect::<Vec<_>>().join(" ");
    for word in ["/filter", "label selector", "ns", "all", ":ctx", ":skin"] {
        assert!(colon.contains(word), "{word}: {colon}");
    }
    assert_eq!(help.iter().find(|(k, _)| *k == "-").expect("-").1, "the view you were on before");
}

#[test]
fn cronjobs_offer_trigger_and_deployments_rollback_unless_read_only() {
    for (readonly, shown) in [(false, true), (true, false)] {
        let mut app = app("shop", readonly);
        keys(&mut app, ":cj\n");
        let hints = grid(&render_at(&mut app, 200, 6));
        assert_eq!(hints.contains("<t> trigger"), shown, "{hints}");
        keys(&mut app, ":deploy\n");
        let hints = grid(&render_at(&mut app, 200, 6));
        assert_eq!(hints.contains("<^l> rollback"), shown, "{hints}");
    }
}

#[test]
fn nodes_offer_cordon_and_drain_unless_read_only() {
    for (readonly, shown) in [(false, true), (true, false)] {
        let mut app = app("shop", readonly);
        keys(&mut app, ":no\n");
        let hints = grid(&render_at(&mut app, 200, 6));
        assert_eq!(hints.contains("<u> cordon") && hints.contains("<r> drain"), shown, "{hints}");
    }
}

// ---- port-forwards ------------------------------------------------------

/// A listening forward; `target` is "pod ns/name" or "svc ns/name → pod".
fn forward(id: u64, target: &str, local: u16, remote: u16, connections: u64) -> crate::model::ports::ForwardInfo {
    use crate::model::ports::ForwardTarget;
    let (what, rest) = target.split_once(' ').unwrap();
    let (namespace, name) = rest.split(" → ").next().unwrap().split_once('/').unwrap();
    let (namespace, name) = (namespace.to_owned(), name.to_owned());
    let kind = match what {
        "svc" => ForwardTarget::Service { namespace, name },
        _ => ForwardTarget::Pod { namespace, name },
    };
    crate::model::ports::ForwardInfo {
        id,
        target: target.into(),
        kind,
        local,
        remote,
        connections,
        state: crate::model::ports::ForwardState::Listening,
    }
}

#[test]
fn header_counts_the_port_forwards() {
    let mut app = app("shop", false);
    app.server_version = ServerVersion::Known("v1.35.0".into());
    app.update(AppEvent::Forwards(vec![forward(1, "pod shop/web-1", 8080, 80, 0)]));
    let screen = render(&mut app);
    assert!(screen.lines().next().unwrap().contains("⇄ 1"), "{screen}");
    insta::assert_snapshot!(screen);
    app.update(AppEvent::Forwards(Vec::new()));
    assert!(!render(&mut app).lines().next().unwrap().contains('⇄'));
}

fn failing(mut f: crate::model::ports::ForwardInfo) -> crate::model::ports::ForwardInfo {
    f.state = crate::model::ports::ForwardState::Error("connection refused".into());
    f
}

#[test]
fn header_counts_forwards_in_the_accent_and_errors_in_warn() {
    let dark = theme::Palette::dark();
    let mut app = app("shop", false);
    app.server_version = ServerVersion::Known("v1.35.0".into());
    let (web, api) = (forward(1, "pod shop/web-1", 8080, 80, 0), forward(2, "svc shop/api → api-1", 9090, 80, 0));
    app.update(AppEvent::Forwards(vec![web.clone(), api.clone()]));
    let first = header_at(&mut app, 100);
    assert!(first.ends_with(" ● live  ⇄ 2  k8s 1.35\""), "{first}");
    let buf = buffer_with(dark, &mut app);
    let (x, y) = find(&buf, "k8s");
    assert_eq!(buf[(x - 5, y)].symbol(), "⇄");
    assert_eq!(buf[(x - 5, y)].fg, dark.accent);

    app.update(AppEvent::Forwards(vec![web.clone(), failing(api.clone())]));
    let first = header_at(&mut app, 100);
    assert!(first.ends_with(" ● live  ⇄ 2 · 1 error  k8s 1.35\""), "{first}");
    let buf = buffer_with(dark, &mut app);
    let (x, y) = find(&buf, "error");
    assert_eq!(buf[(x, y)].fg, dark.warn);
    app.update(AppEvent::Forwards(vec![failing(web), failing(api)]));
    assert!(header_at(&mut app, 100).contains("⇄ 2 · 2 errors"));
}

/// The cell where `text` starts on the row that contains `row`.
fn find_on(buf: &ratatui::buffer::Buffer, row: &str, text: &str) -> (u16, u16) {
    let line = |y: u16| (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_owned()).collect::<String>();
    let y = (0..buf.area.height).find(|&y| line(y).contains(row)).expect(row);
    let cells: Vec<String> = (0..buf.area.width).map(|x| buf[(x, y)].symbol().to_owned()).collect();
    let want: Vec<String> = text.chars().map(String::from).collect();
    let x = (0..cells.len()).find(|&x| cells[x..].starts_with(&want)).expect(text);
    (x as u16, y)
}

#[test]
fn pods_and_services_with_a_forward_are_marked_after_their_name() {
    let dark = theme::Palette::dark();
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "api-7f9c", 3 * 86400), ("shop", "db-0", 5 * 3600 + 120)]);
    app.update(AppEvent::Forwards(vec![
        forward(1, "pod shop/web-1", 8080, 80, 0),
        failing(forward(2, "pod shop/db-0", 5432, 5432, 0)),
        forward(3, "pod other/api-7f9c", 9000, 9000, 0),
        forward(4, "svc shop/api-7f9c → web-1", 9001, 80, 0),
    ]));
    let screen = render(&mut app);
    let line = |name: &str| screen.lines().find(|l| l.contains(name)).unwrap().to_owned();
    assert!(line("web-1").contains("web-1 ⇄ ") && !line("web-1").contains("⇄!"), "{screen}");
    assert!(line("db-0").contains("db-0 ⇄!"), "{screen}");
    // Another namespace's pod, and a service of the same name: unmarked.
    assert!(!line("api-7f9c").contains('⇄'), "{screen}");
    insta::assert_snapshot!(screen);
    let buf = buffer_with(dark, &mut app);
    let (x, y) = find_on(&buf, "web-1", "⇄");
    assert_eq!(buf[(x, y)].fg, dark.accent);
    let (x, y) = find_on(&buf, "db-0", "⇄!");
    assert_eq!((buf[(x, y)].fg, buf[(x + 1, y)].fg), (dark.warn, dark.warn));
    let (x, y) = find_on(&buf, "db-0", "db-0");
    assert_ne!(buf[(x, y)].fg, dark.warn, "only the mark");

    keys(&mut app, ":svc\n");
    let rows = vec![
        Arc::new(Row {
            key: "shop/api-7f9c".into(),
            namespace: "shop".into(),
            name: "api-7f9c".into(),
            ..Row::default()
        }),
        Arc::new(Row { key: "shop/web-1".into(), namespace: "shop".into(), name: "web-1".into(), ..Row::default() }),
    ];
    let id = top_id(&app);
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
    let screen = render(&mut app);
    let line = |name: &str| screen.lines().find(|l| l.contains(name)).unwrap().to_owned();
    assert!(line("api-7f9c").contains("api-7f9c ⇄"), "{screen}");
    assert!(!line("web-1").contains('⇄'), "a pod's forward doesn't mark a service: {screen}");
}

#[test]
fn a_cut_marked_name_ends_in_an_ellipsis_before_its_mark() {
    let mut app = app("shop", false);
    let long = "checkout-api-7f9c8d6b5-abcde-0123456789-very-long-replica-name";
    pods(&mut app, &[("shop", long, 45)]);
    app.update(AppEvent::Forwards(vec![forward(1, &format!("pod shop/{long}"), 8080, 80, 0)]));
    let screen = render_at(&mut app, 60, 10);
    let line = screen.lines().find(|l| l.contains("checkout")).unwrap();
    assert!(line.contains("… ⇄") && !line.contains(long), "{screen}");
}

#[test]
fn the_mark_never_takes_the_place_of_the_name() {
    let mut app = app("shop", false);
    let long = "checkout-api-7f9c8d6b5-abcde";
    pods(&mut app, &[("shop", long, 45), ("shop", "db-0", 60)]);
    app.update(AppEvent::Forwards(vec![failing(forward(1, &format!("pod shop/{long}"), 8080, 80, 0))]));
    let screen = render_at(&mut app, 120, 10);
    assert!(screen.contains(&format!("{long} ⇄!")), "{screen}");
}

#[test]
fn pf_table_lists_target_ports_connections_and_state() {
    let mut app = app("shop", false);
    let mut failing = forward(2, "svc shop/api", 9090, 8080, 0);
    failing.state = crate::model::ports::ForwardState::Error("connection refused".into());
    app.update(AppEvent::Forwards(vec![forward(1, "pod shop/web-1", 8080, 80, 2), failing]));
    keys(&mut app, ":pf\n");
    let screen = render(&mut app);
    assert!(screen.contains("<^d> stop") && screen.contains("<esc> back"), "{screen}");
    insta::assert_snapshot!(screen);
    keys(&mut app, "?");
    let help = render_at(&mut app, 120, 30);
    assert!(help.contains("stop the selected port-forward") && !help.contains("edit in"), "{help}");
}

#[test]
fn an_empty_pf_table_shows_its_target_header_whole() {
    let mut app = app("shop", false);
    keys(&mut app, ":pf\n");
    let screen = render(&mut app);
    assert!(screen.contains("TARGET") && !screen.contains("TARGE "), "{screen}");
    assert!(screen.lines().any(|l| l.contains("TARGET") && l.contains("LOCAL")), "{screen}");
}

#[test]
fn pod_and_service_tables_offer_port_forward_even_read_only() {
    for readonly in [false, true] {
        let mut app = app("shop", readonly);
        pods(&mut app, &[("shop", "web-1", 45)]);
        let hints = grid(&render_at(&mut app, 240, 6));
        assert!(hints.contains("<F> forward") && hints.contains("<^z> faults"), "{hints}");
        keys(&mut app, ":svc\n");
        let hints = grid(&render_at(&mut app, 240, 6));
        assert!(hints.contains("<F> forward"), "{hints}");
        keys(&mut app, ":deploy\n");
        let hints = grid(&render_at(&mut app, 240, 6));
        assert!(!hints.contains("<F>"), "{hints}");
    }
}

#[test]
fn the_local_port_input_shows_why_it_was_refused() {
    use crate::app::overlay::{ForwardStart, Input, InputFor, Overlay};
    let mut app = app("shop", false);
    app.overlay = Some(Overlay::Input(Input {
        title: "Port-forward pod shop/web-1:80".into(),
        label: "local port".into(),
        input: "8080".into(),
        error: Some("127.0.0.1:8080: address already in use".into()),
        action: InputFor::LocalPort(ForwardStart {
            namespace: "shop".into(),
            pod: "web-1".into(),
            remote: 80,
            target_label: "pod shop/web-1".into(),
            kind: crate::model::ports::ForwardTarget::Pod { namespace: "shop".into(), name: "web-1".into() },
        }),
    }));
    let screen = render(&mut app);
    assert!(screen.contains("local port: 8080") && screen.contains("address already in use"), "{screen}");
}

#[test]
fn a_read_only_context_flags_the_header_and_drops_write_keys_until_left() {
    let switch = |app: &mut App, context: &str, readonly: bool| {
        let info = crate::cluster::ClusterInfo { context: context.into(), ..FakeCluster::info() };
        let settings = Box::new(crate::config::Settings { readonly, ..Default::default() });
        app.update(AppEvent::ContextSwitched { info, contexts: Vec::new(), settings, remembered: Default::default() });
        app.server_version = ServerVersion::Known("v1.35.0".into());
        app.flash = None;
    };
    let mut app = app_rw();
    switch(&mut app, "prod", true);
    let screen = render_at(&mut app, 160, 6);
    insta::assert_snapshot!(screen);
    assert!(!screen.lines().last().unwrap().contains("delete"));
    switch(&mut app, "kind-dev", false);
    let screen = render_at(&mut app, 160, 6);
    assert!(!screen.contains("READONLY"), "{screen}");
    assert!(screen.lines().last().unwrap().contains("<^d> delete"), "{screen}");
}

#[test]
fn the_light_palette_colors_the_screen() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "api-1", 45), ("shop", "web-crash", 60)]);
    let light = theme::Palette::light();
    let buf = theme::with(light, || {
        let mut term = Terminal::new(TestBackend::new(100, 10)).unwrap();
        term.draw(|f| draw(f, &mut app)).unwrap();
        term.backend().buffer().clone()
    });
    let find = |name: &str| {
        (0..buf.area.height)
            .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
            .find(|&(x, y)| (0..name.len() as u16).all(|i| buf[(x + i, y)].symbol() == &name[i as usize..=i as usize]))
            .expect(name)
    };
    // The selected row is on the cursor tint; a failing one is in the error color.
    let (x, y) = find("api-1");
    assert_eq!((buf[(x, y)].fg, Some(buf[(x, y)].bg)), (light.cursor_fg, light.cursor_bg));
    let (x, y) = find("web-crash");
    assert_eq!(buf[(x, y)].fg, light.error);
    assert_ne!(light.accent, theme::Palette::dark().accent);
    // The override is this thread's, and over once `with` returns.
    assert_eq!(theme::current(), theme::Palette::dark());
}

#[test]
fn high_contrast_is_bold_where_it_matters() {
    let hc = theme::Palette::high_contrast();
    theme::with(hc, || {
        assert!(theme::error().add_modifier.contains(ratatui::style::Modifier::BOLD));
        assert_eq!(theme::error().fg, Some(hc.error));
    });
    assert!(!theme::error().add_modifier.contains(ratatui::style::Modifier::BOLD));
}

// ---- M13: the frame -----------------------------------------------------

fn three_pods(app: &mut App) {
    pods(app, &[("shop", "web-1", 45), ("shop", "api-7f9c", 3 * 86400), ("shop", "db-0", 5 * 3600 + 120)]);
}

#[test]
fn a_flash_gets_its_own_line_and_the_breadcrumb_stays() {
    let mut app = app("shop", false);
    three_pods(&mut app);
    // Just tall enough for the three rows without a flash.
    let before = render_at(&mut app, 100, 10);
    app.flash_info("deleted 5 pods");
    let screen = render_at(&mut app, 100, 10);
    assert!(screen.contains(" pods(shop) ") && screen.contains(" ✓ deleted 5 pods"), "{screen}");
    // The table gives up a row while the flash shows, and gets it back.
    assert!(!screen.contains("web-1") && before.contains("web-1"), "{before}\n{screen}");
    insta::assert_snapshot!(screen);
    app.flash = None;
    assert_eq!(render_at(&mut app, 100, 10), before);
}

#[test]
fn a_warn_flash_is_marked() {
    let mut app = app("shop", true);
    three_pods(&mut app);
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))));
    let screen = render(&mut app);
    assert!(screen.contains(" ! read-only mode: changes are disabled"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn an_error_flash_is_marked() {
    let mut app = app("shop", false);
    app.update(AppEvent::Done(Err("forbidden".into())));
    assert!(render(&mut app).contains(" ✗ forbidden"));
}

fn aliased(readonly: bool) -> App {
    let mut app = app("shop", readonly);
    app.settings.alias = Some("production-eu".into());
    app.server_version = ServerVersion::Known("v1.35.0".into());
    three_pods(&mut app);
    app
}

#[test]
fn an_alias_readonly_and_a_flash_fit_80_columns() {
    let mut app = aliased(true);
    app.flash_warn("blocked by guardrail: never delete in prod, use the change process instead");
    let screen = render_at(&mut app, 80, 24);
    let lines: Vec<&str> = screen.lines().collect();
    assert!(lines[0].starts_with("\" production-eu   shop ") && lines[0].contains("READONLY"), "{}", lines[0]);
    // The breadcrumb keeps its line; the namespace keys give way if need be.
    assert!(lines[20].contains("pods(shop)"), "{}", lines[20]);
    assert!(lines[21].contains("! blocked by guardrail"), "{}", lines[21]);
    insta::assert_snapshot!(screen);
    for (w, h) in [(120, 36), (200, 50)] {
        let screen = render_at(&mut app, w, h);
        let lines: Vec<&str> = screen.lines().map(|l| l.trim_matches('"')).collect();
        assert!(lines[0].starts_with(" production-eu   shop ") && lines[0].contains("READONLY"), "{w}: {}", lines[0]);
        assert!(lines[h as usize - 4].contains("pods(shop)"), "{w}");
    }
}

/// The header line at `w` columns.
fn header_at(app: &mut App, w: u16) -> String {
    render_at(app, w, 24).lines().next().unwrap().to_owned()
}

#[test]
fn a_long_eks_context_shows_its_alias_and_never_the_arn() {
    let mut app = eks_prod();
    app.settings.alias = None;
    for w in [80, 120] {
        let first = header_at(&mut app, w);
        assert!(first.starts_with("\" prod-payments-eu   payments "), "{w}: {first}");
        assert!(first.contains("READONLY") && !first.contains("arn:aws"), "{w}: {first}");
    }
    insta::assert_snapshot!(header_at(&mut app, 80));
}

#[test]
fn compact_mode_hides_the_header_and_hints() {
    let mut app = app("shop", false);
    three_pods(&mut app);
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('e'), KeyModifiers::CONTROL))));
    app.flash_info("copied web-1");
    let screen = render(&mut app);
    assert!(!screen.contains(" dev ") && !screen.contains("<q> quit"), "{screen}");
    assert!(screen.contains("pods(shop)") && screen.contains("✓ copied web-1"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn fullscreen_yaml_is_the_document_alone() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let effects = press(&mut app, KeyCode::Char('y'));
    let crate::app::Effect::Fetch { view, .. } = effects[0] else { panic!() };
    let yaml = "apiVersion: v1\nkind: Pod\nmetadata:\n  name: web-1\n  namespace: shop\nspec:\n  nodeName: node-a\n";
    app.update(AppEvent::Text { view, text: Ok(yaml.into()) });
    let normal = render(&mut app);
    assert!(normal.contains("<F> fullscreen"), "{normal}");
    keys(&mut app, "F");
    let screen = render(&mut app);
    assert!(!screen.contains(" dev ") && !screen.contains("<esc>") && !screen.contains(" › "), "{screen}");
    insta::assert_snapshot!(screen);
    press(&mut app, KeyCode::Esc);
    assert_eq!(render(&mut app), normal);
}

#[test]
fn help_lists_compact_and_fullscreen() {
    let mut app = app("shop", false);
    assert!(help_for(&app).iter().any(|(k, _)| *k == "^e"));
    pods(&mut app, &[("shop", "web-1", 45)]);
    keys(&mut app, "y");
    assert!(help_for(&app).iter().any(|(k, w)| *k == "F" && w.starts_with("fullscreen")));
}

// ---- help: sections, search, jumps ---------------------------------------

/// One pod with a uid for a key, which `E` needs.
fn pod_with_uid(app: &mut App) {
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let row = Row { key: "uid-1".into(), namespace: "shop".into(), name: "web-1".into(), ..Row::default() };
    app.update(AppEvent::Rows { view: id, rows: vec![Arc::new(row)], relist: true, at: std::time::Instant::now() });
}

fn help_screen(app: &mut App) -> String {
    render_at(app, 120, 40)
}

#[test]
fn help_from_a_pod_table_opens_on_the_pods_section() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    keys(&mut app, "?");
    let screen = help_screen(&mut app);
    let first = screen.lines().find(|l| l.contains("keys · k9s-rs")).map(|_| ()).and(screen.lines().nth(1));
    assert!(first.is_some_and(|l| l.contains("Pods")), "{screen}");
    assert!(!screen.contains("drain") && !screen.contains("trigger"), "only this view's keys: {screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn help_from_logs_opens_on_the_logs_section() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    press(&mut app, KeyCode::Char('l'));
    keys(&mut app, "?");
    let screen = help_screen(&mut app);
    assert!(screen.lines().nth(1).is_some_and(|l| l.contains("Logs")), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn the_sections_are_titled_by_what_you_are_looking_at() {
    for (cmd, title) in
        [(":no\n", "Nodes"), (":cj\n", "CronJobs"), (":deploy\n", "Deployments"), (":pf\n", "Port-forwards (:pf)")]
    {
        let mut app = app("shop", false);
        keys(&mut app, cmd);
        keys(&mut app, "?");
        let screen = help_screen(&mut app);
        assert!(screen.lines().nth(1).is_some_and(|l| l.contains(title)), "{title}: {screen}");
    }
}

#[test]
fn searching_help_for_drain_shows_only_the_node_drain_line_and_its_section() {
    let mut app = app("shop", false);
    keys(&mut app, ":no\n");
    keys(&mut app, "?/DRAIN");
    let screen = help_screen(&mut app);
    assert!(screen.contains("Nodes") && screen.contains("drain the node"), "{screen}");
    for gone in ["Global", "Tables", "uncordon", "quit", "YAML"] {
        assert!(!screen.contains(gone), "{gone}: {screen}");
    }
    assert!(screen.contains("/ DRAIN"), "the input sits on help's own line: {screen}");
}

#[test]
fn bracket_keys_jump_between_sections() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    keys(&mut app, "?");
    let at = |app: &mut App| render_at(app, 120, 14).lines().nth(1).unwrap().to_owned();
    assert!(at(&mut app).contains("Pods"));
    keys(&mut app, "]");
    assert!(at(&mut app).contains("Global"), "{}", at(&mut app));
    keys(&mut app, "]");
    assert!(at(&mut app).contains("Tables"));
    keys(&mut app, "[");
    assert!(at(&mut app).contains("Global"));
    keys(&mut app, "[");
    assert!(at(&mut app).contains("Pods"));
}

#[test]
fn esc_clears_the_help_search_before_it_closes_help() {
    let mut app = app("shop", false);
    keys(&mut app, "?/yaml");
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_some() && app.help.query.is_empty() && !app.help.typing);
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_none());
    // enter keeps the search and leaves the input; esc clears it, then closes.
    keys(&mut app, "?/yaml\n");
    assert!(app.overlay.is_some() && app.help.query == "yaml" && !app.help.typing);
    assert!(help_screen(&mut app).contains("/ yaml"));
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_some() && app.help.query.is_empty());
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_none());
}

#[test]
fn the_events_table_hints_fullscreen_at_the_lowest_priority() {
    let mut app = app("shop", false);
    pod_with_uid(&mut app);
    keys(&mut app, "E");
    let hints = grid(&render_at(&mut app, 240, 6));
    assert!(hints.contains("<F> fullscreen") && hints.contains("<^z> faults"), "{hints}");
    let narrow = grid(&render_at(&mut app, 60, 6));
    assert!(!narrow.contains("<F> fullscreen") && narrow.contains("<?> all keys"), "{narrow}");
}

#[test]
fn fullscreen_resets_when_the_top_view_changes_kind() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    keys(&mut app, "yF");
    assert!(app.fullscreen);
    keys(&mut app, ":no\n");
    assert!(!app.fullscreen, "a command to another view");
    keys(&mut app, ":po\n");
    pod_with_uid(&mut app);
    keys(&mut app, "E");
    keys(&mut app, "F");
    assert!(app.fullscreen);
    press(&mut app, KeyCode::Esc);
    press(&mut app, KeyCode::Esc);
    assert!(!app.fullscreen);
    keys(&mut app, "yF");
    keys(&mut app, "w");
    assert!(app.fullscreen, "it stays while you stay in the document");
}

#[test]
fn the_hundred_column_table_bars_keep_faults() {
    // `^z` is never dropped, however crowded the table's bar is.
    {
        let mut app = app("shop", false);
        pods(&mut app, &[("shop", "web-1", 45)]);
        let hints = grid(&render_at(&mut app, 100, 6));
        assert!(hints.contains("<^z> faults"), "read-write pods: {hints}");
    }
    for cmd in [":ctx\n", ":pf\n"] {
        let mut app = app("shop", false);
        keys(&mut app, cmd);
        let hints = grid(&render_at(&mut app, 100, 6));
        assert!(hints.contains("<^z> faults"), "{cmd}: {hints}");
    }
}

#[test]
fn two_bracket_presses_between_draws_move_two_sections() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    keys(&mut app, "?]]");
    assert!(render_at(&mut app, 120, 14).lines().nth(1).unwrap().contains("Tables"));
}

// ---- M13: health under the cursor, recent changes -------------------------

fn buffer_with(palette: theme::Palette, app: &mut App) -> ratatui::buffer::Buffer {
    buffer_at(app, palette, 100, 10)
}

fn buffer_at(app: &mut App, palette: theme::Palette, width: u16, height: u16) -> ratatui::buffer::Buffer {
    theme::with(palette, || {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        term.backend().buffer().clone()
    })
}

/// Where `text` starts on the screen.
fn find(buf: &ratatui::buffer::Buffer, text: &str) -> (u16, u16) {
    (0..buf.area.height)
        .flat_map(|y| (0..buf.area.width).map(move |x| (x, y)))
        .find(|&(x, y)| {
            x as usize + text.len() <= buf.area.width as usize
                && (0..text.len() as u16).all(|i| buf[(x + i, y)].symbol() == &text[i as usize..=i as usize])
        })
        .expect(text)
}

/// `pods`, then a live update in which `name` restarted, as of `at`.
fn restarted(app: &mut App, name: &str, at: std::time::Instant) {
    let Some(View::Table(t)) = app.top() else { panic!() };
    let id = t.id;
    let restarts = t.model.column("RESTARTS").unwrap();
    let rows: Vec<_> = (0..t.model.total())
        .filter_map(|i| t.model.row(i).cloned())
        .map(|r| {
            if r.name != name {
                return r;
            }
            let mut r = (*r).clone();
            let mut cells = r.cells.to_vec();
            cells[restarts] = "7".into();
            r.cells = cells.into();
            Arc::new(r)
        })
        .collect();
    app.update(AppEvent::Rows { view: id, rows, relist: false, at });
}

#[test]
fn the_cursor_keeps_a_failing_rows_colour_in_every_palette() {
    for palette in [theme::Palette::dark(), theme::Palette::light(), theme::Palette::high_contrast()] {
        let mut app = app("shop", false);
        pods(&mut app, &[("shop", "api-1", 45), ("shop", "web-crash", 60)]);
        keys(&mut app, "j");
        let buf = buffer_with(palette, &mut app);
        let (x, y) = find(&buf, "web-crash");
        let cell = &buf[(x, y)];
        let tint = palette.cursor_bg.unwrap_or(Color::Reset);
        assert_eq!((cell.fg, cell.bg), (palette.error, tint), "{palette:?}");
        assert!(cell.modifier.contains(Modifier::BOLD));
        // The status cell too, not just the name.
        let (sx, sy) = find(&buf, "CrashLoopBackOff");
        assert_eq!((buf[(sx, sy)].fg, buf[(sx, sy)].bg), (palette.error, tint));
        // The bar in the gutter, in the accent.
        assert_eq!(buf[(0, y)].symbol(), "▌");
        assert_eq!(buf[(0, y)].fg, palette.accent);
        // Readable: a tint is neither the error colour nor the accent.
        assert_ne!(palette.cursor_bg, Some(palette.error));
        assert_ne!(palette.cursor_bg, Some(palette.accent));
    }
}

#[test]
fn high_contrast_underlines_the_cursor_instead_of_tinting_it() {
    let hc = theme::Palette::high_contrast();
    assert_eq!(hc.cursor_bg, None);
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "api-1", 45), ("shop", "web-crash", 60)]);
    keys(&mut app, "j");
    let buf = buffer_with(hc, &mut app);
    let (x, y) = find(&buf, "web-crash");
    for cx in [x, find(&buf, "CrashLoopBackOff").0] {
        let cell = &buf[(cx, y)];
        assert_eq!((cell.fg, cell.bg), (hc.error, Color::Reset), "no tint");
        assert!(cell.modifier.contains(Modifier::BOLD | Modifier::UNDERLINED), "{:?}", cell.modifier);
    }
    assert_eq!(buf[(0, y)].symbol(), "▌", "the bar stays");
    // Rows off the cursor are not underlined.
    let (x, y) = find(&buf, "api-1");
    assert!(!buf[(x, y)].modifier.contains(Modifier::UNDERLINED));
}

#[test]
/// An Ok row under a tinted cursor gets an explicit colour that reads on
/// the tint. High contrast has no tint, so it keeps the terminal's own
/// colour (readable on light and dark terminals), bold and underlined.
fn an_ok_row_under_the_cursor_has_an_explicit_colour_on_a_tint() {
    for palette in [theme::Palette::dark(), theme::Palette::light(), theme::Palette::high_contrast()] {
        let mut app = app("shop", false);
        pods(&mut app, &[("shop", "api-1", 45), ("shop", "web-crash", 60)]);
        let buf = buffer_with(palette, &mut app);
        let (x, y) = find(&buf, "api-1");
        let cell = &buf[(x, y)];
        match palette.cursor_bg {
            Some(tint) => {
                assert_ne!(palette.cursor_fg, Color::Reset, "{palette:?}");
                assert_ne!(palette.cursor_fg, tint, "readable");
                assert_eq!((cell.fg, cell.bg), (palette.cursor_fg, tint), "{palette:?}");
            }
            None => {
                assert_eq!((cell.fg, cell.bg), (Color::Reset, Color::Reset), "the terminal's own colour");
                assert!(cell.modifier.contains(Modifier::BOLD | Modifier::UNDERLINED));
            }
        }
    }
}

#[test]
fn reconnecting_dims_the_cursor_bar_and_mark_too() {
    let mut app = app("shop", false);
    three_pods(&mut app);
    keys(&mut app, " k");
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let health = WatchHealth::Reconnecting { since: T0, error: "connection refused".into(), unreachable: true };
    app.update(AppEvent::WatchHealth { view: id, health });
    let buf = buffer_with(theme::Palette::dark(), &mut app);
    let (x, y) = find(&buf, "api-7f9c");
    assert_eq!(buf[(0, y)].symbol(), "▌");
    assert!(buf[(0, y)].modifier.contains(Modifier::DIM), "the bar");
    assert_eq!(buf[(x - 1, y)].symbol(), "●");
    assert!(buf[(x - 1, y)].modifier.contains(Modifier::DIM), "the mark");
    assert!(buf[(x, y)].modifier.contains(Modifier::DIM), "the row");
}

#[test]
fn a_recent_rows_name_is_in_the_changed_colour_until_it_expires() {
    let mut app = app("shop", false);
    three_pods(&mut app);
    let t0 = std::time::Instant::now();
    restarted(&mut app, "db-0", t0);
    let dark = theme::Palette::dark();
    let buf = buffer_with(dark, &mut app);
    let (x, y) = find(&buf, "db-0");
    assert_eq!(buf[(x, y)].fg, dark.changed);
    assert!(buf[(x, y)].modifier.contains(ratatui::style::Modifier::BOLD));
    // The rest of the row keeps its health colour (plain, for a running pod).
    let (rx, _) = find(&buf, "RESTARTS");
    assert_eq!(buf[(rx + 7, y)].symbol(), "7");
    assert_eq!(buf[(rx + 7, y)].fg, ratatui::style::Color::Reset);
    // A name that didn't change is plain.
    let (x, y) = find(&buf, "web-1");
    assert_eq!(buf[(x, y)].fg, ratatui::style::Color::Reset);
    // Three seconds on, the highlight is gone.
    app.update(AppEvent::Tick(t0 + crate::model::table::HIGHLIGHT_FOR));
    let buf = buffer_with(dark, &mut app);
    let (x, y) = find(&buf, "db-0");
    assert_eq!(buf[(x, y)].fg, ratatui::style::Color::Reset);
}

#[test]
fn a_relist_highlights_nothing() {
    let mut app = app("shop", false);
    three_pods(&mut app);
    // As after a reconnect: a whole new list, with a restart in it.
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "api-7f9c", 3 * 86400), ("shop", "db-0", 5 * 3600 + 120)]);
    let Some(View::Table(t)) = app.top() else { panic!() };
    let clock = app.clock.expect("rows set the clock");
    assert!((0..t.model.total()).all(|i| !t.model.recent(&t.model.row(i).unwrap().key, clock)));
}

#[test]
fn a_marked_row_under_the_cursor_shows_both_marks() {
    let mut app = app("shop", false);
    three_pods(&mut app);
    keys(&mut app, " k");
    let buf = buffer_with(theme::Palette::dark(), &mut app);
    let (x, y) = find(&buf, "api-7f9c");
    assert_eq!(buf[(0, y)].symbol(), "▌", "the bar on the cursor row");
    assert_eq!(buf[(x - 1, y)].symbol(), "●", "the mark in its gutter");
}

#[test]
fn selected_failing_row_and_a_recent_row() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-crash", 180), ("shop", "api-7f9c", 3 * 86400), ("shop", "db-0", 5 * 3600 + 120)]);
    keys(&mut app, "jj");
    restarted(&mut app, "db-0", std::time::Instant::now());
    insta::assert_snapshot!(render(&mut app));
}

fn press_mod(app: &mut App, code: KeyCode, mods: KeyModifiers) {
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(code, mods))));
}

fn wide_pods() -> App {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "api-7f9c", 3 * 86400), ("shop", "db-0", 5 * 3600 + 120)]);
    app
}

fn hint_text(app: &App) -> String {
    key_grid(app).line().iter().map(|h| format!("<{}> {}", h.key, h.what)).collect::<Vec<_>>().join("  ")
}

fn title_line(screen: &str) -> &str {
    screen.lines().nth(1).unwrap()
}

#[test]
fn a_wide_table_starts_at_name_and_marks_the_hidden_columns() {
    let mut app = wide_pods();
    let out = render_at(&mut app, 40, 10);
    assert!(title_line(&out).contains("[3] ›"), "{out}");
    assert!(!title_line(&out).contains('‹'), "{out}");
    assert!(out.contains("NAME") && !out.contains("AGE"), "{out}");
    assert!(hint_text(&app).contains("<→> more columns"), "{out}");
    insta::assert_snapshot!(out);
}

#[test]
fn arrow_right_scrolls_to_age_with_name_pinned() {
    let mut app = wide_pods();
    render_at(&mut app, 40, 10);
    for _ in 0..20 {
        press_mod(&mut app, KeyCode::Right, KeyModifiers::NONE);
        render_at(&mut app, 40, 10);
    }
    let out = render_at(&mut app, 40, 10);
    assert!(out.contains("AGE") && out.contains("NAME"), "{out}");
    assert!(title_line(&out).contains("‹") && !title_line(&out).contains('›'), "{out}");
    assert!(out.contains("web-1") && !out.contains("READY"), "{out}");
    assert!(hint_text(&app).contains("<←> more columns"), "{out}");
    insta::assert_snapshot!(out);
    // And back.
    press_mod(&mut app, KeyCode::Left, KeyModifiers::NONE);
    let out = render_at(&mut app, 40, 10);
    assert!(title_line(&out).contains("‹›"), "{out}");
    assert!(hint_text(&app).contains("<←→> columns"), "{out}");
}

#[test]
fn shift_arrows_jump_to_the_end_and_the_start() {
    let mut app = wide_pods();
    render_at(&mut app, 40, 10);
    press_mod(&mut app, KeyCode::Right, KeyModifiers::SHIFT);
    let out = render_at(&mut app, 40, 10);
    assert!(out.contains("AGE") && title_line(&out).contains('‹'), "{out}");
    press_mod(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    let out = render_at(&mut app, 40, 10);
    assert!(!out.contains("AGE") && !title_line(&out).contains('‹'), "{out}");
}

#[test]
fn the_offset_is_ignored_and_clamped_when_the_terminal_grows() {
    let mut app = wide_pods();
    render_at(&mut app, 40, 10);
    press_mod(&mut app, KeyCode::Right, KeyModifiers::SHIFT);
    render_at(&mut app, 40, 10);
    let out = render_at(&mut app, 120, 10);
    assert!(out.contains("READY") && out.contains("AGE"), "{out}");
    assert!(!title_line(&out).contains('‹') && !title_line(&out).contains('›'), "{out}");
    assert!(!hint_text(&app).contains("columns"), "{out}");
    let Some(View::Table(t)) = app.top() else { panic!() };
    assert_eq!(t.col_offset, 0);
}

#[test]
fn a_view_change_starts_at_the_first_column() {
    let mut app = wide_pods();
    render_at(&mut app, 40, 10);
    press_mod(&mut app, KeyCode::Right, KeyModifiers::SHIFT);
    render_at(&mut app, 40, 10);
    keys(&mut app, ":po all\n");
    let out = render_at(&mut app, 40, 10);
    let Some(View::Table(t)) = app.top() else { panic!() };
    assert_eq!(t.col_offset, 0);
    assert!(!title_line(&out).contains('‹'), "{out}");
}

#[test]
fn all_namespaces_keeps_namespace_and_name_pinned() {
    let mut app = app("shop", false);
    keys(&mut app, ":po all\n");
    pods(&mut app, &[("shop", "web-1", 45), ("kube-system", "coredns-abc", 86400)]);
    render_at(&mut app, 56, 10);
    press_mod(&mut app, KeyCode::Right, KeyModifiers::SHIFT);
    let out = render_at(&mut app, 56, 10);
    assert!(out.contains("NAMESPACE") && out.contains("NAME") && out.contains("kube-system"), "{out}");
    assert!(out.contains("AGE") && title_line(&out).contains('‹'), "{out}");
    insta::assert_snapshot!(out);
}

#[test]
fn hidden_columns_still_filter_and_sort() {
    let mut app = wide_pods();
    // Put one pod on another node.
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let row = |name: &str, node: &str, age: i64| {
        let cells: Vec<String> =
            vec!["1/1".into(), "Running".into(), "0".into(), "10.0.0.1".into(), node.into(), String::new()];
        Arc::new(Row {
            key: format!("shop/{name}"),
            namespace: "shop".into(),
            name: name.into(),
            cells: cells.into(),
            created: Some(T0 + 25 * 3600 - age),
            ..Row::default()
        })
    };
    let rows = vec![row("web-1", "node-a", 45), row("api-7f9c", "node-b", 3 * 86400), row("db-0", "node-a", 7200)];
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
    render_at(&mut app, 40, 10);
    // NODE is off-screen at 40 columns; the filter still matches it.
    keys(&mut app, "/node-b\n");
    let out = render_at(&mut app, 40, 10);
    assert!(title_line(&out).contains("[1/3]") && out.contains("api-7f9c") && !out.contains("web-1"), "{out}");
    press_mod(&mut app, KeyCode::Esc, KeyModifiers::NONE);
    // AGE is off-screen too: sorting by it works, and the title says so.
    keys(&mut app, "A");
    let out = render_at(&mut app, 40, 10);
    let names: Vec<&str> = out
        .lines()
        .skip(3)
        .take(3)
        .map(|l| l.trim_start_matches(['"', '│', '▌']).split_whitespace().next().unwrap())
        .collect();
    assert_eq!(names, ["web-1", "db-0", "api-7f9c"], "{out}");
    assert!(title_line(&out).contains("↑age"), "{out}");
    keys(&mut app, "A");
    let out = render_at(&mut app, 40, 10);
    assert!(title_line(&out).contains("↓age"), "{out}");
    let names: Vec<&str> = out
        .lines()
        .skip(3)
        .take(3)
        .map(|l| l.trim_start_matches(['"', '│', '▌']).split_whitespace().next().unwrap())
        .collect();
    assert_eq!(names, ["api-7f9c", "db-0", "web-1"], "{out}");
    // Scrolled so AGE shows, the title drops the sort.
    press_mod(&mut app, KeyCode::Right, KeyModifiers::SHIFT);
    let out = render_at(&mut app, 40, 10);
    assert!(!title_line(&out).contains("age"), "{out}");
}

#[test]
fn a_column_wider_than_the_space_left_is_cut_and_reachable() {
    let mut app = app("shop", false);
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let status = "s".repeat(90);
    let cells: Vec<String> = vec!["1/1".into(), status, "0".into(), "10.0.0.1".into(), "node-a".into(), String::new()];
    let rows = vec![Arc::new(Row {
        key: "shop/web-1".into(),
        namespace: "shop".into(),
        name: "web-1".into(),
        cells: cells.into(),
        created: Some(T0 + 25 * 3600 - 45),
        ..Row::default()
    })];
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
    render_at(&mut app, 30, 10);
    let mut seen = false;
    for _ in 0..10 {
        press_mod(&mut app, KeyCode::Right, KeyModifiers::NONE);
        let out = render_at(&mut app, 30, 10);
        seen |= out.contains("STATUS") && out.contains("ssss…");
    }
    assert!(seen, "STATUS never showed, cut with …");
}

/// Pods as an EKS cluster names them, on its long node names.
fn eks_pods() -> App {
    eks_pods_with("Running")
}

/// The same, the first pod in `status`.
fn eks_pods_with(status: &str) -> App {
    let mut app = app("shop", false);
    let id = top_id(&app);
    let rows = ["web-7f9c8d6b5-x2k4q", "api-5d8f7b9c4-p8m2n", "worker-6c9d8f7b5-k3j7h"]
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let cells: Vec<String> = vec![
                "1/1".into(),
                if i == 0 { status.into() } else { "Running".into() },
                "0".into(),
                format!("10.0.1.{}", 20 + i),
                format!("ip-10-0-1-{}.eu-west-1.compute.internal", 20 + i),
                String::new(),
            ];
            Arc::new(Row {
                key: format!("shop/{name}"),
                namespace: "shop".into(),
                name: (*name).into(),
                cells: cells.into(),
                created: Some(T0 + 25 * 3600 - 3600),
                ..Row::default()
            })
        })
        .collect();
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
    app
}

#[test]
fn optional_columns_hidden_to_fit_count_as_hidden_and_arrow_right_reaches_node() {
    let mut app = eks_pods();
    let out = render_at(&mut app, 80, 24);
    assert!(!out.contains("NODE"), "NODE gives way at 80 columns: {out}");
    assert!(title_line(&out).contains(" ›") && !title_line(&out).contains('‹'), "{out}");
    assert!(hint_text(&app).contains("<→> more columns"), "{out}");
    // `/` and enter outrank it: at 80 columns the grid has no room, and
    // the title's › says so…
    let bar = grid(&out);
    assert!(bar.contains("</> filter") && bar.contains("<enter> open") && !bar.contains("<→>"), "{out}");
    insta::assert_snapshot!(out);
    // …while at 120 the grid has it, after `/` and `^z`.
    let wide = render_at(&mut app, 120, 24);
    assert!(title_line(&wide).contains('›'), "{wide}");
    let bar = grid(&wide);
    assert!(bar.contains("</> filter   <→> more columns"), "{wide}");
    render_at(&mut app, 80, 24);
    let mut seen = false;
    for _ in 0..6 {
        press_mod(&mut app, KeyCode::Right, KeyModifiers::NONE);
        let out = render_at(&mut app, 80, 24);
        assert!(out.contains("NAME") && out.contains("web-7f9c8d6b5-x2k4q"), "NAME stays pinned: {out}");
        if out.contains("NODE") && out.contains("ip-10-0-1-20.eu-west-1") {
            assert!(title_line(&out).contains('‹'), "{out}");
            seen = true;
            break;
        }
    }
    assert!(seen, "→ never reached NODE");
    // ← all the way back is where it started.
    press_mod(&mut app, KeyCode::Left, KeyModifiers::SHIFT);
    assert_eq!(render_at(&mut app, 80, 24), out);
}

#[test]
fn a_table_that_fits_has_no_arrows_and_arrow_right_does_nothing() {
    let mut app = eks_pods();
    let out = render_at(&mut app, 200, 24);
    assert!(out.contains("NODE") && !title_line(&out).contains('›'), "{out}");
    press_mod(&mut app, KeyCode::Right, KeyModifiers::NONE);
    assert_eq!(render_at(&mut app, 200, 24), out);
    let Some(View::Table(t)) = app.top() else { panic!() };
    assert_eq!((t.col_offset, t.hidden_cols), (0, (false, false)));
}

#[test]
fn scrolling_cuts_the_next_column_into_the_space_left_at_50_columns() {
    let mut app = eks_pods_with("CreateContainerConfigError");
    let out = render_at(&mut app, 50, 10);
    let header = out.lines().nth(2).unwrap();
    let (ready, status) = (header.find("READY").expect(&out), header.find("STAT").expect(&out));
    assert!(ready < status, "{out}");
    assert!(out.contains("CreateContai…"), "STATUS cut with …: {out}");
    assert!(!out.contains("CreateContainerConfigError"), "{out}");
    assert!(title_line(&out).contains('›'), "{out}");
    insta::assert_snapshot!(out);
}

#[test]
fn pinned_columns_filling_the_width_promise_no_scrolling() {
    let mut app = app("shop", false);
    keys(&mut app, ":po all\n");
    pods(&mut app, &[("kube-system-with-a-long-namespace", "coredns-7db6d8ff4d-abcde", 86400)]);
    let out = render_at(&mut app, 40, 10);
    assert!(out.contains("NAMESPACE") && !out.contains("READY"), "{out}");
    // Nothing can scroll into view: only a wider terminal helps.
    assert!(!title_line(&out).contains('›'), "{out}");
    assert!(!hint_text(&app).contains("columns"), "{out}");
}

#[test]
fn a_refused_table_offers_no_row_keys() {
    let mut app = app("shop", false);
    three_pods(&mut app);
    app.update(AppEvent::WatchHealth { view: top_id(&app), health: WatchHealth::Forbidden { message: "no".into() } });
    let out = render_at(&mut app, 200, 24);
    let hints = hint_text(&app);
    for key in
        ["<enter>", "<y>", "<d>", "<l>", "<e>", "<^d>", "<^k>", "<s>", "<c>", "<J>", "<space>", "<F>", "<X>", "<E>"]
    {
        assert!(!hints.contains(key), "{key}: {hints}");
    }
    assert!(hints.contains("<:> command") && hints.contains("<?> help") && hints.contains("<q> quit"), "{hints}");
    assert!(!out.lines().last().unwrap().contains("<enter>"), "{out}");
}

#[test]
fn a_long_breadcrumb_is_cut_from_the_left_so_the_current_view_shows() {
    let mut deep = app("shop", false);
    let name = format!("web-{}-x2k4q", "7f9c8d6b5".repeat(7));
    pods(&mut deep, &[("shop", &name, 45)]);
    keys(&mut deep, "y");
    let out = render_at(&mut deep, 80, 24);
    let crumbs = out.lines().nth(21).unwrap();
    assert!(crumbs.starts_with("\" …"), "{crumbs}");
    assert!(crumbs.contains(&format!("{}-x2k4q", "7f9c8d6b5")), "the current view's end: {crumbs}");
    // Short enough, it starts at the first view.
    let mut app = app("shop", false);
    three_pods(&mut app);
    keys(&mut app, "y");
    let out = render_at(&mut app, 80, 24);
    assert!(out.lines().nth(21).unwrap().starts_with("\" pods(shop) › "), "{out}");
}

#[test]
fn cutting_from_the_start_counts_screen_cells() {
    use unicode_width::UnicodeWidthStr;
    assert_eq!(cut_start("arn:aws:eks:eu-west-1:123456789012:cluster/prod-eu", 16), "…cluster/prod-eu");
    assert_eq!(cut_start("short", 16), "short");
    // Two cells per character: the cut never overruns.
    for cells in 2..12 {
        let cut = cut_start("集群生产环境-eu", cells);
        assert!(cut.width() <= cells, "{cells}: {cut}");
        assert!(cut.starts_with('…') && cut.width() + 1 >= cells, "{cells}: {cut}");
    }
}

#[test]
fn a_breadcrumb_with_wide_characters_is_cut_by_cells() {
    use unicode_width::UnicodeWidthStr;
    let line = Line::from(vec![
        Span::raw(" "),
        Span::raw("pods(生产)"),
        Span::raw(" › "),
        Span::raw("yaml 生产/网站-一二三四五六七八九十"),
    ]);
    let cut = cut_left(line, 30);
    let text: String = cut.spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(text.width() <= 30 && text.width() >= 29, "{text}");
    assert!(text.starts_with(" …") && text.ends_with("九十"), "{text}");
}

fn nodes(app: &mut App) {
    keys(app, ":nodes\n");
    let rows = [("cp", "control-plane", "172.18.0.2"), ("w1", "<none>", "172.18.0.3"), ("w2", "<none>", "172.18.0.4")]
        .iter()
        .map(|(name, roles, ip)| {
            let cells: Vec<String> =
                vec!["Ready".into(), roles.to_string(), "…".into(), "v1.35.0".into(), ip.to_string(), String::new()];
            Arc::new(Row {
                key: format!("uid-{name}"),
                name: name.to_string(),
                cells: cells.into(),
                created: Some(T0),
                ..Row::default()
            })
        })
        .collect();
    app.update(AppEvent::Rows { view: top_id(app), rows, relist: true, at: std::time::Instant::now() });
}

#[test]
fn nodes_count_their_pods() {
    let mut app = app("shop", false);
    nodes(&mut app);
    assert!(render(&mut app).contains('…'), "loading counts");
    let counts = crate::feed::PodCounts::Counted([("cp".to_owned(), 9), ("w1".to_owned(), 112)].into());
    app.update(AppEvent::PodCounts { view: top_id(&app), counts });
    let out = render(&mut app);
    assert!(out.contains("PODS"), "{out}");
    assert!(out.contains("<enter> pods"), "the hint says what enter does: {out}");
    insta::assert_snapshot!(out);
}

#[test]
fn a_nodes_pods_name_the_node() {
    let mut app = app("shop", false);
    nodes(&mut app);
    keys(&mut app, "j\n");
    pods(&mut app, &[]);
    let out = render(&mut app);
    assert!(out.contains("no pods for node/w1") && out.contains("nodes › pods(all) node/w1"), "{out}");
    pods(&mut app, &[("shop", "web-1", 60), ("kube-system", "proxy-w1", 3600)]);
    let out = render(&mut app);
    assert!(out.contains("pods(all) node/w1"), "{out}");
    insta::assert_snapshot!(out);
}

#[test]
fn help_on_nodes_says_enter_opens_its_pods() {
    let mut app = app("shop", false);
    nodes(&mut app);
    keys(&mut app, "?");
    let out = render_at(&mut app, 120, 40);
    assert!(out.contains("pods on the node"), "{out}");
}

// ---- the two-zone header ------------------------------------------------

/// An EKS production context with an alias, read-only, with a user and a
/// cluster of its own and two port-forwards.
fn eks_prod() -> App {
    let mut app = app("payments", true);
    app.info.context = "arn:aws:eks:eu-west-1:123456789012:cluster/prod-payments-eu".into();
    app.info.cluster = "arn:aws:eks:eu-west-1:123456789012:cluster/payments-main".into();
    app.info.user = "ops-readonly".into();
    app.settings.alias = Some("payments-eu".into());
    app.server_version = ServerVersion::Known("v1.31.4-eks-1234".into());
    app.update(AppEvent::Forwards(vec![
        forward(1, "pod payments/api-1", 8080, 80, 0),
        forward(2, "pod payments/db-0", 5432, 5432, 0),
    ]));
    app
}

/// A long staging name on GKE, read-only, with a port-forward.
fn gke_staging() -> App {
    let mut app = app("shop", true);
    app.info.context = "gke_acme_europe-west1_checkout-staging-europe-west".into();
    app.info.cluster = app.info.context.clone();
    app.info.user = app.info.context.clone();
    app.server_version = ServerVersion::Known("v1.33.2-gke.100".into());
    app.update(AppEvent::Forwards(vec![forward(1, "pod shop/web-1", 8080, 80, 0)]));
    app
}

/// Width in cells of a header line as `render_at` quotes it.
fn cells(line: &str) -> usize {
    use unicode_width::UnicodeWidthStr;
    line.trim_matches('"').width()
}

#[test]
fn header_for_kind_at_120_columns() {
    let mut app = app("shop", false);
    app.server_version = ServerVersion::Known("v1.35.0".into());
    let first = header_at(&mut app, 120);
    // The context pill, one cell, the namespace pill; the state on the right.
    assert!(first.starts_with("\" dev   shop "), "{first}");
    assert!(first.ends_with(" ● live  k8s 1.35\""), "{first}");
    // kind-dev's user and cluster are the context: nothing repeats.
    assert!(!first.contains("user") && !first.contains("cluster") && !first.contains("k9s-rs"), "{first}");
    insta::assert_snapshot!(first);
}

#[test]
fn header_for_an_eks_prod_context_at_120_and_80_columns() {
    let mut app = eks_prod();
    let wide = header_at(&mut app, 120);
    assert!(wide.starts_with("\" payments-eu   payments "), "{wide}");
    assert!(wide.ends_with(" ● live  READONLY  ⇄ 2  user ops-readonly  cluster payments-main  k8s 1.31\""), "{wide}");
    insta::assert_snapshot!("eks_prod_120", wide);
    let narrow = header_at(&mut app, 80);
    assert!(narrow.starts_with("\" payments-eu   payments "), "{narrow}");
    assert!(narrow.ends_with(" ● live  READONLY  ⇄ 2  user ops-readonly\""), "{narrow}");
    insta::assert_snapshot!("eks_prod_80", narrow);
}

#[test]
fn header_shows_the_top_views_reconnect_with_the_titles_age_and_its_recovery() {
    let mut app = app("shop", false);
    app.server_version = ServerVersion::Known("v1.35.0".into());
    three_pods(&mut app);
    let id = top_id(&app);
    let health =
        WatchHealth::Reconnecting { since: app.now - 12, error: "connection refused".into(), unreachable: false };
    app.update(AppEvent::WatchHealth { view: id, health });
    let screen = render_at(&mut app, 80, 10);
    let first = screen.lines().next().unwrap();
    assert!(first.ends_with(" ⟳ reconnecting 12s  k8s 1.35\""), "{first}");
    // The same age as the table's title, from the same clock.
    assert!(screen.lines().nth(1).unwrap().contains("⟳ reconnecting 12s"), "{screen}");
    insta::assert_snapshot!(first);
    // Back to live on the next frame, with no word left over.
    app.update(AppEvent::WatchHealth { view: id, health: WatchHealth::Live });
    let first = header_at(&mut app, 80);
    assert!(first.ends_with(" ● live  k8s 1.35\"") && !first.contains("reconnecting"), "{first}");
}

#[test]
fn header_says_unreachable_in_the_error_colour() {
    let mut app = app("shop", false);
    app.server_version = ServerVersion::Known("v1.35.0".into());
    let health = WatchHealth::Reconnecting { since: app.now - 3, error: "refused".into(), unreachable: true };
    app.update(AppEvent::WatchHealth { view: top_id(&app), health });
    let first = header_at(&mut app, 80);
    assert!(first.contains(" ✗ unreachable") && !first.contains("live"), "{first}");
    let buf = buffer_with(theme::Palette::dark(), &mut app);
    let (x, y) = find(&buf, "unreachable");
    assert_eq!(buf[(x, y)].fg, theme::Palette::dark().error);
}

#[test]
fn at_40_columns_the_pills_readonly_and_the_connection_symbol_stay() {
    for (name, mut app, ns) in
        [("kind", aliased(true), " shop "), ("eks", eks_prod(), " payments "), ("gke", gke_staging(), " shop ")]
    {
        let first = header_at(&mut app, 40);
        assert!(cells(&first) <= 40, "{name}: {first}");
        assert!(first.contains(ns) && first.contains("READONLY") && first.contains('●'), "{name}: {first}");
    }
    insta::assert_snapshot!(header_at(&mut gke_staging(), 40));
}

#[test]
fn the_header_gives_way_in_order_and_never_overlaps() {
    // The widest width at which each item is still whole.
    let last_whole = |app: &mut App, shown: &dyn Fn(&str) -> bool| {
        (40..=160u16).rev().take_while(|w| shown(&header_at(app, *w))).last().unwrap_or(161)
    };
    let mut app = eks_prod();
    let k8s = last_whole(&mut app, &|l| l.contains("k8s 1.31"));
    let cluster = last_whole(&mut app, &|l| l.contains("cluster payments-main"));
    let user = last_whole(&mut app, &|l| l.contains("user ops-readonly"));
    let pf = last_whole(&mut app, &|l| l.contains("⇄ 2"));
    let live = last_whole(&mut app, &|l| l.contains("● live"));
    assert!(k8s > cluster && cluster > user && user > live && live > pf, "{k8s} {cluster} {user} {live} {pf}");
    // A failing forward loses its words after the user, then `⇄ 2` stays
    // longer than the whole alias.
    let mut app = eks_prod();
    let forwards = app.forwards.clone();
    app.update(AppEvent::Forwards(vec![forwards[0].clone(), failing(forwards[1].clone())]));
    let user = last_whole(&mut app, &|l| l.contains("user ops-readonly"));
    let words = last_whole(&mut app, &|l| l.contains("⇄ 2 · 1 error"));
    let count = last_whole(&mut app, &|l| l.contains("⇄ 2"));
    let alias = last_whole(&mut app, &|l| l.contains("payments-eu "));
    assert!(user > words && words > alias && alias > count, "{user} {words} {alias} {count}");
    let mut app = gke_staging();
    let pf = last_whole(&mut app, &|l| l.contains("⇄ 1"));
    let alias = last_whole(&mut app, &|l| l.contains("checkout-staging-europe-west"));
    assert!(alias > pf, "{pf} {alias}");
    // The alias is cut from the left, but to no less than 12 cells, before `⇄ 1` goes.
    let cut = header_at(&mut app, alias - 1);
    assert!(cut.starts_with("\" …") && cut.contains("⇄ 1"), "{cut}");
    let at_pf = header_at(&mut app, pf);
    let shown = at_pf.trim_start_matches("\" ").split("   ").next().unwrap();
    assert!(shown.starts_with('…') && shown.chars().count() >= 12, "{at_pf}");
}

/// `eks_prod` in a 30-character namespace, its watch reconnecting for 3m20s.
fn long_ns_reconnecting() -> App {
    let mut app = eks_prod();
    app.namespace = Some("payments-processing-eu-west-01".into());
    three_pods(&mut app);
    let health = WatchHealth::Reconnecting { since: app.now - 200, error: "refused".into(), unreachable: false };
    app.update(AppEvent::WatchHealth { view: top_id(&app), health });
    app
}

/// `eks_prod` with a 42-character alias.
fn long_alias() -> App {
    let mut app = eks_prod();
    app.settings.alias = Some("payments-eu-west-1-primary-cluster-blue-01".into());
    app
}

#[test]
fn readonly_and_the_connection_symbol_are_never_cut() {
    // (name, app, connection symbol)
    type Case = (&'static str, fn() -> App, char);
    let cases: [Case; 5] = [
        ("eks", eks_prod, '●'),
        ("gke", gke_staging, '●'),
        ("alias", || aliased(true), '●'),
        ("long ns", long_ns_reconnecting, '⟳'),
        ("long alias", long_alias, '●'),
    ];
    for (name, make, symbol) in cases {
        let mut app = make();
        for w in 40..=160u16 {
            let first = header_at(&mut app, w);
            assert!(cells(&first) <= w as usize, "{name} {w}: {first}");
            // The right zone is whole: the connection, then READONLY.
            let right = first.rfind(symbol).map(|at| &first[at..]).unwrap_or_else(|| panic!("{name} {w}: {first}"));
            assert!(right.contains("  READONLY"), "{name} {w}: {first}");
        }
    }
}

#[test]
fn at_40_columns_pf_then_the_age_go_before_the_namespace_then_the_alias_is_cut() {
    let mut app = long_ns_reconnecting();
    let last_whole = |app: &mut App, shown: &dyn Fn(&str) -> bool| {
        (40..=160u16).rev().take_while(|w| shown(&header_at(app, *w))).last().unwrap_or(161)
    };
    let pf = last_whole(&mut app, &|l| l.contains('⇄'));
    let age = last_whole(&mut app, &|l| l.contains("3m20s"));
    let ns = last_whole(&mut app, &|l| l.contains(" payments-processing-eu-west-01 "));
    // A short alias gives up a cell or two early, before `⇄ 2` goes…
    let alias = last_whole(&mut app, &|l| l.contains("payments-eu"));
    // …but is only cut below that once the namespace is down to 8 cells.
    let alias_9 = last_whole(&mut app, &|l| l.contains("ments-eu"));
    assert!(alias > pf && pf > age && age > ns && ns > alias_9, "{alias} {pf} {age} {ns} {alias_9}");
    // At 40: the alias has given up its early cells, then the namespace is
    // cut (to no less than 8 cells) before the alias is cut any further.
    let narrow = header_at(&mut app, 40);
    assert!(narrow.starts_with("\" …"), "{narrow}");
    assert!(narrow.ends_with("  ⟳  READONLY\""), "{narrow}");
    insta::assert_snapshot!(narrow);
}

#[test]
fn a_failed_version_call_is_not_unreachable_once_the_watch_has_rows() {
    let mut app = app("shop", false);
    app.update(AppEvent::ServerVersion(Err(crate::app::VersionError {
        message: "connection refused".into(),
        unreachable: true,
    })));
    assert!(header_at(&mut app, 100).contains("✗ unreachable"), "nothing has answered yet");
    three_pods(&mut app);
    let first = header_at(&mut app, 100);
    assert!(first.ends_with(" ● live\"") && !first.contains("k8s"), "{first}");
    // The retry answers later: the version shows.
    app.update(AppEvent::ServerVersion(Ok("v1.35.0".into())));
    assert!(header_at(&mut app, 100).ends_with(" ● live  k8s 1.35\""));
}

#[test]
fn the_ctx_picker_after_a_failed_version_says_unreachable_not_live() {
    let mut picker = app("shop", false);
    picker.contexts = FakeCluster::new().contexts_list();
    picker.update(AppEvent::ServerVersion(Err(crate::app::VersionError {
        message: "connection refused".into(),
        unreachable: true,
    })));
    keys(&mut picker, ":ctx\n");
    assert!(matches!(picker.top(), Some(View::Table(t)) if t.mode == TableMode::Contexts));
    let first = header_at(&mut picker, 100);
    assert!(first.ends_with(" ✗ unreachable\"") && !first.contains("live"), "{first}");
    // Over a watched table with rows, the picker shows that table's state.
    let mut over_rows = app("shop", false);
    over_rows.contexts = FakeCluster::new().contexts_list();
    over_rows.update(AppEvent::ServerVersion(Err(crate::app::VersionError {
        message: "connection refused".into(),
        unreachable: true,
    })));
    three_pods(&mut over_rows);
    keys(&mut over_rows, ":ctx\n");
    assert!(header_at(&mut over_rows, 100).ends_with(" ● live\""));
}

#[test]
fn connecting_turns_live_once_the_top_table_has_rows() {
    let mut app = app("shop", false);
    assert!(header_at(&mut app, 100).ends_with(" ○ connecting\""));
    three_pods(&mut app);
    assert!(header_at(&mut app, 100).ends_with(" ● live\""));
}

#[test]
fn a_neutral_context_pill_reads_apart_from_the_namespace_pill() {
    use theme::Palette;
    for palette in [Palette::dark(), Palette::light(), Palette::high_contrast()] {
        let mut app = app("shop", false);
        app.info.context = "team-a".into();
        let buf = buffer_with(palette, &mut app);
        let ((cx, cy), (nx, ny)) = (find(&buf, "team-a"), find(&buf, "shop "));
        let (ctx, ns) = (&buf[(cx, cy)], &buf[(nx, ny)]);
        assert_eq!(ctx.bg, palette.pill);
        assert_ne!((ctx.bg, ctx.fg), (ns.bg, ns.fg), "{palette:?}");
        // The cell between them is bare.
        assert_eq!(buf[(nx - 2, ny)].bg, Color::Reset);
    }
}

#[test]
fn every_context_gets_the_same_pill_and_no_tag() {
    use theme::Palette;
    for palette in [Palette::dark(), Palette::light(), Palette::high_contrast()] {
        // (app, its alias as the pill shows it)
        let mut kind = app("shop", false);
        kind.info.context = "product-catalog-dev".into();
        for (mut app, alias) in [
            (eks_prod(), "payments-eu"),
            (gke_staging(), "checkout-staging-europe-west"),
            (kind, "product-catalog-dev"),
        ] {
            let first = header_at(&mut app, 160);
            assert!(first.starts_with(&format!("\" {alias} ")), "{palette:?}: {first}");
            assert!(!first.contains("PROD") && !first.contains("STAGING") && !first.contains("STG"), "{first}");
            let buf = buffer_with(palette, &mut app);
            assert_eq!(find(&buf, alias), (1, 0), "{palette:?}");
            for cx in 0..=alias.len() as u16 + 1 {
                let c = &buf[(cx, 0)];
                assert_eq!((c.bg, c.fg), (palette.pill, palette.on_pill), "{palette:?} {alias} at {cx}");
                assert!(c.modifier.contains(Modifier::BOLD));
            }
        }
    }
}

#[test]
fn a_newer_release_shows_beside_the_version() {
    let mut app = running_and_crashing();
    app.newer_release = Some("v10.11.0".into());
    let dark = theme::Palette::dark();
    let buf = buffer_at(&mut app, dark, 120, 24);
    let bottom_row = buf_line(&buf, 23);
    assert!(bottom_row.ends_with("v10.10.10 → v10.11.0"), "{bottom_row}");
    let (x, y) = find(&buf, "v10.11.0");
    assert_eq!(buf[(x, y)].fg, dark.accent, "the new version in the accent");
    let (x, y) = find(&buf, "v10.10.10 ");
    assert_eq!(buf[(x, y)].fg, dark.dim, "the rest dim");
    insta::assert_snapshot!(render_at(&mut app, 120, 24));
}

#[test]
fn a_newer_release_gives_way_like_the_version() {
    let mut app = running_and_crashing();
    let plain: Vec<(u16, bool)> =
        (60..=160u16).map(|w| (w, grid(&render_at(&mut app, w, 24)).contains("v10.10.10"))).collect();
    app.newer_release = Some("v10.11.0".into());
    for w in 60..=160u16 {
        let g = grid(&render_at(&mut app, w, 24));
        // It shows whole or not at all, and only where the version alone would.
        assert_eq!(g.contains("v10.10.10"), g.contains("v10.10.10 → v10.11.0"), "{w}: {g}");
        if g.contains("v10.10.10") {
            assert!(plain.iter().any(|&(pw, shown)| pw == w && shown), "{w}: {g}");
        }
    }
    assert!(grid(&render_at(&mut app, 160, 24)).contains("v10.10.10 → v10.11.0"));
    keys(&mut app, "/web\n");
    for w in [80u16, 90, 100] {
        let g = grid(&render_at(&mut app, w, 24));
        assert!(g.contains("</> filter") && g.contains("<esc> clear filter"), "{w}: {g}");
        assert_eq!(g.contains("<^z> faults"), w >= 91, "{w}: as with the version alone\n{g}");
    }
    let version = version_line(&app);
    for w in [80usize, 100, 120] {
        render_at(&mut app, w as u16, 24);
        let g = key_grid(&app);
        let placed = place(&g, w, &version);
        let used = g.width(&placed.shown) + if placed.version { version.width() + 2 } else { 0 };
        let narrowest = placed.refused.iter().min().copied().unwrap_or(usize::MAX);
        assert!(w - used < narrowest, "{w}: the grid fills the width first");
    }
}

#[test]
fn an_overlay_keeps_the_newer_release() {
    let mut app = running_and_crashing();
    app.newer_release = Some("v10.11.0".into());
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))));
    let screen = render_at(&mut app, 120, 24);
    assert_eq!(bottom(&screen, 1).trim(), "v10.10.10 → v10.11.0", "{screen}");
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "?");
    let screen = render_at(&mut app, 120, 40);
    assert!(screen.contains("keys · k9s-rs 10.10.10 → v10.11.0 ("), "{screen}");
}

#[test]
fn the_help_title_carries_the_version() {
    let mut app = app("shop", false);
    keys(&mut app, "?");
    assert!(render_at(&mut app, 120, 40).contains("keys · k9s-rs 10.10.10 ("));
}

#[test]
fn a_user_or_cluster_differing_by_case_or_a_kind_prefix_is_not_repeated() {
    let mut app = app("shop", false);
    app.info.user = "KIND-dev".into();
    app.info.cluster = "Dev".into();
    let first = header_at(&mut app, 160);
    assert!(!first.contains("user") && !first.contains("cluster"), "{first}");
}

/// A 74-character EKS ARN: its alias (the cluster name) is 28.
const PICKER_ARN: &str = "arn:aws:eks:eu-central-1:123456789012:cluster/payments-prod-eu-central-001";
const PICKER_ALIAS: &str = "payments-prod-eu-central-001";

/// Started on the picker with a config, then switched to `current`, then
/// back on `:ctx`: the config reaches the aliases the way it does at runtime.
fn picker_app_on(current: &str) -> App {
    let config = crate::config::parse("[[context]]\nmatch = \"sandbox\"\nalias = \"play\"\n").unwrap().0;
    let mut prod = ctx_info(PICKER_ARN);
    prod.namespace = "billing".into();
    let contexts = vec![
        prod,
        ctx_info("kind-local-k8s-cluster"),
        ctx_info("product-catalog-dev"),
        ctx_info("staging-eu-1"),
        ctx_info("sandbox"),
    ];
    let info = contexts.iter().find(|c| c.context == current).unwrap().clone();
    let settings = Box::new(config.settings_for(current, false));
    let mut app = App::picker(contexts.clone(), false, None, config);
    app.start();
    let remembered = crate::state::Remembered { namespace: Some("shop".into()), ..Default::default() };
    app.update(AppEvent::ContextSwitched { info, contexts, settings, remembered });
    app.now = T0 + 25 * 3600;
    app.flash = None;
    app.server_version = ServerVersion::Known("v1.35.0".into());
    keys(&mut app, ":ctx\n");
    app
}

fn picker_app() -> App {
    picker_app_on("kind-local-k8s-cluster")
}

/// Row `y` of the screen, as text.
fn buf_line(buf: &ratatui::buffer::Buffer, y: u16) -> String {
    (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect()
}

/// The line of the table (below the header) holding `needle`.
fn line_of<'a>(screen: &'a str, needle: &str) -> &'a str {
    screen
        .lines()
        .skip_while(|l| !l.contains('╭'))
        .find(|l| l.contains(needle))
        .unwrap_or_else(|| panic!("{needle}\n{screen}"))
}

#[test]
fn the_current_context_is_marked_and_bold_at_every_width() {
    let dark = theme::Palette::dark();
    for current in ["kind-local-k8s-cluster", PICKER_ARN] {
        for w in [60, 80, 120] {
            let mut app = picker_app_on(current);
            // The cursor starts on the current context.
            let Some(View::Table(t)) = app.top() else { panic!() };
            assert_eq!(t.model.selected().unwrap().name, current, "{w}");
            // Off it, so its bold is its own and not the cursor's.
            keys(&mut app, "j");
            let buf = buffer_at(&mut app, dark, w, 12);
            let marked: Vec<u16> = (0..buf.area.height).filter(|&y| buf[(2, y)].symbol() == "●").collect();
            let screen: Vec<String> = (0..buf.area.height).map(|y| buf_line(&buf, y)).collect();
            assert_eq!(marked.len(), 1, "{current} at {w}:\n{}", screen.join("\n"));
            let y = marked[0];
            assert_eq!(buf[(2, y)].fg, dark.accent, "{current} at {w}");
            let alias = crate::model::identity::short_name(current);
            let row = &screen[y as usize];
            assert!(row.contains(&alias), "{current} at {w}: {row}");
            let x = row.find(&alias).unwrap();
            let x = row[..x].chars().count() as u16;
            assert!(buf[(x, y)].modifier.contains(Modifier::BOLD), "{current} at {w}: {row}");
            // Only that row.
            let (x, y) = find(&buf, "product-catalog-dev");
            assert!(!buf[(x, y)].modifier.contains(Modifier::BOLD), "{current} at {w}");
            assert_eq!(buf[(2, y)].symbol(), " ", "{current} at {w}");
        }
    }
}

#[test]
fn the_full_name_shows_only_when_it_differs_from_the_alias() {
    let mut app = picker_app();
    let screen = render_at(&mut app, 120, 12);
    let header = line_of(&screen, "CONTEXT");
    let at = header[..header.find("FULL NAME").expect(&screen)].chars().count();
    let full = |needle: &str| -> String {
        line_of(&screen, needle).chars().skip(at).collect::<String>().trim_end_matches(['"', '│']).trim().to_owned()
    };
    assert_eq!(full("staging-eu-1"), "", "{screen}");
    assert_eq!(full("product-catalog-dev"), "", "{screen}");
    // `kind-` is all that differs: no full name.
    assert_eq!(full("local-k8s-cluster"), "", "{screen}");
    // A configured alias: the full name says what it stands for.
    assert_eq!(full(" play "), "sandbox", "{screen}");
    // The ARN loses its start, never its end.
    let prod = full(PICKER_ALIAS);
    assert!(prod.starts_with('…') && prod.ends_with("cluster/payments-prod-eu-central-001"), "{screen}");
    assert!(!prod.contains("arn:aws"), "{screen}");
    // With room, all of it.
    let wide = render_at(&mut app, 170, 12);
    assert!(line_of(&wide, PICKER_ALIAS).contains(PICKER_ARN), "{wide}");
}

#[test]
fn the_ctx_picker_has_no_tags_and_its_aliases_line_up() {
    let dark = theme::Palette::dark();
    let mut app = picker_app();
    let buf = buffer_at(&mut app, dark, 120, 12);
    let screen: Vec<String> = (0..buf.area.height).map(|y| buf_line(&buf, y)).collect();
    let all = screen.join("\n");
    for tag in ["PROD", "STAGING", "STG"] {
        assert!(!all.contains(tag), "{tag}\n{all}");
    }
    // Every alias starts in the CONTEXT column, in plain row text.
    let column = |line: &str, text: &str| line[..line.find(text).unwrap()].chars().count();
    let x = column(line_of(&all, "CONTEXT"), "CONTEXT");
    for alias in [PICKER_ALIAS, "local-k8s-cluster", "product-catalog-dev", "staging-eu-1", "play"] {
        let line = line_of(&all, &format!(" {alias} "));
        assert_eq!(column(line, alias), x, "{alias}\n{all}");
        let y = screen.iter().position(|l| l == line).unwrap() as u16;
        assert_ne!(buf[(x as u16, y)].bg, dark.pill, "{alias}");
    }
}

#[test]
fn the_ctx_picker_at_80_columns_shows_the_namespace_and_cluster() {
    let mut app = picker_app_on(PICKER_ARN);
    let screen = render_at(&mut app, 80, 12);
    let col = |line: &str, x: usize| line.chars().skip(x).collect::<String>();
    let header = line_of(&screen, "CONTEXT");
    let at = |name: &str| header[..header.find(name).unwrap()].chars().count();
    let (ns, cluster) = (at("NAMESPACE"), at("CLUSTER"));
    let prod = line_of(&screen, "payments-prod");
    assert!(col(prod, ns).starts_with("billing "), "{screen}");
    assert!(col(prod, cluster).starts_with("payments-prod-eu"), "{screen}");
    let current = line_of(&screen, "▌");
    assert!(current.contains("▌ ● ") && current.contains("payments-prod"), "{screen}");
    let local = line_of(&screen, "local-k8s-cluster");
    assert!(col(local, ns).starts_with("default "), "{screen}");
    assert!(col(local, cluster).starts_with("local-k8s-cluster"), "{screen}");
    insta::assert_snapshot!(screen);
}

#[test]
fn the_ctx_picker_at_120_columns() {
    let mut app = picker_app();
    let screen = render_at(&mut app, 120, 12);
    // Sorted by alias, the arrow on CONTEXT; the cursor on the current context.
    assert!(line_of(&screen, "CONTEXT").contains("CONTEXT↑"), "{screen}");
    let order: Vec<usize> = ["local-k8s-cluster", PICKER_ALIAS, " play ", "product-catalog-dev", "staging-eu-1"]
        .iter()
        .map(|n| screen.lines().skip(1).position(|l| l.contains(n)).unwrap())
        .collect();
    assert!(order.is_sorted(), "{screen}");
    assert!(line_of(&screen, "▌").contains("● local-k8s-cluster"), "{screen}");
    assert!(!screen.contains("USER") && !screen.contains("SERVER") && !screen.contains("CURRENT"), "{screen}");
    insta::assert_snapshot!(screen);
}

/// A picker start on a kubeconfig without contexts: its cluster+user pairs.
fn pairs_picker() -> App {
    let pair = |name: &str| crate::cluster::ClusterInfo {
        context: name.into(),
        cluster: name.into(),
        user: name.into(),
        paired: true,
        ..FakeCluster::info()
    };
    let contexts = vec![
        pair("arn:aws:eks:eu-central-1:123456789012:cluster/demo-eks"),
        pair("arn:aws:eks:eu-central-1:123456789012:cluster/payments-prod"),
        pair("docker-desktop"),
    ];
    let reason = crate::cluster::kube::PAIRS_REASON.to_owned();
    let mut app = App::picker(contexts, false, Some(reason), Default::default());
    app.start();
    app
}

#[test]
fn a_picker_of_cluster_user_pairs_marks_them_dim() {
    let mut app = pairs_picker();
    let dark = theme::Palette::dark();
    let buf = buffer_at(&mut app, dark, 160, 12);
    let screen: Vec<String> = (0..buf.area.height).map(|y| buf_line(&buf, y)).collect();
    let all = screen.join("\n");
    assert!(all.contains("contexts[3]"), "{all}");
    for name in ["demo-eks", "payments-prod", "docker-desktop"] {
        let line = line_of(&all, &format!(" {name} "));
        assert!(line.contains("cluster + user"), "{name}\n{all}");
    }
    // Off the cursor row, the marker is dim.
    let (_, y) = find(&buf, "docker-desktop");
    let line = buf_line(&buf, y);
    assert!(!line.contains('▌'), "{all}");
    let x = line[..line.find("cluster + user").unwrap()].chars().count() as u16;
    assert!(buf[(x, y)].modifier.contains(Modifier::DIM), "{all}");
    // The reason says why these aren't contexts.
    assert!(all.contains("the kubeconfig has no contexts: these are its clusters"), "{all}");
    insta::assert_snapshot!(render_at(&mut app, 160, 12));
}

#[test]
fn a_picker_of_contexts_has_no_pair_marker() {
    let mut app = picker_app();
    let screen = render_at(&mut app, 170, 12);
    assert!(!screen.contains("cluster + user") && !screen.contains("FROM"), "{screen}");
}

#[test]
fn an_empty_picker_says_why_and_how_to_add_a_context_and_q_quits() {
    let reason = crate::cluster::kube::NO_PAIRS_REASON.to_owned();
    let mut app = App::picker(Vec::new(), false, Some(reason), Default::default());
    app.start();
    let screen = render_at(&mut app, 120, 12);
    assert!(screen.contains("contexts[0]"), "{screen}");
    let reason = line_of(&screen, "no cluster has a user");
    assert!(reason.contains("the kubeconfig has no contexts, and no cluster has a user of the same name"), "{screen}");
    let how = line_of(&screen, "set-context");
    assert!(how.contains("kubectl config set-context NAME --cluster CLUSTER --user USER"), "{screen}");
    insta::assert_snapshot!(screen);
    // Nothing to pick: enter does nothing, q quits.
    keys(&mut app, "\n");
    assert!(!app.should_quit());
    keys(&mut app, "q");
    assert!(app.should_quit());
}

#[test]
fn the_ctx_filter_matches_an_alias_and_a_full_name() {
    let filtered = |f: &str| {
        let mut app = picker_app();
        keys(&mut app, &format!("/{f}\n"));
        render_at(&mut app, 170, 12)
    };
    let screen = filtered("payments");
    assert!(screen.contains("contexts[1/5]") && screen.contains(PICKER_ALIAS), "{screen}");
    let screen = filtered("play");
    assert!(screen.contains("sandbox") && !screen.contains("staging"), "{screen}");
    let screen = filtered("STG");
    assert!(screen.contains("contexts[0/5]"), "a tag no longer matches: {screen}");
    let screen = filtered("sandbox");
    assert!(screen.contains("contexts[1/5]") && screen.contains(" play "), "{screen}");
}

// ---- the config on every path, live state on every view ------------------

fn ctx_info(name: &str) -> crate::cluster::ClusterInfo {
    crate::cluster::ClusterInfo { context: name.into(), cluster: name.into(), user: "u".into(), ..FakeCluster::info() }
}

#[test]
fn a_picker_start_shows_the_configured_alias_and_no_old_badge() {
    let config = crate::config::parse(
        "[[context]]\nmatch = \"payments-eu\"\nbadge = \"prod\"\n[[context]]\nmatch = \"sandbox\"\nalias = \"play\"\n",
    )
    .unwrap()
    .0;
    let mut app = App::picker(vec![ctx_info("payments-eu"), ctx_info("sandbox")], false, None, config);
    app.start();
    let dark = theme::Palette::dark();
    let buf = buffer_at(&mut app, dark, 120, 10);
    let (_, y) = find(&buf, "payments-eu");
    assert!(!buf_line(&buf, y).contains("PROD"), "{}", buf_line(&buf, y));
    let (_, y) = find(&buf, "sandbox");
    let row: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
    assert!(row.contains(" play "), "{row}");
}

#[test]
fn a_ctx_switch_keeps_the_config_for_the_next_picker() {
    let config = crate::config::parse(
        "[[context]]\nmatch = \"payments-eu\"\nalias = \"pay\"\n[[context]]\nmatch = \"sandbox\"\nalias = \"play\"\n",
    )
    .unwrap()
    .0;
    let contexts = vec![ctx_info("payments-eu"), ctx_info("sandbox")];
    let settings = Box::new(config.settings_for("sandbox", false));
    let mut app = App::picker(contexts.clone(), false, None, config);
    app.start();
    app.update(AppEvent::ContextSwitched {
        info: ctx_info("sandbox"),
        contexts,
        settings,
        remembered: Default::default(),
    });
    keys(&mut app, ":ctx\n");
    let screen = render_at(&mut app, 120, 10);
    let line =
        |needle: &str| screen.lines().find(|l| l.contains(needle)).unwrap_or_else(|| panic!("{needle}\n{screen}"));
    assert!(line("payments-eu").contains(" pay "), "{screen}");
    assert!(line("sandbox").contains(" play "), "{screen}");
    keys(&mut app, "/play\n");
    let screen = render_at(&mut app, 120, 10);
    assert!(screen.contains("sandbox") && !screen.contains("payments-eu"), "{screen}");
}

#[test]
fn document_views_speak_for_the_watched_table_below() {
    for key in ["y", "d", "l"] {
        let mut app = app("shop", false);
        app.server_version = ServerVersion::Known("v1.35.0".into());
        three_pods(&mut app);
        let id = top_id(&app);
        let health =
            WatchHealth::Reconnecting { since: app.now - 12, error: "Unauthorized".into(), unreachable: false };
        app.update(AppEvent::WatchHealth { view: id, health });
        keys(&mut app, key);
        assert!(!matches!(app.top(), Some(View::Table(_))), "{key} opens a document view");
        let first = header_at(&mut app, 80);
        assert!(first.contains("⟳ reconnecting 12s") && !first.contains("live"), "{key}: {first}");
        // Back to live, with no word left over.
        app.update(AppEvent::WatchHealth { view: id, health: WatchHealth::Live });
        let first = header_at(&mut app, 80);
        assert!(first.contains("● live") && !first.contains("reconnecting"), "{key}: {first}");
    }
}

#[test]
fn a_narrow_help_title_drops_the_version_before_esc_to_close() {
    for w in [60, 64, 70, 75] {
        let mut app = app("shop", false);
        keys(&mut app, "?");
        let screen = render_at(&mut app, w, 24);
        assert!(screen.contains("esc to close"), "{w}: {screen}");
    }
    let mut app = app("shop", false);
    keys(&mut app, "?");
    assert!(render_at(&mut app, 120, 24).contains("k9s-rs 10.10.10"));
}

#[test]
fn the_config_view_lists_each_setting_with_its_source() {
    let mut app = app("shop", false);
    app.config = crate::config::parse(
        "[aliases]\ndp = \"deployments\"\n[[context]]\nmatch = \"*\"\nreadonly = true\nbadge = \"ops\"\n[[guardrail]]\ndeny = true\nactions = [\"delete\"]\n",
    )
    .unwrap()
    .0;
    app.config_path = Some("/home/me/.config/k9s-rs/config.toml".into());
    app.config_exists = true;
    keys(&mut app, ":config\n");
    insta::assert_snapshot!(render_at(&mut app, 100, 30));
}

#[test]
fn help_lists_the_whatsnew_command() {
    let app = app("shop", false);
    assert!(crate::ui::help::flat(&app).iter().any(|(k, _)| *k == ":whatsnew"));
}

#[test]
fn the_whats_new_view_shows_the_notes_and_offers_no_edit() {
    let mut app = app("shop", false);
    app.changelog = crate::model::changelog::TEST_CHANGELOG;
    app.version = "0.38.0";
    keys(&mut app, ":whatsnew\n");
    let screen = render_at(&mut app, 110, 24);
    assert!(screen.contains("what's new"), "{screen}");
    assert!(screen.contains("v0.38.0 — See what changed outside git (current)"), "{screen}");
    let hints = grid(&render_at(&mut app, 160, 24));
    assert!(!hints.contains("<e>"), "{hints}");
    insta::assert_snapshot!(screen);
}

#[test]
fn help_lists_the_config_command() {
    let app = app("shop", false);
    assert!(crate::ui::help::flat(&app).iter().any(|(k, _)| *k == ":config"));
}

#[test]
fn the_config_view_offers_e_even_when_read_only() {
    let mut app = app("shop", true);
    app.config_path = Some("/x/config.toml".into());
    keys(&mut app, ":config\n");
    let hints = grid(&render_at(&mut app, 160, 24));
    assert!(hints.contains("<e> edit"), "{hints}");
    let help = crate::ui::help::flat(&app);
    assert!(help.iter().any(|(k, what)| *k == "e" && what.contains("config file")), "{help:?}");
}

// ---- the key grid ---------------------------------------------------------

/// The last `n` lines of the screen, without the test backend's quotes.
fn bottom(screen: &str, n: usize) -> String {
    let lines: Vec<&str> = screen.lines().map(|l| l.strip_prefix('"').unwrap_or(l)).collect();
    let lines: Vec<&str> = lines.iter().map(|l| l.strip_suffix('"').unwrap_or(l)).collect();
    lines[lines.len() - n..].join("\n")
}

/// The key grid: the screen's last two lines.
fn grid(screen: &str) -> String {
    bottom(screen, 2)
}

/// A pods table with a Running pod and a crash-looping one.
fn running_and_crashing() -> App {
    let mut app = app_rw();
    pods(&mut app, &[("shop", "web-1", 45), ("shop", "db-crash", 600)]);
    app
}

/// Moves the cursor to the row whose health is (or is not) failing.
fn select_health(app: &mut App, failing: bool) {
    keys(app, "g");
    for _ in 0..10 {
        let Some(View::Table(t)) = app.top() else { panic!() };
        let h = t.model.selected().expect("a row").health;
        if matches!(h, Health::Warn | Health::Error) == failing {
            return;
        }
        keys(app, "j");
    }
    panic!("no such row");
}

#[test]
fn the_grid_for_a_pods_table_at_120_and_80_columns() {
    let mut app = running_and_crashing();
    select_health(&mut app, false);
    for w in [120u16, 80] {
        let screen = render_at(&mut app, w, 24);
        let g = grid(&screen);
        let (top, bottom) = g.split_once('\n').unwrap();
        assert!(top.contains("<?> all keys") && bottom.contains("<q> quit"), "{w}: {g}");
        assert!(top.contains("<enter> open") && bottom.contains("<:> command"), "move keeps its first column: {g}");
        assert!(top.contains("<e> edit") && bottom.contains("<^d> delete"), "change keeps its first column: {g}");
        assert_eq!(top.matches('│').count(), 3, "four groups: {g}");
        assert!(top.contains("</> filter") && bottom.contains("<^z> faults"), "they outrank the version: {g}");
        // At 80 the version gives way to them.
        assert_eq!(bottom.trim_end().ends_with("v10.10.10"), w > 80, "{w}: {g}");
        assert!(top.width() <= w as usize && bottom.width() <= w as usize);
        insta::assert_snapshot!(format!("pods_grid_{w}"), g);
    }
}

#[test]
fn a_restarted_pod_puts_explain_and_prev_logs_in_the_look_slot_and_nothing_else_moves() {
    let mut app = running_and_crashing();
    for w in [120u16, 100, 80] {
        select_health(&mut app, false);
        let ok = buffer_at(&mut app, theme::Palette::dark(), w, 24);
        select_health(&mut app, true);
        let bad = buffer_at(&mut app, theme::Palette::dark(), w, 24);
        let (ok_top, bad_top) = (buf_line(&ok, 22), buf_line(&bad, 22));
        let bad_bottom = buf_line(&bad, 23);
        // The look group starts after the first `│`.
        let look = ok_top.chars().position(|c| c == '│').expect("groups") + 2;
        let slot = "<p> prev logs".width();
        let cell = |line: &str| -> String { line.chars().skip(look).take(slot).collect() };
        assert!(cell(&bad_top).starts_with("<X> explain"), "{w}: {bad_top}");
        assert!(cell(&buf_line(&bad, 23)).starts_with("<p> prev logs"), "{w}: {bad_bottom}");
        assert!(!cell(&ok_top).starts_with("<X> explain"), "{w}: {ok_top}");
        for y in [22, 23] {
            for x in 0..w {
                if (look..look + slot).contains(&(x as usize)) {
                    continue;
                }
                assert_eq!(
                    ok[(x, y)],
                    bad[(x, y)],
                    "{w}: cell ({x}, {y})\n{}\n{}",
                    buf_line(&ok, y),
                    buf_line(&bad, y)
                );
            }
        }
    }
}

/// A one-pod table with the given STATUS, health and RESTARTS.
fn one_pod(status: &str, health: Health, restarts: u32) -> App {
    let mut app = app_rw();
    let cells: Vec<String> =
        vec!["1/1".into(), status.into(), restarts.to_string(), "10.0.0.1".into(), "node-a".into(), String::new()];
    let row = Row {
        key: "shop/web-1".into(),
        namespace: "shop".into(),
        name: "web-1".into(),
        cells: cells.into(),
        created: Some(T0 + 25 * 3600 - 45),
        health,
        ..Row::default()
    };
    let id = top_id(&app);
    app.update(AppEvent::Rows { view: id, rows: vec![Arc::new(row)], relist: true, at: std::time::Instant::now() });
    app
}

/// The two grid lines, with the look slot's text on each.
fn slot_lines(app: &mut App) -> (String, String) {
    let screen = render_at(app, 120, 24);
    let g = grid(&screen);
    let (top, bottom) = g.split_once('\n').unwrap();
    (top.to_owned(), bottom.to_owned())
}

#[test]
fn prev_logs_shows_for_a_pod_with_restarts_even_when_running() {
    let mut app = one_pod("Running", Health::Ok, 3);
    let (top, bottom) = slot_lines(&mut app);
    assert!(top.contains("<X> explain") && bottom.contains("<p> prev logs"), "{top}\n{bottom}");
    assert!(!top.contains("<E> events"), "{top}");
}

#[test]
fn prev_logs_is_absent_for_a_pod_without_restarts() {
    let mut app = one_pod("Running", Health::Ok, 0);
    let (top, bottom) = slot_lines(&mut app);
    assert!(
        !bottom.contains("prev logs") && top.contains("<E> events") && bottom.contains("<X> explain"),
        "{top}\n{bottom}"
    );
    // Failing, but never restarted: explain stays, there is nothing previous.
    let mut app = one_pod("ImagePullBackOff", Health::Error, 0);
    let (top, bottom) = slot_lines(&mut app);
    assert!(!format!("{top}{bottom}").contains("prev logs"), "{top}\n{bottom}");
    assert!(format!("{top}{bottom}").contains("<X> explain"), "{top}\n{bottom}");
}

#[test]
fn a_crash_looping_pod_shows_explain_and_prev_logs() {
    let mut app = one_pod("CrashLoopBackOff", Health::Error, 7);
    let (top, bottom) = slot_lines(&mut app);
    assert!(top.contains("<X> explain") && bottom.contains("<p> prev logs"), "{top}\n{bottom}");
}

#[test]
fn the_containers_view_follows_the_containers_own_restarts() {
    let mut app = app_rw();
    let pod = Row {
        key: "shop/web-1".into(),
        namespace: "shop".into(),
        name: "web-1".into(),
        containers: vec!["app".into()].into(),
        ..Row::default()
    };
    let id = top_id(&app);
    app.update(AppEvent::Rows { view: id, rows: vec![Arc::new(pod)], relist: true, at: std::time::Instant::now() });
    press(&mut app, KeyCode::Enter);
    let container = |restarts: &str| {
        let cells: Vec<String> =
            vec!["main".into(), "img".into(), "true".into(), "Running".into(), restarts.into(), String::new()];
        Arc::new(Row {
            key: "shop/web-1/app".into(),
            namespace: "shop".into(),
            name: "app".into(),
            cells: cells.into(),
            health: Health::Ok,
            ..Row::default()
        })
    };
    for (restarts, prev) in [("0", false), ("2", true)] {
        let id = top_id(&app);
        app.update(AppEvent::Rows {
            view: id,
            rows: vec![container(restarts)],
            relist: true,
            at: std::time::Instant::now(),
        });
        let (top, bottom) = slot_lines(&mut app);
        assert_eq!(bottom.contains("<p> prev logs"), prev, "{restarts}: {top}\n{bottom}");
    }
}

#[test]
fn nodes_lead_the_change_group_with_drain_and_cronjobs_with_trigger() {
    let first_change = |screen: &str| -> String {
        let g = grid(screen);
        let top = g.lines().next().unwrap();
        top.split('│').nth(2).expect("a change group").trim().to_owned()
    };
    let mut app = app_rw();
    nodes(&mut app);
    let screen = render_at(&mut app, 120, 24);
    assert!(first_change(&screen).starts_with("<r> drain"), "{screen}");
    assert!(grid(&screen).lines().nth(1).unwrap().split('│').nth(2).unwrap().trim().starts_with("<u> cordon"));
    keys(&mut app, ":cj\n");
    let screen = render_at(&mut app, 120, 24);
    assert!(first_change(&screen).starts_with("<t> trigger"), "{screen}");
    keys(&mut app, ":deploy\n");
    let screen = render_at(&mut app, 120, 24);
    assert!(first_change(&screen).starts_with("<^l> rollback"), "{screen}");
}

#[test]
fn read_only_shows_a_dim_read_only_and_no_red_keys() {
    let mut ro = app("shop", true);
    pods(&mut ro, &[("shop", "web-1", 45), ("shop", "db-crash", 600)]);
    let dark = theme::Palette::dark();
    for w in [120u16, 80] {
        let buf = buffer_at(&mut ro, dark, w, 24);
        let top = buf_line(&buf, 22);
        assert!(top.split('│').nth(2).expect("the change group's place").trim() == "read-only", "{top}");
        let (x, y) = find(&buf, "read-only");
        assert!(y >= 22, "{top}");
        assert_eq!(buf[(x, y)].fg, dark.dim, "dim");
        for y in [22, 23] {
            for x in 0..w {
                assert_ne!(buf[(x, y)].fg, dark.error, "({x}, {y}): {}", buf_line(&buf, y));
            }
        }
    }
    // Keys that change nothing in the cluster are never red, read-only or
    // not: stopping a port-forward, a Secret's reveal, the config file.
    let no_red = |app: &mut App, what: &str| {
        for w in [120u16, 80] {
            let buf = buffer_at(app, dark, w, 24);
            for y in [22, 23] {
                for x in 0..w {
                    assert_ne!(buf[(x, y)].fg, dark.error, "{what} at {w}: ({x}, {y}): {}", buf_line(&buf, y));
                }
            }
        }
    };
    for readonly in [true, false] {
        let mut pf = app("shop", readonly);
        keys(&mut pf, ":pf\n");
        assert!(grid(&render_at(&mut pf, 120, 24)).contains("<^d> stop"));
        no_red(&mut pf, ":pf");
        let mut config = app("shop", readonly);
        config.config_path = Some("/x/config.toml".into());
        keys(&mut config, ":config\n");
        assert!(grid(&render_at(&mut config, 120, 24)).contains("<e> edit"));
        no_red(&mut config, ":config");
    }
    let mut secret = secret_yaml(true);
    let g = grid(&render_at(&mut secret, 120, 24));
    assert!(g.contains("<x> reveal") && !g.contains("<e> edit") && !g.contains("read-only"), "{g}");
    no_red(&mut secret, "a Secret's YAML");
    // Read-write, the keys that write are in the error colour, `x` isn't.
    let mut secret = secret_yaml(false);
    let buf = buffer_at(&mut secret, dark, 120, 24);
    let (x, y) = find(&buf, "<e> edit");
    assert_eq!(buf[(x, y)].fg, dark.error);
    let (x, y) = find(&buf, "<x> reveal");
    assert_ne!(buf[(x, y)].fg, dark.error);
    let mut app = running_and_crashing();
    let buf = buffer_at(&mut app, dark, 120, 24);
    let (x, y) = find(&buf, "<^d> delete");
    assert_eq!((buf[(x, y)].fg, buf[(x + 6, y)].fg), (dark.error, dark.error));
    let bar = buf_line(&buf, 22).chars().position(|c| c == '│').expect("a separator") as u16;
    assert_eq!(buf[(bar, 22)].fg, dark.dim, "the separators are dim");
    let (x, y) = find(&buf, "v10.10.10");
    assert_eq!(buf[(x, y)].fg, dark.dim, "the version is dim");
}

#[test]
fn each_view_gets_its_grid() {
    let mut logs = app("shop", false);
    pods(&mut logs, &[("shop", "web-1", 45)]);
    let effects = press(&mut logs, KeyCode::Char('l'));
    let crate::app::Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    logs.update(AppEvent::LogLines { view, lines: vec!["a line".into()] });
    let g = grid(&render_at(&mut logs, 120, 12));
    for want in ["<f> follow", "<t> timestamps", "<w> wrap", "<!> warn+", "<G> newest", "<esc> back"] {
        assert!(g.contains(want), "logs: {want} in\n{g}");
    }
    insta::assert_snapshot!("grid_logs", g);

    let mut yaml = app_with_yaml_search();
    let g = grid(&render_at(&mut yaml, 120, 12));
    assert!(g.contains("<n/N> next/prev") && g.contains("<w> wrap") && g.contains("<e> edit"), "{g}");
    insta::assert_snapshot!("grid_yaml", g);

    for (cmd, want) in [(":pf\n", "<^d> stop"), (":ctx\n", "<enter> switch")] {
        let mut app = app("shop", false);
        keys(&mut app, cmd);
        let g = grid(&render_at(&mut app, 120, 12));
        assert!(g.contains(want), "{cmd}: {g}");
        insta::assert_snapshot!(format!("grid_{}", cmd.trim_start_matches(':').trim()), g);
    }

    let mut config = app("shop", true);
    config.config_path = Some("/x/config.toml".into());
    keys(&mut config, ":config\n");
    let g = grid(&render_at(&mut config, 120, 12));
    assert!(g.contains("<e> edit") && !g.contains("read-only"), "the file, not the cluster: {g}");
    insta::assert_snapshot!("grid_config", g);
}

#[test]
fn an_open_prompt_shows_its_hints_on_row_one_and_the_version_on_row_two() {
    let mut app = app("shop", false);
    keys(&mut app, ":de");
    let g = grid(&render_at(&mut app, 100, 12));
    let (top, bottom) = g.split_once('\n').unwrap();
    assert!(top.contains("<enter> run") && top.contains("<esc> cancel"), "{g}");
    assert_eq!(bottom.trim(), "v10.10.10", "{g}");
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "/we");
    let g = grid(&render_at(&mut app, 100, 12));
    let (top, bottom) = g.split_once('\n').unwrap();
    assert!(top.contains("<enter> keep") && top.contains("<esc> clear"), "{g}");
    assert_eq!(bottom.trim(), "v10.10.10", "{g}");
}

#[test]
fn under_60_columns_the_grid_is_one_line() {
    let mut app = running_and_crashing();
    let narrow = render_at(&mut app, 59, 12);
    let last = bottom(&narrow, 1);
    assert!(last.contains("<:> command") && last.contains("<q> quit"), "{narrow}");
    assert!(bottom(&narrow, 2).lines().next().unwrap().contains("pods(shop)"), "the breadcrumb above it: {narrow}");
    let wide = render_at(&mut app, 60, 12);
    let g = grid(&wide);
    let (top, bottom) = g.split_once('\n').unwrap();
    assert!(top.contains("<?> all keys") && bottom.contains("<q> quit"), "{wide}");
    assert!(!top.contains("pods(shop)"), "{wide}");
}

#[test]
fn the_version_sits_at_the_bottom_right() {
    let mut pods = running_and_crashing();
    for w in [200u16, 120, 100, 90] {
        let screen = render_at(&mut pods, w, 12);
        let last = &bottom(&screen, 1);
        assert!(last.trim_end().ends_with("v10.10.10"), "{w}: {last}");
        assert!(last.width() - last.trim_end().width() <= 1, "flush right: {last:?}");
    }
    // One line: at its right end when there's room.
    let last = bottom(&render_at(&mut pods, 59, 12), 1);
    assert!(last.trim_end().ends_with("v10.10.10") && last.contains("<q> quit"), "{last}");
}

#[test]
fn compact_mode_hides_both_rows_of_the_grid() {
    let mut app = running_and_crashing();
    let before = render_at(&mut app, 120, 12);
    press_mod(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
    let screen = render_at(&mut app, 120, 12);
    assert!(!screen.contains("<?>") && !screen.contains("v10.10.10") && !screen.contains("<enter> open"), "{screen}");
    assert!(screen.lines().last().unwrap().contains("pods(shop)"), "the breadcrumb is the last line: {screen}");
    press_mod(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
    assert_eq!(render_at(&mut app, 120, 12), before);
}

#[test]
fn the_table_body_loses_a_row_to_the_grid_and_pages_by_it() {
    let mut app = app("shop", false);
    let names: Vec<String> = (0..50).map(|i| format!("pod-{i:03}")).collect();
    let list: Vec<(&str, &str, i64)> = names.iter().map(|n| ("shop", n.as_str(), 60)).collect();
    pods(&mut app, &list);
    // 24 rows: header, the table's border, title and column header, the
    // bottom border, the breadcrumb and two grid rows.
    let screen = render_at(&mut app, 120, 24);
    assert_eq!(app.page, 17, "{screen}");
    assert!(screen.contains("pod-016") && !screen.contains("pod-017"), "{screen}");
    press(&mut app, KeyCode::PageDown);
    let screen = render_at(&mut app, 120, 24);
    let Some(View::Table(t)) = app.top() else { panic!() };
    assert_eq!(t.model.cursor(), 17);
    assert!(screen.contains("pod-017"), "{screen}");
    press_mod(&mut app, KeyCode::Char('e'), KeyModifiers::CONTROL);
    render_at(&mut app, 120, 24);
    assert_eq!(app.page, 20, "compact: the header and both grid rows come back to the table");
}

#[test]
fn every_key_in_the_grid_is_in_help_with_its_meaning() {
    // The word of the grid's label that `?` must use for the same key.
    let meaning = |what: &str| -> String {
        let word = what.split([' ', '/']).next().unwrap().trim_end_matches('+').to_lowercase();
        match word.as_str() {
            "all" => "help",
            "owner" => "owns",
            "faults" => "attention",
            "more" | "columns" => "column",
            "rollback" => "roll",
            w => return w.to_owned(),
        }
        .to_owned()
    };
    let check = |app: &App, view: &str| {
        let help = help::flat(app);
        let grid = key_grid(app);
        assert!(grid.hints().count() > 3, "{view}");
        for h in grid.hints() {
            let keys: Vec<String> = match h.key.as_str() {
                "0–5" => vec!["0".into()],
                k if k.starts_with(['←', '→']) => k.chars().map(String::from).collect(),
                k if k.len() > 1 => k.split('/').map(str::to_owned).collect(),
                k => vec![k.to_owned()],
            };
            let word = meaning(&h.what);
            for k in keys {
                assert!(
                    help.iter()
                        .any(|(hk, d)| hk.split_whitespace().any(|t| t == k) && d.to_lowercase().contains(&word)),
                    "{view}: <{k}> {} (\"{word}\") is not in help: {help:?}",
                    h.what
                );
            }
        }
    };
    let mut pods_app = running_and_crashing();
    check(&pods_app, "pods");
    select_health(&mut pods_app, true);
    check(&pods_app, "a failing pod");
    for cmd in [":no\n", ":cj\n", ":deploy\n", ":sts\n", ":ds\n", ":rs\n", ":svc\n", ":ev\n", ":pf\n", ":ctx\n"] {
        keys(&mut pods_app, cmd);
        check(&pods_app, cmd);
    }
    let mut ro = app("shop", true);
    pods(&mut ro, &[("shop", "web-1", 45)]);
    check(&ro, "read-only pods");
    check(&app_with_yaml_search(), "yaml");
    check(&secret_yaml(false), "a Secret");
    let mut config = app("shop", true);
    config.config_path = Some("/x/config.toml".into());
    keys(&mut config, ":config\n");
    check(&config, ":config");
    check(&explain_app(findings()), "explain");
    // Logs.
    let mut logs = app_rw();
    pods(&mut logs, &[("shop", "web-1", 45)]);
    let effects = press(&mut logs, KeyCode::Char('l'));
    let crate::app::Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    logs.update(AppEvent::LogLines { view, lines: vec!["a line".into()] });
    check(&logs, "logs");
    // Containers.
    let mut ct = app_rw();
    let row = Row {
        key: "shop/web-1".into(),
        namespace: "shop".into(),
        name: "web-1".into(),
        containers: vec!["app".into()].into(),
        ..Row::default()
    };
    ct.update(AppEvent::Rows {
        view: top_id(&ct),
        rows: vec![Arc::new(row)],
        relist: true,
        at: std::time::Instant::now(),
    });
    press(&mut ct, KeyCode::Enter);
    assert!(matches!(ct.top(), Some(View::Table(t)) if matches!(t.mode, TableMode::Containers { .. })));
    check(&ct, "containers");
    // Argo CD: an app's table, resources, explain and history.
    let obj = microservice_a();
    let mut argo = argo_table("applications", std::slice::from_ref(&obj));
    check(&argo, "applications");
    keys(&mut argo, "X");
    check(&argo, "an app's explain");
    keys(&mut argo, "h");
    watched(&mut argo, &obj);
    check(&argo, "an app's history");
    let mut argo = argo_table("applications", std::slice::from_ref(&obj));
    keys(&mut argo, "\n");
    watched(&mut argo, &obj);
    check(&argo, "an app's resources");
    // Histories: a workload's, the Helm releases, a release's.
    let mut ro = rollout_history();
    check(&ro, "a rollout's history");
    press(&mut ro, KeyCode::Esc);
    keys(&mut ro, "X");
    check(&ro, "a rollout's explain");
    let mut helm = helm_releases();
    check(&helm, ":helm");
    keys(&mut helm, "\n");
    rows_on_top(&mut helm, release_revisions());
    check(&helm, "a release's history");
    for k in ["m", "n", "v", "D"] {
        let app = helm_doc(k);
        check(&app, &format!("a release's {k}"));
    }
}

/// A Secret's YAML on top.
fn secret_yaml(readonly: bool) -> App {
    let mut app = app("shop", readonly);
    keys(&mut app, ":secrets\n");
    let rows = vec![Arc::new(Row {
        key: "shop/token".into(),
        namespace: "shop".into(),
        name: "token".into(),
        ..Row::default()
    })];
    app.update(AppEvent::Rows { view: top_id(&app), rows, relist: true, at: std::time::Instant::now() });
    let effects = press(&mut app, KeyCode::Char('y'));
    let crate::app::Effect::Fetch { view, .. } = effects[0] else { panic!("{effects:?}") };
    app.update(AppEvent::Text { view, text: Ok("kind: Secret\ndata:\n  a: Yg==\n".into()) });
    app
}

#[test]
fn the_grid_fills_the_width_before_the_version() {
    let mut app = running_and_crashing();
    let version = version_line(&app);
    for w in [80usize, 100, 120] {
        render_at(&mut app, w as u16, 24);
        let g = key_grid(&app);
        let placed = place(&g, w, &version);
        let used = g.width(&placed.shown) + if placed.version { version.width() + 2 } else { 0 };
        let left = w - used;
        let narrowest = placed.refused.iter().min().copied().unwrap_or(usize::MAX);
        assert!(left < narrowest, "{w}: {left} cells left, but {narrowest} would fit: {:?}", placed.refused);
    }
}

#[test]
fn the_version_never_pushes_out_filter_esc_or_faults() {
    let mut app = running_and_crashing();
    let g = grid(&render_at(&mut app, 80, 24));
    assert!(g.contains("</> filter") && g.contains("<^z> faults") && !g.contains("v10"), "{g}");
    keys(&mut app, "/web\n");
    for w in [80u16, 90, 100] {
        let g = grid(&render_at(&mut app, w, 24));
        assert!(g.contains("</> filter") && g.contains("<esc> clear filter"), "{w}: {g}");
        // `^z` beside them takes 13 cells more: from 91 columns, version or not.
        assert_eq!(g.contains("<^z> faults"), w >= 91, "{w}: {g}");
    }
}

#[test]
fn columns_give_way_by_their_rank_across_groups() {
    let mut app = running_and_crashing();
    for w in 60..=160u16 {
        let g = grid(&render_at(&mut app, w, 24));
        if g.contains("<^k> kill") {
            assert!(g.contains("<y> yaml") && g.contains("<d> desc"), "{w}: yaml before kill\n{g}");
        }
        if g.contains("<l> logs") {
            assert!(g.contains("<y> yaml"), "{w}: yaml before logs\n{g}");
        }
    }
    for cmd in [":cj\n", ":deploy\n", ":no\n", ":ds\n", ":rs\n", ":sts\n"] {
        keys(&mut app, cmd);
        // Kill is for pods alone.
        assert!(!grid(&render_at(&mut app, 200, 24)).contains("<^k> kill"), "{cmd}");
        for w in 60..=160u16 {
            let g = grid(&render_at(&mut app, w, 24));
            // A deployment's extras beyond its first column.
            let extras = cmd == ":deploy\n" && g.contains("<r> restart");
            if g.contains("<^k> kill") || extras {
                assert!(g.contains("<^d> delete"), "{cmd} {w}: delete outlasts kill and the extras\n{g}");
            }
            if g.contains("<^d> delete") {
                let (top, bottom) = g.split_once('\n').unwrap();
                let at = |line: &str, s: &str| line.find(s).map(|i| line[..i].chars().count());
                assert_eq!(at(top, "<e> edit"), at(bottom, "<^d> delete"), "{cmd} {w}: edit over delete\n{g}");
            }
        }
    }
}

#[test]
fn the_single_line_takes_over_whenever_the_grid_does_not_fit() {
    // A search makes `esc clear search` wide: the grid needs 62 cells.
    let mut app = app_with_yaml_search();
    for w in [60u16, 61] {
        let screen = render_at(&mut app, w, 12);
        let last = bottom(&screen, 1);
        assert!(last.contains("<?> help") && last.contains("<esc> clear search"), "{w}: {screen}");
        assert!(bottom(&screen, 2).lines().next().unwrap().contains("pods(shop)"), "{w}: one line\n{screen}");
    }
    let g = grid(&render_at(&mut app, 62, 12));
    assert!(g.contains("<?> all keys") && g.contains("<q> quit"), "{g}");
}

#[test]
fn an_overlay_hides_the_grid_but_the_version() {
    let mut app = running_and_crashing();
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('d'), KeyModifiers::CONTROL))));
    assert!(app.overlay.is_some());
    let dark = theme::Palette::dark();
    let buf = buffer_at(&mut app, dark, 120, 24);
    let bottom_row = buf_line(&buf, 23);
    assert_eq!(bottom_row.trim(), "v10.10.10", "{bottom_row}");
    for y in [22, 23] {
        let line = buf_line(&buf, y);
        assert!(!line.contains("<e> edit") && !line.contains("<^d>"), "{line}");
    }
    press(&mut app, KeyCode::Esc);
    assert!(app.overlay.is_none());
    keys(&mut app, "?");
    assert_eq!(key_grid(&app).row_one, Some(Vec::new()), "help: no keys of the view under it");
}

#[test]
fn previous_logs_picker_lists_the_restarted_containers_and_why_they_ended() {
    use crate::model::container_choice::{ContainerInfo, ContainerKind};
    use crate::model::pod_status::LastTermination;
    let mut app = app("shop", false);
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let ended = |code: i32, signal: Option<i32>, reason: Option<&str>, at: &str| LastTermination {
        exit_code: code,
        signal,
        reason: reason.map(str::to_owned),
        finished_at: Some(at.parse().unwrap()),
    };
    let infos = vec![
        ContainerInfo {
            name: "copyutil".into(),
            kind: ContainerKind::Init,
            restarts: 1,
            last: Some(ended(137, Some(9), None, "2026-01-02T00:10:00Z")),
        },
        ContainerInfo { name: "dex".into(), kind: ContainerKind::Regular, restarts: 0, last: None },
        ContainerInfo {
            name: "sidecar".into(),
            kind: ContainerKind::Regular,
            restarts: 5,
            last: Some(ended(1, None, Some("Error"), "2026-01-02T00:50:00Z")),
        },
    ];
    let row = Row {
        key: "shop/argocd-dex-server".into(),
        namespace: "shop".into(),
        name: "argocd-dex-server".into(),
        containers: infos.iter().map(|c| c.name.clone()).collect(),
        container_info: infos.into(),
        ..Row::default()
    };
    app.update(AppEvent::Rows { view: id, rows: vec![Arc::new(row)], relist: true, at: std::time::Instant::now() });
    keys(&mut app, "p");
    let screen = render_at(&mut app, 100, 12);
    assert!(screen.contains("sidecar    5 restarts · exited 1 Error"), "{screen}");
    assert!(screen.contains("copyutil   1 restart · killed by signal 9"), "{screen}");
    assert!(!screen.contains(" dex "), "{screen}");
    insta::assert_snapshot!(screen);
}

fn open_with_cells(app: &mut App, command: &str, rows: &[(&str, Vec<impl AsRef<str>>)]) {
    keys(app, command);
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let rows = rows
        .iter()
        .map(|(name, cells)| {
            let cells: Vec<String> = cells.iter().map(|c| c.as_ref().to_string()).collect();
            Arc::new(Row {
                key: format!("shop/{name}"),
                namespace: "shop".into(),
                name: name.to_string(),
                cells: cells.into(),
                created: Some(T0),
                ..Row::default()
            })
        })
        .collect();
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
}

#[test]
fn a_cronjob_that_never_ran_shows_none_for_last_schedule_not_its_age() {
    let mut app = app("shop", false);
    open_with_cells(&mut app, ":cj\n", &[("nightly", vec!["0 0 * * *", "false", "0", "", ""])]);
    let out = render(&mut app);
    let row = out.lines().find(|l| l.contains("nightly")).unwrap();
    assert!(row.contains("<none>") && row.contains("25h"), "{row}");
    assert_eq!(row.matches("25h").count(), 1, "AGE alone shows the creation age: {row}");
}

#[test]
fn the_events_table_has_no_name_column() {
    let mut app = app("shop", false);
    let cells =
        |seen: &str| vec![seen.to_string(), "Warning".into(), "BackOff".into(), "pod/web-1".into(), "Back-off".into()];
    let (a, b) = (cells(&(T0 + 25 * 3600 - 60).to_string()), cells(&(T0 + 25 * 3600 - 3600).to_string()));
    open_with_cells(&mut app, ":events\n", &[("web-1.17f3a9", a), ("web-1.17f3b0", b)]);
    insta::assert_snapshot!(render(&mut app));
    // The id stays out of sight even where it is sorted by.
    keys(&mut app, "N");
    let out = render(&mut app);
    assert!(!out.contains("web-1.17f3a9"), "{out}");
}

/// A pod `web-1` (Running) with `restarts`, the last ended `ago` seconds
/// before `app.now`; `ended` None for no end time.
fn restarted_pod(app: &mut App, restarts: i32, ended: Option<i64>) {
    use crate::model::container_choice::{ContainerInfo, ContainerKind};
    use crate::model::pod_status::LastTermination;
    keys(app, ":po\n");
    let last = ended.map(|at| LastTermination {
        exit_code: 1,
        signal: None,
        reason: None,
        finished_at: Some(k8s_openapi::jiff::Timestamp::from_second(at).unwrap()),
    });
    let info = ContainerInfo { name: "app".into(), kind: ContainerKind::Regular, restarts, last };
    let cells: Vec<String> =
        vec!["1/1".into(), "Running".into(), restarts.to_string(), "10.0.0.1".into(), "node-a".into(), String::new()];
    let row = Row {
        key: "shop/web-1".into(),
        namespace: "shop".into(),
        name: "web-1".into(),
        cells: cells.into(),
        created: Some(T0),
        containers: vec!["app".into()].into(),
        container_info: vec![info].into(),
        ..Row::default()
    };
    let id = top_id(app);
    app.update(AppEvent::Rows { view: id, rows: vec![Arc::new(row)], relist: true, at: std::time::Instant::now() });
}

/// The fg of the first cell of `row`'s line that starts `text`.
fn fg_of(app: &mut App, text: &str) -> (String, Option<Color>) {
    let buf = buffer_with(theme::Palette::dark(), app);
    let (x, y) = find(&buf, text);
    (render_at(app, 100, 10), buf[(x, y)].fg.into())
}

#[test]
fn a_recent_restart_shows_in_restarts_and_warns_until_it_is_old() {
    let dark = theme::Palette::dark();
    let mut app = app("shop", false);
    let now = app.now;
    restarted_pod(&mut app, 7, Some(now - 4));
    let (screen, fg) = fg_of(&mut app, "7 (4s ago)");
    assert!(screen.contains("Running") && screen.contains("7 (4s ago)"), "{screen}");
    assert_eq!(fg, Some(dark.warn), "{screen}");
    let (_, status_fg) = fg_of(&mut app, "Running");
    assert_eq!(status_fg, Some(dark.warn), "the whole row warns");

    app.now = now - 4 + 11 * 60;
    let (screen, fg) = fg_of(&mut app, "7 (11m ago)");
    assert_ne!(fg, Some(dark.warn), "{screen}");
    // Only drawn: the stored health is untouched.
    let Some(View::Table(t)) = app.top() else { panic!() };
    assert_eq!(t.model.row(0).unwrap().health, Health::Ok);
}

#[test]
fn restarts_without_a_time_or_without_restarts_draw_the_bare_count() {
    let mut app = app("shop", false);
    restarted_pod(&mut app, 0, None);
    let screen = render(&mut app);
    assert!(!screen.contains("ago"), "{screen}");
    restarted_pod(&mut app, 3, None);
    let screen = render(&mut app);
    assert!(!screen.contains("ago"), "{screen}");
    let row = screen.lines().find(|l| l.contains("web-1")).unwrap();
    assert!(row.contains("Running") && row.contains(" 3 "), "{row}");
}

#[test]
fn the_containers_table_shows_a_recent_restart_too() {
    use crate::model::container_choice::{ContainerInfo, ContainerKind};
    use crate::model::pod_status::LastTermination;
    let mut app = app_rw();
    app.now = T0 + 25 * 3600;
    let pod = Row {
        key: "shop/web-1".into(),
        namespace: "shop".into(),
        name: "web-1".into(),
        containers: vec!["app".into()].into(),
        ..Row::default()
    };
    let id = top_id(&app);
    app.update(AppEvent::Rows { view: id, rows: vec![Arc::new(pod)], relist: true, at: std::time::Instant::now() });
    press(&mut app, KeyCode::Enter);
    let last = LastTermination {
        exit_code: 1,
        signal: None,
        reason: None,
        finished_at: Some(k8s_openapi::jiff::Timestamp::from_second(app.now - 30).unwrap()),
    };
    let info = ContainerInfo { name: "app".into(), kind: ContainerKind::Regular, restarts: 2, last: Some(last) };
    let cells: Vec<String> =
        vec!["main".into(), "img".into(), "true".into(), "Running".into(), "2".into(), String::new()];
    let row = Row {
        key: "shop/web-1/app".into(),
        namespace: "shop".into(),
        name: "app".into(),
        cells: cells.into(),
        created: Some(T0),
        container_info: vec![info].into(),
        ..Row::default()
    };
    let id = top_id(&app);
    app.update(AppEvent::Rows { view: id, rows: vec![Arc::new(row)], relist: true, at: std::time::Instant::now() });
    let (screen, fg) = fg_of(&mut app, "2 (30s ago)");
    assert_eq!(fg, Some(theme::Palette::dark().warn), "{screen}");
}

// ---- M22: keys offered only where they work --------------------------------

/// The key grid of `command`'s table with one row `x`, at 160 columns.
fn grid_of(command: &str) -> String {
    let mut app = app("shop", false);
    open_with_cells(&mut app, command, &[("x", vec!["a"; 6])]);
    grid(&render_at(&mut app, 160, 24))
}

#[test]
fn events_namespaces_and_nodes_offer_no_kill_or_owner() {
    let events = grid_of(":events\n");
    for gone in ["kill", "owner", "events", "explain"] {
        assert!(!events.contains(gone), "events: {gone}: {events}");
    }
    for cmd in [":ns\n", ":no\n"] {
        let g = grid_of(cmd);
        assert!(!g.contains("kill") && !g.contains("owner"), "{cmd:?}: {g}");
    }
    insta::assert_snapshot!("events_grid", events);
}

#[test]
fn deployments_keep_owner_and_lose_kill_pods_keep_both() {
    let d = grid_of(":deploy\n");
    assert!(d.contains("owner") && !d.contains("kill"), "{d}");
    let p = grid_of(":po\n");
    assert!(p.contains("owner") && p.contains("kill"), "{p}");
}

#[test]
fn help_lists_kill_and_owner_only_where_the_grid_does() {
    let mut app = app("shop", false);
    open_with_cells(&mut app, ":deploy\n", &[("x", vec!["a"; 6])]);
    let flat = format!("{:?}", help::flat(&app));
    assert!(flat.contains("jump to the controller") && !flat.contains("^k"), "{flat}");
    open_with_cells(&mut app, ":ns\n", &[("x", vec!["a"; 6])]);
    let flat = format!("{:?}", help::flat(&app));
    assert!(!flat.contains("jump to the controller") && !flat.contains("^k"), "{flat}");
}

#[test]
fn the_scoped_namespace_is_marked_in_the_namespaces_table() {
    let mark_rows = |app: &mut App| {
        open_with_cells(app, ":ns\n", &[("shop", vec!["Active", "1d"]), ("kube-system", vec!["Active", "1d"])]);
        render(app)
    };
    let mut app = app("shop", false);
    let out = mark_rows(&mut app);
    let line = |s: &str, name: &str| s.lines().find(|l| l.contains(name)).unwrap().to_owned();
    assert!(line(&out, "shop").contains('●'), "{out}");
    assert!(!line(&out, "kube-system").contains('●'), "{out}");
    // All namespaces: none is current.
    let mut all = App::new(FakeCluster::info(), String::new(), false);
    all.start();
    let out = mark_rows(&mut all);
    assert!(out.lines().filter(|l| l.contains("Active")).all(|l| !l.contains('●')), "{out}");
}

#[test]
fn a_new_event_flashes_its_first_visible_cell_since_the_name_is_hidden() {
    let dark = theme::Palette::dark();
    let mut app = app("shop", false);
    let cells = |seen: &str| vec![seen.to_string(), "Warning".into(), "BackOff".into(), "pod/web-1".into(), "x".into()];
    open_with_cells(&mut app, ":events\n", &[("web-1.a", cells(&(T0 + 25 * 3600 - 60).to_string()))]);
    let id = top_id(&app);
    let mut rows = match app.top() {
        Some(View::Table(t)) => (0..t.model.total()).filter_map(|i| t.model.row(i).cloned()).collect::<Vec<_>>(),
        _ => panic!(),
    };
    rows.push(Arc::new(Row {
        key: "shop/web-1.b".into(),
        namespace: "shop".into(),
        name: "web-1.b".into(),
        cells: cells(&(T0 + 25 * 3600 - 3600).to_string()).into(),
        created: Some(T0),
        ..Row::default()
    }));
    app.update(AppEvent::Rows { view: id, rows, relist: false, at: std::time::Instant::now() });
    let buf = buffer_with(dark, &mut app);
    // The first visible cell (LAST SEEN) of the new row, and only of it.
    let (x, y) = find(&buf, "60m");
    assert_eq!(buf[(x, y)].fg, dark.changed);
    let (x, y) = find(&buf, "60s");
    assert_ne!(buf[(x, y)].fg, dark.changed);
}

#[test]
fn events_of_another_group_keep_their_name_and_their_keys() {
    let mut app = app("shop", false);
    open_with_cells(&mut app, ":events\n", &[("web-1.a", vec!["1111", "Warning", "BackOff", "pod/web-1", "x"])]);
    let Some(View::Table(t)) = app.top_mut() else { panic!() };
    t.kind.group = "events.k8s.io".into();
    let screen = render_at(&mut app, 160, 24);
    assert!(screen.contains("NAME") && screen.contains("web-1.a"), "{screen}");
    let g = grid(&screen);
    assert!(g.contains("owner") && g.contains("explain"), "{g}");
}

// ---- M23: describe in colour ----------------------------------------------

const CRASHY: &str = "\
Name:            crashy
Status:          CrashLoopBackOff
Containers:
  app:
    State:       Waiting (CrashLoopBackOff)
    Last state:  Terminated (Error, exit code 137)
    Ready:       false
    Restarts:    7
    Pull:        ImagePullBackOff
    Pull again:  ErrImagePull
    Killed:      OOMKilled
    Failed:      Error
    Up:          Running, started 60m ago
    Clean:       Terminated (Completed, exit code 0)
    Phase:       Failed
    Reason:      Evicted
    Config:      CreateContainerConfigError
    Image:       InvalidImageName
    Run:         ContainerCannotRun
    Init:        Init:CrashLoopBackOff
    Init fail:   Init:Error
Conditions:
  Ready                        True
  Running                      ok
  Ready                        False
  MemoryPressure       False    KubeletHasSufficientMemory
  DiskPressure         True     KubeletHasDiskPressure
  NetworkUnavailable   False    RouteCreated
  kubectl.kubernetes.io/restartedAt: 2026
Events:
  TYPE     REASON
  Warning  BackOff   Back-off restarting
  Normal   Started   Error True Running seen
";

fn describe_app() -> App {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "crashy", 45)]);
    let effects = press(&mut app, KeyCode::Char('d'));
    let crate::app::Effect::Fetch { view, .. } = effects[0] else { panic!() };
    app.update(AppEvent::Text { view, text: Ok(CRASHY.into()) });
    app
}

/// The fg of the cell where `text` starts, in a 100x30 frame.
fn describe_fg(app: &mut App, text: &str) -> Option<Color> {
    let buf = buffer_at(app, theme::Palette::dark(), 100, 60);
    let (x, y) = find(&buf, text);
    buf[(x, y)].fg.into()
}

/// The fg `at` columns into where `text` starts.
fn describe_fg_at(app: &mut App, text: &str, at: u16) -> Option<Color> {
    let buf = buffer_at(app, theme::Palette::dark(), 100, 60);
    let (x, y) = find(&buf, text);
    buf[(x + at, y)].fg.into()
}

#[test]
fn describe_colours_the_light_skin_too() {
    let light = theme::Palette::light();
    let mut app = describe_app();
    let buf = buffer_at(&mut app, light, 100, 60);
    let (x, y) = find(&buf, "Ready:       false");
    assert_eq!(buf[(x + 13, y)].fg, light.error);
    let (x, y) = find(&buf, "Ready                        True");
    assert_eq!(buf[(x + 29, y)].fg, light.ok);
}

#[test]
fn describe_colours_fields_states_and_warnings_without_changing_text() {
    let dark = theme::Palette::dark();
    let mut app = describe_app();
    let screen = render_at(&mut app, 100, 60);
    for line in CRASHY.lines() {
        assert!(screen.contains(line.trim_end()), "{line:?} changed in\n{screen}");
    }
    for key in ["Name:", "Status:", "State:", "Last state:", "kubectl.kubernetes.io/restartedAt:"] {
        assert_eq!(describe_fg(&mut app, key), Some(dark.accent), "{key}");
    }
    for bad in [
        "CrashLoopBackOff)",
        "Error,",
        "exit code 137",
        "False",
        "false",
        "ImagePullBackOff",
        "ErrImagePull",
        "OOMKilled",
    ] {
        assert_eq!(describe_fg(&mut app, bad), Some(dark.error), "{bad}");
    }
    assert_ne!(describe_fg(&mut app, "exit code 0"), Some(dark.error), "a zero exit code is not an error");
    for good in ["True", "Running,"] {
        assert_eq!(describe_fg(&mut app, good), Some(dark.ok), "{good}");
    }
    // A Conditions row: the type word is plain, the status carries the colour.
    assert_ne!(describe_fg(&mut app, "Ready                        False"), Some(dark.ok));
    assert_ne!(describe_fg(&mut app, "Ready                        False"), Some(dark.error));
    assert_eq!(describe_fg_at(&mut app, "Ready                        False", 29), Some(dark.error));
    // Free text is plain.
    for (row, at) in [("Error True Running", 0), ("Error True Running", 6), ("Error True Running", 11)] {
        let fg = describe_fg_at(&mut app, row, at);
        assert!(fg != Some(dark.error) && fg != Some(dark.ok), "{row} +{at}");
    }
    assert_eq!(describe_fg(&mut app, "Warning"), Some(dark.warn));
    assert_eq!(describe_fg(&mut app, "Back-off"), Some(dark.warn));
}

#[test]
fn describe_colours_more_trouble_words_and_init_prefixes() {
    let dark = theme::Palette::dark();
    let mut app = describe_app();
    for bad in [
        "Failed\n",
        "Evicted",
        "CreateContainerConfigError",
        "InvalidImageName",
        "ContainerCannotRun",
        "Init:CrashLoopBackOff",
        "Init:Error",
    ] {
        let bad = bad.trim_end();
        let bad = if bad == "Failed" { "Phase:       Failed" } else { bad };
        let at = if bad.starts_with("Phase") { 13 } else { 0 };
        assert_eq!(describe_fg_at(&mut app, bad, at), Some(dark.error), "{bad}");
    }
}

#[test]
fn describe_inverts_the_pressure_and_network_conditions() {
    let dark = theme::Palette::dark();
    let mut app = describe_app();
    // On a node a healthy `False` here is good, and `True` is trouble.
    let at = |app: &mut App, row: &str| describe_fg_at(app, row, 21);
    assert_eq!(at(&mut app, "MemoryPressure       False"), Some(dark.ok));
    assert_eq!(at(&mut app, "NetworkUnavailable   False"), Some(dark.ok));
    assert_eq!(at(&mut app, "DiskPressure         True"), Some(dark.error));
}

#[test]
fn the_describe_fixture_matches_real_pod_describe_output() {
    let pod: kube::api::DynamicObject = serde_json::from_value(serde_json::json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "crashy", "namespace": "shop"},
        "spec": {"containers": [{"name": "app", "image": "nginx:1.27"}]},
        "status": {"containerStatuses": [{"name": "app", "ready": false, "restartCount": 7, "image": "nginx",
            "imageID": "", "state": {"waiting": {"reason": "CrashLoopBackOff"}},
            "lastState": {"terminated": {"reason": "Error", "exitCode": 137}}}]}
    }))
    .unwrap();
    let real = crate::render::describe::render(&pod, &[], 0);
    for line in real.lines().skip_while(|l| *l != "Containers:").take_while(|l| !l.is_empty()) {
        if !line.contains("Image:") {
            assert!(CRASHY.lines().any(|l| l == line), "{line:?} drifted from CRASHY");
        }
    }
}

#[test]
fn a_search_match_in_a_coloured_describe_value_keeps_the_match_style() {
    let dark = theme::Palette::dark();
    let mut app = describe_app();
    keys(&mut app, "/OOMKilled\n");
    let buf = buffer_at(&mut app, dark, 100, 30);
    // Not the title, which echoes the search.
    let (x, y) = find(&buf, "Killed:      OOMKilled");
    let x = x + 13;
    assert_eq!(buf[(x, y)].bg, dark.accent, "the current match, not the error colour");
    assert_eq!(buf[(x, y)].fg, dark.on_accent);
    // A match across a key and its value, too.
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "/Last state:  Term\n");
    let buf = buffer_at(&mut app, dark, 100, 30);
    let (x, y) = find(&buf, "    Last state:");
    let x = x + 4;
    assert_eq!((buf[(x, y)].bg, buf[(x + 12, y)].bg), (dark.accent, dark.accent));
}

fn json_logs(lines: &[&str]) -> App {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let effects = press(&mut app, KeyCode::Char('l'));
    let crate::app::Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    let lines = lines.iter().map(|l| format!("2026-01-01T00:00:00.000000000Z {l}")).collect();
    app.update(AppEvent::LogLines { view, lines });
    app
}

const JSON_ERR: &str = r#"{"level":"error","msg":"boom","user":"a","n":3}"#;

#[test]
fn json_lines_are_pretty_printed_with_the_level_coloured() {
    let dark = theme::Palette::dark();
    let mut app =
        json_logs(&[JSON_ERR, r#"{"lvl":"warn","message":"slow","dur":1.5}"#, r#"{"severity":"info","msg":"ok"}"#]);
    let raw = render(&mut app);
    assert!(raw.contains(r#""level":"error""#) && !raw.contains("json"), "off by default: {raw}");
    keys(&mut app, "J");
    let screen = render(&mut app);
    assert!(screen.contains("ERROR boom user=a n=3"), "{screen}");
    assert!(screen.contains("WARN  slow dur=1.5"), "{screen}");
    assert!(screen.contains("INFO  ok"), "{screen}");
    assert!(screen.lines().nth(1).unwrap().contains("wrap json"), "json among the mode words: {screen}");
    let buf = buffer_with(dark, &mut app);
    let (x, y) = find(&buf, "ERROR");
    assert_eq!(buf[(x, y)].fg, theme::with(dark, || theme::error().fg.unwrap()));
    let (x, y) = find(&buf, "WARN");
    assert_eq!(buf[(x, y)].fg, dark.warn);
    keys(&mut app, "J");
    assert!(render(&mut app).contains(r#""level":"error""#));
}

#[test]
fn json_lines_drop_their_own_time_unless_timestamps_are_on() {
    let mut app =
        json_logs(&[r#"{"ts":"T-1","level":"info","msg":"hi","time":"T-2"}"#, r#"{"time":1700000000,"msg":"n"}"#]);
    keys(&mut app, "J");
    let screen = render(&mut app);
    assert!(screen.contains("INFO  hi") && !screen.contains("T-1"), "{screen}");
    keys(&mut app, "t");
    let screen = render(&mut app);
    assert!(screen.contains("2026-01-01T00:00:00.000000000Z T-1 INFO  hi time=T-2"), "{screen}");
    assert!(screen.contains("1700000000 n"), "{screen}");
}

#[test]
fn json_nested_values_are_compact_and_other_lines_stay_raw() {
    let mut app = json_logs(&[
        r#"{"msg":"m","obj":{"a":[1,2,{"b":null}]},"list":["x","y"]}"#,
        r#"["not","an","object"]"#,
        r#"{"msg":"truncated"#,
        "plain text",
        "{}",
    ]);
    keys(&mut app, "J");
    let screen = render_at(&mut app, 100, 14);
    assert!(screen.contains(r#"m obj={"a":[1,2,{"b":null}]} list=["x","y"]"#), "{screen}");
    for raw in [r#"["not","an","object"]"#, r#"{"msg":"truncated"#, "plain text", "{}"] {
        assert!(screen.contains(raw), "{raw} unchanged: {screen}");
    }
}

#[test]
fn json_filter_and_warn_plus_match_the_raw_line_and_agree_with_the_colour() {
    let mut app =
        json_logs(&[JSON_ERR, r#"{"level":"info","msg":"error budget fine"}"#, r#"{"level":"warn","msg":"w"}"#]);
    keys(&mut app, "J!");
    let screen = render_at(&mut app, 100, 12);
    assert!(screen.contains("ERROR boom") && screen.contains("WARN  w") && !screen.contains("INFO"), "{screen}");
    keys(&mut app, "/\"user\":\"a\"\n");
    let screen = render_at(&mut app, 100, 12);
    assert!(screen.contains("ERROR boom") && !screen.contains("WARN"), "the filter matched the raw JSON: {screen}");
}

#[test]
fn json_with_a_two_kilobyte_message_and_deep_nesting_draws() {
    let big = "x".repeat(2048);
    let deep = format!("{}1{}", "[".repeat(50), "]".repeat(50));
    let a = format!(r#"{{"level":"error","msg":"{big}","d":{deep}}}"#);
    let mut app = json_logs(&[&a]);
    keys(&mut app, "J");
    for w in ["w", ""] {
        keys(&mut app, w);
        let screen = render_at(&mut app, 60, 12);
        assert!(screen.contains("ERROR") && screen.contains("xxxxxxxx"), "{screen}");
    }
}

#[test]
fn the_grid_offers_j_json_in_logs() {
    let mut app = json_logs(&["a line"]);
    let g = grid(&render_at(&mut app, 120, 12));
    assert!(g.contains("<J> json"), "{g}");
}

fn set_usage(app: &mut App, usage: &[crate::cluster::Usage]) {
    match app.views.last_mut() {
        Some(View::Table(t)) => t.model.set_usage(Some(usage)),
        _ => panic!("no table on top"),
    }
}

fn use_of(ns: &str, name: &str, cpu_milli: u64, mem_bytes: u64) -> crate::cluster::Usage {
    crate::cluster::Usage { namespace: ns.into(), name: name.into(), cpu_milli, mem_bytes }
}

#[test]
fn pods_show_cpu_and_mem_between_node_and_age_and_dashes_before_the_first_sample() {
    let mut app = app("shop", false);
    pods(
        &mut app,
        &[("shop", "web-1", 3600), ("shop", "api-2", 7200), ("shop", "fresh-3", 60), ("shop", "big-4", 9000)],
    );
    let plain = render_at(&mut app, 120, 10);
    assert!(!plain.contains("CPU") && !plain.contains("MEM"), "no metrics, no columns:\n{plain}");
    set_usage(
        &mut app,
        &[
            use_of("shop", "web-1", 250, 128 << 20),
            use_of("shop", "api-2", 1250, 1536 << 20),
            use_of("shop", "big-4", 12_000, 20 << 30),
        ],
    );
    let screen = render_at(&mut app, 120, 12);
    insta::assert_snapshot!(screen);
}

#[test]
fn nodes_show_cpu_mem_and_their_shares() {
    let mut app = app("shop", false);
    keys(&mut app, ":no\n");
    let node = |name: &str, alloc| {
        Arc::new(Row {
            key: name.into(),
            name: name.into(),
            cells: vec![
                "Ready".into(),
                "worker".into(),
                "7".into(),
                "v1.35.0".into(),
                "172.18.0.2".into(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
                String::new(),
            ]
            .into(),
            allocatable: alloc,
            created: Some(T0),
            ..Row::default()
        })
    };
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    app.update(AppEvent::Rows {
        view: id,
        rows: vec![node("kind-worker", Some((4000, 8 << 30))), node("kind-worker2", None)],
        relist: true,
        at: std::time::Instant::now(),
    });
    set_usage(&mut app, &[use_of("", "kind-worker", 1000, 3 << 30), use_of("", "kind-worker2", 500, 1 << 30)]);
    insta::assert_snapshot!(render_at(&mut app, 120, 10));
}

#[test]
fn on_a_narrow_terminal_ip_and_node_give_way_before_cpu_and_mem() {
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 3600)]);
    set_usage(&mut app, &[use_of("shop", "web-1", 250, 128 << 20)]);
    let screen = render_at(&mut app, 80, 8);
    assert!(screen.contains("CPU") && screen.contains("MEM") && screen.contains("250m"), "{screen}");
    assert!(!screen.contains("NODE") && !screen.contains("10.0.0.0"), "optional columns go first:\n{screen}");
}

/// A pods table with `web-1` (init `install-otel`, regular `node-app`),
/// `l` on it, and each container's lines.
fn all_container_logs(otel: &[&str], node: &[&str]) -> App {
    use crate::app::LogEvent;
    use crate::model::container_choice::{ContainerInfo, ContainerKind};
    let mut app = app("shop", false);
    pods(&mut app, &[("shop", "web-1", 45)]);
    let info = |name: &str, kind| ContainerInfo { name: name.into(), kind, restarts: 0, last: None };
    let infos = vec![info("install-otel", ContainerKind::Init), info("node-app", ContainerKind::Regular)];
    if let Some(View::Table(t)) = app.views.last_mut() {
        let mut row = Row::clone(&t.model.rows()[0]);
        row.containers = infos.iter().map(|c| c.name.clone()).collect();
        row.container_info = infos.into();
        let id = t.id;
        app.update(AppEvent::Rows { view: id, rows: vec![Arc::new(row)], relist: true, at: std::time::Instant::now() });
    }
    let effects = press(&mut app, KeyCode::Char('l'));
    let crate::app::Effect::AllLogs { view, .. } = effects[0] else { panic!("{effects:?}") };
    let stamp = |at: &str, l: &&str| format!("2026-12-08T{at}.000000000Z {l}");
    let node: Vec<String> = node.iter().enumerate().map(|(i, l)| stamp(&format!("10:00:{i:02}"), l)).collect();
    let otel: Vec<String> = otel.iter().enumerate().map(|(i, l)| stamp(&format!("09:00:{i:02}"), l)).collect();
    app.update(AppEvent::ContainerLog { view, source: 1, event: LogEvent::Lines(node) });
    app.update(AppEvent::ContainerLog { view, source: 0, event: LogEvent::Lines(otel) });
    let how = " (Completed, code 0)".to_owned();
    app.update(AppEvent::ContainerLog { view, source: 0, event: LogEvent::Ended { error: None, how } });
    app
}

#[test]
fn all_container_logs_prefix_each_line_with_its_container_padded() {
    let mut app = all_container_logs(
        &["npm install @opentelemetry/auto", "added 212 packages in 9s"],
        &["listening on :8080", "GET /healthz 200", "GET /api/orders 200"],
    );
    let screen = render_at(&mut app, 120, 30);
    for want in [
        "install-otel  npm install @opentelemetry/auto",
        "install-otel  added 212 packages in 9s",
        "— install-otel exited (Completed, code 0) —",
        "node-app      listening on :8080",
        "node-app      GET /api/orders 200",
        "logs shop/web-1 · all containers",
    ] {
        assert!(screen.contains(want), "{want}\n{screen}");
    }
    assert!(!screen.contains("2026-12-08T"), "timestamps hidden by default: {screen}");
    let (otel, node) = (screen.find("added 212").unwrap(), screen.find("listening").unwrap());
    assert!(otel < node, "the init container's older lines first");
    insta::assert_snapshot!(screen);
    keys(&mut app, "t");
    let screen = render_at(&mut app, 120, 30);
    assert!(screen.contains("node-app      2026-12-08T10:00:00.000000000Z listening on :8080"), "{screen}");
}

#[test]
fn each_container_prefix_has_its_own_colour_on_dark_and_light() {
    for palette in [theme::Palette::dark(), theme::Palette::light(), theme::Palette::high_contrast()] {
        let mut app = all_container_logs(&["npm install"], &["listening"]);
        let buf = buffer_at(&mut app, palette, 120, 30);
        let (x, y) = find(&buf, "install-otel  npm");
        let otel = buf[(x, y)].fg;
        let (x, y) = find(&buf, "node-app      listening");
        let node = buf[(x, y)].fg;
        assert_ne!(otel, node, "{palette:?}");
        assert_eq!(otel, palette.containers[0]);
        assert_eq!(node, palette.containers[1]);
        // The message itself keeps the terminal's colour.
        let (x, y) = find(&buf, "listening");
        assert_eq!(buf[(x, y)].fg, Color::Reset);
    }
}

#[test]
fn a_single_container_log_has_no_prefix() {
    let mut app = app("shop", false);
    let view = open_logs_with(&mut app, 1);
    app.update(AppEvent::LogLines { view, lines: vec!["2026-01-01T00:00:01.000000000Z hello".into()] });
    let screen = render(&mut app);
    assert!(screen.contains("\"│line 0 ") && screen.contains("\"│hello "), "at the left edge: {screen}");
}

#[test]
fn json_lines_are_pretty_printed_after_the_prefix() {
    let mut app = all_container_logs(&[], &[r#"{"level":"error","msg":"boom","user":"a","n":3}"#]);
    keys(&mut app, "J");
    let screen = render_at(&mut app, 120, 30);
    assert!(screen.contains("node-app      ERROR boom user=a n=3"), "{screen}");
}

#[test]
fn c_shows_one_container_and_says_which() {
    let mut app = all_container_logs(&["npm install"], &["listening"]);
    keys(&mut app, "cc");
    let screen = render_at(&mut app, 120, 30);
    assert!(screen.contains("node-app      listening") && !screen.contains("npm install"), "{screen}");
    let title = screen.lines().find(|l| l.contains("╭ logs shop/web-1")).unwrap();
    assert!(title.contains("logs shop/web-1 · node-app (2 of 2) follow"), "{title}");
    assert!(!screen.contains("install-otel exited"), "c hides the other container's exit: {screen}");
    keys(&mut app, "c");
    let screen = render_at(&mut app, 120, 30);
    assert!(screen.contains("logs shop/web-1 · all containers follow"), "{screen}");
    assert!(screen.contains("│— install-otel exited (Completed, code 0) —"), "no prefix: {screen}");
    let g = grid(&screen);
    assert!(g.contains("<c> container"), "{g}");
}

#[test]
fn a_paused_view_does_not_move_for_a_hidden_container() {
    let mut app = all_container_logs(&[], &[]);
    let Some(View::Logs(l)) = app.views.last() else { panic!() };
    let view = l.id;
    let node: Vec<String> = (0..40).map(|i| format!("2026-12-08T10:00:{i:02}.000000000Z node {i}")).collect();
    app.update(AppEvent::ContainerLog { view, source: 1, event: crate::app::LogEvent::Lines(node) });
    keys(&mut app, "cc");
    render_at(&mut app, 120, 20);
    keys(&mut app, "k");
    let before = render_at(&mut app, 120, 20);
    let otel: Vec<String> = (0..5).map(|i| format!("2026-12-08T10:01:{i:02}.000000000Z otel {i}")).collect();
    app.update(AppEvent::ContainerLog { view, source: 0, event: crate::app::LogEvent::Lines(otel) });
    let after = render_at(&mut app, 120, 20);
    assert_eq!(before, after, "neither the lines nor the new-line count change");
}

#[test]
fn help_lists_c_in_logs() {
    let mut app = all_container_logs(&["npm install"], &["listening"]);
    keys(&mut app, "?");
    let screen = render_at(&mut app, 120, 70);
    assert!(screen.contains("all containers, or one"), "{screen}");
}

#[test]
fn log_lines_are_coloured_by_severity_on_every_skin() {
    for palette in [theme::Palette::dark(), theme::Palette::light(), theme::Palette::high_contrast()] {
        let mut app = all_container_logs(
            &["npm install"],
            &[
                "level=error msg=\"db down\"",
                "WARN disk almost full",
                "level=info msg=\"Database locked\" error=\"database is locked\"",
                "listening on :8080",
            ],
        );
        let buf = buffer_at(&mut app, palette, 120, 30);
        let fg = |text: &str| {
            let (x, y) = find(&buf, text);
            buf[(x, y)].fg
        };
        assert_eq!(fg("level=error"), palette.error, "{palette:?}");
        assert_eq!(fg("WARN disk"), palette.warn, "{palette:?}");
        assert_eq!(fg("level=info"), Color::Reset, "{palette:?}: the level decides, not the word");
        assert_eq!(fg("listening"), Color::Reset, "{palette:?}");
        // The prefix keeps the container's colour.
        let (x, y) = find(&buf, "node-app      level=error");
        assert_eq!(buf[(x, y)].fg, palette.containers[1], "{palette:?}");
        assert_eq!(fg("npm install"), Color::Reset, "{palette:?}");
    }
}

#[test]
fn every_wrapped_row_of_an_error_line_is_red() {
    let long = format!("level=error msg=\"{}\"", "boom ".repeat(30));
    let mut app = all_container_logs(&[], &[&long]);
    keys(&mut app, "w");
    let palette = theme::Palette::dark();
    let buf = buffer_at(&mut app, palette, 60, 20);
    let (_, y) = find(&buf, "level=error");
    let mut red_rows = 0;
    for row in y..y + 4 {
        // Past the border and the prefix.
        if (14..58).any(|x| buf[(x, row)].symbol() != " " && buf[(x, row)].fg == palette.error) {
            red_rows += 1;
        }
        assert!(
            (14..58).all(|x| buf[(x, row)].symbol() == " " || buf[(x, row)].fg == palette.error),
            "row {row} of the error line:\n{buf:?}"
        );
    }
    assert!(red_rows >= 3, "the line wraps over several rows: {red_rows}");
}

#[test]
fn no_key_logs_in_whatever_fails() {
    let mut a = app("default", false);
    let context = a.info.context.clone();
    a.update(AppEvent::CredentialsFailed {
        context,
        line: "AWS credentials expired or missing: run aws sso login --profile dev".into(),
        timed_out: false,
    });
    for width in [100, 60] {
        let screen = render_at(&mut a, width, 10);
        assert!(!screen.contains("<L>") && !screen.contains("log in"), "{screen}");
    }
    assert!(help_for(&a).iter().all(|(k, w)| *k != "L" && !w.contains("log in")));
}

#[test]
fn a_credential_failure_shows_its_line_and_the_header_cant_connect_until_it_works() {
    let mut a = app("default", false);
    a.server_version = ServerVersion::Known("v1.35.0".into());
    let context = a.info.context.clone();
    let line = "AWS credentials expired or missing: run aws sso login --profile dev-admin";
    a.update(AppEvent::CredentialsFailed { context: context.clone(), line: line.into(), timed_out: false });
    let screen = render(&mut a);
    insta::assert_snapshot!(screen);
    let header = screen.lines().next().unwrap().to_owned();
    assert!(header.contains("✗ can't connect"), "{header}");
    let row = screen.lines().position(|l| l.contains(line)).expect("the line shows");
    assert!(screen.lines().nth(row).unwrap().contains(&format!("✗ {line}")), "{screen}");
    // In the error colour.
    let mut term = Terminal::new(TestBackend::new(100, 10)).unwrap();
    term.draw(|f| draw(f, &mut a)).unwrap();
    let buf = term.backend().buffer().clone();
    let x = (0..100).find(|&x| buf[(x, row as u16)].symbol() == "A").unwrap();
    assert_eq!(buf[(x, row as u16)].fg, theme::error().fg.unwrap());
    // A flash doesn't hide it.
    a.flash_info("copied");
    let screen = render(&mut a);
    assert!(screen.contains(line) && screen.contains("copied"), "{screen}");
    // Every watch failing with it reads as nothing else.
    let id = match a.top() {
        Some(View::Table(t)) => t.id,
        _ => panic!(),
    };
    let health = WatchHealth::Reconnecting { since: a.now - 3, error: "aws: expired".into(), unreachable: true };
    a.update(AppEvent::WatchHealth { view: id, health });
    assert!(render(&mut a).lines().next().unwrap().contains("✗ can't connect"));
    // Narrow: the header shrinks, but says so.
    let narrow = render_at(&mut a, 34, 10);
    assert!(narrow.lines().next().unwrap().contains('✗'), "{narrow}");
    // It works: the line goes, and it says so.
    a.update(AppEvent::CredentialsWork);
    let screen = render(&mut a);
    assert!(!screen.contains(line) && !screen.lines().next().unwrap().contains("can't connect"), "{screen}");
    assert!(screen.contains(&format!("✓ connected to {context}")), "{screen}");
    // Another context's failure isn't this one's.
    a.update(AppEvent::CredentialsFailed {
        context: "eks".into(),
        line: "credentials: aws: expired".into(),
        timed_out: false,
    });
    assert!(!render(&mut a).contains("credentials: aws: expired"));
}

/// An app on the `argo` kinds, showing `:<name>` with `objects` projected by
/// the kind's own columns.
fn argo_table(name: &str, objects: &[serde_json::Value]) -> App {
    let kind = |k: &str, plural: &str| crate::model::registry::ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: k.into(),
        plural: plural.into(),
        singular: k.to_lowercase(),
        short_names: Vec::new(),
        namespaced: true,
        verbs: vec!["list".into(), "watch".into(), "get".into()],
    };
    let mut kinds = crate::model::registry::Registry::builtin().kinds().to_vec();
    kinds.push(kind("Application", "applications"));
    kinds.push(kind("Rollout", "rollouts"));
    let mut app = app("all", false);
    app.update(AppEvent::Discovered { kinds, fresh: true });
    keys(&mut app, &format!(":{name}\n"));
    let (id, cols) = match app.top() {
        Some(View::Table(t)) => (t.id, t.model.columns.clone()),
        _ => panic!(),
    };
    let rows = objects.iter().map(|o| Arc::new(cols.project(&serde_json::from_value(o.clone()).unwrap()))).collect();
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
    app
}

fn argo_app(name: &str, sync: &str, health: &str, op: Option<(&str, &str)>, msg: Option<&str>) -> serde_json::Value {
    let mut status = serde_json::json!({
        "health": {"status": health},
        "sync": {"status": sync, "revision": "8088f4c0d970abb09e250248cc97e35623447cb5"}
    });
    if let Some((phase, at)) = op {
        status["operationState"] = serde_json::json!({"phase": phase, "finishedAt": at, "message": msg.unwrap_or("")});
    }
    serde_json::json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": name, "namespace": "argocd", "uid": name},
        "spec": {"syncPolicy": {"automated": {"prune": true}}},
        "status": status
    })
}

#[test]
fn applications_table() {
    let mut apps = vec![
        argo_app("ok-guestbook", "Synced", "Healthy", Some(("Succeeded", "2025-12-31T23:30:00Z")), None),
        argo_app("degraded", "Synced", "Degraded", Some(("Succeeded", "2025-12-31T00:00:00Z")), None),
        argo_app("out-of-sync", "OutOfSync", "Healthy", None, None),
        argo_app(
            "sync-failed",
            "OutOfSync",
            "Missing",
            Some(("Failed", "2025-12-31T23:59:00Z")),
            Some("one or more objects failed to apply"),
        ),
    ];
    // Synced and Healthy, but the latest operation failed.
    apps.push(argo_app(
        "retry-failed",
        "Synced",
        "Healthy",
        Some(("Failed", "2025-12-31T22:00:00Z")),
        Some("hook failed"),
    ));
    let mut app = argo_table("applications", &apps);
    insta::assert_snapshot!(render_at(&mut app, 160, 20));
}

#[test]
fn rollouts_table() {
    let rollout = |name: &str, spec: serde_json::Value, status: serde_json::Value| {
        serde_json::json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
            "metadata": {"name": name, "namespace": "rollouts", "uid": name}, "spec": spec, "status": status})
    };
    let steps = serde_json::json!({"replicas": 2, "strategy": {"canary": {"steps": [
        {"setWeight": 50}, {"pause": {}}, {"setWeight": 100}]}}});
    let mut app = argo_table(
        "rollouts",
        &[
            rollout(
                "canary-paused",
                steps.clone(),
                serde_json::json!({"availableReplicas": 2, "currentStepIndex": 1, "message": "CanaryPauseStep",
                    "phase": "Paused", "replicas": 2, "updatedReplicas": 1}),
            ),
            rollout(
                "canary-aborted",
                steps,
                serde_json::json!({"abort": true, "availableReplicas": 2, "currentStepIndex": 0, "phase": "Degraded",
                    "replicas": 2, "message": "RolloutAborted: Metric \"always-fail\" assessed Failed"}),
            ),
            rollout(
                "blue-green",
                serde_json::json!({"replicas": 3, "strategy": {"blueGreen": {}}}),
                serde_json::json!({"availableReplicas": 3, "phase": "Healthy", "replicas": 3, "updatedReplicas": 3}),
            ),
        ],
    );
    insta::assert_snapshot!(render_at(&mut app, 160, 20));
}

#[test]
fn an_applications_resources() {
    // The dev cluster's `degraded`, `sync-failed` and `out-of-sync` resources, in one app.
    let resources = serde_json::json!([
        {"health":{"status":"Healthy"},"kind":"Service","name":"sync-failed-helm-guestbook","namespace":"sync-failed","status":"Synced","version":"v1"},
        {"group":"apps","health":{"status":"Missing"},"kind":"Deployment","name":"sync-failed-helm-guestbook","namespace":"sync-failed","status":"OutOfSync","version":"v1"},
        {"health":{"status":"Healthy"},"kind":"Service","name":"kustomize-guestbook-ui","namespace":"degraded","status":"Synced","version":"v1"},
        {"group":"apps","health":{"message":"Deployment \"kustomize-guestbook-ui\" exceeded its progress deadline","status":"Degraded"},"kind":"Deployment","name":"kustomize-guestbook-ui","namespace":"degraded","status":"Synced","version":"v1"},
        {"group":"apps","health":{"status":"Healthy"},"kind":"Deployment","name":"guestbook-ui","namespace":"out-of-sync","status":"OutOfSync","version":"v1"},
        {"group":"argoproj.io","kind":"Application","name":"example.guestbook","namespace":"argocd","status":"Synced","version":"v1alpha1"},
        {"group":"rbac.authorization.k8s.io","kind":"ClusterRole","name":"guestbook-reader","status":"Synced","version":"v1"}
    ]);
    let mut obj = argo_app("broken", "OutOfSync", "Degraded", None, None);
    obj["status"]["resources"] = resources;
    let mut app = argo_table("applications", std::slice::from_ref(&obj));
    keys(&mut app, "\n");
    let (id, cols) = match app.top() {
        Some(View::Table(t)) => (t.id, t.model.columns.clone()),
        _ => panic!(),
    };
    let rows = cols.rows(&serde_json::from_value(obj).unwrap()).into_iter().map(Arc::new).collect();
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
    insta::assert_snapshot!(render_at(&mut app, 160, 20));
}

#[test]
fn an_applications_change_keys_are_refresh_sync_and_terminate_in_red() {
    let apps = [argo_app("out-of-sync", "OutOfSync", "Healthy", None, None)];
    let app = argo_table("applications", &apps);
    let change: Vec<(String, String, bool)> = key_grid(&app).groups[2]
        .iter()
        .flat_map(|c| &c.cells)
        .map(|h| (h.key.clone(), h.what.clone(), h.write))
        .collect();
    for (k, what) in [("r", "refresh"), ("s", "sync"), ("t", "terminate")] {
        assert!(change.contains(&(k.into(), what.into(), true)), "<{k}> {what}: {change:?}");
    }
    let help = help::flat(&app);
    for (k, word) in [("r", "refresh"), ("R", "hard refresh"), ("s", "sync"), ("t", "stop")] {
        assert!(help.iter().any(|(hk, d)| *hk == k && d.contains(word)), "<{k}> {word}: {help:?}");
    }
    let mut ro = argo_table("applications", &apps);
    ro.readonly = true;
    let hints: Vec<String> = key_grid(&ro).hints().map(|h| h.what.clone()).collect();
    for what in ["refresh", "sync", "terminate"] {
        assert!(!hints.iter().any(|h| h == what), "read-only: {hints:?}");
    }
    assert!(!help::flat(&ro).iter().any(|(_, d)| d.contains("sync")), "read-only help");
}

#[test]
fn an_applications_table_and_explain_keys_are_in_help() {
    // As every_key_in_the_grid_is_in_help_with_its_meaning, for Argo's keys.
    let apps = [argo_app("out-of-sync", "OutOfSync", "Healthy", None, None)];
    let mut app = argo_table("applications", &apps);
    for view in ["table", "explain"] {
        let help = help::flat(&app);
        for h in key_grid(&app).hints().filter(|h| ["refresh", "sync", "terminate"].contains(&h.what.as_str())) {
            let word = if h.what == "terminate" { "stop" } else { h.what.as_str() };
            assert!(
                help.iter().any(|(k, d)| *k == h.key && d.contains(word)),
                "{view}: <{}> {}: {help:?}",
                h.key,
                h.what
            );
        }
        keys(&mut app, "X");
    }
    assert!(key_grid(&app).hints().any(|h| h.what == "sync" && h.write), "explain of an app offers sync");
    assert!(!key_grid(&app).hints().any(|h| h.key == "r" && !h.write), "r is the app's refresh");
    // Read-only, `r` is the report's again, hint and help.
    app.readonly = true;
    assert!(key_grid(&app).hints().any(|h| h.key == "r" && h.what == "refresh" && !h.write));
    assert!(help::flat(&app).contains(&("r", "refresh the report")));
}

#[test]
fn an_applications_table_read_only() {
    let apps = [argo_app("out-of-sync", "OutOfSync", "Healthy", None, None)];
    let mut ro = argo_table("applications", &apps);
    ro.readonly = true;
    insta::assert_snapshot!(render_at(&mut ro, 160, 8));
}

/// A canary paused at a step, as `:rollouts` lists it.
fn canary_rollout() -> serde_json::Value {
    serde_json::json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "canary-demo", "namespace": "shop", "uid": "canary-demo"},
        "spec": {"replicas": 2, "strategy": {"canary": {"steps": [{"setWeight": 50}, {"pause": {}}]}}},
        "status": {"currentStepIndex": 1, "phase": "Paused", "message": "CanaryPauseStep", "replicas": 2,
            "pauseConditions": [{"reason": "CanaryPauseStep"}]}})
}

/// The keys the grid offers that change something: key, word, and whether
/// they write (read-only, none are offered).
fn change_keys(app: &App) -> Vec<(String, String, bool)> {
    key_grid(app).hints().filter(|h| h.write).map(|h| (h.key.clone(), h.what.clone(), h.write)).collect()
}

const ROLLOUT_KEYS: [(&str, &str); 4] = [("p", "promote"), ("^p", "full promote"), ("a", "abort"), ("r", "retry")];

fn offers_rollout_keys(app: &App) -> bool {
    let change = change_keys(app);
    let help = help::flat(app);
    let all = ROLLOUT_KEYS.iter().all(|(k, what)| {
        change.contains(&((*k).into(), (*what).into(), true)) && help.iter().any(|(hk, d)| hk == k && d.contains(what))
    });
    let any = ROLLOUT_KEYS.iter().any(|(k, what)| {
        change.iter().any(|(ck, cw, _)| ck == k && cw == what) || help.iter().any(|(hk, d)| hk == k && d.contains(what))
    });
    assert_eq!(all, any, "all of them or none: {change:?} {help:?}");
    all
}

#[test]
fn a_rollouts_table_and_explain_offer_promote_full_promote_abort_and_retry() {
    let mut app = argo_table("rollouts", &[canary_rollout()]);
    assert!(offers_rollout_keys(&app), "table");
    keys(&mut app, "X");
    assert!(offers_rollout_keys(&app), "explain");
    assert!(!key_grid(&app).hints().any(|h| h.key == "r" && !h.write), "r is the Rollout's retry");
    // Read-only: none of them, and `r` is the report's again.
    app.readonly = true;
    assert!(!offers_rollout_keys(&app));
    assert!(key_grid(&app).hints().any(|h| h.key == "r" && h.what == "refresh" && !h.write));
    assert!(help::flat(&app).contains(&("r", "refresh the report")));
    let mut ro = argo_table("rollouts", &[canary_rollout()]);
    ro.readonly = true;
    assert!(!offers_rollout_keys(&ro));
    // Other kinds: none.
    let apps = [argo_app("out-of-sync", "OutOfSync", "Healthy", None, None)];
    assert!(!offers_rollout_keys(&argo_table("applications", &apps)));
    let mut pods = argo_table("pods", &[]);
    assert!(!offers_rollout_keys(&pods));
    keys(&mut pods, ":deploy\n");
    assert!(!offers_rollout_keys(&pods));
}

/// `shop`'s resources: a Service and the Rollout `canary-demo`, which the
/// cursor is on.
fn shop_with_a_rollout(readonly: bool) -> App {
    let resources = serde_json::json!([
        {"health":{"status":"Healthy"},"kind":"Service","name":"canary-demo","namespace":"shop","status":"Synced","version":"v1"},
        {"group":"argoproj.io","health":{"status":"Suspended","message":"CanaryPauseStep"},"kind":"Rollout","name":"canary-demo","namespace":"shop","status":"Synced","version":"v1alpha1"}
    ]);
    let mut obj = argo_app("shop", "Synced", "Suspended", None, None);
    obj["status"]["resources"] = resources;
    let mut app = argo_table("applications", std::slice::from_ref(&obj));
    app.readonly = readonly;
    keys(&mut app, "\n");
    let (id, cols) = match app.top() {
        Some(View::Table(t)) => (t.id, t.model.columns.clone()),
        _ => panic!(),
    };
    let rows = cols.rows(&serde_json::from_value(obj).unwrap()).into_iter().map(Arc::new).collect();
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
    app
}

#[test]
fn an_apps_resources_offer_the_rollout_keys_on_a_rollouts_row_only() {
    let mut app = shop_with_a_rollout(false);
    assert!(offers_rollout_keys(&app), "on the Rollout");
    insta::assert_snapshot!(render_at(&mut app, 160, 8));
    keys(&mut app, "j");
    assert!(!offers_rollout_keys(&app), "on the Service");
    assert!(change_keys(&app).is_empty(), "{:?}", change_keys(&app));
    assert!(!offers_rollout_keys(&shop_with_a_rollout(true)), "read-only");
}

/// The user's `microservice-a`: three deploys, the newest a re-sync.
fn microservice_a() -> serde_json::Value {
    let entry = |id: i64, rev: &str, at: &str, by: serde_json::Value| {
        serde_json::json!({"id": id, "revision": rev, "deployStartedAt": format!("{at}:00Z"),
            "deployedAt": format!("{at}:13Z"), "initiatedBy": by,
            "source": {"repoURL": "https://github.com/acme/kind-gitops-cluster.git",
                "path": "applications/microservices/microservice-a", "targetRevision": "HEAD"}})
    };
    let mut obj = argo_app("microservice-a", "Synced", "Healthy", None, None);
    obj["status"]["history"] = serde_json::json!([
        entry(
            0,
            "3b2c1d0e9f8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c",
            "2026-01-01T22:00",
            serde_json::json!({"username": "alice"})
        ),
        entry(
            1,
            "75e500a45dccde4f55b79a64e222e0eda9cf155e",
            "2026-01-02T00:47",
            serde_json::json!({"automated": true})
        ),
        entry(
            2,
            "75e500a45dccde4f55b79a64e222e0eda9cf155e",
            "2026-01-02T00:58",
            serde_json::json!({"automated": true})
        )
    ]);
    obj
}

/// The rows the table on top makes of `obj`, as its watch would.
fn watched(app: &mut App, obj: &serde_json::Value) {
    let (id, cols) = match app.top() {
        Some(View::Table(t)) => (t.id, t.model.columns.clone()),
        _ => panic!(),
    };
    let rows = cols.rows(&serde_json::from_value(obj.clone()).unwrap()).into_iter().map(Arc::new).collect();
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
}

#[test]
fn an_applications_history() {
    let obj = microservice_a();
    let mut app = argo_table("applications", std::slice::from_ref(&obj));
    keys(&mut app, "h");
    watched(&mut app, &obj);
    insta::assert_snapshot!(render_at(&mut app, 160, 10));
}

#[test]
fn an_application_without_history_says_so() {
    let obj = argo_app("fresh", "OutOfSync", "Missing", None, None);
    let mut app = argo_table("applications", std::slice::from_ref(&obj));
    keys(&mut app, "h");
    watched(&mut app, &obj);
    assert!(render_at(&mut app, 120, 10).contains("no deploys recorded yet"), "{}", render_at(&mut app, 120, 10));
}

/// The grid's hint for `key`, if it offers one.
fn grid_hint(app: &App, key: &str) -> Option<String> {
    key_grid(app).hints().find(|h| h.key == key).map(|h| h.what.clone())
}

#[test]
fn h_history_is_offered_on_applications_and_c_big_c_in_the_history() {
    let obj = microservice_a();
    for readonly in [false, true] {
        let mut app = argo_table("applications", std::slice::from_ref(&obj));
        app.readonly = readonly;
        assert_eq!(grid_hint(&app, "h").as_deref(), Some("history"), "table, ro: {readonly}");
        keys(&mut app, "\n");
        watched(&mut app, &obj);
        assert_eq!(grid_hint(&app, "h").as_deref(), Some("history"), "resources");
        keys(&mut app, "h");
        watched(&mut app, &obj);
        assert_eq!(grid_hint(&app, "c").as_deref(), Some("compare link"));
        assert_eq!(grid_hint(&app, "C").as_deref(), Some("commit link"));
        for k in ["h", "y", "d", "X", "l", "e", "s", "^d", "space"] {
            assert_eq!(grid_hint(&app, k), None, "history: {k}");
        }
        let help = help::flat(&app);
        assert!(help.iter().any(|(k, d)| *k == "c" && d.contains("compare link")), "{help:?}");
        assert!(help.iter().any(|(k, d)| *k == "C" && d.contains("commit link")), "{help:?}");
        let mut app = argo_table("applications", std::slice::from_ref(&obj));
        app.readonly = readonly;
        keys(&mut app, "X");
        assert_eq!(grid_hint(&app, "h").as_deref(), Some("history"), "explain");
    }
    let mut pods = argo_table("pods", &[]);
    assert_eq!(grid_hint(&pods, "h"), None);
    assert!(!help::flat(&pods).iter().any(|(k, _)| *k == "h"));
    keys(&mut pods, ":rollouts\n");
    assert_eq!(grid_hint(&pods, "h").as_deref(), Some("history"), "a workload's");
}

#[test]
fn the_current_deploy_is_marked_only_when_it_is_the_synced_revision() {
    // microservice_a's sync.revision (argo_app's) is 8088f4c, none of its deploys.
    let mut obj = microservice_a();
    let lead = |app: &mut App| render_at(app, 120, 8).lines().nth(3).unwrap().chars().take(4).collect::<String>();
    let mut app = argo_table("applications", std::slice::from_ref(&obj));
    keys(&mut app, "h");
    watched(&mut app, &obj);
    assert!(!lead(&mut app).contains('◆'), "{}", render_at(&mut app, 120, 8));
    obj["status"]["sync"]["revision"] = serde_json::json!("75e500a45dccde4f55b79a64e222e0eda9cf155e");
    watched(&mut app, &obj);
    assert!(lead(&mut app).contains('◆'), "{}", render_at(&mut app, 120, 8));
    let second = render_at(&mut app, 120, 8).lines().nth(4).unwrap().chars().take(4).collect::<String>();
    assert!(!second.contains('◆'), "only the newest");
}

// ---- a workload's and a Helm release's history -------------------------------

/// The user's `microservice-a`: a Rollout mid-canary.
fn microservice_a_rollout() -> serde_json::Value {
    serde_json::json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "microservice-a", "namespace": "apps", "uid": "ro-a"},
        "spec": {"selector": {"matchLabels": {"app": "microservice-a"}}, "strategy": {"canary": {"steps": [{"setWeight": 20}, {"pause": {}}]}}},
        "status": {"stableRS": "6d4f8b9c7", "currentPodHash": "5c9d7f6b8", "phase": "Paused"}
    })
}

/// Rows on the table on top, as its feed would send them.
fn rows_on_top(app: &mut App, rows: Vec<crate::model::row::RowRef>) {
    app.update(AppEvent::Rows { view: top_id(app), rows, relist: true, at: std::time::Instant::now() });
}

/// `:rollouts`, `h` on microservice-a: its canary, stable and old revisions.
fn rollout_history() -> App {
    use crate::model::revisions::{Revision, WorkloadKind, revision_rows};
    let mut app = argo_table("rollouts", &[microservice_a_rollout()]);
    keys(&mut app, "h");
    let rev = |revision: i64, ago: i64, images: &[&str], pods: (i64, i64), state: &'static str| Revision {
        revision,
        created: Some(T0 + 25 * 3600 - ago),
        images: images.iter().map(|s| s.to_string()).collect(),
        pods: Some(pods),
        state,
        current: state == "stable",
    };
    let revs = [
        rev(5, 720, &["ghcr.io/acme/microservice-a:1.4.0"], (1, 1), "canary"),
        rev(4, 3 * 86400, &["ghcr.io/acme/microservice-a:1.3.2", "envoy:1.30"], (4, 4), "stable"),
        rev(3, 6 * 86400, &["ghcr.io/acme/microservice-a:1.3.1"], (0, 0), "old"),
    ];
    rows_on_top(&mut app, revision_rows(WorkloadKind::Rollout, &revs));
    app
}

#[test]
fn a_rollouts_history() {
    let mut app = rollout_history();
    insta::assert_snapshot!(render_at(&mut app, 120, 10));
}

/// Release rows: `web` decoded, `broken` not (no chart, no time).
fn helm_releases() -> App {
    let mut app = argo_table("pods", &[]);
    keys(&mut app, ":helm -A\n");
    let row = |ns: &str, name: &str, cells: [&str; 5], health| {
        Arc::new(Row {
            key: format!("{ns}/{name}"),
            namespace: ns.into(),
            name: name.into(),
            cells: cells.map(str::to_owned).to_vec().into(),
            health,
            ..Row::default()
        })
    };
    let at = (T0 + 25 * 3600 - 300).to_string();
    rows_on_top(
        &mut app,
        vec![
            row("shop", "broken", ["1", "deployed", "-", "-", "-"], Health::Ok),
            row("shop", "web", ["3", "failed", "web-1.3.0", "1.27.3", &at], Health::Error),
        ],
    );
    app
}

fn release_revisions() -> Vec<crate::model::row::RowRef> {
    let row = |v: &str, ago: i64, status: &str, description: &str, health| {
        Arc::new(Row {
            key: v.into(),
            namespace: "shop".into(),
            name: v.into(),
            cells: vec![
                v.into(),
                (T0 + 25 * 3600 - ago).to_string(),
                status.into(),
                format!("web-1.{v}.0"),
                "1.27.3".into(),
                description.into(),
            ]
            .into(),
            health,
            current: status == "deployed",
            record: Some(Box::new(crate::model::helm::RecordRef {
                secret: true,
                name: format!("sh.helm.release.v1.web.v{v}"),
            })),
            ..Row::default()
        })
    };
    vec![
        row("3", 300, "failed", "Upgrade \"web\" failed: context deadline exceeded", Health::Error),
        row("2", 3600, "deployed", "Upgrade complete", Health::Ok),
        row("1", 7200, "superseded", "Install complete", Health::Ok),
    ]
}

#[test]
fn helm_releases_and_a_releases_history() {
    let mut app = helm_releases();
    let screen = render_at(&mut app, 120, 9);
    assert!(!screen.contains("<none>"), "an unknown time is a dash: {screen}");
    insta::assert_snapshot!("helm_releases", screen);
    keys(&mut app, "j\n");
    rows_on_top(&mut app, release_revisions());
    insta::assert_snapshot!("helm_release_history", render_at(&mut app, 120, 9));
}

#[test]
fn h_history_is_offered_on_workloads_and_their_explain_and_c_in_their_history() {
    for plural in ["deployments", "statefulsets", "daemonsets", "rollouts"] {
        let mut app = argo_table(plural, &[]);
        assert_eq!(grid_hint(&app, "h").as_deref(), Some("history"), "{plural}");
        assert!(help::flat(&app).iter().any(|(k, d)| *k == "h" && d.contains("revisions")), "{plural}");
        app.readonly = true;
        assert_eq!(grid_hint(&app, "h").as_deref(), Some("history"), "{plural} read-only");
    }
    for plural in ["replicasets", "jobs", "services"] {
        let app = argo_table(plural, &[]);
        assert_eq!(grid_hint(&app, "h"), None, "{plural}");
    }
    let mut app = rollout_history();
    assert_eq!(grid_hint(&app, "c").as_deref(), Some("copy images"));
    for k in ["h", "y", "d", "X", "l", "e", "s", "^d", "space", "enter", "p", "a"] {
        assert_eq!(grid_hint(&app, k), None, "history: {k}");
    }
    press(&mut app, KeyCode::Esc);
    keys(&mut app, "X");
    assert_eq!(grid_hint(&app, "h").as_deref(), Some("history"), "explain");
    let mut helm = helm_releases();
    assert_eq!(grid_hint(&helm, "enter").as_deref(), Some("history"));
    assert_eq!(grid_hint(&helm, "h").as_deref(), Some("history"));
    for k in ["y", "d", "X", "l", "e", "s", "^d", "space"] {
        assert_eq!(grid_hint(&helm, k), None, ":helm: {k}");
    }
    keys(&mut helm, "\n");
    assert_eq!(grid_hint(&helm, "c").as_deref(), Some("copy revision"));
    assert_eq!(grid_hint(&helm, "enter"), None);
}

const HELM_SECRET: &str = "s3cr3t-value";

/// Web's `revision`, decoded from its record: the secret in the user's
/// values, the manifest's Secret and the notes.
fn release_detail(revision: i64, tag: &str) -> crate::model::helm::ReleaseDetail {
    use base64::Engine;
    let release = serde_json::json!({
        "name": "web", "namespace": "shop", "version": revision,
        "info": {"status": "deployed", "notes": format!("Visit http://web.local\nPassword: {HELM_SECRET}")},
        "chart": {"values": {"image": {"repository": "nginx", "tag": "1.0"}, "replicas": 1}},
        "config": {"image": {"tag": tag}, "db": {"password": HELM_SECRET}},
        "manifest": format!(
            "---\n# Source: web/templates/secret.yaml\napiVersion: v1\nkind: Secret\nmetadata:\n  name: db\n  namespace: shop\n\
             stringData:\n  password: {HELM_SECRET}\n---\n# Source: web/templates/cm.yaml\napiVersion: v1\nkind: ConfigMap\n\
             metadata:\n  name: web\n  namespace: shop\ndata:\n  tag: \"{tag}\"\n"
        ),
    });
    let record: kube::core::DynamicObject = serde_json::from_value(serde_json::json!({
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": format!("sh.helm.release.v1.web.v{revision}"), "namespace": "shop",
            "labels": {"owner": "helm", "name": "web", "version": revision.to_string()}},
        "data": {"release": base64::engine::general_purpose::STANDARD.encode(release.to_string())},
    }))
    .unwrap();
    crate::model::helm::decode_detail(&record).unwrap()
}

/// `:helm`, web's history, then `k` on its newest revision, read.
fn helm_doc(k: &str) -> App {
    let mut app = helm_releases();
    keys(&mut app, "j\n");
    rows_on_top(&mut app, release_revisions());
    let effects = press(&mut app, KeyCode::Char(k.chars().next().unwrap()));
    let [crate::app::Effect::FetchRelease { view, records }] = &effects[..] else { panic!("{effects:?}") };
    let details = match records.len() {
        1 => vec![release_detail(3, "1.1")],
        _ => vec![release_detail(2, "1.0"), release_detail(3, "1.1")],
    };
    app.update(AppEvent::Release { view: *view, details: Ok(details) });
    app
}

#[test]
fn a_releases_history_offers_m_n_v_d_and_marks() {
    let mut app = helm_releases();
    keys(&mut app, "j\n");
    rows_on_top(&mut app, release_revisions());
    for (k, what) in [("m", "manifest"), ("n", "notes"), ("v", "values"), ("D", "compare"), ("space", "mark")] {
        assert_eq!(grid_hint(&app, k).as_deref(), Some(what), "{k}");
    }
    for k in ["m", "n", "v", "D", "space"] {
        assert!(help::flat(&app).iter().any(|(hk, _)| hk.split_whitespace().any(|t| t == k)), "{k}");
    }
    // Two marked: shown as marked.
    keys(&mut app, " j ");
    let screen = render_at(&mut app, 120, 10);
    assert!(screen.contains("[2 marked]"), "{screen}");
    // The deployed revision's lead is `◆`; a mark is `●`, in the gutter.
    let row = |rev: &str| {
        screen.lines().find(|l| l.contains(&format!("  {rev}  "))).unwrap().trim_start_matches('"').to_owned()
    };
    assert!(row("3").starts_with("│●") && !row("3").contains('◆'), "{screen}");
    assert!(row("2").starts_with("│  ◆") && !row("2").contains('●'), "{screen}");
    assert!(row("1").starts_with("▌●"), "{screen}");
    insta::assert_snapshot!("helm_release_history_marked", screen);
}

#[test]
fn a_helm_document_offers_x_r_and_in_values_a() {
    for k in ["m", "n", "v", "D"] {
        for readonly in [false, true] {
            let mut app = helm_doc(k);
            app.readonly = readonly;
            assert_eq!(grid_hint(&app, "x").as_deref(), Some("reveal"), "{k}");
            assert_eq!(grid_hint(&app, "r").as_deref(), Some("re-read"), "{k}");
            assert_eq!(grid_hint(&app, "e"), None, "{k}: nothing to edit");
            let a = grid_hint(&app, "a");
            assert_eq!(a.as_deref(), (k == "v").then_some("computed"), "{k}");
            let help = help::flat(&app);
            assert!(help.iter().any(|(hk, d)| *hk == "x" && d.contains("reveal")), "{k}: {help:?}");
            assert_eq!(help.iter().any(|(hk, _)| *hk == "a"), k == "v", "{k}: {help:?}");
            assert!(!help.iter().any(|(hk, _)| *hk == "e"), "{k}: {help:?}");
        }
    }
    let mut app = helm_doc("v");
    keys(&mut app, "a");
    assert_eq!(grid_hint(&app, "a").as_deref(), Some("user"));
}

#[test]
fn helm_documents_are_drawn_masked() {
    for (k, name) in [("m", "helm_manifest"), ("n", "helm_notes"), ("v", "helm_values"), ("D", "helm_compare")] {
        let mut app = helm_doc(k);
        let screen = render_at(&mut app, 100, 20);
        assert!(!screen.contains(HELM_SECRET), "{screen}");
        insta::assert_snapshot!(name, screen);
    }
    // Computed: the chart's defaults too, masked.
    let mut app = helm_doc("v");
    keys(&mut app, "a");
    let screen = render_at(&mut app, 100, 20);
    assert!(screen.contains("values: web rev 3 (computed)"), "{screen}");
    assert!(screen.contains("repository: nginx"), "{screen}");
    assert!(!screen.contains(HELM_SECRET), "{screen}");
}

#[test]
fn a_refused_release_list_shows_the_servers_reason() {
    let mut app = argo_table("pods", &[]);
    keys(&mut app, ":helm shop\n");
    let message = "secrets is forbidden: User \"dev\" cannot list resource \"secrets\" in API group \"\" in the namespace \"shop\"";
    app.update(AppEvent::WatchHealth {
        view: top_id(&app),
        health: crate::feed::WatchHealth::Forbidden { message: message.into() },
    });
    let screen = render_at(&mut app, 120, 10);
    assert!(screen.contains("no access: list releases in shop"), "{screen}");
    assert!(screen.contains("cannot list resource"), "{screen}");
}

#[test]
fn an_empty_history_and_release_list_say_so() {
    let mut app = argo_table("deployments", &[]);
    keys(&mut app, ":helm shop\n");
    rows_on_top(&mut app, Vec::new());
    assert!(render_at(&mut app, 100, 10).contains("no releases in shop"));
    let mut app = rollout_history();
    rows_on_top(&mut app, Vec::new());
    assert!(render_at(&mut app, 100, 10).contains("no revisions found"));
}

// ---- drift -------------------------------------------------------------------

#[test]
fn an_apps_resources_offer_d_for_drift_and_the_drift_view_r_to_refresh() {
    let mut app = shop_with_a_rollout(true);
    assert!(key_grid(&app).hints().any(|h| h.key == "D" && h.what == "drift" && !h.write), "read-only too");
    assert!(help::flat(&app).iter().any(|(k, w)| *k == "D" && w.starts_with("drift")));
    assert!(help::flat(&app).iter().any(|(k, w)| *k == ":diff" && w.contains("as D does")));
    keys(&mut app, "D");
    let grid = key_grid(&app);
    assert!(grid.hints().any(|h| h.key == "r" && h.what == "refresh"));
    assert!(!grid.hints().any(|h| h.key == "e"), "nothing to edit here");
    let help = help::flat(&app);
    assert!(help.iter().any(|(k, w)| *k == "r" && w.contains("again")), "{help:?}");
    assert!(!help.iter().any(|(k, _)| *k == "e"));
    let id = match app.top() {
        Some(View::Text(t)) => t.id,
        _ => panic!(),
    };
    let text = "Last applied by Argo CD at 2026-12-11 09:00 UTC (3h ago).\n\nspec.replicas\n-  1      (what Argo CD applied)\n\
                +  2      (live now)\n\nOnly fields Argo CD set are compared; fields added by hand aren't shown.";
    app.update(AppEvent::Text { view: id, text: Ok(text.into()) });
    insta::assert_snapshot!(render_at(&mut app, 100, 14));
    // Other tables and documents: no D, no r.
    let mut pods = argo_table("pods", &[]);
    assert!(!key_grid(&pods).hints().any(|h| h.key == "D"));
    keys(&mut pods, ":applications\n");
    assert!(!key_grid(&pods).hints().any(|h| h.key == "D"));
}

#[test]
fn an_apps_explain_offers_d_on_a_finding_about_one_of_its_resources() {
    use crate::model::explain::{Evidence, Finding, Group, Severity};
    let apps = [argo_app("out-of-sync", "OutOfSync", "Healthy", None, None)];
    let mut app = argo_table("applications", &apps);
    keys(&mut app, "X");
    let id = match app.top() {
        Some(View::Explain(e)) => e.id,
        _ => panic!(),
    };
    let on = |title: &str, kind: &str, name: &str| Finding {
        severity: Severity::Info,
        title: title.into(),
        detail: String::new(),
        evidence: Evidence::Object {
            kind: kind.into(),
            namespace: Some("argocd".into()),
            name: name.into(),
            uid: None,
        },
        group: Group::Rollout,
        restart: false,
        note: true,
    };
    let report = vec![
        on("1 resource OutOfSync", "applications", "out-of-sync"),
        on("web: 1 field changed outside git (replicas)", "deployments", "web"),
    ];
    app.update(AppEvent::Explained { view: id, headline: String::new(), report: Ok(report) });
    assert!(!key_grid(&app).hints().any(|h| h.key == "D"), "on the app itself");
    keys(&mut app, "j");
    assert!(key_grid(&app).hints().any(|h| h.key == "D" && h.what == "drift"));
    assert!(help::flat(&app).iter().any(|(k, _)| *k == "D"));
}

/// `x` on Rollout shop/web mid-canary, its tree arrived.
fn rollout_xray() -> App {
    use crate::model::xray::tests::rollout;
    let ro = serde_json::to_value(rollout()).unwrap();
    let mut app = argo_table("rollouts", &[ro]);
    let effects = press(&mut app, KeyCode::Char('x'));
    let [crate::app::Effect::Xray { view, .. }] = effects[..] else { panic!("{effects:?}") };
    let g = crate::xray_gather::Gathered {
        objects: crate::model::xray::tests::rollout_objects(),
        notes: vec!["can't list persistentvolumeclaims: forbidden".into()],
        namespaces: Default::default(),
    };
    app.update(AppEvent::Xrayed { view, merge: false, result: Ok(Box::new(g)) });
    app
}

#[test]
fn xray_of_a_canary_rollout() {
    let mut app = rollout_xray();
    insta::assert_snapshot!(render_at(&mut app, 90, 30));
}

#[test]
fn xray_colours_by_health_and_dims_the_kind_tag() {
    let mut app = rollout_xray();
    let mut term = Terminal::new(TestBackend::new(90, 30)).unwrap();
    term.draw(|f| draw(f, &mut app)).unwrap();
    let buf = term.backend().buffer().clone();
    let row = |text: &str| {
        (0..buf.area.height)
            .find(|&y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>().contains(text))
            .unwrap_or_else(|| panic!("no {text:?}"))
    };
    let col = |y: u16, text: &str| {
        let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
        line.find(text).map(|b| line[..b].chars().count() as u16).unwrap()
    };
    // The note about a refused list is a warning.
    // (It is under the cursor: the cursor's colours of a warning.)
    let y = row("can't list");
    assert_eq!(buf[(col(y, "can't"), y)].fg, theme::cursor(Health::Warn).fg.unwrap());
    // A paused canary's state is a warning; its kind tag is dim.
    let y = row("Rollout web");
    assert_eq!(buf[(col(y, "Rollout"), y)].fg, theme::label().fg.unwrap_or(Color::Reset));
    assert_eq!(buf[(col(y, "Paused"), y)].fg, theme::health(Health::Warn).fg.unwrap());
    assert!(screen_text(&buf).contains("├─ ReplicaSet web-aaa111 (stable)"));
}

#[test]
fn xray_key_grid_offers_its_keys_and_no_changes() {
    let mut app = rollout_xray();
    let screen = render_at(&mut app, 160, 30);
    let hints = grid(&screen);
    for k in ["<space> fold", "<enter> open", "</> filter", "<^z> faults", "<X> explain", "<l> logs", "<r> refresh"] {
        assert!(hints.contains(k), "{k}: {hints}");
    }
    assert!(!hints.contains("edit") && !hints.contains("delete"), "{hints}");
    let help = crate::ui::help_for(&app);
    assert!(help.iter().any(|(k, _)| *k == "space"));
}

fn screen_text(buf: &ratatui::buffer::Buffer) -> String {
    (0..buf.area.height)
        .map(|y| (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

mod pulses {
    use super::*;
    use crate::app::{PulseFocus, PulsesView};
    use crate::cluster::Usage;
    use crate::model::columns::ColumnSet;
    use crate::model::container_choice::{ContainerInfo, ContainerKind};
    use crate::model::pod_status::LastTermination;
    use crate::model::pulses::TileKind;
    use crate::model::registry::ResourceKind;
    use crate::model::row::RowRef;

    const NOW: i64 = T0 + 25 * 3600;

    fn argo(kind: &str, plural: &str) -> ResourceKind {
        ResourceKind {
            group: "argoproj.io".into(),
            version: "v1alpha1".into(),
            kind: kind.into(),
            plural: plural.into(),
            singular: kind.to_lowercase(),
            short_names: Vec::new(),
            namespaced: true,
            verbs: vec!["get".into(), "list".into(), "watch".into()],
        }
    }

    /// `:pulses` in `ns` ("all" for all namespaces), Argo CD served.
    fn opened(ns: &str) -> App {
        let mut app = app("shop", false);
        let mut kinds = crate::model::registry::Registry::builtin().kinds().to_vec();
        kinds.extend([argo("Application", "applications"), argo("Rollout", "rollouts")]);
        app.update(AppEvent::Discovered { kinds, fresh: true });
        if ns == "all" {
            keys(&mut app, "0");
        }
        keys(&mut app, ":pulses\n");
        app
    }

    fn view(app: &mut App) -> &mut PulsesView {
        match app.views.last_mut() {
            Some(View::Pulses(p)) => p,
            _ => panic!("no pulses on top"),
        }
    }

    fn tile_id(app: &mut App, kind: TileKind) -> crate::app::ViewId {
        view(app).tiles.iter().find(|t| t.kind == kind).map(|t| t.watch).expect("tile")
    }

    fn columns(app: &mut App, kind: Option<TileKind>) -> Arc<ColumnSet> {
        let v = view(app);
        match kind {
            Some(k) => v.tiles.iter().find(|t| t.kind == k).unwrap().feed.model.columns.clone(),
            None => v.events.model.columns.clone(),
        }
    }

    /// A row with the named cells set, as the kind's projector would.
    fn row(columns: &ColumnSet, ns: &str, name: &str, cells: &[(&str, &str)], health: Health) -> Row {
        let mut out = vec![String::new(); columns.columns.len()];
        for (col, value) in cells {
            let i = columns.columns.iter().position(|c| c.name == *col).unwrap_or_else(|| panic!("{col}"));
            out[i] = (*value).to_owned();
        }
        Row {
            key: format!("{ns}/{name}"),
            namespace: ns.into(),
            name: name.into(),
            cells: out.into(),
            created: Some(NOW - 3600),
            health,
            ..Row::default()
        }
    }

    fn send(app: &mut App, kind: TileKind, rows: Vec<Row>) {
        let id = tile_id(app, kind);
        let rows: Vec<RowRef> = rows.into_iter().map(Arc::new).collect();
        app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
    }

    fn statuses(app: &mut App, kind: TileKind, list: &[(&str, &str, Health)]) {
        let c = columns(app, Some(kind));
        let rows = list.iter().map(|(name, status, h)| row(&c, "apps", name, &[("STATUS", status)], *h)).collect();
        send(app, kind, rows);
    }

    /// Warning events: (reason, object, namespace, message, count, seconds ago).
    fn events(app: &mut App, list: &[(&str, &str, &str, &str, u32, i64)]) {
        let c = columns(app, None);
        let rows: Vec<RowRef> = list
            .iter()
            .enumerate()
            .map(|(i, (reason, object, ns, message, count, ago))| {
                let seen = (NOW - ago).to_string();
                let cells = [
                    ("LAST SEEN", seen.as_str()),
                    ("TYPE", "Warning"),
                    ("REASON", reason),
                    ("OBJECT", object),
                    ("MESSAGE", message),
                ];
                let mut r = row(&c, ns, &format!("ev-{i}"), &cells, Health::Warn);
                r.occurrences = Some(*count);
                Arc::new(r)
            })
            .collect();
        let id = view(app).events.watch;
        app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
    }

    /// A cluster with something of everything: a node down and one
    /// cordoned, a crash loop, pending pods, an empty kind, a refused one
    /// and one still loading, and warnings folded.
    fn mixed() -> App {
        let mut app = opened("all");
        let c = columns(&mut app, Some(TileKind::Nodes));
        let node = |name: &str, status: &str, h: Health| {
            let mut r = row(&c, "", name, &[("STATUS", status)], h);
            r.allocatable = Some((4000, 16 << 30));
            r
        };
        send(
            &mut app,
            TileKind::Nodes,
            vec![
                node("node-a", "Ready", Health::Ok),
                node("node-b", "Ready", Health::Ok),
                node("node-c", "Ready,SchedulingDisabled", Health::Warn),
                node("node-d", "NotReady", Health::Error),
            ],
        );
        let usage = |name: &str, cpu: u64, gib: u64| Usage {
            namespace: String::new(),
            name: name.into(),
            cpu_milli: cpu,
            mem_bytes: gib << 30,
        };
        let samples = [usage("node-a", 3600, 8), usage("node-b", 1000, 14), usage("node-c", 400, 4)];
        let nodes = TileKind::Nodes;
        view(&mut app).tiles.iter_mut().find(|t| t.kind == nodes).unwrap().feed.model.set_usage(Some(&samples));
        let c = columns(&mut app, Some(TileKind::Pods));
        let mut pods: Vec<Row> =
            (0..6).map(|i| row(&c, "apps", &format!("web-{i}"), &[("STATUS", "Running")], Health::Ok)).collect();
        pods.push(row(&c, "apps", "api-crash", &[("STATUS", "CrashLoopBackOff")], Health::Error));
        pods.push(row(&c, "apps", "worker-new", &[("STATUS", "Pending")], Health::Warn));
        pods.push(row(&c, "batch", "report-1", &[("STATUS", "Completed")], Health::Done));
        let mut restarted = row(&c, "apps", "web-9", &[("STATUS", "Running")], Health::Ok);
        let last = LastTermination {
            exit_code: 1,
            signal: None,
            reason: None,
            finished_at: Some(k8s_openapi::jiff::Timestamp::from_second(NOW - 600).unwrap()),
        };
        restarted.container_info =
            vec![ContainerInfo { name: "app".into(), kind: ContainerKind::Regular, restarts: 2, last: Some(last) }]
                .into();
        pods.push(restarted);
        send(&mut app, TileKind::Pods, pods);
        statuses(
            &mut app,
            TileKind::Deployments,
            &[("web", "", Health::Ok), ("api", "", Health::Ok), ("worker", "", Health::Warn)],
        );
        send(&mut app, TileKind::StatefulSets, Vec::new());
        statuses(&mut app, TileKind::DaemonSets, &[("fluent", "", Health::Ok), ("proxy", "", Health::Ok)]);
        statuses(&mut app, TileKind::Jobs, &[("report", "", Health::Done), ("migrate", "", Health::Error)]);
        let c = columns(&mut app, Some(TileKind::CronJobs));
        let cron = vec![
            row(&c, "batch", "report", &[("ACTIVE", "1"), ("SUSPEND", "false")], Health::Ok),
            row(&c, "batch", "cleanup", &[("ACTIVE", "0"), ("SUSPEND", "true")], Health::Ok),
        ];
        send(&mut app, TileKind::CronJobs, cron);
        statuses(
            &mut app,
            TileKind::Pvcs,
            &[("data-0", "Bound", Health::Ok), ("data-1", "Bound", Health::Ok), ("data-2", "Pending", Health::Warn)],
        );
        let argo_apps = tile_id(&mut app, TileKind::ArgoApps);
        app.update(AppEvent::WatchHealth { view: argo_apps, health: WatchHealth::Forbidden { message: "no".into() } });
        events(
            &mut app,
            &[
                (
                    "BackOff",
                    "pod/api-crash",
                    "apps",
                    "Back-off restarting failed container api in pod api-crash",
                    12,
                    120,
                ),
                (
                    "FailedScheduling",
                    "pod/worker-new",
                    "apps",
                    "0/4 nodes are available: 1 node(s) were unschedulable, 3 Insufficient cpu",
                    3,
                    540,
                ),
                ("BackoffLimitExceeded", "job/migrate", "apps", "Job has reached the specified backoff limit", 1, 1500),
                // Node events land in `default`; a node has no namespace.
                ("NodeNotReady", "node/node-d", "default", "Node node-d status is now: NodeNotReady", 1, 2400),
            ],
        );
        app
    }

    /// The buffer of `app` drawn at a size.
    fn buffer(app: &mut App, w: u16, h: u16) -> ratatui::buffer::Buffer {
        let mut term = Terminal::new(TestBackend::new(w, h)).unwrap();
        term.draw(|f| draw(f, app)).unwrap();
        term.backend().buffer().clone()
    }

    /// Where `text` first shows: (x, y), in cells.
    fn find(buf: &ratatui::buffer::Buffer, text: &str) -> (u16, u16) {
        for y in 0..buf.area.height {
            let line: String = (0..buf.area.width).map(|x| buf[(x, y)].symbol()).collect();
            if let Some(b) = line.find(text) {
                return (line[..b].chars().count() as u16, y);
            }
        }
        panic!("no {text:?} in\n{}", screen_text(buf))
    }

    #[test]
    fn a_mixed_cluster_at_120_by_40() {
        let mut app = mixed();
        let screen = render_at(&mut app, 120, 40);
        // Worst first; the tiles in order; empty, refused and loading kinds.
        assert!(screen.contains("2 failing · 3 progressing · 1 node not ready"), "{screen}");
        assert!(screen.contains("(Rollouts still loading…)"), "the tile still loading is named: {screen}");
        let at = |s: &str| screen.find(s).unwrap_or_else(|| panic!("{s}: {screen}"));
        assert!(at("Nodes 4") < at("Pods 10") && at("Pods 10") < at("Deployments 3"));
        assert!(at("StatefulSets 0") < at("Argo CD apps no access") && at("Argo CD apps") < at("Rollouts …"));
        assert!(screen.contains("CPU 42% MEM 54%"), "{screen}");
        assert!(screen.contains("busiest CPU node-a 90% · MEM node-b 88%"), "{screen}");
        assert!(screen.contains("BackOff ×12") && screen.contains("pod/apps/api-crash"), "{screen}");
        assert!(!screen.contains("×1 ") && screen.contains("node/node-d"), "{screen}");
        assert!(!screen.contains("node/default"), "a cluster-scoped object has no namespace: {screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn the_colours_carry_the_meaning() {
        let mut app = mixed();
        let buf = buffer(&mut app, 120, 40);
        let (x, y) = find(&buf, "2 failing");
        assert_eq!(buf[(x, y)].fg, theme::health(Health::Error).fg.unwrap());
        let (x, y) = find(&buf, "3 progressing");
        assert_eq!(buf[(x, y)].fg, theme::health(Health::Warn).fg.unwrap());
        let (x, y) = find(&buf, "no access");
        assert_eq!(buf[(x, y)].fg, theme::label().fg.unwrap());
        let (x, y) = find(&buf, "StatefulSets 0");
        assert_eq!(buf[(x + 13, y)].fg, theme::label().fg.unwrap(), "a 0 is dim");
        let (x, y) = find(&buf, "✗1");
        assert_eq!(buf[(x, y)].fg, theme::health(Health::Error).fg.unwrap());
        let (x, y) = find(&buf, "BackOff");
        assert_eq!(buf[(x, y)].fg, theme::warn_text().fg.unwrap());
        let (x, y) = find(&buf, "suspended 1");
        assert_eq!(buf[(x + 10, y)].fg, theme::health(Health::Warn).fg.unwrap(), "a problem entry, as the others");
    }

    #[test]
    fn a_narrow_screen_wraps_the_tiles_and_cuts_the_warnings() {
        let mut app = mixed();
        let screen = render_at(&mut app, 80, 24);
        assert!(screen.contains("BackOff ×12"), "{screen}");
        assert!(screen.lines().any(|l| l.contains("Back-off") && l.contains('…')), "{screen}");
        assert_eq!(view(&mut app).per_row, 3, "three tiles a row at 80 wide");
        insta::assert_snapshot!(screen);
        render_at(&mut app, 120, 40);
        assert_eq!(view(&mut app).per_row, 4);
    }

    #[test]
    fn all_healthy() {
        let mut app = opened("apps");
        for kind in TileKind::ORDER {
            if kind == TileKind::Nodes {
                continue;
            }
            send(&mut app, kind, Vec::new());
        }
        statuses(&mut app, TileKind::Nodes, &[("node-a", "Ready", Health::Ok)]);
        statuses(&mut app, TileKind::Pods, &[("web-1", "Running", Health::Ok), ("web-2", "Running", Health::Ok)]);
        events(&mut app, &[]);
        let buf = buffer(&mut app, 120, 30);
        let (x, y) = find(&buf, "All healthy");
        assert_eq!(buf[(x, y)].fg, theme::ok().fg.unwrap());
        let screen = render_at(&mut app, 120, 30);
        assert!(screen.contains("no metrics-server"), "{screen}");
        assert!(screen.contains("Warnings (last hour)") && screen.contains("none"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn loading_says_so_rather_than_all_healthy() {
        let mut app = opened("apps");
        let screen = render_at(&mut app, 120, 30);
        assert!(!screen.contains("All healthy") && screen.contains("loading…"), "{screen}");
        assert!(screen.contains("Pods …"), "{screen}");
    }

    #[test]
    fn a_dropped_watch_shows_the_stale_marker_on_its_tile() {
        let mut app = mixed();
        let pods = tile_id(&mut app, TileKind::Pods);
        let health = WatchHealth::Reconnecting { since: NOW - 30, error: "eof".into(), unreachable: true };
        app.update(AppEvent::WatchHealth { view: pods, health });
        let screen = render_at(&mut app, 120, 40);
        assert!(screen.contains("Pods 10 ⟳ 30s"), "{screen}");
    }

    #[test]
    fn focus_on_a_tile_and_on_a_warning() {
        let mut app = mixed();
        render_at(&mut app, 120, 40);
        keys(&mut app, "l");
        assert_eq!(view(&mut app).focus, PulseFocus::Tile(1));
        let buf = buffer(&mut app, 120, 40);
        let (x, y) = find(&buf, "Pods 10");
        assert_eq!(buf[(x - 1, y)].symbol(), "▌", "the bar left of the focused tile");
        let (nx, ny) = find(&buf, "Nodes 4");
        assert_ne!(buf[(nx - 1, ny)].symbol(), "▌");
        insta::assert_snapshot!("focus_on_a_tile", render_at(&mut app, 120, 40));
        keys(&mut app, "G");
        assert_eq!(view(&mut app).focus, PulseFocus::Warning(3));
        let buf = buffer(&mut app, 120, 40);
        let (x, y) = find(&buf, "NodeNotReady");
        assert_eq!(buf[(x - 1, y)].symbol(), "▌");
        assert_eq!(buf[(x, y)].fg, theme::cursor(Health::Warn).fg.unwrap());
        let (px, py) = find(&buf, "Pods 10");
        assert_ne!(buf[(px - 1, py)].symbol(), "▌", "one focus");
        insta::assert_snapshot!("focus_on_a_warning", render_at(&mut app, 120, 40));
    }

    #[test]
    fn up_and_down_move_by_the_tiles_drawn_in_a_row() {
        let mut app = mixed();
        render_at(&mut app, 80, 24);
        keys(&mut app, "j");
        assert_eq!(view(&mut app).focus, PulseFocus::Tile(3));
    }

    #[test]
    fn the_key_grid_offers_moving_opening_and_refreshing_and_no_changes() {
        for readonly in [false, true] {
            let mut app = mixed();
            app.readonly = readonly;
            let hints = grid(&render_at(&mut app, 160, 30));
            for k in ["<enter> open", "<:> command", "<esc> back", "<r> refresh", "<?> all keys"] {
                assert!(hints.contains(k), "{k}: {hints}");
            }
            assert!(hints.contains("move"), "{hints}");
            for gone in ["edit", "delete", "filter", "faults", "read-only"] {
                assert!(!hints.contains(gone), "{gone}: {hints}");
            }
        }
    }

    #[test]
    fn problems_come_first_in_a_tile_so_a_cut_eats_the_benign_ones() {
        let mut app = mixed();
        let mut pvcs: Vec<(String, &str, Health)> =
            (0..120).map(|i| (format!("data-{i}"), "Bound", Health::Ok)).collect();
        pvcs.extend((0..3).map(|i| (format!("new-{i}"), "Pending", Health::Warn)));
        pvcs.push(("gone".into(), "Lost", Health::Error));
        let list: Vec<(&str, &str, Health)> = pvcs.iter().map(|(n, s, h)| (n.as_str(), *s, *h)).collect();
        statuses(&mut app, TileKind::Pvcs, &list);
        let screen = render_at(&mut app, 80, 24);
        let line = screen.lines().find(|l| l.contains("pending 3")).unwrap_or_else(|| panic!("{screen}"));
        assert!(line.contains("pending 3 lost 1"), "{screen}");
        assert!(screen.contains("not ready 1 cordoned 1"), "{screen}");
        assert!(screen.contains("pending 1 ↻1/1h"), "pods: problems before running: {screen}");
    }

    #[test]
    fn same_prefix_objects_keep_their_distinct_endings_when_cut() {
        let mut app = mixed();
        let msg = "0/1 nodes are available: 1 node(s) had untolerated taint";
        events(
            &mut app,
            &[
                ("FailedScheduling", "pod/coredns-674b8bbfcf-sz5zb", "kube-system", msg, 1, 60),
                ("FailedScheduling", "pod/coredns-674b8bbfcf-wbz4b", "kube-system", msg, 1, 60),
                ("FailedScheduling", "pod/local-path-provisioner-7dc846544d-x9q2r", "local-path-storage", msg, 1, 60),
            ],
        );
        let screen = render_at(&mut app, 80, 24);
        for end in ["sz5zb", "wbz4b", "x9q2r"] {
            assert!(screen.contains(end), "{end}: {screen}");
        }
        // The message keeps a readable share of the line.
        assert!(screen.contains("0/1 nodes are available"), "{screen}");
        // Wide characters are cut by width, never past it.
        events(&mut app, &[("Failed", "pod/日本語日本語日本語日本語日本語-abc", "apps", msg, 1, 60)]);
        let screen = render_at(&mut app, 80, 24);
        assert!(screen.contains("…") && screen.contains("-abc"), "{screen}");
        events(
            &mut app,
            &[
                ("FailedScheduling", "pod/coredns-674b8bbfcf-sz5zb", "kube-system", msg, 1, 60),
                ("FailedScheduling", "pod/coredns-674b8bbfcf-wbz4b", "kube-system", msg, 1, 60),
            ],
        );
        // With room, the namespace stays.
        let wide = render_at(&mut app, 160, 40);
        assert!(wide.contains("pod/kube-system/coredns-674b8bbfcf-sz5zb"), "{wide}");
    }

    #[test]
    fn the_argo_tile_says_its_apps_deploy_into_the_namespace() {
        let mut app = app("apps", false);
        let mut kinds = crate::model::registry::Registry::builtin().kinds().to_vec();
        kinds.push(argo("Application", "applications"));
        app.update(AppEvent::Discovered { kinds, fresh: true });
        keys(&mut app, ":pulses\n");
        for kind in TileKind::ORDER {
            if kind != TileKind::ArgoApps && kind != TileKind::Rollouts {
                send(&mut app, kind, Vec::new());
            }
        }
        let c = columns(&mut app, Some(TileKind::ArgoApps));
        let argo_app = |name: &str, sync: &str, dest: &str, h: Health| {
            let mut r = row(&c, "argocd", name, &[("SYNC", sync)], h);
            r.destination = Some(dest.into());
            r
        };
        let rows = vec![
            argo_app("web", "Synced", "apps", Health::Ok),
            argo_app("api", "OutOfSync", "apps", Health::Warn),
            argo_app("infra", "Synced", "kube-system", Health::Ok),
        ];
        send(&mut app, TileKind::ArgoApps, rows);
        events(&mut app, &[]);
        let screen = render_at(&mut app, 120, 30);
        assert!(screen.contains("Argo CD apps → apps 2"), "{screen}");
        // The namespace keys, as over a table.
        assert!(screen.contains("<0> all"), "{screen}");
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn help_has_a_pulses_section() {
        let mut app = mixed();
        keys(&mut app, "?");
        let screen = help_screen(&mut app);
        assert!(screen.lines().nth(1).is_some_and(|l| l.contains("Pulses")), "{screen}");
        let help = crate::ui::help_for(&app);
        for k in ["enter", "r", "0 1-9", "→ ns", "✓ ◐ ✗ ●", "↻", "⟳"] {
            assert!(help.iter().any(|(key, _)| key.contains(k)), "{k}: {help:?}");
        }
        assert!(help.iter().any(|(k, w)| *k == ":pulses [ns|all]" && w.contains("health")), "{help:?}");
        insta::assert_snapshot!(screen);
    }
}

#[test]
fn b_browse_is_in_the_grid_and_help_of_pvcs_only() {
    let browse = |app: &App| key_grid(app).hints().any(|h| h.key == "b" && h.what == "browse" && h.write);
    let help_line =
        |app: &App| help::flat(app).iter().any(|(k, d)| *k == "b" && *d == "browse the volume (read-only helper pod)");
    let mut pvcs = app("shop", false);
    open_with_cells(&mut pvcs, ":pvc\n", &[("data-0", vec!["Bound"; 6])]);
    assert!(browse(&pvcs), "{}", hint_text(&pvcs));
    assert!(help_line(&pvcs), "{:?}", help::flat(&pvcs));
    for cmd in [":po\n", ":deploy\n", ":pv\n", ":sts\n", ":no\n"] {
        let mut other = app("shop", false);
        open_with_cells(&mut other, cmd, &[("x", vec!["a"; 6])]);
        assert!(!browse(&other), "{cmd}: {}", hint_text(&other));
        assert!(!help::flat(&other).iter().any(|(k, _)| *k == "b"), "{cmd}");
    }
    let mut ro = app("shop", true);
    open_with_cells(&mut ro, ":pvc\n", &[("data-0", vec!["Bound"; 6])]);
    assert!(!browse(&ro), "read-only: {}", hint_text(&ro));
    assert!(!help_line(&ro), "read-only help");
}

#[test]
fn ctrl_d_deletes_from_the_kubeconfig_in_the_picker_but_not_read_only() {
    let mut picker = pairs_picker();
    let screen = render_at(&mut picker, 160, 12);
    assert!(screen.contains("<^d> delete"), "{screen}");
    let help = help_for(&picker);
    assert!(help.iter().any(|(k, w)| *k == "^d" && *w == "delete from the kubeconfig (asks; backs it up first)"));
    // An empty picker: nothing to delete.
    let mut empty = App::picker(Vec::new(), false, Some("none".into()), Default::default());
    empty.start();
    assert!(!render_at(&mut empty, 160, 12).contains("^d"));
    assert!(!help_for(&empty).iter().any(|(k, _)| *k == "^d"));
    // `--readonly`: neither.
    let mut ro = App::picker(FakeCluster::new().contexts_list(), true, None, Default::default());
    ro.start();
    assert!(!render_at(&mut ro, 160, 12).contains("^d"));
    assert!(!help_for(&ro).iter().any(|(k, _)| *k == "^d"));
}
