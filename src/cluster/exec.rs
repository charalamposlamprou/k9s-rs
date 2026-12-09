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
use std::future::Future;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use futures::future::BoxFuture;
use kube::client::AuthError;
use kube::config::{Config, ExecConfig, ExecInteractiveMode};
use tower::{BoxError, Layer, Service};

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
    let chain = || std::iter::successors(Some(err), |&e| e.source());
    // One the client's breaker already put into words.
    if let Some(f) = chain().find_map(|e| e.downcast_ref::<ExecFailure>()) {
        return Some((f.message.clone(), f.ran));
    }
    let auth = chain().find_map(|e| e.downcast_ref::<AuthError>())?;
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
/// but with the terminal, so the user can log in: stdin and stderr are the
/// terminal's, and stdout is passed through as it comes (a device-code URL,
/// a prompt), all but the credential it ends with ([`StdoutFilter`]): the
/// plugin caches that, and the next quiet run picks it up.
pub fn run_interactive(exec: &ExecConfig) -> Result<(), String> {
    let (mut cmd, name) = command(exec, true)?;
    let mut child = cmd
        .stdin(Stdio::inherit())
        .stderr(Stdio::inherit())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("starting {name}: {e}"))?;
    let mut stdout = child.stdout.take().expect("piped");
    let pass = std::thread::spawn(move || {
        let (mut filter, mut term, mut buf) = (StdoutFilter::default(), std::io::stdout(), [0u8; 4096]);
        while let Ok(n @ 1..) = stdout.read(&mut buf) {
            filter.feed(&buf[..n], &mut term);
        }
        filter.finish(&mut term);
    });
    let status = child.wait().map_err(|e| format!("waiting for {name}: {e}"))?;
    let _ = pass.join();
    if !status.success() {
        return Err(format!("{name} exited with {status}"));
    }
    Ok(())
}

/// The plugin's command as kube builds it: command, args, env (less
/// `drop_env`), and `KUBERNETES_EXEC_INFO` saying whether it may be
/// interactive. With the plugin's name, for messages.
fn command(exec: &ExecConfig, interactive: bool) -> Result<(Command, &str), String> {
    let command = exec.command.as_deref().ok_or("the credential plugin has no command")?;
    let mut cmd = Command::new(command);
    cmd.args(exec.args.iter().flatten());
    for env in exec.env.iter().flatten() {
        if let (Some(name), Some(value)) = (env.get("name"), env.get("value")) {
            cmd.env(name, value);
        }
    }
    let mut spec = serde_json::json!({ "interactive": interactive });
    if exec.provide_cluster_info {
        let cluster = exec.cluster.as_ref().ok_or("the kubeconfig gives the plugin no cluster info")?;
        spec["cluster"] = serde_json::to_value(cluster).map_err(|e| e.to_string())?;
    }
    let info = serde_json::json!({ "kind": "ExecCredential", "apiVersion": exec.api_version, "spec": spec });
    cmd.env("KUBERNETES_EXEC_INFO", info.to_string());
    for env in exec.drop_env.iter().flatten() {
        cmd.env_remove(env);
    }
    Ok((cmd, name(Some(command))))
}

/// What a quiet run of the plugin handed out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    /// A bearer token, and when it expires (never, if not said).
    Token { token: String, expires: Option<k8s_openapi::jiff::Timestamp> },
    /// A client certificate: kube's own exec support handles those (in
    /// its TLS setup), so k9s-rs leaves them to it.
    Certificate,
}

#[derive(serde::Deserialize)]
struct ExecCredentialOut {
    status: Option<ExecCredentialStatus>,
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct ExecCredentialStatus {
    token: Option<String>,
    expiration_timestamp: Option<String>,
    client_certificate_data: Option<String>,
}

/// Runs the plugin as kube does with `interactiveMode: Never`: input
/// closed, output captured. Why not: its first error line, after its name,
/// and whether it ran (see [`ExecFailure::ran`]).
pub fn run_quiet(exec: &ExecConfig) -> Result<Credential, (String, bool)> {
    let (mut cmd, name) = command(exec, false).map_err(|e| (e, false))?;
    let out = match cmd.stdin(Stdio::null()).output() {
        Ok(out) => out,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err((format!("{name}: command not found"), false));
        }
        Err(e) => return Err((format!("{name}: couldn't start: {e}"), false)),
    };
    if !out.status.success() {
        let line =
            String::from_utf8_lossy(&out.stderr).lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned);
        return Err((format!("{name}: {}", line.unwrap_or_else(|| format!("exited with {}", out.status))), true));
    }
    let no_credential = |why: String| (format!("{name}: printed no credential: {why}"), false);
    let parsed: ExecCredentialOut = serde_saphyr::from_slice(&out.stdout).map_err(|e| no_credential(e.to_string()))?;
    let status = parsed.status.ok_or_else(|| no_credential("no status".into()))?;
    match (status.token, status.client_certificate_data) {
        (Some(token), _) => {
            let expires = match status.expiration_timestamp {
                Some(t) => Some(t.parse().map_err(|e| no_credential(format!("expirationTimestamp {t:?}: {e}")))?),
                None => None,
            };
            Ok(Credential::Token { token, expires })
        }
        (None, Some(_)) => Ok(Credential::Certificate),
        (None, None) => Err(no_credential("neither a token nor a certificate".into())),
    }
}

