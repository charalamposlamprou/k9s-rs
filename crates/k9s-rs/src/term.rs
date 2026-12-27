//! The terminal loop: keys from an input thread, cluster events from the
//! runner, a one-second tick; one frame drawn per batch of events. Ends on
//! quit, on a signal, or when the terminal goes away. A shell borrows the
//! terminal until it ends.

use std::collections::HashMap;
use std::io::Write;
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use app::{App, Effect, Event};
use crossterm::event::Event as TermEvent;
use ratatui::DefaultTerminal;
use runtime::Runner;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc::{self, UnboundedReceiver, UnboundedSender};
use ui::Theme;

use crate::reload::Reload;
use crate::{clipboard, keymap};

/// Why the loop should stop without a key: a signal or a dead terminal.
#[derive(Debug)]
pub struct Stop(pub String);

/// How the input thread reads: parsed keys for the UI, or raw bytes for a
/// shell.
const KEYS: u8 = 0;
const RAW: u8 = 1;
/// An editor has the terminal: read nothing.
const PAUSED: u8 = 2;

/// How long the input thread waits before looking at its mode again.
const INPUT_POLL: Duration = Duration::from_millis(50);

struct Input {
    /// The mode asked for.
    mode: Arc<AtomicU8>,
    /// The mode the thread is reading in, once it has seen the request.
    current: Arc<AtomicU8>,
    raw: UnboundedReceiver<Vec<u8>>,
}

impl Input {
    /// Switches mode and waits until the thread reads that way, so no byte
    /// meant for a shell is taken as a key (or the other way round).
    async fn switch(&self, mode: u8) {
        self.mode.store(mode, Ordering::SeqCst);
        for _ in 0..40 {
            if self.current.load(Ordering::SeqCst) == mode {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        tracing::warn!("input thread did not switch to mode {mode}");
    }
}

/// The state file and what it holds.
type State = (Option<std::path::PathBuf>, std::collections::HashMap<String, app::Remembered>);

struct Term<'t> {
    terminal: &'t mut DefaultTerminal,
    state: State,
    app: App,
    runner: Runner,
    input: Input,
    stop: UnboundedReceiver<Stop>,
    quit: bool,
}

pub async fn run(
    terminal: &mut DefaultTerminal,
    app: App,
    runner: Runner,
    first: Vec<Effect>,
    (events_tx, mut events): (UnboundedSender<Event>, UnboundedReceiver<Event>),
    (mut themes, mut reload): (HashMap<String, Theme>, Option<Reload>),
    state: State,
) -> Result<()> {
    let (stop_tx, stop) = mpsc::unbounded_channel::<Stop>();
    let input = spawn_input(events_tx, stop_tx.clone());
    spawn_signals(stop_tx);

    let size = terminal.size()?;
    let mut term = Term { terminal, state, app, runner, input, stop, quit: false };
    term.apply(Event::Resize { width: size.width, height: size.height }).await;
    for effect in first {
        term.quit |= !term.runner.run(effect);
    }
    let mut ticker = tokio::time::interval(Duration::from_secs(1));
    // After a shell or an editor held the loop, one tick, not a burst of
    // the missed ones (which would expire the flash saying how it went).
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    while !term.quit {
        let theme = themes.get(term.app.skin()).copied().unwrap_or_default();
        if let Err(e) = term.terminal.draw(|f| ui::draw(f, &term.app, &theme)) {
            tracing::info!("terminal gone while drawing: {e}");
            break;
        }
        tokio::select! {
            Some(event) = events.recv() => {
                term.apply_with_rules(event, &mut reload).await;
                // Take everything already waiting before the next frame.
                while let Ok(event) = events.try_recv() {
                    term.apply_with_rules(event, &mut reload).await;
                }
            }
            Some(text) = async { reload.as_mut()?.changes.recv().await }, if reload.is_some() => {
                let Some(reload) = &mut reload else { continue };
                let settings = reload.settings(text).map(|(settings, new)| {
                    themes = new;
                    Box::new(settings)
                });
                match &settings {
                    Ok(_) => tracing::info!("config reloaded"),
                    Err(e) => tracing::warn!("config not reloaded: {e}"),
                }
                term.apply(Event::Config(settings)).await;
            }
            _ = ticker.tick() => term.apply(Event::Tick { now: now() }).await,
            Some(Stop(why)) = term.stop.recv() => {
                tracing::info!("stopping: {why}");
                break;
            }
        }
    }
    Ok(())
}

impl Term<'_> {
    /// Contexts the config hasn't seen come with what it says of them, first:
    /// one that is read-only must never be taken as writable.
    async fn apply_with_rules(&mut self, event: Event, reload: &mut Option<Reload>) {
        if let (Event::Contexts(Ok(all)), Some(reload)) = (&event, reload) {
            let names = all.iter().map(|c| c.name.clone()).collect();
            if let Some(rules) = reload.with_contexts(names) {
                self.apply(Event::ContextRules(Box::new(rules))).await;
            }
        }
        self.apply(event).await;
    }

