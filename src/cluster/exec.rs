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
    /// The plugin is `aws` and its session ran out: the command that logs
    /// in again (`aws sso login --profile P`), which `L` runs instead of
    /// the plugin. In a [`Breaker`]'s template: the command, should the
    /// message say so ([`ExecFailure::with`]).
    pub sso: Option<String>,
}

impl ExecFailure {
    /// This failure (a template) with `message`: the SSO login stays only
    /// if the message says the session ran out.
    pub fn with(&self, message: String, ran: bool) -> Self {
        let sso = self.sso.clone().filter(|_| sso_expired(&message));
        Self { message, ran, sso, ..self.clone() }
    }
}

/// What the AWS CLI says when its SSO session ran out, lower-cased.
const SSO_TEXTS: &[&str] = &[
    "sso session associated with this profile has expired or is otherwise invalid",
    "error loading sso token",
    "token has expired and refresh failed",
    "aws sso login",
];

/// The error line's lead for an [`ExecFailure::sso`].
pub const SSO_EXPIRED: &str = "AWS SSO session expired";

/// Whether a plugin's message says its AWS SSO session ran out.
pub fn sso_expired(message: &str) -> bool {
    let message = message.to_lowercase();
    SSO_TEXTS.iter().any(|t| message.contains(t))
}

/// The SSO login command for an `aws` plugin, whatever it said.
pub fn sso_candidate(exec: Option<&ExecConfig>) -> Option<String> {
    exec.and_then(SsoLogin::of).map(|l| l.command_line())
}

/// The SSO login command, when `exec` is `aws` and `message` says its
/// session ran out.
pub fn sso_fix(exec: Option<&ExecConfig>, message: &str) -> Option<String> {
    sso_candidate(exec).filter(|_| sso_expired(message))
}

/// `aws sso login` for an `aws eks get-token` plugin: with the plugin's
/// profile (`--profile` in its args, else its env's `AWS_PROFILE`) and env.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsoLogin {
    /// The plugin's own command (`aws`, or a path to it).
    pub command: String,
    pub profile: Option<String>,
    pub env: Vec<(String, String)>,
}

impl SsoLogin {
    /// `None` unless the plugin's command is `aws`.
    pub fn of(exec: &ExecConfig) -> Option<Self> {
        let command = exec.command.clone().filter(|c| name(Some(c)) == "aws")?;
        let env: Vec<(String, String)> = (exec.env.iter().flatten())
            .filter_map(|e| Some((e.get("name")?.clone(), e.get("value")?.clone())))
            .collect();
        let from_env = env.iter().rev().find(|(n, _)| n == "AWS_PROFILE").map(|(_, v)| v.clone());
        let args: Vec<&String> = exec.args.iter().flatten().collect();
        let from_args = args.iter().enumerate().find_map(|(i, a)| match a.strip_prefix("--profile") {
            Some("") => args.get(i + 1).map(|v| v.to_string()),
            Some(rest) => rest.strip_prefix('=').map(str::to_owned),
            None => None,
        });
        // `--profile` wins over `AWS_PROFILE`, as in the AWS CLI.
        let profile = from_args.filter(|p| !p.is_empty()).or(from_env).filter(|p| !p.is_empty());
        Some(Self { command, profile, env })
    }

    /// What it runs, as told to the user.
    pub fn command_line(&self) -> String {
        match &self.profile {
            Some(p) => format!("aws sso login --profile {p}"),
            None => "aws sso login".into(),
        }
    }

    /// Runs it with the terminal (the AWS CLI opens the browser and
    /// prints its code). Blocks until it exits.
    pub fn run(&self) -> Result<(), String> {
        let mut cmd = Command::new(&self.command);
        cmd.args(["sso", "login"]);
        if let Some(p) = &self.profile {
            cmd.args(["--profile", p]);
        }
        cmd.envs(self.env.iter().map(|(n, v)| (n, v)));
        let status = (cmd.stdin(Stdio::inherit()).stdout(Stdio::inherit()).stderr(Stdio::inherit()).status())
            .map_err(|e| format!("aws sso login failed: {e}"))?;
        match status.code() {
            Some(0) => Ok(()),
            Some(code) => Err(format!("aws sso login failed (exit {code})")),
            None => Err(format!("aws sso login failed ({status})")),
        }
    }
}

