//! Terminal lifecycle and the event loop.
//!
//! The loop owns the terminal and the [`App`], and never awaits the network:
//! input, ticks and effect results all arrive on one channel. Each turn it
//! drains whatever is queued, so a burst of events costs one redraw.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use crossterm::event::EventStream;
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute};
use futures::StreamExt;
use futures::future::BoxFuture;
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::task::JoinHandle;

use crate::app::{App, AppEvent, Effect, TextKind, ViewId};
use crate::cluster::{Cluster, cache};
use crate::model::age;
use crate::model::columns::ColumnSet;
use crate::model::registry::ResourceKind;
use crate::render;
use crate::{feed, ui};

const TICK: Duration = Duration::from_secs(1);
/// Log lines are handed to the UI in batches at most this often.
const LOG_BATCH: Duration = Duration::from_millis(50);
/// Bound one-shot requests, so a hung API server can't leave a view loading.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

/// Connects to a kubeconfig context, for `:ctx`.
pub type Connector = Arc<dyn Fn(String) -> BoxFuture<'static, anyhow::Result<Arc<dyn Cluster>>> + Send + Sync>;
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

pub fn run(rt: &Runtime, cluster: Arc<dyn Cluster>, connector: Connector, app: App) -> Result<()> {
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
    rt.block_on(event_loop(&mut term, cluster, connector, app))
}

async fn event_loop(term: &mut Term, cluster: Arc<dyn Cluster>, connector: Connector, mut app: App) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let input = spawn_input(tx.clone());
    let ticker = spawn_ticker(tx.clone());
    let mut exec = Executor { cluster, connector, switched: Arc::default(), tx, tasks: HashMap::new() };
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
        exec.handle(&mut app, event);
        while let Ok(event) = rx.try_recv() {
            exec.handle(&mut app, event);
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

/// Forwards log lines in batches, so a chatty pod costs a redraw per batch,
/// not per line.
async fn stream_logs(
    view: ViewId,
    mut lines: futures::stream::BoxStream<'static, Result<String, String>>,
    tx: UnboundedSender<AppEvent>,
) {
    let mut batch = Vec::new();
    let mut deadline: Option<tokio::time::Instant> = None;
    loop {
        let flush_at = deadline.unwrap_or_else(tokio::time::Instant::now);
        tokio::select! {
            biased;
            line = lines.next() => match line {
                Some(Ok(l)) => {
                    batch.push(l);
                    deadline.get_or_insert_with(|| tokio::time::Instant::now() + LOG_BATCH);
                }
                Some(Err(e)) => {
                    let _ = tx.send(AppEvent::LogLines { view, lines: std::mem::take(&mut batch) });
                    let _ = tx.send(AppEvent::LogEnded { view, error: Some(e) });
                    return;
                }
                None => {
                    let _ = tx.send(AppEvent::LogLines { view, lines: std::mem::take(&mut batch) });
                    let _ = tx.send(AppEvent::LogEnded { view, error: None });
                    return;
                }
            },
            _ = tokio::time::sleep_until(flush_at), if deadline.is_some() => {
                deadline = None;
                if tx.send(AppEvent::LogLines { view, lines: std::mem::take(&mut batch) }).is_err() {
                    return;
                }
            }
        }
    }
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
    connector: Connector,
    /// A cluster connected for `:ctx`, adopted when the app hears of it.
    switched: Arc<Mutex<Option<Arc<dyn Cluster>>>>,
    tx: UnboundedSender<AppEvent>,
    /// What runs for each view: a watch or a log stream.
    tasks: HashMap<ViewId, JoinHandle<()>>,
}

impl Executor {
    fn handle(&mut self, app: &mut App, event: AppEvent) {
        if matches!(event, AppEvent::ContextSwitched { .. }) {
            self.stop_all();
            if let Some(cluster) = self.switched.lock().expect("not poisoned").take() {
                self.cluster = cluster;
            }
        }
        for effect in app.update(event) {
            self.run(effect);
        }
    }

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
                self.track(view, handle);
            }
            Effect::Unwatch(view) => {
                if let Some(h) = self.tasks.remove(&view) {
                    h.abort();
                }
            }
            Effect::Fetch { view, target, what } => {
                tokio::spawn(async move {
                    let text = tokio::time::timeout(REQUEST_TIMEOUT, async {
                        let obj = cluster
                            .get(&target.kind, target.namespace.as_deref(), &target.name)
                            .await
                            .map_err(|e| e.to_string())?;
                        match what {
                            TextKind::Yaml { reveal } => render::yaml::render(&obj, reveal),
                            TextKind::Describe => {
                                let uid = obj.metadata.uid.clone().unwrap_or_default();
                                let events =
                                    cluster.events_for(target.namespace.as_deref(), &uid).await.unwrap_or_else(|e| {
                                        tracing::warn!("events for {}: {e}", target.label());
                                        Vec::new()
                                    });
                                Ok(render::describe::render(&obj, &events, age::now()))
                            }
                        }
                    })
                    .await
                    .unwrap_or_else(|_| Err("timed out".into()));
                    let _ = tx.send(AppEvent::Text { view, text });
                });
            }
            Effect::Logs { view, target, opts } => {
                let lines = cluster.logs(&target, opts);
                let handle = tokio::spawn(stream_logs(view, lines, tx));
                self.track(view, handle);
            }
            Effect::SwitchContext(name) => {
                let (connector, switched) = (self.connector.clone(), self.switched.clone());
                tokio::spawn(async move {
                    match connector(name.clone()).await {
                        Ok(cluster) => {
                            let (info, contexts) = (cluster.info().clone(), cluster.contexts());
                            *switched.lock().expect("not poisoned") = Some(cluster);
                            let _ = tx.send(AppEvent::ContextSwitched { info, contexts });
                        }
                        Err(e) => {
                            let _ = tx.send(AppEvent::ContextFailed(format!("{e:#}")));
                        }
                    }
                });
            }
        }
    }

    fn track(&mut self, view: ViewId, handle: JoinHandle<()>) {
        if let Some(old) = self.tasks.insert(view, handle) {
            old.abort();
        }
    }

    fn stop_all(&mut self) {
        for (_, h) in self.tasks.drain() {
            h.abort();
        }
    }
}
