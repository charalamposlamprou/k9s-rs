//! Whether a newer k9s-rs is out: at most once a day, in the background,
//! k9s-rs asks GitHub for the latest release, and remembers the answer in
//! `update.toml` beside `state.toml`, so the notice shows at once on the
//! next start. Every failure (offline, rate-limited, an odd answer) is
//! silent: logged at debug level, and the notice simply doesn't show.
//!
//! `update_check = false` in the config, `K9SRS_NO_UPDATE_CHECK`, or a
//! stdout that isn't a terminal turns it off.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use crate::app::AppEvent;

/// The latest release, as GitHub's API tells it.
pub const LATEST_URL: &str = "https://api.github.com/repos/charalamposlamprou/k9s-rs/releases/latest";
/// Set (to anything) to never check.
pub const OPT_OUT_ENV: &str = "K9SRS_NO_UPDATE_CHECK";
/// How often to ask, at most.
pub const CHECK_EVERY: i64 = 24 * 3600;
/// The whole request, answer included.
const TIMEOUT: Duration = Duration::from_secs(3);
/// A release's JSON is a few KB; anything this big is not one.
const MAX_BODY: usize = 1 << 20;

/// `update.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateState {
    /// When the last check started, Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<i64>,
    /// The latest release's tag when last asked, such as `v0.14.0`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest: Option<String>,
}

/// A release version: `X.Y.Z`, with or without a leading `v`. Anything
/// else (a prerelease, build metadata, garbage) is not one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u64, u64, u64);

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        let s = s.strip_prefix('v').unwrap_or(s);
        let mut parts = s.split('.').map(|p| {
            // Digits only: "+1" and "-1" parse as numbers, but aren't.
            if p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()) { None } else { p.parse().ok() }
        });
        let v = Version(parts.next()??, parts.next()??, parts.next()??);
        parts.next().is_none().then_some(v)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "v{}.{}.{}", self.0, self.1, self.2)
    }
}

/// `latest` as `vX.Y.Z` if it is a release newer than `current`.
pub fn newer(latest: &str, current: &str) -> Option<String> {
    let (latest, current) = (Version::parse(latest)?, Version::parse(current)?);
    (latest > current).then(|| latest.to_string())
}

/// The tag of the release in a GitHub release JSON body; `None` for a
/// draft or prerelease, or a body that isn't one.
pub fn parse_release(body: &[u8]) -> Option<String> {
    #[derive(Deserialize)]
    struct Release {
        tag_name: String,
        #[serde(default)]
        draft: bool,
        #[serde(default)]
        prerelease: bool,
    }
    let r: Release = serde_json::from_slice(body).ok()?;
    (!r.draft && !r.prerelease).then_some(r.tag_name)
}

/// Whether the user lets k9s-rs ask: the config, the environment, and a
/// terminal to show the answer on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowed {
    pub config: bool,
    pub env_opt_out: bool,
    pub tty: bool,
}

impl Allowed {
    /// From the config's `update_check` and this process's environment.
    pub fn from_env(update_check: Option<bool>) -> Self {
        use std::io::IsTerminal;
        Self::new(update_check, std::env::var_os(OPT_OUT_ENV), std::io::stdout().is_terminal())
    }

    /// From the config's `update_check`, the value of
    /// [`OPT_OUT_ENV`] (set at all, even empty, opts out), and whether
    /// stdout is a terminal.
    pub fn new(update_check: Option<bool>, opt_out: Option<std::ffi::OsString>, tty: bool) -> Self {
        Self { config: update_check.unwrap_or(true), env_opt_out: opt_out.is_some(), tty }
    }

    pub fn any(self) -> bool {
        self.config && !self.env_opt_out && self.tty
    }
}

/// What to do about updates this run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// `update.toml`; `None` when there is no state directory.
    pub path: Option<PathBuf>,
    /// A newer release already known: shown from the start.
    pub cached: Option<String>,
    /// Ask GitHub now.
    pub check: bool,
}

impl Plan {
    /// `now` in Unix seconds. A check is due when none was made in the last
    /// [`CHECK_EVERY`], or the last one is dated in the future (the clock
    /// moved back). Without a state directory there is nowhere to record
    /// it, so there is no check: never more than once a day.
    pub fn new(path: Option<PathBuf>, state: &UpdateState, allowed: Allowed, current: &str, now: i64) -> Self {
        if !allowed.any() {
            return Self { path, cached: None, check: false };
        }
        let cached = state.latest.as_deref().and_then(|l| newer(l, current));
        let due = state.checked_at.is_none_or(|at| now - at >= CHECK_EVERY || at > now);
        let check = due && path.is_some();
        Self { path, cached, check }
    }
}