/// An error whose plugin's AWS SSO session ran out, with what fixes it
/// (`aws sso login …`) said after it, as text; any other error as it is.
pub fn name_the_fix(err: anyhow::Error) -> anyhow::Error {
    match err.downcast_ref::<ExecFailure>().and_then(|f| f.sso.clone()) {
        Some(fix) => anyhow::anyhow!("{err:#}; {SSO_EXPIRED}: run {fix}"),
        None => err,
    }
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
    let sso = sso_fix(exec, &message);
    Some(ExecFailure { context: context.to_owned(), message, interactive, ran, sso })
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
    // Shut when the plugin has exited and its output had time to show: a
    // child it left behind (a browser opener) may hold the pipe open for
    // long after, and the reader is left to it, writing nothing more.
    let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (done_tx, done) = std::sync::mpsc::channel::<()>();
    let shut = closed.clone();
    std::thread::spawn(move || {
        let (mut filter, mut term, mut buf) = (StdoutFilter::default(), std::io::stdout(), [0u8; 4096]);
        while let Ok(n @ 1..) = stdout.read(&mut buf) {
            if shut.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            filter.feed(&buf[..n], &mut term);
        }
        filter.finish(&mut term);
        let _ = done_tx.send(());
    });
    let status = child.wait().map_err(|e| format!("waiting for {name}: {e}"))?;
    let _ = done.recv_timeout(OUTPUT_GRACE);
    closed.store(true, std::sync::atomic::Ordering::SeqCst);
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
    let (mut cmd, name) = command(exec, false).map_err(|e| (e, false))?;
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
                return Err((format!("{name}: no credential within {} s; stopped it", timeout.as_secs()), true));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err((format!("{name}: {e}"), false)),
        }
    };
    let (stdout, stderr) = (stdout.take(OUTPUT_GRACE), stderr.take(OUTPUT_GRACE));
    if !status.success() {
        let line = String::from_utf8_lossy(&stderr).lines().map(str::trim).find(|l| !l.is_empty()).map(str::to_owned);
        return Err((format!("{name}: {}", line.unwrap_or_else(|| format!("exited with {status}"))), true));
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
        self.auth.breaker.template().with(message, ran)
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

/// A plugin's stdout on its way to the terminal: everything from the first
/// `{` (JSON), or the first line that starts YAML (`apiVersion:`, `kind:`,
/// `status:`, `---`), on is dropped, so a token never lands in the
/// scrollback.
#[derive(Default)]
struct StdoutFilter {
    /// The start of the current line, held until it shows whether it is a
    /// credential; `None` once it was let through.
    held: Option<Vec<u8>>,
    dropping: bool,
    started: bool,
}

const CREDENTIAL_STARTS: [&[u8]; 5] = [b"{", b"apiVersion:", b"kind:", b"status:", b"---"];

impl StdoutFilter {
    fn feed(&mut self, chunk: &[u8], out: &mut impl Write) {
        if !self.started {
            (self.started, self.held) = (true, Some(Vec::new()));
        }
        for &b in chunk {
            // JSON may start anywhere on a line.
            if b == b'{' {
                if let Some(held) = self.held.take().filter(|h| h.iter().any(|c| !c.is_ascii_whitespace())) {
                    let _ = out.write_all(&held);
                }
                self.dropping = true;
            }
            if self.dropping {
                break;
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
/// the terminal (for an expired AWS SSO session, `aws sso login`), then
/// quiet again; an SSO failure left names its fix. Anything else fails as it is: a plugin
/// that can't start isn't retried.
pub fn login_then_retry<T>(
    mut quiet: impl FnMut() -> anyhow::Result<T>,
    login: impl FnOnce(&ExecFailure) -> Result<(), String>,
) -> anyhow::Result<T> {
    let err = match quiet() {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    // An expired AWS SSO session is renewed by `aws sso login` (`login`
    // runs that), not by the plugin: allowed whatever the plugin's mode.
    let Some(failed) = (err.downcast_ref::<ExecFailure>()).filter(|f| f.ran && (f.interactive || f.sso.is_some()))
    else {
        return Err(err);
    };
    let fix = |e: anyhow::Error| match &failed.sso {
        Some(fix) => anyhow::anyhow!("{e:#}; {SSO_EXPIRED}: run {fix}"),
        None => e,
    };
    login(failed).map_err(|why| fix(anyhow::anyhow!("{}; logging in: {why}", failed.message)))?;
    quiet().map_err(|e| match e.downcast_ref::<ExecFailure>().and_then(|f| f.sso.clone()) {
        Some(fix) => anyhow::anyhow!("{e:#}; {SSO_EXPIRED}: run {fix}"),
        None => e,
    })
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
    /// Counts openings: only a request admitted since the last one (the
    /// probe) can close it, not one sent before it opened.
    generation: u64,
}

impl Breaker {
    pub fn new(template: ExecFailure, command: Option<String>) -> Self {
        let state = BreakerState { failure: None, opened: Instant::now(), probing: false, generation: 0 };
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
    fn admit(&self) -> Result<Admitted, ExecFailure> {
        let mut state = self.state();
        let generation = state.generation;
        match &state.failure {
            None => Ok(Admitted { guard: ProbeGuard(None), generation }),
            Some(_) if !state.probing && state.opened.elapsed() >= self.cooldown => {
                state.probing = true;
                Ok(Admitted { guard: ProbeGuard(Some(self.clone())), generation })
            }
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
            tracing::warn!(context = %failure.context, "credential plugin: {}; requests fail until a login", failure.message);
            state.generation += 1;
        } else {
            tracing::debug!(context = %failure.context, "credential plugin still failing: {}", failure.message);
        }
        state.failure = Some(failure);
        state.opened = Instant::now();
    }

    /// A request came back: a plugin failure opens the breaker (logged
    /// once per opening) and is put into words; a response closes it, and
    /// so does any other error of the probe (it got past the plugin).
    fn observe<T>(&self, res: Result<T, BoxError>, probe: bool, generation: u64) -> Result<T, BoxError> {
        let mut state = self.state();
        if probe {
            state.probing = false;
        }
        // Sent since the last opening: it went through the plugin as it is now.
        let current = generation == state.generation;
        match res {
            Ok(t) => {
                if current {
                    state.failure = None;
                }
                Ok(t)
            }
            Err(e) => match describe(&*e, self.command.as_deref()) {
                Some((message, ran)) => {
                    let failure = self.template.with(message, ran);
                    Self::open_in(&mut state, failure.clone());
                    Err(Box::new(failure))
                }
                None => {
                    if probe && current {
                        state.failure = None;
                    }
                    Err(e)
                }
            },
        }
    }
}

/// What `admit` lets through: its generation, and the probe's guard.
struct Admitted {
    guard: ProbeGuard,
    generation: u64,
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
    admitted: Option<Result<Admitted, ExecFailure>>,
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
        let Admitted { mut guard, generation } = match self.admitted.take().unwrap_or_else(|| self.breaker.admit()) {
            Ok(admitted) => admitted,
            Err(failure) => return Box::pin(futures::future::ready(Err(Box::new(failure) as BoxError))),
        };
        let probe = guard.0.is_some();
        let fut = self.inner.call(req);
        let breaker = self.breaker.clone();
        // Moved into the future, so dropping it unpolled frees the probe too.
        Box::pin(async move {
            let res = fut.await.map_err(Into::into);
            guard.disarm();
            breaker.observe(res, probe, generation)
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
        ExecFailure { context: "eks".into(), message: String::new(), interactive: true, ran: true, sso: None }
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
        let breaker = Breaker::new(template(), None);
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
        let breaker = Breaker::new(template(), Some("aws".into()));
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
    async fn only_a_request_sent_since_the_breaker_opened_can_close_it() {
        let breaker = Breaker::new(template(), None).with_cooldown(Duration::from_millis(10));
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
        // The probe, sent since, does.
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(send(&mut svc).await, Ok(3));
        assert_eq!(breaker.failure(), None);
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
        assert!(ran, "a login may help");
        std::fs::remove_dir_all(d).unwrap();
    }

    /// A child the plugin leaves behind (a browser opener) holds its
    /// stdout open: neither run waits for it.
    #[test]
    fn a_child_left_holding_stdout_doesnt_hang_a_run() {
        let d = dir("leftover");
        let body = r#"sleep 30 & echo '{"status":{"token":"t"}}'"#;
        let plugin = script(&d, "kubelogin", body);
        let start = Instant::now();
        assert_eq!(run_quiet(&exec_config(&plugin, None)), Ok(Credential::Token { token: "t".into(), expires: None }));
        run_interactive(&exec_config(&plugin, None)).unwrap();
        assert!(start.elapsed() < Duration::from_secs(3), "{:?}", start.elapsed());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_credentials_debug_never_shows_the_token() {
        let c = Credential::Token { token: "s3cret".into(), expires: None };
        let debug = format!("{c:?}");
        assert!(!debug.contains("s3cret") && debug.contains("redacted"), "{debug}");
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
        assert_eq!(filtered(&["ok\n", "status:\n  token: secret\n"]), "ok\n");
        assert_eq!(filtered(&["ok\n---\n", "kind: ExecCredential\n"]), "ok\n");
        // JSON anywhere on a line.
        assert_eq!(filtered(&["done: {\"status\":{\"token\":\"secret\"}}\n"]), "done: ");
        assert_eq!(filtered(&[]), "");
    }

    fn failed(ran: bool, interactive: bool) -> anyhow::Error {
        anyhow::Error::new(ExecFailure {
            context: "eks".into(),
            message: "aws: expired".into(),
            interactive,
            ran,
            sso: None,
        })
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

    // ---- AWS SSO --------------------------------------------------------------

    #[test]
    fn an_expired_aws_sso_session_is_told_by_the_aws_clis_texts() {
        for (message, expired) in [
            ("aws: Token has expired and refresh failed", true),
            ("aws: Error when retrieving token from sso: Token has expired and refresh failed", true),
            (
                "aws: The SSO session associated with this profile has expired or is otherwise invalid. To refresh \
                 this SSO session run aws sso login with the corresponding profile.",
                true,
            ),
            ("aws: Error loading SSO Token: Token for my-sso does not exist", true),
            ("aws: run `aws sso login` to refresh", true),
            ("aws: TOKEN HAS EXPIRED AND REFRESH FAILED", true),
            ("aws: An error occurred (AccessDenied) when calling the AssumeRole operation", false),
            ("aws: Unable to locate credentials. You can configure credentials by running \"aws configure\".", false),
            ("aws: command not found", false),
            ("aws: exited with exit status: 255", false),
            ("", false),
        ] {
            assert_eq!(sso_expired(message), expired, "{message}");
        }
    }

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

    #[test]
    fn the_sso_profile_comes_from_the_args_else_the_env_else_none() {
        let get_token = ["eks", "get-token", "--cluster-name", "demo", "--profile", "from-args"];
        let env = [("AWS_PROFILE", "from-env"), ("AWS_REGION", "eu-central-1")];
        // `--profile` wins, as it does for the AWS CLI.
        let login = SsoLogin::of(&aws_exec("aws", &get_token, &env)).unwrap();
        assert_eq!(login.profile.as_deref(), Some("from-args"));
        assert_eq!(login.command_line(), "aws sso login --profile from-args");
        let login = SsoLogin::of(&aws_exec("/usr/local/bin/aws", &get_token[..4], &env)).unwrap();
        assert_eq!(login.profile.as_deref(), Some("from-env"));
        assert_eq!(login.command_line(), "aws sso login --profile from-env");
        let login = SsoLogin::of(&aws_exec("aws", &["eks", "get-token", "--profile=eq"], &[])).unwrap();
        assert_eq!(login.profile.as_deref(), Some("eq"));
        let login = SsoLogin::of(&aws_exec("aws", &["eks", "get-token", "--cluster-name", "demo"], &[])).unwrap();
        assert_eq!(login.profile, None);
        assert_eq!(login.command_line(), "aws sso login");
        // An empty AWS_PROFILE names none.
        let login = SsoLogin::of(&aws_exec("aws", &[], &[("AWS_PROFILE", "")])).unwrap();
        assert_eq!(login.profile, None);
    }

    #[test]
    fn other_plugins_have_no_sso_login_whatever_they_say() {
        for command in ["kubelogin", "gke-gcloud-auth-plugin", "/opt/bin/aws-iam-authenticator", "awscli"] {
            let exec = aws_exec(command, &["get-token"], &[("AWS_PROFILE", "p")]);
            assert_eq!(SsoLogin::of(&exec), None, "{command}");
            assert_eq!(sso_fix(Some(&exec), "x: Token has expired and refresh failed"), None, "{command}");
        }
        let aws = aws_exec("aws", &[], &[("AWS_PROFILE", "p")]);
        assert_eq!(
            sso_fix(Some(&aws), "aws: Token has expired and refresh failed").as_deref(),
            Some("aws sso login --profile p")
        );
        assert_eq!(sso_fix(Some(&aws), "aws: AccessDenied"), None);
        assert_eq!(sso_fix(None, "aws: Token has expired and refresh failed"), None);
    }

    /// A fake `aws`, first on the PATH the exec env sets: it records its
    /// args and env, and exits with `code`.
    fn fake_aws(d: &Path, code: u8) -> (PathBuf, ExecConfig) {
        let seen = d.join("seen");
        script(
            d,
            "aws",
            &format!("printf '%s\\n' \"$*\" \"$AWS_PROFILE\" \"$AWS_REGION\" > '{}'; exit {code}", seen.display()),
        );
        let path = format!("{}:/usr/bin:/bin", d.display());
        let env = [("PATH", path.as_str()), ("AWS_PROFILE", "dev-admin"), ("AWS_REGION", "eu-central-1")];
        (seen, aws_exec("aws", &["eks", "get-token", "--cluster-name", "demo"], &env))
    }

    #[test]
    fn sso_login_runs_aws_sso_login_with_the_plugins_env() {
        let d = dir("sso-ok");
        let (seen, exec) = fake_aws(&d, 0);
        SsoLogin::of(&exec).unwrap().run().unwrap();
        let seen = std::fs::read_to_string(&seen).unwrap();
        assert_eq!(seen.lines().collect::<Vec<_>>(), ["sso login --profile dev-admin", "dev-admin", "eu-central-1"]);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_failed_sso_login_says_how_it_exited() {
        let d = dir("sso-fail");
        let (seen, exec) = fake_aws(&d, 3);
        assert_eq!(SsoLogin::of(&exec).unwrap().run().unwrap_err(), "aws sso login failed (exit 3)");
        assert!(seen.exists(), "it ran");
        let missing = aws_exec("/nonexistent/k9srs/aws", &[], &[]);
        let err = SsoLogin::of(&missing).unwrap().run().unwrap_err();
        assert!(err.starts_with("aws sso login failed: "), "{err}");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_plugin_failure_carries_the_sso_fix_only_for_an_expired_aws_session() {
        let aws = aws_exec("aws", &["--profile", "p"], &[]);
        let template = ExecFailure {
            context: "eks".into(),
            message: String::new(),
            interactive: true,
            ran: true,
            sso: sso_candidate(Some(&aws)),
        };
        let f = template.with("aws: Token has expired and refresh failed".into(), true);
        assert_eq!(f.sso.as_deref(), Some("aws sso login --profile p"));
        assert_eq!(template.with("aws: AccessDenied".into(), true).sso, None);
        let breaker = Breaker::new(template, Some("aws".into()));
        let err = breaker.observe::<()>(Err(auth_failure()), false, 0).unwrap_err();
        let f = err.downcast_ref::<ExecFailure>().unwrap();
        assert_eq!(f.sso.as_deref(), Some("aws sso login --profile p"));
    }

    #[test]
    fn startup_runs_the_sso_login_then_retries_once_and_names_the_fix_if_that_fails() {
        let sso_failure = || {
            let f = ExecFailure {
                context: "eks".into(),
                message: "aws: Token has expired and refresh failed".into(),
                interactive: false,
                ran: true,
                sso: Some("aws sso login --profile p".into()),
            };
            anyhow::Error::new(f).context("connecting")
        };
        // Logged in: connected (even for a plugin that may not have the terminal).
        let calls = RefCell::new(Vec::new());
        let res = login_then_retry(
            || {
                calls.borrow_mut().push("quiet");
                if calls.borrow().len() == 1 { Err(sso_failure()) } else { Ok(7) }
            },
            |f| {
                assert_eq!(f.sso.as_deref(), Some("aws sso login --profile p"));
                calls.borrow_mut().push("login");
                Ok(())
            },
        );
        assert_eq!(res.unwrap(), 7);
        assert_eq!(*calls.borrow(), ["quiet", "login", "quiet"]);
        // The login failed: the fix is named.
        let res: anyhow::Result<()> =
            login_then_retry(|| Err(sso_failure()), |_| Err("aws sso login failed (exit 1)".into()));
        let msg = format!("{:#}", res.unwrap_err());
        assert!(msg.contains("aws sso login failed (exit 1)"), "{msg}");
        assert!(msg.ends_with("AWS SSO session expired: run aws sso login --profile p"), "{msg}");
        // Still expired after it: named too.
        let res: anyhow::Result<()> = login_then_retry(|| Err(sso_failure()), |_| Ok(()));
        let msg = format!("{:#}", res.unwrap_err());
        assert!(msg.ends_with("AWS SSO session expired: run aws sso login --profile p"), "{msg}");
        // `explain` names it too.
        let f = ExecFailure {
            context: "eks".into(),
            message: "aws: Token has expired and refresh failed".into(),
            interactive: true,
            ran: true,
            sso: Some("aws sso login".into()),
        };
        let msg = format!("{:#}", name_the_fix(anyhow::Error::new(f).context("connecting")));
        assert!(msg.ends_with("AWS SSO session expired: run aws sso login"), "{msg}");
        let msg = format!("{:#}", name_the_fix(anyhow::anyhow!("refused")));
        assert_eq!(msg, "refused");
    }
}
