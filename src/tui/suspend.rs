//! The two actions that take over the terminal: editing in `$EDITOR` and a
//! shell in a container. The caller has left the TUI and stopped reading
//! input; both return a message for the user.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crossterm::terminal;
use futures::SinkExt;
use kube::api::TerminalSize;
use kube::core::DynamicObject;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;

use crate::app::{ManagedLookup, ObjectRef};
use crate::cluster::{Cluster, LogTarget, error_chain};
use crate::config::{self, Config, TEMPLATE};
use crate::model::argo::managed::{edit_line, tracked_app_name};
use crate::model::registry::ResourceKind;
use crate::render;

const HEADER: &str = "\
# Edit the object below and save to apply it; quit without saving to cancel.
# Lines starting with '#' are ignored.
#
";

/// Lines starting with `#` in the first column. YAML nested in a block
/// scalar is indented, so it's never one of them.
pub fn strip_comments(text: &str) -> String {
    text.lines().filter(|l| !l.starts_with('#')).map(|l| format!("{l}\n")).collect()
}

/// `$KUBE_EDITOR`, `$EDITOR` or `vi`, split into program and arguments.
pub fn editor() -> Vec<String> {
    let cmd = ["KUBE_EDITOR", "EDITOR"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "vi".into());
    cmd.split_whitespace().map(str::to_owned).collect()
}

fn error_header(err: &str) -> String {
    let mut h = String::from("# The change was rejected:\n");
    for l in err.lines() {
        h.push_str(&format!("#   {l}\n"));
    }
    h.push_str("#\n");
    h
}

/// A directory only we can read: the file may hold a Secret's data.
fn private_dir() -> io::Result<PathBuf> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let dir = std::env::temp_dir().join(format!("k9s-rs-edit-{}-{nanos}", std::process::id()));
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    Ok(dir)
}

fn write_private(path: &Path, content: &str) -> io::Result<()> {
    let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(path)?;
    f.write_all(content.as_bytes())
}

/// Edits an object in the editor until the API server takes it or the
/// user gives up, as `kubectl edit` does. With Argo CD's `apps_kind`, the
/// editor first says whether an Argo CD app will undo the change.
pub async fn edit(
    cluster: &dyn Cluster,
    target: &ObjectRef,
    apps_kind: Option<&ResourceKind>,
) -> Result<String, String> {
    let obj = cluster.get(&target.kind, target.namespace.as_deref(), &target.name).await.map_err(|e| e.to_string())?;
    let original = render::yaml::for_edit(&obj)?;
    let header = edit_header(cluster, target, &obj, apps_kind).await;
    let dir = private_dir().map_err(|e| format!("creating a temp dir: {e}"))?;
    let path = dir.join(format!("{}-{}.yaml", target.kind.singular, target.name));
    let res = edit_loop(cluster, target, &path, &original, &header).await;
    let _ = fs::remove_dir_all(&dir);
    res
}

/// The help the editor opens with: the Argo CD app that manages `obj` on
/// top, when its tracking names one that does (asked for at most a second,
/// as before a dialog; without an answer, the help alone).
async fn edit_header(
    cluster: &dyn Cluster,
    target: &ObjectRef,
    obj: &DynamicObject,
    apps_kind: Option<&ResourceKind>,
) -> String {
    let lookup = match (apps_kind, tracked_app_name(obj)) {
        (Some(apps_kind), Some(tracked)) if !target.kind.is("", "pods") => {
            Some(ManagedLookup { apps_kind: apps_kind.clone(), tracked, target: target.clone() })
        }
        _ => None,
    };
    match super::managed_before_dialog(cluster, lookup.as_ref()).await {
        Some(m) => format!("{}\n{HEADER}", edit_line(&m)),
        None => HEADER.to_owned(),
    }
}

