//! The app state machine driven end to end by the runner and the fake cluster.

use std::sync::Arc;
use std::time::Duration;

use app::keys::{Code, Key};
use app::{App, Event, Source, Startup, TextKind, View};
use cluster::fake::{self, FakeCluster};
use model::feed::{LogEvent, WatchEvent};
use model::table::Row;
use runtime::{Connect, Runner};
use tokio::sync::mpsc;

struct Harness {
    app: App,
    runner: Runner,
    events: mpsc::UnboundedReceiver<Event>,
    quit: bool,
}

/// The watch on namespaces, open whatever is on screen.
const BEHIND: usize = 1;

impl Harness {
    async fn new(fake: FakeCluster, startup: Startup) -> Harness {
        let (tx, events) = mpsc::unbounded_channel();
        let connect: Connect = {
            let fake = fake.clone();
            Arc::new(move |_ctx| {
                let fake = fake.clone();
                Box::pin(async move { Ok(Arc::new(fake) as Arc<dyn cluster::Cluster>) })
            })
        };
        let contexts: Vec<&str> = startup.contexts.iter().map(String::as_str).collect();
        let contexts = Arc::new(fake::FakeContexts::new(&contexts, &[]));
        let runner = Runner::new(Arc::new(fake), connect, tx).with_contexts(contexts);
        let (app, effects) = App::new(startup);
        let mut h = Harness { app, runner, events, quit: false };
        h.feed(Event::Resize { width: 120, height: 30 });
        h.run(effects);
        h.settle().await;
        h
    }

    async fn demo() -> Harness {
        Harness::with(fake::demo()).await
    }

    async fn with(fake: FakeCluster) -> Harness {
        Harness::new(
            fake,
            Startup {
                contexts: vec!["kind-dev".into(), "prod-eu".into()],
                context: "kind-dev".into(),
                namespace: Some("shop".into()),
                view: "pods".into(),
                ..Startup::default()
            },
        )
        .await
    }

    fn run(&mut self, effects: Vec<app::Effect>) {
        for effect in effects {
            if !self.runner.run(effect) {
                self.quit = true;
            }
        }
    }

    fn feed(&mut self, event: Event) {
        let effects = self.app.update(event);
        self.runner.permit(&self.app);
        self.run(effects);
    }

    /// Handles events until none arrive for a moment.
    async fn settle(&mut self) {
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(50), self.events.recv()).await
        {
            self.feed(event);
        }
    }

    async fn key(&mut self, key: Key) {
        self.feed(Event::Key(key));
        self.settle().await;
    }

    async fn press(&mut self, code: Code) {
        self.key(Key::new(code)).await;
    }

    async fn typed(&mut self, text: &str) {
        for c in text.chars() {
            self.feed(Event::Key(Key::char(c)));
        }
        self.settle().await;
    }

    async fn command(&mut self, cmd: &str) {
        self.typed(&format!(":{cmd}")).await;
        self.press(Code::Enter).await;
    }

    fn names(&self) -> Vec<String> {
        let t = self.app.top_table().expect("a table on top");
        t.table.visible().map(|r| r.name.clone()).collect()
    }

    fn selected(&self) -> String {
        self.app.top_table().unwrap().table.selected().unwrap().name.clone()
    }
}

#[tokio::test]
async fn starts_on_the_default_view_with_cluster_info() {
    let h = Harness::demo().await;
    assert_eq!(h.app.crumbs(), ["pods"]);
    assert_eq!(h.app.info.server_version, "v1.31.0");
    assert_eq!(h.app.usage.as_ref().unwrap().cpu, 12);
    assert_eq!(h.names().len(), 12, "only the shop namespace");
    assert_eq!(h.names()[0], "api-7f9c6d-2xk4q");
    assert!(!h.app.top_table().unwrap().loading);
}

#[tokio::test]
async fn commands_switch_kind_by_short_name_alias_or_plural() {
    let mut h = Harness::demo().await;
    h.command("deploy").await;
    assert_eq!(h.app.crumbs(), ["deployments"]);
    assert_eq!(h.names(), ["api", "cart", "web"]);
    assert_eq!(h.runner.open_streams(), BEHIND + 1, "the pods watch stopped");
    h.command("po").await;
    assert_eq!(h.app.crumbs(), ["pods"]);
}

#[tokio::test]
async fn enter_on_a_prefix_runs_the_selected_suggestion() {
    let mut h = Harness::demo().await;
    h.command("dep").await;
    assert_eq!(h.app.crumbs(), ["deployments"]);
}

#[tokio::test]
async fn unknown_commands_flash_an_error() {
    let mut h = Harness::demo().await;
    h.command("nope").await;
    assert!(h.app.flash.as_ref().unwrap().text.contains("nope"));
    assert_eq!(h.app.crumbs(), ["pods"]);
}

#[tokio::test]
async fn the_prompt_suggests_and_completes() {
    let mut h = Harness::demo().await;
    h.typed(":dep").await;
    assert_eq!(h.app.ghost().as_deref(), Some("loyments"));
    h.press(Code::Tab).await;
    assert_eq!(h.app.prompt.as_ref().unwrap().input, "deployments");
    h.press(Code::Esc).await;
    assert!(h.app.prompt.is_none());
    assert_eq!(h.app.crumbs(), ["pods"]);
}

#[tokio::test]
async fn suggestions_count_rows_of_open_views() {
    let mut h = Harness::demo().await;
    h.typed(":po").await;
    let s = &h.app.prompt.as_ref().unwrap().suggestions[0];
    assert_eq!((s.suggestion.name.as_str(), s.count), ("pods", Some(12)));
}

#[tokio::test]
async fn filter_narrows_live_and_esc_clears() {
    let mut h = Harness::demo().await;
    h.typed("/^web").await;
    assert_eq!(h.names(), ["web-5f6d8c-7tq9b", "web-5f6d8c-rx4hn"]);
    h.press(Code::Enter).await;
    assert!(h.app.prompt.is_none());
    assert_eq!(h.names().len(), 2, "the filter stays after enter");
    h.press(Code::Esc).await;
    assert_eq!(h.names().len(), 12);
    assert_eq!(h.app.crumbs(), ["pods"], "esc cleared the filter, not the view");
}

#[tokio::test]
async fn faults_only_and_sorting() {
    let mut h = Harness::demo().await;
    h.key(Key::ctrl('z')).await;
    assert_eq!(h.names().len(), 5);
    h.key(Key::ctrl('z')).await;
    h.typed("SS").await; // status, twice
    let t = h.app.top_table().unwrap();
    assert_eq!(t.table.columns()[t.table.sort().unwrap().column], "STATUS");
    assert!(t.table.sort().unwrap().descending);
    h.typed("A").await;
    let t = h.app.top_table().unwrap();
    assert_eq!(t.table.columns()[t.table.sort().unwrap().column], "AGE");
    h.typed("R").await; // not a sort key
    let t = h.app.top_table().unwrap();
    assert_eq!(t.table.columns()[t.table.sort().unwrap().column], "AGE");
}

#[tokio::test]
async fn live_changes_and_stale_watches() {
    let mut h = Harness::demo().await;
    let id = match &h.app.top_table().unwrap().source {
        Source::Kind { watch, .. } => *watch,
        _ => unreachable!(),
    };
    h.feed(Event::Watch(id, WatchEvent::Stale("connection reset".into())));
    assert_eq!(h.app.top_table().unwrap().stale.as_deref(), Some("connection reset"));
    let row = Row::new(
        "uid-new",
        Some("shop".into()),
        "new-pod",
        vec!["new-pod".into(), "1/1".into(), "Running".into()],
    );
    h.feed(Event::Watch(
        id,
        WatchEvent::Changes { upserts: vec![row], deletes: vec!["uid-db-0".into()] },
    ));
    assert!(h.app.top_table().unwrap().stale.is_none(), "recovered");
    assert!(h.names().contains(&"new-pod".to_string()));
    assert!(!h.names().contains(&"db-0".to_string()));
}

#[tokio::test]
async fn pushed_watch_events_reach_the_table() {
    let fake = fake::demo();
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            ..Startup::default()
        },
    )
    .await;
    fake.push(
        "pods",
        WatchEvent::Changes { upserts: vec![], deletes: vec!["uid-api-7f9c6d-2xk4q".into()] },
    );
    h.settle().await;
    assert_eq!(h.names().len(), 11);
}

#[tokio::test]
async fn describe_and_yaml_push_views_and_esc_returns() {
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("d").await;
    assert_eq!(h.app.crumbs(), ["pods", "describe"]);
    let Some(View::Text(t)) = h.app.top() else { panic!() };
    assert_eq!(t.lines[0], "Name:               web-5f6d8c-7tq9b");
    h.press(Code::Esc).await;
    h.typed("y").await;
    let Some(View::Text(t)) = h.app.top() else { panic!() };
    assert_eq!((t.kind, t.lines[1].as_str()), (TextKind::Yaml, "kind: Pod"));
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["pods"]);
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["pods"], "the first view stays");
}

#[tokio::test]
async fn describe_yaml_explain_and_logs_lead_to_each_other() {
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("d").await;
    assert_eq!(h.app.footer_hints()[..2], [("l", "logs"), ("y", "yaml")]);
    h.typed("d").await;
    assert_eq!(h.app.crumbs(), ["pods", "describe"], "already here");
    h.typed("y").await;
    assert_eq!(h.app.crumbs(), ["pods", "describe", "yaml"]);
    h.typed("d").await;
    assert_eq!(h.app.crumbs(), ["pods", "describe"], "back, not one more");
    h.typed("X").await;
    assert_eq!(h.app.crumbs().len(), 3);
    h.press(Code::Esc).await;
    h.typed("l").await;
    assert_eq!(h.app.crumbs(), ["pods", "describe", "logs"]);
    h.press(Code::Esc).await;
    h.press(Code::Esc).await;
    // A deployment has no logs of its own.
    h.command("deploy").await;
    h.typed("y").await;
    assert_eq!(h.app.footer_hints(), [("d", "describe"), ("X", "explain"), ("esc", "back")]);
    h.typed("l").await;
    assert_eq!(h.app.crumbs(), ["deployments", "yaml"]);
}

#[tokio::test]
async fn the_prompt_counts_the_kinds_it_suggests() {
    let mut h = Harness::demo().await;
    let counts = |h: &Harness| -> Vec<(String, Option<usize>)> {
        let prompt = h.app.prompt.as_ref().unwrap();
        prompt.suggestions.iter().map(|s| (s.suggestion.name.clone(), s.count)).collect()
    };
    let of = |h: &Harness, name: &str| counts(h).into_iter().find(|(n, _)| n == name).unwrap().1;
    h.typed(":p").await;
    assert_eq!(of(&h, "pods"), Some(12), "the open table's");
    h.press(Code::Backspace).await;
    h.typed("d").await;
    assert_eq!(of(&h, "deployments"), None, "not asked at every letter");
    ticks(&mut h, 1).await;
    assert_eq!(of(&h, "deployments"), Some(3));
    // Known now: there at once the next time.
    h.typed("e").await;
    assert_eq!(of(&h, "deployments"), Some(3));
    h.press(Code::Esc).await;

    // An answer from before a context switch is dropped.
    h.app.update(Event::ContextSwitched(Ok(())));
    h.app.update(Event::Counts {
        id: 1,
        namespace: Some("shop".into()),
        counts: vec![("deployments.apps".into(), Some(99))],
    });
    h.typed(":dep").await;
    assert_eq!(of(&h, "deployments"), None);
}

#[tokio::test]
async fn esc_goes_back_through_what_commands_replaced() {
    let mut h = Harness::demo().await;
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["pods"], "nowhere to go from the first");
    assert!(!h.app.can_go_back());

    h.typed("/web").await;
    h.press(Code::Enter).await;
    h.typed("d").await;
    h.command("deploy all").await;
    assert_eq!(h.app.namespace, None);
    assert_eq!(h.app.footer_hints().last(), Some(&("esc", "back")));
    h.command("pulses").await;
    h.command("ctx").await;
    assert_eq!(h.app.crumbs(), ["contexts"]);
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["pulses"]);
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["deployments"]);
    assert_eq!(h.runner.open_streams(), BEHIND + 1, "the pulses' watches stopped");
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["pods"]);
    assert_eq!(h.app.namespace.as_deref(), Some("shop"));
    assert_eq!(h.names(), ["web-5f6d8c-7tq9b", "web-5f6d8c-rx4hn"], "filtered as it was");
    // The filter first, then nowhere: the way back is used up.
    h.press(Code::Esc).await;
    assert_eq!(h.names().len(), 12);
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["pods"]);
    assert!(!h.app.can_go_back());
}

#[tokio::test]
async fn esc_skips_the_view_on_screen_and_stays_in_the_cluster() {
    let mut h = Harness::demo().await;
    h.command("deploy").await;
    h.command("deploy").await;
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["pods"], "one step, though typed twice");
    h.typed("-").await;
    assert_eq!(h.app.crumbs(), ["deployments"], "`-` still returns");
    h.command("ctx prod-eu").await;
    assert!(!h.app.can_go_back(), "that was another cluster");
}

#[tokio::test]
async fn esc_skips_the_view_on_screen_when_discovery_describes_its_kind_otherwise() {
    let mut h = Harness::demo().await;
    let mut kinds = fake::builtin_kinds();
    let pods = kinds.iter_mut().find(|k| k.qualified() == "pods").unwrap();
    pods.verbs.push("proxy".into());
    h.feed(Event::Discovered(Ok(kinds)));
    h.settle().await;
    h.command("pods").await;
    assert!(!h.app.can_go_back(), "the same table, whatever its kind can do");
    h.command("deploy").await;
    h.press(Code::Esc).await;
    let kind = h.app.top_table().unwrap().kind().unwrap();
    assert_eq!(kind.plural, "pods");
    assert!(kind.can("proxy"), "reopened as the cluster describes it now");
}

#[tokio::test]
async fn esc_to_a_cluster_wide_table_restores_the_namespace() {
    let mut h = Harness::demo().await;
    h.command("nodes").await;
    h.command("deploy all").await;
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["nodes"]);
    assert_eq!(h.app.namespace.as_deref(), Some("shop"));
}

#[tokio::test]
async fn describe_errors_show_in_the_view() {
    let mut h = Harness::demo().await;
    h.typed("d").await; // api-7f9c6d-2xk4q has no describe text in the fake
    let Some(View::Text(t)) = h.app.top() else { panic!() };
    assert!(t.error.as_ref().unwrap().contains("not found"));
}

#[tokio::test]
async fn namespaces_view_picks_a_namespace_and_returns_to_the_last_kind() {
    let mut h = Harness::demo().await;
    h.command("ns").await;
    assert_eq!(h.names(), ["default", "kube-system", "shop"]);
    h.press(Code::Down).await;
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pods"]);
    assert_eq!(h.app.namespace.as_deref(), Some("kube-system"));
    assert_eq!(h.names(), ["coredns-6f6b679f8f-x2v9d"]);
    assert_eq!(h.app.favourites, ["kube-system", "shop"]);
}

#[tokio::test]
async fn number_keys_switch_namespace() {
    let mut h = Harness::demo().await;
    h.typed("0").await;
    assert_eq!(h.names().len(), 13);
    assert_eq!(h.app.top_table().unwrap().namespace(), Some("all"));
    h.typed("1").await;
    assert_eq!(h.names().len(), 12);
    assert_eq!(h.runner.open_streams(), BEHIND + 1);
}

#[tokio::test]
async fn a_namespace_argument_on_the_command() {
    let mut h = Harness::demo().await;
    h.command("pods kube-system").await;
    assert_eq!(h.names().len(), 1);
    h.command("pods -A").await;
    assert_eq!(h.names().len(), 13);
}

#[tokio::test]
async fn contexts_view_switches_context() {
    let mut h = Harness::demo().await;
    h.command("ctx").await;
    assert_eq!(h.app.crumbs(), ["contexts"]);
    assert_eq!(h.names(), ["kind-dev", "prod-eu"]);
    h.press(Code::Down).await;
    h.press(Code::Enter).await;
    // The fake answers for any context; the app rediscovers and reopens pods.
    assert_eq!(h.app.crumbs(), ["pods"]);
    assert!(h.app.flash.as_ref().unwrap().text.contains("Switched"));
}

#[tokio::test]
async fn marks_and_cursor_survive_updates() {
    let mut h = Harness::demo().await;
    h.typed(" ").await;
    assert_eq!(h.selected(), "api-7f9c6d-9mzpt");
    let t = h.app.top_table().unwrap();
    assert_eq!(t.table.marked().count(), 1);
    h.press(Code::Esc).await;
    assert_eq!(h.app.top_table().unwrap().table.marked().count(), 0, "esc clears marks");
}

#[tokio::test]
async fn help_and_quit() {
    let mut h = Harness::demo().await;
    h.typed("?").await;
    assert_eq!(h.app.crumbs(), ["pods", "help"]);
    h.typed("q").await;
    assert!(h.quit);
}

#[tokio::test]
async fn ctrl_c_quits_even_from_the_prompt() {
    let mut h = Harness::demo().await;
    h.typed(":po").await;
    h.key(Key::ctrl('c')).await;
    assert!(h.quit);
}

#[tokio::test]
async fn flash_messages_expire() {
    let mut h = Harness::demo().await;
    h.command("nope").await;
    for _ in 0..5 {
        h.feed(Event::Tick { now: 0 });
    }
    assert!(h.app.flash.is_none());
}

fn logs(h: &Harness) -> &app::LogView {
    match h.app.top() {
        Some(View::Logs(l)) => l,
        other => panic!("not a log view: {other:?}"),
    }
}

#[tokio::test]
async fn l_opens_the_logs_of_a_single_container_pod() {
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("l").await;
    assert_eq!(h.app.crumbs(), ["pods", "logs"]);
    let l = logs(&h);
    assert_eq!((l.container.as_str(), l.buffer.len(), l.follow), ("web", 4, true));
    assert_eq!(l.buffer.get(3).unwrap().text, "ERROR upstream timed out");
}

#[tokio::test]
async fn one_of_several_containers_from_the_containers_view() {
    let mut h = Harness::demo().await;
    h.typed("/db-0").await;
    h.press(Code::Enter).await;
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pods", "containers"]);
    assert_eq!(h.names(), ["metrics", "postgres"]);
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pods", "containers", "logs"]);
    assert_eq!(logs(&h).container, "metrics");
    assert!(logs(&h).several);
}

#[tokio::test]
async fn followed_logs_take_new_lines_and_stop_on_esc() {
    let fake = fake::demo();
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            ..Startup::default()
        },
    )
    .await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("l").await;
    let streams = h.runner.open_streams();
    fake.push_log(
        "shop",
        "web-5f6d8c-7tq9b",
        "web",
        LogEvent::Lines(vec!["2026-12-26T10:07:00Z INFO again".into()]),
    );
    h.settle().await;
    assert_eq!(logs(&h).buffer.len(), 5);
    fake.push_log("shop", "web-5f6d8c-7tq9b", "web", LogEvent::Stale("connection reset".into()));
    h.settle().await;
    assert!(logs(&h).stale.is_some());
    h.press(Code::Esc).await;
    assert_eq!(h.runner.open_streams(), streams - 1, "the log stream stopped");
}

#[tokio::test]
async fn log_keys_toggle_and_scroll() {
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("l").await;
    h.typed("wt").await;
    let l = logs(&h);
    assert!(l.wrap && l.timestamps && l.follow);
    h.press(Code::Up).await;
    assert!(!logs(&h).follow, "scrolling pauses");
    h.press(Code::End).await;
    assert!(logs(&h).follow);
    h.typed("p").await;
    let l = logs(&h);
    assert!(l.previous && l.buffer.len() == 4, "previous restarts the stream");
}

#[tokio::test]
async fn l_does_nothing_where_there_are_no_pods() {
    let mut h = Harness::demo().await;
    h.command("secrets").await;
    h.typed("l").await;
    assert_eq!(h.app.crumbs(), ["secrets"]);
}

#[tokio::test]
async fn e_shows_the_events_about_the_selected_object() {
    let mut h = Harness::demo().await;
    h.typed("/cart").await;
    h.press(Code::Enter).await;
    h.typed("E").await;
    assert_eq!(h.app.crumbs(), ["pods", "events"]);
    assert_eq!(h.names(), ["ev-1"]);
    let Source::Kind { scope, about, .. } = &h.app.top_table().unwrap().source else { panic!() };
    assert_eq!(
        scope.fields.as_deref(),
        Some("involvedObject.name=cart-5d8b7c-hq2lx,involvedObject.kind=Pod")
    );
    assert_eq!(about.as_deref(), Some("pod/cart-5d8b7c-hq2lx"));
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["pods"]);
}

#[tokio::test]
async fn the_events_view_lists_newest_first_and_warnings_warn() {
    let mut h = Harness::demo().await;
    h.command("ev").await;
    assert_eq!(h.names(), ["ev-2", "ev-1", "ev-3"]);
    let t = h.app.top_table().unwrap();
    assert_eq!(t.table.selected().unwrap().health, model::health::Health::Warn);
}

