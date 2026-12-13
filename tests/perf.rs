//! Timings for 5,000 pods across 50 namespaces, the budget in docs/PLAN.md.
//! Ignored by default; run in release mode:
//!
//!     cargo test --release --test perf -- --ignored --nocapture

use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
use k9s_rs::app::{App, AppEvent, View};
use k9s_rs::cluster::fake::FakeCluster;
use k9s_rs::model::columns::ColumnSet;
use k9s_rs::model::registry::Registry;
use k9s_rs::model::row::RowRef;
use kube::core::DynamicObject;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use serde_json::json;

const PODS: usize = 5_000;

fn pod(i: usize) -> DynamicObject {
    serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": format!("app-{i:05}-7f9c6d5b8-x2k4p"), "namespace": format!("load-{:02}", i % 50),
                     "uid": format!("uid-{i}"), "creationTimestamp": "2026-01-01T00:00:00Z",
                     "labels": {"app": format!("app-{}", i % 100), "pod-template-hash": "7f9c6d5b8"}},
        "spec": {"nodeName": "node-a", "containers": [{"name": "app", "image": "nginx:1.27"}, {"name": "sidecar", "image": "envoy"}]},
        "status": {"phase": "Running", "podIP": format!("10.0.{}.{}", i / 250, i % 250), "containerStatuses": [
            {"name": "app", "ready": true, "restartCount": i % 4, "image": "x", "imageID": "", "state": {"running": {}}},
            {"name": "sidecar", "ready": !i.is_multiple_of(10), "restartCount": 0, "image": "x", "imageID": "", "state": {"running": {}}}
        ]}
    }))
    .unwrap()
}

fn time<T>(what: &str, budget: Duration, f: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = f();
    let took = start.elapsed();
    println!("{what:<44} {:>9.2} ms  (budget {} ms)", took.as_secs_f64() * 1e3, budget.as_millis());
    assert!(took <= budget, "{what} took {took:?}, over its {budget:?} budget");
    out
}

fn key(c: char) -> AppEvent {
    AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)))
}

#[test]
#[ignore]
fn five_thousand_pods() {
    let objects: Vec<_> = (0..PODS).map(pod).collect();
    let kind = Registry::builtin().lookup("po").unwrap().clone();
    let cols = ColumnSet::for_kind(&kind);

    // In the feed task, off the UI thread.
    let rows: Vec<RowRef> = time("project 5k pods into rows (feed task)", Duration::from_millis(400), || {
        objects.iter().map(|o| Arc::new(cols.project(o))).collect()
    });

    let mut app = App::new(FakeCluster::info(), "default".into(), false);
    app.start();
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Char('0'), KeyModifiers::NONE))));
    let id = match app.top() {
        Some(View::Table(t)) => t.id,
        _ => unreachable!(),
    };
    time("apply a 5k-row snapshot (UI thread)", Duration::from_millis(30), || {
        app.update(AppEvent::Rows { view: id, rows: rows.clone(), relist: true, at: Instant::now() })
    });
    // Live changes are diffed against the rows shown, for highlights.
    time("apply 5k rows of live changes (UI thread)", Duration::from_millis(30), || {
        app.update(AppEvent::Rows { view: id, rows: rows.clone(), relist: false, at: Instant::now() })
    });

    let mut term = Terminal::new(TestBackend::new(200, 60)).unwrap();
    term.draw(|f| k9s_rs::ui::draw(f, &mut app)).unwrap();
    let frames = 100;
    let per_frame = time("draw 100 frames, 200x60 (UI thread)", Duration::from_millis(16 * frames), || {
        let start = Instant::now();
        for _ in 0..frames {
            term.draw(|f| k9s_rs::ui::draw(f, &mut app)).unwrap();
        }
        start.elapsed() / frames as u32
    });
    println!("{:<44} {:>9.2} ms", "  per frame", per_frame.as_secs_f64() * 1e3);
    assert!(per_frame < Duration::from_millis(4), "a frame took {per_frame:?}");

    app.update(key('/'));
    time("filter keystrokes '/app-01' over 5k rows", Duration::from_millis(16 * 7), || {
        for c in "app-01".chars() {
            app.update(key(c));
        }
    });
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))));
    assert!(app.prompt.is_none());
    let shown = match app.top() {
        Some(View::Table(t)) => t.model.len(),
        _ => unreachable!(),
    };
    assert_eq!(shown, 1000, "app-01000..app-01999");

    time("sort 5k rows by STATUS", Duration::from_millis(16), || app.update(key('S')));
    time("move cursor 1000 rows", Duration::from_millis(16), || {
        for _ in 0..1000 {
            app.update(key('j'));
        }
    });
}