async fn edit_loop(
    cluster: &dyn Cluster,
    target: &ObjectRef,
    path: &Path,
    original: &str,
    header: &str,
) -> Result<String, String> {
    let editor = editor();
    let mut content = format!("{header}{original}");
    // What the user last tried, and why it failed.
    let mut last: Option<(String, String)> = None;
    loop {
        write_private(path, &content).map_err(|e| format!("writing {}: {e}", path.display()))?;
        let status = Command::new(&editor[0])
            .args(&editor[1..])
            .arg(path)
            .status()
            .map_err(|e| format!("starting {}: {e}", editor[0]))?;
        if !status.success() {
            return Err(format!("{} exited with {status}; nothing was changed", editor[0]));
        }
        let edited = fs::read_to_string(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
        let body = strip_comments(&edited);
        if body.trim() == original.trim() {
            return Ok("edit cancelled: no changes".into());
        }
        if let Some((tried, err)) = &last
            && body.trim() == tried.trim()
        {
            return Err(format!("edit cancelled; the last attempt failed: {err}"));
        }
        let parsed =
            serde_saphyr::from_str::<serde_json::Value>(&body).map_err(|e| format!("not valid YAML: {e}")).and_then(
                |v| serde_json::from_value::<DynamicObject>(v).map_err(|e| format!("not a Kubernetes object: {e}")),
            );
        let err = match parsed {
            Ok(obj) => match cluster.replace(&target.kind, obj).await {
                Ok(()) => return Ok(format!("edited {}", target.label())),
                Err(e) => e.to_string(),
            },
            Err(e) => e,
        };
        content = format!("{header}{}{body}", error_header(&err));
        last = Some((body, err));
    }
}

/// `L`: runs the context's credential plugin with the terminal, so the
/// user can log in (its prompts show, and what is typed reaches it), or
/// `sso` (`aws sso login …`) when the plugin's AWS SSO session ran out. A
/// failure waits for enter, so its message can be read before the TUI
/// comes back over it.
pub async fn exec_login(login: &super::Login, context: &str, sso: Option<&str>) -> Result<(), String> {
    exec_login_with(login, context, sso, &mut io::stdout(), || {
        let _ = io::stdin().read_line(&mut String::new());
    })
    .await
}

/// [`exec_login`], writing to `out` and waiting with `wait_enter`.
///
/// Ctrl-C while the plugin runs is for the plugin: the terminal sends
/// SIGINT to k9s-rs too, but k9s-rs handles it from the TUI's start
/// ([`super::forward_interrupts`]), and drops it during a takeover. A
/// handler, not SIG_IGN, which the plugin would inherit: a handler is
/// reset to the default on exec. The plugin then fails, and the failure
/// path below follows.
async fn exec_login_with(
    login: &super::Login,
    context: &str,
    sso: Option<&str>,
    out: &mut impl Write,
    wait_enter: impl FnOnce(),
) -> Result<(), String> {
    let _ = writeln!(out, "{}", login_banner(context, sso));
    let _ = out.flush();
    let res = login(context.to_owned(), sso.is_some()).await;
    if let Err(e) = &res {
        let _ = write!(out, "{}", login_failed(e));
        let _ = out.flush();
        wait_enter();
    }
    res
}

fn login_banner(context: &str, sso: Option<&str>) -> String {
    match sso {
        Some(fix) => {
            format!("k9s-rs: {context}'s AWS SSO session expired: running {fix}; k9s-rs comes back when it exits.")
        }
        None => format!("k9s-rs: logging in to {context} with its credential plugin; k9s-rs comes back when it exits."),
    }
}

fn login_failed(err: &str) -> String {
    format!("\nk9s-rs: the login failed: {err}\nPress enter to go back to k9s-rs. ")
}

/// What editing the config file came to.
#[derive(Debug, PartialEq)]
pub enum ConfigEdit {
    /// It parsed and the file now holds it: the config, its warnings, and
    /// whether the help on top was brought up to date.
    Saved(Config, Vec<String>, bool),
    /// Nothing changed: nothing was written.
    Unchanged,
    /// The user saved a broken file, then gave up (saved it again with no
    /// change): nothing was written. The first line of the error.
    Discarded(String),
}

const CONFIG_ERROR: &str = "# error: ";

/// The config file, edited in the editor on a copy. The file is replaced
/// (atomically) only by text that parses; a broken one reopens with the
/// error on top until it parses, is put back as it was, or is saved again
/// unchanged (given up). A missing file starts from [`TEMPLATE`]; its
/// directory is made only when the result is saved. A file that starts
/// with an earlier version's help is shown with the current help instead
/// ([`config::refresh_help`]); saved, that is what the file gets, and quit
/// without saving, the file is left as it was.
pub async fn edit_config(path: &Path) -> Result<ConfigEdit, String> {
    edit_config_with(&editor(), path)
}

fn edit_config_with(editor: &[String], path: &Path) -> Result<ConfigEdit, String> {
    let original = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => TEMPLATE.to_owned(),
        Err(e) => return Err(format!("reading {}: {e}", path.display())),
    };
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "config.toml".into());
    // Beside the file when its directory exists (the same disk and the
    // same permissions), else in a private temp dir, so that a missing
    // directory is only made by a save.
    let (copy, temp_dir) = match path.parent().filter(|d| d.is_dir()) {
        Some(dir) => (dir.join(format!(".{name}.k9s-rs-edit-{}.toml", std::process::id())), None),
        None => {
            let dir = private_dir().map_err(|e| format!("creating a temp dir: {e}"))?;
            (dir.join(&name), Some(dir))
        }
    };
    // Set when a failed save left the edit in the copy: it stays.
    let mut keep_copy = false;
    let res = config_loop(editor, path, &copy, &original, &mut keep_copy);
    if !keep_copy {
        let _ = fs::remove_file(&copy);
        if let Some(dir) = temp_dir {
            let _ = fs::remove_dir_all(dir);
        }
    }
    res
}

/// A save that failed after the text parsed: the edit is kept for the
/// user, as `<file>.k9srs-failed` beside the config, else in the editor's
/// copy (`keep_copy`). The error names where it is.
fn keep_failed_edit(path: &Path, copy: &Path, body: &str, err: io::Error, keep_copy: &mut bool) -> String {
    let beside = config::failed_edit_path(path);
    let kept = match write_private(&beside, body) {
        Ok(()) => Some(beside),
        Err(_) => {
            *keep_copy = true;
            write_private(copy, body).ok().map(|()| copy.to_path_buf())
        }
    };
    let saving = format!("saving {}: {err}", path.display());
    match kept {
        Some(at) => format!("{saving}; the config was not changed; your edit is in {}", at.display()),
        None => format!("{saving}; the config was not changed, and the edit couldn't be kept"),
    }
}

