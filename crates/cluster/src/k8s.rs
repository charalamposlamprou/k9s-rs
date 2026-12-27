//! The real cluster, through kube-rs.

mod argo;
mod auth;
mod changes;
mod describe;
mod discovery;
mod explain;
mod helm;
mod helm_cli;
pub mod kubeconfig;
mod log_pods;
mod logs;
mod quantity;
mod watch;
mod xray;
mod yaml;

use anyhow::{Context as _, Result, anyhow};
use async_trait::async_trait;
use futures::stream::BoxStream;
use kube::Client;
use kube::client::{Body, ClientBuilder};
use kube::config::{Config, KubeConfigOptions, Kubeconfig};
use model::feed::{
    Access, AccessCheck, AppResources, ArgoDeploy, ArgoOp, ClusterInfo, Explained, HelmDoc,
    HelmRelease, HelmRollback, LogEvent, LogPod, LogRequest, ManagedBy, Metric, MetricsOf,
    ObjectRef, Revision, Rollback, Scope, Usage, WatchEvent, XrayNode,
};
use model::kinds::{KindInfo, Registry};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use crate::Cluster;

/// The contexts in the kubeconfig and the current one.
pub fn contexts(path: Option<&Path>) -> Result<(Vec<String>, Option<String>)> {
    let config = kubeconfig::read(path)?;
    let names = config.contexts.iter().map(|c| c.name.clone()).collect();
    Ok((names, config.current_context))
}

/// A context's namespace in the kubeconfig, without connecting.
pub fn context_namespace(path: Option<&Path>, context: &str) -> Option<String> {
    let config = kubeconfig::read(path).ok()?;
    let named = config.contexts.iter().find(|c| c.name == context)?;
    named.context.as_ref()?.namespace.clone().filter(|ns| !ns.is_empty())
}

/// Lists objects with their metadata only.
const METADATA_LIST: &str = "application/json;as=PartialObjectMetadataList;v=v1;g=meta.k8s.io";
/// More new Helm records than this are read with one list.
const HELM_NEW: usize = 10;

fn not_found(e: &anyhow::Error) -> bool {
    e.chain().any(
        |c| matches!(c.downcast_ref::<kube::Error>(), Some(kube::Error::Api(s)) if s.code == 404),
    )
}

fn record_version(record: &serde_json::Value) -> (&str, &str) {
    let of = |key: &str| record["metadata"][key].as_str().unwrap_or_default();
    (of("uid"), of("resourceVersion"))
}

/// The kubeconfig at a path, or the usual one.
pub struct KubeFile(pub Option<std::path::PathBuf>);

impl crate::Contexts for KubeFile {
    fn list(&self) -> Result<Vec<model::feed::ListedContext>> {
        kubeconfig::list(self.0.as_deref())
    }

    fn removal(&self, name: &str) -> Result<model::feed::Removal> {
        kubeconfig::removal(self.0.as_deref(), name)
    }

    fn remove(&self, name: &str, shown: &model::feed::Removal) -> Result<Vec<std::path::PathBuf>> {
        kubeconfig::remove(self.0.as_deref(), name, shown)
    }
}

/// Where a cluster is and how it proves it: made again, it has another
/// certificate authority, and often another port.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Address {
    server: String,
    authority: (Option<String>, Option<String>),
}

fn address_of(kubeconfig: &Kubeconfig, context: &str) -> Option<Address> {
    let named = kubeconfig.contexts.iter().find(|c| c.name == context)?;
    let cluster = &named.context.as_ref()?.cluster;
    let cluster = kubeconfig.clusters.iter().find(|c| c.name == *cluster)?.cluster.as_ref()?;
    Some(Address {
        server: cluster.server.clone()?,
        authority: (
            cluster.certificate_authority_data.clone(),
            cluster.certificate_authority.clone(),
        ),
    })
}

/// Longer than the five minutes `helm` gives its hooks by itself.
const HELM_PATIENCE: std::time::Duration = std::time::Duration::from_secs(6 * 60);

pub struct KubeCluster {
    client: Client,
    /// Whether changes are let through; `client` refuses them otherwise.
    changes: Arc<AtomicBool>,
    info: ClusterInfo,
    /// The kubeconfig it was read from, and what that said of the cluster.
    kubeconfig: Option<std::path::PathBuf>,
    address: Option<Address>,
    /// The last discovery, to find an object's API path.
    registry: RwLock<Registry>,
    /// The context's default namespace.
    namespace: String,
    /// The credential plugin the context's user runs, for error hints.
    plugin: Option<auth::Plugin>,
    /// The list rows of Helm records read so far, by uid with the version
    /// read: what is in a record is not kept.
    helm: Mutex<HashMap<String, (String, HelmRelease)>>,
}

impl KubeCluster {
    /// Connects with `context`, or the kubeconfig's current one, from the
    /// kubeconfig at `path` or the usual one.
    pub async fn connect(context: Option<&str>, path: Option<&Path>) -> Result<KubeCluster> {
        let kubeconfig = kubeconfig::read(path)?;
        let name = context
            .map(String::from)
            .or_else(|| kubeconfig.current_context.clone())
            // `kubectl config unset current-context` leaves an empty one.
            .filter(|c| !c.is_empty())
            .ok_or_else(|| anyhow!("no current context in the kubeconfig"))?;
        let named = kubeconfig
            .contexts
            .iter()
            .find(|c| c.name == name)
            .ok_or_else(|| anyhow!("context {name:?} is not in the kubeconfig"))?;
        let ctx = named.context.clone().unwrap_or_default();
        let address = address_of(&kubeconfig, &name);
        // Credential plugins never get the terminal: as if the kubeconfig
        // said interactiveMode: Never (in memory; the file isn't changed).
        let mut kubeconfig = kubeconfig.clone();
        let mut plugin = None;
        for named_user in &mut kubeconfig.auth_infos {
            let Some(exec) = named_user.auth_info.as_mut().and_then(|a| a.exec.as_mut()) else {
                continue;
            };
            exec.interactive_mode = Some(kube::config::ExecInteractiveMode::Never);
            if Some(&named_user.name) == ctx.user.as_ref() {
                plugin = Some(auth::Plugin {
                    command: exec.command.clone().unwrap_or_default(),
                    args: exec.args.clone().unwrap_or_default(),
                    env: exec
                        .env
                        .iter()
                        .flatten()
                        .filter_map(|e| Some((e.get("name")?.clone(), e.get("value")?.clone())))
                        .collect(),
                });
            }
        }
        let options =
            KubeConfigOptions { context: Some(name.clone()), ..KubeConfigOptions::default() };
        let config = Config::from_custom_kubeconfig(kubeconfig.clone(), &options)
            .await
            .with_context(|| format!("loading context {name:?}"))?;
        let namespace = config.default_namespace.clone();
        let changes = Arc::new(AtomicBool::new(false));
        let allowed = changes.clone();
        let gate = tower::filter::FilterLayer::new(move |request: http::Request<Body>| {
            let (method, path) = (request.method(), request.uri().path());
            if allowed.load(Ordering::SeqCst) || !changes::is_change(method, path) {
                return Ok(request);
            }
            tracing::warn!("read-only: refused {method} {path}");
            Err(changes::READ_ONLY)
        });
        let client = ClientBuilder::try_from(config)
            .map_err(|e| credential_error(plugin.as_ref(), e.into()))
            .context("building the client")?
            .with_layer(&gate)
            .build();
        let info = ClusterInfo {
            context: name,
            cluster: ctx.cluster,
            user: ctx.user.unwrap_or_default(),
            server_version: String::new(),
        };
        Ok(KubeCluster {
            kubeconfig: path.map(Path::to_path_buf),
            address,
            client,
            changes,
            info,
            namespace,
            registry: RwLock::default(),
            plugin,
            helm: Mutex::default(),
        })
    }

    /// The context's name, known without asking the server.
    pub fn context(&self) -> &str {
        &self.info.context
    }

    pub fn default_namespace(&self) -> &str {
        &self.namespace
    }

    /// The names of the pods in `namespace`, sorted (`k9s-rs explain --all`).
    pub async fn pod_names(&self, namespace: &str) -> Result<Vec<String>> {
        let pods = self.list_json(&format!("/api/v1/namespaces/{namespace}/pods")).await?;
        let mut names: Vec<String> =
            pods.iter().filter_map(|p| p["metadata"]["name"].as_str().map(String::from)).collect();
        names.sort();
        Ok(names)
    }
}

impl KubeCluster {
    async fn get_service(&self, namespace: &str, service: &str) -> Result<serde_json::Value> {
        let object = ObjectRef {
            kind: "services".into(),
            namespace: Some(namespace.into()),
            name: service.into(),
        };
        self.get(&object).await
    }

    /// Runs `ask` with this cluster's `helm` and server, where it may block.
    async fn with_helm<T: Send + 'static>(
        &self,
        ask: impl FnOnce(helm_cli::HelmCli<'_>, &str) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let (kubeconfig, context) = (self.kubeconfig.clone(), self.info.context.clone());
        let server = self.address.as_ref().map(|a| a.server.clone()).unwrap_or_default();
        let run = move || {
            let kubeconfig = kubeconfig.as_deref();
            ask(helm_cli::HelmCli { kubeconfig, context: &context, search: None }, &server)
        };
        tokio::task::spawn_blocking(run).await?
    }

    /// One revision of a release, decoded.
    async fn helm_revision(
        &self,
        namespace: &str,
        name: &str,
        revision: i64,
    ) -> Result<serde_json::Value> {
        let uri =
            format!("/api/v1/namespaces/{namespace}/secrets/sh.helm.release.v1.{name}.v{revision}");
        let request = http::Request::get(uri).body(Vec::new())?;
        let wait = std::time::Duration::from_secs(5);
        let secret: serde_json::Value = tokio::time::timeout(wait, self.client.request(request))
            .await
            .context("reading the record timed out")?
            .with_context(|| format!("reading {name} revision {revision}"))?;
        helm::decode(&secret)
    }

