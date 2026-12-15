//! Deleting a context (or a cluster + user pair) from the kubeconfig, on
//! `ctrl-d` in `:ctx`: the only place k9s-rs writes the kubeconfig, and
//! only by `kubectl config delete-*`, after a backup of every file in use.
//!
//! What goes is planned from the file as it is ([`plan`]), shown in the
//! confirm, and planned again right before the change: if the kubeconfig
//! changed meanwhile, nothing is done.

use std::ffi::OsString;
use std::io::{Read as _, Write as _};
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kube::config::Kubeconfig;

/// The most each `kubectl config …` may take.
pub const KUBECTL_TIMEOUT: Duration = Duration::from_secs(10);

/// What the confirm says when the context is the current one.
pub const CURRENT_NOTE: &str = "this is the current context; k9s-rs stays connected until you switch";

/// What deleting a picker row removes from the kubeconfig.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    /// The row: a context, or a pair's cluster name.
    pub name: String,
    /// The context entry goes (a real context; a pair has none).
    pub context: bool,
    /// The cluster entry, when nothing else uses it.
    pub cluster: Option<String>,
    /// The user entry, when nothing else uses it.
    pub user: Option<String>,
    /// The kubeconfig's current context is this one.
    pub current: bool,
}

impl Removal {
    /// What goes, one entry a line, for the confirm.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.context {
            lines.push(format!("context {}", self.name));
        }
        lines.extend(self.cluster.iter().map(|c| format!("cluster {c}")));
        lines.extend(self.user.iter().map(|u| format!("user {u}")));
        lines
    }

    /// What goes, on one line: `context a, cluster b, user c`.
    pub fn what(&self) -> String {
        self.lines().join(", ")
    }

    /// The `kubectl config` commands that remove it, in order: each a
    /// verb and a name.
    pub fn commands(&self) -> Vec<(&'static str, String)> {
        let mut out = Vec::new();
        if self.context {
            out.push(("delete-context", self.name.clone()));
        }
        out.extend(self.cluster.iter().map(|c| ("delete-cluster", c.clone())));
        out.extend(self.user.iter().map(|u| ("delete-user", u.clone())));
        out
    }

    /// The entries it removes, as what the kubeconfig names them under.
    fn entries(&self) -> Vec<(Entry, &str)> {
        let mut out = Vec::new();
        if self.context {
            out.push((Entry::Context, self.name.as_str()));
        }
        out.extend(self.cluster.iter().map(|c| (Entry::Cluster, c.as_str())));
        out.extend(self.user.iter().map(|u| (Entry::User, u.as_str())));
        out
    }
}

#[derive(Clone, Copy)]
enum Entry {
    Context,
    Cluster,
    User,
}

impl Entry {
    fn in_file(self, k: &Kubeconfig, name: &str) -> bool {
        match self {
            Entry::Context => k.contexts.iter().any(|c| c.name == name),
            Entry::Cluster => k.clusters.iter().any(|c| c.name == name),
            Entry::User => k.auth_infos.iter().any(|u| u.name == name),
        }
    }
}

/// Why a delete didn't (wholly) happen: the flash. `partial`: some entries
/// are gone already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failed {
    pub message: String,
    pub partial: bool,
}

impl From<String> for Failed {
    fn from(message: String) -> Self {
        Self { message, partial: false }
    }
}

impl From<&str> for Failed {
    fn from(message: &str) -> Self {
        Self { message: message.into(), partial: false }
    }
}

/// What deleting `name` removes, from the kubeconfig as the file has it
/// (without k9s-rs's pairs): a context, with its cluster and its user only
/// if no other context uses them (nor a pair, a cluster with a user of its
/// name that no context uses); or a pair's cluster, and its user unless a
/// context uses it. Never an entry the file doesn't have.
pub fn plan(kubeconfig: &Kubeconfig, name: &str) -> Result<Removal, String> {
    let contexts = &kubeconfig.contexts;
    let has_cluster = |c: &str| kubeconfig.clusters.iter().any(|n| n.name == c);
    let has_user = |u: &str| kubeconfig.auth_infos.iter().any(|n| n.name == u);
    // Whether a context other than `skip` uses the cluster / the user.
    let cluster_used = |cluster: &str, skip: Option<&str>| {
        contexts
            .iter()
            .any(|c| Some(c.name.as_str()) != skip && c.context.as_ref().is_some_and(|c| c.cluster == cluster))
    };
    let user_used = |user: &str, skip: Option<&str>| {
        contexts.iter().any(|c| {
            Some(c.name.as_str()) != skip && c.context.as_ref().is_some_and(|c| c.user.as_deref() == Some(user))
        })
    };
    // A pair k9s-rs lists (or would, without `skip`): it holds its cluster
    // and its user too.
    let paired = |cluster: &str, skip: Option<&str>| {
        has_cluster(cluster)
            && has_user(cluster)
            && !contexts.iter().any(|c| c.name == cluster && Some(c.name.as_str()) != skip)
            && !cluster_used(cluster, skip)
    };
    let current = kubeconfig.current_context.as_deref() == Some(name);
    if let Some(named) = contexts.iter().find(|c| c.name == name) {
        let ctx = named.context.as_ref();
        let skip = Some(name);
        let cluster =
            (ctx.map(|c| c.cluster.clone())).filter(|c| !c.is_empty() && has_cluster(c) && !cluster_used(c, skip));
        // Its own cluster goes with it, so a pair of that name goes too.
        let user = (ctx.and_then(|c| c.user.clone())).filter(|u| {
            !u.is_empty()
                && has_user(u)
                && !user_used(u, skip)
                && (cluster.as_deref() == Some(u.as_str()) || !paired(u, skip))
        });
        return Ok(Removal { name: name.to_owned(), context: true, cluster, user, current });
    }
    if paired(name, None) {
        let user = Some(name.to_owned()).filter(|u| !user_used(u, None));
        return Ok(Removal { name: name.to_owned(), context: false, cluster: Some(name.to_owned()), user, current });
    }
    Err(format!("{name} is no longer in the kubeconfig: nothing changed"))
}