    /// Runs one event through the app and carries out what it asks.
    async fn apply(&mut self, event: Event) {
        if let Event::Discovered(Ok(kinds)) = &event
            && !self.app.info.context.is_empty()
            && let Some(dir) = crate::cache::dir()
        {
            crate::cache::save(&crate::cache::path(&dir, &self.app.info.context), kinds);
        }
        let mut effects = self.app.update(event);
        self.runner.permit(&self.app);
        while !effects.is_empty() {
            let mut more = Vec::new();
            for effect in effects {
                // The terminal is ours: copying and shells happen here, not
                // in the runner.
                let done = match effect {
                    Effect::Copy(text) => clipboard::copy(&text).err().map(Err),
                    Effect::Remember { context, state } => {
                        self.state.1.insert(context, state);
                        if let Some(path) = &self.state.0
                            && let Err(e) = crate::state::save(path, &self.state.1)
                        {
                            tracing::warn!("saving {}: {e}", path.display());
                        }
                        None
                    }
                    Effect::Shell { namespace, pod, container } => {
                        Some(self.shell(&namespace, &pod, &container).await)
                    }
                    Effect::Edit { object } => Some(self.edit(&object).await),
                    Effect::EditConfig { path } => Some(self.edit_config(&path).await),
                    Effect::Browse { namespace, pvc } => Some(self.browse(&namespace, &pvc).await),
                    effect => {
                        self.quit |= !self.runner.run(effect);
                        None
                    }
                };
                if let Some(result) = done {
                    more.extend(self.app.update(Event::Done(0, result)));
                    self.runner.permit(&self.app);
                }
            }
            effects = more;
        }
    }

    /// Gives the terminal to a shell in the container until it ends.
    async fn shell(
        &mut self,
        namespace: &str,
        pod: &str,
        container: &str,
    ) -> Result<String, String> {
        let mut out = std::io::stdout();
        let _ = crossterm::execute!(
            out,
            crossterm::terminal::LeaveAlternateScreen,
            crossterm::cursor::Show
        );
        let _ = write!(
            out,
            "\r\nk9s-rs: shell in {namespace}/{pod}:{container}; exit to come back\r\n"
        );
        let _ = out.flush();
        let result = match self.runner.cluster().shell(namespace, pod, container).await {
            Ok(session) => self.pump(session).await,
            Err(e) => Err(format!("shell failed: {}", cluster::said(&e))),
        };
        let _ = crossterm::execute!(
            out,
            crossterm::terminal::EnterAlternateScreen,
            crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
            crossterm::cursor::Hide
        );
        // ratatui still holds the last frame and would draw only what
        // changed. Terminal::clear asks the terminal for the cursor position,
        // whose answer our input thread would take as keys; drawing a blank
        // frame instead makes the next frame draw in full.
        let _ = self.terminal.draw(|f| f.render_widget(ratatui::widgets::Clear, f.area()));
        result.map(|()| format!("Shell in {pod} ended"))
    }