#[tokio::test]
async fn readonly_follows_the_context() {
    let h = Harness::new(
        fake::demo(),
        Startup {
            contexts: vec!["kind-dev".into(), "prod-eu".into()],
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            readonly_contexts: vec!["prod-eu".into()],
            ..Startup::default()
        },
    )
    .await;
    assert!(!h.app.readonly);
    let mut h = h;
    h.command("ctx").await;
    h.press(Code::Down).await;
    h.press(Code::Enter).await;
    assert!(h.app.readonly, "prod-eu is read-only by config");
}

#[tokio::test]
async fn config_aliases_and_default_view() {
    let mut h = Harness::new(
        fake::demo(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "dp".into(),
            aliases: vec![("dp".into(), "deployments".into())],
            ..Startup::default()
        },
    )
    .await;
    assert_eq!(h.app.crumbs(), ["deployments"]);
    h.command("po").await;
    h.command("dp").await;
    assert_eq!(h.app.crumbs(), ["deployments"]);
}

async fn on(context: &str, fake: FakeCluster, readonly: bool) -> Harness {
    let info = model::feed::ClusterInfo { context: context.into(), ..Default::default() };
    let fake = fake.with_info(info);
    Harness::new(
        fake,
        Startup {
            context: context.into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            readonly,
            ..Startup::default()
        },
    )
    .await
}

#[tokio::test]
async fn ctrl_d_asks_then_deletes_the_selected_row() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.key(Key::ctrl('d')).await;
    let d = h.app.dialog.as_ref().expect("a dialog");
    assert_eq!(d.lines[0], "Delete pod shop/api-7f9c6d-2xk4q?");
    assert!(fake.deleted().is_empty(), "nothing deleted before confirming");
    h.typed("y").await;
    assert!(h.app.dialog.is_none());
    assert_eq!(fake.deleted()[0].name, "api-7f9c6d-2xk4q");
    assert_eq!(h.names().len(), 11, "the watch saw it go");
    assert_eq!(h.app.flash.as_ref().unwrap().text, "Deleted api-7f9c6d-2xk4q");
}

#[tokio::test]
async fn esc_or_n_cancels() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.key(Key::ctrl('d')).await;
    h.typed("n").await;
    h.key(Key::ctrl('d')).await;
    h.press(Code::Esc).await;
    assert!(h.app.dialog.is_none());
    assert!(fake.deleted().is_empty());
    assert_eq!(h.app.crumbs(), ["pods"], "esc closed the dialog, not the view");
}

#[tokio::test]
async fn marked_rows_are_deleted_together() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.typed("  ").await;
    h.key(Key::ctrl('d')).await;
    let d = h.app.dialog.as_ref().unwrap();
    assert_eq!(d.lines[0], "Delete 2 pods?");
    assert_eq!(d.lines[1], "  shop/api-7f9c6d-2xk4q");
    h.typed("y").await;
    assert_eq!(fake.deleted().len(), 2);
    assert_eq!(h.app.top_table().unwrap().table.marked().count(), 0);
    assert_eq!(h.app.flash.as_ref().unwrap().text, "Deleted 2 objects");
}

#[tokio::test]
async fn production_contexts_need_the_name_typed() {
    let fake = fake::demo();
    let mut h = on("prod-eu", fake.clone(), false).await;
    h.key(Key::ctrl('d')).await;
    assert_eq!(h.app.dialog.as_ref().unwrap().expect.as_deref(), Some("api-7f9c6d-2xk4q"));
    h.typed("y").await;
    h.press(Code::Enter).await;
    assert!(fake.deleted().is_empty(), "y is just a letter here, and enter needs the name");
    h.press(Code::Backspace).await;
    h.typed("api-7f9c6d-2xk4q").await;
    h.press(Code::Enter).await;
    assert_eq!(fake.deleted().len(), 1);
}

#[tokio::test]
async fn bulk_deletes_in_production_need_the_count_typed() {
    let fake = fake::demo();
    let mut h = on("prod-eu", fake.clone(), false).await;
    h.typed("   ").await;
    h.key(Key::ctrl('d')).await;
    assert_eq!(h.app.dialog.as_ref().unwrap().expect.as_deref(), Some("3"));
    h.typed("3").await;
    h.press(Code::Enter).await;
    assert_eq!(fake.deleted().len(), 3);
}

#[tokio::test]
async fn readonly_never_asks() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), true).await;
    h.key(Key::ctrl('d')).await;
    assert!(h.app.dialog.is_none());
    assert!(h.app.flash.as_ref().unwrap().text.contains("read-only"));
    assert!(!h.app.view_hints().contains(&("ctrl-d", "Delete")));
}

#[tokio::test]
async fn failed_deletes_flash_an_error() {
    let fake = fake::demo().with_undeletable("api-7f9c6d-2xk4q");
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.key(Key::ctrl('d')).await;
    h.typed("y").await;
    let flash = h.app.flash.as_ref().unwrap();
    assert_eq!(flash.level, app::Level::Error);
    assert!(flash.text.contains("forbidden"), "{}", flash.text);
    assert_eq!(h.names().len(), 12);
}

#[tokio::test]
async fn s_scales_with_the_current_count_prefilled() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.command("deploy").await;
    h.press(Code::Down).await; // cart 0/1
    h.typed("s").await;
    let d = h.app.dialog.as_ref().unwrap();
    assert_eq!(
        (d.lines[0].as_str(), d.input.as_str()),
        ("Scale deployment shop/cart to how many replicas?", "1")
    );
    h.typed("x3").await; // letters are ignored; the first digit replaces the 1
    h.press(Code::Enter).await;
    assert_eq!(fake.scaled()[0].0.name, "cart");
    assert_eq!(fake.scaled()[0].1, 3);
    assert_eq!(h.app.flash.as_ref().unwrap().text, "Scaled cart to 3");
}

#[tokio::test]
async fn scale_needs_a_number_and_a_scalable_kind() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.typed("s").await;
    assert!(h.app.dialog.is_none(), "pods have no scale subresource");
    h.command("deploy").await;
    h.typed("s").await;
    h.press(Code::Backspace).await;
    h.press(Code::Enter).await;
    assert!(h.app.dialog.is_some(), "enter waits for a number");
    h.typed("12").await;
    assert_eq!(h.app.dialog.as_ref().unwrap().input, "12", "after backspace, digits add up");
    assert!(fake.scaled().is_empty());
}

#[tokio::test]
async fn readonly_never_scales() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), true).await;
    h.command("deploy").await;
    h.typed("s").await;
    assert!(h.app.dialog.is_none());
    assert!(!h.app.view_hints().contains(&("s", "Scale")));
}

#[tokio::test]
async fn r_restarts_a_deployment_after_asking() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.typed("r").await;
    assert!(h.app.dialog.is_none(), "pods do not roll out");
    h.command("deploy").await;
    h.typed("r").await;
    assert_eq!(h.app.dialog.as_ref().unwrap().lines[0], "Restart deployment shop/api?");
    h.typed("y").await;
    assert_eq!(fake.restarted()[0].name, "api");
    assert_eq!(h.app.flash.as_ref().unwrap().text, "Restarted api");
}

#[tokio::test]
async fn restarts_in_production_are_typed_out() {
    let fake = fake::demo();
    let mut h = on("prod-eu", fake.clone(), false).await;
    h.command("deploy").await;
    h.typed("r").await;
    h.typed("y").await;
    assert!(fake.restarted().is_empty());
    h.press(Code::Backspace).await;
    h.typed("api").await;
    h.press(Code::Enter).await;
    assert_eq!(fake.restarted().len(), 1);
}

#[tokio::test]
async fn c_copies_names_and_view_text() {
    let mut h = Harness::demo().await;
    let effects = h.app.update(Event::Key(Key::char('c')));
    assert_eq!(effects, [app::Effect::Copy("api-7f9c6d-2xk4q".into())]);
    assert_eq!(h.app.flash.as_ref().unwrap().text, "Copied api-7f9c6d-2xk4q");
    h.typed("  ").await;
    let effects = h.app.update(Event::Key(Key::char('c')));
    assert_eq!(effects, [app::Effect::Copy("api-7f9c6d-2xk4q\napi-7f9c6d-9mzpt".into())]);
    h.press(Code::Esc).await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("y").await;
    let effects = h.app.update(Event::Key(Key::char('c')));
    let [app::Effect::Copy(text)] = effects.as_slice() else { panic!("{effects:?}") };
    assert!(text.starts_with("apiVersion: v1\nkind: Pod"), "{text}");
}

#[tokio::test]
async fn s_on_a_pod_asks_for_a_shell_and_picks_a_container() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    let effects = h.app.update(Event::Key(Key::char('s')));
    let [app::Effect::Containers { id, .. }] = effects.as_slice() else { panic!("{effects:?}") };
    let effects = h.app.update(Event::Containers(*id, Ok(vec!["web".into()])));
    assert_eq!(
        effects,
        [app::Effect::Shell {
            namespace: "shop".into(),
            pod: "web-5f6d8c-7tq9b".into(),
            container: "web".into()
        }]
    );
    h.press(Code::Esc).await;
    h.typed("/db-0").await;
    h.press(Code::Enter).await;
    h.typed("s").await;
    assert_eq!(h.app.crumbs(), ["pods", "containers"]);
    assert!(h.app.view_hints().contains(&("enter", "Shell")));
    let effects = h.app.update(Event::Key(Key::new(Code::Enter)));
    assert!(
        matches!(effects.last(), Some(app::Effect::Shell { container, .. }) if container == "metrics")
    );
    assert_eq!(h.app.crumbs(), ["pods"], "the picker closes");
}

#[tokio::test]
async fn no_shells_when_read_only() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), true).await;
    let effects = h.app.update(Event::Key(Key::char('s')));
    assert!(effects.is_empty());
    assert!(h.app.flash.as_ref().unwrap().text.contains("read-only"));
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

#[tokio::test]
async fn shift_f_forwards_a_local_port_to_the_pod() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("F").await;
    let d = h.app.dialog.as_ref().expect("a dialog");
    assert_eq!(d.input, "80:80", "prefilled from the container port");
    let port = free_port();
    h.typed(&format!("{port}:80")).await;
    h.press(Code::Enter).await;
    assert!(
        h.app.flash.as_ref().unwrap().text.starts_with(&format!("Forwarding localhost:{port}"))
    );

    let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    socket.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    socket.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ping", "the fake pod echoes");

    h.command("pf").await;
    assert_eq!(h.app.crumbs(), ["pods", "port-forwards"]);
    assert_eq!(h.names(), ["web-5f6d8c-7tq9b"]);
    h.key(Key::ctrl('d')).await;
    assert!(h.app.forwards.is_empty());
    assert!(h.names().is_empty());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_err(),
        "stopped listening"
    );
}

#[tokio::test]
async fn a_port_in_use_is_reported_and_dropped() {
    let mut h = Harness::demo().await;
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port();
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed(&format!("F{port}")).await;
    h.press(Code::Enter).await;
    let flash = h.app.flash.as_ref().unwrap();
    assert_eq!(flash.level, app::Level::Error, "{}", flash.text);
    assert!(h.app.forwards.is_empty());
}

#[tokio::test]
async fn label_filters_go_to_the_server_and_esc_clears_them() {
    let fake = fake::demo();
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            ..Startup::default()
        },
    )
    .await;
    h.typed("/-l app=web").await;
    assert_eq!(h.names().len(), 12, "nothing is matched as the selector is typed");
    h.press(Code::Enter).await;
    let (_, scope) = fake.watch_calls().last().cloned().unwrap();
    assert_eq!(scope.labels.as_deref(), Some("app=web"));
    assert_eq!(scope.namespace.as_deref(), Some("shop"));
    assert_eq!(h.runner.open_streams(), BEHIND + 1, "the old watch stopped");
    h.press(Code::Esc).await;
    let (_, scope) = fake.watch_calls().last().cloned().unwrap();
    assert_eq!(scope.labels, None);
    assert_eq!(h.app.crumbs(), ["pods"], "esc cleared the selector, not the view");
}

fn pulses(h: &Harness) -> &app::pulses::PulsesView {
    match h.app.top() {
        Some(View::Pulses(p)) => p,
        other => panic!("not pulses: {other:?}"),
    }
}

#[tokio::test]
async fn pulses_count_each_kind_by_health_and_list_warnings() {
    let mut h = Harness::demo().await;
    h.command("pulses").await;
    assert_eq!(h.app.crumbs(), ["pulses"]);
    let p = pulses(&h);
    let labels: Vec<_> = p.tiles.iter().map(|t| t.label).collect();
    assert_eq!(
        labels,
        [
            "Nodes",
            "Pods",
            "Deployments",
            "StatefulSets",
            "Jobs",
            "CronJobs",
            "PVCs",
            "Argo CD apps",
            "Rollouts"
        ],
        "the kinds the cluster has"
    );
    assert_eq!(p.tiles[0].view.table.total(), 3, "nodes are cluster-wide");
    assert_eq!(p.tiles[1].view.table.health_counts(), [6, 1, 4, 1], "pods in shop");
    assert_eq!(p.tiles[4].view.table.health_counts(), [0, 0, 1, 1], "jobs");
    let headline = p.headline();
    assert_eq!((headline.failing, headline.progressing, headline.nodes_not_ready), (6, 3, 0));
    let pvcs: Vec<&str> = p.tiles[6].breakdown.iter().map(|(t, _)| t.as_str()).collect();
    assert_eq!(pvcs, ["bound 1"]);
    let warnings: Vec<_> = p.warnings.table.visible().map(|r| r.name.clone()).collect();
    assert_eq!(warnings, ["ev-2", "ev-1"], "warnings only, newest first");
    assert_eq!(h.runner.open_streams(), BEHIND + 10);
    h.command("po").await;
    assert_eq!(h.runner.open_streams(), BEHIND + 1, "leaving pulses stops its watches");
}

#[tokio::test]
async fn pulses_count_the_argo_apps_that_deploy_here_wherever_they_live() {
    let mut h = Harness::demo().await;
    h.command("pulses").await;
    let tile = |h: &Harness, label: &str| {
        pulses(h).tiles.iter().position(|t| t.label == label).expect("a tile")
    };
    let apps = tile(&h, "Argo CD apps");
    let parts = |h: &Harness, i: usize| -> Vec<String> {
        pulses(h).tiles[i].breakdown.iter().map(|(t, _)| t.clone()).collect()
    };
    assert_eq!(pulses(&h).tiles[apps].view.table.total(), 2, "both live in argocd");
    assert_eq!(parts(&h, apps), ["sync failed 1", "out of sync 1", "synced 1"]);
    assert_eq!(parts(&h, tile(&h, "Rollouts")), ["paused 1"]);
    while pulses(&h).focus != Some(apps) {
        h.press(Code::Right).await;
    }
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["applications"]);
    let t = &h.app.top_table().unwrap().table;
    assert_eq!(t.filter_text(), "^(shop-cart|shop-web)$");
    assert!(t.faults_only());
    assert_eq!(h.names(), ["shop-cart"]);

    h.command("po default").await;
    h.command("pulses").await;
    assert_eq!(pulses(&h).tiles[apps].view.table.total(), 0, "none deploys into default");
    while pulses(&h).focus != Some(apps) {
        h.press(Code::Right).await;
    }
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pulses"]);
    assert_eq!(h.app.flash.as_ref().unwrap().text, "no Argo CD app deploys into default");
}

#[tokio::test]
async fn a_refused_list_of_every_app_falls_back_to_the_namespaces_own() {
    let mut h = Harness::demo().await;
    h.command("pulses").await;
    let apps = |h: &Harness| {
        let p = pulses(h);
        let tile = p.tiles.iter().find(|t| t.label == "Argo CD apps").unwrap().clone();
        let Source::Kind { watch, scope, .. } = tile.view.source.clone() else { panic!() };
        (watch, scope, tile)
    };
    let (watch, scope, _) = apps(&h);
    assert_eq!(scope.namespace, None);
    let streams = h.runner.open_streams();
    h.feed(Event::Watch(watch, WatchEvent::Stale("applications is forbidden".into())));
    h.settle().await;
    let (again, scope, tile) = apps(&h);
    assert_ne!(again, watch);
    assert_eq!((scope.namespace.as_deref(), tile.deploys_to), (Some("shop"), None));
    assert_eq!(h.runner.open_streams(), streams, "the old watch stopped");
    h.feed(Event::Watch(again, WatchEvent::Stale("applications is forbidden".into())));
    assert_eq!(apps(&h).0, again, "refused there too: no access, and no more tries");
}

#[tokio::test]
async fn repeated_warnings_are_one_line_that_ages_out() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.feed(Event::Tick { now: 10_000 });
    h.command("pulses").await;
    let ev = |uid: &str, at: i64, count: u64, message: &str| {
        let cells = ["1s", "Warning", "BackOff", "pod/web-5f6d8c-7tq9b", message];
        Row::new(uid, Some("shop".into()), uid, cells.map(String::from).to_vec())
            .with_created(Some(at))
            .with_count(Some(count))
    };
    fake.push(
        "events",
        WatchEvent::Changes {
            upserts: vec![ev("ev-8", 9_000, 3, "old"), ev("ev-9", 9_990, 12, "new")],
            deletes: vec!["ev-1".into(), "ev-2".into()],
        },
    );
    h.settle().await;
    let shown = |h: &Harness| -> Vec<Vec<String>> {
        pulses(h).warnings.table.visible().map(|r| r.cells[1..].to_vec()).collect()
    };
    assert_eq!(shown(&h), [["BackOff ×12", "pod/web-5f6d8c-7tq9b", "new"]]);
    fake.push("events", WatchEvent::Changes { upserts: vec![], deletes: vec!["ev-9".into()] });
    h.settle().await;
    assert_eq!(shown(&h), [["BackOff ×3", "pod/web-5f6d8c-7tq9b", "old"]]);
    for now in 0..10 {
        h.feed(Event::Tick { now: 12_601 + now });
    }
    assert!(shown(&h).is_empty(), "older than an hour");
}

#[tokio::test]
async fn pulses_follow_the_namespace_keys_and_describe_warnings() {
    let mut h = Harness::demo().await;
    h.command("pulses").await;
    h.typed("0").await;
    assert_eq!(pulses(&h).namespace, None);
    assert_eq!(pulses(&h).tiles[1].view.table.total(), 13);
    h.typed("d").await;
    assert_eq!(h.app.crumbs(), ["pulses", "describe"]);
}

fn remembered(ns: Option<&str>, favourites: &[&str]) -> app::Remembered {
    app::Remembered {
        namespace: ns.map(String::from),
        favourites: favourites.iter().map(|s| s.to_string()).collect(),
    }
}

#[tokio::test]
async fn namespace_changes_are_remembered_for_the_context() {
    let mut h = Harness::demo().await;
    let effects = h.app.update(Event::Key(Key::char('0')));
    let saved: Vec<_> = effects
        .iter()
        .filter_map(|e| match e {
            app::Effect::Remember { context, state } => Some((context.clone(), state.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(saved, [("kind-dev".to_string(), remembered(None, &["shop"]))]);
    let again = h.app.update(Event::Tick { now: 0 });
    assert!(!again.iter().any(|e| matches!(e, app::Effect::Remember { .. })), "only on a change");
}

#[tokio::test]
async fn switching_context_brings_back_its_namespace() {
    let mut startup = Startup {
        contexts: vec!["kind-dev".into(), "prod-eu".into()],
        context: "kind-dev".into(),
        namespace: Some("shop".into()),
        view: "pods".into(),
        ..Startup::default()
    };
    startup
        .remembered
        .insert("prod-eu".into(), remembered(Some("kube-system"), &["kube-system", "default"]));
    let mut h = Harness::new(fake::demo(), startup).await;
    h.command("ctx").await;
    h.press(Code::Down).await;
    h.press(Code::Enter).await;
    assert_eq!(h.app.namespace.as_deref(), Some("kube-system"));
    assert_eq!(h.app.favourites, ["kube-system", "default"]);
    assert_eq!(h.names(), ["coredns-6f6b679f8f-x2v9d"]);
}

#[tokio::test]
async fn the_picker_waits_for_a_context_then_connects() {
    let mut h = Harness::new(
        fake::demo(),
        Startup {
            contexts: vec!["kind-dev".into(), "prod-eu".into()],
            context: "prod-eu".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            pick_context: Some("no current context; pick one".into()),
            ..Startup::default()
        },
    )
    .await;
    assert_eq!(h.app.crumbs(), ["contexts"]);
    assert_eq!(h.selected(), "prod-eu", "the cursor starts on the current context");
    assert!(
        h.app.top_table().unwrap().table.visible().all(|r| r.cells[1].is_empty()),
        "nothing connected"
    );
    assert!(h.app.flash.as_ref().unwrap().text.contains("pick one"));
    h.command("po").await;
    assert_eq!(h.app.crumbs(), ["contexts"], "resources wait for a context");
    assert!(h.app.flash.as_ref().unwrap().text.contains("pick a context first"));
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pods"]);
    assert_eq!(h.names().len(), 12);
}

#[tokio::test]
async fn p_opens_the_previous_logs_and_g_moves_to_the_ends() {
    let mut h = Harness::demo().await;
    h.typed("G").await;
    assert_eq!(h.selected(), "web-5f6d8c-rx4hn");
    h.typed("g").await;
    assert_eq!(h.selected(), "api-7f9c6d-2xk4q");
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("p").await;
    assert_eq!(h.app.crumbs(), ["pods", "logs"]);
    assert!(logs(&h).previous);
}

#[tokio::test]
async fn an_unknown_first_view_says_so_and_opens_pods() {
    let h = Harness::new(
        fake::demo(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "nope".into(),
            ..Startup::default()
        },
    )
    .await;
    assert_eq!(h.app.crumbs(), ["pods"]);
    assert!(h.app.flash.as_ref().unwrap().text.contains("nope"));
}

#[tokio::test]
async fn enter_on_a_deployment_lists_the_pods_it_selects() {
    let fake = fake::demo();
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "deploy".into(),
            ..Startup::default()
        },
    )
    .await;
    h.press(Code::Enter).await; // api
    assert_eq!(h.app.crumbs(), ["deployments", "pods"]);
    let Source::Kind { scope, about, .. } = &h.app.top_table().unwrap().source else { panic!() };
    assert_eq!(scope.labels.as_deref(), Some("app=api"));
    assert_eq!(scope.namespace.as_deref(), Some("shop"));
    assert_eq!(about.as_deref(), Some("deployment/api"));
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["deployments"]);
}

#[tokio::test]
async fn enter_on_a_node_lists_its_pods_everywhere() {
    let fake = fake::demo();
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "nodes".into(),
            ..Startup::default()
        },
    )
    .await;
    h.press(Code::Enter).await;
    let (kind, scope) = fake.watch_calls().last().cloned().unwrap();
    assert_eq!(kind, "pods");
    assert_eq!(
        (scope.namespace, scope.fields.as_deref()),
        (None, Some("spec.nodeName=kind-control-plane"))
    );
    assert_eq!(h.app.crumbs(), ["nodes", "pods"]);
}