/// A check to make: where to record it, and when it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Due {
    pub path: PathBuf,
    pub now: i64,
}

impl Plan {
    /// The startup plan: `update.toml` beside `state_path`, the config's
    /// `update_check` and the environment, at `now`.
    pub fn at_startup(state_path: Option<&Path>, update_check: Option<bool>, current: &str, now: i64) -> Self {
        let path = state_path.map(update_path);
        let state = path.as_deref().map(load).unwrap_or_default();
        Self::new(path, &state, Allowed::from_env(update_check), current, now)
    }

    /// The check to make now, if one is due.
    pub fn due(&self, now: i64) -> Option<Due> {
        let path = self.path.clone().filter(|_| self.check)?;
        Some(Due { path, now })
    }
}

/// `update.toml` beside `state.toml`.
pub fn update_path(state_path: &Path) -> PathBuf {
    state_path.with_file_name("update.toml")
}

/// The state at `path`; empty if missing or broken.
pub fn load(path: &Path) -> UpdateState {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) => {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::debug!(path = %path.display(), "reading update state: {e}");
            }
            return UpdateState::default();
        }
    };
    toml::from_str(&text).unwrap_or_else(|e| {
        tracing::debug!(path = %path.display(), "ignoring a broken update state: {e}");
        UpdateState::default()
    })
}

pub fn save(path: &Path, state: &UpdateState) -> Result<(), String> {
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    crate::state::write_atomic(path, dir, state)
}

/// Asks GitHub for the latest release and tells the app if it is newer
/// than `current`. The check's time is recorded first, so a failure waits
/// a day too, like a success.
pub async fn check(Due { path, now }: Due, current: &'static str, tx: UnboundedSender<AppEvent>) {
    let mut state = load(&path);
    state.checked_at = Some(now);
    let record = |state: UpdateState| {
        let path = path.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(e) = save(&path, &state) {
                tracing::debug!("saving the update state: {e}");
            }
        })
    };
    let _ = record(state.clone()).await;
    let latest = match fetch_latest(current).await {
        Ok(tag) => tag,
        Err(e) => {
            tracing::debug!("update check: {e}");
            return;
        }
    };
    tracing::debug!(latest, "update check");
    state.latest = Some(latest.clone());
    let _ = record(state).await;
    if let Some(v) = newer(&latest, current) {
        let _ = tx.send(AppEvent::NewerRelease(v));
    }
}

/// How the request reaches GitHub, given the proxy settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Route {
    /// No proxy applies.
    Direct,
    /// Through an `http://` proxy, with CONNECT; and its basic auth, if any.
    Tunnel { proxy: hyper::Uri, auth: Option<hyper::header::HeaderValue> },
    /// A proxy we can't tunnel through (https://, socks…): no check, as
    /// going around it is never an option.
    Skip(String),
}

/// The route to `dst` under `proxies` (`HTTPS_PROXY`, `ALL_PROXY` and
/// `NO_PROXY`, as kube reads them).
pub fn route(proxies: &hyper_util::client::proxy::matcher::Matcher, dst: &hyper::Uri) -> Route {
    let Some(p) = proxies.intercept(dst) else { return Route::Direct };
    if p.uri().scheme_str() != Some("http") {
        return Route::Skip(format!("a {} proxy", p.uri().scheme_str().unwrap_or("schemeless")));
    }
    Route::Tunnel { proxy: p.uri().clone(), auth: p.basic_auth().cloned() }
}

/// The latest release's tag, over HTTPS with rustls and the OS trust
/// store, as kube's client does; through the proxy the environment names,
/// never around it.
async fn fetch_latest(current: &str) -> Result<String, String> {
    use hyper_util::client::legacy::connect::HttpConnector;
    use hyper_util::client::legacy::connect::proxy::Tunnel;
    use hyper_util::client::proxy::matcher::Matcher;
    use rustls_platform_verifier::BuilderVerifierExt;

    let tls = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_platform_verifier()
        .map_err(|e| e.to_string())?
        .with_no_client_auth();
    let https = hyper_rustls::HttpsConnectorBuilder::new().with_tls_config(tls).https_only().enable_http1();
    let dst: hyper::Uri = LATEST_URL.parse().map_err(|e: hyper::http::uri::InvalidUri| e.to_string())?;
    let body = match route(&Matcher::from_env(), &dst) {
        Route::Direct => get(https.build(), dst, current).await?,
        Route::Tunnel { proxy, auth } => {
            let mut tunnel = Tunnel::new(proxy, HttpConnector::new());
            if let Some(auth) = auth {
                tunnel = tunnel.with_auth(auth);
            }
            get(https.wrap_connector(tunnel), dst, current).await?
        }
        Route::Skip(why) => return Err(format!("skipped: {why}")),
    };
    parse_release(&body).ok_or_else(|| "no release tag in the answer".into())
}