const EVENTS: usize = 1_000;

fn warning_event(i: usize) -> DynamicObject {
    serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "Event",
        "metadata": {"name": format!("ev-{i:05}"), "namespace": format!("load-{:02}", i % 50),
                     "uid": format!("ev-uid-{i}"), "creationTimestamp": "2026-01-01T00:00:00Z"},
        "involvedObject": {"kind": "Pod", "namespace": format!("load-{:02}", i % 50),
                           "name": format!("app-{:05}-7f9c6d5b8-x2k4p", i % 300)},
        "reason": if i.is_multiple_of(3) { "BackOff" } else { "Unhealthy" },
        "message": "Back-off restarting failed container app in pod app-00001-7f9c6d5b8-x2k4p",
        "type": "Warning", "count": 1 + i % 7,
        "lastTimestamp": "2026-01-01T00:00:00Z"
    }))
    .unwrap()
}

#[test]
#[ignore]
fn pulses_over_five_thousand_pods_and_a_thousand_warnings() {
    let registry = Registry::builtin();
    let pod_cols = ColumnSet::for_kind(registry.lookup("po").unwrap());
    let event_cols = ColumnSet::for_kind(registry.lookup("events").unwrap());
    let pods: Vec<RowRef> = (0..PODS).map(|i| Arc::new(pod_cols.project(&pod(i)))).collect();
    let events: Vec<RowRef> = (0..EVENTS).map(|i| Arc::new(event_cols.project(&warning_event(i)))).collect();

    let mut app = App::new(FakeCluster::info(), "default".into(), false);
    app.start();
    app.update(key('0'));
    for c in ":pulses".chars() {
        app.update(key(c));
    }
    app.update(AppEvent::Input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE))));
    // A minute after the events, so all of them are recent.
    app.now = 1_767_225_600 + 60;
    let (pods_id, events_id) = match app.top() {
        Some(View::Pulses(p)) => {
            let pods = p.tiles.iter().find(|t| t.feed.resource.plural == "pods").map(|t| t.watch).unwrap();
            (pods, p.events.watch)
        }
        _ => unreachable!(),
    };
    time("apply 5k pods + 1k events to pulses (UI)", Duration::from_millis(30), || {
        app.update(AppEvent::Rows { view: pods_id, rows: pods.clone(), relist: true, at: Instant::now() });
        app.update(AppEvent::Rows { view: events_id, rows: events.clone(), relist: true, at: Instant::now() });
    });
    match app.top() {
        Some(View::Pulses(p)) => assert!(!p.warnings(app.now).is_empty(), "the warnings are counted"),
        _ => unreachable!(),
    }

    let mut term = Terminal::new(TestBackend::new(200, 60)).unwrap();
    term.draw(|f| k9s_rs::ui::draw(f, &mut app)).unwrap();
    let screen = format!("{:?}", term.backend().buffer());
    assert!(screen.contains("Pods 5000"), "{screen}");
    let frames = 100;
    let per_frame = time("draw 100 pulses frames, 200x60 (UI)", Duration::from_millis(16 * frames), || {
        let start = Instant::now();
        for _ in 0..frames {
            term.draw(|f| k9s_rs::ui::draw(f, &mut app)).unwrap();
        }
        start.elapsed() / frames as u32
    });
    println!("{:<44} {:>9.2} ms", "  per frame", per_frame.as_secs_f64() * 1e3);
    assert!(per_frame < Duration::from_millis(4), "a frame took {per_frame:?}");
}