#[tokio::test]
async fn enter_on_a_pod_shows_its_containers_then_logs() {
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pods", "containers"], "even with one container");
    assert_eq!(h.names(), ["web"]);
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pods", "containers", "logs"]);
    h.press(Code::Esc).await;
    h.typed("p").await;
    assert!(logs(&h).previous, "p on a container: previous logs");
}

#[tokio::test]
async fn shift_j_jumps_to_the_owner_and_esc_returns() {
    let mut h = Harness::demo().await;
    h.typed("J").await;
    assert!(h.app.flash.as_ref().unwrap().text.contains("has no owner"));
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("J").await;
    assert_eq!(h.app.crumbs(), ["pods", "deployments"]);
    assert_eq!(h.names(), ["web"], "only the owner");
    h.press(Code::Esc).await;
    assert_eq!(h.app.crumbs(), ["pods"]);
}

#[tokio::test]
async fn brackets_walk_the_typed_commands_and_dash_toggles() {
    let mut h = Harness::demo().await;
    h.command("deploy").await;
    h.command("svc").await;
    h.command("po").await;
    h.typed("[").await;
    assert_eq!(h.app.crumbs(), ["services"]);
    h.typed("[").await;
    assert_eq!(h.app.crumbs(), ["deployments"]);
    h.typed("[").await;
    assert_eq!(h.app.crumbs(), ["deployments"], "nothing before the first");
    h.typed("]]").await;
    assert_eq!(h.app.crumbs(), ["pods"]);
    h.typed("-").await;
    assert_eq!(h.app.crumbs(), ["services"], "the view before the last move");
    h.typed("-").await;
    assert_eq!(h.app.crumbs(), ["pods"], "and back");
}

#[tokio::test]
async fn commands_take_a_namespace_a_filter_and_labels_in_any_order() {
    let fake = fake::demo();
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            ..Startup::default()
        },
    )
    .await;
    h.command("po /web app=web shop").await;
    let (_, scope) = fake.watch_calls().last().cloned().unwrap();
    assert_eq!(
        (scope.namespace.as_deref(), scope.labels.as_deref()),
        (Some("shop"), Some("app=web"))
    );
    assert_eq!(h.app.top_table().unwrap().table.filter_text(), "web");
    h.command("po all").await;
    assert_eq!(h.app.namespace, None);
}

#[tokio::test]
async fn ctx_with_a_name_switches_at_once() {
    let mut h = Harness::demo().await;
    h.command("ctx nope").await;
    assert!(h.app.flash.as_ref().unwrap().text.contains("no context named"));
    h.command("ctx prod-eu").await;
    assert_eq!(h.app.info.context, "kind-dev", "the fake answers as kind-dev once connected");
    assert!(h.app.flash.as_ref().unwrap().text.contains("Switched"));
}

#[tokio::test]
async fn the_prompt_offers_recent_commands_then_namespaces() {
    let mut h = Harness::demo().await;
    h.command("deploy").await;
    h.command("svc").await;
    h.typed(":").await;
    let names: Vec<_> = h
        .app
        .prompt
        .as_ref()
        .unwrap()
        .suggestions
        .iter()
        .map(|s| s.suggestion.name.clone())
        .collect();
    assert_eq!(names, ["svc", "deploy"], "newest first");
    h.typed("po ").await;
    let names: Vec<_> = h
        .app
        .prompt
        .as_ref()
        .unwrap()
        .suggestions
        .iter()
        .map(|s| s.suggestion.name.clone())
        .collect();
    assert_eq!(names, ["po all", "po shop"]);
    h.typed("s").await;
    assert_eq!(h.app.ghost().as_deref(), Some("hop"));
}

#[tokio::test]
async fn ctrl_space_marks_a_range_and_ctrl_backslash_clears() {
    let mut h = Harness::demo().await;
    h.typed(" ").await; // api-…2xk4q, cursor moves on
    h.press(Code::Down).await;
    h.press(Code::Down).await;
    h.key(Key::ctrl(' ')).await;
    assert_eq!(h.app.top_table().unwrap().table.marked().count(), 4);
    h.key(Key::ctrl('4')).await;
    assert_eq!(h.app.top_table().unwrap().table.marked().count(), 0);
}

#[tokio::test]
async fn pods_get_cpu_and_mem_from_metrics_and_keep_them_through_updates() {
    let fake = fake::demo();
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            ..Startup::default()
        },
    )
    .await;
    let t = &h.app.top_table().unwrap().table;
    assert_eq!(&t.columns()[t.columns().len() - 2..], ["CPU", "MEM"]);
    let web = t.visible().find(|r| r.name == "web-5f6d8c-7tq9b").unwrap();
    assert_eq!(&web.cells[web.cells.len() - 2..], ["200m", "128Mi"]);
    // A watch update keeps the metric cells.
    let mut row = web.clone();
    row.cells.truncate(t.columns().len() - 2);
    row.cells[2] = "Terminating".into();
    fake.push("pods", WatchEvent::Changes { upserts: vec![row], deletes: vec![] });
    h.settle().await;
    let t = &h.app.top_table().unwrap().table;
    let web = t.visible().find(|r| r.name == "web-5f6d8c-7tq9b").unwrap();
    assert_eq!(
        (web.cells[2].as_str(), web.cells.last().unwrap().as_str()),
        ("Terminating", "128Mi")
    );
    h.typed("MM").await;
    assert!(h.names()[0].starts_with("web-"), "sorted by memory, largest first: {:?}", h.names());
}

#[tokio::test]
async fn no_metrics_server_no_columns() {
    let fake =
        cluster::fake::FakeCluster::new().with_kinds(cluster::fake::builtin_kinds()).with_table(
            "pods",
            &["NAME", "STATUS"],
            vec![Row::new("u", Some("shop".into()), "a", vec!["a".into(), "Running".into()])],
        );
    let h = Harness::new(
        fake,
        Startup {
            context: "x".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            ..Startup::default()
        },
    )
    .await;
    assert_eq!(h.app.top_table().unwrap().table.columns(), ["NAME", "STATUS"]);
}

#[tokio::test]
async fn nodes_count_their_pods_while_open() {
    let fake = fake::demo();
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "nodes".into(),
            ..Startup::default()
        },
    )
    .await;
    let t = &h.app.top_table().unwrap().table;
    let pods = t.columns().iter().position(|c| c == "PODS").expect("a PODS column");
    let count = |t: &model::table::Table, node: &str| {
        t.visible().find(|r| r.name == node).map(|r| r.cells[pods].clone()).unwrap()
    };
    assert_eq!(count(t, "kind-worker"), "6");
    assert_eq!(count(t, "kind-worker2"), "5");
    assert_eq!(count(t, "kind-control-plane"), "1");
    assert_eq!(h.runner.open_streams(), BEHIND + 2, "the nodes and the pods behind PODS");
    fake.push("pods", WatchEvent::Changes { upserts: vec![], deletes: vec!["uid-coredns".into()] });
    h.settle().await;
    assert_eq!(count(&h.app.top_table().unwrap().table, "kind-control-plane"), "0");
    h.command("po").await;
    assert_eq!(
        h.runner.open_streams(),
        BEHIND + 1,
        "the pod count's watch stopped with the nodes table"
    );
}

fn text(h: &Harness) -> &app::TextView {
    match h.app.top() {
        Some(View::Text(t)) => t,
        other => panic!("not a text view: {other:?}"),
    }
}

#[tokio::test]
async fn help_opens_on_the_current_views_keys_and_slash_searches_it() {
    let mut h = Harness::demo().await;
    h.typed("?").await;
    assert_eq!(
        text(&h).lines[..3],
        ["Here (pods)", "  enter          Containers", "  d              Describe"]
    );
    let sections = |h: &Harness| -> Vec<String> {
        text(h).lines.iter().filter(|l| l.starts_with(char::is_uppercase)).cloned().collect()
    };
    assert_eq!(sections(&h)[1], "Tables");
    h.typed("/marks").await;
    h.press(Code::Enter).await;
    assert_eq!(text(&h).shown_lines(0, 10), ["  ctrl-\\         clear the marks"]);
    h.press(Code::Esc).await;
    assert!(text(&h).filter.is_empty(), "esc clears the search first");
    assert_eq!(h.app.crumbs(), ["pods", "help"]);
    h.press(Code::Esc).await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("l").await;
    h.typed("?").await;
    assert_eq!(sections(&h)[..2], ["Here (logs)", "Logs"]);
}

/// The lines of the help's first section, for the view `?` was pressed on,
/// that name a digit.
fn digits_here(h: &Harness) -> Vec<String> {
    let lines = &text(h).lines;
    assert!(lines[0].starts_with("Here ("), "{lines:?}");
    let here = lines.iter().take_while(|l| !l.is_empty());
    here.filter(|l| l.trim_start().starts_with(|c: char| c.is_ascii_digit())).cloned().collect()
}

#[tokio::test]
async fn help_names_every_namespace_key_of_a_table() {
    let mut h = Harness::demo().await;
    h.app.favourites = (1..=9).map(|i| format!("team-{i}")).collect();
    h.typed("?").await;
    let mut want = vec![format!("  {:<14} all", 0)];
    want.extend((1..=9).map(|i| format!("  {i:<14} team-{i}")));
    assert_eq!(digits_here(&h), want);
}

#[tokio::test]
async fn help_names_the_time_windows_of_a_log() {
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("l").await;
    h.typed("?").await;
    let windows = ["tail", "last 1m", "last 5m", "last 15m", "last 1h", "last 6h"];
    let want: Vec<String> =
        windows.iter().enumerate().map(|(i, w)| format!("  {i:<14} {w}")).collect();
    assert_eq!(digits_here(&h), want);
}

#[tokio::test]
async fn help_names_no_digits_where_they_do_nothing() {
    let mut h = Harness::demo().await;
    h.app.favourites = vec!["shop".into(), "default".into()];
    h.typed("d").await;
    h.typed("?").await;
    assert_eq!(h.app.crumbs(), ["pods", "describe", "help"]);
    assert_eq!(digits_here(&h), [""; 0]);
    // A cluster-wide table.
    h.command("no").await;
    h.typed("?").await;
    assert_eq!(h.app.crumbs(), ["nodes", "help"]);
    assert_eq!(digits_here(&h), [""; 0]);
}

#[tokio::test]
async fn slash_searches_describe() {
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("d").await;
    h.typed("/image").await;
    h.press(Code::Enter).await;
    assert_eq!(text(&h).shown_lines(0, 10), ["    Image:          nginx:1.27"]);
}

#[tokio::test]
async fn a_failed_health_check_marks_tables_and_recovery_restarts_watches() {
    let mut h = Harness::demo().await;
    h.feed(Event::Tick { now: 500 });
    h.feed(Event::Pong(Err("no answer in 5s".into())));
    let t = h.app.top_table().unwrap();
    assert!(t.stale.as_deref().unwrap().starts_with("server not answering"));
    assert!(h.app.unreachable());
    h.feed(Event::Pong(Ok(())));
    h.settle().await;
    let t = h.app.top_table().unwrap();
    assert!(t.stale.is_none() && t.stale_since.is_none(), "the watch was started again");
    assert_eq!(h.names().len(), 12);
    assert_eq!(h.runner.open_streams(), BEHIND + 1);
}

#[tokio::test]
async fn logs_filter_with_slash_and_bang() {
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("l").await;
    h.typed("!").await;
    assert_eq!(logs(&h).buffer.visible_len(), 2, "WARN and ERROR");
    h.typed("/timed").await;
    h.press(Code::Enter).await;
    assert_eq!(logs(&h).buffer.visible(0).unwrap().text, "ERROR upstream timed out");
    h.press(Code::Esc).await;
    assert!(logs(&h).buffer.filter_text().is_empty());
    h.press(Code::Esc).await;
    assert!(!logs(&h).buffer.errors_only());
    assert_eq!(h.app.crumbs(), ["pods", "logs"], "esc cleared the filters before leaving");
}

#[tokio::test]
async fn number_keys_pick_a_log_time_window() {
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("l").await;
    let effects = h.app.update(Event::Key(Key::char('2')));
    let request = effects.iter().find_map(|e| match e {
        app::Effect::Logs { request, .. } => Some(request.clone()),
        _ => None,
    });
    assert_eq!(request.and_then(|r| r.since_seconds), Some(300));
    assert_eq!(logs(&h).since.map(|(_, l)| l), Some("5m"));
    h.typed("0").await;
    assert_eq!(logs(&h).since, None);
}

#[tokio::test]
async fn log_notes_show_between_the_lines() {
    let fake = fake::demo();
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            ..Startup::default()
        },
    )
    .await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("l").await;
    fake.push_log("shop", "web-5f6d8c-7tq9b", "web", LogEvent::Note("reconnected".into()));
    h.settle().await;
    let b = &logs(&h).buffer;
    let last = b.visible(b.visible_len() - 1).unwrap();
    assert!(last.note && last.text == "— reconnected —");
}

#[tokio::test]
async fn l_on_a_pod_with_several_containers_shows_them_all_and_c_cycles() {
    let fake = fake::demo()
        .with_logs(
            "shop",
            "db-0",
            "postgres",
            &["2026-12-26T10:00:01Z INFO pg one", "2026-12-26T10:00:03Z INFO pg three"],
        )
        .with_logs("shop", "db-0", "metrics", &["2026-12-26T10:00:02Z INFO scraped"]);
    let mut h = Harness::new(
        fake,
        Startup {
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            ..Startup::default()
        },
    )
    .await;
    h.typed("/db-0").await;
    h.press(Code::Enter).await;
    h.typed("l").await;
    assert_eq!(h.app.crumbs(), ["pods", "logs"], "no picker: every container at once");
    let l = logs(&h);
    assert!(l.all);
    let lines: Vec<_> = (0..l.buffer.visible_len())
        .map(|i| {
            let line = l.buffer.visible(i).unwrap();
            format!("{} {}", line.source.clone().unwrap_or_default(), line.text)
        })
        .collect();
    assert_eq!(lines, ["postgres INFO pg one", "metrics INFO scraped", "postgres INFO pg three"]);
    assert_eq!(h.runner.open_streams(), BEHIND + 3, "the pods watch and a stream per container");
    h.typed("c").await;
    assert_eq!((logs(&h).all, logs(&h).container.as_str()), (false, "postgres"));
    h.typed("c").await;
    assert_eq!(logs(&h).container, "metrics");
    h.typed("c").await;
    assert!(logs(&h).all, "back to all after the last");
    h.press(Code::Esc).await;
    assert_eq!(h.runner.open_streams(), BEHIND + 1, "every stream stopped");
}

#[tokio::test]
async fn ctrl_k_kills_pods_with_no_grace_period_after_asking() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.key(Key::ctrl('k')).await;
    let d = h.app.dialog.as_ref().unwrap();
    assert_eq!(
        (d.title.as_str(), d.lines[0].as_str()),
        ("Kill", "Kill pod shop/api-7f9c6d-2xk4q?")
    );
    h.typed("y").await;
    assert_eq!(fake.killed()[0].name, "api-7f9c6d-2xk4q");
    assert_eq!(h.app.flash.as_ref().unwrap().text, "Killed api-7f9c6d-2xk4q");
    h.command("deploy").await;
    h.key(Key::ctrl('k')).await;
    assert!(h.app.dialog.is_none(), "only pods are killed");
}

#[tokio::test]
async fn u_cordons_and_r_drains_a_node_after_asking() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.command("nodes").await;
    h.typed("u").await;
    assert_eq!(h.app.dialog.as_ref().unwrap().title, "Cordon");
    h.typed("y").await;
    h.typed("r").await;
    assert_eq!(h.app.dialog.as_ref().unwrap().title, "Drain");
    h.typed("y").await;
    assert_eq!(fake.node_calls(), ["cordon kind-control-plane", "drain kind-control-plane"]);
    assert!(h.app.flash.as_ref().unwrap().text.starts_with("Drained kind-control-plane"));
}

#[tokio::test]
async fn a_cordoned_node_offers_to_uncordon_and_production_drains_are_typed() {
    let fake = fake::demo();
    let mut h = on("prod-eu", fake.clone(), false).await;
    h.command("nodes").await;
    let id = match &h.app.top_table().unwrap().source {
        Source::Kind { watch, .. } => *watch,
        _ => unreachable!(),
    };
    let row = Row::new(
        "uid-node-kind-worker",
        None,
        "kind-worker",
        ["kind-worker", "Ready,SchedulingDisabled", "<none>", "6h", "v1.31.0"]
            .map(String::from)
            .to_vec(),
    );
    h.feed(Event::Watch(id, WatchEvent::Changes { upserts: vec![row], deletes: vec![] }));
    h.typed("/SchedulingDisabled").await;
    h.press(Code::Enter).await;
    h.typed("u").await;
    assert_eq!(h.app.dialog.as_ref().unwrap().title, "Uncordon");
    h.press(Code::Esc).await;
    h.typed("r").await;
    assert_eq!(h.app.dialog.as_ref().unwrap().expect.as_deref(), Some("kind-worker"));
}

#[tokio::test]
async fn t_runs_a_cronjob_after_asking() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.command("cj").await;
    h.typed("t").await;
    assert_eq!(h.app.dialog.as_ref().unwrap().lines[0], "Run cronjob shop/nightly-report now?");
    h.typed("y").await;
    assert_eq!(fake.node_calls(), ["trigger nightly-report"]);
    assert_eq!(h.app.flash.as_ref().unwrap().text, "Started job nightly-report-manual-1");
}

#[tokio::test]
async fn ctrl_l_rolls_a_deployment_back_after_naming_the_revision() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.command("deploy").await;
    h.key(Key::ctrl('l')).await;
    let d = h.app.dialog.as_ref().expect("a dialog");
    assert_eq!(d.lines[0], "Roll back deployment shop/api to revision 2 (now 3)?");
    assert_eq!(d.lines[1], "Images: web:1.0");
    h.typed("y").await;
    assert_eq!(fake.node_calls(), ["rollback api to 2"]);
    assert_eq!(h.app.flash.as_ref().unwrap().text, "Rolled back api to revision 2");
}

#[tokio::test]
async fn shift_f_on_a_service_forwards_and_is_counted_in_the_header() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut h = Harness::demo().await;
    h.command("svc").await;
    h.typed("F").await;
    let d = h.app.dialog.as_ref().expect("a dialog");
    assert_eq!(d.lines[0], "Forward a local port to service shop/web");
    assert_eq!(d.input, "80:80", "prefilled from the service port");
    let port = free_port();
    h.press(Code::Backspace).await;
    h.press(Code::Backspace).await;
    h.press(Code::Backspace).await;
    h.press(Code::Backspace).await;
    h.press(Code::Backspace).await;
    h.typed(&format!("{port}:80")).await;
    h.press(Code::Enter).await;
    let mut socket = tokio::net::TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    socket.write_all(b"ping").await.unwrap();
    let mut buf = [0u8; 4];
    socket.read_exact(&mut buf).await.unwrap();
    assert_eq!(&buf, b"ping");
    assert!(h.app.forwards[0].service);
    h.command("pf").await;
    assert_eq!(h.app.top_table().unwrap().table.rows().next().unwrap().cells[1], "svc/web");
}