fn config_loop(
    editor: &[String],
    path: &Path,
    copy: &Path,
    original: &str,
    keep_copy: &mut bool,
) -> Result<ConfigEdit, String> {
    let (program, args) = editor.split_first().ok_or("no editor set")?;
    let refreshed = config::refresh_help(original);
    let help_updated = refreshed.is_some();
    let mut content = refreshed.unwrap_or_else(|| original.to_owned());
    // What the user last tried, and why it failed.
    let mut last: Option<(String, String)> = None;
    loop {
        write_private(copy, &content).map_err(|e| format!("writing {}: {e}", copy.display()))?;
        // The first round of a refreshed file: the copy's time, put in the
        // past so that any save moves it (`None` if it couldn't be).
        let refresh_shown = help_updated && last.is_none();
        let stamp = if refresh_shown { backdate(copy) } else { None };
        let status =
            Command::new(program).args(args).arg(copy).status().map_err(|e| format!("starting {program}: {e}"))?;
        if !status.success() {
            return Err(format!("{program} exited with {status}; the config was not changed"));
        }
        let edited = fs::read_to_string(copy).map_err(|e| format!("reading {}: {e}", copy.display()))?;
        // Only the help was changed, by us, and the editor quit without
        // saving: as if nothing had been shown.
        if refresh_shown && edited == content && (stamp.is_none() || modified(copy) == stamp) {
            return Ok(ConfigEdit::Unchanged);
        }
        let body = strip_config_errors(&edited);
        if body.trim_end() == original.trim_end() {
            return Ok(ConfigEdit::Unchanged);
        }
        if let Some((tried, err)) = &last
            && body == *tried
        {
            return Ok(ConfigEdit::Discarded(err.lines().next().unwrap_or_default().to_owned()));
        }
        match config::parse(&body) {
            Ok((config, warnings)) => {
                if let Err(e) = config::save(path, &body) {
                    return Err(keep_failed_edit(path, copy, &body, e, keep_copy));
                }
                let crlf = TEMPLATE.replace('\n', "\r\n");
                let kept_help = help_updated && (body.starts_with(TEMPLATE) || body.starts_with(&crlf));
                return Ok(ConfigEdit::Saved(config, warnings, kept_help));
            }
            Err(err) => {
                let header: String = err.lines().map(|l| format!("{CONFIG_ERROR}{l}\n")).collect();
                content = format!("{header}{body}");
                last = Some((body, err));
            }
        }
    }
}

/// Sets the file's modified time a few seconds back (more than a coarse
/// clock's tick), so a save, even of the same text, shows as a new time.
/// The time as the file now has it, or `None` if it couldn't be set.
fn backdate(path: &Path) -> Option<std::time::SystemTime> {
    let past = std::time::SystemTime::now().checked_sub(std::time::Duration::from_secs(10))?;
    fs::File::options().write(true).open(path).and_then(|f| f.set_modified(past)).ok()?;
    modified(path)
}

fn modified(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// The text without the `# error:` lines put on top of it.
fn strip_config_errors(text: &str) -> String {
    let mut rest = text;
    while rest.starts_with(CONFIG_ERROR.trim_end()) {
        rest = rest.split_once('\n').map_or("", |(_, r)| r);
    }
    rest.to_owned()
}

/// Reads stdin on a thread until stopped. The usual async stdin can't be
/// stopped, and would eat the first key typed after the shell ends.
struct StdinPump {
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl StdinPump {
    fn start(tx: mpsc::Sender<Vec<u8>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 4096];
            let mut stdin = io::stdin().lock();
            while !flag.load(Ordering::SeqCst) {
                let mut fds = libc::pollfd { fd: libc::STDIN_FILENO, events: libc::POLLIN, revents: 0 };
                // SAFETY: one valid pollfd, for the length given.
                let ready = unsafe { libc::poll(&mut fds, 1, 100) };
                if ready <= 0 {
                    continue;
                }
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                }
            }
        });
        Self { stop, handle: Some(handle) }
    }
}

