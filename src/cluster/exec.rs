//! Credential plugins: a kubeconfig user's `exec` (`aws eks get-token`,
//! kubelogin, gke-gcloud-auth-plugin).
//!
//! kube runs a plugin with the terminal's stdin and stderr unless the
//! kubeconfig says `interactiveMode: Never`, on connect and again on every
//! token refresh. k9s-rs always tells it so, in memory ([`quiet`]): kube
//! then closes the plugin's stdin and captures its stderr, and the TUI is
//! never written over. A plugin that needs a login gets the terminal from
//! k9s-rs itself ([`run_interactive`]), only when that's safe: before the
//! TUI starts, or with the TUI suspended (`L`).

use std::error::Error as StdError;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use kube::client::AuthError;
use kube::config::{Config, ExecConfig, ExecInteractiveMode};
use tower::BoxError;
use tower::util::MapErrLayer;

/// A credential plugin failed, on connect or on a token refresh.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ExecFailure {
    pub context: String,
    /// The plugin's own first error line, after its name, such as
    /// `aws: Token has expired and refresh failed`.
    pub message: String,
    /// The kubeconfig lets the plugin be interactive (no
    /// `interactiveMode: Never`): `L` may run it with the terminal.
    pub interactive: bool,
    /// It ran and failed, so a login may fix it; false when it couldn't
    /// start (not installed) or printed no credential.
    pub ran: bool,
}

/// Makes kube run the context's plugin, if it has one, without the
/// terminal: input closed, output captured. Says whether the kubeconfig
/// itself lets it be interactive. Only `config` changes, never a file.
pub fn quiet(config: &mut Config) -> bool {
    let Some(exec) = config.auth_info.exec.as_mut() else { return false };
    let interactive = exec.interactive_mode != Some(ExecInteractiveMode::Never);
    exec.interactive_mode = Some(ExecInteractiveMode::Never);
    interactive
}

/// What a plugin failure says, if `err` is one (anywhere in its chain):
/// its first error line, after `command`'s name (else "credential
/// plugin"), and whether it ran (see [`ExecFailure::ran`]).
pub fn describe(err: &(dyn StdError + 'static), command: Option<&str>) -> Option<(String, bool)> {
    let auth = std::iter::successors(Some(err), |&e| e.source()).find_map(|e| e.downcast_ref::<AuthError>())?;
    let (what, ran) = match auth {
        AuthError::AuthExecRun { out, .. } => {
            // stderr only: stdout is where a credential would be.
            let line =
                String::from_utf8_lossy(&out.stderr).lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned);
            (line.unwrap_or_else(|| format!("exited with {}", out.status)), true)
        }
        AuthError::AuthExecStart(e) if e.kind() == std::io::ErrorKind::NotFound => ("command not found".into(), false),
        AuthError::AuthExecStart(e) => (format!("couldn't start: {e}"), false),
        AuthError::AuthExecParse(e) => (format!("printed no credential: {e}"), false),
        _ => return None,
    };
    Some((format!("{}: {what}", name(command)), ran))
}

/// What a plugin is called in messages: its command's file name.
fn name(command: Option<&str>) -> &str {
    command.map(|c| c.rsplit('/').next().unwrap_or(c)).filter(|n| !n.is_empty()).unwrap_or("credential plugin")
}

/// The context's [`ExecFailure`], if `err` is a failure of its plugin.
pub fn failure(
    err: &(dyn StdError + 'static),
    context: &str,
    exec: Option<&ExecConfig>,
    interactive: bool,
) -> Option<ExecFailure> {
    let (message, ran) = describe(err, exec.and_then(|e| e.command.as_deref()))?;
    Some(ExecFailure { context: context.to_owned(), message, interactive, ran })
}

/// Runs the plugin as kube would (command, args, env, `KUBERNETES_EXEC_INFO`),
/// but with the terminal's stdin and stderr, so the user can log in. Its
/// stdout, the credential, is captured and dropped: the plugin caches it,
/// and the next quiet run picks it up.
pub fn run_interactive(exec: &ExecConfig) -> Result<(), String> {
    let command = exec.command.as_deref().ok_or("the credential plugin has no command")?;
    let mut cmd = Command::new(command);
    cmd.args(exec.args.iter().flatten());
    for env in exec.env.iter().flatten() {
        if let (Some(name), Some(value)) = (env.get("name"), env.get("value")) {
            cmd.env(name, value);
        }
    }
    let mut spec = serde_json::json!({ "interactive": true });
    if exec.provide_cluster_info {
        let cluster = exec.cluster.as_ref().ok_or("the kubeconfig gives the plugin no cluster info")?;
        spec["cluster"] = serde_json::to_value(cluster).map_err(|e| e.to_string())?;
    }
    let info = serde_json::json!({ "kind": "ExecCredential", "apiVersion": exec.api_version, "spec": spec });
    cmd.env("KUBERNETES_EXEC_INFO", info.to_string());
    for env in exec.drop_env.iter().flatten() {
        cmd.env_remove(env);
    }
    let name = name(Some(command));
    let out = cmd
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit())
        .stdout(Stdio::piped())
        .output()
        .map_err(|e| format!("starting {name}: {e}"))?;
    if !out.status.success() {
        return Err(format!("{name} exited with {}", out.status));
    }
    Ok(())
}