/// When a token from the plugin is due to be fetched again: a minute
/// before it expires, as kube does, but for a short-lived one halfway
/// through its life, so it isn't fetched again for every request.
fn refresh_at(expires: Option<k8s_openapi::jiff::Timestamp>) -> Option<Instant> {
    let left = expires?.as_second() - k8s_openapi::jiff::Timestamp::now().as_second();
    let margin = (left / 2).min(60);
    Some(Instant::now() + Duration::from_secs((left - margin).max(0) as u64))
}

/// The plugin's token, cached until it's due.
struct Cached {
    token: String,
    refresh_at: Option<Instant>,
}

impl Cached {
    fn due(&self) -> bool {
        self.refresh_at.is_some_and(|at| Instant::now() >= at)
    }
}

/// k9s-rs's own exec auth for a plugin that hands out tokens: kube's runs
/// the plugin three times per client (for the token, and twice more in
/// its TLS setup, in case it hands out a certificate), and again for every
/// request once its token is within 60 s of expiring. This runs it once
/// per connect (the credential [`run_quiet`] fetched), then only when the
/// token is due ([`refresh_at`]); requests wait for that one run.
#[derive(Clone)]
pub struct ExecAuth {
    exec: Arc<ExecConfig>,
    cached: Arc<Mutex<Cached>>,
    /// What a failed refresh is reported as, but for its message and `ran`.
    template: ExecFailure,
}

impl ExecAuth {
    pub fn new(
        exec: ExecConfig,
        token: String,
        expires: Option<k8s_openapi::jiff::Timestamp>,
        template: ExecFailure,
    ) -> Self {
        let cached = Cached { token, refresh_at: refresh_at(expires) };
        Self { exec: Arc::new(exec), cached: Arc::new(Mutex::new(cached)), template }
    }

    fn cached(&self) -> std::sync::MutexGuard<'_, Cached> {
        self.cached.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl<S> Layer<S> for ExecAuth {
    type Service = ExecAuthService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        ExecAuthService { inner, auth: self.clone(), refreshing: None, failed: None }
    }
}

/// The client's service behind [`ExecAuth`]: a due token is fetched in
/// `poll_ready`, so `call` only adds the header.
pub struct ExecAuthService<S> {
    inner: S,
    auth: ExecAuth,
    refreshing: Option<tokio::task::JoinHandle<Result<Credential, (String, bool)>>>,
    /// The refresh failed: the next request fails with it.
    failed: Option<ExecFailure>,
}

impl<S> ExecAuthService<S> {
    fn fail(&self, (message, ran): (String, bool)) -> ExecFailure {
        ExecFailure { message, ran, ..self.auth.template.clone() }
    }
}