    /// `b` on a pvc: a helper pod with the claim read-only, a shell in it,
    /// and the pod deleted afterwards whatever happened.
    async fn browse(&mut self, namespace: &str, pvc: &str) -> Result<String, String> {
        let mut out = std::io::stdout();
        self.leave_terminal(false);
        let _ =
            write!(out, "\r\nk9s-rs: starting a helper pod with {namespace}/{pvc} at /data...\r\n");
        let _ = out.flush();
        let cluster = self.runner.cluster();
        let (pod, nobody) = match cluster.browse_pod(namespace, pvc).await {
            Ok(pod) => pod,
            Err(e) => {
                self.enter_terminal(false);
                return Err(format!("browse failed: {}", cluster::said(&e)));
            }
        };
        if nobody {
            let _ = write!(
                out,
                "k9s-rs: this namespace refuses root, so files only root may read can't be opened\r\n"
            );
        }
        let shell = self.shell(namespace, &pod, "browse").await;
        let object = model::feed::ObjectRef {
            kind: "pods".into(),
            namespace: Some(namespace.into()),
            name: pod.clone(),
        };
        let deleted = cluster.delete(&object, true).await;
        match (shell, deleted) {
            (Err(e), _) => Err(e),
            (Ok(_), Err(e)) => Err(format!("Browsed {pvc}, but deleting {pod} failed: {e:#}")),
            (Ok(_), Ok(())) => Ok(format!("Browsed {pvc}; helper pod deleted")),
        }
    }

    /// `e` in `:config`: the file in the user's editor (created if missing).
    async fn edit_config(&mut self, path: &str) -> Result<String, String> {
        let path = std::path::PathBuf::from(path);
        let before = std::fs::read_to_string(&path).ok();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        self.input.switch(PAUSED).await;
        self.leave_terminal(true);
        let result = run_editor(&path).await;
        self.enter_terminal(true);
        self.input.switch(KEYS).await;
        result?;
        let after = std::fs::read_to_string(&path).ok();
        Ok(if after == before {
            format!("{} unchanged", path.display())
        } else {
            // The reload says how it went, within a second.
            format!("Saved {}", path.display())
        })
    }

    /// `kubectl edit`: the object in the user's editor until the server
    /// takes it; a refusal reopens the editor with the reason on top.
    async fn edit(&mut self, object: &model::feed::ObjectRef) -> Result<String, String> {
        let cluster = self.runner.cluster();
        let mut text = cluster.edit_source(object).await.map_err(|e| format!("edit: {e:#}"))?;
        let managed = cluster.managed_by(object).await.map(|m| m.edit_comment());
        let path = std::env::temp_dir().join(format!(
            "k9s-rs-edit-{}-{}.yaml",
            std::process::id(),
            object.name
        ));
        self.input.switch(PAUSED).await;
        self.leave_terminal(true);
        let mut error: Option<String> = None;
        let result = loop {
            let mut file = String::new();
            if let Some(line) = &managed {
                file.push_str(line);
                file.push('\n');
            }
            if let Some(e) = &error {
                file.push_str("# The server refused the change:\n");
                for line in e.lines() {
                    file.push_str(&format!("#   {line}\n"));
                }
                file.push_str("# Fix it and save again, or save it unchanged to give up.\n#\n");
            }
            file.push_str(&text);
            if let Err(e) = write_private(&path, &file) {
                break Err(format!("edit: {e}"));
            }
            if let Err(e) = run_editor(&path).await {
                break Err(e);
            }
            let saved = std::fs::read_to_string(&path).map_err(|e| e.to_string());
            let saved = match saved {
                Ok(saved) => strip_header(&saved),
                Err(e) => break Err(format!("edit: {e}")),
            };
            // Saved as it was shown: nothing to send (after a refusal, the
            // user gave up).
            if saved.trim().is_empty() || saved == text {
                let what = if error.is_some() { "given up" } else { "cancelled: nothing changed" };
                break Ok(format!("Edit of {} {what}", object.name));
            }
            match cluster.replace(object, &saved).await {
                Ok(()) => break Ok(format!("Edited {}", object.name)),
                Err(e) => {
                    error = Some(cluster::said(&e));
                    text = saved;
                }
            }
        };
        let _ = std::fs::remove_file(&path);
        self.enter_terminal(true);
        self.input.switch(KEYS).await;
        result
    }

