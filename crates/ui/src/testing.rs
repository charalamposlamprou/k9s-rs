//! Builds app states from the demo cluster without a runtime, and renders
//! them to a test terminal.

use app::{App, Effect, Event, Startup};
use cluster::Cluster;
use futures::StreamExt;
use futures::executor::block_on;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::buffer::Buffer;

use crate::{Theme, draw};

/// The demo cluster on the pods view of `shop`, sized `width`×`height`.
pub fn demo_app(width: u16, height: u16) -> App {
    demo_with(width, height).0
}

/// The demo app and its fake, for tests that go on to press keys.
pub fn demo_with(width: u16, height: u16) -> (App, cluster::fake::FakeCluster) {
    let ns = |name: &&str| model::table::Row::new(format!("ns-{name}"), None, *name, vec![]);
    let names = ["default", "kube-system", "shop", "monitoring", "jobs"];
    let fake = cluster::fake::demo().with_table(
        "namespaces",
        &["NAME", "STATUS", "AGE"],
        names.iter().map(ns).collect(),
    );
    let (mut app, _) = App::new(Startup {
        contexts: vec!["kind-dev".into(), "prod-eu".into()],
        context: "kind-dev".into(),
        namespace: Some("shop".into()),
        view: "pods".into(),
        favourites: vec![
            "default".into(),
            "kube-system".into(),
            "monitoring".into(),
            "jobs".into(),
        ],
        // Fixed, so snapshots do not change with each release.
        version: "0.1.0".into(),
        ..Startup::default()
    });
    app.update(Event::Resize { width, height });
    app.update(Event::Info(Ok(block_on(fake.info()).unwrap())));
    app.update(Event::Usage(block_on(fake.usage()).unwrap()));
    let effects = app.update(Event::Discovered(Ok(block_on(fake.discover()).unwrap())));
    run(&mut app, &fake, effects);
    (app, fake)
}

/// Presses keys, carrying out what they ask of the cluster.
pub fn press(app: &mut App, fake: &cluster::fake::FakeCluster, keys: &[app::keys::Key]) {
    for key in keys {
        let effects = app.update(Event::Key(*key));
        run(app, fake, effects);
    }
}

pub fn chars(s: &str) -> Vec<app::keys::Key> {
    s.chars().map(app::keys::Key::char).collect()
}

/// Carries out effects synchronously: the first two messages (columns and
/// the list) of each new watch, and text requests.
pub fn run(app: &mut App, fake: &cluster::fake::FakeCluster, effects: Vec<Effect>) {
    for effect in effects {
        match effect {
            Effect::Watch { id, kind, scope } => {
                let events: Vec<_> = block_on(fake.watch(&kind, &scope).take(2).collect());
                for event in events {
                    app.update(Event::Watch(id, event));
                }
            }
            Effect::Discover => {
                let kinds = block_on(fake.discover()).map_err(|e| e.to_string());
                let effects = app.update(Event::Discovered(kinds));
                run(app, fake, effects);
            }
            Effect::Describe { id, object, decode } => {
                let text = block_on(fake.describe(&object, decode)).map_err(|e| e.to_string());
                app.update(Event::Text(id, text));
            }
            Effect::Yaml { id, object, decode } => {
                let text = block_on(fake.yaml(&object, decode)).map_err(|e| e.to_string());
                app.update(Event::Text(id, text));
            }
            Effect::Metrics { id, of, namespace } => {
                let metrics = block_on(fake.metrics(of, namespace.as_deref())).unwrap();
                app.update(Event::Metrics(id, metrics));
            }
            Effect::Selector { id, object } => {
                let selector = block_on(fake.selector(&object)).map_err(|e| e.to_string());
                let effects = app.update(Event::Selector(id, selector));
                run(app, fake, effects);
            }
            Effect::Containers { id, namespace, pod } => {
                let list = block_on(fake.containers(&namespace, &pod)).map_err(|e| e.to_string());
                let effects = app.update(Event::Containers(id, list));
                run(app, fake, effects);
            }
            Effect::HelmReleases { id, namespace } => {
                let all = block_on(fake.helm_releases(namespace.as_deref()));
                app.update(Event::Helm(id, all.map_err(|e| e.to_string())));
            }
            Effect::HelmHistory { id, namespace, name } => {
                let all = block_on(fake.helm_history(&namespace, &name));
                app.update(Event::Helm(id, all.map_err(|e| e.to_string())));
            }
            Effect::HelmRollbackPlan { id, namespace, name, revision } => {
                let plan = block_on(fake.helm_rollback_plan(&namespace, &name, revision));
                app.update(Event::HelmRollbackPlan(id, plan.map_err(|e| e.to_string())));
            }
            Effect::LogPods { id, object } => {
                let pods: Vec<_> = block_on(fake.log_pods(&object).take(1).collect());
                for pods in pods {
                    let effects = app.update(Event::LogPods(id, pods));
                    run(app, fake, effects);
                }
            }
            Effect::Logs { id, request } => {
                // The lines already there; a followed stream would wait for more.
                let events: Vec<_> = block_on(fake.logs(request).take(1).collect());
                for event in events {
                    app.update(Event::Log(id, event));
                }
            }
            Effect::Restart { id, object } => {
                block_on(fake.restart(&object)).unwrap();
                app.update(Event::Done(id, Ok(format!("Restarted {}", object.name))));
            }
            Effect::Scale { id, object, replicas } => {
                block_on(fake.scale(&object, replicas)).unwrap();
                app.update(Event::Done(id, Ok(format!("Scaled {} to {replicas}", object.name))));
            }
            Effect::Delete { id, objects, now } => {
                for object in &objects {
                    block_on(fake.delete(object, now)).unwrap();
                }
                app.update(Event::Done(id, Ok(format!("Deleted {}", objects[0].name))));
            }
            _ => {}
        }
    }
}

pub fn render(app: &App) -> Buffer {
    let backend = TestBackend::new(app.width, app.height);
    let mut terminal = Terminal::new(backend).unwrap();
    terminal.draw(|f| draw(f, app, &Theme::default())).unwrap();
    terminal.backend().buffer().clone()
}

/// The buffer as text, one line per row, trailing spaces kept.
pub fn text(buffer: &Buffer) -> String {
    let area = buffer.area;
    (0..area.height)
        .map(|y| (0..area.width).map(|x| buffer[(x, y)].symbol().to_string()).collect::<String>())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Position of the first cell where `needle` starts.
pub fn find(buffer: &Buffer, needle: &str) -> Option<(u16, u16)> {
    let lines = text(buffer);
    for (y, line) in lines.lines().enumerate() {
        if let Some(byte) = line.find(needle) {
            let x = line[..byte].chars().count();
            return Some((x as u16, y as u16));
        }
    }
    None
}
