//! Credential plugins: a kubeconfig user's `exec` (`aws eks get-token`,
//! kubelogin, gke-gcloud-auth-plugin).
//!
//! kube runs a plugin with the terminal's stdin and stderr unless the
//! kubeconfig says `interactiveMode: Never`, on connect and again on every
//! token refresh. k9s-rs always tells it so, in memory ([`quiet`]): kube
//! then closes the plugin's stdin and captures its stderr, and the TUI is
//! never written over. k9s-rs never logs in and never runs anything but
//! the plugin: a failure says what to run ([`ExecFailure::line`]), and the
//! TUI tries the plugin again by itself.

use std::error::Error as StdError;
use std::future::Future;
use std::io::Read;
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
    /// It ran and failed; false when it couldn't start (not installed) or
    /// printed no credential.
    pub ran: bool,
    /// What the user is told, until the plugin works again
    /// ([`credential_line`]).
    pub line: String,
    /// It ran past [`QUIET_TIMEOUT`] and was stopped (waiting for a browser
    /// login, say): it is tried again less often.
    pub timed_out: bool,
}

/// What a context's plugin failures are reported as: the context, and the
/// plugin as the kubeconfig has it (for its name and its AWS profile).
#[derive(Debug, Clone)]
pub struct Plugin {
    pub context: String,
    pub exec: Option<Arc<ExecConfig>>,
}

impl Plugin {
    pub fn new(context: impl Into<String>, exec: Option<ExecConfig>) -> Self {
        Self { context: context.into(), exec: exec.map(Arc::new) }
    }

    /// Its failure with `message` (from [`describe`] or [`run_quiet`]).
    /// Reads the AWS config (only that file) for the hint.
    pub fn failure(&self, message: String, ran: bool) -> ExecFailure {
        let line = credential_line(self.exec.as_deref(), &message, ran, &process_env);
        let timed_out = message.contains(TIMED_OUT);
        ExecFailure { context: self.context.clone(), message, ran, line, timed_out }
    }

    /// Its failure, if `err` is one (anywhere in its chain).
    pub fn failure_of(&self, err: &(dyn StdError + 'static)) -> Option<ExecFailure> {
        let (message, ran) = describe(err, self.command())?;
        Some(self.failure(message, ran))
    }

    fn command(&self) -> Option<&str> {
        self.exec.as_deref().and_then(|e| e.command.as_deref())
    }
}

/// k9s-rs's environment, as the line reads it. A unit test never sees the
/// user's, so never reads their `~/.aws/config`.
fn process_env(name: &str) -> Option<String> {
    if cfg!(test) {
        return None;
    }
    std::env::var(name).ok()
}

/// What the AWS CLI and SDKs say when the credentials ran out or are
/// missing, lower-cased.
const AWS_CREDENTIAL_TEXTS: &[&str] = &[
    "error retrieving credentials",
    "unable to locate credentials",
    "expiredtoken",
    "token has expired",
    "sso session",
    "error loading sso token",
    "the security token included in the request is expired",
    "could not load credentials",
];

/// What a quiet run that ran out of time says, after the plugin's name.
const TIMED_OUT: &str = ": no credential within ";

/// The lead of the line for AWS credentials that ran out or are missing.
pub const AWS_EXPIRED: &str = "AWS credentials expired or missing";

/// Whether a plugin's message says its AWS credentials ran out or are missing.
pub fn aws_credentials_failed(message: &str) -> bool {
    let message = message.to_lowercase();
    AWS_CREDENTIAL_TEXTS.iter().any(|t| message.contains(t))
}

/// The line a plugin's failure is shown as. `env` reads k9s-rs's own
/// environment (`AWS_PROFILE`, `AWS_CONFIG_FILE`, `HOME`).
/// - an `aws` plugin that ran, whose profile is an SSO one, and said its
///   credentials ran out (or nothing at all): what logs in again,
///   `AWS credentials expired or missing: run aws sso login[ --profile P]`;
/// - a message that says AWS credentials ran out or are missing:
///   `AWS credentials expired or missing: <the plugin's line>`;
/// - anything else: `credentials: <message>`.
pub fn credential_line(
    exec: Option<&ExecConfig>,
    message: &str,
    ran: bool,
    env: &dyn Fn(&str) -> Option<String>,
) -> String {
    let name = name(exec.and_then(|e| e.command.as_deref()));
    let own = message.strip_prefix(&format!("{name}: ")).unwrap_or(message);
    // A timeout or a network error says nothing of the session.
    let about_credentials = aws_credentials_failed(message) || own.starts_with(SILENT);
    if ran
        && about_credentials
        && let Some(profile) = exec.filter(|_| name == "aws").and_then(|e| sso_profile(e, env))
    {
        return match profile.as_str() {
            "default" => format!("{AWS_EXPIRED}: run aws sso login"),
            p => format!("{AWS_EXPIRED}: run aws sso login --profile {p}"),
        };
    }
    if aws_credentials_failed(message) {
        // Its own words: the name before them says nothing more here.
        return format!("{AWS_EXPIRED}: {own}");
    }
    format!("credentials: {message}")
}

/// The AWS profile an `aws` plugin runs with: `--profile` in its args, else
/// `AWS_PROFILE`, else `AWS_DEFAULT_PROFILE` (each the plugin's env's, else
/// k9s-rs's, `env`), else `default`.
pub fn aws_profile(exec: &ExecConfig, env: &dyn Fn(&str) -> Option<String>) -> String {
    let args: Vec<&String> = exec.args.iter().flatten().collect();
    let from_args = args.iter().enumerate().find_map(|(i, a)| match a.strip_prefix("--profile") {
        Some("") => args.get(i + 1).map(|v| v.to_string()),
        Some(rest) => rest.strip_prefix('=').map(str::to_owned),
        None => None,
    });
    // What the plugin sees: its own env over k9s-rs's.
    let set = |p: &String| !p.is_empty();
    let seen = |name: &str| plugin_env(exec, name).filter(set).or_else(|| env(name).filter(set));
    from_args
        .filter(|p| !p.is_empty())
        .or_else(|| seen("AWS_PROFILE"))
        .or_else(|| seen("AWS_DEFAULT_PROFILE"))
        .unwrap_or_else(|| "default".into())
}

/// A variable the kubeconfig sets for the plugin (the last one wins).
fn plugin_env(exec: &ExecConfig, wanted: &str) -> Option<String> {
    (exec.env.iter().flatten()).rev().find(|e| e.get("name").is_some_and(|n| n == wanted))?.get("value").cloned()
}

/// The plugin's AWS profile, when the AWS config file (`AWS_CONFIG_FILE`,
/// the plugin's else k9s-rs's, else `~/.aws/config`) has `sso_start_url`
/// or `sso_session` in its section. Only that file is read.
pub fn sso_profile(exec: &ExecConfig, env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let profile = aws_profile(exec, env);
    let path = (plugin_env(exec, "AWS_CONFIG_FILE").or_else(|| env("AWS_CONFIG_FILE")))
        .filter(|p| !p.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| env("HOME").filter(|h| !h.is_empty()).map(|h| std::path::Path::new(&h).join(".aws/config")))?;
    let text = std::fs::read_to_string(path).ok()?;
    is_sso_profile(&text, &profile).then_some(profile)
}

/// Whether `profile`'s section of an AWS config file (`[profile X]`, and for
/// `default` `[default]` too) has `sso_start_url` or `sso_session`.
pub fn is_sso_profile(config: &str, profile: &str) -> bool {
    let mut inside = false;
    for line in config.lines().map(str::trim) {
        if let Some(section) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let words: Vec<&str> = section.split_whitespace().collect();
            inside = match words[..] {
                ["profile", name] => name == profile,
                ["default"] => profile == "default",
                _ => false,
            };
            continue;
        }
        let key = line.split('=').next().unwrap_or("").trim();
        if inside && line.contains('=') && matches!(key, "sso_start_url" | "sso_session") {
            return true;
        }
    }
    false
}

