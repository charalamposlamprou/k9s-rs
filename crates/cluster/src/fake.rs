//! An in-memory cluster for tests and snapshots. Tables and logs are set up
//! front; tests push further watch and log events while streams are open.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;

use model::feed::{
    Access, AccessCheck, AppResources, ArgoDeploy, ArgoOp, ClusterInfo, Explained, HelmDoc,
    HelmRelease, HelmRollback, LogEvent, LogPod, LogRequest, ManagedBy, Metric, MetricsOf,
    NodeShare, ObjectRef, Revision, Rollback, Scope, Usage, WatchEvent, XrayNode,
};
use model::kinds::KindInfo;
use model::table::Row;

use crate::Cluster;

#[derive(Clone, Default)]
pub struct FakeCluster {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    info: ClusterInfo,
    /// The context changes were last allowed in.
    changes: Option<String>,
    kinds: Vec<KindInfo>,
    /// By qualified kind name.
    tables: HashMap<String, (Vec<String>, Vec<Row>)>,
    watchers: HashMap<String, broadcast::Sender<WatchEvent>>,
    texts: HashMap<ObjectRef, String>,
    yamls: HashMap<ObjectRef, String>,
    containers: HashMap<(String, String), Vec<String>>,
    /// By (namespace, pod, container).
    logs: HashMap<(String, String, String), Vec<String>>,
    log_senders: HashMap<(String, String, String), broadcast::Sender<LogEvent>>,
    /// The server the kubeconfig names by now, when that is another one.
    moved: Option<String>,
    /// A workload's pods for its logs, and who follows them.
    log_pods: HashMap<ObjectRef, Vec<LogPod>>,
    log_pods_senders: HashMap<ObjectRef, broadcast::Sender<Vec<LogPod>>>,
    usage: Option<Usage>,
    watch_calls: Vec<(String, Scope)>,
    deleted: Vec<ObjectRef>,
    /// Deleted with no grace period.
    killed: Vec<ObjectRef>,
    scaled: Vec<(ObjectRef, u32)>,
    restarted: Vec<ObjectRef>,
    /// Node and CronJob actions, in order.
    node_calls: Vec<String>,
    /// What Helm and Xray reads return instead of the fixed answers, and
    /// how many there were.
    helm: Option<Result<Vec<HelmRelease>, String>>,
    xray: Option<Result<Vec<XrayNode>, String>>,
    reads: usize,
    /// Names whose delete fails, to test errors.
    undeletable: Vec<String>,
}

impl FakeCluster {
    pub fn new() -> Self {
        Self::default()
    }

    /// The context changes were last allowed in.
    pub fn changes(&self) -> Option<String> {
        self.state.lock().unwrap().changes.clone()
    }

    fn with(self, f: impl FnOnce(&mut State)) -> Self {
        f(&mut self.state.lock().unwrap());
        self
    }

    /// The pods a workload's logs come from, now and for who follows them.
    pub fn set_log_pods(&self, object: ObjectRef, pods: Vec<LogPod>) {
        let mut s = self.state.lock().unwrap();
        if let Some(tx) = s.log_pods_senders.get(&object) {
            let _ = tx.send(pods.clone());
        }
        s.log_pods.insert(object, pods);
    }

    /// The kubeconfig names another server for the context by now.
    pub fn set_moved(&self, server: Option<&str>) {
        self.state.lock().unwrap().moved = server.map(String::from);
    }

    pub fn with_info(self, info: ClusterInfo) -> Self {
        self.with(|s| s.info = info)
    }

    pub fn with_kinds(self, kinds: Vec<KindInfo>) -> Self {
        self.with(|s| s.kinds = kinds)
    }

    pub fn with_table(self, kind: &str, columns: &[&str], rows: Vec<Row>) -> Self {
        let columns = columns.iter().map(|c| c.to_string()).collect();
        self.with(|s| {
            s.tables.insert(kind.to_string(), (columns, rows));
        })
    }

    pub fn with_describe(self, object: ObjectRef, text: &str) -> Self {
        self.with(|s| {
            s.texts.insert(object, text.to_string());
        })
    }

    pub fn with_yaml(self, object: ObjectRef, text: &str) -> Self {
        self.with(|s| {
            s.yamls.insert(object, text.to_string());
        })
    }

    pub fn with_containers(self, namespace: &str, pod: &str, containers: &[&str]) -> Self {
        let list = containers.iter().map(|c| c.to_string()).collect();
        self.with(|s| {
            s.containers.insert((namespace.into(), pod.into()), list);
        })
    }

    pub fn with_logs(self, namespace: &str, pod: &str, container: &str, lines: &[&str]) -> Self {
        let lines = lines.iter().map(|l| l.to_string()).collect();
        self.with(|s| {
            s.logs.insert((namespace.into(), pod.into(), container.into()), lines);
        })
    }

    pub fn with_usage(self, usage: Usage) -> Self {
        self.with(|s| s.usage = Some(usage))
    }

    /// What Helm reads return from now on.
    pub fn set_helm(&self, answer: Result<Vec<HelmRelease>, String>) {
        self.state.lock().unwrap().helm = Some(answer);
    }

    /// What Xray reads return from now on.
    pub fn set_xray(&self, answer: Result<Vec<XrayNode>, String>) {
        self.state.lock().unwrap().xray = Some(answer);
    }

    /// Helm and Xray reads so far.
    pub fn reads(&self) -> usize {
        self.state.lock().unwrap().reads
    }

    /// Sends `event` to every open watch on `kind`.
    pub fn push(&self, kind: &str, event: WatchEvent) {
        if let Some(tx) = self.state.lock().unwrap().watchers.get(kind) {
            let _ = tx.send(event);
        }
    }

    /// Sends `event` to open log streams of a container.
    pub fn push_log(&self, namespace: &str, pod: &str, container: &str, event: LogEvent) {
        let key = (namespace.to_string(), pod.to_string(), container.to_string());
        if let Some(tx) = self.state.lock().unwrap().log_senders.get(&key) {
            let _ = tx.send(event);
        }
    }