#[tokio::test]
async fn shift_x_explains_the_selected_object_and_r_refreshes() {
    let mut h = Harness::demo().await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    h.typed("X").await;
    assert_eq!(h.app.crumbs(), ["pods", "explain"]);
    let Some(app::View::Text(t)) = h.app.stack.last() else { panic!("a text view") };
    assert_eq!(t.lines[0], "explain pods/web-5f6d8c-7tq9b · 1 finding");
    h.typed("r").await;
    let Some(app::View::Text(t)) = h.app.stack.last() else { panic!("a text view") };
    assert!(!t.loading && t.lines.len() == 5);
}

#[tokio::test]
async fn h_lists_a_deployments_revisions_newest_first_and_c_copies_images() {
    let mut h = Harness::demo().await;
    h.command("deploy").await;
    h.typed("h").await;
    assert_eq!(h.app.crumbs(), ["deployments", "history"]);
    assert_eq!(h.names(), ["10", "9", "8"]);
    let row = h.app.top_table().unwrap().table.selected().unwrap().cells.clone();
    assert_eq!(row[2..], ["web:1.2 +1", "2/2", "◆ current"]);
    let effects = h.app.update(app::Event::Key(Key::char('c')));
    assert_eq!(effects, [app::Effect::Copy("web:1.2\nsidecar:3".into())]);
}

#[tokio::test]
async fn h_on_a_rollout_says_what_each_revision_is_to_it() {
    let mut h = Harness::demo().await;
    h.command("ro").await;
    h.typed("h").await;
    assert_eq!(h.app.crumbs(), ["rollouts", "history"]);
    let table = &h.app.top_table().unwrap().table;
    let states: Vec<&str> = table.visible().map(|r| r.cells[4].as_str()).collect();
    assert_eq!(states, ["◆ stable", "old", "old"]);
}

#[tokio::test]
async fn x_draws_the_tree_and_l_opens_the_container_logs() {
    let mut h = Harness::demo().await;
    h.command("deploy").await;
    h.typed("x").await;
    assert_eq!(h.app.crumbs(), ["deployments", "xray"]);
    let Some(app::View::Xray(x)) = h.app.stack.last() else { panic!("an xray view") };
    let drawn: Vec<String> = x.shown().map(|(n, p)| format!("{p}{} {}", n.kind, n.name)).collect();
    assert_eq!(drawn[..3], ["deployments api", "├─ Pod api-1", "│  └─ Container app"]);
    h.press(Code::Down).await;
    h.press(Code::Down).await;
    h.typed("l").await;
    assert_eq!(h.app.crumbs(), ["deployments", "xray", "logs"]);
    h.press(Code::Esc).await;
    // `enter` does the same on a container.
    h.command("deploy").await;
    h.typed("x").await;
    h.press(Code::Down).await;
    assert!(h.app.view_hints().contains(&("enter", "Containers")));
    h.press(Code::Down).await;
    assert!(h.app.view_hints().contains(&("enter", "Logs")));
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["deployments", "xray", "logs"]);
    let Some(app::View::Logs(l)) = h.app.stack.last() else { panic!("logs") };
    assert_eq!((l.pod.as_str(), l.container.as_str()), ("api-1", "app"));
    h.command("xray deploy all").await;
    let Some(app::View::Xray(x)) = h.app.stack.last() else { panic!("an xray view") };
    assert_eq!((x.name.as_deref(), x.namespace.as_deref()), (None, None));
}

#[tokio::test]
async fn helm_lists_releases_their_revisions_and_masked_values() {
    let mut h = Harness::demo().await;
    h.command("helm").await;
    assert_eq!(h.app.crumbs(), ["pods", "helm"]);
    assert_eq!(h.names(), ["web"]);
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pods", "helm", "history"]);
    assert_eq!(h.names(), ["3", "2", "1"]);
    let status = h.app.top_table().unwrap().table.selected().unwrap().cells[2].clone();
    assert_eq!(status, "◆ deployed");
    h.typed("v").await;
    let text = |h: &Harness| match h.app.stack.last() {
        Some(app::View::Text(t)) => t.lines.join("\n"),
        _ => panic!("a text view"),
    };
    assert_eq!(text(&h), "db:\n  password: ••••\nrevision: 3");
    h.typed("x").await;
    assert!(h.app.dialog.is_some() && !text(&h).contains("hunter2"), "x asks first");
    h.press(Code::Esc).await;
    assert!(!text(&h).contains("hunter2"));
    h.typed("xy").await;
    assert!(text(&h).contains("hunter2"), "x reveals");
    h.typed("a").await;
    assert!(text(&h).contains("host: db"), "a shows the computed values");
    let Some(app::View::Text(t)) = h.app.stack.last() else { unreachable!() };
    assert_eq!(
        t.helm.as_ref().unwrap().title(),
        "values: web rev 3 (computed) · shown as they are"
    );
}

#[tokio::test]
async fn helm_d_compares_with_the_revision_before_or_two_marked() {
    let mut h = Harness::demo().await;
    h.command("helm").await;
    h.press(Code::Enter).await;
    h.typed("D").await;
    let title = |h: &Harness| match h.app.stack.last() {
        Some(app::View::Text(t)) => t.helm.as_ref().unwrap().title(),
        _ => panic!("a text view"),
    };
    assert_eq!(title(&h), "compare: web rev 2 → 3");
    h.press(Code::Esc).await;
    h.typed(" ").await; // marks 3, moves to 2
    h.press(Code::Down).await;
    h.typed(" ").await; // marks 1
    h.typed("D").await;
    assert_eq!(title(&h), "compare: web rev 1 → 3");
    h.press(Code::Esc).await;
    h.press(Code::End).await;
    h.key(Key::ctrl('\\')).await;
    h.typed("D").await;
    assert_eq!(
        h.app.flash.as_ref().unwrap().text,
        "revision 1 is the first: there is none before it"
    );
}

#[tokio::test]
async fn can_i_lists_the_verbs_for_the_kind_on_top_and_answers_one_question() {
    let mut h = Harness::demo().await;
    h.command("can-i").await;
    assert_eq!(h.app.crumbs(), ["pods", "can-i"]);
    let table = &h.app.top_table().unwrap().table;
    let mut rows: Vec<_> = table.rows().collect();
    rows.sort_by(|a, b| a.uid.cmp(&b.uid));
    let summary: Vec<String> =
        rows.iter().map(|r| format!("{} {} {}", r.cells[0], r.cells[1], r.cells[2])).collect();
    assert_eq!(summary[6], "delete pods no");
    assert_eq!(summary[7], "create pods/exec yes");
    assert_eq!(rows[6].health, model::health::Health::Error);
    h.command("can-i get po/log all").await;
    assert_eq!(h.app.flash.as_ref().unwrap().text, "yes: you can get pods/log in all namespaces");
    h.command("can-i delete pods").await;
    assert_eq!(h.app.flash.as_ref().unwrap().text, "no: you can't delete pods in shop");
}

#[tokio::test]
async fn config_shows_the_settings_in_effect_and_e_edits_the_file() {
    let config = app::docs::ConfigInfo {
        path: Some("/home/u/.config/k9s-rs/config.toml".into()),
        exists: true,
        per_context: [(
            "kind-dev".to_string(),
            app::docs::ContextInfo {
                namespace: Some(("shop".into(), "[contexts.\"kind-dev\"]".into())),
                ..Default::default()
            },
        )]
        .into(),
        ..Default::default()
    };
    let mut h = Harness::new(
        fake::demo(),
        Startup { context: "kind-dev".into(), view: "pods".into(), config, ..Startup::default() },
    )
    .await;
    h.command("config").await;
    let Some(app::View::Text(t)) = h.app.stack.last() else { panic!("a text view") };
    assert_eq!(t.lines[0], "Config file: /home/u/.config/k9s-rs/config.toml");
    assert!(t.lines.iter().any(|l| l.contains("shop") && l.ends_with("[contexts.\"kind-dev\"]")));
    let effects = h.app.update(app::Event::Key(Key::char('e')));
    assert_eq!(
        effects,
        [app::Effect::EditConfig { path: "/home/u/.config/k9s-rs/config.toml".into() }]
    );
}

#[tokio::test]
async fn pulses_tiles_take_the_cursor_and_open_their_kind_with_faults() {
    let mut h = Harness::demo().await;
    h.command("pulses").await;
    assert_eq!(pulses(&h).focus, Some(0), "the first tile");
    h.press(Code::Right).await;
    assert_eq!(pulses(&h).focus, Some(1));
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pods"]);
    assert!(h.app.top_table().unwrap().table.faults_only(), "pods has failing rows");
    h.command("pulses").await;
    while pulses(&h).focus.is_some() {
        h.press(Code::Down).await;
    }
    assert_eq!(pulses(&h).focus, None, "down past the tiles reaches the warnings");
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pods"]);
    assert_eq!(h.app.top_table().unwrap().table.filter_text(), "^checkout-6c4f9b-lw8rd$");
    assert_eq!(h.names(), ["checkout-6c4f9b-lw8rd"]);
}

#[tokio::test]
async fn argo_apps_are_coloured_by_health_sync_and_last_sync() {
    let mut h = Harness::demo().await;
    h.command("app argocd").await;
    let table = &h.app.top_table().unwrap().table;
    let health = |name: &str| table.rows().find(|r| r.name == name).unwrap().health;
    assert_eq!(health("shop-web"), model::health::Health::Ok);
    assert_eq!(health("shop-cart"), model::health::Health::Error, "a failed last sync");
    h.command("ro shop").await;
    assert_eq!(
        h.app.top_table().unwrap().table.selected().unwrap().health,
        model::health::Health::Warn
    );
}

#[tokio::test]
async fn enter_on_an_app_lists_its_resources_and_opens_them() {
    let mut h = Harness::demo().await;
    h.command("app argocd").await;
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["applications", "resources"]);
    let mut names = h.names();
    names.sort();
    assert_eq!(names, ["cart-settings", "checkout-canary", "web"]);
    h.typed("/cart").await;
    h.press(Code::Enter).await;
    h.press(Code::Enter).await;
    assert_eq!(
        h.app.flash.as_ref().unwrap().text,
        "ConfigMap shop/cart-settings doesn't exist yet"
    );
    h.press(Code::Esc).await;
    h.typed("/Deploy").await;
    h.press(Code::Enter).await;
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["deployments"]);
    assert_eq!(h.app.top_table().unwrap().table.filter_text(), "^web$");
    assert_eq!(h.names(), ["web"]);
}

#[tokio::test]
async fn h_on_an_app_lists_deploys_and_c_copies_the_compare_link() {
    let mut h = Harness::demo().await;
    h.command("app argocd").await;
    h.typed("h").await;
    assert_eq!(h.app.crumbs(), ["applications", "history"]);
    let rows: Vec<String> =
        h.app.top_table().unwrap().table.visible().map(|r| r.cells[1].clone()).collect();
    assert_eq!(rows, ["◆ 75e500a", "3b2c1d0", "3b2c1d0"]);
    let effects = h.app.update(app::Event::Key(Key::char('c')));
    assert_eq!(
        effects,
        [app::Effect::Copy(
            "https://github.com/example/shop-config/compare/3b2c1d0e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c...75e500a1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7".into()
        )]
    );
    let effects = h.app.update(app::Event::Key(Key::char('C')));
    assert_eq!(
        effects,
        [app::Effect::Copy("https://github.com/example/shop-config/commit/75e500a1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7".into())]
    );
}

#[tokio::test]
async fn d_on_an_apps_resource_shows_its_drift_and_diff_says_where_it_works() {
    let mut h = Harness::demo().await;
    h.command("diff").await;
    assert_eq!(
        h.app.flash.as_ref().unwrap().text,
        ":diff works on an Argo CD app's resources (enter on an app)"
    );
    h.command("app argocd").await;
    h.press(Code::Enter).await;
    h.typed("/Deploy").await;
    h.press(Code::Enter).await;
    h.typed("D").await;
    assert_eq!(h.app.crumbs(), ["applications", "resources", "drift"]);
    let Some(app::View::Text(t)) = h.app.stack.last() else { panic!("a text view") };
    assert_eq!(t.lines[0], "drift: web · 1 field changed outside git");
    h.typed("r").await;
    let Some(app::View::Text(t)) = h.app.stack.last() else { panic!("a text view") };
    assert!(!t.loading && t.lines.len() == 5);
}

#[tokio::test]
async fn argo_apps_sync_and_rollouts_promote_after_asking_unless_read_only() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.command("app argocd").await;
    h.typed("/cart").await;
    h.press(Code::Enter).await;
    h.typed("s").await;
    let d = h.app.dialog.as_ref().expect("a dialog");
    assert_eq!(
        d.lines[0],
        "Sync OutOfSync app argocd/shop-cart to each source's targetRevision? prune: off"
    );
    h.typed("y").await;
    h.command("ro shop").await;
    h.typed("p").await;
    assert_eq!(
        h.app.dialog.as_ref().unwrap().lines[0],
        "Promote rollout shop/checkout-canary past step 1/4 (20%)?"
    );
    h.typed("y").await;
    assert_eq!(fake.node_calls(), ["Sync shop-cart", "Promote checkout-canary"]);

    let mut ro = on("kind-dev", fake::demo(), true).await;
    ro.command("ro shop").await;
    ro.typed("a").await;
    assert!(ro.app.dialog.is_none());
    assert_eq!(ro.app.flash.as_ref().unwrap().text, "kind-dev is read-only: nothing is changed");
}

#[tokio::test]
async fn r_on_a_rollout_among_an_apps_resources_retries_it_and_refreshes_elsewhere() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.command("app argocd").await;
    h.press(Code::Enter).await;
    h.typed("/Rollout").await;
    h.press(Code::Enter).await;
    assert!(h.app.view_hints().contains(&("r", "Retry")));
    h.typed("r").await;
    let d = h.app.dialog.as_ref().expect("a dialog");
    assert_eq!(d.lines[0], "Retry rollout shop/checkout-canary's aborted update?");
    h.typed("y").await;
    assert_eq!(fake.node_calls(), ["Retry checkout-canary"]);
    h.press(Code::Esc).await;
    h.typed("/Deploy").await;
    h.press(Code::Enter).await;
    assert!(h.app.view_hints().contains(&("r", "Refresh")));
    let effects = h.app.update(app::Event::Key(Key::char('r')));
    assert!(matches!(effects.as_slice(), [app::Effect::AppResources { .. }]), "{effects:?}");
    assert!(h.app.dialog.is_none());

    let mut ro = on("kind-dev", fake::demo(), true).await;
    ro.command("app argocd").await;
    ro.press(Code::Enter).await;
    ro.typed("/Rollout").await;
    ro.press(Code::Enter).await;
    ro.typed("r").await;
    assert!(ro.app.dialog.is_none());
    assert_eq!(ro.app.flash.as_ref().unwrap().text, "kind-dev is read-only: nothing is changed");
}

#[tokio::test]
async fn a_guardrail_on_retry_covers_a_rollout_among_an_apps_resources() {
    let mut h = Harness::new(
        fake::demo(),
        Startup {
            contexts: vec!["kind-dev".into()],
            context: "kind-dev".into(),
            namespace: Some("argocd".into()),
            view: "applications".into(),
            guardrails: vec![app::guard::Rule {
                actions: vec!["retry".into()],
                type_name: true,
                reason: Some("look first".into()),
                ..Default::default()
            }],
            ..Startup::default()
        },
    )
    .await;
    h.press(Code::Enter).await;
    h.typed("/Rollout").await;
    h.press(Code::Enter).await;
    h.typed("r").await;
    assert_eq!(h.app.dialog.as_ref().unwrap().expect.as_deref(), Some("checkout-canary"));
}

#[tokio::test]
async fn rollout_keys_leave_an_app_on_another_cluster_alone() {
    let mut h = Harness::demo().await;
    h.command("app argocd").await;
    h.press(Code::Enter).await;
    let Source::AppResources { id, resources, .. } = &h.app.top_table().unwrap().source else {
        panic!("an app's resources")
    };
    let (id, mut there) = (*id, resources.clone());
    there.remote = Some("eu-2".into());
    h.feed(Event::AppResources(id, Ok(there)));
    h.typed("/Rollout").await;
    h.press(Code::Enter).await;
    h.typed("r").await;
    assert!(h.app.dialog.is_none(), "a rollout of that name here is another one");
    assert_eq!(
        h.app.flash.as_ref().unwrap().text,
        "Rollout shop/checkout-canary is in cluster eu-2: not opened here"
    );
}

#[tokio::test]
async fn dialogs_on_an_object_argo_cd_manages_say_what_argo_will_do() {
    let mut h = Harness::demo().await;
    h.command("deploy").await;
    h.typed("/^web").await;
    h.press(Code::Enter).await;
    h.key(Key::ctrl('d')).await;
    let d = h.app.dialog.as_ref().expect("a dialog");
    assert_eq!(d.lines[1], "Argo CD app shop-web (self-heal) will recreate it.");
    h.press(Code::Esc).await;
    h.typed("r").await;
    assert_eq!(
        h.app.dialog.as_ref().unwrap().lines[1],
        "Argo CD app shop-web (self-heal) will undo this."
    );
    h.press(Code::Esc).await;
    h.press(Code::Esc).await; // clears the filter
    h.typed("/^api").await;
    h.press(Code::Enter).await;
    h.key(Key::ctrl('d')).await;
    assert!(!h.app.dialog.as_ref().unwrap().lines.iter().any(|l| l.contains("Argo CD")));
}

#[tokio::test]
async fn skin_switches_the_colours_and_names_the_choices() {
    let mut h = Harness::new(
        fake::demo(),
        Startup {
            contexts: vec!["kind-dev".into(), "prod-eu".into()],
            context: "kind-dev".into(),
            view: "pods".into(),
            skin: "classic".into(),
            context_skins: [("prod-eu".to_string(), "high-contrast".to_string())].into(),
            ..Startup::default()
        },
    )
    .await;
    assert_eq!(h.app.skin(), "classic");
    h.command("skin").await;
    assert_eq!(
        h.app.flash.as_ref().unwrap().text,
        "skins: classic, dark, light, high-contrast (now classic)"
    );
    h.command("skin light").await;
    assert_eq!(h.app.skin(), "light");
    h.command("skin neon").await;
    assert!(h.app.flash.as_ref().unwrap().text.starts_with("no skin named \"neon\""));
    assert_eq!(h.app.skin(), "light");
    h.command("ctx prod-eu").await;
    assert_eq!(h.app.skin(), "high-contrast", "the context's skin on a switch");
}

#[tokio::test]
async fn guardrails_deny_or_want_the_name_typed_before_any_dialog() {
    let rule = |actions: &[&str], deny: bool, reason: &str| app::guard::Rule {
        contexts: vec!["*prod*".into()],
        resources: vec!["deploy".into()],
        actions: actions.iter().map(|a| a.to_string()).collect(),
        deny,
        type_name: !deny,
        reason: Some(reason.into()),
        ..Default::default()
    };
    let info = model::feed::ClusterInfo { context: "prod-eu".into(), ..Default::default() };
    let fake = fake::demo().with_info(info);
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            contexts: vec!["prod-eu".into()],
            context: "prod-eu".into(),
            namespace: Some("shop".into()),
            view: "deploy".into(),
            guardrails: vec![
                rule(&["delete", "rollback"], true, "never in prod"),
                rule(&["scale", "edit"], false, "slow down"),
            ],
            ..Startup::default()
        },
    )
    .await;
    h.key(Key::ctrl('d')).await;
    assert!(h.app.dialog.is_none());
    assert_eq!(h.app.flash.as_ref().unwrap().text, "blocked by guardrail: never in prod");
    h.key(Key::ctrl('l')).await;
    assert_eq!(h.app.flash.as_ref().unwrap().text, "blocked by guardrail: never in prod");
    assert!(h.app.dialog.is_none(), "a denied rollback asks nothing");
    h.typed("s").await;
    let d = h.app.dialog.as_ref().expect("scale still asks");
    assert_eq!(d.lines.last().unwrap(), "Guardrail: slow down. The name is typed next.");
    h.press(Code::Esc).await;
    h.typed("e").await;
    let d = h.app.dialog.as_ref().expect("edit asks now");
    assert_eq!(d.expect.as_deref(), Some("api"));
    assert_eq!(d.lines.last().unwrap(), "Guardrail: slow down. Type api to confirm.");
    let typed = h.app.update(app::Event::Key(Key::char('y')));
    assert!(typed.is_empty(), "y alone doesn't confirm a typed dialog");
}