/// Makes kube run the context's plugin, if it has one, without the
/// terminal: input closed, output captured. Only `config` changes, never
/// a file.
pub fn quiet(config: &mut Config) {
    if let Some(exec) = config.auth_info.exec.as_mut() {
        exec.interactive_mode = Some(ExecInteractiveMode::Never);
    }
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
            (line.unwrap_or_else(|| format!("{SILENT}{}", out.status)), true)
        }
        AuthError::AuthExecStart(e) if e.kind() == std::io::ErrorKind::NotFound => ("command not found".into(), false),
        AuthError::AuthExecStart(e) => (format!("couldn't start: {e}"), false),
        AuthError::AuthExecParse(e) => (format!("printed no credential: {e}"), false),
        _ => return None,
    };
    Some((format!("{}: {what}", name(command)), ran))
}

/// What a plugin that failed without a word says: how it exited.
const SILENT: &str = "exited with ";

/// What a plugin is called in messages: its command's file name.
fn name(command: Option<&str>) -> &str {
    command.map(|c| c.rsplit('/').next().unwrap_or(c)).filter(|n| !n.is_empty()).unwrap_or("credential plugin")
}

/// The plugin's command as kube builds it with `interactiveMode: Never`:
/// command, args, env (less `drop_env`), and `KUBERNETES_EXEC_INFO`
/// saying it may not be interactive. With the plugin's name, for messages.
fn command(exec: &ExecConfig) -> Result<(Command, &str), String> {
    let command = exec.command.as_deref().ok_or("the credential plugin has no command")?;
    let mut cmd = Command::new(command);
    cmd.args(exec.args.iter().flatten());
    for env in exec.env.iter().flatten() {
        if let (Some(name), Some(value)) = (env.get("name"), env.get("value")) {
            cmd.env(name, value);
        }
    }
    let mut spec = serde_json::json!({ "interactive": false });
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

/// How long the output of a plugin that has exited is waited for: a child
/// it left behind can hold its pipes open.
const OUTPUT_GRACE: Duration = Duration::from_millis(200);

/// The most a quiet run may take: one that waits for a login that can't
/// come (a browser flow with nobody told) is stopped.
pub const QUIET_TIMEOUT: Duration = Duration::from_secs(60);

/// What a quiet run of the plugin handed out.
#[derive(Clone, PartialEq, Eq)]
pub enum Credential {
    /// A bearer token, and when it expires (never, if not said).
    Token { token: String, expires: Option<k8s_openapi::jiff::Timestamp> },
    /// A client certificate: kube's own exec support handles those (in
    /// its TLS setup), so k9s-rs leaves them to it.
    Certificate,
}

/// Never the token itself.
impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Credential::Token { expires, .. } => {
                f.debug_struct("Token").field("token", &"<redacted>").field("expires", expires).finish()
            }
            Credential::Certificate => f.write_str("Certificate"),
        }
    }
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
    client_key_data: Option<String>,
}

/// A pipe read to its end on a thread; what it had by a deadline can be
/// taken without waiting for the end.
struct Drain {
    buf: Arc<Mutex<Vec<u8>>>,
    done: std::sync::mpsc::Receiver<()>,
}

