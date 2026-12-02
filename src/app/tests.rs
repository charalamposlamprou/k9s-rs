use super::*;
use crate::cluster::fake::FakeCluster;
use crate::model::row::Row;
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

fn app() -> App {
    let mut app = App::new(FakeCluster::info(), "default".into(), false);
    app.start();
    app
}

fn key(code: KeyCode) -> AppEvent {
    AppEvent::Input(Event::Key(KeyEvent::new(code, KeyModifiers::NONE)))
}

fn type_str(app: &mut App, s: &str) -> Vec<Effect> {
    let mut effects = Vec::new();
    for c in s.chars() {
        let code = match c {
            '\n' => KeyCode::Enter,
            '\t' => KeyCode::Tab,
            c => KeyCode::Char(c),
        };
        effects.extend(app.update(key(code)));
    }
    effects
}

fn top_table(app: &App) -> &TableView {
    match app.top() {
        Some(View::Table(t)) => t,
        None => panic!("no view"),
    }
}

fn rows(names: &[&str]) -> Vec<RowRef> {
    names
        .iter()
        .map(|n| {
            Arc::new(Row {
                key: n.to_string(),
                name: n.to_string(),
                cells: vec![String::new()].into(),
                ..Row::default()
            })
        })
        .collect()
}

#[test]
fn starts_with_pods_in_the_start_namespace() {
    let mut app = App::new(FakeCluster::info(), "shop".into(), false);
    let effects = app.start();
    assert!(matches!(effects[0], Effect::FetchServerVersion));
    assert!(matches!(effects[1], Effect::Discover));
    let Effect::Watch { kind, params, .. } = &effects[2] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "pods");
    assert_eq!(params.namespace.as_deref(), Some("shop"));
    assert_eq!(top_table(&app).title(), "pods(shop)");
}

#[test]
fn version_result_is_shown() {
    let mut app = app();
    app.take_dirty();
    app.update(AppEvent::ServerVersion(Ok("v1.35.0".into())));
    assert_eq!(app.server_version, ServerVersion::Known("v1.35.0".into()));
    assert!(app.take_dirty());
}

#[test]
fn q_and_ctrl_c_quit() {
    let mut a = app();
    a.update(key(KeyCode::Char('q')));
    assert!(a.should_quit());
    let mut a = app();
    a.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))));
    assert!(a.should_quit());
}

#[test]
fn key_release_is_ignored() {
    let mut app = app();
    let mut ev = KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE);
    ev.kind = KeyEventKind::Release;
    app.update(AppEvent::Input(Event::Key(ev)));
    assert!(!app.should_quit());
}

#[test]
fn command_opens_a_resource_and_stops_the_old_watch() {
    let mut app = app();
    let old = top_table(&app).id;
    let effects = type_str(&mut app, ":deploy kube-system\n");
    assert!(matches!(effects[0], Effect::Unwatch(id) if id == old));
    let Effect::Watch { kind, params, .. } = &effects[1] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "deployments");
    assert_eq!(params.namespace.as_deref(), Some("kube-system"));
    assert_eq!(app.views.len(), 1);
    assert!(app.prompt.is_none());
    // The namespace sticks for the next command.
    let effects = type_str(&mut app, ":svc\n");
    let Effect::Watch { params, .. } = &effects[1] else { panic!() };
    assert_eq!(params.namespace.as_deref(), Some("kube-system"));
}

#[test]
fn all_namespaces_and_cluster_scoped_kinds() {
    let mut app = app();
    let effects = type_str(&mut app, ":po all\n");
    let Effect::Watch { params, .. } = &effects[1] else { panic!() };
    assert_eq!(params.namespace, None);
    assert_eq!(top_table(&app).title(), "pods(all)");
    assert!(top_table(&app).shows_namespace());
    type_str(&mut app, ":po shop\n");
    let effects = type_str(&mut app, ":no\n");
    let Effect::Watch { params, .. } = &effects[1] else { panic!() };
    assert_eq!(params.namespace, None, "nodes aren't namespaced");
    assert_eq!(top_table(&app).title(), "nodes");
}

#[test]
fn q_types_into_the_prompt() {
    let mut app = app();
    type_str(&mut app, ":q");
    assert!(!app.should_quit());
    assert_eq!(app.prompt.as_ref().unwrap().input, "q");
    type_str(&mut app, "\n");
    assert!(app.should_quit());
}

#[test]
fn enter_completes_a_prefix() {
    let mut app = app();
    let effects = type_str(&mut app, ":dep\n");
    let Effect::Watch { kind, .. } = &effects[1] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "deployments");
}

#[test]
fn unknown_resource_flashes_and_keeps_the_view() {
    let mut app = app();
    let effects = type_str(&mut app, ":nope\n");
    assert!(effects.is_empty());
    assert!(app.flash.as_ref().unwrap().error);
    assert_eq!(top_table(&app).kind.plural, "pods");
}

#[test]
fn esc_closes_the_prompt_and_backspace_on_empty_too() {
    let mut app = app();
    type_str(&mut app, ":po");
    app.update(key(KeyCode::Esc));
    assert!(app.prompt.is_none());
    type_str(&mut app, ":");
    app.update(key(KeyCode::Backspace));
    assert!(app.prompt.is_none());
}

#[test]
fn discovered_crds_become_commands() {
    let mut app = app();
    let mut kinds = Registry::builtin().kinds().to_vec();
    let mut ct = kinds[0].clone();
    (ct.group, ct.kind, ct.plural, ct.singular, ct.short_names) =
        ("stable.example.com".into(), "CronTab".into(), "crontabs".into(), "crontab".into(), vec!["ct".into()]);
    kinds.push(ct);
    type_str(&mut app, ":cr");
    app.update(AppEvent::Discovered { kinds, fresh: true });
    assert!(app.prompt.as_ref().unwrap().suggestions.contains(&"crontab".to_string()), "open prompt refreshed");
    app.update(key(KeyCode::Esc));
    let effects = type_str(&mut app, ":ct\n");
    let Effect::Watch { kind, .. } = &effects[1] else { panic!("{effects:?}") };
    assert_eq!(kind.group, "stable.example.com");
}

#[test]
fn rows_go_to_their_view_and_keys_move_the_cursor() {
    let mut app = app();
    let id = top_table(&app).id;
    app.update(AppEvent::Rows { view: id, rows: rows(&["a", "b", "c"]) });
    app.update(AppEvent::Rows { view: id + 100, rows: rows(&["x"]) });
    assert_eq!(top_table(&app).model.len(), 3);
    type_str(&mut app, "jj");
    assert_eq!(top_table(&app).model.selected().unwrap().name, "c");
    type_str(&mut app, "k");
    assert_eq!(top_table(&app).model.selected().unwrap().name, "b");
    app.update(key(KeyCode::Home));
    assert_eq!(top_table(&app).model.cursor(), 0);
    type_str(&mut app, "G");
    assert_eq!(top_table(&app).model.cursor(), 2);
}

#[test]
fn watch_errors_show_until_the_next_snapshot() {
    let mut app = app();
    let id = top_table(&app).id;
    app.update(AppEvent::WatchError { view: id, error: "forbidden".into() });
    assert_eq!(top_table(&app).error.as_deref(), Some("forbidden"));
    app.update(AppEvent::Rows { view: id, rows: rows(&["a"]) });
    assert_eq!(top_table(&app).error, None);
}

#[test]
fn ctx_is_not_there_yet() {
    let mut app = app();
    assert!(type_str(&mut app, ":ctx\n").is_empty());
    assert!(!app.flash.as_ref().unwrap().error);
}
