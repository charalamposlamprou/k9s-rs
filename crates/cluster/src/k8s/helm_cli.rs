//! `helm rollback`, the only `helm` k9s-rs runs: hooks, history and waiting
//! are better left to it.
//!
//! It is given the kubeconfig and the context's name, so [`HelmCli::ready`]
//! first checks that they still lead to the server k9s-rs is connected to.

use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::Read as _;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context as _, Result, bail, ensure};
use kube::config::Kubeconfig;

pub struct HelmCli<'a> {
    pub kubeconfig: Option<&'a Path>,
    pub context: &'a str,
    /// Where `helm` is looked for; `PATH` if `None`.
    pub search: Option<OsString>,
}

/// Variables that would lead `helm` elsewhere than the context does.
const OVERRIDES: [&str; 7] = [
    "HELM_KUBEAPISERVER",
    "HELM_KUBETOKEN",
    "HELM_KUBECAFILE",
    "HELM_KUBETLS_SERVER_NAME",
    "HELM_KUBEINSECURE_SKIP_TLS_VERIFY",
    "HELM_KUBEASUSER",
    "HELM_KUBEASGROUPS",
];

/// The server the kubeconfig names for a context.
pub fn server_of(kubeconfig: &Kubeconfig, context: &str) -> Option<String> {
    let named = kubeconfig.contexts.iter().find(|c| c.name == context)?;
    let cluster = &named.context.as_ref()?.cluster;
    kubeconfig.clusters.iter().find(|c| c.name == *cluster)?.cluster.as_ref()?.server.clone()
}

/// A `helm` that was started, and where it writes its errors.
struct Running {
    child: Child,
    said: File,
}

/// A file with no name for `helm`'s stderr, to write and to read. Not a pipe:
/// when k9s-rs quits, `helm` would be killed by the next warning it prints,
/// and the release would stay locked.
fn unnamed_file() -> std::io::Result<(File, File)> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!("k9s-rs-helm-said-{}-{n}", std::process::id()));
    let write = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    let read = File::open(&path);
    // Open, it stays until both are closed.
    fs::remove_file(&path)?;
    Ok((write, read?))
}

