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
    let fake = cluster::fake::demo();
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
        ..Startup::default()
    });
    app.update(Event::Resize { width, height });
    app.update(Event::Info(Ok(block_on(fake.info()).unwrap())));
    app.update(Event::Usage(block_on(fake.usage()).unwrap()));
    let effects = app.update(Event::Discovered(Ok(block_on(fake.discover()).unwrap())));
    run(&mut app, &fake, effects);
    app
}

/// Carries out watch effects synchronously: the first two messages (columns
/// and the list) of each new watch.
pub fn run(app: &mut App, fake: &cluster::fake::FakeCluster, effects: Vec<Effect>) {
    for effect in effects {
        if let Effect::Watch {
            id,
            kind,
            namespace,
        } = effect
        {
            let events: Vec<_> =
                block_on(fake.watch(&kind, namespace.as_deref()).take(2).collect());
            for event in events {
                app.update(Event::Watch(id, event));
            }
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
        .map(|y| {
            (0..area.width)
                .map(|x| buffer[(x, y)].symbol().to_string())
                .collect::<String>()
        })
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