impl Drain {
    fn start(mut pipe: impl Read + Send + 'static) -> Self {
        let buf = Arc::new(Mutex::new(Vec::new()));
        let (tx, done) = std::sync::mpsc::channel();
        let into = buf.clone();
        std::thread::spawn(move || {
            let mut chunk = [0u8; 4096];
            while let Ok(n @ 1..) = pipe.read(&mut chunk) {
                into.lock().unwrap_or_else(|p| p.into_inner()).extend_from_slice(&chunk[..n]);
            }
            let _ = tx.send(());
        });
        Self { buf, done }
    }

    /// What was read, once the pipe ended or `grace` passed.
    fn take(self, grace: Duration) -> Vec<u8> {
        let _ = self.done.recv_timeout(grace);
        std::mem::take(&mut *self.buf.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

/// Runs the plugin as kube does with `interactiveMode: Never`: input
/// closed, output captured. Why not: its first error line, after its name,
/// and whether it ran (see [`ExecFailure::ran`]).
pub fn run_quiet(exec: &ExecConfig) -> Result<Credential, (String, bool)> {
    run_quiet_within(exec, QUIET_TIMEOUT)
}

/// [`run_quiet`], stopping the plugin after `timeout`.
fn run_quiet_within(exec: &ExecConfig, timeout: Duration) -> Result<Credential, (String, bool)> {
    let (mut cmd, name) = command(exec).map_err(|e| (e, false))?;
    let spawned = cmd.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn();
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let hint = exec.install_hint.as_deref().map(|h| format!(". {}", h.trim())).unwrap_or_default();
            return Err((format!("{name}: command not found{hint}"), false));
        }
        Err(e) => return Err((format!("{name}: couldn't start: {e}"), false)),
    };
    let stdout = Drain::start(child.stdout.take().expect("piped"));
    let stderr = Drain::start(child.stderr.take().expect("piped"));
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err((format!("{name}{TIMED_OUT}{} s; stopped it", timeout.as_secs()), true));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err((format!("{name}: {e}"), false)),
        }
    };
    let (stdout, stderr) = (stdout.take(OUTPUT_GRACE), stderr.take(OUTPUT_GRACE));
    if !status.success() {
        let line = String::from_utf8_lossy(&stderr).lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned);
        return Err((format!("{name}: {}", line.unwrap_or_else(|| format!("{SILENT}{status}"))), true));
    }
    let no_credential = |why: String| (format!("{name}: printed no credential: {why}"), false);
    let parsed: ExecCredentialOut = serde_saphyr::from_slice(&stdout).map_err(|e| no_credential(e.to_string()))?;
    let status = parsed.status.ok_or_else(|| no_credential("no status".into()))?;
    // As kube: a certificate with its key wins; a token is next.
    if status.client_certificate_data.is_some() && status.client_key_data.is_some() {
        return Ok(Credential::Certificate);
    }
    let token = status.token.ok_or_else(|| no_credential("neither a token nor a certificate and key".into()))?;
    let expires = match status.expiration_timestamp {
        Some(t) => Some(t.parse().map_err(|e| no_credential(format!("expirationTimestamp {t:?}: {e}")))?),
        None => None,
    };
    Ok(Credential::Token { token, expires })
}

/// When a token from the plugin is due to be fetched again: a minute
/// before it expires, as kube does, but for a short-lived one halfway
/// through its life, so it isn't fetched again for every request. By the
/// wall clock, which (unlike `Instant`) moves on while the machine sleeps.
fn refresh_at(expires: Option<Timestamp>) -> Option<Timestamp> {
    let expires = expires?;
    let left = expires.as_second() - Timestamp::now().as_second();
    let margin = (left / 2).clamp(0, 60);
    Some(expires.checked_sub(k8s_openapi::jiff::SignedDuration::from_secs(margin)).unwrap_or(expires))
}

type Timestamp = k8s_openapi::jiff::Timestamp;

/// The plugin's token, cached until it's due.
struct Cached {
    token: String,
    refresh_at: Option<Timestamp>,
    /// The server refused it (401): fetch a new one for the next request.
    refused: bool,
    /// It was fetched because the last one was refused: if the server
    /// refuses it too, a new one won't help, so it isn't fetched again
    /// until it is due.
    after_refusal: bool,
}

impl Cached {
    fn new(token: String, expires: Option<Timestamp>, after_refusal: bool) -> Self {
        Self { token, refresh_at: refresh_at(expires), refused: false, after_refusal }
    }

    fn due(&self) -> bool {
        self.refused || self.refresh_at.is_some_and(|at| Timestamp::now() >= at)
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
    /// Opened at once by a failed refresh, so the requests queued behind
    /// it fail fast instead of each running the plugin again.
    breaker: Breaker,
}

impl ExecAuth {
    pub fn new(exec: ExecConfig, token: String, expires: Option<Timestamp>, breaker: Breaker) -> Self {
        let cached = Cached::new(token, expires, false);
        Self { exec: Arc::new(exec), cached: Arc::new(Mutex::new(cached)), breaker }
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
        self.auth.breaker.plugin().failure(message, ran)
    }
}

impl<S, B, RB: Send + 'static> Service<http::Request<B>> for ExecAuthService<S>
where
    S: Service<http::Request<B>, Response = http::Response<RB>>,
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
                    let mut cached = self.auth.cached();
                    let after_refusal = cached.refused;
                    *cached = Cached::new(token, expires, after_refusal);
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
            if let Some(failed) = &self.failed {
                self.auth.breaker.open(failed.clone());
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
        let cached = self.auth.cached.clone();
        Box::pin(async move {
            let res = fut.await.map_err(Into::into);
            // Refused (as client-go does): this token, once, is fetched anew.
            if let Ok(resp) = &res
                && resp.status() == http::StatusCode::UNAUTHORIZED
            {
                let mut cached = cached.lock().unwrap_or_else(|p| p.into_inner());
                if cached.token == token && !cached.after_refusal {
                    cached.refused = true;
                }
            }
            res
        })
    }
}