/// The demo cluster with one `type-name` (or `deny`) guardrail.
async fn guarded(fake: &FakeCluster, view: &str, action: &str, deny: bool) -> Harness {
    Harness::new(
        fake.clone(),
        Startup {
            contexts: vec!["kind-dev".into()],
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: view.into(),
            guardrails: vec![app::guard::Rule {
                actions: vec![action.into()],
                deny,
                type_name: !deny,
                reason: Some("slow down".into()),
                ..Default::default()
            }],
            ..Startup::default()
        },
    )
    .await
}

#[tokio::test]
async fn a_guarded_scale_takes_the_count_then_the_name() {
    let fake = fake::demo();
    let mut h = guarded(&fake, "deploy", "scale", false).await;
    h.typed("s5").await;
    h.press(Code::Enter).await;
    let d = h.app.dialog.as_ref().expect("the name is still to come");
    assert_eq!(d.lines[0], "Scale deployment shop/api to 5 replicas?");
    assert_eq!(d.lines[d.lines.len() - 2..], ["Guardrail: slow down.", "Type api to confirm."]);
    assert_eq!((d.input.as_str(), d.expect.as_deref()), ("", Some("api")));
    h.press(Code::Enter).await;
    h.typed("ap").await;
    h.press(Code::Enter).await;
    assert!(h.app.dialog.is_some(), "not without the whole name");
    assert!(fake.scaled().is_empty());
    h.typed("i").await;
    h.press(Code::Enter).await;
    assert!(h.app.dialog.is_none());
    assert_eq!(fake.scaled().len(), 1);
    assert_eq!((fake.scaled()[0].0.name.as_str(), fake.scaled()[0].1), ("api", 5));

    h.typed("s3").await;
    h.press(Code::Enter).await;
    h.press(Code::Esc).await;
    assert!(h.app.dialog.is_none());
    assert_eq!(fake.scaled().len(), 1, "esc at the name gives up the scale");
}

#[tokio::test]
async fn a_guarded_port_forward_takes_the_ports_then_the_name() {
    let mut h = guarded(&fake::demo(), "pods", "port-forward", false).await;
    h.typed("/web-5f6d8c-7").await;
    h.press(Code::Enter).await;
    let port = free_port();
    h.typed("F").await;
    h.typed(&format!("{port}:80")).await;
    h.press(Code::Enter).await;
    let d = h.app.dialog.as_ref().expect("the name is still to come");
    assert_eq!(d.lines[0], format!("Forward a local port to shop/web-5f6d8c-7tq9b ({port}:80)"));
    assert!(h.app.forwards.is_empty());
    h.typed("web-5f6d8c-7tq9b").await;
    h.press(Code::Enter).await;
    assert_eq!((h.app.forwards[0].local, h.app.forwards[0].remote), (port, 80));

    let mut h = guarded(&fake::demo(), "pods", "port-forward", true).await;
    let effects = h.app.update(Event::Key(Key::char('F')));
    assert!(effects.is_empty(), "a denied port-forward asks nothing: {effects:?}");
    assert_eq!(h.app.flash.as_ref().unwrap().text, "blocked by guardrail: slow down");
}

#[tokio::test]
async fn failed_credentials_keep_the_context_and_retry_until_they_work() {
    let mut h = Harness::new(
        fake::demo(),
        Startup {
            contexts: vec!["eks-pay".into()],
            context: "eks-pay".into(),
            view: "pods".into(),
            retry_connect: Some(
                "AWS credentials expired or missing: run aws sso login --profile work".into(),
            ),
            ..Startup::default()
        },
    )
    .await;
    assert_eq!(
        h.app.flash.as_ref().unwrap().text,
        "can't connect to eks-pay: AWS credentials expired or missing: run aws sso login --profile work"
    );
    assert!(h.app.crumbs().is_empty(), "no picker");
    let mut retried = Vec::new();
    for now in 1..=10 {
        retried.extend(h.app.update(Event::Tick { now }));
    }
    assert!(retried.contains(&app::Effect::SwitchContext("eks-pay".into())), "{retried:?}");
}

/// A config read again: `change` over the defaults.
fn reloaded(change: impl FnOnce(&mut app::Settings)) -> Event {
    let mut settings = app::Settings { skin: "classic".into(), ..Default::default() };
    change(&mut settings);
    Event::Config(Ok(Box::new(settings)))
}

fn deny(action: &str) -> app::guard::Rule {
    app::guard::Rule {
        actions: vec![action.into()],
        deny: true,
        reason: Some("no".into()),
        ..Default::default()
    }
}

fn flash(h: &Harness) -> &str {
    h.app.flash.as_ref().map_or("", |f| f.text.as_str())
}

#[tokio::test]
async fn a_reload_applies_at_once_and_leaves_the_view_alone() {
    let mut h = Harness::demo().await;
    h.typed("jj").await;
    let selected = h.app.top_table().unwrap().table.selected().unwrap().name.clone();
    let streams = h.runner.open_streams();
    h.feed(reloaded(|s| {
        s.aliases = vec![("dp".into(), "deployments".into())];
        s.guardrails = vec![deny("delete")];
        s.context_skins = [("kind-dev".to_string(), "dark".to_string())].into();
        s.context_labels = [("kind-dev".to_string(), "my dev".to_string())].into();
        s.context_namespaces = [("kind-dev".to_string(), "other".to_string())].into();
    }));
    assert_eq!(flash(&h), "Config reloaded");
    assert_eq!((h.app.skin(), h.app.context_label("kind-dev").as_str()), ("dark", "my dev"));
    assert_eq!(h.app.namespace.as_deref(), Some("shop"), "the namespace stays");
    assert_eq!(h.app.top_table().unwrap().table.selected().unwrap().name, selected);
    assert_eq!(h.runner.open_streams(), streams);
    h.key(Key::ctrl('d')).await;
    assert_eq!(flash(&h), "blocked by guardrail: no");
    h.command("dp").await;
    assert_eq!(h.app.crumbs(), ["deployments"]);
    // `:skin` holds until the config's own skin changes.
    h.command("skin light").await;
    h.feed(reloaded(|s| {
        s.context_skins = [("kind-dev".to_string(), "dark".to_string())].into();
    }));
    assert_eq!(h.app.skin(), "light");
    h.feed(reloaded(|_| {}));
    assert_eq!(h.app.skin(), "classic");
}

#[tokio::test]
async fn a_reload_makes_a_context_readonly_and_closes_what_was_asked() {
    let mut h = Harness::demo().await;
    h.key(Key::ctrl('d')).await;
    assert!(h.app.dialog.is_some());
    h.feed(reloaded(|_| {}));
    assert!(h.app.dialog.is_some(), "the same rules: the question stands");
    h.feed(reloaded(|s| s.readonly_contexts = vec!["kind-dev".into()]));
    assert!(h.app.readonly && h.app.dialog.is_none());
    assert_eq!(flash(&h), "Config reloaded; ask again: the rules changed");
    h.feed(reloaded(|_| {}));
    assert!(!h.app.readonly, "the config's own readonly goes with it");

    h.key(Key::ctrl('d')).await;
    h.feed(reloaded(|s| s.guardrails = vec![deny("delete")]));
    assert!(h.app.dialog.is_none(), "a new guardrail is asked first");

    // A rollback still being worked out must not come up under the old rules.
    h.command("deploy").await;
    h.feed(reloaded(|_| {}));
    let effects = h.app.update(Event::Key(Key::ctrl('l')));
    assert!(matches!(effects[..], [app::Effect::RollbackPlan { .. }]), "{effects:?}");
    h.feed(reloaded(|s| s.readonly = true));
    for effect in effects {
        h.runner.run(effect);
    }
    h.settle().await;
    assert!(h.app.dialog.is_none());
}

#[tokio::test]
async fn no_reload_lifts_readonly_from_the_command_line() {
    let fake = fake::demo();
    let mut h = Harness::new(
        fake.clone(),
        Startup {
            contexts: vec!["kind-dev".into()],
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            cli_readonly: true,
            ..Startup::default()
        },
    )
    .await;
    assert!(h.app.readonly);
    h.feed(reloaded(|_| {}));
    assert!(h.app.readonly);
    h.key(Key::ctrl('d')).await;
    assert!(h.app.dialog.is_none());
    h.command("config").await;
    let Some(View::Text(t)) = h.app.top() else { panic!("not :config") };
    assert!(t.lines.iter().any(|l| l.contains("true") && l.ends_with("--readonly")), "{t:#?}");
}

#[tokio::test]
async fn a_broken_config_keeps_the_old_settings_and_config_says_so() {
    let mut h = Harness::demo().await;
    h.feed(Event::Tick { now: 1000 });
    h.feed(reloaded(|s| s.guardrails = vec![deny("delete")]));
    h.command("config").await;
    let line = |h: &Harness, start: &str| {
        let Some(View::Text(t)) = h.app.top() else { panic!("not :config") };
        t.lines.iter().find(|l| l.starts_with(start)).cloned()
    };
    h.feed(Event::Tick { now: 1005 });
    assert_eq!(line(&h, "Reloaded").as_deref(), Some("Reloaded 5s ago"), "while it is open");
    h.feed(Event::Config(Err("line 3, column 1, unclosed array".into())));
    assert_eq!(flash(&h), "Config not reloaded: line 3, column 1, unclosed array");
    assert_eq!(
        line(&h, "Not reloaded").as_deref(),
        Some("Not reloaded: line 3, column 1, unclosed array")
    );
    h.press(Code::Esc).await;
    h.key(Key::ctrl('d')).await;
    assert_eq!(flash(&h), "blocked by guardrail: no", "the old guardrail holds");
    h.feed(reloaded(|_| {}));
    h.command("config").await;
    assert_eq!(line(&h, "Not reloaded"), None);
}

#[tokio::test]
async fn a_shell_picker_does_not_outlive_the_rules_it_was_opened_under() {
    let mut h = Harness::demo().await;
    h.typed("/db-0").await;
    h.press(Code::Enter).await;
    h.typed("s").await;
    assert_eq!(h.app.crumbs(), ["pods", "containers"]);
    h.feed(reloaded(|s| s.readonly = true));
    assert_eq!(h.app.crumbs(), ["pods"], "the picker closed");
}

#[tokio::test]
async fn a_shell_from_the_container_list_minds_the_guardrails() {
    let mut h = guarded(&fake::demo(), "pods", "shell", true).await;
    h.typed("/db-0").await;
    h.press(Code::Enter).await;
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["pods", "containers"]);
    let effects = h.app.update(Event::Key(Key::char('s')));
    assert!(effects.is_empty(), "{effects:?}");
    assert_eq!(flash(&h), "blocked by guardrail: slow down");
}

/// Something changed for the watches on `kind`.
fn touched(fake: &FakeCluster, kind: &str) {
    let row = Row::new("uid-touched", Some("shop".into()), "touched", vec!["touched".into()]);
    fake.push(kind, WatchEvent::Changes { upserts: vec![row], deletes: vec![] });
}

async fn ticks(h: &mut Harness, n: usize) {
    for _ in 0..n {
        let now = h.app.now + 1;
        h.feed(Event::Tick { now });
        h.settle().await;
    }
}

fn release(name: &str, revision: i64, status: &str) -> model::feed::HelmRelease {
    model::feed::HelmRelease {
        name: name.into(),
        namespace: "shop".into(),
        revision,
        status: status.into(),
        chart: "web-1.0.0".into(),
        app_version: "1".into(),
        updated: Some(1_700_000_000 + revision),
        description: String::new(),
    }
}

#[tokio::test]
async fn helm_releases_follow_the_records_and_keep_the_cursor() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    let streams = h.runner.open_streams();
    fake.set_helm(Ok(vec![release("cart", 1, "deployed")]));
    h.command("helm").await;
    let (kind, scope) = fake.watch_calls().pop().unwrap();
    assert_eq!((kind.as_str(), scope.labels.as_deref()), ("secrets", Some("owner=helm")));
    ticks(&mut h, 3).await;
    let read = fake.reads();
    ticks(&mut h, 30).await;
    assert_eq!(fake.reads(), read, "nothing changed: nothing is read");

    fake.set_helm(Err("connection reset".into()));
    touched(&fake, "secrets");
    h.settle().await;
    ticks(&mut h, 3).await;
    let t = h.app.top_table().unwrap();
    assert_eq!((h.names(), t.stale.as_deref()), (vec!["cart".into()], Some("connection reset")));
    assert!(h.app.flash.is_none(), "no flash for each failed read");

    // Once the server is back it catches up by itself.
    fake.set_helm(Ok(vec![release("cart", 2, "failed")]));
    ticks(&mut h, 16).await;
    let t = h.app.top_table().unwrap();
    assert_eq!(t.stale, None);
    assert_eq!(t.table.selected().unwrap().cells[2..4], ["2", "failed"]);
    h.press(Code::Esc).await;
    assert_eq!(h.runner.open_streams(), streams, "its watch stops with the view");
}

#[tokio::test]
async fn helm_revisions_update_under_the_cursor_marks_and_sort() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.command("helm").await;
    h.press(Code::Enter).await;
    assert_eq!(h.names(), ["3", "2", "1"]);
    h.press(Code::Down).await;
    h.typed(" ").await; // marks 2, moves to 1
    let revisions = [(4, "deployed"), (3, "superseded"), (2, "superseded"), (1, "superseded")];
    fake.set_helm(Ok(revisions.map(|(r, s)| release("web", r, s)).to_vec()));
    touched(&fake, "secrets");
    h.settle().await;
    ticks(&mut h, 3).await;
    assert_eq!(h.names(), ["4", "3", "2", "1"]);
    let t = &h.app.top_table().unwrap().table;
    assert_eq!(t.selected().unwrap().name, "1");
    assert_eq!(t.marked().map(|r| r.name.clone()).collect::<Vec<_>>(), ["2"]);
    assert_eq!(t.rows().find(|r| r.name == "4").unwrap().cells[2], "◆ deployed");
}

#[tokio::test]
async fn xray_follows_its_objects_and_r_reads_without_blanking() {
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.command("deploy").await;
    let streams = h.runner.open_streams();
    h.typed("x").await;
    assert!(fake.watch_calls().iter().all(|(kind, _)| kind != "secrets"));
    ticks(&mut h, 3).await;
    let xray = |h: &Harness| match h.app.top() {
        Some(View::Xray(x)) => x.clone(),
        _ => panic!("not xray"),
    };
    h.press(Code::End).await;
    assert_eq!(xray(&h).selected_node().unwrap().name, "api-2");
    let mut nodes = xray(&h).nodes;
    nodes.insert(1, model::feed::XrayNode { name: "api-0".into(), ..nodes[1].clone() });
    fake.set_xray(Ok(nodes));
    touched(&fake, "pods");
    h.settle().await;
    let read = fake.reads();
    ticks(&mut h, 3).await;
    assert_eq!(fake.reads(), read + 1);
    assert_eq!((xray(&h).shown_len(), xray(&h).selected), (6, 5));
    assert_eq!(xray(&h).selected_node().unwrap().name, "api-2");

    // Under another view it waits, then catches up.
    h.typed("d").await;
    touched(&fake, "pods");
    h.settle().await;
    ticks(&mut h, 10).await;
    assert_eq!(fake.reads(), read + 1);
    h.press(Code::Esc).await;
    ticks(&mut h, 1).await;
    assert_eq!(fake.reads(), read + 2);

    fake.set_xray(Err("deployments.apps \"api\" not found".into()));
    ticks(&mut h, 3).await;
    h.feed(Event::Key(Key::char('r')));
    assert!(!xray(&h).loading, "the tree stays while it is read");
    h.settle().await;
    let x = xray(&h);
    assert_eq!((x.shown_len(), x.error), (6, None));
    assert_eq!(x.stale.as_deref(), Some("deployments.apps \"api\" not found"));
    h.press(Code::Esc).await;
    assert_eq!(h.runner.open_streams(), streams);
}

#[tokio::test]
async fn enter_in_xray_opens_what_the_objects_own_table_would() {
    use model::health::Health;
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    let node = |depth, kind: &str, name: &str| model::feed::XrayNode {
        depth,
        kind: kind.into(),
        name: name.into(),
        namespace: Some("shop".into()),
        info: String::new(),
        health: Health::Ok,
        how: None,
        group: None,
        remote: None,
    };
    fake.set_xray(Ok(vec![
        node(0, "Deployment", "web"),
        node(1, "Pod", "db-0"),
        node(2, "Secret", "db-creds"),
        node(1, "", "2 old ReplicaSets"),
    ]));
    h.command("deploy").await;
    h.typed("x").await;
    let enter = |h: &Harness| h.app.view_hints().iter().find(|(k, _)| *k == "enter").map(|h| h.1);
    assert_eq!(enter(&h), Some("Pods"));
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["deployments", "xray", "pods"]);
    let (kind, scope) = fake.watch_calls().pop().unwrap();
    assert_eq!((kind.as_str(), scope.labels.as_deref()), ("pods", Some("app=web")));
    h.press(Code::Esc).await;

    h.press(Code::Down).await;
    assert_eq!(enter(&h), Some("Containers"));
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["deployments", "xray", "containers"]);
    assert_eq!(h.names(), ["metrics", "postgres"]);
    h.press(Code::Esc).await;

    h.press(Code::Down).await;
    assert_eq!(enter(&h), Some("YAML"));
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["deployments", "xray", "yaml"]);
    let Some(View::Text(t)) = h.app.top() else { panic!("yaml") };
    assert!(!t.decoded && t.lines.iter().any(|l| l.contains("••••")), "{:?}", t.lines);
    h.press(Code::Esc).await;
    h.typed("d").await;
    assert_eq!(h.app.crumbs(), ["deployments", "xray", "describe"]);
    h.press(Code::Esc).await;

    h.press(Code::Down).await;
    assert_eq!(enter(&h), None);
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["deployments", "xray"], "a note opens nothing");
}

#[tokio::test]
async fn xray_of_apps_looks_in_every_namespace_unless_told() {
    let mut h = on("kind-dev", fake::demo(), false).await;
    h.app.namespace = Some("shop".into());
    let namespace = |h: &Harness| match h.app.top() {
        Some(View::Xray(x)) => x.namespace.clone(),
        _ => panic!("no xray"),
    };
    h.command("xray apps").await;
    assert_eq!(namespace(&h), None);
    h.command("xray apps argocd").await;
    assert_eq!(namespace(&h).as_deref(), Some("argocd"));
    h.command("xray deploy").await;
    assert_eq!(namespace(&h).as_deref(), Some("shop"));
}

#[tokio::test]
async fn xray_covers_rollouts_and_apps_and_opens_nothing_of_another_cluster() {
    use model::health::Health;
    let fake = fake::demo();
    let mut h = on("kind-dev", fake.clone(), false).await;
    h.command("rollouts all").await;
    let streams = h.runner.open_streams();
    h.typed("x").await;
    assert_eq!(h.app.crumbs(), ["rollouts", "xray"]);
    assert!(fake.watch_calls().iter().filter(|(k, _)| k == "rollouts.argoproj.io").count() >= 2);
    h.press(Code::Esc).await;
    assert_eq!(h.runner.open_streams(), streams);

    let node = |depth, group: &str, kind: &str, name: &str| model::feed::XrayNode {
        depth,
        kind: kind.into(),
        name: name.into(),
        namespace: Some("shop".into()),
        info: String::new(),
        health: Health::Ok,
        how: None,
        group: Some(group.into()),
        remote: None,
    };
    let app = |name: &str| node(0, "argoproj.io", "Application", name);
    fake.set_xray(Ok(vec![
        app("shop-cart"),
        node(1, "argoproj.io", "Rollout", "checkout-canary"),
        model::feed::XrayNode { depth: 1, ..app("child") },
        node(1, "serving.knative.dev", "Service", "web"),
    ]));
    h.command("apps all").await;
    let before = fake.watch_calls().len();
    h.typed("x").await;
    // What it deploys into is watched, and the app itself where it is.
    let calls = fake.watch_calls().split_off(before);
    let of = |kind: &str| calls.iter().find(|(k, _)| k == kind).unwrap().1.namespace.clone();
    assert_eq!(of("pods").as_deref(), Some("shop"));
    assert_eq!(of("applications.argoproj.io").as_deref(), Some("argocd"));

    let has = |h: &Harness, hint| h.app.view_hints().contains(&hint);
    assert!(has(&h, ("enter", "Resources")) && !has(&h, ("x", "Xray")), "its own tree");
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs().len(), 3);
    h.press(Code::Esc).await;
    h.press(Code::Down).await;
    assert!(has(&h, ("enter", "Pods")));
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs(), ["applications", "xray", "pods"]);
    h.press(Code::Esc).await;
    h.press(Code::Down).await;
    assert!(has(&h, ("x", "Xray")));
    h.typed("x").await;
    assert_eq!(h.app.crumbs(), ["applications", "xray", "xray"]);
    h.press(Code::Esc).await;
    h.press(Code::Down).await;
    assert!(has(&h, ("enter", "YAML")), "not the core Service");
    h.press(Code::Esc).await;

    let there = |kind: &str| model::feed::XrayNode {
        remote: Some("prod-eu".into()),
        ..node(1, "", kind, "web")
    };
    fake.set_xray(Ok(vec![app("shop-eu"), there("Pod")]));
    h.typed("x").await;
    h.press(Code::Down).await;
    assert_eq!(h.app.view_hints(), [("r", "Refresh")]);
    for key in ["d", "y", "X", "x", "l", "\n"] {
        if key == "\n" {
            h.press(Code::Enter).await
        } else {
            h.typed(key).await
        }
        assert_eq!(h.app.crumbs(), ["applications", "xray"], "{key:?} opens nothing");
        let flash = h.app.flash.as_ref().unwrap();
        assert!(flash.text.contains("Pod shop/web is in cluster prod-eu"), "{}", flash.text);
    }
}