impl<S, B> Service<http::Request<B>> for ExecAuthService<S>
where
    S: Service<http::Request<B>>,
    S::Error: Into<BoxError>,
    S::Future: Send + 'static,
    S::Response: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = BoxFuture<'static, Result<S::Response, BoxError>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        if self.failed.is_some() {
            return Poll::Ready(Ok(()));
        }
        if self.refreshing.is_none() && self.auth.cached().due() {
            let exec = self.auth.exec.clone();
            self.refreshing = Some(tokio::task::spawn_blocking(move || run_quiet(&exec)));
        }
        if let Some(refreshing) = &mut self.refreshing {
            let res = std::task::ready!(std::pin::Pin::new(refreshing).poll(cx));
            self.refreshing = None;
            match res {
                Ok(Ok(Credential::Token { token, expires })) => {
                    *self.auth.cached() = Cached { token, refresh_at: refresh_at(expires) };
                }
                Ok(Ok(Credential::Certificate)) => {
                    self.failed = Some(self.fail((
                        "credential plugin: handed out a certificate instead of a token; reconnect".into(),
                        false,
                    )));
                }
                Ok(Err(why)) => self.failed = Some(self.fail(why)),
                Err(e) => self.failed = Some(self.fail((format!("credential plugin: {e}"), false))),
            }
            if self.failed.is_some() {
                return Poll::Ready(Ok(()));
            }
        }
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, mut req: http::Request<B>) -> Self::Future {
        if let Some(failed) = self.failed.take() {
            return Box::pin(futures::future::ready(Err(Box::new(failed) as BoxError)));
        }
        let token = self.auth.cached().token.clone();
        match http::HeaderValue::from_str(&format!("Bearer {token}")) {
            Ok(mut value) => {
                value.set_sensitive(true);
                req.headers_mut().insert(http::header::AUTHORIZATION, value);
            }
            Err(_) => {
                let failed = self.fail(("credential plugin: its token isn't a valid header".into(), false));
                return Box::pin(futures::future::ready(Err(Box::new(failed) as BoxError)));
            }
        }
        let fut = self.inner.call(req);
        Box::pin(async move { fut.await.map_err(Into::into) })
    }
}

/// A plugin's stdout on its way to the terminal: everything from the first
/// line that starts a credential (`{`, or YAML's `apiVersion:` / `kind:`)
/// on is dropped, so a token never lands in the scrollback.
#[derive(Default)]
struct StdoutFilter {
    /// The start of the current line, held until it shows whether it is a
    /// credential; `None` once it was let through.
    held: Option<Vec<u8>>,
    dropping: bool,
    started: bool,
}

const CREDENTIAL_STARTS: [&[u8]; 3] = [b"{", b"apiVersion:", b"kind:"];

impl StdoutFilter {
    fn feed(&mut self, chunk: &[u8], out: &mut impl Write) {
        if !self.started {
            (self.started, self.held) = (true, Some(Vec::new()));
        }
        for &b in chunk {
            if self.dropping {
                return;
            }
            match &mut self.held {
                Some(held) => {
                    held.push(b);
                    let start = held.iter().position(|c| !matches!(c, b' ' | b'\t')).map_or(&[][..], |i| &held[i..]);
                    if b == b'\n' {
                        let _ = out.write_all(held);
                        held.clear();
                    } else if CREDENTIAL_STARTS.iter().any(|k| start.starts_with(k)) {
                        self.dropping = true;
                    } else if start.is_empty() || CREDENTIAL_STARTS.iter().any(|k| k.starts_with(start)) {
                        // Can't tell yet.
                    } else {
                        let _ = out.write_all(held);
                        self.held = None;
                    }
                }
                None => {
                    let _ = out.write_all(&[b]);
                    if b == b'\n' {
                        self.held = Some(Vec::new());
                    }
                }
            }
        }
        let _ = out.flush();
    }

    /// The output ended: a held line start that wasn't a credential shows.
    fn finish(&mut self, out: &mut impl Write) {
        if let (Some(held), false) = (self.held.take(), self.dropping) {
            let _ = out.write_all(&held);
            let _ = out.flush();
        }
    }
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

/// How long an open [`Breaker`] fails requests before it lets one through
/// to try the plugin again.
pub const COOLDOWN: Duration = Duration::from_secs(60);

/// A circuit breaker on a cluster's client, around kube's auth. kube runs
/// the plugin again for every request while its token is expired; once
/// one fails because the plugin did, the breaker opens: requests fail at
/// once with that failure, and no plugin runs. It closes on `L`'s login
/// ([`Breaker::close`]), on any response, or when, after [`COOLDOWN`], the
/// one request it lets through gets past the plugin. The failure, while
/// open, is what the TUI offers a login for.
#[derive(Clone)]
pub struct Breaker {
    state: Arc<Mutex<BreakerState>>,
    /// What a failure is reported as, but for its message and `ran`.
    template: ExecFailure,
    /// The plugin's command, to name it.
    command: Option<String>,
    cooldown: Duration,
}

struct BreakerState {
    failure: Option<ExecFailure>,
    opened: Instant,
    /// The request let through after the cooldown hasn't come back yet.
    probing: bool,
}

impl Breaker {
    pub fn new(template: ExecFailure, command: Option<String>) -> Self {
        let state = BreakerState { failure: None, opened: Instant::now(), probing: false };
        Self { state: Arc::new(Mutex::new(state)), template, command, cooldown: COOLDOWN }
    }