/// A circuit breaker on a cluster's client, around its auth. kube runs
/// the plugin again for every request while its token is expired; once
/// one fails because the plugin did, the breaker opens: requests fail at
/// once with that failure, and no plugin runs. It doesn't try the plugin
/// again by itself: the TUI does, every few seconds, by connecting anew,
/// and once that works it resets this one ([`Breaker::reset`]), for what
/// still uses this client (port-forwards). A response to a request sent
/// before it opened doesn't close it. The failure, while open, is what the
/// TUI shows.
#[derive(Clone)]
pub struct Breaker {
    state: Arc<Mutex<BreakerState>>,
    /// What a failure is reported as.
    plugin: Plugin,
}

struct BreakerState {
    failure: Option<ExecFailure>,
    /// Counts openings: only a request admitted since the last one can
    /// close it, and none is while it is open.
    generation: u64,
}

impl Breaker {
    pub fn new(plugin: Plugin) -> Self {
        let state = BreakerState { failure: None, generation: 0 };
        Self { state: Arc::new(Mutex::new(state)), plugin }
    }

    /// What its failures are reported as.
    pub fn plugin(&self) -> &Plugin {
        &self.plugin
    }

    fn state(&self) -> std::sync::MutexGuard<'_, BreakerState> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The plugin's failure, while open.
    pub fn failure(&self) -> Option<ExecFailure> {
        self.state().failure.clone()
    }

    /// The plugin works again (a new connect got a credential): requests go
    /// on, and the next one runs the plugin (its token is due).
    pub fn reset(&self) {
        let mut state = self.state();
        if state.failure.take().is_some() {
            state.generation += 1;
        }
    }

    /// Whether a request may go on (with the generation it went in), or
    /// the failure it fails with.
    fn admit(&self) -> Result<u64, ExecFailure> {
        let state = self.state();
        match &state.failure {
            None => Ok(state.generation),
            Some(f) => Err(f.clone()),
        }
    }

    /// The plugin failed: requests fail with `failure` from now on.
    pub fn open(&self, failure: ExecFailure) {
        Self::open_in(&mut self.state(), failure);
    }

    /// Logged once per opening.
    fn open_in(state: &mut BreakerState, failure: ExecFailure) {
        if state.failure.is_none() {
            tracing::warn!(context = %failure.context, "credential plugin: {}; requests fail until it works", failure.message);
            state.generation += 1;
        } else {
            tracing::debug!(context = %failure.context, "credential plugin still failing: {}", failure.message);
        }
        state.failure = Some(failure);
    }

