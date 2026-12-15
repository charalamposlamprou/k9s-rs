//! Terminal lifecycle and the event loop.
//!
//! The loop owns the terminal and the [`App`], and never awaits the network:
//! input, ticks and effect results all arrive on one channel. Each turn it
//! drains whatever is queued, so a burst of events costs one redraw.
//!
//! Editing and shells take the terminal over: the loop stops reading input,
//! leaves the TUI, runs them, and comes back with a full redraw.

pub mod background;
mod browse;
mod clipboard;
mod forward;
mod logstream;
mod suspend;

use std::collections::{BTreeMap, HashMap};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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

use crate::app::overlay::ForwardChoice;
use crate::app::views::ObjectRef;
use crate::app::{App, AppEvent, Effect, FlashLevel, TextKind, ViewId};
use crate::cluster::exec::ExecFailure;
use crate::cluster::kube::{KubeCluster, connect_opts};
use crate::cluster::kubeconfig_edit::{self, Source as KubeconfigSource};
use crate::cluster::{Cluster, ClusterError, KubeconfigNow, WatchParams, cache};
use crate::config::{Settings, SharedConfig};
use crate::explain_gather::{drift_view, gather, lookup_managed};
use crate::model::access::{self, Checked};
use crate::model::age;
use crate::model::argo::{self, AppAction, RolloutAction, RolloutPatch};
use crate::model::columns::ColumnSet;
use crate::model::drain::{DrainPlan, count, drain_plan};
use crate::model::explain::{explain, headline};
use crate::model::helm::{self, ReleaseDetail};
use crate::model::ports::{ForwardInfo, ForwardState, pod_ports, resolve_service, service_ports};
use crate::model::registry::ResourceKind;
use crate::model::rollout::{RollbackTarget, job_from_cronjob, rollback_target};
use crate::render;
use crate::state::{LockTimes, Remembered, State, save_state_with, save_version_with};
use crate::{feed, ui};
use k8s_openapi::api::core::v1::{Pod, Service};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;

const TICK: Duration = Duration::from_secs(1);
/// How often an unreachable server is asked for its version again.
const VERSION_RETRY: Duration = Duration::from_secs(5);
/// Bound one-shot requests, so a hung API server can't leave a view loading.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);
/// What `:can-i` waits for one access review.
const CAN_I_TIMEOUT: Duration = Duration::from_secs(2);
/// Access reviews of one `:can-i` table in flight at once.
const CAN_I_PARALLEL: usize = 14;
/// What reading one Helm record may take.
const RELEASE_TIMEOUT: Duration = Duration::from_secs(5);
/// Listing the namespaces for `:` completion gives up sooner.
const NAMESPACES_TIMEOUT: Duration = Duration::from_secs(5);

/// Connects to a kubeconfig context, for `:ctx`, and says what the config
/// sets for it (the cluster already enforces its read-only mode).
pub type Connector =
    Arc<dyn Fn(String) -> BoxFuture<'static, anyhow::Result<(Arc<dyn Cluster>, Settings)>> + Send + Sync>;

/// The `:ctx` connector for real clusters. It reads the config at each
/// switch, so one after a reload from `:config` uses the new file; the
/// cluster refuses changes exactly when the settings say read-only. A
/// failing credential plugin doesn't fail it: the cluster says so
/// ([`Cluster::exec_failure`]), and the TUI opens or stays on the context.
pub fn kube_connector(config: SharedConfig, kubeconfig: Option<PathBuf>, cli_readonly: bool) -> Connector {
    Arc::new(move |context| {
        let (opts, settings) = {
            let config = config.read().unwrap_or_else(|e| e.into_inner());
            connect_opts(&config, kubeconfig.clone(), &context, cli_readonly)
        };
        Box::pin(async move {
            let prepared = KubeCluster::prepare(opts).await?;
            // The plugin runs (up to a minute) off the runtime's threads.
            let cluster = tokio::task::spawn_blocking(move || prepared.connect_lenient()).await??;
            Ok((Arc::new(cluster) as Arc<dyn Cluster>, settings))
        })
    })
}

/// At startup, before the first frame: a credential plugin that failed on
/// connect ([`KubeCluster::connect_lenient`]) shows its line at once.
pub fn startup_credentials(app: &mut App, cluster: &dyn Cluster) {
    if let Some(failed) = cluster.exec_failure() {
        app.update(credentials_failed(failed));
    }
}

/// The remembered namespaces, and the file they're saved to.
pub struct Memory {
    /// `None`: remembered for this run only.
    pub path: Option<PathBuf>,
    pub state: State,
    /// The release check to make in the background, if one is due.
    pub update: Option<crate::update::Due>,
    /// The version to record as the one seen, in the background once the
    /// first requests are out: startup doesn't wait for the write.
    pub record_version: Option<String>,
}
/// Don't hold a CRD's table back for long waiting on its columns.
const CRD_TIMEOUT: Duration = Duration::from_secs(3);
/// A usage poll that takes longer than this counts as failed: the columns
/// hide until a poll answers.
const USAGE_TIMEOUT: Duration = Duration::from_secs(5);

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

/// Whether the terminal's title was saved at start, to restore on exit.
static TITLE_SAVED: AtomicBool = AtomicBool::new(false);
/// xterm's window-ops: push the title on the terminal's stack, pop it back.
const PUSH_TITLE: &str = "\x1b[22;0t";
const POP_TITLE: &str = "\x1b[23;0t";

/// Writes `seq` (a title push or pop) unless the output isn't a terminal.
fn write_title_op(out: &mut impl Write, tty: bool, seq: &str) -> io::Result<()> {
    if !tty {
        return Ok(());
    }
    out.write_all(seq.as_bytes())?;
    out.flush()
}

/// Sets the title, unless the output isn't a terminal. Control characters
/// are dropped: a context named with a BEL or an escape in it would end
/// the sequence early, or start another.
fn write_title(out: &mut impl Write, tty: bool, title: &str) -> io::Result<()> {
    if !tty {
        return Ok(());
    }
    let title: String = title.chars().filter(|c| !c.is_control()).collect();
    execute!(out, terminal::SetTitle(title))
}

/// A shell or editor is about to take the terminal: it gets the title the
/// terminal had before k9s-rs (`saved`: that one was saved). Pushed again
/// at once, so a copy stays saved: whatever title the shell sets is not
/// what quitting restores.
fn title_to_takeover(out: &mut impl Write, saved: bool) -> io::Result<()> {
    write_title_op(out, saved, POP_TITLE)?;
    write_title_op(out, saved, PUSH_TITLE)
}

/// Back from a shell or editor: ours (the last one set) again.
fn title_from_takeover(out: &mut impl Write, saved: bool, title: Option<&str>) -> io::Result<()> {
    match title {
        Some(t) => write_title(out, saved, t),
        None => Ok(()),
    }
}

/// Saves the terminal's title, once, if stdout is a terminal.
fn save_title() {
    let tty = io::stdout().is_terminal();
    if write_title_op(&mut io::stdout(), tty, PUSH_TITLE).is_ok() && tty {
        TITLE_SAVED.store(true, Ordering::SeqCst);
    }
}

/// Puts back the title [`save_title`] saved; a second call does nothing.
fn restore_title() {
    if TITLE_SAVED.swap(false, Ordering::SeqCst) {
        let _ = write_title_op(&mut io::stdout(), true, POP_TITLE);
    }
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
        restore_title();
    }
}

/// Runs `prepare` on the runtime while `detect` asks the terminal here, and
/// returns both once both are done: startup waits for the slower of the two,
/// not for one after the other. `prepare` must leave the terminal alone (no
/// credential plugin: see [`KubeCluster::prepare`]), and its outcome, an
/// error too, is only acted on once `detect` is done.
pub fn prepare_while_detecting<T: Send + 'static>(
    rt: &Runtime,
    prepare: impl Future<Output = Result<T>> + Send + 'static,
    detect: impl FnOnce() -> Option<bool>,
) -> (Result<T>, Option<bool>) {
    let preparing = rt.spawn(prepare);
    let dark = detect();
    let prepared = match rt.block_on(preparing) {
        Ok(res) => res,
        // As if it had run here: a panic stays a panic.
        Err(e) if e.is_panic() => std::panic::resume_unwind(e.into_panic()),
        Err(e) => Err(e.into()),
    };
    (prepared, dark)
}

/// `dark_background` is what [`background::detect`] found (dark if it
/// found nothing), for the `auto` skin on every `:ctx`. `config` is the
/// connector's: a config saved from `:config` is put there.
///
/// Returns the exit status to end with, if not 0: 128 + the signal's
/// number after a SIGTERM or SIGHUP, [`TERMINAL_GONE`] when the terminal
/// went away. Either way the teardown ran first (helper pods deleted,
/// state saved).
#[allow(clippy::too_many_arguments)]
pub fn run(
    rt: &Runtime,
    cluster: Arc<dyn Cluster>,
    connector: Connector,
    kubeconfig: KubeconfigSource,
    app: App,
    memory: Memory,
    dark_background: bool,
    config: SharedConfig,
) -> Result<Option<i32>> {
    // Restore the terminal before the panic message prints, or it lands in
    // the alternate screen in raw mode and the shell is left unusable.
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = leave_tui();
        restore_title();
        tracing::error!("panic: {info}");
        prev(info);
    }));
    // From here on SIGINT (a `kill -INT`, or ctrl-c during a takeover, as
    // the TUI's raw mode sends none) is k9s-rs's to handle: it quits with
    // the terminal restored, but not while an editor or a shell has the
    // terminal.
    let sigint = {
        let _runtime = rt.enter();
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?
    };
    enter_tui()?;
    save_title();
    let _guard = TuiGuard;
    let mut term = Terminal::new(CrosstermBackend::new(io::stdout()))?;
    let kubeconfig = Arc::new(kubeconfig);
    let ending = Arc::new(AtomicI32::new(0));
    let res = rt.block_on(event_loop(
        &mut term,
        cluster,
        connector,
        kubeconfig,
        sigint,
        app,
        memory,
        dark_background,
        config,
        ending.clone(),
    ));
    // ratatui's drop shows the cursor, and on failing `eprintln!`s, which
    // panics when stderr is a terminal that is gone. `leave_tui` showed
    // it already, if it could.
    if terminal_gone() {
        std::mem::forget(term);
    }
    res.map(|()| Some(ending.load(Ordering::SeqCst)).filter(|&c| c != 0))
}

#[allow(clippy::too_many_arguments)]
async fn event_loop(
    term: &mut Term,
    cluster: Arc<dyn Cluster>,
    connector: Connector,
    kubeconfig: Arc<KubeconfigSource>,
    sigint: tokio::signal::unix::Signal,
    mut app: App,
    mut memory: Memory,
    dark_background: bool,
    config: SharedConfig,
    ending: Arc<AtomicI32>,
) -> Result<()> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    // Never waited on: it ends by itself within seconds, and says nothing
    // if it fails.
    if let Some(due) = memory.update.take() {
        tokio::spawn(crate::update::check(due, env!("CARGO_PKG_VERSION"), tx.clone()));
    }
    let mut input = Some(InputThread::start(tx.clone(), ending.clone()));
    let ticker = spawn_ticker(tx.clone());
    let taken_over = Arc::new(AtomicBool::new(false));
    let interrupts = tokio::spawn(forward_interrupts(sigint, tx.clone(), taken_over.clone()));
    let helpers = browse::Helpers::default();
    let terminations = {
        use tokio::signal::unix::{SignalKind, signal};
        match (signal(SignalKind::terminate()), signal(SignalKind::hangup())) {
            (Ok(term), Ok(hup)) => Some(tokio::spawn(forward_terminations(
                term,
                hup,
                tx.clone(),
                taken_over.clone(),
                helpers.clone(),
                ending.clone(),
            ))),
            (Err(e), _) | (_, Err(e)) => {
                tracing::warn!("SIGTERM/SIGHUP not handled: {e}");
                None
            }
        }
    };
    let mut exec = Executor {
        cluster,
        connector,
        kubeconfig,
        exec_reported: false,
        switch_gen: 0,
        takeovers: Vec::new(),
        tx: tx.clone(),
        tasks: HashMap::new(),
        rollouts: HashMap::new(),
        polls: HashMap::new(),
        usage_logged: Arc::default(),
        version: None,
        feeds: HashMap::new(),
        rollout_feeds: HashMap::new(),
        follow: None,
        connecting: Arc::default(),
        follow_refused: None,
        forwards: Forwards::default(),
        helpers,
        saver: Saver::new(memory),
        dark_background,
        titles: TITLE_SAVED.load(Ordering::SeqCst),
        title: None,
        last_action: 0,
        first_live_action: 1,
    };
    // Test hook for the terminal-restore check in scripts/: panic once the
    // first frame is on screen.
    let panic_after_draw = std::env::var_os("K9SRS_TEST_PANIC").is_some();

    begin(&mut exec, app.start());
    let mut res = Ok(());
    'events: loop {
        if app.take_dirty() {
            if let Err(e) = term.draw(|f| ui::draw(f, &mut app)) {
                res = gone_or(e, &ending);
                break;
            }
            if panic_after_draw {
                panic!("K9SRS_TEST_PANIC is set");
            }
        }
        let Some(event) = rx.recv().await else { break };
        let mut ticked = matches!(event, AppEvent::Tick(_));
        exec.handle(&mut app, event);
        while let Ok(event) = rx.try_recv() {
            ticked |= matches!(event, AppEvent::Tick(_));
            exec.handle(&mut app, event);
        }
        // The input thread can miss the terminal going away: if it goes
        // between its own wait and crossterm's, crossterm spins and never
        // returns. Each tick checks too (one poll, no wait).
        if ticked && quit_if_gone(terminal_gone(), &ending) {
            tracing::warn!("the terminal is gone: quitting");
            exec.handle(&mut app, AppEvent::Interrupt);
        }
        for effect in std::mem::take(&mut exec.takeovers) {
            // Stop reading keys first, so none meant for the editor or the
            // shell is taken by the TUI.
            if let Some(i) = input.take() {
                i.stop();
            }
            taken_over.store(true, Ordering::SeqCst);
            let _ = leave_tui();
            // The saved copy stays on the stack, so a panic meanwhile, or
            // quitting later, still restores the user's own title.
            let saved = TITLE_SAVED.load(Ordering::SeqCst);
            let _ = title_to_takeover(&mut io::stdout(), saved);
            let cluster = exec.cluster.clone();
            let edited_config = match &effect {
                Effect::EditConfig { path } => Some(path.clone()),
                _ => None,
            };
            let event = match effect {
                Effect::Edit(target, apps_kind) => {
                    AppEvent::Resumed(suspend::edit(&*cluster, &target, apps_kind.as_deref()).await)
                }
                Effect::Shell(target) => {
                    AppEvent::Resumed(suspend::shell(&*cluster, &target, crate::cluster::SHELL).await)
                }
                Effect::EditConfig { path } => config_edited(&config, &path, suspend::edit_config(&path).await),
                Effect::PvcShell { namespace, pvc, name } => {
                    let shell = match exec.helpers.cluster_of(&name) {
                        Some((cluster, _)) => {
                            tracing::info!(%namespace, %pvc, pod = %name, "browse: shell");
                            let target = crate::cluster::LogTarget {
                                namespace,
                                pod: name.clone(),
                                container: Some("browse".into()),
                            };
                            suspend::shell(&*cluster, &target, crate::model::pvc_browse::SHELL).await
                        }
                        None => Err("the helper pod is gone".into()),
                    };
                    // Deleted off the loop: the screen comes back at once.
                    let ended = match shell {
                        Ok(_) => browse::Ended::Left,
                        Err(e) => browse::Ended::Failed(e),
                    };
                    exec.end_browse(name, ended);
                    AppEvent::Resumed(Ok(String::new()))
                }
                _ => unreachable!("only takeovers"),
            };
            if let AppEvent::Resumed(Err(e)) = &event {
                tracing::warn!("{e}");
            }
            if let Err(e) = resume(term) {
                // Out through the cleanup below: helper pods are deleted.
                res = gone_or(e, &ending);
                if let Err(e) = &res {
                    tracing::error!("restoring the TUI: {e}");
                }
                break 'events;
            }
            if let Err(e) = title_from_takeover(&mut io::stdout(), saved, exec.title.as_deref()) {
                tracing::warn!("setting the terminal title: {e}");
            }
            input = Some(InputThread::start(tx.clone(), ending.clone()));
            taken_over.store(false, Ordering::SeqCst);
            exec.handle(&mut app, event);
            if let Some(path) = edited_config {
                let kept = crate::config::failed_edit_path(&path);
                exec.handle(&mut app, AppEvent::KeptEdit(kept.exists().then_some(kept)));
            }
            for effect in std::mem::take(&mut exec.takeovers) {
                tracing::warn!("ignoring {effect:?} on resume");
                exec.drop_takeover(effect, "another takeover was running");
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
    interrupts.abort();
    if let Some(t) = terminations {
        t.abort();
    }
    exec.stop_all();
    // Give the terminal back first: the flush can wait on another copy's
    // lock, and the screen shouldn't look frozen meanwhile.
    let _ = leave_tui();
    restore_title();
    // No helper pod is left behind (best effort, as at most this long).
    exec.helpers.delete_all(browse::QUIT_BOUND).await;
    // The last namespace change should make it to disk.
    exec.saver.flush().await;
    res
}

/// A failed write to the terminal: an error, unless the terminal is gone,
/// which quits as [`TERMINAL_GONE`].
fn gone_or(e: io::Error, ending: &AtomicI32) -> Result<()> {
    if !terminal_gone() {
        return Err(e.into());
    }
    tracing::warn!("the terminal is gone ({e}): quitting");
    quit_if_gone(true, ending);
    Ok(())
}

/// Whether to quit, the terminal being `gone`: if so, with
/// [`TERMINAL_GONE`] unless something else already set why.
fn quit_if_gone(gone: bool, ending: &AtomicI32) -> bool {
    if gone {
        let _ = ending.compare_exchange(0, TERMINAL_GONE, Ordering::SeqCst, Ordering::SeqCst);
    }
    gone
}

/// Issues the startup effects (the first requests), and only then queues
/// the version write: on macOS its fsync takes milliseconds, and nothing
/// on screen needs it.
fn begin(exec: &mut Executor, effects: Vec<Effect>) {
    for effect in effects {
        exec.run(effect);
    }
    exec.saver.record_version();
}

/// A credential plugin failed: the app shows its line, and tries again.
fn credentials_failed(failed: ExecFailure) -> AppEvent {
    AppEvent::CredentialsFailed { context: failed.context, line: failed.line, timed_out: failed.timed_out }
}

/// The plugin's failure a connect came back with: its own error, or the
/// one a lenient cluster's requests fail with.
fn exec_failure_of(result: &anyhow::Result<(Arc<dyn Cluster>, Settings)>) -> Option<ExecFailure> {
    match result {
        Ok((cluster, _)) => cluster.exec_failure(),
        Err(e) => e.downcast_ref::<ExecFailure>().cloned(),
    }
}

/// What a config edit tells the app. A saved config goes to the connector
/// first, so a switch the app asks for on hearing of it already uses it.
fn config_edited(shared: &SharedConfig, path: &std::path::Path, res: Result<suspend::ConfigEdit, String>) -> AppEvent {
    match res {
        Ok(suspend::ConfigEdit::Saved(config, warnings, help_updated)) => {
            for w in &warnings {
                tracing::warn!(path = %path.display(), "{w}");
            }
            tracing::info!(path = %path.display(), help_updated, "config saved");
            *shared.write().unwrap_or_else(|e| e.into_inner()) = config.clone();
            AppEvent::ConfigReloaded { config, warnings, help_updated }
        }
        Ok(suspend::ConfigEdit::Unchanged) => AppEvent::Resumed(Ok("config unchanged".into())),
        Ok(suspend::ConfigEdit::Discarded(e)) => {
            tracing::warn!(path = %path.display(), "config edit discarded: {e}");
            AppEvent::ConfigDiscarded(e)
        }
        Err(e) => AppEvent::Resumed(Err(e)),
    }
}

/// The exit status when the terminal goes away (its window or tab closed):
/// a hangup's, as the SIGHUP that usually comes with it would give. The
/// same whichever of the two k9s-rs notices first.
pub const TERMINAL_GONE: i32 = 128 + libc::SIGHUP;

/// What the terminal on an fd has, as `poll` tells it.
#[derive(Debug, PartialEq, Eq)]
enum Tty {
    /// Nothing within the wait (or a signal ended it early).
    Idle,
    Input,
    /// Hung up (the other side of the pty closed: POLLHUP) or revoked
    /// (macOS, when a tab closes: POLLNVAL). Reads give 0 bytes from now on.
    Gone,
}

/// Waits up to `ms` for input on `fd`; never reads.
fn wait_tty(fd: libc::c_int, ms: i32) -> Tty {
    let mut fds = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid pollfd, for the length given.
    let ready = unsafe { libc::poll(&mut fds, 1, ms) };
    if ready <= 0 {
        return Tty::Idle;
    }
    if fds.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
        Tty::Gone
    } else if fds.revents & libc::POLLIN != 0 {
        Tty::Input
    } else {
        Tty::Idle
    }
}

/// Whether the terminal on stdin (the one crossterm reads keys from) is gone.
fn terminal_gone() -> bool {
    wait_tty(libc::STDIN_FILENO, 0) == Tty::Gone
}

/// How long [`InputThread::stop`] waits for the thread to end.
const INPUT_STOP_BOUND: Duration = Duration::from_millis(500);

/// Reads terminal input on a thread, polling so it can be stopped between
/// keys. (crossterm's async EventStream can't be: its reader keeps waiting
/// for one more key after it's dropped.)
///
/// It waits on stdin itself and only asks crossterm for what is already
/// there: crossterm, once its poll says the terminal is readable, reads
/// until a read would block, and a closed terminal's reads give 0 bytes
/// forever, so it would spin there at full CPU and never return. Here a
/// terminal that is gone is noticed within a wait, and quits as SIGHUP
/// does, with [`TERMINAL_GONE`] in `ending`.
struct InputThread {
    stop: Arc<AtomicBool>,
    handle: std::thread::JoinHandle<()>,
}