impl Drop for StdinPump {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// A shell in a container running `command`, with this terminal as its
/// terminal.
pub async fn shell(cluster: &dyn Cluster, target: &LogTarget, command: &str) -> Result<String, String> {
    let size = terminal::size().unwrap_or((80, 24));
    let where_ = match &target.container {
        Some(c) => format!("{}/{} ({c})", target.namespace, target.pod),
        None => format!("{}/{}", target.namespace, target.pod),
    };
    let mut out = tokio::io::stdout();
    let _ = out.write_all(format!("k9s-rs: shell in {where_}; exit it to come back\r\n").as_bytes()).await;
    let mut proc = cluster.shell(target, command, size).await.map_err(|e| format!("shell in {where_}: {e}"))?;
    terminal::enable_raw_mode().map_err(|e| e.to_string())?;
    let res = pump(&mut proc).await;
    let _ = terminal::disable_raw_mode();
    let status = match proc.take_status() {
        Some(s) => s.await,
        None => None,
    };
    res?;
    let failed = status.as_ref().and_then(|s| s.status.as_deref()).is_some_and(|s| s == "Failure");
    match (failed, status.and_then(|s| s.message)) {
        (true, Some(m)) => Err(format!("shell in {where_}: {m}")),
        _ => Ok(format!("left the shell in {where_}")),
    }
}

async fn pump(proc: &mut kube::api::AttachedProcess) -> Result<(), String> {
    let mut remote_in = proc.stdin().ok_or("no stdin")?;
    let mut remote_out = proc.stdout().ok_or("no stdout")?;
    let mut resize = proc.terminal_size();
    let mut winch = signal(SignalKind::window_change()).map_err(|e| e.to_string())?;
    let (tx, mut keys) = mpsc::channel(64);
    let _stdin = StdinPump::start(tx);
    let mut out = tokio::io::stdout();
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        tokio::select! {
            n = remote_out.read(&mut buf) => match n {
                Ok(0) => return Ok(()),
                Ok(n) => {
                    out.write_all(&buf[..n]).await.map_err(|e| e.to_string())?;
                    out.flush().await.map_err(|e| e.to_string())?;
                }
                Err(e) => return Err(error_chain(&e)),
            },
            Some(bytes) = keys.recv() => {
                if remote_in.write_all(&bytes).await.is_err() {
                    return Ok(());
                }
            }
            _ = winch.recv() => {
                if let (Some(tx), Ok((w, h))) = (resize.as_mut(), terminal::size()) {
                    let _ = tx.send(TerminalSize { width: w, height: h }).await;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::fake::FakeCluster;
    use crate::model::registry::Registry;
    use serde_json::json;

    /// A `Login` that runs `script` with sh, as the plugin would be run.
    fn login_running(script: &'static str) -> crate::tui::Login {
        std::sync::Arc::new(move |_, _| {
            Box::pin(async move {
                tokio::task::spawn_blocking(move || {
                    let status = Command::new("/bin/sh").arg("-c").arg(script).status().map_err(|e| e.to_string())?;
                    if status.success() { Ok(()) } else { Err(format!("plugin exited with {status}")) }
                })
                .await
                .map_err(|e| e.to_string())?
            })
        })
    }

    /// Ctrl-C at the terminal reaches k9s-rs and the plugin both: the
    /// plugin here sends SIGINT to its parent (this test process), which
    /// would die of it without the handler held, then exits as one killed
    /// by ctrl-c does. The failure path (wait for enter) follows.
    #[tokio::test]
    async fn ctrl_c_during_a_login_reaches_only_the_plugin_and_the_failure_waits_for_enter() {
        // Installed at the TUI's start.
        let _sigint = signal(SignalKind::interrupt()).unwrap();
        let login = login_running("kill -INT $PPID; sleep 0.2; exit 130");
        let (mut out, mut waited) = (Vec::new(), false);
        let res = exec_login_with(&login, "eks", None, &mut out, || waited = true).await;
        assert!(res.unwrap_err().contains("130"));
        assert!(waited, "the failure waits for enter");
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("logging in to eks") && out.contains("Press enter"), "{out}");
    }

    #[tokio::test]
    async fn a_successful_login_returns_at_once() {
        let login = login_running("exit 0");
        let (mut out, mut waited) = (Vec::new(), false);
        exec_login_with(&login, "eks", None, &mut out, || waited = true).await.unwrap();
        assert!(!waited);
        let mut out = Vec::new();
        exec_login_with(&login, "eks", Some("aws sso login --profile p"), &mut out, || waited = true).await.unwrap();
        let out = String::from_utf8(out).unwrap();
        assert!(out.contains("eks's AWS SSO session expired: running aws sso login --profile p"), "{out}");
    }

    #[test]
    fn comments_in_column_one_are_dropped() {
        let text = "# header\napiVersion: v1\ndata:\n  script: |\n    # kept, it's indented\n    echo hi\n#trailing\n";
        assert_eq!(
            strip_comments(text),
            "apiVersion: v1\ndata:\n  script: |\n    # kept, it's indented\n    echo hi\n"
        );
    }

    fn fake_with_cm() -> (FakeCluster, ObjectRef) {
        let fake = FakeCluster::new();
        fake.insert(
            "configmaps",
            serde_json::from_value(json!({"apiVersion": "v1", "kind": "ConfigMap",
                "metadata": {"name": "web-config", "namespace": "shop", "resourceVersion": "7"},
                "data": {"mode": "dev"}}))
            .unwrap(),
        );
        let kind = Registry::builtin().lookup("cm").unwrap().clone();
        (fake, ObjectRef { kind, namespace: Some("shop".into()), name: "web-config".into() })
    }

    /// An "editor" that runs a sed script on the file, from a shell script
    /// in a temp dir.
    fn with_editor<T>(sed: &str, f: impl FnOnce() -> T) -> T {
        let dir = std::env::temp_dir().join(format!("k9srs-ed-{}-{}", std::process::id(), sed.len()));
        fs::create_dir_all(&dir).unwrap();
        let script = dir.join("ed.sh");
        fs::write(&script, format!("#!/bin/sh\nsed -i.bak '{sed}' \"$1\"\n")).unwrap();
        Command::new("chmod").arg("+x").arg(&script).status().unwrap();
        // SAFETY: tests that set the editor don't run in parallel with
        // others reading it (only these two do, serialized by the lock).
        let _guard = EDITOR_LOCK.lock().unwrap();
        unsafe { std::env::set_var("KUBE_EDITOR", &script) };
        let out = f();
        unsafe { std::env::remove_var("KUBE_EDITOR") };
        fs::remove_dir_all(dir).unwrap();
        out
    }

    static EDITOR_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[tokio::test(flavor = "multi_thread")]
    async fn a_saved_change_is_applied() {
        let (fake, target) = fake_with_cm();
        let res = with_editor("s/mode: dev/mode: prod/", || {
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(edit(&fake, &target, None)))
        });
        assert_eq!(res, Ok("edited configmap shop/web-config".into()));
        assert_eq!(*fake.changes.lock().unwrap(), vec!["replace configmaps web-config"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_change_is_a_cancel() {
        let (fake, target) = fake_with_cm();
        let res = with_editor("s/nothing-matches-this//", || {
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(edit(&fake, &target, None)))
        });
        assert_eq!(res, Ok("edit cancelled: no changes".into()));
        assert!(fake.changes.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn broken_yaml_twice_gives_up_without_applying() {
        let (fake, target) = fake_with_cm();
        // The same broken edit both times: the second round is unchanged.
        let res = with_editor("s/^data:$/data: [/", || {
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(edit(&fake, &target, None)))
        });
        let err = res.unwrap_err();
        assert!(err.starts_with("edit cancelled; the last attempt failed: not valid YAML"), "{err}");
        assert!(fake.changes.lock().unwrap().is_empty());
    }

    fn argo_apps_kind() -> ResourceKind {
        ResourceKind {
            group: "argoproj.io".into(),
            version: "v1alpha1".into(),
            kind: "Application".into(),
            plural: "applications".into(),
            singular: "application".into(),
            short_names: vec![],
            namespaced: true,
            verbs: vec!["get".into(), "list".into(), "watch".into()],
        }
    }

    /// [`fake_with_cm`], the ConfigMap tracked as `guestbook` and the app
    /// `guestbook` (self-healing or not) listing it.
    fn fake_with_managed_cm(self_heal: bool) -> (FakeCluster, ObjectRef) {
        let fake = FakeCluster::new();
        fake.insert(
            "configmaps",
            serde_json::from_value(json!({"apiVersion": "v1", "kind": "ConfigMap",
                "metadata": {"name": "web-config", "namespace": "shop", "resourceVersion": "7",
                    "labels": {"app.kubernetes.io/instance": "guestbook"}},
                "data": {"mode": "dev"}}))
            .unwrap(),
        );
        let target = fake_with_cm().1;
        fake.insert(
            "applications",
            serde_json::from_value(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
                "metadata": {"name": "guestbook", "namespace": "argocd"},
                "spec": {"syncPolicy": {"automated": {"selfHeal": self_heal}}},
                "status": {"resources": [{"kind": "ConfigMap", "namespace": "shop", "name": "web-config"}]}}))
            .unwrap(),
        );
        (fake, target)
    }

    async fn header_of(fake: &FakeCluster, target: &ObjectRef, apps_kind: Option<&ResourceKind>) -> String {
        let obj = fake.get(&target.kind, target.namespace.as_deref(), &target.name).await.unwrap();
        edit_header(fake, target, &obj, apps_kind).await
    }

    #[tokio::test]
    async fn the_editor_says_first_what_argo_cd_will_do_with_the_change() {
        let (fake, target) = fake_with_managed_cm(true);
        let header = header_of(&fake, &target, Some(&argo_apps_kind())).await;
        assert_eq!(header, format!("# Argo CD app guestbook (self-heal on) will undo changes made here.\n{HEADER}"));
        let (fake, target) = fake_with_managed_cm(false);
        let header = header_of(&fake, &target, Some(&argo_apps_kind())).await;
        assert_eq!(header, format!("# Saving this makes Argo CD app guestbook OutOfSync.\n{HEADER}"));
    }

    #[tokio::test(start_paused = true)]
    async fn editing_a_pod_does_not_ask_argo_cd_or_wait() {
        let mut fake = FakeCluster::new();
        fake.list_hanging = vec!["applications".into()];
        let kind = crate::model::registry::Registry::builtin().lookup("po").unwrap().clone();
        let target = ObjectRef { kind, namespace: Some("shop".into()), name: "p".into() };
        let obj: DynamicObject = serde_json::from_value(json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "p", "namespace": "shop", "labels": {"app.kubernetes.io/instance": "guestbook"}}}))
        .unwrap();
        let start = tokio::time::Instant::now();
        assert_eq!(edit_header(&fake, &target, &obj, Some(&argo_apps_kind())).await, HEADER);
        assert_eq!(start.elapsed(), std::time::Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn the_editor_says_nothing_of_argo_cd_untracked_without_it_or_late() {
        // Untracked.
        let (fake, target) = fake_with_cm();
        assert_eq!(header_of(&fake, &target, Some(&argo_apps_kind())).await, HEADER);
        // Argo CD not served.
        let (fake, target) = fake_with_managed_cm(true);
        assert_eq!(header_of(&fake, &target, None).await, HEADER);
        // The lookup takes too long.
        let (mut fake, target) = fake_with_managed_cm(true);
        fake.list_hanging = vec!["applications".into()];
        let start = tokio::time::Instant::now();
        assert_eq!(header_of(&fake, &target, Some(&argo_apps_kind())).await, HEADER);
        assert_eq!(start.elapsed(), std::time::Duration::from_secs(1));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_change_under_the_argo_cd_line_is_still_a_cancel() {
        let (fake, target) = fake_with_managed_cm(true);
        let res = with_editor("s/nothing-matches-this-either//", || {
            let apps_kind = argo_apps_kind();
            tokio::task::block_in_place(|| {
                tokio::runtime::Handle::current().block_on(edit(&fake, &target, Some(&apps_kind)))
            })
        });
        assert_eq!(res, Ok("edit cancelled: no changes".into()));
        assert!(fake.changes.lock().unwrap().is_empty());
    }

    // ---- edit_config ----------------------------------------------------

    /// A config dir and a fake editor. Round `n` of the editor copies what
    /// it was shown to `saw<n>`, then writes `<n>` over the file if that
    /// fixture exists, else saves it unchanged if `touch<n>` exists (else
    /// quits without saving), and exits with the code in `exit` if there
    /// is one. No environment variable: the editor is passed in, so tests
    /// can run in parallel.
    struct Fake {
        dir: PathBuf,
        editor: Vec<String>,
    }

    impl Fake {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("k9srs-cfged-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("ed")).unwrap();
            let script = dir.join("ed").join("ed.sh");
            fs::write(
                &script,
                "#!/bin/sh\nd=$(dirname \"$0\")\nn=$(( $(cat \"$d/n\" 2>/dev/null || echo 0) + 1 ))\necho $n > \"$d/n\"\n\
                 cp \"$1\" \"$d/saw$n\"\n[ -f \"$d/$n\" ] && cat \"$d/$n\" > \"$1\"\n\
                 [ -f \"$d/touch$n\" ] && touch \"$1\"\n\
                 [ -f \"$d/exit\" ] && exit $(cat \"$d/exit\")\nexit 0\n",
            )
            .unwrap();
            Command::new("chmod").arg("+x").arg(&script).status().unwrap();
            Fake { editor: vec![script.display().to_string()], dir }
        }

        /// What round `n` saves.
        fn round(&self, n: usize, text: &str) -> &Self {
            fs::write(self.dir.join("ed").join(n.to_string()), text).unwrap();
            self
        }

        /// Round `n` saves the file as it was shown.
        fn save_unchanged(&self, n: usize) -> &Self {
            fs::write(self.dir.join("ed").join(format!("touch{n}")), "").unwrap();
            self
        }

        fn saw(&self, n: usize) -> String {
            fs::read_to_string(self.dir.join("ed").join(format!("saw{n}"))).unwrap()
        }

        fn rounds(&self) -> usize {
            fs::read_to_string(self.dir.join("ed").join("n")).map(|s| s.trim().parse().unwrap()).unwrap_or(0)
        }

        fn edit(&self, path: &Path) -> Result<ConfigEdit, String> {
            edit_config_with(&self.editor, path)
        }

        /// The files left in `dir`, but the editor's.
        fn left_in(&self, dir: &Path) -> Vec<String> {
            let mut names: Vec<_> = fs::read_dir(dir)
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .filter(|n| n != "ed")
                .collect();
            names.sort();
            names
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_valid_config_is_saved_and_returned() {
        let fake = Fake::new("valid");
        let path = fake.dir.join("config.toml");
        fs::write(&path, "skin = \"dark\"\n").unwrap();
        fake.round(1, "skin = \"light\"\nnope = 1\n");
        let Ok(ConfigEdit::Saved(config, warnings, false)) = fake.edit(&path) else { panic!() };
        assert_eq!(config.skin, Some(crate::config::Skin::Light));
        assert_eq!(warnings, ["config: unknown key \"nope\" ignored"]);
        assert_eq!(fs::read_to_string(&path).unwrap(), "skin = \"light\"\nnope = 1\n");
        assert_eq!(fake.saw(1), "skin = \"dark\"\n", "the editor starts from the file");
        assert_eq!(fake.left_in(&fake.dir), ["config.toml"], "no temp file left");
    }

    #[test]
    fn an_unchanged_config_is_not_written() {
        let fake = Fake::new("unchanged");
        let path = fake.dir.join("config.toml");
        fs::write(&path, "skin = \"dark\"\n").unwrap();
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(fake.edit(&path), Ok(ConfigEdit::Unchanged));
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
        assert_eq!(fake.left_in(&fake.dir), ["config.toml"]);
    }

    #[test]
    fn an_invalid_config_reopens_with_the_error_and_giving_up_writes_nothing() {
        let fake = Fake::new("give-up");
        let path = fake.dir.join("config.toml");
        let original = "# mine\nskin = \"dark\"\n";
        fs::write(&path, original).unwrap();
        fake.round(1, "skin = \"pink\"\n");
        let res = fake.edit(&path);
        assert_eq!(fake.rounds(), 2);
        let second = fake.saw(2);
        assert!(
            second.starts_with("# error: skin: unknown skin \"pink\" (expected auto, dark, light or high-contrast)\n"),
            "{second}"
        );
        assert!(second.ends_with("\nskin = \"pink\"\n"), "{second}");
        assert_eq!(
            res,
            Ok(ConfigEdit::Discarded(
                "skin: unknown skin \"pink\" (expected auto, dark, light or high-contrast)".into()
            ))
        );
        assert_eq!(fs::read(&path).unwrap(), original.as_bytes(), "byte-identical");
        assert_eq!(fake.left_in(&fake.dir), ["config.toml"]);
    }

    #[test]
    fn broken_toml_names_the_line_and_a_fix_is_saved() {
        let fake = Fake::new("fixed");
        let path = fake.dir.join("config.toml");
        fs::write(&path, "skin = \"dark\"\n").unwrap();
        // Round 2 keeps the old error lines: they are dropped before parsing.
        fake.round(1, "skin = \n").round(2, "# error: old\nreadonly = true\n");
        let Ok(ConfigEdit::Saved(config, _, false)) = fake.edit(&path) else { panic!() };
        assert_eq!(config.readonly, Some(true));
        let second = fake.saw(2);
        assert!(second.starts_with("# error: TOML parse error at line 1"), "{second}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "readonly = true\n");
    }

    #[test]
    fn errors_are_replaced_not_stacked() {
        let fake = Fake::new("stacked");
        let path = fake.dir.join("config.toml");
        fs::write(&path, "").unwrap();
        fake.round(1, "skin = \"pink\"\n").round(2, "# error: anything\nskin = \"blue\"\n");
        let res = fake.edit(&path);
        let third = fake.saw(3);
        assert!(!third.contains("pink"), "{third}");
        assert!(third.starts_with("# error: skin: unknown skin \"blue\""), "{third}");
        assert_eq!(third.lines().filter(|l| l.starts_with("# error:")).count(), 1, "{third}");
        assert!(matches!(res, Ok(ConfigEdit::Discarded(e)) if e.contains("\"blue\"")));
        assert_eq!(fs::read_to_string(&path).unwrap(), "");
    }

    #[test]
    fn a_missing_file_starts_from_the_template_and_its_dir_is_made_only_on_save() {
        let fake = Fake::new("missing");
        let path = fake.dir.join("k9s-rs").join("config.toml");
        assert_eq!(fake.edit(&path), Ok(ConfigEdit::Unchanged));
        assert_eq!(fake.saw(1), crate::config::TEMPLATE);
        assert!(!path.parent().unwrap().exists(), "no dir for an unchanged template");
        fake.round(2, "skin = \"pink\"\n");
        assert!(matches!(fake.edit(&path), Ok(ConfigEdit::Discarded(_))));
        assert!(!path.parent().unwrap().exists(), "no dir for a discarded edit");
        fake.round(4, "readonly = true\n");
        let Ok(ConfigEdit::Saved(config, _, false)) = fake.edit(&path) else { panic!() };
        assert_eq!(config.readonly, Some(true));
        assert_eq!(fs::read_to_string(&path).unwrap(), "readonly = true\n");
        assert_eq!(fake.left_in(&fake.dir), ["k9s-rs"]);
    }

    /// A config written by v0.35: its help, then the user's own section.
    fn v035_config() -> String {
        format!("{}[[context]]\nmatch = \"*local*\"\nbadge_color = \"red\"\n", crate::config::PAST_HELP[2])
    }

    #[test]
    fn old_help_is_refreshed_in_the_editor_and_saved_with_the_rest_untouched() {
        let fake = Fake::new("refresh-save");
        let path = fake.dir.join("config.toml");
        let old = v035_config();
        fs::write(&path, &old).unwrap();
        let refreshed = crate::config::refresh_help(&old).unwrap();
        fake.save_unchanged(1);
        let Ok(ConfigEdit::Saved(config, _, true)) = fake.edit(&path) else { panic!() };
        assert_eq!(fake.saw(1), refreshed, "the editor shows the new help");
        assert_eq!(fs::read_to_string(&path).unwrap(), refreshed);
        assert!(refreshed.starts_with(crate::config::TEMPLATE));
        assert!(refreshed.ends_with("\n[[context]]\nmatch = \"*local*\"\nbadge_color = \"red\"\n"));
        assert_eq!(config.contexts[0].pattern, "*local*");
        assert_eq!(fake.left_in(&fake.dir), ["config.toml"]);
    }

    #[test]
    fn old_help_with_a_change_of_the_users_own_is_saved_refreshed() {
        let fake = Fake::new("refresh-change");
        let path = fake.dir.join("config.toml");
        fs::write(&path, v035_config()).unwrap();
        let changed = format!("{}readonly = true\n", crate::config::TEMPLATE);
        fake.round(1, &changed);
        let Ok(ConfigEdit::Saved(config, _, true)) = fake.edit(&path) else { panic!() };
        assert_eq!(config.readonly, Some(true));
        assert_eq!(fs::read_to_string(&path).unwrap(), changed);
    }

    #[test]
    fn old_help_shown_but_not_saved_leaves_the_file_as_it_was() {
        let fake = Fake::new("refresh-quit");
        let path = fake.dir.join("config.toml");
        let old = v035_config();
        fs::write(&path, &old).unwrap();
        let before = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(fake.edit(&path), Ok(ConfigEdit::Unchanged));
        assert!(fake.saw(1).starts_with(crate::config::TEMPLATE));
        assert_eq!(fs::read(&path).unwrap(), old.as_bytes());
        assert_eq!(fs::metadata(&path).unwrap().modified().unwrap(), before);
        assert_eq!(fake.left_in(&fake.dir), ["config.toml"]);
    }

    #[test]
    fn edited_or_current_help_is_shown_as_it_is() {
        for (name, help) in [
            ("refresh-current", crate::config::TEMPLATE.to_owned()),
            ("refresh-edited", crate::config::PAST_HELP[2].replacen("# Colours", "# My colours", 1)),
        ] {
            let fake = Fake::new(name);
            let path = fake.dir.join("config.toml");
            let text = format!("{help}skin = \"dark\"\n");
            fs::write(&path, &text).unwrap();
            fake.save_unchanged(1);
            assert_eq!(fake.edit(&path), Ok(ConfigEdit::Unchanged));
            assert_eq!(fake.saw(1), text);
            let changed = format!("{help}skin = \"light\"\n");
            fake.round(2, &changed);
            let Ok(ConfigEdit::Saved(_, _, false)) = fake.edit(&path) else { panic!("{name}") };
            assert_eq!(fs::read_to_string(&path).unwrap(), changed);
        }
    }

    #[test]
    fn old_help_with_a_broken_edit_reopens_and_giving_up_writes_nothing() {
        let fake = Fake::new("refresh-broken");
        let path = fake.dir.join("config.toml");
        let old = v035_config();
        fs::write(&path, &old).unwrap();
        fake.round(1, &format!("{}skin = \"pink\"\n", crate::config::TEMPLATE));
        assert!(matches!(fake.edit(&path), Ok(ConfigEdit::Discarded(_))));
        assert_eq!(fake.rounds(), 2);
        assert_eq!(fs::read(&path).unwrap(), old.as_bytes());
    }

    #[test]
    fn a_failing_or_missing_editor_is_an_error_and_writes_nothing() {
        let fake = Fake::new("exit1");
        let path = fake.dir.join("config.toml");
        fs::write(&path, "skin = \"dark\"\n").unwrap();
        fake.round(1, "readonly = true\n");
        fs::write(fake.dir.join("ed").join("exit"), "1").unwrap();
        let err = fake.edit(&path).unwrap_err();
        assert!(err.contains("exited with") && err.contains("the config was not changed"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), "skin = \"dark\"\n");
        let missing = edit_config_with(&["/nonexistent/editor".into()], &path).unwrap_err();
        assert!(missing.starts_with("starting /nonexistent/editor"), "{missing}");
        assert_eq!(fake.left_in(&fake.dir), ["config.toml"]);
    }

    #[test]
    fn a_failed_save_keeps_the_edit_beside_the_config() {
        use std::os::unix::fs::PermissionsExt;
        let fake = Fake::new("save-fails");
        // A link into a directory that can't be written (a read-only
        // store): the edit parses, the save can't land.
        let store = fake.dir.join("store");
        fs::create_dir_all(&store).unwrap();
        fs::write(store.join("k9s.toml"), "skin = \"dark\"\n").unwrap();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o555)).unwrap();
        let path = fake.dir.join("config.toml");
        std::os::unix::fs::symlink(store.join("k9s.toml"), &path).unwrap();
        fake.round(1, "skin = \"light\"\n");
        let err = fake.edit(&path).unwrap_err();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
        let kept = fake.dir.join("config.toml.k9srs-failed");
        assert!(err.contains(&format!("saving {}", path.display())), "{err}");
        assert!(err.contains(&format!("your edit is in {}", kept.display())), "{err}");
        assert_eq!(fs::read_to_string(&kept).unwrap(), "skin = \"light\"\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), "skin = \"dark\"\n", "the real file is untouched");
        assert_eq!(fake.left_in(&fake.dir), ["config.toml", "config.toml.k9srs-failed", "store"]);
    }

    #[test]
    fn a_failed_save_with_nowhere_beside_it_keeps_the_editor_copy() {
        use std::os::unix::fs::PermissionsExt;
        let fake = Fake::new("save-fails-copy");
        let store = fake.dir.join("store");
        fs::create_dir_all(&store).unwrap();
        fs::write(store.join("k9s.toml"), "skin = \"dark\"\n").unwrap();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o555)).unwrap();
        let path = fake.dir.join("config.toml");
        std::os::unix::fs::symlink(store.join("k9s.toml"), &path).unwrap();
        // The usual place is taken by a directory.
        fs::create_dir_all(fake.dir.join("config.toml.k9srs-failed")).unwrap();
        fake.round(1, "skin = \"light\"\n");
        let err = fake.edit(&path).unwrap_err();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
        let copy = fake.dir.join(format!(".config.toml.k9s-rs-edit-{}.toml", std::process::id()));
        assert!(err.contains(&format!("your edit is in {}", copy.display())), "{err}");
        assert_eq!(fs::read_to_string(&copy).unwrap(), "skin = \"light\"\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), "skin = \"dark\"\n");
    }
}