/// Where the kubeconfig is read from and written to: `--kubeconfig`, else
/// each file of `KUBECONFIG`, else `~/.kube/config`; and the `kubectl`
/// that writes it.
#[derive(Debug, Clone, Default)]
pub struct Source {
    /// `--kubeconfig`.
    pub path: Option<PathBuf>,
    /// `KUBECONFIG`, as k9s-rs was started with it.
    pub env: Option<OsString>,
    pub home: Option<PathBuf>,
    /// The `kubectl` to run: looked up on `search_path` (else `PATH`)
    /// unless it has a `/`.
    pub kubectl: OsString,
    pub search_path: Option<OsString>,
    /// Each kubectl's limit: [`KUBECTL_TIMEOUT`] unless set (tests).
    pub timeout: Option<Duration>,
}

impl Source {
    /// As k9s-rs was started: `--kubeconfig`, its environment.
    pub fn from_env(path: Option<PathBuf>) -> Self {
        Self {
            path,
            env: std::env::var_os("KUBECONFIG").filter(|v| !v.is_empty()),
            home: std::env::var_os("HOME").map(PathBuf::from),
            kubectl: "kubectl".into(),
            search_path: None,
            timeout: None,
        }
    }

    /// With several files, each entry `removal` removes must be in one
    /// only: kubectl deletes the first file's, and another file's of the
    /// same name would take its place.
    pub fn check(&self, removal: &Removal) -> Result<(), String> {
        let files = self.files();
        if files.len() < 2 {
            return Ok(());
        }
        let read: Vec<(PathBuf, Kubeconfig)> = (files.into_iter())
            .map(|f| {
                Kubeconfig::read_from(&f).map(|k| (f.clone(), k)).map_err(|e| format!("reading {}: {e}", f.display()))
            })
            .collect::<Result<_, _>>()?;
        for (entry, name) in removal.entries() {
            let mut holding = read.iter().filter(|(_, k)| entry.in_file(k, name));
            if let (Some(_), Some((second, _))) = (holding.next(), holding.next()) {
                return Err(format!(
                    "{name} is also in {}: kubectl removes only the first; nothing changed",
                    second.display()
                ));
            }
        }
        Ok(())
    }

    /// Every kubeconfig file in use that exists.
    pub fn files(&self) -> Vec<PathBuf> {
        if let Some(p) = &self.path {
            return vec![p.clone()];
        }
        if let Some(env) = &self.env {
            let mut files: Vec<PathBuf> = Vec::new();
            for p in std::env::split_paths(env).filter(|p| !p.as_os_str().is_empty() && p.is_file()) {
                if !files.contains(&p) {
                    files.push(p);
                }
            }
            return files;
        }
        self.home.iter().map(|h| h.join(".kube").join("config")).filter(|p| p.is_file()).collect()
    }

    /// The kubeconfig as kubectl sees it: its files merged, first wins.
    pub fn read(&self) -> Result<Kubeconfig, String> {
        let mut merged: Option<Kubeconfig> = None;
        for f in self.files() {
            let k = Kubeconfig::read_from(&f).map_err(|e| format!("reading {}: {e}", f.display()))?;
            merged = Some(match merged {
                None => k,
                Some(m) => m.merge(k).map_err(|e| format!("reading {}: {e}", f.display()))?,
            });
        }
        merged.ok_or_else(|| "no kubeconfig file found".to_owned())
    }

    /// The `kubectl` that would run, if it's there.
    fn kubectl(&self) -> Option<PathBuf> {
        let program = Path::new(&self.kubectl);
        if program.components().count() > 1 {
            return executable(program).then(|| program.to_owned());
        }
        let search = self.search_path.clone().or_else(|| std::env::var_os("PATH"))?;
        std::env::split_paths(&search).map(|d| d.join(program)).find(|p| executable(p))
    }