impl HelmCli<'_> {
    /// `helm`, when it is there and the context still leads to `server`.
    pub fn ready(&self, server: &str) -> Result<PathBuf> {
        let search = self.search.clone().or_else(|| std::env::var_os("PATH")).unwrap_or_default();
        let runs = |p: &PathBuf| {
            fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        };
        let helm = std::env::split_paths(&search).map(|d| d.join("helm")).find(runs);
        let helm = helm.context("helm isn't installed (not on the PATH)")?;
        let context = self.context;
        let now = server_of(&super::kubeconfig::read_plain(self.kubeconfig)?, context)
            .with_context(|| {
                format!("helm needs a context, and the kubeconfig has none named {context}")
            })?;
        ensure!(
            now.trim_end_matches('/') == server.trim_end_matches('/'),
            "the kubeconfig's {context} leads to another server now ({now})"
        );
        Ok(helm)
    }

    fn start(&self, helm: &Path, namespace: &str, name: &str, revision: i64) -> Result<Running> {
        let (write, said) = unnamed_file().context("a file for what helm says")?;
        let mut command = Command::new(helm);
        command.args(["rollback", "--kube-context", self.context, "--namespace", namespace]);
        if let Some(path) = self.kubeconfig {
            command.arg("--kubeconfig").arg(path);
        }
        command.args(["--", name, &revision.to_string()]);
        for name in OVERRIDES {
            command.env_remove(name);
        }
        // Where the records k9s-rs shows are.
        command.env("HELM_DRIVER", "secret");
        command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(write);
        // In a group of its own: closing the terminal doesn't stop it.
        command.process_group(0);
        let child = command.spawn().context("running helm")?;
        Ok(Running { child, said })
    }

    /// Runs it to its end; the error is what `helm` said. After `patience`
    /// it is left to go on: stopped halfway, a release stays locked.
    pub fn rollback(
        &self,
        helm: &Path,
        namespace: &str,
        name: &str,
        revision: i64,
        patience: Duration,
    ) -> Result<()> {
        let Running { mut child, mut said } = self.start(helm, namespace, name, revision)?;
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let status = child.wait();
            let mut text = Vec::new();
            let _ = said.read_to_end(&mut text);
            let _ = tx.send((status, String::from_utf8_lossy(&text).into_owned()));
        });
        let Ok((status, said)) = rx.recv_timeout(patience) else {
            bail!("helm is still at it: the revisions show how it ends");
        };
        let status = status.context("running helm")?;
        if status.success() {
            return Ok(());
        }
        // Past its warnings, on the kubeconfig's permissions say.
        let error = said.lines().rev().find_map(|l| l.trim().strip_prefix("Error: "));
        let first = || said.lines().map(str::trim).find(|l| !l.is_empty());
        bail!("helm: {}", error.or_else(first).map_or_else(|| status.to_string(), String::from))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "https://127.0.0.1:6443";
    const PATIENCE: Duration = Duration::from_secs(20);

    struct Dir(PathBuf);

    impl Dir {
        /// A kubeconfig with the context `dev`, and a `helm` that runs
        /// `script`.
        fn new(name: &str, script: Option<&str>) -> Dir {
            let dir =
                std::env::temp_dir().join(format!("k9s-rs-helm-{}-{name}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(dir.join("bin")).unwrap();
            let config = format!(
                "clusters: [{{name: c, cluster: {{server: '{SERVER}'}}}}]\n\
                 contexts: [{{name: dev, context: {{cluster: c, user: u}}}}]\n\
                 users: [{{name: u, user: {{token: t}}}}]\n"
            );
            fs::write(dir.join("config"), config).unwrap();
            if let Some(script) = script {
                let helm = dir.join("bin/helm");
                fs::write(&helm, format!("#!/bin/sh\ncd '{}'\n{script}\n", dir.display())).unwrap();
                fs::set_permissions(&helm, fs::Permissions::from_mode(0o755)).unwrap();
            }
            Dir(dir)
        }

        fn run(&self, context: &str, server: &str, patience: Duration) -> Result<()> {
            let config = self.0.join("config");
            let search = [self.0.join("bin"), "/usr/bin".into(), "/bin".into()];
            let cli = HelmCli {
                kubeconfig: Some(&config),
                context,
                search: Some(std::env::join_paths(search).unwrap()),
            };
            cli.rollback(&cli.ready(server)?, "shop", "web", 2, patience)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn it_runs_where_we_are_connected_to_only() {
        let dir = Dir::new("ready", Some("echo \"$HELM_DRIVER $*\" >> calls"));
        dir.run("dev", &format!("{SERVER}/"), PATIENCE).unwrap();
        let call = format!(
            "secret rollback --kube-context dev --namespace shop --kubeconfig {} -- web 2\n",
            dir.0.join("config").display()
        );
        assert_eq!(fs::read_to_string(dir.0.join("calls")).unwrap(), call);

        let e = dir.run("dev", "https://127.0.0.1:7443", PATIENCE).unwrap_err().to_string();
        assert_eq!(e, format!("the kubeconfig's dev leads to another server now ({SERVER})"));
        let e = dir.run("other", SERVER, PATIENCE).unwrap_err().to_string();
        assert_eq!(e, "helm needs a context, and the kubeconfig has none named other");
        // k9s-rs connects to a cluster and a user of one name; helm can't.
        let pair = "clusters: [{name: eks, cluster: {server: 'https://127.0.0.1:6443'}}]\n\
                    users: [{name: eks, user: {token: t}}]\n";
        let eks = Dir::new("pair", Some("touch ran"));
        fs::write(eks.0.join("config"), pair).unwrap();
        let e = eks.run("eks", SERVER, PATIENCE).unwrap_err().to_string();
        assert_eq!(e, "helm needs a context, and the kubeconfig has none named eks");
        assert!(!eks.0.join("ran").exists());
        assert_eq!(fs::read_to_string(dir.0.join("calls")).unwrap(), call, "not run again");

        let e = Dir::new("none", None).run("dev", SERVER, PATIENCE).unwrap_err().to_string();
        assert_eq!(e, "helm isn't installed (not on the PATH)");
    }

    #[test]
    fn what_helm_says_is_the_error_past_its_warnings() {
        let script = "echo 'WARNING: kubeconfig is group-readable' >&2\necho 'Error: release: not found' >&2\nexit 1";
        let e = Dir::new("fails", Some(script)).run("dev", SERVER, PATIENCE).unwrap_err();
        assert_eq!(e.to_string(), "helm: release: not found");
        let e = Dir::new("mute", Some("exit 3")).run("dev", SERVER, PATIENCE).unwrap_err();
        assert!(e.to_string().contains("exit status: 3"), "{e}");
    }

    /// It prints warnings, even when all goes well: with nobody there to read
    /// them it mustn't end before the release is unlocked.
    #[test]
    fn it_finishes_though_it_prints_after_k9s_rs_has_quit() {
        let script = "sleep 1\necho 'W1227 would violate PodSecurity' >&2\necho done > finished";
        let dir = Dir::new("quit", Some(script));
        let config = dir.0.join("config");
        let cli = HelmCli { kubeconfig: Some(&config), context: "dev", search: None };
        // What quitting does: everything held of it is closed.
        drop(cli.start(&dir.0.join("bin/helm"), "shop", "web", 2).unwrap());
        let by = std::time::Instant::now() + Duration::from_secs(8);
        while !dir.0.join("finished").exists() && std::time::Instant::now() < by {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(dir.0.join("finished").exists());
    }

    #[test]
    fn a_slow_one_is_left_to_finish() {
        let dir = Dir::new("slow", Some("sleep 1\necho done > finished"));
        let e = dir.run("dev", SERVER, Duration::from_millis(100)).unwrap_err().to_string();
        assert_eq!(e, "helm is still at it: the revisions show how it ends");
        let by = std::time::Instant::now() + PATIENCE;
        while !dir.0.join("finished").exists() && std::time::Instant::now() < by {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(dir.0.join("finished").exists());
    }
}