    /// Objects deleted so far.
    pub fn deleted(&self) -> Vec<ObjectRef> {
        self.state.lock().unwrap().deleted.clone()
    }

    /// `cordon <node>`, `uncordon <node>`, `drain <node>` and
    /// `trigger <cronjob>`, in order.
    pub fn node_calls(&self) -> Vec<String> {
        self.state.lock().unwrap().node_calls.clone()
    }

    /// Restart calls so far.
    pub fn restarted(&self) -> Vec<ObjectRef> {
        self.state.lock().unwrap().restarted.clone()
    }

    /// Scale calls so far.
    pub fn scaled(&self) -> Vec<(ObjectRef, u32)> {
        self.state.lock().unwrap().scaled.clone()
    }

    /// Objects deleted with no grace period.
    pub fn killed(&self) -> Vec<ObjectRef> {
        self.state.lock().unwrap().killed.clone()
    }

    /// Makes deleting `name` fail.
    pub fn with_undeletable(self, name: &str) -> Self {
        self.with(|s| s.undeletable.push(name.to_string()))
    }

    /// Every `watch` call so far, as (kind, scope).
    pub fn watch_calls(&self) -> Vec<(String, Scope)> {
        self.state.lock().unwrap().watch_calls.clone()
    }
}

fn in_namespace(row: &Row, namespace: Option<&str>) -> bool {
    namespace.is_none_or(|ns| row.namespace.as_deref() == Some(ns))
}

#[async_trait]
impl Cluster for FakeCluster {
    fn allow_changes(&self, context: &str, allowed: bool) {
        let mut s = self.state.lock().unwrap();
        if context == s.info.context {
            s.changes = allowed.then(|| context.to_string());
        }
    }

    async fn info(&self) -> Result<ClusterInfo> {
        // Gone from where it was.
        if self.moved().is_some() {
            return Err(anyhow!("connection refused"));
        }
        Ok(self.state.lock().unwrap().info.clone())
    }

    fn moved(&self) -> Option<String> {
        self.state.lock().unwrap().moved.clone()
    }

    async fn discover(&self) -> Result<Vec<KindInfo>> {
        Ok(self.state.lock().unwrap().kinds.clone())
    }