    /// Helm's records (Secrets labelled `owner=helm`), as list rows. Records
    /// are large and hardly change, so after the first time only their
    /// metadata is listed, and the few that are new are read.
    async fn helm_records(
        &self,
        namespace: Option<&str>,
        name: Option<&str>,
    ) -> Result<Vec<HelmRelease>> {
        let base = match namespace {
            Some(ns) => format!("/api/v1/namespaces/{ns}/secrets"),
            None => "/api/v1/secrets".to_string(),
        };
        let mut selector = "owner=helm".to_string();
        if let Some(name) = name {
            selector.push_str(&format!(",name={name}"));
        }
        let uri = format!("{base}?labelSelector={}", watch::encode(&selector));
        let cant =
            |e: anyhow::Error| anyhow!("can't read Helm's records (secrets): {}", short_error(&e));
        if self.helm.lock().is_ok_and(|seen| !seen.is_empty()) {
            let request = http::Request::get(&uri)
                .header(http::header::ACCEPT, METADATA_LIST)
                .body(Vec::new())?;
            let list: serde_json::Value =
                self.client.request(request).await.map_err(|e| cant(e.into()))?;
            let items = list["items"].as_array().cloned().unwrap_or_default();
            let new: Vec<_> = items.iter().filter(|r| self.helm_seen(r).is_none()).collect();
            if new.len() <= HELM_NEW {
                let read = new.iter().map(|record| {
                    let meta = &record["metadata"];
                    let object = ObjectRef {
                        kind: "secrets".into(),
                        namespace: meta["namespace"].as_str().map(String::from),
                        name: meta["name"].as_str().unwrap_or_default().into(),
                    };
                    async move { self.get(&object).await }
                });
                let mut records = Vec::new();
                for read in futures::future::join_all(read).await {
                    match read {
                        Ok(record) => records.push(record),
                        // Deleted since it was listed.
                        Err(e) if not_found(&e) => {}
                        Err(e) => return Err(cant(e)),
                    }
                }
                let mut rows = self.helm_rows(records.iter());
                let known: Vec<HelmRelease> = items
                    .iter()
                    .filter(|r| !new.contains(r))
                    .filter_map(|r| self.helm_seen(r))
                    .collect();
                rows.extend(known);
                return Ok(rows);
            }
        }
        let records = self.list_json(&uri).await.map_err(cant)?;
        Ok(self.helm_rows(records.iter()))
    }

    /// The row of a record read before at the same version.
    fn helm_seen(&self, record: &serde_json::Value) -> Option<HelmRelease> {
        let (uid, version) = record_version(record);
        let seen = self.helm.lock().ok()?;
        seen.get(uid).filter(|(v, _)| v == version).map(|(_, row)| row.clone())
    }

    /// Records just read, as rows, remembered.
    fn helm_rows<'a>(
        &self,
        records: impl Iterator<Item = &'a serde_json::Value>,
    ) -> Vec<HelmRelease> {
        let rows = records.map(|record| {
            let (uid, version) = record_version(record);
            let row = helm::summary(record);
            if let Ok(mut seen) = self.helm.lock() {
                seen.insert(uid.into(), (version.into(), row.clone()));
            }
            row
        });
        rows.collect()
    }

    /// The namespace's (or every namespace's) objects Xray links, each list
    /// at most 5 s; lists that fail are named, the tree built from the rest.
    async fn xray_lists(&self, namespace: Option<&str>) -> (xray::Lists, Vec<String>) {
        let path = |group: &str, plural: &str| {
            let base =
                if group.is_empty() { "/api/v1".to_string() } else { format!("/apis/{group}") };
            match namespace {
                Some(ns) => format!("{base}/namespaces/{ns}/{plural}"),
                None => format!("{base}/{plural}"),
            }
        };
        let get = |group: &'static str, plural: &'static str| {
            let uri = path(group, plural);
            async move {
                let wait = std::time::Duration::from_secs(5);
                match tokio::time::timeout(wait, self.list_json(&uri)).await {
                    Ok(Ok(items)) => Ok(items),
                    Ok(Err(e)) => Err(format!("can't list {plural}: {}", short_error(&e))),
                    Err(_) => Err(format!("can't list {plural}: timed out")),
                }
            }
        };
        // Only where the CRD is: elsewhere there is nothing to miss.
        let rollouts = async {
            if self.kind("rollouts.argoproj.io").is_err() {
                return Ok(Vec::new());
            }
            get("argoproj.io/v1alpha1", "rollouts").await
        };
        let (pods, rs, svc, deploy, sts, ds, jobs, cj, ro) = futures::join!(
            get("", "pods"),
            get("apps/v1", "replicasets"),
            get("", "services"),
            get("apps/v1", "deployments"),
            get("apps/v1", "statefulsets"),
            get("apps/v1", "daemonsets"),
            get("batch/v1", "jobs"),
            get("batch/v1", "cronjobs"),
            rollouts,
        );
        let mut refused = Vec::new();
        let mut take = |r: Result<Vec<serde_json::Value>, String>, kind: &str| match r {
            Ok(mut items) => {
                for item in &mut items {
                    item["kind"] = kind.into();
                }
                items
            }
            Err(why) => {
                refused.push(why);
                Vec::new()
            }
        };
        let lists = xray::Lists {
            pods: take(pods, "Pod"),
            replica_sets: take(rs, "ReplicaSet"),
            services: take(svc, "Service"),
            deployments: take(deploy, "Deployment"),
            stateful_sets: take(sts, "StatefulSet"),
            daemon_sets: take(ds, "DaemonSet"),
            jobs: take(jobs, "Job"),
            cron_jobs: take(cj, "CronJob"),
            rollouts: take(ro, "Rollout"),
        };
        (lists, refused)
    }

    /// The objects apps' workloads are linked with: from each namespace they
    /// are in, a few at a time, or from all at once when that is many.
    async fn xray_app_lists(&self, apps: &[serde_json::Value]) -> (xray::Lists, Vec<String>) {
        use futures::StreamExt;
        const MANY: usize = 8;
        let namespaces: std::collections::BTreeSet<String> =
            apps.iter().flat_map(xray::app_namespaces).collect();
        if namespaces.len() > MANY {
            return self.xray_lists(None).await;
        }
        let (mut lists, mut refused) = (xray::Lists::default(), Vec::new());
        let mut reads = futures::stream::iter(namespaces)
            .map(|ns| async move { self.xray_lists(Some(&ns)).await })
            .buffered(3);
        while let Some((more, why)) = reads.next().await {
            lists.extend(more);
            refused.extend(why);
        }
        refused.sort();
        refused.dedup();
        (lists, refused)
    }

    /// What an app's explain reads beyond the app: its degraded workloads,
    /// explained (three at most), and drift notes for resources out of sync
    /// (five at most). Nothing for an app on another cluster.
    fn app_extra<'a>(
        &'a self,
        app: &'a serde_json::Value,
    ) -> futures::future::BoxFuture<'a, Vec<explain::Finding>> {
        Box::pin(async move {
            let resources = argo::resources(app);
            if let Some(cluster) = resources.remote {
                return vec![explain::Finding::note(format!(
                    "deployed to cluster {cluster}: explained from its status, its resources not looked up"
                ))];
            }
            let object_of = |r: &model::feed::AppResource| -> Option<ObjectRef> {
                let kind = self
                    .registry
                    .read()
                    .ok()?
                    .kinds()
                    .iter()
                    .find(|k| k.kind == r.kind && k.group == r.group)?
                    .qualified();
                Some(ObjectRef { kind, namespace: r.namespace.clone(), name: r.name.clone() })
            };
            let mut out = Vec::new();
            let workloads = ["Deployment", "StatefulSet", "DaemonSet", "Rollout", "Job", "Pod"];
            let degraded = resources
                .resources
                .iter()
                .filter(|r| r.health == "Degraded" && workloads.contains(&r.kind.as_str()))
                .take(3);
            for r in degraded {
                let Some(object) = object_of(r) else { continue };
                let Ok(value) = self.get(&object).await else { continue };
                let Ok(facts) = self.explain_facts(value).await else { continue };
                let report = explain::explain(&facts);
                for f in
                    report.findings.into_iter().filter(|f| f.level != explain::Level::Info).take(3)
                {
                    out.push(f.prefixed(&format!("{} {}: ", r.kind, r.name)));
                }
            }
            let drifting = resources
                .resources
                .iter()
                .filter(|r| r.sync == "OutOfSync" && r.health != "Missing")
                .take(5);
            for r in drifting {
                let Some(object) = object_of(r) else { continue };
                let Ok(live) = self.get(&object).await else { continue };
                let ignore = argo::ignored(app, &r.group, &r.kind, r.namespace.as_deref(), &r.name);
                if let Ok(changes) = argo::drift(&live, &ignore)
                    && !changes.is_empty()
                {
                    let fields: Vec<String> = changes
                        .iter()
                        .map(|c| c.path.rsplit('.').next().unwrap_or(&c.path).to_string())
                        .collect();
                    let n = changes.len();
                    out.push(explain::Finding::note(format!(
                        "{}: {n} field{} changed outside git ({}); D in its resources shows them",
                        r.name,
                        if n == 1 { "" } else { "s" },
                        fields.join(", ")
                    )));
                }
            }
            out
        })
    }

    /// `items` of a list at `uri`.
    async fn list_json(&self, uri: &str) -> Result<Vec<serde_json::Value>> {
        let request = http::Request::get(uri).body(Vec::new())?;
        let list: serde_json::Value = self.client.request(request).await?;
        Ok(list["items"].as_array().cloned().unwrap_or_default())
    }

    /// What explain reads about `object`: its pods (or a CronJob's newest
    /// run's), nodes when one can't be scheduled, claims, events, and the
    /// last output of crashed containers. Lists that fail leave gaps.
    async fn explain_facts(&self, object: serde_json::Value) -> Result<explain::Facts> {
        let kind = object["kind"].as_str().unwrap_or_default().to_string();
        let ns = object["metadata"]["namespace"].as_str().unwrap_or_default().to_string();
        let mut facts = explain::Facts { now: now(), ..Default::default() };
        let pods_of = |selector: Option<String>| {
            let ns = ns.clone();
            async move {
                let Some(selector) = selector else { return Vec::new() };
                let uri = format!(
                    "/api/v1/namespaces/{ns}/pods?labelSelector={}",
                    watch::encode(&selector)
                );
                self.list_json(&uri).await.unwrap_or_default()
            }
        };
        match kind.as_str() {
            "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" | "Job" => {
                facts.pods = pods_of(selector_of(&object)).await;
            }
            "Rollout" => {
                facts.pods = pods_of(selector_of(&object)).await;
                let uid = object["metadata"]["uid"].clone();
                let runs = self
                    .list_json(&format!("/apis/argoproj.io/v1alpha1/namespaces/{ns}/analysisruns"))
                    .await
                    .unwrap_or_default();
                facts.analysis = runs
                    .into_iter()
                    .filter(|r| {
                        r["metadata"]["ownerReferences"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|o| o["uid"] == uid)
                    })
                    .collect();
            }
            "Application" => facts.extra = self.app_extra(&object).await,
            "CronJob" => {
                let uid = object["metadata"]["uid"].clone();
                let jobs = self
                    .list_json(&format!("/apis/batch/v1/namespaces/{ns}/jobs"))
                    .await
                    .unwrap_or_default();
                facts.jobs = jobs
                    .into_iter()
                    .filter(|j| {
                        j["metadata"]["ownerReferences"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|o| o["uid"] == uid)
                    })
                    .collect();
                let newest = facts
                    .jobs
                    .iter()
                    .max_by_key(|j| j["metadata"]["creationTimestamp"].as_str().map(String::from));
                if let Some(job) = newest {
                    facts.pods = pods_of(selector_of(job)).await;
                }
            }
            _ => {}
        }
        let examined: Vec<serde_json::Value> =
            if kind == "Pod" { vec![object.clone()] } else { facts.pods.clone() };

        let unscheduled = examined.iter().any(|p| {
            p["status"]["conditions"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| c["type"] == "PodScheduled" && c["status"] == "False")
        });
        if unscheduled {
            facts.nodes = self.list_json("/api/v1/nodes").await.unwrap_or_default();
        }

        let mut claims: Vec<String> = examined
            .iter()
            .flat_map(|p| p["spec"]["volumes"].as_array().cloned().unwrap_or_default())
            .filter_map(|v| v["persistentVolumeClaim"]["claimName"].as_str().map(String::from))
            .collect();
        claims.sort();
        claims.dedup();
        for claim in claims.iter().take(10) {
            let request = http::Request::get(format!(
                "/api/v1/namespaces/{ns}/persistentvolumeclaims/{claim}"
            ))
            .body(Vec::new())?;
            if let Ok(c) = self.client.request::<serde_json::Value>(request).await {
                facts.claims.push(c);
            }
        }

        facts.events = if ns.is_empty() {
            let name = object["metadata"]["name"].as_str().unwrap_or_default();
            let selector =
                watch::encode(&format!("involvedObject.kind={kind},involvedObject.name={name}"));
            self.list_json(&format!("/api/v1/events?fieldSelector={selector}"))
                .await
                .unwrap_or_default()
        } else {
            let mut uids: Vec<serde_json::Value> = vec![object["metadata"]["uid"].clone()];
            for o in examined.iter().chain(&facts.claims).chain(&facts.jobs) {
                uids.push(o["metadata"]["uid"].clone());
            }
            let all = self
                .list_json(&format!("/api/v1/namespaces/{ns}/events"))
                .await
                .unwrap_or_default();
            all.into_iter().filter(|e| uids.contains(&e["involvedObject"]["uid"])).collect()
        }
        .iter()
        .map(|e| {
            let what = format!(
                "{}/{}",
                e["involvedObject"]["kind"].as_str().unwrap_or_default().to_lowercase(),
                e["involvedObject"]["name"].as_str().unwrap_or_default()
            );
            (what, event_line(e))
        })
        .collect();

        // The last lines of crashed, failed or recently restarted containers.
        'pods: for pod in &examined {
            let name = pod["metadata"]["name"].as_str().unwrap_or_default();
            let statuses = ["initContainerStatuses", "containerStatuses"]
                .iter()
                .flat_map(|k| pod["status"][*k].as_array().cloned().unwrap_or_default());
            for status in statuses {
                let crashing = status["state"]["waiting"]["reason"] == "CrashLoopBackOff";
                let failed =
                    status["state"]["terminated"]["exitCode"].as_i64().is_some_and(|c| c != 0);
                let restarted = status["restartCount"].as_i64().unwrap_or(0) > 0
                    && status["lastState"]["terminated"].is_object();
                if !(crashing || failed || restarted) {
                    continue;
                }
                if facts.output.len() >= 3 {
                    break 'pods;
                }
                let container = status["name"].as_str().unwrap_or_default();
                let previous = !failed;
                let uri = format!(
                    "/api/v1/namespaces/{ns}/pods/{name}/log?container={container}&tailLines=5&limitBytes=4096&previous={previous}"
                );
                let Ok(request) = http::Request::get(uri).body(Vec::new()) else { continue };
                if let Ok(text) = self.client.request_text(request).await {
                    facts.output.push(explain::Output {
                        pod: name.to_string(),
                        container: container.to_string(),
                        lines: text.lines().map(String::from).collect(),
                    });
                }
            }
        }
        facts.object = object;
        Ok(facts)
    }

    /// A failed credential plugin's error as what to do about it
    /// (`AWS credentials expired or missing: run aws sso login --profile P`);
    /// other errors as they are. The plugin's output is never logged.
    fn credentials(&self, e: anyhow::Error) -> anyhow::Error {
        credential_error(self.plugin.as_ref(), e)
    }

    /// The ReplicaSets a Deployment owns.
    async fn replica_sets(&self, deploy: &serde_json::Value) -> Result<Vec<serde_json::Value>> {
        let ns = deploy["metadata"]["namespace"].as_str().context("no namespace")?;
        let uid = deploy["metadata"]["uid"].as_str().context("no uid")?;
        let request = http::Request::get(format!("/apis/apps/v1/namespaces/{ns}/replicasets"))
            .body(Vec::new())?;
        let list: serde_json::Value =
            self.client.request(request).await.context("listing replica sets")?;
        Ok(list["items"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|s| {
                s["metadata"]["ownerReferences"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|o| o["uid"] == uid)
            })
            .cloned()
            .collect())
    }

    fn kind(&self, name: &str) -> Result<KindInfo> {
        let registry = self.registry.read().expect("registry lock");
        registry.resolve(name).cloned().ok_or_else(|| anyhow!("unknown kind {name:?}"))
    }

    async fn get(&self, object: &ObjectRef) -> Result<serde_json::Value> {
        let kind = self.kind(&object.kind)?;
        let uri = format!("{}/{}", watch::path(&kind, object.namespace.as_deref()), object.name);
        let request = http::Request::get(uri).body(Vec::new())?;
        self.client.request(request).await.with_context(|| format!("getting {}", object.name))
    }

    async fn events_about(&self, object: &serde_json::Value) -> Result<Vec<describe::EventLine>> {
        let uid = object["metadata"]["uid"].as_str().context("object has no uid")?;
        let base = match object["metadata"]["namespace"].as_str() {
            Some(ns) => format!("/api/v1/namespaces/{ns}/events"),
            None => "/api/v1/events".to_string(),
        };
        let selector = watch::encode(&format!("involvedObject.uid={uid}"));
        let request =
            http::Request::get(format!("{base}?fieldSelector={selector}")).body(Vec::new())?;
        let list: serde_json::Value = self.client.request(request).await?;
        let mut events: Vec<describe::EventLine> = list["items"]
            .as_array()
            .map(|items| items.iter().map(event_line).collect())
            .unwrap_or_default();
        events.sort_by_key(|e| e.last);
        Ok(events)
    }
}

