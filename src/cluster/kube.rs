//! [`Cluster`] backed by a real API server.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use async_trait::async_trait;
use futures::stream::{self, BoxStream};
use futures::{AsyncBufReadExt, StreamExt, TryStreamExt, future};
use k8s_openapi::api::authorization::v1::{ResourceAttributes, SelfSubjectAccessReview, SelfSubjectAccessReviewSpec};
use k8s_openapi::api::core::v1::{Event, Node, Pod};
use kube::api::{
    AttachParams, AttachedProcess, DeleteParams, EvictParams, ListParams, LogParams, Patch, PatchParams, PostParams,
    PropagationPolicy, TerminalSize,
};
use kube::client::ClientBuilder;
use kube::config::{Config, KubeConfigOptions, Kubeconfig, NamedContext};
use kube::core::DynamicObject;
use kube::core::discovery::v2::APIGroupDiscovery;
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client};

use super::{
    AsyncReadWrite, Cluster, ClusterError, ClusterInfo, KubeconfigNow, LogOpts, LogTarget, Usage, UsageKind,
    WatchEvent, WatchParams, error_chain,
};
use crate::cluster::exec::{self, Breaker, ExecFailure};
use crate::model::access::{Answer, Check};
use crate::model::columns::PrinterColumn;
use crate::model::quantity;
use crate::model::registry::ResourceKind;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;

#[derive(Debug, Clone, Default)]
pub struct ConnectOpts {
    pub kubeconfig: Option<PathBuf>,
    pub context: Option<String>,
    /// Refuse every change, whatever the UI asks for.
    pub readonly: bool,
    /// `--readonly`: read-only for good, whatever the config says later.
    pub cli_readonly: bool,
}

/// How to connect to `context`, and the config's settings for it. One place
/// for the startup connect and `:ctx`: the cluster refuses changes exactly
/// when the app shows read-only (`--readonly`, else the config).
pub fn connect_opts(
    config: &crate::config::Config,
    kubeconfig: Option<PathBuf>,
    context: &str,
    cli_readonly: bool,
) -> (ConnectOpts, crate::config::Settings) {
    let settings = config.settings_for(context, cli_readonly);
    let opts = ConnectOpts { kubeconfig, context: Some(context.to_owned()), readonly: settings.readonly, cli_readonly };
    (opts, settings)
}

pub struct KubeCluster {
    info: ClusterInfo,
    contexts: Vec<ClusterInfo>,
    client: Client,
    /// Live: a config reload sets it in place ([`Cluster::set_readonly`]).
    readonly: AtomicBool,
    /// `--readonly`: `readonly` can't be turned off.
    cli_readonly: bool,
    /// Opens when the credential plugin fails on a token refresh: requests
    /// then fail fast, and the TUI offers a login.
    breaker: Breaker,
    /// Where the kubeconfig was read from (`None`: `KUBECONFIG` or the
    /// default), and what this context's entries were then.
    source: Option<PathBuf>,
    fingerprint: Option<u64>,
}

/// What `kubectl rollout restart` sets on a pod template.
const RESTARTED_AT: &str = "kubectl.kubernetes.io/restartedAt";

/// A context's kubeconfig, read and resolved: all of a connect but the
/// credentials. Nothing runs (no exec plugin) and the terminal isn't used,
/// so it can be done while the terminal is being asked something.
pub struct Prepared {
    info: ClusterInfo,
    contexts: Vec<ClusterInfo>,
    /// Its credential plugin, if any, set to run quietly ([`exec::quiet`]).
    config: Config,
    /// The kubeconfig lets the plugin have the terminal (no
    /// `interactiveMode: Never`).
    interactive: bool,
    readonly: bool,
    cli_readonly: bool,
    source: Option<PathBuf>,
    fingerprint: Option<u64>,
}

impl Prepared {
    /// Builds the client. A credential plugin (`exec`: `aws eks get-token`,
    /// kubelogin) runs here, and on every token refresh, quietly: input
    /// closed, output captured. Its failure is an [`ExecFailure`]. Needs
    /// the runtime: the client spawns a task.
    pub fn connect(self) -> Result<KubeCluster> {
        let breaker = self.breaker();
        let client = self.client(&breaker)?;
        let readonly = AtomicBool::new(self.readonly);
        let (info, contexts, cli_readonly) = (self.info, self.contexts, self.cli_readonly);
        let (source, fingerprint) = (self.source, self.fingerprint);
        Ok(KubeCluster { info, contexts, client, readonly, cli_readonly, breaker, source, fingerprint })
    }

    /// The startup connect, before the TUI, with the terminal in its normal
    /// mode: quiet first, and if the plugin failed and may be interactive,
    /// it runs once with the terminal (so the user can log in), then quiet
    /// again, picking up what the login cached.
    pub fn connect_or_login(self) -> Result<KubeCluster> {
        let breaker = self.breaker();
        let client = exec::login_then_retry(
            || self.client(&breaker),
            |failed| {
                eprintln!("k9s-rs: {}: {}", failed.context, failed.message);
                if let Some(fix) = &failed.sso {
                    eprintln!("k9s-rs: running {fix}…");
                    return self.sso_login();
                }
                eprintln!("k9s-rs: running the credential plugin so you can log in…");
                self.login()
            },
        )?;
        let readonly = AtomicBool::new(self.readonly);
        let (info, contexts, cli_readonly) = (self.info, self.contexts, self.cli_readonly);
        let (source, fingerprint) = (self.source, self.fingerprint);
        Ok(KubeCluster { info, contexts, client, readonly, cli_readonly, breaker, source, fingerprint })
    }

    /// Runs the context's credential plugin with the terminal, so the user
    /// can log in; refused when the kubeconfig says `interactiveMode: Never`.
    /// Blocks until it exits.
    pub fn login(&self) -> Result<(), String> {
        let exec = self.config.auth_info.exec.as_ref().ok_or("this context has no credential plugin")?;
        if !self.interactive {
            return Err("this context's credential plugin is non-interactive (interactiveMode: Never)".into());
        }
        exec::run_interactive(exec)
    }

    /// Runs `aws sso login` for this context's `aws` plugin, with the
    /// terminal ([`exec::SsoLogin`]). Blocks until it exits.
    pub fn sso_login(&self) -> Result<(), String> {
        let exec = self.config.auth_info.exec.as_ref().ok_or("this context has no credential plugin")?;
        exec::SsoLogin::of(exec).ok_or("this context's credential plugin isn't aws")?.run()
    }

    /// The breaker for this context's client.
    fn breaker(&self) -> Breaker {
        let template = ExecFailure {
            context: self.info.context.clone(),
            message: String::new(),
            interactive: self.interactive,
            ran: true,
            sso: exec::sso_candidate(self.config.auth_info.exec.as_ref()),
        };
        Breaker::new(template, self.config.auth_info.exec.as_ref().and_then(|e| e.command.clone()))
    }

    /// A client behind `breaker`. A credential plugin that hands out
    /// tokens runs here once, quietly, and then only when its token is due
    /// ([`exec::ExecAuth`]); one that hands out a client certificate is
    /// left to kube (quiet too).
    fn client(&self, breaker: &Breaker) -> Result<Client> {
        let mut config = self.config.clone();
        let auth = &config.auth_info;
        // kube would use the plugin only without these.
        let plugin = auth.exec.clone().filter(|_| {
            auth.auth_provider.is_none()
                && (auth.username.is_none() || auth.password.is_none())
                && auth.token.is_none()
                && auth.token_file.is_none()
        });
        let Some(exec) = plugin else {
            return Ok(ClientBuilder::try_from(config)?.with_layer(breaker).build());
        };
        let failed = |(message, ran): (String, bool)| {
            let sso = exec::sso_fix(Some(&exec), &message);
            let failed =
                ExecFailure { context: self.info.context.clone(), message, interactive: self.interactive, ran, sso };
            tracing::warn!(context = %failed.context, "credential plugin: {}", failed.message);
            anyhow::Error::new(failed)
        };
        match exec::run_quiet(&exec).map_err(failed)? {
            exec::Credential::Token { token, expires } => {
                config.auth_info.exec = None;
                let auth = exec::ExecAuth::new(exec, token, expires, breaker.clone());
                Ok(ClientBuilder::try_from(config)?.with_layer(&auth).with_layer(breaker).build())
            }
            exec::Credential::Certificate => {
                let builder = ClientBuilder::try_from(config).map_err(|e| {
                    match exec::failure(&e, &self.info.context, Some(&exec), self.interactive) {
                        Some(f) => failed((f.message, f.ran)),
                        None => e.into(),
                    }
                })?;
                Ok(builder.with_layer(breaker).build())
            }
        }
    }
}

impl KubeCluster {
    /// Builds a client for a kubeconfig context. Nothing is sent to the API
    /// server yet, so this doesn't fail when the cluster is down.
    pub async fn connect(opts: ConnectOpts) -> Result<Self> {
        Self::prepare(opts).await?.connect()
    }

    /// The first half of [`connect`](Self::connect): the kubeconfig, without
    /// the credentials.
    pub async fn prepare(opts: ConnectOpts) -> Result<Prepared> {
        let loaded = read_kubeconfig(&opts)?;
        let info = loaded.info(opts.context.as_deref())?;
        let contexts = contexts_from(&loaded).all;
        let fingerprint = fingerprint(&loaded, &info.context);
        let options = KubeConfigOptions { context: Some(info.context.clone()), ..Default::default() };
        // With the pairs added in memory: a pair connects like any context.
        let mut config = Config::from_custom_kubeconfig(loaded.kubeconfig, &options).await?;
        let interactive = exec::quiet(&mut config);
        let info = ClusterInfo { server: config.cluster_url.to_string(), ..info };
        let readonly = opts.readonly || opts.cli_readonly;
        let (cli_readonly, source) = (opts.cli_readonly, opts.kubeconfig);
        Ok(Prepared { info, contexts, config, interactive, readonly, cli_readonly, source, fingerprint })
    }

    pub fn client(&self) -> &Client {
        &self.client
    }
}

/// Every context of the kubeconfig, and which one is current.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Contexts {
    pub all: Vec<ClusterInfo>,
    pub current: Option<String>,
    /// Contexts that exist but can't be used, with why.
    pub broken: Vec<(String, String)>,
    /// The kubeconfig has no contexts at all: `all` are only its
    /// cluster+user pairs ([`ClusterInfo::paired`]), made in memory. With
    /// contexts, pairs may follow them in `all` too.
    pub without_contexts: bool,
}

/// What to do at launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Startup {
    Connect(String),
    /// Let the user pick a context; `reason` says why, if it wasn't asked for.
    Pick {
        reason: Option<String>,
    },
}

/// Why the picker lists clusters rather than contexts.
pub const PAIRS_REASON: &str = "the kubeconfig has no contexts: these are its clusters, each with the user of the same name (nothing is written to the kubeconfig)";
/// Why the picker is empty.
pub const NO_PAIRS_REASON: &str = "the kubeconfig has no contexts, and no cluster has a user of the same name";
/// How to add a context, for when there's nothing to connect to.
pub const ADD_CONTEXT: &str = "kubectl config set-context NAME --cluster CLUSTER --user USER";