    /// What its failures are reported as, but for their message.
    pub fn template(&self) -> &ExecFailure {
        &self.template
    }

    pub fn with_cooldown(self, cooldown: Duration) -> Self {
        Self { cooldown, ..self }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, BreakerState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The plugin's failure, while open.
    pub fn failure(&self) -> Option<ExecFailure> {
        self.state().failure.clone()
    }

    /// The user logged in: requests go through again.
    pub fn close(&self) {
        let mut state = self.state();
        (state.failure, state.probing) = (None, false);
    }

    /// Whether a request may go on (`Some(true)`: as the probe), or the
    /// failure it fails with.
    fn admit(&self) -> Result<ProbeGuard, ExecFailure> {
        let mut state = self.state();
        match &state.failure {
            None => Ok(ProbeGuard(None)),
            Some(_) if !state.probing && state.opened.elapsed() >= self.cooldown => {
                state.probing = true;
                Ok(ProbeGuard(Some(self.clone())))
            }
            Some(f) => Err(f.clone()),
        }
    }

    /// A request came back: a plugin failure opens the breaker (logged
    /// once per opening) and is put into words; a response closes it, and
    /// so does any other error of the probe (it got past the plugin).
    fn observe<T>(&self, res: Result<T, BoxError>, probe: bool) -> Result<T, BoxError> {
        let mut state = self.state();
        if probe {
            state.probing = false;
        }
        match res {
            Ok(t) => {
                state.failure = None;
                Ok(t)
            }
            Err(e) => match describe(&*e, self.command.as_deref()) {
                Some((message, ran)) => {
                    let failure = ExecFailure { message, ran, ..self.template.clone() };
                    if state.failure.is_none() {
                        tracing::warn!(context = %failure.context, "credential plugin: {}; requests fail until a login", failure.message);
                    } else {
                        tracing::debug!(context = %failure.context, "credential plugin still failing: {}", failure.message);
                    }
                    state.failure = Some(failure.clone());
                    state.opened = Instant::now();
                    Err(Box::new(failure))
                }
                None => {
                    if probe {
                        state.failure = None;
                    }
                    Err(e)
                }
            },
        }
    }
}

/// Clears a dropped probe, so the next request probes instead.
struct ProbeGuard(Option<Breaker>);

impl ProbeGuard {
    /// The probe came back: [`Breaker::observe`] settles it.
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        if let Some(b) = self.0.take() {
            b.state().probing = false;
        }
    }
}

impl<S> Layer<S> for Breaker {
    type Service = BreakerService<S>;

    fn layer(&self, inner: S) -> Self::Service {
        BreakerService { inner, breaker: self.clone(), admitted: None }
    }
}

/// The client's service behind a [`Breaker`]. Whether a request goes on
/// is decided in `poll_ready`, so an open breaker doesn't wait for (or
/// make) the service below ready: that is where a token is refreshed.
pub struct BreakerService<S> {
    inner: S,
    breaker: Breaker,
    /// `poll_ready`'s decision for the next `call`.
    admitted: Option<Result<ProbeGuard, ExecFailure>>,
}

impl<S, R> Service<R> for BreakerService<S>
where
    S: Service<R>,
    S::Error: Into<BoxError>,
    S::Future: Send + 'static,
    S::Response: Send + 'static,
{
    type Response = S::Response;
    type Error = BoxError;
    type Future = BoxFuture<'static, Result<S::Response, BoxError>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), BoxError>> {
        let admitted = self.admitted.get_or_insert_with(|| self.breaker.admit());
        if admitted.is_err() {
            return Poll::Ready(Ok(()));
        }
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, req: R) -> Self::Future {
        let mut guard = match self.admitted.take().unwrap_or_else(|| self.breaker.admit()) {
            Ok(guard) => guard,
            Err(failure) => return Box::pin(futures::future::ready(Err(Box::new(failure) as BoxError))),
        };
        let probe = guard.0.is_some();
        let fut = self.inner.call(req);
        let breaker = self.breaker.clone();
        // Moved into the future, so dropping it unpolled frees the probe too.
        Box::pin(async move {
            let res = fut.await.map_err(Into::into);
            guard.disarm();
            breaker.observe(res, probe)
        })
    }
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