/// The Job `kubectl create job --from=cronjob/…` makes: the CronJob's job
/// template, marked as started by hand and owned by the CronJob.
fn job_from_cronjob(cronjob: &serde_json::Value, stamp: &str) -> Result<serde_json::Value> {
    let meta = &cronjob["metadata"];
    let name = meta["name"].as_str().context("cronjob without a name")?;
    let template = &cronjob["spec"]["jobTemplate"];
    // Job names are DNS labels: at most 63 characters.
    let suffix = format!("-manual-{stamp}");
    let prefix: String = name.chars().take(63 - suffix.len()).collect();
    let mut annotations =
        template["metadata"]["annotations"].as_object().cloned().unwrap_or_default();
    annotations.insert("cronjob.kubernetes.io/instantiate".into(), "manual".into());
    Ok(serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": format!("{}{suffix}", prefix.trim_end_matches('-')),
            "namespace": meta["namespace"],
            "labels": template["metadata"]["labels"],
            "annotations": annotations,
            "ownerReferences": [{
                "apiVersion": "batch/v1",
                "kind": "CronJob",
                "name": name,
                "uid": meta["uid"],
                "controller": true,
                "blockOwnerDeletion": true
            }]
        },
        "spec": template["spec"]
    }))
}

/// The helper pod `b` starts: busybox with the claim read-only at /data,
/// gone on its own after an hour if k9s-rs never deletes it.
/// `strict`: what a namespace that enforces the "restricted" Pod Security
/// standard asks for.
fn browse_pod_spec(pvc: &str, stamp: &str, node: Option<&str>, strict: bool) -> serde_json::Value {
    let mut prefix = format!("k9s-rs-browse-{pvc}");
    prefix.truncate(63 - stamp.len() - 1);
    let mut pod = serde_json::json!({
        "apiVersion": "v1",
        "kind": "Pod",
        "metadata": {
            "name": format!("{}-{stamp}", prefix.trim_end_matches(['-', '.'])),
            "labels": {"app.kubernetes.io/managed-by": "k9s-rs"}
        },
        "spec": {
            "restartPolicy": "Never",
            "activeDeadlineSeconds": 3600,
            "terminationGracePeriodSeconds": 0,
            "containers": [{
                "name": "browse",
                "image": "busybox:1.37",
                "command": ["sleep", "3600"],
                "workingDir": "/data",
                "volumeMounts": [{"name": "data", "mountPath": "/data", "readOnly": true}]
            }],
            "volumes": [{"name": "data", "persistentVolumeClaim": {"claimName": pvc, "readOnly": true}}]
        }
    });
    if let Some(node) = node {
        pod["spec"]["nodeName"] = node.into();
    }
    // It never talks to the API server.
    pod["spec"]["automountServiceAccountToken"] = false.into();
    if strict {
        pod["spec"]["securityContext"] = serde_json::json!({
            "runAsNonRoot": true,
            "runAsUser": NOBODY,
            "runAsGroup": NOBODY,
            "seccompProfile": {"type": "RuntimeDefault"}
        });
        pod["spec"]["containers"][0]["securityContext"] = serde_json::json!({
            "allowPrivilegeEscalation": false,
            "capabilities": {"drop": ["ALL"]},
            "readOnlyRootFilesystem": true
        });
    }
    // Quotas and policies often ask for these.
    pod["spec"]["containers"][0]["resources"] = serde_json::json!({
        "requests": {"cpu": "10m", "memory": "16Mi"},
        "limits": {"memory": "64Mi"}
    });
    pod
}

const NOBODY: i64 = 65534;

/// Pod Security admission or a policy webhook said no, rather than the
/// user's rights.
fn refused_by_policy(message: &str) -> bool {
    message.contains("violates PodSecurity") || message.contains("denied the request")
}

/// The pod port behind a service port: its `targetPort` as a number, or by
/// name among the pod's container ports; no targetPort means the same port.
fn service_target_port(svc: &serde_json::Value, pod: &serde_json::Value, port: u16) -> Option<u16> {
    let spec = svc["spec"]["ports"]
        .as_array()?
        .iter()
        .find(|p| p["port"].as_u64() == Some(port as u64))?;
    match &spec["targetPort"] {
        serde_json::Value::Number(n) => u16::try_from(n.as_u64()?).ok(),
        serde_json::Value::String(name) => pod["spec"]["containers"]
            .as_array()?
            .iter()
            .flat_map(|c| c["ports"].as_array().into_iter().flatten())
            .find(|p| p["name"].as_str() == Some(name))
            .and_then(|p| u16::try_from(p["containerPort"].as_u64()?).ok()),
        _ => Some(port),
    }
}