impl InputThread {
    fn start(tx: UnboundedSender<AppEvent>, ending: Arc<AtomicI32>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            let gone = || {
                tracing::warn!("the terminal is gone: quitting");
                let _ = ending.compare_exchange(0, TERMINAL_GONE, Ordering::SeqCst, Ordering::SeqCst);
                let _ = tx.send(AppEvent::Interrupt);
            };
            while !flag.load(Ordering::SeqCst) {
                if wait_tty(libc::STDIN_FILENO, 50) == Tty::Gone {
                    return gone();
                }
                // What crossterm has now: keys, or a resize (its signal),
                // which can come without input.
                loop {
                    match event::poll(Duration::ZERO) {
                        Ok(false) => break,
                        Ok(true) => match event::read() {
                            Ok(ev) => {
                                if tx.send(AppEvent::Input(ev)).is_err() {
                                    return;
                                }
                            }
                            Err(_) if terminal_gone() => return gone(),
                            Err(e) => {
                                tracing::error!("reading terminal input: {e}");
                                return;
                            }
                        },
                        Err(_) if terminal_gone() => return gone(),
                        Err(e) => {
                            tracing::error!("polling terminal input: {e}");
                            return;
                        }
                    }
                }
            }
        });
        Self { stop, handle }
    }

    /// Stops the thread, waiting for it at most [`INPUT_STOP_BOUND`]: one
    /// stuck in crossterm (the terminal went away just as it read) is left
    /// behind, and goes with the process.
    fn stop(self) {
        self.stop.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + INPUT_STOP_BOUND;
        while !self.handle.is_finished() {
            if Instant::now() >= deadline {
                tracing::warn!("the terminal input thread didn't stop: left behind");
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let _ = self.handle.join();
    }
}

/// SIGINT, as [`AppEvent::Interrupt`]: but not while something else has
/// the terminal (`taken_over`), where ctrl-c is the plugin's or editor's.
async fn forward_interrupts(
    mut sigint: tokio::signal::unix::Signal,
    tx: UnboundedSender<AppEvent>,
    taken_over: Arc<AtomicBool>,
) {
    while sigint.recv().await.is_some() {
        if taken_over.load(Ordering::SeqCst) {
            tracing::info!("ctrl-c went to the program that has the terminal");
            continue;
        }
        if tx.send(AppEvent::Interrupt).is_err() {
            return;
        }
    }
}

/// SIGTERM and SIGHUP (a `kill`, a closed terminal) quit as SIGINT does,
/// through the teardown that deletes helper pods, and k9s-rs then exits as
/// the signal would have made it (128 + its number, put in `ending`; the
/// first reason to quit is kept). While a shell or an editor has the
/// terminal the loop isn't reading events, so the helper pods are deleted
/// here (2 s at most), the terminal is given back, and k9s-rs exits.
async fn forward_terminations(
    mut term: tokio::signal::unix::Signal,
    mut hup: tokio::signal::unix::Signal,
    tx: UnboundedSender<AppEvent>,
    taken_over: Arc<AtomicBool>,
    helpers: browse::Helpers,
    ending: Arc<AtomicI32>,
) {
    loop {
        let code = tokio::select! {
            Some(()) = term.recv() => 128 + libc::SIGTERM,
            Some(()) = hup.recv() => 128 + libc::SIGHUP,
            else => return,
        };
        if !taken_over.load(Ordering::SeqCst) {
            let _ = ending.compare_exchange(0, code, Ordering::SeqCst, Ordering::SeqCst);
            if tx.send(AppEvent::Interrupt).is_err() {
                return;
            }
            continue;
        }
        tracing::warn!(code, "terminated during a takeover");
        helpers.delete_all(browse::QUIT_BOUND).await;
        // Leaves the alternate screen too if the signal came just as the
        // takeover began or ended, and shows a cursor a shell hid.
        let _ = leave_tui();
        let _ = execute!(io::stdout(), cursor::Show);
        let _ = terminal::disable_raw_mode();
        restore_title();
        std::process::exit(code);
    }
}

fn spawn_ticker(tx: UnboundedSender<AppEvent>) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(TICK);
        interval.tick().await;
        loop {
            interval.tick().await;
            if tx.send(AppEvent::Tick(std::time::Instant::now())).is_err() {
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
            crate::app::VersionError { message: e.to_string(), unreachable: e.is_unreachable() }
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
    /// The kubeconfig files `ctrl-d` in `:ctx` backs up and edits.
    kubeconfig: Arc<KubeconfigSource>,
    /// The current cluster's plugin failure was told to the app: once per
    /// cluster, however often the plugin fails again.
    exec_reported: bool,
    /// The number of the newest `:ctx`: only its answer is adopted.
    switch_gen: u64,
    /// The edits and shells asked for in this batch of events, for the
    /// loop to run once the batch is in. A new cluster drops them: they
    /// were asked for (and guarded) on the old one.
    takeovers: Vec<Effect>,
    tx: UnboundedSender<AppEvent>,
    /// What runs for each view: a watch or a log stream.
    tasks: HashMap<ViewId, JoinHandle<()>>,
    /// The Rollouts watches of each app's resources view that has them,
    /// by namespace.
    rollouts: HashMap<ViewId, HashMap<String, JoinHandle<()>>>,
    /// The usage poll in flight for each view.
    polls: HashMap<ViewId, JoinHandle<()>>,
    /// Whether this cluster's failed usage poll was logged: once per context.
    usage_logged: Arc<AtomicBool>,
    /// The server version fetch of the current cluster.
    version: Option<JoinHandle<()>>,
    /// What started each view's feed (a watch, a history, a log stream),
    /// and its Rollouts watch: run again on a cluster the kubeconfig moved,
    /// so the views carry on there.
    feeds: HashMap<ViewId, Effect>,
    rollout_feeds: HashMap<ViewId, Effect>,
    /// The kubeconfig check in flight, if any: one at a time.
    follow: Option<JoinHandle<()>>,
    /// Held while the context in use is connected anew (a retry, a follow,
    /// a `:ctx` to it): one run of its plugin at a time.
    connecting: Arc<tokio::sync::Mutex<()>>,
    /// The details a reconnect failed with: not tried again (nor the
    /// plugin run again) until the kubeconfig changes once more.
    follow_refused: Option<u64>,
    forwards: Forwards,
    /// The PVC browser's helper pods alive.
    helpers: browse::Helpers,
    saver: Saver,
    /// What the terminal said its background is, for the `auto` skin.
    dark_background: bool,
    /// Whether to set the terminal's title: only on a terminal, whose
    /// title was saved at start.
    titles: bool,
    /// The last title set, to put back after a shell or editor.
    title: Option<String>,
    /// The id of the newest long action; they count up from 1.
    last_action: u64,
    /// The first action of the current cluster: progress from older ones
    /// (still running on the cluster left behind) is dropped.
    first_live_action: u64,
}

/// The most quitting waits for the last saves in all.
const FLUSH_BOUND: Duration = Duration::from_secs(2);

/// Saves the remembered namespaces off the loop, newest last.
struct Saver {
    memory: Memory,
    /// Bumped per save; the number of each context's newest entry on disk
    /// is shared with the writers, so a slow older write can't land over it.
    seq: u64,
    written: Arc<Mutex<HashMap<String, u64>>>,
    /// The writes not yet awaited: each holds only its own context, so a
    /// flush waits for all of them, not just the newest.
    pending: Vec<(String, JoinHandle<()>)>,
    /// How long a write waits on another copy's lock file, counted from
    /// when it was queued (so queued writes share the wait, not stack it).
    lock: LockTimes,
    /// The most a flush waits in all.
    flush_bound: Duration,
}

impl Saver {
    fn new(memory: Memory) -> Self {
        Self {
            memory,
            seq: 0,
            written: Arc::default(),
            pending: Vec::new(),
            lock: LockTimes::default(),
            flush_bound: FLUSH_BOUND,
        }
    }

    fn remembered(&self, context: &str) -> Remembered {
        self.memory.state.contexts.get(context).cloned().unwrap_or_default()
    }

    /// Records the context's namespaces and writes its entry into the state
    /// file, keeping other contexts' (another k9s-rs may share the file).
    /// A failure is only logged: the app works without it.
    fn save(&mut self, context: String, remembered: Remembered) {
        self.memory.state.contexts.insert(context.clone(), remembered.clone());
        self.seq += 1;
        let (seq, written) = (self.seq, self.written.clone());
        let Some(path) = self.memory.path.clone() else { return };
        let lock = self.lock;
        let give_up = std::time::Instant::now() + lock.wait;
        self.pending.retain(|(_, h)| !h.is_finished());
        let name = context.clone();
        self.pending.push((
            name,
            tokio::task::spawn_blocking(move || {
                let mut newest = written.lock().expect("not poisoned");
                // What is left of the wait, after any queueing on the mutex.
                let lock = LockTimes { wait: give_up.saturating_duration_since(std::time::Instant::now()), ..lock };
                if newest.get(&context).is_some_and(|&n| n > seq) {
                    return;
                }
                if let Err(e) = save_state_with(&path, &context, &remembered, lock) {
                    tracing::warn!("saving namespaces: {e}");
                }
                newest.insert(context, seq);
            }),
        ));
    }

    /// Writes the version to record, if any, into the state file in the
    /// background, keeping the rest (under the same lock and merge as the
    /// namespaces). A failure is only logged.
    fn record_version(&mut self) {
        let Some(version) = self.memory.record_version.take() else { return };
        self.memory.state.last_version = Some(version.clone());
        let Some(path) = self.memory.path.clone() else { return };
        let (lock, written) = (self.lock, self.written.clone());
        let give_up = std::time::Instant::now() + lock.wait;
        self.pending.retain(|(_, h)| !h.is_finished());
        self.pending.push((
            "the version".to_owned(),
            tokio::task::spawn_blocking(move || {
                // One write at a time in this copy, as the namespaces'.
                let _turn = written.lock().expect("not poisoned");
                let lock = LockTimes { wait: give_up.saturating_duration_since(std::time::Instant::now()), ..lock };
                if let Err(e) = save_version_with(&path, &version, lock) {
                    tracing::warn!("remembering the version: {e}");
                }
            }),
        ));
    }

    /// Waits for every write, for at most the bound in all; the contexts
    /// still unsaved then are logged.
    async fn flush(&mut self) {
        let mut pending = std::mem::take(&mut self.pending);
        let all = async {
            for (_, h) in pending.iter_mut() {
                let _ = h.await;
            }
        };
        if tokio::time::timeout(self.flush_bound, all).await.is_err() {
            let mut unsaved: Vec<&str> =
                pending.iter().filter(|(_, h)| !h.is_finished()).map(|(c, _)| c.as_str()).collect();
            unsaved.sort_unstable();
            unsaved.dedup();
            tracing::warn!("quitting before saving: {}", unsaved.join(", "));
        }
    }
}

/// Asks every check (at most [`CAN_I_PARALLEL`] at once, [`CAN_I_TIMEOUT`] each), in order;
/// one that fails or is not answered in time is `unknown` with why.
async fn can_i_table(cluster: &dyn Cluster, checks: Vec<access::Check>) -> String {
    let results: Vec<Checked> = futures::stream::iter(checks)
        .map(|check| async move {
            let answer = match tokio::time::timeout(CAN_I_TIMEOUT, cluster.can_i(&check)).await {
                Ok(r) => r.map_err(|e| e.to_string()),
                Err(_) => Err("timed out".to_owned()),
            };
            (check, answer)
        })
        .buffered(CAN_I_PARALLEL)
        .collect()
        .await;
    access::render(&results)
}

/// The port-forwards of the current cluster.
#[derive(Default)]
struct Forwards {
    next_id: u64,
    /// Their listeners; aborting one frees its port.
    tasks: HashMap<u64, JoinHandle<()>>,
    /// What each reports, shared with those tasks.
    infos: Arc<Mutex<BTreeMap<u64, ForwardInfo>>>,
    /// The cluster each runs on: the one in use when it started, kept
    /// across retries and kubeconfig follows.
    clusters: HashMap<u64, Arc<dyn Cluster>>,
}

impl Forwards {
    /// The credential plugin of `context` works again: every forward's
    /// cluster of it (each may be an older one, failing on its own) runs it
    /// again on its next request.
    fn reset_exec_failures(&self, context: &str) {
        for cluster in self.clusters.values().filter(|c| c.info().context == context) {
            cluster.reset_exec_failure();
        }
    }

    /// Tells the app the forwards, sorted by id.
    fn publish(infos: &Mutex<BTreeMap<u64, ForwardInfo>>, tx: &UnboundedSender<AppEvent>) {
        let list = infos.lock().expect("not poisoned").values().cloned().collect();
        let _ = tx.send(AppEvent::Forwards(list));
    }

    fn start(&mut self, cluster: Arc<dyn Cluster>, tx: UnboundedSender<AppEvent>, effect: Effect) {
        let Effect::StartForward { namespace, pod, remote, local, target_label, kind } = effect else { return };
        // Bound here, so a taken port is reported and nothing is added.
        let listener = match forward::bind_now(local) {
            Ok(l) => l,
            Err(e) => {
                let _ = tx.send(AppEvent::ForwardFailed(e));
                return;
            }
        };
        let local = listener.local_addr().map(|a| a.port()).unwrap_or(local);
        self.next_id += 1;
        let id = self.next_id;
        let info = ForwardInfo {
            id,
            target: target_label.clone(),
            kind: kind.clone(),
            local,
            remote,
            connections: 0,
            state: ForwardState::Listening,
        };
        self.infos.lock().expect("not poisoned").insert(id, info);
        let (infos, report_tx) = (self.infos.clone(), tx.clone());
        let report = move |info: ForwardInfo| {
            // A stopped forward's stragglers are ignored.
            let known = {
                let mut map = infos.lock().expect("not poisoned");
                map.get_mut(&id).map(|slot| *slot = info).is_some()
            };
            if known {
                Self::publish(&infos, &report_tx);
            }
        };
        let cluster_for_reset = cluster.clone();
        let handle =
            tokio::spawn(forward::serve(listener, cluster, namespace, pod, remote, id, (target_label, kind), report));
        self.tasks.insert(id, handle);
        self.clusters.insert(id, cluster_for_reset);
        Self::publish(&self.infos, &tx);
    }

    /// Stops one. The app is told once the listener is really dropped, so
    /// the port is free by then; an effect in the same batch that wants it
    /// (a restart) can still find it taken.
    fn stop(&mut self, id: u64, tx: &UnboundedSender<AppEvent>) {
        self.infos.lock().expect("not poisoned").remove(&id);
        let task = self.tasks.remove(&id);
        self.clusters.remove(&id);
        let (infos, tx) = (self.infos.clone(), tx.clone());
        tokio::spawn(async move {
            if let Some(h) = task {
                h.abort();
                let _ = h.await;
            }
            Self::publish(&infos, &tx);
        });
    }

    /// Stops them all (a context switch or exit), for good.
    fn stop_all(&mut self, tx: &UnboundedSender<AppEvent>) {
        self.infos.lock().expect("not poisoned").clear();
        self.clusters.clear();
        if self.tasks.is_empty() {
            return;
        }
        let tasks: Vec<_> = self.tasks.drain().map(|(_, h)| h).collect();
        let (infos, tx) = (self.infos.clone(), tx.clone());
        tokio::spawn(async move {
            for h in &tasks {
                h.abort();
            }
            for h in tasks {
                let _ = h.await;
            }
            Self::publish(&infos, &tx);
        });
    }
}

impl Executor {
    /// Updates the app and runs its effects, except the ones that take the
    /// terminal over, which are kept in `takeovers` for the loop to run.
    fn handle(&mut self, app: &mut App, event: AppEvent) {
        let event = match event {
            AppEvent::Connected(connected) => {
                if let Some(event) = self.adopt(*connected) {
                    self.deliver(app, event);
                }
                // A context opened on a failing plugin says so at once.
                self.watch_exec(app);
                return;
            }
            event => event,
        };
        if let AppEvent::Progress { id, .. } = &event
            && *id < self.first_live_action
        {
            return;
        }
        if matches!(event, AppEvent::Tick(_)) {
            self.watch_exec(app);
        }
        if let AppEvent::CopyFallback { text, note } = &event {
            // On the loop thread, between frames.
            let _ = self.tx.send(AppEvent::Done(match clipboard::write_osc52(text) {
                Ok(()) => Ok(format!("sent {} to the terminal clipboard{}", one_line(text), noted(note.as_deref()))),
                Err(e) => Err(format!("copy failed: {e}: {}", one_line(text))),
            }));
            return;
        }
        self.deliver(app, event);
    }

    /// Tells the app when the current cluster's credential plugin starts
    /// failing (once each time), and when it works again.
    fn watch_exec(&mut self, app: &mut App) {
        match self.cluster.exec_failure() {
            Some(failed) if !self.exec_reported => {
                self.exec_reported = true;
                self.deliver(app, credentials_failed(failed));
            }
            Some(_) => {}
            // Only a failure this cluster had: one a connect anew came back
            // with (its details, not these) stays until one works.
            None if std::mem::take(&mut self.exec_reported) => {
                let context = &self.cluster.info().context;
                if app.credentials.as_ref().is_some_and(|c| c.context == *context) {
                    self.deliver(app, AppEvent::CredentialsWork);
                }
            }
            None => {}
        }
    }

    /// Tells the app, and carries out what it asks for.
    fn deliver(&mut self, app: &mut App, event: AppEvent) {
        for effect in app.update(event) {
            if effect.takes_terminal() {
                self.takeovers.push(effect);
            } else {
                self.run(effect);
            }
        }
    }

    /// A `:ctx` answer. One superseded by a newer `:ctx` is dropped, cluster
    /// and all; the newest one's cluster is installed here, in the same step
    /// as the app hears of it, so the two can't disagree.
    fn adopt(&mut self, connected: crate::app::Connected) -> Option<AppEvent> {
        let crate::app::Connected { generation, result, remembered, exec_failure, follow, retry } = connected;
        if generation != self.switch_gen {
            tracing::info!(generation, newest = self.switch_gen, "dropping a superseded context switch");
            return None;
        }
        // The same context connected anew: adopted only if its plugin works.
        if follow.is_some() || retry {
            if let Some(failed) = exec_failure {
                if let Some(fingerprint) = follow {
                    self.follow_refused = Some(fingerprint);
                }
                tracing::info!(context = %failed.context, "credential plugin still failing: {}", failed.message);
                return Some(credentials_failed(failed));
            }
            return match result {
                Ok((cluster, _)) => {
                    self.follow_refused = None;
                    // The plugin works again: what stays on an old client
                    // (port-forwards, on whichever cluster they started)
                    // runs it again on its next request.
                    self.cluster.reset_exec_failure();
                    self.forwards.reset_exec_failures(&self.cluster.info().context);
                    self.refeed(cluster)
                }
                Err(error) => {
                    if let Some(fingerprint) = follow {
                        self.follow_refused = Some(fingerprint);
                    }
                    let context = self.cluster.info().context.clone();
                    tracing::warn!("reconnecting to {context}: {error}");
                    Some(AppEvent::FollowFailed { context, error })
                }
            };
        }
        Some(match result {
            Ok((cluster, settings)) => {
                self.stop_all();
                // The new context's first failed poll is logged again.
                self.usage_logged = Arc::default();
                // Actions on the old cluster run on, but out of sight; their
                // results still flash.
                self.first_live_action = self.last_action + 1;
                // A helper pod starting there is deleted; one whose shell
                // won't open now, too.
                self.helpers.cancel_all();
                if !self.takeovers.is_empty() {
                    let dropped = std::mem::take(&mut self.takeovers);
                    tracing::warn!(?dropped, "dropping an edit or shell asked for on the previous context");
                    for effect in dropped {
                        self.drop_takeover(effect, "the context changed");
                    }
                }
                let (info, contexts) = (cluster.info().clone(), cluster.contexts());
                self.cluster = cluster;
                self.exec_reported = false;
                AppEvent::ContextSwitched { info, contexts, settings: Box::new(settings), remembered }
            }
            Err(e) => AppEvent::ContextFailed(match exec_failure {
                Some(failed) => failed.line,
                None => e,
            }),
        })
    }

    /// The same context on `cluster`, which the kubeconfig moved it to:
    /// every view's feed starts again there, the views themselves stay.
    /// Port-forwards and actions already running stay on the old one.
    fn refeed(&mut self, cluster: Arc<dyn Cluster>) -> Option<AppEvent> {
        if cluster.info().context != self.cluster.info().context {
            return None;
        }
        let (info, contexts) = (cluster.info().clone(), cluster.contexts());
        tracing::info!(context = %info.context, server = %info.server, "connected anew: the views carry on there");
        // The feeds only: a one-off fetch (an Xray's) finishes where it began.
        let fed: Vec<JoinHandle<()>> = self.feeds.keys().filter_map(|v| self.tasks.remove(v)).collect();
        let rollouts = self.rollouts.drain().flat_map(|(_, by_ns)| by_ns.into_values());
        for h in fed.into_iter().chain(rollouts).chain(self.version.take()) {
            h.abort();
        }
        self.cluster = cluster;
        self.exec_reported = false;
        let feeds: Vec<Effect> = self.feeds.drain().chain(self.rollout_feeds.drain()).map(|(_, e)| e).collect();
        let server = info.server.trim_end_matches('/').to_owned();
        for effect in feeds {
            match &effect {
                // A previous container's logs, or a read that ended: as read.
                Effect::Logs { opts, .. } | Effect::AllLogs { opts, .. } if opts.previous || !opts.follow => continue,
                Effect::Logs { view, .. } | Effect::AllLogs { view, .. } => {
                    let text = format!("reconnected to {server}");
                    let _ = self.tx.send(AppEvent::LogNotice { view: *view, text });
                }
                _ => {}
            }
            self.run(effect);
        }
        Some(AppEvent::Reconnected { info, contexts })
    }

    /// Notes what starts a view's feed, for [`refeed`](Self::refeed).
    fn note_feed(&mut self, effect: &Effect) {
        match effect {
            Effect::Watch { view, .. }
            | Effect::WatchHistory { view, .. }
            | Effect::Logs { view, .. }
            | Effect::AllLogs { view, .. } => {
                self.feeds.insert(*view, effect.clone());
            }
            Effect::WatchRollouts { view, namespaces, .. } if namespaces.is_empty() => {
                self.rollout_feeds.remove(view);
            }
            Effect::WatchRollouts { view, .. } => {
                self.rollout_feeds.insert(*view, effect.clone());
            }
            Effect::Unwatch(view) => {
                self.feeds.remove(view);
                self.rollout_feeds.remove(view);
            }
            _ => {}
        }
    }

    fn run(&mut self, effect: Effect) {
        self.note_feed(&effect);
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
            Effect::ListNamespaces { context, kind } => {
                tokio::spawn(async move {
                    let result = tokio::time::timeout(NAMESPACES_TIMEOUT, cluster.list(&kind, None, None, None))
                        .await
                        .map_err(|_| "timed out".to_owned())
                        .and_then(|r| r.map_err(|e| e.to_string()))
                        .map(|objs| {
                            let mut names: Vec<String> = objs.into_iter().filter_map(|o| o.metadata.name).collect();
                            names.sort();
                            names
                        });
                    let _ = tx.send(AppEvent::Namespaces { context, result });
                });
            }
            Effect::Watch { view, kind, params, columns, count_pods } => {
                tracing::debug!(view, kind = %kind.full_name(), ?params, "watch");
                // A nodes table's pod count runs in the same task, so it
                // stops with the view's watch.
                let counting = count_pods.map(|pods| {
                    let events = cluster.watch(&pods, &WatchParams::default());
                    feed::count_pods(view, events, tx.clone())
                });
                let handle = tokio::spawn(async move {
                    let feed = async {
                        let columns = crd_columns(&*cluster, &kind, view, columns, &tx).await;
                        let events = cluster.watch(&kind, &params);
                        feed::run(view, events, columns, tx).await
                    };
                    match counting {
                        Some(counting) => _ = tokio::join!(feed, counting),
                        None => feed.await,
                    }
                });
                self.track(view, handle);
            }
            effect @ Effect::StartForward { .. } => self.forwards.start(cluster, tx, effect),
            Effect::StopForward(id) => self.forwards.stop(id, &tx),
            Effect::PlanForward(target) => {
                let context = cluster.info().context.clone();
                tokio::spawn(async move {
                    let choices = tokio::time::timeout(REQUEST_TIMEOUT, forward_choices(&*cluster, &target))
                        .await
                        .unwrap_or_else(|_| Err("timed out".into()));
                    let _ = tx.send(AppEvent::ForwardPlanned { context, target: *target, choices });
                });
            }
            Effect::ResolveService { service, port, target_port, pods_kind } => {
                let context = cluster.info().context.clone();
                tokio::spawn(async move {
                    let pod = tokio::time::timeout(
                        REQUEST_TIMEOUT,
                        resolve_service_pod(&*cluster, &service, &target_port, &pods_kind),
                    )
                    .await
                    .unwrap_or_else(|_| Err("timed out".into()));
                    let _ = tx.send(AppEvent::ServiceResolved { context, service: *service, port, pod });
                });
            }
            Effect::FetchManaged { view, target, then } => {
                tokio::spawn(async move {
                    let row = tokio::time::timeout(REQUEST_TIMEOUT, async {
                        let obj = cluster
                            .get(&target.kind, target.namespace.as_deref(), &target.name)
                            .await
                            .map_err(|e| e.to_string())?;
                        Ok(Box::new(ColumnSet::for_kind(&target.kind).project(&obj)))
                    })
                    .await
                    .unwrap_or_else(|_| Err("timed out".into()));
                    let _ = tx.send(AppEvent::ManagedFetched { view, target, then, row });
                });
            }
            Effect::FetchDrift { view, app, target } => {
                tokio::spawn(async move {
                    let text = tokio::time::timeout(REQUEST_TIMEOUT, drift_view(&*cluster, &app, &target, age::now()))
                        .await
                        .unwrap_or_else(|_| Err("timed out".into()));
                    let _ = tx.send(AppEvent::Text { view, text });
                });
            }
            Effect::FetchRelease { view, records } => {
                tokio::spawn(async move {
                    let details = read_releases(&*cluster, &records).await;
                    let _ = tx.send(AppEvent::Release { view, details });
                });
            }
            Effect::CanI { view, checks } => {
                tokio::spawn(async move {
                    let text = can_i_table(&*cluster, checks).await;
                    let _ = tx.send(AppEvent::Text { view, text: Ok(text) });
                });
            }
            Effect::CanIAsk { check, what } => {
                let context = cluster.info().context.clone();
                tokio::spawn(async move {
                    let (text, level) = match tokio::time::timeout(CAN_I_TIMEOUT, cluster.can_i(&check)).await {
                        Ok(Ok(a)) => {
                            let level = if a.allowed { FlashLevel::Info } else { FlashLevel::Warn };
                            (access::sentence(a.allowed, &check.verb, &what), level)
                        }
                        Ok(Err(e)) => (format!("can-i {} {what}: {e}", check.verb), FlashLevel::Error),
                        Err(_) => (format!("can-i {} {what}: timed out", check.verb), FlashLevel::Error),
                    };
                    let _ = tx.send(AppEvent::CanIAnswer { context, text, level });
                });
            }
            Effect::WatchRollouts { view, kind, namespaces } => {
                tracing::debug!(view, ?namespaces, "watch rollouts");
                // Only the namespaces that changed: the others run on, rows and all.
                let mut running = self.rollouts.remove(&view).unwrap_or_default();
                running.retain(|ns, h| {
                    let keep = namespaces.contains(ns);
                    if !keep {
                        h.abort();
                    }
                    keep
                });
                for ns in namespaces {
                    let Some(kind) = kind.as_deref() else { break };
                    if running.contains_key(&ns) {
                        continue;
                    }
                    let params = WatchParams { namespace: Some(ns.clone()), ..WatchParams::default() };
                    let (cluster, kind) = (cluster.clone(), kind.clone());
                    let watch = move || cluster.watch(&kind, &params);
                    running.insert(ns.clone(), tokio::spawn(feed::read_rollouts(view, ns, watch, tx.clone())));
                }
                if !running.is_empty() {
                    self.rollouts.insert(view, running);
                }
            }
            Effect::WatchHistory { view, source } => {
                tracing::debug!(view, "watch history");
                self.track(view, tokio::spawn(feed::history::run(view, *source, cluster, tx)));
            }
            Effect::Unwatch(view) => {
                if let Some(h) = self.tasks.remove(&view) {
                    h.abort();
                }
                for (_, h) in self.rollouts.remove(&view).into_iter().flatten() {
                    h.abort();
                }
                if let Some(h) = self.polls.remove(&view) {
                    h.abort();
                }
            }
            Effect::PollUsage { view, kind, namespace, label_selector, generation } => {
                let logged = self.usage_logged.clone();
                let task = tokio::spawn(async move {
                    // Any failure (not served, refused, slow) is the same to the
                    // table: no columns. Said once per context, never flashed.
                    let rows = match tokio::time::timeout(
                        USAGE_TIMEOUT,
                        cluster.usage(kind, namespace.as_deref(), label_selector.as_deref()),
                    )
                    .await
                    {
                        Ok(Ok(rows)) => Ok(rows),
                        Ok(Err(e)) => Err(e.to_string()),
                        Err(_) => Err("timed out".to_owned()),
                    };
                    match &rows {
                        Err(e) if !logged.swap(true, Ordering::SeqCst) => {
                            tracing::debug!("usage of {kind:?} unavailable on {}: {e}", cluster.info().context);
                        }
                        // Working again: the next failure is news.
                        Ok(_) => logged.store(false, Ordering::SeqCst),
                        Err(_) => {}
                    }
                    let _ = tx.send(AppEvent::Usage { view, generation, rows });
                });
                // One poll per view at a time.
                if let Some(old) = self.polls.insert(view, task) {
                    old.abort();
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
                            TextKind::Config => Err("the config view is not fetched".into()),
                            TextKind::WhatsNew => Err("the what's new view is not fetched".into()),
                            TextKind::CanI => Err("the can-i view is not fetched".into()),
                            TextKind::Drift => Err("a drift view is fetched with its app".into()),
                            TextKind::Helm(_) => Err("a Helm document is read with FetchRelease".into()),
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
            // One task for every container's stream: closing the view
            // aborts them all.
            Effect::AllLogs { view, target, containers, opts } => {
                let handle = tokio::spawn(logstream::stream_all_logs(view, cluster, target, containers, opts, tx));
                self.track(view, handle);
            }
            Effect::Xray { view, request, merge } => {
                let handle = tokio::spawn(async move {
                    // Bounded by its steps (see `gather`): a slow list is a note,
                    // not the loss of the whole tree.
                    let result = crate::xray_gather::gather(&*cluster, &request).await.map(Box::new);
                    let _ = tx.send(AppEvent::Xrayed { view, merge, result });
                });
                // Tracked, so leaving the view or switching context stops it.
                self.track(view, handle);
            }
            Effect::Explain { view, target, kinds } => {
                let handle = tokio::spawn(async move {
                    let report = tokio::time::timeout(REQUEST_TIMEOUT, async {
                        let input = gather(&*cluster, &kinds.registry(), &target, age::now()).await?;
                        Ok((headline(&input), explain(&input)))
                    })
                    .await
                    .unwrap_or_else(|_| Err("timed out".into()));
                    let (headline, report) = match report {
                        Ok((h, f)) => (h, Ok(f)),
                        Err(e) => (String::new(), Err(e)),
                    };
                    let _ = tx.send(AppEvent::Explained { view, headline, report });
                });
                // Tracked, so leaving the view or switching context stops it.
                self.track(view, handle);
            }
            Effect::DeleteMany { targets, force } => {
                let status = Status::new(delete_status(&targets, force));
                // Each call has its own timeout, so the summary still counts.
                self.action(status.clone(), async move { delete_many(cluster, targets, force, &status).await });
            }
            Effect::Scale(target, n) => {
                let (label, ns) = (target.label(), target.namespace.clone().unwrap_or_default());
                self.change(format!("scaling {label} to {n}…"), format!("scaled {label} to {n}"), async move {
                    cluster.scale(&target.kind, &ns, &target.name, n).await
                })
            }
            Effect::Restart(target) => {
                let (label, ns) = (target.label(), target.namespace.clone().unwrap_or_default());
                self.change(format!("restarting {label}…"), format!("restarting {label}"), async move {
                    cluster.restart(&target.kind, &ns, &target.name).await
                })
            }
            Effect::Trigger { target, jobs_kind } => {
                let status = Status::new(format!("triggering {}…", target.label()));
                self.action(status, async move {
                    tokio::time::timeout(REQUEST_TIMEOUT, trigger_cronjob(&*cluster, &target, &jobs_kind))
                        .await
                        .unwrap_or_else(|_| Err("timed out".into()))
                });
            }
            Effect::ConfirmManaged { lookup, action, confirm } => {
                let context = cluster.info().context.clone();
                tokio::spawn(async move {
                    let managed = managed_before_dialog(&*cluster, Some(&lookup)).await;
                    let _ = tx.send(AppEvent::ManagedLooked { context, action, confirm, managed });
                });
            }
            Effect::PlanRollback { target, replicasets_kind, argo } => {
                let context = cluster.info().context.clone();
                tokio::spawn(async move {
                    let plan = async {
                        tokio::time::timeout(REQUEST_TIMEOUT, plan_rollback(&*cluster, &target, &replicasets_kind))
                            .await
                            .unwrap_or_else(|_| Err("timed out".into()))
                    };
                    let (plan, managed) = futures::join!(plan, managed_before_dialog(&*cluster, argo.as_deref()));
                    let _ = tx.send(AppEvent::RollbackPlanned { context, target: *target, plan, managed });
                });
            }
            Effect::Rollback { target, current, revision, template } => {
                let doing = format!("rolling {} back to revision {revision}…", target.label());
                let done = format!("rolled {} back to revision {revision}", target.label());
                let patch = rollback_patch(current, template);
                self.change(doing, done, async move {
                    cluster
                        .patch_json(&target.kind, target.namespace.as_deref().unwrap_or_default(), &target.name, patch)
                        .await
                });
            }
            Effect::Cordon { node, on } => {
                let doing = format!("{} {node}…", if on { "cordoning" } else { "uncordoning" });
                let done = format!("{} {node}", if on { "cordoned" } else { "uncordoned" });
                self.change(doing, done, async move { cluster.cordon(&node, on).await })
            }
            Effect::PlanAppAction { target, action } => {
                let context = cluster.info().context.clone();
                tokio::spawn(async move {
                    let get = cluster.get(&target.kind, target.namespace.as_deref(), &target.name);
                    let app = match tokio::time::timeout(REQUEST_TIMEOUT, get).await {
                        Ok(Ok(obj)) => Ok(Box::new(obj)),
                        Ok(Err(e)) => Err(e.to_string()),
                        Err(_) => Err("timed out".into()),
                    };
                    let _ = tx.send(AppEvent::AppActionPlanned { context, target: *target, action, app });
                });
            }
            Effect::AppAction { target, action, patch, explain } => {
                let doing = match action {
                    AppAction::Refresh | AppAction::HardRefresh => format!("refreshing {}…", target.name),
                    AppAction::Sync => format!("asking to sync {}…", target.name),
                    AppAction::Terminate => format!("asking to stop {}'s sync…", target.name),
                };
                self.action(Status::new(doing), async move {
                    let done = tokio::time::timeout(REQUEST_TIMEOUT, app_action(&*cluster, &target, action, patch))
                        .await
                        .unwrap_or_else(|_| Err("timed out".into()));
                    // Asked from its explain: look again once Argo CD has done it.
                    if let (Ok(_), Some(view)) = (&done, explain) {
                        tokio::spawn(async move {
                            refreshed(&*cluster, &target, REFRESH_POLL, REFRESH_GIVE_UP).await;
                            let _ = tx.send(AppEvent::AppRefreshed { view });
                        });
                    }
                    done
                });
            }
            Effect::PlanRolloutAction { target, action } => {
                let context = cluster.info().context.clone();
                tokio::spawn(async move {
                    let get = cluster.get(&target.kind, target.namespace.as_deref(), &target.name);
                    let rollout = match tokio::time::timeout(REQUEST_TIMEOUT, get).await {
                        Ok(Ok(obj)) => Ok(Box::new(obj)),
                        Ok(Err(e)) => Err(e.to_string()),
                        Err(_) => Err("timed out".into()),
                    };
                    let _ = tx.send(AppEvent::RolloutActionPlanned { context, target: *target, action, rollout });
                });
            }
            Effect::RolloutAction { target, action, confirmed, explain } => {
                let doing = format!("asking to {} {}…", action.verb(), target.name);
                self.action(Status::new(doing), async move {
                    // Each request times out on its own: one after a resume says so.
                    let done = rollout_action(&*cluster, &target, action, &confirmed).await;
                    // Asked from its explain: look again once the controller has had a moment.
                    if let (Ok(_), Some(view)) = (&done, explain) {
                        tokio::spawn(async move {
                            tokio::time::sleep(ROLLOUT_SETTLE).await;
                            let _ = tx.send(AppEvent::AppRefreshed { view });
                        });
                    }
                    done
                });
            }
            Effect::PlanDrain { node, pods_kind } => {
                let context = cluster.info().context.clone();
                tokio::spawn(async move {
                    let plan = tokio::time::timeout(REQUEST_TIMEOUT, plan_drain(&*cluster, &pods_kind, &node))
                        .await
                        .unwrap_or_else(|_| Err("timed out".into()));
                    let _ = tx.send(AppEvent::DrainPlanned { context, node, plan });
                });
            }
            Effect::Drain { node, pods_kind } => {
                let status = Status::new(format!("draining {node}"));
                self.action(status.clone(), async move {
                    drain_node(cluster, &node, &pods_kind, DRAIN_GIVE_UP, DRAIN_RETRY, &status).await
                });
            }
            Effect::Copy { text, note } => match clipboard::installed_tool() {
                // A stalled command must not freeze the UI: run it off the loop.
                Some((cmd, args)) => {
                    tokio::task::spawn_blocking(move || {
                        let done = clipboard::run_with_timeout(cmd, args, &text, Duration::from_secs(2));
                        let _ = tx.send(match done {
                            Ok(()) => {
                                AppEvent::Done(Ok(format!("copied {}{}", one_line(&text), noted(note.as_deref()))))
                            }
                            Err(_) => AppEvent::CopyFallback { text, note },
                        });
                    });
                }
                None => {
                    let _ = tx.send(AppEvent::CopyFallback { text, note });
                }
            },
            Effect::Edit(..) | Effect::Shell(_) | Effect::EditConfig { .. } => {
                unreachable!("run by the event loop")
            }
            Effect::PreparePvcBrowse { namespace, pvc } => {
                let context = cluster.info().context.clone();
                tokio::spawn(async move {
                    let placement = tokio::time::timeout(REQUEST_TIMEOUT, browse::plan(&*cluster, &namespace, &pvc))
                        .await
                        .unwrap_or_else(|_| Err(format!("{pvc}: timed out")));
                    let name = crate::model::pvc_browse::helper_name(&pvc, &browse::suffix());
                    let _ = tx.send(AppEvent::PvcBrowsePlan { context, namespace, pvc, placement, name });
                });
            }
            Effect::BrowsePvc { namespace, pvc, image, root, placement, name } => {
                let status = Status::new(format!("browse: starting {name}… (esc cancels)"));
                let spec = browse::spec(namespace, pvc, image, root, placement, name);
                let (helpers, context) = (self.helpers.clone(), cluster.info().context.clone());
                let shown = status.clone();
                self.action(status, async move {
                    browse::start(cluster, helpers, spec, shown, tx, context).await;
                    Ok(String::new())
                });
            }
            Effect::CancelPvcBrowse { name } => self.helpers.cancel(&name),
            Effect::EndPvcBrowse { name, cancelled } => {
                let ended = if cancelled {
                    browse::Ended::Cancelled
                } else {
                    browse::Ended::Failed("the context changed".into())
                };
                self.end_browse(name, ended);
            }
            Effect::PvcShell { .. } => unreachable!("run by the event loop"),
            Effect::SaveNamespaces { context, favorites, namespace } => {
                self.saver.save(context, Remembered { favorites, namespace: Some(namespace) });
            }
            Effect::SetSkin(skin) => ui::theme::set(self.palette(skin)),
            // The same client, between frames: nothing is reconnected.
            Effect::SetClusterReadonly(on) => self.cluster.set_readonly(on),
            Effect::SetTitle(title) => {
                if let Err(e) = write_title(&mut io::stdout(), self.titles, &title) {
                    tracing::warn!("setting the terminal title: {e}");
                }
                self.title = Some(title);
            }
            Effect::FollowKubeconfig { context } => {
                // Asked of a cluster since left behind, or while one runs.
                if cluster.info().context != context || self.follow.as_ref().is_some_and(|h| !h.is_finished()) {
                    return;
                }
                let (connector, generation, refused) = (self.connector.clone(), self.switch_gen, self.follow_refused);
                let lock = self.connecting.clone();
                self.follow = Some(tokio::spawn(async move {
                    match cluster.kubeconfig_now().await {
                        KubeconfigNow::Unchanged => {}
                        KubeconfigNow::Gone => _ = tx.send(AppEvent::KubeconfigContextGone { context }),
                        KubeconfigNow::Changed(now) if Some(now) == refused => {}
                        KubeconfigNow::Changed(now) => {
                            let _connecting = lock.lock().await;
                            let result = connector(context).await;
                            let exec_failure = exec_failure_of(&result);
                            let connected = crate::app::Connected {
                                generation,
                                result: result.map_err(|e| format!("{e:#}")),
                                remembered: Remembered::default(),
                                exec_failure,
                                follow: Some(now),
                                retry: false,
                            };
                            let _ = tx.send(AppEvent::Connected(Box::new(connected)));
                        }
                    }
                }));
            }
            Effect::RetryCredentials { context } => {
                // Asked of a cluster since left behind.
                if cluster.info().context != context {
                    return;
                }
                // One connect at a time (a kubeconfig follow's too): a slow
                // plugin is never run twice at once.
                if self.follow.as_ref().is_some_and(|h| !h.is_finished()) {
                    return;
                }
                let (connector, generation, lock) = (self.connector.clone(), self.switch_gen, self.connecting.clone());
                self.follow = Some(tokio::spawn(async move {
                    // Gone from the kubeconfig: said (once, by the app), and
                    // no plugin runs.
                    if matches!(cluster.kubeconfig_now().await, KubeconfigNow::Gone) {
                        let _ = tx.send(AppEvent::KubeconfigContextGone { context });
                        return;
                    }
                    // The plugin runs here, quietly, as the kubeconfig now has it.
                    let _connecting = lock.lock().await;
                    let result = connector(context).await;
                    let exec_failure = exec_failure_of(&result);
                    let connected = crate::app::Connected {
                        generation,
                        result: result.map_err(|e| format!("{e:#}")),
                        remembered: Remembered::default(),
                        exec_failure,
                        follow: None,
                        retry: true,
                    };
                    let _ = tx.send(AppEvent::Connected(Box::new(connected)));
                }));
            }
            Effect::PlanContextDelete { name } => {
                let source = self.kubeconfig.clone();
                tokio::spawn(async move {
                    let planned = name.clone();
                    let plan = move || {
                        let removal = kubeconfig_edit::plan(&source.read()?, &planned)?;
                        source.check(&removal).map(|()| removal)
                    };
                    let result = tokio::task::spawn_blocking(plan).await.unwrap_or_else(|e| Err(e.to_string()));
                    let _ = tx.send(AppEvent::ContextDeletePlanned { name, result });
                });
            }
            Effect::ReadContexts => {
                let source = self.kubeconfig.clone();
                tokio::spawn(async move {
                    // The same source and pairing as the delete's re-read.
                    let read = move || source.read().map(|k| crate::cluster::kube::contexts_of(k).all);
                    let result = tokio::task::spawn_blocking(read).await.unwrap_or_else(|e| Err(e.to_string()));
                    let _ = tx.send(AppEvent::ContextsRead(result));
                });
            }
            Effect::DeleteContext(removal) => {
                let source = self.kubeconfig.clone();
                tokio::spawn(async move {
                    let (result, contexts) = tokio::task::spawn_blocking(move || {
                        let result = kubeconfig_edit::delete(&source, &removal, &kubeconfig_edit::stamp_now());
                        tracing::info!(?removal, ?result, "kubeconfig: delete");
                        // What remains, pairs and all.
                        let contexts = source.read().ok().map(|k| crate::cluster::kube::contexts_of(k).all);
                        (result, contexts)
                    })
                    .await
                    .unwrap_or_else(|e| (Err(e.to_string().into()), None));
                    let _ = tx.send(AppEvent::ContextDeleted { result, contexts });
                });
            }
            Effect::SwitchContext(name) => {
                self.switch_gen += 1;
                let (connector, generation) = (self.connector.clone(), self.switch_gen);
                let remembered = self.saver.remembered(&name);
                // To the context in use: after a retry of it in flight, so
                // its plugin never runs twice at once.
                let lock = (name == cluster.info().context).then(|| self.connecting.clone());
                tokio::spawn(async move {
                    let _connecting = match &lock {
                        Some(lock) => Some(lock.lock().await),
                        None => None,
                    };
                    let result = connector(name).await;
                    let exec_failure = exec_failure_of(&result);
                    let result = result.map_err(|e| format!("{e:#}"));
                    let connected = crate::app::Connected {
                        generation,
                        result,
                        remembered,
                        exec_failure,
                        follow: None,
                        retry: false,
                    };
                    let _ = tx.send(AppEvent::Connected(Box::new(connected)));
                });
            }
        }
    }

    /// Runs a single change to the cluster: `doing` while it runs, then
    /// `done` or why not.
    fn change<F>(&mut self, doing: String, done: String, fut: F)
    where
        F: std::future::Future<Output = Result<(), crate::cluster::ClusterError>> + Send + 'static,
    {
        self.action(Status::new(doing), async move {
            match tokio::time::timeout(REQUEST_TIMEOUT, fut).await {
                Ok(Ok(())) => Ok(done),
                Ok(Err(e)) => Err(e.to_string()),
                Err(_) => Err("timed out".into()),
            }
        });
    }

    /// The next action's id.
    fn action_id(&mut self) -> u64 {
        self.last_action += 1;
        self.last_action
    }

    /// Runs a long action under a new id: what `status` says, as it
    /// changes, then how it ended.
    fn action<F>(&mut self, status: Status, work: F)
    where
        F: std::future::Future<Output = Result<String, String>> + Send + 'static,
    {
        let id = self.action_id();
        let context = self.cluster.info().context.clone();
        tokio::spawn(report(id, context, self.tx.clone(), status, work));
    }

    /// Deletes the helper pod `name` after its shell ended with `shell`
    /// (or never opened), and flashes how that went.
    fn end_browse(&self, name: String, ended: browse::Ended) {
        let (helpers, tx) = (self.helpers.clone(), self.tx.clone());
        tokio::spawn(async move {
            let _ = tx.send(AppEvent::Done(browse::end(&helpers, &name, ended).await));
        });
    }

    /// A takeover that won't run: a helper pod's shell then ends at once.
    fn drop_takeover(&self, effect: Effect, why: &str) {
        if let Effect::PvcShell { name, .. } = effect {
            self.end_browse(name, browse::Ended::Failed(why.to_owned()));
        }
    }

    fn track(&mut self, view: ViewId, handle: JoinHandle<()>) {
        if let Some(old) = self.tasks.insert(view, handle) {
            old.abort();
        }
    }

    /// `auto` follows the background found at startup (dark if it wasn't
    /// asked): the terminal is never asked mid-session, where its reply
    /// would reach the key reader.
    fn palette(&self, skin: crate::config::Skin) -> ui::theme::Palette {
        ui::theme::Palette::for_skin(skin, self.dark_background)
    }

    fn stop_all(&mut self) {
        let rollouts = self.rollouts.drain().flat_map(|(_, by_ns)| by_ns.into_values());
        let others = self.tasks.drain().chain(self.polls.drain()).map(|(_, h)| h);
        for h in others.chain(rollouts) {
            h.abort();
        }
        if let Some(h) = self.version.take() {
            h.abort();
        }
        self.feeds.clear();
        self.rollout_feeds.clear();
        if let Some(h) = self.follow.take() {
            h.abort();
        }
        self.follow_refused = None;
        self.forwards.stop_all(&self.tx);
    }
}

/// Progress is sent at most this often (4 a second): counts that change
/// faster are coalesced.
const PROGRESS_EVERY: Duration = Duration::from_millis(250);

/// What a running action says it is doing, shared with its reporter.
#[derive(Clone, Default)]
struct Status(Arc<Mutex<String>>);

impl Status {
    fn new(text: String) -> Self {
        Self(Arc::new(Mutex::new(text)))
    }

    fn set(&self, text: String) {
        *self.0.lock().expect("not poisoned") = text;
    }

    fn get(&self) -> String {
        self.0.lock().expect("not poisoned").clone()
    }
}

/// Says an action stopped if it ends without saying how (a panic, an
/// abort), so its progress line can't spin forever.
struct Unfinished {
    id: u64,
    context: String,
    tx: UnboundedSender<AppEvent>,
    armed: bool,
}

impl Unfinished {
    fn finish(mut self, result: Result<String, String>) {
        self.armed = false;
        let context = std::mem::take(&mut self.context);
        let _ = self.tx.send(AppEvent::Finished { id: self.id, context, result });
    }
}

impl Drop for Unfinished {
    fn drop(&mut self) {
        if self.armed {
            let (id, context) = (self.id, std::mem::take(&mut self.context));
            let _ = self.tx.send(AppEvent::Finished { id, context, result: Err("action stopped".into()) });
        }
    }
}

/// Runs `work`, telling the app what `status` says when it starts and
/// whenever it changes (throttled), then how it ended, all under `id`;
/// `context` is where it runs.
async fn report<F>(id: u64, context: String, tx: UnboundedSender<AppEvent>, status: Status, work: F)
where
    F: std::future::Future<Output = Result<String, String>>,
{
    let guard = Unfinished { id, context, tx: tx.clone(), armed: true };
    let mut last = status.get();
    let _ = tx.send(AppEvent::Progress { id, text: last.clone() });
    let mut every = tokio::time::interval(PROGRESS_EVERY);
    every.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    every.tick().await;
    tokio::pin!(work);
    let result = loop {
        tokio::select! {
            result = &mut work => break result,
            _ = every.tick() => {
                let now = status.get();
                if now != last {
                    let _ = tx.send(AppEvent::Progress { id, text: now.clone() });
                    last = now;
                }
            }
        }
    };
    match &result {
        Ok(s) => tracing::info!("{s}"),
        Err(e) => tracing::warn!("{e}"),
    }
    guard.finish(result);
}

/// How often, and how long, a refresh asked from the explain view is
/// waited for before the report is gathered again.
const REFRESH_POLL: Duration = Duration::from_millis(500);
const REFRESH_GIVE_UP: Duration = Duration::from_secs(10);

/// Patches an Argo CD Application to ask for `action`. A sync or terminate
/// is checked against the app as it is right before the patch, which is
/// pinned to the version checked, and refused if the app has changed
/// what it would be asked since it was confirmed; a conflict checks again,
/// and retries once if the app still allows it (Review Focus 3). A refresh
/// is sent as it is. Times out with the caller.
async fn app_action(
    cluster: &dyn Cluster,
    target: &ObjectRef,
    action: AppAction,
    patch: serde_json::Value,
) -> Result<String, String> {
    let (ns, name) = (target.namespace.as_deref(), target.name.as_str());
    let checked = matches!(action, AppAction::Sync | AppAction::Terminate);
    let mut retried = false;
    loop {
        let mut patch = patch.clone();
        if checked {
            let app = cluster.get(&target.kind, ns, name).await.map_err(|e| e.to_string())?;
            if let Some(why) = argo::app_refusal(action, &app) {
                return Err(why);
            }
            // What was confirmed is what is sent: not a sync to a revision bumped since.
            if argo::app_patch(action, &app) != patch {
                return Err(argo::changed_since_confirmed(name));
            }
            if let Some(rv) = app.metadata.resource_version {
                patch["metadata"]["resourceVersion"] = serde_json::Value::String(rv);
            }
        }
        match cluster.patch_merge(&target.kind, ns, name, patch).await {
            Ok(()) => return Ok(argo::app_requested(action, name)),
            Err(ClusterError::Conflict(_)) if checked && !retried => retried = true,
            Err(ClusterError::Conflict(_)) if checked => return Err(argo::kept_changing(name)),
            Err(e) => {
                let message = e.to_string();
                let busy = message.contains("another operation is already in progress");
                return Err(if action == AppAction::Sync && busy { argo::already_running(name) } else { message });
            }
        }
    }
}

/// How long a Rollout's explain waits after an action, for the controller
/// to have acted on it, before gathering the report again.
const ROLLOUT_SETTLE: Duration = Duration::from_secs(2);

/// Each Rollout patch is tried this many times in all when the Rollout
/// changes under it (a 409: the controller writes its status often).
const ROLLOUT_ATTEMPTS: usize = 3;

/// Asks for `action` on a Rollout, as the dialog `confirmed` it. Before
/// each patch the Rollout is read again: the action refused if it no longer
/// applies, or if the question would now be another (it moved on to a later
/// pause meanwhile); the patches worked out from what was read, and the one
/// sent pinned to its `resourceVersion` (a read without one is refused:
/// never unpinned). A conflict does all that again, up to
/// [`ROLLOUT_ATTEMPTS`] in all. A promote of a Rollout paused by hand first
/// resumes it (its spec), then, read again, clears its pause (its status)
/// only if its step and pause reasons are still those seen before the
/// resume; whatever fails then, the message says what was done. A Forbidden
/// answer is the server's message. Each request times out after
/// [`REQUEST_TIMEOUT`].
async fn rollout_action(
    cluster: &dyn Cluster,
    target: &ObjectRef,
    action: RolloutAction,
    confirmed: &str,
) -> Result<String, String> {
    rollout_action_within(cluster, target, action, confirmed, REQUEST_TIMEOUT).await
}

/// [`rollout_action`], each request given `limit`.
async fn rollout_action_within(
    cluster: &dyn Cluster,
    target: &ObjectRef,
    action: RolloutAction,
    confirmed: &str,
    limit: Duration,
) -> Result<String, String> {
    let (kind, ns, name) = (&target.kind, target.namespace.as_deref(), target.name.as_str());
    // Once resumed, what fails is told as half done.
    let mut resumed = false;
    let mut attempts = 0;
    // The step and pause reasons the resume was decided on.
    let mut seen = None;
    let failed = |resumed: bool, why: String| if resumed { argo::rollout_partial(action, name, &why) } else { why };
    let timed_out = |_| ClusterError::Other("timed out".into());
    loop {
        let read = tokio::time::timeout(limit, cluster.get(kind, ns, name)).await.map_err(timed_out);
        let ro = read.and_then(|r| r).map_err(|e| failed(resumed, e.to_string()))?;
        let mut patches = argo::rollout_patches(action, &ro);
        if resumed {
            // The spec was resumed: what is left is the status.
            patches.retain(|p| matches!(p, RolloutPatch::Status(_)));
            if patches.is_empty() {
                return Ok(argo::rollout_requested(action, name));
            }
        }
        if let Some(why) = argo::rollout_refusal(action, &ro) {
            return Err(failed(resumed, why));
        }
        if !resumed && argo::rollout_confirm(action, &ro) != confirmed {
            return Err(argo::changed_since_confirmed(name));
        }
        // After the resume, the pause cleared must be the one confirmed.
        let pause = pause_seen(&ro);
        if resumed && seen.as_ref() != Some(&pause) {
            return Err(failed(resumed, argo::changed_since_confirmed(name)));
        }
        let Some(rv) = ro.metadata.resource_version.clone() else {
            return Err(failed(resumed, format!("{name} was read without a resourceVersion; nothing sent")));
        };
        let more = patches.len() > 1;
        let Some(patch) = patches.into_iter().next() else { return Ok(argo::rollout_requested(action, name)) };
        let pin = |mut body: serde_json::Value| {
            body["metadata"]["resourceVersion"] = serde_json::Value::String(rv.clone());
            body
        };
        let (spec, sent) = match patch {
            RolloutPatch::Spec(body) => {
                (true, tokio::time::timeout(limit, cluster.patch_merge(kind, ns, name, pin(body))).await)
            }
            RolloutPatch::Status(body) => {
                (false, tokio::time::timeout(limit, cluster.patch_status_merge(kind, ns, name, pin(body))).await)
            }
        };
        match sent.map_err(timed_out).and_then(|r| r) {
            Ok(()) if spec && more => {
                resumed = true;
                attempts = 0;
                seen = Some(pause);
            }
            Ok(()) => return Ok(argo::rollout_requested(action, name)),
            Err(ClusterError::Conflict(_)) => {
                attempts += 1;
                if attempts == ROLLOUT_ATTEMPTS {
                    return Err(failed(resumed, argo::kept_changing(name)));
                }
            }
            Err(e) => return Err(failed(resumed, server_message(e))),
        }
    }
}

/// A Rollout's step and the reasons it is paused for: what a promote clears.
fn pause_seen(ro: &kube::core::DynamicObject) -> (Option<i64>, Vec<String>) {
    let step = ro.data.pointer("/status/currentStepIndex").and_then(serde_json::Value::as_i64);
    let reasons = argo::rollout_pause_conditions(ro)
        .into_iter()
        .map(|c| c["reason"].as_str().unwrap_or_default().to_owned())
        .collect();
    (step, reasons)
}

/// What the server said, for a refusal of its own (Forbidden): its message
/// alone, without the error's wrapping.
fn server_message(e: ClusterError) -> String {
    match &e {
        ClusterError::Kube(::kube::Error::Api(s)) if s.code == 403 || s.is_forbidden() => s.message.clone(),
        _ => e.to_string(),
    }
}

/// Waits until Argo CD has taken an Application's refresh annotation off,
/// as it does once the refresh is done: true then, false after `give_up`.
async fn refreshed(cluster: &dyn Cluster, target: &ObjectRef, every: Duration, give_up: Duration) -> bool {
    let wait = async {
        loop {
            if let Ok(app) = cluster.get(&target.kind, target.namespace.as_deref(), &target.name).await {
                let annotations = app.metadata.annotations.unwrap_or_default();
                if !annotations.contains_key("argocd.argoproj.io/refresh") {
                    return;
                }
            }
            tokio::time::sleep(every).await;
        }
    };
    tokio::time::timeout(give_up, wait).await.is_ok()
}

/// Creates a Job from the cronjob, as a manual run.
async fn trigger_cronjob(
    cluster: &dyn Cluster,
    target: &ObjectRef,
    jobs_kind: &ResourceKind,
) -> Result<String, String> {
    let cronjob =
        cluster.get(&target.kind, target.namespace.as_deref(), &target.name).await.map_err(|e| e.to_string())?;
    let job = job_from_cronjob(&cronjob, age::now())?;
    let name = job.metadata.name.clone().unwrap_or_default();
    cluster.create(jobs_kind, job).await.map_err(|e| e.to_string())?;
    Ok(format!("created job {name}"))
}

/// A change dialog waits this long, at most, to say Argo CD manages its object.
const MANAGED_LOOKUP_TIMEOUT: Duration = Duration::from_secs(1);

/// The Argo CD app `lookup` asks about, if it manages its target; nothing
/// when nothing is asked, it fails or takes longer than a second (the
/// dialog opens without the line).
pub(super) async fn managed_before_dialog(
    cluster: &dyn Cluster,
    lookup: Option<&crate::app::ManagedLookup>,
) -> Option<Box<argo::managed::Managed>> {
    let l = lookup?;
    let found = lookup_managed(cluster, &l.apps_kind, &l.tracked, &l.target);
    tokio::time::timeout(MANAGED_LOOKUP_TIMEOUT, found).await.ok().flatten().map(Box::new)
}

/// The revision the deployment can go back to: its ReplicaSets are the ones
/// its selector matches.
async fn plan_rollback(
    cluster: &dyn Cluster,
    target: &ObjectRef,
    replicasets_kind: &ResourceKind,
) -> Result<RollbackTarget, String> {
    let ns = target.namespace.as_deref();
    let deployment = cluster.get(&target.kind, ns, &target.name).await.map_err(|e| e.to_string())?;
    let selector = deployment
        .data
        .pointer("/spec/selector/matchLabels")
        .and_then(|v| v.as_object())
        .map(|m| m.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default())).collect::<Vec<_>>().join(","))
        .filter(|s| !s.is_empty());
    let sets = cluster.list(replicasets_kind, ns, selector.as_deref(), None).await.map_err(|e| e.to_string())?;
    rollback_target(&deployment, &sets)
}

/// Copied text as a message shows it: several lines (a revision's images)
/// on one, comma-separated.
fn one_line(text: &str) -> String {
    text.trim_end().replace('\n', ", ")
}

/// What a copy's message ends with: " (no web link for bitbucket.org)", or nothing.
fn noted(note: Option<&str>) -> String {
    note.map(|n| format!(" ({n})")).unwrap_or_default()
}

/// A JSON Patch that puts `template` in the deployment, unless a newer
/// rollout has moved it off revision `current` since the plan was made.
fn rollback_patch(current: i64, template: serde_json::Value) -> serde_json::Value {
    serde_json::json!([
        {"op": "test", "path": "/metadata/annotations/deployment.kubernetes.io~1revision", "value": current.to_string()},
        {"op": "replace", "path": "/spec/template", "value": template},
    ])
}

/// A dynamic object as the typed one it is.
fn typed<T: serde::de::DeserializeOwned>(obj: &kube::api::DynamicObject) -> Result<T, String> {
    serde_json::to_value(obj).and_then(serde_json::from_value).map_err(|e| e.to_string())
}

/// The ports `target`, a pod or a service, offers to forward.
async fn forward_choices(cluster: &dyn Cluster, target: &ObjectRef) -> Result<Vec<ForwardChoice>, String> {
    let obj = cluster.get(&target.kind, target.namespace.as_deref(), &target.name).await.map_err(|e| e.to_string())?;
    if target.kind.is("", "services") {
        let svc: Service = typed(&obj)?;
        let ports = service_ports(&svc);
        Ok(ports.into_iter().map(|(port, t)| ForwardChoice { port, target_port: Some(t) }).collect())
    } else {
        let pod: Pod = typed(&obj)?;
        Ok(pod_ports(&pod).into_iter().map(|port| ForwardChoice { port, target_port: None }).collect())
    }
}

/// The ready pod behind the service and the port `target_port` means on
/// it. Only the service's namespace is listed: `resolve_service` doesn't
/// look at namespaces.
async fn resolve_service_pod(
    cluster: &dyn Cluster,
    service: &ObjectRef,
    target_port: &IntOrString,
    pods_kind: &ResourceKind,
) -> Result<(String, u16), String> {
    let ns = service.namespace.as_deref();
    let svc: Service = typed(&cluster.get(&service.kind, ns, &service.name).await.map_err(|e| e.to_string())?)?;
    let selector = svc
        .spec
        .as_ref()
        .and_then(|s| s.selector.as_ref())
        .map(|m| m.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(","))
        .filter(|s| !s.is_empty());
    // No selector: nothing to list, and `resolve_service` says why.
    let pods: Vec<Pod> = match &selector {
        Some(sel) => cluster
            .list(pods_kind, ns, Some(sel), None)
            .await
            .map_err(|e| e.to_string())?
            .iter()
            .filter_map(|o| typed(o).ok())
            .collect(),
        None => Vec::new(),
    };
    resolve_service(&svc, target_port, &pods)
}

/// Evictions refused (429) are retried this often...
const DRAIN_RETRY: Duration = Duration::from_secs(2);
/// ...until this long after the drain started.
const DRAIN_GIVE_UP: Duration = Duration::from_secs(60);
/// Evicted pods are waited for until this long after the drain started.
const TERMINATE_WAIT: Duration = Duration::from_secs(5 * 60);

/// The pods on `node` and what draining it does to them.
async fn plan_drain(cluster: &dyn Cluster, pods_kind: &ResourceKind, node: &str) -> Result<DrainPlan, String> {
    let objects =
        cluster.list(pods_kind, None, None, Some(&format!("spec.nodeName={node}"))).await.map_err(|e| e.to_string())?;
    let pods: Vec<Pod> = objects
        .iter()
        .filter_map(|o| serde_json::to_value(o).ok().and_then(|v| serde_json::from_value(v).ok()))
        .collect();
    Ok(drain_plan(&pods))
}

/// How one eviction ended, when it didn't fail.
enum Eviction {
    /// Evicted, and the pod is gone.
    Gone,
    /// Evicted, but the pod was still there when the drain stopped waiting.
    Terminating,
    /// Still refused (429) when the drain gave up; `budget` if the refusal
    /// says a disruption budget did it.
    Refused { budget: bool },
}

/// Whether the pod `uid` named `ns/name` is gone: not found, or the name
/// now belongs to a new pod (a StatefulSet's). A failed or slow lookup
/// says it isn't.
async fn pod_gone(cluster: &dyn Cluster, pods_kind: &ResourceKind, ns: &str, name: &str, uid: &str) -> bool {
    match tokio::time::timeout(REQUEST_TIMEOUT, cluster.get(pods_kind, Some(ns), name)).await {
        Ok(Err(ClusterError::NotFound(_))) => true,
        Ok(Ok(pod)) => !uid.is_empty() && pod.metadata.uid.as_deref() != Some(uid),
        Ok(Err(_)) | Err(_) => false,
    }
}

/// Whether `e` says the object wasn't there (HTTP 404).
fn is_not_found(e: &ClusterError) -> bool {
    match e {
        ClusterError::NotFound(_) => true,
        ClusterError::Kube(::kube::Error::Api(status)) => status.code == 404,
        _ => false,
    }
}

/// Cordons `node`, then lists its pods again (some may have arrived since
/// the plan) and evicts them all at once; finished pods are deleted
/// instead (a 404 counts as removed). An eviction a disruption budget
/// refuses is retried every `retry` until `give_up` after the start. Each
/// evicted pod is then polled every `retry` until it is gone, up to
/// [`TERMINATE_WAIT`] after the start; pods still there then make it an
/// error. Cordoning failing is an error; so is any other failed eviction.
async fn drain_node(
    cluster: Arc<dyn Cluster>,
    node: &str,
    pods_kind: &ResourceKind,
    give_up: Duration,
    retry: Duration,
    status: &Status,
) -> Result<String, String> {
    match tokio::time::timeout(REQUEST_TIMEOUT, cluster.cordon(node, true)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => return Err(format!("cordoning {node}: {e}")),
        Err(_) => return Err(format!("cordoning {node}: timed out")),
    }
    let started = tokio::time::Instant::now();
    let deadline = started + give_up;
    let stop_waiting = started + TERMINATE_WAIT;
    let plan = tokio::time::timeout(REQUEST_TIMEOUT, plan_drain(&*cluster, pods_kind, node))
        .await
        .unwrap_or_else(|_| Err("timed out".into()))
        .map_err(|e| format!("cordoned {node}, but listing its pods: {e}"))?;
    // (evicted, refused for now and retrying, evicted and waiting to go),
    // for the progress line.
    let counts = Mutex::new((0usize, 0usize, 0usize));
    let total = plan.evict.len() + plan.finished.len();
    let tell = |change: &dyn Fn(&mut (usize, usize, usize))| {
        let mut c = counts.lock().expect("not poisoned");
        change(&mut c);
        let mut text = format!("draining {node} · evicted {}/{total}", c.0);
        if c.1 > 0 {
            text.push_str(&format!(" · {} refused (429), retrying", c.1));
        }
        if c.2 > 0 {
            text.push_str(&format!(" · waiting for {} to terminate", c.2));
        }
        status.set(text);
    };
    tell(&|_| {});
    // All at once: every pod retries until the shared deadline, so pods a
    // budget holds back can't starve the ones queued behind them.
    // Finished pods are deleted instead (nothing evicts what isn't
    // running), then waited for like the rest.
    let evictions = plan.evict.iter().map(|p| (p, false));
    let deletions = plan.finished.iter().map(|p| (p, true));
    let calls = evictions.chain(deletions).map(|((ns, name, uid), finished)| {
        let (cluster, tell) = (cluster.clone(), &tell);
        async move {
            if finished {
                match tokio::time::timeout(REQUEST_TIMEOUT, cluster.delete(pods_kind, Some(ns), name, false)).await {
                    // Already gone is as good.
                    Ok(Ok(())) => {}
                    Ok(Err(e)) if is_not_found(&e) => {}
                    Ok(Err(e)) => return Err(format!("{ns}/{name}: {e}")),
                    Err(_) => return Err(format!("{ns}/{name}: timed out")),
                }
                tell(&|c| {
                    c.0 += 1;
                    c.2 += 1;
                });
            } else {
                let mut refused = false;
                // Out of the retrying count, however this pod's eviction ends.
                let settle = |refused: bool, evicted: bool| {
                    tell(&|c| {
                        c.1 -= usize::from(refused);
                        c.0 += usize::from(evicted);
                        c.2 += usize::from(evicted);
                    })
                };
                loop {
                    match tokio::time::timeout(REQUEST_TIMEOUT, cluster.evict(ns, name)).await {
                        Ok(Ok(())) => {
                            settle(refused, true);
                            break;
                        }
                        Ok(Err(ClusterError::Blocked(_))) if tokio::time::Instant::now() + retry <= deadline => {
                            if !refused {
                                refused = true;
                                tell(&|c| c.1 += 1);
                            }
                            tokio::time::sleep(retry).await;
                        }
                        Ok(Err(ClusterError::Blocked(why))) => {
                            settle(refused, false);
                            return Ok(Eviction::Refused { budget: why.contains("disruption budget") });
                        }
                        Ok(Err(e)) => {
                            settle(refused, false);
                            return Err(format!("{ns}/{name}: {e}"));
                        }
                        Err(_) => {
                            settle(refused, false);
                            return Err(format!("{ns}/{name}: timed out"));
                        }
                    }
                }
            }
            // Evicted (or deleted): wait for the pod to go.
            let ended = loop {
                if pod_gone(&*cluster, pods_kind, ns, name, uid).await {
                    break Eviction::Gone;
                }
                let now = tokio::time::Instant::now();
                if now >= stop_waiting {
                    break Eviction::Terminating;
                }
                tokio::time::sleep_until((now + retry).min(stop_waiting)).await;
            };
            tell(&|c| c.2 -= 1);
            Ok(ended)
        }
    });
    let results: Vec<Result<Eviction, String>> = futures::future::join_all(calls).await;
    let gone = results.iter().filter(|r| matches!(r, Ok(Eviction::Gone))).count();
    let terminating = results.iter().filter(|r| matches!(r, Ok(Eviction::Terminating))).count();
    let refused = results.iter().filter(|r| matches!(r, Ok(Eviction::Refused { .. }))).count();
    let budget = results.iter().any(|r| matches!(r, Ok(Eviction::Refused { budget: true })));
    let failed = results.iter().filter(|r| r.is_err()).count();
    let removed = results[plan.evict.len()..].iter().filter(|r| matches!(r, Ok(Eviction::Gone))).count();
    let mut msg = if total == 0 {
        format!("drained {node}: nothing to evict")
    } else {
        format!("drained {node}: {} gone", count(gone, "pod"))
    };
    if removed > 0 {
        msg.push_str(&format!(" ({removed} finished removed)"));
    }
    if terminating > 0 {
        msg.push_str(&format!(", {terminating} still terminating"));
    }
    if refused > 0 {
        let why = if budget { "blocked by a disruption budget" } else { "refused (429)" };
        msg.push_str(&format!(", {refused} still {why}"));
    }
    if let Some(skipped) = plan.skipped() {
        msg.push_str(&format!("; skipped {skipped}"));
    }
    match results.into_iter().find_map(Result::err) {
        Some(first) => Err(format!("{msg}; {failed} failed: {first}")),
        None if terminating > 0 => Err(msg),
        None => Ok(msg),
    }
}

/// Deletes (or kills) every target, up to 8 at a time, and summarizes:
/// "deleted 3 pods", or "deleted 4 of 5 pods: <first error>" when some failed
/// (an error, so it is flashed red).
async fn delete_many(
    cluster: Arc<dyn Cluster>,
    targets: Vec<ObjectRef>,
    force: bool,
    status: &Status,
) -> Result<String, String> {
    let total = targets.len();
    let what = targets.first().map_or("objects", |t| t.kind.plural.as_str()).to_owned();
    let single = (total == 1).then(|| targets[0].label());
    let finished = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let calls: Vec<BoxFuture<'static, Result<(), String>>> = targets
        .into_iter()
        .map(|t| {
            let (cluster, finished, status) = (cluster.clone(), finished.clone(), status.clone());
            let what = what.clone();
            let call = async move {
                let res = match tokio::time::timeout(
                    REQUEST_TIMEOUT,
                    cluster.delete(&t.kind, t.namespace.as_deref(), &t.name, force),
                )
                .await
                {
                    Ok(done) => done.map_err(|e| format!("{}: {e}", t.name)),
                    Err(_) => Err(format!("{}: timed out", t.name)),
                };
                // Counted as each ends: `buffered` hands results back in
                // order, so one slow call would hold the count back.
                let n = finished.fetch_add(1, Ordering::SeqCst) + 1;
                if total > 1 {
                    status.set(delete_count(force, n, total, &what));
                }
                res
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

/// What a bulk delete says as it starts: "deleting 0/5 pods", or
/// "killing pod shop/web-1…" for one.
fn delete_status(targets: &[ObjectRef], force: bool) -> String {
    match targets {
        [one] => format!("{} {}…", if force { "killing" } else { "deleting" }, one.label()),
        _ => delete_count(force, 0, targets.len(), targets.first().map_or("objects", |t| t.kind.plural.as_str())),
    }
}

/// "deleting 3/5 pods", "killing 1/2 pods".
fn delete_count(force: bool, finished: usize, total: usize, what: &str) -> String {
    format!("{} {finished}/{total} {what}", if force { "killing" } else { "deleting" })
}

/// Helm revisions' `records`, read (one get each) and decoded, in order; the
/// first that can't be read says why. Never logged: they hold the
/// release's values. An error names the record and the reason (the API's
/// message, a timeout, not decodable), never anything of its content.
async fn read_releases(cluster: &dyn Cluster, records: &[ObjectRef]) -> Result<Vec<ReleaseDetail>, String> {
    let mut details = Vec::with_capacity(records.len());
    for r in records {
        let obj = tokio::time::timeout(RELEASE_TIMEOUT, cluster.get(&r.kind, r.namespace.as_deref(), &r.name))
            .await
            .map_err(|_| format!("{}: timed out", r.name))?
            .map_err(|e| format!("{}: {e}", r.name))?;
        let detail = helm::decode_detail(&obj).ok_or_else(|| format!("{} can't be read as a Helm release", r.name))?;
        details.push(detail);
    }
    Ok(details)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::WatchEvent;
    use crate::cluster::fake::FakeCluster;
    use crate::feed::PodCounts;
    use kube::core::DynamicObject;

    fn target(name: &str) -> ObjectRef {
        let kind = crate::model::registry::Registry::builtin().lookup("po").unwrap().clone();
        ObjectRef { kind, namespace: Some("shop".into()), name: name.into() }
    }

    fn runtime() -> Runtime {
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap()
    }

    const SLOW: Duration = Duration::from_millis(300);

    #[test]
    fn the_kubeconfig_is_read_while_the_terminal_answers() {
        let rt = runtime();
        let prepared = Arc::new(AtomicBool::new(false));
        let done = prepared.clone();
        let prepare = async move {
            tokio::time::sleep(SLOW / 3).await;
            done.store(true, Ordering::SeqCst);
            Ok("cluster")
        };
        let detect = || {
            std::thread::sleep(SLOW);
            // Ready before the terminal answered: the two overlapped.
            prepared.load(Ordering::SeqCst)
        };
        let (cluster, overlapped) = prepare_while_detecting(&rt, prepare, || Some(detect()));
        assert_eq!((cluster.unwrap(), overlapped), ("cluster", Some(true)));
    }

    #[test]
    fn a_failed_connect_waits_for_the_terminal_and_keeps_its_error() {
        let rt = runtime();
        let detected = Arc::new(AtomicBool::new(false));
        let seen = detected.clone();
        // Fails at once, while the terminal is still being asked.
        let connect = async move {
            let detecting = !seen.load(Ordering::SeqCst);
            Err::<(), _>(anyhow::anyhow!("no route to host")).map_err(|e| e.context(detecting))
        };
        let detect = || {
            std::thread::sleep(SLOW);
            detected.store(true, Ordering::SeqCst);
            None
        };
        let (cluster, dark) = prepare_while_detecting(&rt, connect, detect);
        // Detection finished before the error was handed back.
        assert!(detected.load(Ordering::SeqCst));
        assert_eq!(dark, None);
        let err = cluster.unwrap_err();
        assert_eq!(format!("{err:#}"), "true: no route to host");
    }

    #[test]
    #[should_panic(expected = "connector bug")]
    fn a_panicking_connect_still_panics() {
        let rt = runtime();
        let connect = async {
            panic!("connector bug");
            #[allow(unreachable_code)]
            Ok(())
        };
        let _ = prepare_while_detecting(&rt, connect, || None);
    }

    #[tokio::test]
    async fn bulk_delete_summarizes() {
        let cluster = Arc::new(FakeCluster::new());
        let targets: Vec<_> = ["a", "b", "c"].map(target).into();
        assert_eq!(
            delete_many(cluster.clone(), targets.clone(), false, &Status::default()).await,
            Ok("deleted 3 pods".into())
        );
        assert_eq!(
            delete_many(cluster.clone(), targets.clone(), true, &Status::default()).await,
            Ok("killed 3 pods".into())
        );
        assert_eq!(
            delete_many(cluster.clone(), targets[..1].to_vec(), true, &Status::default()).await,
            Ok("killed pod shop/a".into())
        );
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
            delete_many(cluster.clone(), targets.clone(), false, &Status::default()).await,
            Err("deleted 4 of 5 pods: p3: p3 is protected".into())
        );
        assert_eq!(cluster.changes.lock().unwrap().len(), 4);
        assert_eq!(
            delete_many(cluster.clone(), targets[2..3].to_vec(), false, &Status::default()).await,
            Err("p3: p3 is protected".into())
        );
    }

    fn pods_kind() -> ResourceKind {
        crate::model::registry::Registry::builtin().lookup("po").unwrap().clone()
    }

    /// A pod on n1, owned by a controller of kind `owner` if given.
    fn put_pod(cluster: &FakeCluster, name: &str, node: &str, owner: Option<&str>) {
        let owners = owner.map(
            |k| serde_json::json!([{"apiVersion": "apps/v1", "kind": k, "name": "o", "uid": "u", "controller": true}]),
        );
        cluster.insert(
            "pods",
            serde_json::from_value(serde_json::json!({
                "apiVersion": "v1", "kind": "Pod",
                "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}"), "ownerReferences": owners},
                "spec": {"nodeName": node, "containers": []}
            }))
            .unwrap(),
        );
    }

    fn cluster_with(pods: &[&str]) -> FakeCluster {
        let cluster = FakeCluster::new();
        for p in pods {
            put_pod(&cluster, p, "n1", Some("ReplicaSet"));
        }
        cluster
    }

    async fn drain(cluster: Arc<FakeCluster>) -> Result<String, String> {
        drain_node(cluster, "n1", &pods_kind(), DRAIN_GIVE_UP, DRAIN_RETRY, &Status::default()).await
    }

    #[tokio::test(start_paused = true)]
    async fn drain_cordons_evicts_and_gives_up_on_a_blocked_pod_after_the_deadline() {
        let cluster = cluster_with(&["a", "slow", "stuck"]);
        cluster.evict_blocked.lock().unwrap().insert("shop/stuck".into(), usize::MAX);
        cluster.evict_blocked.lock().unwrap().insert("shop/slow".into(), 2);
        let cluster = Arc::new(cluster);
        let start = tokio::time::Instant::now();
        let res = drain(cluster.clone()).await;
        assert_eq!(res, Ok("drained n1: 2 pods gone, 1 still blocked by a disruption budget".into()));
        assert_eq!(start.elapsed(), Duration::from_secs(60));
        let changes = cluster.changes.lock().unwrap().clone();
        assert_eq!(changes[0], "cordon nodes n1 on");
        assert!(changes.contains(&"evict pods shop/a".to_owned()));
        assert!(changes.contains(&"evict pods shop/slow".to_owned()), "retried until it went through");
        assert!(!changes.iter().any(|c| c.contains("stuck")));
    }

    #[tokio::test(start_paused = true)]
    async fn a_refusal_that_is_not_a_budget_is_worded_neutrally() {
        let mut cluster = cluster_with(&["a", "b"]);
        cluster.evict_throttled = vec!["shop/b".into()];
        let res = drain(Arc::new(cluster)).await;
        assert_eq!(res, Ok("drained n1: 1 pod gone, 1 still refused (429)".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn drain_evicts_pods_that_arrived_after_the_plan() {
        let cluster = Arc::new(cluster_with(&["old"]));
        let planned = plan_drain(&*cluster, &pods_kind(), "n1").await.unwrap();
        assert_eq!(planned.evict.len(), 1);
        put_pod(&cluster, "late", "n1", Some("ReplicaSet"));
        let res = drain(cluster.clone()).await;
        assert_eq!(res, Ok("drained n1: 2 pods gone".into()));
        let changes = cluster.changes.lock().unwrap().clone();
        assert!(changes.contains(&"evict pods shop/late".to_owned()), "{changes:?}");
    }

    /// A finished pod on n1.
    fn put_finished(cluster: &FakeCluster, name: &str, phase: &str) {
        cluster.insert(
            "pods",
            serde_json::from_value(serde_json::json!({
                "apiVersion": "v1", "kind": "Pod",
                "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}")},
                "spec": {"nodeName": "n1", "containers": []},
                "status": {"phase": phase}
            }))
            .unwrap(),
        );
    }

    #[tokio::test(start_paused = true)]
    async fn drain_deletes_finished_pods_and_counts_them_gone() {
        let cluster = cluster_with(&["a"]);
        put_finished(&cluster, "job-1", "Succeeded");
        put_finished(&cluster, "crashed", "Failed");
        put_pod(&cluster, "ds", "n1", Some("DaemonSet"));
        let cluster = Arc::new(cluster);
        let res = drain(cluster.clone()).await;
        assert_eq!(res, Ok("drained n1: 3 pods gone (2 finished removed); skipped 1 DaemonSet pod".into()));
        let changes = cluster.changes.lock().unwrap().clone();
        for want in ["evict pods shop/a", "delete pods shop/job-1", "delete pods shop/crashed"] {
            assert!(changes.contains(&want.to_owned()), "{want}: {changes:?}");
        }
        assert!(!changes.iter().any(|c| c.contains("kill")), "a normal delete: {changes:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_finished_pod_already_deleted_counts_as_removed() {
        let mut cluster = cluster_with(&[]);
        put_finished(&cluster, "job-1", "Succeeded");
        cluster.delete_not_found = vec!["job-1".into()];
        let res = drain(Arc::new(cluster)).await;
        assert_eq!(res, Ok("drained n1: 1 pod gone (1 finished removed)".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_finished_pod_that_fails_to_delete_fails_the_drain() {
        let mut cluster = cluster_with(&["a"]);
        put_finished(&cluster, "job-1", "Succeeded");
        cluster.failing_deletes = vec!["job-1".into()];
        let res = drain(Arc::new(cluster)).await;
        assert_eq!(res, Err("drained n1: 1 pod gone; 1 failed: shop/job-1: job-1 is protected".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn drain_progress_counts_finished_pods_in_the_total() {
        let cluster = cluster_with(&["slow"]);
        cluster.evict_blocked.lock().unwrap().insert("shop/slow".into(), 3);
        put_finished(&cluster, "job-1", "Succeeded");
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        exec.run(Effect::Drain { node: "n1".into(), pods_kind: Box::new(pods_kind()) });
        let (_, texts, result) = progress_until_finished(&mut rx).await;
        assert_eq!(result, Ok("drained n1: 2 pods gone (1 finished removed)".into()));
        assert!(texts.contains(&"draining n1 · evicted 1/2 · 1 refused (429), retrying".to_owned()), "{texts:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn drain_reports_skipped_pods() {
        let cluster = cluster_with(&["a"]);
        put_pod(&cluster, "ds1", "n1", Some("DaemonSet"));
        put_pod(&cluster, "ds2", "n1", Some("DaemonSet"));
        let res = drain(Arc::new(cluster)).await;
        assert_eq!(res, Ok("drained n1: 1 pod gone; skipped 2 DaemonSet pods".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn many_blocked_pods_all_keep_retrying_until_the_deadline() {
        let names: Vec<String> = (0..7).map(|i| format!("p{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let cluster = cluster_with(&refs);
        for n in &names[1..] {
            cluster.evict_blocked.lock().unwrap().insert(format!("shop/{n}"), 15); // 15 x 2 s = 30 s
        }
        let res = drain(Arc::new(cluster)).await;
        assert_eq!(res, Ok("drained n1: 7 pods gone".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn an_eviction_that_never_answers_times_out_as_a_failure() {
        let mut cluster = cluster_with(&["a", "hung"]);
        cluster.evict_hanging = vec!["shop/hung".into()];
        let res = drain(Arc::new(cluster)).await;
        assert_eq!(res, Err("drained n1: 1 pod gone; 1 failed: shop/hung: timed out".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn drain_of_a_node_with_nothing_to_evict_only_cordons() {
        let cluster = cluster_with(&[]);
        for n in ["d1", "d2", "d3"] {
            put_pod(&cluster, n, "n1", Some("DaemonSet"));
        }
        let cluster = Arc::new(cluster);
        let res = drain(cluster.clone()).await;
        assert_eq!(res, Ok("drained n1: nothing to evict; skipped 3 DaemonSet pods".into()));
        assert_eq!(*cluster.changes.lock().unwrap(), ["cordon nodes n1 on"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_cordon_that_never_answers_times_out() {
        let mut cluster = cluster_with(&["a"]);
        cluster.cordon_hanging = true;
        let res = drain(Arc::new(cluster)).await;
        assert_eq!(res, Err("cordoning n1: timed out".into()));
    }

    fn dobj(v: serde_json::Value) -> kube::api::DynamicObject {
        serde_json::from_value(v).unwrap()
    }

    #[tokio::test]
    async fn trigger_gets_the_cronjob_and_creates_its_job() {
        let cluster = FakeCluster::new();
        cluster.insert(
            "cronjobs",
            dobj(serde_json::json!({
                "apiVersion": "batch/v1", "kind": "CronJob",
                "metadata": {"name": "nightly", "namespace": "shop", "uid": "u"},
                "spec": {"jobTemplate": {"spec": {"template": {}}}}
            })),
        );
        let reg = crate::model::registry::Registry::builtin();
        let target = ObjectRef {
            kind: reg.lookup("cj").unwrap().clone(),
            namespace: Some("shop".into()),
            name: "nightly".into(),
        };
        let res = trigger_cronjob(&cluster, &target, reg.lookup("job").unwrap()).await.unwrap();
        assert!(res.starts_with("created job nightly-manual-"), "{res}");
        let changes = cluster.changes.lock().unwrap().clone();
        assert_eq!(changes.len(), 1);
        assert!(changes[0].starts_with("create jobs shop/nightly-manual-"), "{changes:?}");
    }

    #[tokio::test]
    async fn plan_rollback_lists_the_deployments_replicasets() {
        let cluster = FakeCluster::new();
        cluster.insert(
            "deployments",
            dobj(serde_json::json!({
                "apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "web", "namespace": "shop", "uid": "d",
                    "annotations": {"deployment.kubernetes.io/revision": "2"}},
                "spec": {"selector": {"matchLabels": {"app": "web"}}}
            })),
        );
        let rs = |name: &str, rev: &str, app: &str| {
            dobj(serde_json::json!({
                "apiVersion": "apps/v1", "kind": "ReplicaSet",
                "metadata": {"name": name, "namespace": "shop", "labels": {"app": app},
                    "annotations": {"deployment.kubernetes.io/revision": rev},
                    "ownerReferences": [{"apiVersion": "apps/v1", "kind": "Deployment", "name": "web", "uid": "d", "controller": true}]},
                "spec": {"template": {"spec": {"containers": [{"name": "c", "image": "nginx:1"}]}}}
            }))
        };
        cluster.insert("replicasets", rs("old", "1", "web"));
        cluster.insert("replicasets", rs("unrelated", "1", "other"));
        let reg = crate::model::registry::Registry::builtin();
        let target = ObjectRef {
            kind: reg.lookup("deploy").unwrap().clone(),
            namespace: Some("shop".into()),
            name: "web".into(),
        };
        let plan = plan_rollback(&cluster, &target, reg.lookup("rs").unwrap()).await.unwrap();
        assert_eq!((plan.revision, plan.images), (1, vec!["nginx:1".to_owned()]));
    }

    #[tokio::test]
    async fn plan_drain_lists_the_pods_on_the_node() {
        let cluster = FakeCluster::new();
        let pod = |name: &str, node: &str| {
            serde_json::from_value(serde_json::json!({
                "apiVersion": "v1", "kind": "Pod",
                "metadata": {"name": name, "namespace": "shop"},
                "spec": {"nodeName": node, "containers": []}
            }))
            .unwrap()
        };
        cluster.insert("pods", pod("here", "n1"));
        cluster.insert("pods", pod("elsewhere", "n2"));
        let kind = crate::model::registry::Registry::builtin().lookup("po").unwrap().clone();
        let plan = plan_drain(&cluster, &kind, "n1").await.unwrap();
        assert_eq!(plan.evict, [("shop".to_owned(), "here".to_owned(), String::new())]);
    }

    #[tokio::test]
    async fn drain_reports_a_failed_cordon() {
        let cluster = Arc::new(crate::cluster::disconnected::Disconnected::new(Vec::new()));
        let res = drain_node(cluster, "n1", &pods_kind(), DRAIN_GIVE_UP, DRAIN_RETRY, &Status::default()).await;
        assert_eq!(res, Err("cordoning n1: no context selected".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_hung_delete_times_out_alone_and_the_summary_still_counts() {
        let mut cluster = FakeCluster::new();
        cluster.delete_hanging = vec!["p3".into()];
        let cluster = Arc::new(cluster);
        let targets: Vec<_> = ["p1", "p2", "p3", "p4", "p5"].map(target).into();
        let start = tokio::time::Instant::now();
        assert_eq!(
            delete_many(cluster.clone(), targets, false, &Status::default()).await,
            Err("deleted 4 of 5 pods: p3: timed out".into())
        );
        assert_eq!(start.elapsed(), REQUEST_TIMEOUT);
        assert_eq!(cluster.changes.lock().unwrap().len(), 4);
    }

    /// A pod in `phase` on `node`.
    fn pod_on(name: &str, node: &str, phase: &str) -> DynamicObject {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}")},
            "spec": {"nodeName": node, "containers": []},
            "status": {"phase": phase}
        }))
        .unwrap()
    }

    /// Watches nodes, counting pods, and returns the first pod counts.
    async fn next_counts(rx: &mut mpsc::UnboundedReceiver<AppEvent>) -> PodCounts {
        loop {
            match rx.recv().await.expect("an event") {
                AppEvent::PodCounts { view: 7, counts } => return counts,
                AppEvent::Rows { .. } | AppEvent::WatchHealth { .. } => {}
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    fn watch_nodes() -> Effect {
        let registry = crate::model::registry::Registry::builtin();
        let nodes = registry.lookup("nodes").unwrap().clone();
        Effect::Watch {
            view: 7,
            columns: Arc::new(ColumnSet::for_kind(&nodes)),
            kind: Box::new(nodes),
            params: WatchParams::default(),
            count_pods: Some(Box::new(pods_kind())),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_nodes_watch_counts_every_pod_on_each_node() {
        let cluster = FakeCluster::new();
        for (name, node, phase) in
            [("a", "n1", "Running"), ("b", "n1", "Pending"), ("done", "n1", "Succeeded"), ("c", "n2", "Running")]
        {
            cluster.insert("pods", pod_on(name, node, phase));
        }
        let cluster = Arc::new(cluster);
        let (mut exec, mut rx) = executor(cluster.clone());
        exec.run(watch_nodes());
        let counted =
            |pairs: &[(&str, usize)]| PodCounts::Counted(pairs.iter().map(|(n, c)| (n.to_string(), *c)).collect());
        // Finished pods count too, as on `enter`.
        assert_eq!(next_counts(&mut rx).await, counted(&[("n1", 3), ("n2", 1)]));

        // A pod added, one finishing (still on its node), one deleted.
        cluster.push("pods", WatchEvent::Apply(pod_on("d", "n2", "Running")));
        assert_eq!(next_counts(&mut rx).await, counted(&[("n1", 3), ("n2", 2)]));
        cluster.push("pods", WatchEvent::Apply(pod_on("b", "n1", "Failed")));
        cluster.push("pods", WatchEvent::Delete(pod_on("c", "n2", "Running")));
        assert_eq!(next_counts(&mut rx).await, counted(&[("n1", 3), ("n2", 1)]));

        // Refused: the counts say so.
        cluster.push("pods", WatchEvent::Forbidden("pods is forbidden".into()));
        assert_eq!(next_counts(&mut rx).await, PodCounts::Forbidden);

        // Leaving the view stops the pod watch with the nodes'.
        exec.run(Effect::Unwatch(7));
        cluster.push("pods", WatchEvent::Apply(pod_on("e", "n1", "Running")));
        tokio::time::sleep(crate::feed::DEBOUNCE * 3).await;
        assert!(rx.try_recv().is_err(), "nothing counted after the view is gone");
    }

    fn rollout_in(ns: &str, name: &str, step: u32) -> DynamicObject {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
            "metadata": {"name": name, "namespace": ns, "uid": format!("{ns}-{name}")},
            "spec": {"strategy": {"canary": {"steps": [{"setWeight": 50}, {"pause": {}}, {"setWeight": 100}]}}},
            "status": {"currentStepIndex": step, "phase": "Paused", "message": "CanaryPauseStep"}
        }))
        .unwrap()
    }

    fn watch_rollouts(namespaces: &[&str]) -> Effect {
        let mut rollouts = pods_kind();
        (rollouts.group, rollouts.kind, rollouts.plural) = ("argoproj.io".into(), "Rollout".into(), "rollouts".into());
        Effect::WatchRollouts {
            view: 9,
            kind: (!namespaces.is_empty()).then(|| Box::new(rollouts)),
            namespaces: namespaces.iter().map(|n| n.to_string()).collect(),
        }
    }

    /// The next Rollouts snapshot: its namespace, and (name, step) sorted.
    async fn next_rollouts(rx: &mut mpsc::UnboundedReceiver<AppEvent>) -> (String, Vec<(String, u32)>) {
        let event = tokio::time::timeout(crate::feed::ROLLOUTS_GRACE * 3, rx.recv()).await;
        match event.expect("a snapshot in time").expect("an event") {
            AppEvent::Rollouts { view: 9, namespace, rollouts } => {
                let mut read: Vec<_> = rollouts
                    .into_iter()
                    .map(|((ns, n), s)| {
                        assert_eq!(ns, namespace, "a namespace's watch reads only it");
                        (n, s.step.map_or(0, |(i, _)| i))
                    })
                    .collect();
                read.sort();
                (namespace, read)
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    fn read(ns: &str, of: &[(&str, u32)]) -> (String, Vec<(String, u32)>) {
        (ns.to_owned(), of.iter().map(|(n, i)| (n.to_string(), *i)).collect())
    }

    async fn quiet(rx: &mut mpsc::UnboundedReceiver<AppEvent>, why: &str) {
        tokio::time::sleep(crate::feed::DEBOUNCE * 3).await;
        assert!(rx.try_recv().is_err(), "{why}");
    }

    #[tokio::test(start_paused = true)]
    async fn an_apps_rollouts_are_read_in_its_namespaces_until_its_view_goes() {
        let cluster = FakeCluster::new();
        cluster.insert("rollouts", rollout_in("shop", "microservice-a", 1));
        cluster.insert("rollouts", rollout_in("elsewhere", "other", 1));
        let cluster = Arc::new(cluster);
        let (mut exec, mut rx) = executor(cluster.clone());
        exec.run(watch_rollouts(&["shop"]));
        assert_eq!(next_rollouts(&mut rx).await, read("shop", &[("microservice-a", 1)]));
        // Promoted: the next step arrives.
        cluster.push("rollouts", WatchEvent::Apply(rollout_in("shop", "microservice-a", 2)));
        assert_eq!(next_rollouts(&mut rx).await, read("shop", &[("microservice-a", 2)]));

        // A second namespace: read on its own; `shop`'s watch runs on, not listed again.
        cluster.insert("rollouts", rollout_in("pay", "checkout", 0));
        exec.run(watch_rollouts(&["pay", "shop"]));
        assert_eq!(next_rollouts(&mut rx).await, read("pay", &[("checkout", 0)]));
        quiet(&mut rx, "shop is not read again").await;
        cluster.push("rollouts", WatchEvent::Apply(rollout_in("shop", "microservice-a", 3)));
        assert_eq!(next_rollouts(&mut rx).await, read("shop", &[("microservice-a", 3)]));
        // `pay` dropped: only it stops.
        exec.run(watch_rollouts(&["shop"]));
        assert_eq!(exec.rollouts[&9].keys().collect::<Vec<_>>(), ["shop"]);

        // No namespaces left: the watch stops.
        exec.run(watch_rollouts(&[]));
        assert!(exec.rollouts.is_empty());
        cluster.push("rollouts", WatchEvent::Apply(rollout_in("shop", "microservice-a", 3)));
        quiet(&mut rx, "nothing read once stopped").await;

        // Leaving the view stops it too.
        exec.run(watch_rollouts(&["shop", "pay"]));
        next_rollouts(&mut rx).await;
        next_rollouts(&mut rx).await;
        exec.run(Effect::Unwatch(9));
        assert!(exec.rollouts.is_empty());
        cluster.push("rollouts", WatchEvent::Apply(rollout_in("shop", "microservice-a", 3)));
        quiet(&mut rx, "nothing read after the view is gone").await;
    }

    fn apps_kind(kind: &str, plural: &str) -> ResourceKind {
        let mut k = pods_kind();
        (k.group, k.kind, k.plural, k.singular) = ("apps".into(), kind.into(), plural.into(), kind.to_lowercase());
        k
    }

    fn web_deployment(revision: &str) -> DynamicObject {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop", "uid": "d-web",
                "annotations": {"deployment.kubernetes.io/revision": revision}},
            "spec": {"selector": {"matchLabels": {"app": "web"}}}
        }))
        .unwrap()
    }

    /// A ReplicaSet of revision `revision` running `image`, owned by `owner` (a uid).
    fn web_rs(revision: &str, image: &str, owner: &str) -> DynamicObject {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "apps/v1", "kind": "ReplicaSet",
            "metadata": {"name": format!("web-{revision}"), "namespace": "shop", "uid": format!("rs-{owner}-{revision}"),
                "creationTimestamp": "2026-12-11T10:00:00Z", "labels": {"app": "web"},
                "annotations": {"deployment.kubernetes.io/revision": revision},
                "ownerReferences": [{"apiVersion": "apps/v1", "kind": "Deployment", "name": "web", "uid": owner, "controller": true}]},
            "spec": {"template": {"spec": {"containers": [{"name": "web", "image": image}]}}},
            "status": {"replicas": 1, "readyReplicas": 1}
        }))
        .unwrap()
    }

    fn watch_web_history() -> Effect {
        Effect::WatchHistory {
            view: 5,
            source: Box::new(feed::history::HistorySource::Workload {
                kind: crate::model::revisions::WorkloadKind::Deployment,
                workload: apps_kind("Deployment", "deployments"),
                owned: apps_kind("ReplicaSet", "replicasets"),
                namespace: "shop".into(),
                name: "web".into(),
            }),
        }
    }

    /// The next rows sent for a view: (first cell, IMAGES or CHART…, state) of each.
    async fn next_rows(rx: &mut mpsc::UnboundedReceiver<AppEvent>) -> (bool, Vec<Vec<String>>) {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
            match event.expect("rows in time").expect("an event") {
                AppEvent::Rows { rows, relist, .. } => {
                    return (relist, rows.iter().map(|r| r.cells.to_vec()).collect());
                }
                AppEvent::WatchHealth { health: feed::WatchHealth::Live, .. } => {}
                other => panic!("unexpected {other:?}"),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_workload_history_reads_its_own_replicasets_live_until_its_view_goes() {
        let cluster = FakeCluster::new();
        cluster.insert("deployments", web_deployment("2"));
        cluster.insert("deployments", {
            let mut other = web_deployment("1");
            other.metadata.name = Some("api".into());
            other
        });
        cluster.insert("replicasets", web_rs("1", "nginx:1.27.1", "d-web"));
        cluster.insert("replicasets", web_rs("2", "nginx:1.27.2", "d-web"));
        // Same labels, another owner (a Deployment of the same name, deleted and made again).
        cluster.insert("replicasets", web_rs("7", "nginx:0.1", "d-old"));
        let cluster = Arc::new(cluster);
        let (mut exec, mut rx) = executor(cluster.clone());
        exec.run(watch_web_history());
        let (relist, rows) = next_rows(&mut rx).await;
        assert!(relist, "the first rows are a list");
        let shown: Vec<(String, String, String)> =
            rows.iter().map(|c| (c[0].clone(), c[2].clone(), c[4].clone())).collect();
        let row = |r: &str, i: &str, s: &str| (r.to_owned(), i.to_owned(), s.to_owned());
        assert_eq!(shown, [row("2", "nginx:1.27.2", "current"), row("1", "nginx:1.27.1", "old")]);

        // A new rollout: its ReplicaSet appears, then the Deployment moves to it.
        cluster.push("replicasets", WatchEvent::Apply(web_rs("3", "nginx:1.27.3", "d-web")));
        cluster.push("deployments", WatchEvent::Apply(web_deployment("3")));
        let (relist, rows) = next_rows(&mut rx).await;
        assert!(!relist, "live changes");
        let states: Vec<(&str, &str)> = rows.iter().map(|c| (c[0].as_str(), c[4].as_str())).collect();
        assert_eq!(states, [("3", "current"), ("2", "old"), ("1", "old")]);

        // Leaving the view stops both watches.
        exec.run(Effect::Unwatch(5));
        assert!(exec.tasks.is_empty());
        cluster.push("replicasets", WatchEvent::Apply(web_rs("4", "nginx:1.27.4", "d-web")));
        quiet(&mut rx, "nothing after the view is gone").await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_missing_workload_has_no_revisions_and_a_refused_one_says_so() {
        let cluster = Arc::new(FakeCluster::new());
        cluster.insert("replicasets", web_rs("1", "nginx:1.27.1", "d-web"));
        let (mut exec, mut rx) = executor(cluster.clone());
        exec.run(watch_web_history());
        assert_eq!(next_rows(&mut rx).await, (true, Vec::new()));
        cluster.push("replicasets", WatchEvent::Forbidden("replicasets.apps is forbidden".into()));
        quiet(&mut rx, "not read without a workload").await;
        cluster.push("deployments", WatchEvent::Forbidden("deployments.apps is forbidden".into()));
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        assert!(
            matches!(&event, AppEvent::WatchHealth { view: 5, health: feed::WatchHealth::Forbidden { message } }
                if message == "deployments.apps is forbidden"),
            "{event:?}"
        );
        // A context switch stops it.
        exec.stop_all();
        assert!(exec.tasks.is_empty());
    }

    /// What a release record holds besides its chart: values that must never show.
    const HELM_SECRET: &str = "s3cr3t-value";

    /// Helm's record of `name`'s revision `version` in `shop`, as a Secret
    /// (`data.release`: the API's base64 of Helm's base64 of gzipped JSON)
    /// or a ConfigMap (Helm's base64 only).
    fn helm_record(secret: bool, name: &str, version: u32, status: &str) -> DynamicObject {
        use base64::Engine;
        use std::io::Write;
        let b64 = base64::engine::general_purpose::STANDARD;
        let release = serde_json::json!({"name": name, "version": version,
            "info": {"status": status, "description": "Upgrade complete", "last_deployed": "2026-12-11T15:16:29+02:00",
                "notes": HELM_SECRET},
            "chart": {"metadata": {"name": name, "version": format!("1.{version}.0"), "appVersion": "1.27"},
                "values": {"password": HELM_SECRET}},
            "config": {"password": HELM_SECRET}, "manifest": HELM_SECRET});
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(release.to_string().as_bytes()).unwrap();
        let helm = b64.encode(gz.finish().unwrap());
        let labels =
            serde_json::json!({"owner": "helm", "name": name, "version": version.to_string(), "status": status});
        let meta = |n: String| {
            serde_json::json!({"name": n, "namespace": "shop", "uid": format!("{secret}-{name}-{version}"),
            "resourceVersion": "1", "labels": labels})
        };
        serde_json::from_value(if secret {
            serde_json::json!({"apiVersion": "v1", "kind": "Secret", "type": "helm.sh/release.v1",
                "metadata": meta(format!("sh.helm.release.v1.{name}.v{version}")),
                "data": {"release": b64.encode(helm)}})
        } else {
            serde_json::json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": meta(format!("{name}.v{version}")),
                "data": {"release": helm}})
        })
        .unwrap()
    }

    fn watch_helm(release: Option<&str>) -> Effect {
        let find = |n: &str| crate::model::registry::Registry::builtin().lookup(n).unwrap().clone();
        Effect::WatchHistory {
            view: 5,
            source: Box::new(feed::history::HistorySource::Helm {
                secrets: find("secrets"),
                configmaps: find("configmaps"),
                namespace: Some("shop".into()),
                release: release.map(str::to_owned),
            }),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn helm_lists_releases_from_secrets_and_configmaps_live() {
        let cluster = FakeCluster::new();
        cluster.insert("secrets", helm_record(true, "web", 1, "superseded"));
        cluster.insert("secrets", helm_record(true, "web", 2, "deployed"));
        cluster.insert("configmaps", helm_record(false, "api", 1, "deployed"));
        // Not Helm's.
        let mut other = helm_record(true, "x", 1, "deployed");
        other.metadata.labels.as_mut().unwrap().remove("owner");
        cluster.insert("secrets", other);
        let cluster = Arc::new(cluster);
        let (mut exec, mut rx) = executor(cluster.clone());
        exec.run(watch_helm(None));
        let (relist, rows) = next_rows(&mut rx).await;
        assert!(relist);
        let got: Vec<Vec<&str>> = rows.iter().map(|c| c[..3].iter().map(String::as_str).collect()).collect();
        assert_eq!(got, [vec!["1", "deployed", "api-1.1.0"], vec!["2", "deployed", "web-1.2.0"]]);
        assert!(!format!("{rows:?}").contains(HELM_SECRET));
        // A failed upgrade arrives.
        cluster.push("secrets", WatchEvent::Apply(helm_record(true, "web", 3, "failed")));
        let (_, rows) = next_rows(&mut rx).await;
        assert_eq!(rows[1][..3], ["3".to_owned(), "failed".into(), "web-1.3.0".into()]);
        // ConfigMaps refused: no error, the Secrets' releases stay.
        cluster.push("configmaps", WatchEvent::Forbidden("configmaps is forbidden".into()));
        let (_, rows) = next_rows(&mut rx).await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        quiet(&mut rx, "no health change for a refused ConfigMaps watch").await;
        // Secrets refused: the view says so, with the server's reason.
        cluster.push("secrets", WatchEvent::Forbidden("secrets is forbidden: no list".into()));
        let event = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        assert!(
            matches!(&event, AppEvent::WatchHealth { view: 5, health: feed::WatchHealth::Forbidden { message } }
                if message == "secrets is forbidden: no list"),
            "{event:?}"
        );
        exec.run(Effect::Unwatch(5));
        assert!(exec.tasks.is_empty());
    }

    /// The records of revisions `versions` of `name` in `shop`: Secrets, or
    /// ConfigMaps (named as `helm_record` names them).
    fn release_records(secret: bool, name: &str, versions: &[u32]) -> Effect {
        let kind = crate::model::registry::Registry::builtin()
            .lookup(if secret { "secrets" } else { "configmaps" })
            .unwrap()
            .clone();
        let record = |v: u32| if secret { format!("sh.helm.release.v1.{name}.v{v}") } else { format!("{name}.v{v}") };
        let records = versions
            .iter()
            .map(|&v| ObjectRef { kind: kind.clone(), namespace: Some("shop".into()), name: record(v) })
            .collect();
        Effect::FetchRelease { view: 7, records }
    }

    async fn release_read(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<AppEvent>,
    ) -> Result<Vec<ReleaseDetail>, String> {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv()).await.unwrap().unwrap() {
            AppEvent::Release { view: 7, details } => details,
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_helm_document_reads_its_records_secret_or_configmap_in_order() {
        let cluster = FakeCluster::new();
        for v in [1, 2] {
            cluster.insert("secrets", helm_record(true, "web", v, "superseded"));
            cluster.insert("configmaps", helm_record(false, "api", v, "superseded"));
        }
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        exec.run(release_records(true, "web", &[1, 2]));
        let details = release_read(&mut rx).await.unwrap();
        let got: Vec<(&str, i64)> = details.iter().map(|d| (d.release.as_str(), d.revision)).collect();
        assert_eq!(got, [("web", 1), ("web", 2)]);
        assert!(!format!("{details:?}").contains(HELM_SECRET));
        assert!(
            helm::values_doc(&details[0], false, true, Default::default()).contains(HELM_SECRET),
            "the values are there, masked"
        );
        exec.run(release_records(false, "api", &[2]));
        let details = release_read(&mut rx).await.unwrap();
        assert_eq!((details[0].release.as_str(), details[0].revision), ("api", 2));
    }

    #[tokio::test(start_paused = true)]
    async fn a_helm_record_that_is_gone_hangs_or_does_not_decode_says_so() {
        let mut cluster = FakeCluster::new();
        cluster.insert("secrets", helm_record(true, "web", 1, "superseded"));
        let mut bad = helm_record(true, "web", 2, "deployed");
        bad.data["data"]["release"] = serde_json::json!("bm90IGhlbG0=");
        cluster.insert("secrets", bad);
        cluster.get_hanging.push("sh.helm.release.v1.web.v3".into());
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        exec.run(release_records(true, "web", &[1, 2]));
        assert_eq!(
            release_read(&mut rx).await.unwrap_err(),
            "sh.helm.release.v1.web.v2 can't be read as a Helm release"
        );
        exec.run(release_records(true, "web", &[9]));
        let e = release_read(&mut rx).await.unwrap_err();
        assert!(e.starts_with("sh.helm.release.v1.web.v9: "), "{e}");
        let at = tokio::time::Instant::now();
        exec.run(release_records(true, "web", &[3]));
        assert_eq!(release_read(&mut rx).await.unwrap_err(), "sh.helm.release.v1.web.v3: timed out");
        assert_eq!(at.elapsed(), RELEASE_TIMEOUT, "5 s for one record");
    }

    #[tokio::test(start_paused = true)]
    async fn a_release_history_reads_only_that_release() {
        let cluster = FakeCluster::new();
        for (v, status) in [(1, "superseded"), (2, "deployed"), (3, "failed")] {
            cluster.insert("secrets", helm_record(true, "web", v, status));
        }
        cluster.insert("secrets", helm_record(true, "api", 9, "deployed"));
        let cluster = Arc::new(cluster);
        let (mut exec, mut rx) = executor(cluster.clone());
        exec.run(watch_helm(Some("web")));
        let (_, rows) = next_rows(&mut rx).await;
        let got: Vec<(&str, &str, &str)> = rows.iter().map(|c| (c[0].as_str(), c[2].as_str(), c[5].as_str())).collect();
        assert_eq!(
            got,
            [
                ("3", "failed", "Upgrade complete"),
                ("2", "deployed", "Upgrade complete"),
                ("1", "superseded", "Upgrade complete")
            ]
        );
        assert!(!format!("{rows:?}").contains(HELM_SECRET));
        exec.stop_all();
        assert!(exec.tasks.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_rollouts_watch_that_cant_read_drops_what_it_read() {
        use crate::feed::ROLLOUTS_GRACE;
        let cluster = FakeCluster::new();
        cluster.insert("rollouts", rollout_in("shop", "microservice-a", 1));
        let cluster = Arc::new(cluster);
        let (mut exec, mut rx) = executor(cluster.clone());
        exec.run(watch_rollouts(&["shop"]));
        assert_eq!(next_rollouts(&mut rx).await, read("shop", &[("microservice-a", 1)]));

        // Failing, then listing again within the grace: nothing dropped.
        cluster.push("rollouts", WatchEvent::Error("connection reset".into()));
        tokio::time::sleep(ROLLOUTS_GRACE / 2).await;
        assert!(rx.try_recv().is_err(), "kept while the watcher retries");
        cluster.push("rollouts", WatchEvent::Init);
        cluster.push("rollouts", WatchEvent::InitApply(rollout_in("shop", "microservice-a", 2)));
        cluster.push("rollouts", WatchEvent::InitDone);
        assert_eq!(next_rollouts(&mut rx).await, read("shop", &[("microservice-a", 2)]));
        tokio::time::sleep(ROLLOUTS_GRACE * 2).await;
        assert!(rx.try_recv().is_err(), "delivering again: nothing dropped");

        // Failing past the grace, though each retry starts a list: dropped,
        // so no stale step.
        for _ in 0..4 {
            cluster.push("rollouts", WatchEvent::Error("connection reset".into()));
            cluster.push("rollouts", WatchEvent::Init);
            tokio::time::sleep(ROLLOUTS_GRACE / 4 - Duration::from_millis(100)).await;
            assert!(rx.try_recv().is_err(), "kept within the grace");
        }
        assert_eq!(next_rollouts(&mut rx).await, read("shop", &[]));
        // The watch starts over and lists: the unchanged Rollout comes back.
        assert_eq!(next_rollouts(&mut rx).await, read("shop", &[("microservice-a", 1)]));

        // Refused: dropped at once, even a change not yet sent; read again after the grace.
        cluster.push("rollouts", WatchEvent::Delete(rollout_in("shop", "microservice-a", 1)));
        let before = tokio::time::Instant::now();
        cluster.push("rollouts", WatchEvent::Forbidden("rollouts.argoproj.io is forbidden".into()));
        assert_eq!(next_rollouts(&mut rx).await, read("shop", &[]));
        assert!(before.elapsed() < crate::feed::DEBOUNCE, "at once");
        tokio::time::sleep(ROLLOUTS_GRACE / 2).await;
        assert!(rx.try_recv().is_err(), "no retry before the grace is up");
        assert_eq!(next_rollouts(&mut rx).await, read("shop", &[("microservice-a", 1)]));
        assert!(before.elapsed() >= ROLLOUTS_GRACE);
    }

    #[tokio::test]
    async fn a_usage_poll_answers_with_the_usage_or_the_error_and_stops_with_its_view() {
        use crate::cluster::{Usage, UsageKind};
        let cluster = Arc::new(FakeCluster::new());
        let (mut exec, mut rx) = executor(cluster.clone());
        let poll = |generation| Effect::PollUsage {
            view: 4,
            kind: UsageKind::Pods,
            namespace: Some("shop".into()),
            label_selector: None,
            generation,
        };
        // No metrics API: an error answer (the app hides the columns), no panic.
        exec.run(poll(1));
        match rx.recv().await {
            Some(AppEvent::Usage { view: 4, generation: 1, rows: Err(_) }) => {}
            other => panic!("{other:?}"),
        }
        assert!(exec.usage_logged.load(Ordering::SeqCst), "logged, once per context");
        let usage = Usage { namespace: "shop".into(), name: "web-1".into(), cpu_milli: 5, mem_bytes: 7 };
        *cluster.pod_usage.lock().unwrap() = Some(vec![usage.clone()]);
        exec.run(poll(2));
        match rx.recv().await {
            Some(AppEvent::Usage { view: 4, generation: 2, rows: Ok(rows) }) => assert_eq!(rows, vec![usage]),
            other => panic!("{other:?}"),
        }
        assert!(!exec.usage_logged.load(Ordering::SeqCst), "working again: the next failure is logged anew");
        // Leaving the view (or switching context) stops a poll still running.
        exec.run(poll(3));
        exec.run(Effect::Unwatch(4));
        assert!(exec.polls.is_empty());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(rx.try_recv().is_err(), "nothing arrives from a stopped poll");
    }

    /// An executor on `cluster`, and the events its tasks send back.
    pub(super) fn executor(cluster: Arc<FakeCluster>) -> (Executor, mpsc::UnboundedReceiver<AppEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let connector: Connector = Arc::new(|_| Box::pin(async { Err(anyhow::anyhow!("no")) }));
        let memory = Memory {
            path: Some(std::env::temp_dir().join("k9s-rs-unused-state.toml")),
            state: State::default(),
            update: None,
            record_version: None,
        };
        let exec = Executor {
            cluster,
            connector,
            kubeconfig: Arc::new(KubeconfigSource::default()),
            exec_reported: false,
            switch_gen: 0,
            takeovers: Vec::new(),
            tx,
            tasks: HashMap::new(),
            rollouts: HashMap::new(),
            polls: HashMap::new(),
            usage_logged: Arc::default(),
            version: None,
            feeds: HashMap::new(),
            rollout_feeds: HashMap::new(),
            follow: None,
            connecting: Arc::default(),
            follow_refused: None,
            forwards: Forwards::default(),
            helpers: browse::Helpers::default(),
            saver: Saver::new(memory),
            dark_background: true,
            titles: false,
            title: None,
            last_action: 0,
            first_live_action: 1,
        };
        (exec, rx)
    }

    /// Every Progress of one action, then how it finished; all under one id.
    async fn progress_until_finished(
        rx: &mut mpsc::UnboundedReceiver<AppEvent>,
    ) -> (u64, Vec<String>, Result<String, String>) {
        let mut texts = Vec::new();
        let mut seen = None;
        loop {
            match rx.recv().await {
                Some(AppEvent::Progress { id, text }) => {
                    assert_eq!(*seen.get_or_insert(id), id, "one id per action");
                    texts.push(text);
                }
                Some(AppEvent::Finished { id, result, .. }) => {
                    assert_eq!(*seen.get_or_insert(id), id, "finished under the progress id");
                    return (id, texts, result);
                }
                other => panic!("expected progress, got {other:?}"),
            }
        }
    }

    /// The 2 in "…evicted 2/3…" or "deleting 2/5 pods".
    fn done_count(text: &str) -> usize {
        let fraction = text.split(' ').find(|w| w.contains('/')).expect(text);
        fraction.split('/').next().unwrap().parse().unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn a_drain_reports_its_counts_as_it_goes_then_finishes_under_the_same_id() {
        let cluster = cluster_with(&["a", "b", "slow"]);
        cluster.evict_blocked.lock().unwrap().insert("shop/slow".into(), 3);
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        exec.run(Effect::Drain { node: "n1".into(), pods_kind: Box::new(pods_kind()) });
        let (_, texts, result) = progress_until_finished(&mut rx).await;
        assert_eq!(result, Ok("drained n1: 3 pods gone".into()));
        assert_eq!(texts[0], "draining n1", "{texts:?}");
        assert!(texts.contains(&"draining n1 · evicted 2/3 · 1 refused (429), retrying".to_owned()), "{texts:?}");
        let counts: Vec<usize> = texts[1..].iter().map(|t| done_count(t)).collect();
        assert!(counts.windows(2).all(|w| w[0] <= w[1]), "{texts:?}");
        // Throttled: a 6 s drain doesn't send a Progress per poll.
        assert!(texts.len() <= 6 * 4 + 2, "{}", texts.len());
    }

    #[tokio::test(start_paused = true)]
    async fn a_drain_waits_for_an_evicted_pod_to_terminate() {
        let cluster = cluster_with(&["a", "slow"]);
        cluster.evict_lingering.lock().unwrap().insert("shop/slow".into(), 3);
        let cluster = Arc::new(cluster);
        let (mut exec, mut rx) = executor(cluster.clone());
        let start = tokio::time::Instant::now();
        exec.run(Effect::Drain { node: "n1".into(), pods_kind: Box::new(pods_kind()) });
        let (_, texts, result) = progress_until_finished(&mut rx).await;
        assert_eq!(result, Ok("drained n1: 2 pods gone".into()));
        assert!(texts.contains(&"draining n1 · evicted 2/2 · waiting for 1 to terminate".to_owned()), "{texts:?}");
        // Found by three polls 2 s apart, gone at the fourth.
        assert_eq!(start.elapsed(), Duration::from_secs(6));
        assert!(cluster.get(&pods_kind(), Some("shop"), "slow").await.is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn a_pod_that_never_goes_away_is_reported_after_five_minutes() {
        let cluster = cluster_with(&["a", "forever"]);
        cluster.evict_lingering.lock().unwrap().insert("shop/forever".into(), usize::MAX);
        let start = tokio::time::Instant::now();
        let res = drain(Arc::new(cluster)).await;
        assert_eq!(res, Err("drained n1: 1 pod gone, 1 still terminating".into()));
        assert_eq!(start.elapsed(), TERMINATE_WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_pod_recreated_under_the_same_name_counts_as_gone() {
        let mut cluster = cluster_with(&["db-0"]);
        cluster.evict_recreates = vec!["shop/db-0".into()];
        let cluster = Arc::new(cluster);
        let res = drain(cluster.clone()).await;
        assert_eq!(res, Ok("drained n1: 1 pod gone".into()));
        let again = cluster.get(&pods_kind(), Some("shop"), "db-0").await.unwrap();
        assert_ne!(again.metadata.uid.as_deref(), Some("uid-db-0"), "a new pod took the name");
    }

    #[tokio::test(start_paused = true)]
    async fn a_pod_refused_then_evicted_waits_like_the_others() {
        let cluster = cluster_with(&["slow"]);
        cluster.evict_blocked.lock().unwrap().insert("shop/slow".into(), 2);
        cluster.evict_lingering.lock().unwrap().insert("shop/slow".into(), 2);
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        let start = tokio::time::Instant::now();
        exec.run(Effect::Drain { node: "n1".into(), pods_kind: Box::new(pods_kind()) });
        let (_, texts, result) = progress_until_finished(&mut rx).await;
        assert_eq!(result, Ok("drained n1: 1 pod gone".into()));
        assert!(texts.contains(&"draining n1 · evicted 0/1 · 1 refused (429), retrying".to_owned()), "{texts:?}");
        assert!(texts.contains(&"draining n1 · evicted 1/1 · waiting for 1 to terminate".to_owned()), "{texts:?}");
        // Refused twice (4 s), then found by two polls (4 s).
        assert_eq!(start.elapsed(), Duration::from_secs(8));
    }

    #[tokio::test(start_paused = true)]
    async fn a_failing_get_counts_as_still_terminating() {
        let cluster = Arc::new(cluster_with(&["a"]));
        *cluster.get_failing.lock().unwrap() = true;
        let res = drain(cluster).await;
        assert_eq!(res, Err("drained n1: 0 pods gone, 1 still terminating".into()));
    }

    #[tokio::test(start_paused = true)]
    async fn a_bulk_delete_counts_up_and_each_action_gets_its_own_id() {
        let mut cluster = FakeCluster::new();
        cluster.delete_hanging = vec!["p3".into()];
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        let targets: Vec<_> = ["p1", "p2", "p3", "p4", "p5"].map(target).into();
        exec.run(Effect::DeleteMany { targets: targets.clone(), force: false });
        let (first, texts, result) = progress_until_finished(&mut rx).await;
        assert_eq!(texts.first().map(String::as_str), Some("deleting 0/5 pods"), "{texts:?}");
        assert_eq!(texts.last().map(String::as_str), Some("deleting 4/5 pods"), "{texts:?}");
        assert_eq!(result, Err("deleted 4 of 5 pods: p3: timed out".into()));
        exec.run(Effect::DeleteMany { targets: targets[..2].to_vec(), force: true });
        let (second, texts, _) = progress_until_finished(&mut rx).await;
        assert_ne!(first, second);
        assert_eq!(texts[0], "killing 0/2 pods");
    }

    #[tokio::test]
    async fn a_single_call_action_says_what_it_is_doing_until_it_is_done() {
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        exec.run(Effect::Restart(Box::new(object("deploy", "web"))));
        let (_, texts, result) = progress_until_finished(&mut rx).await;
        assert_eq!(texts, ["restarting deployment shop/web…"]);
        assert_eq!(result, Ok("restarting deployment shop/web".into()));
        exec.run(Effect::Scale(Box::new(object("deploy", "web")), 3));
        let (_, texts, _) = progress_until_finished(&mut rx).await;
        assert_eq!(texts, ["scaling deployment shop/web to 3…"]);
    }

    #[tokio::test]
    async fn progress_from_before_a_context_switch_is_dropped() {
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.connector = Arc::new(|context| {
            Box::pin(async move {
                let mut cluster = FakeCluster::new();
                cluster.info.context = context;
                Ok((Arc::new(cluster) as Arc<dyn Cluster>, Settings::default()))
            })
        });
        let start = crate::app::StartView::default();
        let mut app = App::connected(FakeCluster::info(), Settings::default(), Remembered::default(), start);
        let old = exec.action_id();
        exec.handle(&mut app, AppEvent::Progress { id: old, text: "draining n1".into() });
        assert_eq!(app.in_flight.len(), 1);
        exec.switch_gen = 1;
        let connected = crate::app::Connected {
            generation: 1,
            result: Ok((Arc::new(FakeCluster::new()) as Arc<dyn Cluster>, Settings::default())),
            remembered: Remembered::default(),
            exec_failure: None,
            follow: None,
            retry: false,
        };
        exec.handle(&mut app, AppEvent::Connected(Box::new(connected)));
        assert!(app.in_flight.is_empty());
        // The old drain is still running: its next count must not come back.
        exec.handle(&mut app, AppEvent::Progress { id: old, text: "draining n1 · evicted 1/2".into() });
        assert!(app.in_flight.is_empty());
        // Its end is still told.
        let context = "kind-dev".to_owned();
        exec.handle(&mut app, AppEvent::Finished { id: old, context, result: Ok("drained n1: evicted 2".into()) });
        assert_eq!(app.flash.as_ref().map(|f| f.text.as_str()), Some("drained n1: evicted 2"));
        let new = exec.action_id();
        exec.handle(&mut app, AppEvent::Progress { id: new, text: "restarting deployment shop/web…".into() });
        assert_eq!(app.in_flight.len(), 1);
    }

    #[tokio::test]
    async fn a_restart_that_ends_after_a_switch_is_flashed_with_its_context() {
        let mut staging = FakeCluster::new();
        staging.info.context = "staging".into();
        let (mut exec, mut rx) = executor(Arc::new(staging));
        exec.connector = Arc::new(|context| {
            Box::pin(async move {
                let mut cluster = FakeCluster::new();
                cluster.info.context = context;
                Ok((Arc::new(cluster) as Arc<dyn Cluster>, Settings::default()))
            })
        });
        let mut info = FakeCluster::info();
        info.context = "staging".into();
        let start = crate::app::StartView::default();
        let mut app = App::connected(info, Settings::default(), Remembered::default(), start);
        exec.run(Effect::Restart(Box::new(object("deploy", "web"))));
        exec.run(Effect::SwitchContext("prod".into()));
        // Hold the restart's result back until prod is adopted.
        let mut held = Vec::new();
        while app.info.context != "prod" {
            match rx.recv().await.unwrap() {
                e @ AppEvent::Connected(_) => exec.handle(&mut app, e),
                e => held.push(e),
            }
        }
        for e in held {
            exec.handle(&mut app, e);
        }
        while app.flash.as_ref().is_none_or(|f| f.origin.is_none()) {
            let e = rx.recv().await.unwrap();
            exec.handle(&mut app, e);
        }
        let f = app.flash.as_ref().unwrap();
        assert_eq!(
            (f.level, f.origin.as_deref(), f.text.as_str()),
            (crate::app::FlashLevel::Info, Some("staging"), "restarting deployment shop/web")
        );
        assert!(app.in_flight.is_empty());
    }

    #[tokio::test]
    async fn an_action_that_panics_still_finishes() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let work = async { panic!("boom") };
        let handle = tokio::spawn(report(9, "staging".into(), tx, Status::new("restarting x…".into()), work));
        assert!(handle.await.is_err());
        assert!(matches!(rx.recv().await, Some(AppEvent::Progress { id: 9, .. })));
        match rx.recv().await {
            Some(AppEvent::Finished { id: 9, context, result: Err(e) }) => {
                assert_eq!((context.as_str(), e.as_str()), ("staging", "action stopped"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn titles_are_written_only_to_a_terminal() {
        let mut out = Vec::new();
        write_title_op(&mut out, false, PUSH_TITLE).unwrap();
        write_title(&mut out, false, "k9s-rs: kind/shop").unwrap();
        write_title_op(&mut out, false, POP_TITLE).unwrap();
        assert!(out.is_empty());
        write_title_op(&mut out, true, PUSH_TITLE).unwrap();
        write_title(&mut out, true, "k9s-rs: kind/shop").unwrap();
        write_title_op(&mut out, true, POP_TITLE).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.starts_with("\x1b[22;0t") && out.ends_with("\x1b[23;0t"), "{out:?}");
        assert!(out.contains("k9s-rs: kind/shop"), "{out:?}");
    }

    #[test]
    fn a_title_never_carries_control_characters() {
        let mut out = Vec::new();
        write_title(&mut out, true, "k9s-rs: evil\x07\x1b]0;pwned\x1b\\/shop\n").unwrap();
        let out = String::from_utf8(out).unwrap();
        // One escape to start the sequence, one BEL to end it: none from the name.
        assert_eq!(out.matches('\x1b').count(), 1, "{out:?}");
        assert_eq!(out.matches('\x07').count(), 1, "{out:?}");
        assert!(out.contains("k9s-rs: evil]0;pwned\\/shop"), "{out:?}");
    }

    #[test]
    fn a_takeover_gets_the_terminals_title_back_and_ours_returns_after() {
        // Pop shows the user's own title; the push right after keeps a copy
        // saved, so whatever the shell sets is never what quitting restores.
        let mut out = Vec::new();
        title_to_takeover(&mut out, true).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), format!("{POP_TITLE}{PUSH_TITLE}"));
        let mut out = Vec::new();
        title_from_takeover(&mut out, true, Some("k9s-rs: kind/shop")).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(!out.contains(PUSH_TITLE) && !out.contains(POP_TITLE), "only ours again: {out:?}");
        assert!(out.contains("k9s-rs: kind/shop"), "{out:?}");
        // Off a terminal, or with no title saved: nothing.
        let mut out = Vec::new();
        title_to_takeover(&mut out, false).unwrap();
        title_from_takeover(&mut out, false, Some("k9s-rs: kind/shop")).unwrap();
        assert!(out.is_empty());
    }

    #[test]
    fn the_last_title_is_remembered_for_after_a_takeover() {
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.run(Effect::SetTitle("k9s-rs: x/y".into()));
        assert_eq!(exec.title.as_deref(), Some("k9s-rs: x/y"));
    }

    #[test]
    fn a_title_effect_off_a_terminal_writes_nothing() {
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.run(Effect::SetTitle("k9s-rs: x/y".into()));
    }

    fn start_forward(local: u16) -> Effect {
        Effect::StartForward {
            namespace: "shop".into(),
            pod: "web-1".into(),
            remote: 80,
            local,
            target_label: "pod shop/web-1".into(),
            kind: crate::model::ports::ForwardTarget::Pod { namespace: "shop".into(), name: "web-1".into() },
        }
    }

    async fn next_forwards(rx: &mut mpsc::UnboundedReceiver<AppEvent>) -> Vec<ForwardInfo> {
        match rx.recv().await {
            Some(AppEvent::Forwards(f)) => f,
            other => panic!("expected Forwards, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn forwards_are_listed_and_stopped_and_free_their_port() {
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        exec.run(start_forward(0));
        let list = next_forwards(&mut rx).await;
        assert_eq!(list.len(), 1);
        let (id, port) = (list[0].id, list[0].local);
        assert_ne!(port, 0);
        exec.run(start_forward(0));
        let ids: Vec<u64> = next_forwards(&mut rx).await.iter().map(|f| f.id).collect();
        assert_eq!(ids, vec![id, id + 1]);
        exec.run(Effect::StopForward(id));
        let list = next_forwards(&mut rx).await;
        assert_eq!(list.iter().map(|f| f.id).collect::<Vec<_>>(), vec![id + 1]);
        forward::tests::assert_closed(port).await;
    }

    #[tokio::test]
    async fn a_taken_port_fails_without_adding_a_forward() {
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        let held = forward::bind_now(0).unwrap();
        let port = held.local_addr().unwrap().port();
        exec.run(start_forward(port));
        match rx.recv().await {
            Some(AppEvent::ForwardFailed(m)) => assert!(m.contains(&port.to_string()), "{m}"),
            other => panic!("expected ForwardFailed, got {other:?}"),
        }
        assert!(exec.forwards.tasks.is_empty());
    }

    fn put(cluster: &FakeCluster, plural: &str, v: serde_json::Value) {
        cluster.insert(plural, serde_json::from_value(v).unwrap());
    }

    fn web_pod(ns: &str, name: &str, ready: bool) -> serde_json::Value {
        serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": ns, "labels": {"app": "web"}},
            "spec": {"containers": [{"name": "web", "ports": [
                {"name": "http", "containerPort": 8080},
                {"containerPort": 53, "protocol": "UDP"},
            ]}]},
            "status": {"conditions": [{"type": "Ready", "status": if ready { "True" } else { "False" }}]},
        })
    }

    fn web_service() -> serde_json::Value {
        serde_json::json!({
            "apiVersion": "v1", "kind": "Service",
            "metadata": {"name": "web", "namespace": "shop"},
            "spec": {"selector": {"app": "web"}, "ports": [{"name": "http", "port": 80, "targetPort": "http"}]},
        })
    }

    fn object(kind: &str, name: &str) -> ObjectRef {
        let kind = crate::model::registry::Registry::builtin().lookup(kind).unwrap().clone();
        ObjectRef { kind, namespace: Some("shop".into()), name: name.into() }
    }

    #[tokio::test]
    async fn fetch_managed_projects_the_object_as_its_own_table_does() {
        let cluster = FakeCluster::new();
        put(&cluster, "services", web_service());
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        let then = crate::app::ManagedAction::Enter;
        exec.run(Effect::FetchManaged { view: 7, target: Box::new(object("svc", "web")), then });
        match rx.recv().await {
            Some(AppEvent::ManagedFetched {
                view: 7,
                target,
                then: crate::app::ManagedAction::Enter,
                row: Ok(row),
            }) => {
                assert_eq!(target.name, "web");
                assert_eq!((row.name.as_str(), row.selector.as_deref()), ("web", Some("app=web")));
            }
            other => panic!("{other:?}"),
        }
        exec.run(Effect::FetchManaged { view: 7, target: Box::new(object("svc", "gone")), then });
        assert!(matches!(rx.recv().await, Some(AppEvent::ManagedFetched { row: Err(_), .. })));
    }

    #[tokio::test]
    async fn plan_forward_offers_a_pods_tcp_ports_and_a_services_with_their_targets() {
        let cluster = FakeCluster::new();
        put(&cluster, "pods", web_pod("shop", "web-1", true));
        put(&cluster, "services", web_service());
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        exec.run(Effect::PlanForward(Box::new(object("po", "web-1"))));
        match rx.recv().await {
            Some(AppEvent::ForwardPlanned { context, target, choices: Ok(choices) }) => {
                assert_eq!((context.as_str(), target.name.as_str()), ("kind-dev", "web-1"));
                let ports: Vec<_> = choices.iter().map(|c| (c.port.label.as_str(), c.port.remote)).collect();
                assert_eq!(ports, [("web/http/TCP", 8080)]);
                assert_eq!(choices[0].target_port, None);
            }
            other => panic!("{other:?}"),
        }
        exec.run(Effect::PlanForward(Box::new(object("svc", "web"))));
        match rx.recv().await {
            Some(AppEvent::ForwardPlanned { choices: Ok(choices), .. }) => {
                assert_eq!(choices.len(), 1);
                assert_eq!(choices[0].port.remote, 80);
                assert_eq!(choices[0].target_port, Some(IntOrString::String("http".into())));
            }
            other => panic!("{other:?}"),
        }
        exec.run(Effect::PlanForward(Box::new(object("po", "gone"))));
        assert!(matches!(rx.recv().await, Some(AppEvent::ForwardPlanned { choices: Err(_), .. })));
    }

    #[tokio::test]
    async fn resolve_service_finds_a_ready_pod_in_the_services_namespace() {
        let cluster = FakeCluster::new();
        put(&cluster, "services", web_service());
        // Sorts first, but is in another namespace.
        put(&cluster, "pods", web_pod("other", "web-0", true));
        put(&cluster, "pods", web_pod("shop", "web-1", false));
        put(&cluster, "pods", web_pod("shop", "web-2", true));
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        let pods_kind = crate::model::registry::Registry::builtin().lookup("po").unwrap().clone();
        exec.run(Effect::ResolveService {
            service: Box::new(object("svc", "web")),
            port: 80,
            target_port: IntOrString::String("http".into()),
            pods_kind: Box::new(pods_kind.clone()),
        });
        match rx.recv().await {
            Some(AppEvent::ServiceResolved { context, service, port, pod }) => {
                assert_eq!((context.as_str(), service.name.as_str(), port), ("kind-dev", "web", 80));
                assert_eq!(pod, Ok(("web-2".to_owned(), 8080)));
            }
            other => panic!("{other:?}"),
        }
        exec.run(Effect::ResolveService {
            service: Box::new(object("svc", "web")),
            port: 80,
            target_port: IntOrString::String("metrics".into()),
            pods_kind: Box::new(pods_kind),
        });
        match rx.recv().await {
            Some(AppEvent::ServiceResolved { pod: Err(e), .. }) => assert!(e.contains("metrics"), "{e}"),
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn forwards_stop_on_a_context_switch() {
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        exec.run(start_forward(0));
        let port = next_forwards(&mut rx).await[0].local;
        exec.stop_all();
        assert!(next_forwards(&mut rx).await.is_empty());
        forward::tests::assert_closed(port).await;
    }

    #[tokio::test]
    async fn the_rollback_effect_tests_the_revision_then_replaces_the_template() {
        let cluster = Arc::new(FakeCluster::new());
        let (mut exec, mut rx) = executor(cluster.clone());
        let reg = crate::model::registry::Registry::builtin();
        let target = ObjectRef {
            kind: reg.lookup("deploy").unwrap().clone(),
            namespace: Some("shop".into()),
            name: "web".into(),
        };
        let template = serde_json::json!({"metadata": {"labels": {"app": "web"}}, "spec": {"containers": []}});
        exec.run(Effect::Rollback { target: Box::new(target), current: 3, revision: 2, template: template.clone() });
        let (_, texts, result) = progress_until_finished(&mut rx).await;
        assert_eq!(texts, ["rolling deployment shop/web back to revision 2…"]);
        assert_eq!(result, Ok("rolled deployment shop/web back to revision 2".into()));
        let patches = cluster.patches.lock().unwrap().clone();
        assert_eq!(
            patches,
            [serde_json::json!([
                {"op": "test", "path": "/metadata/annotations/deployment.kubernetes.io~1revision", "value": "3"},
                {"op": "replace", "path": "/spec/template", "value": template},
            ])]
        );
        // It parses as a JSON Patch, as the real client needs.
        serde_json::from_value::<json_patch::Patch>(patches[0].clone()).unwrap();
        assert!(patches[0].to_string().find("pod-template-hash").is_none());
    }

    #[tokio::test]
    async fn the_trigger_effect_creates_a_job_owned_by_the_cronjob() {
        let cluster = Arc::new(FakeCluster::new());
        cluster.insert(
            "cronjobs",
            dobj(serde_json::json!({
                "apiVersion": "batch/v1", "kind": "CronJob",
                "metadata": {"name": "nightly", "namespace": "shop", "uid": "cj-uid"},
                "spec": {"jobTemplate": {"spec": {"template": {}}}}
            })),
        );
        let (mut exec, mut rx) = executor(cluster.clone());
        let reg = crate::model::registry::Registry::builtin();
        let target = ObjectRef {
            kind: reg.lookup("cj").unwrap().clone(),
            namespace: Some("shop".into()),
            name: "nightly".into(),
        };
        exec.run(Effect::Trigger { target: Box::new(target), jobs_kind: Box::new(reg.lookup("job").unwrap().clone()) });
        let (_, texts, result) = progress_until_finished(&mut rx).await;
        assert_eq!(texts, ["triggering cronjob shop/nightly…"]);
        assert!(result.as_ref().is_ok_and(|m| m.starts_with("created job nightly-manual-")), "{result:?}");
        let created = cluster.created.lock().unwrap().clone();
        let [job] = &created[..] else { panic!("{created:?}") };
        let annotations = job.metadata.annotations.as_ref().unwrap();
        assert_eq!(annotations.get("cronjob.kubernetes.io/instantiate").map(String::as_str), Some("manual"));
        let owner = &job.metadata.owner_references.as_ref().unwrap()[0];
        assert_eq!((owner.kind.as_str(), owner.name.as_str(), owner.uid.as_str()), ("CronJob", "nightly", "cj-uid"));
        assert_eq!(owner.controller, Some(true));
    }

    #[tokio::test(start_paused = true)]
    async fn fetch_version_retries_until_the_server_answers() {
        let cluster = FakeCluster::new();
        cluster.version_script.lock().unwrap().extend([Err("refused".to_owned()), Ok("v1.36.0".to_owned())]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let start = tokio::time::Instant::now();
        let handle = tokio::spawn(fetch_version(Arc::new(cluster), tx, VERSION_RETRY));
        assert!(
            matches!(rx.recv().await, Some(AppEvent::ServerVersion(Err(e))) if e.message.contains("refused") && e.unreachable)
        );
        assert_eq!(start.elapsed(), Duration::ZERO);
        assert!(matches!(rx.recv().await, Some(AppEvent::ServerVersion(Ok(v))) if v == "v1.36.0"));
        assert_eq!(start.elapsed(), Duration::from_secs(5));
        handle.await.unwrap();
        assert!(rx.recv().await.is_none(), "stops after Ok");
    }

    /// A saver for `path` that gives up on a held lock quickly.
    fn test_saver(path: Option<PathBuf>, state: State) -> Saver {
        let mut saver = Saver::new(Memory { path, state, update: None, record_version: None });
        saver.lock = LockTimes { wait: Duration::from_millis(50), ..LockTimes::default() };
        saver
    }

    fn temp_state(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("k9s-rs-exec-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d.join("state.toml")
    }

    fn save(context: &str, favorites: &[&str], namespace: &str) -> Effect {
        Effect::SaveNamespaces {
            context: context.into(),
            favorites: favorites.iter().map(|s| s.to_string()).collect(),
            namespace: namespace.into(),
        }
    }

    #[tokio::test]
    async fn namespace_saves_reach_the_state_file_newest_last() {
        let path = temp_state("save");
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.saver = test_saver(Some(path.clone()), State::default());
        exec.run(save("kind-dev", &["shop"], "shop"));
        exec.run(save("prod", &["payments"], "payments"));
        exec.run(save("kind-dev", &["shop", "infra"], "infra"));
        // Each write holds only its own context: flush waits for all of
        // them, not just the newest (prod's could still be queued).
        exec.saver.flush().await;
        assert!(exec.saver.pending.is_empty());
        let state = crate::state::load_state(&path);
        assert_eq!(state.contexts.len(), 2);
        assert_eq!(
            state.contexts["kind-dev"],
            Remembered { favorites: vec!["shop".into(), "infra".into()], namespace: Some("infra".into()) }
        );
        assert_eq!(exec.saver.remembered("prod").namespace.as_deref(), Some("payments"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn quitting_does_not_wait_out_a_held_lock_for_every_queued_save() {
        let path = temp_state("held-lock");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Another copy is saving, and keeps at it.
        std::fs::File::create(crate::state::lock_path(&path)).unwrap();
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.saver = test_saver(Some(path.clone()), State::default());
        exec.saver.lock = LockTimes { wait: Duration::from_millis(300), ..LockTimes::default() };
        for n in 0..6 {
            exec.run(save(&format!("ctx{n}"), &["shop"], "shop"));
        }
        let start = std::time::Instant::now();
        exec.saver.flush().await;
        // Six saves share one wait; stacked, they would take 1.8 s.
        assert!(start.elapsed() < Duration::from_millis(1000), "{:?}", start.elapsed());
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn flush_gives_up_after_its_bound_and_names_what_is_unsaved() {
        let path = temp_state("flush-bound");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::File::create(crate::state::lock_path(&path)).unwrap();
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.saver = test_saver(Some(path.clone()), State::default());
        exec.saver.lock = LockTimes { wait: Duration::from_millis(1500), ..LockTimes::default() };
        exec.saver.flush_bound = Duration::from_millis(100);
        exec.run(save("kind-dev", &["shop"], "shop"));
        let start = std::time::Instant::now();
        exec.saver.flush().await;
        assert!(start.elapsed() < Duration::from_millis(1000), "{:?}", start.elapsed());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn another_copys_context_survives_our_save() {
        let path = temp_state("shared");
        // We loaded an empty file; another k9s-rs then saved its context.
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.saver = test_saver(Some(path.clone()), State::default());
        let theirs = Remembered { favorites: vec!["payments".into()], namespace: Some("payments".into()) };
        crate::state::save_state(&path, "prod", &theirs).unwrap();
        exec.run(save("kind-dev", &["shop"], "shop"));
        exec.saver.flush().await;
        let state = crate::state::load_state(&path);
        assert_eq!(state.contexts["prod"], theirs);
        assert_eq!(state.contexts["kind-dev"].namespace.as_deref(), Some("shop"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn startup_issues_the_first_requests_without_waiting_for_the_version_write() {
        let path = temp_state("begin");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Another copy holds the lock: a write made in line would wait.
        std::fs::File::create(crate::state::lock_path(&path)).unwrap();
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.saver = test_saver(Some(path.clone()), State::default());
        exec.saver.lock = LockTimes { wait: Duration::from_secs(3), ..LockTimes::default() };
        exec.saver.memory.record_version = Some("0.40.0".into());
        let start = crate::app::StartView::default();
        let mut app = App::connected(FakeCluster::info(), Settings::default(), Remembered::default(), start);
        let effects = app.start();
        assert!(effects.iter().any(|e| matches!(e, Effect::Watch { .. })), "{effects:?}");
        let begun = std::time::Instant::now();
        begin(&mut exec, effects);
        assert!(begun.elapsed() < Duration::from_millis(500), "{:?}", begun.elapsed());
        assert!(!exec.tasks.is_empty(), "the first watch is out");
        assert_eq!(exec.saver.pending.len(), 1, "the version write is queued");
        assert!(!path.exists());
        // Only once.
        exec.saver.record_version();
        assert_eq!(exec.saver.pending.len(), 1);
        // The other copy finishes: the write lands, and quitting waits for it.
        std::fs::remove_file(crate::state::lock_path(&path)).unwrap();
        exec.saver.flush().await;
        assert_eq!(crate::state::load_state(&path).last_version.as_deref(), Some("0.40.0"));
        exec.stop_all();
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn the_version_and_namespace_saves_both_survive() {
        let path = temp_state("version-and-namespaces");
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.saver = test_saver(Some(path.clone()), State::default());
        exec.saver.memory.record_version = Some("0.40.0".into());
        // Another copy saved its context meanwhile.
        let theirs = Remembered { favorites: vec!["payments".into()], namespace: Some("payments".into()) };
        crate::state::save_state(&path, "prod", &theirs).unwrap();
        exec.run(save("kind-dev", &["shop"], "shop"));
        exec.saver.record_version();
        exec.run(save("kind-dev", &["shop", "infra"], "infra"));
        exec.saver.flush().await;
        let state = crate::state::load_state(&path);
        assert_eq!(state.last_version.as_deref(), Some("0.40.0"));
        assert_eq!(state.contexts["prod"], theirs);
        assert_eq!(state.contexts["kind-dev"].namespace.as_deref(), Some("infra"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[tokio::test]
    async fn a_failed_version_write_is_only_logged() {
        let path = temp_state("version-unwritable");
        let dir = path.parent().unwrap().to_owned();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("file"), "").unwrap();
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.saver = test_saver(Some(dir.join("file").join("state.toml")), State::default());
        exec.saver.memory.record_version = Some("0.40.0".into());
        exec.saver.record_version();
        exec.saver.flush().await;
        assert_eq!(exec.saver.memory.state.last_version.as_deref(), Some("0.40.0"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn an_unwritable_state_file_is_only_logged() {
        let path = temp_state("unwritable");
        let dir = path.parent().unwrap().to_owned();
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("file"), "").unwrap();
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        exec.saver = test_saver(Some(dir.join("file").join("state.toml")), State::default());
        exec.run(save("kind-dev", &["shop"], "shop"));
        exec.saver.flush().await;
        // Still remembered for this run.
        assert_eq!(exec.saver.remembered("kind-dev").namespace.as_deref(), Some("shop"));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn a_context_switch_carries_its_settings_and_remembered_namespaces() {
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        exec.connector = Arc::new(|context| {
            Box::pin(async move {
                let settings = Settings { readonly: context == "prod", ..Settings::default() };
                Ok((Arc::new(FakeCluster::new()) as Arc<dyn Cluster>, settings))
            })
        });
        let mut state = State::default();
        state.contexts.insert("prod".into(), Remembered { favorites: vec!["payments".into()], namespace: None });
        exec.saver = Saver::new(Memory { path: Some(temp_state("switch")), state, update: None, record_version: None });
        exec.run(Effect::SwitchContext("prod".into()));
        match rx.recv().await {
            Some(AppEvent::Connected(c)) => {
                let (generation, Ok((_, settings)), remembered) = (c.generation, c.result, c.remembered) else {
                    panic!("not connected")
                };
                assert_eq!(generation, 1);
                assert!(settings.readonly);
                assert_eq!(remembered.favorites, vec!["payments".to_string()]);
            }
            other => panic!("{other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_newest_context_switch_is_adopted() {
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        // `a` is slow: it is asked for first and answers last.
        exec.connector = Arc::new(|context| {
            Box::pin(async move {
                if context == "a" {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                let mut cluster = FakeCluster::new();
                cluster.info.context = context.clone();
                let settings = Settings { readonly: context == "a", ..Settings::default() };
                Ok((Arc::new(cluster) as Arc<dyn Cluster>, settings))
            })
        });
        let start = crate::app::StartView::default();
        let mut app = App::connected(FakeCluster::info(), Settings::default(), Remembered::default(), start);
        exec.run(Effect::SwitchContext("a".into()));
        exec.run(Effect::SwitchContext("b".into()));
        // Everything that comes back in the next few seconds, a's late
        // answer included.
        let _ = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = rx.recv().await {
                exec.handle(&mut app, event);
            }
        })
        .await;
        assert_eq!(app.info.context, "b");
        assert!(!app.settings.readonly);
        assert_eq!(exec.cluster.info().context, "b");
    }

    #[tokio::test]
    async fn an_edit_or_shell_from_before_a_switch_is_dropped_with_the_old_cluster() {
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        exec.connector = Arc::new(|context| {
            Box::pin(async move {
                let mut cluster = FakeCluster::new();
                cluster.info.context = context;
                Ok((Arc::new(cluster) as Arc<dyn Cluster>, Settings::default()))
            })
        });
        let start = crate::app::StartView::default();
        let mut app = App::connected(FakeCluster::info(), Settings::default(), Remembered::default(), start);
        let kind = crate::model::registry::Registry::builtin().lookup("deploy").unwrap().clone();
        let target = ObjectRef { kind, namespace: Some("shop".into()), name: "web".into() };
        exec.run(Effect::SwitchContext("prod".into()));
        let connected = rx.recv().await.unwrap();
        // `e` on dev's table lands in the same batch as prod's answer.
        exec.takeovers.push(Effect::Edit(Box::new(target), None));
        exec.handle(&mut app, connected);
        assert_eq!(exec.cluster.info().context, "prod");
        assert!(exec.takeovers.is_empty(), "{:?}", exec.takeovers);
    }

    #[tokio::test]
    async fn a_readonly_change_is_set_on_the_current_cluster_in_place() {
        let fake = Arc::new(FakeCluster::new());
        let (mut exec, _rx) = executor(fake.clone());
        let cm = crate::model::registry::Registry::builtin().lookup("cm").unwrap().clone();
        exec.run(Effect::SetClusterReadonly(true));
        assert!(matches!(exec.cluster.delete(&cm, Some("shop"), "x", false).await, Err(ClusterError::ReadOnly)));
        exec.run(Effect::SetClusterReadonly(false));
        exec.cluster.delete(&cm, Some("shop"), "x", false).await.unwrap();
        assert_eq!(*fake.readonly_set.lock().unwrap(), [true, false]);
        // The same cluster: nothing was switched.
        assert_eq!(exec.switch_gen, 0);
    }

    #[tokio::test]
    async fn a_reloaded_auto_skin_uses_the_background_found_at_startup() {
        use crate::ui::theme::Palette;
        let (mut exec, _rx) = executor(Arc::new(FakeCluster::new()));
        // What startup found (or dark, if it didn't ask): never asked again.
        exec.dark_background = false;
        assert_eq!(exec.palette(crate::config::Skin::Auto), Palette::light());
        exec.dark_background = true;
        assert_eq!(exec.palette(crate::config::Skin::Auto), Palette::dark());
    }

    const LINE: &str = "AWS credentials expired or missing: error retrieving credentials";

    fn plugin_failure(context: &str) -> crate::cluster::exec::ExecFailure {
        crate::cluster::exec::ExecFailure {
            context: context.into(),
            message: "aws: error retrieving credentials".into(),
            ran: true,
            line: LINE.into(),
            timed_out: false,
        }
    }

    fn line_of(app: &App) -> Option<&str> {
        app.credentials.as_ref().map(|c| c.line.as_str())
    }

    #[tokio::test]
    async fn a_refresh_failure_shows_its_line_once_per_cluster() {
        let cluster = Arc::new(FakeCluster::new());
        let (mut exec, _rx) = executor(cluster.clone());
        let start = crate::app::StartView::default();
        let mut app = App::connected(FakeCluster::info(), Settings::default(), Remembered::default(), start);
        exec.handle(&mut app, AppEvent::Tick(std::time::Instant::now()));
        assert!(app.credentials.is_none());
        *cluster.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
        exec.handle(&mut app, AppEvent::Tick(std::time::Instant::now()));
        assert_eq!(line_of(&app), Some(LINE));
        assert_eq!(app.credentials.as_ref().unwrap().context, "kind-dev");
        // Told once: later ticks don't tell it again.
        app.credentials = None;
        exec.handle(&mut app, AppEvent::Tick(std::time::Instant::now()));
        assert!(app.credentials.is_none());
    }

    #[tokio::test]
    async fn a_failure_that_clears_says_connected_and_a_later_one_is_told_again() {
        let cluster = Arc::new(FakeCluster::new());
        let (mut exec, _rx) = executor(cluster.clone());
        let start = crate::app::StartView::default();
        let mut app = App::connected(FakeCluster::info(), Settings::default(), Remembered::default(), start);
        let tick = || AppEvent::Tick(std::time::Instant::now());
        *cluster.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
        exec.handle(&mut app, tick());
        assert!(app.credentials.is_some());
        // A request got through: the line goes.
        *cluster.exec_failure.lock().unwrap() = None;
        exec.handle(&mut app, tick());
        assert!(app.credentials.is_none());
        assert_eq!(app.flash.as_ref().unwrap().text, "connected to kind-dev");
        // It fails again on the same cluster: told again.
        *cluster.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
        exec.handle(&mut app, tick());
        assert_eq!(line_of(&app), Some(LINE));
    }

    /// A connector whose clusters fail as a lenient connect's do, until
    /// `works` is set; each connect counted in `connects`.
    fn lenient_connector(connects: Arc<std::sync::atomic::AtomicUsize>, works: Arc<AtomicBool>) -> Connector {
        counting_connector(
            connects,
            move || {
                let mut cluster = FakeCluster::new();
                cluster.info.server = "https://127.0.0.1:57049/".into();
                if !works.load(Ordering::SeqCst) {
                    *cluster.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
                }
                Ok((Arc::new(cluster) as Arc<dyn Cluster>, Settings::default()))
            },
            Duration::ZERO,
        )
    }

    /// The app's ticks, `secs` after `t0`, as the event loop delivers them:
    /// the effects they ask for run.
    fn tick_at(exec: &mut Executor, app: &mut App, t0: std::time::Instant, secs: u64) {
        exec.handle(app, AppEvent::Tick(t0 + Duration::from_secs(secs)));
    }

    #[tokio::test]
    async fn a_failing_plugin_is_tried_again_every_10_s_and_connects_by_itself_keeping_the_views() {
        let cluster = Arc::new(FakeCluster::new());
        *cluster.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
        let (mut exec, mut rx) = executor(cluster);
        let (connects, works) = (Arc::new(std::sync::atomic::AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        exec.connector = lenient_connector(connects.clone(), works.clone());
        let mut app = started(&mut exec);
        let views: Vec<ViewId> = app.views.iter().map(|v| v.id()).collect();
        let t0 = std::time::Instant::now();
        // The first tick tells the app (and starts its clock); nothing runs.
        tick_at(&mut exec, &mut app, t0, 0);
        assert_eq!(line_of(&app), Some(LINE));
        // Never sooner than 10 s on the app's clock.
        for secs in 1..10 {
            tick_at(&mut exec, &mut app, t0, secs);
        }
        assert!(next_event(&mut rx).await.is_none());
        assert_eq!(connects.load(Ordering::SeqCst), 0);
        tick_at(&mut exec, &mut app, t0, 10);
        let event = next_event(&mut rx).await.expect("tried again");
        exec.handle(&mut app, event);
        assert_eq!(connects.load(Ordering::SeqCst), 1);
        // Still failing: the line stays, the cluster and the views too.
        assert_eq!(line_of(&app), Some(LINE));
        assert_eq!(exec.cluster.info().server, FakeCluster::info().server);
        for secs in 11..20 {
            tick_at(&mut exec, &mut app, t0, secs);
        }
        assert!(next_event(&mut rx).await.is_none());
        assert_eq!(connects.load(Ordering::SeqCst), 1, "not before 10 s since the last try");
        // It works now: connected by itself, the views kept.
        works.store(true, Ordering::SeqCst);
        tick_at(&mut exec, &mut app, t0, 20);
        let event = next_event(&mut rx).await.expect("tried again");
        exec.handle(&mut app, event);
        assert_eq!(connects.load(Ordering::SeqCst), 2);
        assert!(app.credentials.is_none(), "the line is gone");
        assert_eq!(app.flash.as_ref().unwrap().text, "connected to kind-dev");
        assert_eq!(exec.cluster.info().server, "https://127.0.0.1:57049/");
        assert_eq!(app.views.iter().map(|v| v.id()).collect::<Vec<_>>(), views, "the views stay");
        // Nothing more is tried.
        for secs in 21..45 {
            tick_at(&mut exec, &mut app, t0, secs);
        }
        assert!(next_event(&mut rx).await.is_none());
        assert_eq!(connects.load(Ordering::SeqCst), 2);
    }

    /// Echoes `hi` through the forward on `port`: whether it came back.
    async fn forward_echoes(port: u16) -> bool {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let Ok(mut conn) = tokio::net::TcpStream::connect(("127.0.0.1", port)).await else { return false };
        if conn.write_all(b"hi").await.is_err() {
            return false;
        }
        let mut buf = [0u8; 2];
        matches!(tokio::time::timeout(Duration::from_secs(2), conn.read_exact(&mut buf)).await, Ok(Ok(_)))
            && &buf == b"hi"
    }

    #[tokio::test]
    async fn a_forward_started_before_the_plugin_failed_works_again_once_a_retry_connects() {
        let a = Arc::new(FakeCluster::new());
        let (mut exec, mut rx) = executor(a.clone());
        let (connects, works) = (Arc::new(std::sync::atomic::AtomicUsize::new(0)), Arc::new(AtomicBool::new(true)));
        exec.connector = lenient_connector(connects.clone(), works);
        let mut app = started(&mut exec);
        exec.run(start_forward(0));
        let port = loop {
            if let Some(AppEvent::Forwards(f)) = rx.recv().await {
                break f[0].local;
            }
        };
        assert!(forward_echoes(port).await);
        // The token runs out mid-session: the forward's cluster fails too.
        *a.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
        assert!(!forward_echoes(port).await);
        exec.handle(&mut app, AppEvent::Tick(std::time::Instant::now()));
        // Tried again, and it works: the old cluster's breaker is reset too.
        exec.run(Effect::RetryCredentials { context: "kind-dev".into() });
        let event = next_event(&mut rx).await.expect("tried again");
        exec.handle(&mut app, event);
        assert!(app.credentials.is_none());
        assert_eq!(*a.exec_failure.lock().unwrap(), None);
        assert!(forward_echoes(port).await, "a new connection on the forward works");
    }

    #[tokio::test]
    async fn every_forward_of_the_context_recovers_after_each_retry() {
        let a = Arc::new(FakeCluster::new());
        let (mut exec, mut rx) = executor(a.clone());
        // Each connect hands out a new cluster, kept here to fail it later.
        let made: Arc<Mutex<Vec<Arc<FakeCluster>>>> = Arc::default();
        exec.connector = {
            let made = made.clone();
            Arc::new(move |_| {
                let cluster = Arc::new(FakeCluster::new());
                made.lock().unwrap().push(cluster.clone());
                Box::pin(async move { Ok((cluster as Arc<dyn Cluster>, Settings::default())) })
            })
        };
        let mut app = started(&mut exec);
        exec.run(start_forward(0));
        let port = loop {
            if let Some(AppEvent::Forwards(f)) = rx.recv().await {
                break f[0].local;
            }
        };
        assert!(forward_echoes(port).await);
        for outage in 0..2 {
            // A's own token runs out (and, after the first retry, the
            // cluster in use's too).
            *a.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
            if let Some(current) = made.lock().unwrap().last() {
                *current.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
            }
            assert!(!forward_echoes(port).await, "outage {outage}");
            exec.handle(&mut app, AppEvent::Tick(std::time::Instant::now()));
            exec.run(Effect::RetryCredentials { context: "kind-dev".into() });
            let event = next_event(&mut rx).await.expect("tried again");
            exec.handle(&mut app, event);
            assert_eq!(made.lock().unwrap().len(), outage + 1);
            assert!(forward_echoes(port).await, "A's forward after outage {outage}");
        }
    }

    #[tokio::test]
    async fn a_retry_for_a_context_gone_from_the_kubeconfig_says_so_and_runs_nothing() {
        let cluster = Arc::new(FakeCluster::new());
        *cluster.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
        *cluster.kubeconfig_now.lock().unwrap() = crate::cluster::KubeconfigNow::Gone;
        let (mut exec, mut rx) = executor(cluster);
        let connects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        exec.connector = lenient_connector(connects.clone(), Arc::new(AtomicBool::new(true)));
        let mut app = started(&mut exec);
        for i in 0..3 {
            app.flash = None;
            exec.run(Effect::RetryCredentials { context: "kind-dev".into() });
            let event = next_event(&mut rx).await.expect("told");
            assert!(matches!(event, AppEvent::KubeconfigContextGone { .. }), "{event:?}");
            exec.handle(&mut app, event);
            // Told once.
            assert_eq!(app.flash.is_some(), i == 0, "{:?}", app.flash);
        }
        assert_eq!(connects.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_ctx_to_the_same_context_waits_for_a_retry_in_flight() {
        let cluster = Arc::new(FakeCluster::new());
        *cluster.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
        let (mut exec, mut rx) = executor(cluster);
        let (running, most) =
            (Arc::new(std::sync::atomic::AtomicUsize::new(0)), Arc::new(std::sync::atomic::AtomicUsize::new(0)));
        exec.connector = {
            let (running, most) = (running.clone(), most.clone());
            Arc::new(move |_| {
                let (running, most) = (running.clone(), most.clone());
                Box::pin(async move {
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    running.fetch_sub(1, Ordering::SeqCst);
                    Ok((Arc::new(FakeCluster::new()) as Arc<dyn Cluster>, Settings::default()))
                })
            })
        };
        let _app = started(&mut exec);
        exec.run(Effect::RetryCredentials { context: "kind-dev".into() });
        exec.run(Effect::SwitchContext("kind-dev".into()));
        assert!(next_event(&mut rx).await.is_some());
        assert!(next_event(&mut rx).await.is_some());
        assert_eq!(most.load(Ordering::SeqCst), 1, "never two connects of the context at once");
    }

    /// A plugin that takes a while runs off the runtime's threads: on a
    /// one-thread runtime, timers still fire meanwhile.
    #[tokio::test(flavor = "current_thread")]
    async fn the_kube_connector_runs_the_plugin_off_the_runtime() {
        let dir = std::env::temp_dir().join(format!("k9srs-connector-blocking-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let aws = crate::cluster::exec::tests::script(
            &dir,
            "aws",
            "sleep 1; echo 'error retrieving credentials' >&2; exit 1",
        );
        let path = dir.join("kubeconfig");
        std::fs::write(
            &path,
            format!(
                "apiVersion: v1\nkind: Config\ncurrent-context: eks\ncontexts:\n  - name: eks\n    context: {{ cluster: c, user: u }}\n\
                 clusters:\n  - name: c\n    cluster: {{ server: \"https://127.0.0.1:1\" }}\nusers:\n  - name: u\n    user:\n      exec:\n\
                 \x20       apiVersion: client.authentication.k8s.io/v1beta1\n        command: {}\n",
                aws.display()
            ),
        )
        .unwrap();
        let connector = kube_connector(Arc::default(), Some(path), false);
        let ticks = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let ticker = {
            let ticks = ticks.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    ticks.fetch_add(1, Ordering::SeqCst);
                }
            })
        };
        let (cluster, _) = connector("eks".into()).await.unwrap();
        ticker.abort();
        assert!(cluster.exec_failure().is_some());
        assert!(ticks.load(Ordering::SeqCst) >= 10, "the runtime was blocked: {}", ticks.load(Ordering::SeqCst));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_slow_try_is_never_doubled() {
        let cluster = Arc::new(FakeCluster::new());
        *cluster.exec_failure.lock().unwrap() = Some(plugin_failure("kind-dev"));
        let (mut exec, mut rx) = executor(cluster);
        let connects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        exec.connector = counting_connector(
            connects.clone(),
            || Ok((Arc::new(FakeCluster::new()) as Arc<dyn Cluster>, Settings::default())),
            Duration::from_millis(100),
        );
        let _app = started(&mut exec);
        for _ in 0..3 {
            exec.run(Effect::RetryCredentials { context: "kind-dev".into() });
        }
        assert!(next_event(&mut rx).await.is_some());
        assert!(next_event(&mut rx).await.is_none());
        assert_eq!(connects.load(Ordering::SeqCst), 1);
    }

    /// SIGINT (here sent to this process) quits while the TUI is up, and is
    /// dropped while something else has the terminal.
    #[tokio::test]
    async fn sigint_quits_but_not_during_a_takeover() {
        let sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let taken_over = Arc::new(AtomicBool::new(true));
        let task = tokio::spawn(forward_interrupts(sigint, tx, taken_over.clone()));
        let raise = || unsafe { libc::kill(libc::getpid(), libc::SIGINT) };
        raise();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(rx.try_recv().is_err(), "dropped during a takeover");
        taken_over.store(false, Ordering::SeqCst);
        raise();
        let event = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap();
        assert!(matches!(event, Some(AppEvent::Interrupt)), "{event:?}");
        task.abort();
    }

    /// SIGTERM and SIGHUP quit through the same teardown as SIGINT (which
    /// deletes helper pods), also when nothing has the terminal; the exit
    /// status is the first signal's.
    #[tokio::test]
    async fn sigterm_and_sighup_quit_through_the_teardown() {
        use tokio::signal::unix::{SignalKind, signal};
        let (term, hup) = (signal(SignalKind::terminate()).unwrap(), signal(SignalKind::hangup()).unwrap());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let taken_over = Arc::new(AtomicBool::new(false));
        let ending = Arc::new(AtomicI32::new(0));
        let task =
            tokio::spawn(forward_terminations(term, hup, tx, taken_over, browse::Helpers::default(), ending.clone()));
        for sig in [libc::SIGTERM, libc::SIGHUP] {
            unsafe { libc::kill(libc::getpid(), sig) };
            let event = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap();
            assert!(matches!(event, Some(AppEvent::Interrupt)), "{sig}: {event:?}");
        }
        assert_eq!(ending.load(Ordering::SeqCst), 128 + libc::SIGTERM);
        task.abort();
    }

    /// A pty pair: (master, slave).
    fn pty() -> (libc::c_int, libc::c_int) {
        let (mut master, mut slave) = (-1, -1);
        // SAFETY: two out-params; no name, termios or size asked for.
        let rc = unsafe {
            libc::openpty(&mut master, &mut slave, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut())
        };
        assert_eq!(rc, 0, "openpty: {}", io::Error::last_os_error());
        (master, slave)
    }

    /// A terminal is gone once the other side of its pty closes (a closed
    /// window); until then it's idle, or has input. Waiting never reads.
    #[test]
    fn a_terminal_is_gone_once_its_other_side_closes() {
        let (master, slave) = pty();
        assert_eq!(wait_tty(slave, 0), Tty::Idle);
        // A line: the pty is in canonical mode. SAFETY: writes two bytes
        // from a valid buffer to an open fd.
        assert_eq!(unsafe { libc::write(master, b"q\n".as_ptr().cast(), 2) }, 2);
        assert_eq!(wait_tty(slave, 1000), Tty::Input);
        assert_eq!(wait_tty(slave, 0), Tty::Input, "not read");
        let start = Instant::now();
        // SAFETY: closes an fd this test opened.
        unsafe { libc::close(master) };
        assert_eq!(wait_tty(slave, 1000), Tty::Gone);
        assert!(start.elapsed() < Duration::from_millis(500));
        unsafe { libc::close(slave) };
    }

    /// A revoked terminal (macOS closes a tab so) is gone too.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_revoked_terminal_is_gone() {
        unsafe extern "C" {
            fn revoke(path: *const libc::c_char) -> libc::c_int;
        }
        let (master, slave) = pty();
        // SAFETY: ttyname of an open pty slave; revoke of that path, ours.
        let rc = unsafe { revoke(libc::ttyname(slave)) };
        assert_eq!(rc, 0, "revoke: {}", io::Error::last_os_error());
        assert_eq!(wait_tty(slave, 0), Tty::Gone);
        unsafe {
            libc::close(master);
            libc::close(slave);
        }
    }

    /// Each tick asks whether the terminal is gone (the input thread can
    /// miss it, stuck in crossterm): if so it quits with a hangup's status,
    /// unless a signal came first.
    #[test]
    fn a_tick_quits_once_the_terminal_is_gone() {
        let ending = AtomicI32::new(0);
        assert!(!quit_if_gone(false, &ending));
        assert_eq!(ending.load(Ordering::SeqCst), 0);
        assert!(quit_if_gone(true, &ending));
        assert_eq!(ending.load(Ordering::SeqCst), TERMINAL_GONE);
        let ending = AtomicI32::new(128 + libc::SIGTERM);
        assert!(quit_if_gone(true, &ending));
        assert_eq!(ending.load(Ordering::SeqCst), 128 + libc::SIGTERM, "the first reason is kept");
    }

    /// Stopping a stuck input thread gives up after its bound.
    #[test]
    fn stopping_a_stuck_input_thread_is_bounded() {
        let (release, wait) = std::sync::mpsc::channel::<()>();
        let stuck = InputThread {
            stop: Arc::default(),
            handle: std::thread::spawn(move || {
                let _ = wait.recv();
            }),
        };
        let start = Instant::now();
        stuck.stop();
        let took = start.elapsed();
        assert!((INPUT_STOP_BOUND..INPUT_STOP_BOUND * 3).contains(&took), "{took:?}");
        drop(release);
    }

    /// Writing to a terminal that is gone fails: an error unless stdin's
    /// terminal is gone, which quits with a hangup's status.
    #[test]
    fn a_failed_frame_is_an_error_while_the_terminal_is_there() {
        let ending = AtomicI32::new(0);
        // The tests' stdin isn't a closed terminal.
        if terminal_gone() {
            return;
        }
        assert!(gone_or(io::Error::other("boom"), &ending).is_err());
        assert_eq!(ending.load(Ordering::SeqCst), 0);
    }

    /// An app on `exec`'s cluster with its start views running there.
    fn started(exec: &mut Executor) -> App {
        let start = crate::app::StartView::default();
        let mut app = App::connected(FakeCluster::info(), Settings::default(), Remembered::default(), start);
        for effect in app.start() {
            exec.run(effect);
        }
        app
    }

    async fn next_event(rx: &mut mpsc::UnboundedReceiver<AppEvent>) -> Option<AppEvent> {
        tokio::time::timeout(Duration::from_millis(300), async {
            loop {
                match rx.recv().await {
                    Some(AppEvent::Connected(c)) => return Some(AppEvent::Connected(c)),
                    Some(e @ AppEvent::KubeconfigContextGone { .. }) => return Some(e),
                    Some(_) => continue,
                    None => return None,
                }
            }
        })
        .await
        .ok()
        .flatten()
    }

    #[tokio::test]
    async fn a_moved_cluster_is_reconnected_once_keeping_the_views() {
        let old = Arc::new(FakeCluster::new());
        *old.kubeconfig_now.lock().unwrap() = crate::cluster::KubeconfigNow::Changed(1);
        let (mut exec, mut rx) = executor(old.clone());
        let mut moved = FakeCluster::new();
        moved.info.server = "https://127.0.0.1:57049/".into();
        let moved = Arc::new(moved);
        let connects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        exec.connector = {
            let (moved, connects) = (moved.clone(), connects.clone());
            Arc::new(move |context| {
                assert_eq!(context, "kind-dev");
                connects.fetch_add(1, Ordering::SeqCst);
                let cluster = moved.clone() as Arc<dyn Cluster>;
                Box::pin(async move { Ok((cluster, Settings::default())) })
            })
        };
        let mut app = started(&mut exec);
        let views: Vec<ViewId> = app.views.iter().map(|v| v.id()).collect();
        assert!(views.iter().all(|v| exec.tasks.contains_key(v)));
        let before: Vec<_> = views.iter().map(|v| exec.tasks[v].id()).collect();

        exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
        let event = next_event(&mut rx).await.expect("a reconnect");
        exec.handle(&mut app, event);
        assert_eq!(connects.load(Ordering::SeqCst), 1);
        assert_eq!(exec.cluster.info().server, "https://127.0.0.1:57049/");
        assert_eq!(app.info.server, "https://127.0.0.1:57049/");
        assert_eq!(app.views.iter().map(|v| v.id()).collect::<Vec<_>>(), views);
        // The same views, fed anew from the new cluster.
        let after: Vec<_> = views.iter().map(|v| exec.tasks[v].id()).collect();
        assert!(before.iter().zip(&after).all(|(b, a)| b != a), "{before:?} {after:?}");
        assert_eq!(
            app.flash.as_ref().unwrap().text,
            "kubeconfig changed: reconnected to kind-dev (https://127.0.0.1:57049)"
        );
        // The new cluster's kubeconfig is as connected: no second reconnect.
        exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
        assert!(next_event(&mut rx).await.is_none());
        assert_eq!(connects.load(Ordering::SeqCst), 1);
        assert_eq!(*moved.kubeconfig_reads.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn an_unchanged_kubeconfig_reconnects_nothing_and_a_gone_context_is_told() {
        let cluster = Arc::new(FakeCluster::new());
        let (mut exec, mut rx) = executor(cluster.clone());
        exec.connector = Arc::new(|_| panic!("no connect"));
        let mut app = started(&mut exec);
        for _ in 0..3 {
            exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
            assert!(next_event(&mut rx).await.is_none());
        }
        assert_eq!(*cluster.kubeconfig_reads.lock().unwrap(), 3);
        *cluster.kubeconfig_now.lock().unwrap() = crate::cluster::KubeconfigNow::Gone;
        exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
        let event = next_event(&mut rx).await.expect("told");
        exec.handle(&mut app, event);
        assert_eq!(app.flash.as_ref().unwrap().text, "kind-dev is no longer in the kubeconfig: :ctx to pick another");
        // Another context's ask (from before a switch) reads nothing.
        exec.run(Effect::FollowKubeconfig { context: "kind-old".into() });
        assert!(next_event(&mut rx).await.is_none());
        assert_eq!(*cluster.kubeconfig_reads.lock().unwrap(), 4);
    }

    fn counting_connector(
        connects: Arc<std::sync::atomic::AtomicUsize>,
        result: impl Fn() -> anyhow::Result<(Arc<dyn Cluster>, Settings)> + Send + Sync + 'static,
        delay: Duration,
    ) -> Connector {
        let result = Arc::new(result);
        Arc::new(move |_| {
            connects.fetch_add(1, Ordering::SeqCst);
            let result = result.clone();
            Box::pin(async move {
                tokio::time::sleep(delay).await;
                result()
            })
        })
    }

    #[tokio::test]
    async fn a_failed_reconnect_is_told_once_until_the_kubeconfig_changes_again() {
        let cluster = Arc::new(FakeCluster::new());
        *cluster.kubeconfig_now.lock().unwrap() = crate::cluster::KubeconfigNow::Changed(1);
        let (mut exec, mut rx) = executor(cluster.clone());
        let connects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        exec.connector =
            counting_connector(connects.clone(), || Err(anyhow::anyhow!("tls: bad certificate")), Duration::ZERO);
        let mut app = started(&mut exec);
        exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
        let event = next_event(&mut rx).await.expect("told");
        exec.handle(&mut app, event);
        assert_eq!(
            app.flash.take().unwrap().text,
            "reconnecting to kind-dev as the kubeconfig now has it: tls: bad certificate"
        );
        // The same details: not tried (nor told) again.
        for _ in 0..3 {
            exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
            assert!(next_event(&mut rx).await.is_none());
        }
        assert_eq!(connects.load(Ordering::SeqCst), 1);
        // Changed again: tried again.
        *cluster.kubeconfig_now.lock().unwrap() = crate::cluster::KubeconfigNow::Changed(2);
        exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
        assert!(next_event(&mut rx).await.is_some());
        assert_eq!(connects.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_reconnect_whose_plugin_fails_shows_its_line_and_isnt_tried_for_the_same_details() {
        for lenient in [true, false] {
            let cluster = Arc::new(FakeCluster::new());
            *cluster.kubeconfig_now.lock().unwrap() = crate::cluster::KubeconfigNow::Changed(1);
            let (mut exec, mut rx) = executor(cluster);
            let connects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            exec.connector = match lenient {
                true => lenient_connector(connects.clone(), Arc::new(AtomicBool::new(false))),
                false => counting_connector(
                    connects.clone(),
                    || Err(anyhow::Error::new(plugin_failure("kind-dev")).context("connecting")),
                    Duration::ZERO,
                ),
            };
            let mut app = started(&mut exec);
            exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
            let event = next_event(&mut rx).await.expect("told");
            exec.handle(&mut app, event);
            assert_eq!(line_of(&app), Some(LINE), "lenient: {lenient}");
            assert_eq!(exec.cluster.info().server, FakeCluster::info().server, "not adopted");
            exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
            assert!(next_event(&mut rx).await.is_none());
            assert_eq!(connects.load(Ordering::SeqCst), 1, "the plugin isn't run again for the same details");
        }
    }

    #[tokio::test]
    async fn one_follow_at_a_time() {
        let cluster = Arc::new(FakeCluster::new());
        *cluster.kubeconfig_now.lock().unwrap() = crate::cluster::KubeconfigNow::Changed(1);
        let (mut exec, mut rx) = executor(cluster.clone());
        let connects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        exec.connector = counting_connector(
            connects.clone(),
            || Ok((Arc::new(FakeCluster::new()) as Arc<dyn Cluster>, Settings::default())),
            Duration::from_millis(100),
        );
        let _app = started(&mut exec);
        for _ in 0..3 {
            exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
        }
        assert!(next_event(&mut rx).await.is_some());
        assert!(next_event(&mut rx).await.is_none());
        assert_eq!(*cluster.kubeconfig_reads.lock().unwrap(), 1);
        assert_eq!(connects.load(Ordering::SeqCst), 1);
        // A context switch drops one in flight.
        exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
        exec.stop_all();
        assert!(next_event(&mut rx).await.is_none());
    }

    #[tokio::test]
    async fn a_reconnect_marks_followed_logs_and_leaves_finished_ones() {
        let old = Arc::new(FakeCluster::new());
        *old.kubeconfig_now.lock().unwrap() = crate::cluster::KubeconfigNow::Changed(1);
        let (mut exec, mut rx) = executor(old);
        let mut moved = FakeCluster::new();
        moved.info.server = "https://127.0.0.1:57049/".into();
        let moved = Arc::new(moved);
        exec.connector = {
            let moved = moved.clone();
            Arc::new(move |_| {
                let cluster = moved.clone() as Arc<dyn Cluster>;
                Box::pin(async move { Ok((cluster, Settings::default())) })
            })
        };
        let mut app = started(&mut exec);
        let target = crate::cluster::LogTarget { namespace: "shop".into(), pod: "web".into(), container: None };
        let follow = crate::app::log_opts(false, None);
        let previous = crate::app::log_opts(true, None);
        exec.run(Effect::Logs { view: 900, target: target.clone(), opts: follow });
        exec.run(Effect::Logs { view: 901, target, opts: previous });
        exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
        let event = next_event(&mut rx).await.expect("a reconnect");
        moved.log_calls.lock().unwrap().clear();
        exec.handle(&mut app, event);
        let mut notices = Vec::new();
        while let Ok(Some(e)) = tokio::time::timeout(Duration::from_millis(100), rx.recv()).await {
            if let AppEvent::LogNotice { view, text } = e {
                notices.push((view, text));
            }
        }
        assert_eq!(notices, [(900, "reconnected to https://127.0.0.1:57049".to_owned())]);
        let calls = moved.log_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(calls[0].follow && !calls[0].previous);
    }

    #[tokio::test]
    async fn a_ctx_after_a_follow_wins() {
        let old = Arc::new(FakeCluster::new());
        *old.kubeconfig_now.lock().unwrap() = crate::cluster::KubeconfigNow::Changed(1);
        let (mut exec, mut rx) = executor(old);
        exec.connector = Arc::new(|_| {
            Box::pin(async { Ok((Arc::new(FakeCluster::new()) as Arc<dyn Cluster>, Settings::default())) })
        });
        let mut app = started(&mut exec);
        exec.run(Effect::FollowKubeconfig { context: "kind-dev".into() });
        let follow = next_event(&mut rx).await.expect("a reconnect");
        exec.switch_gen += 1;
        exec.handle(&mut app, follow);
        assert!(app.flash.is_none(), "superseded");
    }

    #[tokio::test]
    async fn a_real_kubeconfig_that_moves_the_server_is_followed() {
        let dir = std::env::temp_dir().join(format!("k9srs-follow-exec-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("kubeconfig");
        let file = |port: u16| {
            format!(
                "apiVersion: v1\nkind: Config\ncurrent-context: dev\ncontexts:\n  - name: dev\n    context: {{ cluster: c, user: u }}\n\
                 clusters:\n  - name: c\n    cluster: {{ server: \"https://127.0.0.1:{port}\" }}\nusers:\n  - name: u\n    user: {{ token: x }}\n"
            )
        };
        std::fs::write(&kubeconfig, file(1)).unwrap();
        let shared: crate::config::SharedConfig = Arc::default();
        let connector = kube_connector(shared, Some(kubeconfig.clone()), false);
        let (cluster, _) = connector("dev".into()).await.unwrap();
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        exec.cluster = cluster;
        exec.connector = connector;
        let start = crate::app::StartView::default();
        let info = exec.cluster.info().clone();
        let mut app = App::connected(info, Settings::default(), Remembered::default(), start);
        app.start();
        app.update(AppEvent::Tick(std::time::Instant::now()));
        // The version fails as the real one does: refused, twice.
        let mut follows = Vec::new();
        for _ in 0..2 {
            let err = exec.cluster.server_version().await.unwrap_err();
            let failed = crate::app::VersionError { message: err.to_string(), unreachable: err.is_unreachable() };
            follows.extend(app.update(AppEvent::ServerVersion(Err(failed))));
        }
        let [follow @ Effect::FollowKubeconfig { .. }] = &follows[..] else { panic!("{follows:?}") };
        // Unchanged: nothing.
        exec.run(follow.clone());
        assert!(next_event(&mut rx).await.is_none());
        std::fs::write(&kubeconfig, file(2)).unwrap();
        let written = std::fs::read(&kubeconfig).unwrap();
        exec.run(follow.clone());
        let event = next_event(&mut rx).await.expect("a reconnect");
        exec.handle(&mut app, event);
        assert_eq!(app.flash.as_ref().unwrap().text, "kubeconfig changed: reconnected to dev (https://127.0.0.1:2)");
        assert_eq!(exec.cluster.info().server, "https://127.0.0.1:2/");
        exec.run(follow.clone());
        assert!(next_event(&mut rx).await.is_none(), "once");
        assert_eq!(std::fs::read(&kubeconfig).unwrap(), written, "only read");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_ctx_connect_whose_plugin_fails_opens_that_context_with_its_line() {
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        exec.connector = Arc::new(|context| {
            Box::pin(async move {
                let mut cluster = FakeCluster::new();
                cluster.info.context = context.clone();
                *cluster.exec_failure.lock().unwrap() = Some(plugin_failure(&context));
                Ok((Arc::new(cluster) as Arc<dyn Cluster>, Settings::default()))
            })
        });
        let start = crate::app::StartView::default();
        let mut app = App::connected(FakeCluster::info(), Settings::default(), Remembered::default(), start);
        exec.run(Effect::SwitchContext("eks".into()));
        let event = rx.recv().await.unwrap();
        exec.handle(&mut app, event);
        assert_eq!(app.info.context, "eks", "the context opens");
        assert_eq!(app.credentials.as_ref().map(|c| (c.context.as_str(), c.line.as_str())), Some(("eks", LINE)));
        // A connector that fails outright (not a lenient one): the switch fails with the line.
        exec.connector = Arc::new(|context| {
            Box::pin(async move { Err(anyhow::Error::new(plugin_failure(&context)).context("connecting")) })
        });
        exec.run(Effect::SwitchContext("kind-dev".into()));
        let event = next_event(&mut rx).await.unwrap();
        exec.handle(&mut app, event);
        assert_eq!(app.flash.as_ref().unwrap().text, format!("switching context: {LINE}"));
    }

    /// The corporate laptop: the kubeconfig's `aws` fails with "error
    /// retrieving credentials". Startup connects anyway, the app opens on
    /// the context with the line, and nothing but the plugin ever runs.
    #[tokio::test]
    async fn startup_with_a_failing_plugin_opens_the_tui_on_its_context_with_the_line() {
        let dir = std::env::temp_dir().join(format!("k9srs-startup-fails-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let body = "echo \"$*\" >> \"$(dirname \"$0\")/runs\"\n\
                    echo 'error retrieving credentials: operation error STS: GetCallerIdentity' >&2; exit 255";
        let aws = crate::cluster::exec::tests::script(&dir, "aws", body);
        let path = dir.join("kubeconfig");
        std::fs::write(
            &path,
            format!(
                "apiVersion: v1\nkind: Config\ncurrent-context: eks\ncontexts:\n  - name: eks\n    context: {{ cluster: c, user: u }}\n\
                 clusters:\n  - name: c\n    cluster: {{ server: \"https://127.0.0.1:1\" }}\nusers:\n  - name: u\n    user:\n      exec:\n\
                 \x20       apiVersion: client.authentication.k8s.io/v1beta1\n        command: {}\n\
                 \x20       args: [eks, get-token, --cluster-name, demo]\n",
                aws.display()
            ),
        )
        .unwrap();
        let opts = crate::cluster::kube::ConnectOpts { kubeconfig: Some(path), ..Default::default() };
        // As main does it.
        let prepared = KubeCluster::prepare(opts).await.unwrap();
        let cluster = prepared.connect_lenient().expect("no error exit");
        let start = crate::app::StartView::default();
        let mut app = App::connected(cluster.info().clone(), Settings::default(), Remembered::default(), start);
        startup_credentials(&mut app, &cluster);
        assert_eq!(app.info.context, "eks");
        let line =
            "AWS credentials expired or missing: error retrieving credentials: operation error STS: GetCallerIdentity";
        assert_eq!(line_of(&app), Some(line));
        let mut term = ratatui::Terminal::new(ratatui::backend::TestBackend::new(120, 12)).unwrap();
        term.draw(|f| ui::draw(f, &mut app)).unwrap();
        let screen = term.backend().to_string();
        assert!(screen.contains(line), "{screen}");
        // `L` does nothing at all.
        let l = crossterm::event::KeyEvent::new(
            crossterm::event::KeyCode::Char('L'),
            crossterm::event::KeyModifiers::SHIFT,
        );
        assert!(app.update(AppEvent::Input(crossterm::event::Event::Key(l))).is_empty());
        assert_eq!(line_of(&app), Some(line));
        let runs = std::fs::read_to_string(dir.join("runs")).unwrap();
        assert_eq!(runs.lines().collect::<Vec<_>>(), ["eks get-token --cluster-name demo"], "the plugin only, once");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `:ctx` reads the kubeconfig again: a temp file that gains a context
    /// between two reads shows it the second time.
    #[tokio::test]
    async fn reading_the_contexts_again_sees_a_context_added_in_between() {
        let dir = std::env::temp_dir().join(format!("k9srs-ctx-reread-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let entry = |n: &str| format!("  - name: {n}\n    context: {{ cluster: {n}, user: {n} }}\n");
        let config = |names: &[&str]| {
            let contexts: String = names.iter().map(|n| entry(n)).collect();
            let clusters: String = names
                .iter()
                .map(|n| format!("  - name: {n}\n    cluster: {{ server: \"https://{n}.example\" }}\n"))
                .collect();
            let users: String = names.iter().map(|n| format!("  - name: {n}\n    user: {{ token: t }}\n")).collect();
            format!("apiVersion: v1\nkind: Config\ncontexts:\n{contexts}clusters:\n{clusters}users:\n{users}")
        };
        let file = dir.join("config");
        std::fs::write(&file, config(&["kind-a"])).unwrap();
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        exec.kubeconfig = Arc::new(KubeconfigSource {
            path: Some(file.clone()),
            env: None,
            home: None,
            kubectl: "kubectl".into(),
            search_path: None,
            timeout: None,
        });
        let mut read = async |exec: &mut Executor| {
            exec.run(Effect::ReadContexts);
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    if let Some(AppEvent::ContextsRead(r)) = rx.recv().await {
                        return r;
                    }
                }
            })
            .await
            .unwrap()
        };
        let names = |r: Result<Vec<crate::cluster::ClusterInfo>, String>| {
            r.unwrap().into_iter().map(|c| c.context).collect::<Vec<_>>()
        };
        assert_eq!(names(read(&mut exec).await), ["kind-a"]);
        std::fs::write(&file, config(&["kind-a", "kind-local-k8s-cluster"])).unwrap();
        assert_eq!(names(read(&mut exec).await), ["kind-a", "kind-local-k8s-cluster"]);
        // Unreadable: the error, for the app to warn about.
        std::fs::remove_file(&file).unwrap();
        assert!(read(&mut exec).await.is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// `ctrl-d` in `:ctx`, through the runtime: the plan read from the temp
    /// kubeconfig, then the delete by a fake `kubectl` first on the PATH
    /// (it records its args and writes the file as kubectl would), then
    /// what remains, pairs and all.
    #[tokio::test]
    async fn a_context_delete_plans_runs_kubectl_and_reads_what_remains() {
        let dir = std::env::temp_dir().join(format!("k9srs-ctx-delete-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let entries = |contexts: &str| {
            format!(
                "apiVersion: v1\nkind: Config\ncurrent-context: kind-local\ncontexts:\n{contexts}\
                 clusters:\n  - name: kind-local\n    cluster: {{ server: \"https://127.0.0.1:6443\" }}\n\
                 \x20 - name: eks-a\n    cluster: {{ server: \"https://a.example\" }}\n\
                 users:\n  - name: kind-local\n    user: {{ token: k }}\n  - name: eks-a\n    user: {{ token: a }}\n"
            )
        };
        let file = dir.join("config");
        std::fs::write(
            &file,
            entries("  - name: kind-local\n    context: { cluster: kind-local, user: kind-local }\n"),
        )
        .unwrap();
        // What the fake kubectl leaves: no context; the clusters and users
        // stay, so both are pairs after.
        std::fs::write(dir.join("after"), entries("")).unwrap();
        let calls = dir.join("calls");
        crate::cluster::exec::tests::script(
            &bin,
            "kubectl",
            &format!("echo \"$*\" >> '{}'; cp '{}' \"$4\"", calls.display(), dir.join("after").display()),
        );
        let (mut exec, mut rx) = executor(Arc::new(FakeCluster::new()));
        exec.kubeconfig = Arc::new(KubeconfigSource {
            path: Some(file.clone()),
            env: None,
            home: None,
            kubectl: "kubectl".into(),
            search_path: Some(std::env::join_paths([bin, "/usr/bin".into(), "/bin".into()]).unwrap()),
            timeout: None,
        });
        exec.run(Effect::PlanContextDelete { name: "kind-local".into() });
        let planned = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Some(AppEvent::ContextDeletePlanned { name, result }) = rx.recv().await {
                    return (name, result);
                }
            }
        })
        .await
        .unwrap();
        let removal = planned.1.unwrap();
        assert_eq!(removal.lines(), ["context kind-local", "cluster kind-local", "user kind-local"]);
        assert!(removal.current);
        exec.run(Effect::DeleteContext(Box::new(removal)));
        let (result, contexts) = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                if let Some(AppEvent::ContextDeleted { result, contexts }) = rx.recv().await {
                    return (result, contexts);
                }
            }
        })
        .await
        .unwrap();
        let done = result.unwrap();
        assert!(
            done.starts_with("deleted context kind-local, cluster kind-local, user kind-local (backup: "),
            "{done}"
        );
        let f = file.display();
        assert_eq!(
            std::fs::read_to_string(&calls).unwrap(),
            format!(
                "config delete-context --kubeconfig {f} -- kind-local\nconfig delete-cluster --kubeconfig {f} -- kind-local\n\
                 config delete-user --kubeconfig {f} -- kind-local\n"
            )
        );
        // What remains: the two clusters with users of their names, as pairs.
        let names: Vec<_> = contexts.unwrap().into_iter().map(|c| (c.context, c.paired)).collect();
        assert_eq!(names, [("kind-local".to_owned(), true), ("eks-a".to_owned(), true)]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn the_connector_reads_the_config_as_it_is_now() {
        let dir = std::env::temp_dir().join(format!("k9srs-connector-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let kubeconfig = dir.join("kubeconfig");
        // Nothing listens on port 1: a write that isn't refused fails fast.
        std::fs::write(
            &kubeconfig,
            "apiVersion: v1\nkind: Config\ncurrent-context: dev\ncontexts:\n  - name: dev\n    context: { cluster: c, user: u }\n\
             clusters:\n  - name: c\n    cluster: { server: \"https://127.0.0.1:1\" }\nusers:\n  - name: u\n    user: { token: x }\n",
        )
        .unwrap();
        let parse = |t: &str| crate::config::parse(t).unwrap().0;
        let shared: crate::config::SharedConfig = Arc::new(std::sync::RwLock::new(parse("readonly = true\n")));
        let connector = kube_connector(shared.clone(), Some(kubeconfig.clone()), false);
        let cm = crate::model::registry::Registry::builtin().lookup("cm").unwrap().clone();

        let (cluster, settings) = connector("dev".into()).await.unwrap();
        assert!(settings.readonly);
        assert!(matches!(cluster.delete(&cm, Some("shop"), "x", false).await, Err(ClusterError::ReadOnly)));

        // A reload: the next :ctx gets the new config, cluster and all.
        *shared.write().unwrap() = parse("readonly = false\n[[context]]\nmatch = \"dev\"\nalias = \"lab\"\n");
        let (cluster, settings) = connector("dev".into()).await.unwrap();
        assert!(!settings.readonly);
        assert_eq!(settings.alias.as_deref(), Some("lab"));
        let res = cluster.delete(&cm, Some("shop"), "x", false).await;
        assert!(!matches!(res, Err(ClusterError::ReadOnly)), "{res:?}");

        // --readonly still wins.
        let flagged = kube_connector(shared, Some(kubeconfig), true);
        assert!(flagged("dev".into()).await.unwrap().1.readonly);
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn app_target() -> ObjectRef {
        let kind = crate::model::registry::ResourceKind {
            group: "argoproj.io".into(),
            version: "v1alpha1".into(),
            kind: "Application".into(),
            plural: "applications".into(),
            singular: "application".into(),
            short_names: Vec::new(),
            namespaced: true,
            verbs: vec!["get".into(), "patch".into()],
        };
        ObjectRef { kind, namespace: Some("argocd".into()), name: "out-of-sync".into() }
    }

    #[tokio::test]
    async fn an_app_action_patches_and_says_what_was_requested() {
        let cluster = FakeCluster::new();
        let patch = serde_json::json!({"metadata": {"annotations": {"argocd.argoproj.io/refresh": "normal"}}});
        let done = app_action(&cluster, &app_target(), AppAction::Refresh, patch.clone()).await;
        assert_eq!(done, Ok("refresh of out-of-sync requested".into()));
        let sent = cluster.patches_merge();
        assert_eq!(sent, [("applications".into(), Some("argocd".into()), "out-of-sync".into(), patch)]);
    }

    /// The Application `app_target` names, at `rv`, its operation `phase`
    /// (an `operation` set while it runs, as Argo CD keeps it).
    fn argo_app(rv: &str, phase: &str) -> DynamicObject {
        let mut obj = serde_json::json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": {"name": "out-of-sync", "namespace": "argocd", "resourceVersion": rv},
            "spec": {}, "status": {"operationState": {"phase": phase}}
        });
        if phase == "Running" {
            obj["operation"] = serde_json::json!({"sync": {}});
        }
        serde_json::from_value(obj).unwrap()
    }

    /// The sync confirmed for `argo_app`: its spec is the same at every version.
    fn sync_patch() -> serde_json::Value {
        argo::app_patch(AppAction::Sync, &argo_app("1", "Succeeded"))
    }

    #[tokio::test]
    async fn a_sync_is_checked_again_and_pinned_to_the_version_it_saw() {
        let cluster = FakeCluster::new();
        cluster.insert("applications", argo_app("7", "Succeeded"));
        let done = app_action(&cluster, &app_target(), AppAction::Sync, sync_patch()).await;
        assert_eq!(done, Ok("sync of out-of-sync requested".into()));
        let sent = cluster.patches_merge();
        let mut want = sync_patch();
        want["metadata"] = serde_json::json!({"resourceVersion": "7"});
        assert_eq!(sent[0].3, want);
    }

    #[tokio::test]
    async fn an_operation_that_started_or_ended_while_the_dialog_was_open_is_refused() {
        // Review Focus 3: nothing is sent.
        let cluster = FakeCluster::new();
        cluster.insert("applications", argo_app("8", "Running"));
        let done = app_action(&cluster, &app_target(), AppAction::Sync, sync_patch()).await;
        assert_eq!(done, Err("an operation is already running on out-of-sync".into()));
        let cluster = FakeCluster::new();
        cluster.insert("applications", argo_app("9", "Succeeded"));
        let terminate = serde_json::json!({"status": {"operationState": {"phase": "Terminating"}}});
        let done = app_action(&cluster, &app_target(), AppAction::Terminate, terminate).await;
        assert_eq!(done, Err("no operation is running on out-of-sync".into()));
        assert!(cluster.patches_merge().is_empty());
    }

    #[tokio::test]
    async fn a_conflict_then_a_running_operation_is_refused() {
        let cluster = FakeCluster::new();
        cluster.insert("applications", argo_app("1", "Succeeded"));
        // Someone started a sync between the GET and the patch.
        cluster.conflict_next(Some(argo_app("2", "Running")));
        let done = app_action(&cluster, &app_target(), AppAction::Sync, sync_patch()).await;
        assert_eq!(done, Err("an operation is already running on out-of-sync".into()));
        assert!(cluster.patches_merge().is_empty());
    }

    #[tokio::test]
    async fn a_conflict_with_nothing_running_is_retried_once() {
        let cluster = FakeCluster::new();
        cluster.insert("applications", argo_app("1", "Succeeded"));
        cluster.conflict_next(Some(argo_app("2", "Succeeded")));
        let done = app_action(&cluster, &app_target(), AppAction::Sync, sync_patch()).await;
        assert_eq!(done, Ok("sync of out-of-sync requested".into()));
        let sent = cluster.patches_merge();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].3["metadata"]["resourceVersion"], "2", "the version seen again");
        // Twice: given up, and a sync's conflict says why.
        let cluster = FakeCluster::new();
        cluster.insert("applications", argo_app("1", "Succeeded"));
        cluster.conflict_next(None);
        cluster.conflict_next(None);
        let done = app_action(&cluster, &app_target(), AppAction::Sync, sync_patch()).await;
        assert_eq!(done, Err("out-of-sync kept changing; try again".into()));
        assert!(argo::is_refusal(done.as_ref().unwrap_err()), "flashed as a warning");
        assert!(cluster.patches_merge().is_empty());
    }

    #[tokio::test]
    async fn a_sync_whose_app_changed_since_it_was_confirmed_is_refused() {
        // The target revision was bumped while the dialog was open: the
        // sync confirmed is not the one the app would get now.
        let cluster = FakeCluster::new();
        let mut bumped = argo_app("2", "Succeeded");
        bumped.data["spec"] =
            serde_json::json!({"source": {"repoURL": "https://example.com/r.git", "targetRevision": "v2"}});
        cluster.insert("applications", bumped);
        let done = app_action(&cluster, &app_target(), AppAction::Sync, sync_patch()).await;
        assert_eq!(done, Err("out-of-sync changed since you confirmed; try again".into()));
        assert!(argo::is_refusal(done.as_ref().unwrap_err()), "flashed as a warning");
        assert!(cluster.patches_merge().is_empty());
    }

    #[tokio::test]
    async fn a_stale_version_is_a_conflict_in_the_fake_too() {
        let cluster = FakeCluster::new();
        cluster.insert("applications", argo_app("5", "Succeeded"));
        let kind = app_target().kind;
        let stale = serde_json::json!({"metadata": {"resourceVersion": "4"}});
        let r = cluster.patch_merge(&kind, Some("argocd"), "out-of-sync", stale).await;
        assert!(matches!(r, Err(ClusterError::Conflict(_))), "{r:?}");
    }

    #[tokio::test]
    async fn a_refresh_is_not_checked() {
        let cluster = FakeCluster::new();
        cluster.insert("applications", argo_app("3", "Running"));
        let patch = serde_json::json!({"metadata": {"annotations": {"argocd.argoproj.io/refresh": "hard"}}});
        let done = app_action(&cluster, &app_target(), AppAction::HardRefresh, patch.clone()).await;
        assert_eq!(done, Ok("hard refresh of out-of-sync requested".into()));
        assert_eq!(cluster.patches_merge()[0].3, patch, "no version pinned");
    }

    #[tokio::test]
    async fn a_refresh_is_waited_for_until_argo_takes_the_annotation_off() {
        let cluster = FakeCluster::new();
        cluster.insert("applications", argo_app("3", "Succeeded"));
        let fast = Duration::from_millis(10);
        assert!(refreshed(&cluster, &app_target(), fast, fast * 5).await, "no annotation: done");
        let patch = serde_json::json!({"metadata": {"annotations": {"argocd.argoproj.io/refresh": "normal"}}});
        cluster.patch_merge(&app_target().kind, Some("argocd"), "out-of-sync", patch).await.unwrap();
        assert!(!refreshed(&cluster, &app_target(), fast, fast * 5).await, "still there: given up");
    }

    fn rollout_target() -> ObjectRef {
        let mut kind = app_target().kind;
        (kind.kind, kind.plural, kind.singular) = ("Rollout".into(), "rollouts".into(), "rollout".into());
        ObjectRef { kind, namespace: Some("default".into()), name: "canary-demo".into() }
    }

    /// `canary-demo` at `rv`, paused at step 1/8 (20%) of an update.
    fn canary_demo(rv: &str) -> DynamicObject {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
            "metadata": {"name": "canary-demo", "namespace": "default", "resourceVersion": rv},
            "spec": {"replicas": 5, "strategy": {"canary": {"steps": [
                {"setWeight": 20}, {"pause": {}}, {"setWeight": 40}, {"pause": {"duration": 10}},
                {"setWeight": 60}, {"pause": {"duration": 10}}, {"setWeight": 80}, {"pause": {"duration": 10}}]}}},
            "status": {"currentPodHash": "6c5d4b8f9", "stableRS": "7bf84f9696", "currentStepIndex": 1,
                "phase": "Paused", "controllerPause": true,
                "pauseConditions": [{"reason": "CanaryPauseStep", "startTime": "2026-12-11T09:00:00Z"}]}
        }))
        .unwrap()
    }

    fn paused_by_hand(mut r: DynamicObject) -> DynamicObject {
        r.data["spec"]["paused"] = serde_json::json!(true);
        r
    }

    /// What the dialog asked about `canary-demo` as first fetched.
    fn asked(action: RolloutAction) -> String {
        argo::rollout_confirm(action, &canary_demo("1"))
    }

    fn pinned(mut body: serde_json::Value, rv: &str) -> serde_json::Value {
        body["metadata"] = serde_json::json!({"resourceVersion": rv});
        body
    }

    #[tokio::test]
    async fn each_rollout_action_patches_its_status_pinned_to_the_version_checked() {
        for (action, body, done) in [
            (RolloutAction::Promote, serde_json::json!({"pauseConditions": null}), "promote of canary-demo requested"),
            (
                RolloutAction::PromoteFull,
                serde_json::json!({"promoteFull": true}),
                "full promote of canary-demo requested",
            ),
            (RolloutAction::Abort, serde_json::json!({"abort": true}), "abort of canary-demo requested"),
        ] {
            let cluster = FakeCluster::new();
            cluster.insert("rollouts", canary_demo("7"));
            let got = rollout_action(&cluster, &rollout_target(), action, &asked(action)).await;
            assert_eq!(got, Ok(done.into()));
            let sent = cluster.patches_status();
            let want = pinned(serde_json::json!({ "status": body }), "7");
            assert_eq!(sent, [("rollouts".into(), Some("default".into()), "canary-demo".into(), want)]);
            assert!(cluster.patches_merge().is_empty(), "nothing to the spec");
        }
        let cluster = FakeCluster::new();
        let mut aborted = canary_demo("8");
        aborted.data["status"]["abort"] = serde_json::json!(true);
        cluster.insert("rollouts", aborted.clone());
        let retry = argo::rollout_confirm(RolloutAction::Retry, &aborted);
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::Retry, &retry).await;
        assert_eq!(got, Ok("retry of canary-demo requested".into()));
        assert_eq!(cluster.patches_status()[0].3, pinned(serde_json::json!({"status": {"abort": false}}), "8"));
    }

    #[tokio::test]
    async fn a_rollout_that_moved_on_while_the_dialog_was_open_is_refused_and_nothing_sent() {
        // Review Focus 1: resumed (and finished) meanwhile.
        let cluster = FakeCluster::new();
        let mut done = canary_demo("2");
        done.data["status"]["stableRS"] = serde_json::json!("6c5d4b8f9");
        done.data["status"]["pauseConditions"] = serde_json::json!([]);
        cluster.insert("rollouts", done);
        for action in [RolloutAction::Promote, RolloutAction::PromoteFull, RolloutAction::Abort] {
            let got = rollout_action(&cluster, &rollout_target(), action, &asked(action)).await;
            let why = got.unwrap_err();
            assert!(argo::is_refusal(&why), "{why}");
        }
        // Aborted meanwhile.
        let cluster = FakeCluster::new();
        let mut aborted = canary_demo("2");
        aborted.data["status"]["abort"] = serde_json::json!(true);
        cluster.insert("rollouts", aborted);
        let got =
            rollout_action(&cluster, &rollout_target(), RolloutAction::Promote, &asked(RolloutAction::Promote)).await;
        assert_eq!(got, Err("canary-demo is aborted; retry it first".into()));
        // Paused again, at a later step than the one confirmed.
        let cluster = FakeCluster::new();
        let mut later = canary_demo("3");
        later.data["status"]["currentStepIndex"] = serde_json::json!(3);
        cluster.insert("rollouts", later);
        let got =
            rollout_action(&cluster, &rollout_target(), RolloutAction::Promote, &asked(RolloutAction::Promote)).await;
        assert_eq!(got, Err("canary-demo changed since you confirmed; try again".into()));
        assert!(cluster.patches_status().is_empty() && cluster.patches_merge().is_empty());
    }

    #[tokio::test]
    async fn a_rollout_conflict_reads_checks_and_pins_again_three_attempts_in_all() {
        // Review Focus 2: the controller rewrites status between the GET and the patch.
        let cluster = FakeCluster::new();
        cluster.insert("rollouts", canary_demo("1"));
        cluster.conflict_next(Some(canary_demo("2")));
        cluster.conflict_next(Some(canary_demo("3")));
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::Abort, &asked(RolloutAction::Abort)).await;
        assert_eq!(got, Ok("abort of canary-demo requested".into()));
        let sent = cluster.patches_status();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].3["metadata"]["resourceVersion"], "3", "the version seen last");
        // A third: given up, never sent unpinned.
        let cluster = FakeCluster::new();
        cluster.insert("rollouts", canary_demo("1"));
        (0..3).for_each(|_| cluster.conflict_next(None));
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::Abort, &asked(RolloutAction::Abort)).await;
        assert_eq!(got, Err("canary-demo kept changing; try again".into()));
        assert!(argo::is_refusal(got.as_ref().unwrap_err()), "flashed as a warning");
        assert!(cluster.patches_status().is_empty());
        // A conflict whose new state refuses the action: refused.
        let cluster = FakeCluster::new();
        cluster.insert("rollouts", canary_demo("1"));
        let mut aborted = canary_demo("2");
        aborted.data["status"]["abort"] = serde_json::json!(true);
        cluster.conflict_next(Some(aborted));
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::Abort, &asked(RolloutAction::Abort)).await;
        assert_eq!(got, Err("canary-demo is already aborted".into()));
        assert!(cluster.patches_status().is_empty());
    }

    #[tokio::test]
    async fn a_canary_paused_by_hand_and_at_a_step_is_resumed_then_its_step_cleared() {
        // Review Focus 3: two patches, in order, each read and pinned on its own
        // (the fake, as a server, moves the version on with each write).
        let cluster = FakeCluster::new();
        cluster.insert("rollouts", paused_by_hand(canary_demo("1")));
        let asked = argo::rollout_confirm(RolloutAction::Promote, &paused_by_hand(canary_demo("1")));
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::Promote, &asked).await;
        assert_eq!(got, Ok("promote of canary-demo requested".into()));
        let spec = cluster.patches_merge();
        assert_eq!(spec.len(), 1);
        assert_eq!(spec[0].3, pinned(serde_json::json!({"spec": {"paused": false}}), "1"));
        let status = cluster.patches_status();
        assert_eq!(status.len(), 1);
        assert_eq!(status[0].3, pinned(serde_json::json!({"status": {"pauseConditions": null}}), "2"));
        // A full promote the same way.
        let cluster = FakeCluster::new();
        cluster.insert("rollouts", paused_by_hand(canary_demo("5")));
        let asked = argo::rollout_confirm(RolloutAction::PromoteFull, &paused_by_hand(canary_demo("5")));
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::PromoteFull, &asked).await;
        assert_eq!(got, Ok("full promote of canary-demo requested".into()));
        assert_eq!(cluster.patches_merge()[0].3, pinned(serde_json::json!({"spec": {"paused": false}}), "5"));
        assert_eq!(cluster.patches_status()[0].3, pinned(serde_json::json!({"status": {"promoteFull": true}}), "6"));
    }

    #[tokio::test]
    async fn a_status_patch_failing_after_the_resume_says_what_was_done() {
        for (action, text) in [
            (RolloutAction::Promote, "canary-demo resumed, but its pause step wasn't cleared: "),
            (RolloutAction::PromoteFull, "canary-demo resumed, but its full promote wasn't requested: "),
        ] {
            let mut cluster = FakeCluster::new();
            cluster.status_forbidden = Some(FORBIDDEN.into());
            cluster.insert("rollouts", paused_by_hand(canary_demo("1")));
            let asked = argo::rollout_confirm(action, &paused_by_hand(canary_demo("1")));
            let got = rollout_action(&cluster, &rollout_target(), action, &asked).await;
            assert_eq!(got, Err(format!("{text}{FORBIDDEN}")));
            assert_eq!(cluster.patches_merge().len(), 1, "resumed");
            assert!(cluster.patches_status().is_empty());
        }
    }

    #[tokio::test]
    async fn a_timeout_after_the_resume_says_what_was_done() {
        let mut cluster = FakeCluster::new();
        cluster.status_hanging = true;
        cluster.insert("rollouts", paused_by_hand(canary_demo("1")));
        let asked = argo::rollout_confirm(RolloutAction::Promote, &paused_by_hand(canary_demo("1")));
        let limit = Duration::from_millis(50);
        let got = rollout_action_within(&cluster, &rollout_target(), RolloutAction::Promote, &asked, limit).await;
        assert_eq!(got, Err("canary-demo resumed, but its pause step wasn't cleared: timed out".into()));
        assert_eq!(cluster.patches_merge().len(), 1, "resumed");
        // Before any change: just timed out.
        let mut cluster = FakeCluster::new();
        cluster.status_hanging = true;
        cluster.insert("rollouts", canary_demo("1"));
        let abort = argo::rollout_confirm(RolloutAction::Abort, &canary_demo("1"));
        let got = rollout_action_within(&cluster, &rollout_target(), RolloutAction::Abort, &abort, limit).await;
        assert_eq!(got, Err("timed out".into()));
    }

    #[tokio::test]
    async fn a_pause_that_changed_after_the_resume_is_not_cleared() {
        // Moved on to another step between the resume and the status patch.
        let cluster = FakeCluster::new();
        cluster.insert("rollouts", paused_by_hand(canary_demo("1")));
        let mut later = canary_demo("9");
        later.data["status"]["currentStepIndex"] = serde_json::json!(3);
        cluster.after_next_patch(later);
        let asked = argo::rollout_confirm(RolloutAction::Promote, &paused_by_hand(canary_demo("1")));
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::Promote, &asked).await;
        assert_eq!(
            got,
            Err("canary-demo resumed, but its pause step wasn't cleared: canary-demo changed since you confirmed; try again"
                .into())
        );
        assert_eq!(cluster.patches_merge().len(), 1);
        assert!(cluster.patches_status().is_empty());
        // Paused for another reason now.
        let cluster = FakeCluster::new();
        cluster.insert("rollouts", paused_by_hand(canary_demo("1")));
        let mut other = canary_demo("9");
        other.data["status"]["pauseConditions"] =
            serde_json::json!([{"reason": "InconclusiveAnalysisRun", "startTime": "2026-12-11T09:01:00Z"}]);
        cluster.after_next_patch(other);
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::Promote, &asked).await;
        assert!(got.unwrap_err().ends_with("changed since you confirmed; try again"));
        assert!(cluster.patches_status().is_empty());
    }

    #[tokio::test]
    async fn a_rollout_read_without_a_resource_version_is_never_patched() {
        let cluster = FakeCluster::new();
        let mut unversioned = canary_demo("1");
        unversioned.metadata.resource_version = None;
        cluster.insert("rollouts", unversioned);
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::Abort, &asked(RolloutAction::Abort)).await;
        assert_eq!(got, Err("canary-demo was read without a resourceVersion; nothing sent".into()));
        assert!(cluster.patches_status().is_empty() && cluster.patches_merge().is_empty());
    }

    const FORBIDDEN: &str = "rollouts.argoproj.io \"canary-demo\" is forbidden: User \"dev\" cannot patch resource \"rollouts/status\" in API group \"argoproj.io\" in the namespace \"default\"";

    #[tokio::test]
    async fn a_forbidden_rollout_patch_gives_the_servers_message_as_a_warning_and_no_retry() {
        let mut cluster = FakeCluster::new();
        cluster.status_forbidden = Some(FORBIDDEN.into());
        cluster.insert("rollouts", canary_demo("1"));
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::Abort, &asked(RolloutAction::Abort)).await;
        assert_eq!(got, Err(FORBIDDEN.into()));
        assert!(argo::is_refusal(got.as_ref().unwrap_err()), "flashed as a warning");
        assert!(cluster.patches_status().is_empty());
    }

    #[tokio::test]
    async fn read_only_refuses_a_rollout_action_at_the_cluster_too() {
        let cluster = FakeCluster::new();
        cluster.insert("rollouts", canary_demo("1"));
        cluster.set_readonly(true);
        let got = rollout_action(&cluster, &rollout_target(), RolloutAction::Abort, &asked(RolloutAction::Abort)).await;
        assert!(got.unwrap_err().contains("read-only"));
        assert!(cluster.patches_status().is_empty());
    }

    #[tokio::test]
    async fn read_only_refuses_an_app_action_at_the_cluster_too() {
        let cluster = FakeCluster::new();
        cluster.insert("applications", argo_app("1", "Succeeded"));
        cluster.set_readonly(true);
        let done = app_action(&cluster, &app_target(), AppAction::Sync, sync_patch()).await;
        assert!(done.unwrap_err().contains("read-only"));
        assert!(cluster.patches_merge().is_empty());
    }

    #[test]
    fn a_copys_note_follows_what_was_copied() {
        assert_eq!(
            format!("copied 15.3.2{}", noted(Some("no web link for a Helm chart"))),
            "copied 15.3.2 (no web link for a Helm chart)"
        );
        assert_eq!(noted(None), "");
    }

    fn web_lookup() -> crate::app::ManagedLookup {
        let target = ObjectRef {
            kind: crate::model::registry::Registry::builtin().lookup("deploy").unwrap().clone(),
            namespace: Some("shop".into()),
            name: "web".into(),
        };
        crate::app::ManagedLookup { apps_kind: app_target().kind, tracked: "guestbook".into(), target }
    }

    #[tokio::test]
    async fn a_dialog_learns_which_argo_cd_app_manages_its_object() {
        let cluster = FakeCluster::new();
        cluster.insert(
            "applications",
            serde_json::from_value(serde_json::json!({
                "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
                "metadata": {"name": "guestbook", "namespace": "argocd"},
                "spec": {"syncPolicy": {"automated": {"selfHeal": true}}},
                "status": {"resources": [{"group": "apps", "kind": "Deployment", "namespace": "shop", "name": "web"}]}
            }))
            .unwrap(),
        );
        let m = managed_before_dialog(&cluster, Some(&web_lookup())).await.expect("managed");
        assert_eq!((m.app.name.as_str(), m.self_heal), ("guestbook", true));
        assert_eq!(managed_before_dialog(&cluster, None).await, None);
    }

    /// Review focus 3: Argo CD forbidden or slow, the dialog opens without the line, in at most a second.
    #[tokio::test(start_paused = true)]
    async fn a_lookup_that_fails_or_takes_over_a_second_finds_nothing() {
        let mut cluster = FakeCluster::new();
        cluster.list_failing = vec!["applications".into()];
        assert_eq!(managed_before_dialog(&cluster, Some(&web_lookup())).await, None);
        cluster.list_failing.clear();
        cluster.list_hanging = vec!["applications".into()];
        let start = tokio::time::Instant::now();
        assert_eq!(managed_before_dialog(&cluster, Some(&web_lookup())).await, None);
        assert_eq!(start.elapsed(), Duration::from_secs(1));
    }

    fn can_i_table(text: Option<AppEvent>) -> String {
        match text {
            Some(AppEvent::Text { text, .. }) => text.expect("a table"),
            other => panic!("expected Text, got {other:?}"),
        }
    }

    /// Review focus 4: a review is not a change, so `--readonly` still answers it, and a failing one is `unknown`.
    #[tokio::test(start_paused = true)]
    async fn can_i_asks_every_check_read_only_and_shows_a_failure_as_unknown() {
        let mut cluster = FakeCluster::new();
        cluster.access_denied = vec!["delete pods".into()];
        cluster.access_failing = vec!["create pods/exec".into()];
        let cluster = Arc::new(cluster);
        cluster.set_readonly(true);
        let (mut exec, mut rx) = executor(cluster.clone());
        let checks = crate::model::access::checks(&pods_kind(), Some("shop"));
        let n = checks.len();
        exec.run(Effect::CanI { view: 7, checks });
        let text = can_i_table(rx.recv().await);
        let line = |verb: &str, res: &str| {
            text.lines()
                .find(|l| l.starts_with(verb) && l.split_whitespace().nth(1) == Some(res))
                .unwrap_or_default()
                .to_owned()
        };
        assert!(line("get", "pods").contains("yes"), "{text}");
        assert!(line("delete", "pods").contains("no"), "{text}");
        assert!(line("create", "pods/exec").contains("unknown"), "{text}");
        assert_eq!(cluster.access_asked.lock().unwrap().len(), n);
        assert!(cluster.changes.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_review_that_never_answers_is_unknown_after_two_seconds() {
        let mut cluster = FakeCluster::new();
        cluster.access_hanging = vec!["watch pods".into()];
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        let start = tokio::time::Instant::now();
        exec.run(Effect::CanI { view: 7, checks: crate::model::access::checks(&pods_kind(), None) });
        let text = can_i_table(rx.recv().await);
        assert_eq!(start.elapsed(), Duration::from_secs(2));
        assert!(
            text.lines().any(|l| l.starts_with("watch") && l.contains("unknown") && l.contains("timed out")),
            "{text}"
        );
        assert!(text.lines().any(|l| l.starts_with("get") && l.contains("yes")), "{text}");
    }

    #[tokio::test(start_paused = true)]
    async fn can_i_one_liner_says_yes_no_or_why_not() {
        let mut cluster = FakeCluster::new();
        cluster.access_denied = vec!["delete pods".into()];
        cluster.access_failing = vec!["create pods".into()];
        let (mut exec, mut rx) = executor(Arc::new(cluster));
        let ask = |verb: &str| Effect::CanIAsk {
            check: crate::model::access::checks(&pods_kind(), Some("shop"))
                .into_iter()
                .find(|c| c.verb == verb)
                .unwrap(),
            what: "pods in shop".into(),
        };
        let mut said = Vec::new();
        for verb in ["get", "delete", "create"] {
            exec.run(ask(verb));
            match rx.recv().await {
                Some(AppEvent::CanIAnswer { text, level, .. }) => said.push((text, level)),
                other => panic!("{other:?}"),
            }
        }
        assert_eq!(said[0], ("yes: you can get pods in shop".into(), FlashLevel::Info));
        assert_eq!(said[1], ("no: you can't delete pods in shop".into(), FlashLevel::Warn));
        assert_eq!(said[2].1, FlashLevel::Error);
        assert!(said[2].0.starts_with("can-i create pods in shop: "), "{}", said[2].0);
    }
}