/// The kubeconfig as k9s-rs uses it, for listing and connecting alike, so
/// the two agree.
struct Loaded {
    kubeconfig: Kubeconfig,
    /// Contexts added here, in memory only, one for each cluster that has a
    /// user of exactly the same name, named after it (as `aws eks
    /// update-kubeconfig` names them), unless a real context uses that
    /// cluster or has that name. These names, after the real contexts.
    paired: Vec<String>,
    /// The file has no contexts of its own.
    without_contexts: bool,
}

impl Loaded {
    /// `kubeconfig` with its pairs. Never written back: the file stays as
    /// it is.
    fn new(mut kubeconfig: Kubeconfig) -> Self {
        let without_contexts = kubeconfig.contexts.is_empty();
        let taken = |name: &str| {
            kubeconfig.contexts.iter().any(|c| c.name == name || c.context.as_ref().is_some_and(|c| c.cluster == name))
        };
        let names: Vec<String> = (kubeconfig.clusters.iter())
            .filter(|c| kubeconfig.auth_infos.iter().any(|u| u.name == c.name))
            .filter(|c| !taken(&c.name))
            .map(|c| c.name.clone())
            .collect();
        kubeconfig.contexts.extend(names.iter().map(|name| NamedContext {
            name: name.clone(),
            context: Some(kube::config::Context {
                cluster: name.clone(),
                user: Some(name.clone()),
                ..Default::default()
            }),
            other: Default::default(),
        }));
        Self { kubeconfig, paired: names, without_contexts }
    }

    fn is_paired(&self, context: &str) -> bool {
        self.paired.iter().any(|n| n == context)
    }

    /// [`resolve_info`], marking a pair as one.
    fn info(&self, wanted: Option<&str>) -> Result<ClusterInfo> {
        let info = resolve_info(&self.kubeconfig, wanted)?;
        Ok(ClusterInfo { paired: self.is_paired(&info.context), ..info })
    }
}

/// What connecting to `context` takes from the kubeconfig: the context,
/// and the cluster and user entries it names (server, CA, client cert and
/// key, token, exec plugin), as one number. `None`: no such context.
fn fingerprint(loaded: &Loaded, context: &str) -> Option<u64> {
    use std::hash::{Hash, Hasher};
    let kubeconfig = &loaded.kubeconfig;
    let named = kubeconfig.contexts.iter().find(|c| c.name == context)?;
    let ctx = named.context.as_ref();
    let cluster = ctx.and_then(|c| kubeconfig.clusters.iter().find(|n| n.name == c.cluster));
    let user = ctx.and_then(|c| c.user.as_ref()).and_then(|u| kubeconfig.auth_infos.iter().find(|n| n.name == *u));
    // Serialized in memory only, then hashed: the secrets aren't kept. As
    // a `Value` first: its maps are sorted, kube's (an exec env, say) are
    // in a different order on every read.
    let text = serde_json::to_value((named, cluster, user)).map(|v| v.to_string()).unwrap_or_default();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    Some(hasher.finish())
}

fn read_kubeconfig(opts: &ConnectOpts) -> Result<Loaded> {
    let kubeconfig = match &opts.kubeconfig {
        Some(path) => Kubeconfig::read_from(path).with_context(|| format!("reading {}", path.display()))?,
        None => Kubeconfig::read()?,
    };
    Ok(Loaded::new(kubeconfig))
}

/// Reads the kubeconfig's contexts: without any, its cluster+user pairs
/// ([`Loaded`]). Fails only when the kubeconfig can't be read.
pub fn load_contexts(opts: &ConnectOpts) -> Result<Contexts> {
    Ok(contexts_from(&read_kubeconfig(opts)?))
}

/// [`load_contexts`] of a kubeconfig already read.
pub fn contexts_of(kubeconfig: Kubeconfig) -> Contexts {
    contexts_from(&Loaded::new(kubeconfig))
}

fn contexts_from(loaded: &Loaded) -> Contexts {
    let kubeconfig = &loaded.kubeconfig;
    let mut all = Vec::new();
    let mut broken = Vec::new();
    for c in &kubeconfig.contexts {
        match loaded.info(Some(&c.name)) {
            Ok(mut i) => {
                i.server = kubeconfig
                    .clusters
                    .iter()
                    .find(|cl| cl.name == i.cluster)
                    .and_then(|cl| cl.cluster.as_ref())
                    .and_then(|cl| cl.server.clone())
                    .unwrap_or_default();
                all.push(i);
            }
            Err(e) => broken.push((c.name.clone(), e.to_string())),
        }
    }
    let without_contexts = loaded.without_contexts;
    // A current context names a context the file doesn't have.
    let current = kubeconfig.current_context.clone().filter(|_| !without_contexts);
    Contexts { all, current, broken, without_contexts }
}

/// Connect to `wanted` (else the current context) if there is one, else
/// ask. `force_picker` is the `ctx` subcommand.
pub fn startup(contexts: &Contexts, wanted: Option<&str>, force_picker: bool) -> Result<Startup> {
    let known = |n: &str| contexts.all.iter().any(|c| c.context == n);
    if contexts.without_contexts {
        // Pick among the pairs, or say why there are none; `--context`
        // names a pair like any context.
        return Ok(match wanted {
            Some(w) if known(w) && !force_picker => Startup::Connect(w.to_owned()),
            _ if contexts.all.is_empty() => Startup::Pick { reason: Some(NO_PAIRS_REASON.into()) },
            Some(w) if !known(w) => Startup::Pick { reason: Some(format!("no context named {w:?}; {PAIRS_REASON}")) },
            _ => Startup::Pick { reason: Some(PAIRS_REASON.into()) },
        });
    }
    if contexts.all.is_empty() {
        if contexts.broken.is_empty() {
            bail!("the kubeconfig has no contexts, so there's nothing to connect to");
        }
        let why: Vec<String> = contexts.broken.iter().map(|(_, e)| e.clone()).collect();
        bail!("none of the kubeconfig's contexts is usable: {}", why.join("; "));
    }
    let broken = |n: &str| contexts.broken.iter().find(|(b, _)| b == n).map(|(_, e)| e.clone());
    if force_picker {
        // `ctx --context x` names where to start: say so if it isn't there.
        let reason =
            wanted.filter(|w| !known(w)).map(|w| broken(w).unwrap_or_else(|| format!("no context named {w:?}")));
        return Ok(Startup::Pick { reason });
    }
    Ok(match (wanted, contexts.current.as_deref().filter(|n| !n.is_empty())) {
        (Some(w), _) if known(w) => Startup::Connect(w.to_owned()),
        (Some(w), _) => Startup::Pick { reason: Some(broken(w).unwrap_or_else(|| format!("no context named {w:?}"))) },
        (None, Some(c)) if known(c) => Startup::Connect(c.to_owned()),
        (None, Some(c)) => Startup::Pick {
            reason: Some(
                broken(c).unwrap_or_else(|| format!("the current context {c:?} isn't in the kubeconfig; pick one")),
            ),
        },
        (None, None) => Startup::Pick { reason: Some("the kubeconfig has no current context; pick one".into()) },
    })
}

/// Why there's nothing to connect to, and how to fix it. A kubeconfig can
/// list clusters and users but no contexts pairing them (kubectl can't
/// connect then either); the same-named ones are paired in memory
/// ([`Loaded`]), so this is about the rest.
fn no_contexts(kubeconfig: &Kubeconfig) -> String {
    let mut msg = String::from("the kubeconfig has no contexts, so there's nothing to connect to");
    if kubeconfig.clusters.is_empty() {
        msg.push_str(" (and no clusters either)");
        return msg;
    }
    msg.push_str(&format!(
        ".\nIt lists {} cluster(s) and {} user(s); a context pairs one of each. Add one with:\n  {ADD_CONTEXT}",
        kubeconfig.clusters.len(),
        kubeconfig.auth_infos.len()
    ));
    msg
}

/// Picks the context (`wanted`, else the current one) and reads what the
/// header shows from it. `server` is filled in by the caller.
fn resolve_info(kubeconfig: &Kubeconfig, wanted: Option<&str>) -> Result<ClusterInfo> {
    if kubeconfig.contexts.is_empty() {
        bail!("{}", no_contexts(kubeconfig));
    }
    let names = || kubeconfig.contexts.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ");
    let name = wanted
        .or(kubeconfig.current_context.as_deref())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| anyhow!("the kubeconfig has no current context; pass --context (available: {})", names()))?;
    let ctx = kubeconfig
        .contexts
        .iter()
        .find(|c| c.name == name)
        .ok_or_else(|| anyhow!("context {name:?} not found in the kubeconfig (available: {})", names()))?
        .context
        .as_ref()
        .ok_or_else(|| anyhow!("context {name:?} is empty"))?;
    Ok(ClusterInfo {
        context: name.to_owned(),
        cluster: ctx.cluster.clone(),
        user: ctx.user.clone().unwrap_or_default(),
        namespace: ctx.namespace.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| "default".into()),
        server: String::new(),
        paired: false,
    })
}

#[async_trait]
impl Cluster for KubeCluster {
    fn info(&self) -> &ClusterInfo {
        &self.info
    }

    fn set_readonly(&self, on: bool) {
        let on = on || self.cli_readonly;
        tracing::info!(context = %self.info.context, readonly = on, "cluster read-only set");
        self.readonly.store(on, Ordering::SeqCst);
    }

    async fn server_version(&self) -> Result<String, ClusterError> {
        Ok(self.client.apiserver_version().await?.git_version)
    }

    fn exec_failure(&self) -> Option<ExecFailure> {
        self.breaker.failure()
    }

    fn clear_exec_failure(&self) {
        self.breaker.close();
    }

    async fn kubeconfig_now(&self) -> KubeconfigNow {
        let opts = ConnectOpts { kubeconfig: self.source.clone(), ..Default::default() };
        let context = self.info.context.clone();
        let read = tokio::task::spawn_blocking(move || read_kubeconfig(&opts).map(|l| fingerprint(&l, &context)));
        match read.await {
            Ok(Ok(None)) => KubeconfigNow::Gone,
            Ok(Ok(now)) if now == self.fingerprint => KubeconfigNow::Unchanged,
            Ok(Ok(Some(now))) => KubeconfigNow::Changed(now),
            // Half-written, or moved away for a moment: try again later.
            Ok(Err(e)) => {
                tracing::warn!("reading the kubeconfig again: {e:#}");
                KubeconfigNow::Unchanged
            }
            Err(e) => {
                tracing::warn!("reading the kubeconfig again: {e}");
                KubeconfigNow::Unchanged
            }
        }
    }

    fn contexts(&self) -> Vec<ClusterInfo> {
        self.contexts.clone()
    }