/// GETs `dst` through `connector`: the body of a 2xx answer, in time.
async fn get<C>(connector: C, dst: hyper::Uri, current: &str) -> Result<hyper::body::Bytes, String>
where
    C: hyper_util::client::legacy::connect::Connect + Clone + Send + Sync + 'static,
{
    use http_body_util::{BodyExt, Empty, Limited};
    use hyper::body::Bytes;
    use hyper::header::{ACCEPT, USER_AGENT};
    use hyper_util::client::legacy::Client;
    use hyper_util::rt::TokioExecutor;

    let client: Client<_, Empty<Bytes>> = Client::builder(TokioExecutor::new()).build(connector);
    let req = hyper::Request::get(dst)
        .header(USER_AGENT, format!("k9s-rs/{current}"))
        .header(ACCEPT, "application/vnd.github+json")
        .body(Empty::new())
        .map_err(|e| e.to_string())?;
    tokio::time::timeout(TIMEOUT, async {
        let res = client.request(req).await.map_err(|e| e.to_string())?;
        if !res.status().is_success() {
            return Err(format!("HTTP {}", res.status()));
        }
        let body = Limited::new(res.into_body(), MAX_BODY).collect().await.map_err(|e| e.to_string())?;
        Ok(body.to_bytes())
    })
    .await
    .map_err(|_| "timed out".to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_semver() {
        assert_eq!(newer("v0.14.0", "0.13.0").as_deref(), Some("v0.14.0"));
        assert_eq!(newer("v0.13.0", "0.13.0"), None, "equal");
        assert_eq!(newer("v0.13.0", "0.14.0"), None, "older");
        assert_eq!(newer("v0.13.10", "0.13.9").as_deref(), Some("v0.13.10"), "numbers, not text");
        assert_eq!(newer("v1.0.0", "0.99.99").as_deref(), Some("v1.0.0"));
        assert_eq!(newer(" 0.14.0\n", "v0.13.0").as_deref(), Some("v0.14.0"), "the v is optional");
    }

    #[test]
    fn prereleases_and_garbage_are_ignored() {
        for tag in
            ["v0.14.0-rc.1", "v0.14.0+build", "v0.14", "v0.14.0.1", "latest", "", "v", "v0.-1.0", "v+1.0.0", "vv1.0.0"]
        {
            assert_eq!(Version::parse(tag), None, "{tag}");
            assert_eq!(newer(tag, "0.13.0"), None, "{tag}");
        }
        assert_eq!(newer("v0.14.0", "garbage"), None, "a current version we can't read");
    }

    #[test]
    fn a_github_release_body_gives_its_tag() {
        let body = br#"{"url":"https://api.github.com/...","tag_name":"v0.14.0","name":"v0.14.0",
            "draft":false,"prerelease":false,"assets":[{"name":"x.tar.gz"}]}"#;
        assert_eq!(parse_release(body).as_deref(), Some("v0.14.0"));
        assert_eq!(parse_release(br#"{"tag_name":"v0.15.0-rc.1","prerelease":true}"#), None);
        assert_eq!(parse_release(br#"{"tag_name":"v0.15.0","draft":true}"#), None);
        assert_eq!(parse_release(br#"{"message":"API rate limit exceeded","documentation_url":"x"}"#), None);
        assert_eq!(parse_release(b"<html>bad gateway</html>"), None);
        assert_eq!(parse_release(b""), None);
    }

    const ON: Allowed = Allowed { config: true, env_opt_out: false, tty: true };
    const NOW: i64 = 1_800_000_000;

    fn path() -> Option<PathBuf> {
        Some(PathBuf::from("/state/k9s-rs/update.toml"))
    }

    #[test]
    fn a_check_is_due_once_a_day() {
        let never = UpdateState::default();
        assert!(Plan::new(path(), &never, ON, "0.13.0", NOW).check, "never checked");
        let at = |t| UpdateState { checked_at: Some(t), latest: None };
        assert!(!Plan::new(path(), &at(NOW - 60), ON, "0.13.0", NOW).check, "a minute ago");
        assert!(!Plan::new(path(), &at(NOW - CHECK_EVERY + 1), ON, "0.13.0", NOW).check);
        assert!(Plan::new(path(), &at(NOW - CHECK_EVERY), ON, "0.13.0", NOW).check, "a day ago");
        assert!(Plan::new(path(), &at(NOW + 3600), ON, "0.13.0", NOW).check, "the clock moved back");
        assert!(!Plan::new(None, &never, ON, "0.13.0", NOW).check, "nowhere to record it");
    }

    #[test]
    fn the_cached_answer_shows_at_once() {
        let state = UpdateState { checked_at: Some(NOW - 60), latest: Some("v0.14.0".into()) };
        let plan = Plan::new(path(), &state, ON, "0.13.0", NOW);
        assert_eq!(plan.cached.as_deref(), Some("v0.14.0"));
        assert!(!plan.check, "and no new check within the day");
        assert_eq!(Plan::new(path(), &state, ON, "0.14.0", NOW).cached, None, "already on it");
        let garbage = UpdateState { latest: Some("nonsense".into()), ..state };
        assert_eq!(Plan::new(path(), &garbage, ON, "0.13.0", NOW).cached, None);
    }

    #[test]
    fn opting_out_turns_off_the_check_and_the_notice() {
        let state = UpdateState { checked_at: None, latest: Some("v0.14.0".into()) };
        for allowed in
            [Allowed { config: false, ..ON }, Allowed { env_opt_out: true, ..ON }, Allowed { tty: false, ..ON }]
        {
            let plan = Plan::new(path(), &state, allowed, "0.13.0", NOW);
            assert!(!plan.check && plan.cached.is_none(), "{allowed:?}");
        }
    }

    #[test]
    fn the_config_key_and_the_environment_decide() {
        assert!(!Allowed::new(Some(false), None, true).any());
        assert!(Allowed::new(Some(true), None, true).any() && Allowed::new(None, None, true).any());
        for set in ["1", "0", ""] {
            let a = Allowed::new(None, Some(set.into()), true);
            assert!(a.env_opt_out && !a.any(), "{set:?}");
        }
        assert!(!Allowed::new(None, None, false).any(), "not a terminal");
    }

    fn github() -> hyper::Uri {
        LATEST_URL.parse().unwrap()
    }

    fn proxies(https: &str, no: &str) -> hyper_util::client::proxy::matcher::Matcher {
        hyper_util::client::proxy::matcher::Matcher::builder().https(https).no(no).build()
    }

    #[test]
    fn no_proxy_goes_direct() {
        assert_eq!(route(&proxies("", ""), &github()), Route::Direct);
        assert_eq!(route(&proxies("http://proxy:3128", "api.github.com"), &github()), Route::Direct);
        assert_eq!(route(&proxies("http://proxy:3128", ".github.com"), &github()), Route::Direct);
    }

    #[test]
    fn an_http_proxy_is_tunnelled_through_with_its_auth() {
        let Route::Tunnel { proxy, auth } = route(&proxies("http://proxy:3128", "localhost"), &github()) else {
            panic!("not tunnelled")
        };
        assert_eq!(proxy.authority().unwrap().as_str(), "proxy:3128");
        assert_eq!(auth, None);
        let Route::Tunnel { proxy, auth } = route(&proxies("http://me:secret@proxy:3128", ""), &github()) else {
            panic!("not tunnelled")
        };
        assert!(!proxy.to_string().contains("secret"), "the credentials go in the header: {proxy}");
        // base64("me:secret")
        assert_eq!(auth.unwrap().to_str().unwrap(), "Basic bWU6c2VjcmV0");
        let bare = route(&proxies("proxy:3128", ""), &github());
        assert!(matches!(bare, Route::Tunnel { .. }), "a scheme-less proxy is http: {bare:?}");
    }

    #[test]
    fn a_proxy_we_cannot_tunnel_through_skips_the_check() {
        for p in ["socks5://proxy:1080", "socks5h://proxy:1080", "https://proxy:3128"] {
            assert!(matches!(route(&proxies(p, ""), &github()), Route::Skip(_)), "{p}");
        }
    }

    #[test]
    fn the_state_round_trips_beside_state_toml() {
        let dir = std::env::temp_dir().join(format!("k9s-rs-update-{}", std::process::id()));
        let path = update_path(&dir.join("state.toml"));
        assert_eq!(path, dir.join("update.toml"));
        assert_eq!(load(&path), UpdateState::default(), "missing");
        let state = UpdateState { checked_at: Some(NOW), latest: Some("v0.14.0".into()) };
        save(&path, &state).unwrap();
        assert_eq!(load(&path), state);
        std::fs::write(&path, "not = [toml").unwrap();
        assert_eq!(load(&path), UpdateState::default(), "broken");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