    fn watch(&self, kind: &KindInfo, scope: &Scope) -> BoxStream<'static, WatchEvent> {
        let key = kind.qualified();
        let namespace = scope.namespace.as_deref();
        let mut s = self.state.lock().unwrap();
        s.watch_calls.push((key.clone(), scope.clone()));
        let (columns, rows) = s.tables.get(&key).cloned().unwrap_or_default();
        let rx = s.watchers.entry(key).or_insert_with(|| broadcast::channel(256).0).subscribe();
        let ns = namespace.map(String::from);
        let rows = rows
            .into_iter()
            .filter(|r| in_namespace(r, ns.as_deref()) && matches_fields(r, scope))
            .collect();
        let first = stream::iter([WatchEvent::Columns(columns), WatchEvent::Replace(rows)]);
        let rest = BroadcastStream::new(rx).filter_map(move |e| {
            let ns = ns.clone();
            async move {
                match e.ok()? {
                    WatchEvent::Replace(rows) => Some(WatchEvent::Replace(
                        rows.into_iter().filter(|r| in_namespace(r, ns.as_deref())).collect(),
                    )),
                    WatchEvent::Changes { upserts, deletes } => Some(WatchEvent::Changes {
                        upserts: upserts
                            .into_iter()
                            .filter(|r| in_namespace(r, ns.as_deref()))
                            .collect(),
                        deletes,
                    }),
                    other => Some(other),
                }
            }
        });
        first.chain(rest).boxed()
    }

    async fn count(&self, kind: &KindInfo, namespace: Option<&str>) -> Result<usize> {
        let s = self.state.lock().unwrap();
        let key = kind.qualified();
        let (_, rows) = s.tables.get(&key).ok_or_else(|| anyhow!("no {key}"))?;
        let here = |r: &&Row| {
            !kind.namespaced || namespace.is_none_or(|ns| r.namespace.as_deref() == Some(ns))
        };
        Ok(rows.iter().filter(here).count())
    }

    async fn describe(&self, object: &ObjectRef, decode: bool) -> Result<String> {
        let s = self.state.lock().unwrap();
        let text = s.texts.get(object).ok_or_else(|| anyhow!("{} not found", object.name))?;
        Ok(if decode { text.replace("7 bytes", "hunter2") } else { text.clone() })
    }

    async fn yaml(&self, object: &ObjectRef, decode: bool) -> Result<String> {
        let s = self.state.lock().unwrap();
        let text = s.yamls.get(object).ok_or_else(|| anyhow!("{} not found", object.name))?;
        Ok(if decode { text.replace("••••", "hunter2") } else { text.clone() })
    }

    /// The demo's `web` deployment belongs to shop-web, with self-heal.
    async fn managed_by(&self, object: &ObjectRef) -> Option<ManagedBy> {
        (object.kind.starts_with("deployments") && object.name == "web")
            .then(|| ManagedBy { app: "shop-web".into(), self_heal: true })
    }

    async fn argo_op(&self, object: &ObjectRef, op: ArgoOp) -> Result<String> {
        self.state.lock().unwrap().node_calls.push(format!("{op:?} {}", object.name));
        Ok(format!("{op:?} {}", object.name))
    }

    /// The image changed by hand.
    async fn drift(&self, _app: &ObjectRef, resource: &ObjectRef) -> Result<Vec<String>> {
        Ok(vec![
            format!("drift: {} · 1 field changed outside git", resource.name),
            String::new(),
            "spec.template.spec.containers[name=web].image".into(),
            "-  web:1      (what Argo CD applied)".into(),
            "+  nginx:1.27      (live now)".into(),
        ])
    }

    /// Three deploys, the newest synced; the middle one re-synced the oldest.
    async fn app_history(&self, _app: &ObjectRef) -> Result<Vec<ArgoDeploy>> {
        let d = |id: i64, rev: &str, by: &str, synced: bool| ArgoDeploy {
            id,
            revisions: vec![rev.into()],
            deployed: Some(1_700_000_000 + id * 3600),
            by: by.into(),
            took: Some(12),
            source: "apps/web @ main".into(),
            repo: "https://github.com/example/shop-config.git".into(),
            chart: false,
            synced,
        };
        Ok(vec![
            d(3, "75e500a1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7", "admin", true),
            d(2, "3b2c1d0e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c", "automated", false),
            d(1, "3b2c1d0e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c", "automated", false),
        ])
    }

    /// Two resources, one of them missing, and a Rollout.
    async fn app_resources(&self, _app: &ObjectRef) -> Result<AppResources> {
        use model::feed::AppResource;
        let r = |group: &str, kind: &str, name: &str, sync: &str, health: &str, message: &str| {
            AppResource {
                group: group.into(),
                kind: kind.into(),
                namespace: Some("shop".into()),
                name: name.into(),
                sync: sync.into(),
                health: health.into(),
                message: message.into(),
            }
        };
        Ok(AppResources {
            resources: vec![
                r("apps", "Deployment", "web", "Synced", "Healthy", ""),
                r("", "ConfigMap", "cart-settings", "OutOfSync", "Missing", ""),
                r(
                    "argoproj.io",
                    "Rollout",
                    "checkout-canary",
                    "Synced",
                    "Suspended",
                    "canary step 1/4 · 20% · CanaryPauseStep",
                ),
            ],
            remote: None,
        })
    }

    /// Anything but deleting is allowed.
    async fn can_i(&self, checks: &[AccessCheck]) -> Vec<Access> {
        checks
            .iter()
            .map(|c| match c.verb.as_str() {
                "delete" => {
                    Access { allowed: Some(false), reason: "no RBAC rule allows it".into() }
                }
                _ => Access {
                    allowed: Some(true),
                    reason: "RBAC: allowed by ClusterRoleBinding \"dev\"".into(),
                },
            })
            .collect()
    }

    /// One release, `web`, at revision 3 of 3.
    async fn helm_releases(&self, namespace: Option<&str>) -> Result<Vec<HelmRelease>> {
        Ok(self
            .helm_history(namespace.unwrap_or("shop"), "web")
            .await?
            .into_iter()
            .take(1)
            .collect())
    }

    async fn helm_history(&self, namespace: &str, name: &str) -> Result<Vec<HelmRelease>> {
        {
            let mut s = self.state.lock().unwrap();
            s.reads += 1;
            if let Some(answer) = s.helm.clone() {
                return answer.map_err(|e| anyhow!(e));
            }
        }
        let r = |revision: i64, status: &str| HelmRelease {
            name: name.into(),
            namespace: namespace.into(),
            revision,
            status: status.into(),
            chart: format!("web-1.{revision}.0"),
            app_version: "2.0".into(),
            updated: Some(1_700_000_000 + revision * 3600),
            description: if revision == 1 {
                "Install complete".into()
            } else {
                "Upgrade complete".into()
            },
        };
        Ok(vec![r(3, "deployed"), r(2, "superseded"), r(1, "superseded")])
    }

    async fn helm_doc(
        &self,
        _namespace: &str,
        name: &str,
        revision: i64,
        doc: HelmDoc,
        reveal: bool,
    ) -> Result<String> {
        let password = if reveal { "hunter2" } else { "••••" };
        Ok(match doc {
            HelmDoc::Manifest => format!("---\nkind: Service\nmetadata:\n  name: {name}"),
            HelmDoc::Notes => "(no notes)".into(),
            HelmDoc::Compare { from } => format!(
                "compare: {name} rev {from} → {revision}\n\nValues (user)\n  - db.password: {password}\n  + db.password: {password}"
            ),
            HelmDoc::Values { computed: false } => {
                format!("db:\n  password: {password}\nrevision: {revision}")
            }
            HelmDoc::Values { computed: true } => {
                format!("db:\n  host: db\n  password: {password}\nrevision: {revision}")
            }
        })
    }

    /// A small fixed tree under whatever was asked for.
    async fn xray(
        &self,
        kind: &str,
        namespace: Option<&str>,
        name: Option<&str>,
    ) -> Result<Vec<XrayNode>> {
        use model::health::Health;
        {
            let mut s = self.state.lock().unwrap();
            s.reads += 1;
            if let Some(answer) = s.xray.clone() {
                return answer.map_err(|e| anyhow!(e));
            }
        }
        let ns = namespace.map(String::from);
        let n = |depth, kind: &str, name: &str, info: &str, health, how: Option<&str>| XrayNode {
            depth,
            kind: kind.into(),
            name: name.into(),
            namespace: ns.clone(),
            info: info.into(),
            health,
            how: how.map(String::from),
            group: None,
            remote: None,
        };
        let root = kind.split('.').next().unwrap_or_default();
        Ok(vec![
            n(0, root, name.unwrap_or("api"), "1/2", Health::Warn, None),
            n(1, "Pod", "api-1", "0/1 CrashLoopBackOff", Health::Error, None),
            n(2, "Container", "app", "CrashLoopBackOff", Health::Error, None),
            n(3, "Secret", "db-creds", "", Health::Ok, Some("env")),
            n(1, "Pod", "api-2", "1/1 Running", Health::Ok, None),
        ])
    }

    /// Three revisions; the newest runs.
    async fn history(&self, workload: &ObjectRef) -> Result<Vec<Revision>> {
        let rollout = workload.kind.starts_with("rollouts");
        let r = |revision: i64, images: &[&str], current: bool| Revision {
            revision,
            created: Some(1_700_000_000 + revision * 3600),
            images: images.iter().map(|s| s.to_string()).collect(),
            pods: Some(if current { (2, 2) } else { (0, 0) }),
            current,
            role: rollout.then(|| if current { "stable" } else { "old" }.to_string()),
        };
        Ok(vec![
            r(10, &["web:1.2", "sidecar:3"], true),
            r(9, &["web:1.1", "sidecar:3"], false),
            r(8, &["web:1.0"], false),
        ])
    }

    /// A fixed report: one finding on any object.
    async fn explain(&self, object: &ObjectRef) -> Result<Explained> {
        let lines = [
            format!(
                "explain {}/{} · 1 finding",
                object.kind.split('.').next().unwrap_or(""),
                object.name
            ),
            format!("{} is CrashLoopBackOff on node node-1, 0/1 ready", object.name),
            String::new(),
            "Containers (1)".into(),
            "  ✗ container app is crash looping: Error, exit code 1, 7 restarts".into(),
        ];
        Ok(Explained { findings: 1, lines: lines.to_vec() })
    }

    async fn edit_source(&self, object: &ObjectRef) -> Result<String> {
        let s = self.state.lock().unwrap();
        s.yamls.get(object).cloned().ok_or_else(|| anyhow!("{} not found", object.name))
    }

    /// Takes any YAML with `replicas: 0` as a refusal, to test errors.
    async fn replace(&self, object: &ObjectRef, yaml: &str) -> Result<()> {
        if yaml.contains("replicas: 0") {
            return Err(anyhow!("admission webhook denied: replicas must be at least 1"));
        }
        let mut s = self.state.lock().unwrap();
        s.yamls.insert(object.clone(), yaml.to_string());
        s.node_calls.push(format!("replace {}", object.name));
        Ok(())
    }

    async fn containers(&self, namespace: &str, pod: &str) -> Result<Vec<String>> {
        let s = self.state.lock().unwrap();
        Ok(s.containers.get(&(namespace.into(), pod.into())).cloned().unwrap_or_default())
    }

    fn logs(&self, request: LogRequest) -> BoxStream<'static, LogEvent> {
        let mut s = self.state.lock().unwrap();
        let container = request.container.clone().unwrap_or_default();
        let key = (request.namespace.clone(), request.pod.clone(), container);
        let mut lines = s.logs.get(&key).cloned().unwrap_or_default();
        if let Some(tail) = request.tail {
            let skip = lines.len().saturating_sub(tail.max(0) as usize);
            lines.drain(..skip);
        }
        let first = stream::iter([LogEvent::Lines(lines)]);
        if !request.follow {
            return first.chain(stream::iter([LogEvent::Ended])).boxed();
        }
        let rx = s.log_senders.entry(key).or_insert_with(|| broadcast::channel(256).0).subscribe();
        first.chain(BroadcastStream::new(rx).filter_map(|e| async move { e.ok() })).boxed()
    }

    fn log_pods(&self, object: &ObjectRef) -> BoxStream<'static, Result<Vec<LogPod>, String>> {
        let mut s = self.state.lock().unwrap();
        let first = s.log_pods.get(object).cloned().unwrap_or_default();
        let sender = s.log_pods_senders.entry(object.clone());
        let rx = sender.or_insert_with(|| broadcast::channel(16).0).subscribe();
        let later = BroadcastStream::new(rx).filter_map(|p| async move { p.ok() });
        stream::iter([first]).chain(later).map(Ok).boxed()
    }

    async fn usage(&self) -> Result<Option<Usage>> {
        Ok(self.state.lock().unwrap().usage.clone())
    }

    /// With usage set, every pod and node uses 100m and 64Mi, the web pods
    /// twice that.
    async fn metrics(&self, of: MetricsOf, namespace: Option<&str>) -> Result<Option<Vec<Metric>>> {
        let s = self.state.lock().unwrap();
        if s.usage.is_none() {
            return Ok(None);
        }
        let table = match of {
            MetricsOf::Pods => "pods",
            MetricsOf::Nodes => "nodes",
        };
        let rows = s.tables.get(table).map(|(_, rows)| rows.clone()).unwrap_or_default();
        Ok(Some(
            rows.iter()
                .filter(|r| in_namespace(r, namespace))
                .map(|r| {
                    let scale = if r.name.starts_with("web-") { 2 } else { 1 };
                    Metric {
                        namespace: r.namespace.clone(),
                        name: r.name.clone(),
                        cpu_millis: 100 * scale,
                        mem_bytes: 64 * 1024 * 1024 * scale,
                    }
                })
                .collect(),
        ))
    }

    async fn trigger(&self, cronjob: &ObjectRef) -> Result<String> {
        let job = format!("{}-manual-1", cronjob.name);
        self.state.lock().unwrap().node_calls.push(format!("trigger {}", cronjob.name));
        Ok(job)
    }

    /// Every deployment is at revision 3 and rolls back to 2, `web:1.0`.
    async fn rollback_plan(&self, _deployment: &ObjectRef) -> Result<Rollback> {
        Ok(Rollback { current: 3, revision: 2, images: vec!["web:1.0".into()] })
    }

    async fn helm_rollback_plan(
        &self,
        _namespace: &str,
        _name: &str,
        revision: i64,
    ) -> Result<HelmRollback> {
        Ok(HelmRollback {
            newest: 3,
            status: "deployed".into(),
            revision,
            charts: ("web-1.3.0".into(), format!("web-1.{revision}.0")),
            changes: vec!["2 values change".into(), "1 object changes: Service web".into()],
        })
    }

    async fn helm_rollback(&self, namespace: &str, name: &str, plan: &HelmRollback) -> Result<()> {
        let call = format!("helm rollback {namespace}/{name} to {}", plan.revision);
        self.state.lock().unwrap().node_calls.push(call);
        Ok(())
    }

    async fn rollback(&self, deployment: &ObjectRef, plan: &Rollback) -> Result<()> {
        let call = format!("rollback {} to {}", deployment.name, plan.revision);
        self.state.lock().unwrap().node_calls.push(call);
        Ok(())
    }

    async fn cordon(&self, node: &str, on: bool) -> Result<()> {
        let call = format!("{} {node}", if on { "cordon" } else { "uncordon" });
        self.state.lock().unwrap().node_calls.push(call);
        Ok(())
    }

    async fn drain(&self, node: &str) -> Result<String> {
        self.state.lock().unwrap().node_calls.push(format!("drain {node}"));
        Ok(format!("Drained {node}: 3 evicted, 0 finished deleted"))
    }

    async fn restart(&self, object: &ObjectRef) -> Result<()> {
        self.state.lock().unwrap().restarted.push(object.clone());
        Ok(())
    }

    /// A pretend shell: it says where it is, echoes what it is sent, and
    /// ends on `exit`.
    async fn shell(&self, namespace: &str, pod: &str, container: &str) -> Result<crate::Session> {
        use futures::FutureExt;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let (ours, theirs) = tokio::io::duplex(4096);
        let (from_user, mut to_user) = tokio::io::split(theirs);
        let banner = format!("fake shell in {namespace}/{pod}:{container}\r\n$ ");
        let done = async move {
            to_user.write_all(banner.as_bytes()).await?;
            let mut lines = BufReader::new(from_user).split(b'\r');
            while let Some(line) = lines.next_segment().await? {
                let line = String::from_utf8_lossy(&line).trim().to_string();
                if line == "exit" {
                    break;
                }
                to_user.write_all(format!("{line}\r\nyou said: {line}\r\n$ ").as_bytes()).await?;
            }
            to_user.shutdown().await?;
            Ok(())
        };
        let (output, input) = tokio::io::split(ours);
        let (resize, _) = tokio::sync::mpsc::unbounded_channel();
        Ok(crate::Session {
            input: Box::pin(input),
            output: Box::pin(output),
            resize,
            done: tokio::spawn(done).map(|r| r.unwrap_or_else(|e| Err(e.into()))).boxed(),
        })
    }

    /// Workloads and services select `app=<name>`.
    async fn selector(&self, object: &ObjectRef) -> Result<Option<String>> {
        Ok(Some(format!("app={}", object.name)))
    }

    async fn ports(&self, _namespace: &str, pod: &str) -> Result<Vec<u16>> {
        Ok(if pod.starts_with("web") { vec![80] } else { vec![] })
    }

    async fn browse_pod(&self, _namespace: &str, pvc: &str) -> Result<(String, bool)> {
        self.state.lock().unwrap().node_calls.push(format!("browse {pvc}"));
        Ok((format!("k9s-rs-browse-{pvc}"), false))
    }

    async fn service_ports(&self, _namespace: &str, _service: &str) -> Result<Vec<u16>> {
        Ok(vec![80])
    }

    async fn connect_service(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
    ) -> Result<Box<dyn crate::Duplex>> {
        self.connect(namespace, service, port).await
    }

    /// An echo server: what is written comes back.
    async fn connect(
        &self,
        _namespace: &str,
        _pod: &str,
        _port: u16,
    ) -> Result<Box<dyn crate::Duplex>> {
        let (ours, theirs) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let (mut read, mut write) = tokio::io::split(theirs);
            let _ = tokio::io::copy(&mut read, &mut write).await;
        });
        Ok(Box::new(ours))
    }

    async fn scale(&self, object: &ObjectRef, replicas: u32) -> Result<()> {
        self.state.lock().unwrap().scaled.push((object.clone(), replicas));
        Ok(())
    }

    /// Removes the row and tells open watches, like the server would.
    async fn delete(&self, object: &ObjectRef, now: bool) -> Result<()> {
        let uid = {
            let mut s = self.state.lock().unwrap();
            if s.undeletable.contains(&object.name) {
                return Err(anyhow!("forbidden: cannot delete {}", object.name));
            }
            s.deleted.push(object.clone());
            if now {
                s.killed.push(object.clone());
            }
            let Some((_, rows)) = s.tables.get_mut(&object.kind) else { return Ok(()) };
            let i =
                rows.iter().position(|r| r.name == object.name && r.namespace == object.namespace);
            i.map(|i| rows.remove(i).uid)
        };
        if let Some(uid) = uid {
            self.push(&object.kind, WatchEvent::Changes { upserts: vec![], deletes: vec![uid] });
        }
        Ok(())
    }
}