    async fn get(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<DynamicObject, ClusterError> {
        match self.dynamic_api(kind, namespace).get(name).await {
            Err(e) => Err(not_found(&e).unwrap_or(e.into())),
            Ok(obj) => Ok(obj),
        }
    }

    async fn usage(
        &self,
        kind: UsageKind,
        namespace: Option<&str>,
        label_selector: Option<&str>,
    ) -> Result<Vec<Usage>, ClusterError> {
        let lp = label_selector.map_or_else(ListParams::default, |l| ListParams::default().labels(l));
        let req = ::kube::core::request::Request::new(metrics_path(kind, namespace))
            .list(&lp)
            .map_err(|e| ClusterError::Other(e.to_string()))?;
        match self.client.request::<::kube::core::ObjectList<DynamicObject>>(req).await {
            // No metrics-server: the API group is missing (404) or its
            // APIService has no backend (503).
            Err(::kube::Error::Api(s)) if s.code == 404 || s.code == 503 => Err(ClusterError::MetricsNotServed),
            Err(e) => Err(e.into()),
            Ok(list) => Ok(list.items.iter().map(|o| usage_of(kind, o)).collect()),
        }
    }

    async fn list(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> Result<Vec<DynamicObject>, ClusterError> {
        let mut lp = ListParams::default();
        if let Some(l) = label_selector {
            lp = lp.labels(l);
        }
        if let Some(f) = field_selector {
            lp = lp.fields(f);
        }
        Ok(self.dynamic_api(kind, namespace).list(&lp).await?.items)
    }

    async fn list_metadata(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
    ) -> Result<Vec<DynamicObject>, ClusterError> {
        let list = self.dynamic_api(kind, namespace).list_metadata(&ListParams::default()).await?;
        let types = kube::core::TypeMeta { api_version: kind.api_version(), kind: kind.kind.clone() };
        Ok(list
            .items
            .into_iter()
            .map(|m| DynamicObject {
                types: Some(types.clone()),
                metadata: super::names_only(m.metadata),
                data: serde_json::json!({}),
            })
            .collect())
    }

    async fn events_for(&self, namespace: Option<&str>, uid: &str) -> Result<Vec<Event>, ClusterError> {
        let api: Api<Event> = match namespace {
            Some(ns) => Api::namespaced(self.client.clone(), ns),
            None => Api::all(self.client.clone()),
        };
        let lp = ListParams::default().fields(&format!("involvedObject.uid={uid}"));
        Ok(api.list(&lp).await?.items)
    }

    fn logs(&self, target: &LogTarget, opts: LogOpts) -> BoxStream<'static, Result<String, String>> {
        let api: Api<Pod> = Api::namespaced(self.client.clone(), &target.namespace);
        let lp = LogParams {
            container: target.container.clone(),
            follow: opts.follow,
            tail_lines: opts.tail_lines,
            previous: opts.previous,
            since_time: opts.since_time.as_deref().and_then(|t| t.parse().ok()),
            since_seconds: if opts.since_time.is_some() { None } else { opts.since_seconds },
            timestamps: true,
            ..LogParams::default()
        };
        let pod = target.pod.clone();
        stream::once(async move { api.log_stream(&pod, &lp).await })
            .flat_map(|res| match res {
                Ok(reader) => reader.lines().map_err(|e| e.to_string()).boxed(),
                Err(e) => stream::once(future::ready(Err(error_chain(&e)))).boxed(),
            })
            .boxed()
    }

    async fn delete(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
        force: bool,
    ) -> Result<(), ClusterError> {
        self.writable()?;
        let params = if force {
            DeleteParams {
                grace_period_seconds: Some(0),
                propagation_policy: Some(PropagationPolicy::Background),
                ..DeleteParams::default()
            }
        } else {
            DeleteParams::background()
        };
        self.dynamic_api(kind, namespace).delete(name, &params).await?;
        Ok(())
    }

    async fn delete_helper(&self, namespace: &str, name: &str) -> Result<(), ClusterError> {
        // No `writable()`: cleanup of what k9s-rs created is never refused.
        let api: Api<Pod> = Api::namespaced(self.client.clone(), namespace);
        match api.delete(name, &DeleteParams::background()).await {
            Ok(_) => Ok(()),
            Err(e) => Err(not_found(&e).unwrap_or(e.into())),
        }
    }

    async fn replace(&self, kind: &ResourceKind, obj: DynamicObject) -> Result<(), ClusterError> {
        self.writable()?;
        let name = obj.metadata.name.clone().ok_or_else(|| ClusterError::Other("the object has no name".into()))?;
        let api = self.dynamic_api(kind, obj.metadata.namespace.as_deref());
        api.replace(&name, &PostParams::default(), &obj).await?;
        Ok(())
    }

    async fn scale(&self, kind: &ResourceKind, namespace: &str, name: &str, replicas: i32) -> Result<(), ClusterError> {
        self.writable()?;
        let patch = serde_json::json!({ "spec": { "replicas": replicas } });
        self.dynamic_api(kind, Some(namespace))
            .patch_scale(name, &PatchParams::default(), &Patch::Merge(&patch))
            .await?;
        Ok(())
    }

    async fn restart(&self, kind: &ResourceKind, namespace: &str, name: &str) -> Result<(), ClusterError> {
        self.writable()?;
        let now = k8s_openapi::jiff::Timestamp::now().to_string();
        let patch = serde_json::json!({
            "spec": { "template": { "metadata": { "annotations": { RESTARTED_AT: now } } } }
        });
        self.dynamic_api(kind, Some(namespace)).patch(name, &PatchParams::default(), &Patch::Merge(&patch)).await?;
        Ok(())
    }

    async fn create(&self, kind: &ResourceKind, obj: DynamicObject) -> Result<(), ClusterError> {
        self.writable()?;
        let api = self.dynamic_api(kind, obj.metadata.namespace.as_deref());
        api.create(&PostParams::default(), &obj).await?;
        Ok(())
    }

    async fn patch_json(
        &self,
        kind: &ResourceKind,
        namespace: &str,
        name: &str,
        patch: serde_json::Value,
    ) -> Result<(), ClusterError> {
        self.writable()?;
        let patch: json_patch::Patch =
            serde_json::from_value(patch).map_err(|e| ClusterError::Other(format!("not a JSON Patch: {e}")))?;
        self.dynamic_api(kind, Some(namespace)).patch(name, &PatchParams::default(), &Patch::Json::<()>(patch)).await?;
        Ok(())
    }

    async fn patch_merge(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
        patch: serde_json::Value,
    ) -> Result<(), ClusterError> {
        self.writable()?;
        match self.dynamic_api(kind, namespace).patch(name, &PatchParams::default(), &Patch::Merge(&patch)).await {
            Ok(_) => Ok(()),
            Err(e) => Err(conflict(&e).unwrap_or_else(|| e.into())),
        }
    }

    async fn patch_status_merge(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
        patch: serde_json::Value,
    ) -> Result<(), ClusterError> {
        self.writable()?;
        match self.dynamic_api(kind, namespace).patch_status(name, &PatchParams::default(), &Patch::Merge(&patch)).await
        {
            Ok(_) => Ok(()),
            Err(e) => Err(conflict(&e).unwrap_or_else(|| e.into())),
        }
    }

    async fn cordon(&self, node: &str, on: bool) -> Result<(), ClusterError> {
        self.writable()?;
        let api: Api<Node> = Api::all(self.client.clone());
        let patch = serde_json::json!({ "spec": { "unschedulable": on } });
        api.patch(node, &PatchParams::default(), &Patch::Merge(&patch)).await?;
        Ok(())
    }

    async fn evict(&self, namespace: &str, pod: &str) -> Result<(), ClusterError> {
        self.writable()?;
        let api: Api<Pod> = Api::namespaced(self.client.clone(), namespace);
        match api.evict(pod, &EvictParams::default()).await {
            Ok(_) => Ok(()),
            Err(::kube::Error::Api(status)) if status.code == 429 => {
                Err(ClusterError::Blocked(format!("{namespace}/{pod}: {}", status.message)))
            }
            Err(::kube::Error::Api(status)) if status.code == 404 => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    async fn can_i(&self, check: &Check) -> Result<Answer, ClusterError> {
        // A POST, but of a review the server answers and drops, not of an
        // object: deliberately not behind `writable()`, so `--readonly`
        // can still ask what it may do.
        let review = SelfSubjectAccessReview {
            spec: SelfSubjectAccessReviewSpec {
                resource_attributes: Some(ResourceAttributes {
                    verb: Some(check.verb.clone()),
                    group: Some(check.group.clone()),
                    resource: Some(check.resource.clone()),
                    subresource: check.subresource.clone(),
                    namespace: check.namespace.clone(),
                    ..ResourceAttributes::default()
                }),
                non_resource_attributes: None,
            },
            ..SelfSubjectAccessReview::default()
        };
        let api: Api<SelfSubjectAccessReview> = Api::all(self.client.clone());
        let status = api.create(&PostParams::default(), &review).await?.status.unwrap_or_default();
        let reason = [status.reason, status.evaluation_error].into_iter().flatten().filter(|s| !s.is_empty());
        Ok(Answer { allowed: status.allowed, reason: reason.collect::<Vec<_>>().join("; ") })
    }

    async fn port_forward(
        &self,
        namespace: &str,
        pod: &str,
        port: u16,
    ) -> Result<Box<dyn AsyncReadWrite>, ClusterError> {
        // Not a change: allowed in read-only mode.
        let api: Api<Pod> = Api::namespaced(self.client.clone(), namespace);
        let mut forwarder = api.portforward(pod, &[port]).await?;
        let stream =
            forwarder.take_stream(port).ok_or_else(|| ClusterError::Other(format!("no stream for port {port}")))?;
        let error = forwarder
            .take_error(port)
            .map(|f| Box::pin(f) as std::pin::Pin<Box<dyn Future<Output = Option<String>> + Send>>);
        Ok(Box::new(ForwardedStream { stream, forwarder, error }))
    }

    async fn shell(
        &self,
        target: &LogTarget,
        command: &str,
        size: (u16, u16),
    ) -> Result<AttachedProcess, ClusterError> {
        self.writable()?;
        let api: Api<Pod> = Api::namespaced(self.client.clone(), &target.namespace);
        let mut ap = AttachParams::interactive_tty();
        if let Some(c) = &target.container {
            ap = ap.container(c);
        }
        let mut proc = api.exec(&target.pod, ["sh", "-c", command], &ap).await?;
        if let Some(mut tx) = proc.terminal_size() {
            use futures::SinkExt;
            let _ = tx.send(TerminalSize { width: size.0, height: size.1 }).await;
        }
        Ok(proc)
    }

    async fn discover(&self) -> Result<Vec<ResourceKind>, ClusterError> {
        // Aggregated discovery (k8s >= 1.30) is two requests for everything.
        let aggregated =
            future::try_join(self.client.list_core_api_versions_aggregated(), self.client.list_api_groups_aggregated())
                .await;
        match aggregated {
            Ok((core, groups)) => Ok(from_aggregated(core.items.iter().chain(&groups.items))),
            Err(e) => {
                tracing::info!("aggregated discovery unavailable, asking each group: {}", error_chain(&e));
                self.discover_per_group().await
            }
        }
    }

    async fn printer_columns(&self, kind: &ResourceKind) -> Result<Option<Vec<PrinterColumn>>, ClusterError> {
        let api: Api<CustomResourceDefinition> = Api::all(self.client.clone());
        let Some(crd) = api.get_opt(&kind.full_name()).await? else { return Ok(None) };
        let version = crd.spec.versions.into_iter().find(|v| v.name == kind.version);
        Ok(version.map(|v| {
            v.additional_printer_columns
                .unwrap_or_default()
                .into_iter()
                .map(|c| PrinterColumn {
                    name: c.name,
                    type_: c.type_,
                    json_path: c.json_path,
                    priority: c.priority.unwrap_or(0),
                })
                .collect()
        }))
    }

    fn watch(&self, kind: &ResourceKind, params: &WatchParams) -> BoxStream<'static, WatchEvent> {
        let api = self.dynamic_api(kind, params.namespace.as_deref());
        let mut config = watcher::Config::default().page_size(super::LIST_PAGE);
        if let Some(selector) = &params.label_selector {
            config = config.labels(selector);
        }
        if let Some(selector) = &params.field_selector {
            config = config.fields(selector);
        }
        watcher(api, config)
            .backoff(watch_backoff())
            .map(|event| match event {
                Ok(watcher::Event::Init) => WatchEvent::Init,
                Ok(watcher::Event::InitApply(o)) => WatchEvent::InitApply(o),
                Ok(watcher::Event::InitDone) => WatchEvent::InitDone,
                Ok(watcher::Event::Apply(o)) => WatchEvent::Apply(o),
                Ok(watcher::Event::Delete(o)) => WatchEvent::Delete(o),
                Err(e) => watch_error(&e),
            })
            .boxed()
    }
}

/// A watch failure: the server's refusal (403) apart from everything else.
fn watch_error(e: &watcher::Error) -> WatchEvent {
    let status = match e {
        watcher::Error::InitialListFailed(kube::Error::Api(s))
        | watcher::Error::WatchStartFailed(kube::Error::Api(s))
        | watcher::Error::WatchFailed(kube::Error::Api(s))
        | watcher::Error::WatchError(s) => Some(s),
        _ => None,
    };
    match status {
        // kube's `is_forbidden` looks only at the reason; a bare 403 counts too.
        Some(s) if s.code == 403 || s.is_forbidden() => WatchEvent::Forbidden(s.message.clone()),
        _ => WatchEvent::Error(error_chain(e)),
    }
}

/// How long a dead watch waits before retrying: 1 s doubling to 5 s, with
/// jitter. kube's default (up to 30 s, jittered to ~60 s) leaves a
/// recovered cluster looking dead for most of a minute.
fn watch_backoff() -> watcher::ExponentialBackoff {
    backon::ExponentialBuilder::default()
        .with_min_delay(Duration::from_secs(1))
        .with_max_delay(Duration::from_secs(5))
        .with_factor(2.0)
        .with_jitter()
        .without_max_times()
        .into()
}

/// A port-forward stream that keeps its [`Portforwarder`] alive, and ends
/// its connection to the API server when dropped.
struct ForwardedStream {
    stream: tokio::io::DuplexStream,
    forwarder: kube::api::Portforwarder,
    /// What the pod reports when the port can't be used (e.g. connection
    /// refused); surfaced as a read error.
    error: Option<std::pin::Pin<Box<dyn Future<Output = Option<String>> + Send>>>,
}

impl Drop for ForwardedStream {
    fn drop(&mut self) {
        self.forwarder.abort();
    }
}

impl tokio::io::AsyncRead for ForwardedStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        use std::task::Poll;
        let this = &mut *self;
        let read = std::pin::Pin::new(&mut this.stream).poll_read(cx, buf);
        // Data first; on a wait or the end, the pod's error explains why.
        if matches!(&read, Poll::Ready(Ok(())) if !buf.filled().is_empty()) {
            return read;
        }
        if let Some(error) = this.error.as_mut() {
            match error.as_mut().poll(cx) {
                Poll::Ready(Some(msg)) => {
                    this.error = None;
                    return Poll::Ready(Err(io::Error::other(msg)));
                }
                Poll::Ready(None) => this.error = None,
                Poll::Pending => {}
            }
        }
        read
    }
}