/// The YAML of the demo's Secret, and its lines.
async fn secret_yaml() -> Harness {
    let mut h = Harness::demo().await;
    h.command("secrets").await;
    h.typed("y").await;
    assert_eq!(h.app.crumbs().last().map(String::as_str), Some("yaml"));
    h
}

fn text_of(h: &Harness) -> String {
    let Some(View::Text(t)) = h.app.top() else { panic!("a text view") };
    t.lines.join("\n")
}

#[tokio::test]
async fn x_shows_a_secrets_values_only_after_asking_and_x_again_hides_them() {
    let mut h = secret_yaml().await;
    assert!(text_of(&h).contains("••••"));
    h.typed("x").await;
    let dialog = h.app.dialog.clone().expect("x asks first");
    assert_eq!(dialog.lines[0], "Show the decoded values of secret shop/db-creds?");
    h.press(Code::Esc).await;
    assert!(h.app.dialog.is_none() && !text_of(&h).contains("hunter2"), "esc shows nothing");

    h.typed("xy").await;
    assert!(text_of(&h).contains("hunter2"));
    assert!(h.app.view_hints().contains(&("x", "Mask")));

    // Hiding asks nothing, and the values go before the answer comes.
    let effects = h.app.update(Event::Key(Key::char('x')));
    assert!(h.app.dialog.is_none() && !text_of(&h).contains("hunter2"));
    h.run(effects);
    h.settle().await;
    assert!(text_of(&h).contains("••••"));
}

#[tokio::test]
async fn read_only_still_shows_a_secrets_values_when_asked() {
    let mut h = secret_yaml().await;
    h.app.readonly = true;
    h.typed("xy").await;
    assert!(text_of(&h).contains("hunter2"), "nothing in the cluster changes");
}

#[tokio::test]
async fn a_search_follows_the_text_when_it_is_read_again() {
    let mut h = secret_yaml().await;
    let Some(View::Text(t)) = h.app.top() else { panic!("a text view") };
    let id = t.id;
    h.app.update(Event::Text(id, Ok("a\nb\nc\nkey: one\nkey: two".into())));
    h.typed("/key").await;
    h.press(Code::Enter).await;
    h.app.update(Event::Text(id, Ok("a\nkey: one".into())));
    let Some(View::Text(t)) = h.app.top() else { panic!("a text view") };
    assert_eq!(t.shown_lines(0, 10), ["key: one"]);
}

#[tokio::test]
async fn x_in_a_secrets_describe_shows_the_values_after_asking() {
    let mut h = Harness::demo().await;
    h.command("secrets").await;
    h.press(Code::Enter).await;
    assert_eq!(h.app.crumbs().last().map(String::as_str), Some("describe"));
    assert!(text_of(&h).contains("password:  7 bytes"));
    assert!(h.app.view_hints().contains(&("x", "Reveal")));
    h.typed("x").await;
    assert!(h.app.dialog.is_some() && !text_of(&h).contains("hunter2"));
    h.typed("y").await;
    assert!(text_of(&h).contains("password:  hunter2"));
    h.typed("x").await;
    assert!(text_of(&h).contains("password:  7 bytes"));
    // Another kind's describe has nothing to show.
    h.command("po").await;
    h.typed("dx").await;
    assert!(h.app.dialog.is_none() && !h.app.view_hints().iter().any(|(k, _)| *k == "x"));
}

/// The keys that do something on the view on top: effects, a dialog, or a
/// change on screen. Nothing they ask for is carried out.
fn acting_keys(h: &mut Harness) -> Vec<String> {
    let stack = h.app.stack.clone();
    let before = format!("{stack:?}");
    let mut keys: Vec<(String, Key)> = "abcdefhilmnoprstuvwxyzDEFJRX! "
        .chars()
        .map(|c| (if c == ' ' { "space".into() } else { c.to_string() }, Key::char(c)))
        .collect();
    keys.extend("adhklnoprtuwxy".chars().map(|c| (format!("ctrl-{c}"), Key::ctrl(c))));
    keys.push(("enter".into(), Key::new(Code::Enter)));
    let mut act = Vec::new();
    for (name, key) in keys {
        let effects = h.app.update(Event::Key(key));
        let does =
            !effects.is_empty() || h.app.dialog.is_some() || format!("{:?}", h.app.stack) != before;
        // `F` alone is under Global in the help.
        if does && !h.app.fullscreen {
            act.push(name);
        }
        (h.app.stack, h.app.dialog, h.app.fullscreen) = (stack.clone(), None, false);
    }
    act
}

#[tokio::test]
async fn every_other_view_names_the_keys_that_act_on_it_and_no_other() {
    // The way there (`:` a command, `/` a filter, `>` enter, else keys), the
    // view it ends on, and keys that act but are other names for one shown.
    let views: [(&[&str], &str, &[&str]); 27] = [
        (&[":ctx", "/prod"], "contexts", &[]),
        (&[":helm"], "helm", &["h"]),
        (&[":helm", ">"], "history", &[]),
        (&[":helm", ">", "j"], "history", &[]),
        (&[":helm", ">", "m"], "manifest", &[]),
        (&[":helm", ">", "v"], "values", &[]),
        (&[":deploy", "h"], "history", &[]),
        (&[":deploy", "x"], "xray", &[]),
        (&[":deploy", "x", "j"], "xray", &[]),
        (&[":deploy", "x", "jj"], "xray", &["l"]),
        (&[":po /web-5", ">"], "containers", &[]),
        (&[":po /web-5", "l"], "logs", &[]),
        (&[":po /db-0", "l"], "logs", &[]),
        (&[":deploy /web", "l"], "logs", &[]),
        (&[":po /web-5", "d"], "describe", &[]),
        (&[":po /web-5", "y"], "yaml", &[]),
        (&[":po /web-5", "X"], "explain", &[]),
        (&[":secrets", "d"], "describe", &[]),
        (&[":secrets", "y"], "yaml", &[]),
        (&[":app argocd", ">", "/Deploy"], "resources", &[]),
        (&[":app argocd", ">", "/Rollout"], "resources", &[]),
        (&[":app argocd", "h"], "history", &[]),
        (&[":app argocd", ">", "/Deploy", "D"], "drift", &[]),
        (&[":can-i"], "can-i", &[]),
        (&[":config"], "config", &[]),
        (&[":whatsnew"], "whatsnew", &[]),
        // The tiles move with `h` and `l` too.
        (&[":pulses"], "pulses", &["h", "l"]),
    ];
    for (steps, view, aliases) in views {
        let fake = fake::demo();
        fake.set_xray(Ok(["Deployment", "Pod", "Container"]
            .iter()
            .enumerate()
            .map(|(depth, kind)| model::feed::XrayNode {
                depth,
                kind: kind.to_string(),
                name: "web".into(),
                namespace: Some("shop".into()),
                info: String::new(),
                how: None,
                health: model::health::Health::Ok,
                group: None,
                remote: None,
            })
            .collect()));
        let web = model::feed::ObjectRef {
            kind: "deployments.apps".into(),
            namespace: Some("shop".into()),
            name: "web".into(),
        };
        let pod = |name: &str| model::feed::LogPod {
            name: name.into(),
            containers: vec!["app".into()],
            started: vec!["app".into()],
            ..Default::default()
        };
        fake.set_log_pods(web, vec![pod("web-1-aaaaa"), pod("web-1-bbbbb")]);
        let mut h = Harness::with(fake).await;
        for step in steps {
            match step.split_at(1) {
                (":", command) => h.command(command).await,
                (">", _) => h.press(Code::Enter).await,
                ("/", _) => {
                    h.typed(step).await;
                    h.press(Code::Enter).await;
                }
                _ => h.typed(step).await,
            }
        }
        assert_eq!(h.app.crumbs().last().map(String::as_str), Some(view), "{steps:?}");
        let mut act = acting_keys(&mut h);
        act.retain(|k| !aliases.contains(&k.as_str()));
        let moves = ["↑↓", "←→↑↓", "home", "end", "C"];
        let hints = h.app.view_hints();
        let mut named: Vec<String> =
            hints.iter().map(|(k, _)| k.to_string()).filter(|k| !moves.contains(&&**k)).collect();
        act.sort();
        named.sort();
        assert_eq!(named, act, "{steps:?}: named, then what acts");
    }
}

#[tokio::test]
async fn logs_of_an_xray_pod_listed_without_its_containers() {
    let fake = fake::demo();
    let node = |depth, kind: &str, name: &str| model::feed::XrayNode {
        depth,
        kind: kind.into(),
        name: name.into(),
        namespace: Some("shop".into()),
        info: String::new(),
        health: model::health::Health::Ok,
        how: None,
        group: None,
        remote: None,
    };
    fake.set_xray(Ok(vec![node(0, "Secret", "db-creds"), node(1, "Pod", "web-5f6d8c-7tq9b")]));
    let mut h = Harness::with(fake).await;
    h.command("secrets").await;
    h.typed("x").await;
    h.typed("jl").await;
    let Some(View::Logs(l)) = h.app.top() else { panic!("logs, not {:?}", h.app.crumbs()) };
    assert_eq!((l.pod.as_str(), l.container.as_str()), ("web-5f6d8c-7tq9b", "web"));
}

/// A workload's logs.
mod workload_logs {
    use model::feed::{LogPod, ObjectRef};

    use super::*;

    fn object(kind: &str, name: &str) -> ObjectRef {
        ObjectRef { kind: kind.into(), namespace: Some("shop".into()), name: name.into() }
    }

    /// A pod with one started container, `app`.
    fn pod(name: &str, role: Option<&str>, created: i64) -> LogPod {
        LogPod {
            uid: format!("uid-{name}"),
            name: name.into(),
            role: role.map(String::from),
            created,
            containers: vec!["app".into()],
            started: vec!["app".into()],
            waiting: None,
        }
    }

    fn view(h: &Harness) -> &app::LogView {
        let Some(View::Logs(l)) = h.app.top() else { panic!("no logs: {:?}", h.app.crumbs()) };
        l
    }

    /// The shown lines, each after its mark.
    fn shown(h: &Harness) -> Vec<String> {
        let b = &view(h).buffer;
        (0..b.visible_len())
            .map(|i| {
                let l = b.visible(i).unwrap();
                match &l.source {
                    Some(s) => format!("{s}| {}", l.text),
                    None => l.text.clone(),
                }
            })
            .collect()
    }

    fn logs(fake: &FakeCluster, pod: &str, lines: &[&str]) {
        fake.clone().with_logs("shop", pod, "app", lines);
    }

    /// The logs of the demo's `web` deployment, with these pods.
    async fn open(fake: &FakeCluster, pods: Vec<LogPod>) -> Harness {
        fake.set_log_pods(object("deployments.apps", "web"), pods);
        let mut h = Harness::with(fake.clone()).await;
        h.command("deploy /web").await;
        h.typed("l").await;
        h
    }

    #[tokio::test]
    async fn l_on_a_deployment_merges_its_pods_by_time_each_line_marked() {
        let fake = fake::demo();
        logs(
            &fake,
            "web-5f6d8c-aaaaa",
            &["2026-12-27T10:00:01Z one", "2026-12-27T10:00:03Z three"],
        );
        logs(&fake, "web-5f6d8c-bbbbb", &["2026-12-27T10:00:02Z two"]);
        let mut h =
            open(&fake, vec![pod("web-5f6d8c-aaaaa", None, 1), pod("web-5f6d8c-bbbbb", None, 2)])
                .await;
        assert_eq!(h.app.crumbs(), ["deployments", "logs"]);
        assert_eq!(shown(&h), ["aaaaa| one", "bbbbb| two", "aaaaa| three"]);
        assert_eq!((view(&h).shown().as_str(), view(&h).pod.as_str()), ("all", "web"));

        // The filter takes the whole name; `c` goes through the pods.
        h.typed("/c-bbbbb").await;
        h.press(Code::Enter).await;
        assert_eq!(shown(&h), ["bbbbb| two"]);
        h.press(Code::Esc).await;
        h.typed("c").await;
        assert_eq!((view(&h).shown().as_str(), shown(&h).len()), ("aaaaa", 2));
        h.typed("cc").await;
        assert_eq!((view(&h).shown().as_str(), shown(&h).len()), ("all", 3));
    }

    #[tokio::test]
    async fn a_canary_is_told_from_the_stable_pods() {
        let fake = fake::demo();
        logs(&fake, "web-old-aaaaa", &["2026-12-27T10:00:01Z ok"]);
        logs(&fake, "web-old-bbbbb", &["2026-12-27T10:00:02Z ok"]);
        logs(&fake, "web-new-ccccc", &["2026-12-27T10:00:03Z ERROR boom"]);
        let pods = vec![
            pod("web-old-aaaaa", Some("stable"), 1),
            pod("web-old-bbbbb", Some("stable"), 2),
            pod("web-new-ccccc", Some("canary"), 3),
        ];
        fake.set_log_pods(object("rollouts.argoproj.io", "checkout-canary"), pods.clone());
        let mut h = Harness::with(fake.clone()).await;
        h.command("ro /checkout-canary").await;
        h.typed("l").await;
        assert_eq!(shown(&h), ["stable aaaaa| ok", "stable bbbbb| ok", "canary ccccc| ERROR boom"]);

        let mut seen = Vec::new();
        for _ in 0..6 {
            h.typed("c").await;
            seen.push((view(&h).shown(), shown(&h).len()));
        }
        let want = [
            ("stable", 2),
            ("canary", 1),
            ("stable aaaaa", 1),
            ("stable bbbbb", 1),
            ("canary ccccc", 1),
            ("all", 3),
        ];
        assert_eq!(seen, want.map(|(s, n)| (s.to_string(), n)));
        h.typed("/canary").await;
        h.press(Code::Enter).await;
        assert_eq!(shown(&h), ["canary ccccc| ERROR boom"]);
        h.press(Code::Esc).await;

        // Promoted: its lines from now on say so, those before stay as they were.
        let mut promoted = pods;
        promoted[0].role = Some("old".into());
        promoted.remove(1);
        promoted[1].role = Some("stable".into());
        fake.set_log_pods(object("rollouts.argoproj.io", "checkout-canary"), promoted);
        h.settle().await;
        fake.push_log("shop", "web-old-bbbbb", "app", LogEvent::Ended);
        fake.push_log(
            "shop",
            "web-new-ccccc",
            "app",
            LogEvent::Lines(vec!["2026-12-27T10:00:09Z fine".into()]),
        );
        h.settle().await;
        let lines = shown(&h);
        assert!(lines.contains(&"— canary ccccc is now stable —".into()), "{lines:?}");
        assert!(lines.contains(&"— stable bbbbb gone —".into()), "{lines:?}");
        assert!(lines.contains(&"canary ccccc| ERROR boom".into()), "{lines:?}");
        assert_eq!(lines.last().unwrap(), "stable ccccc| fine");
    }

    #[tokio::test]
    async fn pods_join_and_leave_while_it_is_open() {
        let fake = fake::demo();
        logs(&fake, "web-1-aaaaa", &["2026-12-27T10:00:01Z a"]);
        logs(&fake, "web-2-bbbbb", &["2026-12-27T10:00:05Z b"]);
        let mut h = open(&fake, vec![pod("web-1-aaaaa", None, 1)]).await;
        ticks(&mut h, 2).await;
        let streams = h.runner.open_streams();
        // Created, but its container hasn't started: nothing to follow yet.
        let mut coming = pod("web-2-bbbbb", None, 2);
        coming.started.clear();
        let web = object("deployments.apps", "web");
        fake.set_log_pods(web.clone(), vec![pod("web-1-aaaaa", None, 1), coming.clone()]);
        h.settle().await;
        assert_eq!(shown(&h), ["aaaaa| a"]);
        let w = view(&h).workload.as_ref().unwrap();
        assert_eq!((w.followed(), w.total()), (1, 2), "the title says one is missing");
        assert_eq!(h.runner.open_streams(), streams);

        coming.waiting = Some("ImagePullBackOff".into());
        fake.set_log_pods(web.clone(), vec![pod("web-1-aaaaa", None, 1), coming.clone()]);
        h.settle().await;
        assert_eq!(shown(&h).last().unwrap(), "— bbbbb: ImagePullBackOff —");

        fake.set_log_pods(
            web.clone(),
            vec![pod("web-1-aaaaa", None, 1), pod("web-2-bbbbb", None, 2)],
        );
        h.settle().await;
        let lines = shown(&h);
        assert!(lines.contains(&"bbbbb| b".into()), "{lines:?}");
        assert!(lines.contains(&"— bbbbb joined —".into()), "{lines:?}");
        assert_eq!(h.runner.open_streams(), streams + 1);

        // Gone: what it said last still comes, then its stream ends.
        fake.set_log_pods(web.clone(), vec![pod("web-2-bbbbb", None, 2)]);
        h.settle().await;
        assert_eq!(view(&h).workload.as_ref().unwrap().followed(), 1);
        let bye = LogEvent::Lines(vec!["2026-12-27T10:00:09Z bye".into()]);
        fake.push_log("shop", "web-1-aaaaa", "app", bye);
        fake.push_log("shop", "web-1-aaaaa", "app", LogEvent::Ended);
        h.settle().await;
        assert_eq!(shown(&h)[shown(&h).len() - 2..], ["aaaaa| bye", "— aaaaa gone —"]);
        assert_eq!(h.runner.open_streams(), streams);
        // All gone: the view stays, and shows the next one that comes.
        fake.set_log_pods(web, vec![]);
        h.settle().await;
        assert_eq!(h.app.crumbs(), ["deployments", "logs"]);
    }

    #[tokio::test]
    async fn at_most_20_containers_are_followed_the_newest_pods_first() {
        let fake = fake::demo();
        let pods: Vec<LogPod> =
            (0..34).map(|i| pod(&format!("web-1-pod{i:02}"), None, i)).collect();
        let mut h = open(&fake, pods).await;
        let w = view(&h).workload.as_ref().unwrap();
        assert_eq!((w.followed(), w.total()), (20, 34));
        h.typed("c").await;
        assert_eq!(view(&h).shown(), "pod14", "the 14 oldest are left out");

        // Two containers each: ten pods.
        let two = |i: i64| LogPod {
            containers: vec!["app".into(), "proxy".into()],
            started: vec!["app".into(), "proxy".into()],
            ..pod(&format!("web-1-pod{i:02}"), None, i)
        };
        let h = open(&fake::demo(), (0..12).map(two).collect()).await;
        let w = view(&h).workload.as_ref().unwrap();
        assert_eq!((w.followed(), w.total()), (10, 12));
    }

    #[tokio::test]
    async fn many_canaries_do_not_leave_out_the_stable_pods() {
        let fake = fake::demo();
        let role = |i: i64| if i < 10 { "stable" } else { "canary" };
        let pods = (0..40).map(|i| pod(&format!("web-1-pod{i:02}"), Some(role(i)), i)).collect();
        let mut h = open(&fake, pods).await;
        let w = view(&h).workload.as_ref().unwrap();
        assert_eq!((w.followed(), w.total()), (20, 40));
        let mut names = Vec::new();
        for _ in 0..22 {
            h.typed("c").await;
            names.push(view(&h).shown());
        }
        assert_eq!(names.iter().filter(|n| n.starts_with("stable pod")).count(), 10, "{names:?}");
    }

    /// A bad image on a large Deployment: its pods have nothing to show, and
    /// those that run still do.
    #[tokio::test]
    async fn pods_that_have_not_started_do_not_leave_out_those_that_run() {
        let fake = fake::demo();
        let mut pods: Vec<LogPod> =
            (0..30).map(|i| pod(&format!("web-1-run{i:02}"), None, i)).collect();
        let mut h = open(&fake, pods.clone()).await;
        let streams = h.runner.open_streams();
        pods.extend((0..25).map(|i| LogPod {
            started: vec![],
            waiting: Some("ImagePullBackOff".into()),
            ..pod(&format!("web-2-bad{i:02}"), None, 100 + i)
        }));
        fake.set_log_pods(object("deployments.apps", "web"), pods);
        h.settle().await;
        ticks(&mut h, 2).await;
        assert_eq!(h.runner.open_streams(), streams);
        let lines = shown(&h);
        assert!(!lines.iter().any(|l| l.contains("left out")), "{lines:?}");
        // What is wrong with them is told all the same.
        assert!(lines.contains(&"— bad24: ImagePullBackOff —".into()), "{lines:?}");
        let w = view(&h).workload.as_ref().unwrap();
        assert_eq!((w.followed(), w.total()), (20, 55));
    }

