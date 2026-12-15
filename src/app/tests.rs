use super::*;
use crate::cluster::fake::FakeCluster;
use crate::feed::PodCounts;
use crate::model::ports::PortChoice;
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

/// The effects of typing `s`, without the namespace lists that opening `:`
/// asks for (see `type_raw`): they are not what most tests are about.
fn type_str(app: &mut App, s: &str) -> Vec<Effect> {
    let mut effects = type_raw(app, s);
    effects.retain(|e| !matches!(e, Effect::ListNamespaces { .. }));
    effects
}

fn type_raw(app: &mut App, s: &str) -> Vec<Effect> {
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
        _ => panic!("no table on top"),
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
    assert!(app.flash.as_ref().unwrap().is_error());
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
fn esc_clears_the_filter_then_faults_then_goes_back() {
    let mut app = app();
    let ctrl_z = || AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)));
    app.update(ctrl_z());
    assert!(top_table(&app).model.faults_only());
    app.update(key(KeyCode::Esc));
    assert!(!top_table(&app).model.faults_only());
    assert_eq!(top_table(&app).kind.plural, "pods", "the view stays");

    app.update(ctrl_z());
    type_str(&mut app, "/web\n");
    app.update(key(KeyCode::Esc));
    assert!(top_table(&app).model.filter().is_none());
    assert!(top_table(&app).model.faults_only(), "the filter goes first");
    app.update(key(KeyCode::Esc));
    assert!(!top_table(&app).model.faults_only());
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
    assert!(app.prompt.as_ref().unwrap().suggestions.iter().any(|s| s.name == "crontabs"), "open prompt refreshed");
    app.update(key(KeyCode::Esc));
    let effects = type_str(&mut app, ":ct\n");
    let Effect::Watch { kind, .. } = &effects[1] else { panic!("{effects:?}") };
    assert_eq!(kind.group, "stable.example.com");
}

#[test]
fn rows_go_to_their_view_and_keys_move_the_cursor() {
    let mut app = app();
    let id = top_table(&app).id;
    app.update(AppEvent::Rows { view: id, rows: rows(&["a", "b", "c"]), relist: true, at: Instant::now() });
    app.update(AppEvent::Rows { view: id + 100, rows: rows(&["x"]), relist: true, at: Instant::now() });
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
fn live_changes_highlight_until_a_tick_expires_them_relists_never_do() {
    let mut app = app();
    let id = top_table(&app).id;
    let status = top_table(&app).model.column("STATUS").expect("pods have STATUS");
    let pod = |name: &str, s: &str| {
        row_with(name, "default", |r| {
            let mut cells = vec![String::new(); status + 1];
            cells[status] = s.into();
            r.cells = cells.into();
        })
    };
    assert_eq!(app.clock, None, "no clock until an event brings one");
    let t0 = Instant::now();
    let rows = |app: &mut App, rows: Vec<RowRef>, relist: bool, at: Instant| {
        app.update(AppEvent::Rows { view: id, rows, relist, at })
    };
    rows(&mut app, vec![pod("web", "Running"), pod("db", "Running")], true, t0);
    rows(&mut app, vec![pod("web", "Error"), pod("db", "Running")], true, t0);
    assert!(!top_table(&app).model.recent("default/web", t0), "a relist marks nothing");
    rows(&mut app, vec![pod("web", "Running"), pod("db", "Running")], false, t0);
    assert!(top_table(&app).model.recent("default/web", t0));
    assert!(!top_table(&app).model.recent("default/db", t0));
    assert_eq!(app.clock, Some(t0), "the clock is the events' time");
    app.update(AppEvent::Tick(t0 + Duration::from_secs(2)));
    assert!(top_table(&app).model.recent("default/web", app.clock.unwrap()));
    app.update(AppEvent::Tick(t0 + crate::model::table::HIGHLIGHT_FOR));
    assert!(!top_table(&app).model.recent("default/web", app.clock.unwrap()), "expired after 3 s");
}

#[test]
fn reconnecting_keeps_rows_and_sets_health() {
    let mut app = app();
    let id = top_table(&app).id;
    app.update(AppEvent::Rows { view: id, rows: rows(&["a"]), relist: true, at: Instant::now() });
    let health = WatchHealth::Reconnecting { since: 100, error: "forbidden".into(), unreachable: false };
    app.update(AppEvent::WatchHealth { view: id, health: health.clone() });
    assert_eq!(top_table(&app).health, health);
    assert_eq!(top_table(&app).model.len(), 1, "stale rows stay");
    app.update(AppEvent::WatchHealth { view: id, health: WatchHealth::Live });
    assert_eq!(top_table(&app).health, WatchHealth::Live);
}

fn row_with(name: &str, ns: &str, f: impl FnOnce(&mut Row)) -> RowRef {
    let mut r = Row { key: format!("{ns}/{name}"), name: name.into(), namespace: ns.into(), ..Row::default() };
    f(&mut r);
    Arc::new(r)
}

fn set_rows(app: &mut App, rows: Vec<RowRef>) {
    let id = top_table(app).id;
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: Instant::now() });
}

fn top(app: &App) -> &View {
    app.top().expect("a view")
}

#[test]
fn enter_on_a_deployment_opens_its_pods() {
    let mut app = app();
    type_str(&mut app, ":deploy shop\n");
    set_rows(&mut app, vec![row_with("web", "shop", |r| r.selector = Some("app=web".into()))]);
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "pods");
    assert_eq!(params.label_selector.as_deref(), Some("app=web"));
    assert_eq!(params.namespace.as_deref(), Some("shop"));
    assert_eq!(top_table(&app).title(), "pods(shop) deployment/web");
    assert_eq!(app.views.len(), 2);
    // Namespace keys don't apply to a drilled-down list.
    assert!(type_str(&mut app, "0").is_empty());
    // esc goes back, stopping the child's watch.
    let child = top_table(&app).id;
    let effects = app.update(key(KeyCode::Esc));
    assert!(matches!(effects[..], [Effect::Unwatch(id)] if id == child));
    assert_eq!(top_table(&app).kind.plural, "deployments");
}

#[test]
fn enter_on_pod_then_container_opens_containers_then_logs() {
    let mut app = app();
    set_rows(
        &mut app,
        vec![row_with("duo", "default", |r| r.containers = vec!["main".into(), "sidecar".into()].into())],
    );
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Watch { params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(params.field_selector.as_deref(), Some("metadata.name=duo"));
    assert_eq!(top_table(&app).title(), "containers(default/duo)");
    set_rows(&mut app, vec![row_with("main", "default", |_| {}), row_with("sidecar", "default", |_| {})]);
    type_str(&mut app, "j");
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Logs { target, opts, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((target.pod.as_str(), target.container.as_deref()), ("duo", Some("sidecar")));
    assert!(opts.follow && !opts.previous);
    assert!(matches!(top(&app), View::Logs(_)));
}

#[test]
fn enter_on_a_namespace_opens_its_pods_and_remembers_it() {
    let mut app = app();
    type_str(&mut app, ":ns\n");
    set_rows(&mut app, vec![row_with("shop", "", |_| {})]);
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Watch { params, .. } = &effects[0] else { panic!() };
    assert_eq!(params.namespace.as_deref(), Some("shop"));
    assert!(app.favorites.contains(&"shop".to_string()));
}

#[test]
fn logs_of_a_multi_container_pod_ask_which_container() {
    let mut app = app();
    set_rows(
        &mut app,
        vec![row_with("duo", "default", |r| r.containers = vec!["main".into(), "sidecar".into()].into())],
    );
    assert!(type_str(&mut app, "l").is_empty());
    let Some(Overlay::Pick(p)) = &app.overlay else { panic!("a picker") };
    assert_eq!(p.items, vec!["main", "sidecar"]);
    type_str(&mut app, "j");
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Logs { target, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(target.container.as_deref(), Some("sidecar"));
    assert!(app.overlay.is_none());
}

#[test]
fn previous_logs_of_a_single_container_pod() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("crashy", "default", |r| r.containers = vec!["app".into()].into())]);
    let effects = type_str(&mut app, "p");
    let Effect::Logs { target, opts, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(target.container.as_deref(), Some("app"));
    assert!(opts.previous && !opts.follow);
}

#[test]
fn yaml_and_describe_fetch_the_selected_object() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |_| {})]);
    let effects = type_str(&mut app, "y");
    let Effect::Fetch { view, target, what } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((target.name.as_str(), target.namespace.as_deref()), ("web-1", Some("default")));
    assert_eq!(*what, TextKind::Yaml { reveal: false });
    let view = *view;
    app.update(AppEvent::Text { view, text: Ok("a: 1\nb: 2".into()) });
    let View::Text(t) = top(&app) else { panic!() };
    assert_eq!(t.lines, vec!["a: 1", "b: 2"]);
    assert_eq!(t.title(), "yaml default/web-1");
    app.update(key(KeyCode::Esc));
    let effects = type_str(&mut app, "d");
    assert!(matches!(effects[0], Effect::Fetch { what: TextKind::Describe, .. }));
}

#[test]
fn revealing_a_secret_needs_confirmation_starting_on_cancel() {
    let mut app = app();
    type_str(&mut app, ":secret\n");
    set_rows(&mut app, vec![row_with("db", "default", |_| {})]);
    type_str(&mut app, "y");
    let effects = type_str(&mut app, "x");
    assert!(effects.is_empty());
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("a confirmation") };
    assert!(!c.focus_yes);
    // Enter on Cancel does nothing.
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_none());
    type_str(&mut app, "x");
    app.update(key(KeyCode::Tab));
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(effects[0], Effect::Fetch { what: TextKind::Yaml { reveal: true }, .. }), "{effects:?}");
    // x again masks without asking.
    let effects = type_str(&mut app, "x");
    assert!(matches!(effects[0], Effect::Fetch { what: TextKind::Yaml { reveal: false }, .. }));
    assert!(app.overlay.is_none());
}

#[test]
fn reveal_only_applies_to_secrets() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |_| {})]);
    type_str(&mut app, "y");
    assert!(type_str(&mut app, "x").is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn text_search_and_scroll() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |_| {})]);
    let effects = type_str(&mut app, "d");
    let Effect::Fetch { view, .. } = effects[0] else { panic!() };
    let text: String = (0..100).map(|i| format!("line {i}\n")).collect();
    app.update(AppEvent::Text { view, text: Ok(text) });
    type_str(&mut app, "/line 5\n");
    let View::Text(t) = top(&app) else { panic!() };
    assert_eq!(t.search.as_ref().unwrap().matches.len(), 11, "line 5, 50-59");
    type_str(&mut app, "n");
    let View::Text(t) = top(&app) else { panic!() };
    assert!(t.top > 0, "jumped to line 50");
    app.update(key(KeyCode::Esc));
    let View::Text(t) = top(&app) else { panic!() };
    assert!(t.search.is_none(), "esc clears the search first");
}

#[test]
fn log_lines_follow_and_scrolling_up_stops_following() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |r| r.containers = vec!["app".into()].into())]);
    let effects = type_str(&mut app, "l");
    let Effect::Logs { view, .. } = effects[0] else { panic!() };
    app.update(AppEvent::LogLines { view, lines: (0..100).map(|i| format!("l{i}")).collect() });
    let View::Logs(l) = top(&app) else { panic!() };
    assert!(l.follow);
    assert_eq!(l.lines.len(), 100);
    type_str(&mut app, "k");
    let View::Logs(l) = top(&app) else { panic!() };
    assert!(!l.follow);
    type_str(&mut app, "G");
    let View::Logs(l) = top(&app) else { panic!() };
    assert!(l.follow);
    type_str(&mut app, "tw");
    let View::Logs(l) = top(&app) else { panic!() };
    assert!(l.timestamps && l.wrap);
    app.update(AppEvent::LogEnded { view, error: Some("pod gone".into()) });
    let View::Logs(l) = top(&app) else { panic!() };
    assert_eq!(l.ended, Some(Some("pod gone".into())));
}

#[test]
fn ctx_lists_contexts_and_enter_switches() {
    let mut app = app();
    app.contexts = FakeCluster::new().contexts_list();
    let effects = type_str(&mut app, ":ctx\n");
    assert!(matches!(&effects[..], [Effect::ReadContexts]), "{effects:?}");
    assert_eq!(top_table(&app).title(), "contexts");
    assert_eq!(top_table(&app).model.len(), 2);
    type_str(&mut app, "j");
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(&effects[..], [Effect::SwitchContext(n)] if n == "kind-other"), "{effects:?}");
    assert!(type_str(&mut app, ":ctx nope\n").is_empty());
    assert!(app.flash.as_ref().unwrap().is_error());
}

#[test]
fn context_switched_starts_over() {
    let mut app = app();
    type_str(&mut app, ":deploy shop\n");
    let old = top_table(&app).id;
    let other = ClusterInfo { context: "kind-other".into(), namespace: "infra".into(), ..FakeCluster::info() };
    let effects = app.update(AppEvent::ContextSwitched {
        info: other,
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    assert!(matches!(effects[0], Effect::Unwatch(id) if id == old));
    assert!(effects.iter().any(|e| matches!(e, Effect::FetchServerVersion)));
    assert!(effects.iter().any(|e| matches!(e, Effect::Watch { kind, params, .. }
        if kind.plural == "pods" && params.namespace.as_deref() == Some("infra"))));
    assert_eq!(app.info.context, "kind-other");
    assert_eq!(app.views.len(), 1);
}

#[test]
fn help_opens_and_closes() {
    let mut app = app();
    type_str(&mut app, "?");
    assert_eq!(app.overlay, Some(Overlay::Help));
    app.update(key(KeyCode::Esc));
    assert!(app.overlay.is_none());
}

#[test]
fn ctrl_c_quits_from_an_overlay_or_prompt() {
    let mut app = app();
    type_str(&mut app, "?");
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL))));
    assert!(app.should_quit());
}

fn readonly_app() -> App {
    let mut app = App::new(FakeCluster::info(), "default".into(), true);
    app.start();
    app
}

fn ctrl(c: char) -> AppEvent {
    AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)))
}

fn confirm_yes(app: &mut App) -> Vec<Effect> {
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("expected a confirmation, got {:?}", app.overlay) };
    assert!(!c.focus_yes, "confirmations start on Cancel");
    app.update(key(KeyCode::Right));
    app.update(key(KeyCode::Enter))
}

#[test]
fn delete_asks_first_and_cancel_is_the_default() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |_| {})]);
    assert!(app.update(ctrl('d')).is_empty());
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
    assert_eq!(c.lines[0], "Delete pod default/web-1?");
    // Enter right away hits Cancel.
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_none());
    // Esc cancels too.
    app.update(ctrl('d'));
    assert!(app.update(key(KeyCode::Esc)).is_empty());
    app.update(ctrl('d'));
    let effects = confirm_yes(&mut app);
    let [Effect::DeleteMany { targets, force: false }] = &effects[..] else { panic!("{effects:?}") };
    let [t] = &targets[..] else { panic!() };
    assert_eq!((t.name.as_str(), t.namespace.as_deref()), ("web-1", Some("default")));
}

fn space(app: &mut App) {
    app.update(key(KeyCode::Char(' ')));
}

fn pod_rows(n: usize) -> Vec<RowRef> {
    (0..n).map(|i| row_with(&format!("p{i}"), "shop", |_| {})).collect()
}

fn confirm_lines(app: &App) -> Vec<String> {
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("expected a confirmation, got {:?}", app.overlay) };
    c.lines.clone()
}

#[test]
fn space_marks_and_ctrl_d_deletes_the_marked_rows() {
    let mut app = app();
    set_rows(&mut app, pod_rows(8));
    for _ in 0..3 {
        space(&mut app);
    }
    assert_eq!(top_table(&app).model.marked_count(), 3);
    assert_eq!(top_table(&app).model.cursor(), 3, "space moves down");
    app.update(ctrl('d'));
    assert_eq!(confirm_lines(&app), vec!["Delete 3 pods?", "shop/p0", "shop/p1", "shop/p2"]);
    let effects = confirm_yes(&mut app);
    let [Effect::DeleteMany { targets, force: false }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(targets.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["p0", "p1", "p2"]);
    assert_eq!(top_table(&app).model.marked_count(), 0, "marks are spent");
}

#[test]
fn a_bulk_confirmation_lists_five_and_counts_the_rest() {
    let mut app = app();
    set_rows(&mut app, pod_rows(8));
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Null, KeyModifiers::NONE))));
    assert_eq!(top_table(&app).model.marked_count(), 1, "ctrl-space without an anchor marks the row");
    app.update(key(KeyCode::Char('G')));
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL))));
    assert_eq!(top_table(&app).model.marked_count(), 8);
    app.update(ctrl('k'));
    let lines = confirm_lines(&app);
    assert_eq!(lines[0], "Kill 8 pods? (grace period 0)");
    assert_eq!(lines.len(), 1 + 5 + 1);
    assert_eq!(lines[6], "…and 3 more");
    let effects = confirm_yes(&mut app);
    let [Effect::DeleteMany { targets, force: true }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(targets.len(), 8);
}

#[test]
fn ctrl_backslash_and_ctrl_4_clear_the_marks() {
    let mut app = app();
    set_rows(&mut app, pod_rows(3));
    space(&mut app);
    app.update(ctrl('\\'));
    assert_eq!(top_table(&app).model.marked_count(), 0);
    space(&mut app);
    app.update(ctrl('4'));
    assert_eq!(top_table(&app).model.marked_count(), 0);
}

#[test]
fn marked_rows_that_disappear_are_not_deleted() {
    let mut app = app();
    set_rows(&mut app, pod_rows(3));
    space(&mut app);
    space(&mut app);
    set_rows(&mut app, pod_rows(3)[1..].to_vec());
    app.update(ctrl('d'));
    assert_eq!(confirm_lines(&app)[0], "Delete pod shop/p1?", "one left, so the single wording");
}

#[test]
fn kill_without_marks_asks_about_the_selected_pod() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("x", "shop", |_| {})]);
    app.update(ctrl('k'));
    assert_eq!(confirm_lines(&app), vec!["Kill pod shop/x? (grace period 0)"]);
    assert!(app.update(key(KeyCode::Enter)).is_empty(), "starts on Cancel");
    app.update(ctrl('k'));
    let effects = confirm_yes(&mut app);
    let [Effect::DeleteMany { targets, force: true }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(targets.len(), 1);
}

#[test]
fn readonly_refuses_delete_and_kill() {
    let mut app = App::new(crate::cluster::fake::FakeCluster::info(), "default".into(), true);
    app.start();
    set_rows(&mut app, pod_rows(2));
    space(&mut app);
    for k in ['d', 'k'] {
        assert!(app.update(ctrl(k)).is_empty());
        assert!(app.overlay.is_none());
        assert_eq!(app.flash.as_ref().unwrap().text, "read-only mode: changes are disabled");
        app.flash = None;
    }
}

#[test]
fn deleting_a_namespace_warns_about_its_contents() {
    let mut app = app();
    type_str(&mut app, ":ns\n");
    set_rows(&mut app, vec![row_with("shop", "", |_| {})]);
    app.update(ctrl('d'));
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
    assert!(c.lines.iter().any(|l| l.contains("Everything in the namespace")), "{:?}", c.lines);
    let effects = confirm_yes(&mut app);
    let [Effect::DeleteMany { targets, .. }] = &effects[..] else { panic!() };
    assert_eq!(targets[0].namespace, None);
}

#[test]
fn scale_asks_for_replicas_then_confirms() {
    let mut app = app();
    type_str(&mut app, ":deploy shop\n");
    let mut row = Row { key: "w".into(), name: "web".into(), namespace: "shop".into(), ..Row::default() };
    row.cells = vec!["2/3".into(), "3".into(), "2".into(), String::new()].into();
    set_rows(&mut app, vec![Arc::new(row)]);
    type_str(&mut app, "s");
    let Some(Overlay::Input(i)) = &app.overlay else { panic!("{:?}", app.overlay) };
    assert!(matches!(i.action, InputFor::Scale { current: Some(3), .. }), "{:?}", i.action);
    assert_eq!(i.input, "3");
    app.update(key(KeyCode::Backspace));
    type_str(&mut app, "x5");
    let Some(Overlay::Input(i)) = &app.overlay else { panic!() };
    assert_eq!(i.input, "5", "only digits");
    app.update(key(KeyCode::Enter));
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
    assert_eq!(c.lines[0], "Scale deployment shop/web from 3 to 5 replicas?");
    let effects = confirm_yes(&mut app);
    assert!(matches!(&effects[..], [Effect::Scale(t, 5)] if t.name == "web"), "{effects:?}");
}

#[test]
fn scaling_to_the_same_count_does_nothing() {
    let mut app = app();
    type_str(&mut app, ":deploy shop\n");
    let mut row = Row { key: "w".into(), name: "web".into(), namespace: "shop".into(), ..Row::default() };
    row.cells = vec!["3/3".into(), "3".into(), "3".into(), String::new()].into();
    set_rows(&mut app, vec![Arc::new(row)]);
    type_str(&mut app, "s");
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn restart_only_for_workloads() {
    let mut app = app();
    type_str(&mut app, ":deploy shop\n");
    set_rows(&mut app, vec![row_with("web", "shop", |_| {})]);
    type_str(&mut app, "r");
    let effects = confirm_yes(&mut app);
    assert!(matches!(&effects[..], [Effect::Restart(t)] if t.label() == "deployment shop/web"), "{effects:?}");
    type_str(&mut app, ":cm shop\n");
    set_rows(&mut app, vec![row_with("c", "shop", |_| {})]);
    assert!(type_str(&mut app, "r").is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn s_on_a_pod_opens_a_shell_asking_which_container() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |r| r.containers = vec!["app".into()].into())]);
    let effects = type_str(&mut app, "s");
    let [Effect::Shell(t)] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((t.pod.as_str(), t.container.as_deref()), ("web-1", Some("app")));
    assert!(effects[0].takes_terminal());

    set_rows(
        &mut app,
        vec![row_with("duo", "default", |r| r.containers = vec!["main".into(), "sidecar".into()].into())],
    );
    assert!(type_str(&mut app, "s").is_empty());
    type_str(&mut app, "j");
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(&effects[..], [Effect::Shell(t)] if t.container.as_deref() == Some("sidecar")), "{effects:?}");
}

#[test]
fn e_edits_the_selected_object_or_the_one_shown() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |_| {})]);
    let effects = type_str(&mut app, "e");
    assert!(matches!(&effects[..], [Effect::Edit(t, _)] if t.name == "web-1"));
    assert!(effects[0].takes_terminal());
    type_str(&mut app, "y");
    let effects = type_str(&mut app, "e");
    assert!(matches!(&effects[..], [Effect::Edit(t, _)] if t.name == "web-1"), "from the YAML view too");
}

#[test]
fn readonly_refuses_every_change() {
    let mut app = readonly_app();
    set_rows(&mut app, vec![row_with("web-1", "default", |r| r.containers = vec!["app".into()].into())]);
    assert!(app.update(ctrl('d')).is_empty());
    for k in ["e", "s", "r"] {
        assert!(type_str(&mut app, k).is_empty(), "{k}");
    }
    assert!(app.overlay.is_none());
    assert!(app.flash.as_ref().unwrap().text.contains("read-only"));
    // Reading still works.
    assert!(matches!(type_str(&mut app, "y")[..], [Effect::Fetch { .. }]));
    assert!(type_str(&mut app, "e").is_empty(), "no edit from YAML either");
}

#[test]
fn results_are_flashed() {
    let mut app = app();
    app.update(AppEvent::Done(Ok("deleted pod default/web-1".into())));
    assert_eq!(app.flash.as_ref().map(|f| (f.text.as_str(), f.is_error())), Some(("deleted pod default/web-1", false)));
    app.update(AppEvent::Resumed(Err("edit cancelled; the last attempt failed: conflict".into())));
    assert!(app.flash.as_ref().unwrap().is_error());
}

#[test]
fn picker_start_then_switch() {
    let mut app = App::picker(
        FakeCluster::new().contexts_list(),
        false,
        Some("no context named \"x\"".into()),
        Default::default(),
    );
    // Nothing reaches a cluster: only the title is set.
    assert!(matches!(&app.start()[..], [Effect::SetTitle(t)] if t == "k9s-rs"));
    assert_eq!(top_table(&app).title(), "contexts");
    assert_eq!(top_table(&app).model.len(), 2);
    let flash = app.flash.as_ref().unwrap();
    assert!(!flash.is_error() && flash.text.contains("no context named"), "{flash:?}");
    // Esc doesn't pop the only view.
    app.update(key(KeyCode::Esc));
    assert_eq!(app.views.len(), 1);
    type_str(&mut app, "j");
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(&effects[..], [Effect::SwitchContext(n)] if n == "kind-other"), "{effects:?}");
    let other = ClusterInfo { context: "kind-other".into(), namespace: "infra".into(), ..FakeCluster::info() };
    let effects = app.update(AppEvent::ContextSwitched {
        info: other,
        contexts: FakeCluster::new().contexts_list(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    assert!(effects.iter().any(|e| matches!(e, Effect::FetchServerVersion)));
    assert!(effects.iter().any(|e| matches!(e, Effect::Watch { kind, .. } if kind.plural == "pods")));
    assert_eq!(app.info.context, "kind-other");
    assert_eq!(top_table(&app).title(), "pods(infra)");
}

#[test]
fn picker_quits_on_q() {
    let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    app.start();
    assert!(app.flash.is_none());
    type_str(&mut app, "q");
    assert!(app.should_quit());
}

fn with_crontab() -> Vec<ResourceKind> {
    let mut kinds = Registry::builtin().kinds().to_vec();
    let mut ct = kinds[0].clone();
    (ct.group, ct.kind, ct.plural, ct.singular, ct.short_names) =
        ("stable.example.com".into(), "CronTab".into(), "crontabs".into(), "crontab".into(), vec!["ct".into()]);
    kinds.push(ct);
    kinds
}

fn started(resource: Option<&str>, all_namespaces: bool) -> (App, Vec<Effect>) {
    let mut app = App::new(FakeCluster::info(), "shop".into(), false);
    app.start_view = StartView { resource: resource.map(Into::into), namespace: None, all_namespaces };
    let effects = app.start();
    (app, effects)
}

#[test]
fn start_opens_the_requested_view() {
    let (app, effects) = started(Some("deploy"), false);
    assert!(matches!(&effects[2], Effect::Watch { kind, params, .. }
        if kind.plural == "deployments" && params.namespace.as_deref() == Some("shop")));
    assert_eq!(top_table(&app).title(), "deployments(shop)");
    let (app, effects) = started(Some("deploy"), true);
    assert!(matches!(&effects[2], Effect::Watch { params, .. } if params.namespace.is_none()));
    assert_eq!(top_table(&app).title(), "deployments(all)");
    let (app, _) = started(None, true);
    assert_eq!(top_table(&app).title(), "pods(all)");
}

#[test]
fn unknown_start_resource_waits_for_discovery() {
    let (mut app, effects) = started(Some("ct"), true);
    assert_eq!(effects.len(), 4, "version + discovery + namespaces + title: {effects:?}");
    assert!(matches!(effects[2], Effect::ListNamespaces { .. }));
    assert!(app.views.is_empty());
    assert!(app.progress_line().is_some_and(|l| l.contains("\"ct\"")), "{:?}", app.in_flight);
    // The disk cache doesn't know it: keep waiting.
    let effects = app.update(AppEvent::Discovered { kinds: Registry::builtin().kinds().to_vec(), fresh: false });
    assert!(effects.is_empty() && app.views.is_empty());
    assert_eq!(app.in_flight.len(), 1, "still waiting");
    // Fresh discovery does.
    let effects = app.update(AppEvent::Discovered { kinds: with_crontab(), fresh: true });
    assert!(
        matches!(&effects[..], [Effect::Watch { kind, params, .. }, Effect::SetTitle(_)]
        if kind.group == "stable.example.com" && params.namespace.is_none()),
        "{effects:?}"
    );
    // Done: later discoveries don't reopen anything.
    assert!(app.update(AppEvent::Discovered { kinds: with_crontab(), fresh: true }).is_empty());
    assert_eq!(app.views.len(), 1);
}

#[test]
fn start_resource_found_in_the_cache_opens_at_once() {
    let (mut app, _) = started(Some("ct"), false);
    let effects = app.update(AppEvent::Discovered { kinds: with_crontab(), fresh: false });
    assert!(matches!(&effects[..], [Effect::Watch { kind, .. }] if kind.plural == "crontabs"), "{effects:?}");
}

#[test]
fn start_resource_still_unknown_after_fresh_discovery_opens_pods() {
    let (mut app, _) = started(Some("nope"), false);
    let effects = app.update(AppEvent::Discovered { kinds: Registry::builtin().kinds().to_vec(), fresh: true });
    assert!(matches!(&effects[..], [Effect::Watch { kind, .. }] if kind.plural == "pods"), "{effects:?}");
    let flash = app.flash.as_ref().unwrap();
    assert!(flash.is_error() && flash.text.contains("unknown resource \"nope\""), "{flash:?}");
}

#[test]
fn picker_start_applies_the_start_view_to_the_first_context_only() {
    let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    app.start_view =
        StartView { resource: Some("deploy".into()), namespace: Some("shop".into()), all_namespaces: false };
    app.start();
    let info = |ns: &str| ClusterInfo { context: "kind-other".into(), namespace: ns.into(), ..FakeCluster::info() };
    app.update(AppEvent::ContextSwitched {
        info: info("infra"),
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    assert_eq!(top_table(&app).title(), "deployments(shop)");
    // A later :ctx switch opens pods in the new context's namespace.
    app.update(AppEvent::ContextSwitched {
        info: info("infra"),
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    assert_eq!(top_table(&app).title(), "pods(infra)");
}

#[test]
fn picker_start_with_all_namespaces() {
    let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    app.start_view = StartView { resource: None, namespace: None, all_namespaces: true };
    app.start();
    let other = ClusterInfo { context: "kind-other".into(), namespace: "infra".into(), ..FakeCluster::info() };
    app.update(AppEvent::ContextSwitched {
        info: other,
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    assert_eq!(top_table(&app).title(), "pods(all)");
}

#[test]
fn discovery_failure_opens_pods_instead_of_waiting_forever() {
    let (mut app, _) = started(Some("ct"), true);
    let effects = app.update(AppEvent::DiscoveryFailed { error: "boom".into(), quiet: false });
    assert!(
        matches!(&effects[..], [Effect::Watch { kind, params, .. }, Effect::SetTitle(t)]
        if kind.plural == "pods" && params.namespace.is_none() && t.ends_with("/all")),
        "{effects:?}"
    );
    let flash = app.flash.as_ref().unwrap();
    assert!(flash.is_error() && flash.text.contains("discovery failed"), "{flash:?}");
    // Nothing pending any more.
    assert!(app.update(AppEvent::Discovered { kinds: with_crontab(), fresh: true }).is_empty());
    assert_eq!(top_table(&app).title(), "pods(all)");
}

#[test]
fn pending_start_never_replaces_what_the_user_opened() {
    for resolve in [
        AppEvent::Discovered { kinds: with_crontab(), fresh: true },
        AppEvent::Discovered { kinds: Registry::builtin().kinds().to_vec(), fresh: true },
        AppEvent::DiscoveryFailed { error: "boom".into(), quiet: false },
    ] {
        let (mut app, _) = started(Some("ct"), false);
        type_str(&mut app, ":deploy\n");
        let effects = app.update(resolve);
        assert!(!effects.iter().any(|e| matches!(e, Effect::Watch { .. })), "{effects:?}");
        assert_eq!(app.views.len(), 1);
        assert_eq!(top_table(&app).title(), "deployments(shop)");
        // Dropped, not retried.
        assert!(app.update(AppEvent::Discovered { kinds: with_crontab(), fresh: true }).is_empty());
    }
}

#[test]
fn quiet_discovery_failure_still_resolves_the_start_without_flashing() {
    let (mut app, _) = started(Some("ct"), false);
    // The cache didn't know "ct" either.
    app.update(AppEvent::Discovered { kinds: Registry::builtin().kinds().to_vec(), fresh: false });
    assert!(app.views.is_empty());
    let effects = app.update(AppEvent::DiscoveryFailed { error: "boom".into(), quiet: true });
    assert!(matches!(&effects[..], [Effect::Watch { kind, .. }] if kind.plural == "pods"), "{effects:?}");
    assert_eq!(top_table(&app).title(), "pods(shop)");
    assert!(app.flash.is_none(), "{:?}", app.flash);
}

#[test]
fn waiting_for_discovery_is_in_flight_until_the_start_view_opens() {
    let (mut app, _) = started(Some("ct"), false);
    // Pending, not done: a spinner, not a ✓.
    assert!(app.flash.is_none(), "{:?}", app.flash);
    assert_eq!(app.progress_line().as_deref(), Some("⠋ waiting for discovery to find \"ct\"… · 0s"));
    assert_eq!(app.waiting_for(), Some("ct"));
    app.update(AppEvent::Discovered { kinds: with_crontab(), fresh: true });
    assert!(app.flash.is_none(), "{:?}", app.flash);
    assert_eq!(app.progress_line(), None);
    assert_eq!(app.waiting_for(), None);
}

#[test]
fn waiting_for_discovery_that_fails_ends_in_the_error_flash() {
    let (mut app, _) = started(Some("ct"), false);
    app.update(AppEvent::DiscoveryFailed { error: "boom".into(), quiet: false });
    assert!(app.in_flight.is_empty());
    assert!(app.flash.as_ref().is_some_and(|f| f.is_error() && f.text.contains("boom")), "{:?}", app.flash);
}

#[test]
fn progress_shows_until_its_action_finishes_even_on_error() {
    let mut app = app();
    let t0 = Instant::now();
    app.update(AppEvent::Tick(t0));
    app.update(AppEvent::Progress { id: 7, text: "deleting 0/5 pods".into() });
    assert_eq!(app.progress_line().as_deref(), Some("⠋ deleting 0/5 pods · 0s"));
    app.update(AppEvent::Progress { id: 7, text: "deleting 3/5 pods".into() });
    app.update(AppEvent::Tick(t0 + Duration::from_secs(3)));
    assert_eq!(app.progress_line().as_deref(), Some("⠸ deleting 3/5 pods · 3s"));
    app.update(AppEvent::Finished {
        context: "kind-dev".into(),
        id: 7,
        result: Err("deleted 4 of 5 pods: p3: timed out".into()),
    });
    assert_eq!(app.progress_line(), None);
    assert!(app.flash.as_ref().is_some_and(|f| f.is_error() && f.text.starts_with("deleted 4 of 5")));
    app.update(AppEvent::Progress { id: 8, text: "restarting deployment default/web…".into() });
    app.take_dirty();
    app.update(AppEvent::Finished {
        context: "kind-dev".into(),
        id: 8,
        result: Ok("restarting deployment default/web".into()),
    });
    assert!(app.take_dirty());
    assert!(app.in_flight.is_empty());
    assert_eq!(
        app.flash.as_ref().map(|f| (f.level, f.text.as_str())),
        Some((FlashLevel::Info, "restarting deployment default/web"))
    );
}

#[test]
fn a_long_minute_reads_as_minutes() {
    let mut app = app();
    let t0 = Instant::now();
    app.update(AppEvent::Tick(t0));
    app.update(AppEvent::Progress { id: 1, text: "draining n1".into() });
    app.update(AppEvent::Tick(t0 + Duration::from_secs(65)));
    assert_eq!(app.progress_line().as_deref(), Some("⠴ draining n1 · 1m05s"));
}

#[test]
fn several_actions_show_the_newest_and_how_many_more() {
    let mut app = app();
    let t0 = Instant::now();
    app.update(AppEvent::Tick(t0));
    app.update(AppEvent::Progress { id: 1, text: "draining n1".into() });
    app.update(AppEvent::Tick(t0 + Duration::from_secs(5)));
    app.update(AppEvent::Progress { id: 2, text: "deleting 0/2 pods".into() });
    assert_eq!(app.progress_line().as_deref(), Some("⠋ deleting 0/2 pods · 0s · +1 more"));
    // An update to the older one doesn't make it the newest.
    app.update(AppEvent::Progress { id: 1, text: "draining n1 · evicted 1/4".into() });
    assert_eq!(app.progress_line().as_deref(), Some("⠋ deleting 0/2 pods · 0s · +1 more"));
    app.update(AppEvent::Finished { context: "kind-dev".into(), id: 2, result: Ok("deleted 2 pods".into()) });
    assert_eq!(app.progress_line().as_deref(), Some("⠴ draining n1 · evicted 1/4 · 5s"));
}

#[test]
fn the_spinner_turns_with_the_actions_own_age_not_the_ticks() {
    let mut app = app();
    let t0 = Instant::now();
    app.update(AppEvent::Tick(t0));
    app.update(AppEvent::Progress { id: 1, text: "x".into() });
    let frame = |app: &App| app.progress_line().unwrap().chars().next().unwrap();
    // Ticks without time passing don't turn it.
    app.update(AppEvent::Tick(t0));
    app.update(AppEvent::Tick(t0));
    assert_eq!(frame(&app), '⠋');
    for (secs, want) in [(1, '⠙'), (2, '⠹'), (9, '⠏'), (10, '⠋'), (12, '⠹')] {
        app.update(AppEvent::Tick(t0 + Duration::from_secs(secs)));
        assert_eq!(frame(&app), want, "after {secs}s");
    }
    // Started before any clock: counted from the first one.
    let mut app = App::new(FakeCluster::info(), "default".into(), false);
    app.update(AppEvent::Progress { id: 1, text: "x".into() });
    assert_eq!(app.progress_line().as_deref(), Some("⠋ x · 0s"));
    app.update(AppEvent::Tick(t0));
    app.update(AppEvent::Tick(t0 + Duration::from_secs(2)));
    assert_eq!(app.progress_line().as_deref(), Some("⠹ x · 2s"));
}

#[test]
fn a_result_from_another_context_is_flashed_with_its_name() {
    let mut app = app();
    app.update(AppEvent::Finished {
        id: 3,
        context: "staging".into(),
        result: Ok("restarting deployment shop/web".into()),
    });
    let f = app.flash.as_ref().unwrap();
    assert_eq!(
        (f.level, f.origin.as_deref(), f.text.as_str()),
        (FlashLevel::Info, Some("staging"), "restarting deployment shop/web")
    );
    app.update(AppEvent::Finished { id: 4, context: "staging".into(), result: Err("p3: timed out".into()) });
    let f = app.flash.as_ref().unwrap();
    assert_eq!((f.level, f.origin.as_deref()), (FlashLevel::Error, Some("staging")));
    // This context's own results carry no name.
    app.update(AppEvent::Finished { id: 5, context: "kind-dev".into(), result: Ok("scaled".into()) });
    assert_eq!(app.flash.as_ref().unwrap().origin, None);
}

#[test]
fn progress_parts_keep_the_time_and_count_apart_from_the_text() {
    let mut app = app();
    app.update(AppEvent::Progress { id: 1, text: "a".into() });
    app.update(AppEvent::Progress { id: 2, text: "draining n1".into() });
    let p = app.progress().unwrap();
    assert_eq!((p.frame, p.text, p.tail.as_str()), ('⠋', "draining n1", " · 0s · +1 more"));
}

#[test]
fn progress_is_cleared_by_a_context_switch() {
    let mut app = app();
    app.update(AppEvent::Progress { id: 1, text: "draining n1".into() });
    app.update(AppEvent::Progress { id: 2, text: "deleting 0/2 pods".into() });
    app.update(AppEvent::ContextSwitched {
        info: FakeCluster::info(),
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    assert!(app.in_flight.is_empty());
    assert_eq!(app.progress_line(), None);
}

#[test]
fn view_ids_stay_unique_across_a_context_switch() {
    let (mut app, _) = started(None, false);
    let old = top_table(&app).id;
    app.update(AppEvent::ContextSwitched {
        info: FakeCluster::info(),
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    let new = top_table(&app).id;
    assert!(new > old, "{new} vs {old}");
    // A stale event for the old view reaches nothing.
    let stale = vec![std::sync::Arc::new(crate::model::row::Row { name: "ghost".into(), ..Default::default() })];
    app.update(AppEvent::Rows { view: old, rows: stale, relist: true, at: Instant::now() });
    assert_eq!(top_table(&app).model.len(), 0);
}

#[test]
fn the_picker_refuses_resource_commands_but_not_ctx_or_quit() {
    let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    app.start();
    assert!(app.update(AppEvent::Tick(Instant::now())).is_empty());
    type_str(&mut app, ":pods\n");
    assert_eq!(app.views.len(), 1);
    let flash = app.flash.as_ref().unwrap();
    assert!(flash.is_error() && flash.text == "pick a context first", "{flash:?}");
    type_str(&mut app, ":ctx\n");
    assert_eq!(top_table(&app).title(), "contexts");
    type_str(&mut app, ":q\n");
    assert!(app.should_quit());
}

#[test]
fn the_picker_stays_usable_after_a_failed_switch() {
    let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    app.start();
    type_str(&mut app, "j");
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(&effects[..], [Effect::SwitchContext(_)]));
    app.update(AppEvent::ContextFailed("connection refused".into()));
    assert!(app.flash.as_ref().unwrap().is_error());
    assert_eq!(top_table(&app).title(), "contexts");
    type_str(&mut app, "k");
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(&effects[..], [Effect::SwitchContext(n)] if n == "kind-dev"), "{effects:?}");
}

// ---- explain ----------------------------------------------------------------

use crate::model::explain::{Evidence, Finding, Group, Severity};

fn finding(severity: Severity, title: &str, evidence: Evidence) -> Finding {
    grouped(Group::Other, severity, title, evidence)
}

fn grouped(group: Group, severity: Severity, title: &str, evidence: Evidence) -> Finding {
    Finding {
        severity,
        title: title.into(),
        detail: format!("{title} detail"),
        evidence,
        group,
        restart: false,
        note: false,
    }
}

fn crash_container(previous: bool) -> Evidence {
    Evidence::Container {
        namespace: "shop".into(),
        pod: "web-1".into(),
        container: "app".into(),
        previous,
        uid: Some("p-uid".into()),
    }
}

/// An explain view of pod shop/web-1 with `findings` shown.
fn explaining(findings: Vec<Finding>) -> (App, ViewId) {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    let effects = type_str(&mut app, "X");
    let Effect::Explain { view, .. } = effects[0] else { panic!("{effects:?}") };
    app.update(AppEvent::Explained { view, headline: String::new(), report: Ok(findings) });
    (app, view)
}

fn explain_view(app: &App) -> &views::ExplainView {
    match top(app) {
        View::Explain(e) => e,
        _ => panic!("no explain view on top"),
    }
}

#[test]
fn x_opens_explain_and_fetches() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    let effects = type_str(&mut app, "X");
    let Effect::Explain { view, target, kinds } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((target.kind.plural.as_str(), target.name.as_str()), ("pods", "web-1"));
    assert_eq!(target.namespace.as_deref(), Some("shop"));
    assert_eq!(kinds.events.plural, "events");
    let e = explain_view(&app);
    assert!(e.loading && e.findings.is_empty() && e.id == *view);
    assert_eq!(e.title(), "explain pod/web-1");
}

#[test]
fn x_is_allowed_in_readonly_and_on_a_container_explains_its_pod() {
    let mut app = App::new(FakeCluster::info(), "default".into(), true);
    app.start();
    set_rows(&mut app, vec![row_with("web-1", "shop", |r| r.containers = vec!["app".into(), "side".into()].into())]);
    type_str(&mut app, "\n");
    set_rows(&mut app, vec![row_with("side", "shop", |_| {})]);
    let effects = type_str(&mut app, "X");
    let Effect::Explain { target, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((target.kind.plural.as_str(), target.name.as_str()), ("pods", "web-1"));
}

#[test]
fn explained_findings_show_and_enter_describes_the_evidence() {
    let (mut app, view) = explaining(vec![
        finding(Severity::Error, "crash loop", crash_container(true)),
        finding(
            Severity::Warn,
            "other pod",
            Evidence::Object { kind: "pods".into(), namespace: Some("shop".into()), name: "web-2".into(), uid: None },
        ),
    ]);
    let e = explain_view(&app);
    assert!(!e.loading && e.findings.len() == 2 && e.selected == 0);
    // A container's evidence is described through its pod.
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Fetch { target, what, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((target.kind.plural.as_str(), target.name.as_str()), ("pods", "web-1"));
    assert_eq!(*what, TextKind::Describe);
    assert!(matches!(top(&app), View::Text(_)));
    app.update(key(KeyCode::Esc));
    assert_eq!(app.top().unwrap().id(), view, "esc goes back to the report");
    type_str(&mut app, "j");
    assert_eq!(explain_view(&app).selected, 1);
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Fetch { target, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(target.name, "web-2");
    app.update(key(KeyCode::Esc));
    // Selection stops at the ends.
    type_str(&mut app, "jjj");
    assert_eq!(explain_view(&app).selected, 1);
    type_str(&mut app, "gk");
    assert_eq!(explain_view(&app).selected, 0);
    type_str(&mut app, "G");
    assert_eq!(explain_view(&app).selected, 1);
}

#[test]
fn enter_on_a_finding_without_evidence_flashes() {
    let (mut app, _) = explaining(vec![finding(Severity::Info, "No problems found", Evidence::None)]);
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert!(app.flash.is_some());
    assert!(matches!(top(&app), View::Explain(_)));
}

#[test]
fn l_on_a_crash_loop_finding_opens_previous_logs() {
    let (mut app, _) = explaining(vec![finding(Severity::Error, "crash loop", crash_container(true))]);
    let effects = type_str(&mut app, "l");
    let Effect::Logs { target, opts, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((target.pod.as_str(), target.container.as_deref()), ("web-1", Some("app")));
    assert!(opts.previous && !opts.follow);
    assert!(matches!(top(&app), View::Logs(l) if l.previous));
}

#[test]
fn enter_on_a_restart_finding_opens_previous_logs_and_on_others_describes() {
    let mut f = finding(Severity::Warn, "app: restarted 4s ago", crash_container(true));
    f.restart = true;
    let (mut app, _) = explaining(vec![f]);
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Logs { opts, .. } = &effects[0] else { panic!("{effects:?}") };
    assert!(opts.previous && !opts.follow);
}

#[test]
fn enter_on_an_older_restart_info_line_opens_previous_logs() {
    let mut f = finding(Severity::Info, "app: last restarted 1h12m ago (Error, exit code 20)", crash_container(true));
    f.restart = true;
    let (mut app, _) = explaining(vec![f]);
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Logs { opts, .. } = &effects[0] else { panic!("{effects:?}") };
    assert!(opts.previous && !opts.follow);
}

#[test]
fn l_opens_live_logs_of_a_container_a_pods_containers_and_elsewhere_flashes() {
    let pod = Evidence::Object {
        kind: "pods".into(),
        namespace: Some("shop".into()),
        name: "web-1".into(),
        uid: Some("p-uid".into()),
    };
    let node = Evidence::Object { kind: "nodes".into(), namespace: None, name: "n1".into(), uid: None };
    let (mut app, _) = explaining(vec![
        finding(Severity::Error, "a", crash_container(false)),
        finding(Severity::Error, "b", pod),
        finding(Severity::Error, "c", node),
    ]);
    let effects = type_str(&mut app, "l");
    let Effect::Logs { opts, .. } = &effects[0] else { panic!("{effects:?}") };
    assert!(opts.follow && !opts.previous);
    app.update(key(KeyCode::Esc));
    type_str(&mut app, "j");
    // A whole pod: pick its container in the containers table.
    let effects = type_str(&mut app, "l");
    let Effect::Watch { params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(params.field_selector.as_deref(), Some("metadata.name=web-1"));
    assert_eq!(top_table(&app).title(), "containers(shop/web-1)");
    app.update(key(KeyCode::Esc));
    type_str(&mut app, "j");
    assert!(type_str(&mut app, "l").is_empty());
    assert!(matches!(top(&app), View::Explain(_)));
    assert!(app.flash.as_ref().unwrap().text.contains("logs"));
}

#[test]
fn capital_e_opens_the_events_of_a_finding_newest_first() {
    let events = Evidence::Events { namespace: Some("shop".into()), uid: "u-1".into(), label: "pod web-1".into() };
    let (mut app, _) =
        explaining(vec![finding(Severity::Warn, "events", events), finding(Severity::Info, "plain", Evidence::None)]);
    let effects = type_str(&mut app, "E");
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "events");
    assert_eq!(params.namespace.as_deref(), Some("shop"));
    assert_eq!(params.field_selector.as_deref(), Some("involvedObject.uid=u-1"));
    let t = top_table(&app);
    assert_eq!(t.title(), "events(shop) events of pod web-1");
    let sort = t.model.sort();
    assert_eq!(
        t.model.columns.columns[match sort.key {
            SortKey::Column(c) => c,
            _ => panic!("sorted by a column"),
        }]
        .name,
        "LAST SEEN"
    );
    assert!(!sort.desc, "the first age sort is newest first");
    app.update(key(KeyCode::Esc));
    type_str(&mut app, "j");
    assert!(type_str(&mut app, "E").is_empty());
    assert_eq!(app.flash.as_ref().unwrap().text, "no events link for this finding");
}

#[test]
fn colon_events_opens_sorted_by_last_seen_newest_first() {
    let mut app = app();
    type_str(&mut app, ":events\n");
    let t = top_table(&app);
    assert_eq!(t.kind.plural, "events");
    let sort = t.model.sort();
    let SortKey::Column(c) = sort.key else { panic!("sorted by a column") };
    assert_eq!(t.model.columns.columns[c].name, "LAST SEEN");
    assert!(!sort.desc, "ascending age is newest first");
}

#[test]
fn n_on_an_events_table_keeps_a_valid_cursor() {
    let mut app = app();
    type_str(&mut app, ":events\n");
    let t = top_table(&app);
    let id = t.id;
    let cells = |seen: &str| vec![seen.to_string(), "Normal".into(), "Pulled".into(), "pod/web".into(), "m".into()];
    let rows =
        ["1", "2", "3"].iter().map(|s| row_with(&format!("ev-{s}"), "shop", |r| r.cells = cells(s).into())).collect();
    app.update(AppEvent::Rows { view: id, rows, relist: true, at: std::time::Instant::now() });
    type_str(&mut app, "jN");
    let t = top_table(&app);
    assert_eq!(t.model.sort().key, SortKey::Name);
    assert!(t.model.cursor() < t.model.len());
}

#[test]
fn r_refreshes_and_keeps_the_old_findings_until_the_new_report() {
    let (mut app, view) = explaining(vec![finding(Severity::Error, "crash loop", crash_container(true))]);
    let effects = type_str(&mut app, "r");
    let Effect::Explain { view: v, target, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((*v, target.name.as_str()), (view, "web-1"));
    let e = explain_view(&app);
    assert!(e.loading && e.findings.len() == 1, "old findings stay meanwhile");
    app.update(AppEvent::Explained {
        view,
        headline: String::new(),
        report: Ok(vec![finding(Severity::Info, "fine", Evidence::None)]),
    });
    let e = explain_view(&app);
    assert!(!e.loading && e.findings[0].title == "fine");
}

#[test]
fn a_failed_report_shows_the_error_and_no_stale_findings() {
    let (mut app, view) = explaining(vec![finding(Severity::Error, "crash loop", crash_container(true))]);
    type_str(&mut app, "r");
    app.update(AppEvent::Explained { view, headline: String::new(), report: Err("pods \"web-1\" not found".into()) });
    let e = explain_view(&app);
    assert!(!e.loading && e.findings.is_empty());
    assert_eq!(e.error.as_deref(), Some("pods \"web-1\" not found"));
    // Keys on an empty report do nothing.
    assert!(type_str(&mut app, "l").is_empty());
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    // A later good report clears the error.
    app.update(AppEvent::Explained {
        view,
        headline: String::new(),
        report: Ok(vec![finding(Severity::Info, "fine", Evidence::None)]),
    });
    assert!(explain_view(&app).error.is_none());
}

#[test]
fn esc_goes_back_stopping_the_task() {
    let (mut app, view) = explaining(vec![finding(Severity::Info, "x", Evidence::None)]);
    let effects = app.update(key(KeyCode::Esc));
    assert!(matches!(effects[..], [Effect::Unwatch(id)] if id == view));
    assert!(matches!(top(&app), View::Table(_)));
}

#[test]
fn a_late_report_for_a_closed_view_is_ignored() {
    let (mut app, view) = explaining(vec![]);
    app.update(key(KeyCode::Esc));
    app.update(AppEvent::Explained { view, headline: String::new(), report: Ok(vec![]) });
    assert!(matches!(top(&app), View::Table(_)));
}

#[test]
fn capital_e_on_container_and_object_findings_opens_their_events() {
    let pod = Evidence::Object {
        kind: "pods".into(),
        namespace: Some("shop".into()),
        name: "web-2".into(),
        uid: Some("u-2".into()),
    };
    let (mut app, _) = explaining(vec![
        finding(Severity::Error, "crash loop", crash_container(true)),
        finding(Severity::Warn, "pod", pod),
    ]);
    let effects = type_str(&mut app, "E");
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "events");
    assert_eq!(params.namespace.as_deref(), Some("shop"));
    assert_eq!(params.field_selector.as_deref(), Some("involvedObject.uid=p-uid"));
    assert_eq!(top_table(&app).title(), "events(shop) events of pod/web-1");
    app.update(key(KeyCode::Esc));
    type_str(&mut app, "j");
    let effects = type_str(&mut app, "E");
    let Effect::Watch { params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(params.field_selector.as_deref(), Some("involvedObject.uid=u-2"));
    assert_eq!(top_table(&app).title(), "events(shop) events of pod/web-2");
}

#[test]
fn capital_e_without_an_uid_flashes() {
    let no_uid = Evidence::Object { kind: "jobs".into(), namespace: Some("shop".into()), name: "j".into(), uid: None };
    let (mut app, _) =
        explaining(vec![finding(Severity::Error, "a", no_uid), finding(Severity::Info, "b", Evidence::None)]);
    assert!(type_str(&mut app, "E").is_empty());
    assert_eq!(app.flash.as_ref().unwrap().text, "no events link for this finding");
}

#[test]
fn details_wrap_by_default_and_w_clips() {
    let (mut app, _) = explaining(vec![]);
    assert!(explain_view(&app).wrap);
    type_str(&mut app, "w");
    assert!(!explain_view(&app).wrap);
}

#[test]
fn e_opens_events_for_the_selected_row() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "shop", |r| r.key = "uid-1".into())]);
    let effects = type_str(&mut app, "E");
    let Effect::Watch { params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(params.field_selector.as_deref(), Some("involvedObject.uid=uid-1"));
    assert_eq!(params.namespace.as_deref(), Some("shop"));
    assert_eq!(top_table(&app).title(), "events(shop) events of pod/web-1");
}

#[test]
fn e_on_a_container_row_opens_the_pods_events() {
    let mut app = app();
    set_rows(
        &mut app,
        vec![row_with("web-1", "shop", |r| {
            r.key = "uid-1".into();
            r.containers = vec!["app".into()].into();
        })],
    );
    type_str(&mut app, "\n");
    set_rows(&mut app, vec![row_with("app", "shop", |r| r.key = "uid-1/app".into())]);
    let effects = type_str(&mut app, "E");
    let Effect::Watch { params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(params.field_selector.as_deref(), Some("involvedObject.uid=uid-1"));
    assert!(top_table(&app).title().ends_with("events of pod/web-1"));
}

#[test]
fn e_without_a_uid_flashes() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    let effects = type_str(&mut app, "E");
    assert!(effects.is_empty());
    let f = app.flash.as_ref().unwrap();
    assert!(f.is_error() && f.text.contains("no uid for this object"));
}

#[test]
fn colon_explain_does_what_x_does_on_the_selected_row() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    let effects = app.run("explain");
    let Effect::Explain { target, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((target.kind.plural.as_str(), target.name.as_str()), ("pods", "web-1"));
    assert_eq!(target.namespace.as_deref(), Some("shop"));
    assert_eq!(explain_view(&app).title(), "explain pod/web-1");
}

#[test]
fn colon_explain_without_a_selection_flashes() {
    let mut app = app();
    set_rows(&mut app, vec![]);
    assert!(app.run("explain").is_empty());
    assert_eq!(app.flash.as_ref().unwrap().text, "nothing selected");
    assert!(matches!(top(&app), View::Table(_)));
}

#[test]
fn an_events_finding_without_an_uid_flashes_instead_of_watching_everything() {
    let events = Evidence::Events { namespace: Some("shop".into()), uid: String::new(), label: "pod web-1".into() };
    let (mut app, _) = explaining(vec![finding(Severity::Warn, "events", events)]);
    assert!(type_str(&mut app, "E").is_empty());
    assert_eq!(app.flash.as_ref().unwrap().text, "no events link for this finding");
    assert!(matches!(top(&app), View::Explain(_)));
}

fn ctrl_u(app: &mut App) {
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('u'), KeyModifiers::CONTROL))));
}

/// The last watch asked for (a namespace save and a title may follow it).
fn watch_params(effects: &[Effect]) -> &WatchParams {
    match effects.iter().rfind(|e| !matches!(e, Effect::SaveNamespaces { .. } | Effect::SetTitle(_))) {
        Some(Effect::Watch { params, .. }) => params,
        other => panic!("{other:?}"),
    }
}

#[test]
fn label_filter_rewatches_with_the_selector_on_enter() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web", "shop", |_| {}), row_with("db", "shop", |_| {})]);
    let old = top_table(&app).id;
    type_str(&mut app, "/-l app=web");
    assert_eq!(top_table(&app).model.len(), 2, "not applied while typing");
    assert!(top_table(&app).model.filter().is_none());
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(effects[0], Effect::Unwatch(id) if id == old), "{effects:?}");
    let Effect::Watch { kind, params, .. } = &effects[1] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "pods");
    assert_eq!(params.label_selector.as_deref(), Some("app=web"));
    assert_eq!(params.namespace.as_deref(), Some("default"));
    assert_eq!(top_table(&app).label_filter.as_deref(), Some("app=web"));
    assert_eq!(app.views.len(), 1);
}

#[test]
fn label_filter_keeps_the_row_filter_and_faults() {
    let mut app = app();
    type_str(&mut app, "/web\n");
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL))));
    type_str(&mut app, "/");
    ctrl_u(&mut app);
    type_str(&mut app, "-l app=web\n");
    assert_eq!(top_table(&app).model.filter().map(|f| f.raw.as_str()), Some("web"));
    assert!(top_table(&app).model.faults_only());
    assert_eq!(top_table(&app).label_filter.as_deref(), Some("app=web"));
}

#[test]
fn label_filter_esc_in_the_prompt_changes_nothing() {
    let mut app = app();
    type_str(&mut app, "/-l app=web");
    assert!(app.update(key(KeyCode::Esc)).is_empty());
    assert!(app.prompt.is_none());
    assert!(top_table(&app).label_filter.is_none());
}

#[test]
fn label_filter_is_anded_with_a_drill_selector() {
    let mut app = app();
    type_str(&mut app, ":deploy shop\n");
    set_rows(&mut app, vec![row_with("web", "shop", |r| r.selector = Some("app=web".into()))]);
    app.update(key(KeyCode::Enter));
    let effects = type_str(&mut app, "/-l tier=fe\n");
    assert_eq!(watch_params(&effects).label_selector.as_deref(), Some("app=web,tier=fe"));
    assert_eq!(top_table(&app).selector.as_deref(), Some("app=web"));
    assert_eq!(top_table(&app).title(), "pods(shop) deployment/web");
    assert_eq!(app.views.len(), 2);
    // Clearing restores the drill selector alone.
    let effects = app.update(key(KeyCode::Esc));
    assert_eq!(watch_params(&effects).label_selector.as_deref(), Some("app=web"));
    assert!(top_table(&app).label_filter.is_none());
    assert_eq!(app.views.len(), 2, "still drilled down");
}

#[test]
fn esc_drops_the_label_filter_after_the_row_filter() {
    let mut app = app();
    let ctrl_z = || AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL)));
    app.update(ctrl_z());
    type_str(&mut app, "/web\n/");
    ctrl_u(&mut app);
    type_str(&mut app, "-l app=web\n");
    type_str(&mut app, "/web\n");
    assert!(app.update(key(KeyCode::Esc)).is_empty());
    assert!(top_table(&app).model.filter().is_none(), "row filter first");
    assert!(top_table(&app).label_filter.is_some());
    let effects = app.update(key(KeyCode::Esc));
    assert!(matches!(effects[0], Effect::Unwatch(_)), "{effects:?}");
    assert_eq!(watch_params(&effects).label_selector, None);
    assert!(top_table(&app).label_filter.is_none());
    assert!(top_table(&app).model.faults_only(), "faults survive the re-watch");
    app.update(key(KeyCode::Esc));
    assert!(!top_table(&app).model.faults_only());
}

#[test]
fn an_empty_label_selector_clears_the_label_filter() {
    let mut app = app();
    type_str(&mut app, "/-l app=web\n");
    let effects = type_str(&mut app, "/-l \n");
    assert_eq!(watch_params(&effects).label_selector, None);
    assert!(top_table(&app).label_filter.is_none());
}

#[test]
fn fuzzy_filter_applies_live() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {}), row_with("db-0", "shop", |_| {})]);
    type_str(&mut app, "/-f wb1");
    assert_eq!(top_table(&app).model.len(), 1);
}

#[test]
fn backspacing_an_option_prefix_clears_the_live_filter() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web", "shop", |_| {}), row_with("db", "shop", |_| {})]);
    type_str(&mut app, "/-f web");
    assert_eq!(top_table(&app).model.len(), 1, "`-f web` filters fuzzily");
    for _ in 0..3 {
        app.update(key(KeyCode::Backspace));
    }
    assert_eq!(top_table(&app).model.len(), 2, "`-f ` clears the filter");
}

#[test]
fn command_with_filter_and_labels_opens_a_filtered_relabelled_view() {
    let mut app = app();
    let effects = type_str(&mut app, ":po shop /web app=web\n");
    assert!(matches!(effects[0], Effect::Unwatch(_)), "{effects:?}");
    let params = watch_params(&effects);
    assert_eq!(params.namespace.as_deref(), Some("shop"));
    assert_eq!(params.label_selector.as_deref(), Some("app=web"));
    let t = top_table(&app);
    assert_eq!(t.label_filter.as_deref(), Some("app=web"));
    assert!(t.selector.is_none());
    assert_eq!(t.model.filter().map(|f| f.raw.as_str()), Some("web"));
    assert_eq!(app.views.len(), 1);
}

#[test]
fn command_with_two_namespaces_flashes_an_error_and_keeps_the_view() {
    let mut app = app();
    let id = top_table(&app).id;
    assert!(type_str(&mut app, ":po a b\n").is_empty());
    assert_eq!(top_table(&app).id, id);
    assert!(app.flash.is_some());
}

fn titles_after(app: &mut App, keys: &str) -> String {
    for c in keys.chars() {
        app.update(key(KeyCode::Char(c)));
    }
    top_table(app).title()
}

fn three_commands() -> App {
    let mut a = app();
    for line in ["deploy kube-system", "svc all", "cm shop"] {
        a.run(line);
    }
    a
}

#[test]
fn history_back_and_forward_reopen_commands() {
    let mut a = three_commands();
    assert_eq!(a.history, ["pods default", "deploy kube-system", "svc all", "cm shop"]);
    assert_eq!(titles_after(&mut a, "["), "services(all)");
    assert_eq!(titles_after(&mut a, "["), "deployments(kube-system)");
    assert_eq!(titles_after(&mut a, "["), "pods(default)", "the start view");
    assert_eq!(titles_after(&mut a, "["), "pods(default)", "start: nothing");
    assert_eq!(titles_after(&mut a, "]"), "deployments(kube-system)");
    assert_eq!(titles_after(&mut a, "]"), "services(all)");
    assert_eq!(titles_after(&mut a, "]"), "configmaps(shop)");
    assert_eq!(titles_after(&mut a, "]"), "configmaps(shop)", "end: nothing");
    assert_eq!(a.history.len(), 4, "replays are not recorded");
}

#[test]
fn new_command_after_going_back_truncates_forward() {
    let mut a = three_commands();
    titles_after(&mut a, "[[");
    a.run("po all");
    assert_eq!(a.history, ["pods default", "deploy kube-system", "po all"]);
    assert_eq!(titles_after(&mut a, "]"), "pods(all)");
    assert_eq!(titles_after(&mut a, "["), "deployments(kube-system)");
}

#[test]
fn history_toggle_right_after_a_command_goes_back_and_again_returns() {
    let mut a = three_commands();
    assert_eq!(titles_after(&mut a, "-"), "services(all)");
    assert_eq!(titles_after(&mut a, "-"), "configmaps(shop)");
    assert_eq!(titles_after(&mut a, "- -"), "configmaps(shop)");
    assert_eq!(a.history.len(), 4);
}

#[test]
fn history_toggle_returns_to_the_view_just_left_not_the_newest() {
    let mut a = app();
    for line in ["deploy", "svc all", "po shop /web app=web"] {
        a.run(line);
    }
    assert_eq!(titles_after(&mut a, "[[]"), "services(all)");
    assert_eq!(titles_after(&mut a, "-"), "deployments(default)");
    assert_eq!(titles_after(&mut a, "-"), "services(all)");
}

#[test]
fn history_toggle_from_the_start_view_goes_back_to_it() {
    let mut a = app();
    assert_eq!(a.history, ["pods default"]);
    a.update(key(KeyCode::Char('-')));
    assert!(a.flash.is_none(), "nothing before the start view");
    assert_eq!(top_table(&a).title(), "pods(default)");
    a.run("svc all");
    assert_eq!(titles_after(&mut a, "-"), "pods(default)");
    assert_eq!(titles_after(&mut a, "-"), "services(all)");
}

#[test]
fn history_toggle_does_nothing_without_a_previous_view() {
    let mut a = app();
    assert!(a.update(key(KeyCode::Char('-'))).is_empty());
    assert!(a.flash.is_none());
    let mut a = three_commands();
    a.history_prev = None;
    // `run` bypasses `update`: let the namespace save it owes go out first.
    a.update(AppEvent::Tick(Instant::now()));
    assert!(a.update(key(KeyCode::Char('-'))).is_empty());
    assert_eq!(top_table(&a).title(), "configmaps(shop)");
}

#[test]
fn history_toggle_survives_the_cap_dropping_the_oldest() {
    let mut a = app();
    for i in 0..60 {
        a.run(&format!("po ns{i}"));
    }
    assert_eq!(titles_after(&mut a, "-"), "pods(ns58)");
    assert_eq!(titles_after(&mut a, "-"), "pods(ns59)");
}

#[test]
fn start_view_records_cluster_scoped_and_all_namespace_commands() {
    let mut a = App::new(FakeCluster::info(), "shop".into(), false);
    a.start_view = StartView { resource: Some("nodes".into()), ..StartView::default() };
    a.start();
    assert_eq!(a.history, ["nodes"]);
    let mut a = App::new(FakeCluster::info(), "shop".into(), false);
    a.start_view = StartView { resource: Some("deploy".into()), all_namespaces: true, ..StartView::default() };
    a.start();
    assert_eq!(a.history, ["deploy all"]);
}

#[test]
fn consecutive_duplicates_are_stored_once() {
    let mut a = app();
    a.run("svc all");
    a.run("  svc all ");
    a.run("cm");
    a.run("svc all");
    assert_eq!(a.history, ["pods default", "svc all", "cm all", "svc all"]);
}

#[test]
fn history_is_capped_at_fifty() {
    let mut a = app();
    for i in 0..60 {
        a.run(&format!("po ns{i}"));
    }
    assert_eq!(a.history.len(), 50);
    assert_eq!(a.history[0], "po ns10");
    assert_eq!(a.history[49], "po ns59");
    assert_eq!(a.history_pos, 49);
}

#[test]
fn only_successful_resource_commands_are_recorded() {
    let mut a = app();
    a.run("ctx");
    a.run("explain");
    a.run("nosuchthing");
    a.run("po a b");
    a.run("");
    assert_eq!(a.history, ["pods default"], "only the start view");
    a.run("q");
    assert_eq!(a.history, ["pods default"]);
}

#[test]
fn history_remembers_the_namespace_it_opened_in() {
    let mut a = App::new(FakeCluster::info(), "shop".into(), false);
    a.start();
    a.run("po");
    a.run("nodes");
    a.run("po all");
    assert_eq!(a.history, ["pods shop", "po shop", "nodes", "po all"]);
    a.update(key(KeyCode::Char('3')));
    a.run("svc");
    assert_eq!(a.history.last().unwrap(), "svc kube-system");
    assert_eq!(titles_after(&mut a, "[["), "nodes");
    assert_eq!(titles_after(&mut a, "["), "pods(shop)");
}

#[test]
fn history_position_stays_when_a_replay_fails() {
    let mut a = three_commands();
    assert_eq!(a.history_pos, 3);
    a.server_version = ServerVersion::NoContext;
    // (`run` above bypassed `update`, so the title only catches up now.)
    let effects = a.update(key(KeyCode::Char('[')));
    assert!(effects.iter().all(|e| matches!(e, Effect::SetTitle(_))), "{effects:?}");
    assert_eq!(a.history_pos, 3, "the view did not change, neither does the position");
    assert!(a.flash.is_some());
}

#[test]
fn history_keys_do_nothing_in_the_contexts_picker() {
    let mut a = three_commands();
    a.run("ctx");
    assert_eq!(top_table(&a).title(), "contexts");
    for c in "[]-".chars() {
        a.update(key(KeyCode::Char(c)));
        assert_eq!(top_table(&a).title(), "contexts", "{c}");
    }
    assert_eq!(a.history_pos, 3);
}

fn owned_pod(owner: Option<(&str, &str, &str)>) -> RowRef {
    Arc::new(Row {
        key: "u".into(),
        namespace: "shop".into(),
        name: "web-5d-x1".into(),
        cells: vec![String::new()].into(),
        owner: owner.map(|(a, k, n)| crate::model::row::OwnerRef {
            api_version: a.into(),
            kind: k.into(),
            name: n.into(),
        }),
        ..Row::default()
    })
}

fn app_with_row(row: RowRef) -> App {
    let mut app = app();
    let id = top_table(&app).id;
    app.update(AppEvent::Rows { view: id, rows: vec![row], relist: true, at: Instant::now() });
    app
}

#[test]
fn j_jumps_to_the_controller_owner_filtered_to_its_name() {
    let mut app = app_with_row(owned_pod(Some(("apps/v1", "ReplicaSet", "web.5d"))));
    let effects = type_str(&mut app, "J");
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "replicasets");
    assert_eq!(params.namespace.as_deref(), Some("shop"));
    assert_eq!(app.views.len(), 2, "pushed, so esc comes back");
    assert_eq!(top_table(&app).model.filter().unwrap().raw, r"^web\.5d$");
    app.update(key(KeyCode::Esc));
    app.update(key(KeyCode::Esc));
    assert_eq!(app.views.len(), 1);
}

#[test]
fn j_without_an_owner_flashes() {
    let mut app = app_with_row(owned_pod(None));
    let effects = type_str(&mut app, "J");
    assert!(effects.is_empty());
    assert_eq!(app.views.len(), 1);
    assert_eq!(app.flash.as_ref().unwrap().text, "no owner");
}

#[test]
fn j_with_an_unserved_owner_kind_flashes() {
    let mut app = app_with_row(owned_pod(Some(("stable.example.com/v1", "CronTab", "ct"))));
    let effects = type_str(&mut app, "J");
    assert!(effects.is_empty());
    assert_eq!(app.views.len(), 1);
    assert_eq!(app.flash.as_ref().unwrap().text, "CronTab isn't served by this cluster");
}

#[test]
fn j_on_a_container_row_asks_for_the_pod() {
    let mut app = app_with_row(owned_pod(Some(("apps/v1", "ReplicaSet", "web"))));
    let effects = type_str(&mut app, "\n");
    assert!(matches!(effects[0], Effect::Watch { .. }));
    let id = top_table(&app).id;
    app.update(AppEvent::Rows { view: id, rows: rows(&["app"]), relist: true, at: Instant::now() });
    let effects = type_str(&mut app, "J");
    assert!(effects.is_empty());
    assert_eq!(app.flash.as_ref().unwrap().text, "select the pod to jump to its owner");
}

#[test]
fn c_copies_the_selected_name() {
    let mut app = app_with_row(owned_pod(None));
    let effects = type_str(&mut app, "c");
    assert!(matches!(&effects[..], [Effect::Copy { text, note: None }] if text == "web-5d-x1"), "{effects:?}");
    assert!(!Effect::Copy { text: String::new(), note: None }.takes_terminal());
    app.update(AppEvent::Done(Ok("copied web-5d-x1".into())));
    assert_eq!(app.flash.as_ref().unwrap().text, "copied web-5d-x1");
}

#[test]
fn c_with_nothing_selected_does_nothing() {
    let mut app = app();
    assert!(type_str(&mut app, "c").is_empty());
}

#[test]
fn j_with_a_cluster_scoped_owner_pushes_it_without_a_namespace() {
    let mut app = app_with_row(owned_pod(Some(("v1", "Node", "node-1"))));
    let effects = type_str(&mut app, "J");
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "nodes");
    assert_eq!(params.namespace, None);
    assert_eq!(top_table(&app).namespace, None);
    assert_eq!(top_table(&app).title(), "nodes");
    assert_eq!(top_table(&app).model.filter().unwrap().raw, r"^node\-1$");
}

fn events_view() -> App {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "shop", |r| r.key = "uid-1".into())]);
    type_str(&mut app, "E");
    app
}

#[test]
fn label_filter_on_an_events_view_keeps_its_field_selector() {
    let mut app = events_view();
    let title = top_table(&app).title();
    let effects = type_str(&mut app, "/-l app=web\n");
    let params = watch_params(&effects);
    assert_eq!(params.field_selector.as_deref(), Some("involvedObject.uid=uid-1"));
    assert_eq!(params.label_selector.as_deref(), Some("app=web"));
    assert_eq!(top_table(&app).title(), title);
    assert_eq!(top_table(&app).field_selector.as_deref(), Some("involvedObject.uid=uid-1"));
    // Clearing it with esc keeps the field selector too.
    let effects = app.update(key(KeyCode::Esc));
    let params = watch_params(&effects);
    assert_eq!(params.field_selector.as_deref(), Some("involvedObject.uid=uid-1"));
    assert_eq!(params.label_selector, None);
    assert_eq!(top_table(&app).title(), title);
}

#[test]
fn label_filter_keeps_the_sort() {
    let mut app = app();
    type_str(&mut app, "N");
    let sort = top_table(&app).model.sort();
    type_str(&mut app, "/-l app=web\n");
    assert_eq!(top_table(&app).model.sort(), sort);
    app.update(key(KeyCode::Esc));
    assert_eq!(top_table(&app).model.sort(), sort);
}

#[test]
fn switching_namespace_keeps_the_label_filter_sort_filter_and_faults() {
    let mut app = app();
    type_str(&mut app, "N");
    let sort = top_table(&app).model.sort();
    type_str(&mut app, "/web\n");
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('z'), KeyModifiers::CONTROL))));
    type_str(&mut app, "/");
    ctrl_u(&mut app);
    type_str(&mut app, "-l app=web\n");
    let effects = type_str(&mut app, "2");
    let params = watch_params(&effects);
    assert_eq!(params.namespace.as_deref(), Some("kube-system"));
    assert_eq!(params.label_selector.as_deref(), Some("app=web"));
    let t = top_table(&app);
    assert_eq!(t.label_filter.as_deref(), Some("app=web"));
    assert_eq!(t.model.sort(), sort);
    assert_eq!(t.model.filter().map(|f| f.raw.as_str()), Some("web"));
    assert!(t.model.faults_only());
}

#[test]
fn the_same_label_filter_does_not_rewatch() {
    let mut app = app();
    // None active, empty selector.
    assert!(type_str(&mut app, "/-l \n").is_empty());
    let id = top_table(&app).id;
    type_str(&mut app, "/-l app=web\n");
    let id2 = top_table(&app).id;
    assert_ne!(id, id2);
    assert!(type_str(&mut app, "/-l app=web\n").is_empty());
    assert_eq!(top_table(&app).id, id2, "same view, same watch");
}

#[test]
fn an_invalid_label_selector_shows_the_error_and_esc_drops_it() {
    let mut app = app();
    type_str(&mut app, "/-l app=(\n");
    let id = top_table(&app).id;
    let health =
        WatchHealth::Reconnecting { since: 100, error: "unable to parse requirement".into(), unreachable: false };
    app.update(AppEvent::WatchHealth { view: id, health: health.clone() });
    assert_eq!(top_table(&app).health, health);
    let effects = app.update(key(KeyCode::Esc));
    assert!(matches!(effects[0], Effect::Unwatch(v) if v == id), "{effects:?}");
    assert_eq!(watch_params(&effects).label_selector, None);
    assert!(top_table(&app).label_filter.is_none());
    assert_eq!(top_table(&app).health, WatchHealth::Live);
}

fn node_row(name: &str, status: &str) -> RowRef {
    let mut app = App::new(FakeCluster::info(), "default".into(), false);
    app.start();
    type_str(&mut app, ":no\n");
    let col = top_table(&app).model.column("STATUS").expect("a STATUS column");
    let mut cells = vec![String::new(); top_table(&app).model.columns.columns.len()];
    cells[col] = status.into();
    row_with(name, "", |r| r.cells = cells.into())
}

fn nodes_app(status: &str) -> App {
    let mut app = app();
    type_str(&mut app, ":no\n");
    set_rows(&mut app, vec![node_row("n1", status)]);
    app
}

#[test]
fn u_cordons_a_schedulable_node_after_confirming() {
    let mut app = nodes_app("Ready");
    assert!(type_str(&mut app, "u").is_empty());
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("{:?}", app.overlay) };
    assert_eq!(c.lines[0], "Cordon node n1?");
    let effects = confirm_yes(&mut app);
    let [Effect::Cordon { node, on: true }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(node, "n1");
}

#[test]
fn u_uncordons_a_cordoned_node() {
    let mut app = nodes_app("Ready,SchedulingDisabled");
    type_str(&mut app, "u");
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
    assert_eq!(c.lines[0], "Uncordon node n1?");
    let effects = confirm_yes(&mut app);
    assert!(matches!(&effects[..], [Effect::Cordon { on: false, .. }]));
}

#[test]
fn u_is_for_nodes_and_never_in_read_only_mode() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |_| {})]);
    assert!(type_str(&mut app, "u").is_empty());
    assert!(app.overlay.is_none());
    let mut ro = App::new(FakeCluster::info(), "default".into(), true);
    ro.start();
    type_str(&mut ro, ":no\n");
    set_rows(&mut ro, vec![node_row("n1", "Ready")]);
    type_str(&mut ro, "ur");
    assert!(ro.overlay.is_none());
    assert_eq!(ro.flash.as_ref().unwrap().text, "read-only mode: changes are disabled");
}

#[test]
fn r_on_a_node_plans_a_drain_and_the_confirmation_lists_the_plan() {
    let mut app = nodes_app("Ready");
    let effects = type_str(&mut app, "r");
    assert!(app.overlay.is_none(), "the plan comes first");
    let [Effect::PlanDrain { node, pods_kind }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((node.as_str(), pods_kind.plural.as_str()), ("n1", "pods"));
    let plan = DrainPlan {
        evict: vec![("shop".into(), "a".into(), "u-a".into()), ("shop".into(), "b".into(), "u-b".into())],
        finished: vec![("shop".into(), "job-1".into(), "u-j".into())],
        daemonset: 3,
        mirror: 1,
        terminating: 1,
        emptydir: 1,
        unmanaged: 2,
    };
    app.update(AppEvent::DrainPlanned { context: "kind-dev".into(), node: "n1".into(), plan: Ok(plan.clone()) });
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("{:?}", app.overlay) };
    assert_eq!(c.title, "Drain");
    assert_eq!(
        c.lines,
        [
            "Drain node n1?",
            "cordon it, then evict 2 pods",
            "shop/a",
            "shop/b",
            "removes 1 finished pod",
            "skips 3 DaemonSet pods, 1 static pod and 1 terminating pod",
            "1 pod uses emptyDir: its data is lost",
            "2 pods have no controller: they won't come back",
        ]
    );
    let effects = confirm_yes(&mut app);
    let [Effect::Drain { node, pods_kind }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((node.as_str(), pods_kind.plural.as_str()), ("n1", "pods"));
}

#[test]
fn a_drain_with_nothing_to_evict_still_says_so() {
    let mut app = nodes_app("Ready");
    let plan = DrainPlan { daemonset: 2, ..DrainPlan::default() };
    app.update(AppEvent::DrainPlanned { context: "kind-dev".into(), node: "n1".into(), plan: Ok(plan) });
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
    assert_eq!(c.lines, ["Drain node n1?", "cordon it, then evict 0 pods", "skips 2 DaemonSet pods"]);
}

#[test]
fn a_drain_dialog_with_only_static_pods_skipped_does_not_mention_daemonsets() {
    let mut app = nodes_app("Ready");
    let plan = DrainPlan { mirror: 1, ..DrainPlan::default() };
    app.update(AppEvent::DrainPlanned { context: "kind-dev".into(), node: "n1".into(), plan: Ok(plan) });
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
    assert_eq!(c.lines, ["Drain node n1?", "cordon it, then evict 0 pods", "skips 1 static pod"]);
}

#[test]
fn a_drain_dialog_lists_the_first_five_pods_and_counts_the_rest() {
    let mut app = nodes_app("Ready");
    let evict = (0..8).map(|i| ("shop".to_owned(), format!("p{i}"), format!("u{i}"))).collect();
    app.update(AppEvent::DrainPlanned {
        context: "kind-dev".into(),
        node: "n1".into(),
        plan: Ok(DrainPlan { evict, ..DrainPlan::default() }),
    });
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
    assert_eq!(c.lines[1], "cordon it, then evict 8 pods");
    assert_eq!(&c.lines[2..7], ["shop/p0", "shop/p1", "shop/p2", "shop/p3", "shop/p4"]);
    assert_eq!(c.lines[7], "…and 3 more");
    assert_eq!(c.lines.len(), 8);
}

#[test]
fn a_drain_dialog_counts_finished_pods_after_the_evict_list() {
    let mut app = nodes_app("Ready");
    let finished = (0..3).map(|i| ("shop".to_owned(), format!("job-{i}"), format!("u{i}"))).collect();
    let evict = vec![("shop".to_owned(), "web".to_owned(), "u-w".to_owned())];
    let plan = DrainPlan { evict, finished, daemonset: 1, ..DrainPlan::default() };
    app.update(AppEvent::DrainPlanned { context: "kind-dev".into(), node: "n1".into(), plan: Ok(plan) });
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
    assert_eq!(
        c.lines,
        [
            "Drain node n1?",
            "cordon it, then evict 1 pod",
            "shop/web",
            "removes 3 finished pods",
            "skips 1 DaemonSet pod"
        ]
    );
}

#[test]
fn a_plan_that_arrives_after_a_context_switch_opens_no_dialog() {
    let mut app = nodes_app("Ready");
    let old = FakeCluster::info().context;
    let other = ClusterInfo { context: "prod".into(), ..FakeCluster::info() };
    app.update(AppEvent::ContextSwitched {
        info: other,
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    app.update(AppEvent::DrainPlanned {
        context: old.clone(),
        node: "n1".into(),
        plan: Ok(DrainPlan { evict: vec![("shop".into(), "a".into(), "u-a".into())], ..DrainPlan::default() }),
    });
    assert!(app.overlay.is_none());
    let t = ObjectRef {
        kind: crate::model::registry::Registry::builtin().lookup("deploy").unwrap().clone(),
        namespace: Some("shop".into()),
        name: "web".into(),
    };
    app.update(AppEvent::RollbackPlanned { context: old.clone(), target: t, plan: Ok(target()), managed: None });
    assert!(app.overlay.is_none());
    // Not even a failure of the old plan is shown.
    app.flash = None;
    app.update(AppEvent::DrainPlanned { context: old, node: "n1".into(), plan: Err("boom".into()) });
    assert!(app.flash.is_none());
}

#[test]
fn a_late_plan_does_not_replace_an_open_dialog() {
    let mut app = nodes_app("Ready");
    app.update(AppEvent::DrainPlanned {
        context: "kind-dev".into(),
        node: "n1".into(),
        plan: Ok(DrainPlan::default()),
    });
    assert!(matches!(&app.overlay, Some(Overlay::Confirm(c)) if c.title == "Drain"));
    app.overlay = Some(Overlay::Help);
    app.update(AppEvent::DrainPlanned {
        context: "kind-dev".into(),
        node: "n2".into(),
        plan: Ok(DrainPlan::default()),
    });
    assert!(matches!(app.overlay, Some(Overlay::Help)));
    assert_eq!(app.flash.as_ref().unwrap().text, "drain plan ready; press r again");
    let t = ObjectRef {
        kind: crate::model::registry::Registry::builtin().lookup("deploy").unwrap().clone(),
        namespace: Some("shop".into()),
        name: "web".into(),
    };
    app.update(AppEvent::RollbackPlanned { context: "kind-dev".into(), target: t, plan: Ok(target()), managed: None });
    assert!(matches!(app.overlay, Some(Overlay::Help)));
    assert_eq!(app.flash.as_ref().unwrap().text, "rollback plan ready; press ctrl-l again");
}

#[test]
fn a_failed_drain_plan_is_flashed() {
    let mut app = nodes_app("Ready");
    app.update(AppEvent::DrainPlanned { context: "kind-dev".into(), node: "n1".into(), plan: Err("boom".into()) });
    assert!(app.overlay.is_none());
    assert_eq!(app.flash.as_ref().unwrap().text, "boom");
}

#[test]
fn r_on_a_node_is_refused_read_only() {
    let mut ro = App::new(FakeCluster::info(), "default".into(), true);
    ro.start();
    type_str(&mut ro, ":no\n");
    set_rows(&mut ro, vec![node_row("n1", "Ready")]);
    assert!(type_str(&mut ro, "r").is_empty());
    assert_eq!(ro.flash.as_ref().unwrap().text, "read-only mode: changes are disabled");
}

#[test]
fn r_still_restarts_deployments() {
    let mut app = app();
    type_str(&mut app, ":deploy shop\n");
    set_rows(&mut app, vec![row_with("web", "shop", |_| {})]);
    type_str(&mut app, "r");
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
    assert_eq!(c.lines[0], "Restart deployment shop/web?");
}

#[test]
fn a_label_filter_change_starts_with_no_marks() {
    let mut app = app();
    set_rows(&mut app, pod_rows(3));
    space(&mut app);
    assert_eq!(top_table(&app).model.marked_count(), 1);
    type_str(&mut app, "/-l app=web\n");
    assert_eq!(top_table(&app).model.marked_count(), 0);
}

#[test]
fn marks_only_work_on_resource_tables() {
    let mut app = app();
    type_str(&mut app, ":ctx\n");
    set_rows(&mut app, rows(&["a", "b"]));
    assert_eq!(top_table(&app).mode, TableMode::Contexts);
    space(&mut app);
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::CONTROL))));
    assert_eq!(top_table(&app).model.marked_count(), 0);
    assert_eq!(top_table(&app).model.cursor(), 0, "space doesn't move the cursor either");
}

fn app_on(cmd: &str, ns: &str, name: &str) -> App {
    let mut app = app();
    type_str(&mut app, cmd);
    set_rows(&mut app, vec![row_with(name, ns, |_| {})]);
    app
}

#[test]
fn t_on_a_cronjob_confirms_then_triggers() {
    let mut app = app_on(":cj shop\n", "shop", "nightly");
    assert!(type_str(&mut app, "t").is_empty());
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("{:?}", app.overlay) };
    assert_eq!(c.lines[0], "Trigger cronjob shop/nightly now?");
    let effects = confirm_yes(&mut app);
    let [Effect::Trigger { target, jobs_kind }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((target.name.as_str(), target.namespace.as_deref()), ("nightly", Some("shop")));
    assert_eq!(jobs_kind.plural, "jobs");
}

#[test]
fn t_elsewhere_does_nothing_and_both_new_keys_are_refused_read_only() {
    let mut app = app_on(":deploy shop\n", "shop", "web");
    assert!(type_str(&mut app, "t").is_empty());
    assert!(app.overlay.is_none());
    let mut ro = readonly_app();
    type_str(&mut ro, ":cj shop\n");
    set_rows(&mut ro, vec![row_with("nightly", "shop", |_| {})]);
    assert!(type_str(&mut ro, "t").is_empty());
    assert!(ro.overlay.is_none());
    assert_eq!(ro.flash.as_ref().unwrap().text, "read-only mode: changes are disabled");
    type_str(&mut ro, ":deploy shop\n");
    set_rows(&mut ro, vec![row_with("web", "shop", |_| {})]);
    ro.flash = None;
    assert!(ro.update(ctrl('l')).is_empty());
    assert_eq!(ro.flash.as_ref().unwrap().text, "read-only mode: changes are disabled");
}

fn target() -> crate::model::rollout::RollbackTarget {
    crate::model::rollout::RollbackTarget {
        current: 3,
        revision: 2,
        template: serde_json::json!({"spec": {}}),
        images: vec!["nginx:1.26".into(), "side:1".into()],
    }
}

#[test]
fn ctrl_l_on_a_deployment_plans_then_confirms_naming_revision_and_images() {
    let mut app = app_on(":deploy shop\n", "shop", "web");
    let effects = app.update(ctrl('l'));
    assert!(app.overlay.is_none(), "the plan comes first");
    let [Effect::PlanRollback { target: t, replicasets_kind, .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((t.name.as_str(), replicasets_kind.plural.as_str()), ("web", "replicasets"));
    app.update(AppEvent::RollbackPlanned {
        context: "kind-dev".into(),
        target: (**t).clone(),
        plan: Ok(target()),
        managed: None,
    });
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("{:?}", app.overlay) };
    assert_eq!(c.lines, ["Roll deployment shop/web back to revision 2?", "images: nginx:1.26, side:1"]);
    let effects = confirm_yes(&mut app);
    let [Effect::Rollback { target: t, current, revision, template }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((t.name.as_str(), *current, *revision, template), ("web", 3, 2, &target().template));
}

#[test]
fn a_rollback_with_nowhere_to_go_flashes_and_opens_no_dialog() {
    let mut app = app_on(":deploy shop\n", "shop", "web");
    let effects = app.update(ctrl('l'));
    let [Effect::PlanRollback { target: t, .. }] = &effects[..] else { panic!("{effects:?}") };
    app.update(AppEvent::RollbackPlanned {
        context: "kind-dev".into(),
        target: (**t).clone(),
        plan: Err("no earlier revision to roll back to".into()),
        managed: None,
    });
    assert!(app.overlay.is_none());
    assert_eq!(app.flash.as_ref().unwrap().text, "no earlier revision to roll back to");
}

#[test]
fn ctrl_l_on_other_kinds_does_nothing() {
    let mut app = app_on(":cm shop\n", "shop", "cfg");
    assert!(app.update(ctrl('l')).is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn forwards_events_replace_the_list() {
    use crate::model::ports::ForwardState;
    let mut app = app();
    let info = ForwardInfo {
        id: 1,
        target: "pod shop/web-1".into(),
        kind: crate::model::ports::ForwardTarget::Pod { namespace: "shop".into(), name: "web-1".into() },
        local: 8080,
        remote: 80,
        connections: 0,
        state: ForwardState::Listening,
    };
    app.update(AppEvent::Forwards(vec![info.clone()]));
    assert_eq!(app.forwards, vec![info]);
    app.update(AppEvent::Forwards(Vec::new()));
    assert!(app.forwards.is_empty());
}

#[test]
fn a_failed_forward_flashes_an_error() {
    let mut app = app();
    app.update(AppEvent::ForwardFailed("127.0.0.1:8080: address already in use".into()));
    let flash = app.flash.as_ref().unwrap();
    assert!(flash.is_error());
    assert!(flash.text.contains("8080"));
}

// ---- port-forwards ------------------------------------------------------

fn shift_f() -> AppEvent {
    AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('F'), KeyModifiers::SHIFT)))
}

fn object(kind: &str, ns: &str, name: &str) -> ObjectRef {
    ObjectRef {
        kind: crate::model::registry::Registry::builtin().lookup(kind).unwrap().clone(),
        namespace: Some(ns.into()),
        name: name.into(),
    }
}

fn port_choice(label: &str, remote: u16, target_port: Option<IntOrString>) -> ForwardChoice {
    ForwardChoice { port: PortChoice { label: label.into(), remote }, target_port }
}

fn forward_planned(target: ObjectRef, choices: Vec<ForwardChoice>) -> AppEvent {
    AppEvent::ForwardPlanned { context: "kind-dev".into(), target, choices: Ok(choices) }
}

fn service_resolved(pod: Result<(String, u16), String>) -> AppEvent {
    AppEvent::ServiceResolved { context: "kind-dev".into(), service: object("svc", "shop", "web"), port: 80, pod }
}

/// A table of `kind` in shop with one row, `name`.
fn forward_app(kind: &str, name: &str, readonly: bool) -> App {
    let mut app = App::new(FakeCluster::info(), "default".into(), readonly);
    app.start();
    type_str(&mut app, &format!(":{kind} shop\n"));
    set_rows(&mut app, vec![row_with(name, "shop", |_| {})]);
    app
}

fn input(app: &App) -> &Input {
    match &app.overlay {
        Some(Overlay::Input(i)) => i,
        other => panic!("expected an input, got {other:?}"),
    }
}

fn clear_input(app: &mut App) {
    for _ in 0..6 {
        app.update(key(KeyCode::Backspace));
    }
}

fn start(ns: &str, pod: &str, remote: u16, local: u16, label: &str) -> Effect {
    use crate::model::ports::ForwardTarget;
    let kind = match label.strip_prefix("svc ") {
        Some(svc) => {
            let name = svc.split(" → ").next().unwrap().split_once('/').unwrap().1;
            ForwardTarget::Service { namespace: ns.into(), name: name.into() }
        }
        None => ForwardTarget::Pod { namespace: ns.into(), name: pod.into() },
    };
    Effect::StartForward { namespace: ns.into(), pod: pod.into(), remote, local, target_label: label.into(), kind }
}

fn assert_start(effects: &[Effect], want: Effect) {
    let [got] = effects else { panic!("{effects:?}") };
    assert_eq!(format!("{got:?}"), format!("{want:?}"));
}

fn forward_info(id: u64, local: u16, connections: u64) -> ForwardInfo {
    ForwardInfo {
        id,
        target: format!("pod shop/web-{id}"),
        kind: crate::model::ports::ForwardTarget::Pod { namespace: "shop".into(), name: format!("web-{id}") },
        local,
        remote: 80,
        connections,
        state: crate::model::ports::ForwardState::Listening,
    }
}

#[test]
fn shift_f_on_a_pod_picks_a_port_then_a_local_one_and_starts_the_forward() {
    let mut app = forward_app("po", "web-abc", false);
    let effects = app.update(shift_f());
    let [Effect::PlanForward(target)] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(**target, object("po", "shop", "web-abc"));
    assert!(app.overlay.is_none(), "the ports come first");
    let choices = vec![port_choice("web/http/TCP", 80, None), port_choice("web/metrics/TCP", 9090, None)];
    app.update(forward_planned(object("po", "shop", "web-abc"), choices));
    let Some(Overlay::Pick(p)) = &app.overlay else { panic!("{:?}", app.overlay) };
    assert_eq!(p.items, ["web/http/TCP", "web/metrics/TCP"]);
    app.update(key(KeyCode::Down));
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    let i = input(&app);
    assert_eq!((i.label.as_str(), i.input.as_str()), ("local port", "9090"));
    assert!(i.title.contains("pod shop/web-abc"), "{}", i.title);
    clear_input(&mut app);
    let effects = type_str(&mut app, "19090\n");
    assert_start(&effects, start("shop", "web-abc", 9090, 19090, "pod shop/web-abc"));
    assert!(app.overlay.is_none());
}

#[test]
fn a_pod_with_one_port_skips_the_picker_and_privileged_ports_get_8000_added() {
    let mut app = forward_app("po", "web-abc", false);
    app.update(shift_f());
    app.update(forward_planned(object("po", "shop", "web-abc"), vec![port_choice("web/http/TCP", 80, None)]));
    assert_eq!(input(&app).input, "8080");
    let effects = app.update(key(KeyCode::Enter));
    assert_start(&effects, start("shop", "web-abc", 80, 8080, "pod shop/web-abc"));
}

#[test]
fn a_pod_without_declared_ports_asks_for_the_remote_one() {
    let mut app = forward_app("po", "web-abc", false);
    app.update(shift_f());
    app.update(forward_planned(object("po", "shop", "web-abc"), Vec::new()));
    let i = input(&app);
    assert_eq!((i.label.as_str(), i.input.as_str()), ("remote port", ""));
    for bad in ["0\n", "70000\n", "\n"] {
        assert!(type_str(&mut app, bad).is_empty());
        let i = input(&app);
        assert_eq!(i.label, "remote port", "{bad:?} stays in the input");
        assert!(i.error.as_deref().is_some_and(|e| e.contains("1 to 65535")), "{:?}", i.error);
        clear_input(&mut app);
    }
    assert!(type_str(&mut app, "3000\n").is_empty());
    let i = input(&app);
    assert_eq!((i.label.as_str(), i.input.as_str(), i.error.as_deref()), ("local port", "3000", None));
    let effects = app.update(key(KeyCode::Enter));
    assert_start(&effects, start("shop", "web-abc", 3000, 3000, "pod shop/web-abc"));
}

#[test]
fn the_local_port_is_validated() {
    let mut app = forward_app("po", "web-abc", false);
    app.update(forward_planned(object("po", "shop", "web-abc"), vec![port_choice("web/http/TCP", 80, None)]));
    clear_input(&mut app);
    assert!(type_str(&mut app, "0\n").is_empty());
    assert!(input(&app).error.is_some());
    clear_input(&mut app);
    assert!(type_str(&mut app, "65536\n").is_empty());
    assert!(input(&app).error.is_some());
    assert!(app.update(key(KeyCode::Esc)).is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn shift_f_on_a_service_resolves_the_picked_port_to_a_pod() {
    let mut app = forward_app("svc", "web", false);
    let effects = app.update(shift_f());
    let [Effect::PlanForward(target)] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(**target, object("svc", "shop", "web"));
    let choices = vec![
        port_choice("http/TCP → web", 80, Some(IntOrString::String("web".into()))),
        port_choice("admin/TCP", 9000, Some(IntOrString::Int(9000))),
    ];
    app.update(forward_planned(object("svc", "shop", "web"), choices));
    let Some(Overlay::Pick(_)) = &app.overlay else { panic!("{:?}", app.overlay) };
    let effects = app.update(key(KeyCode::Enter));
    let [Effect::ResolveService { service, port, target_port, pods_kind }] = &effects[..] else {
        panic!("{effects:?}")
    };
    assert_eq!(**service, object("svc", "shop", "web"));
    assert_eq!((*port, target_port, pods_kind.plural.as_str()), (80, &IntOrString::String("web".into()), "pods"));
    assert!(app.overlay.is_none(), "the pod comes first");
    app.update(service_resolved(Ok(("web-abc".into(), 8080))));
    let i = input(&app);
    assert_eq!(i.input, "8080", "the service port's default");
    assert!(i.title.contains("svc shop/web → web-abc"), "{}", i.title);
    let effects = app.update(key(KeyCode::Enter));
    assert_start(&effects, start("shop", "web-abc", 8080, 8080, "svc shop/web → web-abc"));
}

#[test]
fn a_service_with_one_port_resolves_at_once_and_one_with_none_is_an_error() {
    let mut app = forward_app("svc", "web", false);
    let effects = app.update(forward_planned(object("svc", "shop", "web"), vec![port_choice("80/TCP", 80, None)]));
    let [Effect::ResolveService { port: 80, target_port, .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(target_port, &IntOrString::Int(80), "no targetPort: the port itself");
    assert!(app.update(forward_planned(object("svc", "shop", "web"), Vec::new())).is_empty());
    assert!(app.overlay.is_none());
    assert!(app.flash.as_ref().is_some_and(|f| f.is_error() && f.text.contains("no TCP ports")), "{:?}", app.flash);
}

#[test]
fn a_service_that_does_not_resolve_is_flashed() {
    let mut app = forward_app("svc", "web", false);
    app.update(service_resolved(Err("no ready pod behind this service".into())));
    assert!(app.overlay.is_none());
    let flash = app.flash.as_ref().unwrap();
    assert!(flash.is_error() && flash.text == "no ready pod behind this service", "{flash:?}");
}

#[test]
fn a_failed_plan_is_flashed() {
    let mut app = forward_app("po", "web-abc", false);
    app.update(AppEvent::ForwardPlanned {
        context: "kind-dev".into(),
        target: object("po", "shop", "web-abc"),
        choices: Err("pods \"web-abc\" not found".into()),
    });
    assert!(app.overlay.is_none());
    assert!(app.flash.as_ref().unwrap().text.contains("not found"));
}

#[test]
fn a_taken_local_port_reopens_the_input_with_the_error() {
    let mut app = forward_app("po", "web-abc", false);
    app.update(forward_planned(object("po", "shop", "web-abc"), vec![port_choice("web/http/TCP", 80, None)]));
    clear_input(&mut app);
    type_str(&mut app, "9999\n");
    let msg = "127.0.0.1:9999: address already in use";
    app.update(AppEvent::ForwardFailed(msg.into()));
    let i = input(&app);
    assert_eq!((i.label.as_str(), i.input.as_str(), i.error.as_deref()), ("local port", "9999", Some(msg)));
    assert!(app.flash.as_ref().is_some_and(|f| f.is_error() && f.text == msg));
    assert!(app.forwards.is_empty(), "nothing added");
    clear_input(&mut app);
    let effects = type_str(&mut app, "9998\n");
    assert_start(&effects, start("shop", "web-abc", 80, 9998, "pod shop/web-abc"));
    // It started: a later failure (another forward's) reopens nothing.
    let mut ok = forward_info(1, 9998, 0);
    ok.target = "pod shop/web-abc".into();
    app.update(AppEvent::Forwards(vec![ok]));
    app.update(AppEvent::ForwardFailed("127.0.0.1:1: denied".into()));
    assert!(app.overlay.is_none());
}

#[test]
fn a_started_forward_is_confirmed_once() {
    let mut app = forward_app("po", "web-abc", false);
    app.update(forward_planned(object("po", "shop", "web-abc"), vec![port_choice("web/http/TCP", 80, None)]));
    clear_input(&mut app);
    type_str(&mut app, "9998\n");
    assert!(app.flash.is_none(), "nothing before it is bound");
    let mut ok = forward_info(7, 9998, 0);
    ok.target = "pod shop/web-abc".into();
    app.update(AppEvent::Forwards(vec![ok.clone()]));
    let flash = app.flash.take().expect("confirmed");
    assert_eq!(flash.level, FlashLevel::Info);
    assert_eq!(flash.text, "forwarding 127.0.0.1:9998 → pod shop/web-abc:80 · :pf to manage");
    // Later updates (a connection opening) say nothing more.
    ok.connections = 1;
    app.update(AppEvent::Forwards(vec![ok.clone()]));
    app.update(AppEvent::Forwards(vec![ok, forward_info(8, 7000, 0)]));
    assert!(app.flash.is_none(), "{:?}", app.flash);
}

#[test]
fn a_bind_failure_is_not_confirmed() {
    let mut app = forward_app("po", "web-abc", false);
    app.update(forward_planned(object("po", "shop", "web-abc"), vec![port_choice("web/http/TCP", 80, None)]));
    app.update(key(KeyCode::Enter));
    app.update(AppEvent::ForwardFailed("127.0.0.1:8080: address already in use".into()));
    assert!(app.flash.take().unwrap().is_error());
    // Another forward's update is not this one starting.
    app.update(AppEvent::Forwards(vec![forward_info(1, 9000, 0)]));
    assert!(app.flash.is_none(), "{:?}", app.flash);
}

#[test]
fn a_forward_that_starts_failing_is_flashed_once() {
    use crate::model::ports::ForwardState;
    let mut app = forward_app("po", "web-abc", false);
    let mut f = forward_info(1, 8080, 0);
    app.update(AppEvent::Forwards(vec![f.clone(), forward_info(2, 9090, 0)]));
    assert!(app.flash.is_none());
    f.state = ForwardState::Error("pod web-1 not found".into());
    app.update(AppEvent::Forwards(vec![f.clone(), forward_info(2, 9090, 0)]));
    let flash = app.flash.take().expect("flashed");
    assert_eq!(flash.level, FlashLevel::Warn);
    assert_eq!(flash.text, "forward :8080 → pod shop/web-1: pod web-1 not found");
    // Still failing: said already.
    f.connections = 1;
    app.update(AppEvent::Forwards(vec![f.clone(), forward_info(2, 9090, 0)]));
    f.state = ForwardState::Error("connection refused".into());
    app.update(AppEvent::Forwards(vec![f.clone(), forward_info(2, 9090, 0)]));
    assert!(app.flash.is_none(), "{:?}", app.flash);
    // Recovering says nothing; failing again is said again.
    f.state = ForwardState::Listening;
    app.update(AppEvent::Forwards(vec![f.clone()]));
    assert!(app.flash.is_none(), "{:?}", app.flash);
    f.state = ForwardState::Error("connection refused".into());
    app.update(AppEvent::Forwards(vec![f]));
    assert!(app.flash.take().is_some_and(|fl| fl.text.ends_with("connection refused")));
}

#[test]
fn several_new_errors_flash_the_first_and_count_the_rest() {
    use crate::model::ports::ForwardState;
    let mut app = forward_app("po", "web-abc", false);
    let all: Vec<_> = (1..=3).map(|id| forward_info(id, 8000 + id as u16, 0)).collect();
    app.update(AppEvent::Forwards(all.clone()));
    let mut failing = all;
    failing[0].state = ForwardState::Error("ApiError: pods \"web-1\" not found: NotFound (ErrorResponse)".into());
    failing[1].state = ForwardState::Error("ApiError: pods \"web-2\" not found: NotFound".into());
    failing[2].state = ForwardState::Error("ApiError: connection refused".into());
    app.update(AppEvent::Forwards(failing));
    let flash = app.flash.take().expect("flashed");
    assert_eq!(flash.text, "forward :8001 → pod shop/web-1: pod is gone (+2 more)");
}

#[test]
fn a_forward_error_drops_the_api_prefix_and_a_missing_pod_is_gone() {
    assert_eq!(forward_error("ApiError: pods \"web-1\" not found: NotFound"), "pod is gone");
    assert_eq!(forward_error("ApiError: connection refused"), "connection refused");
    // As kube reports it on kind.
    let real = r#"pods "web-7dd566fbcc-7rdlc" not found: NotFound (Status { status: Some("Failure"), message: Some("pods \"web-7dd566fbcc-7rdlc\" not found"), reason: Some("NotFound"), code: 404 })"#;
    assert_eq!(forward_error(real), "pod is gone");
    assert_eq!(forward_error(&format!("ApiError: {real}")), "pod is gone");
    assert_eq!(forward_error(r#"services "web" not found: NotFound (ErrorResponse { code: 404 })"#), "service is gone");
    assert_eq!(
        forward_error("ApiError: upgrade failed: Forbidden (Status { code: 403 })"),
        "upgrade failed: Forbidden"
    );
    assert_eq!(forward_error("bad gateway (ErrorResponse { code: 502 })"), "bad gateway");
    assert_eq!(forward_error("timed out"), "timed out");
}

#[test]
fn a_bind_failure_while_busy_only_flashes() {
    let mut app = forward_app("po", "web-abc", false);
    app.update(forward_planned(object("po", "shop", "web-abc"), vec![port_choice("web/http/TCP", 80, None)]));
    app.update(key(KeyCode::Enter));
    app.overlay = Some(Overlay::Help);
    app.update(AppEvent::ForwardFailed("taken".into()));
    assert!(matches!(app.overlay, Some(Overlay::Help)));
    assert_eq!(app.flash.as_ref().unwrap().text, "taken");
}

#[test]
fn pf_lists_the_forwards_and_follows_updates_keeping_the_selection() {
    let mut app = app();
    app.update(AppEvent::Forwards(vec![forward_info(1, 8080, 0), forward_info(2, 9090, 1)]));
    assert!(type_str(&mut app, ":pf\n").is_empty());
    let t = top_table(&app);
    assert_eq!((t.mode.clone(), t.title()), (TableMode::Forwards, "portforwards".to_owned()));
    assert_eq!(t.model.len(), 2);
    let row = t.model.row(1).unwrap();
    assert_eq!(row.name, "pod shop/web-2");
    assert_eq!(&row.cells[..], ["127.0.0.1:9090", "80", "1", "listening"]);
    app.update(key(KeyCode::Down));
    let mut failing = forward_info(2, 9090, 3);
    failing.state = crate::model::ports::ForwardState::Error("pod gone".into());
    app.update(AppEvent::Forwards(vec![forward_info(0, 7070, 0), forward_info(1, 8080, 0), failing]));
    let t = top_table(&app);
    let sel = t.model.selected().unwrap();
    assert_eq!(sel.key, "2", "the selection follows the forward");
    assert_eq!(&sel.cells[..], ["127.0.0.1:9090", "80", "3", "error: pod gone"]);
    assert_eq!(sel.health, crate::model::row::Health::Error);
    // Typing it again doesn't stack another.
    type_str(&mut app, ":pf\n");
    assert_eq!(app.views.len(), 2);
    app.update(key(KeyCode::Esc));
    assert_eq!(top_table(&app).kind.plural, "pods");
}

#[test]
fn ctrl_d_in_pf_stops_the_selected_forward_without_asking() {
    let mut app = app();
    app.update(AppEvent::Forwards(vec![forward_info(1, 8080, 0), forward_info(2, 9090, 0)]));
    type_str(&mut app, ":pf\n");
    app.update(key(KeyCode::Down));
    let effects = app.update(ctrl('d'));
    assert!(matches!(&effects[..], [Effect::StopForward(2)]), "{effects:?}");
    assert!(app.overlay.is_none());
    for other in [ctrl('k'), key(KeyCode::Char('e')), key(KeyCode::Char('s')), shift_f()] {
        assert!(app.update(other).is_empty());
        assert!(app.overlay.is_none());
    }
}

#[test]
fn pf_completes_at_the_prompt() {
    let mut app = app();
    type_str(&mut app, ":p");
    assert!(app.prompt.as_ref().unwrap().suggestions.iter().any(|s| s.name == "pf"));
}

#[test]
fn a_forward_plan_from_another_context_or_while_busy_opens_nothing() {
    let mut app = forward_app("po", "web-abc", false);
    let stale = |app: &mut App| {
        app.update(AppEvent::ForwardPlanned {
            context: "old".into(),
            target: object("po", "shop", "web-abc"),
            choices: Ok(vec![port_choice("web/http/TCP", 80, None)]),
        });
        app.update(AppEvent::ServiceResolved {
            context: "old".into(),
            service: object("svc", "shop", "web"),
            port: 80,
            pod: Err("boom".into()),
        });
    };
    app.flash = None;
    stale(&mut app);
    assert!(app.overlay.is_none() && app.flash.is_none());
    app.overlay = Some(Overlay::Help);
    app.update(forward_planned(object("po", "shop", "web-abc"), vec![port_choice("web/http/TCP", 80, None)]));
    assert!(matches!(app.overlay, Some(Overlay::Help)));
    assert_eq!(app.flash.as_ref().unwrap().text, "ports ready; press F again");
    app.flash = None;
    app.update(service_resolved(Ok(("web-abc".into(), 8080))));
    assert!(matches!(app.overlay, Some(Overlay::Help)));
    assert_eq!(app.flash.as_ref().unwrap().text, "service resolved; press F again");
}

#[test]
fn forwarding_works_in_read_only_mode() {
    let mut app = forward_app("po", "web-abc", true);
    assert!(matches!(&app.update(shift_f())[..], [Effect::PlanForward(_)]));
    app.update(forward_planned(object("po", "shop", "web-abc"), vec![port_choice("web/http/TCP", 80, None)]));
    let effects = app.update(key(KeyCode::Enter));
    assert_start(&effects, start("shop", "web-abc", 80, 8080, "pod shop/web-abc"));
    app.update(AppEvent::Forwards(vec![forward_info(1, 8080, 0)]));
    type_str(&mut app, ":pf\n");
    assert!(matches!(&app.update(ctrl('d'))[..], [Effect::StopForward(1)]));
    assert!(app.flash.is_none() || !app.flash.as_ref().unwrap().text.contains("read-only"));
}

#[test]
fn shift_f_elsewhere_says_what_it_is_for() {
    let mut app = forward_app("deploy", "web", false);
    assert!(app.update(shift_f()).is_empty());
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(
        (flash.text.as_str(), flash.level),
        ("F works on pods and services only (port-forward)", FlashLevel::Warn)
    );
}

// ---- config and remembered namespaces --------------------------------------

use crate::config::{Config, Settings};
use crate::state::Remembered;

fn settings(f: impl FnOnce(&mut Settings)) -> Settings {
    let mut s = Settings::default();
    f(&mut s);
    s
}

fn remembered(favorites: &[&str], namespace: Option<&str>) -> Remembered {
    Remembered { favorites: favorites.iter().map(|s| s.to_string()).collect(), namespace: namespace.map(Into::into) }
}

fn switched(context: &str, settings: Settings, remembered: Remembered) -> AppEvent {
    let info = ClusterInfo { context: context.into(), namespace: "kubens".into(), ..FakeCluster::info() };
    AppEvent::ContextSwitched { info, contexts: Vec::new(), settings: Box::new(settings), remembered }
}

fn aliased() -> App {
    let s =
        settings(|s| s.aliases = vec![("web".into(), "pods shop app=web".into()), ("dp".into(), "deployments".into())]);
    let mut app = App::connected(FakeCluster::info(), s, Remembered::default(), StartView::default());
    app.start();
    app
}

#[test]
fn aliases_expand_to_their_command_line() {
    let mut app = aliased();
    type_str(&mut app, ":dp\n");
    assert_eq!(top_table(&app).title(), "deployments(default)");
    type_str(&mut app, ":web\n");
    let t = top_table(&app);
    assert_eq!((t.kind.plural.as_str(), t.namespace.as_deref()), ("pods", Some("shop")));
    assert_eq!(t.label_filter.as_deref(), Some("app=web"));
    // Arguments typed after the alias are appended.
    type_str(&mut app, ":web /x\n");
    let t = top_table(&app);
    assert_eq!(t.label_filter.as_deref(), Some("app=web"));
    assert_eq!(t.model.filter().map(|f| f.raw.as_str()), Some("x"));
    // A second namespace is the parser's usual error.
    type_str(&mut app, ":web infra\n");
    assert!(app.flash.as_ref().unwrap().text.contains("two namespaces"), "{:?}", app.flash);
}

#[test]
fn aliases_complete_and_survive_discovery() {
    let mut app = aliased();
    type_str(&mut app, ":we\t");
    assert_eq!(app.prompt.as_ref().unwrap().input, "web");
    app.update(key(KeyCode::Esc));
    app.update(AppEvent::Discovered { kinds: Registry::builtin().kinds().to_vec(), fresh: true });
    type_str(&mut app, ":web\n");
    assert_eq!(top_table(&app).label_filter.as_deref(), Some("app=web"));
}

#[test]
fn an_alias_never_replaces_a_command_or_built_in_name() {
    let s = settings(|s| s.aliases = vec![("q".into(), "pods".into()), ("po".into(), "services".into())]);
    let mut app = App::connected(FakeCluster::info(), s, Remembered::default(), StartView::default());
    app.start();
    type_str(&mut app, ":po\n");
    assert_eq!(top_table(&app).kind.plural, "pods");
    type_str(&mut app, ":q\n");
    assert!(app.should_quit());
    let warnings = alias_warnings(&[("q".into(), "pods".into()), ("dp".into(), "deployments".into())]);
    assert_eq!(warnings, vec!["alias \"q\" shadows a built-in name and is ignored".to_string()]);
}

#[test]
fn the_default_view_and_namespace_open_at_start() {
    let s = settings(|s| (s.default_view, s.default_namespace) = (Some("deploy".into()), Some("shop".into())));
    let mut app = App::connected(FakeCluster::info(), s.clone(), Remembered::default(), StartView::default());
    app.start();
    assert_eq!(top_table(&app).title(), "deployments(shop)");
    // The command line's resource wins.
    let cli = StartView { resource: Some("svc".into()), ..StartView::default() };
    let mut app = App::connected(FakeCluster::info(), s.clone(), Remembered::default(), cli);
    app.start();
    assert_eq!(top_table(&app).title(), "services(shop)");
    // A default view discovery has to find waits for it, as a CLI one does.
    let s = settings(|s| s.default_view = Some("ct".into()));
    let mut app = App::connected(FakeCluster::info(), s, Remembered::default(), StartView::default());
    app.start();
    assert_eq!(app.waiting_for(), Some("ct"));
}

#[test]
fn start_namespace_precedence() {
    let ns = |cli: Option<&str>, config: Option<&str>, last: Option<&str>| {
        let s = settings(|s| s.default_namespace = config.map(Into::into));
        let start = StartView { namespace: cli.map(Into::into), ..StartView::default() };
        let mut app = App::connected(FakeCluster::info(), s, remembered(&[], last), start);
        app.start();
        app.namespace.clone().unwrap()
    };
    assert_eq!(ns(None, None, None), "default", "the kubeconfig's");
    assert_eq!(ns(None, None, Some("last")), "last");
    assert_eq!(ns(None, Some("config"), Some("last")), "config");
    assert_eq!(ns(Some("cli"), Some("config"), Some("last")), "cli");
}

#[test]
fn remembered_favorites_load_per_context() {
    let mut app = app();
    app.update(switched("a", Settings::default(), remembered(&["shop", "payments"], Some("payments"))));
    assert_eq!(app.favorites, vec!["shop", "payments"]);
    assert_eq!(top_table(&app).title(), "pods(payments)");
    app.update(switched("b", Settings::default(), Remembered::default()));
    assert_eq!(app.favorites, vec!["kubens", "default", "kube-system"]);
}

fn saves(effects: &[Effect]) -> Vec<(String, Vec<String>, String)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::SaveNamespaces { context, favorites, namespace } => {
                Some((context.clone(), favorites.clone(), namespace.clone()))
            }
            _ => None,
        })
        .collect()
}

#[test]
fn a_namespace_change_is_saved() {
    let mut app =
        App::connected(FakeCluster::info(), Settings::default(), remembered(&["shop"], None), StartView::default());
    app.start();
    // Nothing changed yet.
    assert!(saves(&app.update(AppEvent::Tick(Instant::now()))).is_empty());
    let effects = type_str(&mut app, ":pods infra\n");
    assert_eq!(
        saves(&effects),
        vec![("kind-dev".into(), vec!["shop".into(), "default".into(), "infra".into()], "infra".into())]
    );
    // All namespaces isn't remembered: the last real one stays.
    assert!(saves(&type_str(&mut app, "0")).is_empty());
    assert!(saves(&type_str(&mut app, ":deploy -A\n")).is_empty());
    let effects = type_str(&mut app, ":pods\n1");
    assert_eq!(
        saves(&effects),
        vec![("kind-dev".into(), vec!["shop".into(), "default".into(), "infra".into()], "shop".into())]
    );
    // The picker has no context to save for.
    let mut picker = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    picker.start();
    assert!(saves(&type_str(&mut picker, "j")).is_empty());
}

#[test]
fn read_only_follows_the_context() {
    let mut app = app();
    assert!(!app.readonly);
    app.update(switched("prod", settings(|s| s.readonly = true), Remembered::default()));
    assert!(app.readonly);
    set_rows(&mut app, pod_rows(1));
    assert!(app.update(ctrl('d')).is_empty());
    assert_eq!(app.flash.as_ref().unwrap().text, "read-only mode: changes are disabled");
    // Back to a writable context: the write keys work again.
    app.update(switched("kind-dev", Settings::default(), Remembered::default()));
    assert!(!app.readonly);
    set_rows(&mut app, pod_rows(1));
    app.update(ctrl('d'));
    assert!(matches!(app.overlay, Some(Overlay::Confirm(_))), "{:?}", app.overlay.is_some());
}

#[test]
fn the_readonly_flag_wins_over_a_writable_context() {
    let (config, _) =
        crate::config::parse("readonly = false\n[[context]]\nmatch = \"kind-*\"\nreadonly = false\n").unwrap();
    let mut app = App::new(FakeCluster::info(), "default".into(), true);
    app.start();
    app.update(switched("kind-dev", config.settings_for("kind-dev", true), Remembered::default()));
    assert!(app.readonly);
    assert!(!Config::default().settings_for("kind-dev", false).readonly);
}

#[test]
fn the_first_context_picked_gets_its_settings() {
    let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    app.start();
    let s = settings(|s| (s.readonly, s.default_view) = (true, Some("deploy".into())));
    app.update(switched("prod", s, remembered(&["payments"], Some("payments"))));
    assert!(app.readonly);
    assert_eq!(top_table(&app).title(), "deployments(payments)");
    assert_eq!(app.settings.default_view.as_deref(), Some("deploy"));
}

#[test]
fn a_key_on_the_wrong_kind_warns_where_it_works() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |_| {})]);
    for (key, says) in
        [("t", "t works on cronjobs only (run one now)"), ("u", "u works on nodes only (cordon or uncordon)")]
    {
        assert!(type_str(&mut app, key).is_empty(), "{key}");
        let flash = app.flash.as_ref().unwrap();
        assert_eq!((flash.text.as_str(), flash.level), (says, FlashLevel::Warn), "{key}");
    }
    assert!(app.update(ctrl('l')).is_empty());
    let flash = app.flash.as_ref().unwrap();
    assert_eq!((flash.text.as_str(), flash.level), ("ctrl-l works on deployments only (roll back)", FlashLevel::Warn));
}

#[test]
fn config_warnings_are_flashed_once() {
    let mut app = app();
    app.flash_config_warnings(&[]);
    assert!(app.flash.is_none());
    app.flash_config_warnings(&["config: unknown key \"colour\" ignored".into()]);
    assert_eq!(app.flash.as_ref().unwrap().text, "config: unknown key \"colour\" ignored");
    app.flash_config_warnings(&["a".into(), "b".into(), "c".into()]);
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(flash.level, FlashLevel::Warn);
    assert_eq!(flash.text, "a (+2 more in the log)");
}

#[test]
fn a_start_view_can_be_an_alias() {
    let s = settings(|s| {
        s.aliases = vec![("web".into(), "pods shop app=web".into()), ("d".into(), "deployments".into())];
        s.default_view = Some("web".into());
    });
    let mut app = App::connected(FakeCluster::info(), s.clone(), Remembered::default(), StartView::default());
    app.start();
    let t = top_table(&app);
    assert_eq!((t.title(), t.label_filter.as_deref()), ("pods(shop)".to_string(), Some("app=web")));
    assert_eq!(app.waiting_for(), None);
    // With -A, from the command line.
    let cli = StartView { resource: Some("d".into()), all_namespaces: true, ..StartView::default() };
    let mut app = App::connected(FakeCluster::info(), s, Remembered::default(), cli);
    app.start();
    assert_eq!(top_table(&app).title(), "deployments(all)");
    assert_eq!(app.history, ["deployments all"]);
}

// ---- guardrails -------------------------------------------------------------

use crate::config::{GuardAction, GuardRule, Guardrail};

/// An app in `context` with one guardrail, `rule`, shaped by `f`.
fn guarded(context: &str, rule: GuardRule, f: impl FnOnce(&mut Guardrail)) -> App {
    let mut app = app();
    app.info.context = context.into();
    let mut g = Guardrail {
        contexts: vec!["*prod*".into()],
        namespaces: Vec::new(),
        resources: Vec::new(),
        actions: Vec::new(),
        rule,
        reason: Some("never delete in prod".into()),
    };
    f(&mut g);
    app.settings.guardrails = vec![g];
    app
}

fn typed(app: &App) -> (Option<String>, String, bool) {
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("expected a confirmation, got {:?}", app.overlay) };
    (c.typed.clone(), c.input.clone(), c.focus_yes)
}

#[test]
fn a_deny_guardrail_blocks_delete_before_any_dialog() {
    let mut app = guarded("eu-prod-1", GuardRule::Deny, |g| g.actions = vec![GuardAction::Delete]);
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    assert!(app.update(ctrl('d')).is_empty());
    assert!(app.overlay.is_none());
    let flash = app.flash.as_ref().unwrap();
    assert_eq!((flash.text.as_str(), flash.level), ("blocked by guardrail: never delete in prod", FlashLevel::Warn));
    // Kill is a delete too; other actions go ahead as usual.
    app.flash = None;
    assert!(app.update(ctrl('k')).is_empty());
    assert_eq!(app.flash.as_ref().unwrap().text, "blocked by guardrail: never delete in prod");
    assert!(matches!(&type_str(&mut app, "e")[..], [Effect::Edit(..)]));
}

#[test]
fn a_guardrail_for_another_context_changes_nothing() {
    let mut app = guarded("kind-dev", GuardRule::Deny, |_| {});
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    app.update(ctrl('d'));
    assert_eq!(confirm_lines(&app), vec!["Delete pod shop/web-1?"]);
    assert_eq!(typed(&app).0, None);
    let effects = confirm_yes(&mut app);
    assert!(matches!(&effects[..], [Effect::DeleteMany { .. }]), "{effects:?}");
}

#[test]
fn readonly_is_refused_before_guardrails_are_consulted() {
    let mut app = readonly_app();
    app.info.context = "prod".into();
    app.settings.guardrails = guarded("prod", GuardRule::Deny, |_| {}).settings.guardrails;
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    app.update(ctrl('d'));
    assert_eq!(app.flash.as_ref().unwrap().text, "read-only mode: changes are disabled");
}

#[test]
fn a_type_name_guardrail_holds_enter_until_the_name_is_typed() {
    let mut app = guarded("prod", GuardRule::TypeName, |_| {});
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    app.update(ctrl('d'));
    assert_eq!(typed(&app), (Some("web-1".into()), String::new(), false), "starts on Cancel, empty");
    app.update(key(KeyCode::Tab));
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_some(), "nothing typed: Enter does nothing");
    type_str(&mut app, "web-");
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    type_str(&mut app, "11");
    app.update(key(KeyCode::Backspace));
    assert_eq!(typed(&app).1, "web-1");
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(&effects[..], [Effect::DeleteMany { targets, .. }] if targets[0].name == "web-1"), "{effects:?}");
    // Esc cancels.
    app.update(ctrl('d'));
    app.update(key(KeyCode::Esc));
    assert!(app.overlay.is_none());
}

#[test]
fn letters_that_move_focus_are_typed_into_a_type_name_dialog() {
    let mut app = guarded("prod", GuardRule::TypeName, |_| {});
    set_rows(&mut app, vec![row_with("hln", "shop", |_| {})]);
    app.update(ctrl('d'));
    type_str(&mut app, "hln");
    assert_eq!(typed(&app), (Some("hln".into()), "hln".into(), false), "h and l type, n doesn't cancel");
    app.update(key(KeyCode::Right));
    assert!(typed(&app).2, "arrows still move focus");
    app.update(key(KeyCode::BackTab));
    assert!(!typed(&app).2);
    // Enter on Cancel cancels, whatever is typed.
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn bulk_delete_is_blocked_by_one_denied_target() {
    let mut app = guarded("prod", GuardRule::Deny, |g| {
        g.namespaces = vec!["payments".into()];
        g.reason = Some("payments is frozen".into());
    });
    set_rows(&mut app, vec![row_with("a", "shop", |_| {}), row_with("b", "payments", |_| {})]);
    space(&mut app);
    space(&mut app);
    assert!(app.update(ctrl('k')).is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(app.flash.as_ref().unwrap().text, "blocked by guardrail: payments is frozen");
}

#[test]
fn bulk_delete_with_a_type_name_guardrail_asks_for_the_count() {
    let mut app = guarded("prod", GuardRule::TypeName, |_| {});
    set_rows(&mut app, pod_rows(5));
    for _ in 0..3 {
        space(&mut app);
    }
    app.update(ctrl('d'));
    assert_eq!(typed(&app).0.as_deref(), Some("3"));
    app.update(key(KeyCode::Right));
    type_str(&mut app, "3");
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(&effects[..], [Effect::DeleteMany { targets, .. }] if targets.len() == 3), "{effects:?}");
}

#[test]
fn a_denied_drain_or_rollback_plans_nothing() {
    let mut app = nodes_app("Ready");
    app.info.context = "prod".into();
    app.settings.guardrails = guarded("prod", GuardRule::Deny, |g| {
        g.actions = vec![GuardAction::Drain, GuardAction::Cordon, GuardAction::Rollback]
    })
    .settings
    .guardrails;
    for k in ["r", "u"] {
        assert!(type_str(&mut app, k).is_empty(), "{k}");
        assert!(app.overlay.is_none());
        assert_eq!(app.flash.take().unwrap().text, "blocked by guardrail: never delete in prod");
    }
    type_str(&mut app, ":deploy shop\n");
    set_rows(&mut app, vec![row_with("web", "shop", |_| {})]);
    assert!(app.update(ctrl('l')).is_empty());
    assert_eq!(app.flash.take().unwrap().text, "blocked by guardrail: never delete in prod");
}

#[test]
fn a_cordon_rule_blocks_drain_too() {
    let mut app = nodes_app("Ready");
    app.info.context = "prod".into();
    app.settings.guardrails = guarded("prod", GuardRule::Deny, |g| {
        g.resources = vec!["Node".into()];
        g.actions = vec![GuardAction::Cordon];
    })
    .settings
    .guardrails;
    assert!(type_str(&mut app, "r").is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(app.flash.take().unwrap().text, "blocked by guardrail: never delete in prod");
    // A plan already on its way is checked again.
    app.update(AppEvent::DrainPlanned { context: "prod".into(), node: "n1".into(), plan: Ok(DrainPlan::default()) });
    assert!(app.overlay.is_none());
}

#[test]
fn a_short_name_in_resources_guards_its_kind() {
    let mut app = guarded("prod", GuardRule::Deny, |g| g.resources = vec!["po".into()]);
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    assert!(app.update(ctrl('d')).is_empty());
    assert_eq!(app.flash.take().unwrap().text, "blocked by guardrail: never delete in prod");
}

#[test]
fn our_own_short_name_in_resources_guards_its_kind() {
    let mut app = guarded("prod", GuardRule::Deny, |g| g.resources = vec!["sec".into()]);
    type_str(&mut app, ":secrets shop\n");
    set_rows(&mut app, vec![row_with("db-password", "shop", |_| {})]);
    assert!(app.update(ctrl('d')).is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(app.flash.take().unwrap().text, "blocked by guardrail: never delete in prod");
}

#[test]
fn a_cluster_scoped_node_needs_a_rule_for_any_namespace() {
    let mut app = nodes_app("Ready");
    app.info.context = "prod".into();
    app.settings.guardrails =
        guarded("prod", GuardRule::Deny, |g| g.namespaces = vec!["shop".into()]).settings.guardrails;
    let effects = type_str(&mut app, "r");
    assert!(matches!(&effects[..], [Effect::PlanDrain { .. }]), "{effects:?}");
}

#[test]
fn a_type_name_drain_asks_for_the_node_name_after_planning() {
    let mut app = nodes_app("Ready");
    app.info.context = "prod".into();
    app.settings.guardrails = guarded("prod", GuardRule::TypeName, |_| {}).settings.guardrails;
    let effects = type_str(&mut app, "r");
    assert!(matches!(&effects[..], [Effect::PlanDrain { .. }]), "{effects:?}");
    app.update(AppEvent::DrainPlanned { context: "prod".into(), node: "n1".into(), plan: Ok(DrainPlan::default()) });
    assert_eq!(typed(&app).0.as_deref(), Some("n1"));
}

#[test]
fn edit_with_a_type_name_guardrail_asks_first() {
    let mut app = guarded("prod", GuardRule::TypeName, |g| g.actions = vec![GuardAction::Edit]);
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    assert!(type_str(&mut app, "e").is_empty());
    assert_eq!(typed(&app).0.as_deref(), Some("web-1"));
    app.update(key(KeyCode::Right));
    type_str(&mut app, "web-1");
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(&effects[..], [Effect::Edit(t, _)] if t.name == "web-1"), "{effects:?}");
    // From the YAML view too.
    type_str(&mut app, "y");
    assert!(type_str(&mut app, "e").is_empty());
    assert_eq!(typed(&app).0.as_deref(), Some("web-1"));
}

#[test]
fn a_denied_edit_from_the_yaml_view_is_blocked() {
    let mut app = guarded("prod", GuardRule::Deny, |g| g.actions = vec![GuardAction::Edit]);
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    type_str(&mut app, "y");
    assert!(type_str(&mut app, "e").is_empty());
    assert_eq!(app.flash.as_ref().unwrap().text, "blocked by guardrail: never delete in prod");
}

#[test]
fn shell_with_a_type_name_guardrail_asks_then_picks_the_container() {
    let mut app = guarded("prod", GuardRule::TypeName, |g| g.actions = vec![GuardAction::Shell]);
    set_rows(&mut app, vec![row_with("duo", "shop", |r| r.containers = vec!["main".into(), "sidecar".into()].into())]);
    assert!(type_str(&mut app, "s").is_empty());
    assert_eq!(typed(&app).0.as_deref(), Some("duo"));
    app.update(key(KeyCode::Right));
    type_str(&mut app, "duo");
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert!(matches!(&app.overlay, Some(Overlay::Pick(_))), "{:?}", app.overlay);
    type_str(&mut app, "j");
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(&effects[..], [Effect::Shell(t)] if t.container.as_deref() == Some("sidecar")), "{effects:?}");
}

#[test]
fn s_is_shell_on_a_pod_and_scale_on_a_deployment() {
    let mut app = guarded("prod", GuardRule::Deny, |g| g.actions = vec![GuardAction::Scale]);
    set_rows(&mut app, vec![row_with("web-1", "shop", |r| r.containers = vec!["app".into()].into())]);
    assert!(matches!(&type_str(&mut app, "s")[..], [Effect::Shell(_)]));
    type_str(&mut app, ":deploy shop\n");
    set_rows(&mut app, vec![row_with("web", "shop", |_| {})]);
    type_str(&mut app, "s");
    assert!(app.overlay.is_none(), "no replicas asked for");
    assert_eq!(app.flash.as_ref().unwrap().text, "blocked by guardrail: never delete in prod");
}

#[test]
fn scale_with_a_type_name_guardrail_asks_for_the_name_at_the_confirmation() {
    let mut app = guarded("prod", GuardRule::TypeName, |_| {});
    type_str(&mut app, ":deploy shop\n");
    set_rows(&mut app, vec![row_with("web", "shop", |_| {})]);
    type_str(&mut app, "s");
    assert!(matches!(&app.overlay, Some(Overlay::Input(_))));
    type_str(&mut app, "4\n");
    assert_eq!(typed(&app).0.as_deref(), Some("web"));
}

#[test]
fn deleting_a_namespace_is_matched_by_its_own_name() {
    for namespaces in [vec!["payments".to_string()], Vec::new(), vec!["*".into()]] {
        let mut app = guarded("prod", GuardRule::Deny, |g| g.namespaces = namespaces.clone());
        type_str(&mut app, ":ns\n");
        set_rows(&mut app, vec![row_with("payments", "", |_| {})]);
        assert!(app.update(ctrl('d')).is_empty());
        assert!(app.overlay.is_none(), "{namespaces:?}");
        assert_eq!(app.flash.as_ref().unwrap().text, "blocked by guardrail: never delete in prod");
    }
    let mut app = guarded("prod", GuardRule::Deny, |g| g.namespaces = vec!["payments".into()]);
    type_str(&mut app, ":ns\n");
    set_rows(&mut app, vec![row_with("shop", "", |_| {})]);
    app.update(ctrl('d'));
    assert!(app.overlay.is_some(), "another namespace isn't matched");
}

#[test]
fn every_write_key_is_denied_by_a_matching_rule() {
    // (command, row's containers, keys, the action denied)
    let cases: [(&str, &[&str], AppEvent, GuardAction); 5] = [
        (":po shop\n", &["app"], ctrl('k'), GuardAction::Kill),
        (":deploy shop\n", &[], key(KeyCode::Char('r')), GuardAction::Restart),
        (":cj shop\n", &[], key(KeyCode::Char('t')), GuardAction::Trigger),
        (":deploy shop\n", &[], key(KeyCode::Char('s')), GuardAction::Scale),
        (":po shop\n", &["app"], key(KeyCode::Char('s')), GuardAction::Shell),
    ];
    for (command, containers, k, action) in cases {
        let mut app = guarded("prod", GuardRule::Deny, |g| g.actions = vec![action]);
        type_str(&mut app, command);
        let containers: Vec<String> = containers.iter().map(|c| c.to_string()).collect();
        set_rows(&mut app, vec![row_with("x", "shop", |r| r.containers = containers.into())]);
        assert!(app.update(k).is_empty(), "{action:?}");
        assert!(app.overlay.is_none(), "{action:?}: {:?}", app.overlay);
        assert_eq!(app.flash.as_ref().unwrap().text, "blocked by guardrail: never delete in prod", "{action:?}");
    }
}

#[test]
fn the_typed_input_stops_at_the_longest_kubernetes_name() {
    let mut app = guarded("prod", GuardRule::TypeName, |_| {});
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    app.update(ctrl('d'));
    type_str(&mut app, &"a".repeat(300));
    assert_eq!(typed(&app).1.len(), 253);
}

#[test]
fn skin_switches_live_and_names_unknown_ones() {
    use crate::config::Skin;
    let mut app = app();
    let effects = type_str(&mut app, ":skin light\n");
    assert!(matches!(&effects[..], [Effect::SetSkin(Skin::Light)]), "{effects:?}");
    assert_eq!(app.settings.skin, Skin::Light);
    let effects = type_str(&mut app, ":skin high-contrast\n");
    assert!(matches!(&effects[..], [Effect::SetSkin(Skin::HighContrast)]), "{effects:?}");
    // No argument: the current one.
    assert!(type_str(&mut app, ":skin\n").is_empty());
    let flash = app.flash.clone().unwrap();
    assert_eq!((flash.text.as_str(), flash.is_error()), ("skin: high-contrast", false));
    assert!(type_str(&mut app, ":skin nope\n").is_empty());
    let flash = app.flash.clone().unwrap();
    assert!(flash.is_error() && flash.text.contains("nope"), "{flash:?}");
    assert_eq!(app.settings.skin, Skin::HighContrast);
}

#[test]
fn skin_completes() {
    let mut app = app();
    type_str(&mut app, ":ski\t");
    assert_eq!(app.prompt.as_ref().unwrap().input, "skin");
}

#[test]
fn a_context_switch_applies_that_contexts_skin() {
    use crate::config::Skin;
    let mut app = app();
    let effects = app.update(switched("prod", settings(|s| s.skin = Skin::Light), Remembered::default()));
    assert!(effects.iter().any(|e| matches!(e, Effect::SetSkin(Skin::Light))), "{effects:?}");
    // Back to one without a skin: auto again, whatever `:skin` set.
    type_str(&mut app, ":skin dark\n");
    let effects = app.update(switched("dev", Settings::default(), Remembered::default()));
    assert!(effects.iter().any(|e| matches!(e, Effect::SetSkin(Skin::Auto))), "{effects:?}");
}

// ---- M13: flash levels, terminal title, compact and fullscreen ----------

fn titles(effects: &[Effect]) -> Vec<&str> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::SetTitle(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

#[test]
fn flashes_have_levels() {
    let mut app = app();
    app.update(AppEvent::Done(Ok("deleted pod default/web-1".into())));
    assert_eq!(app.flash.as_ref().unwrap().level, FlashLevel::Info);
    app.update(AppEvent::Done(Err("forbidden".into())));
    assert_eq!(app.flash.as_ref().unwrap().level, FlashLevel::Error);
    app.flash_warn("careful");
    assert_eq!(app.flash.as_ref().unwrap().level, FlashLevel::Warn);
    assert_eq!(FlashLevel::Info.marker(), "✓");
    assert_eq!(FlashLevel::Warn.marker(), "!");
    assert_eq!(FlashLevel::Error.marker(), "✗");
    // Read-only refusals are warnings, not failures.
    let mut ro = readonly_app();
    set_rows(&mut ro, vec![row_with("web-1", "default", |_| {})]);
    ro.update(ctrl('d'));
    let flash = ro.flash.as_ref().unwrap();
    assert_eq!((flash.text.as_str(), flash.level), ("read-only mode: changes are disabled", FlashLevel::Warn));
}

#[test]
fn the_title_is_set_at_start_on_ctx_and_on_namespace_change() {
    let mut app = App::new(FakeCluster::info(), "shop".into(), false);
    let effects = app.start();
    // The alias: `kind-dev` is shown as `dev`.
    assert_eq!(titles(&effects), vec!["k9s-rs: dev/shop"]);
    // Nothing changed, nothing sent.
    assert!(titles(&type_str(&mut app, "j")).is_empty());
    // All namespaces.
    assert_eq!(titles(&type_str(&mut app, "0")), vec!["k9s-rs: dev/all"]);
    assert_eq!(titles(&type_str(&mut app, ":po kube-system\n")), vec!["k9s-rs: dev/kube-system"]);
    let effects = app.update(switched("prod", Settings::default(), Remembered::default()));
    assert_eq!(titles(&effects), vec!["k9s-rs: prod/kubens"]);
    // A long name is shortened; a configured alias wins.
    let arn = "arn:aws:eks:eu-west-1:123456789012:cluster/prod-eu";
    let effects = app.update(switched(arn, Settings::default(), Remembered::default()));
    assert_eq!(titles(&effects), vec!["k9s-rs: prod-eu/kubens"]);
    let s = Settings { alias: Some("payments".into()), ..Settings::default() };
    let effects = app.update(switched(arn, s, Remembered::default()));
    assert_eq!(titles(&effects), vec!["k9s-rs: payments/kubens"]);
}

#[test]
fn the_picker_titles_itself_without_a_context() {
    let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    assert_eq!(titles(&app.start()), vec!["k9s-rs"]);
}

#[test]
fn ctrl_e_toggles_compact_in_every_view_and_survives_ctx() {
    let mut app = app();
    assert!(!app.compact);
    app.update(ctrl('e'));
    assert!(app.compact);
    set_rows(&mut app, vec![row_with("web-1", "default", |_| {})]);
    type_str(&mut app, "y");
    app.update(ctrl('e'));
    assert!(!app.compact);
    app.update(ctrl('e'));
    app.update(switched("prod", Settings::default(), Remembered::default()));
    assert!(app.compact, "a preference, not a view's state");
}

#[test]
fn shift_f_is_fullscreen_in_document_views_and_esc_restores() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |_| {})]);
    type_str(&mut app, "y");
    type_str(&mut app, "F");
    assert!(app.fullscreen && app.fullscreen_now());
    // esc restores before it goes back.
    app.update(key(KeyCode::Esc));
    assert!(!app.fullscreen);
    assert!(matches!(top(&app), View::Text(_)));
    type_str(&mut app, "F");
    type_str(&mut app, "F");
    assert!(!app.fullscreen, "F again restores");
    // Logs and explain too.
    app.update(key(KeyCode::Esc));
    type_str(&mut app, "X");
    type_str(&mut app, "F");
    assert!(app.fullscreen_now());
    app.update(key(KeyCode::Esc));
    app.update(key(KeyCode::Esc));
    // In a table F stays port-forward, and fullscreen doesn't apply.
    assert!(matches!(top(&app), View::Table(_)));
    let effects = type_str(&mut app, "F");
    assert!(matches!(&effects[..], [Effect::PlanForward(_)]), "{effects:?}");
    assert!(!app.fullscreen);
}

#[test]
fn shift_f_is_fullscreen_in_an_events_table() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "default", |r| r.key = "uid-1".into())]);
    type_str(&mut app, "E");
    assert!(top_table(&app).kind.plural == "events");
    assert!(titles(&type_str(&mut app, "F")).is_empty());
    assert!(app.fullscreen_now());
    app.update(key(KeyCode::Esc));
    assert!(!app.fullscreen);
    assert_eq!(top_table(&app).kind.plural, "events");
}

fn open_test_logs(app: &mut App, previous: bool) -> ViewId {
    set_rows(app, vec![row_with("web-1", "default", |r| r.containers = vec!["app".into()].into())]);
    let effects = type_str(app, if previous { "p" } else { "l" });
    let Effect::Logs { view, .. } = effects[0] else { panic!("{effects:?}") };
    view
}

fn top_logs(app: &App) -> &LogView {
    let View::Logs(l) = top(app) else { panic!("no logs on top") };
    l
}

#[test]
fn k_pauses_following_without_moving_the_view() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    app.update(AppEvent::LogLines { view, lines: (0..100).map(|i| format!("l{i}")).collect() });
    let before = top_logs(&app).height;
    type_str(&mut app, "k");
    let l = top_logs(&app);
    assert!(!l.follow, "paused");
    assert_eq!(l.top, 100 - before, "the viewport stays on the newest page");
    assert_eq!(l.new_lines(), 0);
    app.update(AppEvent::LogLines { view, lines: vec!["l100".into(), "l101".into()] });
    let l = top_logs(&app);
    assert_eq!(l.top, 100 - before, "new lines don't move a paused view");
    assert_eq!(l.new_lines(), 2);
}

#[test]
fn new_lines_while_paused_count_only_those_the_filters_show() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    app.update(AppEvent::LogLines { view, lines: (0..50).map(|i| format!("l{i}")).collect() });
    type_str(&mut app, "/keep\n");
    type_str(&mut app, "k");
    assert!(!top_logs(&app).follow);
    app.update(AppEvent::LogLines {
        view,
        lines: vec!["keep a".into(), "drop b".into(), "keep c".into(), "ERROR keep d".into()],
    });
    app.update(AppEvent::LogResumed { view });
    assert_eq!(top_logs(&app).new_lines(), 3, "matching lines, not the marker");
    type_str(&mut app, "!");
    assert_eq!(top_logs(&app).new_lines(), 1, "the warn+ filter counts too");
}

#[test]
fn a_log_notice_is_a_marker_line_the_filters_keep() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    app.update(AppEvent::LogLines { view, lines: vec!["a".into()] });
    app.update(AppEvent::LogNotice { view, text: "container exited (Error, code 1); waiting for restart".into() });
    let l = top_logs(&app);
    assert_eq!(l.lines.len(), 2);
    assert_eq!(LogView::mark_text(&l.lines[1]), Some("container exited (Error, code 1); waiting for restart"));
    assert!(l.visible(&l.lines[1]));
}

#[test]
fn g_and_f_resume_following_at_the_newest_line() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    app.update(AppEvent::LogLines { view, lines: (0..100).map(|i| format!("l{i}")).collect() });
    type_str(&mut app, "k");
    app.update(AppEvent::LogLines { view, lines: vec!["l100".into()] });
    type_str(&mut app, "G");
    let l = top_logs(&app);
    assert!(l.follow);
    assert_eq!(l.new_lines(), 0);
    type_str(&mut app, "gf");
    assert!(top_logs(&app).follow, "f resumes too");
}

#[test]
fn a_digit_reopens_the_stream_with_a_time_window_and_keeps_the_options() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    app.update(AppEvent::LogLines { view, lines: vec!["old".into()] });
    type_str(&mut app, "tw/x\n!");
    let effects = type_str(&mut app, "2");
    assert!(effects.iter().any(|e| matches!(e, Effect::Unwatch(v) if *v == view)), "{effects:?}");
    let Some(Effect::Logs { view: new, target, opts }) = effects.iter().find(|e| matches!(e, Effect::Logs { .. }))
    else {
        panic!("{effects:?}")
    };
    assert_eq!(target.container.as_deref(), Some("app"));
    assert_eq!(opts.since_seconds, Some(300));
    assert!(opts.follow && !opts.previous && opts.since_time.is_none());
    let l = top_logs(&app);
    assert_eq!(l.id, *new, "lines the old stream still had in flight are dropped");
    assert_ne!(*new, view);
    assert!(l.timestamps && l.wrap && l.severe);
    assert_eq!(l.filter.as_ref().unwrap().raw, "x");
    assert_eq!(l.window, Some(300));
    assert_eq!(l.lines.len(), 1, "only the marker: {:?}", l.lines);
    assert!(LogView::is_mark(&l.lines[0]));
    assert!(l.follow);
    // Old lines don't land in the new buffer.
    app.update(AppEvent::LogLines { view, lines: vec!["late".into()] });
    assert_eq!(top_logs(&app).lines.len(), 1);
    // 0 goes back to the tail.
    let effects = type_str(&mut app, "0");
    let Some(Effect::Logs { opts, .. }) = effects.iter().find(|e| matches!(e, Effect::Logs { .. })) else {
        panic!("{effects:?}")
    };
    assert_eq!(opts.since_seconds, None);
    assert_eq!(opts.tail_lines, Some(LOG_TAIL));
    assert_eq!(top_logs(&app).window, None);
}

#[test]
fn time_windows_do_not_apply_to_previous_logs() {
    let mut app = app();
    open_test_logs(&mut app, true);
    let effects = type_str(&mut app, "2");
    assert!(effects.is_empty(), "{effects:?}");
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(flash.level, FlashLevel::Warn);
    assert_eq!(flash.text, "time windows don't apply to previous logs");
    assert_eq!(top_logs(&app).window, None);
}

#[test]
fn bang_shows_warnings_and_errors_and_combines_with_the_filter() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    let lines = ["db: error connecting", "web: error 500", "web: ok", "db: warn slow", "db: fine"];
    app.update(AppEvent::LogLines { view, lines: lines.iter().map(|s| s.to_string()).collect() });
    type_str(&mut app, "!");
    let l = top_logs(&app);
    assert!(l.severe);
    assert_eq!(l.lines.iter().filter(|x| l.visible(x)).count(), 3);
    type_str(&mut app, "/db\n");
    let l = top_logs(&app);
    let shown: Vec<_> = l.lines.iter().filter(|x| l.visible(x)).collect();
    assert_eq!(shown, ["db: error connecting", "db: warn slow"]);
    type_str(&mut app, "!");
    let l = top_logs(&app);
    assert_eq!(l.lines.iter().filter(|x| l.visible(x)).count(), 3, "off again: db lines");
}

#[test]
fn bang_while_paused_keeps_the_first_line_shown() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    let lines = (0..100).map(|i| if i % 3 == 0 { format!("error {i}") } else { format!("info {i}") }).collect();
    app.update(AppEvent::LogLines { view, lines });
    type_str(&mut app, "g");
    for _ in 0..31 {
        type_str(&mut app, "j");
    }
    let first = |app: &App| {
        let l = top_logs(app);
        l.lines.iter().filter(|x| l.visible(x)).nth(l.top).cloned().unwrap()
    };
    assert_eq!(first(&app), "info 31");
    type_str(&mut app, "!");
    assert!(!top_logs(&app).follow);
    assert_eq!(first(&app), "error 33", "the next line that still shows");
    type_str(&mut app, "kk");
    assert_eq!(first(&app), "error 27");
    type_str(&mut app, "!");
    assert_eq!(first(&app), "error 27", "the same line, unfiltered");
}

#[test]
fn zero_on_the_tail_does_nothing() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    app.update(AppEvent::LogLines { view, lines: vec!["kept".into()] });
    assert!(type_str(&mut app, "0").is_empty());
    assert_eq!(top_logs(&app).lines.len(), 1);
    assert_eq!(top_logs(&app).id, view);
}

#[test]
fn a_table_refused_after_loading_acts_on_none_of_its_stale_rows() {
    let mut app = app();
    set_rows(&mut app, pod_rows(3));
    space(&mut app);
    assert_eq!(top_table(&app).model.marked_count(), 1);
    let id = top_table(&app).id;
    app.update(AppEvent::WatchHealth {
        view: id,
        health: crate::feed::WatchHealth::Forbidden { message: "pods is forbidden".into() },
    });
    for ev in [
        ctrl('d'),
        ctrl('k'),
        key(KeyCode::Char('y')),
        key(KeyCode::Char('d')),
        key(KeyCode::Char('e')),
        key(KeyCode::Char('l')),
        key(KeyCode::Char('s')),
        key(KeyCode::Char('c')),
        key(KeyCode::Char('J')),
        key(KeyCode::Char('E')),
        key(KeyCode::Char('X')),
        key(KeyCode::Char('F')),
        key(KeyCode::Enter),
        key(KeyCode::Char(' ')),
    ] {
        let what = format!("{ev:?}");
        let effects = app.update(ev);
        assert!(effects.is_empty(), "{what}: {effects:?}");
        assert!(app.overlay.is_none(), "{what}: {:?}", app.overlay);
        assert!(matches!(app.top(), Some(View::Table(t)) if t.id == id), "{what} opened a view");
    }
    assert_eq!(top_table(&app).model.marked_count(), 1, "marks don't change on rows out of sight");
    // Allowed again, the rows act as before.
    app.update(AppEvent::WatchHealth { view: id, health: crate::feed::WatchHealth::Live });
    assert!(!app.update(key(KeyCode::Char('y'))).is_empty());
}

#[test]
fn a_silent_result_from_another_context_labels_no_other_flash() {
    let mut app = app();
    app.flash_info("switched to prod");
    app.update(AppEvent::Finished { id: 1, context: "staging".into(), result: Ok(String::new()) });
    let f = app.flash.as_ref().expect("the flash stays");
    assert_eq!((f.text.as_str(), f.origin.as_deref()), ("switched to prod", None));
    app.update(AppEvent::Finished { id: 2, context: "staging".into(), result: Ok("restarted web".into()) });
    assert_eq!(app.flash.as_ref().unwrap().origin.as_deref(), Some("staging"));
}

#[test]
fn esc_clearing_the_filter_while_paused_keeps_the_first_line_shown() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    let lines = (0..100).map(|i| if i % 3 == 0 { format!("error {i}") } else { format!("info {i}") }).collect();
    app.update(AppEvent::LogLines { view, lines });
    type_str(&mut app, "/error\n");
    type_str(&mut app, "g");
    for _ in 0..10 {
        type_str(&mut app, "j");
    }
    let first = |app: &App| {
        let l = top_logs(app);
        l.lines.iter().filter(|x| l.visible(x)).nth(l.top).cloned().unwrap()
    };
    assert_eq!(first(&app), "error 30");
    app.update(key(KeyCode::Esc));
    let l = top_logs(&app);
    assert!(l.filter.is_none() && !l.follow, "cleared, still paused");
    assert_eq!(first(&app), "error 30", "the same line, unfiltered");
}

/// Node rows as the feed projects them: STATUS, ROLES, PODS (not yet
/// counted), VERSION, INTERNAL-IP, AGE.
fn node_rows(names: &[&str]) -> Vec<RowRef> {
    names
        .iter()
        .map(|n| {
            row_with(n, "", |r| {
                r.key = format!("uid-{n}");
                r.cells = ["Ready", "<none>", "…", "v1.35.0", "10.0.0.1", ""].map(String::from).into();
            })
        })
        .collect()
}

fn pods_cells(app: &App) -> Vec<(String, String)> {
    let t = top_table(app);
    let i = t.model.column("PODS").expect("a PODS column");
    let mut cells: Vec<_> = (0..t.model.len())
        .map(|n| {
            let r = t.model.row(n).expect("a row");
            (r.name.clone(), r.cells[i].clone())
        })
        .collect();
    cells.sort();
    cells
}

#[test]
fn enter_on_a_node_opens_its_pods_in_all_namespaces() {
    let mut app = app();
    type_str(&mut app, ":nodes\n");
    set_rows(&mut app, node_rows(&["n1", "n2"]));
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Watch { kind, params, count_pods, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "pods");
    assert_eq!(
        params,
        &WatchParams { namespace: None, label_selector: None, field_selector: Some("spec.nodeName=n1".into()) }
    );
    assert!(count_pods.is_none(), "a pods table counts nothing");
    let t = top_table(&app);
    assert_eq!(t.parent.as_deref(), Some("node/n1"));
    assert_eq!(t.title(), "pods(all) node/n1");
    assert!(t.shows_namespace());
    assert_eq!(app.views.len(), 2);
    // Namespace keys don't apply to a drilled-down list.
    assert!(type_str(&mut app, "0").is_empty());
    // esc goes back to the nodes, stopping the pods' watch.
    let child = top_table(&app).id;
    let effects = app.update(key(KeyCode::Esc));
    assert!(matches!(effects[..], [Effect::Unwatch(id)] if id == child), "{effects:?}");
    assert_eq!(top_table(&app).kind.plural, "nodes");
}

#[test]
fn label_filter_on_a_nodes_pods_keeps_the_field_selector() {
    let mut app = app();
    type_str(&mut app, ":nodes\n");
    set_rows(&mut app, node_rows(&["n1"]));
    app.update(key(KeyCode::Enter));
    let effects = type_str(&mut app, "/-l app=web\n");
    let params = watch_params(&effects);
    assert_eq!(params.field_selector.as_deref(), Some("spec.nodeName=n1"));
    assert_eq!(params.label_selector.as_deref(), Some("app=web"));
    assert_eq!(params.namespace, None);
    assert_eq!(top_table(&app).title(), "pods(all) node/n1");
    // Clearing it keeps the field selector too.
    let effects = app.update(key(KeyCode::Esc));
    let params = watch_params(&effects);
    assert_eq!(params.field_selector.as_deref(), Some("spec.nodeName=n1"));
    assert_eq!(params.label_selector, None);
}

#[test]
fn a_nodes_table_counts_pods_while_it_is_open() {
    let mut app = app();
    let effects = type_str(&mut app, ":nodes\n");
    let Some(Effect::Watch { count_pods, .. }) = effects.iter().find(|e| matches!(e, Effect::Watch { .. })) else {
        panic!("{effects:?}")
    };
    assert_eq!(count_pods.as_ref().map(|k| k.plural.as_str()), Some("pods"));
    // Other tables don't.
    let effects = type_str(&mut app, ":deploy\n");
    assert!(effects.iter().any(|e| matches!(e, Effect::Watch { count_pods: None, .. })), "{effects:?}");
}

#[test]
fn the_pods_column_shows_counts_once_they_come() {
    let mut app = app();
    type_str(&mut app, ":nodes\n");
    let id = top_table(&app).id;
    set_rows(&mut app, node_rows(&["n1", "n2", "n3"]));
    assert_eq!(pods_cells(&app), [("n1".into(), "…".into()), ("n2".into(), "…".into()), ("n3".into(), "…".into())]);
    let counts = PodCounts::Counted([("n1".to_owned(), 2), ("n2".to_owned(), 1)].into());
    app.take_dirty();
    app.update(AppEvent::PodCounts { view: id, counts });
    assert!(app.take_dirty());
    let want: Vec<(String, String)> =
        [("n1", "2"), ("n2", "1"), ("n3", "0")].map(|(a, b)| (a.to_owned(), b.to_owned())).into();
    assert_eq!(pods_cells(&app), want);
    // New node rows keep the counts.
    set_rows(&mut app, node_rows(&["n1", "n2", "n3"]));
    assert_eq!(pods_cells(&app), want);
    // It sorts numerically.
    let col = top_table(&app).model.column("PODS").unwrap();
    if let Some(View::Table(t)) = app.top_mut() {
        t.model.sort_by(crate::model::table::SortKey::Column(col));
    }
    let order: Vec<_> = (0..3).map(|n| top_table(&app).model.row(n).unwrap().name.clone()).collect();
    assert_eq!(order, ["n3", "n2", "n1"]);
}

#[test]
fn the_pods_column_says_question_mark_when_pods_are_forbidden() {
    let mut app = app();
    type_str(&mut app, ":nodes\n");
    let id = top_table(&app).id;
    set_rows(&mut app, node_rows(&["n1"]));
    app.update(AppEvent::PodCounts { view: id, counts: PodCounts::Forbidden });
    assert_eq!(pods_cells(&app), [("n1".to_owned(), "?".to_owned())]);
    // The nodes table itself still works.
    assert!(top_table(&app).health == crate::feed::WatchHealth::Live);
    assert!(!app.update(key(KeyCode::Enter)).is_empty());
}

#[test]
fn counts_for_a_view_gone_are_dropped() {
    let mut app = app();
    type_str(&mut app, ":nodes\n");
    let id = top_table(&app).id;
    type_str(&mut app, ":po\n");
    app.update(AppEvent::PodCounts { view: id, counts: PodCounts::Counted([("n1".to_owned(), 1)].into()) });
    assert_eq!(top_table(&app).kind.plural, "pods");
}

// ---- :config ----------------------------------------------------------------

fn config_lines(app: &App) -> Vec<String> {
    match app.top() {
        Some(View::Text(t)) if t.what == TextKind::Config => t.lines.clone(),
        _ => panic!("no config view on top"),
    }
}

fn whatsnew_lines(app: &App) -> Vec<String> {
    match app.top() {
        Some(View::Text(t)) if t.what == TextKind::WhatsNew => t.lines.clone(),
        _ => panic!("no what's new view on top"),
    }
}

#[test]
fn whatsnew_and_changelog_open_the_notes_marking_the_running_version() {
    for cmd in [":whatsnew\n", ":changelog\n"] {
        let mut app = app();
        app.changelog = crate::model::changelog::TEST_CHANGELOG;
        app.version = "0.38.0";
        assert!(type_str(&mut app, cmd).is_empty());
        let Some(View::Text(t)) = app.top() else { panic!("no text view") };
        assert_eq!(t.title(), "what's new");
        let lines = whatsnew_lines(&app);
        assert_eq!(lines[0], "v0.38.0 — See what changed outside git (current)", "{lines:?}");
        assert_eq!(lines.iter().filter(|l| l.contains("(current)")).count(), 1);
    }
}

#[test]
fn whatsnew_for_a_build_not_in_the_changelog_opens_without_a_mark() {
    let mut app = app();
    app.changelog = crate::model::changelog::TEST_CHANGELOG;
    app.version = "0.99.0-dev";
    type_str(&mut app, ":whatsnew\n");
    let lines = whatsnew_lines(&app);
    assert_eq!(lines[0], "v0.38.0 — See what changed outside git");
    assert!(lines.len() > 10);
    assert!(!lines.iter().any(|l| l.contains("(current)")));
}

#[test]
fn the_upgrade_notice_does_not_hide_a_config_warning() {
    let mut app = app();
    app.flash_config_warnings(&["bad key".to_string()]);
    app.flash_upgrade_notice("updated to v0.39.0");
    assert_eq!(app.flash.as_ref().map(|f| f.text.as_str()), Some("bad key"));
    let mut app = self::app();
    app.flash_upgrade_notice("updated to v0.39.0");
    assert_eq!(app.flash.as_ref().map(|f| f.text.as_str()), Some("updated to v0.39.0"));
}

#[test]
fn e_in_the_whats_new_view_edits_nothing() {
    let mut app = app();
    type_str(&mut app, ":whatsnew\n");
    assert!(type_str(&mut app, "e").is_empty());
    assert!(matches!(app.top(), Some(View::Text(_))));
}

fn configured(toml: &str) -> App {
    let mut app = app();
    app.config = crate::config::parse(toml).unwrap().0;
    app.config_path = Some("/home/me/.config/k9s-rs/config.toml".into());
    app.config_exists = true;
    app
}

#[test]
fn config_opens_a_view_with_the_file_the_context_and_each_setting() {
    let mut app = configured(
        "[aliases]\ndp = \"deployments\"\n[[context]]\nmatch = \"*fake*\"\nreadonly = true\n[[guardrail]]\ndeny = true\nactions = [\"delete\"]\ncontexts = [\"*prod*\"]\nreason = \"no\"\n",
    );
    app.config.contexts[0].pattern = format!("*{}*", app.info.context);
    assert!(type_str(&mut app, ":config\n").is_empty());
    let lines = config_lines(&app);
    assert!(lines[0].ends_with("/home/me/.config/k9s-rs/config.toml"), "{lines:?}");
    assert!(lines[1].ends_with(&app.info.context), "{lines:?}");
    let readonly = lines.iter().find(|l| l.starts_with("readonly")).unwrap();
    let squeezed = readonly.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(squeezed.contains(&format!("true (from [[context]] #1 match \"*{}*\")", app.info.context)), "{readonly}");
    let helm = lines.iter().find(|l| l.starts_with("helm_values")).unwrap();
    assert!(helm.contains("secrets") && helm.contains("default"), "{helm}");
    assert!(lines.iter().any(|l| l == "  dp = deployments"), "{lines:?}");
    assert!(lines.iter().any(|l| l == "  #1 deny delete on contexts *prod*: no"), "{lines:?}");
}

#[test]
fn config_says_when_the_file_is_not_created_yet_and_the_flag_wins() {
    let mut app = app();
    app.config_path = Some("/x/config.toml".into());
    app.cli_readonly = true;
    type_str(&mut app, ":config\n");
    let lines = config_lines(&app);
    assert!(lines[0].contains("/x/config.toml (not created yet)"), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("readonly") && l.contains("(from --readonly)")), "{lines:?}");
}

#[test]
fn config_names_a_newer_release_and_the_update_check() {
    let mut app = configured("update_check = false\n");
    type_str(&mut app, ":config\n");
    let lines = config_lines(&app);
    assert!(!lines.iter().any(|l| l.starts_with("newer release")), "{lines:?}");
    let check = lines.iter().find(|l| l.starts_with("update_check")).unwrap();
    assert!(check.contains("false") && check.contains("(from the top level of the file)"), "{check}");
    app.update(AppEvent::NewerRelease("v0.14.0".into()));
    let lines = config_lines(&app);
    assert_eq!(lines[2], "newer release: v0.14.0 — brew upgrade k9s-rs", "{lines:?}");
    assert_eq!(app.newer_release.as_deref(), Some("v0.14.0"));
}

#[test]
fn config_says_the_old_badge_keys_can_go() {
    const LINE: &str = "badge and badge_color are no longer used; you can remove them";
    let mut app = configured("[[context]]\nmatch = \"*\"\nbadge = \"prod\"\nbadge_color = \"red\"\nalias = \"x\"\n");
    type_str(&mut app, ":config\n");
    let lines = config_lines(&app);
    assert_eq!(lines.iter().filter(|l| *l == LINE).count(), 1, "{lines:?}");
    assert!(!lines.iter().any(|l| l.starts_with("badge ") && l != LINE), "no badge setting: {lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("alias") && l.contains('x')), "{lines:?}");
    let mut app = configured("[[context]]\nmatch = \"*\"\nalias = \"x\"\n");
    type_str(&mut app, ":config\n");
    assert!(!config_lines(&app).iter().any(|l| l.contains("badge")));
}

#[test]
fn config_is_a_document_view_that_goes_back() {
    let mut app = configured("");
    type_str(&mut app, ":config\n");
    assert!(matches!(app.top(), Some(View::Text(_))));
    app.update(key(KeyCode::Esc));
    assert!(matches!(app.top(), Some(View::Table(_))));
}

#[test]
fn config_completes_at_the_prompt() {
    let mut app = app();
    type_str(&mut app, ":conf");
    assert!(app.prompt.as_ref().unwrap().suggestions.iter().any(|s| s.name == "config"));
}

// ---- editing the config -----------------------------------------------------

use std::path::PathBuf;

fn reloaded(app: &mut App, toml: &str, warnings: &[&str]) -> Vec<Effect> {
    let config = crate::config::parse(toml).unwrap().0;
    let warnings = warnings.iter().map(|w| w.to_string()).collect();
    app.update(AppEvent::ConfigReloaded { config, warnings, help_updated: false })
}

#[test]
fn a_save_that_updated_the_help_says_so() {
    let mut app = configured("");
    type_str(&mut app, ":config\n");
    let config = crate::config::parse("readonly = true\n").unwrap().0;
    app.update(AppEvent::ConfigReloaded { config, warnings: Vec::new(), help_updated: true });
    let flash = app.flash.as_ref().unwrap();
    assert_eq!((flash.text.as_str(), flash.level), ("config saved; its help comments were updated", FlashLevel::Info));
    // A warning still comes first, and the update is added to it.
    let config = crate::config::parse("nope = 1\n").unwrap().0;
    let warnings = vec!["config: unknown key \"nope\" ignored".to_string()];
    app.update(AppEvent::ConfigReloaded { config, warnings, help_updated: true });
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(flash.text, "config: unknown key \"nope\" ignored (help comments updated)");
    assert_eq!(flash.level, FlashLevel::Warn);
    let config = crate::config::parse("nope = 1\nnah = 2\n").unwrap().0;
    let warnings =
        vec!["config: unknown key \"nope\" ignored".to_string(), "config: unknown key \"nah\" ignored".into()];
    app.update(AppEvent::ConfigReloaded { config, warnings, help_updated: true });
    assert_eq!(
        app.flash.as_ref().unwrap().text,
        "config: unknown key \"nope\" ignored (+1 more) (help comments updated)"
    );
}

fn switches(effects: &[Effect]) -> Vec<&str> {
    effects.iter().filter_map(|e| if let Effect::SwitchContext(c) = e { Some(c.as_str()) } else { None }).collect()
}

#[test]
fn e_in_config_edits_the_file_even_when_read_only() {
    let mut app = configured("");
    app.readonly = true;
    type_str(&mut app, ":config\n");
    let effects = type_str(&mut app, "e");
    let [Effect::EditConfig { path }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(path, &PathBuf::from("/home/me/.config/k9s-rs/config.toml"));
    assert!(Effect::EditConfig { path: path.clone() }.takes_terminal());
}

#[test]
fn e_in_config_with_nowhere_to_keep_the_file_says_so() {
    let mut app = app();
    type_str(&mut app, ":config\n");
    assert!(type_str(&mut app, "e").is_empty());
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(flash.level, FlashLevel::Warn);
    assert!(flash.text.contains("HOME"), "{}", flash.text);
}

#[test]
fn e_elsewhere_still_edits_the_object() {
    let mut app = configured("");
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    assert!(matches!(&type_str(&mut app, "e")[..], [Effect::Edit(..)]));
    app.readonly = true;
    assert!(type_str(&mut app, "e").is_empty());
    assert_eq!(app.flash.as_ref().unwrap().text, "read-only mode: changes are disabled");
}

#[test]
fn a_reloaded_config_applies_at_once() {
    let mut app = configured("");
    let effects = reloaded(
        &mut app,
        "skin = \"light\"\n[aliases]\nweb = \"pods shop app=web\"\n[[context]]\nmatch = \"kind-dev\"\nalias = \"devbox\"\n[[guardrail]]\ndeny = true\nactions = [\"delete\"]\n",
        &[],
    );
    assert_eq!(app.settings.alias.as_deref(), Some("devbox"));
    assert_eq!(app.settings.guardrails.len(), 1);
    assert!(app.registry.is_alias("web"));
    assert_eq!(app.config.aliases.len(), 1);
    assert!(effects.iter().any(|e| matches!(e, Effect::SetSkin(Skin::Light))), "{effects:?}");
    assert!(switches(&effects).is_empty(), "readonly didn't change: {effects:?}");
    let flash = app.flash.as_ref().unwrap();
    assert_eq!((flash.text.as_str(), flash.level), ("config reloaded", FlashLevel::Info));
    assert_eq!(format!("{} {}", flash.level.marker(), flash.text), "✓ config reloaded");
    // The guardrail is live.
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    assert!(app.update(ctrl('d')).is_empty());
    assert!(app.flash.as_ref().unwrap().text.starts_with("blocked by guardrail"));
    // And dropped aliases go.
    reloaded(&mut app, "", &[]);
    assert!(!app.registry.is_alias("web"));
    assert!(app.settings.guardrails.is_empty() && app.settings.alias.is_none());
}

#[test]
fn a_reload_with_warnings_flashes_the_first() {
    let mut app = configured("");
    reloaded(&mut app, "", &["config: unknown key \"a\" ignored", "config: unknown key \"b\" ignored"]);
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(flash.level, FlashLevel::Warn);
    assert_eq!(flash.text, "config: unknown key \"a\" ignored (+1 more)");
    // A shadowing alias is warned about too, as at startup.
    reloaded(&mut app, "[aliases]\npo = \"deployments\"\n", &[]);
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(
        (flash.text.as_str(), flash.level),
        ("alias \"po\" shadows a built-in name and is ignored", FlashLevel::Warn)
    );
}

fn cluster_readonly(effects: &[Effect]) -> Vec<bool> {
    effects.iter().filter_map(|e| if let Effect::SetClusterReadonly(on) = e { Some(*on) } else { None }).collect()
}

#[test]
fn a_readonly_change_applies_in_place_without_a_reconnect() {
    let mut app = configured("");
    type_str(
        &mut app,
        ":po shop
",
    );
    app.forwards.push(forward_info(1, 8080, 2));
    app.in_flight.push(InFlight { id: 9, text: "deleting web-1".into(), started: None });
    type_str(
        &mut app, ":config
",
    );
    let depth = app.views.len();

    let effects = reloaded(&mut app, "readonly = true\n", &[]);
    assert_eq!(cluster_readonly(&effects), [true], "{effects:?}");
    assert!(switches(&effects).is_empty(), "no reconnect: {effects:?}");
    assert!(app.readonly, "the app refuses changes at once");
    // The user stays where they were.
    assert_eq!(app.views.len(), depth);
    assert!(matches!(app.top(), Some(View::Text(t)) if t.what == TextKind::Config));
    assert_eq!(app.namespace.as_deref(), Some("shop"));
    assert_eq!(app.forwards.len(), 1);
    assert_eq!(app.in_flight.len(), 1);
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(format!("{} {}", flash.level.marker(), flash.text), "✓ config reloaded");

    // No change to readonly: nothing for the cluster.
    let effects = reloaded(&mut app, "readonly = true\nskin = \"dark\"\n", &[]);
    assert!(cluster_readonly(&effects).is_empty(), "{effects:?}");

    // Back off; a warning still shows.
    let effects = reloaded(
        &mut app,
        "[[context]]\nmatch = \"kind-*\"\nreadonly = false\n",
        &["config: unknown key \"x\" ignored"],
    );
    assert_eq!(cluster_readonly(&effects), [false], "{effects:?}");
    assert!(switches(&effects).is_empty(), "{effects:?}");
    assert!(!app.readonly);
    let flash = app.flash.as_ref().unwrap();
    assert_eq!((flash.text.as_str(), flash.level), ("config: unknown key \"x\" ignored", FlashLevel::Warn));
    assert_eq!(app.views.len(), depth);
}

#[test]
fn with_the_flag_a_reload_never_turns_readonly_off() {
    let mut app = configured("");
    app.cli_readonly = true;
    app.apply_settings(app.config.settings_for(&app.info.context, true));
    let effects = reloaded(&mut app, "readonly = false\n", &[]);
    assert!(switches(&effects).is_empty(), "{effects:?}");
    assert!(cluster_readonly(&effects).iter().all(|on| *on), "{effects:?}");
    assert!(app.readonly);
}

#[test]
fn a_reload_refreshes_the_open_config_view_and_the_file_exists() {
    let mut app = configured("");
    app.config_exists = false;
    type_str(&mut app, ":config\n");
    assert!(config_lines(&app)[0].contains("not created yet"));
    reloaded(&mut app, "skin = \"light\"\n", &[]);
    assert!(app.config_exists);
    let lines = config_lines(&app);
    assert!(!lines[0].contains("not created yet"), "{lines:?}");
    assert!(lines.iter().any(|l| l.starts_with("skin") && l.contains("light")), "{lines:?}");
}

#[test]
fn a_reload_on_the_picker_switches_nothing() {
    let contexts = vec![FakeCluster::info()];
    let mut app = App::picker(contexts, false, None, Config::default());
    let effects = reloaded(&mut app, "readonly = true\nskin = \"light\"\n[aliases]\nweb = \"pods\"\n", &[]);
    assert!(switches(&effects).is_empty(), "{effects:?}");
    assert!(effects.iter().any(|e| matches!(e, Effect::SetSkin(Skin::Light))), "{effects:?}");
    assert_eq!(app.config.readonly, Some(true));
    assert!(app.registry.is_alias("web"));
}

#[test]
fn a_context_switch_keeps_the_flag_and_the_config_file() {
    let mut app = configured("");
    app.cli_readonly = true;
    app.update(AppEvent::ContextSwitched {
        info: ClusterInfo { context: "kind-other".into(), ..FakeCluster::info() },
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    assert!(app.cli_readonly);
    assert_eq!(app.config_path, Some(PathBuf::from("/home/me/.config/k9s-rs/config.toml")));
    assert!(app.config_exists);
}

#[test]
fn a_reload_during_a_ctx_switch_applies_to_the_new_context() {
    let mut app = configured("");
    app.contexts = vec![FakeCluster::info(), ClusterInfo { context: "prod".into(), ..FakeCluster::info() }];
    let effects = type_str(&mut app, ":ctx prod\n");
    assert_eq!(switches(&effects), ["prod"]);
    // The connector read the old file; the new one makes prod read-only.
    reloaded(&mut app, "[[context]]\nmatch = \"prod\"\nreadonly = true\nalias = \"live\"\n", &[]);
    let old = Settings::default();
    let effects = app.update(AppEvent::ContextSwitched {
        info: ClusterInfo { context: "prod".into(), ..FakeCluster::info() },
        contexts: Vec::new(),
        settings: Box::new(old),
        remembered: Remembered::default(),
    });
    assert!(app.readonly, "the app follows the new file");
    assert_eq!(app.settings.alias.as_deref(), Some("live"));
    assert_eq!(cluster_readonly(&effects), [true], "and the cluster too: {effects:?}");
}

#[test]
fn a_switch_without_a_reload_keeps_the_connectors_settings() {
    let mut app = configured("readonly = true\n");
    app.contexts = vec![FakeCluster::info(), ClusterInfo { context: "prod".into(), ..FakeCluster::info() }];
    type_str(&mut app, ":ctx prod\n");
    let settings = app.config.settings_for("prod", false);
    let effects = app.update(AppEvent::ContextSwitched {
        info: ClusterInfo { context: "prod".into(), ..FakeCluster::info() },
        contexts: Vec::new(),
        settings: Box::new(settings),
        remembered: Remembered::default(),
    });
    assert!(app.readonly);
    assert!(cluster_readonly(&effects).is_empty(), "{effects:?}");
}

#[test]
fn a_reload_refreshes_the_aliases_of_an_open_contexts_table() {
    let contexts = vec![
        ClusterInfo { context: "payments-eu".into(), ..FakeCluster::info() },
        ClusterInfo { context: "sandbox".into(), ..FakeCluster::info() },
    ];
    let mut app = App::picker(contexts, false, None, Config::default());
    let alias = |app: &App, name: &str| match app.top() {
        Some(View::Table(t)) => (0..t.model.len())
            .filter_map(|i| t.model.row(i))
            .find(|r| r.name == name)
            .and_then(|r| r.alias.clone())
            .unwrap(),
        _ => panic!("no table"),
    };
    assert_eq!(alias(&app, "payments-eu"), "payments-eu");
    reloaded(&mut app, "[[context]]\nmatch = \"payments-*\"\nalias = \"pay\"\n", &[]);
    assert_eq!(alias(&app, "payments-eu"), "pay");
    assert_eq!(alias(&app, "sandbox"), "sandbox");
}

#[test]
fn at_a_picker_start_config_shows_the_top_level_only() {
    let mut app = App::picker(vec![FakeCluster::info()], false, None, Config::default());
    app.config = crate::config::parse("skin = \"light\"\n[[context]]\nmatch = \"*\"\nreadonly = true\nalias = \"x\"\n")
        .unwrap()
        .0;
    app.config_path = Some("/x/config.toml".into());
    app.config_exists = true;
    type_str(&mut app, ":config\n");
    let lines = config_lines(&app);
    assert_eq!(lines[1], "context  (none picked yet)");
    let line = |key: &str| lines.iter().find(|l| l.starts_with(key)).unwrap().clone();
    assert!(line("readonly").contains("false") && line("readonly").contains("(default)"), "{lines:?}");
    assert!(line("alias").contains("(none)"), "{lines:?}");
    assert!(line("skin").contains("light") && line("skin").contains("top level"), "{lines:?}");
    assert!(!lines.iter().any(|l| l.contains("[[context]]")), "{lines:?}");
}

#[test]
fn the_startup_picker_starts_on_the_kubeconfig_current_context_without_a_mark() {
    let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    assert_eq!(top_table(&app).model.cursor(), 0);
    app.select_context("kind-other");
    let t = top_table(&app);
    assert_eq!(t.model.selected().map(|r| r.key.as_str()), Some("kind-other"));
    // Nothing is connected yet.
    assert!((0..t.model.len()).all(|i| !t.model.row(i).unwrap().current));
    // A name that isn't listed leaves the cursor.
    app.select_context("nope");
    assert_eq!(top_table(&app).model.selected().map(|r| r.key.as_str()), Some("kind-other"));
}

#[test]
fn config_view_says_where_a_failed_save_kept_the_edit() {
    let mut app = configured("");
    type_str(&mut app, ":config\n");
    assert!(!config_lines(&app).iter().any(|l| l.starts_with("kept edit:")));
    app.update(AppEvent::KeptEdit(Some("/home/me/.config/k9s-rs/config.toml.k9srs-failed".into())));
    let lines = config_lines(&app);
    assert!(lines.contains(&"kept edit: /home/me/.config/k9s-rs/config.toml.k9srs-failed".to_string()), "{lines:?}");
    // A later good save leaves the file, so the line stays; only the file
    // being gone (the KeptEdit event with None) clears it.
    reloaded(&mut app, "skin = \"light\"\n", &[]);
    assert!(config_lines(&app).iter().any(|l| l.starts_with("kept edit:")));
    app.update(AppEvent::KeptEdit(None));
    assert!(!config_lines(&app).iter().any(|l| l.starts_with("kept edit:")));
}

/// 2026-12-06T12:00:00Z.
const DEC_6: i64 = 1_796_558_400;

fn dex_ended() -> LastTermination {
    LastTermination {
        exit_code: 20,
        signal: None,
        reason: Some("Error".into()),
        finished_at: Some("2026-12-06T07:18:23Z".parse().unwrap()),
    }
}

fn dex_lines() -> Vec<String> {
    let mut lines: Vec<String> =
        (0..60).map(|i| format!("2026-12-06T07:18:{:02}.000000000Z level=info msg=step{i}", i % 60)).collect();
    lines[10] = "2026-12-06T07:18:10.000000000Z level=error msg=\"an earlier error\"".into();
    lines[40] = "2026-12-06T07:18:40.000000000Z level=fatal msg=\"server.secretkey is missing\"".into();
    lines[50] = "2026-12-06T07:18:50.000000000Z level=warning msg=\"only a warning\"".into();
    lines
}

#[test]
fn previous_logs_title_says_how_the_container_ended() {
    let mut app = app();
    app.now = DEC_6;
    let view = open_test_logs(&mut app, true);
    assert_eq!(top_logs(&app).title(), "logs default/web-1:app (previous)", "until the pod says");
    app.update(AppEvent::LastTermination { view, info: dex_ended() });
    assert_eq!(top_logs(&app).title(), "logs default/web-1:app (previous · exited 20 Error 07:18:23Z)");
}

#[test]
fn ended_previous_logs_jump_to_the_last_error_and_say_why() {
    let mut app = app();
    app.now = DEC_6;
    let view = open_test_logs(&mut app, true);
    app.update(AppEvent::LogLines { view, lines: dex_lines() });
    app.update(AppEvent::LastTermination { view, info: dex_ended() });
    app.update(AppEvent::LogEnded { view, error: None });
    let l = top_logs(&app);
    assert_eq!(l.highlight, Some(40), "the fatal line, not the later warning");
    assert!(!l.follow);
    assert!(l.top <= 40 && 40 < l.top + l.height, "on screen: top {} height {}", l.top, l.height);
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(flash.level, FlashLevel::Warn, "it failed");
    assert_eq!(flash.text, "ended: exited 20 Error · last error: level=fatal msg=\"server.secretkey is missing\"");
    type_str(&mut app, "j");
    assert_eq!(top_logs(&app).highlight, None, "the next key clears the highlight");
}

#[test]
fn the_last_error_is_trimmed_to_the_width() {
    let mut app = app();
    app.now = DEC_6;
    let view = open_test_logs(&mut app, true);
    if let View::Logs(l) = app.views.last_mut().unwrap() {
        l.width = 60;
    }
    app.update(AppEvent::LogLines { view, lines: dex_lines() });
    app.update(AppEvent::LastTermination { view, info: dex_ended() });
    app.update(AppEvent::LogEnded { view, error: None });
    let text = &app.flash.as_ref().unwrap().text;
    assert_eq!(text, "ended: exited 20 Error · last error: level=fatal msg=\"serve…");
    assert_eq!(text.chars().count(), 60);
}

#[test]
fn a_clean_exit_is_only_info_and_another_day_shows_the_date() {
    let mut app = app();
    app.now = DEC_6 + 86_400;
    let view = open_test_logs(&mut app, true);
    app.update(AppEvent::LogLines { view, lines: dex_lines() });
    let info = LastTermination { exit_code: 0, reason: Some("Completed".into()), ..dex_ended() };
    app.update(AppEvent::LastTermination { view, info });
    app.update(AppEvent::LogEnded { view, error: None });
    assert_eq!(top_logs(&app).title(), "logs default/web-1:app (previous · exited 0 Completed 2026-12-06 07:18:23Z)");
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(flash.level, FlashLevel::Info);
    assert!(flash.text.starts_with("ended: exited 0 Completed · last error: "), "{}", flash.text);
}

#[test]
fn a_signal_or_an_unknown_ending_warns() {
    let mut app = app();
    app.now = DEC_6;
    let view = open_test_logs(&mut app, true);
    app.update(AppEvent::LogLines { view, lines: vec!["level=info msg=bye".into()] });
    let info = LastTermination { exit_code: 0, signal: Some(9), reason: None, ..dex_ended() };
    app.update(AppEvent::LastTermination { view, info });
    app.update(AppEvent::LogEnded { view, error: None });
    let flash = app.flash.as_ref().unwrap();
    assert_eq!((flash.text.as_str(), flash.level), ("ended: killed by signal 9", FlashLevel::Warn));
}

#[test]
fn ended_previous_logs_without_an_error_stay_at_the_end() {
    let mut app = app();
    app.now = DEC_6;
    let view = open_test_logs(&mut app, true);
    let lines = (0..60).map(|i| format!("level=info msg=step{i}")).collect();
    app.update(AppEvent::LogLines { view, lines });
    app.update(AppEvent::LastTermination { view, info: dex_ended() });
    app.update(AppEvent::LogEnded { view, error: None });
    let l = top_logs(&app);
    assert!(l.follow && l.highlight.is_none());
    assert_eq!(app.flash.as_ref().unwrap().text, "ended: exited 20 Error");
}

#[test]
fn ended_previous_logs_with_an_unknown_ending_still_jump() {
    let mut app = app();
    app.now = DEC_6;
    let view = open_test_logs(&mut app, true);
    app.update(AppEvent::LogLines { view, lines: dex_lines() });
    app.update(AppEvent::LogEnded { view, error: None });
    assert_eq!(top_logs(&app).highlight, Some(40));
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(flash.text, "last error: level=fatal msg=\"server.secretkey is missing\"");
    assert_eq!(flash.level, FlashLevel::Warn, "not known to have ended well");
    assert_eq!(top_logs(&app).title(), "logs default/web-1:app (previous)");
}

#[test]
fn current_logs_never_jump() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    app.update(AppEvent::LogLines { view, lines: dex_lines() });
    app.update(AppEvent::LogEnded { view, error: None });
    let l = top_logs(&app);
    assert!(l.follow && l.highlight.is_none());
    assert!(app.flash.is_none());
}

use crate::model::container_choice::{ContainerInfo, ContainerKind};

/// A container that restarted `restarts` times, its last run ending with
/// exit 1 Error at `ended`, if given.
fn container(name: &str, kind: ContainerKind, restarts: i32, ended: Option<&str>) -> ContainerInfo {
    ContainerInfo {
        name: name.into(),
        kind,
        restarts,
        last: ended.map(|at| LastTermination {
            exit_code: 1,
            signal: None,
            reason: Some("Error".into()),
            finished_at: Some(at.parse().unwrap()),
        }),
    }
}

fn pod_with(name: &str, infos: Vec<ContainerInfo>, default: Option<&str>) -> RowRef {
    row_with(name, "shop", |r| {
        r.containers = infos.iter().map(|c| c.name.clone()).collect();
        r.container_info = infos.into();
        r.default_container = default.map(str::to_owned);
    })
}

fn logs_target(effects: &[Effect]) -> (String, Option<String>, bool) {
    let Effect::Logs { target, opts, .. } = &effects[0] else { panic!("{effects:?}") };
    (target.pod.clone(), target.container.clone(), opts.previous)
}

#[test]
fn previous_logs_open_the_one_container_that_restarted() {
    let mut app = app();
    let infos = vec![
        container("dex", ContainerKind::Regular, 3, Some("2026-12-06T07:00:00Z")),
        container("sidecar", ContainerKind::Regular, 0, None),
    ];
    set_rows(&mut app, vec![pod_with("argocd-dex-server", infos, None)]);
    let effects = type_str(&mut app, "p");
    assert!(app.overlay.is_none());
    assert_eq!(logs_target(&effects), ("argocd-dex-server".into(), Some("dex".into()), true));
}

#[test]
fn previous_logs_count_an_init_container_that_restarted() {
    let mut app = app();
    let infos = vec![
        container("migrate", ContainerKind::Init, 2, Some("2026-12-06T07:00:00Z")),
        container("app", ContainerKind::Regular, 0, None),
    ];
    set_rows(&mut app, vec![pod_with("web-1", infos, None)]);
    let effects = type_str(&mut app, "p");
    assert_eq!(logs_target(&effects), ("web-1".into(), Some("migrate".into()), true));
}

#[test]
fn previous_logs_pick_among_the_restarted_latest_ended_first() {
    let mut app = app();
    let infos = vec![
        container("old", ContainerKind::Regular, 1, Some("2026-12-06T07:00:00Z")),
        container("fine", ContainerKind::Regular, 0, None),
        container("new", ContainerKind::Regular, 4, Some("2026-12-06T09:00:00Z")),
        container("unknown", ContainerKind::Regular, 2, None),
    ];
    set_rows(&mut app, vec![pod_with("web-1", infos, None)]);
    assert!(type_str(&mut app, "p").is_empty());
    let Some(Overlay::Pick(p)) = &app.overlay else { panic!("a picker") };
    assert_eq!(
        p.items,
        ["new       4 restarts · exited 1 Error", "old       1 restart · exited 1 Error", "unknown   2 restarts",]
    );
    assert_eq!(p.selected, 0);
    type_str(&mut app, "j");
    let effects = app.update(key(KeyCode::Enter));
    assert_eq!(logs_target(&effects), ("web-1".into(), Some("old".into()), true));
}

#[test]
fn previous_logs_with_no_restarts_warn_and_open_nothing() {
    let mut app = app();
    let infos = vec![container("a", ContainerKind::Regular, 0, None), container("b", ContainerKind::Regular, 0, None)];
    set_rows(&mut app, vec![pod_with("calm", infos, None)]);
    assert!(type_str(&mut app, "p").is_empty());
    assert!(app.overlay.is_none());
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(
        (flash.text.as_str(), flash.level),
        ("no container in calm has restarted — nothing to show", FlashLevel::Warn)
    );
}

#[test]
fn previous_logs_of_a_container_row_that_never_restarted_warn() {
    let mut app = app();
    let infos = vec![container("a", ContainerKind::Regular, 0, None), container("b", ContainerKind::Regular, 1, None)];
    set_rows(&mut app, vec![pod_with("duo", infos.clone(), None)]);
    app.update(key(KeyCode::Enter));
    let rows =
        infos.into_iter().map(|c| row_with(&c.name.clone(), "shop", |r| r.container_info = vec![c].into())).collect();
    set_rows(&mut app, rows);
    assert!(type_str(&mut app, "p").is_empty());
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(
        (flash.text.as_str(), flash.level),
        ("container a in duo has not restarted — nothing to show", FlashLevel::Warn)
    );
    type_str(&mut app, "j");
    let effects = type_str(&mut app, "p");
    assert_eq!(logs_target(&effects), ("duo".into(), Some("b".into()), true));
}

#[test]
fn logs_open_all_containers_with_the_default_first_and_a_missing_default_changes_nothing() {
    let mut app = app();
    let infos =
        || vec![container("web", ContainerKind::Regular, 0, None), container("api", ContainerKind::Regular, 0, None)];
    set_rows(&mut app, vec![pod_with("web-1", infos(), Some("api"))]);
    let effects = type_str(&mut app, "l");
    let Effect::AllLogs { containers, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(containers, &["api", "web"], "the default first");

    let mut app = self::app();
    set_rows(&mut app, vec![pod_with("web-1", infos(), Some("gone"))]);
    let effects = type_str(&mut app, "l");
    assert!(app.overlay.is_none());
    let Effect::AllLogs { containers, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(containers, &["web", "api"], "a missing default: spec order");
}

#[test]
fn logs_of_a_pod_without_a_default_open_all_its_containers() {
    let mut app = app();
    set_rows(&mut app, vec![otel_pod(None)]);
    let effects = type_str(&mut app, "l");
    assert!(app.overlay.is_none());
    let Effect::AllLogs { target, containers, opts, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((target.pod.as_str(), target.container.as_deref()), ("web-1", None));
    assert_eq!(containers, &["install-otel", "node-app"], "two streams, init first");
    assert!(opts.follow && !opts.previous);
    assert_eq!(top_logs(&app).title(), "logs shop/web-1 · all containers");
}

#[test]
fn all_containers_are_init_sidecar_and_regular_ones_in_spec_order() {
    let mut app = app();
    let infos = vec![
        container("setup", ContainerKind::Init, 0, None),
        container("proxy", ContainerKind::Sidecar, 0, None),
        container("web", ContainerKind::Regular, 0, None),
        container("worker", ContainerKind::Regular, 0, None),
    ];
    set_rows(&mut app, vec![pod_with("web-1", infos, None)]);
    let effects = type_str(&mut app, "l");
    let Effect::AllLogs { containers, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(containers, &["setup", "proxy", "web", "worker"]);
}

#[test]
fn a_grafana_like_pod_opens_all_three_containers_with_the_default_first_in_the_cycle() {
    let mut app = app();
    let infos = vec![
        container("grafana-sc-dashboard", ContainerKind::Regular, 0, None),
        container("grafana-sc-datasources", ContainerKind::Regular, 0, None),
        container("grafana", ContainerKind::Regular, 0, None),
    ];
    set_rows(&mut app, vec![pod_with("grafana-0", infos, Some("grafana"))]);
    let effects = type_str(&mut app, "l");
    let Effect::AllLogs { containers, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(containers, &["grafana", "grafana-sc-dashboard", "grafana-sc-datasources"]);
    assert_eq!(top_logs(&app).containers, *containers);
    assert_eq!(top_logs(&app).title(), "logs shop/grafana-0 · all containers");
    type_str(&mut app, "c");
    assert_eq!(top_logs(&app).title(), "logs shop/grafana-0 · grafana (1 of 3)", "c goes to the default first");
}

#[test]
fn the_default_annotation_only_orders_the_containers() {
    let mut app = app();
    set_rows(&mut app, vec![otel_pod(Some("node-app"))]);
    let effects = type_str(&mut app, "l");
    let Effect::AllLogs { containers, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(containers, &["node-app", "install-otel"]);
}

#[test]
fn a_single_container_pod_still_opens_that_container() {
    let mut app = app();
    set_rows(&mut app, vec![pod_with("web-1", vec![container("web", ContainerKind::Regular, 0, None)], Some("web"))]);
    let effects = type_str(&mut app, "l");
    assert_eq!(logs_target(&effects), ("web-1".into(), Some("web".into()), false));
    assert!(top_logs(&app).containers.is_empty());
}

#[test]
fn logs_of_a_single_container_pod_are_not_all_containers() {
    let mut app = app();
    set_rows(&mut app, vec![pod_with("web-1", vec![container("app", ContainerKind::Regular, 0, None)], None)]);
    let effects = type_str(&mut app, "l");
    assert_eq!(logs_target(&effects), ("web-1".into(), Some("app".into()), false));
    assert_eq!(top_logs(&app).title(), "logs shop/web-1:app");
}

#[test]
fn a_container_row_still_opens_one_container() {
    let mut app = app();
    set_rows(&mut app, vec![otel_pod(None)]);
    app.update(key(KeyCode::Enter));
    set_rows(&mut app, vec![row_with("node-app", "shop", |_| {})]);
    let effects = type_str(&mut app, "l");
    assert_eq!(logs_target(&effects), ("web-1".into(), Some("node-app".into()), false));
}

#[test]
fn previous_logs_open_a_native_sidecar_that_restarted() {
    let mut app = app();
    let infos = vec![
        container("setup", ContainerKind::Init, 0, None),
        container("istio-proxy", ContainerKind::Sidecar, 2, Some("2026-12-06T07:00:00Z")),
        container("app", ContainerKind::Regular, 0, None),
    ];
    set_rows(&mut app, vec![pod_with("web-1", infos, None)]);
    let effects = type_str(&mut app, "p");
    assert!(app.overlay.is_none());
    assert_eq!(logs_target(&effects), ("web-1".into(), Some("istio-proxy".into()), true));
}

#[test]
fn keys_the_grid_does_not_offer_do_nothing_but_flash() {
    let cases = [
        (":deploy shop\n", ctrl('k'), "kill works on pods"),
        (":ns\n", key(KeyCode::Char('J')), "this kind has no owner to jump to"),
        (":no\n", key(KeyCode::Char('J')), "this kind has no owner to jump to"),
        (":events\n", key(KeyCode::Char('J')), "this kind has no owner to jump to"),
        (":events\n", key(KeyCode::Char('E')), "events have no events"),
        (":events\n", key(KeyCode::Char('X')), "an event has nothing to explain"),
    ];
    for (command, k, flash) in cases {
        let mut app = app();
        type_str(&mut app, command);
        set_rows(&mut app, vec![row_with("x", "shop", |_| {})]);
        assert!(app.update(k).is_empty(), "{command:?}");
        assert!(app.overlay.is_none(), "{command:?}: {:?}", app.overlay);
        assert_eq!(app.flash.as_ref().unwrap().text, flash, "{command:?}");
    }
}

fn events_entry() -> Evidence {
    Evidence::Events { namespace: Some("shop".into()), uid: "p-uid".into(), label: "pod/web-1".into() }
}

fn grouped_view() -> (App, ViewId) {
    explaining(vec![
        grouped(Group::Containers, Severity::Error, "crash loop", crash_container(false)),
        grouped(Group::Containers, Severity::Warn, "not ready", crash_container(false)),
        grouped(Group::Evidence, Severity::Info, "08:00:00  BackOff: back-off", events_entry()),
        grouped(Group::Evidence, Severity::Info, "07:59:00  Failed: pull", events_entry()),
    ])
}

#[test]
fn the_cursor_moves_over_findings_only_across_group_boundaries() {
    let (mut app, _) = grouped_view();
    let mut seen = vec![explain_view(&app).selected];
    for _ in 0..5 {
        type_str(&mut app, "j");
        seen.push(explain_view(&app).selected);
    }
    // One step per finding, never an extra one for a heading, and it stops at the end.
    assert_eq!(seen, [0, 1, 2, 3, 3, 3]);
    for _ in 0..5 {
        type_str(&mut app, "k");
    }
    assert_eq!(explain_view(&app).selected, 0);
    type_str(&mut app, "G");
    assert_eq!(explain_view(&app).selected, 3);
}

#[test]
fn enter_on_an_evidence_entry_opens_the_events_of_its_object() {
    let (mut app, _) = grouped_view();
    type_str(&mut app, "jj");
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "events");
    assert_eq!(params.field_selector.as_deref(), Some("involvedObject.uid=p-uid"));
    assert_eq!(top_table(&app).title(), "events(shop) events of pod/web-1");
}

#[test]
fn enter_on_a_finding_still_describes_and_the_title_counts_findings_not_evidence() {
    let (mut app, _) = grouped_view();
    assert_eq!(explain_view(&app).title(), "explain pod/web-1 · 2 findings");
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Fetch { what, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(*what, TextKind::Describe);
    let (app, _) = explaining(vec![grouped(Group::Healthy, Severity::Info, "No problems found", Evidence::None)]);
    assert_eq!(explain_view(&app).title(), "explain pod/web-1 · no findings");
    let (app, _) = explaining(vec![finding(Severity::Warn, "not ready", Evidence::None)]);
    assert_eq!(explain_view(&app).title(), "explain pod/web-1 · 1 finding");
}

#[test]
fn the_headline_is_kept_with_the_report_and_cleared_by_an_error() {
    let mut app = app();
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    let effects = type_str(&mut app, "X");
    let Effect::Explain { view, .. } = effects[0] else { panic!("{effects:?}") };
    let report = Ok(vec![finding(Severity::Info, "fine", Evidence::None)]);
    app.update(AppEvent::Explained { view, headline: "Pod/web-1 is Running (1/1 ready)".into(), report });
    assert_eq!(explain_view(&app).headline, "Pod/web-1 is Running (1/1 ready)");
    app.update(AppEvent::Explained { view, headline: String::new(), report: Err("gone".into()) });
    assert_eq!(explain_view(&app).headline, "");
}

fn metrics_kinds() -> Vec<ResourceKind> {
    let mut pm = Registry::builtin().lookup("pods").unwrap().clone();
    pm.group = "metrics.k8s.io".into();
    pm.kind = "PodMetrics".into();
    pm.verbs = vec!["get".into(), "list".into()];
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.push(pm);
    kinds
}

/// An app on pods whose cluster serves metrics.
fn metrics_app() -> App {
    let mut app = app();
    // Loaded first: usage is not polled before the first LIST is in.
    set_rows(&mut app, Vec::new());
    app.update(AppEvent::Discovered { kinds: metrics_kinds(), fresh: true });
    app
}

fn polls(effects: &[Effect]) -> Vec<(ViewId, UsageKind, Option<&str>, u64)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::PollUsage { view, kind, namespace, generation, .. } => {
                Some((*view, *kind, namespace.as_deref(), *generation))
            }
            _ => None,
        })
        .collect()
}

fn usage(ns: &str, name: &str, cpu_milli: u64, mem_mi: u64) -> Usage {
    Usage { namespace: ns.into(), name: name.into(), cpu_milli, mem_bytes: mem_mi << 20 }
}

#[test]
fn usage_is_polled_every_15_seconds_for_the_table_on_top() {
    let mut app = metrics_app();
    let id = top_table(&app).id;
    let t0 = Instant::now();
    let first = app.update(AppEvent::Tick(t0));
    assert_eq!(polls(&first), vec![(id, UsageKind::Pods, Some("default"), 1)]);
    assert!(polls(&app.update(AppEvent::Tick(t0 + Duration::from_secs(14)))).is_empty(), "not before 15 s");
    let again = app.update(AppEvent::Tick(t0 + USAGE_EVERY));
    assert_eq!(polls(&again), vec![(id, UsageKind::Pods, Some("default"), 2)], "15 s on: a newer poll");
    // A view on top of the table is not a table: nothing polls for it.
    set_rows(&mut app, vec![row_with("web-1", "default", |_| {})]);
    app.update(key(KeyCode::Char('y')));
    assert!(matches!(top(&app), View::Text(_)));
    assert!(polls(&app.update(AppEvent::Tick(t0 + USAGE_EVERY * 3))).is_empty(), "only the top table polls");
    // Back on the table: it polls at once.
    app.update(key(KeyCode::Esc));
    let back = app.update(AppEvent::Tick(t0 + USAGE_EVERY * 3 + Duration::from_secs(1)));
    assert_eq!(polls(&back).len(), 1);
}

#[test]
fn a_kind_change_polls_the_new_kind_at_once_and_esc_polls_the_one_below() {
    let mut app = metrics_app();
    let pods = top_table(&app).id;
    let t0 = Instant::now();
    app.update(AppEvent::Tick(t0));
    let effects = type_str(&mut app, ":no\n");
    assert!(matches!(effects[0], Effect::Unwatch(id) if id == pods), "the poll stops with the old view");
    let nodes = top_table(&app).id;
    assert!(polls(&effects).is_empty(), "not before the new table's first LIST");
    assert!(polls(&app.update(AppEvent::Tick(t0 + Duration::from_secs(1)))).is_empty(), "not on a tick either");
    let id = top_table(&app).id;
    let loaded = app.update(AppEvent::Rows { view: id, rows: Vec::new(), relist: true, at: t0 });
    assert_eq!(polls(&loaded), vec![(nodes, UsageKind::Nodes, None, 2)], "then no wait for the next tick");
    assert!(polls(&app.update(AppEvent::Tick(t0 + Duration::from_secs(1)))).is_empty(), "and not twice");
    // Something that is not pods or nodes does not poll.
    let effects = type_str(&mut app, ":deploy\n");
    assert!(polls(&effects).is_empty());
    assert!(polls(&app.update(AppEvent::Tick(t0 + Duration::from_secs(2)))).is_empty());
}

#[test]
fn a_table_opened_by_enter_polls_at_once() {
    let mut app = metrics_app();
    type_str(&mut app, ":no\n");
    set_rows(&mut app, vec![row_with("n1", "", |_| {})]);
    let effects = app.update(key(KeyCode::Enter));
    let id = top_table(&app).id;
    assert_eq!(top_table(&app).kind.plural, "pods");
    assert!(polls(&effects).is_empty(), "the table's first LIST goes first");
    let loaded = app.update(AppEvent::Rows { view: id, rows: Vec::new(), relist: true, at: Instant::now() });
    assert_eq!(polls(&loaded).iter().map(|p| (p.0, p.1)).collect::<Vec<_>>(), vec![(id, UsageKind::Pods)]);
}

#[test]
fn a_namespace_switch_keeps_the_usage_on_screen_and_polls_at_once() {
    let mut app = metrics_app();
    let id = top_table(&app).id;
    let Some(Effect::PollUsage { generation, .. }) = app.update(AppEvent::Tick(Instant::now())).pop() else {
        panic!("no poll")
    };
    app.update(AppEvent::Usage { view: id, generation, rows: Ok(vec![usage("default", "web-1", 250, 128)]) });
    let effects = type_str(&mut app, "0");
    let new = top_table(&app).id;
    assert_ne!(new, id);
    assert!(top_table(&app).model.has_usage(), "the columns stay put");
    assert!(polls(&effects).is_empty(), "not before the new table's first LIST");
    let loaded = app.update(AppEvent::Rows { view: new, rows: Vec::new(), relist: true, at: Instant::now() });
    assert_eq!(polls(&loaded).len(), 1, "then the new table asks for fresh values");
    assert_eq!(polls(&loaded)[0].0, new);
}

#[test]
fn without_metrics_nothing_polls_but_a_slow_probe() {
    let mut app = app();
    set_rows(&mut app, Vec::new());
    let (id, t0) = (top_table(&app).id, Instant::now());
    let first = app.update(AppEvent::Tick(t0));
    assert_eq!(polls(&first).len(), 1, "one probe");
    assert!(polls(&app.update(AppEvent::Tick(t0 + USAGE_EVERY))).is_empty(), "not at the 15 s pace");
    assert!(polls(&app.update(AppEvent::Tick(t0 + PROBE_EVERY - Duration::from_secs(1)))).is_empty());
    assert_eq!(polls(&app.update(AppEvent::Tick(t0 + PROBE_EVERY))).len(), 1);
    // A table that is not pods or nodes is not probed.
    type_str(&mut app, ":deploy\n");
    assert!(polls(&app.update(AppEvent::Tick(t0 + PROBE_EVERY * 5))).is_empty());
    let _ = id;
}

#[test]
fn a_failed_probe_shows_nothing_and_one_that_answers_shows_the_columns_and_polls_on() {
    let mut app = app();
    set_rows(&mut app, Vec::new());
    let id = top_table(&app).id;
    let t0 = Instant::now();
    let Some(Effect::PollUsage { generation, .. }) = app.update(AppEvent::Tick(t0)).pop() else { panic!("no probe") };
    app.update(AppEvent::Usage { view: id, generation, rows: Err("not served".into()) });
    assert!(!top_table(&app).model.has_usage());
    assert!(app.flash.is_none(), "no flash");
    let Some(Effect::PollUsage { generation, .. }) = app.update(AppEvent::Tick(t0 + PROBE_EVERY)).pop() else {
        panic!("no probe")
    };
    app.update(AppEvent::Usage { view: id, generation, rows: Ok(vec![usage("default", "web-1", 1, 1)]) });
    assert!(top_table(&app).model.has_usage(), "installed since discovery");
    // From now on at the 15 s pace.
    let at = t0 + PROBE_EVERY;
    assert!(polls(&app.update(AppEvent::Tick(at + Duration::from_secs(14)))).is_empty());
    assert_eq!(polls(&app.update(AppEvent::Tick(at + USAGE_EVERY))).len(), 1);
}

#[test]
fn usage_after_an_error_restores_the_columns_and_polling_goes_on_while_hidden() {
    let mut app = metrics_app();
    let id = top_table(&app).id;
    let t0 = Instant::now();
    let Some(Effect::PollUsage { generation: g1, .. }) = app.update(AppEvent::Tick(t0)).pop() else { panic!() };
    app.update(AppEvent::Usage { view: id, generation: g1, rows: Err("503".into()) });
    assert!(!top_table(&app).model.has_usage());
    let again = app.update(AppEvent::Tick(t0 + USAGE_EVERY));
    let [Effect::PollUsage { generation: g2, .. }] = &again[..] else { panic!("{again:?}") };
    app.update(AppEvent::Usage { view: id, generation: *g2, rows: Ok(vec![usage("default", "web-1", 5, 5)]) });
    assert!(top_table(&app).model.has_usage(), "back");
}

#[test]
fn the_first_poll_waits_for_the_first_list_and_is_not_repeated_by_the_tick() {
    let mut app = app();
    app.update(AppEvent::Discovered { kinds: metrics_kinds(), fresh: true });
    let (id, t0) = (top_table(&app).id, Instant::now());
    assert!(polls(&app.update(AppEvent::Tick(t0))).is_empty(), "the first LIST is not in yet");
    let loaded = app.update(AppEvent::Rows { view: id, rows: Vec::new(), relist: true, at: t0 });
    assert_eq!(polls(&loaded).len(), 1);
    assert!(polls(&app.update(AppEvent::Tick(t0 + Duration::from_secs(1)))).is_empty(), "no duplicate first poll");
    // A cluster without a metrics API is not probed before the LIST either.
    let mut app = self::app();
    assert!(polls(&app.update(AppEvent::Tick(t0))).is_empty());
    set_rows(&mut app, Vec::new());
    assert_eq!(polls(&app.update(AppEvent::Tick(t0))).len(), 1, "one probe");
}

#[test]
fn a_poll_carries_the_tables_label_selector() {
    let mut app = metrics_app();
    type_str(&mut app, "/-l app=web\n");
    let id = top_table(&app).id;
    app.update(AppEvent::Rows { view: id, rows: Vec::new(), relist: true, at: Instant::now() });
    let effects = app.update(AppEvent::Tick(Instant::now() + USAGE_EVERY));
    let [Effect::PollUsage { label_selector, .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(label_selector.as_deref(), Some("app=web"));
}

#[test]
fn discovery_without_metrics_keeps_the_columns_of_an_answered_probe() {
    let mut app = app();
    set_rows(&mut app, Vec::new());
    let id = top_table(&app).id;
    let Some(Effect::PollUsage { generation, .. }) = app.update(AppEvent::Tick(Instant::now())).pop() else {
        panic!("no probe")
    };
    app.update(AppEvent::Usage { view: id, generation, rows: Ok(vec![usage("default", "web-1", 1, 1)]) });
    assert!(top_table(&app).model.has_usage());
    app.update(AppEvent::Discovered { kinds: Registry::builtin().kinds().to_vec(), fresh: false });
    assert!(top_table(&app).model.has_usage(), "metrics were seen: discovery not listing them doesn't hide them");
}

#[test]
fn a_cpu_sort_falls_back_to_name_when_the_usage_goes_away() {
    let mut app = metrics_app();
    let id = top_table(&app).id;
    let Some(Effect::PollUsage { generation, .. }) = app.update(AppEvent::Tick(Instant::now())).pop() else { panic!() };
    app.update(AppEvent::Usage { view: id, generation, rows: Ok(Vec::new()) });
    app.update(shift_key('C'));
    assert!(matches!(sorted_by(&app), SortKey::Column(_)));
    app.update(AppEvent::Usage { view: id, generation, rows: Err("503".into()) });
    assert_eq!(sorted_by(&app), SortKey::Name, "no sort by a column that is not drawn");
}

fn sorted_by(app: &App) -> SortKey {
    top_table(app).model.sort().key
}

fn shift_key(c: char) -> AppEvent {
    AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT)))
}

#[test]
fn shift_c_and_m_sort_by_cpu_and_mem_and_again_reverses() {
    let mut app = metrics_app();
    let id = top_table(&app).id;
    let Some(Effect::PollUsage { generation, .. }) = app.update(AppEvent::Tick(Instant::now())).pop() else { panic!() };
    app.update(AppEvent::Usage { view: id, generation, rows: Ok(Vec::new()) });
    let (cpu, mem) = (top_table(&app).model.column("CPU").unwrap(), top_table(&app).model.column("MEM").unwrap());
    app.update(shift_key('C'));
    assert_eq!((sorted_by(&app), top_table(&app).model.sort().desc), (SortKey::Column(cpu), false));
    app.update(shift_key('C'));
    assert!(top_table(&app).model.sort().desc, "again: reverse");
    app.update(shift_key('M'));
    assert_eq!((sorted_by(&app), top_table(&app).model.sort().desc), (SortKey::Column(mem), false));
    // A capital sent without the modifier works the same.
    app.update(key(KeyCode::Char('C')));
    assert_eq!(sorted_by(&app), SortKey::Column(cpu));
}

#[test]
fn sorting_by_a_column_the_table_does_not_show_flashes() {
    // Deployments have none; pods without metrics hide theirs.
    let mut app = metrics_app();
    type_str(&mut app, ":deploy\n");
    app.update(shift_key('C'));
    assert_eq!(app.flash.as_ref().unwrap().text, "no CPU column here");
    app.update(shift_key('M'));
    assert_eq!(app.flash.as_ref().unwrap().text, "no MEM column here");
    assert_eq!(sorted_by(&app), SortKey::Name, "the sort is unchanged");
    let mut app = app_without_metrics();
    app.update(shift_key('M'));
    assert_eq!(app.flash.as_ref().unwrap().text, "no MEM column here");
}

fn app_without_metrics() -> App {
    app()
}

#[test]
fn usage_fills_the_columns_and_an_error_hides_them_without_a_flash() {
    let mut app = metrics_app();
    let id = top_table(&app).id;
    assert!(!top_table(&app).model.has_usage(), "no columns before the first answer");
    let Some(Effect::PollUsage { generation, .. }) = app.update(AppEvent::Tick(Instant::now())).pop() else {
        panic!("no poll")
    };
    app.update(AppEvent::Usage { view: id, generation, rows: Ok(vec![usage("shop", "web-1", 250, 128)]) });
    assert!(top_table(&app).model.has_usage());
    app.update(AppEvent::Usage { view: id, generation, rows: Err("metrics.k8s.io is not served".into()) });
    assert!(!top_table(&app).model.has_usage(), "hidden again");
    assert!(app.flash.is_none(), "and nothing flashed");
}

#[test]
fn losing_the_metrics_api_in_discovery_hides_the_columns() {
    let mut app = metrics_app();
    let id = top_table(&app).id;
    let Some(Effect::PollUsage { generation, .. }) = app.update(AppEvent::Tick(Instant::now())).pop() else {
        panic!("no poll")
    };
    app.update(AppEvent::Usage { view: id, generation, rows: Ok(Vec::new()) });
    assert!(top_table(&app).model.has_usage(), "served but empty is still columns");
    app.update(AppEvent::Discovered { kinds: Registry::builtin().kinds().to_vec(), fresh: true });
    assert!(!top_table(&app).model.has_usage());
}

#[test]
fn a_stale_usage_answer_is_ignored() {
    let mut app = metrics_app();
    let id = top_table(&app).id;
    let t0 = Instant::now();
    app.update(AppEvent::Tick(t0));
    app.update(AppEvent::Tick(t0 + USAGE_EVERY));
    // The first poll answers after the second was sent.
    app.update(AppEvent::Usage { view: id, generation: 1, rows: Ok(Vec::new()) });
    assert!(!top_table(&app).model.has_usage(), "an older poll's answer is dropped");
    app.update(AppEvent::Usage { view: id, generation: 2, rows: Ok(Vec::new()) });
    assert!(top_table(&app).model.has_usage());
    // A view that is gone (esc, or a kind change) has no table to land in.
    app.update(AppEvent::Usage { view: id + 100, generation: 2, rows: Ok(Vec::new()) });
}

#[test]
fn usage_polled_before_a_context_switch_never_lands_in_the_new_context() {
    let mut app = metrics_app();
    let old = top_table(&app).id;
    let Some(Effect::PollUsage { .. }) = app.update(AppEvent::Tick(Instant::now())).pop() else { panic!("no poll") };
    let other = ClusterInfo { context: "kind-other".into(), namespace: "infra".into(), ..FakeCluster::info() };
    let effects = app.update(AppEvent::ContextSwitched {
        info: other,
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    assert!(matches!(effects[0], Effect::Unwatch(id) if id == old), "the old poll is stopped with its view");
    let new = top_table(&app).id;
    assert_ne!(old, new);
    // The poll was already on its way back: the new app's table is untouched,
    // whatever generation the answer carries.
    for generation in 0..3 {
        app.update(AppEvent::Usage { view: old, generation, rows: Ok(vec![usage("shop", "web-1", 1, 1)]) });
        assert!(!top_table(&app).model.has_usage());
    }
}

fn ns_listed(app: &mut App, names: &[&str]) {
    let context = app.info.context.clone();
    app.update(AppEvent::Namespaces { context, result: Ok(names.iter().map(|n| n.to_string()).collect()) });
}

fn suggested(app: &App) -> Vec<&str> {
    app.prompt.as_ref().unwrap().suggestions.iter().map(|s| s.name.as_str()).collect()
}

#[test]
fn opening_the_prompt_lists_the_namespaces_once_while_they_are_fresh() {
    // Not started: nothing asked yet.
    let mut app = App::new(FakeCluster::info(), "default".into(), false);
    let effects = type_raw(&mut app, ":");
    let [Effect::ListNamespaces { context, kind }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((context.as_str(), kind.plural.as_str()), (app.info.context.as_str(), "namespaces"));
    // Asked and not answered: no second list.
    app.update(key(KeyCode::Esc));
    assert!(type_raw(&mut app, ":").is_empty());
    app.update(key(KeyCode::Esc));
    let t0 = Instant::now();
    app.update(AppEvent::Tick(t0));
    ns_listed(&mut app, &["shop", "infra"]);
    // Fresh: nothing, and the names complete.
    app.update(key(KeyCode::Esc));
    assert!(type_raw(&mut app, ":").is_empty());
    type_str(&mut app, "pods in");
    assert_eq!(suggested(&app), ["infra"]);
    app.update(key(KeyCode::Esc));
    app.update(AppEvent::Tick(t0 + NAMESPACES_TTL - Duration::from_secs(1)));
    assert!(type_raw(&mut app, ":").is_empty());
    app.update(key(KeyCode::Esc));
    // Stale: asked again.
    app.update(AppEvent::Tick(t0 + NAMESPACES_TTL));
    let effects = type_raw(&mut app, ":");
    assert!(matches!(&effects[..], [Effect::ListNamespaces { .. }]), "{effects:?}");
}

#[test]
fn an_answer_reaches_a_prompt_already_open() {
    let mut app = app();
    type_str(&mut app, ":pods ap");
    assert!(suggested(&app).is_empty());
    ns_listed(&mut app, &["apps", "kube-system"]);
    assert_eq!(suggested(&app), ["apps"]);
    type_str(&mut app, "\t");
    assert_eq!(app.prompt.as_ref().unwrap().input, "pods apps");
}

#[test]
fn a_context_switch_drops_the_namespaces_and_a_late_answer_from_the_old_one() {
    let mut app = app();
    type_raw(&mut app, ":");
    let old = app.info.context.clone();
    ns_listed(&mut app, &["shop"]);
    app.update(key(KeyCode::Esc));
    let other = ClusterInfo { context: "kind-other".into(), namespace: "infra".into(), ..FakeCluster::info() };
    let effects = app.update(AppEvent::ContextSwitched {
        info: other,
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    // The new connection lists its own.
    let lists: Vec<_> = effects.iter().filter(|e| matches!(e, Effect::ListNamespaces { .. })).collect();
    let [Effect::ListNamespaces { context, .. }] = &lists[..] else { panic!("{effects:?}") };
    assert_eq!(context, "kind-other");
    // The old one's late answer is ignored.
    app.update(AppEvent::Namespaces { context: old, result: Ok(vec!["shop".into()]) });
    type_raw(&mut app, ":pods ");
    assert!(!suggested(&app).contains(&"shop"), "{:?}", suggested(&app));
    ns_listed(&mut app, &["infra"]);
    assert_eq!(suggested(&app), ["all", "infra"]);
}

#[test]
fn a_namespace_list_that_fails_falls_back_to_the_favourites_without_a_flash() {
    let mut app = app();
    app.favorites = vec!["shop".into(), "kube-system".into()];
    type_raw(&mut app, ":pods ");
    let context = app.info.context.clone();
    app.flash = None;
    app.update(AppEvent::Namespaces { context, result: Err("forbidden".into()) });
    assert!(app.flash.is_none());
    // Most recently used first, then the current namespace.
    assert_eq!(suggested(&app), ["all", "kube-system", "shop", "default"]);
    type_str(&mut app, "kube-sy");
    assert_eq!(suggested(&app), ["kube-system"]);
    assert_eq!(app.prompt.as_ref().unwrap().ghost(), "stem");
}

#[test]
fn ctx_completes_the_kubeconfigs_contexts() {
    let mut app = app();
    app.contexts = ["prod-eu", "kind-dev"].map(|c| ClusterInfo { context: c.into(), ..FakeCluster::info() }).into();
    type_str(&mut app, ":ctx pr");
    assert_eq!(suggested(&app), ["prod-eu"]);
    type_str(&mut app, "\t\n");
    assert!(app.prompt.is_none());
}

fn prompt_app(aliases: &[(&str, &str)]) -> App {
    let mut app = app();
    app.registry = Registry::builtin()
        .with_aliases(&aliases.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect::<Vec<_>>());
    app
}

#[test]
fn no_namespace_is_suggested_when_one_is_given_or_cannot_apply() {
    let mut app = prompt_app(&[("webs", "pods shop app=web"), ("pw", "pods")]);
    ns_listed(&mut app, &["apps", "api"]);
    for line in [":webs ap", ":pods -A ap", ":pods * ap", ":nodes ap", ":no ap"] {
        type_str(&mut app, line);
        assert!(suggested(&app).is_empty(), "{line}: {:?}", suggested(&app));
        app.update(key(KeyCode::Esc));
    }
    // An alias without a namespace still takes one.
    type_str(&mut app, ":pw ap");
    assert_eq!(suggested(&app), ["api", "apps"]);
}

#[test]
fn a_failed_refresh_keeps_the_last_good_list() {
    let mut app = app();
    ns_listed(&mut app, &["apps"]);
    let context = app.info.context.clone();
    app.update(AppEvent::Namespaces { context, result: Err("timed out".into()) });
    type_str(&mut app, ":pods ");
    assert_eq!(suggested(&app), ["all", "apps"]);
}

#[test]
fn start_asks_for_the_namespaces_but_a_picker_start_does_not() {
    let effects = App::new(FakeCluster::info(), "default".into(), false).start();
    assert!(effects.iter().any(|e| matches!(e, Effect::ListNamespaces { .. })), "{effects:?}");
    let mut picker = App::picker(vec![FakeCluster::info()], false, None, Config::default());
    let mut effects = picker.start();
    effects.extend(type_raw(&mut picker, ":"));
    assert!(!effects.iter().any(|e| matches!(e, Effect::ListNamespaces { .. })), "{effects:?}");
}

#[test]
fn opening_a_namespace_the_list_lacks_flashes_a_hint() {
    let mut app = app();
    ns_listed(&mut app, &["kube-system", "shop"]);
    type_str(&mut app, ":pods kube\n");
    let f = app.flash.as_ref().unwrap();
    assert_eq!(f.text, "\"kube\" isn't a known namespace — did you mean kube-system?");
    type_str(&mut app, ":pods zzz\n");
    assert_eq!(app.flash.as_ref().unwrap().text, "\"zzz\" isn't a known namespace");
    // Known namespaces, all, and cluster-scoped kinds say nothing.
    app.flash = None;
    type_str(&mut app, ":pods shop\n:pods all\n:nodes zzz\n");
    assert!(app.flash.is_none(), "{:?}", app.flash.as_ref().map(|f| &f.text));
}

#[test]
fn an_unknown_namespace_list_or_a_forbidden_one_flashes_nothing() {
    let mut app = app();
    type_str(&mut app, ":pods kube\n");
    assert!(app.flash.is_none());
    let context = app.info.context.clone();
    app.update(AppEvent::Namespaces { context, result: Err("forbidden".into()) });
    type_str(&mut app, ":pods kube\n");
    assert!(app.flash.is_none());
}

fn otel_pod(default: Option<&str>) -> RowRef {
    let infos = vec![
        container("install-otel", ContainerKind::Init, 0, None),
        container("node-app", ContainerKind::Regular, 0, None),
    ];
    pod_with("web-1", infos, default)
}

/// `l` on a pod with init `install-otel` and regular `node-app`.
fn open_all_logs(app: &mut App) -> ViewId {
    set_rows(app, vec![otel_pod(None)]);
    let effects = type_str(app, "l");
    let Effect::AllLogs { view, .. } = effects[0] else { panic!("{effects:?}") };
    view
}

const OTEL: u8 = 0;
const NODE: u8 = 1;

fn from(app: &mut App, view: ViewId, source: u8, event: LogEvent) {
    app.update(AppEvent::ContainerLog { view, source, event });
}

/// Lines stamped at `hh:mm:ss` on 2026-12-08, saying `what i`.
fn stamped(at: &[&str], what: &str) -> Vec<String> {
    at.iter().enumerate().map(|(i, t)| format!("2026-12-08T{t}.000000000Z {what} {i}")).collect()
}

/// What the view shows, as `source: message`.
fn shown(l: &LogView) -> Vec<String> {
    l.lines
        .iter()
        .filter(|x| l.visible(x))
        .map(|x| {
            let who = x.source.map_or("-".to_owned(), |s| l.containers[s as usize].clone());
            let text = LogView::mark_text(x).map_or_else(|| LogView::message(x).to_owned(), |m| format!("— {m} —"));
            format!("{who}: {text}")
        })
        .collect()
}

#[test]
fn the_backlogs_of_all_containers_merge_by_timestamp() {
    let mut app = app();
    let view = open_all_logs(&mut app);
    // The app's backlog arrives first, the init container's (an hour
    // older) after it.
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&["10:00:01", "10:00:02"], "serving")));
    from(&mut app, view, OTEL, LogEvent::Lines(stamped(&["09:00:00", "09:00:05"], "npm install")));
    assert_eq!(
        shown(top_logs(&app)),
        ["install-otel: npm install 0", "install-otel: npm install 1", "node-app: serving 0", "node-app: serving 1"]
    );
    // Later lines come after.
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&["10:00:03"], "later")));
    assert_eq!(shown(top_logs(&app)).last().unwrap(), "node-app: later 0");
}

#[test]
fn a_container_that_ends_leaves_one_marker_and_the_others_keep_going() {
    let mut app = app();
    let view = open_all_logs(&mut app);
    from(&mut app, view, OTEL, LogEvent::Lines(stamped(&["09:00:00"], "npm install")));
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&["10:00:01"], "serving")));
    let done = || LogEvent::Ended { error: None, how: " (Completed, code 0)".into() };
    from(&mut app, view, OTEL, done());
    from(&mut app, view, OTEL, done());
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&["10:00:02"], "still")));
    let l = top_logs(&app);
    assert_eq!(
        shown(l),
        [
            "install-otel: npm install 0",
            "install-otel: — install-otel exited (Completed, code 0) —",
            "node-app: serving 0",
            "node-app: still 0"
        ]
    );
    assert_eq!(l.ended, None, "node-app still streams");
    assert!(l.follow);
}

#[test]
fn the_view_ends_once_when_every_container_has_ended() {
    let mut app = app();
    let view = open_all_logs(&mut app);
    from(&mut app, view, OTEL, LogEvent::Ended { error: None, how: " (Completed, code 0)".into() });
    assert_eq!(top_logs(&app).ended, None);
    from(&mut app, view, NODE, LogEvent::Ended { error: None, how: " (Error, code 1)".into() });
    let l = top_logs(&app);
    assert_eq!(l.ended, Some(None));
    assert_eq!(
        shown(l),
        ["install-otel: — install-otel exited (Completed, code 0) —", "node-app: — node-app exited (Error, code 1) —"]
    );
}

#[test]
fn a_gone_pod_ends_the_view_once() {
    let mut app = app();
    let view = open_all_logs(&mut app);
    from(&mut app, view, OTEL, LogEvent::Lines(stamped(&["09:00:00"], "npm install")));
    let gone = || LogEvent::Ended { error: Some("pods \"web-1\" not found".into()), how: String::new() };
    from(&mut app, view, NODE, gone());
    from(&mut app, view, OTEL, gone());
    let l = top_logs(&app);
    assert_eq!(l.ended, Some(Some("pods \"web-1\" not found".into())));
    assert_eq!(shown(l), ["install-otel: npm install 0"], "no exit markers");
}

#[test]
fn reconnects_and_notices_belong_to_their_container() {
    let mut app = app();
    let view = open_all_logs(&mut app);
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&["10:00:01"], "serving")));
    from(&mut app, view, NODE, LogEvent::Notice("container exited (Error, code 1); waiting for restart".into()));
    from(&mut app, view, NODE, LogEvent::Resumed);
    assert_eq!(
        shown(top_logs(&app)),
        [
            "node-app: serving 0",
            "node-app: — container exited (Error, code 1); waiting for restart —",
            "node-app: — reconnected —"
        ]
    );
}

#[test]
fn c_cycles_all_then_each_container_then_all() {
    let mut app = app();
    let view = open_all_logs(&mut app);
    from(&mut app, view, OTEL, LogEvent::Lines(stamped(&["09:00:00"], "npm install")));
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&["10:00:01"], "serving")));
    let mut seen = vec![shown(top_logs(&app))];
    for _ in 0..3 {
        type_str(&mut app, "c");
        seen.push(shown(top_logs(&app)));
    }
    assert_eq!(
        seen,
        [
            vec!["install-otel: npm install 0", "node-app: serving 0"],
            vec!["install-otel: npm install 0"],
            vec!["node-app: serving 0"],
            vec!["install-otel: npm install 0", "node-app: serving 0"],
        ]
    );
    assert_eq!(top_logs(&app).lines.len(), 2, "the buffer is kept");
    let mut titles = vec![top_logs(&app).title()];
    for _ in 0..3 {
        type_str(&mut app, "c");
        titles.push(top_logs(&app).title());
    }
    assert_eq!(
        titles,
        [
            "logs shop/web-1 · all containers",
            "logs shop/web-1 · install-otel (1 of 2)",
            "logs shop/web-1 · node-app (2 of 2)",
            "logs shop/web-1 · all containers",
        ]
    );
    // An exit marker is its container's: hidden with the others' lines.
    from(&mut app, view, OTEL, LogEvent::Ended { error: None, how: " (Completed, code 0)".into() });
    type_str(&mut app, "cc");
    assert_eq!(shown(top_logs(&app)), ["node-app: serving 0"]);
    type_str(&mut app, "cc");
    assert_eq!(
        shown(top_logs(&app)),
        ["install-otel: npm install 0", "install-otel: — install-otel exited (Completed, code 0) —"]
    );
}

#[test]
fn c_does_nothing_in_a_single_container_view() {
    let mut app = app();
    let view = open_test_logs(&mut app, false);
    app.update(AppEvent::LogLines { view, lines: vec!["a".into()] });
    assert!(type_str(&mut app, "c").is_empty());
    assert_eq!(top_logs(&app).only, None);
}

#[test]
fn lines_of_a_hidden_container_neither_move_a_paused_view_nor_count_as_new() {
    let mut app = app();
    let view = open_all_logs(&mut app);
    let at: Vec<String> = (0..60).map(|i| format!("10:{:02}:{:02}", i / 60, i % 60)).collect();
    let at: Vec<&str> = at.iter().map(String::as_str).collect();
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&at, "serving")));
    type_str(&mut app, "cc");
    assert_eq!(top_logs(&app).only, Some(NODE));
    type_str(&mut app, "k");
    let first = |l: &LogView| l.lines.iter().filter(|x| l.visible(x)).nth(l.top).map(|x| x.to_string());
    let before = (first(top_logs(&app)), top_logs(&app).top);
    // The init container's backlog lands above, by its timestamps.
    from(&mut app, view, OTEL, LogEvent::Lines(stamped(&["09:00:00", "09:00:01"], "npm install")));
    from(&mut app, view, OTEL, LogEvent::Lines(stamped(&["10:05:00"], "late")));
    let l = top_logs(&app);
    assert_eq!((first(l), l.top), before);
    assert_eq!(l.new_lines(), 0);
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&["10:05:01"], "new")));
    assert_eq!(top_logs(&app).new_lines(), 1);
}

#[test]
fn lines_of_a_shown_container_merged_above_keep_a_paused_view_still() {
    let mut app = app();
    let view = open_all_logs(&mut app);
    let at: Vec<String> = (0..60).map(|i| format!("10:00:{i:02}")).collect();
    let at: Vec<&str> = at.iter().map(String::as_str).collect();
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&at, "serving")));
    type_str(&mut app, "k");
    let first = |l: &LogView| l.lines.iter().filter(|x| l.visible(x)).nth(l.top).map(|x| x.to_string());
    let before = first(top_logs(&app));
    from(&mut app, view, OTEL, LogEvent::Lines(stamped(&["09:00:00", "09:00:01"], "npm install")));
    assert_eq!(first(top_logs(&app)), before);
}

#[test]
fn the_filter_matches_the_container_name() {
    let mut app = app();
    let view = open_all_logs(&mut app);
    from(&mut app, view, OTEL, LogEvent::Lines(stamped(&["09:00:00"], "npm install")));
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&["10:00:01", "10:00:02"], "serving")));
    type_str(&mut app, "/node-app\n");
    assert_eq!(shown(top_logs(&app)), ["node-app: serving 0", "node-app: serving 1"]);
    app.update(key(KeyCode::Esc));
    type_str(&mut app, "/!node-app\n");
    assert_eq!(shown(top_logs(&app)), ["install-otel: npm install 0"], "inverted, the name counts too");
}

#[test]
fn a_time_window_reopens_every_container() {
    let mut app = app();
    let view = open_all_logs(&mut app);
    from(&mut app, view, NODE, LogEvent::Lines(stamped(&["10:00:01"], "serving")));
    from(&mut app, view, OTEL, LogEvent::Ended { error: None, how: String::new() });
    type_str(&mut app, "c");
    let effects = type_str(&mut app, "2");
    let Some(Effect::AllLogs { view: new, containers, opts, .. }) =
        effects.iter().find(|e| matches!(e, Effect::AllLogs { .. }))
    else {
        panic!("{effects:?}")
    };
    assert!(effects.iter().any(|e| matches!(e, Effect::Unwatch(old) if *old == view)));
    assert_eq!(containers, &["install-otel", "node-app"]);
    assert_eq!(opts.since_seconds, Some(300));
    let l = top_logs(&app);
    assert_eq!((l.id, l.only), (*new, Some(OTEL)), "the c choice stays");
    // A fresh start: the earlier end doesn't count against the new streams.
    from(&mut app, *new, NODE, LogEvent::Ended { error: None, how: String::new() });
    assert_eq!(top_logs(&app).ended, None);
}

// ---- credential plugin login (L) --------------------------------------------

/// The plugin failed: `switching` on a `:ctx` connect, else on a refresh.
fn login_needed(context: &str, interactive: bool, switching: bool) -> AppEvent {
    let after = if switching { crate::app::LoginAfter::Switch } else { crate::app::LoginAfter::Refresh };
    login_needed_after(context, interactive, after, None)
}

fn login_needed_after(context: &str, interactive: bool, after: crate::app::LoginAfter, sso: Option<&str>) -> AppEvent {
    AppEvent::ExecLoginNeeded {
        context: context.into(),
        message: "aws: Token has expired and refresh failed".into(),
        interactive,
        after,
        sso: sso.map(str::to_owned),
    }
}

#[test]
fn an_expired_aws_sso_session_offers_aws_sso_login_on_l() {
    use crate::app::LoginAfter;
    let mut app = app();
    let context = app.info.context.clone();
    type_str(&mut app, ":deploy\n");
    let views = app.views.len();
    app.update(login_needed_after(&context, true, LoginAfter::Refresh, Some("aws sso login --profile dev")));
    let flash = app.flash.as_ref().unwrap();
    assert!(flash.is_error(), "{flash:?}");
    assert_eq!(flash.text, "AWS SSO session expired — L runs aws sso login --profile dev");
    let effects = type_str(&mut app, "L");
    let [Effect::ExecLogin { context: c, sso: Some(fix) }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((c.as_str(), fix.as_str()), (context.as_str(), "aws sso login --profile dev"));
    // Failed: its own words.
    app.update(AppEvent::LoggedIn { context: context.clone(), result: Err("aws sso login failed (exit 1)".into()) });
    let flash = app.flash.as_ref().unwrap();
    assert!(flash.is_error() && flash.text == "aws sso login failed (exit 1)", "{flash:?}");
    assert!(app.exec_login.is_some(), "still pending");
    // Logged in: the same client lets requests through again; the views stay.
    let effects = app.update(AppEvent::LoggedIn { context: context.clone(), result: Ok(()) });
    assert!(matches!(&effects[..], [Effect::ClearExecFailure]), "{effects:?}");
    assert_eq!(app.views.len(), views);
}

#[test]
fn an_sso_login_runs_even_when_the_plugin_may_not_have_the_terminal() {
    use crate::app::LoginAfter;
    let mut app = app();
    let context = app.info.context.clone();
    app.update(login_needed_after(&context, false, LoginAfter::Refresh, Some("aws sso login")));
    assert_eq!(app.flash.as_ref().unwrap().text, "AWS SSO session expired — L runs aws sso login");
    let effects = type_str(&mut app, "L");
    assert!(matches!(&effects[..], [Effect::ExecLogin { sso: Some(_), .. }]), "{effects:?}");
}

#[test]
fn an_sso_login_after_a_failed_ctx_connects_as_that_ctx() {
    use crate::app::LoginAfter;
    let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    app.start();
    let effects = app.update(key(KeyCode::Enter));
    let [Effect::SwitchContext(name)] = &effects[..] else { panic!("{effects:?}") };
    let name = name.clone();
    app.update(login_needed_after(&name, true, LoginAfter::Switch, Some("aws sso login")));
    assert_eq!(
        app.flash.as_ref().unwrap().text,
        format!("switching to {name}: AWS SSO session expired — L runs aws sso login")
    );
    let effects = type_str(&mut app, "L");
    assert!(matches!(&effects[..], [Effect::ExecLogin { sso: Some(_), .. }]), "{effects:?}");
    let effects = app.update(AppEvent::LoggedIn { context: name.clone(), result: Ok(()) });
    assert!(matches!(&effects[..], [Effect::SwitchContext(c)] if *c == name), "{effects:?}");
}

#[test]
fn a_login_after_a_failed_kubeconfig_follow_reconnects_keeping_the_views() {
    use crate::app::LoginAfter;
    let mut app = app();
    let context = app.info.context.clone();
    type_str(&mut app, ":deploy\n");
    let views = app.views.len();
    app.update(login_needed_after(&context, true, LoginAfter::Follow, None));
    assert_eq!(
        app.flash.as_ref().unwrap().text,
        format!("reconnecting to {context}: aws: Token has expired and refresh failed (L log in)")
    );
    // The connected cluster's own breaker says nothing of it.
    app.update(AppEvent::ExecLoginCleared);
    assert!(app.exec_login.is_some());
    let effects = type_str(&mut app, "L");
    assert!(matches!(&effects[..], [Effect::ExecLogin { sso: None, .. }]), "{effects:?}");
    let effects = app.update(AppEvent::LoggedIn { context: context.clone(), result: Ok(()) });
    assert!(matches!(&effects[..], [Effect::Reconnect { context: c }] if *c == context), "{effects:?}");
    assert_eq!(app.views.len(), views);
    assert_eq!(top_table(&app).kind.plural, "deployments");
    // And with SSO.
    app.update(login_needed_after(&context, true, LoginAfter::Follow, Some("aws sso login")));
    assert_eq!(
        app.flash.as_ref().unwrap().text,
        format!("reconnecting to {context}: AWS SSO session expired — L runs aws sso login")
    );
    let effects = app.update(AppEvent::LoggedIn { context: context.clone(), result: Ok(()) });
    assert!(matches!(&effects[..], [Effect::Reconnect { .. }]), "{effects:?}");
    assert_eq!(app.views.len(), views);
}

#[test]
fn a_failed_credential_plugin_flashes_its_message_and_offers_l() {
    let mut app = app();
    let context = app.info.context.clone();
    assert!(app.update(login_needed(&context, true, false)).is_empty(), "nothing runs by itself");
    let flash = app.flash.as_ref().unwrap();
    assert!(flash.is_error(), "{flash:?}");
    assert_eq!(flash.text, "aws: Token has expired and refresh failed (L log in)");
    assert_eq!(app.exec_login.as_ref().map(|l| l.context.as_str()), Some(context.as_str()));
}

#[test]
fn l_suspends_and_logs_in_while_a_login_is_pending() {
    let mut app = app();
    let context = app.info.context.clone();
    app.update(login_needed(&context, true, false));
    let effects = type_str(&mut app, "L");
    assert!(matches!(&effects[..], [Effect::ExecLogin { context: c, sso: None }] if *c == context), "{effects:?}");
    assert!(effects[0].takes_terminal(), "the TUI is suspended for it");
}

#[test]
fn l_without_a_pending_login_does_nothing_but_say_so() {
    let mut app = app();
    assert!(type_str(&mut app, "L").is_empty());
    assert_eq!(app.flash.as_ref().unwrap().text, "no login needed");
}

#[test]
fn l_never_runs_a_non_interactive_plugin() {
    let mut app = app();
    let context = app.info.context.clone();
    app.update(login_needed(&context, false, false));
    assert!(!app.flash.as_ref().unwrap().text.contains("L log in"), "L isn't offered");
    assert!(type_str(&mut app, "L").is_empty());
    let flash = app.flash.as_ref().unwrap();
    assert!(flash.text.contains("non-interactive"), "{flash:?}");
}

#[test]
fn a_login_after_a_refresh_failure_keeps_the_views_and_a_failed_one_waits_for_l() {
    let mut app = app();
    let context = app.info.context.clone();
    type_str(&mut app, ":deploy\n");
    let views = app.views.len();
    app.update(login_needed(&context, true, false));
    // Failed: one error, nothing retried until L is pressed again.
    let effects = app.update(AppEvent::LoggedIn { context: context.clone(), result: Err("aws exited with 1".into()) });
    assert!(effects.is_empty(), "{effects:?}");
    assert!(app.flash.as_ref().unwrap().is_error());
    assert!(app.flash.as_ref().unwrap().text.contains("aws exited with 1"));
    assert!(app.exec_login.is_some(), "still pending");
    assert!(app.update(AppEvent::Tick(Instant::now())).iter().all(|e| !matches!(e, Effect::ExecLogin { .. })));
    let effects = type_str(&mut app, "L");
    assert!(matches!(&effects[..], [Effect::ExecLogin { .. }]), "{effects:?}");
    // Logged in: the client lets requests through again; no reconnect, the
    // views stay and their watches recover by themselves.
    let effects = app.update(AppEvent::LoggedIn { context: context.clone(), result: Ok(()) });
    assert!(matches!(&effects[..], [Effect::ClearExecFailure]), "{effects:?}");
    assert!(app.exec_login.is_none());
    assert_eq!(app.views.len(), views);
    assert_eq!(top_table(&app).kind.plural, "deployments");
}

#[test]
fn a_ctx_switch_whose_plugin_fails_offers_a_login_to_that_context() {
    let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
    app.start();
    let effects = app.update(key(KeyCode::Enter));
    let [Effect::SwitchContext(name)] = &effects[..] else { panic!("{effects:?}") };
    let name = name.clone();
    app.update(login_needed(&name, true, true));
    assert!(!app.switch_pending);
    let flash = app.flash.as_ref().unwrap();
    assert!(flash.text.starts_with(&format!("switching to {name}: aws: Token has expired")), "{flash:?}");
    assert_eq!(top_table(&app).title(), "contexts", "the picker stays");
    let effects = type_str(&mut app, "L");
    assert!(matches!(&effects[..], [Effect::ExecLogin { context, .. }] if *context == name), "{effects:?}");
    // No client yet: the login is followed by the connect.
    let effects = app.update(AppEvent::LoggedIn { context: name.clone(), result: Ok(()) });
    assert!(matches!(&effects[..], [Effect::SwitchContext(c)] if *c == name), "{effects:?}");
}

#[test]
fn a_refresh_failure_during_a_ctx_switch_leaves_the_switch_alone() {
    let mut app = app();
    app.contexts = FakeCluster::new().contexts_list();
    let other = app.contexts.iter().find(|c| c.context != app.info.context).unwrap().context.clone();
    let effects = type_str(&mut app, &format!(":ctx {other}\n"));
    assert!(effects.iter().any(|e| matches!(e, Effect::SwitchContext(_))), "{effects:?}");
    assert!(app.switch_pending);
    app.reloaded_mid_switch = true;
    let current = app.info.context.clone();
    app.update(login_needed(&current, true, false));
    assert!(app.switch_pending && app.reloaded_mid_switch, "the switch in flight is untouched");
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(flash.text, "aws: Token has expired and refresh failed (L log in)");
}

#[test]
fn a_cleared_failure_takes_the_l_hint_away_but_not_a_failed_switchs() {
    let mut app = app();
    let context = app.info.context.clone();
    app.update(login_needed(&context, true, false));
    app.update(AppEvent::ExecLoginCleared);
    assert!(app.exec_login.is_none());
    app.update(login_needed("eks", true, true));
    app.update(AppEvent::ExecLoginCleared);
    assert!(app.exec_login.is_some(), "a failed :ctx has no client to recover");
}

#[test]
fn sigint_quits_as_q_does_even_from_a_prompt() {
    let mut app = app();
    type_str(&mut app, ":po");
    assert!(app.prompt.is_some());
    assert!(app.update(AppEvent::Interrupt).is_empty());
    assert!(app.should_quit());
}

// ---- an Argo CD Application's managed resources ------------------------------

fn argo_kind(kind: &str, plural: &str) -> ResourceKind {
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

/// An Application named `name` in `argocd`, managing `resources`.
fn argo_application(name: &str, resources: serde_json::Value) -> kube::core::DynamicObject {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": name, "namespace": "argocd", "uid": name},
        "spec": {}, "status": {"resources": resources, "sync": {"status": "Synced"}, "health": {"status": "Healthy"}}
    }))
    .unwrap()
}

/// The dev cluster's `root-apps` resources: two child Applications.
fn root_apps_resources() -> serde_json::Value {
    serde_json::json!([
        {"group":"argoproj.io","kind":"Application","name":"example.guestbook","namespace":"argocd","status":"Synced","version":"v1alpha1"},
        {"group":"argoproj.io","kind":"Application","name":"example.kustomize-guestbook","namespace":"argocd","status":"Synced","version":"v1alpha1"}
    ])
}

/// The dev cluster's `sync-failed` resources, plus one of a kind the cluster doesn't serve.
fn sync_failed_resources() -> serde_json::Value {
    serde_json::json!([
        {"health":{"status":"Healthy"},"kind":"Service","name":"sync-failed-helm-guestbook","namespace":"sync-failed","status":"Synced","version":"v1"},
        {"group":"apps","health":{"status":"Missing"},"kind":"Deployment","name":"sync-failed-helm-guestbook","namespace":"sync-failed","status":"OutOfSync","version":"v1"},
        {"group":"example.com","health":{"status":"Healthy"},"kind":"Widget","name":"w","namespace":"sync-failed","status":"Synced","version":"v1"}
    ])
}

/// `:applications` in `argocd`, listing `apps`.
fn applications(apps: &[kube::core::DynamicObject]) -> App {
    let mut app = App::new(FakeCluster::info(), "argocd".into(), false);
    app.start();
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.push(argo_kind("Application", "applications"));
    app.update(AppEvent::Discovered { kinds, fresh: true });
    type_str(&mut app, ":applications\n");
    let columns = top_table(&app).model.columns.clone();
    set_rows(&mut app, apps.iter().map(|a| Arc::new(columns.project(a))).collect());
    app
}

/// The rows the view on top makes of `obj`, as its watch would.
fn watched(app: &mut App, obj: &kube::core::DynamicObject, relist: bool) {
    let t = top_table(app);
    let (id, rows) = (t.id, t.model.columns.rows(obj).into_iter().map(Arc::new).collect());
    app.update(AppEvent::Rows { view: id, rows, relist, at: Instant::now() });
}

/// `enter` on the selected Application, its resources arriving from `obj`.
fn resources_of(app: &mut App, obj: &kube::core::DynamicObject) -> Vec<Effect> {
    let effects = app.update(key(KeyCode::Enter));
    watched(app, obj, true);
    effects
}

fn flashed(app: &App) -> String {
    app.flash.as_ref().map(|f| f.text.clone()).unwrap_or_default()
}

#[test]
fn enter_on_an_application_lists_its_resources_and_esc_returns() {
    let sync_failed = argo_application("sync-failed", sync_failed_resources());
    let mut app = applications(std::slice::from_ref(&sync_failed));
    let effects = resources_of(&mut app, &sync_failed);
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "applications");
    assert_eq!(params.namespace.as_deref(), Some("argocd"));
    assert_eq!(params.field_selector.as_deref(), Some("metadata.name=sync-failed"));
    let t = top_table(&app);
    assert!(matches!(&t.mode, TableMode::AppResources { app } if app.name == "sync-failed"));
    let crumbs: Vec<String> = app.views.iter().map(View::title).collect();
    assert_eq!(crumbs, ["applications(argocd)", "sync-failed"]);
    // Problems first.
    let names: Vec<String> = (0..t.model.len()).map(|i| t.model.row(i).unwrap().cells[0].clone()).collect();
    assert_eq!(names, ["Deployment", "Service", "Widget"]);
    let child = t.id;
    let effects = app.update(key(KeyCode::Esc));
    assert!(matches!(effects[..], [Effect::Unwatch(id)] if id == child));
    assert_eq!(top_table(&app).mode, TableMode::Resource);
}

#[test]
fn the_resources_follow_the_watched_application() {
    let v1 = argo_application("sync-failed", sync_failed_resources());
    let mut app = applications(std::slice::from_ref(&v1));
    resources_of(&mut app, &v1);
    assert_eq!(top_table(&app).model.row(0).unwrap().cells[2], "Missing");
    // The next sync created the Deployment.
    let mut v2 = v1.clone();
    v2.data["status"]["resources"][1]["health"] = serde_json::json!({"status": "Healthy"});
    v2.data["status"]["resources"][1]["status"] = serde_json::json!("Synced");
    watched(&mut app, &v2, false);
    let t = top_table(&app);
    let deployment = (0..t.model.len()).map(|i| t.model.row(i).unwrap()).find(|r| r.cells[0] == "Deployment");
    assert_eq!(deployment.unwrap().cells[1..3], ["Synced".to_owned(), "Healthy".to_owned()]);
    assert_eq!(t.model.row(0).unwrap().cells[0], "Deployment", "by kind once nothing is wrong");
}

#[test]
fn keys_on_a_managed_resource_act_on_the_real_object() {
    let degraded = argo_application(
        "degraded",
        serde_json::json!([
            {"group":"apps","health":{"message":"Deployment \"kustomize-guestbook-ui\" exceeded its progress deadline","status":"Degraded"},"kind":"Deployment","name":"kustomize-guestbook-ui","namespace":"degraded","status":"Synced","version":"v1"},
            {"health":{"status":"Healthy"},"kind":"Pod","name":"bare","namespace":"degraded","status":"Synced","version":"v1"}
        ]),
    );
    let mut app = applications(std::slice::from_ref(&degraded));
    resources_of(&mut app, &degraded);
    let resources = top_table(&app).id;
    let deployment = |t: &ObjectRef| {
        assert_eq!(
            (t.kind.plural.as_str(), t.namespace.as_deref(), t.name.as_str()),
            ("deployments", Some("degraded"), "kustomize-guestbook-ui")
        );
    };
    // y and d: the Deployment's YAML and describe.
    let effects = type_str(&mut app, "y");
    let Effect::Fetch { target, what: TextKind::Yaml { .. }, .. } = &effects[0] else { panic!("{effects:?}") };
    deployment(target);
    app.update(key(KeyCode::Esc));
    let effects = type_str(&mut app, "d");
    let Effect::Fetch { target, what: TextKind::Describe, .. } = &effects[0] else { panic!("{effects:?}") };
    deployment(target);
    app.update(key(KeyCode::Esc));
    // X: its explain.
    let effects = type_str(&mut app, "X");
    let Effect::Explain { target, .. } = &effects[0] else { panic!("{effects:?}") };
    deployment(target);
    app.update(key(KeyCode::Esc));
    // l: the existing path for a deployment says what it says there.
    assert!(type_str(&mut app, "l").is_empty());
    assert_eq!(flashed(&app), "logs are for pods and containers");
    // enter: the Deployment is fetched, then opened as in its own table: its pods.
    let effects = app.update(key(KeyCode::Enter));
    let Effect::FetchManaged { view, target, then } = &effects[0] else { panic!("{effects:?}") };
    deployment(target);
    assert_eq!((*view, *then), (resources, ManagedAction::Enter));
    let row = Row {
        name: "kustomize-guestbook-ui".into(),
        namespace: "degraded".into(),
        selector: Some("app=kustomize-guestbook-ui".into()),
        ..Row::default()
    };
    let effects = app.update(AppEvent::ManagedFetched {
        view: resources,
        target: target.clone(),
        then: ManagedAction::Enter,
        row: Ok(Box::new(row)),
    });
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "pods");
    assert_eq!(params.label_selector.as_deref(), Some("app=kustomize-guestbook-ui"));
    assert_eq!(top_table(&app).title(), "pods(degraded) deployment/kustomize-guestbook-ui");
    app.update(key(KeyCode::Esc));
    // l on a pod: fetched, then its containers' logs.
    type_str(&mut app, "j");
    let effects = type_str(&mut app, "l");
    let Effect::FetchManaged { target, then, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((target.kind.plural.as_str(), target.name.as_str()), ("pods", "bare"));
    assert_eq!(*then, ManagedAction::Logs);
    let pod = Row {
        name: "bare".into(),
        namespace: "degraded".into(),
        containers: vec!["app".into()].into(),
        ..Row::default()
    };
    let effects = app.update(AppEvent::ManagedFetched {
        view: resources,
        target: target.clone(),
        then: ManagedAction::Logs,
        row: Ok(Box::new(pod)),
    });
    let Effect::Logs { target, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!((target.pod.as_str(), target.container.as_deref()), ("bare", Some("app")));
}

#[test]
fn a_fetched_object_is_dropped_once_its_view_is_gone_and_a_failure_flashes() {
    let degraded = argo_application(
        "degraded",
        serde_json::json!([{"group":"apps","health":{"status":"Healthy"},"kind":"Deployment","name":"web","namespace":"degraded","status":"Synced","version":"v1"}]),
    );
    let mut app = applications(std::slice::from_ref(&degraded));
    resources_of(&mut app, &degraded);
    let effects = app.update(key(KeyCode::Enter));
    let Effect::FetchManaged { view, target, .. } = &effects[0] else { panic!("{effects:?}") };
    let (view, target) = (*view, target.clone());
    let failed = AppEvent::ManagedFetched {
        view,
        target: target.clone(),
        then: ManagedAction::Enter,
        row: Err("deployments.apps \"web\" not found".into()),
    };
    assert!(app.update(failed).is_empty());
    assert_eq!(flashed(&app), "Deployment/web: deployments.apps \"web\" not found");
    app.update(key(KeyCode::Esc));
    let late = AppEvent::ManagedFetched { view, target, then: ManagedAction::Enter, row: Ok(Box::default()) };
    assert!(app.update(late).is_empty(), "esc'd away from it");
    assert_eq!(app.views.len(), 1);
}

#[test]
fn a_missing_or_unknown_resource_says_so_and_does_nothing_else() {
    let sync_failed = argo_application("sync-failed", sync_failed_resources());
    let mut app = applications(std::slice::from_ref(&sync_failed));
    resources_of(&mut app, &sync_failed);
    // First row: the Missing Deployment.
    for k in ["y", "d", "X", "l", "\n"] {
        app.flash = None;
        assert!(type_str(&mut app, k).is_empty(), "{k}");
        assert_eq!(flashed(&app), "Deployment/sync-failed-helm-guestbook doesn't exist yet", "{k}");
        assert_eq!(app.views.len(), 2, "{k}");
    }
    // Last row: a Widget the cluster doesn't serve.
    type_str(&mut app, "G");
    for k in ["y", "d", "X", "l", "\n"] {
        app.flash = None;
        assert!(type_str(&mut app, k).is_empty(), "{k}");
        assert_eq!(flashed(&app), "unknown kind Widget", "{k}");
        assert_eq!(app.views.len(), 2, "{k}");
    }
}

#[test]
fn an_apps_resources_on_another_cluster_are_listed_and_say_where_they_are() {
    let mut remote = argo_application(
        "remote",
        serde_json::json!([{"group":"apps","health":{"status":"Healthy"},"kind":"Deployment","name":"web","namespace":"shop","status":"Synced","version":"v1"}]),
    );
    remote.data["spec"]["destination"] =
        serde_json::json!({"server": "https://prod.example.com:6443", "namespace": "shop"});
    let mut app = applications(std::slice::from_ref(&remote));
    resources_of(&mut app, &remote);
    assert_eq!(top_table(&app).model.row(0).unwrap().name, "web", "listed: status.resources is right");
    for k in ["y", "d", "X", "l", "\n"] {
        app.flash = None;
        assert!(type_str(&mut app, k).is_empty(), "{k}");
        assert_eq!(flashed(&app), "Deployment/web is in cluster https://prod.example.com:6443, not this one", "{k}");
        assert_eq!(app.views.len(), 2, "{k}");
    }
    // The local cluster, by name or by server: opened here.
    for destination in
        [serde_json::json!({"name": "in-cluster"}), serde_json::json!({"server": "https://kubernetes.default.svc"})]
    {
        let mut local = remote.clone();
        local.data["spec"]["destination"] = destination;
        let mut app = applications(std::slice::from_ref(&local));
        resources_of(&mut app, &local);
        assert!(matches!(type_str(&mut app, "y")[..], [Effect::Fetch { .. }]));
    }
}

#[test]
fn changes_in_an_apps_resources_are_made_from_the_objects_own_table() {
    let degraded = argo_application(
        "degraded",
        serde_json::json!([{"group":"apps","health":{"status":"Healthy"},"kind":"Deployment","name":"web","namespace":"degraded","status":"Synced","version":"v1"}]),
    );
    let mut app = applications(std::slice::from_ref(&degraded));
    resources_of(&mut app, &degraded);
    let keys = || {
        ['s', 'r', 'R', 't', 'e'].map(|c| key(KeyCode::Char(c))).into_iter().chain([ctrl('d'), ctrl('k'), ctrl('l')])
    };
    for (i, k) in keys().enumerate() {
        app.flash = None;
        assert!(app.update(k).is_empty(), "key {i}");
        assert_eq!(flashed(&app), "changes are made from the object's own table", "key {i}");
        assert!(app.overlay.is_none(), "key {i}");
    }
}

#[test]
fn enter_on_a_child_application_opens_its_resources() {
    // Review Focus 2: the app-of-apps.
    let root = argo_application("root-apps", root_apps_resources());
    let mut app = applications(std::slice::from_ref(&root));
    resources_of(&mut app, &root);
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "applications");
    assert_eq!(params.field_selector.as_deref(), Some("metadata.name=example.guestbook"));
    let child = argo_application(
        "example.guestbook",
        serde_json::json!([{"group":"apps","health":{"status":"Healthy"},"kind":"Deployment","name":"guestbook-ui","namespace":"guestbook","status":"Synced","version":"v1"}]),
    );
    watched(&mut app, &child, true);
    let crumbs: Vec<String> = app.views.iter().map(View::title).collect();
    assert_eq!(crumbs, ["applications(argocd)", "root-apps", "example.guestbook"]);
    assert_eq!(top_table(&app).model.row(0).unwrap().name, "guestbook-ui");
}

#[test]
fn a_child_applications_health_comes_from_the_applications_table() {
    // root-apps doesn't record its children's health: the applications table has it.
    let root = argo_application("root-apps", root_apps_resources());
    let mut degraded = argo_application("example.guestbook", serde_json::json!([]));
    degraded.data["status"]["health"] = serde_json::json!({"status": "Degraded", "message": "1 pod crash-looping"});
    let mut app = applications(&[root.clone(), degraded.clone()]);
    type_str(&mut app, "j");
    assert_eq!(top_table(&app).model.selected().unwrap().name, "root-apps");
    resources_of(&mut app, &root);
    let first = |app: &App| top_table(app).model.row(0).unwrap().clone();
    let row = first(&app);
    assert_eq!(
        (row.name.as_str(), row.cells[2].as_str(), row.health),
        ("example.guestbook", "Degraded", Health::Error)
    );
    // Live: the applications table below gets the child healthy again…
    let apps = app.views[0].id();
    let columns = match &app.views[0] {
        View::Table(t) => t.model.columns.clone(),
        _ => panic!(),
    };
    let mut healthy = degraded.clone();
    healthy.data["status"]["health"] = serde_json::json!({"status": "Healthy"});
    let rows = [&root, &healthy].iter().map(|a| Arc::new(columns.project(a))).collect();
    app.update(AppEvent::Rows { view: apps, rows, relist: false, at: Instant::now() });
    let healthy_child =
        (0..2).map(|i| top_table(&app).model.row(i).unwrap().clone()).find(|r| r.name == "example.guestbook");
    assert_eq!(healthy_child.unwrap().cells[2], "Healthy");
    assert_eq!(first(&app).name, "example.guestbook", "by name, nothing wrong");
    // …and then without it: no health known.
    let rows = vec![Arc::new(columns.project(&root))];
    app.update(AppEvent::Rows { view: apps, rows, relist: true, at: Instant::now() });
    assert_eq!(first(&app).cells[2], "-");
}

#[test]
fn enter_on_a_kind_without_a_drill_down_opens_the_fetched_objects_yaml() {
    let a = argo_application(
        "cfg",
        serde_json::json!([
            {"kind":"ConfigMap","name":"a-settings","namespace":"n","status":"Synced","version":"v1"},
            {"kind":"ConfigMap","name":"b-other","namespace":"n","status":"Synced","version":"v1"}
        ]),
    );
    let mut app = applications(std::slice::from_ref(&a));
    resources_of(&mut app, &a);
    let effects = app.update(key(KeyCode::Enter));
    let Effect::FetchManaged { view, target, .. } = &effects[0] else { panic!("{effects:?}") };
    let (view, target) = (*view, target.clone());
    type_str(&mut app, "j");
    let row = Row { name: "a-settings".into(), namespace: "n".into(), ..Row::default() };
    let effects =
        app.update(AppEvent::ManagedFetched { view, target, then: ManagedAction::Enter, row: Ok(Box::new(row)) });
    let Effect::Fetch { target, what: TextKind::Yaml { reveal: false }, .. } = &effects[0] else {
        panic!("{effects:?}")
    };
    assert_eq!(target.name, "a-settings", "the fetched object, not the row under the cursor now");
}

#[test]
fn events_in_an_apps_resources_point_to_the_objects_table() {
    let a = argo_application("degraded", sync_failed_resources());
    let mut app = applications(std::slice::from_ref(&a));
    resources_of(&mut app, &a);
    assert!(type_str(&mut app, "E").is_empty());
    assert_eq!(flashed(&app), "events are in the object's own table");
}

// ---- Argo Rollouts as workloads ---------------------------------------------

/// The dev cluster's `canary-paused`, trimmed to what its row reads.
fn canary_paused_rollout() -> kube::core::DynamicObject {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "canary-paused", "namespace": "rollouts", "uid": "941f3f73-8ade-4d93-ba1d-bec1aa5d612b"},
        "spec": {"replicas": 2, "selector": {"matchLabels": {"app": "canary-paused"}},
            "strategy": {"canary": {"steps": [{"setWeight": 50}, {"pause": {}}]}}},
        "status": {"availableReplicas": 2, "currentStepIndex": 1, "message": "CanaryPauseStep", "phase": "Paused",
            "replicas": 2, "updatedReplicas": 1, "selector": "app=canary-paused"}
    }))
    .unwrap()
}

/// `:rollouts` in `rollouts`, listing `canary-paused`.
fn rollouts_table(readonly: bool) -> App {
    let mut app = App::new(FakeCluster::info(), "rollouts".into(), readonly);
    app.start();
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.push(argo_kind("Rollout", "rollouts"));
    app.update(AppEvent::Discovered { kinds, fresh: true });
    type_str(&mut app, ":rollouts\n");
    let columns = top_table(&app).model.columns.clone();
    set_rows(&mut app, vec![Arc::new(columns.project(&canary_paused_rollout()))]);
    app
}

#[test]
fn enter_on_a_rollout_opens_its_pods() {
    let mut app = rollouts_table(false);
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "pods");
    assert_eq!(params.label_selector.as_deref(), Some("app=canary-paused"));
    assert_eq!(params.namespace.as_deref(), Some("rollouts"));
    assert_eq!(top_table(&app).title(), "pods(rollouts) rollout/canary-paused");
}

#[test]
fn scale_and_rollback_on_a_rollout_say_they_arent_available() {
    let mut app = rollouts_table(false);
    for (event, text) in [
        (key(KeyCode::Char('s')), "scale isn't available for Rollouts"),
        (ctrl('l'), "rollback isn't available for Rollouts"),
    ] {
        app.flash = None;
        assert!(app.update(event).is_empty());
        let flash = app.flash.as_ref().expect("a flash");
        assert_eq!((flash.text.as_str(), flash.level), (text, FlashLevel::Warn));
        assert!(app.overlay.is_none(), "nothing to confirm");
    }
}

#[test]
fn explain_on_a_rollout_works() {
    let mut app = rollouts_table(false);
    let effects = type_str(&mut app, "X");
    assert!(
        effects.iter().any(|e| matches!(e, Effect::Explain { target, .. } if target.kind.plural == "rollouts")),
        "{effects:?}"
    );
}

// ---- a Rollout's canary step among an app's resources ------------------------

/// `:applications` listing `apps`, on a cluster that serves Rollouts.
fn applications_with_rollouts(apps: &[kube::core::DynamicObject]) -> App {
    let mut app = App::new(FakeCluster::info(), "argocd".into(), false);
    app.start();
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.push(argo_kind("Application", "applications"));
    kinds.push(argo_kind("Rollout", "rollouts"));
    app.update(AppEvent::Discovered { kinds, fresh: true });
    type_str(&mut app, ":applications\n");
    let columns = top_table(&app).model.columns.clone();
    set_rows(&mut app, apps.iter().map(|a| Arc::new(columns.project(a))).collect());
    app
}

/// A managed Rollout, paused on a canary step as Argo CD reports it.
fn managed_rollout(ns: &str, name: &str) -> serde_json::Value {
    serde_json::json!({"group":"argoproj.io","kind":"Rollout","name":name,"namespace":ns,"status":"Synced",
        "version":"v1alpha1","health":{"status":"Suspended","message":"CanaryPauseStep"}})
}

/// The app `shop`: a Service, and these Rollouts.
fn shop_app(rollouts: &[(&str, &str)]) -> kube::core::DynamicObject {
    let mut resources = vec![serde_json::json!(
        {"kind":"Service","name":"web","namespace":"shop","status":"Synced","version":"v1","health":{"status":"Healthy"}}
    )];
    resources.extend(rollouts.iter().map(|(ns, n)| managed_rollout(ns, n)));
    argo_application("shop", serde_json::Value::Array(resources))
}

/// Like [`watched`], with what it asks for.
fn watched_effects(app: &mut App, obj: &kube::core::DynamicObject, relist: bool) -> Vec<Effect> {
    let t = top_table(app);
    let (id, rows) = (t.id, t.model.columns.rows(obj).into_iter().map(Arc::new).collect());
    app.update(AppEvent::Rows { view: id, rows, relist, at: Instant::now() })
}

/// The namespaces an effect sets the Rollouts watch of `view` to.
fn rollouts_watched(effects: &[Effect], view: ViewId) -> Option<Vec<String>> {
    effects.iter().find_map(|e| match e {
        Effect::WatchRollouts { view: v, kind, namespaces } if *v == view => {
            match kind {
                Some(kind) => assert_eq!((kind.group.as_str(), kind.plural.as_str()), ("argoproj.io", "rollouts")),
                None => assert!(namespaces.is_empty(), "a kind to start them with"),
            }
            Some(namespaces.iter().cloned().collect())
        }
        _ => None,
    })
}

/// A Rollout's summary, at canary step `index` of 3.
fn at_step(index: u32) -> argo::RolloutSummary {
    let obj: kube::core::DynamicObject = serde_json::from_value(serde_json::json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "microservice-a", "namespace": "shop"},
        "spec": {"strategy": {"canary": {"steps": [{"setWeight": 50}, {"pause": {}}, {"setWeight": 100}]}}},
        "status": {"currentStepIndex": index, "phase": "Paused", "message": "CanaryPauseStep"}
    }))
    .unwrap();
    argo::rollout_summary(&obj)
}

/// What the watch of `namespace` read.
fn read_in(view: ViewId, namespace: &str, of: &[(&str, u32)]) -> AppEvent {
    let rollouts = of.iter().map(|(n, i)| ((namespace.to_string(), n.to_string()), at_step(*i))).collect();
    AppEvent::Rollouts { view, namespace: namespace.into(), rollouts }
}

/// What the watch of `shop` read.
fn rollouts_read(view: ViewId, of: &[(&str, &str, u32)]) -> AppEvent {
    assert!(of.iter().all(|(ns, ..)| *ns == "shop"));
    read_in(view, "shop", &of.iter().map(|(_, n, i)| (*n, *i)).collect::<Vec<_>>())
}

/// The MESSAGE of `name`'s row in the table on top.
fn message_of(app: &App, name: &str) -> String {
    let t = top_table(app);
    let row = (0..t.model.len()).map(|i| t.model.row(i).unwrap()).find(|r| r.name == name).expect(name);
    row.cells.last().cloned().unwrap_or_default()
}

#[test]
fn an_apps_rollouts_are_watched_in_their_namespaces() {
    let shop = shop_app(&[("shop", "microservice-a")]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&shop));
    app.update(key(KeyCode::Enter));
    let view = top_table(&app).id;
    let effects = watched_effects(&mut app, &shop, true);
    assert_eq!(rollouts_watched(&effects, view), Some(vec!["shop".to_owned()]));
    assert_eq!(rollouts_watched(&watched_effects(&mut app, &shop, false), view), None, "already watched");

    // No Rollouts among the resources: nothing to watch.
    let plain = shop_app(&[]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&plain));
    let effects = resources_of(&mut app, &plain);
    let effects = [effects, watched_effects(&mut app, &plain, false)].concat();
    assert!(!effects.iter().any(|e| matches!(e, Effect::WatchRollouts { .. })), "{effects:?}");

    // A cluster that doesn't serve Rollouts.
    let mut app = applications(std::slice::from_ref(&shop));
    app.update(key(KeyCode::Enter));
    let effects = watched_effects(&mut app, &shop, true);
    assert!(!effects.iter().any(|e| matches!(e, Effect::WatchRollouts { .. })), "{effects:?}");

    // An app on another cluster: its Rollouts aren't here.
    let mut remote = shop.clone();
    remote.data["spec"]["destination"] = serde_json::json!({"server": "https://prod.example.com:6443"});
    let mut app = applications_with_rollouts(std::slice::from_ref(&remote));
    app.update(key(KeyCode::Enter));
    let effects = watched_effects(&mut app, &remote, true);
    assert!(!effects.iter().any(|e| matches!(e, Effect::WatchRollouts { .. })), "{effects:?}");
}

#[test]
fn a_rollouts_step_is_laid_over_its_row_live() {
    let shop = shop_app(&[("shop", "microservice-a")]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&shop));
    resources_of(&mut app, &shop);
    let view = top_table(&app).id;
    assert_eq!(message_of(&app, "microservice-a"), "CanaryPauseStep", "until read: Argo's message");
    app.update(rollouts_read(view, &[("shop", "microservice-a", 1), ("shop", "not-this-apps", 2)]));
    assert_eq!(message_of(&app, "microservice-a"), "canary step 1/3 · 50% · CanaryPauseStep");
    assert_eq!(message_of(&app, "web"), "", "not a Rollout");
    app.update(rollouts_read(view, &[("shop", "microservice-a", 2)]));
    assert_eq!(message_of(&app, "microservice-a"), "canary step 2/3 · 50% · CanaryPauseStep");
    // The app's status changing again keeps what was read.
    watched(&mut app, &shop, false);
    assert_eq!(message_of(&app, "microservice-a"), "canary step 2/3 · 50% · CanaryPauseStep");
    watched(&mut app, &shop, true);
    assert_eq!(message_of(&app, "microservice-a"), "canary step 2/3 · 50% · CanaryPauseStep");
    // Another view's Rollouts are not this one's.
    app.update(rollouts_read(view + 100, &[("shop", "microservice-a", 3)]));
    assert_eq!(message_of(&app, "microservice-a"), "canary step 2/3 · 50% · CanaryPauseStep");
}

#[test]
fn the_watched_namespaces_follow_the_apps_rollouts() {
    let shop = shop_app(&[("shop", "microservice-a")]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&shop));
    resources_of(&mut app, &shop);
    let view = top_table(&app).id;
    let grown = shop_app(&[("shop", "microservice-a"), ("pay", "checkout")]);
    let effects = watched_effects(&mut app, &grown, false);
    assert_eq!(rollouts_watched(&effects, view), Some(vec!["pay".to_owned(), "shop".to_owned()]));
    // `shop` loses its Rollout: read where they still are.
    app.update(rollouts_read(view, &[("shop", "microservice-a", 1)]));
    let moved = shop_app(&[("pay", "checkout")]);
    let effects = watched_effects(&mut app, &moved, false);
    assert_eq!(rollouts_watched(&effects, view), Some(vec!["pay".to_owned()]));
    // None left: the watch stops.
    let effects = watched_effects(&mut app, &shop_app(&[]), true);
    assert_eq!(rollouts_watched(&effects, view), Some(Vec::new()));
    assert!(top_table(&app).rollouts.is_empty(), "nothing kept of what was read");
}

#[test]
fn a_namespace_still_watched_keeps_its_progress_when_another_comes_or_goes() {
    let shop = shop_app(&[("shop", "microservice-a")]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&shop));
    resources_of(&mut app, &shop);
    let view = top_table(&app).id;
    app.update(rollouts_read(view, &[("shop", "microservice-a", 1)]));
    let grown = shop_app(&[("shop", "microservice-a"), ("pay", "checkout")]);
    watched(&mut app, &grown, false);
    assert_eq!(message_of(&app, "microservice-a"), "canary step 1/3 · 50% · CanaryPauseStep");
    app.update(read_in(view, "pay", &[("checkout", 2)]));
    assert_eq!(message_of(&app, "checkout"), "canary step 2/3 · 50% · CanaryPauseStep");
    assert_eq!(message_of(&app, "microservice-a"), "canary step 1/3 · 50% · CanaryPauseStep", "pay's read is pay's");
    watched(&mut app, &shop, false);
    assert_eq!(message_of(&app, "microservice-a"), "canary step 1/3 · 50% · CanaryPauseStep");
    // A watch that can't read any more (refused, or failing too long) clears its namespace.
    app.update(read_in(view, "shop", &[]));
    assert_eq!(message_of(&app, "microservice-a"), "CanaryPauseStep", "never a stale step");
}

#[test]
fn a_rollout_joining_the_app_in_a_watched_namespace_shows_its_step_at_once() {
    let shop = shop_app(&[("shop", "microservice-a")]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&shop));
    resources_of(&mut app, &shop);
    let view = top_table(&app).id;
    // Read before the app manages it.
    app.update(rollouts_read(view, &[("shop", "microservice-a", 1), ("shop", "microservice-b", 2)]));
    let grown = shop_app(&[("shop", "microservice-a"), ("shop", "microservice-b")]);
    let effects = watched_effects(&mut app, &grown, false);
    assert_eq!(rollouts_watched(&effects, view), None, "shop is watched already");
    assert_eq!(message_of(&app, "microservice-b"), "canary step 2/3 · 50% · CanaryPauseStep");
}

#[test]
fn rollouts_no_longer_served_stop_the_watch() {
    let shop = shop_app(&[("shop", "microservice-a")]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&shop));
    resources_of(&mut app, &shop);
    let view = top_table(&app).id;
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.push(argo_kind("Application", "applications"));
    app.update(AppEvent::Discovered { kinds, fresh: true });
    assert_eq!(top_table(&app).id, view, "the view stays");
    let effects = watched_effects(&mut app, &shop, false);
    assert_eq!(rollouts_watched(&effects, view), Some(Vec::new()));
}

#[test]
fn esc_on_an_apps_resources_stops_its_rollouts_watch() {
    let shop = shop_app(&[("shop", "microservice-a")]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&shop));
    resources_of(&mut app, &shop);
    let view = top_table(&app).id;
    let effects = app.update(key(KeyCode::Esc));
    assert!(matches!(effects[..], [Effect::Unwatch(id)] if id == view), "{effects:?}");
    // A late snapshot for the closed view changes nothing.
    assert!(app.update(rollouts_read(view, &[("shop", "microservice-a", 1)])).is_empty());
    assert_eq!(top_table(&app).mode, TableMode::Resource);
}

#[test]
fn an_app_of_apps_shows_its_childrens_health_and_its_rollouts_step() {
    // Review Focus 4: both overlays on one view.
    let mut resources = root_apps_resources();
    resources.as_array_mut().unwrap().push(managed_rollout("shop", "microservice-a"));
    let root = argo_application("root-apps", resources);
    let mut degraded = argo_application("example.guestbook", serde_json::json!([]));
    degraded.data["status"]["health"] = serde_json::json!({"status": "Degraded", "message": "1 pod crash-looping"});
    let mut app = applications_with_rollouts(&[root.clone(), degraded.clone()]);
    type_str(&mut app, "j");
    assert_eq!(top_table(&app).model.selected().unwrap().name, "root-apps");
    resources_of(&mut app, &root);
    let view = top_table(&app).id;
    app.update(rollouts_read(view, &[("shop", "microservice-a", 1)]));
    let health_of = |app: &App, name: &str| {
        let t = top_table(app);
        let row = (0..t.model.len()).map(|i| t.model.row(i).unwrap()).find(|r| r.name == name).unwrap();
        row.cells[2].clone()
    };
    assert_eq!(health_of(&app, "example.guestbook"), "Degraded");
    assert_eq!(message_of(&app, "microservice-a"), "canary step 1/3 · 50% · CanaryPauseStep");
    // The applications table below changes: the Rollout keeps its step.
    let (apps, columns) = match &app.views[0] {
        View::Table(t) => (t.id, t.model.columns.clone()),
        _ => panic!(),
    };
    let mut healthy = degraded.clone();
    healthy.data["status"]["health"] = serde_json::json!({"status": "Healthy"});
    let rows = [&root, &healthy].iter().map(|a| Arc::new(columns.project(a))).collect();
    app.update(AppEvent::Rows { view: apps, rows, relist: false, at: Instant::now() });
    assert_eq!(health_of(&app, "example.guestbook"), "Healthy");
    assert_eq!(message_of(&app, "microservice-a"), "canary step 1/3 · 50% · CanaryPauseStep");
}

#[test]
fn the_cursor_stays_on_its_row_when_a_rollouts_step_arrives() {
    let shop = shop_app(&[("shop", "microservice-a"), ("shop", "microservice-b")]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&shop));
    resources_of(&mut app, &shop);
    let view = top_table(&app).id;
    type_str(&mut app, "j");
    let before = top_table(&app).model.selected().unwrap().name.clone();
    app.update(rollouts_read(view, &[("shop", "microservice-a", 1), ("shop", "microservice-b", 2)]));
    assert_eq!(top_table(&app).model.selected().unwrap().name, before);
}

// ---- refresh, sync and terminate on an Application ---------------------------

use crate::model::argo::AppAction;

/// The dev cluster's `out-of-sync`, its latest operation `phase`.
fn out_of_sync_app(phase: &str) -> kube::core::DynamicObject {
    let mut obj: kube::core::DynamicObject = serde_json::from_value(serde_json::json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": "out-of-sync", "namespace": "argocd", "uid": "out-of-sync"},
        "spec": {"source": {"repoURL": "https://example.com/r.git", "path": "guestbook", "targetRevision": "HEAD"}},
        "status": {"sync": {"status": "OutOfSync"}, "health": {"status": "Healthy"},
            "operationState": {"phase": phase, "startedAt": "2026-12-10T18:15:13Z"}}
    }))
    .unwrap();
    // Argo CD keeps `operation` set while it runs.
    if phase == "Running" {
        obj.data["operation"] = serde_json::json!({"sync": {}});
    }
    obj
}

/// `:applications` listing `out-of-sync`, read-only or not.
fn argo_apps(phase: &str, readonly: bool) -> App {
    let mut app = applications(&[out_of_sync_app(phase)]);
    app.readonly = readonly;
    app
}

/// `k` on the selected app: the plan it asks for, answered with `obj`.
fn planned(app: &mut App, k: AppEvent, obj: &kube::core::DynamicObject) -> AppAction {
    let effects = app.update(k);
    let [Effect::PlanAppAction { target, action }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((target.kind.plural.as_str(), target.namespace.as_deref()), ("applications", Some("argocd")));
    assert_eq!(target.name, "out-of-sync");
    let (target, action) = ((**target).clone(), *action);
    app.update(AppEvent::AppActionPlanned {
        context: app.info.context.clone(),
        target,
        action,
        app: Ok(Box::new(obj.clone())),
    });
    action
}

fn confirm_line(app: &App) -> String {
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("expected a confirmation, got {:?}", app.overlay) };
    c.lines[0].clone()
}

#[test]
fn r_big_r_s_and_t_on_an_application_ask_first_then_patch() {
    let shift = |c: char| AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT)));
    let idle = out_of_sync_app("Succeeded");
    let cases = [
        (key(KeyCode::Char('r')), AppAction::Refresh, "Refresh out-of-sync?", &idle),
        (shift('R'), AppAction::HardRefresh, "Hard refresh out-of-sync?", &idle),
        (key(KeyCode::Char('s')), AppAction::Sync, "Sync out-of-sync to HEAD? prune: off", &idle),
    ];
    for (k, want, line, obj) in cases {
        let mut app = argo_apps("Succeeded", false);
        assert_eq!(planned(&mut app, k, obj), want);
        assert_eq!(confirm_line(&app), line);
        let effects = confirm_yes(&mut app);
        let [Effect::AppAction { target, action, patch, .. }] = &effects[..] else { panic!("{effects:?}") };
        assert_eq!((target.name.as_str(), *action), ("out-of-sync", want));
        assert_eq!(*patch, crate::model::argo::app_patch(want, obj));
    }
    // Terminate wants a running operation; the watched row is idle, the fetched one decides.
    let mut app = argo_apps("Running", false);
    let running = out_of_sync_app("Running");
    assert_eq!(planned(&mut app, key(KeyCode::Char('t')), &running), AppAction::Terminate);
    assert_eq!(confirm_line(&app), "Stop the running sync of out-of-sync?");
    let effects = confirm_yes(&mut app);
    let [Effect::AppAction { patch, .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(*patch, serde_json::json!({"status": {"operationState": {"phase": "Terminating"}}}));
}

#[test]
fn sync_while_an_operation_runs_is_refused_before_any_patch() {
    // Review Focus 3: the watched row says Running, so nothing is even fetched.
    let mut app = argo_apps("Running", false);
    assert!(type_str(&mut app, "s").is_empty());
    assert!(app.overlay.is_none());
    let flash = app.flash.as_ref().expect("a flash");
    assert_eq!(
        (flash.text.as_str(), flash.level),
        ("an operation is already running on out-of-sync", FlashLevel::Warn)
    );
    // The row is stale, the fetched object isn't: refused there too.
    let mut app = argo_apps("Succeeded", false);
    app.flash = None;
    planned(&mut app, key(KeyCode::Char('s')), &out_of_sync_app("Running"));
    assert!(app.overlay.is_none(), "{:?}", app.overlay);
    assert_eq!(flashed(&app), "an operation is already running on out-of-sync");
}

#[test]
fn terminate_with_nothing_running_says_so() {
    let mut app = argo_apps("Succeeded", false);
    planned(&mut app, key(KeyCode::Char('t')), &out_of_sync_app("Succeeded"));
    assert!(app.overlay.is_none());
    assert_eq!(flashed(&app), "no operation is running on out-of-sync");
}

#[test]
fn a_failed_fetch_is_flashed_and_a_plan_from_another_context_dropped() {
    let mut app = argo_apps("Succeeded", false);
    let effects = type_str(&mut app, "r");
    let [Effect::PlanAppAction { target, action }] = &effects[..] else { panic!("{effects:?}") };
    let (target, action) = ((**target).clone(), *action);
    let obj = Ok(Box::new(out_of_sync_app("Succeeded")));
    app.update(AppEvent::AppActionPlanned { context: "old".into(), target: target.clone(), action, app: obj });
    assert!(app.overlay.is_none(), "a plan from before a switch");
    app.update(AppEvent::AppActionPlanned {
        context: app.info.context.clone(),
        target,
        action,
        app: Err("gone".into()),
    });
    assert!(app.overlay.is_none());
    assert_eq!(flashed(&app), "gone");
}

#[test]
fn read_only_refuses_every_app_action() {
    let shift = |c: char| AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT)));
    for k in [key(KeyCode::Char('r')), shift('R'), key(KeyCode::Char('s')), key(KeyCode::Char('t'))] {
        let mut app = argo_apps("Running", true);
        assert!(app.update(k).is_empty());
        assert!(app.overlay.is_none());
        assert_eq!(flashed(&app), "read-only mode: changes are disabled");
    }
}

#[test]
fn guardrails_match_refresh_sync_and_terminate() {
    let shift = |c: char| AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT)));
    let cases = [
        (key(KeyCode::Char('r')), GuardAction::Refresh),
        (shift('R'), GuardAction::Refresh),
        (key(KeyCode::Char('s')), GuardAction::Sync),
        (key(KeyCode::Char('t')), GuardAction::Terminate),
    ];
    for (k, action) in cases {
        let mut app = argo_apps("Succeeded", false);
        app.info.context = "prod".into();
        app.settings.guardrails = guarded("prod", GuardRule::Deny, |g| g.actions = vec![action]).settings.guardrails;
        assert!(app.update(k).is_empty(), "{action:?}");
        assert!(app.overlay.is_none());
        assert_eq!(flashed(&app), "blocked by guardrail: never delete in prod", "{action:?}");
    }
    // Another action's rule doesn't stop a sync; a type-name rule asks for the name.
    let mut app = argo_apps("Succeeded", false);
    app.info.context = "prod".into();
    app.settings.guardrails =
        guarded("prod", GuardRule::TypeName, |g| g.actions = vec![GuardAction::Sync]).settings.guardrails;
    planned(&mut app, key(KeyCode::Char('s')), &out_of_sync_app("Succeeded"));
    assert_eq!(typed(&app).0.as_deref(), Some("out-of-sync"));
}

#[test]
fn the_same_keys_work_from_an_applications_explain() {
    let mut app = argo_apps("Succeeded", false);
    type_str(&mut app, "X");
    assert!(matches!(app.top(), Some(View::Explain(_))));
    assert_eq!(planned(&mut app, key(KeyCode::Char('s')), &out_of_sync_app("Succeeded")), AppAction::Sync);
    assert_eq!(confirm_line(&app), "Sync out-of-sync to HEAD? prune: off");
    app.overlay = None;
    assert_eq!(planned(&mut app, key(KeyCode::Char('r')), &out_of_sync_app("Succeeded")), AppAction::Refresh);
    app.overlay = None;
    let mut ro = argo_apps("Succeeded", true);
    type_str(&mut ro, "X");
    let shift = AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT)));
    for k in [key(KeyCode::Char('s')), key(KeyCode::Char('t')), shift] {
        ro.flash = None;
        assert!(ro.update(k).is_empty());
        assert_eq!(flashed(&ro), "read-only mode: changes are disabled");
    }
    // Read-only, `r` is still the report's.
    let effects = type_str(&mut ro, "r");
    assert!(matches!(&effects[..], [Effect::Explain { .. }]), "{effects:?}");
}

#[test]
fn a_refresh_confirmed_from_explain_looks_again_once_argo_has_it() {
    let mut app = argo_apps("Succeeded", false);
    type_str(&mut app, "X");
    let Some(View::Explain(e)) = app.top() else { panic!() };
    let id = e.id;
    planned(&mut app, key(KeyCode::Char('r')), &out_of_sync_app("Succeeded"));
    let effects = confirm_yes(&mut app);
    let [Effect::AppAction { explain, .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(*explain, Some(id));
    let effects = app.update(AppEvent::AppRefreshed { view: id });
    assert!(matches!(&effects[..], [Effect::Explain { view, .. }] if *view == id), "{effects:?}");
    // From the table, or a sync: nothing to look at again.
    let mut app = argo_apps("Succeeded", false);
    planned(&mut app, key(KeyCode::Char('r')), &out_of_sync_app("Succeeded"));
    let effects = confirm_yes(&mut app);
    assert!(matches!(&effects[..], [Effect::AppAction { explain: None, .. }]), "{effects:?}");
    // The view gone: nothing.
    assert!(app.update(AppEvent::AppRefreshed { view: id }).is_empty());
}

#[test]
fn a_refusal_from_the_server_is_a_warning_like_the_rows() {
    let mut app = argo_apps("Succeeded", false);
    let context = app.info.context.clone();
    for (text, level) in [
        ("an operation is already running on out-of-sync", FlashLevel::Warn),
        ("no operation is running on out-of-sync", FlashLevel::Warn),
        ("connection refused", FlashLevel::Error),
    ] {
        app.update(AppEvent::Finished { id: 1, context: context.clone(), result: Err(text.into()) });
        let flash = app.flash.as_ref().unwrap();
        assert_eq!((flash.text.as_str(), flash.level), (text, level));
    }
}

#[test]
fn r_in_another_kinds_explain_still_refreshes_the_report() {
    let mut app = app_on(":deploy shop\n", "shop", "web");
    type_str(&mut app, "X");
    let effects = type_str(&mut app, "r");
    assert!(matches!(&effects[..], [Effect::Explain { .. }]), "{effects:?}");
    assert!(type_str(&mut app, "s").is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn a_hard_refresh_key_elsewhere_does_nothing() {
    let mut app = rollouts_table(false);
    let shift = AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('R'), KeyModifiers::SHIFT)));
    assert!(app.update(shift).is_empty());
    assert!(app.overlay.is_none());
}

// ---- promote, full promote, abort and retry on an Argo Rollout ---------------

use crate::model::argo::RolloutAction;

/// `canary-demo` as the dev cluster's canary example has it, paused at step
/// 1/8 (20%) of an update.
fn canary_demo() -> kube::core::DynamicObject {
    serde_json::from_value(serde_json::json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "canary-demo", "namespace": "shop", "uid": "canary-demo", "resourceVersion": "4711"},
        "spec": {"replicas": 5, "selector": {"matchLabels": {"app": "canary-demo"}},
            "strategy": {"canary": {"steps": [
                {"setWeight": 20}, {"pause": {}}, {"setWeight": 40}, {"pause": {"duration": 10}},
                {"setWeight": 60}, {"pause": {"duration": 10}}, {"setWeight": 80}, {"pause": {"duration": 10}}]}}},
        "status": {"availableReplicas": 5, "currentPodHash": "6c5d4b8f9", "stableRS": "7bf84f9696",
            "currentStepIndex": 1, "message": "CanaryPauseStep", "phase": "Paused", "replicas": 5,
            "updatedReplicas": 1, "controllerPause": true, "selector": "app=canary-demo",
            "pauseConditions": [{"reason": "CanaryPauseStep", "startTime": "2026-12-11T09:00:00Z"}]}
    }))
    .unwrap()
}

/// `canary-demo` once its update was aborted.
fn canary_demo_aborted() -> kube::core::DynamicObject {
    let mut r = canary_demo();
    let s = &mut r.data["status"];
    s["abort"] = serde_json::json!(true);
    s["currentStepIndex"] = serde_json::json!(0);
    s["phase"] = serde_json::json!("Degraded");
    s.as_object_mut().unwrap().remove("pauseConditions");
    r
}

/// `canary-demo` done: the new version stable, nothing paused.
fn canary_demo_healthy() -> kube::core::DynamicObject {
    let mut r = canary_demo();
    let s = &mut r.data["status"];
    s["stableRS"] = serde_json::json!("6c5d4b8f9");
    s["currentStepIndex"] = serde_json::json!(8);
    s["phase"] = serde_json::json!("Healthy");
    s.as_object_mut().unwrap().remove("pauseConditions");
    r
}

/// `:rollouts` in `shop`, listing `canary-demo`.
fn canary_table(readonly: bool) -> App {
    let mut app = App::new(FakeCluster::info(), "shop".into(), readonly);
    app.start();
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.push(argo_kind("Rollout", "rollouts"));
    app.update(AppEvent::Discovered { kinds, fresh: true });
    type_str(&mut app, ":rollouts\n");
    let columns = top_table(&app).model.columns.clone();
    set_rows(&mut app, vec![Arc::new(columns.project(&canary_demo()))]);
    app
}

/// The app `shop`'s resources, `canary-demo` among them and selected.
fn canary_in_shop(readonly: bool) -> App {
    let shop = shop_app(&[("shop", "canary-demo")]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&shop));
    app.readonly = readonly;
    resources_of(&mut app, &shop);
    assert_eq!(top_table(&app).model.selected().unwrap().name, "canary-demo");
    app
}

/// `k` on the selected Rollout: the fetch it asks for, answered with `obj`.
fn rollout_planned(app: &mut App, k: AppEvent, obj: &kube::core::DynamicObject) -> RolloutAction {
    let effects = app.update(k);
    let [Effect::PlanRolloutAction { target, action }] = &effects[..] else { panic!("{effects:?}") };
    assert!(app.overlay.is_none(), "the fetch comes first");
    assert_eq!((target.kind.plural.as_str(), target.namespace.as_deref()), ("rollouts", Some("shop")));
    assert_eq!(target.name, "canary-demo");
    let (target, action) = ((**target).clone(), *action);
    app.update(AppEvent::RolloutActionPlanned {
        context: app.info.context.clone(),
        target,
        action,
        rollout: Ok(Box::new(obj.clone())),
    });
    action
}

fn p_key() -> AppEvent {
    key(KeyCode::Char('p'))
}

/// Each Rollout key, the object it's fetched as, the action, and the question.
fn rollout_cases() -> Vec<(AppEvent, kube::core::DynamicObject, RolloutAction, &'static str)> {
    vec![
        (p_key(), canary_demo(), RolloutAction::Promote, "Promote canary-demo past step 1/8 (20%)?"),
        (
            ctrl('p'),
            canary_demo(),
            RolloutAction::PromoteFull,
            "Fully promote canary-demo? skips the remaining 7 steps; all traffic to the new version",
        ),
        (
            key(KeyCode::Char('a')),
            canary_demo(),
            RolloutAction::Abort,
            "Abort canary-demo? traffic goes back to the stable version",
        ),
        (
            key(KeyCode::Char('r')),
            canary_demo_aborted(),
            RolloutAction::Retry,
            "Retry canary-demo? starts the update again from the first step",
        ),
    ]
}

/// The confirmed effect: what it asks for, of what, and from which explain.
fn rollout_confirmed(app: &mut App) -> (RolloutAction, String, Option<ViewId>) {
    let effects = confirm_yes(app);
    let [Effect::RolloutAction { target, action, confirmed, explain }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((target.kind.plural.as_str(), target.name.as_str()), ("rollouts", "canary-demo"));
    (*action, confirmed.clone(), *explain)
}

#[test]
fn p_ctrl_p_a_and_r_on_a_rollout_ask_first_naming_it_and_what_happens() {
    for (k, obj, want, line) in rollout_cases() {
        let mut app = canary_table(false);
        assert_eq!(rollout_planned(&mut app, k, &obj), want);
        assert_eq!(confirm_line(&app), line);
        assert_eq!(rollout_confirmed(&mut app), (want, line.to_owned(), None));
    }
}

#[test]
fn the_same_keys_work_from_a_rollouts_explain() {
    for (k, obj, want, line) in rollout_cases() {
        let mut app = canary_table(false);
        type_str(&mut app, "X");
        let Some(View::Explain(e)) = app.top() else { panic!() };
        let id = e.id;
        assert_eq!(rollout_planned(&mut app, k, &obj), want);
        assert_eq!(confirm_line(&app), line);
        assert_eq!(rollout_confirmed(&mut app), (want, line.to_owned(), Some(id)), "looked at again there");
    }
    // Once acted on, the explain gathers its report again.
    let mut app = canary_table(false);
    type_str(&mut app, "X");
    let Some(View::Explain(e)) = app.top() else { panic!() };
    let id = e.id;
    let effects = app.update(AppEvent::AppRefreshed { view: id });
    assert!(matches!(&effects[..], [Effect::Explain { view, .. }] if *view == id), "{effects:?}");
}

#[test]
fn the_same_keys_work_on_a_rollouts_row_among_an_apps_resources() {
    for (k, obj, want, line) in rollout_cases() {
        let mut app = canary_in_shop(false);
        assert_eq!(rollout_planned(&mut app, k, &obj), want);
        assert_eq!(confirm_line(&app), line);
        assert_eq!(rollout_confirmed(&mut app).0, want);
    }
}

#[test]
fn a_rollout_that_doesnt_allow_the_action_says_why_and_opens_nothing() {
    let cases = [
        (p_key(), canary_demo_healthy(), "canary-demo isn't paused"),
        (ctrl('p'), canary_demo_healthy(), "canary-demo has no update to promote"),
        (p_key(), canary_demo_aborted(), "canary-demo is aborted; retry it first"),
        (key(KeyCode::Char('a')), canary_demo_aborted(), "canary-demo is already aborted"),
        (key(KeyCode::Char('a')), canary_demo_healthy(), "canary-demo has no update to abort"),
        (key(KeyCode::Char('r')), canary_demo(), "canary-demo isn't aborted"),
    ];
    for (k, obj, text) in cases {
        let mut app = canary_table(false);
        rollout_planned(&mut app, k, &obj);
        assert!(app.overlay.is_none(), "{text}: {:?}", app.overlay);
        let flash = app.flash.as_ref().expect("a flash");
        assert_eq!((flash.text.as_str(), flash.level), (text, FlashLevel::Warn));
    }
}

#[test]
fn a_failed_rollout_fetch_is_flashed_and_a_plan_from_another_context_dropped() {
    let mut app = canary_table(false);
    let effects = app.update(p_key());
    let [Effect::PlanRolloutAction { target, action }] = &effects[..] else { panic!("{effects:?}") };
    let (target, action) = ((**target).clone(), *action);
    let rollout = Ok(Box::new(canary_demo()));
    app.update(AppEvent::RolloutActionPlanned { context: "old".into(), target: target.clone(), action, rollout });
    assert!(app.overlay.is_none(), "a plan from before a switch");
    let context = app.info.context.clone();
    app.update(AppEvent::RolloutActionPlanned { context, target, action, rollout: Err("gone".into()) });
    assert!(app.overlay.is_none());
    assert_eq!(flashed(&app), "gone");
}

#[test]
fn read_only_refuses_every_rollout_action_everywhere() {
    let keys = || [p_key(), ctrl('p'), key(KeyCode::Char('a')), key(KeyCode::Char('r'))];
    let mut explain = canary_table(true);
    type_str(&mut explain, "X");
    for (place, mut app) in [("table", canary_table(true)), ("app view", canary_in_shop(true)), ("explain", explain)] {
        for k in keys() {
            // Read-only, an explain's `r` is still the report's.
            if place == "explain" && matches!(&k, AppEvent::Input(Event::Key(e)) if e.code == KeyCode::Char('r')) {
                let effects = app.update(k);
                assert!(matches!(&effects[..], [Effect::Explain { .. }]), "{effects:?}");
                continue;
            }
            app.flash = None;
            assert!(app.update(k).is_empty(), "{place}");
            assert!(app.overlay.is_none(), "{place}");
            assert_eq!(flashed(&app), "read-only mode: changes are disabled", "{place}");
        }
    }
}

#[test]
fn guardrails_match_promote_abort_and_retry() {
    let cases: [(fn() -> AppEvent, GuardAction); 4] = [
        (p_key, GuardAction::Promote),
        (|| ctrl('p'), GuardAction::Promote),
        (|| key(KeyCode::Char('a')), GuardAction::Abort),
        (|| key(KeyCode::Char('r')), GuardAction::Retry),
    ];
    for (k, action) in cases {
        for mut app in [canary_table(false), canary_in_shop(false)] {
            app.info.context = "prod".into();
            app.settings.guardrails =
                guarded("prod", GuardRule::Deny, |g| g.actions = vec![action]).settings.guardrails;
            app.flash = None;
            assert!(app.update(k()).is_empty(), "{action:?}");
            assert!(app.overlay.is_none());
            assert_eq!(flashed(&app), "blocked by guardrail: never delete in prod", "{action:?}");
        }
    }
    // Abort's rule doesn't stop a promote; a type-name rule asks for the name.
    let mut app = canary_table(false);
    app.info.context = "prod".into();
    app.settings.guardrails =
        guarded("prod", GuardRule::Deny, |g| g.actions = vec![GuardAction::Abort]).settings.guardrails;
    rollout_planned(&mut app, p_key(), &canary_demo());
    assert!(app.overlay.is_some());
    let mut app = canary_table(false);
    app.info.context = "prod".into();
    app.settings.guardrails =
        guarded("prod", GuardRule::TypeName, |g| g.actions = vec![GuardAction::Promote]).settings.guardrails;
    rollout_planned(&mut app, ctrl('p'), &canary_demo());
    assert_eq!(typed(&app).0.as_deref(), Some("canary-demo"));
}

#[test]
fn a_rollout_of_an_app_on_another_cluster_says_where_it_is() {
    let mut remote = shop_app(&[("shop", "canary-demo")]);
    remote.data["spec"]["destination"] = serde_json::json!({"server": "https://prod.example.com:6443"});
    let mut app = applications_with_rollouts(std::slice::from_ref(&remote));
    resources_of(&mut app, &remote);
    for k in [p_key(), ctrl('p'), key(KeyCode::Char('a')), key(KeyCode::Char('r'))] {
        app.flash = None;
        assert!(app.update(k).is_empty());
        assert!(app.overlay.is_none());
        assert_eq!(flashed(&app), "Rollout/canary-demo is in cluster https://prod.example.com:6443, not this one");
    }
}

#[test]
fn other_rows_of_an_apps_resources_keep_their_keys() {
    let mut app = canary_in_shop(false);
    type_str(&mut app, "j");
    assert_eq!(top_table(&app).model.selected().unwrap().name, "web", "the Service");
    app.flash = None;
    assert!(type_str(&mut app, "r").is_empty());
    assert_eq!(flashed(&app), "changes are made from the object's own table");
    for k in [p_key(), ctrl('p'), key(KeyCode::Char('a'))] {
        let effects = app.update(k);
        assert!(!effects.iter().any(|e| matches!(e, Effect::PlanRolloutAction { .. })), "{effects:?}");
        assert!(app.overlay.is_none());
    }
    // On the Rollout's row, scale and rollback say what they say in its table.
    let mut app = canary_in_shop(false);
    for (k, text) in [
        (key(KeyCode::Char('s')), "scale isn't available for Rollouts"),
        (ctrl('l'), "rollback isn't available for Rollouts"),
    ] {
        assert!(app.update(k).is_empty());
        assert_eq!(flashed(&app), text);
    }
}

#[test]
fn other_kinds_keep_r_and_p_and_have_no_a_or_ctrl_p() {
    // A Deployment's `r` restarts it.
    let mut app = app_on(":deploy shop\n", "shop", "web");
    assert!(type_str(&mut app, "r").is_empty());
    assert_eq!(confirm_line(&app), "Restart deployment shop/web?");
    // An Application's refreshes it.
    let mut app = argo_apps("Succeeded", false);
    assert_eq!(planned(&mut app, key(KeyCode::Char('r')), &out_of_sync_app("Succeeded")), AppAction::Refresh);
    // A pod's `p` opens its previous logs.
    let mut app = self::app();
    set_rows(&mut app, vec![row_with("crashy", "default", |r| r.containers = vec!["app".into()].into())]);
    let effects = app.update(p_key());
    assert!(matches!(&effects[..], [Effect::Logs { opts, .. }, ..] if opts.previous), "{effects:?}");
    // `a` and `ctrl-p` do nothing elsewhere.
    for cmd in [":po shop\n", ":deploy shop\n"] {
        let mut app = app_on(cmd, "shop", "web");
        for k in [key(KeyCode::Char('a')), ctrl('p')] {
            app.flash = None;
            assert!(app.update(k).is_empty(), "{cmd}");
            assert!(app.overlay.is_none() && app.flash.is_none(), "{cmd}");
        }
    }
}

#[test]
fn a_refusal_or_forbidden_answer_from_a_rollouts_patch_is_a_warning() {
    let mut app = canary_table(false);
    let context = app.info.context.clone();
    for (text, level) in [
        ("canary-demo isn't paused", FlashLevel::Warn),
        ("canary-demo changed since you confirmed; try again", FlashLevel::Warn),
        ("canary-demo kept changing; try again", FlashLevel::Warn),
        (
            "rollouts.argoproj.io \"canary-demo\" is forbidden: User \"dev\" cannot patch resource \"rollouts/status\"",
            FlashLevel::Warn,
        ),
        ("promote of canary-demo requested", FlashLevel::Info),
    ] {
        let result = if level == FlashLevel::Info { Ok(text.into()) } else { Err(text.into()) };
        app.update(AppEvent::Finished { id: 1, context: context.clone(), result });
        let flash = app.flash.as_ref().unwrap();
        assert_eq!((flash.text.as_str(), flash.level), (text, level));
    }
}

#[test]
fn r_in_a_rollouts_explain_refused_as_not_aborted_still_refreshes_the_report() {
    let mut app = canary_table(false);
    type_str(&mut app, "X");
    let Some(View::Explain(e)) = app.top() else { panic!() };
    let id = e.id;
    let effects = app.update(key(KeyCode::Char('r')));
    let [Effect::PlanRolloutAction { target, action }] = &effects[..] else { panic!("{effects:?}") };
    let (target, action) = ((**target).clone(), *action);
    let context = app.info.context.clone();
    let rollout = Ok(Box::new(canary_demo()));
    let effects = app.update(AppEvent::RolloutActionPlanned { context, target, action, rollout });
    assert!(matches!(&effects[..], [Effect::Explain { view, .. }] if *view == id), "{effects:?}");
    assert_eq!(flashed(&app), "canary-demo isn't aborted");
    assert!(app.overlay.is_none());
    // Another refusal there, or the same one from the table, gathers nothing.
    let effects = app.update(p_key());
    let [Effect::PlanRolloutAction { target, action }] = &effects[..] else { panic!("{effects:?}") };
    let (target, action) = ((**target).clone(), *action);
    let context = app.info.context.clone();
    let rollout = Ok(Box::new(canary_demo_healthy()));
    assert!(app.update(AppEvent::RolloutActionPlanned { context, target, action, rollout }).is_empty());
    let mut app = canary_table(false);
    let effects = app.update(key(KeyCode::Char('r')));
    let [Effect::PlanRolloutAction { target, action }] = &effects[..] else { panic!("{effects:?}") };
    let (target, action) = ((**target).clone(), *action);
    let context = app.info.context.clone();
    let rollout = Ok(Box::new(canary_demo()));
    assert!(app.update(AppEvent::RolloutActionPlanned { context, target, action, rollout }).is_empty());
}

// ---- an Argo CD Application's deploy history ----------------------------------

const REV_A: &str = "75e500a45dccde4f55b79a64e222e0eda9cf155e";
const REV_B: &str = "3b2c1d0e9f8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c";
const REV_C: &str = "1111111222222233333334444444555555566666";
const GITHUB_REPO: &str = "https://github.com/acme/gitops.git";

/// A `status.history` entry as Argo CD records it, from `repo`.
fn history_entry(id: i64, revision: &str, repo: &str) -> serde_json::Value {
    serde_json::json!({"id": id, "revision": revision,
        "deployStartedAt": "2026-12-10T10:00:00Z", "deployedAt": "2026-12-10T10:00:13Z",
        "initiatedBy": {"automated": true},
        "source": {"repoURL": repo, "path": "guestbook", "targetRevision": "HEAD"}})
}

/// `out-of-sync`, with `history` (oldest first, as Argo CD stores it).
fn app_with_history(history: serde_json::Value) -> kube::core::DynamicObject {
    let mut obj = out_of_sync_app("Succeeded");
    obj.data["status"]["history"] = history;
    obj
}

/// `:applications` listing `obj`, read-only or not.
fn apps_with(obj: &kube::core::DynamicObject, readonly: bool) -> App {
    let mut app = applications(std::slice::from_ref(obj));
    app.readonly = readonly;
    app
}

/// `h`, its rows arriving from `obj`.
fn history_of(app: &mut App, obj: &kube::core::DynamicObject) -> Vec<Effect> {
    let effects = type_str(app, "h");
    if matches!(top_table(app).mode, TableMode::AppHistory { .. }) {
        watched(app, obj, true);
    }
    effects
}

fn crumbs(app: &App) -> Vec<String> {
    app.views.iter().map(View::title).collect()
}

/// The revisions the history view lists, top to bottom.
fn revisions(app: &App) -> Vec<String> {
    let t = top_table(app);
    let c = t.model.column("REVISION").unwrap();
    (0..t.model.len()).map(|i| t.model.row(i).unwrap().cells[c].clone()).collect()
}

fn three_deploys() -> kube::core::DynamicObject {
    app_with_history(serde_json::json!([
        history_entry(0, REV_C, GITHUB_REPO),
        history_entry(1, REV_B, GITHUB_REPO),
        history_entry(2, REV_A, GITHUB_REPO)
    ]))
}

#[test]
fn h_on_an_application_opens_its_history_and_esc_returns() {
    let obj = three_deploys();
    let mut app = apps_with(&obj, false);
    let effects = history_of(&mut app, &obj);
    let [Effect::Watch { kind, params, .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "applications");
    assert_eq!(params.namespace.as_deref(), Some("argocd"));
    assert_eq!(params.field_selector.as_deref(), Some("metadata.name=out-of-sync"));
    assert!(matches!(&top_table(&app).mode, TableMode::AppHistory { app } if app.name == "out-of-sync"));
    assert_eq!(crumbs(&app), ["applications(argocd)", "out-of-sync › history"]);
    assert_eq!(revisions(&app), ["75e500a", "3b2c1d0", "1111111"], "newest first");
    let id = top_table(&app).id;
    let effects = app.update(key(KeyCode::Esc));
    assert!(matches!(effects[..], [Effect::Unwatch(v)] if v == id), "{effects:?}");
    assert_eq!(top_table(&app).mode, TableMode::Resource);
}

#[test]
fn h_in_an_apps_resources_and_its_explain_opens_the_apps_history() {
    let obj = three_deploys();
    let mut app = apps_with(&obj, false);
    resources_of(&mut app, &obj);
    history_of(&mut app, &obj);
    assert!(matches!(&top_table(&app).mode, TableMode::AppHistory { app } if app.name == "out-of-sync"));
    assert_eq!(crumbs(&app), ["applications(argocd)", "out-of-sync", "history"]);
    assert_eq!(revisions(&app).len(), 3);
    let mut app = apps_with(&obj, false);
    type_str(&mut app, "X");
    let effects = type_str(&mut app, "h");
    assert!(matches!(&effects[..], [Effect::Watch { .. }]), "{effects:?}");
    assert!(matches!(&top_table(&app).mode, TableMode::AppHistory { app } if app.name == "out-of-sync"));
    assert_eq!(crumbs(&app), ["applications(argocd)", "explain application/out-of-sync", "history"]);
}

#[test]
fn h_elsewhere_does_nothing() {
    let mut app = app_with_row(owned_pod(None));
    assert!(type_str(&mut app, "h").is_empty());
    assert_eq!(app.views.len(), 1);
    type_str(&mut app, "X");
    assert!(type_str(&mut app, "h").is_empty(), "a pod's explain");
    assert_eq!(app.views.len(), 2);
    // In the history itself, and on an app's resource row: nothing more.
    let obj = three_deploys();
    let mut app = apps_with(&obj, false);
    history_of(&mut app, &obj);
    assert!(type_str(&mut app, "h").is_empty());
    assert_eq!(app.views.len(), 2);
}

#[test]
fn a_new_deploy_appears_on_top_and_the_cursor_stays_on_its_row() {
    let obj = three_deploys();
    let mut app = apps_with(&obj, false);
    history_of(&mut app, &obj);
    type_str(&mut app, "j");
    assert_eq!(top_table(&app).model.selected().unwrap().key, "1");
    let mut next = obj.clone();
    next.data["status"]["history"].as_array_mut().unwrap().push(history_entry(3, REV_C, GITHUB_REPO));
    watched(&mut app, &next, false);
    assert_eq!(revisions(&app), ["1111111", "75e500a", "3b2c1d0", "1111111"]);
    assert_eq!(top_table(&app).model.selected().unwrap().key, "1", "the cursor stays on 3b2c1d0");
}

/// The text `c` or `C` copies on the selected deploy, and the note it is copied with.
fn copied(app: &mut App, k: &str) -> (String, Option<String>) {
    let effects = type_str(app, k);
    let [Effect::Copy { text, note }] = &effects[..] else { panic!("{k}: {effects:?}") };
    (text.clone(), note.clone())
}

#[test]
fn c_copies_the_compare_link_and_big_c_the_commit_link() {
    // A re-sync of the same revision at the top: compared from the one before it.
    let obj = app_with_history(serde_json::json!([
        history_entry(0, REV_C, "git@gitlab.com:acme/infra.git"),
        history_entry(1, REV_B, GITHUB_REPO),
        history_entry(2, REV_A, GITHUB_REPO),
        history_entry(3, REV_A, GITHUB_REPO)
    ]));
    for readonly in [false, true] {
        let mut app = apps_with(&obj, readonly);
        history_of(&mut app, &obj);
        let gh = "https://github.com/acme/gitops";
        assert_eq!(copied(&mut app, "c"), (format!("{gh}/compare/{REV_B}...{REV_A}"), None), "ro: {readonly}");
        assert_eq!(copied(&mut app, "C"), (format!("{gh}/commit/{REV_A}"), None));
        // Another repo before it: no cross-repo compare, the commit link.
        type_str(&mut app, "jj");
        assert_eq!(copied(&mut app, "c"), (format!("{gh}/commit/{REV_B}"), None));
        // The oldest: its commit link, on GitLab.
        type_str(&mut app, "j");
        let gl = format!("https://gitlab.com/acme/infra/-/commit/{REV_C}");
        assert_eq!(copied(&mut app, "c"), (gl.clone(), None));
        assert_eq!(copied(&mut app, "C"), (gl, None));
    }
}

#[test]
fn without_a_web_link_c_copies_the_revision_and_says_why() {
    let mut chart = history_entry(0, "15.3.2", "https://charts.bitnami.com/bitnami");
    chart["source"] = serde_json::json!({"repoURL": "https://charts.bitnami.com/bitnami", "chart": "redis",
        "targetRevision": "15.3.2"});
    let obj = app_with_history(serde_json::json!([chart, history_entry(1, REV_A, "https://bitbucket.org/acme/r.git")]));
    let mut app = apps_with(&obj, false);
    history_of(&mut app, &obj);
    let why = Some("no web link for bitbucket.org".to_owned());
    assert_eq!(copied(&mut app, "c"), (REV_A.to_owned(), why.clone()));
    assert_eq!(copied(&mut app, "C"), (REV_A.to_owned(), why));
    type_str(&mut app, "j");
    assert_eq!(copied(&mut app, "C"), ("15.3.2".to_owned(), Some("no web link for a Helm chart".to_owned())));
}

#[test]
fn a_deploy_is_not_an_object_so_object_keys_only_say_so() {
    let obj = three_deploys();
    for readonly in [false, true] {
        let mut app = apps_with(&obj, readonly);
        history_of(&mut app, &obj);
        for k in ["y", "d", "X", "E", "l", "p", "e", "s", "r", "R", "t", "J", "F", "\n"] {
            app.flash = None;
            assert!(type_str(&mut app, k).is_empty(), "{k}");
            assert_eq!(app.views.len(), 2, "{k}");
            assert!(app.overlay.is_none(), "{k}");
            assert_eq!(flashed(&app), "a deploy isn't an object: c and C copy its links", "{k}");
        }
        for k in [ctrl('d'), ctrl('k')] {
            app.flash = None;
            assert!(app.update(k).is_empty());
            assert!(app.overlay.is_none());
        }
    }
}

#[test]
fn h_on_a_child_app_among_an_apps_resources_opens_the_childs_history() {
    let mut root = argo_application(
        "root-app",
        serde_json::json!([
            {"health":{"status":"Healthy"},"kind":"Service","name":"web","namespace":"shop","status":"Synced","version":"v1"},
            {"group":"argoproj.io","kind":"Application","name":"microservice-a","namespace":"argocd","status":"Synced","version":"v1alpha1"}
        ]),
    );
    root.data["status"]["history"] = serde_json::json!([history_entry(0, REV_A, GITHUB_REPO)]);
    let mut app = applications(std::slice::from_ref(&root));
    resources_of(&mut app, &root);
    // On the child app: its history.
    let at = (0..top_table(&app).model.len())
        .position(|i| top_table(&app).model.row(i).unwrap().name == "microservice-a")
        .unwrap();
    for _ in 0..at {
        type_str(&mut app, "j");
    }
    let effects = type_str(&mut app, "h");
    let [Effect::Watch { params, .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(params.field_selector.as_deref(), Some("metadata.name=microservice-a"));
    assert!(matches!(&top_table(&app).mode, TableMode::AppHistory { app } if app.name == "microservice-a"));
    assert_eq!(crumbs(&app), ["applications(argocd)", "root-app", "microservice-a › history"]);
    // On any other row: the app's own.
    app.update(key(KeyCode::Esc));
    type_str(&mut app, if at == 0 { "G" } else { "g" });
    assert_eq!(top_table(&app).model.selected().unwrap().name, "web");
    let effects = type_str(&mut app, "h");
    let [Effect::Watch { params, .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(params.field_selector.as_deref(), Some("metadata.name=root-app"));
    assert_eq!(crumbs(&app), ["applications(argocd)", "root-app", "history"]);
    assert!(app.flash.is_none(), "no warning about the row");
}

// ---- a workload's and a Helm release's history --------------------------------

/// A workload of `plural` (`kind`) named `name` in `shop`.
fn workload(group: &str, kind: &str, name: &str) -> kube::core::DynamicObject {
    let api = if group.is_empty() { "v1".to_owned() } else { format!("{group}/v1") };
    serde_json::from_value(serde_json::json!({
        "apiVersion": api, "kind": kind,
        "metadata": {"name": name, "namespace": "shop", "uid": format!("{name}-uid")},
        "spec": {"selector": {"matchLabels": {"app": name}}}, "status": {}
    }))
    .unwrap()
}

/// `:<plural>` in `shop` on a cluster serving Applications and Rollouts,
/// listing `objs`.
fn workloads(plural: &str, objs: &[kube::core::DynamicObject], readonly: bool) -> App {
    let mut app = App::new(FakeCluster::info(), "shop".into(), readonly);
    app.start();
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.push(argo_kind("Application", "applications"));
    kinds.push(argo_kind("Rollout", "rollouts"));
    app.update(AppEvent::Discovered { kinds, fresh: true });
    type_str(&mut app, &format!(":{plural}\n"));
    let columns = top_table(&app).model.columns.clone();
    set_rows(&mut app, objs.iter().map(|o| Arc::new(columns.project(o))).collect());
    app
}

/// The source of the one history watch `effects` start.
fn history_source(effects: &[Effect]) -> crate::feed::history::HistorySource {
    match effects {
        [Effect::WatchHistory { source, .. }] => (**source).clone(),
        other => panic!("{other:?}"),
    }
}

/// Revisions 3 (current, two images), 2 and 1, as a workload history's feed sends them.
fn three_revisions() -> Vec<RowRef> {
    use crate::model::revisions::{Revision, WorkloadKind, revision_rows};
    let rev = |revision: i64, images: &[&str], current: bool| Revision {
        revision,
        created: Some(1_000 + revision),
        images: images.iter().map(|s| s.to_string()).collect(),
        pods: Some((u8::from(current).into(), u8::from(current).into())),
        state: if current { "current" } else { "old" },
        current,
    };
    let revs = [rev(3, &["nginx:1.27.3", "envoy:1.30"], true), rev(2, &["nginx:1.27.2"], false), rev(1, &[], false)];
    revision_rows(WorkloadKind::Deployment, &revs)
}

fn rows_arrive(app: &mut App, rows: Vec<RowRef>, relist: bool) {
    let id = top_table(app).id;
    app.update(AppEvent::Rows { view: id, rows, relist, at: Instant::now() });
}

#[test]
fn h_on_each_workload_kind_opens_its_history_and_esc_stops_it() {
    use crate::feed::history::HistorySource;
    use crate::model::revisions::WorkloadKind;
    let kinds = [
        ("deployments", "apps", "Deployment", WorkloadKind::Deployment, "replicasets"),
        ("statefulsets", "apps", "StatefulSet", WorkloadKind::StatefulSet, "controllerrevisions"),
        ("daemonsets", "apps", "DaemonSet", WorkloadKind::DaemonSet, "controllerrevisions"),
        ("rollouts", "argoproj.io", "Rollout", WorkloadKind::Rollout, "replicasets"),
    ];
    for (plural, group, kind, wk, owned_plural) in kinds {
        for readonly in [false, true] {
            let mut app = workloads(plural, &[workload(group, kind, "web")], readonly);
            let effects = type_str(&mut app, "h");
            let HistorySource::Workload { kind: k, workload, owned, namespace, name } = history_source(&effects) else {
                panic!("{plural}")
            };
            assert_eq!((k, workload.plural.as_str(), owned.plural.as_str()), (wk, plural, owned_plural));
            assert_eq!((namespace.as_str(), name.as_str()), ("shop", "web"));
            assert!(matches!(&top_table(&app).mode, TableMode::WorkloadHistory { workload } if workload.name == "web"));
            assert_eq!(crumbs(&app), [format!("{plural}(shop)"), "web › history".to_owned()], "{plural}");
            let id = top_table(&app).id;
            let effects = app.update(key(KeyCode::Esc));
            assert!(matches!(effects[..], [Effect::Unwatch(v)] if v == id), "{effects:?}");
            assert_eq!(top_table(&app).mode, TableMode::Resource);
        }
    }
}

#[test]
fn h_in_a_workloads_explain_opens_its_history() {
    let mut app = workloads("rollouts", &[workload("argoproj.io", "Rollout", "microservice-a")], true);
    type_str(&mut app, "X");
    let effects = type_str(&mut app, "h");
    let crate::feed::history::HistorySource::Workload { name, .. } = history_source(&effects) else { panic!() };
    assert_eq!(name, "microservice-a");
    assert_eq!(crumbs(&app), ["rollouts(shop)", "explain rollout/microservice-a", "microservice-a › history"]);
}

#[test]
fn h_among_an_apps_resources_routes_by_row() {
    let mut root = argo_application(
        "root-app",
        serde_json::json!([
            {"group":"apps","kind":"Deployment","name":"web","namespace":"shop","status":"Synced","version":"v1","health":{"status":"Healthy"}},
            {"group":"argoproj.io","kind":"Rollout","name":"microservice-a","namespace":"apps","status":"Synced","version":"v1alpha1","health":{"status":"Healthy"}},
            {"group":"apps","kind":"Deployment","name":"gone","namespace":"shop","status":"OutOfSync","version":"v1","health":{"status":"Missing"}},
            {"kind":"Service","name":"web","namespace":"shop","status":"Synced","version":"v1","health":{"status":"Healthy"}},
            {"group":"argoproj.io","kind":"Application","name":"child","namespace":"argocd","status":"Synced","version":"v1alpha1"}
        ]),
    );
    root.data["status"]["history"] = serde_json::json!([history_entry(0, REV_A, GITHUB_REPO)]);
    let mut app = applications_with_rollouts(std::slice::from_ref(&root));
    resources_of(&mut app, &root);
    let select = |app: &mut App, kind: &str, name: &str| {
        type_str(app, "g");
        while {
            let r = top_table(app).model.selected().unwrap();
            !(r.cells[0] == kind && r.name == name)
        } {
            type_str(app, "j");
        }
    };
    let opened = |app: &mut App| {
        let effects = type_str(app, "h");
        let what = match &effects[..] {
            [Effect::WatchHistory { source, .. }] => match &**source {
                crate::feed::history::HistorySource::Workload { workload, name, namespace, .. } => {
                    format!("{} {namespace}/{name}", workload.plural)
                }
                other => panic!("{other:?}"),
            },
            [Effect::Watch { params, .. }] => format!("app {}", params.field_selector.clone().unwrap_or_default()),
            other => panic!("{other:?}"),
        };
        let crumbs = crumbs(app);
        app.update(key(KeyCode::Esc));
        (what, crumbs.last().cloned().unwrap())
    };
    select(&mut app, "Deployment", "web");
    assert_eq!(opened(&mut app), ("deployments shop/web".to_owned(), "web › history".to_owned()));
    select(&mut app, "Rollout", "microservice-a");
    assert_eq!(opened(&mut app), ("rollouts apps/microservice-a".to_owned(), "microservice-a › history".to_owned()));
    select(&mut app, "Application", "child");
    assert_eq!(opened(&mut app), ("app metadata.name=child".to_owned(), "child › history".to_owned()));
    // Not there yet, or not a workload: the app's own.
    for (kind, name) in [("Deployment", "gone"), ("Service", "web")] {
        select(&mut app, kind, name);
        assert_eq!(opened(&mut app), ("app metadata.name=root-app".to_owned(), "history".to_owned()), "{kind}");
    }
    assert!(app.flash.is_none(), "no warning about the row");
}

#[test]
fn h_on_kinds_without_history_does_nothing() {
    for plural in ["replicasets", "services", "configmaps", "jobs"] {
        let mut app = workloads(plural, &[workload("apps", "ReplicaSet", "web")], false);
        assert!(type_str(&mut app, "h").is_empty(), "{plural}");
        assert_eq!(app.views.len(), 1);
    }
}

#[test]
fn a_workload_history_lists_revisions_newest_first_and_updates_live() {
    let mut app = workloads("deployments", &[workload("apps", "Deployment", "web")], false);
    type_str(&mut app, "h");
    rows_arrive(&mut app, three_revisions()[1..].to_vec(), true);
    assert_eq!(revisions(&app), ["2", "1"]);
    type_str(&mut app, "j");
    // A new ReplicaSet: on top, the cursor staying on its revision.
    rows_arrive(&mut app, three_revisions(), false);
    assert_eq!(revisions(&app), ["3", "2", "1"]);
    assert_eq!(top_table(&app).model.selected().unwrap().key, "1");
}

#[test]
fn c_copies_a_revisions_images_one_per_line() {
    for readonly in [false, true] {
        let mut app = workloads("deployments", &[workload("apps", "Deployment", "web")], readonly);
        type_str(&mut app, "h");
        rows_arrive(&mut app, three_revisions(), true);
        assert_eq!(copied(&mut app, "c"), ("nginx:1.27.3\nenvoy:1.30".to_owned(), None));
        type_str(&mut app, "j");
        assert_eq!(copied(&mut app, "c"), ("nginx:1.27.2".to_owned(), None));
        type_str(&mut app, "j");
        assert!(type_str(&mut app, "c").is_empty(), "no images known");
        assert_eq!(flashed(&app), "revision 1 names no images");
    }
}

#[test]
fn a_revision_or_release_is_not_an_object_so_object_keys_only_say_so() {
    /// The command to start from, how the view is opened, and what object keys say there.
    type Opened = (&'static str, fn(&mut App), &'static str);
    let open: [Opened; 3] = [
        (
            "deployments",
            |app| {
                type_str(app, "h");
                rows_arrive(app, three_revisions(), true);
            },
            "a revision isn't an object: c copies its images",
        ),
        ("helm", |app| rows_arrive(app, helm_rows(), true), "a release isn't an object: enter opens its history"),
        (
            "helm",
            |app| {
                rows_arrive(app, helm_rows(), true);
                type_str(app, "\n");
                rows_arrive(app, three_revisions(), true);
            },
            "a revision isn't an object: m, n, v and D show it, c copies its number",
        ),
    ];
    for (plural, open, said) in open {
        for readonly in [false, true] {
            let mut app = workloads(plural, &[workload("apps", "Deployment", "web")], readonly);
            open(&mut app);
            let depth = app.views.len();
            let mut object_keys = vec!["y", "d", "X", "E", "l", "p", "e", "s", "r", "R", "t", "J", "F", "a"];
            // A release's revisions are marked, to compare two.
            if !said.contains("D show it") {
                object_keys.push(" ");
            }
            if plural == "deployments" || depth == 2 {
                object_keys.push("\n");
            }
            for k in object_keys {
                app.flash = None;
                assert!(type_str(&mut app, k).is_empty(), "{said}: {k}");
                assert_eq!(app.views.len(), depth, "{k}");
                assert!(app.overlay.is_none(), "{k}");
                if k != " " {
                    assert_eq!(flashed(&app), said, "{k}");
                }
            }
            for k in [ctrl('d'), ctrl('k'), ctrl('l')] {
                assert!(app.update(k).is_empty());
                assert!(app.overlay.is_none());
            }
            assert_eq!(top_table(&app).model.marked_count(), 0);
        }
    }
}

/// Two releases, as `:helm`'s feed sends them.
fn helm_rows() -> Vec<RowRef> {
    ["shop/api", "shop/web"]
        .iter()
        .map(|k| {
            let (ns, name) = k.split_once('/').unwrap();
            Arc::new(Row {
                key: k.to_string(),
                namespace: ns.into(),
                name: name.into(),
                cells: vec!["2".into(), "deployed".into(), "web-1.0.0".into(), "1.27".into(), "-".into()].into(),
                ..Row::default()
            })
        })
        .collect()
}

#[test]
fn colon_helm_lists_the_releases_here_or_everywhere() {
    use crate::feed::history::HistorySource;
    for readonly in [false, true] {
        let mut app = workloads("pods", &[], readonly);
        let effects = type_str(&mut app, ":helm\n");
        let source = effects.iter().find_map(|e| match e {
            Effect::WatchHistory { source, .. } => Some((**source).clone()),
            _ => None,
        });
        let Some(HistorySource::Helm { secrets, configmaps, namespace, release }) = source else {
            panic!("{effects:?}")
        };
        assert_eq!((secrets.plural.as_str(), configmaps.plural.as_str()), ("secrets", "configmaps"));
        assert_eq!((namespace.as_deref(), release), (Some("shop"), None));
        assert!(effects.iter().any(|e| matches!(e, Effect::Unwatch(_))), "in place of the views open");
        assert_eq!(top_table(&app).mode, TableMode::Releases);
        assert_eq!(crumbs(&app), ["helm(shop)"]);
        let effects = type_str(&mut app, ":helm -A /web\n");
        let source = effects.iter().find_map(|e| match e {
            Effect::WatchHistory { source, .. } => Some(source),
            _ => None,
        });
        let Some(source) = source else { panic!("{effects:?}") };
        assert!(matches!(&**source, HistorySource::Helm { namespace: None, release: None, .. }));
        assert_eq!(crumbs(&app), ["helm(all)"]);
        assert!(top_table(&app).shows_namespace());
        assert_eq!(top_table(&app).model.filter().unwrap().raw, "web");
    }
}

#[test]
fn enter_or_h_on_a_release_opens_its_history() {
    use crate::feed::history::HistorySource;
    for k in ["\n", "h"] {
        let mut app = workloads("pods", &[], true);
        type_str(&mut app, ":helm -A\n");
        rows_arrive(&mut app, helm_rows(), true);
        type_str(&mut app, "j");
        let effects = type_str(&mut app, k);
        let source = history_source(&effects);
        let HistorySource::Helm { namespace, release, .. } = source else { panic!() };
        assert_eq!((namespace.as_deref(), release.as_deref()), (Some("shop"), Some("web")));
        assert!(matches!(&top_table(&app).mode, TableMode::ReleaseHistory { namespace, name }
            if namespace == "shop" && name == "web"));
        assert_eq!(crumbs(&app), ["helm(all)", "web › history"]);
        // `c` copies the revision, as `helm rollback` takes it.
        rows_arrive(&mut app, three_revisions(), true);
        assert_eq!(copied(&mut app, "c"), ("3".to_owned(), None));
        assert!(type_str(&mut app, "h").is_empty());
        app.update(key(KeyCode::Esc));
        assert_eq!(top_table(&app).mode, TableMode::Releases);
    }
}

#[test]
fn a_refused_release_list_says_why() {
    let mut app = workloads("pods", &[], false);
    type_str(&mut app, ":helm\n");
    let id = top_table(&app).id;
    let message = "secrets is forbidden: User \"dev\" cannot list resource \"secrets\" in the namespace \"shop\"";
    app.update(AppEvent::WatchHealth { view: id, health: WatchHealth::Forbidden { message: message.into() } });
    assert!(matches!(&top_table(&app).health, WatchHealth::Forbidden { message: m } if m == message));
    assert!(type_str(&mut app, "\n").is_empty(), "nothing to open");
}

#[test]
fn a_context_switch_stops_the_history_watches() {
    let mut app = workloads("deployments", &[workload("apps", "Deployment", "web")], false);
    type_str(&mut app, "h");
    let ids: Vec<ViewId> = app.views.iter().map(View::id).collect();
    let other = ClusterInfo { context: "kind-other".into(), namespace: "infra".into(), ..FakeCluster::info() };
    let effects = app.update(AppEvent::ContextSwitched {
        info: other,
        contexts: Vec::new(),
        settings: Box::default(),
        remembered: Remembered::default(),
    });
    for id in ids {
        assert!(effects.iter().any(|e| matches!(e, Effect::Unwatch(v) if *v == id)), "{id}: {effects:?}");
    }
}

#[test]
fn namespace_keys_reopen_the_release_list_there() {
    let mut app = workloads("pods", &[], false);
    app.favorites = vec!["shop".into(), "prod".into()];
    type_str(&mut app, ":helm\n");
    let effects = type_str(&mut app, "2");
    let source = effects.iter().find_map(|e| match e {
        Effect::WatchHistory { source, .. } => Some(source),
        _ => None,
    });
    let Some(source) = source else { panic!("{effects:?}") };
    assert!(matches!(&**source, crate::feed::history::HistorySource::Helm { namespace: Some(ns), .. } if ns == "prod"));
    assert_eq!(crumbs(&app), ["helm(prod)"]);
    type_str(&mut app, "0");
    assert_eq!(crumbs(&app), ["helm(all)"]);
}

// ---- drift (D, :diff) --------------------------------------------------------

/// The dev cluster's `out-of-sync`: its Deployment changed by hand, its
/// Service as in git; then a Rollout on another line, and a Secret.
fn out_of_sync_resources() -> serde_json::Value {
    serde_json::json!([
        {"group":"apps","health":{"status":"Healthy"},"kind":"Deployment","name":"guestbook-ui","namespace":"out-of-sync","status":"OutOfSync","version":"v1"},
        {"health":{"status":"Healthy"},"kind":"Service","name":"guestbook-ui","namespace":"out-of-sync","status":"Synced","version":"v1"}
    ])
}

fn text_view(app: &App) -> &TextView {
    match app.top() {
        Some(View::Text(t)) => t,
        _ => panic!("no text view on top"),
    }
}

#[test]
fn d_on_an_apps_resource_opens_its_drift_and_r_fetches_it_again() {
    let out_of_sync = argo_application("out-of-sync", out_of_sync_resources());
    let mut app = applications(std::slice::from_ref(&out_of_sync));
    resources_of(&mut app, &out_of_sync);
    // Nothing is changed: read-only too.
    app.readonly = true;
    let effects = type_str(&mut app, "D");
    let [Effect::FetchDrift { view, app: of, target }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(
        (of.kind.plural.as_str(), of.namespace.as_deref(), of.name.as_str()),
        ("applications", Some("argocd"), "out-of-sync")
    );
    assert_eq!(
        (target.kind.plural.as_str(), target.namespace.as_deref(), target.name.as_str()),
        ("deployments", Some("out-of-sync"), "guestbook-ui")
    );
    let view = *view;
    let t = text_view(&app);
    assert_eq!((t.id, t.what, t.loading), (view, TextKind::Drift, true));
    assert_eq!(t.title(), "drift: Deployment out-of-sync/guestbook-ui");
    assert_eq!(app.views.last().unwrap().title(), "drift: Deployment out-of-sync/guestbook-ui");
    let text = "spec.replicas\n-  1      (what Argo CD applied)\n+  3      (live now)";
    app.update(AppEvent::Text { view, text: Ok(text.into()) });
    assert_eq!(text_view(&app).lines.len(), 3);
    // r: fetched again (the app too: it may have synced since).
    let effects = type_str(&mut app, "r");
    let [Effect::FetchDrift { view: again, target: t2, .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((*again, t2.name.as_str()), (view, "guestbook-ui"));
    assert!(text_view(&app).loading);
    // A document: / searches, w wraps, e changes nothing here.
    assert!(type_str(&mut app, "e").is_empty());
    type_str(&mut app, "w");
    assert!(text_view(&app).wrap);
    app.update(key(KeyCode::Esc));
    assert!(matches!(top_table(&app).mode, TableMode::AppResources { .. }));
    // :diff does what D does.
    let effects = type_str(&mut app, ":diff\n");
    assert!(matches!(effects[..], [Effect::FetchDrift { .. }]), "{effects:?}");
}

#[test]
fn d_on_a_missing_resource_opens_its_drift_and_an_unknown_kind_says_so() {
    let sync_failed = argo_application("sync-failed", sync_failed_resources());
    let mut app = applications(std::slice::from_ref(&sync_failed));
    resources_of(&mut app, &sync_failed);
    // The Missing Deployment: the view says Argo CD will create it.
    assert!(matches!(type_str(&mut app, "D")[..], [Effect::FetchDrift { .. }]));
    app.update(key(KeyCode::Esc));
    type_str(&mut app, "G");
    app.flash = None;
    assert!(type_str(&mut app, "D").is_empty());
    assert_eq!(flashed(&app), "unknown kind Widget");
    assert_eq!(app.views.len(), 2);
}

#[test]
fn d_on_a_resource_in_another_cluster_says_where_it_is() {
    let mut remote = argo_application("remote", out_of_sync_resources());
    remote.data["spec"]["destination"] = serde_json::json!({"server": "https://prod.example.com:6443"});
    let mut app = applications(std::slice::from_ref(&remote));
    resources_of(&mut app, &remote);
    for k in ["D", ":diff\n"] {
        app.flash = None;
        assert!(type_str(&mut app, k).is_empty(), "{k}");
        assert_eq!(flashed(&app), "Deployment/guestbook-ui is in cluster https://prod.example.com:6443, not this one");
        assert_eq!(app.views.len(), 2, "{k}");
    }
}

#[test]
fn d_elsewhere_does_nothing_and_diff_says_where_it_works() {
    let out_of_sync = argo_application("out-of-sync", out_of_sync_resources());
    let mut app = applications(std::slice::from_ref(&out_of_sync));
    // The applications table itself.
    assert!(type_str(&mut app, "D").is_empty());
    assert!(app.flash.is_none(), "{:?}", app.flash);
    assert!(type_str(&mut app, ":diff\n").is_empty());
    let f = app.flash.clone().expect("a flash");
    assert_eq!((f.level, f.text.as_str()), (FlashLevel::Warn, "diff works on an Argo CD app's resources"));
    // A YAML view: D isn't a key there.
    app.flash = None;
    resources_of(&mut app, &out_of_sync);
    type_str(&mut app, "y");
    assert!(type_str(&mut app, "D").is_empty());
    assert_eq!(app.views.len(), 3);
    assert!(app.flash.is_none());
    // A pods table.
    let mut pods = self::app();
    type_str(&mut pods, ":po\n");
    set_rows(&mut pods, rows(&["web-1"]));
    assert!(type_str(&mut pods, "D").is_empty());
    assert!(pods.flash.is_none());
}

/// An app's explain, its report `findings`.
fn app_explain(findings: Vec<crate::model::explain::Finding>) -> App {
    let out_of_sync = argo_application("out-of-sync", out_of_sync_resources());
    let mut app = applications(std::slice::from_ref(&out_of_sync));
    let effects = type_str(&mut app, "X");
    let Effect::Explain { view, .. } = &effects[0] else { panic!("{effects:?}") };
    let view = *view;
    app.update(AppEvent::Explained { view, headline: String::new(), report: Ok(findings) });
    app
}

fn finding_on(title: &str, kind: &str, namespace: &str, name: &str) -> crate::model::explain::Finding {
    use crate::model::explain::{Evidence, Finding, Group, Severity};
    Finding {
        severity: Severity::Info,
        title: title.into(),
        detail: String::new(),
        evidence: Evidence::Object {
            kind: kind.into(),
            namespace: Some(namespace.into()),
            name: name.into(),
            uid: None,
        },
        group: Group::Rollout,
        restart: false,
        note: true,
    }
}

#[test]
fn d_on_an_apps_explain_finding_opens_the_drift_of_the_resource_it_points_at() {
    let mut app = app_explain(vec![
        finding_on("1 resource OutOfSync", "applications", "argocd", "out-of-sync"),
        finding_on(
            "guestbook-ui: 2 fields changed outside git (image, replicas)",
            "deployments",
            "out-of-sync",
            "guestbook-ui",
        ),
    ]);
    // On the app itself: nothing; :diff says where it works.
    assert!(type_str(&mut app, "D").is_empty());
    assert!(app.flash.is_none());
    assert!(type_str(&mut app, ":diff\n").is_empty());
    assert_eq!(flashed(&app), "diff works on an Argo CD app's resources");
    // On the drift line: the Deployment's drift, against the app.
    type_str(&mut app, "j");
    for k in ["D", ":diff\n"] {
        let effects = type_str(&mut app, k);
        let [Effect::FetchDrift { app: of, target, .. }] = &effects[..] else { panic!("{k}: {effects:?}") };
        assert_eq!(
            (of.name.as_str(), target.kind.plural.as_str(), target.name.as_str()),
            ("out-of-sync", "deployments", "guestbook-ui")
        );
        assert_eq!(text_view(&app).title(), "drift: Deployment out-of-sync/guestbook-ui");
        app.update(key(KeyCode::Esc));
    }
    // Another kind's explain: nothing.
    let mut pods = self::app();
    type_str(&mut pods, ":po\n");
    set_rows(&mut pods, rows(&["web-1"]));
    let effects = type_str(&mut pods, "X");
    let Effect::Explain { view, .. } = &effects[0] else { panic!("{effects:?}") };
    let view = *view;
    let finding = finding_on("x", "deployments", "default", "web");
    pods.update(AppEvent::Explained { view, headline: String::new(), report: Ok(vec![finding]) });
    assert!(type_str(&mut pods, "D").is_empty());
    assert!(matches!(pods.top(), Some(View::Explain(_))));
}

// ---- "managed by Argo CD" in change dialogs ------------------------------------

/// An app on a cluster that serves Argo CD's Applications, on `:<command>`.
fn argo_cd_app(command: &str) -> App {
    let mut app = app();
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.push(argo_kind("Application", "applications"));
    app.update(AppEvent::Discovered { kinds, fresh: true });
    type_str(&mut app, command);
    app
}

/// A row tracked as (Argo CD app or Helm release) `instance`.
fn tracked_row(name: &str, instance: &str) -> RowRef {
    row_with(name, "shop", |r| {
        r.tracked_app = Some(instance.into());
        r.cells = vec!["3/3".into(), "3".into(), "3".into(), String::new()].into();
    })
}

fn guestbook_manages(self_heal: bool) -> crate::model::argo::managed::Managed {
    crate::model::argo::managed::Managed {
        app: ObjectRef {
            kind: argo_kind("Application", "applications"),
            namespace: Some("argocd".into()),
            name: "guestbook".into(),
        },
        self_heal,
    }
}

/// The lookup `effects` ask for, answered with `managed`: the dialog then opens.
fn answer_lookup(app: &mut App, effects: Vec<Effect>, managed: Option<crate::model::argo::managed::Managed>) {
    let managed = managed.map(Box::new);
    assert!(app.overlay.is_none(), "the lookup comes first: {:?}", app.overlay);
    let [Effect::ConfirmManaged { lookup, action, confirm }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(lookup.tracked, "guestbook");
    assert!(lookup.apps_kind.is("argoproj.io", "applications"));
    let context = app.info.context.clone();
    app.update(AppEvent::ManagedLooked { context, action: *action, confirm: confirm.clone(), managed });
}

#[test]
fn scale_of_an_object_argo_cd_heals_says_it_will_be_undone() {
    let mut app = argo_cd_app(":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    type_str(&mut app, "s");
    app.update(key(KeyCode::Backspace));
    let effects = type_str(&mut app, "5\n");
    answer_lookup(&mut app, effects, Some(guestbook_manages(true)));
    assert_eq!(
        confirm_lines(&app),
        ["Argo CD (self-heal) will undo this.", "Scale deployment shop/web from 3 to 5 replicas?"]
    );
    // Only a warning: it still starts on Cancel, and goes ahead when confirmed.
    let effects = confirm_yes(&mut app);
    assert!(matches!(&effects[..], [Effect::Scale(t, 5)] if t.name == "web"), "{effects:?}");
}

#[test]
fn delete_of_an_object_argo_cd_heals_says_it_will_be_recreated() {
    let mut app = argo_cd_app(":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    let effects = app.update(ctrl('d'));
    answer_lookup(&mut app, effects, Some(guestbook_manages(true)));
    assert_eq!(confirm_lines(&app), ["Argo CD will recreate it.", "Delete deployment shop/web?"]);
    let effects = confirm_yes(&mut app);
    assert!(matches!(&effects[..], [Effect::DeleteMany { .. }]), "{effects:?}");
}

#[test]
fn a_change_to_an_object_of_an_app_without_self_heal_says_it_goes_out_of_sync() {
    let mut app = argo_cd_app(":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    let effects = type_str(&mut app, "r");
    answer_lookup(&mut app, effects, Some(guestbook_manages(false)));
    assert_eq!(
        confirm_lines(&app),
        [
            "This makes Argo CD app guestbook OutOfSync.",
            "Restart deployment shop/web?",
            "Its pods are replaced by new ones."
        ]
    );
    app.overlay = None;
    let effects = app.update(ctrl('d'));
    answer_lookup(&mut app, effects, Some(guestbook_manages(false)));
    assert_eq!(confirm_lines(&app)[0], "This makes Argo CD app guestbook OutOfSync.");
}

/// Review focus 3: no app, Argo CD not reachable, not allowed: the plain dialog.
#[test]
fn a_lookup_that_finds_nothing_opens_the_plain_dialog() {
    let mut app = argo_cd_app(":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    let effects = app.update(ctrl('d'));
    answer_lookup(&mut app, effects, None);
    assert_eq!(confirm_lines(&app), ["Delete deployment shop/web?"]);
    assert!(app.flash.is_none());
}

/// Review focus 3.
#[test]
fn without_argo_cd_an_untracked_object_or_a_pod_the_dialog_opens_at_once() {
    // Argo CD isn't installed.
    let mut app = app();
    type_str(&mut app, ":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    assert!(app.update(ctrl('d')).is_empty());
    assert_eq!(confirm_lines(&app), ["Delete deployment shop/web?"]);
    // Nothing tracks it.
    let mut app = argo_cd_app(":deploy shop\n");
    set_rows(&mut app, vec![row_with("web", "shop", |_| {})]);
    assert!(app.update(ctrl('d')).is_empty());
    assert_eq!(confirm_lines(&app), ["Delete deployment shop/web?"]);
    // A pod never is managed.
    let mut app = argo_cd_app(":po shop\n");
    set_rows(&mut app, vec![tracked_row("web-1", "guestbook")]);
    assert!(app.update(ctrl('k')).is_empty());
    assert_eq!(confirm_lines(&app), ["Kill pod shop/web-1? (grace period 0)"]);
}

#[test]
fn an_edit_a_guardrail_confirms_asks_argo_cd_too_and_one_it_does_not_opens_the_editor() {
    let mut app = guarded("prod", GuardRule::TypeName, |g| g.actions = vec![GuardAction::Edit]);
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.push(argo_kind("Application", "applications"));
    app.update(AppEvent::Discovered { kinds: kinds.clone(), fresh: true });
    type_str(&mut app, ":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    let effects = type_str(&mut app, "e");
    answer_lookup(&mut app, effects, Some(guestbook_manages(true)));
    assert_eq!(confirm_lines(&app), ["Argo CD (self-heal) will undo this.", "Edit deployment shop/web?"]);
    let mut app = argo_cd_app(":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    assert!(matches!(&type_str(&mut app, "e")[..], [Effect::Edit(..)]));
}

#[test]
fn a_rollback_looks_argo_cd_up_with_its_plan() {
    let mut app = argo_cd_app(":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    let effects = app.update(ctrl('l'));
    let [Effect::PlanRollback { target: t, argo: Some(lookup), .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((lookup.tracked.as_str(), lookup.target.name.as_str()), ("guestbook", "web"));
    app.update(AppEvent::RollbackPlanned {
        context: "kind-dev".into(),
        target: (**t).clone(),
        plan: Ok(target()),
        managed: Some(Box::new(guestbook_manages(true))),
    });
    assert_eq!(
        confirm_lines(&app)[..2],
        ["Argo CD (self-heal) will undo this.", "Roll deployment shop/web back to revision 2?"]
    );
}

#[test]
fn a_late_lookup_opens_no_dialog() {
    let mut app = argo_cd_app(":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    let effects = app.update(ctrl('d'));
    let [Effect::ConfirmManaged { action, confirm, .. }] = &effects[..] else { panic!("{effects:?}") };
    let looked = |context: &str| AppEvent::ManagedLooked {
        context: context.into(),
        action: *action,
        confirm: confirm.clone(),
        managed: Some(Box::new(guestbook_manages(true))),
    };
    // From before a context switch.
    app.update(looked("prod"));
    assert!(app.overlay.is_none());
    // Over another dialog.
    app.overlay = Some(Overlay::Help);
    app.update(looked("kind-dev"));
    assert!(matches!(app.overlay, Some(Overlay::Help)));
}

#[test]
fn enter_on_the_argo_cd_note_opens_the_apps_resources() {
    let mut app = argo_cd_app(":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    let effects = type_str(&mut app, "X");
    let Effect::Explain { view, .. } = effects[0] else { panic!("{effects:?}") };
    let app_evidence = Evidence::Object {
        kind: "applications".into(),
        namespace: Some("argocd".into()),
        name: "guestbook".into(),
        uid: None,
    };
    let note = Finding {
        note: true,
        ..finding(
            Severity::Info,
            "managed by Argo CD app guestbook (self-heal on): changes made here are undone within seconds",
            app_evidence,
        )
    };
    app.update(AppEvent::Explained { view, headline: String::new(), report: Ok(vec![note]) });
    let effects = app.update(key(KeyCode::Enter));
    let Effect::Watch { kind, params, .. } = &effects[0] else { panic!("{effects:?}") };
    assert_eq!(kind.plural, "applications");
    assert_eq!(
        (params.namespace.as_deref(), params.field_selector.as_deref()),
        (Some("argocd"), Some("metadata.name=guestbook"))
    );
    assert!(matches!(top_table(&app).mode, TableMode::AppResources { .. }));
}

fn text_lines(app: &App) -> Vec<String> {
    match app.top() {
        Some(View::Text(t)) => t.lines.clone(),
        _ => panic!("no text view on top"),
    }
}

#[test]
fn can_i_on_pods_opens_the_table_of_this_namespace_and_asks_every_verb() {
    let mut app = App::new(FakeCluster::info(), "shop".into(), false);
    app.start();
    let effects = type_str(&mut app, ":can-i\n");
    let Some(View::Text(t)) = app.top() else { panic!("no text view") };
    assert_eq!((t.title(), t.what, t.loading), ("can-i pods in shop".to_owned(), TextKind::CanI, true));
    let [Effect::CanI { view, checks }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(*view, t.id);
    let asked: Vec<String> = checks.iter().map(|c| format!("{} {}", c.verb, c.resource_name())).collect();
    for want in [
        "get pods",
        "delete pods",
        "create pods/exec",
        "get pods/log",
        "create pods/portforward",
        "create pods/eviction",
    ] {
        assert!(asked.contains(&want.to_owned()), "{want} in {asked:?}");
    }
    assert!(checks.iter().all(|c| c.namespace.as_deref() == Some("shop")));
}

#[test]
fn can_i_answers_land_in_the_table_and_a_failed_review_is_unknown() {
    let mut app = App::new(FakeCluster::info(), "shop".into(), false);
    app.start();
    let effects = type_str(&mut app, ":can-i\n");
    let Effect::CanI { view, checks } = &effects[0] else { panic!("{effects:?}") };
    let results: Vec<_> = checks
        .iter()
        .map(|c| {
            let a = if c.verb == "delete" {
                Err("timed out".to_owned())
            } else {
                Ok(crate::model::access::Answer { allowed: true, reason: String::new() })
            };
            (c.clone(), a)
        })
        .collect();
    app.update(AppEvent::Text { view: *view, text: Ok(crate::model::access::render(&results)) });
    let lines = text_lines(&app);
    assert!(lines[0].starts_with("VERB") && lines[0].contains("ALLOWED") && lines[0].contains("REASON"), "{lines:?}");
    assert!(
        lines.iter().any(|l| l.starts_with("delete") && l.contains("unknown") && l.contains("timed out")),
        "{lines:?}"
    );
}

#[test]
fn can_i_on_nodes_asks_cluster_wide() {
    let mut app = app();
    type_str(&mut app, ":no\n");
    let effects = type_str(&mut app, ":can-i\n");
    let Effect::CanI { checks, .. } = &effects[0] else { panic!("{effects:?}") };
    assert!(checks.iter().all(|c| c.resource == "nodes" && c.namespace.is_none()), "{checks:?}");
    let Some(View::Text(t)) = app.top() else { panic!("no text view") };
    assert_eq!(t.title(), "can-i nodes cluster-wide");
}

#[test]
fn can_i_with_a_verb_and_resource_asks_one_review_and_says_so() {
    let mut app = App::new(FakeCluster::info(), "shop".into(), false);
    app.start();
    let before = app.views.len();
    let effects = type_str(&mut app, ":can-i delete pods\n");
    let [Effect::CanIAsk { check, what }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(
        (check.verb.as_str(), check.resource.as_str(), check.namespace.as_deref()),
        ("delete", "pods", Some("shop"))
    );
    assert_eq!(what, "pods in shop");
    assert_eq!(app.views.len(), before, "no view for a one-liner");
    for (arg, ns) in [("all", None), ("kube-system", Some("kube-system"))] {
        let effects = type_str(&mut app, &format!(":can-i get po {arg}\n"));
        let [Effect::CanIAsk { check, .. }] = &effects[..] else { panic!("{effects:?}") };
        assert_eq!(check.namespace.as_deref(), ns);
    }
    let effects = type_str(&mut app, ":can-i create nodes shop\n");
    let [Effect::CanIAsk { check, what }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((check.namespace.as_deref(), what.as_str()), (None, "nodes cluster-wide"));
    let effects = type_str(&mut app, ":can-i create pods/exec\n");
    let [Effect::CanIAsk { check, .. }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!(check.resource_name(), "pods/exec");
}

#[test]
fn can_i_says_yes_or_no_in_the_exact_words() {
    let mut app = app();
    app.update(AppEvent::CanIAnswer {
        context: app.info.context.clone(),
        text: "no: you can't delete pods in shop".into(),
        level: FlashLevel::Warn,
    });
    assert_eq!(flashed(&app), "no: you can't delete pods in shop");
    assert_eq!(app.flash.as_ref().unwrap().level, FlashLevel::Warn);
}

#[test]
fn can_i_with_an_unknown_resource_or_verb_says_so_and_opens_nothing() {
    let mut app = app();
    let before = app.views.len();
    assert!(type_str(&mut app, ":can-i delete frobnicators\n").is_empty());
    assert_eq!(flashed(&app), "unknown resource \"frobnicators\"");
    assert!(app.flash.as_ref().unwrap().is_error());
    assert!(type_str(&mut app, ":can-i yeet! pods\n").is_empty());
    assert!(flashed(&app).starts_with("\"yeet!\" isn't a verb"), "{}", flashed(&app));
    assert_eq!(app.views.len(), before);
}

#[test]
fn can_i_without_a_table_to_ask_about_says_what_to_type() {
    let mut app = app();
    type_str(&mut app, ":config\n");
    assert!(type_str(&mut app, ":can-i\n").is_empty());
    assert!(flashed(&app).contains(":can-i <verb> <resource>"), "{}", flashed(&app));
}

#[test]
fn can_i_works_in_read_only_mode_it_changes_nothing() {
    let mut app = App::new(FakeCluster::info(), "shop".into(), true);
    app.start();
    let effects = type_str(&mut app, ":can-i\n");
    assert!(matches!(effects[..], [Effect::CanI { .. }]), "{effects:?}");
    let effects = type_str(&mut app, ":can-i delete pods\n");
    assert!(matches!(effects[..], [Effect::CanIAsk { .. }]), "{effects:?}");
    assert!(!app.flash.as_ref().is_some_and(|f| f.text.contains("read-only")));
}

#[test]
fn an_edit_carries_argo_cds_applications_when_the_cluster_serves_them() {
    let mut app = argo_cd_app(":deploy shop\n");
    set_rows(&mut app, vec![tracked_row("web", "guestbook")]);
    let effects = type_str(&mut app, "e");
    let [Effect::Edit(t, Some(apps))] = &effects[..] else { panic!("{effects:?}") };
    assert!(t.name == "web" && apps.is("argoproj.io", "applications"));
    // From the YAML view too.
    type_str(&mut app, "y");
    let effects = type_str(&mut app, "e");
    assert!(matches!(&effects[..], [Effect::Edit(t, Some(_))] if t.name == "web"), "{effects:?}");
    // Without Argo CD, nothing to look up.
    let mut plain = self::app();
    type_str(&mut plain, ":deploy shop\n");
    set_rows(&mut plain, vec![tracked_row("web", "guestbook")]);
    assert!(matches!(&type_str(&mut plain, "e")[..], [Effect::Edit(_, None)]));
}

#[test]
fn can_i_accepts_rbac_verbs_beyond_the_tables() {
    let mut app = app();
    for verb in ["use", "bind", "escalate", "impersonate", "approve"] {
        let effects = type_str(&mut app, &format!(":can-i {verb} pods\n"));
        assert!(matches!(&effects[..], [Effect::CanIAsk { check, .. }] if check.verb == verb), "{verb}: {effects:?}");
    }
}

#[test]
fn a_can_i_answer_from_another_context_is_dropped() {
    let mut app = app();
    app.update(AppEvent::CanIAnswer {
        context: "elsewhere".into(),
        text: "yes: you can delete pods in shop".into(),
        level: FlashLevel::Info,
    });
    assert!(app.flash.is_none());
}

#[test]
fn e_in_the_can_i_view_edits_nothing_even_read_only() {
    for readonly in [false, true] {
        let mut app = App::new(FakeCluster::info(), "shop".into(), readonly);
        app.start();
        type_str(&mut app, ":can-i\n");
        app.flash = None;
        assert!(type_str(&mut app, "e").is_empty(), "readonly={readonly}");
        assert!(app.flash.is_none(), "{:?}", app.flash);
        assert!(matches!(app.top(), Some(View::Text(_))));
    }
}

#[test]
fn editing_a_pod_never_looks_up_argo_cd_but_a_configmap_does() {
    let mut app = app();
    let kinds = vec![argo_applications_kind()];
    app.registry = crate::model::registry::Registry::new(
        crate::model::registry::Registry::builtin().kinds().iter().cloned().chain(kinds).collect(),
    );
    let pod = ObjectRef {
        kind: app.registry.lookup("po").unwrap().clone(),
        namespace: Some("shop".into()),
        name: "p".into(),
    };
    let cm = ObjectRef {
        kind: app.registry.lookup("cm").unwrap().clone(),
        namespace: Some("shop".into()),
        name: "c".into(),
    };
    assert!(matches!(app.edit_effect(pod), Effect::Edit(_, None)));
    assert!(matches!(app.edit_effect(cm), Effect::Edit(_, Some(_))));
}

fn argo_applications_kind() -> ResourceKind {
    ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: "Application".into(),
        plural: "applications".into(),
        singular: "application".into(),
        short_names: vec![],
        namespaced: true,
        verbs: vec!["get".into(), "list".into(), "watch".into()],
    }
}

// ---- Xray ----

mod xray_view {
    use std::collections::BTreeSet;

    use super::*;
    use crate::model::xray::tests as fx;
    use crate::model::xray::{NodeKind, Objects};
    use crate::xray_gather::{Gathered, XrayRequest, XrayRoot};
    use serde_json::json;

    /// An app whose cluster serves Rollouts and Applications.
    fn argo_app() -> App {
        let mut app = super::app();
        let mut kinds = Registry::builtin().kinds().to_vec();
        kinds.extend([argo_kind("Rollout", "rollouts"), argo_kind("Application", "applications")]);
        app.update(AppEvent::Discovered { kinds, fresh: true });
        app
    }

    fn crumbs(app: &App) -> String {
        app.views.iter().map(View::title).collect::<Vec<_>>().join(" › ")
    }

    fn xray(app: &App) -> &XrayView {
        match app.top() {
            Some(View::Xray(x)) => x,
            _ => panic!("no xray view on top"),
        }
    }

    /// `x` on row `name` of `:<plural> shop`: the view and its request.
    fn x_on(app: &mut App, plural: &str, name: &str) -> (ViewId, XrayRequest) {
        x_on_in(app, plural, "shop", name)
    }

    fn x_on_in(app: &mut App, plural: &str, ns: &str, name: &str) -> (ViewId, XrayRequest) {
        type_str(app, &format!(":{plural} {ns}\n"));
        set_rows(app, vec![row_with(name, ns, |_| {})]);
        let effects = type_str(app, "x");
        let [Effect::Xray { view, request, merge: false }] = &effects[..] else { panic!("{effects:?}") };
        (*view, (**request).clone())
    }

    fn arrive(app: &mut App, view: ViewId, objects: Objects, notes: &[&str]) {
        let namespaces = BTreeSet::from([Some("shop".to_owned())]);
        let g = Gathered { objects, notes: notes.iter().map(|n| n.to_string()).collect(), namespaces };
        app.update(AppEvent::Xrayed { view, merge: false, result: Ok(Box::new(g)) });
    }

    /// The labels of the lines shown, indented two spaces a level.
    fn shown(app: &App) -> Vec<String> {
        let x = xray(app);
        x.lines
            .iter()
            .map(|l| {
                let n = crate::model::xray::node(&x.roots, &l.node_path).unwrap();
                format!("{}{}", "  ".repeat(l.depth), n.label)
            })
            .collect()
    }

    /// Moves the cursor to the line labelled `label`.
    fn select(app: &mut App, label: &str) {
        let at = shown(app).iter().position(|l| l.trim() == label).unwrap_or_else(|| panic!("{:?}", shown(app)));
        let Some(View::Xray(x)) = app.views.last_mut() else { panic!() };
        x.selected = at;
    }

    fn flash(app: &App) -> String {
        app.flash.as_ref().map(|f| f.text.clone()).unwrap_or_default()
    }

    /// A Rollout's tree, shown.
    fn rollout_tree() -> (App, ViewId) {
        let mut app = argo_app();
        let (view, _) = x_on(&mut app, "rollouts", "web");
        arrive(&mut app, view, fx::rollout_objects(), &[]);
        (app, view)
    }

    #[test]
    fn x_on_each_supported_kind_opens_its_tree() {
        for plural in [
            "deployments",
            "statefulsets",
            "daemonsets",
            "replicasets",
            "rollouts",
            "jobs",
            "cronjobs",
            "pods",
            "services",
            "applications",
            "secrets",
            "configmaps",
            "persistentvolumeclaims",
            "serviceaccounts",
        ] {
            let mut app = argo_app();
            let (view, request) = x_on(&mut app, plural, "web");
            let XrayRoot::Object(r) = &request.root else { panic!("{request:?}") };
            assert_eq!(
                (r.kind.plural.as_str(), r.namespace.as_deref(), r.name.as_str()),
                (plural, Some("shop"), "web")
            );
            assert!(request.apps.is_empty() && request.skip.is_empty());
            assert!(request.kinds.kinds.iter().any(|k| k.is("argoproj.io", "rollouts")), "served kinds go along");
            let x = xray(&app);
            assert!(x.loading && x.id == view);
            assert_eq!(crumbs(&app), format!("{plural}(shop) › web › xray"));
        }
    }

    #[test]
    fn x_does_nothing_on_kinds_it_does_not_know_or_in_other_views() {
        let mut app = argo_app();
        type_str(&mut app, ":no\n");
        set_rows(&mut app, vec![row_with("node-a", "", |_| {})]);
        assert!(type_str(&mut app, "x").is_empty());
        assert!(matches!(app.top(), Some(View::Table(_))));
        // A container table: not a resource table.
        type_str(&mut app, ":po shop\n");
        set_rows(&mut app, vec![row_with("web-1", "shop", |r| r.containers = vec!["app".into()].into())]);
        type_str(&mut app, "\n");
        set_rows(&mut app, vec![row_with("app", "shop", |_| {})]);
        assert!(type_str(&mut app, "x").is_empty());
    }

    #[test]
    fn xray_command_opens_a_forest() {
        let mut app = argo_app();
        let effects = type_str(&mut app, ":xray rollouts apps\n");
        let [Effect::Xray { request, .. }] = &effects[..] else { panic!("{effects:?}") };
        let XrayRoot::Forest { kind, namespace } = &request.root else { panic!() };
        assert_eq!((kind.plural.as_str(), namespace.as_deref()), ("rollouts", Some("apps")));
        assert_eq!(xray(&app).title(), "rollouts(apps) › xray");
        // The current namespace, all, a short name.
        let effects = type_str(&mut app, ":xray po\n");
        let [Effect::Xray { request, .. }] = &effects[..] else { panic!("{effects:?}") };
        assert!(matches!(&request.root, XrayRoot::Forest { namespace: Some(ns), .. } if ns == "default"));
        let effects = type_str(&mut app, ":xray cm all\n");
        let [Effect::Xray { request, .. }] = &effects[..] else { panic!("{effects:?}") };
        assert!(matches!(&request.root, XrayRoot::Forest { kind, namespace: None } if kind.plural == "configmaps"));
        assert_eq!(xray(&app).title(), "configmaps(all) › xray");
    }

    #[test]
    fn xray_command_refuses_what_it_cannot_show() {
        let mut app = argo_app();
        let views = app.views.len();
        assert!(type_str(&mut app, ":xray nodes\n").is_empty());
        assert!(flash(&app).contains("xray"), "{}", flash(&app));
        assert!(type_str(&mut app, ":xray nosuch\n").is_empty());
        assert!(type_str(&mut app, ":xray\n").is_empty());
        assert!(flash(&app).starts_with("usage: :xray"), "{}", flash(&app));
        assert_eq!(app.views.len(), views);
    }

    #[test]
    fn the_tree_shows_and_esc_goes_back() {
        let (mut app, _) = rollout_tree();
        let x = xray(&app);
        assert!(!x.loading);
        assert_eq!(
            shown(&app)[..4],
            ["Rollout web", "  Service web", "  ReplicaSet web-aaa111 (stable)", "    Service web-stable"]
        );
        assert_eq!(shown(&app).last().unwrap(), "  2 old ReplicaSets", "folded");
        let effects = app.update(key(KeyCode::Esc));
        assert!(matches!(effects[..], [Effect::Unwatch(_)]));
        assert!(matches!(app.top(), Some(View::Table(_))));
    }

    #[test]
    fn space_folds_and_unfolds() {
        let (mut app, _) = rollout_tree();
        select(&mut app, "2 old ReplicaSets");
        assert!(type_str(&mut app, " ").is_empty(), "nothing to fetch");
        assert_eq!(shown(&app).last().unwrap(), "    ReplicaSet web-ddd444 (old)");
        select(&mut app, "ReplicaSet web-aaa111 (stable)");
        let before = shown(&app).len();
        type_str(&mut app, " ");
        assert_eq!(shown(&app).len(), before - 10, "its Service, and three pods with a container and an account each");
        assert_eq!(shown(&app)[xray(&app).selected], "  ReplicaSet web-aaa111 (stable)", "the cursor stays");
    }

    #[test]
    fn r_fetches_again_and_keeps_what_was_folded() {
        let (mut app, view) = rollout_tree();
        select(&mut app, "ReplicaSet web-bbb222 (canary)");
        type_str(&mut app, " ");
        let folded = shown(&app);
        let effects = type_str(&mut app, "r");
        let [Effect::Xray { view: v, merge: false, request }] = &effects[..] else { panic!("{effects:?}") };
        assert_eq!(*v, view);
        assert!(request.skip.is_empty(), "everything again");
        assert!(xray(&app).loading);
        arrive(&mut app, view, fx::rollout_objects(), &[]);
        assert_eq!(shown(&app), folded);
        assert_eq!(shown(&app)[xray(&app).selected].trim(), "ReplicaSet web-bbb222 (canary)");
    }

    #[test]
    fn slash_filters_keeping_ancestors_and_esc_clears_it() {
        let (mut app, _) = rollout_tree();
        type_str(&mut app, "/canary\n");
        assert_eq!(
            shown(&app),
            ["Rollout web", "  ReplicaSet web-bbb222 (canary)", "    Service web-canary"],
            "matches and their ancestors"
        );
        app.update(key(KeyCode::Esc));
        assert!(xray(&app).filter.is_empty());
        assert!(matches!(app.top(), Some(View::Xray(_))), "esc cleared the filter first");
    }

    #[test]
    fn ctrl_z_shows_faults_only() {
        let mut app = argo_app();
        let (view, _) = x_on(&mut app, "deployments", "web");
        let l = json!({"app": "web"});
        let objs = Objects::default()
            .with("apps", "Deployment", vec![fx::deployment("web", 2, fx::pod_spec(json!([fx::container("app")])))])
            .with(
                "apps",
                "ReplicaSet",
                vec![fx::rs(
                    "web-1",
                    ("Deployment", "web"),
                    ("deployment.kubernetes.io/revision", "3"),
                    l.clone(),
                    2,
                    1,
                )],
            )
            .with(
                "",
                "Pod",
                vec![
                    fx::simple_pod("web-1-a", Some(("ReplicaSet", "web-1")), l.clone()),
                    fx::pod(
                        "web-1-b",
                        Some(("ReplicaSet", "web-1")),
                        l.clone(),
                        fx::pod_spec(json!([fx::container("app")])),
                        fx::crashing("app"),
                    ),
                ],
            );
        arrive(&mut app, view, objs, &[]);
        app.update(ctrl('z'));
        assert_eq!(
            shown(&app),
            ["Deployment web", "  ReplicaSet web-1 (current)", "    Pod web-1-b", "      Container app"],
            "the crashing pod and its ancestors"
        );
        app.update(key(KeyCode::Esc));
        assert!(!xray(&app).faults);
    }

    #[test]
    fn keys_on_object_nodes_open_as_elsewhere() {
        let (mut app, view) = rollout_tree();
        // A workload: fetched, then opened as from its row (its pods).
        select(&mut app, "ReplicaSet web-aaa111 (stable)");
        let effects = type_str(&mut app, "\n");
        let [Effect::FetchManaged { view: v, target, then: ManagedAction::Enter }] = &effects[..] else {
            panic!("{effects:?}")
        };
        assert_eq!((*v, target.kind.plural.as_str(), target.name.as_str()), (view, "replicasets", "web-aaa111"));
        let effects = type_str(&mut app, "X");
        assert!(matches!(&effects[..], [Effect::Explain { target, .. }] if target.name == "web-aaa111"));
        app.update(key(KeyCode::Esc));
        let effects = type_str(&mut app, "d");
        assert!(
            matches!(&effects[..], [Effect::Fetch { what: TextKind::Describe, target, .. }] if target.name == "web-aaa111")
        );
        app.update(key(KeyCode::Esc));
        let effects = type_str(&mut app, "y");
        assert!(matches!(&effects[..], [Effect::Fetch { what: TextKind::Yaml { reveal: false }, .. }]));
        app.update(key(KeyCode::Esc));
        assert!(type_str(&mut app, "l").is_empty());
        assert_eq!(flash(&app), "logs are for pods and containers");
        // A pod: its logs as from its row.
        select(&mut app, "Pod web-bbb222-y1");
        let effects = type_str(&mut app, "l");
        assert!(
            matches!(&effects[..], [Effect::FetchManaged { then: ManagedAction::Logs, target, .. }] if target.kind.plural == "pods")
        );
        // A container: its logs.
        select(&mut app, "Container app");
        let effects = type_str(&mut app, "l");
        let [Effect::Logs { target, .. }] = &effects[..] else { panic!("{effects:?}") };
        assert_eq!((target.namespace.as_str(), target.container.as_deref()), ("shop", Some("app")));
        assert!(matches!(app.top(), Some(View::Logs(_))));
        app.update(key(KeyCode::Esc));
        // A note: nothing.
        select(&mut app, "2 old ReplicaSets");
        assert!(type_str(&mut app, "\n").is_empty());
        assert_eq!(flash(&app), "nothing to open here");
    }

    #[test]
    fn xray_has_no_write_keys() {
        let (mut app, _) = rollout_tree();
        select(&mut app, "Rollout web");
        for k in ["e", "s", "a", "p", "t", "u", "R"] {
            assert!(type_str(&mut app, k).is_empty(), "{k}");
        }
        assert!(app.update(ctrl('d')).is_empty());
        assert!(app.overlay.is_none());
        assert!(matches!(app.top(), Some(View::Xray(_))));
    }

    /// An app of apps: `parent` in argocd manages the Rollout and `child`.
    fn app_of_apps() -> (App, ViewId, Objects) {
        let mut app = argo_app();
        let (view, _) = x_on_in(&mut app, "applications", "argocd", "parent");
        let parent = fx::application(
            "parent",
            json!({"server": "https://kubernetes.default.svc"}),
            json!([
                fx::res("argoproj.io", "Rollout", "shop", "web", "Healthy"),
                fx::res("argoproj.io", "Application", "argocd", "child", "Healthy")
            ]),
        );
        let objs = fx::rollout_objects().with("argoproj.io", "Application", vec![parent]);
        arrive(&mut app, view, objs.clone(), &[]);
        (app, view, objs)
    }

    #[test]
    fn space_on_a_child_app_fetches_its_resources_once() {
        let (mut app, view, _) = app_of_apps();
        assert!(shown(&app).contains(&"  Application argocd/child".to_owned()));
        select(&mut app, "Application argocd/child");
        let effects = type_str(&mut app, " ");
        let [Effect::Xray { view: v, merge: true, request }] = &effects[..] else { panic!("{effects:?}") };
        assert_eq!(*v, view);
        assert_eq!(request.apps.iter().map(|a| a.name.as_str()).collect::<Vec<_>>(), ["child"]);
        assert_eq!(request.skip, BTreeSet::from([Some("shop".to_owned())]), "what's fetched isn't again");
        assert!(xray(&app).loading);
        let child = fx::application(
            "child",
            json!({"server": "https://kubernetes.default.svc"}),
            json!([fx::res("", "Service", "billing", "api", "Healthy")]),
        );
        let more = Objects::default().with("argoproj.io", "Application", vec![child]);
        let g = Gathered { objects: more, notes: Vec::new(), namespaces: BTreeSet::from([Some("billing".to_owned())]) };
        app.update(AppEvent::Xrayed { view, merge: true, result: Ok(Box::new(g)) });
        let lines = shown(&app);
        let at = lines.iter().position(|l| l == "  Application argocd/child").unwrap();
        assert_eq!(lines[at + 1], "    Service billing/api", "opened, with what was fetched");
        assert!(xray(&app).fetched.contains(&Some("billing".to_owned())));
        assert!(shown(&app).contains(&"  Rollout shop/web".to_owned()), "merged, not replaced");
        // Folded and opened again: nothing more to fetch.
        type_str(&mut app, " ");
        assert!(type_str(&mut app, " ").is_empty());
        // `r` fetches the child app's again too.
        let effects = type_str(&mut app, "r");
        let [Effect::Xray { merge: false, request, .. }] = &effects[..] else { panic!("{effects:?}") };
        assert_eq!(request.apps.len(), 1);
    }

    #[test]
    fn enter_on_an_app_node_opens_its_resources_and_a_remote_apps_resources_open_nothing() {
        let (mut app, _, _) = app_of_apps();
        select(&mut app, "Application argocd/child");
        let effects = type_str(&mut app, "\n");
        assert!(matches!(&effects[..], [Effect::Watch { .. }]), "{effects:?}");
        assert_eq!(top_table(&app).title(), "child");
        app.update(key(KeyCode::Esc));
        // An app on another cluster: its resources aren't these.
        let mut app = argo_app();
        let (view, _) = x_on_in(&mut app, "applications", "argocd", "remote");
        let remote = fx::application(
            "remote",
            json!({"server": "https://prod.example.com"}),
            json!([fx::res("argoproj.io", "Rollout", "shop", "web", "Healthy")]),
        );
        arrive(&mut app, view, fx::rollout_objects().with("argoproj.io", "Application", vec![remote]), &[]);
        select(&mut app, "Rollout shop/web");
        for k in ["\n", "y", "d", "X", "l"] {
            assert!(type_str(&mut app, k).is_empty(), "{k}");
            assert_eq!(flash(&app), "nothing to open here");
        }
    }

    /// Review Focus 4 at the view: a refused kind is a note on top; the
    /// tree is still there.
    #[test]
    fn a_refused_kind_is_a_warning_line_above_the_tree() {
        let mut app = argo_app();
        let (view, _) = x_on(&mut app, "secrets", "api-key");
        let objs =
            Objects::default().with("apps", "Deployment", vec![fx::deployment("idle", 0, fx::uses_secret("api-key"))]);
        arrive(&mut app, view, objs, &["can't list rollouts: forbidden"]);
        assert_eq!(shown(&app), ["can't list rollouts: forbidden", "Secret api-key", "  Deployment idle"]);
        let x = xray(&app);
        assert_eq!(x.roots[0].health, Health::Warn);
        assert!(matches!(x.roots[0].kind, NodeKind::Note(_)));
    }

    #[test]
    fn a_failed_fetch_shows_its_error() {
        let mut app = argo_app();
        let (view, _) = x_on(&mut app, "applications", "gone");
        app.update(AppEvent::Xrayed { view, merge: false, result: Err("Application/gone: not found".into()) });
        let x = xray(&app);
        assert_eq!(x.error.as_deref(), Some("Application/gone: not found"));
        assert!(!x.loading && x.lines.is_empty());
    }

    #[test]
    fn xray_is_allowed_read_only() {
        let mut app = readonly_app();
        type_str(&mut app, ":deploy shop\n");
        set_rows(&mut app, vec![row_with("web", "shop", |_| {})]);
        assert!(matches!(&type_str(&mut app, "x")[..], [Effect::Xray { .. }]));
    }

    #[test]
    fn a_workload_fetched_from_the_tree_opens_its_pods() {
        let (mut app, view) = rollout_tree();
        select(&mut app, "ReplicaSet web-bbb222 (canary)");
        let effects = type_str(&mut app, "\n");
        let [Effect::FetchManaged { target, then, .. }] = &effects[..] else { panic!("{effects:?}") };
        let row = Row {
            name: "web-bbb222".into(),
            namespace: "shop".into(),
            selector: Some("app=web".into()),
            ..Row::default()
        };
        let effects =
            app.update(AppEvent::ManagedFetched { view, target: target.clone(), then: *then, row: Ok(Box::new(row)) });
        assert!(matches!(&effects[..], [Effect::Watch { kind, .. }] if kind.plural == "pods"), "{effects:?}");
        assert_eq!(crumbs(&app), "rollouts(shop) › web › xray › pods(shop) replicaset/web-bbb222");
    }

    /// An app of apps with two children, both folded.
    fn two_children() -> (App, ViewId) {
        let mut app = argo_app();
        let (view, _) = x_on_in(&mut app, "applications", "argocd", "parent");
        let parent = fx::application(
            "parent",
            json!({"server": "https://kubernetes.default.svc"}),
            json!([
                fx::res("argoproj.io", "Application", "argocd", "child", "Healthy"),
                fx::res("argoproj.io", "Application", "argocd", "child2", "Healthy")
            ]),
        );
        arrive(&mut app, view, Objects::default().with("argoproj.io", "Application", vec![parent]), &[]);
        (app, view)
    }

    #[test]
    fn opening_a_second_child_app_while_one_is_fetched_fetches_everything_once() {
        let (mut app, _) = two_children();
        select(&mut app, "Application argocd/child");
        let effects = type_str(&mut app, " ");
        assert!(matches!(&effects[..], [Effect::Xray { merge: true, .. }]));
        select(&mut app, "Application argocd/child2");
        let effects = type_str(&mut app, " ");
        let [Effect::Xray { merge: false, request, .. }] = &effects[..] else { panic!("{effects:?}") };
        let names: Vec<&str> = request.apps.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["child", "child2"], "a new fetch stops the running one: both again");
        assert!(request.skip.is_empty());
    }

    #[test]
    fn opening_a_child_app_during_a_refresh_is_no_stale_merge() {
        let (mut app, _) = two_children();
        type_str(&mut app, "r");
        select(&mut app, "Application argocd/child");
        let effects = type_str(&mut app, " ");
        let [Effect::Xray { merge: false, request, .. }] = &effects[..] else { panic!("{effects:?}") };
        assert_eq!(request.apps.len(), 1);
    }

    /// `:applications argocd` showing `a`, its resources opened.
    fn resources(a: kube::core::DynamicObject) -> App {
        let mut app = argo_app();
        type_str(&mut app, ":applications argocd\n");
        watched(&mut app, &a, true);
        type_str(&mut app, "\n");
        watched(&mut app, &a, true);
        app
    }

    fn one(group: &str, kind: &str, ns: &str, name: &str, health: &str) -> kube::core::DynamicObject {
        fx::application(
            "shop",
            json!({"server": "https://kubernetes.default.svc"}),
            json!([fx::res(group, kind, ns, name, health)]),
        )
    }

    #[test]
    fn x_on_an_apps_resource_opens_its_tree() {
        let mut app = resources(one("argoproj.io", "Rollout", "shop", "web", "Healthy"));
        let effects = type_str(&mut app, "x");
        let [Effect::Xray { request, .. }] = &effects[..] else { panic!("{effects:?} {}", flash(&app)) };
        assert!(matches!(&request.root, XrayRoot::Object(r) if r.kind.plural == "rollouts" && r.name == "web"));
        assert_eq!(crumbs(&app), "applications(argocd) › shop › web › xray");
        // A child app: its own tree.
        let mut app = resources(one("argoproj.io", "Application", "argocd", "child", "Healthy"));
        let effects = type_str(&mut app, "x");
        assert!(matches!(&effects[..], [Effect::Xray { request, .. }]
            if matches!(&request.root, XrayRoot::Object(r) if r.kind.plural == "applications" && r.name == "child")));
    }

    #[test]
    fn x_on_an_apps_resource_that_cannot_be_drawn_says_why() {
        let mut app = resources(one("networking.k8s.io", "Ingress", "shop", "web", "Healthy"));
        assert!(type_str(&mut app, "x").is_empty());
        assert_eq!(flash(&app), "xray doesn't draw ingresses");
        let mut app = resources(one("apps", "Deployment", "shop", "gone", "Missing"));
        assert!(type_str(&mut app, "x").is_empty());
        assert_eq!(flash(&app), "Deployment/gone doesn't exist yet");
        let mut remote = one("apps", "Deployment", "shop", "web", "Healthy");
        remote.data["spec"]["destination"] = json!({"server": "https://prod.example.com:6443"});
        let mut app = resources(remote);
        assert!(type_str(&mut app, "x").is_empty());
        assert_eq!(flash(&app), "Deployment/web is in cluster https://prod.example.com:6443, not this one");
        assert!(matches!(app.top(), Some(View::Table(_))));
    }
}

// ---- Helm inspector (m, n, v, D on a release's revision) ------------------------

const HELM_SECRET: &str = "s3cr3t-value";

/// Release web's revisions 3, 2 and 1, newest first, as the history's
/// feed sends them: records in Secrets (`secret`) or ConfigMaps.
fn helm_revisions(secret: bool) -> Vec<RowRef> {
    [3, 2, 1]
        .into_iter()
        .map(|v: i64| {
            Arc::new(Row {
                key: v.to_string(),
                namespace: "shop".into(),
                name: v.to_string(),
                cells: vec![v.to_string(), "-".into(), "superseded".into(), "web-1.0.0".into(), "1".into(), "-".into()]
                    .into(),
                record: Some(Box::new(helm::RecordRef { secret, name: format!("sh.helm.release.v1.web.v{v}") })),
                ..Row::default()
            })
        })
        .collect()
}

/// `:helm`, enter on web: its history, three revisions.
fn helm_history(readonly: bool, secret: bool) -> App {
    let mut app = workloads("pods", &[], readonly);
    type_str(&mut app, ":helm\n");
    rows_arrive(&mut app, helm_rows(), true);
    type_str(&mut app, "j\n");
    rows_arrive(&mut app, helm_revisions(secret), true);
    app
}

/// Web's `revision`, as decoding its record gives it: the secret in the
/// user's values, the manifest's Secret and the notes.
fn release_detail(revision: i64, tag: &str) -> helm::ReleaseDetail {
    use base64::Engine;
    let release = serde_json::json!({
        "name": "web", "namespace": "shop", "version": revision,
        "info": {"status": "deployed", "notes": format!("Password: {HELM_SECRET}")},
        "chart": {"values": {"image": {"repository": "nginx", "tag": "1.0"}, "password": ""}},
        "config": {"image": {"tag": tag}, "password": HELM_SECRET},
        "manifest": format!(
            "---\napiVersion: v1\nkind: Secret\nmetadata:\n  name: db\n  namespace: shop\nstringData:\n  password: {HELM_SECRET}\n\
             ---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: web\n  namespace: shop\ndata:\n  tag: \"{tag}\"\n"
        ),
    });
    let record: kube::core::DynamicObject = serde_json::from_value(serde_json::json!({
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": format!("sh.helm.release.v1.web.v{revision}"), "namespace": "shop",
            "labels": {"owner": "helm", "name": "web", "version": revision.to_string(), "status": "deployed"}},
        "data": {"release": base64::engine::general_purpose::STANDARD.encode(release.to_string())},
    }))
    .unwrap();
    helm::decode_detail(&record).unwrap()
}

/// The view and the records a `FetchRelease` asks for, as `kind/name`.
fn release_fetch(effects: &[Effect]) -> (ViewId, Vec<String>) {
    let [Effect::FetchRelease { view, records }] = effects else { panic!("{effects:?}") };
    for r in records {
        assert_eq!(r.namespace.as_deref(), Some("shop"));
    }
    (*view, records.iter().map(|r| format!("{}/{}", r.kind.plural, r.name)).collect())
}

fn helm_doc(app: &App) -> String {
    text_view(app).lines.join("\n")
}

#[test]
fn m_n_and_v_open_the_selected_revisions_documents_masked() {
    let docs = [
        ("m", "manifest: web rev 3", "  password: ••••"),
        ("n", "notes: web rev 3", "Password: ••••"),
        ("v", "values: web rev 3 (user)", "password: ••••"),
    ];
    for (k, title, masked) in docs {
        for readonly in [false, true] {
            let mut app = helm_history(readonly, true);
            let (view, records) = release_fetch(&type_str(&mut app, k));
            assert_eq!(records, ["secrets/sh.helm.release.v1.web.v3"], "{k}");
            assert!(text_view(&app).loading);
            assert_eq!(text_view(&app).title(), title, "titled while it loads");
            app.update(AppEvent::Release { view, details: Ok(vec![release_detail(3, "1.1")]) });
            let t = text_view(&app);
            assert!(!t.loading);
            assert_eq!(t.title(), title);
            assert_eq!(crumbs(&app).last().unwrap(), title);
            assert!(helm_doc(&app).contains(masked), "{k}: {}", helm_doc(&app));
            assert!(!helm_doc(&app).contains(HELM_SECRET), "{k}: {}", helm_doc(&app));
            // A document: / searches, w wraps; nothing to edit.
            assert!(type_str(&mut app, "e").is_empty());
            type_str(&mut app, "w");
            assert!(text_view(&app).wrap);
            app.update(key(KeyCode::Esc));
            assert!(matches!(top_table(&app).mode, TableMode::ReleaseHistory { .. }), "{k}");
        }
    }
    // On another revision: that one's.
    let mut app = helm_history(false, true);
    type_str(&mut app, "j");
    assert_eq!(release_fetch(&type_str(&mut app, "m")).1, ["secrets/sh.helm.release.v1.web.v2"]);
}

#[test]
fn a_configmap_stored_release_is_read_from_its_configmaps() {
    let mut app = helm_history(false, false);
    let (view, records) = release_fetch(&type_str(&mut app, "v"));
    assert_eq!(records, ["configmaps/sh.helm.release.v1.web.v3"]);
    app.update(AppEvent::Release { view, details: Ok(vec![release_detail(3, "1.1")]) });
    assert!(helm_doc(&app).contains("password: ••••"));
    app.update(key(KeyCode::Esc));
    let (_, records) = release_fetch(&type_str(&mut app, "D"));
    assert_eq!(records, ["configmaps/sh.helm.release.v1.web.v2", "configmaps/sh.helm.release.v1.web.v3"]);
}

#[test]
fn x_reveals_after_asking_x_again_masks_and_leaving_masks() {
    let mut app = helm_history(false, true);
    let (view, _) = release_fetch(&type_str(&mut app, "v"));
    app.update(AppEvent::Release { view, details: Ok(vec![release_detail(3, "1.1")]) });
    assert!(type_str(&mut app, "x").is_empty());
    let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("asks first") };
    assert!(!c.lines.join(" ").contains(HELM_SECRET));
    assert!(confirm_yes(&mut app).is_empty(), "nothing fetched: it is here");
    assert!(helm_doc(&app).contains(&format!("password: {HELM_SECRET}")), "{}", helm_doc(&app));
    assert_eq!(text_view(&app).title(), "values: web rev 3 (user)", "the title never shows a value");
    assert!(app.flash.as_ref().is_none_or(|f| !f.text.contains(HELM_SECRET)));
    // x again: masked, without asking.
    assert!(type_str(&mut app, "x").is_empty());
    assert!(app.overlay.is_none());
    assert!(!helm_doc(&app).contains(HELM_SECRET));
    // Revealed, then left for another view: masked when back.
    type_str(&mut app, "x");
    confirm_yes(&mut app);
    assert!(helm_doc(&app).contains(HELM_SECRET));
    type_str(&mut app, ":whatsnew\n");
    assert!(!matches!(app.top(), Some(View::Text(t)) if t.helm.is_some()));
    for v in &app.views {
        if let View::Text(t) = v {
            assert!(!t.lines.join("\n").contains(HELM_SECRET), "{}", t.title());
        }
    }
    app.update(key(KeyCode::Esc));
    assert_eq!(text_view(&app).title(), "values: web rev 3 (user)");
    assert!(!helm_doc(&app).contains(HELM_SECRET));
    // Closed: the revision is gone with its view.
    app.update(key(KeyCode::Esc));
    assert!(app.views.iter().all(|v| !matches!(v, View::Text(_))));
}

#[test]
fn a_toggles_user_and_computed_values_and_only_there() {
    let mut app = helm_history(false, true);
    let (view, _) = release_fetch(&type_str(&mut app, "v"));
    app.update(AppEvent::Release { view, details: Ok(vec![release_detail(3, "1.1")]) });
    assert!(!helm_doc(&app).contains("repository"));
    assert!(type_str(&mut app, "a").is_empty(), "nothing fetched");
    assert_eq!(text_view(&app).title(), "values: web rev 3 (computed)");
    assert!(helm_doc(&app).contains("repository: nginx"), "{}", helm_doc(&app));
    assert!(!helm_doc(&app).contains(HELM_SECRET));
    // Revealed, both stay as they were set.
    type_str(&mut app, "x");
    confirm_yes(&mut app);
    assert!(helm_doc(&app).contains("repository: nginx"), "{}", helm_doc(&app));
    type_str(&mut app, "a");
    assert_eq!(text_view(&app).title(), "values: web rev 3 (user)");
    assert!(helm_doc(&app).contains(HELM_SECRET));
    assert!(!helm_doc(&app).contains("repository"));
    // Elsewhere a says what it is for.
    app.update(key(KeyCode::Esc));
    let (view, _) = release_fetch(&type_str(&mut app, "m"));
    app.update(AppEvent::Release { view, details: Ok(vec![release_detail(3, "1.1")]) });
    let before = helm_doc(&app);
    assert!(type_str(&mut app, "a").is_empty());
    assert_eq!(flashed(&app), "a works in values only: the user's values, or computed with the chart's");
    assert_eq!(helm_doc(&app), before);
}

#[test]
fn r_reads_the_records_again_keeping_what_is_shown_how() {
    let mut app = helm_history(false, true);
    type_str(&mut app, "j");
    let (view, records) = release_fetch(&type_str(&mut app, "D"));
    let details = || Ok(vec![release_detail(1, "1.0"), release_detail(2, "1.1")]);
    // The previous revision first.
    assert_eq!(records, ["secrets/sh.helm.release.v1.web.v1", "secrets/sh.helm.release.v1.web.v2"]);
    app.update(AppEvent::Release { view, details: details() });
    type_str(&mut app, "x");
    confirm_yes(&mut app);
    let (again, records2) = release_fetch(&type_str(&mut app, "r"));
    assert_eq!((again, &records2), (view, &records));
    assert!(text_view(&app).loading);
    app.update(AppEvent::Release { view, details: details() });
    assert!(!text_view(&app).loading);
    assert!(helm_doc(&app).contains("+ image.tag: 1.1"), "still revealed: {}", helm_doc(&app));
    // A failed read says why, and keeps nothing.
    type_str(&mut app, "r");
    app.update(AppEvent::Release { view, details: Err("timed out".into()) });
    assert_eq!(text_view(&app).error.as_deref(), Some("timed out"));
    assert!(text_view(&app).helm.as_ref().unwrap().details.is_empty());
}

#[test]
fn d_compares_with_the_previous_revision_masked() {
    for readonly in [false, true] {
        let mut app = helm_history(readonly, true);
        let (view, records) = release_fetch(&type_str(&mut app, "D"));
        assert_eq!(records, ["secrets/sh.helm.release.v1.web.v2", "secrets/sh.helm.release.v1.web.v3"]);
        assert_eq!(text_view(&app).title(), "compare: web rev 2 → 3");
        app.update(AppEvent::Release { view, details: Ok(vec![release_detail(2, "1.0"), release_detail(3, "1.1")]) });
        let doc = helm_doc(&app);
        assert!(doc.starts_with("Values (user)\n  - image.tag: 1.0\n  + image.tag: 1.1"), "{doc}");
        assert!(doc.contains("ConfigMap shop/web"), "{doc}");
        assert!(!doc.contains(HELM_SECRET), "{doc}");
        // a is for values.
        type_str(&mut app, "a");
        assert_eq!(text_view(&app).title(), "compare: web rev 2 → 3");
    }
}

#[test]
fn d_with_two_marked_revisions_compares_those_older_first() {
    let mut app = helm_history(false, true);
    // space marks and moves down: 3, then 1.
    type_str(&mut app, " j ");
    assert_eq!(top_table(&app).model.marked_count(), 2);
    let (_, records) = release_fetch(&type_str(&mut app, "D"));
    assert_eq!(records, ["secrets/sh.helm.release.v1.web.v1", "secrets/sh.helm.release.v1.web.v3"]);
    assert_eq!(text_view(&app).title(), "compare: web rev 1 → 3");
    app.update(key(KeyCode::Esc));
    // One, or three: not two to compare.
    for (marks, n) in [("k ", 3), ("g ", 1)] {
        if n == 1 {
            app.update(ctrl('\\'));
        }
        type_str(&mut app, marks);
        app.flash = None;
        assert!(type_str(&mut app, "D").is_empty());
        assert_eq!(flashed(&app), format!("space marks two revisions to compare: {n} marked"));
        assert_eq!(app.views.len(), 2);
    }
}

#[test]
fn d_on_the_first_revision_says_there_is_none_before_it() {
    let mut app = helm_history(false, true);
    type_str(&mut app, "G");
    assert!(type_str(&mut app, "D").is_empty());
    assert_eq!(flashed(&app), "web rev 1 has no earlier revision to compare it with (space marks two to compare).");
    assert_eq!(app.views.len(), 2);
    // m, n and v on it work.
    assert_eq!(release_fetch(&type_str(&mut app, "n")).1, ["secrets/sh.helm.release.v1.web.v1"]);
}

#[test]
fn a_revision_without_a_record_says_so() {
    let mut app = helm_history(false, true);
    rows_arrive(&mut app, three_revisions(), true);
    for k in ["m", "n", "v", "D"] {
        app.flash = None;
        assert!(type_str(&mut app, k).is_empty(), "{k}");
        assert_eq!(flashed(&app), "revision 3's record isn't known yet", "{k}");
    }
}

#[test]
fn d_on_two_marked_revisions_needs_only_their_records() {
    let mut app = helm_history(false, true);
    let mut rows = helm_revisions(true);
    Arc::make_mut(&mut rows[1]).record = None;
    rows_arrive(&mut app, rows, true);
    // 3 and 1 marked; the cursor on 2, whose record isn't known.
    type_str(&mut app, "g j ");
    type_str(&mut app, "k");
    assert_eq!(top_table(&app).model.selected().unwrap().name, "2");
    let (_, records) = release_fetch(&type_str(&mut app, "D"));
    assert_eq!(records, ["secrets/sh.helm.release.v1.web.v1", "secrets/sh.helm.release.v1.web.v3"]);
}

#[test]
fn a_config_edit_to_helm_values_applies_to_an_open_values_view() {
    let mut app = helm_history(false, true);
    let (view, _) = release_fetch(&type_str(&mut app, "v"));
    app.update(AppEvent::Release { view, details: Ok(vec![release_detail(3, "1.1")]) });
    assert!(helm_doc(&app).contains("tag: '1.1'") || helm_doc(&app).contains("tag: \"1.1\""), "{}", helm_doc(&app));
    app.reload_config(crate::config::parse("helm_values = \"all\"\n").unwrap().0, Vec::new(), false);
    assert!(helm_doc(&app).contains("tag: ••••"), "{}", helm_doc(&app));
    assert!(!helm_doc(&app).contains(HELM_SECRET));
}

// ---- Pulses ----

mod pulses_view {
    use super::*;
    use crate::model::pulses::{TileKind, TileState, headline};

    /// An app in `ns` (with `extra` kinds discovered) showing `:pulses`, and
    /// the effects of opening it.
    fn pulses_in(ns: &str, extra: Vec<ResourceKind>, readonly: bool) -> (App, Vec<Effect>) {
        let mut app = App::new(FakeCluster::info(), ns.into(), readonly);
        app.start();
        let mut kinds = Registry::builtin().kinds().to_vec();
        kinds.extend(extra);
        app.update(AppEvent::Discovered { kinds, fresh: true });
        let effects = type_str(&mut app, ":pulses\n");
        (app, effects)
    }

    fn pulses() -> (App, Vec<Effect>) {
        pulses_in("apps", Vec::new(), false)
    }

    fn view(app: &App) -> &PulsesView {
        match app.top() {
            Some(View::Pulses(p)) => p,
            other => panic!("no pulses on top: {:?}", other.map(View::title)),
        }
    }

    fn view_mut(app: &mut App) -> &mut PulsesView {
        match app.views.last_mut() {
            Some(View::Pulses(p)) => p,
            _ => panic!("no pulses on top"),
        }
    }

    /// The watches started: (id, plural, namespace, field selector).
    fn watches(effects: &[Effect]) -> Vec<(ViewId, String, Option<String>, Option<String>)> {
        effects
            .iter()
            .filter_map(|e| match e {
                Effect::Watch { view, kind, params, .. } => {
                    Some((*view, kind.plural.clone(), params.namespace.clone(), params.field_selector.clone()))
                }
                _ => None,
            })
            .collect()
    }

    fn unwatched(effects: &[Effect]) -> Vec<ViewId> {
        let mut ids: Vec<ViewId> =
            effects.iter().filter_map(|e| if let Effect::Unwatch(id) = e { Some(*id) } else { None }).collect();
        ids.sort_unstable();
        ids
    }

    /// Every watch id the view runs: its tiles' and its events'.
    fn tile_ids(app: &App) -> Vec<ViewId> {
        let p = view(app);
        let mut ids: Vec<ViewId> = p.tiles.iter().map(|t| t.watch).chain([p.events.watch]).collect();
        ids.sort_unstable();
        ids
    }

    fn tile_id(app: &App, kind: TileKind) -> ViewId {
        view(app).tiles.iter().find(|t| t.kind == kind).map(|t| t.watch).expect("tile")
    }

    fn kinds(app: &App) -> Vec<TileKind> {
        view(app).tiles.iter().map(|t| t.kind).collect()
    }

    fn state(app: &App, kind: TileKind) -> TileState {
        let p = view(app);
        p.states(app.now).into_iter().find(|(k, _)| *k == kind).map(|(_, s)| s).expect("tile")
    }

    fn rows_to(app: &mut App, id: ViewId, rows: Vec<RowRef>) {
        app.update(AppEvent::Rows { view: id, rows, relist: true, at: Instant::now() });
    }

    fn tile_rows(app: &mut App, kind: TileKind, rows: Vec<RowRef>) {
        let id = tile_id(app, kind);
        rows_to(app, id, rows);
    }

    fn pod(name: &str, health: Health) -> RowRef {
        row_with(name, "apps", |r| r.health = health)
    }

    /// A Warning event row in `apps`, as the events table projects it.
    fn warning_event(app: &App, reason: &str, object: &str, seen: i64) -> RowRef {
        let columns = view(app).events.model.columns.clone();
        let mut cells = vec![String::new(); columns.columns.len()];
        for (name, value) in [
            ("LAST SEEN", seen.to_string()),
            ("TYPE", "Warning".to_owned()),
            ("REASON", reason.to_owned()),
            ("OBJECT", object.to_owned()),
            ("MESSAGE", "Back-off restarting failed container".to_owned()),
        ] {
            let i = columns.columns.iter().position(|c| c.name == name).expect(name);
            cells[i] = value;
        }
        row_with(&format!("{reason}-{seen}"), "apps", |r| {
            r.cells = cells.into();
            r.health = Health::Warn;
        })
    }

    #[test]
    fn colon_pulses_and_pulse_open_in_the_current_scope() {
        let (app, _) = pulses();
        assert_eq!(view(&app).title(), "pulses(apps)");
        assert_eq!(view(&app).scope.as_deref(), Some("apps"));
        let mut app = super::app();
        type_str(&mut app, ":po all\n");
        type_str(&mut app, ":pulse\n");
        assert_eq!(view(&app).title(), "pulses(all)");
        assert_eq!(view(&app).scope, None);
        // On top of what was open: esc goes back to it.
        assert_eq!(app.views.len(), 2);
    }

    #[test]
    fn one_watch_per_tile_kind_and_one_for_warnings_never_secrets() {
        let (app, effects) = pulses();
        let w = watches(&effects);
        let plurals: Vec<&str> = w.iter().map(|(_, p, _, _)| p.as_str()).collect();
        assert_eq!(
            plurals,
            [
                "nodes",
                "pods",
                "deployments",
                "statefulsets",
                "daemonsets",
                "jobs",
                "cronjobs",
                "persistentvolumeclaims",
                "events"
            ]
        );
        assert!(!plurals.contains(&"secrets"));
        let mut ids: Vec<ViewId> = w.iter().map(|(id, ..)| *id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), w.len(), "a distinct id each");
        assert_eq!(ids, tile_ids(&app));
        assert!(!ids.contains(&view(&app).id), "the view's own id is not a watch");
        // Nodes cluster-wide, the rest in scope; events: warnings only.
        assert_eq!(w[0].2, None);
        assert!(w[1..].iter().all(|(_, _, ns, _)| ns.as_deref() == Some("apps")));
        assert_eq!(w[8].3.as_deref(), Some("type=Warning"));
        assert_eq!(
            kinds(&app),
            [
                TileKind::Nodes,
                TileKind::Pods,
                TileKind::Deployments,
                TileKind::StatefulSets,
                TileKind::DaemonSets,
                TileKind::Jobs,
                TileKind::CronJobs,
                TileKind::Pvcs
            ]
        );
        assert!(view(&app).states(app.now).iter().all(|(_, s)| *s == TileState::Loading));
    }

    #[test]
    fn argo_tiles_only_when_their_crds_are_served() {
        let (app, effects) =
            pulses_in("apps", vec![argo_kind("Application", "applications"), argo_kind("Rollout", "rollouts")], false);
        assert_eq!(kinds(&app)[8..], [TileKind::ArgoApps, TileKind::Rollouts]);
        let plurals: Vec<String> = watches(&effects).into_iter().map(|(_, p, ..)| p).collect();
        assert!(plurals.contains(&"applications".to_owned()) && plurals.contains(&"rollouts".to_owned()));
        let (app, _) = pulses_in("apps", vec![argo_kind("Rollout", "rollouts")], false);
        assert_eq!(kinds(&app).last(), Some(&TileKind::Rollouts));
        assert!(!kinds(&app).contains(&TileKind::ArgoApps));
    }

    #[test]
    fn rows_for_a_tile_update_that_tile_alone() {
        let (mut app, _) = pulses();
        let pods = tile_id(&app, TileKind::Pods);
        rows_to(&mut app, pods, vec![pod("a", Health::Ok), pod("b", Health::Error)]);
        let TileState::Ready(t) = state(&app, TileKind::Pods) else { panic!() };
        assert_eq!((t.total, t.ok, t.error), (2, 1, 1));
        assert_eq!(state(&app, TileKind::Deployments), TileState::Loading);
        // An empty list is a tile of 0, not one still loading.
        tile_rows(&mut app, TileKind::Jobs, Vec::new());
        let TileState::Ready(t) = state(&app, TileKind::Jobs) else { panic!() };
        assert_eq!(t.total, 0);
    }

    #[test]
    fn a_forbidden_watch_makes_its_tile_forbidden_and_the_rest_still_count() {
        let (mut app, _) = pulses();
        let (nodes, pods) = (tile_id(&app, TileKind::Nodes), tile_id(&app, TileKind::Pods));
        app.update(AppEvent::WatchHealth { view: nodes, health: WatchHealth::Forbidden { message: "no".into() } });
        rows_to(&mut app, pods, vec![pod("a", Health::Error), pod("b", Health::Warn)]);
        assert_eq!(state(&app, TileKind::Nodes), TileState::Forbidden);
        let states = view(&app).states(app.now);
        assert_eq!(headline(&states).0, "1 failing · 1 progressing");
    }

    #[test]
    fn a_dropped_watch_keeps_its_rows_and_its_stale_state_for_drawing() {
        let (mut app, _) = pulses();
        let pods = tile_id(&app, TileKind::Pods);
        rows_to(&mut app, pods, vec![pod("a", Health::Ok)]);
        let health = WatchHealth::Reconnecting { since: 100, error: "eof".into(), unreachable: true };
        app.update(AppEvent::WatchHealth { view: pods, health: health.clone() });
        let tile = view(&app).tiles.iter().find(|t| t.kind == TileKind::Pods).unwrap();
        assert_eq!(tile.feed.health, health);
        let TileState::Ready(t) = state(&app, TileKind::Pods) else { panic!() };
        assert_eq!(t.total, 1);
    }

    #[test]
    fn columns_for_a_tile_replace_its_model() {
        let (mut app, _) = pulses_in("apps", vec![argo_kind("Application", "applications")], false);
        let apps = tile_id(&app, TileKind::ArgoApps);
        let columns = Arc::new(ColumnSet::for_kind(&argo_kind("Rollout", "rollouts")));
        app.update(AppEvent::Columns { view: apps, columns: columns.clone() });
        let tile = view(&app).tiles.iter().find(|t| t.kind == TileKind::ArgoApps).unwrap();
        assert!(Arc::ptr_eq(&tile.feed.model.columns, &columns));
    }

    #[test]
    fn arrows_and_hjkl_move_across_tiles_and_into_the_warnings() {
        let (mut app, _) = pulses();
        let now = app.now;
        let events = view(&app).events.watch;
        let rows =
            vec![warning_event(&app, "BackOff", "pod/web-1", now - 60), warning_event(&app, "Failed", "pod/x", now)];
        rows_to(&mut app, events, rows);
        view_mut(&mut app).per_row = 4;
        assert_eq!(view(&app).focus, PulseFocus::Tile(0));
        type_str(&mut app, "l");
        assert_eq!(view(&app).focus, PulseFocus::Tile(1));
        app.update(key(KeyCode::Right));
        assert_eq!(view(&app).focus, PulseFocus::Tile(2));
        type_str(&mut app, "h");
        assert_eq!(view(&app).focus, PulseFocus::Tile(1));
        type_str(&mut app, "j");
        assert_eq!(view(&app).focus, PulseFocus::Tile(5));
        // Past the last row of tiles: the warnings.
        type_str(&mut app, "j");
        assert_eq!(view(&app).focus, PulseFocus::Warning(0));
        app.update(key(KeyCode::Down));
        assert_eq!(view(&app).focus, PulseFocus::Warning(1));
        type_str(&mut app, "j");
        assert_eq!(view(&app).focus, PulseFocus::Warning(1), "stops at the last");
        type_str(&mut app, "kk");
        assert_eq!(view(&app).focus, PulseFocus::Tile(7), "up from the warnings: the last tile");
        type_str(&mut app, "k");
        assert_eq!(view(&app).focus, PulseFocus::Tile(3));
        type_str(&mut app, "hhhh");
        assert_eq!(view(&app).focus, PulseFocus::Tile(0), "stops at the first");
        type_str(&mut app, "G");
        assert_eq!(view(&app).focus, PulseFocus::Warning(1));
        type_str(&mut app, "g");
        assert_eq!(view(&app).focus, PulseFocus::Tile(0));
    }

    #[test]
    fn without_warnings_down_stops_on_the_tiles() {
        let (mut app, _) = pulses();
        view_mut(&mut app).per_row = 4;
        type_str(&mut app, "jjj");
        assert_eq!(view(&app).focus, PulseFocus::Tile(4));
        // A short last row: down from above its end lands on its last tile.
        view_mut(&mut app).per_row = 3;
        view_mut(&mut app).focus = PulseFocus::Tile(5);
        type_str(&mut app, "j");
        assert_eq!(view(&app).focus, PulseFocus::Tile(7));
    }

    #[test]
    fn enter_on_a_tile_opens_its_table_in_scope_with_faults_on_iff_it_has_faults() {
        let (mut app, _) = pulses();
        let pods = tile_id(&app, TileKind::Pods);
        rows_to(&mut app, pods, vec![pod("a", Health::Ok), pod("b", Health::Error)]);
        type_str(&mut app, "l");
        let effects = app.update(key(KeyCode::Enter));
        let w = watches(&effects);
        assert_eq!(w.len(), 1, "{effects:?}");
        assert_eq!((w[0].1.as_str(), w[0].2.as_deref()), ("pods", Some("apps")));
        assert_eq!(top_table(&app).title(), "pods(apps)");
        assert!(top_table(&app).model.faults_only());
        // Back: the pulses again, still watching.
        while !matches!(top(&app), View::Pulses(_)) {
            app.update(key(KeyCode::Esc));
        }
        // A clean tile: faults off.
        rows_to(&mut app, pods, vec![pod("a", Health::Ok), pod("c", Health::Done)]);
        app.update(key(KeyCode::Enter));
        assert_eq!(top_table(&app).kind.plural, "pods");
        assert!(!top_table(&app).model.faults_only());
    }

    #[test]
    fn enter_on_the_nodes_tile_opens_nodes_cluster_wide() {
        let (mut app, _) = pulses();
        let effects = app.update(key(KeyCode::Enter));
        let w = watches(&effects);
        assert_eq!((w[0].1.as_str(), w[0].2.as_deref()), ("nodes", None));
        assert!(!top_table(&app).model.faults_only(), "still loading: nothing to filter to");
    }

    #[test]
    fn enter_on_a_warning_opens_its_object() {
        let (mut app, _) = pulses();
        let now = app.now;
        let events = view(&app).events.watch;
        let rows = vec![warning_event(&app, "BackOff", "pod/web-1", now - 30)];
        rows_to(&mut app, events, rows);
        view_mut(&mut app).focus = PulseFocus::Warning(0);
        let effects = app.update(key(KeyCode::Enter));
        let w = watches(&effects);
        assert_eq!((w[0].1.as_str(), w[0].2.as_deref()), ("pods", Some("apps")), "{effects:?}");
        let t = top_table(&app);
        assert_eq!(t.model.filter().map(|f| f.raw.as_str()), Some("^web\\-1$"));
        // An object of a kind the cluster doesn't serve: said so.
        let (mut app, _) = pulses();
        let events = view(&app).events.watch;
        let rows = vec![warning_event(&app, "Odd", "widget/w", now)];
        rows_to(&mut app, events, rows);
        view_mut(&mut app).focus = PulseFocus::Warning(0);
        assert!(app.update(key(KeyCode::Enter)).is_empty());
        assert!(matches!(top(&app), View::Pulses(_)));
        assert!(app.flash.is_some());
    }

    #[test]
    fn esc_stops_every_tile_watch() {
        let (mut app, _) = pulses();
        let ids = tile_ids(&app);
        let effects = app.update(key(KeyCode::Esc));
        assert_eq!(unwatched(&effects), ids);
        assert_eq!(top_table(&app).title(), "pods(apps)");
    }

    #[test]
    fn another_command_stops_every_tile_watch() {
        let (mut app, _) = pulses();
        let ids = tile_ids(&app);
        let effects = type_str(&mut app, ":deploy\n");
        let stopped = unwatched(&effects);
        assert!(ids.iter().all(|id| stopped.contains(id)), "{stopped:?} vs {ids:?}");
        assert_eq!(stopped.len(), ids.len() + 1, "the tiles' and the pods table's below");
    }

    #[test]
    fn a_context_switch_reopens_pulses_on_the_new_context_with_fresh_tiles() {
        let (mut app, _) = pulses();
        let old = tile_ids(&app);
        tile_rows(&mut app, TileKind::Pods, vec![pod("a", Health::Error)]);
        let other = ClusterInfo { context: "kind-other".into(), namespace: "infra".into(), ..FakeCluster::info() };
        let effects = app.update(AppEvent::ContextSwitched {
            info: other,
            contexts: Vec::new(),
            settings: Box::default(),
            remembered: Remembered::default(),
        });
        let stopped = unwatched(&effects);
        assert!(old.iter().all(|id| stopped.contains(id)), "{stopped:?}");
        assert_eq!(view(&app).title(), "pulses(infra)");
        let new = tile_ids(&app);
        assert!(new.iter().all(|id| *id > *old.iter().max().unwrap()), "{new:?} vs {old:?}");
        let started: Vec<ViewId> = watches(&effects).into_iter().map(|(id, ..)| id).collect();
        assert!(new.iter().all(|id| started.contains(id)));
        assert_eq!(state(&app, TileKind::Pods), TileState::Loading, "no counts from the old cluster");
        // esc: the new context's start view below.
        app.update(key(KeyCode::Esc));
        assert_eq!(top_table(&app).title(), "pods(infra)");
    }

    #[test]
    fn late_rows_for_a_closed_tile_are_dropped() {
        let (mut app, _) = pulses();
        let pods = tile_id(&app, TileKind::Pods);
        app.update(key(KeyCode::Esc));
        rows_to(&mut app, pods, vec![pod("ghost", Health::Error)]);
        app.update(AppEvent::WatchHealth { view: pods, health: WatchHealth::Live });
        app.update(AppEvent::Columns {
            view: pods,
            columns: Arc::new(ColumnSet::for_kind(&argo_kind("Rollout", "rollouts"))),
        });
        let generation = app.usage_generation;
        app.update(AppEvent::Usage { view: pods, generation, rows: Ok(Vec::new()) });
        assert_eq!(top_table(&app).model.len(), 0);
    }

    #[test]
    fn readonly_opens_it_and_no_write_key_does_anything() {
        let (mut app, _) = pulses_in("apps", Vec::new(), true);
        assert_eq!(view(&app).title(), "pulses(apps)");
        tile_rows(&mut app, TileKind::Pods, vec![pod("a", Health::Error)]);
        type_str(&mut app, "l");
        for k in [ctrl('d'), ctrl('k'), ctrl('l'), ctrl('p')] {
            assert!(app.update(k).is_empty());
        }
        for s in ["e", "s", "u", "t", "R", "a", "p", "x", "X", "y", "d", " ", "F", "D", "/"] {
            assert!(type_str(&mut app, s).is_empty(), "{s}");
            assert!(matches!(top(&app), View::Pulses(_)), "{s}");
            assert!(app.prompt.is_none(), "{s}");
        }
        assert!(app.overlay.is_none());
    }

    #[test]
    fn r_reads_every_tile_again() {
        let (mut app, _) = pulses();
        let old = tile_ids(&app);
        tile_rows(&mut app, TileKind::Pods, vec![pod("a", Health::Ok)]);
        let effects = type_str(&mut app, "r");
        assert_eq!(unwatched(&effects), old);
        let new = tile_ids(&app);
        let mut started: Vec<ViewId> = watches(&effects).into_iter().map(|(id, ..)| id).collect();
        started.sort_unstable();
        assert_eq!(started, new);
        assert!(new.iter().all(|id| !old.contains(id)), "fresh ids: a late answer can't land");
        assert!(view(&app).states(app.now).iter().all(|(_, s)| *s == TileState::Loading));
    }

    #[test]
    fn question_mark_opens_help() {
        let (mut app, _) = pulses();
        type_str(&mut app, "?");
        assert_eq!(app.overlay, Some(Overlay::Help));
    }

    #[test]
    fn node_usage_is_polled_for_the_nodes_tile_and_reaches_it() {
        let (mut app, _) = pulses_in("apps", metrics_kinds()[Registry::builtin().kinds().len()..].to_vec(), false);
        assert!(app.registry.has_metrics());
        let nodes = tile_id(&app, TileKind::Nodes);
        let node = row_with("n1", "", |r| r.allocatable = Some((1000, 1 << 30)));
        let loaded = app.update(AppEvent::Rows { view: nodes, rows: vec![node], relist: true, at: Instant::now() });
        let p = polls(&loaded);
        assert_eq!(p.iter().map(|p| (p.0, p.1, p.2)).collect::<Vec<_>>(), vec![(nodes, UsageKind::Nodes, None)]);
        let generation = p[0].3;
        app.update(AppEvent::Usage { view: nodes, generation, rows: Ok(vec![usage("", "n1", 500, 512)]) });
        let TileState::Ready(t) = state(&app, TileKind::Nodes) else { panic!() };
        assert_eq!(t.usage.map(|u| (u.cpu_pct, u.mem_pct)), Some((50, 50)));
        // Every 15 s after, as the tables.
        let t0 = app.clock.unwrap();
        assert!(polls(&app.update(AppEvent::Tick(t0 + Duration::from_secs(1)))).is_empty());
        let again = app.update(AppEvent::Tick(t0 + USAGE_EVERY));
        assert_eq!(polls(&again).iter().map(|p| p.0).collect::<Vec<_>>(), vec![nodes]);
    }

    #[test]
    fn without_a_nodes_tile_nothing_polls() {
        let (mut app, _) = pulses_in("apps", metrics_kinds()[Registry::builtin().kinds().len()..].to_vec(), false);
        let nodes = tile_id(&app, TileKind::Nodes);
        app.update(AppEvent::WatchHealth { view: nodes, health: WatchHealth::Forbidden { message: "no".into() } });
        let t0 = Instant::now();
        assert!(polls(&app.update(AppEvent::Tick(t0))).is_empty(), "nodes not loaded: no poll");
    }

    fn warning_in(app: &App, ns: &str, object: &str, seen: i64) -> RowRef {
        let mut r = (*warning_event(app, "BackOff", object, seen)).clone();
        r.namespace = ns.into();
        r.key = format!("{ns}/{seen}");
        Arc::new(r)
    }

    #[test]
    fn warnings_of_same_named_objects_in_two_namespaces_stay_apart_and_open_their_own() {
        let mut app = super::app();
        type_str(&mut app, ":po all\n");
        type_str(&mut app, ":pulses\n");
        let now = app.now;
        let events = view(&app).events.watch;
        let rows = vec![warning_in(&app, "a", "pod/web-1", now - 10), warning_in(&app, "b", "pod/web-1", now - 20)];
        rows_to(&mut app, events, rows);
        let w = view(&app).warnings(now);
        assert_eq!(w.iter().map(|w| w.namespace.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        for (i, ns) in ["a", "b"].into_iter().enumerate() {
            view_mut(&mut app).focus = PulseFocus::Warning(i);
            let effects = app.update(key(KeyCode::Enter));
            assert_eq!(watches(&effects)[0].2.as_deref(), Some(ns));
            while !matches!(top(&app), View::Pulses(_)) {
                app.update(key(KeyCode::Esc));
            }
        }
    }

    #[test]
    fn enter_on_a_warning_past_the_list_opens_the_last() {
        let (mut app, _) = pulses();
        let now = app.now;
        let events = view(&app).events.watch;
        let rows = vec![warning_event(&app, "BackOff", "pod/web-1", now - 30)];
        rows_to(&mut app, events, rows);
        view_mut(&mut app).focus = PulseFocus::Warning(5);
        let effects = app.update(key(KeyCode::Enter));
        assert_eq!(watches(&effects)[0].1, "pods", "{effects:?}");
    }

    fn switch(app: &mut App) -> Vec<Effect> {
        let other = ClusterInfo { context: "kind-other".into(), namespace: "infra".into(), ..FakeCluster::info() };
        app.update(AppEvent::ContextSwitched {
            info: other,
            contexts: Vec::new(),
            settings: Box::default(),
            remembered: Remembered::default(),
        })
    }

    #[test]
    fn discovery_after_a_context_switch_adds_the_tiles_it_finds() {
        let (mut app, _) = pulses();
        switch(&mut app);
        assert!(!kinds(&app).contains(&TileKind::ArgoApps), "the builtin registry before discovery");
        view_mut(&mut app).focus = PulseFocus::Tile(1);
        let mut kinds_found = Registry::builtin().kinds().to_vec();
        kinds_found.extend([argo_kind("Application", "applications"), argo_kind("Rollout", "rollouts")]);
        let effects = app.update(AppEvent::Discovered { kinds: kinds_found.clone(), fresh: true });
        assert_eq!(kinds(&app)[8..], [TileKind::ArgoApps, TileKind::Rollouts]);
        let w = watches(&effects);
        let started: Vec<(ViewId, &str)> = w.iter().map(|(id, p, ..)| (*id, p.as_str())).collect();
        assert_eq!(
            started,
            [(tile_id(&app, TileKind::ArgoApps), "applications"), (tile_id(&app, TileKind::Rollouts), "rollouts")]
        );
        assert_eq!(w[0].2, None, "Argo CD apps by destination: across namespaces");
        assert_eq!(w[1].2.as_deref(), Some("infra"));
        assert_eq!(view(&app).focus, PulseFocus::Tile(1), "the focus stays on its tile");
        // Discovered again, the same: nothing new.
        let effects = app.update(AppEvent::Discovered { kinds: kinds_found, fresh: true });
        assert!(watches(&effects).is_empty());
        // Argo gone: its tiles stop.
        let (apps, rollouts) = (tile_id(&app, TileKind::ArgoApps), tile_id(&app, TileKind::Rollouts));
        let effects = app.update(AppEvent::Discovered { kinds: Registry::builtin().kinds().to_vec(), fresh: true });
        assert_eq!(unwatched(&effects), [apps, rollouts]);
        assert_eq!(kinds(&app).len(), 8);
    }

    #[test]
    fn a_context_picked_from_ctx_over_pulses_reopens_pulses() {
        let (mut app, _) = pulses();
        app.contexts = FakeCluster::new().contexts_list();
        type_str(&mut app, ":ctx\n");
        assert_eq!(top_table(&app).title(), "contexts");
        let effects = switch(&mut app);
        assert_eq!(view(&app).title(), "pulses(infra)");
        assert!(watches(&effects).iter().any(|(_, p, ..)| p == "events"));
    }

    #[test]
    fn colon_pulses_on_pulses_reads_again_instead_of_opening_another() {
        let (mut app, _) = pulses();
        let (old, depth) = (tile_ids(&app), app.views.len());
        let effects = type_str(&mut app, ":pulses\n");
        assert_eq!(app.views.len(), depth);
        assert_eq!(unwatched(&effects), old);
        let mut started: Vec<ViewId> = watches(&effects).into_iter().map(|(id, ..)| id).collect();
        started.sort_unstable();
        assert_eq!(started, tile_ids(&app));
    }

    #[test]
    fn colon_pulses_with_a_namespace_scopes_the_app_and_opens_there() {
        let mut app = App::new(FakeCluster::info(), "default".into(), false);
        app.start();
        app.update(AppEvent::Discovered { kinds: Registry::builtin().kinds().to_vec(), fresh: true });
        let effects = type_str(&mut app, ":pulses apps\n");
        assert_eq!(view(&app).title(), "pulses(apps)");
        assert_eq!(app.namespace.as_deref(), Some("apps"));
        let w = watches(&effects);
        assert!(
            !w.is_empty() && w.iter().all(|(_, kind, ns, _)| kind == "nodes" || ns.as_deref() == Some("apps")),
            "{w:?}"
        );
    }

    #[test]
    fn colon_pulses_with_a_namespace_on_pulses_rescopes_in_place() {
        let (mut app, _) = pulses();
        let (old, depth) = (tile_ids(&app), app.views.len());
        let effects = type_str(&mut app, ":pulses all\n");
        assert_eq!(app.views.len(), depth);
        assert_eq!(view(&app).title(), "pulses(all)");
        assert_eq!(app.namespace, None);
        assert_eq!(unwatched(&effects), old);
        let w = watches(&effects);
        assert!(!w.is_empty() && w.iter().all(|(_, _, ns, _)| ns.is_none()), "{w:?}");
        let mut started: Vec<ViewId> = w.into_iter().map(|(id, ..)| id).collect();
        started.sort_unstable();
        assert_eq!(started, tile_ids(&app));
    }

    #[test]
    fn colon_pulses_with_an_unknown_namespace_warns_as_a_kind_does() {
        let (mut app, _) = pulses();
        ns_listed(&mut app, &["kube-system", "shop"]);
        type_str(&mut app, ":pulses kube\n");
        assert_eq!(app.flash.as_ref().unwrap().text, "\"kube\" isn't a known namespace — did you mean kube-system?");
        assert_eq!(view(&app).title(), "pulses(kube)");
    }

    // ---- scope ----

    fn with_argo(ns: &str) -> App {
        let (mut app, _) = pulses_in(ns, vec![argo_kind("Application", "applications")], false);
        app.favorites = vec!["apps".into(), "shop".into()];
        app
    }

    fn argo_tile(app: &App) -> &PulseTile {
        view(app).tiles.iter().find(|t| t.kind == TileKind::ArgoApps).expect("argo tile")
    }

    /// An Argo CD Application in `argocd` deploying into `dest`.
    fn argo_app(name: &str, dest: &str, health: Health) -> RowRef {
        row_with(name, "argocd", |r| {
            r.destination = Some(dest.into());
            r.health = health;
        })
    }

    #[test]
    fn a_digit_rescopes_pulses_in_place() {
        let mut app = with_argo("apps");
        let old = tile_ids(&app);
        let old_pods = tile_id(&app, TileKind::Pods);
        tile_rows(&mut app, TileKind::Pods, vec![pod("a", Health::Ok)]);
        type_str(&mut app, "l");
        let depth = app.views.len();
        let effects = type_str(&mut app, "2");
        assert_eq!(app.views.len(), depth, "in place");
        assert_eq!(unwatched(&effects), old, "every old tile and the events stopped");
        assert_eq!(view(&app).title(), "pulses(shop)");
        assert_eq!(app.namespace.as_deref(), Some("shop"), "the app's scope, as a table switch makes it");
        let new = tile_ids(&app);
        assert!(new.iter().all(|id| !old.contains(id)), "new ids: {new:?} vs {old:?}");
        let w = watches(&effects);
        let mut started: Vec<ViewId> = w.iter().map(|(id, ..)| *id).collect();
        started.sort_unstable();
        assert_eq!(started, new);
        let scoped: Vec<_> = w.iter().filter(|(_, p, ..)| p != "nodes" && p != "applications").collect();
        assert!(scoped.iter().all(|(_, _, ns, _)| ns.as_deref() == Some("shop")), "{w:?}");
        assert_eq!(view(&app).focus, PulseFocus::Tile(1), "focus kept on the pods tile");
        assert_eq!(view(&app).tiles[1].kind, TileKind::Pods);
        assert_eq!(state(&app, TileKind::Pods), TileState::Loading, "loads again");
        // A late answer to the old pods watch lands nowhere.
        rows_to(&mut app, old_pods, vec![pod("ghost", Health::Error)]);
        assert_eq!(state(&app, TileKind::Pods), TileState::Loading);
        // The same namespace again: nothing to do.
        assert!(type_str(&mut app, "2").is_empty());
        // A key with no favorite: nothing.
        assert!(type_str(&mut app, "7").is_empty());
        assert_eq!(view(&app).title(), "pulses(shop)");
        // 0: all namespaces.
        let old = tile_ids(&app);
        let effects = type_str(&mut app, "0");
        assert_eq!(unwatched(&effects), old);
        assert_eq!(view(&app).title(), "pulses(all)");
        assert_eq!(app.namespace, None);
        assert!(watches(&effects).iter().all(|(_, _, ns, _)| ns.is_none()));
    }

    #[test]
    fn the_argo_tile_counts_apps_by_destination_in_a_namespace_scope() {
        let mut app = with_argo("apps");
        let w = watches(&type_str(&mut app, "r"));
        let apps: Vec<_> = w.iter().filter(|(_, p, ..)| p == "applications").collect();
        assert_eq!(apps.len(), 1);
        assert_eq!(apps[0].2, None, "Applications watched in every namespace");
        assert_eq!(argo_tile(&app).title(), "Argo CD apps → apps");
        let rows = vec![
            argo_app("web", "apps", Health::Ok),
            argo_app("api", "apps", Health::Warn),
            argo_app("infra", "kube-system", Health::Error),
        ];
        tile_rows(&mut app, TileKind::ArgoApps, rows.clone());
        let TileState::Ready(t) = state(&app, TileKind::ArgoApps) else { panic!() };
        assert_eq!((t.total, t.ok, t.warn, t.error), (2, 1, 1, 0));
        // The rest stay by their own namespace.
        assert!(w.iter().filter(|(_, p, ..)| p == "pods").all(|(_, _, ns, _)| ns.as_deref() == Some("apps")));
        // All namespaces: every app, the plain title.
        type_str(&mut app, "0");
        assert_eq!(argo_tile(&app).title(), "Argo CD apps");
        tile_rows(&mut app, TileKind::ArgoApps, rows);
        let TileState::Ready(t) = state(&app, TileKind::ArgoApps) else { panic!() };
        assert_eq!(t.total, 3);
    }

    #[test]
    fn no_extra_watch_in_the_all_scope() {
        let mut app = with_argo("apps");
        type_str(&mut app, "0");
        let w = watches(&type_str(&mut app, "r"));
        assert_eq!(w.len(), view(&app).tiles.len() + 1, "{w:?}");
        assert_eq!(w.iter().filter(|(_, p, ..)| p == "applications").count(), 1);
    }

    #[test]
    fn a_refused_cluster_wide_list_falls_back_to_the_scope_namespace() {
        let mut app = with_argo("apps");
        let wide = tile_id(&app, TileKind::ArgoApps);
        let forbidden = || WatchHealth::Forbidden { message: "no".into() };
        let effects = app.update(AppEvent::WatchHealth { view: wide, health: forbidden() });
        assert_eq!(unwatched(&effects), [wide]);
        let w = watches(&effects);
        assert_eq!(w.len(), 1, "{effects:?}");
        assert_eq!((w[0].1.as_str(), w[0].2.as_deref()), ("applications", Some("apps")));
        let narrow = tile_id(&app, TileKind::ArgoApps);
        assert_eq!(w[0].0, narrow);
        assert_ne!(narrow, wide);
        assert_eq!(state(&app, TileKind::ArgoApps), TileState::Loading);
        assert_eq!(argo_tile(&app).title(), "Argo CD apps", "its own namespace's apps, as before");
        // Late rows for the refused watch: dropped.
        rows_to(&mut app, wide, vec![argo_app("x", "apps", Health::Ok)]);
        assert_eq!(state(&app, TileKind::ArgoApps), TileState::Loading);
        // The apps in `apps`, whatever their destination.
        let rows = vec![row_with("local", "apps", |r| r.destination = Some("elsewhere".into()))];
        rows_to(&mut app, narrow, rows);
        let TileState::Ready(t) = state(&app, TileKind::ArgoApps) else { panic!() };
        assert_eq!(t.total, 1);
        // Refused too: no access, and no more tries.
        let effects = app.update(AppEvent::WatchHealth { view: narrow, health: forbidden() });
        assert!(watches(&effects).is_empty() && unwatched(&effects).is_empty(), "{effects:?}");
        assert_eq!(state(&app, TileKind::ArgoApps), TileState::Forbidden);
    }

    #[test]
    fn enter_on_the_argo_tile_opens_those_apps_across_namespaces() {
        let mut app = with_argo("apps");
        tile_rows(
            &mut app,
            TileKind::ArgoApps,
            vec![
                argo_app("web", "apps", Health::Ok),
                argo_app("api", "apps", Health::Warn),
                argo_app("infra", "kube-system", Health::Error),
            ],
        );
        let i = view(&app).tiles.iter().position(|t| t.kind == TileKind::ArgoApps).unwrap();
        view_mut(&mut app).focus = PulseFocus::Tile(i);
        let effects = app.update(key(KeyCode::Enter));
        let w = watches(&effects);
        assert_eq!((w[0].1.as_str(), w[0].2.as_deref()), ("applications", None), "{effects:?}");
        let t = top_table(&app);
        let filter = t.model.filter().map(|f| f.raw.clone()).unwrap();
        assert_eq!(filter, "^(api|web)$");
        assert!(t.model.faults_only(), "api progresses");
        // Healthy apps only: faults off.
        while !matches!(top(&app), View::Pulses(_)) {
            app.update(key(KeyCode::Esc));
        }
        tile_rows(&mut app, TileKind::ArgoApps, vec![argo_app("web", "apps", Health::Ok)]);
        app.update(key(KeyCode::Enter));
        let t = top_table(&app);
        assert_eq!(t.model.filter().map(|f| f.raw.as_str()), Some("^web$"));
        assert!(!t.model.faults_only());
        // In the all scope: as any tile, the table in that scope, unfiltered.
        while !matches!(top(&app), View::Pulses(_)) {
            app.update(key(KeyCode::Esc));
        }
        type_str(&mut app, "0");
        tile_rows(&mut app, TileKind::ArgoApps, vec![argo_app("web", "apps", Health::Ok)]);
        app.update(key(KeyCode::Enter));
        assert!(top_table(&app).model.filter().is_none());
        assert_eq!(top_table(&app).title(), "applications(all)");
    }

    fn focus_argo(app: &mut App) {
        let i = view(app).tiles.iter().position(|t| t.kind == TileKind::ArgoApps).unwrap();
        view_mut(app).focus = PulseFocus::Tile(i);
    }

    #[test]
    fn enter_on_the_argo_tile_filters_by_exact_name_alone() {
        let mut app = with_argo("apps");
        // An app named like the namespace it lives in.
        tile_rows(&mut app, TileKind::ArgoApps, vec![argo_app("argocd", "apps", Health::Ok)]);
        focus_argo(&mut app);
        app.update(key(KeyCode::Enter));
        assert_eq!(top_table(&app).model.filter().map(|f| f.raw.as_str()), Some("^argocd$"));
        let id = top_table(&app).id;
        let rows = vec![
            row_with("argocd", "argocd", |_| {}),
            row_with("other", "argocd", |_| {}),
            row_with("argocd-extra", "x", |_| {}),
            row_with("ARGOCD", "y", |_| {}),
        ];
        rows_to(&mut app, id, rows);
        let names = |app: &App| -> Vec<String> {
            let m = &top_table(app).model;
            (0..m.len()).map(|i| format!("{}/{}", m.row(i).unwrap().namespace, m.row(i).unwrap().name)).collect()
        };
        assert_eq!(names(&app), ["argocd/argocd"], "not every app in the namespace `argocd`");
        // New columns keep it.
        let columns = Arc::new(ColumnSet::for_kind(&argo_kind("Application", "applications")));
        app.update(AppEvent::Columns { view: id, columns });
        rows_to(&mut app, id, vec![row_with("argocd", "argocd", |_| {}), row_with("other", "argocd", |_| {})]);
        assert_eq!(names(&app), ["argocd/argocd"]);
        // esc clears it, as any filter.
        app.update(key(KeyCode::Esc));
        assert!(top_table(&app).model.filter().is_none());
        assert_eq!(top_table(&app).model.len(), 2);
    }

    #[test]
    fn enter_on_the_argo_tile_while_loading_or_with_no_apps_does_nothing() {
        let mut app = with_argo("apps");
        focus_argo(&mut app);
        let effects = app.update(key(KeyCode::Enter));
        assert!(watches(&effects).is_empty(), "still loading: {effects:?}");
        assert!(matches!(top(&app), View::Pulses(_)));
        tile_rows(&mut app, TileKind::ArgoApps, vec![argo_app("infra", "kube-system", Health::Ok)]);
        assert!(watches(&app.update(key(KeyCode::Enter))).is_empty());
        assert!(matches!(top(&app), View::Pulses(_)));
        assert_eq!(app.flash.as_ref().unwrap().text, "no Argo CD apps deploy into apps");
    }
}

// ---- PVC browser ------------------------------------------------------------

use crate::model::pvc_browse::Placement;

const HELPER: &str = "k9s-rs-browse-data-0-abcde";

fn pvc_app() -> App {
    app_on(":pvc shop\n", "shop", "data-0")
}

fn plan(placement: Result<Placement, String>) -> AppEvent {
    AppEvent::PvcBrowsePlan {
        context: "kind-dev".into(),
        namespace: "shop".into(),
        pvc: "data-0".into(),
        placement,
        name: HELPER.into(),
    }
}

fn prepared(effects: &[Effect]) -> bool {
    matches!(effects, [Effect::PreparePvcBrowse { namespace, pvc }] if namespace == "shop" && pvc == "data-0")
}

#[test]
fn b_on_a_pvc_plans_then_confirms_then_browses() {
    let mut app = pvc_app();
    let effects = type_str(&mut app, "b");
    assert!(prepared(&effects), "{effects:?}");
    assert!(app.overlay.is_none(), "the plan comes first");
    app.update(plan(Ok(Placement::Node("n1".into()))));
    assert_eq!(
        confirm_lines(&app),
        ["Browse PVC shop/data-0? Starts pod k9s-rs-browse-data-0-abcde on n1 with image busybox:1.36, \
          volume read-only; deleted when you leave."]
    );
    assert_eq!(typed(&app).0, None);
    let effects = confirm_yes(&mut app);
    let [Effect::BrowsePvc { namespace, pvc, image, root, placement, name }] = &effects[..] else {
        panic!("{effects:?}")
    };
    assert_eq!(
        (namespace.as_str(), pvc.as_str(), image.as_str(), *root, placement, name.as_str()),
        ("shop", "data-0", "busybox:1.36", false, &Placement::Node("n1".into()), HELPER)
    );
}

#[test]
fn the_browse_confirm_starts_on_cancel_and_esc_does_nothing() {
    let mut app = pvc_app();
    type_str(&mut app, "b");
    app.update(plan(Ok(Placement::Any)));
    assert!(!typed(&app).2, "Cancel is the default");
    assert!(app.update(key(KeyCode::Enter)).is_empty());
    assert!(app.overlay.is_none());
    type_str(&mut app, "b");
    app.update(plan(Ok(Placement::Any)));
    assert!(app.update(key(KeyCode::Esc)).is_empty());
    assert!(app.overlay.is_none());
}

#[test]
fn the_browse_confirm_names_any_node_the_configured_image_and_root() {
    let mut app = pvc_app();
    let config = crate::config::parse(
        "pvc_browser_image = \"alpine:3.20\"\n[[context]]\nmatch = \"kind-*\"\npvc_browser_root = true\n",
    )
    .unwrap()
    .0;
    app.apply_settings(config.settings_for("kind-dev", false));
    type_str(&mut app, "b");
    app.update(plan(Ok(Placement::Any)));
    assert_eq!(
        confirm_lines(&app),
        ["Browse PVC shop/data-0? Starts pod k9s-rs-browse-data-0-abcde on any node with image alpine:3.20 as root, \
          volume read-only; deleted when you leave."]
    );
    let effects = confirm_yes(&mut app);
    assert!(
        matches!(&effects[..], [Effect::BrowsePvc { image, root: true, placement: Placement::Any, .. }]
            if image == "alpine:3.20"),
        "{effects:?}"
    );
}

#[test]
fn a_refused_plan_is_flashed_and_asks_nothing() {
    let mut app = pvc_app();
    type_str(&mut app, "b");
    let effects = app.update(plan(Err("data-0 is ReadWriteOncePod and in use by pod web-0".into())));
    assert!(effects.is_empty());
    assert!(app.overlay.is_none());
    let flash = app.flash.as_ref().unwrap();
    assert_eq!(
        (flash.text.as_str(), flash.level),
        ("data-0 is ReadWriteOncePod and in use by pod web-0", FlashLevel::Warn)
    );
}

#[test]
fn a_plan_from_another_context_or_while_busy_opens_nothing() {
    let mut app = pvc_app();
    type_str(&mut app, "b");
    let AppEvent::PvcBrowsePlan { namespace, pvc, placement, name, .. } = plan(Ok(Placement::Any)) else { panic!() };
    app.update(AppEvent::PvcBrowsePlan { context: "other".into(), namespace, pvc, placement, name });
    assert!(app.overlay.is_none());
    type_str(&mut app, "?");
    app.update(plan(Ok(Placement::Any)));
    assert!(matches!(app.overlay, Some(Overlay::Help)), "the help stays");
    assert_eq!(app.flash.as_ref().unwrap().text, "browse plan ready; press b again");
}

#[test]
fn readonly_refuses_browse_before_any_effect() {
    let mut app = readonly_app();
    type_str(&mut app, ":pvc shop\n");
    set_rows(&mut app, vec![row_with("data-0", "shop", |_| {})]);
    assert!(type_str(&mut app, "b").is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(app.flash.as_ref().unwrap().text, "read-only mode: changes are disabled");
}

#[test]
fn a_read_only_context_refuses_browse_and_a_late_plan() {
    let mut app = pvc_app();
    let config = crate::config::parse("[[context]]\nmatch = \"kind-*\"\nreadonly = true\n").unwrap().0;
    app.apply_settings(config.settings_for("kind-dev", false));
    assert!(type_str(&mut app, "b").is_empty());
    assert_eq!(app.flash.take().unwrap().text, "read-only mode: changes are disabled");
    // A plan asked before the context turned read-only opens nothing.
    app.update(plan(Ok(Placement::Any)));
    assert!(app.overlay.is_none());
    assert_eq!(app.flash.take().unwrap().text, "read-only mode: changes are disabled");
}

#[test]
fn a_browse_guardrail_refuses_before_any_effect_and_a_late_plan() {
    let mut app = guarded("prod", GuardRule::Deny, |g| g.actions = vec![GuardAction::Browse]);
    type_str(&mut app, ":pvc shop\n");
    set_rows(&mut app, vec![row_with("data-0", "shop", |_| {})]);
    assert!(type_str(&mut app, "b").is_empty());
    assert!(app.overlay.is_none());
    assert_eq!(app.flash.take().unwrap().text, "blocked by guardrail: never delete in prod");
    let AppEvent::PvcBrowsePlan { namespace, pvc, placement, name, .. } = plan(Ok(Placement::Any)) else { panic!() };
    app.update(AppEvent::PvcBrowsePlan { context: "prod".into(), namespace, pvc, placement, name });
    assert!(app.overlay.is_none());
    assert_eq!(app.flash.take().unwrap().text, "blocked by guardrail: never delete in prod");
}

/// RF 4: a rule naming only the namespace, or only some contexts, refuses
/// browse exactly as it refuses shell; outside it, both go ahead.
#[test]
fn namespace_only_and_context_only_guardrails_refuse_browse_as_they_refuse_shell() {
    type Shape = fn(&mut Guardrail);
    let namespace_only: Shape = |g| {
        g.contexts = Vec::new();
        g.namespaces = vec!["shop".into()];
    };
    let context_only: Shape = |_| {};
    let cases: [(&str, Shape, &str, &str, bool); 5] = [
        ("namespace only", namespace_only, "prod", "shop", true),
        ("namespace only", namespace_only, "kind-dev", "shop", true),
        ("namespace only", namespace_only, "kind-dev", "web", false),
        ("context only", context_only, "eu-prod-1", "web", true),
        ("context only", context_only, "kind-dev", "shop", false),
    ];
    for (what, shape, context, ns, refused) in cases {
        let mut app = guarded(context, GuardRule::Deny, shape);
        set_rows(&mut app, vec![row_with("web-1", ns, |r| r.containers = vec!["app".into()].into())]);
        let shell = type_str(&mut app, "s");
        type_str(&mut app, &format!(":pvc {ns}\n"));
        set_rows(&mut app, vec![row_with("data-0", ns, |_| {})]);
        let browse = type_str(&mut app, "b");
        assert_eq!(shell.is_empty(), refused, "{what} {context}/{ns}: shell {shell:?}");
        assert_eq!(browse.is_empty(), refused, "{what} {context}/{ns}: browse {browse:?}");
    }
}

#[test]
fn a_type_name_guardrail_asks_for_the_pvc_name_at_the_browse_confirm() {
    let mut app = guarded("prod", GuardRule::TypeName, |g| g.actions = vec![GuardAction::Browse]);
    type_str(&mut app, ":pvc shop\n");
    set_rows(&mut app, vec![row_with("data-0", "shop", |_| {})]);
    assert!(!type_str(&mut app, "b").is_empty(), "type-name: the plan still goes");
    let AppEvent::PvcBrowsePlan { namespace, pvc, placement, name, .. } = plan(Ok(Placement::Any)) else { panic!() };
    app.update(AppEvent::PvcBrowsePlan { context: "prod".into(), namespace, pvc, placement, name });
    assert_eq!(typed(&app).0.as_deref(), Some("data-0"));
    app.update(key(KeyCode::Right));
    assert!(app.update(key(KeyCode::Enter)).is_empty(), "nothing typed");
    type_str(&mut app, "data-0");
    let effects = app.update(key(KeyCode::Enter));
    assert!(matches!(&effects[..], [Effect::BrowsePvc { pvc, .. }] if pvc == "data-0"), "{effects:?}");
}

#[test]
fn b_on_other_rows_does_nothing() {
    for cmd in [":po shop\n", ":deploy shop\n", ":pv\n", ":sts shop\n"] {
        let mut app = app_on(cmd, "shop", "x");
        app.flash = None;
        assert!(type_str(&mut app, "b").is_empty(), "{cmd}");
        assert!(app.overlay.is_none(), "{cmd}");
        assert!(app.flash.is_none(), "{cmd}: {:?}", app.flash);
    }
    // Nor in read-only, where it isn't refused either: there is nothing to refuse.
    let mut app = readonly_app();
    set_rows(&mut app, vec![row_with("web-1", "shop", |_| {})]);
    assert!(type_str(&mut app, "b").is_empty());
    assert!(app.flash.is_none(), "{:?}", app.flash);
}

// ---- PVC browser: starting, the shell and cleanup ----------------------------

fn helper_started(context: &str, start: BrowseStart) -> AppEvent {
    AppEvent::PvcBrowseStarted {
        context: context.into(),
        namespace: "shop".into(),
        pvc: "data-0".into(),
        name: HELPER.into(),
        start,
    }
}

/// `b`, a plan and Browse: the helper is starting.
fn browsing() -> App {
    let mut app = pvc_app();
    type_str(&mut app, "b");
    app.update(plan(Ok(Placement::Any)));
    let effects = confirm_yes(&mut app);
    assert!(matches!(&effects[..], [Effect::BrowsePvc { .. }]), "{effects:?}");
    app
}

fn cancels(effects: &[Effect]) -> bool {
    effects.iter().any(|e| matches!(e, Effect::CancelPvcBrowse { .. }))
}

#[test]
fn esc_while_the_helper_starts_cancels_it_once() {
    let mut app = browsing();
    let effects = app.update(key(KeyCode::Esc));
    assert!(matches!(&effects[..], [Effect::CancelPvcBrowse { name }] if name == HELPER), "{effects:?}");
    assert!(!cancels(&app.update(key(KeyCode::Esc))), "the next esc is an esc again");
}

#[test]
fn esc_in_a_dialog_while_the_helper_starts_closes_the_dialog() {
    let mut app = browsing();
    app.update(key(KeyCode::Char('?')));
    assert!(app.overlay.is_some());
    assert!(!cancels(&app.update(key(KeyCode::Esc))));
    assert!(app.overlay.is_none());
    assert!(cancels(&app.update(key(KeyCode::Esc))));
}

#[test]
fn a_running_helper_opens_its_shell_and_esc_is_esc_again() {
    let mut app = browsing();
    let effects = app.update(helper_started("kind-dev", BrowseStart::Ready));
    let [effect @ Effect::PvcShell { namespace, pvc, name }] = &effects[..] else { panic!("{effects:?}") };
    assert_eq!((namespace.as_str(), pvc.as_str(), name.as_str()), ("shop", "data-0", HELPER));
    assert!(effect.takes_terminal());
    assert!(!cancels(&app.update(key(KeyCode::Esc))));
}

#[test]
fn a_start_that_ended_is_flashed_and_esc_is_esc_again() {
    let mut app = browsing();
    let why = "browse: ImagePullBackOff: Back-off pulling image \"nope:1\"; helper pod deleted";
    assert!(app.update(helper_started("kind-dev", BrowseStart::Over(Err(why.into())))).is_empty());
    let flash = app.flash.as_ref().unwrap();
    assert_eq!((flash.text.as_str(), flash.level), (why, FlashLevel::Error));
    assert!(!cancels(&app.update(key(KeyCode::Esc))));

    let mut app = browsing();
    app.update(key(KeyCode::Esc));
    app.update(helper_started("kind-dev", BrowseStart::Over(Ok("browse cancelled: helper pod deleted".into()))));
    let flash = app.flash.as_ref().unwrap();
    assert_eq!((flash.text.as_str(), flash.level), ("browse cancelled: helper pod deleted", FlashLevel::Info));
}

#[test]
fn a_helper_ready_on_a_context_since_left_is_deleted_not_opened() {
    let mut app = browsing();
    let effects = app.update(helper_started("prod", BrowseStart::Ready));
    assert!(matches!(&effects[..], [Effect::EndPvcBrowse { name, cancelled: false }] if name == HELPER), "{effects:?}");
}

#[test]
fn a_helper_ready_just_after_esc_is_deleted_not_opened() {
    let mut app = browsing();
    assert!(cancels(&app.update(key(KeyCode::Esc))));
    // The pod ran before the cancel reached it.
    let effects = app.update(helper_started("kind-dev", BrowseStart::Ready));
    assert!(matches!(&effects[..], [Effect::EndPvcBrowse { name, cancelled: true }] if name == HELPER), "{effects:?}");
    // Only that once: the next browse opens its shell.
    let mut app = browsing();
    app.update(key(KeyCode::Esc));
    app.update(helper_started("kind-dev", BrowseStart::Over(Ok("browse cancelled: helper pod deleted".into()))));
    type_str(&mut app, "b");
    app.update(plan(Ok(Placement::Any)));
    confirm_yes(&mut app);
    let effects = app.update(helper_started("kind-dev", BrowseStart::Ready));
    assert!(matches!(&effects[..], [Effect::PvcShell { .. }]), "{effects:?}");
}

mod kubeconfig_follow {
    use super::*;

    fn refused() -> AppEvent {
        let message = "ServiceError: client error (Connect): tcp connect error: Connection refused".into();
        AppEvent::ServerVersion(Err(VersionError { message, unreachable: true }))
    }

    fn follows(effects: &[Effect]) -> usize {
        effects.iter().filter(|e| matches!(e, Effect::FollowKubeconfig { context } if context == "kind-dev")).count()
    }

    #[test]
    fn the_second_failed_connect_reads_the_kubeconfig_again_then_at_most_every_5s() {
        let mut app = app();
        let t0 = Instant::now();
        app.update(AppEvent::Tick(t0));
        assert_eq!(follows(&app.update(refused())), 0, "a first failure alone isn't enough");
        assert_eq!(follows(&app.update(refused())), 1);
        // However many fail meanwhile: not again within 5 s.
        let mut more = 0;
        for s in 1..5 {
            app.update(AppEvent::Tick(t0 + Duration::from_secs(s)));
            more += follows(&app.update(refused()));
            more += follows(&app.update(refused()));
        }
        assert_eq!(more, 0);
        app.update(AppEvent::Tick(t0 + Duration::from_secs(5)));
        assert_eq!(follows(&app.update(refused())), 1);
        assert_eq!(follows(&app.update(refused())), 0);
    }

    #[test]
    fn refusals_and_plugin_failures_never_read_the_kubeconfig() {
        let mut app = app();
        let t0 = Instant::now();
        for s in 0..30 {
            app.update(AppEvent::Tick(t0 + Duration::from_secs(s * 5)));
            for message in ["Unauthorized (401)", "forbidden (403)", "aws: Token has expired and refresh failed"] {
                let effects = app
                    .update(AppEvent::ServerVersion(Err(VersionError { message: message.into(), unreachable: false })));
                assert_eq!(follows(&effects), 0, "{message}");
            }
        }
        // And they break a run of failed connects.
        app.update(refused());
        let auth = VersionError { message: "Unauthorized".into(), unreachable: false };
        app.update(AppEvent::ServerVersion(Err(auth)));
        assert_eq!(follows(&app.update(refused())), 0);
        // Nor while a plugin login is pending.
        let login = |after| ExecLogin {
            context: "kind-dev".into(),
            message: "expired".into(),
            interactive: true,
            after,
            sso: None,
        };
        app.exec_login = Some(login(crate::app::LoginAfter::Refresh));
        assert_eq!(follows(&app.update(refused())), 0);
    }

    #[test]
    fn a_login_offered_after_a_failed_follow_does_not_stop_later_follows() {
        let mut app = app();
        let t0 = Instant::now();
        app.update(AppEvent::Tick(t0));
        app.update(refused());
        assert_eq!(follows(&app.update(refused())), 1);
        app.update(AppEvent::ExecLoginNeeded {
            context: "kind-dev".into(),
            message: "aws: Token has expired and refresh failed".into(),
            interactive: true,
            after: crate::app::LoginAfter::Follow,
            sso: Some("aws sso login".into()),
        });
        assert!(app.exec_login.is_some());
        app.update(AppEvent::Tick(t0 + Duration::from_secs(5)));
        assert_eq!(follows(&app.update(refused())), 1, "the next change is still followed");
        // A failed login doesn't stop it either.
        app.update(AppEvent::LoggedIn {
            context: "kind-dev".into(),
            result: Err("aws sso login failed (exit 1)".into()),
        });
        app.update(AppEvent::Tick(t0 + Duration::from_secs(10)));
        assert_eq!(follows(&app.update(refused())), 1);
        // A reconnect (by a later follow) ends the login.
        let info = app.info.clone();
        app.update(AppEvent::Reconnected { info, contexts: Vec::new() });
        assert!(app.exec_login.is_none());
    }

    #[test]
    fn an_answer_ends_the_run_of_failures() {
        let mut app = app();
        app.update(AppEvent::Tick(Instant::now()));
        app.update(refused());
        app.update(AppEvent::ServerVersion(Ok("v1.35.0".into())));
        assert_eq!(follows(&app.update(refused())), 0);
    }

    #[test]
    fn a_watch_that_loses_the_server_asks_for_the_version_again_once() {
        let mut app = app();
        app.update(AppEvent::ServerVersion(Ok("v1.35.0".into())));
        let id = top_table(&app).id;
        let down = |error: &str, unreachable| AppEvent::WatchHealth {
            view: id,
            health: WatchHealth::Reconnecting { since: 0, error: error.into(), unreachable },
        };
        let asks = |e: &[Effect]| e.iter().filter(|e| matches!(e, Effect::FetchServerVersion)).count();
        assert_eq!(asks(&app.update(down("forbidden", false))), 0);
        assert_eq!(asks(&app.update(down("connection refused", true))), 1);
        assert_eq!(asks(&app.update(down("connection refused", true))), 0, "already asking");
        app.update(refused());
        assert_eq!(asks(&app.update(down("connection refused", true))), 0, "still asking");
        app.update(AppEvent::ServerVersion(Ok("v1.35.0".into())));
        assert_eq!(asks(&app.update(down("connection refused", true))), 1);
    }

    #[test]
    fn a_reconnect_keeps_the_views_scope_filter_and_marks() {
        let mut app = App::new(FakeCluster::info(), "shop".into(), false);
        app.start();
        let pods = top_table(&app).id;
        app.update(AppEvent::Rows { view: pods, rows: rows(&["a", "b", "c"]), relist: true, at: Instant::now() });
        type_str(&mut app, "/b\n");
        type_str(&mut app, " ");
        let marked = top_table(&app).model.marked_count();
        assert_eq!(marked, 1);
        let ids: Vec<ViewId> = app.views.iter().map(|v| v.id()).collect();
        app.update(AppEvent::Tick(Instant::now()));
        let down = WatchHealth::Reconnecting { since: 0, error: "connection refused".into(), unreachable: true };
        app.update(AppEvent::WatchHealth { view: pods, health: down });
        app.update(refused());
        app.update(refused());

        let info = ClusterInfo { server: "https://127.0.0.1:57049/".into(), ..FakeCluster::info() };
        let contexts = vec![info.clone()];
        let effects = app.update(AppEvent::Reconnected { info: info.clone(), contexts });
        assert_eq!(app.views.iter().map(|v| v.id()).collect::<Vec<_>>(), ids);
        assert_eq!(app.namespace.as_deref(), Some("shop"));
        assert_eq!(top_table(&app).model.filter().map(|f| f.raw.as_str()), Some("b"));
        assert_eq!(top_table(&app).model.marked_count(), marked);
        assert_eq!(app.info, info);
        assert_eq!(
            app.flash.as_ref().unwrap().text,
            "kubeconfig changed: reconnected to kind-dev (https://127.0.0.1:57049)"
        );
        assert_eq!(app.flash.as_ref().unwrap().level, FlashLevel::Info);
        assert!(effects.iter().any(|e| matches!(e, Effect::FetchServerVersion)), "{effects:?}");
        assert!(!effects.iter().any(|e| matches!(e, Effect::Unwatch(_) | Effect::Watch { .. })), "{effects:?}");
        assert!(effects.iter().any(|e| matches!(e, Effect::SetClusterReadonly(false))), "{effects:?}");
        // The feeds start over on the new cluster, live until they say otherwise.
        assert_eq!(top_table(&app).health, WatchHealth::Live);
        // A fresh run: one failure alone doesn't read the kubeconfig.
        assert_eq!(follows(&app.update(refused())), 0);
    }

    #[test]
    fn a_context_gone_from_the_kubeconfig_is_told_once_and_retried() {
        let mut app = app();
        let t0 = Instant::now();
        app.update(AppEvent::Tick(t0));
        app.update(refused());
        assert_eq!(follows(&app.update(refused())), 1);
        app.update(AppEvent::KubeconfigContextGone { context: "kind-dev".into() });
        let flash = app.flash.take().unwrap();
        assert_eq!(flash.text, "kind-dev is no longer in the kubeconfig: :ctx to pick another");
        assert_eq!(flash.level, FlashLevel::Warn);
        assert!(app.views.iter().all(|v| !matches!(v, View::Table(t) if t.mode == TableMode::Contexts)));
        // Still retried; told only once.
        app.update(AppEvent::Tick(t0 + Duration::from_secs(5)));
        assert_eq!(follows(&app.update(refused())), 1);
        app.update(AppEvent::KubeconfigContextGone { context: "kind-dev".into() });
        assert!(app.flash.is_none());
        // Another context's (from before a switch) says nothing.
        let mut other = super::app();
        other.update(AppEvent::KubeconfigContextGone { context: "kind-old".into() });
        assert!(other.flash.is_none());
    }
}

// ---- ctrl-d in :ctx: delete from the kubeconfig ------------------------------

mod context_delete {
    use super::*;
    use crate::cluster::kubeconfig_edit::Removal;
    use crate::config::{GuardRule, Guardrail};

    /// The `:ctx` picker on the fake's contexts, the cursor on `name`.
    fn picker_on(name: &str) -> App {
        let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
        app.start();
        app.select_context(name);
        app
    }

    fn removal(name: &str, context: bool, current: bool) -> Removal {
        Removal {
            name: name.into(),
            context,
            cluster: Some(format!("{name}-cluster")),
            user: Some(format!("{name}-user")),
            current,
        }
    }

    fn other_context() -> String {
        let info = FakeCluster::info();
        FakeCluster::new().contexts_list().into_iter().find(|c| c.context != info.context).unwrap().context
    }

    #[test]
    fn ctrl_d_reads_the_kubeconfig_first_then_asks_listing_exactly_what_goes() {
        let name = other_context();
        let mut app = picker_on(&name);
        let effects = app.update(ctrl('d'));
        assert!(matches!(&effects[..], [Effect::PlanContextDelete { name: n }] if *n == name), "{effects:?}");
        assert!(app.overlay.is_none(), "nothing asked before the plan");
        app.update(AppEvent::ContextDeletePlanned { name: name.clone(), result: Ok(removal(&name, true, false)) });
        let Some(Overlay::Confirm(c)) = &app.overlay else { panic!("{:?}", app.overlay) };
        assert_eq!(
            c.lines,
            [
                "Delete from the kubeconfig (backed up first):".to_owned(),
                format!("  context {name}"),
                format!("  cluster {name}-cluster"),
                format!("  user {name}-user"),
            ]
        );
        assert_eq!((c.title.as_str(), c.yes.as_str(), c.typed.as_ref()), ("Delete", "Delete", None));
        // Enter right away is Cancel.
        assert!(app.update(key(KeyCode::Enter)).is_empty());
        assert!(app.overlay.is_none());
        app.update(ctrl('d'));
        app.update(AppEvent::ContextDeletePlanned { name: name.clone(), result: Ok(removal(&name, true, false)) });
        let effects = confirm_yes(&mut app);
        assert!(
            matches!(&effects[..], [Effect::DeleteContext(r)] if **r == removal(&name, true, false)),
            "{effects:?}"
        );
    }

    #[test]
    fn the_current_context_says_it_stays_connected() {
        let mut app = app();
        app.contexts = FakeCluster::new().contexts_list();
        type_str(&mut app, ":ctx\n");
        let current = app.info.context.clone();
        app.select_context(&current);
        let effects = app.update(ctrl('d'));
        assert!(matches!(&effects[..], [Effect::PlanContextDelete { name }] if *name == current), "{effects:?}");
        // Connected to it, though the kubeconfig's current context is another.
        app.update(AppEvent::ContextDeletePlanned {
            name: current.clone(),
            result: Ok(removal(&current, true, false)),
        });
        let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
        assert_eq!(c.lines.last().unwrap(), "this is the current context; k9s-rs stays connected until you switch");
        // The kubeconfig's current one, in the picker (nothing connected).
        let name = other_context();
        let mut app = picker_on(&name);
        app.update(ctrl('d'));
        app.update(AppEvent::ContextDeletePlanned { name: name.clone(), result: Ok(removal(&name, false, true)) });
        let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
        assert_eq!(c.lines[1..3], [format!("  cluster {name}-cluster"), format!("  user {name}-user")]);
        assert_eq!(c.lines.last().unwrap(), "this is the current context; k9s-rs stays connected until you switch");
    }

    #[test]
    fn a_plan_that_fails_says_why_and_asks_nothing() {
        let mut app = picker_on(&other_context());
        app.update(AppEvent::ContextDeletePlanned {
            name: "gone".into(),
            result: Err("gone is no longer in the kubeconfig: nothing changed".into()),
        });
        assert!(app.overlay.is_none());
        let flash = app.flash.as_ref().unwrap();
        assert_eq!(
            (flash.text.as_str(), flash.level),
            ("gone is no longer in the kubeconfig: nothing changed", FlashLevel::Warn)
        );
    }

    #[test]
    fn readonly_refuses_it_but_a_read_only_context_does_not() {
        let mut ro = App::picker(FakeCluster::new().contexts_list(), true, None, Default::default());
        ro.start();
        assert!(ro.update(ctrl('d')).is_empty());
        let flash = ro.flash.as_ref().unwrap();
        assert_eq!((flash.text.as_str(), flash.level), ("read-only mode: changes are disabled", FlashLevel::Warn));
        // Read-only from the config: the kubeconfig isn't the cluster.
        let mut app = app();
        app.contexts = FakeCluster::new().contexts_list();
        app.readonly = true;
        type_str(&mut app, ":ctx\n");
        assert!(matches!(&app.update(ctrl('d'))[..], [Effect::PlanContextDelete { .. }]));
    }

    fn guarded(resources: &[&str], rule: GuardRule) -> App {
        let mut app = picker_on(&other_context());
        app.config.guardrails = vec![Guardrail {
            contexts: Vec::new(),
            namespaces: Vec::new(),
            resources: resources.iter().map(|r| r.to_string()).collect(),
            actions: vec![crate::config::GuardAction::Delete],
            rule,
            reason: Some("keep the kubeconfig".into()),
        }];
        app
    }

    #[test]
    fn a_guardrail_on_deleting_contexts_blocks_it_or_wants_the_name() {
        let mut app = guarded(&["contexts"], GuardRule::Deny);
        assert!(app.update(ctrl('d')).is_empty());
        assert_eq!(app.flash.as_ref().unwrap().text, "blocked by guardrail: keep the kubeconfig");
        // One about other kinds doesn't apply.
        let mut app = guarded(&["deployments"], GuardRule::Deny);
        assert!(matches!(&app.update(ctrl('d'))[..], [Effect::PlanContextDelete { .. }]));
        let mut app = guarded(&["contexts"], GuardRule::TypeName);
        let name = other_context();
        let effects = app.update(ctrl('d'));
        assert!(matches!(&effects[..], [Effect::PlanContextDelete { .. }]), "{effects:?}");
        app.update(AppEvent::ContextDeletePlanned { name: name.clone(), result: Ok(removal(&name, true, false)) });
        let Some(Overlay::Confirm(c)) = &app.overlay else { panic!() };
        assert_eq!(c.typed.as_deref(), Some(name.as_str()));
    }

    #[test]
    fn after_a_delete_the_picker_shows_what_remains() {
        let name = other_context();
        let mut app = picker_on(&name);
        let before = top_table(&app).model.len();
        let remaining: Vec<ClusterInfo> =
            FakeCluster::new().contexts_list().into_iter().filter(|c| c.context != name).collect();
        let done = format!("deleted context {name} (backup: /tmp/k/config.k9s-rs-20261215-101500.bak)");
        app.update(AppEvent::ContextDeleted { result: Ok(done.clone()), contexts: Some(remaining) });
        let flash = app.flash.as_ref().unwrap();
        assert_eq!((flash.text.as_str(), flash.level), (done.as_str(), FlashLevel::Info));
        assert_eq!(top_table(&app).model.len(), before - 1);
        assert!(app.contexts.iter().all(|c| c.context != name));
        // A kubectl failure: its words, as a warning.
        app.update(AppEvent::ContextDeleted {
            result: Err("kubectl config delete-context c: error: boom".into()),
            contexts: None,
        });
        let flash = app.flash.as_ref().unwrap();
        assert_eq!(flash.level, FlashLevel::Warn);
        assert_eq!(top_table(&app).model.len(), before - 1);
        // Half done: an error.
        let message = "kubectl config delete-cluster c: error: boom (done: context c; backup: /k.bak)".to_owned();
        let failed = crate::cluster::kubeconfig_edit::Failed { message: message.clone(), partial: true };
        app.update(AppEvent::ContextDeleted { result: Err(failed), contexts: None });
        let flash = app.flash.as_ref().unwrap();
        assert_eq!((flash.text.as_str(), flash.level), (message.as_str(), FlashLevel::Error));
    }

    #[test]
    fn a_plan_that_comes_back_late_asks_only_over_the_picker() {
        let name = other_context();
        let planned = || AppEvent::ContextDeletePlanned { name: name.clone(), result: Ok(removal(&name, true, false)) };
        // Something else is asking already.
        let mut busy = picker_on(&name);
        busy.update(ctrl('d'));
        busy.overlay = Some(Overlay::Help);
        busy.update(planned());
        assert!(matches!(busy.overlay, Some(Overlay::Help)), "{:?}", busy.overlay);
        // The picker was left.
        let mut app = app();
        app.contexts = FakeCluster::new().contexts_list();
        type_str(&mut app, ":ctx\n");
        app.update(ctrl('d'));
        type_str(&mut app, ":deploy\n");
        app.update(planned());
        assert!(app.overlay.is_none());
    }
}

mod ctx_reread {
    use super::*;

    fn info_named(name: &str) -> ClusterInfo {
        ClusterInfo { context: name.into(), cluster: name.into(), ..FakeCluster::info() }
    }

    fn listed(app: &App) -> Vec<String> {
        let t = top_table(app);
        (0..t.model.len()).filter_map(|i| t.model.row(i)).map(|r| r.key.clone()).collect()
    }

    fn picker() -> App {
        let mut app = App::picker(FakeCluster::new().contexts_list(), false, None, Default::default());
        app.start();
        app
    }

    fn reads(effects: &[Effect]) -> usize {
        effects.iter().filter(|e| matches!(e, Effect::ReadContexts)).count()
    }

    #[test]
    fn opening_ctx_shows_the_cached_list_and_asks_for_a_re_read() {
        let mut app = app();
        app.contexts = FakeCluster::new().contexts_list();
        let effects = type_str(&mut app, ":ctx\n");
        assert_eq!(reads(&effects), 1, "{effects:?}");
        assert_eq!(top_table(&app).model.len(), FakeCluster::new().contexts_list().len());
    }

    #[test]
    fn an_added_context_shows_and_the_cursor_stays() {
        let mut app = picker();
        let before = listed(&app);
        let on = before.last().unwrap().clone();
        app.select_context(&on);
        let mut now = FakeCluster::new().contexts_list();
        now.insert(0, info_named("aaa-new"));
        app.update(AppEvent::ContextsRead(Ok(now)));
        let after = listed(&app);
        assert!(after.contains(&"aaa-new".to_owned()), "{after:?}");
        assert_eq!(after.len(), before.len() + 1);
        assert_eq!(top_table(&app).model.selected().unwrap().key, on);
    }

    #[test]
    fn a_removed_context_disappears() {
        let mut app = picker();
        let gone = listed(&app).into_iter().next().unwrap();
        app.select_context(&gone);
        let now: Vec<_> = FakeCluster::new().contexts_list().into_iter().filter(|c| c.context != gone).collect();
        app.update(AppEvent::ContextsRead(Ok(now)));
        assert!(!listed(&app).contains(&gone));
        assert!(app.contexts.iter().all(|c| c.context != gone));
    }

    #[test]
    fn a_read_error_warns_and_keeps_the_list() {
        let mut app = picker();
        let before = listed(&app);
        app.update(AppEvent::ContextsRead(Err("no kubeconfig file found".into())));
        let flash = app.flash.as_ref().unwrap();
        assert_eq!(flash.level, FlashLevel::Warn);
        assert!(flash.text.contains("no kubeconfig file found"), "{}", flash.text);
        assert_eq!(listed(&app), before);
    }

    #[test]
    fn r_in_the_picker_reads_again() {
        let mut app = picker();
        let effects = app.update(key(KeyCode::Char('r')));
        assert!(matches!(&effects[..], [Effect::ReadContexts]), "{effects:?}");
    }
}
