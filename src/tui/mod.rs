//! Terminal lifecycle and the event loop.
//!
//! The loop owns the terminal and the [`App`], and never awaits the network:
//! input, ticks and effect results all arrive on one channel. Each turn it
//! drains whatever is queued, so a burst of events costs one redraw.
//!
//! Editing and shells take the terminal over: the loop stops reading input,
//! leaves the TUI, runs them, and comes back with a full redraw.

mod clipboard;
mod logstream;
mod suspend;

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use crossterm::event;
use crossterm::terminal::{self, EnterAlternateScreen, LeaveAlternateScreen};
use crossterm::{cursor, execute};
use futures::future::BoxFuture;
use futures::{FutureExt, StreamExt};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use tokio::runtime::Runtime;
use tokio::sync::mpsc::{self, UnboundedSender};
use tokio::task::JoinHandle;

use crate::app::views::ObjectRef;
use crate::app::{App, AppEvent, Effect, TextKind, ViewId};
use crate::cluster::{Cluster, cache};
use crate::explain_gather::gather;
use crate::model::age;
use crate::model::columns::ColumnSet;
use crate::model::explain::explain;
use crate::model::registry::ResourceKind;
use crate::render;
use crate::{feed, ui};

const TICK: Duration = Duration::from_secs(1);
/// How often an unreachable server is asked for its version again.
const VERSION_RETRY: Duration = Duration::from_secs(5);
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

/// Back from the editor or a shell: a fresh `Terminal` has an empty back
/// buffer, so the next frame redraws everything. (`Terminal::clear` would
/// ask the terminal where its cursor is, which not every terminal answers.)
fn resume(term: &mut Term) -> io::Result<()> {
    enter_tui()?;
    execute!(io::stdout(), terminal::Clear(terminal::ClearType::All))?;
    *term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    Ok(())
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
    let mut input = Some(InputThread::start(tx.clone()));
    let ticker = spawn_ticker(tx.clone());
    let mut exec =
        Executor { cluster, connector, switched: Arc::default(), tx: tx.clone(), tasks: HashMap::new(), version: None };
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
        let mut takeovers = exec.handle(&mut app, event);
        while let Ok(event) = rx.try_recv() {
            takeovers.extend(exec.handle(&mut app, event));
        }
        for effect in takeovers {
            // Stop reading keys first, so none meant for the editor or the
            // shell is taken by the TUI.
            if let Some(i) = input.take() {
                i.stop();
            }
            let _ = leave_tui();
            let cluster = exec.cluster.clone();
            let res = match effect {
                Effect::Edit(target) => suspend::edit(&*cluster, &target).await,
                Effect::Shell(target) => suspend::shell(&*cluster, &target).await,
                _ => unreachable!("only takeovers"),
            };
            if let Err(e) = &res {
                tracing::warn!("{e}");
            }
            if let Err(e) = resume(term) {
                tracing::error!("restoring the TUI: {e}");
                return Err(e.into());
            }
            input = Some(InputThread::start(tx.clone()));
            for effect in exec.handle(&mut app, AppEvent::Resumed(res)) {
                tracing::warn!("ignoring {effect:?} on resume");
            }
        }
        if app.should_quit() {
            break;
        }
    }
    if let Some(i) = input.take() {
        i.stop();
    }
    ticker.abort();
    exec.stop_all();
    res
}

/// Reads terminal input on a thread, polling so it can be stopped between
/// keys. (crossterm's async EventStream can't be: its reader keeps waiting
/// for one more key after it's dropped.)
struct InputThread {
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

impl InputThread {
    fn start(tx: UnboundedSender<AppEvent>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            while !flag.load(Ordering::SeqCst) {
                match event::poll(Duration::from_millis(50)) {
                    Ok(false) => {}
                    Ok(true) => match event::read() {
                        Ok(ev) => {
                            if tx.send(AppEvent::Input(ev)).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            tracing::error!("reading terminal input: {e}");
                            break;
                        }
                    },
                    Err(e) => {
                        tracing::error!("polling terminal input: {e}");
                        break;
                    }
                }
            }
        });
        Self { stop, handle }
    }

    fn stop(self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = self.handle.join();
    }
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