/// Kinds of a plain cluster, for tests.
pub fn builtin_kinds() -> Vec<KindInfo> {
    let all = ["get", "list", "watch", "create", "update", "patch", "delete"];
    let k =
        |group: &str, version: &str, kind: &str, plural: &str, short: &[&str], namespaced: bool| {
            KindInfo {
                group: group.into(),
                version: version.into(),
                kind: kind.into(),
                plural: plural.into(),
                short_names: short.iter().map(|s| s.to_string()).collect(),
                namespaced,
                verbs: all.iter().map(|v| v.to_string()).collect(),
                subresources: if matches!(plural, "deployments" | "statefulsets") {
                    vec!["scale".to_string()]
                } else {
                    vec![]
                },
            }
        };
    vec![
        k("", "v1", "Pod", "pods", &["po"], true),
        k("", "v1", "Service", "services", &["svc"], true),
        k("", "v1", "PersistentVolumeClaim", "persistentvolumeclaims", &["pvc"], true),
        k("", "v1", "ConfigMap", "configmaps", &["cm"], true),
        k("", "v1", "Secret", "secrets", &[], true),
        k("", "v1", "Event", "events", &["ev"], true),
        k("", "v1", "Namespace", "namespaces", &["ns"], false),
        k("", "v1", "Node", "nodes", &["no"], false),
        k("apps", "v1", "Deployment", "deployments", &["deploy"], true),
        k("apps", "v1", "StatefulSet", "statefulsets", &["sts"], true),
        k("batch", "v1", "Job", "jobs", &[], true),
        k("batch", "v1", "CronJob", "cronjobs", &["cj"], true),
        k("argoproj.io", "v1alpha1", "Application", "applications", &["app", "apps"], true),
        k("argoproj.io", "v1alpha1", "Rollout", "rollouts", &["ro"], true),
    ]
}