/// The startup connect: quiet first. When that fails because the plugin
/// ran and failed, and it may be interactive, `login` runs it once with
/// the terminal, then quiet again. Anything else fails as it is: a plugin
/// that can't start isn't retried.
pub fn login_then_retry<T>(
    mut quiet: impl FnMut() -> anyhow::Result<T>,
    login: impl FnOnce(&ExecFailure) -> Result<(), String>,
) -> anyhow::Result<T> {
    let err = match quiet() {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    let Some(failed) = err.downcast_ref::<ExecFailure>().filter(|f| f.ran && f.interactive) else { return Err(err) };
    login(failed).map_err(|why| anyhow::anyhow!("{}; logging in: {why}", failed.message))?;
    quiet()
}

/// Where a cluster's client notes its plugin's failures on token refresh.
pub type FailureSlot = Arc<Mutex<Option<ExecFailure>>>;

/// A client layer that notes, in `slot`, a request that failed because the
/// plugin did (a token refresh), as `template` with the plugin's message.
pub fn record_layer(
    slot: FailureSlot,
    template: ExecFailure,
    command: Option<String>,
) -> MapErrLayer<impl Fn(BoxError) -> BoxError + Clone> {
    MapErrLayer::new(move |e: BoxError| {
        if let Some((message, ran)) = describe(&*e, command.as_deref()) {
            tracing::warn!(context = %template.context, "credential plugin: {message}");
            *slot.lock().unwrap_or_else(|p| p.into_inner()) = Some(ExecFailure { message, ran, ..template.clone() });
        }
        e
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    /// A fresh temp dir for one test.
    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("k9srs-exec-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// An executable script `name` in `dir`.
    pub(crate) fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn exec_config(command: &Path, mode: Option<ExecInteractiveMode>) -> ExecConfig {
        ExecConfig {
            api_version: Some("client.authentication.k8s.io/v1beta1".into()),
            command: Some(command.display().to_string()),
            args: Some(vec!["eks".into(), "get-token".into()]),
            env: Some(vec![[("name".to_string(), "FOO".to_string()), ("value".into(), "bar".into())].into()]),
            drop_env: None,
            install_hint: None,
            interactive_mode: mode,
            provide_cluster_info: false,
            cluster: None,
            other: Default::default(),
        }
    }

    fn config_with(exec: Option<ExecConfig>) -> Config {
        let mut config = Config::new("https://127.0.0.1:1".parse().unwrap());
        config.auth_info.exec = exec;
        config
    }

    #[test]
    fn quiet_sets_never_and_says_whether_the_kubeconfig_allowed_a_terminal() {
        let plugin = Path::new("/bin/true");
        for (mode, interactive) in [
            (None, true),
            (Some(ExecInteractiveMode::IfAvailable), true),
            (Some(ExecInteractiveMode::Always), true),
            (Some(ExecInteractiveMode::Never), false),
        ] {
            let mut config = config_with(Some(exec_config(plugin, mode.clone())));
            assert_eq!(quiet(&mut config), interactive, "{mode:?}");
            assert_eq!(config.auth_info.exec.unwrap().interactive_mode, Some(ExecInteractiveMode::Never), "{mode:?}");
        }
        // No plugin: nothing to change.
        let mut config = config_with(None);
        assert!(!quiet(&mut config));
        assert!(config.auth_info.exec.is_none());
    }

    /// What kube says when a quiet plugin fails: the error carries its
    /// captured stderr, of which the first line is shown, after its name.
    #[test]
    fn a_failing_quiet_plugins_stderr_is_captured_and_its_first_line_shown() {
        let d = dir("quiet");
        let aws =
            script(&d, "aws", "echo >&2; echo 'Token has expired and refresh failed' >&2; echo 'more' >&2; exit 255");
        let mut config = config_with(Some(exec_config(&aws, None)));
        quiet(&mut config);
        let err = kube::Client::try_from(config).err().expect("the plugin fails");
        let (message, ran) = describe(&err, Some(&aws.display().to_string())).expect("a plugin failure");
        assert_eq!(message, "aws: Token has expired and refresh failed");
        assert!(ran);
        // Without the command, it's named generically.
        let (message, _) = describe(&err, None).unwrap();
        assert_eq!(message, "credential plugin: Token has expired and refresh failed");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_plugin_that_cannot_start_is_not_a_login_problem() {
        let missing = Path::new("/nonexistent/k9srs/aws");
        let mut config = config_with(Some(exec_config(missing, None)));
        quiet(&mut config);
        let err = kube::Client::try_from(config).err().expect("the plugin can't start");
        let f = failure(&err, "eks", Some(&exec_config(missing, None)), true).expect("a plugin failure");
        assert_eq!(f.message, "aws: command not found");
        assert!(!f.ran && f.interactive);
        assert_eq!(f.context, "eks");
    }

    #[test]
    fn a_silent_failure_says_how_it_exited_and_other_errors_are_not_plugin_failures() {
        let d = dir("silent");
        let plugin = script(&d, "kubelogin", "exit 3");
        let mut config = config_with(Some(exec_config(&plugin, None)));
        quiet(&mut config);
        let err = kube::Client::try_from(config).err().unwrap();
        let (message, ran) = describe(&err, Some("kubelogin")).unwrap();
        assert!(message.starts_with("kubelogin: exited with") && message.contains('3'), "{message}");
        assert!(ran);
        assert_eq!(describe(&std::io::Error::other("nope"), None), None);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn the_interactive_run_is_the_same_command_args_and_env_as_kubes() {
        let d = dir("interactive");
        let out = d.join("out");
        let plugin = script(
            &d,
            "aws",
            &format!(
                "printf '%s\\n' \"$*\" \"$FOO\" \"$KUBERNETES_EXEC_INFO\" > '{}'; echo '{{\"secret\":1}}'",
                out.display()
            ),
        );
        run_interactive(&exec_config(&plugin, None)).unwrap();
        let seen = std::fs::read_to_string(&out).unwrap();
        let lines: Vec<&str> = seen.lines().collect();
        assert_eq!(lines[0], "eks get-token");
        assert_eq!(lines[1], "bar");
        let info: serde_json::Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(info["kind"], "ExecCredential");
        assert_eq!(info["apiVersion"], "client.authentication.k8s.io/v1beta1");
        assert_eq!(info["spec"]["interactive"], true);
        // A failure says how it exited.
        let failing = script(&d, "fails", "exit 2");
        let err = run_interactive(&exec_config(&failing, None)).unwrap_err();
        assert!(err.contains("fails") && err.contains('2'), "{err}");
        std::fs::remove_dir_all(d).unwrap();
    }

    fn failed(ran: bool, interactive: bool) -> anyhow::Error {
        anyhow::Error::new(ExecFailure { context: "eks".into(), message: "aws: expired".into(), interactive, ran })
            .context("connecting")
    }

    #[test]
    fn startup_tries_quiet_then_logs_in_once_then_quiet_again() {
        let calls = RefCell::new(Vec::new());
        let res = login_then_retry(
            || {
                calls.borrow_mut().push("quiet");
                if calls.borrow().len() == 1 { Err(failed(true, true)) } else { Ok(7) }
            },
            |f| {
                assert_eq!(f.message, "aws: expired");
                calls.borrow_mut().push("login");
                Ok(())
            },
        );
        assert_eq!(res.unwrap(), 7);
        assert_eq!(*calls.borrow(), ["quiet", "login", "quiet"]);
    }

    #[test]
    fn startup_logs_in_only_when_it_may_help() {
        for (err, why) in [
            (failed(true, false), "interactiveMode: Never"),
            (failed(false, true), "the plugin can't start"),
            (anyhow::anyhow!("connection refused"), "not a plugin failure"),
        ] {
            let calls = RefCell::new(Vec::new());
            let mut err = Some(err);
            let res: anyhow::Result<()> = login_then_retry(
                || {
                    calls.borrow_mut().push("quiet");
                    Err(err.take().unwrap_or_else(|| anyhow::anyhow!("again")))
                },
                |_| {
                    calls.borrow_mut().push("login");
                    Ok(())
                },
            );
            assert!(res.is_err(), "{why}");
            assert_eq!(*calls.borrow(), ["quiet"], "{why}");
        }
    }

    #[test]
    fn a_failed_login_is_one_error_with_no_second_try() {
        let calls = RefCell::new(Vec::new());
        let res: anyhow::Result<()> = login_then_retry(
            || {
                calls.borrow_mut().push("quiet");
                Err(failed(true, true))
            },
            |_| {
                calls.borrow_mut().push("login");
                Err("aws exited with exit status: 1".into())
            },
        );
        let msg = format!("{:#}", res.unwrap_err());
        assert!(msg.contains("aws: expired") && msg.contains("exit status: 1"), "{msg}");
        assert_eq!(*calls.borrow(), ["quiet", "login"]);
    }
}