/// Asks for the server version until it answers, so the header recovers
/// by itself; every failure is reported on the way.
async fn fetch_version(cluster: Arc<dyn Cluster>, tx: UnboundedSender<AppEvent>, retry: Duration) {
    loop {
        let res = cluster.server_version().await.map_err(|e| {
            tracing::warn!("server version: {e}");
            e.to_string()
        });
        let done = res.is_ok();
        if tx.send(AppEvent::ServerVersion(res)).is_err() || done {
            return;
        }
        tokio::time::sleep(retry).await;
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
    /// The server version fetch of the current cluster.
    version: Option<JoinHandle<()>>,
}

impl Executor {
    /// Updates the app and runs its effects, except the ones that take the
    /// terminal over, which are returned for the loop to run.
    fn handle(&mut self, app: &mut App, event: AppEvent) -> Vec<Effect> {
        if matches!(event, AppEvent::ContextSwitched { .. }) {
            self.stop_all();
            if let Some(cluster) = self.switched.lock().expect("not poisoned").take() {
                self.cluster = cluster;
            }
        }
        if let AppEvent::CopyFallback(text) = &event {
            // On the loop thread, between frames.
            let _ = self.tx.send(AppEvent::Done(match clipboard::write_osc52(text) {
                Ok(()) => Ok(format!("sent {text} to the terminal clipboard")),
                Err(e) => Err(format!("copy failed: {e}: {text}")),
            }));
            return Vec::new();
        }
        let mut takeovers = Vec::new();
        for effect in app.update(event) {
            if effect.takes_terminal() {
                takeovers.push(effect);
            } else {
                self.run(effect);
            }
        }
        takeovers
    }

    fn run(&mut self, effect: Effect) {
        let (cluster, tx) = (self.cluster.clone(), self.tx.clone());
        match effect {
            Effect::FetchServerVersion => {
                // Tracked, so a context switch silences the old cluster's.
                if let Some(old) = self.version.replace(tokio::spawn(fetch_version(cluster, tx, VERSION_RETRY))) {
                    old.abort();
                }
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
                            // With a cache, completion still works: no flash, but a
                            // start resource it lacks still needs resolving.
                            let _ = tx.send(AppEvent::DiscoveryFailed { error: e.to_string(), quiet: had_cache });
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
                let handle = tokio::spawn(logstream::stream_logs(view, cluster, target, opts, tx));
                self.track(view, handle);
            }
            Effect::Explain { view, target, kinds } => {
                let handle = tokio::spawn(async move {
                    let report = tokio::time::timeout(REQUEST_TIMEOUT, async {
                        let input = gather(&*cluster, &kinds.registry(), &target, age::now()).await?;
                        Ok(explain(&input))
                    })
                    .await
                    .unwrap_or_else(|_| Err("timed out".into()));
                    let _ = tx.send(AppEvent::Explained { view, report });
                });
                // Tracked, so leaving the view or switching context stops it.
                self.track(view, handle);
            }
            Effect::DeleteMany { targets, force } => {
                let tx = tx.clone();
                tokio::spawn(async move {
                    let res = tokio::time::timeout(REQUEST_TIMEOUT, delete_many(cluster, targets, force))
                        .await
                        .unwrap_or_else(|_| Err("timed out".into()));
                    match &res {
                        Ok(s) => tracing::info!("{s}"),
                        Err(e) => tracing::warn!("{e}"),
                    }
                    let _ = tx.send(AppEvent::Done(res));
                });
            }
            Effect::Scale(target, n) => self.change(format!("scaled {} to {n}", target.label()), async move {
                cluster.scale(&target.kind, target.namespace.as_deref().unwrap_or_default(), &target.name, n).await
            }),
            Effect::Restart(target) => self.change(format!("restarting {}", target.label()), async move {
                cluster.restart(&target.kind, target.namespace.as_deref().unwrap_or_default(), &target.name).await
            }),
            Effect::Copy(text) => match clipboard::installed_tool() {
                // A stalled command must not freeze the UI: run it off the loop.
                Some((cmd, args)) => {
                    tokio::task::spawn_blocking(move || {
                        let done = clipboard::run_with_timeout(cmd, args, &text, Duration::from_secs(2));
                        let _ = tx.send(match done {
                            Ok(()) => AppEvent::Done(Ok(format!("copied {text}"))),
                            Err(_) => AppEvent::CopyFallback(text),
                        });
                    });
                }
                None => {
                    let _ = tx.send(AppEvent::CopyFallback(text));
                }
            },
            Effect::Edit(_) | Effect::Shell(_) => unreachable!("run by the event loop"),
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

    /// Runs a change to the cluster and reports how it went.
    fn change<F>(&self, done: String, fut: F)
    where
        F: std::future::Future<Output = Result<(), crate::cluster::ClusterError>> + Send + 'static,
    {
        let tx = self.tx.clone();
        tokio::spawn(async move {
            let res = match tokio::time::timeout(REQUEST_TIMEOUT, fut).await {
                Ok(Ok(())) => Ok(done),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err("timed out".into()),
            };
            if let Err(e) = &res {
                tracing::warn!("{e}");
            } else {
                tracing::info!("{}", res.as_ref().unwrap());
            }
            let _ = tx.send(AppEvent::Done(res));
        });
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
        if let Some(h) = self.version.take() {
            h.abort();
        }
    }
}

/// Deletes (or kills) every target, up to 8 at a time, and summarizes:
/// "deleted 3 pods", or "deleted 4 of 5 pods: <first error>" when some failed
/// (an error, so it is flashed red).
async fn delete_many(cluster: Arc<dyn Cluster>, targets: Vec<ObjectRef>, force: bool) -> Result<String, String> {
    let total = targets.len();
    let what = targets.first().map_or("objects", |t| t.kind.plural.as_str()).to_owned();
    let single = (total == 1).then(|| targets[0].label());
    let calls: Vec<BoxFuture<'static, Result<(), String>>> = targets
        .into_iter()
        .map(|t| {
            let cluster = cluster.clone();
            let call = async move {
                cluster
                    .delete(&t.kind, t.namespace.as_deref(), &t.name, force)
                    .await
                    .map_err(|e| format!("{}: {e}", t.name))
            };
            FutureExt::boxed(call)
        })
        .collect();
    let results: Vec<Result<(), String>> = futures::stream::iter(calls).buffered(8).collect().await;
    let ok = results.iter().filter(|r| r.is_ok()).count();
    let first_error = results.into_iter().find_map(Result::err);
    let verb = if force { "killed" } else { "deleted" };
    match (first_error, single) {
        (None, Some(one)) => Ok(format!("{verb} {one}")),
        (None, None) => Ok(format!("{verb} {ok} {what}")),
        (Some(e), Some(_)) => Err(e),
        (Some(e), None) => Err(format!("{verb} {ok} of {total} {what}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::fake::FakeCluster;

    fn target(name: &str) -> ObjectRef {
        let kind = crate::model::registry::Registry::builtin().lookup("po").unwrap().clone();
        ObjectRef { kind, namespace: Some("shop".into()), name: name.into() }
    }

    #[tokio::test]
    async fn bulk_delete_summarizes() {
        let cluster = Arc::new(FakeCluster::new());
        let targets: Vec<_> = ["a", "b", "c"].map(target).into();
        assert_eq!(delete_many(cluster.clone(), targets.clone(), false).await, Ok("deleted 3 pods".into()));
        assert_eq!(delete_many(cluster.clone(), targets.clone(), true).await, Ok("killed 3 pods".into()));
        assert_eq!(delete_many(cluster.clone(), targets[..1].to_vec(), true).await, Ok("killed pod shop/a".into()));
        let changes = cluster.changes.lock().unwrap().clone();
        assert_eq!(changes.len(), 7);
        assert_eq!(changes[0], "delete pods shop/a");
        assert_eq!(changes[3], "kill pods shop/a");
    }

    #[tokio::test]
    async fn bulk_delete_reports_the_first_error_and_counts_the_rest() {
        let mut cluster = FakeCluster::new();
        cluster.failing_deletes = vec!["p3".into()];
        let cluster = Arc::new(cluster);
        let targets: Vec<_> = ["p1", "p2", "p3", "p4", "p5"].map(target).into();
        assert_eq!(
            delete_many(cluster.clone(), targets.clone(), false).await,
            Err("deleted 4 of 5 pods: p3: p3 is protected".into())
        );
        assert_eq!(cluster.changes.lock().unwrap().len(), 4);
        assert_eq!(
            delete_many(cluster.clone(), targets[2..3].to_vec(), false).await,
            Err("p3: p3 is protected".into())
        );
    }

    #[tokio::test(start_paused = true)]
    async fn fetch_version_retries_until_the_server_answers() {
        let cluster = FakeCluster::new();
        cluster.version_script.lock().unwrap().extend([Err("refused".to_owned()), Ok("v1.36.0".to_owned())]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let start = tokio::time::Instant::now();
        let handle = tokio::spawn(fetch_version(Arc::new(cluster), tx, VERSION_RETRY));
        assert!(matches!(rx.recv().await, Some(AppEvent::ServerVersion(Err(e))) if e.contains("refused")));
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert!(matches!(rx.recv().await, Some(AppEvent::ServerVersion(Ok(v))) if v == "v1.36.0"));
        assert_eq!(start.elapsed(), Duration::from_secs(5));
        handle.await.unwrap();
        assert!(rx.recv().await.is_none(), "stops after Ok");
    }
}