fn event(uid: &str, seen: &str, kind: &str, reason: &str, object: &str, message: &str) -> Row {
    let cells = [seen, kind, reason, object, message].map(String::from).to_vec();
    Row::new(uid, Some("shop".into()), uid, cells)
}

/// The fake's stand-in for field selectors: `involvedObject.name=x` keeps
/// rows whose cells mention `x`; `type=Warning` keeps rows with that cell.
fn matches_fields(row: &Row, scope: &Scope) -> bool {
    let Some(fields) = &scope.fields else { return true };
    fields.split(',').all(|f| match f.split_once('=') {
        Some(("involvedObject.name", name)) => {
            row.cells.iter().any(|c| c.ends_with(&format!("/{name}")))
        }
        Some(("type", kind)) => row.cells.iter().any(|c| c == kind),
        Some(("metadata.name", name)) => row.name == name,
        _ => true,
    })
}

/// A kubeconfig in memory: every context with a cluster of its own.
#[derive(Clone, Default)]
pub struct FakeContexts(pub Arc<Mutex<Vec<model::feed::ListedContext>>>);

impl FakeContexts {
    pub fn new(names: &[&str], pairs: &[&str]) -> Self {
        let of = |name: &&str, pair| model::feed::ListedContext { name: name.to_string(), pair };
        let all = names.iter().map(|n| of(n, false)).chain(pairs.iter().map(|n| of(n, true)));
        FakeContexts(Arc::new(Mutex::new(all.collect())))
    }
}