    /// A request came back: a plugin failure opens the breaker (logged
    /// once per opening) and is put into words; a response to a request
    /// sent since the last opening closes it.
    fn observe<T>(&self, res: Result<T, BoxError>, generation: u64) -> Result<T, BoxError> {
        let mut state = self.state();
        match res {
            Ok(t) => {
                if generation == state.generation {
                    state.failure = None;
                }
                Ok(t)
            }
            Err(e) => match describe(&*e, self.plugin.command()) {
                Some((message, ran)) => {
                    let failure = self.plugin.failure(message, ran);
                    Self::open_in(&mut state, failure.clone());
                    Err(Box::new(failure))
                }
                None => Err(e),
            },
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
    admitted: Option<Result<u64, ExecFailure>>,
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
        let generation = match self.admitted.take().unwrap_or_else(|| self.breaker.admit()) {
            Ok(generation) => generation,
            Err(failure) => return Box::pin(futures::future::ready(Err(Box::new(failure) as BoxError))),
        };
        let fut = self.inner.call(req);
        let breaker = self.breaker.clone();
        Box::pin(async move {
            let res = fut.await.map_err(Into::into);
            breaker.observe(res, generation)
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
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
    fn quiet_sets_never_whatever_the_kubeconfig_says() {
        let plugin = Path::new("/bin/true");
        for mode in [
            None,
            Some(ExecInteractiveMode::IfAvailable),
            Some(ExecInteractiveMode::Always),
            Some(ExecInteractiveMode::Never),
        ] {
            let mut config = config_with(Some(exec_config(plugin, mode.clone())));
            quiet(&mut config);
            assert_eq!(config.auth_info.exec.unwrap().interactive_mode, Some(ExecInteractiveMode::Never), "{mode:?}");
        }
        // No plugin: nothing to change.
        let mut config = config_with(None);
        quiet(&mut config);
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
    fn a_plugin_that_cannot_start_says_so() {
        let missing = Path::new("/nonexistent/k9srs/aws");
        let mut config = config_with(Some(exec_config(missing, None)));
        quiet(&mut config);
        let err = kube::Client::try_from(config).err().expect("the plugin can't start");
        let f = Plugin::new("eks", Some(exec_config(missing, None))).failure_of(&err).expect("a plugin failure");
        assert_eq!(f.message, "aws: command not found");
        assert_eq!(f.line, "credentials: aws: command not found");
        assert!(!f.ran);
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

    /// The context `eks`'s plugin, `command` (none: no plugin).
    fn plugin_of(command: Option<&str>) -> Plugin {
        Plugin::new("eks", command.map(|c| aws_exec(c, &[], &[])))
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
        let breaker = Breaker::new(plugin_of(Some("/usr/bin/aws")));
        let (mut svc, calls) = guarded(&breaker, vec![Ok(1), Err(auth_failure())]);
        assert_eq!(send(&mut svc).await, Ok(1));
        assert_eq!(breaker.failure(), None);
        assert_eq!(send(&mut svc).await.unwrap_err(), "aws: Token has expired and refresh failed");
        assert_eq!(breaker.failure().map(|f| f.message), Some("aws: Token has expired and refresh failed".into()));
        for _ in 0..5 {
            assert_eq!(send(&mut svc).await.unwrap_err(), "aws: Token has expired and refresh failed");
        }
        assert_eq!(*calls.lock().unwrap(), 2, "no request reached the plugin while open");
        // It never lets one through to try again: the TUI connects anew.
        assert_eq!(*calls.lock().unwrap(), 2);
        assert!(breaker.failure().is_some());
    }

    #[tokio::test]
    async fn other_errors_neither_open_the_breaker_nor_read_as_plugin_failures() {
        let breaker = Breaker::new(plugin_of(None));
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
            let t = Timestamp::from_second(now.as_second() + secs).unwrap();
            refresh_at(Some(t)).unwrap().as_second() - now.as_second()
        };
        assert!((839..=841).contains(&at(900)), "15 min: due after 14");
        assert!((19..=21).contains(&at(40)), "40 s: due after 20");
        assert!(at(-5) <= -5, "already expired: due now");
        assert_eq!(refresh_at(None), None, "no expiry: never");
    }

    /// By the wall clock: a machine that slept past the expiry finds the
    /// token due at once (an `Instant` would not have moved on).
    #[test]
    fn a_token_past_its_wall_clock_expiry_is_due() {
        let at = |secs: i64| Timestamp::from_second(Timestamp::now().as_second() + secs).unwrap();
        assert!(!Cached::new("t".into(), Some(at(900)), false).due());
        // Fetched an hour ago, valid 15 min: the refresh time is long past.
        let slept =
            Cached { token: "t".into(), refresh_at: Some(at(-3600 + 840)), refused: false, after_refusal: false };
        assert!(slept.due());
        assert!(Cached::new("t".into(), Some(at(-10)), false).due());
        assert!(!Cached::new("t".into(), None, false).due());
    }

    fn token_plugin(d: &Path, name: &str) -> PathBuf {
        script(
            d,
            name,
            &format!(
                "echo run >> '{}/runs'; echo '{{\"status\":{{\"token\":\"t'$(wc -l < '{}/runs' | tr -d ' ')'\",\"expirationTimestamp\":\"2099-01-01T00:00:00Z\"}}}}'",
                d.display(),
                d.display()
            ),
        )
    }

    fn runs_in(d: &Path) -> usize {
        std::fs::read_to_string(d.join("runs")).unwrap_or_default().lines().count()
    }

    /// The service below the auth: answers with `status`, and records the
    /// Authorization header each request had.
    fn answering(
        status: u16,
        seen: Arc<Mutex<Vec<String>>>,
    ) -> tower::util::BoxService<http::Request<()>, http::Response<()>, BoxError> {
        tower::util::BoxService::new(tower::service_fn(move |req: http::Request<()>| {
            let auth = req.headers().get(http::header::AUTHORIZATION).map(|v| v.to_str().unwrap().to_owned());
            seen.lock().unwrap().push(auth.unwrap_or_default());
            async move { Ok::<_, BoxError>(http::Response::builder().status(status).body(()).unwrap()) }
        }))
    }

    async fn send_req<S: Service<http::Request<()>, Error = BoxError>>(svc: &mut S) -> Result<S::Response, BoxError> {
        std::future::poll_fn(|cx| svc.poll_ready(cx)).await?;
        svc.call(http::Request::new(())).await
    }

    #[tokio::test]
    async fn a_refused_token_is_fetched_anew_once_as_client_go_does() {
        let d = dir("refused");
        let plugin = token_plugin(&d, "aws");
        let exec = exec_config(&plugin, None);
        let Credential::Token { token, expires } = run_quiet(&exec).unwrap() else { panic!() };
        let breaker = Breaker::new(plugin_of(None));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let mut svc = ExecAuth::new(exec, token, expires, breaker).layer(answering(401, seen.clone()));
        for _ in 0..4 {
            send_req(&mut svc).await.unwrap();
        }
        // The first refusal fetches t2; t2 refused too: no loop.
        assert_eq!(runs_in(&d), 2);
        assert_eq!(*seen.lock().unwrap(), ["Bearer t1", "Bearer t2", "Bearer t2", "Bearer t2"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test]
    async fn a_failed_refresh_opens_the_breaker_at_once_so_a_burst_runs_the_plugin_once() {
        let d = dir("refresh-burst");
        let plugin =
            script(&d, "aws", &format!("echo run >> '{}/runs'; echo 'Token has expired' >&2; exit 1", d.display()));
        let exec = exec_config(&plugin, None);
        // A token already due: the first request refreshes, and fails.
        let past = Timestamp::from_second(Timestamp::now().as_second() - 10).unwrap();
        let breaker = Breaker::new(plugin_of(Some("aws")));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let auth = ExecAuth::new(exec, "old".into(), Some(past), breaker.clone());
        // As in the client: the breaker outside, behind one queue.
        let svc = tower::buffer::Buffer::new(breaker.layer(auth.layer(answering(200, seen.clone()))), 64);
        let results = futures::future::join_all((0..20).map(|_| {
            let mut svc = svc.clone();
            async move { send_req(&mut svc).await }
        }))
        .await;
        assert!(results.iter().all(Result::is_err));
        assert_eq!(runs_in(&d), 1, "the queued requests failed fast");
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(breaker.failure().map(|f| f.message), Some("aws: Token has expired".into()));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[tokio::test]
    async fn a_request_from_before_the_breaker_opened_cannot_close_it() {
        let breaker = Breaker::new(plugin_of(None));
        // An older request is slow; one sent after it fails on the plugin.
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let rx = Arc::new(tokio::sync::Mutex::new(Some(rx)));
        let calls = Arc::new(Mutex::new(0));
        let counted = calls.clone();
        let inner = tower::service_fn(move |()| {
            let n = {
                let mut c = counted.lock().unwrap();
                *c += 1;
                *c
            };
            let rx = rx.clone();
            async move {
                match n {
                    1 => {
                        let rx = rx.lock().await.take().unwrap();
                        let _ = rx.await;
                        Ok(1u32)
                    }
                    2 => Err(auth_failure()),
                    _ => Ok(3),
                }
            }
        });
        let mut svc = breaker.layer(inner);
        std::future::poll_fn(|cx| svc.poll_ready(cx)).await.unwrap();
        let old = svc.call(());
        assert!(send(&mut svc).await.is_err());
        assert!(breaker.failure().is_some());
        // The old one answers now: it went through before the plugin failed.
        tx.send(()).unwrap();
        assert_eq!(old.await.unwrap(), 1);
        assert!(breaker.failure().is_some(), "a request from before the opening closed it");
        // And none goes through since: it stays open.
        assert!(send(&mut svc).await.is_err());
        assert_eq!(*calls.lock().unwrap(), 2);
    }

    #[test]
    fn a_certificate_with_its_key_wins_as_in_kube() {
        let d = dir("precedence");
        let run = |body: &str, name: &str| run_quiet(&exec_config(&script(&d, name, body), None));
        let both = r#"echo '{"status":{"token":"t","clientCertificateData":"c","clientKeyData":"k"}}'"#;
        assert_eq!(run(both, "both"), Ok(Credential::Certificate));
        let no_key = r#"echo '{"status":{"token":"t","clientCertificateData":"c"}}'"#;
        assert_eq!(run(no_key, "nokey"), Ok(Credential::Token { token: "t".into(), expires: None }));
        let cert_only = r#"echo '{"status":{"clientCertificateData":"c"}}'"#;
        assert!(run(cert_only, "certonly").unwrap_err().0.contains("printed no credential"));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_missing_plugin_says_how_to_install_it() {
        let mut exec = exec_config(Path::new("/nonexistent/k9srs/aws"), None);
        exec.install_hint = Some("Install the AWS CLI: https://aws.amazon.com/cli/\n".into());
        let (message, ran) = run_quiet(&exec).unwrap_err();
        assert_eq!(message, "aws: command not found. Install the AWS CLI: https://aws.amazon.com/cli/");
        assert!(!ran);
    }

    #[test]
    fn a_quiet_run_that_hangs_is_stopped() {
        let d = dir("hang");
        let plugin = script(&d, "kubelogin", "sleep 30");
        let start = Instant::now();
        let (message, ran) = run_quiet_within(&exec_config(&plugin, None), Duration::from_millis(300)).unwrap_err();
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        assert!(message.starts_with("kubelogin: no credential within"), "{message}");
        assert!(ran);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A child the plugin leaves behind (a browser opener) holds its
    /// stdout open: the run doesn't wait for it.
    #[test]
    fn a_child_left_holding_stdout_doesnt_hang_a_run() {
        let d = dir("leftover");
        let body = r#"sleep 30 & echo '{"status":{"token":"t"}}'"#;
        let plugin = script(&d, "kubelogin", body);
        let start = Instant::now();
        assert_eq!(run_quiet(&exec_config(&plugin, None)), Ok(Credential::Token { token: "t".into(), expires: None }));
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_credentials_debug_never_shows_the_token() {
        let c = Credential::Token { token: "s3cret".into(), expires: None };
        let debug = format!("{c:?}");
        assert!(!debug.contains("s3cret") && debug.contains("redacted"), "{debug}");
    }

    // ---- the line shown ---------------------------------------------------------

    fn aws_exec(command: &str, args: &[&str], env: &[(&str, &str)]) -> ExecConfig {
        ExecConfig {
            command: Some(command.into()),
            args: Some(args.iter().map(|a| a.to_string()).collect()),
            env: Some(
                env.iter()
                    .map(|(n, v)| [("name".to_string(), n.to_string()), ("value".to_string(), v.to_string())].into())
                    .collect(),
            ),
            ..exec_config(Path::new("aws"), None)
        }
    }

    /// k9s-rs's environment, as given: never the real one.
    fn env_of(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: Vec<(String, String)> = vars.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect();
        move |n| vars.iter().find(|(k, _)| k == n).map(|(_, v)| v.clone())
    }

    const AWS_CONFIG: &str = "[default]\nregion = eu-west-1\nsso_session = corp\n\n\
        [profile dev-admin]\nsso_start_url = https://corp.awsapps.com/start\nsso_region = eu-west-1\n\n\
        [profile static]\nregion = eu-west-1\ncredential_process = /bin/false\n\n\
        [profile with-session]\n  sso_session=corp\n\n\
        [sso-session corp]\nsso_start_url = https://corp.awsapps.com/start\n\n\
        [plain]\nsso_start_url = https://not-a-profile\n";

    #[test]
    fn aws_credential_failures_are_told_by_their_texts_whatever_the_case() {
        for (message, aws) in [
            ("aws: error retrieving credentials", true),
            ("aws-iam-authenticator: could not get token: Error retrieving credentials: NoCredentialProviders", true),
            ("aws: Unable to locate credentials. You can configure credentials by running \"aws configure\".", true),
            ("aws: An error occurred (ExpiredToken) when calling the GetCallerIdentity operation", true),
            ("aws: Error when retrieving token from sso: Token has expired and refresh failed", true),
            ("aws: The SSO session associated with this profile has expired or is otherwise invalid.", true),
            ("aws: Error loading SSO Token: Token for my-sso does not exist", true),
            ("aws: The security token included in the request is expired", true),
            ("aws: Could not load credentials from any providers", true),
            ("aws: TOKEN HAS EXPIRED AND REFRESH FAILED", true),
            ("aws: An error occurred (AccessDenied) when calling the AssumeRole operation", false),
            ("aws: command not found", false),
            ("kubelogin: interactive login required", false),
            ("", false),
        ] {
            assert_eq!(aws_credentials_failed(message), aws, "{message}");
        }
    }

    #[test]
    fn the_line_names_aws_credentials_or_says_what_the_plugin_said() {
        let none = env_of(&[]);
        let aws = aws_exec("aws", &["eks", "get-token"], &[]);
        let line = |exec: Option<&ExecConfig>, message: &str, ran: bool| credential_line(exec, message, ran, &none);
        // The corporate laptop: expired credentials, no SSO profile.
        assert_eq!(
            line(Some(&aws), "aws: error retrieving credentials: operation error STS: GetCallerIdentity", true),
            "AWS credentials expired or missing: error retrieving credentials: operation error STS: GetCallerIdentity"
        );
        // A plugin other than aws saying so too.
        let other = aws_exec("/opt/bin/aws-iam-authenticator", &[], &[]);
        assert_eq!(
            line(Some(&other), "aws-iam-authenticator: Error retrieving credentials", true),
            "AWS credentials expired or missing: Error retrieving credentials"
        );
        // Anything else: as the plugin said it.
        let kubelogin = aws_exec("kubelogin", &[], &[]);
        assert_eq!(
            line(Some(&kubelogin), "kubelogin: interactive login required", true),
            "credentials: kubelogin: interactive login required"
        );
        assert_eq!(line(Some(&aws), "aws: command not found", false), "credentials: aws: command not found");
        assert_eq!(
            line(None, "credential plugin: exited with 1", true),
            "credentials: credential plugin: exited with 1"
        );
    }

    #[test]
    fn an_sso_profile_is_found_in_its_section_of_the_aws_config() {
        for (profile, sso) in [
            ("default", true),
            ("dev-admin", true),
            ("with-session", true),
            ("static", false),
            ("plain", false),
            ("corp", false),
            ("missing", false),
        ] {
            assert_eq!(is_sso_profile(AWS_CONFIG, profile), sso, "{profile}");
        }
        // `[profile default]` is the default profile too.
        assert!(is_sso_profile("[profile default]\nsso_session = corp\n", "default"));
        assert!(!is_sso_profile("[profile default]\nregion = x\n[default]\nregion = y\n", "default"));
        assert!(!is_sso_profile("", "default"));
    }

    #[test]
    fn the_profile_comes_from_the_args_else_the_plugins_env_else_k9s_rss_else_default() {
        let get_token = ["eks", "get-token", "--cluster-name", "demo", "--profile", "from-args"];
        let env = [("AWS_PROFILE", "from-env"), ("AWS_REGION", "eu-central-1")];
        let process = env_of(&[("AWS_PROFILE", "from-process")]);
        // `--profile` wins, as it does for the AWS CLI.
        assert_eq!(aws_profile(&aws_exec("aws", &get_token, &env), &process), "from-args");
        assert_eq!(aws_profile(&aws_exec("aws", &["--profile=eq"], &env), &process), "eq");
        assert_eq!(aws_profile(&aws_exec("/usr/local/bin/aws", &get_token[..4], &env), &process), "from-env");
        assert_eq!(aws_profile(&aws_exec("aws", &get_token[..4], &[]), &process), "from-process");
        assert_eq!(aws_profile(&aws_exec("aws", &get_token[..4], &[("AWS_PROFILE", "")]), &process), "from-process");
        assert_eq!(aws_profile(&aws_exec("aws", &get_token[..4], &[]), &env_of(&[])), "default");
        // AWS_DEFAULT_PROFILE after AWS_PROFILE, as the AWS CLI reads them:
        // the plugin's env over k9s-rs's for each.
        let fallback = [("AWS_DEFAULT_PROFILE", "from-default")];
        assert_eq!(aws_profile(&aws_exec("aws", &[], &fallback), &process), "from-process");
        assert_eq!(aws_profile(&aws_exec("aws", &[], &fallback), &env_of(&[])), "from-default");
        assert_eq!(aws_profile(&aws_exec("aws", &[], &env), &env_of(&fallback)), "from-env");
        assert_eq!(aws_profile(&aws_exec("aws", &[], &[]), &env_of(&fallback)), "from-default");
        let both = env_of(&[("AWS_DEFAULT_PROFILE", "d"), ("AWS_PROFILE", "p")]);
        assert_eq!(aws_profile(&aws_exec("aws", &[], &[]), &both), "p");
    }

    #[test]
    fn an_sso_profiles_failure_says_to_run_aws_sso_login_with_it() {
        let d = dir("sso-config");
        let config = d.join("config");
        std::fs::write(&config, AWS_CONFIG).unwrap();
        let file = config.display().to_string();
        let message = "aws: Error when retrieving token from sso: Token has expired and refresh failed";
        let args = ["eks", "get-token", "--cluster-name", "demo"];
        let line = |exec: &ExecConfig, env: &[(&str, &str)]| credential_line(Some(exec), message, true, &env_of(env));
        let in_config = [("AWS_CONFIG_FILE", file.as_str())];
        // From the args, the plugin's env, k9s-rs's env, or the default.
        let exec = aws_exec("aws", &["eks", "get-token", "--profile", "dev-admin"], &[]);
        assert_eq!(
            line(&exec, &in_config),
            "AWS credentials expired or missing: run aws sso login --profile dev-admin"
        );
        let exec = aws_exec("/usr/local/bin/aws", &args, &[("AWS_PROFILE", "with-session")]);
        assert_eq!(
            line(&exec, &in_config),
            "AWS credentials expired or missing: run aws sso login --profile with-session"
        );
        let exec = aws_exec("aws", &args, &[]);
        assert_eq!(
            line(&exec, &[("AWS_CONFIG_FILE", &file), ("AWS_PROFILE", "dev-admin")]),
            "AWS credentials expired or missing: run aws sso login --profile dev-admin"
        );
        assert_eq!(line(&exec, &in_config), "AWS credentials expired or missing: run aws sso login");
        // The plugin's own AWS_CONFIG_FILE wins.
        let exec = aws_exec("aws", &args, &[("AWS_CONFIG_FILE", &file), ("AWS_PROFILE", "dev-admin")]);
        assert_eq!(
            line(&exec, &[("AWS_CONFIG_FILE", "/nonexistent/k9srs")]),
            "AWS credentials expired or missing: run aws sso login --profile dev-admin"
        );
        // ~/.aws/config, under HOME.
        std::fs::create_dir_all(d.join(".aws")).unwrap();
        std::fs::copy(&config, d.join(".aws/config")).unwrap();
        let home = d.display().to_string();
        let exec = aws_exec("aws", &args, &[("AWS_PROFILE", "dev-admin")]);
        assert_eq!(
            line(&exec, &[("HOME", &home)]),
            "AWS credentials expired or missing: run aws sso login --profile dev-admin"
        );
        // Not an SSO profile, no config, or not aws: the plugin's words.
        let exec = aws_exec("aws", &args, &[("AWS_PROFILE", "static")]);
        assert_eq!(
            line(&exec, &in_config),
            "AWS credentials expired or missing: Error when retrieving token from sso: Token has expired and refresh failed"
        );
        let exec = aws_exec("aws", &args, &[("AWS_PROFILE", "dev-admin")]);
        assert!(line(&exec, &[]).ends_with("Token has expired and refresh failed"));
        let exec = aws_exec("kubelogin", &args, &[("AWS_PROFILE", "dev-admin")]);
        assert!(line(&exec, &in_config).ends_with("Token has expired and refresh failed"));
        // A timeout or a network error isn't the credentials: the plugin's words.
        let exec = aws_exec("aws", &args, &[("AWS_PROFILE", "dev-admin")]);
        for (message, ran) in [
            ("aws: no credential within 60 s; stopped it", true),
            ("aws: Could not connect to the endpoint URL: \"https://sts.amazonaws.com/\"", true),
        ] {
            assert_eq!(
                credential_line(Some(&exec), message, ran, &env_of(&in_config)),
                format!("credentials: {message}")
            );
        }
        // Nothing said, only how it exited: the hint.
        assert_eq!(
            credential_line(Some(&exec), "aws: exited with exit status: 255", true, &env_of(&in_config)),
            "AWS credentials expired or missing: run aws sso login --profile dev-admin"
        );
        // It couldn't start: no login would help.
        let exec = aws_exec("aws", &args, &[("AWS_PROFILE", "dev-admin")]);
        assert_eq!(
            credential_line(Some(&exec), "aws: command not found", false, &env_of(&in_config)),
            "credentials: aws: command not found"
        );
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_timeout_is_marked_as_one() {
        let p = plugin_of(Some("aws"));
        assert!(p.failure("aws: no credential within 60 s; stopped it".into(), true).timed_out);
        assert!(!p.failure("aws: error retrieving credentials".into(), true).timed_out);
    }

    #[tokio::test]
    async fn a_reset_breaker_lets_the_next_request_through() {
        let breaker = Breaker::new(plugin_of(Some("aws")));
        let (mut svc, calls) = guarded(&breaker, vec![Err(auth_failure()), Ok(5)]);
        assert!(send(&mut svc).await.is_err());
        assert!(send(&mut svc).await.is_err());
        assert_eq!(*calls.lock().unwrap(), 1);
        breaker.reset();
        assert_eq!(breaker.failure(), None);
        assert_eq!(send(&mut svc).await, Ok(5));
        assert_eq!(*calls.lock().unwrap(), 2);
    }

    #[test]
    fn a_breakers_failure_carries_the_line() {
        let breaker = Breaker::new(Plugin::new("eks", Some(aws_exec("aws", &[], &[]))));
        let err = breaker.observe::<()>(Err(auth_failure()), 0).unwrap_err();
        let f = err.downcast_ref::<ExecFailure>().unwrap();
        assert_eq!(f.line, "AWS credentials expired or missing: Token has expired and refresh failed");
        assert_eq!(breaker.failure().map(|f| f.line), Some(f.line.clone()));
    }
}
