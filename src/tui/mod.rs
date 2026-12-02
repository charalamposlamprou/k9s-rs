//! Terminal lifecycle and the event loop.
//!
//! The loop owns the terminal and the [`App`], and never awaits the network:
//! input, ticks and effect results all arrive on one channel. Each turn it
//! drains whatever is queued, so a burst of events costs one redraw.

use std::collections::HashMap;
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

use crate::app::{App, AppEvent, Effect, ViewId};
use crate::cluster::{Cluster, cache};
use crate::model::columns::ColumnSet;
use crate::model::registry::ResourceKind;
use crate::{feed, ui};

const TICK: Duration = Duration::from_secs(1);
/// Don't hold a CRD's table back for long waiting on its columns.
const CRD_TIMEOUT: Duration = Duration::from_secs(3);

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
    let mut exec = Executor { cluster, tx, watches: HashMap::new() };
    // Test hook for the terminal-restore check in scripts/: panic once the
    // first frame is on screen.
    let panic_after_draw = std::env::var_os("K9SRS_TEST_PANIC").is_some();

    for effect in app.start() {
        exec.run(effect);
    }
    let mut res = Ok(());
    loop {
        if app.take_dirty() {
            if let Err(e) = term.draw(|f| ui::draw(f, &mut app)) {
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
    exec.stop_all();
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

/// For a kind without its own columns that may be a CRD, its printer
/// columns, which the UI is told about before any rows arrive.
async fn crd_columns(
    cluster: &dyn Cluster,
    kind: &ResourceKind,
    view: ViewId,
    columns: Arc<ColumnSet>,
    tx: &UnboundedSender<AppEvent>,
) -> Arc<ColumnSet> {
    // CRD groups always contain a dot; core and apps never do.
    if !columns.is_generic() || !kind.group.contains('.') {
        return columns;
    }
    match tokio::time::timeout(CRD_TIMEOUT, cluster.printer_columns(kind)).await {
        Ok(Ok(Some(printer))) if !printer.is_empty() => {
            let columns = Arc::new(ColumnSet::from_printer_columns(&printer));
            let _ = tx.send(AppEvent::Columns { view, columns: columns.clone() });
            columns
        }
        Ok(Ok(_)) => columns,
        Ok(Err(e)) => {
            tracing::debug!("printer columns of {}: {e}", kind.full_name());
            columns
        }
        Err(_) => {
            tracing::warn!("printer columns of {}: timed out", kind.full_name());
            columns
        }
    }
}

/// Carries out [`Effect`]s on the runtime and posts their results back.
struct Executor {
    cluster: Arc<dyn Cluster>,
    tx: UnboundedSender<AppEvent>,
    watches: HashMap<ViewId, JoinHandle<()>>,
}

impl Executor {
    fn run(&mut self, effect: Effect) {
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
            Effect::Discover => {
                tokio::spawn(async move {
                    let path = cache::discovery_path(&cluster.info().context);
                    let cached = path.as_ref().and_then(cache::load);
                    let had_cache = cached.is_some();
                    if let Some(kinds) = cached {
                        let _ = tx.send(AppEvent::Discovered { kinds, fresh: false });
                    }
                    let started = std::time::Instant::now();
                    match cluster.discover().await {
                        Ok(kinds) => {
                            tracing::info!(kinds = kinds.len(), took = ?started.elapsed(), "discovery");
                            if let Some(path) = &path {
                                cache::save(path, &kinds);
                            }
                            let _ = tx.send(AppEvent::Discovered { kinds, fresh: true });
                        }
                        Err(e) => {
                            tracing::warn!("discovery: {e}");
                            // With a cache, completion still works; say nothing.
                            if !had_cache {
                                let _ = tx.send(AppEvent::DiscoveryFailed(e.to_string()));
                            }
                        }
                    }
                });
            }
            Effect::Watch { view, kind, params, columns } => {
                tracing::debug!(view, kind = %kind.full_name(), ?params, "watch");
                let handle = tokio::spawn(async move {
                    let columns = crd_columns(&*cluster, &kind, view, columns, &tx).await;
                    let events = cluster.watch(&kind, &params);
                    feed::run(view, events, columns, tx).await
                });
                if let Some(old) = self.watches.insert(view, handle) {
                    old.abort();
                }
            }
            Effect::Unwatch(view) => {
                if let Some(h) = self.watches.remove(&view) {
                    h.abort();
                }
            }
        }
    }

    fn stop_all(&mut self) {
        for (_, h) in self.watches.drain() {
            h.abort();
        }
    }
}
