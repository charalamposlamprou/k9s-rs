//! The terminal loop: keys from an input thread, cluster events from the
//! runner, a one-second tick; one frame drawn per batch of events. Ends on
//! quit, on a signal, or when the terminal goes away.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use app::{App, Effect, Event};
use crossterm::event::Event as TermEvent;
use ratatui::DefaultTerminal;
use runtime::Runner;
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use ui::Theme;

use crate::{clipboard, keymap};

/// Why the loop should stop without a key: a signal or a dead terminal.
#[derive(Debug)]
pub struct Stop(pub String);

pub async fn run(
    terminal: &mut DefaultTerminal,
    mut app: App,
    mut runner: Runner,
    first: Vec<Effect>,
    events_tx: UnboundedSender<Event>,
    mut events: UnboundedReceiver<Event>,
    theme: Theme,
) -> Result<()> {
    let (stop_tx, mut stop) = mpsc::unbounded_channel::<Stop>();
    spawn_input(events_tx, stop_tx.clone());
    spawn_signals(stop_tx);

    let size = terminal.size()?;
    let mut quit =
        apply(&mut app, &mut runner, Event::Resize { width: size.width, height: size.height });
    for effect in first {
        quit |= !runner.run(effect);
    }
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    while !quit {
        if let Err(e) = terminal.draw(|f| ui::draw(f, &app, &theme)) {
            tracing::info!("terminal gone while drawing: {e}");
            break;
        }
        tokio::select! {
            Some(event) = events.recv() => {
                quit |= apply(&mut app, &mut runner, event);
                // Take everything already waiting before the next frame.
                while let Ok(event) = events.try_recv() {
                    quit |= apply(&mut app, &mut runner, event);
                }
            }
            _ = ticker.tick() => {
                quit |= apply(&mut app, &mut runner, Event::Tick { now: now() });
            }
            Some(Stop(why)) = stop.recv() => {
                tracing::info!("stopping: {why}");
                break;
            }
        }
    }
    Ok(())
}

/// Runs one event through the app. True when the app asked to quit.
fn apply(app: &mut App, runner: &mut Runner, event: Event) -> bool {
    let mut quit = false;
    let mut effects = app.update(event);
    while !effects.is_empty() {
        let mut more = Vec::new();
        for effect in effects {
            match effect {
                // The terminal is ours: copying happens here, not in the runner.
                Effect::Copy(text) => {
                    if let Err(e) = clipboard::copy(&text) {
                        more.extend(app.update(Event::Done(0, Err(e))));
                    }
                }
                effect => quit |= !runner.run(effect),
            }
        }
        effects = more;
    }
    quit
}

/// Gives the terminal back. Errors are ignored: the terminal may be gone,
/// and reporting that on it would fail too (`ratatui::restore` prints with
/// `eprintln!`, which panics when stderr is a dead terminal).
pub fn restore() {
    use crossterm::{cursor, execute, terminal};
    let _ = terminal::disable_raw_mode();
    let _ = execute!(std::io::stdout(), terminal::LeaveAlternateScreen, cursor::Show);
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

/// Terminal input on its own thread: `read` blocks. A read error means the
/// terminal is gone.
fn spawn_input(events: UnboundedSender<Event>, stop: UnboundedSender<Stop>) {
    std::thread::spawn(move || {
        loop {
            match crossterm::event::read() {
                Ok(TermEvent::Key(k)) => {
                    if let Some(key) = keymap::key(k)
                        && events.send(Event::Key(key)).is_err()
                    {
                        return;
                    }
                }
                Ok(TermEvent::Resize(width, height)) => {
                    if events.send(Event::Resize { width, height }).is_err() {
                        return;
                    }
                }
                Ok(_) => {}
                Err(e) => {
                    let _ = stop.send(Stop(format!("terminal input failed: {e}")));
                    return;
                }
            }
        }
    });
}

#[cfg(unix)]
fn spawn_signals(stop: UnboundedSender<Stop>) {
    use tokio::signal::unix::{SignalKind, signal};
    for (kind, name) in [
        (SignalKind::hangup(), "SIGHUP"),
        (SignalKind::terminate(), "SIGTERM"),
        (SignalKind::interrupt(), "SIGINT"),
    ] {
        let stop = stop.clone();
        tokio::spawn(async move {
            if let Ok(mut s) = signal(kind) {
                s.recv().await;
                let _ = stop.send(Stop(name.into()));
            }
        });
    }
}

#[cfg(not(unix))]
fn spawn_signals(stop: UnboundedSender<Stop>) {
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _ = stop.send(Stop("ctrl-c".into()));
        }
    });
}