/// `forbidden`, `not found`: the server's reason without kube's wrapping.
fn short_error(e: &anyhow::Error) -> String {
    match e.root_cause().downcast_ref::<kube::Error>() {
        Some(kube::Error::Api(status)) if !status.reason.is_empty() => status.reason.to_lowercase(),
        _ => format!("{e:#}"),
    }
}

/// The images of a pod template's containers.
fn images(template: &serde_json::Value) -> Vec<String> {
    template["spec"]["containers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["image"].as_str().map(String::from))
        .collect()
}

fn timestamp(v: &serde_json::Value) -> Option<i64> {
    v.as_str()?.parse::<k8s_openapi::jiff::Timestamp>().ok().map(|t| t.as_second())
}

/// A Deployment's revision number, or its ReplicaSet's.
fn revision(object: &serde_json::Value) -> Option<i64> {
    annotated(object, "deployment.kubernetes.io/revision")
}

fn annotated(object: &serde_json::Value, name: &str) -> Option<i64> {
    object["metadata"]["annotations"][name].as_str()?.parse().ok()
}

/// A Deployment's or a Rollout's revisions, one for each of its ReplicaSets.
fn set_revisions(owner: &serde_json::Value, sets: &[serde_json::Value]) -> Vec<Revision> {
    let rollout = owner["kind"] == "Rollout";
    // Each by its own: a Rollout made from a Deployment has the other's too.
    let revision = |object: &serde_json::Value| match rollout {
        true => annotated(object, "rollout.argoproj.io/revision"),
        false => revision(object),
    };
    let latest = revision(owner);
    let of = |set: &serde_json::Value| {
        let revision = revision(set)?;
        let role = rollout.then(|| xray::pod_role(owner, &set["metadata"]["labels"]));
        Some(Revision {
            revision,
            created: timestamp(&set["metadata"]["creationTimestamp"]),
            images: images(&set["spec"]["template"]),
            pods: Some((
                set["status"]["readyReplicas"].as_i64().unwrap_or(0),
                set["spec"]["replicas"].as_i64().unwrap_or(0),
            )),
            current: match role {
                Some(role) => matches!(role, "stable" | "active"),
                None => Some(revision) == latest,
            },
            role: role.map(String::from),
        })
    };
    sets.iter().filter_map(of).collect()
}

/// The ReplicaSet with the highest revision below the Deployment's.
fn rollback_plan(deploy: &serde_json::Value, sets: &[serde_json::Value]) -> Result<Rollback> {
    let name = deploy["metadata"]["name"].as_str().unwrap_or_default();
    anyhow::ensure!(deploy["spec"]["paused"] != true, "{name} is paused: resume it first");
    let current = revision(deploy).context("no revision yet")?;
    let (revision, set) = sets
        .iter()
        .filter_map(|s| Some((revision(s)?, s)))
        .filter(|(r, _)| *r < current)
        .max_by_key(|(r, _)| *r)
        .with_context(|| format!("{name} has no earlier revision"))?;
    let images = set["spec"]["template"]["spec"]["containers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| c["image"].as_str().map(String::from))
        .collect();
    Ok(Rollback { current, revision, images })
}

/// Pods a drain leaves alone: DaemonSet pods (they would come straight
/// back) and static pods (their mirror can't be evicted).
fn drain_skips(pod: &k8s_openapi::api::core::v1::Pod) -> bool {
    let meta = &pod.metadata;
    let daemon = meta.owner_references.iter().flatten().any(|o| o.kind == "DaemonSet");
    let mirror =
        meta.annotations.as_ref().is_some_and(|a| a.contains_key("kubernetes.io/config.mirror"));
    daemon || mirror
}

/// `spec.selector` as a label selector: a service's plain map, or a
/// workload's `matchLabels` and `matchExpressions`.
pub fn selector_of(object: &serde_json::Value) -> Option<String> {
    let selector = &object["spec"]["selector"];
    let pairs = |map: &serde_json::Value| -> Vec<String> {
        map.as_object()
            .map(|m| {
                m.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default())).collect()
            })
            .unwrap_or_default()
    };
    let mut parts =
        if selector.get("matchLabels").is_some() || selector.get("matchExpressions").is_some() {
            pairs(&selector["matchLabels"])
        } else {
            pairs(selector)
        };
    for e in selector["matchExpressions"].as_array().into_iter().flatten() {
        let key = e["key"].as_str().unwrap_or_default();
        let values: Vec<&str> =
            e["values"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
        parts.push(match e["operator"].as_str().unwrap_or_default() {
            "In" => format!("{key} in ({})", values.join(",")),
            "NotIn" => format!("{key} notin ({})", values.join(",")),
            "Exists" => key.to_string(),
            "DoesNotExist" => format!("!{key}"),
            _ => continue,
        });
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

/// The patch `kubectl rollout restart` sends.
fn restart_patch(now: &str) -> serde_json::Value {
    serde_json::json!({
        "spec": {"template": {"metadata": {"annotations": {
            "kubectl.kubernetes.io/restartedAt": now
        }}}}
    })
}

/// What a list cut to its first object says there is in all.
fn counted(list: &serde_json::Value) -> usize {
    let remaining = list["metadata"]["remainingItemCount"].as_u64().unwrap_or(0) as usize;
    list["items"].as_array().map_or(0, Vec::len) + remaining
}

fn event_line(e: &serde_json::Value) -> describe::EventLine {
    let time = |keys: [&str; 3]| {
        keys.iter()
            .find_map(|k| e[*k].as_str())
            .and_then(|t| t.parse::<k8s_openapi::jiff::Timestamp>().ok())
            .map(|t| t.as_second())
    };
    describe::EventLine {
        kind: e["type"].as_str().unwrap_or("").to_string(),
        reason: e["reason"].as_str().unwrap_or("").to_string(),
        first: time(["firstTimestamp", "eventTime", "lastTimestamp"]),
        last: time(["lastTimestamp", "eventTime", "firstTimestamp"]),
        count: e["count"].as_i64().unwrap_or(1),
        message: e["message"].as_str().unwrap_or("").to_string(),
    }
}

/// A failed credential plugin's error as what to do about it
/// (`AWS credentials expired or missing: run aws sso login --profile P`);
/// other errors as they are. The plugin's output is never logged.
pub fn credential_error(plugin: Option<&auth::Plugin>, e: anyhow::Error) -> anyhow::Error {
    let failed =
        e.chain().find_map(|cause| match cause.downcast_ref::<kube::client::AuthError>() {
            Some(kube::client::AuthError::AuthExecRun { out, .. }) => Some(out.clone()),
            _ => None,
        });
    let Some(out) = failed else { return e };
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stderr),
        String::from_utf8_lossy(&out.stdout)
    );
    let config_path = std::env::var_os("AWS_CONFIG_FILE")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".aws/config")));
    let aws_config = config_path.and_then(|p| std::fs::read_to_string(p).ok());
    let plugin = plugin.cloned().unwrap_or_default();
    anyhow!(auth::hint(&plugin, &text, aws_config.as_deref(), &|k| std::env::var(k).ok()))
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[async_trait]
impl Cluster for KubeCluster {
    fn allow_changes(&self, context: &str, allowed: bool) {
        // Left for another, it still finishes what was confirmed.
        if context != self.info.context {
            return;
        }
        if self.changes.swap(allowed, Ordering::SeqCst) != allowed {
            tracing::info!(
                "{}: changes {}",
                self.info.context,
                if allowed { "allowed" } else { "refused" }
            );
        }
    }

    async fn info(&self) -> Result<ClusterInfo> {
        let version = self
            .client
            .apiserver_version()
            .await
            .map_err(|e| self.credentials(e.into()))
            .context("asking the server's version")?;
        Ok(ClusterInfo { server_version: version.git_version, ..self.info.clone() })
    }

    fn moved(&self) -> Option<String> {
        let kubeconfig = kubeconfig::read(self.kubeconfig.as_deref()).ok()?;
        let now = address_of(&kubeconfig, &self.info.context)?;
        (Some(&now) != self.address.as_ref()).then_some(now.server)
    }

    async fn discover(&self) -> Result<Vec<KindInfo>> {
        let kinds = discovery::discover(&self.client).await.map_err(|e| self.credentials(e))?;
        *self.registry.write().expect("registry lock") = Registry::new(kinds.clone());
        Ok(kinds)
    }