    /// What kube's auth layer fails a request with when the plugin does.
    fn auth_failure() -> BoxError {
        use std::os::unix::process::ExitStatusExt;
        let out = std::process::Output {
            status: std::process::ExitStatus::from_raw(255 << 8),
            stdout: Vec::new(),
            stderr: b"Token has expired and refresh failed\n".to_vec(),
        };
        Box::new(AuthError::AuthExecRun { cmd: "aws".into(), out: Box::new(out) })
    }

    fn template() -> ExecFailure {
        ExecFailure { context: "eks".into(), message: String::new(), interactive: true, ran: true }
    }

    /// A service behind `breaker` whose answers are scripted, and how often
    /// it was called (each call is a plugin run, in the real client).
    fn guarded(
        breaker: &Breaker,
        script: Vec<Result<u32, BoxError>>,
    ) -> (impl Service<(), Response = u32, Error = BoxError>, Arc<Mutex<usize>>) {
        let calls = Arc::new(Mutex::new(0usize));
        let script = Arc::new(Mutex::new(std::collections::VecDeque::from(script)));
        let counted = calls.clone();
        let inner = tower::service_fn(move |()| {
            *counted.lock().unwrap() += 1;
            let next = script.lock().unwrap().pop_front().unwrap_or(Ok(0));
            async move { next }
        });
        (breaker.layer(inner), calls)
    }

    async fn send(svc: &mut impl Service<(), Response = u32, Error = BoxError>) -> Result<u32, String> {
        std::future::poll_fn(|cx| svc.poll_ready(cx)).await.unwrap();
        svc.call(()).await.map_err(|e| crate::cluster::error_chain(&*e))
    }

    #[tokio::test]
    async fn the_breaker_opens_on_a_plugin_failure_and_then_fails_fast_without_running_it() {
        let breaker = Breaker::new(template(), Some("/usr/bin/aws".into()));
        let (mut svc, calls) = guarded(&breaker, vec![Ok(1), Err(auth_failure())]);
        assert_eq!(send(&mut svc).await, Ok(1));
        assert_eq!(breaker.failure(), None);
        assert_eq!(send(&mut svc).await.unwrap_err(), "aws: Token has expired and refresh failed");
        assert_eq!(breaker.failure().map(|f| f.message), Some("aws: Token has expired and refresh failed".into()));
        for _ in 0..5 {
            assert_eq!(send(&mut svc).await.unwrap_err(), "aws: Token has expired and refresh failed");
        }
        assert_eq!(*calls.lock().unwrap(), 2, "no request reached the plugin while open");
        // A login closes it.
        breaker.close();
        assert_eq!(breaker.failure(), None);
        assert_eq!(send(&mut svc).await, Ok(0));
        assert_eq!(*calls.lock().unwrap(), 3);
    }

    #[tokio::test]
    async fn after_the_cooldown_one_probe_goes_through_and_its_answer_decides() {
        let breaker = Breaker::new(template(), Some("aws".into())).with_cooldown(Duration::from_millis(30));
        let (mut svc, calls) = guarded(&breaker, vec![Err(auth_failure()), Err(auth_failure()), Ok(7)]);
        assert!(send(&mut svc).await.is_err());
        assert!(send(&mut svc).await.is_err());
        assert_eq!(*calls.lock().unwrap(), 1);
        tokio::time::sleep(Duration::from_millis(40)).await;
        // The probe fails: open again, for another cooldown.
        assert!(send(&mut svc).await.is_err());
        assert_eq!(*calls.lock().unwrap(), 2);
        assert!(send(&mut svc).await.is_err());
        assert_eq!(*calls.lock().unwrap(), 2);
        tokio::time::sleep(Duration::from_millis(40)).await;
        // This one gets a token: closed.
        assert_eq!(send(&mut svc).await, Ok(7));
        assert_eq!(breaker.failure(), None);
        assert_eq!(send(&mut svc).await, Ok(0));
    }

    #[tokio::test]
    async fn only_one_probe_at_a_time_and_a_dropped_probe_frees_the_slot() {
        let breaker = Breaker::new(template(), None).with_cooldown(Duration::from_millis(10));
        let (mut svc, calls) = guarded(&breaker, vec![Err(auth_failure())]);
        assert!(send(&mut svc).await.is_err());
        tokio::time::sleep(Duration::from_millis(20)).await;
        std::future::poll_fn(|cx| svc.poll_ready(cx)).await.unwrap();
        let probe = svc.call(());
        // While the probe is out, others still fail fast.
        assert!(send(&mut svc).await.is_err());
        assert_eq!(*calls.lock().unwrap(), 2, "the probe and the first request only");
        drop(probe);
        assert_eq!(send(&mut svc).await, Ok(0), "the next request probes and closes it");
    }