impl tokio::io::AsyncWrite for ForwardedStream {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<io::Result<usize>> {
        std::pin::Pin::new(&mut self.stream).poll_write(cx, buf)
    }

    fn poll_flush(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<io::Result<()>> {
        std::pin::Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}

impl KubeCluster {
    fn writable(&self) -> Result<(), ClusterError> {
        if self.readonly.load(Ordering::SeqCst) { Err(ClusterError::ReadOnly) } else { Ok(()) }
    }

    fn dynamic_api(&self, kind: &ResourceKind, namespace: Option<&str>) -> Api<DynamicObject> {
        let ar = kind.api_resource();
        match (namespace, kind.namespaced) {
            (Some(ns), true) => Api::namespaced_with(self.client.clone(), ns, &ar),
            _ => Api::all_with(self.client.clone(), &ar),
        }
    }

    /// Discovery for servers without the aggregated endpoint: one request
    /// per group, all at once.
    async fn discover_per_group(&self) -> Result<Vec<ResourceKind>, ClusterError> {
        let client = &self.client;
        let mut lists = vec![("v1".to_owned(), client.list_core_api_resources("v1").await?)];
        let groups = client.list_api_groups().await?;
        let versions = groups.groups.iter().filter_map(|g| g.preferred_version.as_ref().or(g.versions.first()));
        let fetched = future::join_all(versions.map(|gv| async move {
            (gv.group_version.clone(), client.list_api_group_resources(&gv.group_version).await)
        }))
        .await;
        for (gv, res) in fetched {
            match res {
                Ok(list) => lists.push((gv, list)),
                // One broken aggregated API (a common sight with
                // metrics-server down) shouldn't hide everything else.
                Err(e) => tracing::warn!("discovery of {gv} failed: {}", error_chain(&e)),
            }
        }
        let mut kinds = Vec::new();
        for (gv, list) in lists {
            let (group, version) = gv.rsplit_once('/').unwrap_or(("", &gv));
            for r in list.resources.into_iter().filter(|r| !r.name.contains('/')) {
                kinds.push(ResourceKind {
                    group: group.to_owned(),
                    version: version.to_owned(),
                    singular: if r.singular_name.is_empty() { r.kind.to_lowercase() } else { r.singular_name },
                    kind: r.kind,
                    plural: r.name,
                    short_names: r.short_names.unwrap_or_default(),
                    namespaced: r.namespaced,
                    verbs: r.verbs,
                });
            }
        }
        Ok(kinds)
    }
}

/// Where metrics.k8s.io serves pod or node usage.
fn metrics_path(kind: UsageKind, namespace: Option<&str>) -> String {
    const BASE: &str = "/apis/metrics.k8s.io/v1beta1";
    match (kind, namespace) {
        (UsageKind::Nodes, _) => format!("{BASE}/nodes"),
        (UsageKind::Pods, Some(ns)) => format!("{BASE}/namespaces/{ns}/pods"),
        (UsageKind::Pods, None) => format!("{BASE}/pods"),
    }
}

/// A PodMetrics (its containers summed) or NodeMetrics as a [`Usage`].
/// Quantities that don't parse count as 0.
fn usage_of(kind: UsageKind, obj: &DynamicObject) -> Usage {
    let (mut cpu_milli, mut mem_bytes) = (0, 0);
    let mut add = |u: &serde_json::Value| {
        let q = |key: &str| u.get(key).and_then(|v| v.as_str());
        cpu_milli = u64::saturating_add(cpu_milli, q("cpu").and_then(quantity::cpu_milli).unwrap_or(0));
        mem_bytes = u64::saturating_add(mem_bytes, q("memory").and_then(quantity::bytes).unwrap_or(0));
    };
    match kind {
        UsageKind::Nodes => obj.data.get("usage").into_iter().for_each(&mut add),
        UsageKind::Pods => {
            let containers = obj.data.get("containers").and_then(|c| c.as_array()).into_iter().flatten();
            containers.filter_map(|c| c.get("usage")).for_each(&mut add);
        }
    }
    Usage {
        namespace: obj.metadata.namespace.clone().unwrap_or_default(),
        name: obj.metadata.name.clone().unwrap_or_default(),
        cpu_milli,
        mem_bytes,
    }
}

/// Each group's preferred (first) version's resources.
fn from_aggregated<'a>(groups: impl Iterator<Item = &'a APIGroupDiscovery>) -> Vec<ResourceKind> {
    let mut kinds = Vec::new();
    for g in groups {
        let group = g.metadata.as_ref().and_then(|m| m.name.clone()).unwrap_or_default();
        let Some(v) = g.versions.first() else { continue };
        let Some(version) = v.version.clone() else { continue };
        for r in &v.resources {
            let (Some(plural), Some(kind)) = (&r.resource, r.response_kind.as_ref().and_then(|k| k.kind.clone()))
            else {
                continue;
            };
            kinds.push(ResourceKind {
                group: group.clone(),
                version: version.clone(),
                singular: r.singular_resource.clone().unwrap_or_else(|| kind.to_lowercase()),
                kind,
                plural: plural.clone(),
                short_names: r.short_names.clone(),
                namespaced: r.scope.as_deref() == Some("Namespaced"),
                verbs: r.verbs.clone(),
            });
        }
    }
    kinds
}

/// A 404 as the server says it (`pods "web" not found`), not kube's dump of the whole status.
fn not_found(e: &::kube::Error) -> Option<ClusterError> {
    let ::kube::Error::Api(s) = e else { return None };
    (s.code == 404).then(|| {
        let message = s.message.trim();
        ClusterError::NotFound(if message.is_empty() { error_chain(e) } else { message.to_owned() })
    })
}

/// A 409 as the server says it, not kube's dump of the whole status.
fn conflict(e: &::kube::Error) -> Option<ClusterError> {
    let ::kube::Error::Api(s) = e else { return None };
    (s.code == 409).then(|| {
        let message = s.message.trim();
        ClusterError::Conflict(if message.is_empty() { error_chain(e) } else { message.to_owned() })
    })
}

#[cfg(test)]
mod tests {
    #[test]
    fn not_found_says_the_servers_message_not_the_status_dump() {
        let status: ::kube::core::Status = serde_json::from_value(serde_json::json!({
            "status": "Failure", "code": 404, "reason": "NotFound", "message": "pods \"nope\" not found",
            "details": {"name": "nope", "kind": "pods"}}))
        .unwrap();
        let e = ::kube::Error::Api(Box::new(status));
        let msg = not_found(&e).expect("a 404").to_string();
        assert_eq!(msg, "pods \"nope\" not found");
        assert!(!msg.contains("ErrorResponse") && !msg.contains("Status {"), "{msg}");
        let other: ::kube::core::Status =
            serde_json::from_value(serde_json::json!({"code": 500, "message": "boom"})).unwrap();
        assert!(not_found(&::kube::Error::Api(Box::new(other))).is_none());
    }

    use super::*;

    #[test]
    fn metrics_paths() {
        let base = "/apis/metrics.k8s.io/v1beta1";
        assert_eq!(metrics_path(UsageKind::Pods, Some("shop")), format!("{base}/namespaces/shop/pods"));
        assert_eq!(metrics_path(UsageKind::Pods, None), format!("{base}/pods"));
        assert_eq!(metrics_path(UsageKind::Nodes, Some("shop")), format!("{base}/nodes"));
        assert_eq!(metrics_path(UsageKind::Nodes, None), format!("{base}/nodes"));
    }