    fn watch(&self, kind: &KindInfo, scope: &Scope) -> BoxStream<'static, WatchEvent> {
        watch::watch(self.client.clone(), kind.clone(), scope.clone())
    }

    /// One object's metadata and the server's word on how many remain.
    async fn count(&self, kind: &KindInfo, namespace: Option<&str>) -> Result<usize> {
        let uri = format!("{}?limit=1", watch::path(kind, namespace));
        let request =
            http::Request::get(uri).header(http::header::ACCEPT, METADATA_LIST).body(Vec::new())?;
        let list: serde_json::Value = self.client.request(request).await?;
        Ok(counted(&list))
    }

    async fn describe(&self, object: &ObjectRef, decode: bool) -> Result<String> {
        let value = self.get(object).await?;
        let events = self.events_about(&value).await.unwrap_or_else(|e| {
            tracing::debug!("events for {}: {e:#}", object.name);
            Vec::new()
        });
        Ok(describe::describe(&value, &events, now(), decode))
    }

    async fn managed_by(&self, object: &ObjectRef) -> Option<ManagedBy> {
        let apps = self.kind("applications.argoproj.io").ok()?;
        let lookup = async {
            let value = self.get(object).await.ok()?;
            let (ns, name) = argo::tracked_app(&value)?;
            let selector = watch::encode(&format!("metadata.name={name}"));
            let uri = format!("{}?fieldSelector={selector}", watch::path(&apps, ns.as_deref()));
            let found = self.list_json(&uri).await.ok()?;
            found.iter().find_map(|app| argo::manages(app, &value))
        };
        tokio::time::timeout(std::time::Duration::from_secs(1), lookup).await.ok().flatten()
    }

    async fn argo_op(&self, object: &ObjectRef, op: ArgoOp) -> Result<String> {
        let kind = self.kind(&object.kind)?;
        let base = format!("{}/{}", watch::path(&kind, object.namespace.as_deref()), object.name);
        let patch = |uri: String, body: serde_json::Value| -> Result<http::Request<Vec<u8>>> {
            Ok(http::Request::patch(uri)
                .header(http::header::CONTENT_TYPE, "application/merge-patch+json")
                .body(serde_json::to_vec(&body)?)?)
        };
        // Read, check, change only the version read; a Rollout the
        // controller keeps rewriting gets three tries.
        let mut last_error = None;
        for _ in 0..3 {
            let current = self.get(object).await?;
            let version = current["metadata"]["resourceVersion"].clone();
            let sent = if kind.kind == "Application" {
                let body = argo::app_patch(&current, op).map_err(|why| anyhow!(why))?;
                self.client.request::<serde_json::Value>(patch(base.clone(), body)?).await
            } else {
                let (spec, mut status) =
                    argo::rollout_patch(&current, op).map_err(|why| anyhow!(why))?;
                status["metadata"] = serde_json::json!({"resourceVersion": version});
                // The status subresource where the CRD has one, else the object.
                let mut sent = self
                    .client
                    .request::<serde_json::Value>(patch(format!("{base}/status"), status.clone())?)
                    .await;
                if matches!(&sent, Err(kube::Error::Api(s)) if s.code == 404) {
                    sent = self
                        .client
                        .request::<serde_json::Value>(patch(base.clone(), status)?)
                        .await;
                }
                match (sent, spec) {
                    (Ok(_), Some(spec)) => {
                        self.client.request::<serde_json::Value>(patch(base.clone(), spec)?).await
                    }
                    (sent, _) => sent,
                }
            };
            match sent {
                Ok(_) => {
                    let ro = (kind.kind == "Rollout").then_some(&current);
                    return Ok(argo::op_message(op, &object.name, ro));
                }
                Err(kube::Error::Api(s)) if s.code == 409 => {
                    last_error = Some(anyhow!("{} kept changing: {}", object.name, s.message))
                }
                Err(kube::Error::Api(s)) => anyhow::bail!("{}", s.message),
                Err(e) => return Err(e.into()),
            }
        }
        Err(last_error.unwrap_or_else(|| anyhow!("{} kept changing", object.name)))
    }

    async fn drift(&self, app: &ObjectRef, resource: &ObjectRef) -> Result<Vec<String>> {
        let app = self.get(app).await?;
        let kind = self.kind(&resource.kind)?;
        let what = match &resource.namespace {
            Some(ns) => format!("{} {ns}/{}", kind.kind, resource.name),
            None => format!("{} {}", kind.kind, resource.name),
        };
        let secret = kind.kind == "Secret" && kind.group.is_empty();
        let live = match self.get(resource).await {
            Ok(live) => live,
            Err(e) if format!("{e:#}").contains("NotFound") => {
                return Ok(argo::drift_lines(
                    &what,
                    secret,
                    Err("it doesn't exist yet: Argo CD hasn't created it".into()),
                ));
            }
            Err(e) => return Err(e),
        };
        let ignore = argo::ignored(
            &app,
            &kind.group,
            &kind.kind,
            resource.namespace.as_deref(),
            &resource.name,
        );
        Ok(argo::drift_lines(&what, secret, argo::drift(&live, &ignore)))
    }

    async fn app_history(&self, app: &ObjectRef) -> Result<Vec<ArgoDeploy>> {
        Ok(argo::history(&self.get(app).await?))
    }

    async fn app_resources(&self, app: &ObjectRef) -> Result<AppResources> {
        let object = self.get(app).await?;
        let mut out = argo::resources(&object);
        if out.remote.is_some() {
            return Ok(out);
        }
        // A Rollout's progress, from the Rollouts in its namespace.
        let mut namespaces: Vec<String> = out
            .resources
            .iter()
            .filter(|r| r.kind == "Rollout" && r.group == "argoproj.io")
            .filter_map(|r| r.namespace.clone())
            .collect();
        namespaces.sort();
        namespaces.dedup();
        for ns in namespaces {
            let rollouts = self
                .list_json(&format!("/apis/argoproj.io/v1alpha1/namespaces/{ns}/rollouts"))
                .await
                .unwrap_or_default();
            for r in out
                .resources
                .iter_mut()
                .filter(|r| r.kind == "Rollout" && r.namespace.as_deref() == Some(&ns))
            {
                if let Some(ro) =
                    rollouts.iter().find(|o| o["metadata"]["name"].as_str() == Some(&r.name))
                {
                    let progress = argo::rollout_progress(ro);
                    r.message = match (progress.is_empty(), r.message.is_empty()) {
                        (true, _) => r.message.clone(),
                        (false, true) => progress,
                        (false, false) if r.message.contains(&progress) => r.message.clone(),
                        (false, false) if progress.contains(&r.message) => progress,
                        (false, false) => format!("{progress} · {}", r.message),
                    };
                }
            }
        }
        Ok(out)
    }

    async fn can_i(&self, checks: &[AccessCheck]) -> Vec<Access> {
        let ask = |check: &AccessCheck| {
            let mut attributes = serde_json::json!({
                "verb": check.verb,
                "group": check.group,
                "resource": check.resource,
            });
            if let Some(sub) = &check.subresource {
                attributes["subresource"] = sub.clone().into();
            }
            if let Some(ns) = &check.namespace {
                attributes["namespace"] = ns.clone().into();
            }
            let review = serde_json::json!({
                "apiVersion": "authorization.k8s.io/v1",
                "kind": "SelfSubjectAccessReview",
                "spec": {"resourceAttributes": attributes}
            });
            async move {
                let request =
                    http::Request::post("/apis/authorization.k8s.io/v1/selfsubjectaccessreviews")
                        .header(http::header::CONTENT_TYPE, "application/json")
                        .body(serde_json::to_vec(&review).unwrap_or_default());
                let Ok(request) = request else {
                    return Access { allowed: None, reason: "bad request".into() };
                };
                let wait = std::time::Duration::from_secs(2);
                match tokio::time::timeout(wait, self.client.request::<serde_json::Value>(request))
                    .await
                {
                    Ok(Ok(answer)) => {
                        let status = &answer["status"];
                        let reason = status["reason"]
                            .as_str()
                            .or(status["evaluationError"].as_str())
                            .unwrap_or_default()
                            .to_string();
                        Access { allowed: status["allowed"].as_bool(), reason }
                    }
                    Ok(Err(e)) => Access { allowed: None, reason: short_error(&e.into()) },
                    Err(_) => Access { allowed: None, reason: "timed out".into() },
                }
            }
        };
        futures::future::join_all(checks.iter().map(ask)).await
    }

    async fn helm_releases(&self, namespace: Option<&str>) -> Result<Vec<HelmRelease>> {
        let all = self.helm_records(namespace, None).await?;
        let mut latest: std::collections::BTreeMap<(String, String), HelmRelease> =
            Default::default();
        for r in all {
            let key = (r.namespace.clone(), r.name.clone());
            if latest.get(&key).is_none_or(|l| l.revision < r.revision) {
                latest.insert(key, r);
            }
        }
        Ok(latest.into_values().filter(|r| r.status != "uninstalled").collect())
    }

    async fn helm_history(&self, namespace: &str, name: &str) -> Result<Vec<HelmRelease>> {
        let mut all = self.helm_records(Some(namespace), Some(name)).await?;
        all.sort_by_key(|r| std::cmp::Reverse(r.revision));
        Ok(all)
    }

    async fn helm_doc(
        &self,
        namespace: &str,
        name: &str,
        revision: i64,
        doc: HelmDoc,
        reveal: bool,
    ) -> Result<String> {
        let release = self.helm_revision(namespace, name, revision).await?;
        match doc {
            HelmDoc::Compare { from } => {
                let older = self.helm_revision(namespace, name, from).await?;
                Ok(helm::compare(&older, &release, reveal))
            }
            HelmDoc::Manifest => Ok(helm::manifest(&release, reveal)),
            HelmDoc::Notes => Ok(helm::notes(&release, reveal)),
            HelmDoc::Values { computed } => helm::values(&release, computed, reveal),
        }
    }

    async fn xray(
        &self,
        kind: &str,
        namespace: Option<&str>,
        name: Option<&str>,
    ) -> Result<Vec<XrayNode>> {
        let info = self.kind(kind)?;
        let namespace = if info.namespaced { namespace } else { None };
        let roots = match name {
            Some(name) => {
                let object = ObjectRef {
                    kind: info.qualified(),
                    namespace: namespace.map(String::from),
                    name: name.into(),
                };
                vec![self.get(&object).await?]
            }
            None => {
                let mut items = self.list_json(&watch::path(&info, namespace)).await?;
                items.sort_by(|a, b| {
                    a["metadata"]["name"].as_str().cmp(&b["metadata"]["name"].as_str())
                });
                // A list's items carry no kind.
                for item in &mut items {
                    item["kind"] = info.kind.clone().into();
                }
                items
            }
        };
        let apps = info.group == "argoproj.io" && info.plural == "applications";
        let (lists, refused) =
            if apps { self.xray_app_lists(&roots).await } else { self.xray_lists(namespace).await };
        let mut out: Vec<XrayNode> = refused
            .into_iter()
            .map(|why| XrayNode {
                depth: 0,
                kind: String::new(),
                name: why,
                namespace: None,
                info: String::new(),
                health: model::health::Health::Warn,
                how: None,
                group: None,
                remote: None,
            })
            .collect();
        for root in &roots {
            out.extend(xray::tree(root, &lists));
        }
        Ok(out)
    }

    async fn history(&self, workload: &ObjectRef) -> Result<Vec<Revision>> {
        let object = self.get(workload).await?;
        let ns = object["metadata"]["namespace"].as_str().unwrap_or_default().to_string();
        let mut revisions = match object["kind"].as_str() {
            Some("Deployment" | "Rollout") => {
                set_revisions(&object, &self.replica_sets(&object).await?)
            }
            Some(kind @ ("StatefulSet" | "DaemonSet")) => {
                let uid = object["metadata"]["uid"].clone();
                let all = self
                    .list_json(&format!("/apis/apps/v1/namespaces/{ns}/controllerrevisions"))
                    .await?;
                let owned: Vec<&serde_json::Value> = all
                    .iter()
                    .filter(|r| {
                        r["metadata"]["ownerReferences"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|o| o["uid"] == uid)
                    })
                    .collect();
                // A StatefulSet names the revision it updates to; a
                // DaemonSet runs its highest.
                let update = object["status"]["updateRevision"].as_str().map(String::from);
                let highest = owned.iter().filter_map(|r| r["revision"].as_i64()).max();
                owned
                    .iter()
                    .filter_map(|r| {
                        let n = r["revision"].as_i64()?;
                        let current = match kind {
                            "StatefulSet" => r["metadata"]["name"].as_str() == update.as_deref(),
                            _ => Some(n) == highest,
                        };
                        Some(Revision {
                            revision: n,
                            created: timestamp(&r["metadata"]["creationTimestamp"]),
                            images: images(&r["data"]["spec"]["template"]),
                            pods: None,
                            current,
                            role: None,
                        })
                    })
                    .collect()
            }
            _ => anyhow::bail!(
                "only deployments, statefulsets, daemonsets and rollouts have revisions"
            ),
        };
        revisions.sort_by_key(|r| std::cmp::Reverse(r.revision));
        Ok(revisions)
    }

    async fn explain(&self, object: &ObjectRef) -> Result<Explained> {
        let value = self.get(object).await?;
        let facts = self.explain_facts(value).await?;
        let mut report = explain::explain(&facts);
        if let Some(m) = self.managed_by(object).await {
            report.findings.push(explain::Finding::note(m.note()));
        }
        Ok(Explained { findings: report.count(), lines: report.lines() })
    }

    async fn edit_source(&self, object: &ObjectRef) -> Result<String> {
        let mut value = self.get(object).await?;
        if let Some(meta) = value["metadata"].as_object_mut() {
            meta.remove("managedFields");
        }
        Ok(yaml_serde::to_string(&value)?)
    }

    async fn replace(&self, object: &ObjectRef, yaml: &str) -> Result<()> {
        let value: serde_json::Value =
            yaml_serde::from_str(yaml).context("the YAML does not parse")?;
        let kind = self.kind(&object.kind)?;
        let uri = format!("{}/{}", watch::path(&kind, object.namespace.as_deref()), object.name);
        let request = http::Request::put(uri)
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&value)?)?;
        match self.client.request::<serde_json::Value>(request).await {
            Ok(_) => Ok(()),
            Err(kube::Error::Api(status)) => anyhow::bail!("{}", status.message),
            Err(e) => Err(e.into()),
        }
    }

    async fn yaml(&self, object: &ObjectRef, decode: bool) -> Result<String> {
        Ok(yaml::to_yaml(self.get(object).await?, decode))
    }

    async fn containers(&self, namespace: &str, pod: &str) -> Result<Vec<String>> {
        logs::containers(self.client.clone(), namespace, pod).await
    }

    fn logs(&self, request: LogRequest) -> BoxStream<'static, LogEvent> {
        logs::logs(self.client.clone(), request)
    }

    fn log_pods(&self, object: &ObjectRef) -> BoxStream<'static, Result<Vec<LogPod>, String>> {
        use futures::StreamExt as _;
        match self.kind(&object.kind) {
            Ok(kind) => log_pods::log_pods(self.client.clone(), kind, object.clone()),
            Err(e) => futures::stream::iter([Err(format!("{e:#}"))]).boxed(),
        }
    }

    async fn usage(&self) -> Result<Option<Usage>> {
        quantity::usage(&self.client).await
    }

    async fn metrics(&self, of: MetricsOf, namespace: Option<&str>) -> Result<Option<Vec<Metric>>> {
        quantity::metrics(&self.client, of, namespace).await
    }

    async fn restart(&self, object: &ObjectRef) -> Result<()> {
        let kind = self.kind(&object.kind)?;
        let uri = format!("{}/{}", watch::path(&kind, object.namespace.as_deref()), object.name);
        let now = k8s_openapi::jiff::Timestamp::now().to_string();
        let body = serde_json::to_vec(&restart_patch(&now))?;
        let request = http::Request::patch(uri)
            .header(http::header::CONTENT_TYPE, "application/merge-patch+json")
            .body(body)?;
        let _: serde_json::Value = self
            .client
            .request(request)
            .await
            .with_context(|| format!("restarting {}", object.name))?;
        Ok(())
    }

    async fn shell(&self, namespace: &str, pod: &str, container: &str) -> Result<crate::Session> {
        use futures::{FutureExt, SinkExt};
        use kube::api::{AttachParams, TerminalSize};

        let pods: kube::Api<k8s_openapi::api::core::v1::Pod> =
            kube::Api::namespaced(self.client.clone(), namespace);
        let params = AttachParams::interactive_tty().container(container);
        let mut process = pods
            .exec(pod, crate::session::SHELL, &params)
            .await
            .with_context(|| format!("opening a shell in {pod}/{container}"))?;
        let input = process.stdin().context("no stdin")?;
        let output = process.stdout().context("no stdout")?;
        let mut sizes = process.terminal_size().context("no terminal")?;
        let (resize, mut asked) = tokio::sync::mpsc::unbounded_channel::<(u16, u16)>();
        tokio::spawn(async move {
            while let Some((width, height)) = asked.recv().await {
                if sizes.send(TerminalSize { width, height }).await.is_err() {
                    break;
                }
            }
        });
        let done = async move { process.join().await.map_err(anyhow::Error::from) }.boxed();
        Ok(crate::Session { input: Box::pin(input), output: Box::pin(output), resize, done })
    }

    async fn selector(&self, object: &ObjectRef) -> Result<Option<String>> {
        Ok(selector_of(&self.get(object).await?))
    }

    async fn ports(&self, namespace: &str, pod: &str) -> Result<Vec<u16>> {
        let pods: kube::Api<k8s_openapi::api::core::v1::Pod> =
            kube::Api::namespaced(self.client.clone(), namespace);
        let pod = pods.get(pod).await.with_context(|| format!("getting {pod}"))?;
        let containers = pod.spec.map(|s| s.containers).unwrap_or_default();
        Ok(containers
            .iter()
            .flat_map(|c| c.ports.iter().flatten())
            .filter_map(|p| u16::try_from(p.container_port).ok())
            .collect())
    }

    async fn browse_pod(&self, namespace: &str, pvc: &str) -> Result<(String, bool)> {
        use k8s_openapi::api::core::v1::Pod;
        let pods: kube::Api<Pod> = kube::Api::namespaced(self.client.clone(), namespace);
        // A ReadWriteOnce claim can only be mounted on the node using it.
        let node = pods
            .list(&kube::api::ListParams::default().fields("status.phase=Running"))
            .await?
            .items
            .into_iter()
            .find(|p| {
                let volumes = p.spec.as_ref().and_then(|s| s.volumes.as_ref());
                volumes.into_iter().flatten().any(|v| {
                    v.persistent_volume_claim.as_ref().is_some_and(|c| c.claim_name == pvc)
                })
            })
            .and_then(|p| p.spec?.node_name);
        let stamp = k8s_openapi::jiff::Timestamp::now().strftime("%H%M%S").to_string();
        let pod = |strict| -> Result<Pod> {
            let spec = browse_pod_spec(pvc, &stamp, node.as_deref(), strict);
            Ok(serde_json::from_value(spec)?)
        };
        let params = kube::api::PostParams::default();
        // As root, to read every file; where that is refused, as nobody.
        let (created, strict) = match pods.create(&params, &pod(false)?).await {
            Err(kube::Error::Api(status)) if refused_by_policy(&status.message) => {
                tracing::info!("the helper pod is refused as root: {}", status.message);
                (pods.create(&params, &pod(true)?).await, true)
            }
            created => (created, false),
        };
        let name = pod(strict)?.metadata.name.unwrap_or_default();
        created.with_context(|| format!("creating helper pod {name}"))?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(60);
        let why = loop {
            let pod = pods.get(&name).await?;
            let status = pod.status.unwrap_or_default();
            if status.phase.as_deref() == Some("Running") {
                return Ok((name, strict));
            }
            let waiting = status
                .container_statuses
                .into_iter()
                .flatten()
                .find_map(|c| c.state?.waiting)
                .map(|w| {
                    format!("{}: {}", w.reason.unwrap_or_default(), w.message.unwrap_or_default())
                });
            if let Some(w) = &waiting
                && (w.starts_with("ErrImagePull") || w.starts_with("ImagePullBackOff"))
            {
                break w.clone();
            }
            if tokio::time::Instant::now() > deadline {
                let condition = status
                    .conditions
                    .into_iter()
                    .flatten()
                    .find_map(|c| c.message)
                    .unwrap_or_else(|| "not running after 60s".into());
                break waiting.unwrap_or(condition);
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        };
        let _ = pods.delete(&name, &kube::api::DeleteParams::default().grace_period(0)).await;
        anyhow::bail!("helper pod {name}: {why}")
    }

    async fn service_ports(&self, namespace: &str, service: &str) -> Result<Vec<u16>> {
        let svc = self.get_service(namespace, service).await?;
        Ok(svc["spec"]["ports"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|p| u16::try_from(p["port"].as_u64()?).ok())
            .collect())
    }

    async fn connect_service(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
    ) -> Result<Box<dyn crate::Duplex>> {
        use k8s_openapi::api::core::v1::Pod;
        let svc = self.get_service(namespace, service).await?;
        let selector = selector_of(&svc).with_context(|| format!("{service} selects no pods"))?;
        let pods: kube::Api<Pod> = kube::Api::namespaced(self.client.clone(), namespace);
        let list = pods.list(&kube::api::ListParams::default().labels(&selector)).await?;
        let pod = list
            .items
            .iter()
            .find(|p| p.status.as_ref().and_then(|s| s.phase.as_deref()) == Some("Running"))
            .with_context(|| format!("no running pod behind {service}"))?;
        let pod_json = serde_json::to_value(pod)?;
        let target = service_target_port(&svc, &pod_json, port)
            .with_context(|| format!("{service} has no port {port}"))?;
        let name = pod.metadata.name.clone().unwrap_or_default();
        self.connect(namespace, &name, target).await
    }

    async fn connect(
        &self,
        namespace: &str,
        pod: &str,
        port: u16,
    ) -> Result<Box<dyn crate::Duplex>> {
        let pods: kube::Api<k8s_openapi::api::core::v1::Pod> =
            kube::Api::namespaced(self.client.clone(), namespace);
        let mut forwarder = pods
            .portforward(pod, &[port])
            .await
            .with_context(|| format!("forwarding to {pod}:{port}"))?;
        let stream = forwarder.take_stream(port).context("no stream for the port")?;
        let errors = forwarder.take_error(port);
        tokio::spawn(async move {
            if let Some(errors) = errors
                && let Some(e) = errors.await
            {
                tracing::warn!("port-forward: {e}");
            }
            let _ = forwarder.join().await;
        });
        Ok(Box::new(stream))
    }

    async fn trigger(&self, cronjob: &ObjectRef) -> Result<String> {
        let source = self.get(cronjob).await?;
        let stamp = k8s_openapi::jiff::Timestamp::now().strftime("%Y%m%d%H%M%S").to_string();
        let job = job_from_cronjob(&source, &stamp)?;
        let name = job["metadata"]["name"].as_str().unwrap_or_default().to_string();
        let ns = cronjob.namespace.as_deref().context("a cronjob has a namespace")?;
        let request = http::Request::post(format!("/apis/batch/v1/namespaces/{ns}/jobs"))
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&job)?)?;
        let _: serde_json::Value =
            self.client.request(request).await.with_context(|| format!("creating {name}"))?;
        Ok(name)
    }

    async fn rollback_plan(&self, deployment: &ObjectRef) -> Result<Rollback> {
        let deploy = self.get(deployment).await?;
        let sets = self.replica_sets(&deploy).await?;
        rollback_plan(&deploy, &sets)
    }

    async fn helm_rollback_plan(
        &self,
        namespace: &str,
        name: &str,
        revision: i64,
    ) -> Result<HelmRollback> {
        self.with_helm(|helm, server| helm.ready(server).map(|_| ())).await?;
        let all = self.helm_history(namespace, name).await?;
        let find = |r: Option<&HelmRelease>| r.cloned().context("the release has no such revision");
        let newest = find(all.iter().max_by_key(|r| r.revision))?;
        let target = find(all.iter().find(|r| r.revision == revision))?;
        let now = self.helm_revision(namespace, name, newest.revision).await?;
        let then = self.helm_revision(namespace, name, revision).await?;
        Ok(HelmRollback {
            newest: newest.revision,
            status: newest.status,
            revision,
            charts: (newest.chart, target.chart),
            changes: helm::changes(&now, &then),
        })
    }

    async fn helm_rollback(&self, namespace: &str, name: &str, plan: &HelmRollback) -> Result<()> {
        // `helm` has a client of its own.
        anyhow::ensure!(self.changes.load(Ordering::SeqCst), changes::READ_ONLY);
        // Listed again: only what was shown is confirmed.
        let all = self.helm_history(namespace, name).await?;
        let newest = all.iter().map(|r| r.revision).max();
        anyhow::ensure!(
            newest == Some(plan.newest),
            "{name} has another newest revision by now: nothing changed"
        );
        let (namespace, name, revision) = (namespace.to_string(), name.to_string(), plan.revision);
        self.with_helm(move |helm, server| {
            let program = helm.ready(server)?;
            let done = helm.rollback(&program, &namespace, &name, revision, HELM_PATIENCE);
            tracing::info!("helm rollback {namespace}/{name} {revision}: ok {}", done.is_ok());
            done
        })
        .await
    }

    async fn rollback(&self, deployment: &ObjectRef, plan: &Rollback) -> Result<()> {
        let mut deploy = self.get(deployment).await?;
        let sets = self.replica_sets(&deploy).await?;
        // Work it out again: another rollout may have landed since.
        let now = rollback_plan(&deploy, &sets)?;
        anyhow::ensure!(
            now.current == plan.current,
            "another rollout landed (revision {}); not rolled back",
            now.current
        );
        let set = sets
            .iter()
            .find(|s| revision(s) == Some(plan.revision))
            .context("the revision is gone")?;
        let mut template = set["spec"]["template"].clone();
        if let Some(labels) = template["metadata"]["labels"].as_object_mut() {
            labels.remove("pod-template-hash");
        }
        deploy["spec"]["template"] = template;
        let kind = self.kind(&deployment.kind)?;
        let uri =
            format!("{}/{}", watch::path(&kind, deployment.namespace.as_deref()), deployment.name);
        // A PUT with the resourceVersion read: refused if it changed meanwhile.
        let request = http::Request::put(uri)
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&deploy)?)?;
        let _: serde_json::Value = self
            .client
            .request(request)
            .await
            .with_context(|| format!("rolling back {}", deployment.name))?;
        Ok(())
    }

    async fn cordon(&self, node: &str, on: bool) -> Result<()> {
        let request = http::Request::patch(format!("/api/v1/nodes/{node}"))
            .header(http::header::CONTENT_TYPE, "application/merge-patch+json")
            .body(serde_json::to_vec(&serde_json::json!({"spec": {"unschedulable": on}}))?)?;
        let _: serde_json::Value =
            self.client.request(request).await.with_context(|| format!("cordoning {node}"))?;
        Ok(())
    }

    async fn drain(&self, node: &str) -> Result<String> {
        use k8s_openapi::api::core::v1::Pod;
        use kube::api::{EvictParams, ListParams};
        self.cordon(node, true).await?;
        let pods: kube::Api<Pod> = kube::Api::all(self.client.clone());
        let on_node =
            pods.list(&ListParams::default().fields(&format!("spec.nodeName={node}"))).await?;
        let (mut evicted, mut deleted, mut failed) = (0, 0, Vec::new());
        for pod in on_node.items {
            let (name, ns) = (
                pod.metadata.name.clone().unwrap_or_default(),
                pod.metadata.namespace.clone().unwrap_or_default(),
            );
            if drain_skips(&pod) {
                continue;
            }
            let api: kube::Api<Pod> = kube::Api::namespaced(self.client.clone(), &ns);
            let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref()).unwrap_or_default();
            let result = if matches!(phase, "Succeeded" | "Failed") {
                api.delete(&name, &Default::default()).await.map(|_| deleted += 1)
            } else {
                api.evict(&name, &EvictParams::default()).await.map(|_| evicted += 1)
            };
            if let Err(e) = result {
                let why = match e {
                    kube::Error::Api(status) => status.message.clone(),
                    other => crate::said(&other.into()),
                };
                failed.push(format!("{ns}/{name}: {why}"));
            }
        }
        if failed.is_empty() {
            Ok(format!("Drained {node}: {evicted} evicted, {deleted} finished deleted"))
        } else {
            anyhow::bail!(
                "{} of the pods on {node} could not go; first: {}",
                failed.len(),
                failed[0]
            )
        }
    }

    async fn scale(&self, object: &ObjectRef, replicas: u32) -> Result<()> {
        let kind = self.kind(&object.kind)?;
        let path = watch::path(&kind, object.namespace.as_deref());
        let uri = format!("{path}/{}/scale", object.name);
        let body = serde_json::to_vec(&serde_json::json!({"spec": {"replicas": replicas}}))?;
        let request = http::Request::patch(uri)
            .header(http::header::CONTENT_TYPE, "application/merge-patch+json")
            .body(body)?;
        let _: serde_json::Value = self
            .client
            .request(request)
            .await
            .with_context(|| format!("scaling {}", object.name))?;
        Ok(())
    }

    async fn delete(&self, object: &ObjectRef, now: bool) -> Result<()> {
        let kind = self.kind(&object.kind)?;
        let uri = format!("{}/{}", watch::path(&kind, object.namespace.as_deref()), object.name);
        let mut options = serde_json::json!({
            "kind": "DeleteOptions",
            "apiVersion": "v1",
            "propagationPolicy": "Background"
        });
        if now {
            options["gracePeriodSeconds"] = 0.into();
        }
        let body = serde_json::to_vec(&options)?;
        let request = http::Request::delete(uri)
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(body)?;
        let _: serde_json::Value = self
            .client
            .request(request)
            .await
            .with_context(|| format!("deleting {}", object.name))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_of_services_and_workloads() {
        let svc = serde_json::json!({"spec": {"selector": {"app": "web", "tier": "front"}}});
        assert_eq!(selector_of(&svc).as_deref(), Some("app=web,tier=front"));
        let deploy = serde_json::json!({"spec": {"selector": {
            "matchLabels": {"app": "web"},
            "matchExpressions": [
                {"key": "env", "operator": "In", "values": ["a", "b"]},
                {"key": "canary", "operator": "DoesNotExist"}
            ]
        }}});
        assert_eq!(selector_of(&deploy).as_deref(), Some("app=web,env in (a,b),!canary"));
        assert_eq!(selector_of(&serde_json::json!({"spec": {}})), None);
    }

    #[test]
    fn a_manual_job_comes_from_the_cronjobs_template() {
        let cj = serde_json::json!({
            "metadata": {"name": "nightly-report", "namespace": "shop", "uid": "cj-1"},
            "spec": {"jobTemplate": {
                "metadata": {"labels": {"app": "report"}},
                "spec": {"template": {"spec": {"containers": [{"name": "r", "image": "busybox"}]}}}
            }}
        });
        let job = job_from_cronjob(&cj, "20261226120000").unwrap();
        assert_eq!(job["metadata"]["name"], "nightly-report-manual-20261226120000");
        assert_eq!(job["metadata"]["annotations"]["cronjob.kubernetes.io/instantiate"], "manual");
        assert_eq!(job["metadata"]["ownerReferences"][0]["uid"], "cj-1");
        assert_eq!(job["spec"]["template"]["spec"]["containers"][0]["image"], "busybox");
        let long = serde_json::json!({"metadata": {"name": "x".repeat(70), "namespace": "a", "uid": "u"}, "spec": {"jobTemplate": {}}});
        assert!(
            job_from_cronjob(&long, "20261226120000").unwrap()["metadata"]["name"]
                .as_str()
                .unwrap()
                .len()
                <= 63
        );
    }

    #[test]
    fn a_cluster_made_again_has_another_address() {
        let config = |port: u16, authority: &str| -> Kubeconfig {
            let text = format!(
                "clusters: [{{name: kind, cluster: {{server: 'https://127.0.0.1:{port}', \
                 certificate-authority-data: {authority}}}}}]\n\
                 contexts: [{{name: kind-dev, context: {{cluster: kind, user: kind}}}}]"
            );
            Kubeconfig::from_yaml(&text).unwrap()
        };
        let at = |port, authority| address_of(&config(port, authority), "kind-dev").unwrap();
        assert_eq!(at(6443, "QUFB"), at(6443, "QUFB"));
        assert_ne!(at(6443, "QUFB"), at(6444, "QUFB"));
        assert_ne!(at(6443, "QUFB"), at(6443, "QkJC"), "the same port by chance");
        // Its context is gone: nothing to go to.
        assert_eq!(address_of(&config(6443, "QUFB"), "other"), None);
    }

    #[test]
    fn a_rollouts_revisions_say_what_each_is_to_it() {
        use serde_json::json;
        let set = |n: i64, hash: &str, pods: i64| {
            json!({"metadata": {"labels": {"rollouts-pod-template-hash": hash},
                                "annotations": {"rollout.argoproj.io/revision": n.to_string()}},
                   "spec": {"replicas": pods, "template": {"spec": {"containers": [{"image": format!("web:{n}")}]}}},
                   "status": {"readyReplicas": pods}})
        };
        let sets = [set(1, "aaa", 0), set(2, "bbb", 2), set(3, "ccc", 1), json!({"metadata": {}})];
        let states = |rollout: serde_json::Value| -> Vec<_> {
            let all = set_revisions(&rollout, &sets);
            all.into_iter().map(|r| (r.revision, r.role.unwrap(), r.current)).collect()
        };
        let canary = json!({"kind": "Rollout", "metadata": {"annotations": {"rollout.argoproj.io/revision": "3"}},
            "spec": {"strategy": {"canary": {}}}, "status": {"stableRS": "bbb", "currentPodHash": "ccc"}});
        let want = |a: &str, b: &str, c: &str| {
            vec![(1, a.to_string(), false), (2, b.to_string(), true), (3, c.to_string(), false)]
        };
        assert_eq!(states(canary), want("old", "stable", "canary"));
        let blue_green = json!({"kind": "Rollout", "spec": {"strategy": {"blueGreen": {}}},
            "status": {"blueGreen": {"activeSelector": "bbb"}, "currentPodHash": "ccc"}});
        assert_eq!(states(blue_green), want("old", "active", "preview"));
        // Made from a Deployment's YAML, it has that one's annotation too,
        // and so has each of its ReplicaSets.
        let mut copied = sets.clone();
        for set in &mut copied[..3] {
            set["metadata"]["annotations"]["deployment.kubernetes.io/revision"] = json!("7");
        }
        let all = set_revisions(&json!({"kind": "Rollout"}), &copied);
        assert_eq!(all.iter().map(|r| r.revision).collect::<Vec<_>>(), [1, 2, 3]);
        let first = &set_revisions(&json!({"kind": "Rollout"}), &sets)[1];
        assert_eq!((first.images.clone(), first.pods), (vec!["web:2".to_string()], Some((2, 2))));
    }

    #[test]
    fn the_helper_pod_runs_as_nobody_only_where_policy_asks_for_it() {
        let pod = browse_pod_spec("data", "120000", None, false);
        assert!(pod["spec"]["securityContext"].is_null(), "root reads every file");
        let pod = browse_pod_spec("data", "120000", Some("node-1"), true);
        assert_eq!(pod["spec"]["securityContext"]["runAsNonRoot"], true);
        assert_eq!(pod["spec"]["securityContext"]["seccompProfile"]["type"], "RuntimeDefault");
        let container = &pod["spec"]["containers"][0]["securityContext"];
        assert_eq!(container["allowPrivilegeEscalation"], false);
        assert_eq!(container["capabilities"]["drop"][0], "ALL");
        assert_eq!(pod["spec"]["volumes"][0]["persistentVolumeClaim"]["readOnly"], true);

        assert!(refused_by_policy(
            "pods \"x\" is forbidden: violates PodSecurity \"restricted:latest\": runAsNonRoot != true"
        ));
        assert!(refused_by_policy(
            "admission webhook \"validate.kyverno.svc\" denied the request: root"
        ));
        // Not allowed at all: another try would be refused as well.
        assert!(!refused_by_policy(
            "pods is forbidden: User \"me\" cannot create resource \"pods\""
        ));
    }

    #[test]
    fn rollback_picks_the_highest_earlier_revision() {
        let rs = |rev: &str, image: &str| {
            serde_json::json!({
                "metadata": {"annotations": {"deployment.kubernetes.io/revision": rev}},
                "spec": {"template": {"spec": {"containers": [{"image": image}]}}}
            })
        };
        let deploy = serde_json::json!({
            "metadata": {"name": "web", "annotations": {"deployment.kubernetes.io/revision": "5"}},
            "spec": {}
        });
        let plan = rollback_plan(&deploy, &[rs("3", "web:1"), rs("4", "web:2"), rs("5", "web:3")])
            .unwrap();
        assert_eq!(plan, Rollback { current: 5, revision: 4, images: vec!["web:2".into()] });
        assert!(rollback_plan(&deploy, &[rs("5", "web:3")]).is_err(), "nothing earlier");
        let mut paused = deploy.clone();
        paused["spec"]["paused"] = true.into();
        assert!(
            rollback_plan(&paused, &[rs("4", "web:2")]).unwrap_err().to_string().contains("paused")
        );
    }

    #[test]
    fn the_browse_pod_mounts_the_claim_read_only() {
        let pod = browse_pod_spec("data-db-0", "120000", Some("node-1"), false);
        assert_eq!(pod["metadata"]["name"], "k9s-rs-browse-data-db-0-120000");
        assert_eq!(pod["spec"]["nodeName"], "node-1");
        assert_eq!(pod["spec"]["volumes"][0]["persistentVolumeClaim"]["readOnly"], true);
        assert_eq!(pod["spec"]["containers"][0]["volumeMounts"][0]["readOnly"], true);
        let long = browse_pod_spec(&"x".repeat(80), "120000", None, false);
        assert!(long["metadata"]["name"].as_str().unwrap().len() <= 63);
        assert!(long["spec"]["nodeName"].is_null());
    }

    #[test]
    fn service_ports_map_to_target_ports_by_number_or_name() {
        let svc = serde_json::json!({"spec": {"ports": [
            {"port": 80, "targetPort": 8080},
            {"port": 443, "targetPort": "https"},
            {"port": 9000}
        ]}});
        let pod = serde_json::json!({"spec": {"containers": [{"ports": [{"name": "https", "containerPort": 8443}]}]}});
        assert_eq!(service_target_port(&svc, &pod, 80), Some(8080));
        assert_eq!(service_target_port(&svc, &pod, 443), Some(8443));
        assert_eq!(service_target_port(&svc, &pod, 9000), Some(9000));
        assert_eq!(service_target_port(&svc, &pod, 1), None);
    }

    #[test]
    fn counts_add_what_the_server_left_out() {
        let list = |v| super::counted(&v);
        let one = serde_json::json!([{"metadata": {"name": "a"}}]);
        assert_eq!(
            list(serde_json::json!({"metadata": {"remainingItemCount": 41}, "items": one})),
            42
        );
        assert_eq!(list(serde_json::json!({"metadata": {}, "items": one})), 1);
        assert_eq!(list(serde_json::json!({"metadata": {}, "items": []})), 0);
    }

    #[test]
    fn the_restart_patch_stamps_the_template() {
        let p = restart_patch("2026-12-26T13:00:00Z");
        assert_eq!(
            p["spec"]["template"]["metadata"]["annotations"]["kubectl.kubernetes.io/restartedAt"],
            "2026-12-26T13:00:00Z"
        );
    }

    /// A server that answers `{}` and keeps the requests it got.
    async fn server() -> (u16, std::sync::Arc<Mutex<Vec<String>>>) {
        use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let got = std::sync::Arc::new(Mutex::new(Vec::new()));
        let seen = got.clone();
        tokio::spawn(async move {
            while let Ok((socket, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut socket = BufReader::new(socket);
                    let (mut first, mut length) = (String::new(), 0);
                    socket.read_line(&mut first).await.unwrap();
                    loop {
                        let mut line = String::new();
                        socket.read_line(&mut line).await.unwrap();
                        if let Some(n) = line.to_lowercase().strip_prefix("content-length:") {
                            length = n.trim().parse().unwrap();
                        }
                        if line.trim().is_empty() {
                            break;
                        }
                    }
                    socket.read_exact(&mut vec![0; length]).await.unwrap();
                    seen.lock().unwrap().push(first.trim_end_matches(" HTTP/1.1\r\n").to_string());
                    let body =
                        r#"{"metadata":{"name":"x","namespace":"shop","uid":"u"},"items":[]}"#;
                    let answer = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = socket.write_all(answer.as_bytes()).await;
                });
            }
        });
        (port, got)
    }

    #[tokio::test]
    async fn nothing_but_reads_leaves_a_read_only_cluster() {
        let (port, got) = server().await;
        let path = std::env::temp_dir().join(format!("k9s-rs-read-only-{}", std::process::id()));
        let config = format!(
            "clusters: [{{name: c, cluster: {{server: 'http://127.0.0.1:{port}'}}}}]\n\
             contexts: [{{name: dev, context: {{cluster: c, user: u}}}}]\n\
             users: [{{name: u, user: {{}}}}]\n"
        );
        std::fs::write(&path, config).unwrap();
        let c = KubeCluster::connect(Some("dev"), Some(&path)).await.unwrap();
        let _ = std::fs::remove_file(&path);
        *c.registry.write().unwrap() = Registry::new(crate::fake::builtin_kinds());
        let object = |kind: &str| ObjectRef {
            kind: kind.into(),
            namespace: Some("shop".into()),
            name: "web".into(),
        };
        let (pod, deploy) = (object("pods"), object("deployments.apps"));
        let changes = || {
            let got = std::mem::take(&mut *got.lock().unwrap());
            got.into_iter().filter(|r| !r.starts_with("GET ")).collect::<Vec<_>>()
        };
        let refused = |what: &str, e: Option<anyhow::Error>| {
            let e = crate::said(&e.unwrap_or_else(|| panic!("{what} went through")));
            assert!(e.contains(changes::READ_ONLY), "{what}: {e}");
            assert!(!e.contains("ServiceError"), "{what}: {e}");
        };
        let yaml = "apiVersion: v1\nkind: Pod\nmetadata: {name: web, namespace: shop}\n";
        let plan = Rollback { current: 2, revision: 1, images: vec![] };
        let helm = HelmRollback {
            newest: 2,
            status: "deployed".into(),
            revision: 1,
            charts: Default::default(),
            changes: vec![],
        };

        // From the start, and while another context is the one allowed.
        for other in [false, true] {
            if other {
                c.allow_changes("prod", true);
            }
            refused("delete", c.delete(&pod, false).await.err());
            refused("kill", c.delete(&pod, true).await.err());
            refused("cordon", c.cordon("node-1", true).await.err());
            refused("drain", c.drain("node-1").await.err());
            refused("scale", c.scale(&deploy, 3).await.err());
            refused("restart", c.restart(&deploy).await.err());
            refused("replace", c.replace(&pod, yaml).await.err());
            refused("browse", c.browse_pod("shop", "data").await.err());
            refused("shell", c.shell("shop", "web", "app").await.err());
            refused("helm", c.helm_rollback("shop", "web", &helm).await.err());
            // These read first, and what they get here may not suit them.
            let _ = c.rollback(&deploy, &plan).await;
            let _ = c.trigger(&object("cronjobs.batch")).await;
            assert_eq!(changes(), Vec::<String>::new());
            c.get(&pod).await.expect("reads work");
        }

        c.allow_changes("dev", true);
        c.delete(&pod, false).await.unwrap();
        assert_eq!(changes(), ["DELETE /api/v1/namespaces/shop/pods/web"]);
        // Switched to another: what was confirmed here goes on.
        c.allow_changes("prod", false);
        c.delete(&pod, false).await.unwrap();
        assert_eq!(changes().len(), 1);
        c.allow_changes("dev", false);
        refused("delete", c.delete(&pod, false).await.err());
        assert_eq!(changes(), Vec::<String>::new());
    }
}