    #[tokio::test]
    async fn why_a_pod_cannot_start_is_told_once_and_after_the_first_lines() {
        let fake = fake::demo();
        logs(&fake, "web-1-aaaaa", &["2026-12-27T10:00:01Z a", "2026-12-27T10:00:02Z b"]);
        let running = pod("web-1-aaaaa", None, 1);
        let stuck = |why: &str| LogPod {
            started: vec![],
            waiting: Some(why.into()),
            ..pod("web-2-bbbbb", None, 2)
        };
        let mut h = open(&fake, vec![running.clone(), stuck("ErrImagePull")]).await;
        assert_eq!(shown(&h), ["aaaaa| a", "aaaaa| b"]);
        ticks(&mut h, 2).await;
        assert_eq!(shown(&h).last().unwrap(), "— bbbbb: ErrImagePull —");
        // Back and forth, with lines between.
        for why in ["ImagePullBackOff", "ErrImagePull", "ImagePullBackOff"] {
            let web = object("deployments.apps", "web");
            fake.set_log_pods(web, vec![running.clone(), stuck(why)]);
            h.settle().await;
            let line = LogEvent::Lines(vec!["2026-12-27T10:00:03Z tick".into()]);
            fake.push_log("shop", "web-1-aaaaa", "app", line);
            h.settle().await;
        }
        let notes = shown(&h).iter().filter(|l| l.contains("bbbbb")).count();
        assert_eq!(notes, 2, "{:?}", shown(&h));

        // Nothing else to show: said at once.
        let h = open(&fake::demo(), vec![stuck("ImagePullBackOff")]).await;
        assert_eq!(shown(&h), ["— bbbbb: ImagePullBackOff —"]);
        assert!(!view(&h).ended);
    }

    #[tokio::test]
    async fn logs_asked_for_do_not_open_on_top_of_another_view() {
        let fake = fake::demo();
        fake.set_log_pods(object("deployments.apps", "web"), vec![pod("web-1-aaaaa", None, 1)]);
        let mut h = Harness::with(fake).await;
        h.command("deploy /web").await;
        let effects = h.app.update(Event::Key(Key::char('l')));
        let [app::Effect::LogPods { id, .. }] = effects.as_slice() else { panic!("{effects:?}") };
        h.command("secrets").await;
        let effects = h.app.update(Event::LogPods(*id, Ok(vec![pod("web-1-aaaaa", None, 1)])));
        assert_eq!(effects, [app::Effect::Stop(*id)]);
        assert_eq!(h.app.crumbs(), ["secrets"]);
    }

    /// Pods that finished keep their place: the older ones don't follow.
    #[tokio::test]
    async fn a_finished_jobs_newest_pods_stay() {
        let fake = fake::demo();
        let pods: Vec<LogPod> =
            (0..40).map(|i| pod(&format!("web-1-job{i:02}"), None, i)).collect();
        let mut h = open(&fake, pods.clone()).await;
        for i in 20..40 {
            fake.push_log("shop", &format!("web-1-job{i:02}"), "app", LogEvent::Ended);
        }
        h.settle().await;
        fake.set_log_pods(object("deployments.apps", "web"), pods);
        h.settle().await;
        let w = view(&h).workload.as_ref().unwrap();
        assert_eq!((w.followed(), w.total()), (20, 40));
        assert!(view(&h).ended);
    }

    #[tokio::test]
    async fn a_pod_left_out_and_back_does_not_repeat_its_lines() {
        let fake = fake::demo();
        logs(&fake, "web-1-pod00", &["2026-12-27T10:00:01Z first"]);
        let pods: Vec<LogPod> =
            (0..21).map(|i| pod(&format!("web-1-pod{i:02}"), None, i)).collect();
        let web = object("deployments.apps", "web");
        let mut h = open(&fake, pods[..20].to_vec()).await;
        fake.set_log_pods(web.clone(), pods.clone());
        h.settle().await;
        assert!(shown(&h).contains(&"— pod00 left out for newer pods —".into()));
        let lines = ["2026-12-27T10:00:01Z first", "2026-12-27T10:00:05Z meanwhile"];
        logs(&fake, "web-1-pod00", &lines);
        fake.set_log_pods(web, pods[..20].to_vec());
        h.settle().await;
        let all = shown(&h);
        assert_eq!(all.iter().filter(|l| *l == "pod00| first").count(), 1, "{all:?}");
        assert!(all.contains(&"pod00| meanwhile".into()), "{all:?}");
    }

    #[tokio::test]
    async fn a_stateful_sets_pod_that_comes_back_is_followed_again() {
        let fake = fake::demo();
        logs(&fake, "db-0", &["2026-12-27T10:00:01Z before"]);
        let mut h = open(&fake, vec![pod("db-0", None, 1)]).await;
        fake.push_log("shop", "db-0", "app", LogEvent::Ended);
        h.settle().await;
        assert!(view(&h).ended);
        logs(&fake, "db-0", &["2026-12-27T10:00:09Z after"]);
        let again = LogPod { uid: "another".into(), ..pod("db-0", None, 2) };
        fake.set_log_pods(object("deployments.apps", "web"), vec![again]);
        h.settle().await;
        assert_eq!(shown(&h).last().unwrap(), "…-0| after", "{:?}", shown(&h));
        assert!(!view(&h).ended);
    }

    #[tokio::test]
    async fn one_pods_trouble_is_told_once_and_the_others_go_on() {
        let fake = fake::demo();
        logs(&fake, "web-1-bbbbb", &["2026-12-27T10:00:01Z fine"]);
        let mut h =
            open(&fake, vec![pod("web-1-aaaaa", None, 1), pod("web-1-bbbbb", None, 2)]).await;
        for _ in 0..3 {
            fake.push_log(
                "shop",
                "web-1-aaaaa",
                "app",
                LogEvent::Stale("pods/log is forbidden".into()),
            );
        }
        h.settle().await;
        fake.push_log(
            "shop",
            "web-1-bbbbb",
            "app",
            LogEvent::Lines(vec!["2026-12-27T10:00:02Z still".into()]),
        );
        h.settle().await;
        assert_eq!(shown(&h), ["bbbbb| fine", "— aaaaa: pods/log is forbidden —", "bbbbb| still"]);
        assert_eq!(view(&h).stale, None);
    }

    #[tokio::test]
    async fn without_pods_nothing_opens_and_nothing_is_left_running() {
        let fake = fake::demo();
        let mut h = Harness::with(fake).await;
        h.command("deploy /web").await;
        let streams = h.runner.open_streams();
        h.typed("l").await;
        assert_eq!(h.app.crumbs(), ["deployments"]);
        assert_eq!(h.app.flash.as_ref().unwrap().text, "web has no pods");
        assert_eq!(h.runner.open_streams(), streams);

        let effects = h.app.update(Event::Key(Key::char('l')));
        let [app::Effect::LogPods { id, .. }] = effects.as_slice() else { panic!("{effects:?}") };
        h.feed(Event::LogPods(*id, Err("it has no selector".into())));
        assert_eq!(h.app.flash.as_ref().unwrap().text, "pods of web: it has no selector");
        assert_eq!(h.app.crumbs(), ["deployments"]);
    }

    #[tokio::test]
    async fn a_time_window_starts_the_pods_again_and_esc_stops_everything() {
        let fake = fake::demo();
        let pods = vec![pod("web-1-aaaaa", None, 1), pod("web-1-bbbbb", None, 2)];
        logs(&fake, "web-1-aaaaa", &["2026-12-27T10:00:01Z a"]);
        fake.set_log_pods(object("deployments.apps", "web"), pods);
        let mut h = Harness::with(fake.clone()).await;
        h.command("deploy /web").await;
        let streams = h.runner.open_streams();
        h.typed("l").await;
        // The pods' two and the one that says which there are.
        assert_eq!(h.runner.open_streams(), streams + 3);
        let effects = h.app.update(Event::Key(Key::char('2')));
        let stops = effects.iter().filter(|e| matches!(e, app::Effect::Stop(_))).count();
        let starts: Vec<_> = effects
            .iter()
            .filter_map(|e| match e {
                app::Effect::Logs { request, .. } => Some(request.since_seconds),
                _ => None,
            })
            .collect();
        assert_eq!((stops, starts), (2, vec![Some(300), Some(300)]));
        h.run(effects);
        h.settle().await;
        assert_eq!(shown(&h), ["aaaaa| a"]);
        // `p` is for one pod's logs.
        h.typed("p").await;
        assert!(!view(&h).previous);
        h.press(Code::Esc).await;
        assert_eq!(h.runner.open_streams(), streams);
        assert_eq!(h.app.crumbs(), ["deployments"]);
    }

    #[tokio::test]
    async fn l_works_from_an_apps_resources_and_from_xray() {
        let fake = fake::demo();
        fake.set_log_pods(object("deployments.apps", "web"), vec![pod("web-1-aaaaa", None, 1)]);
        let mut h = Harness::with(fake.clone()).await;
        h.command("app argocd").await;
        h.press(Code::Enter).await;
        h.typed("/Deploy").await;
        h.press(Code::Enter).await;
        h.typed("l").await;
        assert_eq!(h.app.crumbs(), ["applications", "resources", "logs"]);

        let node = model::feed::XrayNode {
            depth: 0,
            kind: "Deployment".into(),
            name: "web".into(),
            namespace: Some("shop".into()),
            info: String::new(),
            health: model::health::Health::Ok,
            how: None,
            group: None,
            remote: None,
        };
        fake.set_xray(Ok(vec![node]));
        h.command("deploy shop /web").await;
        h.typed("x").await;
        h.typed("l").await;
        assert_eq!(h.app.crumbs(), ["deployments", "xray", "logs"]);
    }

    #[tokio::test]
    async fn ordinals_and_names_alike_are_told_apart() {
        let fake = fake::demo();
        for name in ["db-0", "web-0", "web-1", "single"] {
            logs(&fake, name, &["2026-12-27T10:00:01Z x"]);
        }
        let pods = ["db-0", "web-0", "web-1", "single"].map(|n| pod(n, None, 1)).to_vec();
        let h = open(&fake, pods).await;
        let mut marks = shown(&h);
        marks.sort();
        assert_eq!(marks, ["db-0| x", "single| x", "…-0| x", "…-1| x"]);
    }
}

/// `ctrl-l` on a Helm release's revision.
mod helm_rollback {
    use app::guard::Rule;

    use super::*;

    /// The revisions of `web`, the cursor on `revision`; 3 is the newest.
    async fn revisions(h: &mut Harness, revision: usize) {
        h.command("helm").await;
        h.press(Code::Enter).await;
        for _ in revision..3 {
            h.press(Code::Down).await;
        }
    }

    fn flash(h: &Harness) -> &str {
        &h.app.flash.as_ref().expect("a message").text
    }

    #[tokio::test]
    async fn it_says_what_changes_then_rolls_back() {
        let fake = fake::demo();
        let mut h = on("kind-dev", fake.clone(), false).await;
        revisions(&mut h, 1).await;
        assert!(h.app.view_hints().contains(&("ctrl-l", "Rollback")));
        h.key(Key::ctrl('l')).await;
        let d = h.app.dialog.clone().expect("asks first");
        assert_eq!(
            d.lines,
            [
                "Roll back Helm release shop/web to revision 1 (now 3)?",
                "Chart: web-1.3.0 → web-1.1.0",
                "2 values change",
                "1 object changes: Service web",
                "Helm runs its hooks and makes it revision 4.",
                "Stored data isn't rolled back.",
            ]
        );
        h.press(Code::Esc).await;
        assert!(fake.node_calls().is_empty());
        h.key(Key::ctrl('l')).await;
        h.typed("y").await;
        assert_eq!(fake.node_calls(), ["helm rollback shop/web to 1"]);
        assert_eq!(flash(&h), "Rolled back web to revision 1");
    }

    #[tokio::test]
    async fn an_upgrade_that_may_still_run_is_warned_of() {
        for (status, warns) in [
            ("pending-upgrade", true),
            ("pending-rollback", true),
            ("deployed", false),
            ("failed", false),
        ] {
            let mut h = on("kind-dev", fake::demo(), false).await;
            revisions(&mut h, 1).await;
            let effects = h.app.update(Event::Key(Key::ctrl('l')));
            let [app::Effect::HelmRollbackPlan { id, .. }] = effects.as_slice() else {
                panic!("{effects:?}")
            };
            let chart = "web-1.0.0".to_string();
            let plan = model::feed::HelmRollback {
                newest: 3,
                status: status.into(),
                revision: 1,
                charts: (chart.clone(), chart),
                changes: vec![],
            };
            h.feed(Event::HelmRollbackPlan(*id, Ok(plan)));
            let lines = h.app.dialog.clone().unwrap().lines;
            let said = [
                format!("Revision 3 is {status}: helm may still be at it."),
                "Go on only if it isn't.".into(),
            ];
            assert_eq!(said.iter().all(|s| lines.contains(s)), warns, "{status}: {lines:?}");
        }
    }

    #[tokio::test]
    async fn the_newest_revision_and_read_only_are_refused() {
        let mut h = on("kind-dev", fake::demo(), false).await;
        revisions(&mut h, 3).await;
        assert!(!h.app.view_hints().iter().any(|(k, _)| *k == "ctrl-l"));
        assert_eq!(h.app.update(Event::Key(Key::ctrl('l'))), []);
        assert_eq!(flash(&h), "revision 3 is the newest: pick an older one to go back to");
        let mut h = on("kind-dev", fake::demo(), true).await;
        revisions(&mut h, 1).await;
        assert!(!h.app.view_hints().iter().any(|(k, _)| *k == "ctrl-l"));
        assert_eq!(h.app.update(Event::Key(Key::ctrl('l'))), []);
        assert_eq!(flash(&h), "kind-dev is read-only: nothing is rolled back");
    }

    #[tokio::test]
    async fn production_and_guardrails_hold_though_a_release_is_no_kind() {
        let mut h = on("prod-eu", fake::demo(), false).await;
        revisions(&mut h, 1).await;
        h.key(Key::ctrl('l')).await;
        assert_eq!(h.app.dialog.as_ref().unwrap().expect.as_deref(), Some("web"));

        for resources in [&[][..], &["helm"], &["releases"]] {
            let rule = Rule {
                resources: resources.iter().map(|r| r.to_string()).collect(),
                namespaces: vec!["shop".into()],
                actions: vec!["rollback".into()],
                deny: true,
                reason: Some("ask first".into()),
                ..Rule::default()
            };
            let startup = Startup {
                context: "kind-dev".into(),
                namespace: Some("shop".into()),
                view: "pods".into(),
                guardrails: vec![rule],
                ..Startup::default()
            };
            let mut h = Harness::new(fake::demo(), startup).await;
            revisions(&mut h, 1).await;
            assert_eq!(h.app.update(Event::Key(Key::ctrl('l'))), [], "{resources:?}");
            assert_eq!(flash(&h), "blocked by guardrail: ask first");
        }
    }

    #[tokio::test]
    async fn an_answer_that_comes_too_late_or_says_no_asks_nothing() {
        let mut h = on("kind-dev", fake::demo(), false).await;
        revisions(&mut h, 1).await;
        let ask = |h: &mut Harness| {
            let effects = h.app.update(Event::Key(Key::ctrl('l')));
            let [app::Effect::HelmRollbackPlan { id, .. }] = effects.as_slice() else {
                panic!("{effects:?}")
            };
            (*id, effects.clone())
        };
        let (id, _) = ask(&mut h);
        h.feed(Event::HelmRollbackPlan(id, Err("helm isn't installed (not on the PATH)".into())));
        assert!(h.app.dialog.is_none());
        assert_eq!(flash(&h), "no rollback: helm isn't installed (not on the PATH)");
        // Another view by then.
        let (_, effects) = ask(&mut h);
        h.command("secrets").await;
        h.run(effects);
        h.settle().await;
        assert!(h.app.dialog.is_none());
    }
}

/// Kinds that come and go while the app runs.
mod crds {
    use model::kinds::KindInfo;

    use super::*;

    const CRDS: &str = "customresourcedefinitions.apiextensions.k8s.io";

    fn kind(group: &str, kind: &str, plural: &str) -> KindInfo {
        KindInfo {
            group: group.into(),
            version: "v1".into(),
            kind: kind.into(),
            plural: plural.into(),
            ..fake::builtin_kinds().remove(0)
        }
    }

    fn row(name: &str) -> Row {
        Row::new(format!("uid-{name}"), None, name, vec![name.into()])
    }

    fn crds() -> KindInfo {
        let (group, name) = ("apiextensions.k8s.io", "customresourcedefinitions");
        KindInfo {
            namespaced: false,
            short_names: vec!["crd".into()],
            ..kind(group, "CustomResourceDefinition", name)
        }
    }

    /// The demo cluster with these kinds as well.
    fn serve(fake: &FakeCluster, more: Vec<KindInfo>) {
        let mut kinds = fake::builtin_kinds();
        kinds.extend(more);
        let _ = fake.clone().with_kinds(kinds);
    }

    fn knows(h: &mut Harness, name: &str) -> bool {
        h.app.registry.resolve(name).is_some()
    }

    #[tokio::test]
    async fn a_crd_added_while_it_runs_can_be_opened() {
        let fake = fake::demo().with_table(CRDS, &["NAME"], vec![row("olds.example.com")]);
        serve(&fake, vec![crds(), kind("example.com", "Old", "olds")]);
        let mut h = Harness::with(fake.clone()).await;
        ticks(&mut h, 4).await;
        assert!(knows(&mut h, "olds") && !knows(&mut h, "widgets"));

        // The CRD is there a moment before its kind is served.
        let new =
            WatchEvent::Changes { upserts: vec![row("widgets.example.com")], deletes: vec![] };
        fake.push(CRDS, new);
        h.settle().await;
        ticks(&mut h, 3).await;
        assert!(!knows(&mut h, "widgets"));
        let widgets = kind("example.com", "Widget", "widgets");
        serve(&fake, vec![crds(), kind("example.com", "Old", "olds"), widgets.clone()]);
        ticks(&mut h, 3).await;
        assert!(knows(&mut h, "widgets"));
        assert_eq!(h.app.crumbs(), ["pods"], "what is on screen stays");
        h.command("widgets").await;
        assert_eq!(h.app.crumbs(), ["widgets"]);

        serve(&fake, vec![crds(), widgets]);
        let gone =
            WatchEvent::Changes { upserts: vec![], deletes: vec!["uid-olds.example.com".into()] };
        fake.push(CRDS, gone);
        h.settle().await;
        ticks(&mut h, 3).await;
        assert!(!knows(&mut h, "olds"));
    }

    #[tokio::test]
    async fn without_the_watch_a_name_nobody_knows_asks_the_cluster_again() {
        let fake = fake::demo().with_table(CRDS, &["NAME"], vec![]);
        serve(&fake, vec![crds()]);
        let mut h = Harness::with(fake.clone()).await;
        // Watched: a name nobody knows is one the cluster doesn't have.
        let effects = {
            h.typed(":nope").await;
            h.app.update(Event::Key(Key::new(Code::Enter)))
        };
        assert_eq!(effects, []);
        assert_eq!(h.app.flash.as_ref().unwrap().text, "no resource named \"nope\"");

        fake.push(CRDS, WatchEvent::Stale("forbidden".into()));
        h.settle().await;
        serve(&fake, vec![crds(), kind("example.com", "Widget", "widgets")]);
        h.command("widgets shop").await;
        assert_eq!(h.app.crumbs(), ["widgets"]);
        h.command("nope").await;
        assert_eq!(h.app.crumbs(), ["widgets"]);
        assert_eq!(h.app.flash.as_ref().unwrap().text, "no resource named \"nope\"");
    }

    #[tokio::test]
    async fn the_watch_moves_with_the_cluster() {
        let fake = fake::demo().with_table(CRDS, &["NAME"], vec![]);
        serve(&fake, vec![crds()]);
        let mut h = Harness::with(fake.clone()).await;
        let streams = h.runner.open_streams();
        let effects = h.app.update(Event::Moved("https://127.0.0.1:7443".into()));
        let stops = effects.iter().filter(|e| matches!(e, app::Effect::Stop(_))).count();
        assert_eq!(stops, streams, "the one on CRDs too");
        h.run(effects);
        h.settle().await;
        assert_eq!(h.runner.open_streams(), streams);
        // Those the new cluster has and k9s-rs doesn't know yet.
        serve(&fake, vec![crds(), kind("example.com", "Widget", "widgets")]);
        let upserts = vec![row("widgets.example.com")];
        fake.push(CRDS, WatchEvent::Changes { upserts, deletes: vec![] });
        h.settle().await;
        ticks(&mut h, 3).await;
        assert!(knows(&mut h, "widgets"));
    }

    #[tokio::test]
    async fn a_crd_not_served_yet_at_the_start_is_found_later() {
        let fake = fake::demo().with_table(CRDS, &["NAME"], vec![row("widgets.example.com")]);
        serve(&fake, vec![crds()]);
        let mut h = Harness::with(fake.clone()).await;
        assert!(!knows(&mut h, "widgets"));
        serve(&fake, vec![crds(), kind("example.com", "Widget", "widgets")]);
        ticks(&mut h, 4).await;
        assert!(knows(&mut h, "widgets"));
    }