    #[test]
    fn pod_usage_sums_containers_and_node_usage_reads_the_top() {
        let pod: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "metrics.k8s.io/v1beta1", "kind": "PodMetrics",
            "metadata": {"name": "duo", "namespace": "shop"},
            "containers": [
                {"name": "main", "usage": {"cpu": "250m", "memory": "128Mi"}},
                {"name": "side", "usage": {"cpu": "1500000n", "memory": "1Mi"}},
            ],
        }))
        .unwrap();
        let u = usage_of(UsageKind::Pods, &pod);
        assert_eq!((u.namespace.as_str(), u.name.as_str()), ("shop", "duo"));
        assert_eq!((u.cpu_milli, u.mem_bytes), (252, 129 * 1024 * 1024));

        let node: DynamicObject = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "n1"}, "usage": {"cpu": "2", "memory": "1Gi"},
        }))
        .unwrap();
        let u = usage_of(UsageKind::Nodes, &node);
        assert_eq!((u.namespace.as_str(), u.name.as_str(), u.cpu_milli, u.mem_bytes), ("", "n1", 2000, 1 << 30));
    }

    #[test]
    fn usage_counts_an_unparseable_quantity_as_zero_and_never_overflows() {
        let pod: DynamicObject = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "odd", "namespace": "shop"},
            "containers": [
                {"name": "a", "usage": {"cpu": "lots", "memory": "128Mi"}},
                {"name": "b", "usage": {"cpu": "100m", "memory": "plenty"}},
                {"name": "c"},
            ],
        }))
        .unwrap();
        let u = usage_of(UsageKind::Pods, &pod);
        assert_eq!((u.cpu_milli, u.mem_bytes), (100, 128 << 20));
        let huge = serde_json::json!({"cpu": "18446744073709551Ki", "memory": "16000000000Ti"});
        let pod: DynamicObject = serde_json::from_value(serde_json::json!({
            "metadata": {"name": "big", "namespace": "shop"},
            "containers": [{"name": "a", "usage": huge}, {"name": "b", "usage": huge}],
        }))
        .unwrap();
        let u = usage_of(UsageKind::Pods, &pod);
        assert!(u.cpu_milli >= 1 && u.mem_bytes >= 1, "sums saturate instead of panicking: {u:?}");
    }

    #[test]
    fn a_409_is_a_conflict_with_the_servers_message_and_anything_else_is_not() {
        let status = |code: u16, message: &str| {
            Box::new(kube::core::Status { code, message: message.into(), ..Default::default() })
        };
        let msg = "Operation cannot be fulfilled on applications.argoproj.io \"x\": the object has been modified";
        let e = conflict(&::kube::Error::Api(status(409, msg))).expect("a 409");
        assert!(matches!(&e, ClusterError::Conflict(m) if m == msg), "{e}");
        assert!(conflict(&::kube::Error::Api(status(404, "gone"))).is_none());
        assert!(conflict(&::kube::Error::Api(status(500, "boom"))).is_none());
    }

    #[test]
    fn a_403_is_forbidden_with_the_servers_message_and_anything_else_an_error() {
        let status = |code: u16, message: &str| {
            Box::new(kube::core::Status { code, message: message.into(), ..Default::default() })
        };
        let refused = "pods is forbidden: User \"dev\" cannot list resource \"pods\" in the namespace \"kube-system\"";
        for e in [
            watcher::Error::InitialListFailed(kube::Error::Api(status(403, refused))),
            watcher::Error::WatchStartFailed(kube::Error::Api(status(403, refused))),
            watcher::Error::WatchError(status(403, refused)),
        ] {
            assert!(matches!(watch_error(&e), WatchEvent::Forbidden(m) if m == refused), "{e}");
        }
        let e = watcher::Error::InitialListFailed(kube::Error::Api(status(500, "etcd timeout")));
        assert!(matches!(watch_error(&e), WatchEvent::Error(m) if m.contains("etcd timeout")));
        assert!(matches!(watch_error(&watcher::Error::NoResourceVersion), WatchEvent::Error(_)));
    }

    const KUBECONFIG: &str = r#"
apiVersion: v1
kind: Config
current-context: a
contexts:
  - name: a
    context: { cluster: cluster-a, user: user-a }
  - name: b
    context: { cluster: cluster-b, user: user-b, namespace: shop }
clusters:
  - name: cluster-a
    cluster: { server: "https://a.example:6443" }
  - name: cluster-b
    cluster: { server: "https://b.example:6443" }
users:
  - name: user-a
    user: { token: x }
  - name: user-b
    user: { token: y }
