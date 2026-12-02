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

use crate::app::ObjectRef;
use crate::cluster::{Cluster, LogTarget, error_chain};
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
/// user gives up, as `kubectl edit` does.
pub async fn edit(cluster: &dyn Cluster, target: &ObjectRef) -> Result<String, String> {
    let obj = cluster.get(&target.kind, target.namespace.as_deref(), &target.name).await.map_err(|e| e.to_string())?;
    let original = render::yaml::for_edit(&obj)?;
    let dir = private_dir().map_err(|e| format!("creating a temp dir: {e}"))?;
    let path = dir.join(format!("{}-{}.yaml", target.kind.singular, target.name));
    let res = edit_loop(cluster, target, &path, &original).await;
    let _ = fs::remove_dir_all(&dir);
    res
}

async fn edit_loop(cluster: &dyn Cluster, target: &ObjectRef, path: &Path, original: &str) -> Result<String, String> {
    let editor = editor();
    let mut content = format!("{HEADER}{original}");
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
        content = format!("{HEADER}{}{body}", error_header(&err));
        last = Some((body, err));
    }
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

/// A shell in a container, with this terminal as its terminal.
pub async fn shell(cluster: &dyn Cluster, target: &LogTarget) -> Result<String, String> {
    let size = terminal::size().unwrap_or((80, 24));
    let where_ = match &target.container {
        Some(c) => format!("{}/{} ({c})", target.namespace, target.pod),
        None => format!("{}/{}", target.namespace, target.pod),
    };
    let mut out = tokio::io::stdout();
    let _ = out.write_all(format!("k9s-rs: shell in {where_}; exit it to come back\r\n").as_bytes()).await;
    let mut proc = cluster.shell(target, size).await.map_err(|e| format!("shell in {where_}: {e}"))?;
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
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(edit(&fake, &target)))
        });
        assert_eq!(res, Ok("edited configmap shop/web-config".into()));
        assert_eq!(*fake.changes.lock().unwrap(), vec!["replace configmaps web-config"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn no_change_is_a_cancel() {
        let (fake, target) = fake_with_cm();
        let res = with_editor("s/nothing-matches-this//", || {
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(edit(&fake, &target)))
        });
        assert_eq!(res, Ok("edit cancelled: no changes".into()));
        assert!(fake.changes.lock().unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn broken_yaml_twice_gives_up_without_applying() {
        let (fake, target) = fake_with_cm();
        // The same broken edit both times: the second round is unchanged.
        let res = with_editor("s/^data:$/data: [/", || {
            tokio::task::block_in_place(|| tokio::runtime::Handle::current().block_on(edit(&fake, &target)))
        });
        let err = res.unwrap_err();
        assert!(err.starts_with("edit cancelled; the last attempt failed: not valid YAML"), "{err}");
        assert!(fake.changes.lock().unwrap().is_empty());
    }
}