    #[tokio::test]
    async fn other_errors_neither_open_the_breaker_nor_read_as_plugin_failures() {
        let breaker = Breaker::new(template(), None);
        let (mut svc, _) = guarded(&breaker, vec![Err("connection refused".into())]);
        assert_eq!(send(&mut svc).await.unwrap_err(), "connection refused");
        assert_eq!(breaker.failure(), None);
    }

    #[test]
    fn a_quiet_run_reads_a_token_its_expiry_or_a_certificate() {
        let d = dir("run-quiet");
        let token = script(
            &d,
            "tok",
            r#"echo '{"kind":"ExecCredential","status":{"token":"t","expirationTimestamp":"2099-01-01T00:00:00Z"}}'"#,
        );
        let Credential::Token { token, expires } = run_quiet(&exec_config(&token, None)).unwrap() else { panic!() };
        assert_eq!(token, "t");
        assert_eq!(expires.unwrap().to_string(), "2099-01-01T00:00:00Z");
        // YAML, as client-go accepts; no expiry: never refreshed.
        let yaml = script(&d, "yaml", "printf 'kind: ExecCredential\\nstatus:\\n  token: y\\n'");
        assert_eq!(run_quiet(&exec_config(&yaml, None)), Ok(Credential::Token { token: "y".into(), expires: None }));
        let cert = script(&d, "cert", r#"echo '{"status":{"clientCertificateData":"c","clientKeyData":"k"}}'"#);
        assert_eq!(run_quiet(&exec_config(&cert, None)), Ok(Credential::Certificate));
        let junk = script(&d, "junk", "echo nope");
        let (message, ran) = run_quiet(&exec_config(&junk, None)).unwrap_err();
        assert!(message.starts_with("junk: printed no credential") && !ran, "{message}");
        let failing = script(&d, "aws", "echo 'Token has expired' >&2; exit 1");
        assert_eq!(run_quiet(&exec_config(&failing, None)), Err(("aws: Token has expired".into(), true)));
        // Not interactive, and stdin closed.
        let info = script(
            &d,
            "info",
            r#"read x && exit 9; case "$KUBERNETES_EXEC_INFO" in *'"interactive":false'*) echo '{"status":{"token":"q"}}';; *) exit 8;; esac"#,
        );
        assert_eq!(run_quiet(&exec_config(&info, None)), Ok(Credential::Token { token: "q".into(), expires: None }));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_token_is_due_a_minute_early_or_halfway_through_a_short_life() {
        let now = k8s_openapi::jiff::Timestamp::now();
        let at = |secs: i64| {
            let t = k8s_openapi::jiff::Timestamp::from_second(now.as_second() + secs).unwrap();
            refresh_at(Some(t)).unwrap().saturating_duration_since(Instant::now()).as_secs_f64()
        };
        assert!((838.0..=841.0).contains(&at(900)), "15 min: due after 14");
        assert!((18.0..=21.0).contains(&at(40)), "40 s: due after 20");
        assert!(at(-5) < 0.5, "already expired: due now");
        assert_eq!(refresh_at(None), None, "no expiry: never");
    }

    fn filtered(chunks: &[&str]) -> String {
        let (mut filter, mut out) = (StdoutFilter::default(), Vec::new());
        for c in chunks {
            filter.feed(c.as_bytes(), &mut out);
        }
        filter.finish(&mut out);
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn the_plugins_stdout_shows_but_its_credential_does_not() {
        let cred = r#"{"kind":"ExecCredential","status":{"token":"secret"}}"#;
        assert_eq!(
            filtered(&["Open https://device.example/ and enter ABCD\n", cred, "\n"]),
            "Open https://device.example/ and enter ABCD\n"
        );
        // A prompt with no newline shows at once, split anywhere.
        assert_eq!(filtered(&["Pass", "word: "]), "Password: ");
        assert_eq!(filtered(&["ki", "ck off\n"]), "kick off\n");
        // An indented or YAML credential is dropped too, split anywhere.
        assert_eq!(filtered(&["line\n  {", "\"token\":\"secret\"}\n"]), "line\n");
        assert_eq!(
            filtered(&[
                "apiVer",
                "sion: client.authentication.k8s.io/v1\nkind: ExecCredential\nstatus:\n  token: secret\n"
            ]),
            ""
        );
        assert_eq!(filtered(&["ok\n", "kind: ExecCredential\n"]), "ok\n");
        assert_eq!(filtered(&[]), "");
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