impl crate::Contexts for FakeContexts {
    fn list(&self) -> Result<Vec<model::feed::ListedContext>> {
        Ok(self.0.lock().unwrap().clone())
    }

    fn removal(&self, name: &str) -> Result<model::feed::Removal> {
        let all = self.0.lock().unwrap();
        let one = all.iter().find(|c| c.name == name).ok_or_else(|| anyhow!("{name} is gone"))?;
        let name = Some(name.to_string());
        Ok(model::feed::Removal {
            context: name.clone().filter(|_| !one.pair),
            cluster: name.clone(),
            user: name.filter(|_| one.pair),
        })
    }

    fn remove(&self, name: &str, _: &model::feed::Removal) -> Result<Vec<std::path::PathBuf>> {
        self.0.lock().unwrap().retain(|c| c.name != name);
        Ok(vec!["/home/me/.kube/config.bak".into()])
    }
}

/// A small shop cluster with healthy and broken pods, used by app tests and
/// view snapshots.
pub fn demo() -> FakeCluster {
    let pod =
        |name: &str, ready: &str, status: &str, restarts: &str, ip: &str, node: &str, age: &str| {
            let cells = [name, ready, status, restarts, ip, node, age].map(String::from).to_vec();
            Row::new(format!("uid-{name}"), Some("shop".into()), name, cells)
        };
    let pods = vec![
        pod("api-7f9c6d-2xk4q", "1/1", "Running", "0", "10.244.0.12", "kind-worker", "3h"),
        pod("api-7f9c6d-9mzpt", "1/1", "Running", "0", "10.244.0.13", "kind-worker2", "3h"),
        pod(
            "cart-5d8b7c-hq2lx",
            "0/1",
            "CrashLoopBackOff",
            "27",
            "10.244.0.21",
            "kind-worker",
            "2h",
        ),
        pod(
            "checkout-6c4f9b-lw8rd",
            "0/1",
            "ImagePullBackOff",
            "0",
            "10.244.0.22",
            "kind-worker2",
            "2h",
        ),
        pod("db-0", "2/2", "Running", "0", "10.244.0.30", "kind-worker", "5h"),
        pod("gateway-84d5c7-p7v2n", "1/1", "Running", "1", "10.244.0.14", "kind-worker2", "3h"),
        pod("migrate-28411-zq9fj", "0/1", "Completed", "0", "10.244.0.40", "kind-worker", "1h"),
        pod("payments-77bd4f-k3m8s", "0/1", "Pending", "0", "<none>", "<none>", "12m"),
        pod("report-28411-x8c2d", "0/1", "Error", "0", "10.244.0.41", "kind-worker2", "1h"),
        pod("search-9c7d5f-m2wq7", "0/1", "OOMKilled", "4", "10.244.0.23", "kind-worker", "40m"),
        pod("web-5f6d8c-7tq9b", "1/1", "Running", "0", "10.244.0.15", "kind-worker", "3h"),
        pod("web-5f6d8c-rx4hn", "1/1", "Running", "0", "10.244.0.16", "kind-worker2", "3h"),
    ];
    let mut dns = pod(
        "coredns-6f6b679f8f-x2v9d",
        "1/1",
        "Running",
        "0",
        "10.244.0.2",
        "kind-control-plane",
        "6h",
    );
    dns.namespace = Some("kube-system".into());
    dns.uid = "uid-coredns".into();
    // One pod with its controller, for jumping to owners.
    let pods: Vec<Row> = pods
        .into_iter()
        .map(|p| {
            let owner =
                p.name.starts_with("web-").then(|| ("Deployment".to_string(), "web".to_string()));
            p.with_owner(owner)
        })
        .collect();
    let mut all_pods = pods;
    all_pods.push(dns);

    let ns = |name: &str| {
        Row::new(
            format!("uid-ns-{name}"),
            None,
            name,
            vec![name.into(), "Active".into(), "6h".into()],
        )
    };
    let deploy = |name: &str, ready: &str| {
        Row::new(
            format!("uid-dp-{name}"),
            Some("shop".into()),
            name,
            vec![name.into(), ready.into(), "2".into(), "2".into(), "3h".into()],
        )
    };
    let secret_ref = ObjectRef {
        kind: "secrets".into(),
        namespace: Some("shop".into()),
        name: "db-creds".into(),
    };
    let web = ObjectRef {
        kind: "pods".into(),
        namespace: Some("shop".into()),
        name: "web-5f6d8c-7tq9b".into(),
    };
    FakeCluster::new()
        .with_info(ClusterInfo {
            context: "kind-dev".into(),
            cluster: "kind-dev".into(),
            user: "kind-dev".into(),
            server_version: "v1.31.0".into(),
        })
        .with_usage(Usage {
            cpu: 12,
            mem: 41,
            busiest_cpu: Some(NodeShare { node: "kind-worker".into(), percent: 31 }),
            busiest_mem: Some(NodeShare { node: "kind-worker2".into(), percent: 58 }),
        })
        .with_kinds(builtin_kinds())
        .with_table("pods", &["NAME", "READY", "STATUS", "RESTARTS", "IP", "NODE", "AGE"], all_pods)
        .with_table("namespaces", &["NAME", "STATUS", "AGE"], vec![ns("default"), ns("kube-system"), ns("shop")])
        .with_table(
            "deployments.apps",
            &["NAME", "READY", "UP-TO-DATE", "AVAILABLE", "AGE"],
            vec![deploy("api", "2/2"), deploy("cart", "0/1"), deploy("web", "2/2")],
        )
        .with_table(
            "secrets",
            &["NAME", "TYPE", "DATA", "AGE"],
            vec![Row::new("uid-secret", Some("shop".into()), "db-creds", vec!["db-creds".into(), "Opaque".into(), "1".into(), "5h".into()])],
        )
        .with_describe(
            web.clone(),
            "Name:               web-5f6d8c-7tq9b\nNamespace:          shop\nNode:               kind-worker/172.18.0.3\nLabels:             app=web, pod-template-hash=5f6d8c\nStatus:             Running\nIP:                 10.244.0.15\n\nContainers:\n  web:\n    Image:          nginx:1.27\n    State:          Running\n    Ready:          True\n    Restart Count:  0\n\nConditions:\n  Type   Status\n  Ready  True\n\nVolumes:\n  <none>\n\nEvents:\n  <none>",
        )
        .with_describe(
            ObjectRef { name: "cart-5d8b7c-hq2lx".into(), ..web.clone() },
            "Name:               cart-5d8b7c-hq2lx\nNamespace:          shop\nStatus:             Running\n\nContainers:\n  cart:\n    Image:          ghcr.io/acme/cart:2.14.0\n    State:          Waiting\n      Reason:       CrashLoopBackOff\n    Last State:     Terminated\n      Reason:       Error\n      Exit Code:    1\n    Ready:          False\n    Restart Count:  14\n    Env:            DB_HOST=db:5432\n                    STRIPE_KEY=<secret stripe/api-key>\n\nConditions:\n  Type          Status\n  PodScheduled  True\n  Ready         False\n\nVolumes:\n  config:  ConfigMap cart-flags\n\nEvents:\n  Type     Reason   Age               Message\n  Warning  BackOff  2m (x58 over 6h)  Back-off restarting failed container cart in pod cart-5d8b7c-hq2lx_shop(f3ddc519-2655-403e-b553)\n  Normal   Pulled   7m (x15 over 6h)  Container image already present",
        )
        .with_yaml(
            web,
            "apiVersion: v1\nkind: Pod\nmetadata:\n  name: web-5f6d8c-7tq9b\n  namespace: shop\nspec:\n  containers:\n  - image: nginx:1.27\n    name: web\nstatus:\n  phase: Running",
        )
        .with_describe(
            secret_ref.clone(),
            "Name:               db-creds\nNamespace:          shop\nType:               Opaque\n\nData:\n  password:  7 bytes\n\nEvents:\n  <none>",
        )
        .with_yaml(secret_ref, "apiVersion: v1\nkind: Secret\nmetadata:\n  name: db-creds\n  namespace: shop\ndata:\n  password: '••••'\ntype: Opaque")
        .with_table(
            "events",
            &["LAST SEEN", "TYPE", "REASON", "OBJECT", "MESSAGE"],
            vec![
                event("ev-1", "2m", "Warning", "BackOff", "pod/cart-5d8b7c-hq2lx", "Back-off restarting failed container"),
                event("ev-2", "30s", "Warning", "Failed", "pod/checkout-6c4f9b-lw8rd", "Failed to pull image"),
                event("ev-3", "3h", "Normal", "Pulled", "pod/web-5f6d8c-7tq9b", "Container image already present"),
            ],
        )
        .with_table(
            "nodes",
            &["NAME", "STATUS", "ROLES", "AGE", "VERSION"],
            ["kind-control-plane", "kind-worker", "kind-worker2"]
                .iter()
                .map(|n| {
                    let cells = [*n, "Ready", "<none>", "6h", "v1.31.0"].map(String::from).to_vec();
                    Row::new(format!("uid-node-{n}"), None, *n, cells)
                })
                .collect(),
        )
        .with_table(
            "jobs.batch",
            &["NAME", "STATUS", "COMPLETIONS", "DURATION", "AGE"],
            vec![
                Row::new("uid-job-migrate", Some("shop".into()), "migrate-28411", ["migrate-28411", "Complete", "1/1", "5s", "1h"].map(String::from).to_vec()),
                Row::new("uid-job-report", Some("shop".into()), "report-28411", ["report-28411", "Failed", "0/1", "2m", "1h"].map(String::from).to_vec()),
            ],
        )
        .with_table("statefulsets.apps", &["NAME", "READY", "AGE"], vec![])
        .with_table(
            "persistentvolumeclaims",
            &["NAME", "STATUS", "VOLUME", "CAPACITY", "ACCESS MODES", "AGE"],
            vec![Row::new(
                "uid-pvc",
                Some("shop".into()),
                "data-db-0",
                ["data-db-0", "Bound", "pvc-1f2e", "1Gi", "RWO", "6h"].map(String::from).to_vec(),
            )],
        )
        .with_table(
            "services",
            &["NAME", "TYPE", "CLUSTER-IP", "PORT(S)", "AGE"],
            vec![Row::new(
                "uid-svc-web",
                Some("shop".into()),
                "web",
                ["web", "ClusterIP", "10.96.0.10", "80/TCP", "6h"].map(String::from).to_vec(),
            )],
        )
        .with_table(
            "applications.argoproj.io",
            &["NAME", "SYNC", "HEALTH", "REVISION", "AUTO-SYNC", "LAST SYNC", "MESSAGE", "AGE"],
            vec![
                Row::new(
                    "uid-app-web",
                    Some("argocd".into()),
                    "shop-web",
                    ["shop-web", "Synced", "Healthy", "75e500a", "on+prune+heal", "Succeeded", "successfully synced", ""]
                        .map(String::from)
                        .to_vec(),
                )
                .with_deploys_to(Some("shop".into())),
                Row::new(
                    "uid-app-cart",
                    Some("argocd".into()),
                    "shop-cart",
                    ["shop-cart", "OutOfSync", "Healthy", "9f8e7d6", "off", "Failed", "one or more objects failed to apply", ""]
                        .map(String::from)
                        .to_vec(),
                )
                .with_deploys_to(Some("shop".into())),
            ],
        )
        .with_table(
            "rollouts.argoproj.io",
            &["NAME", "STRATEGY", "STATUS", "STEP", "WEIGHT", "READY", "IMAGE", "AGE"],
            vec![Row::new(
                "uid-ro",
                Some("shop".into()),
                "checkout-canary",
                ["checkout-canary", "Canary", "Paused", "1/4", "20%", "2/2", "checkout:2", ""].map(String::from).to_vec(),
            )],
        )
        .with_table(
            "cronjobs.batch",
            &["NAME", "SCHEDULE", "SUSPEND", "ACTIVE", "LAST SCHEDULE", "AGE"],
            vec![Row::new(
                "uid-cj",
                Some("shop".into()),
                "nightly-report",
                ["nightly-report", "0 3 * * *", "False", "0", "9h", "6h"].map(String::from).to_vec(),
            )],
        )
        .with_containers("shop", "db-0", &["postgres", "metrics"])
        .with_containers("shop", "web-5f6d8c-7tq9b", &["web"])
        .with_logs(
            "shop",
            "web-5f6d8c-7tq9b",
            "web",
            &[
                "2026-12-26T10:00:00.000000000Z INFO starting nginx",
                "2026-12-26T10:00:01.000000000Z INFO listening on :80",
                "2026-12-26T10:05:12.000000000Z WARN slow upstream: 1200ms",
                "2026-12-26T10:06:40.000000000Z ERROR upstream timed out",
            ],
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod(ns: &str, name: &str) -> Row {
        Row::new(format!("uid-{name}"), Some(ns.into()), name, vec![name.into(), "Running".into()])
    }

    fn pods_kind() -> KindInfo {
        builtin_kinds().into_iter().find(|k| k.plural == "pods").unwrap()
    }

    fn shop() -> Scope {
        Scope { namespace: Some("shop".into()), ..Scope::default() }
    }

    fn fake() -> FakeCluster {
        FakeCluster::new().with_kinds(builtin_kinds()).with_table(
            "pods",
            &["NAME", "STATUS"],
            vec![pod("shop", "web"), pod("kube-system", "dns")],
        )
    }

    #[tokio::test]
    async fn a_watch_sends_columns_then_the_list_in_its_namespace() {
        let f = fake();
        let mut w = f.watch(&pods_kind(), &shop());
        assert_eq!(w.next().await, Some(WatchEvent::Columns(vec!["NAME".into(), "STATUS".into()])));
        assert_eq!(w.next().await, Some(WatchEvent::Replace(vec![pod("shop", "web")])));
        assert_eq!(f.watch_calls(), [("pods".to_string(), shop())]);
    }

    #[tokio::test]
    async fn pushed_changes_reach_open_watches_filtered_by_namespace() {
        let f = fake();
        let mut w = f.watch(&pods_kind(), &shop());
        w.next().await;
        w.next().await;
        f.push(
            "pods",
            WatchEvent::Changes {
                upserts: vec![pod("shop", "api"), pod("other", "x")],
                deletes: vec![],
            },
        );
        f.push("pods", WatchEvent::Stale("connection reset".into()));
        assert_eq!(
            w.next().await,
            Some(WatchEvent::Changes { upserts: vec![pod("shop", "api")], deletes: vec![] })
        );
        assert_eq!(w.next().await, Some(WatchEvent::Stale("connection reset".into())));
    }

    #[tokio::test]
    async fn logs_honour_tail_and_end_when_not_following() {
        let f = FakeCluster::new().with_logs("shop", "web", "app", &["a", "b", "c"]);
        let req = LogRequest {
            namespace: "shop".into(),
            pod: "web".into(),
            container: Some("app".into()),
            tail: Some(2),
            ..LogRequest::default()
        };
        let got: Vec<_> = f.logs(req).collect().await;
        assert_eq!(got, [LogEvent::Lines(vec!["b".into(), "c".into()]), LogEvent::Ended]);
    }

    #[tokio::test]
    async fn followed_logs_get_pushed_lines() {
        let f = FakeCluster::new().with_logs("shop", "web", "app", &["a"]);
        let req = LogRequest {
            namespace: "shop".into(),
            pod: "web".into(),
            container: Some("app".into()),
            follow: true,
            ..LogRequest::default()
        };
        let mut s = f.logs(req);
        assert_eq!(s.next().await, Some(LogEvent::Lines(vec!["a".into()])));
        f.push_log("shop", "web", "app", LogEvent::Lines(vec!["b".into()]));
        assert_eq!(s.next().await, Some(LogEvent::Lines(vec!["b".into()])));
    }

    #[tokio::test]
    async fn missing_objects_are_errors() {
        let obj =
            ObjectRef { kind: "pods".into(), namespace: Some("shop".into()), name: "nope".into() };
        assert!(fake().describe(&obj, false).await.is_err());
    }
}