    #[tokio::test]
    async fn a_discovery_that_fails_is_tried_again() {
        let fake = fake::demo().with_table(CRDS, &["NAME"], vec![row("olds.example.com")]);
        serve(&fake, vec![crds(), kind("example.com", "Old", "olds")]);
        let mut h = Harness::with(fake.clone()).await;
        // One goes: nothing new is left to ask for.
        serve(&fake, vec![crds()]);
        let gone =
            WatchEvent::Changes { upserts: vec![], deletes: vec!["uid-olds.example.com".into()] };
        fake.push(CRDS, gone);
        h.settle().await;
        let mut failed = 0;
        for _ in 0..4 {
            let effects = h.app.update(Event::Tick { now: 0 });
            if effects.contains(&app::Effect::Discover) {
                failed += 1;
                h.app.update(Event::Discovered(Err("timed out".into())));
                break;
            }
        }
        assert_eq!(failed, 1);
        ticks(&mut h, 4).await;
        assert!(!knows(&mut h, "olds"));
    }

    #[tokio::test]
    async fn changes_that_never_stop_do_not_put_it_off() {
        let fake = fake::demo().with_table(CRDS, &["NAME"], vec![]);
        serve(&fake, vec![crds()]);
        let mut h = Harness::with(fake.clone()).await;
        serve(&fake, vec![crds(), kind("example.com", "Widget", "widgets")]);
        for _ in 0..15 {
            let upserts = vec![row("widgets.example.com")];
            fake.push(CRDS, WatchEvent::Changes { upserts, deletes: vec![] });
            h.settle().await;
            ticks(&mut h, 1).await;
        }
        assert!(knows(&mut h, "widgets"));
    }
}

/// The kubeconfig names another server for the context by now.
mod moved {
    use model::feed::{LogPod, ObjectRef};

    use super::*;

    const SERVER: &str = "https://127.0.0.1:7443";

    async fn check(h: &mut Harness) {
        h.run(vec![app::Effect::Ping { context: "kind-dev".into() }]);
        h.settle().await;
    }

    #[tokio::test]
    async fn a_cluster_made_again_is_connected_to_and_the_views_stay() {
        let fake = fake::demo();
        let mut h = Harness::with(fake.clone()).await;
        h.typed("/web").await;
        h.press(Code::Enter).await;
        h.typed("E").await;
        let before = h.runner.cluster();
        let (watches, streams) = (fake.watch_calls().len(), h.runner.open_streams());

        // It answers: the kubeconfig doesn't matter.
        check(&mut h).await;
        assert!(Arc::ptr_eq(&before, &h.runner.cluster()));

        fake.set_moved(Some(SERVER));
        check(&mut h).await;
        assert!(!Arc::ptr_eq(&before, &h.runner.cluster()));
        assert_eq!(h.app.crumbs(), ["pods", "events"]);
        assert_eq!(fake.watch_calls().len(), watches + BEHIND + 2, "both tables");
        assert_eq!(h.runner.open_streams(), streams, "and the old watches stopped");
        h.press(Code::Esc).await;
        assert_eq!(h.app.top_table().unwrap().table.filter_text(), "web");
    }

    #[tokio::test]
    async fn what_else_follows_the_cluster_starts_again_too() {
        let fake = fake::demo();
        let web = ObjectRef {
            kind: "deployments.apps".into(),
            namespace: Some("shop".into()),
            name: "web".into(),
        };
        let pod = LogPod {
            name: "web-1-aaaaa".into(),
            containers: vec!["app".into()],
            started: vec!["app".into()],
            ..LogPod::default()
        };
        fake.set_log_pods(web, vec![pod]);
        for steps in
            [&["no"][..], &["pulses"], &["deploy /web", "l"], &["po /web-5", "l"], &["helm"]]
        {
            let mut h = Harness::with(fake.clone()).await;
            h.command(steps[0]).await;
            for step in &steps[1..] {
                h.typed(step).await;
            }
            let (crumbs, streams) = (h.app.crumbs(), h.runner.open_streams());
            let effects = h.app.update(Event::Moved(SERVER.into()));
            let stops: std::collections::HashSet<_> = effects
                .iter()
                .filter_map(|e| match e {
                    app::Effect::Stop(id) => Some(*id),
                    _ => None,
                })
                .collect();
            assert_eq!(stops.len(), streams, "{steps:?}: every stream is of the old cluster");
            let flash = &h.app.flash.as_ref().unwrap().text;
            assert!(flash.contains("reconnected to") && flash.contains(SERVER), "{flash}");
            h.run(effects);
            h.settle().await;
            assert_eq!((h.app.crumbs(), h.runner.open_streams()), (crumbs, streams), "{steps:?}");
        }
    }
    #[tokio::test]
    async fn what_was_asked_of_the_old_cluster_is_not_done_to_the_new() {
        let mut h = Harness::demo().await;
        h.key(Key::ctrl('d')).await;
        assert!(h.app.dialog.is_some());
        h.feed(Event::Moved(SERVER.into()));
        assert!(h.app.dialog.is_none());
        let flash = h.app.flash.as_ref().unwrap().text.clone();
        assert!(flash.contains("ask again: another cluster"), "{flash}");
        let effects = h.app.update(Event::Key(Key::new(Code::Char('y'))));
        assert!(!effects.iter().any(|e| matches!(e, app::Effect::Delete { .. })), "{effects:?}");
    }

    #[tokio::test]
    async fn one_connection_is_tried_at_a_time() {
        let fake = fake::demo();
        fake.set_moved(Some(SERVER));
        let tries = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let connect: Connect = {
            let tries = tries.clone();
            Arc::new(move |_| {
                tries.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Box::pin(async {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    Err(anyhow::anyhow!("not up yet"))
                })
            })
        };
        let (tx, mut events) = mpsc::unbounded_channel();
        let mut runner = Runner::new(Arc::new(fake), connect, tx);
        let ping = || app::Effect::Ping { context: "kind-dev".into() };
        for want in [1, 2] {
            runner.run(ping());
            runner.run(ping());
            for _ in 0..2 {
                assert!(matches!(events.recv().await, Some(Event::Pong(Err(_)))));
            }
            assert_eq!(tries.load(std::sync::atomic::Ordering::SeqCst), want);
        }
    }
}

/// The kubeconfig's contexts, read again when they are shown.
mod contexts {
    use app::guard::Rule;
    use cluster::fake::FakeContexts;
    use model::feed::ListedContext;

    use super::*;

    const EKS: &str = "arn:aws:eks:eu-west-1:1:cluster/shop";

    /// The contexts table, `kubeconfig` having these by now.
    async fn open(names: &[&str], pairs: &[&str]) -> (Harness, FakeContexts) {
        let mut h = Harness::demo().await;
        let kubeconfig = FakeContexts::new(names, pairs);
        h.runner = h.runner.with_contexts(Arc::new(kubeconfig.clone()));
        h.command("ctx").await;
        (h, kubeconfig)
    }

    fn cells(h: &Harness, name: &str) -> Vec<String> {
        let table = &h.app.top_table().unwrap().table;
        table.rows().find(|r| r.name == name).unwrap().cells.clone()
    }

    #[tokio::test]
    async fn those_added_since_show_and_so_does_a_cluster_with_a_user_of_its_name() {
        let (mut h, kubeconfig) = open(&["kind-dev", "new"], &[EKS]).await;
        assert_eq!(h.names().len(), 3);
        assert!(cells(&h, EKS).contains(&"cluster + user".into()), "{:?}", cells(&h, EKS));
        assert!(cells(&h, "kind-dev").contains(&"*".into()));
        assert!(!h.names().contains(&"prod-eu".into()), "gone from the file");

        // `:ctx NAME` reads the file for a name it doesn't know.
        kubeconfig.0.lock().unwrap().push(ListedContext { name: "later".into(), pair: false });
        h.typed(":ctx later").await;
        let effects = h.app.update(Event::Key(Key::new(Code::Enter)));
        assert_eq!(effects, [app::Effect::Contexts]);
        let effects = h.app.update(Event::Contexts(Ok(kubeconfig.0.lock().unwrap().clone())));
        assert!(effects.contains(&app::Effect::SwitchContext("later".into())), "{effects:?}");
        h.run(effects);
        h.settle().await;
        h.command("ctx nope").await;
        assert_eq!(h.app.flash.as_ref().unwrap().text, "no context named \"nope\"");
    }

    #[tokio::test]
    async fn ctrl_d_deletes_one_after_saying_what_goes() {
        let (mut h, _) = open(&["kind-dev", "old"], &[EKS]).await;
        h.typed("/old").await;
        h.press(Code::Enter).await;
        h.key(Key::ctrl('d')).await;
        let lines = h.app.dialog.clone().expect("asks first").lines;
        assert_eq!(lines[0], "Delete context old from the kubeconfig?");
        assert_eq!(lines[1], "  and its cluster old");
        assert_eq!(lines[2], "  its user stays (used elsewhere, or not there)");
        h.press(Code::Esc).await;
        assert!(h.names().contains(&"old".into()));

        h.key(Key::ctrl('d')).await;
        h.typed("y").await;
        assert!(h.app.flash.as_ref().unwrap().text.starts_with("Deleted old (copy: "));
        h.press(Code::Esc).await;
        assert_eq!(h.names().len(), 2);

        h.typed("/arn").await;
        h.press(Code::Enter).await;
        h.key(Key::ctrl('d')).await;
        let lines = h.app.dialog.clone().unwrap().lines;
        assert!(lines[0].starts_with("Delete cluster and user arn:"), "{lines:?}");
    }

    #[tokio::test]
    async fn marked_ones_are_not_taken_for_the_one_under_the_cursor() {
        let (mut h, _) = open(&["kind-dev", "old", "older"], &[]).await;
        h.typed(" ").await;
        h.key(Key::ctrl('d')).await;
        assert!(h.app.dialog.is_none());
        let flash = h.app.flash.as_ref().unwrap().text.clone();
        assert!(flash.contains("one at a time"), "{flash}");
        h.key(Key::ctrl('\\')).await;
        h.key(Key::ctrl('d')).await;
        assert!(h.app.dialog.is_some());
    }

    #[tokio::test]
    async fn production_read_only_and_guardrails_hold_there_too() {
        let (mut h, kubeconfig) = open(&["prod-eu"], &[]).await;
        h.key(Key::ctrl('d')).await;
        assert_eq!(h.app.dialog.as_ref().unwrap().expect.as_deref(), Some("prod-eu"));
        h.typed("y").await;
        h.press(Code::Enter).await;
        assert!(h.app.dialog.is_some(), "the name has to be typed");
        h.press(Code::Esc).await;

        let rule = Rule {
            contexts: vec!["*prod*".into()],
            resources: vec!["contexts".into()],
            actions: vec!["delete".into()],
            deny: true,
            reason: Some("keep it".into()),
            ..Rule::default()
        };
        let startup = Startup {
            contexts: vec!["prod-eu".into()],
            context: "kind-dev".into(),
            view: "pods".into(),
            guardrails: vec![rule],
            ..Startup::default()
        };
        let mut h = Harness::new(fake::demo(), startup).await;
        h.command("ctx").await;
        h.key(Key::ctrl('d')).await;
        assert!(h.app.dialog.is_none());
        assert_eq!(h.app.flash.as_ref().unwrap().text, "blocked by guardrail: keep it");
        assert_eq!(kubeconfig.0.lock().unwrap().len(), 1);
        assert_eq!(h.names(), ["prod-eu"]);

        let fake = fake::demo();
        let mut h = on("kind-dev", fake, true).await;
        h.command("ctx").await;
        assert!(!h.app.view_hints().iter().any(|(k, _)| *k == "ctrl-d"));
        let effects = h.app.update(Event::Key(Key::ctrl('d')));
        assert_eq!(effects, []);
    }

    #[tokio::test]
    async fn an_answer_for_a_row_left_since_asks_nothing() {
        let (mut h, _) = open(&["kind-dev", "old"], &[]).await;
        let effects = h.app.update(Event::Key(Key::ctrl('d')));
        h.app.update(Event::Key(Key::new(Code::Down)));
        h.run(effects);
        h.settle().await;
        assert!(h.app.dialog.is_none());
    }
}

/// The cluster itself refuses changes where the app is read-only.
mod changes_allowed {
    use super::*;

    #[tokio::test]
    async fn only_in_a_context_that_isnt_read_only() {
        let fake = fake::demo();
        let startup = Startup {
            contexts: vec!["kind-dev".into(), "prod-eu".into()],
            context: "kind-dev".into(),
            view: "pods".into(),
            readonly_contexts: vec!["prod-eu".into()],
            ..Startup::default()
        };
        let mut h = Harness::new(fake.clone(), startup).await;
        assert_eq!(fake.changes().as_deref(), Some("kind-dev"));
        // The other cluster isn't there yet; what runs here may go on.
        h.typed(":ctx prod-eu").await;
        let effects = h.app.update(Event::Key(Key::new(Code::Enter)));
        h.run(effects);
        h.runner.permit(&h.app);
        assert_eq!(fake.changes().as_deref(), Some("kind-dev"));
        let named = |name: &str| {
            let context = name.into();
            fake.clone().with_info(model::feed::ClusterInfo { context, ..Default::default() })
        };
        named("prod-eu");
        h.settle().await;
        assert_eq!(fake.changes(), None);
        named("kind-dev");
        h.command("ctx kind-dev").await;
        assert_eq!(fake.changes().as_deref(), Some("kind-dev"));
    }

    #[tokio::test]
    async fn a_reload_and_the_command_line_count_too() {
        let fake = fake::demo();
        let mut h = on("kind-dev", fake.clone(), false).await;
        assert_eq!(fake.changes().as_deref(), Some("kind-dev"));
        let rules = |readonly| {
            Event::Config(Ok(Box::new(app::Settings { readonly, ..Default::default() })))
        };
        h.feed(rules(true));
        assert_eq!(fake.changes(), None);
        h.feed(rules(false));
        assert_eq!(fake.changes().as_deref(), Some("kind-dev"));
        on("kind-dev", fake.clone(), true).await;
        assert_eq!(fake.changes(), None);
    }

    /// The context's name is on screen, but its cluster isn't there.
    #[tokio::test]
    async fn a_switch_that_fails_leaves_nothing_to_act_on() {
        let fake = fake::demo();
        let (tx, events) = mpsc::unbounded_channel();
        let connect: Connect =
            Arc::new(|_| Box::pin(async { Err(anyhow::anyhow!("no route to it")) }));
        let runner = Runner::new(Arc::new(fake.clone()), connect, tx);
        let (app, effects) = App::new(Startup {
            contexts: vec!["kind-dev".into(), "other".into()],
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            ..Startup::default()
        });
        let mut h = Harness { app, runner, events, quit: false };
        h.feed(Event::Resize { width: 120, height: 30 });
        h.run(effects);
        h.settle().await;
        assert!(!h.names().is_empty());
        h.command("ctx other").await;
        h.command("pods").await;
        assert!(!h.names().iter().any(|n| n == "db-0"), "a pod of kind-dev: {:?}", h.names());
        h.key(Key::ctrl('d')).await;
        h.typed("y").await;
        assert!(fake.deleted().is_empty());
        // Asked for again, it is tried again.
        let effects = {
            h.typed(":ctx other").await;
            h.app.update(Event::Key(Key::new(Code::Enter)))
        };
        assert!(effects.iter().any(|e| matches!(e, app::Effect::SwitchContext(_))), "{effects:?}");
    }

    /// Confirmed on one cluster, it is finished there after a switch.
    #[tokio::test]
    async fn a_switch_doesnt_stop_what_was_confirmed() {
        let (old, new) = (fake::demo(), fake::demo());
        let (tx, events) = mpsc::unbounded_channel();
        let connect: Connect = {
            let new = new.clone();
            Arc::new(move |_| {
                let new = new.clone();
                Box::pin(async move { Ok(Arc::new(new) as Arc<dyn cluster::Cluster>) })
            })
        };
        let runner = Runner::new(Arc::new(old.clone()), connect, tx);
        let (app, effects) = App::new(Startup {
            contexts: vec!["kind-dev".into(), "prod-eu".into()],
            context: "kind-dev".into(),
            namespace: Some("shop".into()),
            view: "pods".into(),
            readonly_contexts: vec!["prod-eu".into()],
            ..Startup::default()
        });
        let mut h = Harness { app, runner, events, quit: false };
        h.feed(Event::Resize { width: 120, height: 30 });
        h.run(effects);
        h.settle().await;
        let all = h.names().len();
        h.typed(" ").await;
        h.press(Code::End).await;
        h.key(Key::ctrl(' ')).await;
        h.key(Key::ctrl('d')).await;
        assert!(h.app.dialog.is_some());
        // No wait between them: the deletes haven't begun.
        h.feed(Event::Key(Key::char('y')));
        for c in ":ctx prod-eu".chars() {
            h.feed(Event::Key(Key::char(c)));
        }
        h.feed(Event::Key(Key::new(Code::Enter)));
        assert!(old.deleted().is_empty());
        h.settle().await;
        assert_eq!((old.deleted().len(), new.deleted().len()), (all, 0));
        assert_eq!(old.changes().as_deref(), Some("kind-dev"), "not closed behind it");
    }
}

/// The namespaces on the keys are the cluster's.
mod known_namespaces {
    use super::*;

    fn ns(name: &str) -> Row {
        Row::new(format!("uid-{name}"), None, name, vec![name.into(), "Active".into(), "1d".into()])
    }

    /// Started with these remembered; the cluster has default, kube-system
    /// and shop.
    async fn start(fake: &FakeCluster, last: &str, favourites: &[&str]) -> Harness {
        let state = remembered(Some(last), favourites);
        let startup = Startup {
            contexts: vec!["kind-dev".into()],
            context: "kind-dev".into(),
            namespace: Some(last.into()),
            favourites: favourites.iter().map(|f| f.to_string()).collect(),
            view: "pods".into(),
            remembered: [("kind-dev".to_string(), state)].into(),
            ..Startup::default()
        };
        Harness::new(fake.clone(), startup).await
    }

    /// What the next start would find.
    fn saved(h: &Harness) -> app::Remembered {
        h.app.remembered("kind-dev").cloned().unwrap()
    }

    fn flash(h: &Harness) -> &str {
        h.app.flash.as_ref().map_or("", |f| &f.text)
    }

    #[tokio::test]
    async fn one_the_cluster_lacks_gets_no_key_and_isnt_saved() {
        let mut h = start(&fake::demo(), "shop", &["shop"]).await;
        h.command("pods xxasx").await;
        assert_eq!(flash(&h), "no namespace named \"xxasx\"");
        assert_eq!(h.app.favourites, ["shop"]);
        assert_eq!(saved(&h), remembered(Some("shop"), &["shop"]));
        assert_eq!(h.app.namespace.as_deref(), Some("xxasx"), "it still opens");
        h.command("pods kube-system").await;
        assert_eq!(saved(&h), remembered(Some("kube-system"), &["kube-system", "shop"]));
    }

    #[tokio::test]
    async fn remembered_ones_that_are_gone_lose_their_keys() {
        let mut h = start(&fake::demo(), "xxasx", &["xxasx", "app", "shop", "default"]).await;
        assert_eq!(h.app.favourites, ["shop", "default"]);
        assert_eq!(saved(&h), remembered(Some("shop"), &["shop", "default"]));
        assert_eq!(flash(&h), "no namespace named \"xxasx\"");
        assert!(h.names().is_empty(), "what is on screen stays");
        h.typed("1").await;
        assert!(!h.names().is_empty());
    }

    #[tokio::test]
    async fn one_made_or_deleted_meanwhile_counts_at_once() {
        let fake = fake::demo();
        let mut h = start(&fake, "shop", &["shop"]).await;
        h.command("pods new").await;
        assert_eq!(h.app.favourites, ["shop"]);
        let made = WatchEvent::Changes { upserts: vec![ns("new")], deletes: vec![] };
        fake.push("namespaces", made);
        h.settle().await;
        assert_eq!(saved(&h), remembered(Some("new"), &["new", "shop"]));
        let gone = WatchEvent::Changes { upserts: vec![], deletes: vec!["uid-new".into()] };
        fake.push("namespaces", gone);
        h.settle().await;
        assert_eq!(saved(&h), remembered(Some("shop"), &["shop"]));
    }

    #[tokio::test]
    async fn without_the_right_to_list_them_all_are_kept() {
        let fake = fake::demo().with_table("namespaces", &["NAME"], vec![]);
        let mut h = start(&fake, "app", &["app", "shop"]).await;
        fake.push("namespaces", WatchEvent::Stale("forbidden".into()));
        h.settle().await;
        h.command("pods other").await;
        assert_eq!(saved(&h), remembered(Some("other"), &["other", "app", "shop"]));
    }
}