    /// `kubectl config <verb> [--kubeconfig P] -- <name>`: after `--`, a
    /// name like `-h` is a name, not an option.
    fn command(&self, kubectl: &Path, verb: &str, name: &str) -> Command {
        let mut cmd = Command::new(kubectl);
        cmd.args(["config", verb]);
        if let Some(p) = &self.path {
            cmd.arg("--kubeconfig").arg(p);
        }
        cmd.arg("--").arg(name);
        match &self.env {
            Some(env) => cmd.env("KUBECONFIG", env),
            None => cmd.env_remove("KUBECONFIG"),
        };
        if let Some(home) = &self.home {
            cmd.env("HOME", home);
        }
        if let Some(path) = &self.search_path {
            cmd.env("PATH", path);
        }
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
        cmd
    }
}

fn executable(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Deletes what `confirmed` lists: if the kubeconfig still plans the same,
/// backs up every file in use (`<name>.k9s-rs-<stamp>.bak`, mode 0600),
/// then runs `kubectl config delete-*` for each entry, stopping at the
/// first failure. What it says is the flash: `Ok` (`deleted … (backup:
/// …)`) or [`Failed`] (`kubectl …: …`, with what was done already, or why
/// nothing changed).
pub fn delete(source: &Source, confirmed: &Removal, stamp: &str) -> Result<String, Failed> {
    let now = plan(&source.read()?, &confirmed.name)?;
    if now != *confirmed {
        return Err(format!("the kubeconfig changed since the confirm ({}): nothing changed", now.what()).into());
    }
    source.check(confirmed)?;
    let Some(kubectl) = source.kubectl() else { return Err("kubectl not found: nothing changed".into()) };
    let mut backups = Vec::new();
    for f in source.files() {
        match backup(&f, stamp) {
            Ok(b) => backups.push(b),
            Err(e) => {
                // Nothing changed: no backups of it either.
                backups.iter().for_each(|b| _ = std::fs::remove_file(b));
                return Err(format!("backing up {}: {e}: nothing changed", f.display()).into());
            }
        }
    }
    let backups = backups.iter().map(|b| b.display().to_string()).collect::<Vec<_>>().join(", ");
    let timeout = source.timeout.unwrap_or(KUBECTL_TIMEOUT);
    let mut done: Vec<String> = Vec::new();
    for ((verb, name), line) in confirmed.commands().into_iter().zip(confirmed.lines()) {
        if let Err(e) = run(source.command(&kubectl, verb, &name), &format!("kubectl config {verb} {name}"), timeout) {
            return Err(match done.is_empty() {
                true => e.into(),
                false => {
                    Failed { message: format!("{e} (done: {}; backup: {backups})", done.join(", ")), partial: true }
                }
            });
        }
        done.push(line);
    }
    Ok(format!("deleted {} (backup: {backups})", confirmed.what()))
}

/// One `kubectl config …` (`what`), within `timeout`; its error is its
/// stderr's first line, read as it comes (a full pipe never blocks it).
fn run(mut cmd: Command, what: &str, timeout: Duration) -> Result<(), String> {
    let mut child = cmd.spawn().map_err(|e| format!("{what}: {e}"))?;
    let mut pipe = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut stderr = String::new();
        if let Some(e) = pipe.as_mut() {
            let _ = e.read_to_string(&mut stderr);
        }
        stderr
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait().map_err(|e| format!("{what}: {e}"))? {
            Some(status) => break status,
            None if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let after = match timeout.as_secs() {
                    0 => format!("{} ms", timeout.as_millis()),
                    s => format!("{s} s"),
                };
                return Err(format!("{what}: timed out after {after}"));
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    };
    if status.success() {
        return Ok(());
    }
    let stderr = reader.join().unwrap_or_default();
    let line = stderr.lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned);
    Err(format!("{what}: {}", line.unwrap_or_else(|| format!("exited with {status}"))))
}

/// A copy of `file` beside it, `<name>.k9s-rs-<stamp>.bak`, readable by
/// the owner only; never over an existing one.
fn backup(file: &Path, stamp: &str) -> std::io::Result<PathBuf> {
    let data = std::fs::read(file)?;
    let name = file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "config".into());
    let dir = file.parent().unwrap_or(Path::new("."));
    for n in 1.. {
        let suffix = if n == 1 { String::new() } else { format!("-{n}") };
        let path = dir.join(format!("{name}.k9s-rs-{stamp}{suffix}.bak"));
        let mut out = match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            other => other?,
        };
        let written = (|| {
            out.write_all(&data)?;
            out.sync_all()?;
            // Whatever the umask made of it.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
        })();
        if let Err(e) = written {
            // Not a backup: don't leave it looking like one.
            let _ = std::fs::remove_file(&path);
            return Err(e);
        }
        return Ok(path);
    }
    unreachable!()
}

/// Now, as the backup's name has it: `YYYYMMDD-HHMMSS`, local time.
pub fn stamp_now() -> String {
    let now = k8s_openapi::jiff::Zoned::now();
    now.strftime("%Y%m%d-%H%M%S").to_string()
}

#[cfg(test)]
mod tests;