    /// Gives the terminal away: the main screen, the cursor, and with
    /// `cooked` the line discipline back for a program that expects it.
    fn leave_terminal(&mut self, cooked: bool) {
        let mut out = std::io::stdout();
        if cooked {
            let _ = crossterm::terminal::disable_raw_mode();
        }
        let _ = crossterm::execute!(
            out,
            crossterm::terminal::LeaveAlternateScreen,
            crossterm::cursor::Show
        );
    }

    /// Takes the terminal back and redraws everything.
    fn enter_terminal(&mut self, cooked: bool) {
        let mut out = std::io::stdout();
        if cooked {
            let _ = crossterm::terminal::enable_raw_mode();
        }
        let _ = crossterm::execute!(
            out,
            crossterm::terminal::EnterAlternateScreen,
            crossterm::terminal::Clear(crossterm::terminal::ClearType::All),
            crossterm::cursor::Hide
        );
        // See `shell`: a blank frame makes the next one draw in full.
        let _ = self.terminal.draw(|f| f.render_widget(ratatui::widgets::Clear, f.area()));
    }

    async fn pump(&mut self, mut session: cluster::Session) -> Result<(), String> {
        self.input.switch(RAW).await;
        while self.input.raw.try_recv().is_ok() {}
        if let Ok((width, height)) = crossterm::terminal::size() {
            let _ = session.resize.send((width, height));
        }
        let mut resized = window_changes();
        let mut out = std::io::stdout();
        let mut buf = vec![0u8; 8192];
        let result = loop {
            tokio::select! {
                Some(bytes) = self.input.raw.recv() => {
                    if session.input.write_all(&bytes).await.is_err() || session.input.flush().await.is_err() {
                        break Ok(());
                    }
                }
                read = session.output.read(&mut buf) => match read {
                    Ok(0) | Err(_) => {
                        tracing::debug!("shell output ended");
                        break Ok(());
                    }
                    Ok(n) => {
                        let _ = out.write_all(&buf[..n]);
                        let _ = out.flush();
                    }
                },
                Some(()) = resized.recv() => {
                    if let Ok(size) = crossterm::terminal::size() {
                        let _ = session.resize.send(size);
                    }
                }
                done = &mut session.done => {
                    tracing::debug!("shell process ended");
                    break done.map_err(|e| format!("shell: {e:#}"));
                }
                Some(Stop(why)) = self.stop.recv() => {
                    tracing::info!("stopping during a shell: {why}");
                    self.quit = true;
                    break Ok(());
                }
            }
        };
        self.input.switch(KEYS).await;
        tracing::debug!("shell over: {result:?}");
        result
    }
}

/// `$KUBE_EDITOR`, `$EDITOR` or `vi`, with its own arguments, on `path`.
async fn run_editor(path: &std::path::Path) -> Result<(), String> {
    let editor = ["KUBE_EDITOR", "EDITOR"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|e| !e.trim().is_empty()))
        .unwrap_or_else(|| "vi".into());
    let mut words = editor.split_whitespace();
    let program = words.next().unwrap_or("vi").to_string();
    let args: Vec<String> = words.map(String::from).collect();
    let path = path.to_path_buf();
    let status = tokio::task::spawn_blocking(move || {
        std::process::Command::new(&program).args(&args).arg(&path).status()
    })
    .await
    .map_err(|e| e.to_string())?;
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(s) => Err(format!("the editor exited with {s}")),
        Err(e) => Err(format!("cannot run {editor}: {e}")),
    }
}

