//! Terminal lifecycle and the event loop.
//!
//! The loop owns the terminal and the [`App`], and never awaits the network:
//! input, ticks and effect results all arrive on one channel. Each turn it
//! drains whatever is queued, so a burst of events costs one redraw.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use crossterm::event::EventStream;
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute};
use futures::StreamExt;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::task::JoinHandle;

use crate::app::{App, AppEvent, Effect};
use crate::cluster::Cluster;
use crate::ui;

const TICK: Duration = Duration::from_secs(1);

type Term = Terminal<CrosstermBackend<io::Stdout>>;

/// Whether the terminal is in TUI mode. Leaving twice would be harmful: a
/// second "leave alternate screen" restores the saved cursor on the main
/// screen and draws over whatever was printed in between (the panic message).
static IN_TUI: AtomicBool = AtomicBool::new(false);

fn enter_tui() -> io::Result<()> {
    terminal::enable_raw_mode()?;
    IN_TUI.store(true, Ordering::SeqCst);
    execute!(io::stdout(), EnterAlternateScreen, cursor::Hide)
}

fn leave_tui() -> io::Result<()> {
    if !IN_TUI.swap(false, Ordering::SeqCst) {
        return Ok(());
    }
    let r = execute!(io::stdout(), LeaveAlternateScreen, cursor::Show);
    terminal::disable_raw_mode()?;
    r
}

/// Restores the terminal however [`run`] is left: return, `?` or unwind.
struct TuiGuard;

impl Drop for TuiGuard {
    fn drop(&mut self) {
        let _ = leave_tui();
    }
}

pub fn run(rt: &Runtime, cluster: Arc<dyn Cluster>, app: App) -> Result<()> {
    // Restore the terminal before the panic message prints, or it lands in
    // the alternate screen in raw mode and the shell is left unusable.
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = leave_tui();
        tracing::error!("panic: {info}");
        prev(info);
    }));
    enter_tui()?;
    let _guard = TuiGuard;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    rt.block_on(event_loop(&mut term, cluster, app))
}

async fn event_loop(term: &mut Term, cluster: Arc<dyn Cluster>, mut app: App) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let input = spawn_input(tx.clone());
    let ticker = spawn_ticker(tx.clone());
    let exec = Executor { cluster, tx };
    // Test hook for the terminal-restore check in scripts/: panic once the
    // first frame is on screen.
    let panic_after_draw = std::env::var_os("K9SRS_TEST_PANIC").is_some();

    for effect in app.start() {
        exec.run(effect);
    }
    let mut res = Ok(());
    loop {
        if app.take_dirty() {
            if let Err(e) = term.draw(|f| ui::draw(f, &app)) {
                res = Err(e.into());
                break;
            }
            if panic_after_draw {
                panic!("K9SRS_TEST_PANIC is set");
            }
        }
        let Some(event) = rx.recv().await else { break };
        for effect in app.update(event) {
            exec.run(effect);
        }
        while let Ok(event) = rx.try_recv() {
            for effect in app.update(event) {
                exec.run(effect);
            }
        }
        if app.should_quit() {
            break;
        }
    }
    input.abort();
    ticker.abort();
    res
}

fn spawn_input(tx: UnboundedSender<AppEvent>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut events = EventStream::new();
        while let Some(event) = events.next().await {
            match event {
                Ok(event) => {
                    if tx.send(AppEvent::Input(event)).is_err() {
                        break;
                    }
                }
                Err(e) => {
                    tracing::error!("reading terminal input: {e}");
                    break;
                }
            }
        }
    })
}

fn spawn_ticker(tx: UnboundedSender<AppEvent>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        interval.tick().await;
        loop {
            interval.tick().await;
            if tx.send(AppEvent::Tick).is_err() {
                break;
            }
        }
    })
}

/// Carries out [`Effect`]s on the runtime and posts their results back.
struct Executor {
    cluster: Arc<dyn Cluster>,
    tx: UnboundedSender<AppEvent>,
}

impl Executor {
    fn run(&self, effect: Effect) {
        let (cluster, tx) = (self.cluster.clone(), self.tx.clone());
        match effect {
            Effect::FetchServerVersion => {
                tokio::spawn(async move {
                    let res = cluster.server_version().await.map_err(|e| {
                        tracing::warn!("server version: {e}");
                        e.to_string()
                    });
                    let _ = tx.send(AppEvent::ServerVersion(res));
                });
            }
        }
    }
}