"#;

    fn kubeconfig() -> Kubeconfig {
        Kubeconfig::from_yaml(KUBECONFIG).unwrap()
    }

    #[test]
    fn uses_current_context_by_default() {
        let info = resolve_info(&kubeconfig(), None).unwrap();
        assert_eq!((info.context.as_str(), info.cluster.as_str(), info.user.as_str()), ("a", "cluster-a", "user-a"));
        assert_eq!(info.namespace, "default");
    }

    #[test]
    fn explicit_context_wins_and_carries_its_namespace() {
        let info = resolve_info(&kubeconfig(), Some("b")).unwrap();
        assert_eq!((info.cluster.as_str(), info.namespace.as_str()), ("cluster-b", "shop"));
    }

    #[test]
    fn unknown_context_lists_the_available_ones() {
        let err = resolve_info(&kubeconfig(), Some("nope")).unwrap_err().to_string();
        assert!(err.contains("\"nope\" not found") && err.contains("a, b"), "{err}");
    }

    #[test]
    fn missing_current_context_asks_for_flag() {
        let mut kc = kubeconfig();
        kc.current_context = None;
        let err = resolve_info(&kc, None).unwrap_err().to_string();
        assert!(err.contains("pass --context"), "{err}");
    }

    #[test]
    fn no_contexts_explains_what_to_do() {
        let mut kc = kubeconfig();
        kc.contexts.clear();
        kc.current_context = None;
        let err = resolve_info(&kc, None).unwrap_err().to_string();
        assert!(err.starts_with("the kubeconfig has no contexts"), "{err}");
        assert!(err.contains("2 cluster(s) and 2 user(s)") && err.contains("kubectl config set-context"), "{err}");
    }

    fn contexts_of(kc: Kubeconfig) -> Contexts {
        contexts_from(&Loaded::new(kc))
    }

    fn contexts() -> Contexts {
        contexts_of(kubeconfig())
    }

    const DEMO_EKS: &str = "arn:aws:eks:eu-central-1:123456789012:cluster/demo-eks";

    /// The shape `aws eks update-kubeconfig` leaves when its contexts are
    /// gone: clusters and users of the same names, no contexts, no current
    /// one. Plus a cluster and a user that don't match.
    fn without_contexts() -> Kubeconfig {
        Kubeconfig::from_yaml(&format!(
            "apiVersion: v1\nkind: Config\ncontexts: []\nclusters:\n\
             \x20 - name: {DEMO_EKS}\n    cluster: {{ server: \"https://demo.eks.example\" }}\n\
             \x20 - name: docker-desktop\n    cluster: {{ server: \"https://kubernetes.docker.internal:6443\" }}\n\
             \x20 - name: lonely\n    cluster: {{ server: \"https://lonely.example\" }}\n\
             users:\n\
             \x20 - name: {DEMO_EKS}\n    user: {{ token: x }}\n\
             \x20 - name: docker-desktop\n    user: {{ token: y }}\n\
             \x20 - name: Lonely\n    user: {{ token: z }}\n"
        ))
        .unwrap()
    }

    #[test]
    fn without_contexts_each_cluster_with_a_same_named_user_is_listed() {
        let c = contexts_of(without_contexts());
        assert!(c.without_contexts && c.broken.is_empty() && c.current.is_none(), "{c:?}");
        let listed: Vec<_> = c.all.iter().map(|i| (i.context.as_str(), i.server.as_str())).collect();
        // `lonely` has no user of exactly its name (`Lonely` isn't).
        assert_eq!(
            listed,
            [(DEMO_EKS, "https://demo.eks.example"), ("docker-desktop", "https://kubernetes.docker.internal:6443")]
        );
        for i in &c.all {
            assert!(i.paired, "{i:?}");
            assert_eq!(
                (i.cluster.as_str(), i.user.as_str(), i.namespace.as_str()),
                (&*i.context, &*i.context, "default")
            );
        }
    }

    /// `make cluster-up` next to `aws eks update-kubeconfig`'s leftovers:
    /// one real context, plus EKS clusters and users of the same names.
    fn with_a_real_context() -> Kubeconfig {
        let mut kc = without_contexts();
        kc.current_context = Some("kind-local".into());
        kc.clusters.push(
            Kubeconfig::from_yaml(
                "clusters:\n  - name: kind-local\n    cluster: { server: \"https://127.0.0.1:6443\" }\n",
            )
            .unwrap()
            .clusters
            .remove(0),
        );
        kc.auth_infos.push(
            Kubeconfig::from_yaml("users:\n  - name: kind-local\n    user: { token: k }\n")
                .unwrap()
                .auth_infos
                .remove(0),
        );
        kc.contexts = Kubeconfig::from_yaml(
            "contexts:\n  - name: kind-local\n    context: { cluster: kind-local, user: kind-local }\n",
        )
        .unwrap()
        .contexts;
        kc
    }

    #[test]
    fn pairs_are_listed_after_the_real_contexts() {
        let c = contexts_of(with_a_real_context());
        assert!(!c.without_contexts && c.broken.is_empty(), "{c:?}");
        assert_eq!(c.current.as_deref(), Some("kind-local"));
        let listed: Vec<_> = c.all.iter().map(|i| (i.context.as_str(), i.paired)).collect();
        // The real context first, then the pairs in the file's cluster
        // order; `kind-local` is used by a context, so it isn't a pair too.
        assert_eq!(listed, [("kind-local", false), (DEMO_EKS, true), ("docker-desktop", true)]);
        let pair = c.all.iter().find(|i| i.context == DEMO_EKS).unwrap();
        assert_eq!(
            (pair.cluster.as_str(), pair.user.as_str(), pair.server.as_str()),
            (DEMO_EKS, DEMO_EKS, "https://demo.eks.example")
        );
    }

    #[test]
    fn no_pair_for_a_cluster_a_context_uses_or_a_name_a_context_has() {
        let mut kc = with_a_real_context();
        let mut more = Kubeconfig::from_yaml(&format!(
            "contexts:\n\
             \x20 - name: eks\n    context: {{ cluster: \"{DEMO_EKS}\", user: someone-else }}\n\
             \x20 - name: docker-desktop\n    context: {{ cluster: kind-local, user: kind-local }}\n"
        ))
        .unwrap();
        kc.contexts.append(&mut more.contexts);
        let c = contexts_of(kc);
        let listed: Vec<_> = c.all.iter().map(|i| (i.context.as_str(), i.paired)).collect();
        // DEMO_EKS is used by `eks`; `docker-desktop` is a context's name.
        assert_eq!(listed, [("kind-local", false), ("eks", false), ("docker-desktop", false)]);
        let dd = c.all.iter().find(|i| i.context == "docker-desktop").unwrap();
        assert_eq!(dd.cluster, "kind-local", "the real context wins: {dd:?}");
    }

    #[test]
    fn a_cluster_a_context_uses_is_not_paired() {
        let mut kc = kubeconfig();
        // A cluster with a user of its name, but a context uses the cluster.
        kc.auth_infos[0].name = "cluster-a".into();
        let c = contexts_of(kc.clone());
        assert!(!c.without_contexts);
        let names: Vec<_> = c.all.iter().map(|i| (i.context.as_str(), i.paired)).collect();
        assert_eq!(names, [("a", false), ("b", false)]);
        // A broken context uses no cluster: `cluster-a` is a pair then.
        kc.contexts.truncate(1);
        kc.contexts[0].context = None;
        let c = contexts_of(kc);
        let names: Vec<_> = c.all.iter().map(|i| (i.context.as_str(), i.paired)).collect();
        assert_eq!(names, [("cluster-a", true)]);
        assert!(!c.without_contexts && c.broken.len() == 1, "{c:?}");
    }

    #[test]
    fn startup_with_a_real_context_and_pairs_connects_as_before() {
        let c = contexts_of(with_a_real_context());
        assert_eq!(startup(&c, None, false).unwrap(), Startup::Connect("kind-local".into()));
        assert_eq!(startup(&c, Some(DEMO_EKS), false).unwrap(), Startup::Connect(DEMO_EKS.into()));
        assert_eq!(startup(&c, None, true).unwrap(), Startup::Pick { reason: None });
    }

    #[tokio::test]
    async fn a_pair_beside_a_real_context_connects_and_nothing_is_written() {
        let dir = std::env::temp_dir().join(format!("k9srs-pair-ctx-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kubeconfig");
        std::fs::write(&path, serde_json::to_string(&with_a_real_context()).unwrap()).unwrap();
        let before = std::fs::read(&path).unwrap();
        let opts = ConnectOpts { kubeconfig: Some(path.clone()), context: Some(DEMO_EKS.into()), ..Default::default() };
        let prepared = KubeCluster::prepare(opts).await.unwrap();
        assert!(prepared.info.paired);
        let names: Vec<_> = prepared.contexts.iter().map(|c| (c.context.as_str(), c.paired)).collect();
        assert_eq!(names, [("kind-local", false), (DEMO_EKS, true), ("docker-desktop", true)]);
        let opts = ConnectOpts { kubeconfig: Some(path.clone()), ..Default::default() };
        let prepared = KubeCluster::prepare(opts).await.unwrap();
        assert!(!prepared.info.paired && prepared.info.context == "kind-local");
        assert_eq!(std::fs::read(&path).unwrap(), before, "the kubeconfig on disk is untouched");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn startup_without_contexts_picks_among_the_pairs() {
        let c = contexts_of(without_contexts());
        let reason = "the kubeconfig has no contexts: these are its clusters, each with the user of the same name \
                      (nothing is written to the kubeconfig)";
        assert_eq!(startup(&c, None, false).unwrap(), Startup::Pick { reason: Some(reason.into()) });
        assert_eq!(startup(&c, None, true).unwrap(), Startup::Pick { reason: Some(reason.into()) });
        // `--context` names a pair like any context.
        assert_eq!(startup(&c, Some(DEMO_EKS), false).unwrap(), Startup::Connect(DEMO_EKS.into()));
        let Startup::Pick { reason: Some(r) } = startup(&c, Some("lonely"), false).unwrap() else { panic!() };
        assert!(r.starts_with("no context named \"lonely\"") && r.ends_with(reason), "{r}");
    }

    #[test]
    fn startup_without_contexts_or_pairs_opens_an_empty_picker() {
        let mut kc = without_contexts();
        kc.auth_infos.iter_mut().for_each(|u| u.name.push_str("-user"));
        let c = contexts_of(kc);
        assert!(c.all.is_empty() && c.without_contexts);
        let reason = "the kubeconfig has no contexts, and no cluster has a user of the same name";
        for (wanted, force) in [(None, false), (None, true), (Some("docker-desktop"), false)] {
            assert_eq!(startup(&c, wanted, force).unwrap(), Startup::Pick { reason: Some(reason.into()) });
        }
        // Nor any cluster or user at all.
        let c = contexts_of(Kubeconfig::from_yaml("apiVersion: v1\nkind: Config\n").unwrap());
        assert_eq!(startup(&c, None, false).unwrap(), Startup::Pick { reason: Some(reason.into()) });
    }

    #[tokio::test]
    async fn a_pair_connects_by_the_cluster_name_and_the_kubeconfig_is_never_written() {
        let dir = std::env::temp_dir().join(format!("k9srs-pair-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (path, ran) = (dir.join("kubeconfig"), dir.join("ran"));
        let kubeconfig = format!(
            "apiVersion: v1\nkind: Config\ncontexts: []\nclusters:\n\
             \x20 - name: {DEMO_EKS}\n    cluster: {{ server: \"https://demo.eks.example:443\" }}\n\
             \x20 - name: docker-desktop\n    cluster: {{ server: \"https://127.0.0.1:1\" }}\n\
             users:\n\
             \x20 - name: docker-desktop\n    user: {{ token: y }}\n\
             \x20 - name: {DEMO_EKS}\n    user:\n      exec:\n\
             \x20       apiVersion: client.authentication.k8s.io/v1beta1\n        command: /bin/sh\n\
             \x20       args: [\"-c\", \"touch '{}'; exit 1\"]\n",
            ran.display()
        );
        std::fs::write(&path, &kubeconfig).unwrap();
        let before = std::fs::read(&path).unwrap();
        let opts = ConnectOpts { kubeconfig: Some(path.clone()), context: Some(DEMO_EKS.into()), ..Default::default() };
        let prepared = KubeCluster::prepare(opts).await.unwrap();
        let i = &prepared.info;
        assert_eq!((i.context.as_str(), i.cluster.as_str(), i.user.as_str()), (DEMO_EKS, DEMO_EKS, DEMO_EKS));
        assert!(i.paired);
        assert_eq!(prepared.config.cluster_url.to_string(), "https://demo.eks.example:443/");
        let exec = prepared.config.auth_info.exec.as_ref().expect("the pair's user signs in with its plugin");
        assert_eq!(exec.command.as_deref(), Some("/bin/sh"));
        // `:ctx` lists both pairs.
        let names: Vec<_> = prepared.contexts.iter().map(|c| (c.context.as_str(), c.paired)).collect();
        assert_eq!(names, [(DEMO_EKS, true), ("docker-desktop", true)]);
        assert!(!ran.exists(), "the plugin ran while preparing");
        assert_eq!(std::fs::read(&path).unwrap(), before, "the kubeconfig on disk is untouched");
        // The other pair connects too (its server isn't there: nothing is sent yet).
        let opts = ConnectOpts {
            kubeconfig: Some(path.clone()),
            context: Some("docker-desktop".into()),
            ..Default::default()
        };
        KubeCluster::connect(opts).await.unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), before, "the kubeconfig on disk is untouched");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_pair_gets_the_config_sections_matching_its_cluster_name() {
        let (config, _) = crate::config::parse(
            "[[context]]\nmatch = \"*:cluster/demo-*\"\nreadonly = true\ndefault_namespace = \"shop\"\n",
        )
        .unwrap();
        let c = contexts_of(without_contexts());
        let pair = &c.all.iter().find(|i| i.context == DEMO_EKS).unwrap().context;
        let (opts, settings) = connect_opts(&config, Some("/k".into()), pair, false);
        assert!(opts.readonly && settings.readonly);
        assert_eq!(settings.default_namespace.as_deref(), Some("shop"));
        assert!(!connect_opts(&config, None, "docker-desktop", false).1.readonly);
    }

    #[test]
    fn contexts_from_lists_every_context_with_its_server() {
        let c = contexts();
        assert_eq!(c.current.as_deref(), Some("a"));
        let names: Vec<_> = c.all.iter().map(|i| (i.context.as_str(), i.server.as_str())).collect();
        assert_eq!(names, [("a", "https://a.example:6443"), ("b", "https://b.example:6443")]);
    }

    #[test]
    fn startup_connects_to_the_current_context() {
        assert_eq!(startup(&contexts(), None, false).unwrap(), Startup::Connect("a".into()));
    }

    #[test]
    fn startup_connects_to_a_known_wanted_context() {
        assert_eq!(startup(&contexts(), Some("b"), false).unwrap(), Startup::Connect("b".into()));
    }

    #[test]
    fn startup_picks_when_the_wanted_context_is_unknown() {
        let s = startup(&contexts(), Some("x"), false).unwrap();
        assert_eq!(s, Startup::Pick { reason: Some("no context named \"x\"".into()) });
    }

    #[test]
    fn startup_picks_when_there_is_no_current_context() {
        let mut c = contexts();
        c.current = None;
        assert!(
            matches!(startup(&c, None, false).unwrap(), Startup::Pick { reason: Some(r) } if r.contains("no current context"))
        );
        c.current = Some(String::new());
        assert!(matches!(startup(&c, None, false).unwrap(), Startup::Pick { reason: Some(_) }));
    }

    #[test]
    fn startup_picks_without_a_reason_when_asked() {
        assert_eq!(startup(&contexts(), Some("b"), true).unwrap(), Startup::Pick { reason: None });
    }

    #[test]
    fn startup_without_usable_contexts_is_an_error() {
        let c = Contexts { all: Vec::new(), current: None, broken: Vec::new(), without_contexts: false };
        let err = startup(&c, None, false).unwrap_err().to_string();
        assert!(err.contains("no contexts"), "{err}");
    }

    #[test]
    fn startup_says_why_a_broken_current_context_cannot_be_used() {
        let mut kc = kubeconfig();
        kc.contexts[0].context = None;
        let c = contexts_of(kc);
        assert_eq!(c.all.len(), 1);
        let Startup::Pick { reason: Some(r) } = startup(&c, None, false).unwrap() else { panic!() };
        assert!(r.contains("\"a\" is empty"), "{r}");
        let Startup::Pick { reason: Some(r) } = startup(&c, Some("a"), false).unwrap() else { panic!() };
        assert!(r.contains("\"a\" is empty"), "{r}");
    }

    #[test]
    fn startup_with_only_broken_contexts_reports_their_errors() {
        let mut kc = kubeconfig();
        kc.contexts.iter_mut().for_each(|c| c.context = None);
        let c = contexts_of(kc);
        let err = startup(&c, None, false).unwrap_err().to_string();
        assert!(err.contains("\"a\" is empty") && !err.contains("has no contexts"), "{err}");
    }

    #[test]
    fn forced_picker_reports_an_unknown_wanted_context() {
        let s = startup(&contexts(), Some("nope"), true).unwrap();
        assert_eq!(s, Startup::Pick { reason: Some("no context named \"nope\"".into()) });
        assert_eq!(startup(&contexts(), Some("b"), true).unwrap(), Startup::Pick { reason: None });
    }

    #[test]
    fn watch_backoff_is_capped_even_with_jitter() {
        let mut b = watch_backoff();
        for _ in 0..50 {
            let d = b.next().unwrap();
            assert!(d >= Duration::from_secs(1) && d <= Duration::from_secs(10), "{d:?}");
        }
    }

    #[tokio::test]
    async fn a_credential_plugin_runs_on_connect_not_on_prepare() {
        let dir = std::env::temp_dir().join(format!("k9srs-exec-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (path, ran) = (dir.join("kubeconfig"), dir.join("ran"));
        let kubeconfig = format!(
            r#"
apiVersion: v1
kind: Config
current-context: eks
contexts:
  - name: eks
    context: {{ cluster: c, user: u }}
clusters:
  - name: c
    cluster: {{ server: "https://eks.example:443" }}
users:
  - name: u
    user:
      exec:
        apiVersion: client.authentication.k8s.io/v1beta1
        command: /bin/sh
        args: ["-c", "touch '{}'; exit 1"]
        interactiveMode: Never
"#,
            ran.display()
        );
        std::fs::write(&path, kubeconfig).unwrap();
        let opts = ConnectOpts { kubeconfig: Some(path), ..Default::default() };
        // The half that runs while the terminal is asked leaves the plugin alone.
        let prepared = KubeCluster::prepare(opts).await.unwrap();
        assert!(!ran.exists(), "the plugin ran while preparing");
        // The credentials are the second half's.
        assert!(prepared.connect().is_err());
        assert!(ran.exists(), "the plugin didn't run on connect");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A kubeconfig in a fresh dir whose context `eks` signs in with
    /// `plugin` (`mode`: its interactiveMode line, if any).
    fn exec_kubeconfig(name: &str, plugin_body: &str, mode: Option<&str>) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("k9srs-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let aws = crate::cluster::exec::tests::script(&dir, "aws", plugin_body);
        let mode = mode.map(|m| format!("        interactiveMode: {m}\n")).unwrap_or_default();
        let kubeconfig = format!(
            "apiVersion: v1\nkind: Config\ncurrent-context: eks\ncontexts:\n  - name: eks\n    context: {{ cluster: c, user: u }}\n\
             clusters:\n  - name: c\n    cluster: {{ server: \"https://127.0.0.1:1\" }}\nusers:\n  - name: u\n    user:\n      exec:\n\
             \x20       apiVersion: client.authentication.k8s.io/v1beta1\n        command: {}\n{mode}",
            aws.display()
        );
        let path = dir.join("kubeconfig");
        std::fs::write(&path, kubeconfig).unwrap();
        (dir, path)
    }

    fn opts(path: &std::path::Path) -> ConnectOpts {
        ConnectOpts { kubeconfig: Some(path.to_owned()), ..Default::default() }
    }

    const EXPIRED: &str = "echo >&2; echo 'Token has expired and refresh failed' >&2; exit 255";
    /// A credential that is already due for refresh: the next request runs the plugin again.
    const CREDENTIAL: &str = r#"echo '{"apiVersion":"client.authentication.k8s.io/v1beta1","kind":"ExecCredential","status":{"token":"t","expirationTimestamp":"2000-01-01T00:00:00Z"}}'"#;

    #[tokio::test]
    async fn prepare_makes_the_plugin_quiet_in_memory_only() {
        for (mode, interactive) in [(None, true), (Some("IfAvailable"), true), (Some("Never"), false)] {
            let (dir, path) = exec_kubeconfig("quiet-prepare", "exit 1", mode);
            let before = std::fs::read(&path).unwrap();
            let prepared = KubeCluster::prepare(opts(&path)).await.unwrap();
            let exec = prepared.config.auth_info.exec.as_ref().unwrap();
            assert_eq!(exec.interactive_mode, Some(kube::config::ExecInteractiveMode::Never), "{mode:?}");
            assert_eq!(prepared.interactive, interactive, "{mode:?}");
            assert_eq!(std::fs::read(&path).unwrap(), before, "the kubeconfig on disk is untouched");
            std::fs::remove_dir_all(dir).unwrap();
        }
        // A context without a plugin is left alone.
        let (dir, path) = unreachable_kubeconfig("quiet-token");
        let prepared = KubeCluster::prepare(opts(&path)).await.unwrap();
        assert!(prepared.config.auth_info.exec.is_none() && !prepared.interactive);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_quiet_connect_failure_carries_the_plugins_first_line() {
        let (dir, path) = exec_kubeconfig("quiet-connect", EXPIRED, None);
        let err = KubeCluster::connect(opts(&path)).await.err().expect("the plugin fails");
        let failed = err.downcast_ref::<ExecFailure>().expect("a plugin failure");
        assert_eq!(failed.message, "aws: Token has expired and refresh failed");
        assert_eq!(failed.context, "eks");
        assert!(failed.interactive && failed.ran);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The plugin wants a login: quietly it fails until an interactive run
    /// (KUBERNETES_EXEC_INFO says so) has logged in, then it hands out
    /// credentials. Each run is counted in `runs`.
    fn login_plugin(dir_name: &str, mode: Option<&str>) -> (PathBuf, PathBuf) {
        let body = format!(
            "echo run >> \"$(dirname \"$0\")/runs\"\n\
             case \"$KUBERNETES_EXEC_INFO\" in *'\"interactive\":true'*) touch \"$(dirname \"$0\")/logged-in\"; exit 0;; esac\n\
             [ -f \"$(dirname \"$0\")/logged-in\" ] || {{ {NEEDS_LOGIN}; }}\n{CREDENTIAL}"
        );
        exec_kubeconfig(dir_name, &body, mode)
    }

    /// A plugin failure a run with the terminal can fix (not an SSO one).
    const NEEDS_LOGIN: &str = "echo 'interactive login required' >&2; exit 1";

    #[tokio::test]
    async fn an_expired_aws_sso_session_logs_in_at_startup_then_connects() {
        // `aws`: `sso login` logs in; `eks get-token` fails until then.
        let body = format!(
            "d=\"$(dirname \"$0\")\"; echo \"$*\" >> \"$d/runs\"\n\
             [ \"$1\" = sso ] && {{ [ -f \"$d/refuse\" ] && exit 2; touch \"$d/logged-in\"; exit 0; }}\n\
             [ -f \"$d/logged-in\" ] || {{ {EXPIRED}; }}\n{CREDENTIAL}"
        );
        let (dir, path) = exec_kubeconfig("startup-sso", &body, Some("Never"));
        let prepared = KubeCluster::prepare(opts(&path)).await.unwrap();
        prepared.connect_or_login().expect("connected after aws sso login");
        let runs = std::fs::read_to_string(dir.join("runs")).unwrap();
        assert_eq!(runs.lines().collect::<Vec<_>>(), ["", "sso login", ""], "quiet, the login, quiet again");
        // The login fails: the fix is named.
        std::fs::remove_file(dir.join("logged-in")).unwrap();
        std::fs::write(dir.join("refuse"), "").unwrap();
        let prepared = KubeCluster::prepare(opts(&path)).await.unwrap();
        let msg = format!("{:#}", prepared.connect_or_login().err().expect("still expired"));
        assert!(msg.contains("aws sso login failed (exit 2)"), "{msg}");
        assert!(msg.ends_with("AWS SSO session expired: run aws sso login"), "{msg}");
        // A quiet connect's failure carries the fix too, for `L`.
        let err = KubeCluster::connect(opts(&path)).await.err().unwrap();
        assert_eq!(err.downcast_ref::<ExecFailure>().unwrap().sso.as_deref(), Some("aws sso login"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn sso_login_runs_the_plugins_aws_with_sso_login() {
        let (dir, path) = exec_kubeconfig("sso-login", "echo \"$*\" >> \"$(dirname \"$0\")/args\"", None);
        let prepared = KubeCluster::prepare(opts(&path)).await.unwrap();
        prepared.sso_login().unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("args")).unwrap(), "sso login\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn startup_logs_in_with_the_terminal_once_then_connects_quietly() {
        let (dir, path) = login_plugin("startup-login", None);
        let prepared = KubeCluster::prepare(opts(&path)).await.unwrap();
        prepared.connect_or_login().expect("connected after the login");
        assert!(dir.join("logged-in").exists(), "the plugin ran interactively");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn startup_never_runs_a_never_plugin_with_the_terminal() {
        let (dir, path) = login_plugin("startup-never", Some("Never"));
        let prepared = KubeCluster::prepare(opts(&path)).await.unwrap();
        let err = prepared.connect_or_login().err().expect("no login, so no credential");
        assert!(format!("{err:#}").contains("interactive login required"), "{err:#}");
        assert!(!dir.join("logged-in").exists(), "a Never plugin ran interactively");
        // And `L` refuses it too.
        let prepared = KubeCluster::prepare(opts(&path)).await.unwrap();
        assert!(prepared.login().unwrap_err().contains("non-interactive"));
        assert!(!dir.join("logged-in").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_plugin_that_cannot_start_is_tried_once_at_startup() {
        let (dir, path) = exec_kubeconfig("startup-missing", "exit 0", None);
        // Not executable any more: it can't start, and a login can't help.
        std::fs::remove_file(dir.join("aws")).unwrap();
        let prepared = KubeCluster::prepare(opts(&path)).await.unwrap();
        let err = prepared.connect_or_login().err().unwrap();
        assert!(format!("{err:#}").contains("aws: command not found"), "{err:#}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A plugin that counts its runs and hands out a token valid for
    /// `lifetime` (`date -v` is BSD's, `-d` GNU's).
    fn counting_plugin(name: &str, lifetime_secs: u32) -> (PathBuf, PathBuf) {
        let body = format!(
            "echo run >> \"$(dirname \"$0\")/runs\"\n\
             exp=$(date -u -v+{lifetime_secs}S +%Y-%m-%dT%H:%M:%SZ 2>/dev/null || date -u -d \"+{lifetime_secs} seconds\" +%Y-%m-%dT%H:%M:%SZ)\n\
             printf '{{\"apiVersion\":\"client.authentication.k8s.io/v1beta1\",\"kind\":\"ExecCredential\",\"status\":{{\"token\":\"t\",\"expirationTimestamp\":\"%s\"}}}}' \"$exp\""
        );
        exec_kubeconfig(name, &body, None)
    }

    fn runs(dir: &std::path::Path) -> usize {
        std::fs::read_to_string(dir.join("runs")).unwrap_or_default().lines().count()
    }

    async fn burst(cluster: &KubeCluster, n: usize) {
        futures::future::join_all((0..n).map(|_| cluster.server_version())).await;
    }

    #[tokio::test]
    async fn a_connect_and_a_burst_of_requests_run_the_plugin_once() {
        let (dir, path) = counting_plugin("runs-once", 900);
        let cluster = KubeCluster::connect(opts(&path)).await.unwrap();
        assert_eq!(runs(&dir), 1, "on connect");
        burst(&cluster, 20).await;
        burst(&cluster, 20).await;
        assert_eq!(runs(&dir), 1, "the token is cached");
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// kube refreshes a token 60 s before it expires, so one that lives 40 s
    /// would be refreshed on every request: the margin shrinks with it.
    #[tokio::test]
    async fn a_short_lived_token_is_still_cached_for_a_while() {
        let (dir, path) = counting_plugin("runs-short", 40);
        let cluster = KubeCluster::connect(opts(&path)).await.unwrap();
        burst(&cluster, 20).await;
        burst(&cluster, 20).await;
        assert_eq!(runs(&dir), 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_due_token_is_fetched_once_for_a_burst() {
        // Lives 2 s: due after 1 s (halfway).
        let (dir, path) = counting_plugin("runs-due", 2);
        let cluster = KubeCluster::connect(opts(&path)).await.unwrap();
        burst(&cluster, 20).await;
        assert_eq!(runs(&dir), 1);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        burst(&cluster, 20).await;
        assert_eq!(runs(&dir), 2, "one refresh for the whole burst");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_refresh_failure_mid_session_is_noted_and_reads_cleanly() {
        // The first run (on connect) hands out a credential already due;
        // the refresh on the first request fails as an expired login does.
        let body = format!(
            "echo run >> \"$(dirname \"$0\")/runs\"\n\
             if [ -f \"$(dirname \"$0\")/used\" ]; then {EXPIRED}; fi\ntouch \"$(dirname \"$0\")/used\"\n{CREDENTIAL}"
        );
        let (dir, path) = exec_kubeconfig("refresh", &body, None);
        let runs = || std::fs::read_to_string(dir.join("runs")).unwrap_or_default().lines().count();
        let cluster = KubeCluster::connect(opts(&path)).await.unwrap();
        assert_eq!(cluster.exec_failure(), None);
        let err = cluster.server_version().await.unwrap_err().to_string();
        assert_eq!(err, "aws: Token has expired and refresh failed");
        let failed = cluster.exec_failure().expect("noted for the TUI");
        assert_eq!(failed.message, "aws: Token has expired and refresh failed");
        assert!(failed.interactive && failed.ran && failed.context == "eks");
        // Open: later requests fail at once, and the plugin isn't run for them.
        let before = runs();
        for _ in 0..3 {
            let err = cluster.server_version().await.unwrap_err().to_string();
            assert_eq!(err, "aws: Token has expired and refresh failed");
        }
        assert_eq!(runs(), before, "the plugin ran while the breaker was open");
        // After a login (`L`), the next request tries the plugin again.
        cluster.clear_exec_failure();
        assert_eq!(cluster.exec_failure(), None);
        let _ = cluster.server_version().await;
        assert_eq!(runs(), before + 1);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn connect_reads_server_url() {
        let dir = std::env::temp_dir().join(format!("k9srs-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kubeconfig");
        std::fs::write(&path, KUBECONFIG).unwrap();
        let opts =
            ConnectOpts { kubeconfig: Some(path), context: Some("b".into()), readonly: true, ..Default::default() };
        let c = KubeCluster::connect(opts).await.unwrap();
        assert_eq!(c.info().server, "https://b.example:6443/");
        assert_eq!(c.contexts().len(), 2);
        // Read-only refuses before anything is sent (the server isn't there).
        let cm = crate::model::registry::Registry::builtin().lookup("cm").unwrap().clone();
        assert!(matches!(c.delete(&cm, Some("shop"), "x", false).await, Err(ClusterError::ReadOnly)));
        assert!(matches!(c.delete(&cm, Some("shop"), "x", true).await, Err(ClusterError::ReadOnly)));
        assert!(matches!(c.scale(&cm, "shop", "x", 1).await, Err(ClusterError::ReadOnly)));
        assert!(matches!(c.restart(&cm, "shop", "x").await, Err(ClusterError::ReadOnly)));
        assert!(matches!(
            c.patch_status_merge(&cm, Some("shop"), "x", serde_json::json!({})).await,
            Err(ClusterError::ReadOnly)
        ));
        assert!(matches!(
            c.create(&cm, DynamicObject::new("x", &cm.api_resource())).await,
            Err(ClusterError::ReadOnly)
        ));
        assert!(matches!(c.patch_json(&cm, "shop", "x", serde_json::json!([])).await, Err(ClusterError::ReadOnly)));
        assert!(matches!(
            c.patch_merge(&cm, Some("shop"), "x", serde_json::json!({})).await,
            Err(ClusterError::ReadOnly)
        ));
        assert!(matches!(c.cordon("n1", true).await, Err(ClusterError::ReadOnly)));
        assert!(matches!(c.evict("shop", "x").await, Err(ClusterError::ReadOnly)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A kubeconfig whose server isn't there: a write that isn't refused
    /// fails fast (nothing listens on port 1).
    fn unreachable_kubeconfig(name: &str) -> (PathBuf, PathBuf) {
        let dir = std::env::temp_dir().join(format!("k9srs-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kubeconfig");
        std::fs::write(
            &path,
            "apiVersion: v1\nkind: Config\ncurrent-context: dev\ncontexts:\n  - name: dev\n    context: { cluster: c, user: u }\n\
             clusters:\n  - name: c\n    cluster: { server: \"https://127.0.0.1:1\" }\nusers:\n  - name: u\n    user: { token: x }\n",
        )
        .unwrap();
        (dir, path)
    }

    #[tokio::test]
    async fn read_only_is_set_in_place_on_the_same_cluster() {
        let (dir, path) = unreachable_kubeconfig("set-ro");
        let opts = ConnectOpts { kubeconfig: Some(path), context: Some("dev".into()), ..Default::default() };
        let c = KubeCluster::connect(opts).await.unwrap();
        let cm = crate::model::registry::Registry::builtin().lookup("cm").unwrap().clone();
        let res = c.delete(&cm, Some("shop"), "x", false).await;
        assert!(!matches!(res, Err(ClusterError::ReadOnly)), "{res:?}");
        c.set_readonly(true);
        assert!(matches!(c.delete(&cm, Some("shop"), "x", false).await, Err(ClusterError::ReadOnly)));
        assert!(matches!(c.scale(&cm, "shop", "x", 1).await, Err(ClusterError::ReadOnly)));
        c.set_readonly(false);
        let res = c.delete(&cm, Some("shop"), "x", false).await;
        assert!(!matches!(res, Err(ClusterError::ReadOnly)), "{res:?}");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn with_the_flag_read_only_cannot_be_turned_off() {
        let (dir, path) = unreachable_kubeconfig("set-ro-flag");
        let (config, _) = crate::config::parse("readonly = false\n").unwrap();
        let (opts, settings) = connect_opts(&config, Some(path), "dev", true);
        assert!(opts.cli_readonly && settings.readonly);
        let c = KubeCluster::connect(opts).await.unwrap();
        c.set_readonly(false);
        let cm = crate::model::registry::Registry::builtin().lookup("cm").unwrap().clone();
        assert!(matches!(c.delete(&cm, Some("shop"), "x", false).await, Err(ClusterError::ReadOnly)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_cluster_is_read_only_exactly_when_the_settings_say_so() {
        let (config, _) = crate::config::parse(
            "[[context]]\nmatch = \"*prod*\"\nreadonly = true\n[[context]]\nmatch = \"dev\"\nreadonly = false\n",
        )
        .unwrap();
        for (context, cli, readonly) in
            [("eu-prod", false, true), ("dev", false, false), ("dev", true, true), ("other", false, false)]
        {
            let (opts, settings) = connect_opts(&config, Some("/k".into()), context, cli);
            assert_eq!((opts.readonly, settings.readonly), (readonly, readonly), "{context} --readonly={cli}");
            assert_eq!(opts.context.as_deref(), Some(context));
            assert_eq!(opts.kubeconfig, Some(PathBuf::from("/k")));
        }
    }

    #[tokio::test]
    async fn a_refused_connect_is_unreachable_and_a_plugin_failure_is_not() {
        let (dir, path) = unreachable_kubeconfig("unreachable");
        let c = KubeCluster::connect(opts(&path)).await.unwrap();
        let err = c.server_version().await.unwrap_err();
        assert!(err.is_unreachable(), "{err}");
        std::fs::remove_dir_all(dir).unwrap();

        let (dir, path) = exec_kubeconfig("unreachable-plugin", EXPIRED, None);
        let err = KubeCluster::connect(opts(&path)).await.err().expect("the plugin fails");
        let failed = err.downcast_ref::<ExecFailure>().expect("a plugin failure").clone();
        let err = ClusterError::Other(failed.message.clone());
        assert!(!err.is_unreachable());
        std::fs::remove_dir_all(dir).unwrap();
        let api = ::kube::core::Status { code: 401, message: "Unauthorized".into(), ..Default::default() };
        assert!(!ClusterError::Kube(::kube::Error::Api(Box::new(api))).is_unreachable());
    }

    #[tokio::test]
    async fn the_kubeconfig_is_read_again_and_compared_never_written() {
        let (dir, path) = unreachable_kubeconfig("follow");
        let original = std::fs::read(&path).unwrap();
        let c = KubeCluster::connect(opts(&path)).await.unwrap();
        assert_eq!(c.kubeconfig_now().await, KubeconfigNow::Unchanged);
        // Another context added, the file reformatted: still the same.
        let reformatted = String::from_utf8(original.clone())
            .unwrap()
            .replace("contexts:\n", "contexts:\n  - name: other\n    context: { cluster: c, user: u }\n");
        std::fs::write(&path, &reformatted).unwrap();
        assert_eq!(c.kubeconfig_now().await, KubeconfigNow::Unchanged);
        // Its server moved; then its CA; then its user's token.
        for (from, to) in [
            ("127.0.0.1:1\"", "127.0.0.1:2\""),
            ("server:", "certificate-authority-data: Zm9v, server:"),
            ("token: x", "token: y"),
        ] {
            std::fs::write(&path, reformatted.replace(from, to)).unwrap();
            assert!(matches!(c.kubeconfig_now().await, KubeconfigNow::Changed(_)), "{to}");
        }
        std::fs::write(&path, reformatted.replace("name: dev", "name: renamed")).unwrap();
        assert_eq!(c.kubeconfig_now().await, KubeconfigNow::Gone);
        // A file that can't be read (half-written) changes nothing.
        std::fs::write(&path, "apiVersion: [").unwrap();
        assert_eq!(c.kubeconfig_now().await, KubeconfigNow::Unchanged);
        // Only ever read: the bytes are the ones written here.
        std::fs::write(&path, &original).unwrap();
        assert_eq!(c.kubeconfig_now().await, KubeconfigNow::Unchanged);
        assert_eq!(std::fs::read(&path).unwrap(), original);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn a_pair_is_followed_like_a_context() {
        let dir = std::env::temp_dir().join(format!("k9srs-follow-pair-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kubeconfig");
        let file = |port: u16| {
            format!(
                "apiVersion: v1\nkind: Config\nclusters:\n  - name: eks\n    cluster: {{ server: \"https://127.0.0.1:{port}\" }}\n\
                 users:\n  - name: eks\n    user: {{ token: x }}\n"
            )
        };
        std::fs::write(&path, file(1)).unwrap();
        let opts = ConnectOpts { kubeconfig: Some(path.clone()), context: Some("eks".into()), ..Default::default() };
        let c = KubeCluster::connect(opts).await.unwrap();
        assert!(c.info().paired);
        assert_eq!(c.kubeconfig_now().await, KubeconfigNow::Unchanged);
        std::fs::write(&path, file(2)).unwrap();
        assert!(matches!(c.kubeconfig_now().await, KubeconfigNow::Changed(_)));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_fingerprint_is_the_same_on_every_read() {
        let dir = std::env::temp_dir().join(format!("k9srs-follow-stable-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kubeconfig");
        // As `aws eks update-kubeconfig` writes it: an exec env (a map in kube).
        std::fs::write(
            &path,
            "apiVersion: v1\nkind: Config\ncurrent-context: eks\ncontexts:\n  - name: eks\n    context: { cluster: c, user: u }\n\
             clusters:\n  - name: c\n    cluster: { server: \"https://127.0.0.1:1\" }\nusers:\n  - name: u\n    user:\n      exec:\n\
             \x20       apiVersion: client.authentication.k8s.io/v1beta1\n        command: aws\n        args: [eks, get-token]\n\
             \x20       env:\n          - { name: AWS_PROFILE, value: prod }\n          - { name: AWS_REGION, value: eu-west-1 }\n",
        )
        .unwrap();
        let opts = ConnectOpts { kubeconfig: Some(path), ..Default::default() };
        let first = fingerprint(&read_kubeconfig(&opts).unwrap(), "eks").unwrap();
        for _ in 0..50 {
            assert_eq!(fingerprint(&read_kubeconfig(&opts).unwrap(), "eks"), Some(first));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