/// The file without the comment lines we put on top.
fn strip_header(text: &str) -> String {
    let body: Vec<&str> = text.lines().skip_while(|l| l.starts_with('#')).collect();
    let mut body = body.join("\n");
    if text.ends_with('\n') {
        body.push('\n');
    }
    body
}

/// Writes a file only the user can read (it may hold secret data).
fn write_private(path: &std::path::Path, text: &str) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(text.as_bytes())
}

/// Window size changes while a shell has the terminal.
fn window_changes() -> UnboundedReceiver<()> {
    let (tx, rx) = mpsc::unbounded_channel();
    #[cfg(unix)]
    if let Ok(mut s) = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
    {
        tokio::spawn(async move {
            while s.recv().await.is_some() {
                if tx.send(()).is_err() {
                    break;
                }
            }
        });
    }
    #[cfg(not(unix))]
    drop(tx);
    rx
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

/// Terminal input on its own thread. In key mode it parses keys for the UI;
/// in raw mode it passes bytes through for a shell. A read error or end of
/// input means the terminal is gone.
fn spawn_input(events: UnboundedSender<Event>, stop: UnboundedSender<Stop>) -> Input {
    let mode = Arc::new(AtomicU8::new(KEYS));
    let current = Arc::new(AtomicU8::new(KEYS));
    let (raw_tx, raw) = mpsc::unbounded_channel();
    let (thread_mode, thread_current) = (mode.clone(), current.clone());
    std::thread::spawn(move || {
        let gone = |why: String| {
            let _ = stop.send(Stop(why));
        };
        loop {
            let mode = thread_mode.load(Ordering::SeqCst);
            thread_current.store(mode, Ordering::SeqCst);
            if mode == PAUSED {
                std::thread::sleep(INPUT_POLL);
                continue;
            }
            if mode == RAW {
                match read_raw() {
                    Ok(Some(bytes)) => {
                        let _ = raw_tx.send(bytes);
                    }
                    Ok(None) => {}
                    Err(why) => return gone(why),
                }
                continue;
            }
            match crossterm::event::poll(INPUT_POLL) {
                Ok(false) => continue,
                Ok(true) => {}
                Err(e) => return gone(format!("terminal input failed: {e}")),
            }
            let sent = match crossterm::event::read() {
                Ok(TermEvent::Key(k)) => match keymap::key(k) {
                    Some(key) => events.send(Event::Key(key)).is_ok(),
                    None => true,
                },
                Ok(TermEvent::Resize(width, height)) => {
                    events.send(Event::Resize { width, height }).is_ok()
                }
                Ok(_) => true,
                Err(e) => return gone(format!("terminal input failed: {e}")),
            };
            if !sent {
                return;
            }
        }
    });
    Input { mode, current, raw }
}

/// Bytes from stdin if any arrive within the poll interval.
fn read_raw() -> Result<Option<Vec<u8>>, String> {
    use rustix::event::{PollFd, PollFlags, Timespec};
    let stdin = std::io::stdin();
    let mut fds = [PollFd::new(&stdin, PollFlags::IN)];
    let timeout = Timespec { tv_sec: 0, tv_nsec: INPUT_POLL.as_nanos() as _ };
    match rustix::event::poll(&mut fds, Some(&timeout)) {
        Ok(0) => return Ok(None),
        Ok(_) => {}
        Err(rustix::io::Errno::INTR) => return Ok(None),
        Err(e) => return Err(format!("terminal input failed: {e}")),
    }
    let mut buf = [0u8; 4096];
    match rustix::io::read(&stdin, &mut buf) {
        Ok(0) => Err("terminal input ended".into()),
        Ok(n) => Ok(Some(buf[..n].to_vec())),
        Err(rustix::io::Errno::INTR | rustix::io::Errno::AGAIN) => Ok(None),
        Err(e) => Err(format!("terminal input failed: {e}")),
    }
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
