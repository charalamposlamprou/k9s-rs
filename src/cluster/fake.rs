//! An in-memory [`Cluster`] for tests: canned objects, plus live events
//! pushed with [`FakeCluster::push`].

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use kube::core::DynamicObject;
use tokio::sync::broadcast;

use super::{
    AsyncReadWrite, Cluster, ClusterError, ClusterInfo, KubeconfigNow, LogOpts, LogTarget, Usage, UsageKind,
    WatchEvent, WatchParams,
};
use crate::model::access::{Answer, Check};
use crate::model::columns::PrinterColumn;
use crate::model::registry::{Registry, ResourceKind};
use k8s_openapi::api::core::v1::Event;

/// What one `logs()` call yields.
pub type LogSession = Vec<Result<String, String>>;

/// A merge patch as `patches_merge` reports it: kind plural, namespace, name, patch.
pub type MergePatch = (String, Option<String>, String, serde_json::Value);

pub struct FakeCluster {
    pub info: ClusterInfo,
    /// What reading the kubeconfig again finds.
    pub kubeconfig_now: Mutex<KubeconfigNow>,
    /// How often it was read again.
    pub kubeconfig_reads: Mutex<usize>,
    pub version: Result<String, String>,
    /// Answers handed out first, one per `server_version()` call.
    pub version_script: Mutex<VecDeque<Result<String, String>>>,
    pub kinds: Vec<ResourceKind>,
    /// By `plural.group`.
    pub printer_columns: HashMap<String, Vec<PrinterColumn>>,
    /// Log lines by "namespace/pod/container".
    pub log_lines: HashMap<String, Vec<String>>,
    /// Scripted sessions by the same key, one popped per `logs()` call;
    /// when a key has some, they win over `log_lines`.
    pub log_sessions: Mutex<HashMap<String, VecDeque<LogSession>>>,
    /// The options of every `logs()` call.
    pub log_calls: Mutex<Vec<LogOpts>>,
    pub events: Vec<Event>,
    /// What `usage` answers for pods; `None` is a cluster without a metrics
    /// API (`MetricsNotServed`).
    pub pod_usage: Mutex<Option<Vec<Usage>>>,
    /// The same for nodes.
    pub node_usage: Mutex<Option<Vec<Usage>>>,
    /// Every change asked of it, e.g. "delete pods shop/web-1".
    pub changes: Mutex<Vec<String>>,
    /// Evictions refused with `Blocked` before they succeed, by
    /// "namespace/pod"; `usize::MAX` is forever.
    pub evict_blocked: Mutex<HashMap<String, usize>>,
    /// "namespace/pod"s whose eviction never answers.
    pub evict_hanging: Vec<String>,
    /// How many `get`s still find a pod after its eviction is accepted, by
    /// "namespace/pod"; `usize::MAX` is forever. Any other evicted pod is
    /// gone at once.
    pub evict_lingering: Mutex<HashMap<String, usize>>,
    /// "namespace/pod"s that a new pod (with a new uid) replaces under the
    /// same name when evicted, as a StatefulSet does.
    pub evict_recreates: Vec<String>,
    /// While set, every `get` fails with an error other than NotFound.
    pub get_failing: Mutex<bool>,
    /// Cordoning never answers.
    pub cordon_hanging: bool,
    /// Names whose `get` never answers.
    pub get_hanging: Vec<String>,
    /// Names that are listed but whose `get` finds nothing: deleted in between.
    pub get_gone: Vec<String>,
    /// Every `list` call: plural and namespace, in order.
    pub list_calls: Mutex<Vec<(String, Option<String>)>>,
    /// Every `list_metadata` call's plural, in order.
    pub metadata_lists: Mutex<Vec<String>>,
    /// Plurals whose `list` fails.
    pub list_failing: Vec<String>,
    /// Plurals whose `list` never returns.
    pub list_hanging: Vec<String>,
    /// "namespace/pod"s whose eviction is refused with a 429 that isn't a
    /// disruption budget, for ever.
    pub evict_throttled: Vec<String>,
    /// Names whose deletion fails.
    pub failing_deletes: Vec<String>,
    /// Names whose deletion never answers.
    pub delete_hanging: Vec<String>,
    /// Names whose deletion finds nothing (404), as if already gone.
    pub delete_not_found: Vec<String>,
    /// `port_forward` calls refused before they succeed; `usize::MAX` is
    /// forever.
    pub port_forward_failures: Mutex<usize>,
    /// While set, `port_forward` yields a stream that fails on read with
    /// this message (as a pod refusing the port does).
    pub port_forward_stream_error: Mutex<Option<String>>,
    /// `port_forward` never answers.
    pub port_forward_hanging: bool,
    /// The stream answers `pong` this long after the first bytes arrive,
    /// unless the client's write side closes first (as a real stream does
    /// when it is shut down).
    pub port_forward_reply_after: Option<std::time::Duration>,
    /// The stream reads and never answers.
    pub port_forward_silent: bool,
    /// Access reviews answered "no", as "delete pods" or "create pods/exec".
    pub access_denied: Vec<String>,
    /// Access reviews that fail, in the same words.
    pub access_failing: Vec<String>,
    /// Access reviews that never answer, in the same words.
    pub access_hanging: Vec<String>,
    /// Every access review asked, in order.
    pub access_asked: Mutex<Vec<Check>>,
    /// Every JSON Patch sent, in order.
    pub patches: Mutex<Vec<serde_json::Value>>,
    /// Every JSON merge patch sent, in order.
    patches_merge: Mutex<Vec<MergePatch>>,
    /// Every status merge patch sent, in order.
    patches_status: Mutex<Vec<MergePatch>>,
    /// Every merge patch is refused as a conflict (HTTP 409) with this.
    pub merge_conflict: Option<String>,
    /// Every status merge patch is refused as Forbidden (HTTP 403) with
    /// this message.
    pub status_forbidden: Option<String>,
    /// Every status merge patch hangs (a server that doesn't answer).
    pub status_hanging: bool,
    /// What the object becomes right after the next merge patch that goes
    /// through, as another write landing then would make it.
    after_next: Mutex<Option<DynamicObject>>,
    /// The next merge patches refused as conflicts, in order; each may
    /// replace the object first, as the write that caused it would.
    conflicts: Mutex<std::collections::VecDeque<Option<DynamicObject>>>,
    /// Every object created, in order. A created pod is also stored (with
    /// uid `uid-<name>`), so `get` finds it.
    pub created: Mutex<Vec<DynamicObject>>,
    /// Every `create` is refused as Forbidden (HTTP 403) with this message,
    /// as an admission check refuses.
    pub create_forbidden: Option<String>,
    /// The statuses a pod goes through: each `get` of a pod puts the next
    /// one in place; the last stays.
    pub pod_statuses: Mutex<VecDeque<serde_json::Value>>,
    /// Every `set_readonly` call, in order.
    pub readonly_set: Mutex<Vec<bool>>,
    /// While set, every change is refused with `ReadOnly`.
    readonly: Mutex<bool>,
    /// Evicted pods `get` still finds, with how many more times, by
    /// "namespace/pod".
    terminating: Mutex<HashMap<String, usize>>,
    /// By plural.
    objects: Mutex<HashMap<String, Vec<DynamicObject>>>,
    /// What `exec_failure` reports: a credential plugin failing.
    pub exec_failure: Mutex<Option<super::exec::ExecFailure>>,
    live: broadcast::Sender<(String, WatchEvent)>,
}

impl FakeCluster {
    pub fn new() -> Self {
        Self {
            info: Self::info(),
            kubeconfig_now: Mutex::new(KubeconfigNow::Unchanged),
            kubeconfig_reads: Mutex::default(),
            version: Ok("v1.35.0".into()),
            version_script: Mutex::default(),
            exec_failure: Mutex::default(),
            kinds: Registry::builtin().kinds().to_vec(),
            printer_columns: HashMap::new(),
            log_lines: HashMap::new(),
            log_sessions: Mutex::default(),
            log_calls: Mutex::default(),
            events: Vec::new(),
            pod_usage: Mutex::default(),
            node_usage: Mutex::default(),
            changes: Mutex::default(),
            port_forward_failures: Mutex::default(),
            port_forward_stream_error: Mutex::default(),
            port_forward_hanging: false,
            port_forward_reply_after: None,
            port_forward_silent: false,
            evict_blocked: Mutex::default(),
            evict_hanging: Vec::new(),
            evict_lingering: Mutex::default(),
            evict_recreates: Vec::new(),
            get_failing: Mutex::default(),
            terminating: Mutex::default(),
            cordon_hanging: false,
            get_hanging: Vec::new(),
            get_gone: Vec::new(),
            list_failing: Vec::new(),
            metadata_lists: Mutex::default(),
            list_calls: Mutex::default(),
            list_hanging: Vec::new(),
            evict_throttled: Vec::new(),
            failing_deletes: Vec::new(),
            delete_hanging: Vec::new(),
            delete_not_found: Vec::new(),
            patches: Mutex::default(),
            patches_merge: Mutex::default(),
            patches_status: Mutex::default(),
            merge_conflict: None,
            status_forbidden: None,
            status_hanging: false,
            after_next: Mutex::default(),
            conflicts: Mutex::default(),
            created: Mutex::default(),
            create_forbidden: None,
            pod_statuses: Mutex::default(),
            access_denied: Vec::new(),
            access_failing: Vec::new(),
            access_hanging: Vec::new(),
            access_asked: Mutex::default(),
            readonly_set: Mutex::default(),
            readonly: Mutex::default(),
            objects: Mutex::default(),
            live: broadcast::channel(1024).0,
        }
    }

    /// The connection info every test sees.
    pub fn info() -> ClusterInfo {
        ClusterInfo {
            context: "kind-dev".into(),
            cluster: "kind-dev".into(),
            user: "kind-dev".into(),
            namespace: "default".into(),
            server: "https://127.0.0.1:6443/".into(),
            paired: false,
        }
    }

    /// Refuses the next merge patch not yet refused as a conflict, after
    /// putting `then` in the object's place, if given.
    pub fn conflict_next(&self, then: Option<DynamicObject>) {
        self.conflicts.lock().unwrap().push_back(then);
    }

    /// After the next merge patch that goes through, puts `then` in the
    /// object's place.
    pub fn after_next_patch(&self, then: DynamicObject) {
        *self.after_next.lock().unwrap() = Some(then);
    }

    /// Every JSON merge patch sent, in order: kind plural, namespace, name
    /// and the patch.
    pub fn patches_merge(&self) -> Vec<MergePatch> {
        self.patches_merge.lock().unwrap().clone()
    }

    /// Every status merge patch sent, in order: kind plural, namespace, name
    /// and the patch.
    pub fn patches_status(&self) -> Vec<MergePatch> {
        self.patches_status.lock().unwrap().clone()
    }

    /// The server side of a merge patch: simulated 409s, a pinned
    /// resourceVersion that must be current, then the merge. A status patch
    /// only touches `status`, as the subresource does.
    fn merge_into(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
        patch: &serde_json::Value,
        status_only: bool,
    ) -> Result<(), ClusterError> {
        if let Some(m) = &self.merge_conflict {
            return Err(ClusterError::Conflict(m.clone()));
        }
        let next = self.conflicts.lock().unwrap().pop_front();
        let mut objects = self.objects.lock().unwrap();
        let found = objects
            .get_mut(&kind.plural)
            .into_iter()
            .flatten()
            .find(|o| o.metadata.name.as_deref() == Some(name) && o.metadata.namespace.as_deref() == namespace);
        let modified = || ClusterError::Conflict("the object has been modified".into());
        if let Some(then) = next {
            if let (Some(obj), Some(then)) = (found, then) {
                *obj = then;
            }
            return Err(modified());
        }
        // A resourceVersion in the patch must be the object's, as on a server.
        let wanted = patch.pointer("/metadata/resourceVersion").and_then(serde_json::Value::as_str);
        if let (Some(obj), Some(rv)) = (found.as_ref(), wanted)
            && obj.metadata.resource_version.as_deref() != Some(rv)
        {
            return Err(modified());
        }
        if let Some(obj) = found {
            let mut doc = serde_json::to_value(&*obj).expect("an object is JSON");
            if status_only {
                // No `status` in the patch changes none of it (a null would delete it).
                let status = patch.get("status").cloned().unwrap_or_else(|| serde_json::json!({}));
                json_patch::merge(&mut doc, &serde_json::json!({ "status": status }));
            } else {
                json_patch::merge(&mut doc, patch);
            }
            *obj = serde_json::from_value(doc).expect("a merged object is still an object");
            // A write moves the version on, as on a server.
            if let Some(rv) = obj.metadata.resource_version.as_deref().and_then(|rv| rv.parse::<u64>().ok()) {
                obj.metadata.resource_version = Some((rv + 1).to_string());
            }
            if let Some(then) = self.after_next.lock().unwrap().take() {
                *obj = then;
            }
        }
        Ok(())
    }

    /// The stored objects of `kind` matching, as `list` and
    /// `list_metadata` answer; a failing or hanging plural fails or hangs.
    async fn listed(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> Result<Vec<DynamicObject>, ClusterError> {
        if self.list_failing.contains(&kind.plural) {
            return Err(ClusterError::Other(format!("{} is forbidden", kind.plural)));
        }
        if self.list_hanging.contains(&kind.plural) {
            std::future::pending::<()>().await;
        }
        let objects = self.objects.lock().unwrap();
        let namespace = namespace.filter(|_| kind.namespaced);
        let found = objects
            .get(&kind.plural)
            .into_iter()
            .flatten()
            .filter(|o| namespace.is_none_or(|ns| o.metadata.namespace.as_deref() == Some(ns)))
            .filter(|o| label_selector.is_none_or(|sel| labels_match(o, sel)))
            .filter(|o| field_selector.is_none_or(|sel| fields_match(o, sel)))
            .cloned()
            .collect();
        Ok(found)
    }

    fn remove_pod(&self, key: &str) {
        if let Some(pods) = self.objects.lock().unwrap().get_mut("pods") {
            pods.retain(|o| pod_key(o) != key);
        }
    }

    fn writable(&self) -> Result<(), ClusterError> {
        if *self.readonly.lock().unwrap() { Err(ClusterError::ReadOnly) } else { Ok(()) }
    }

    fn change(&self, what: String) {
        self.changes.lock().unwrap().push(what);
    }

    /// The two contexts `contexts()` returns.
    pub fn contexts_list(&self) -> Vec<ClusterInfo> {
        Cluster::contexts(self)
    }

    /// Objects every new watch on `plural` lists first.
    pub fn insert(&self, plural: &str, obj: DynamicObject) {
        self.objects.lock().unwrap().entry(plural.into()).or_default().push(obj);
    }

    /// Makes `obj` the only object of `plural`.
    pub fn replace(&self, plural: &str, obj: DynamicObject) {
        self.objects.lock().unwrap().insert(plural.into(), vec![obj]);
    }

    /// Sends an event to every running watch on `plural`.
    pub fn push(&self, plural: &str, event: WatchEvent) {
        let _ = self.live.send((plural.into(), event));
    }
}

impl Default for FakeCluster {
    fn default() -> Self {
        Self::new()
    }
}

/// "namespace/name".
fn pod_key(obj: &DynamicObject) -> String {
    format!("{}/{}", obj.metadata.namespace.as_deref().unwrap_or(""), obj.metadata.name.as_deref().unwrap_or(""))
}

fn in_scope(obj: &DynamicObject, params: &WatchParams) -> bool {
    params.namespace.as_ref().is_none_or(|ns| obj.metadata.namespace.as_ref().is_none_or(|o| o == ns))
        && params.label_selector.as_deref().is_none_or(|sel| labels_match(obj, sel))
        && params.field_selector.as_deref().is_none_or(|sel| fields_match(obj, sel))
}

/// Whether `obj`'s labels match `selector`. Only `k=v` requirements are
/// understood; any other operator (`!=`, `in`, `exists`…) fails closed: the
/// object doesn't match.
fn labels_match(obj: &DynamicObject, selector: &str) -> bool {
    let labels = obj.metadata.labels.clone().unwrap_or_default();
    selector
        .split(',')
        .filter(|s| !s.is_empty())
        .all(|req| req.split_once('=').is_some_and(|(k, v)| labels.get(k.trim()).map(String::as_str) == Some(v.trim())))
}

fn fields_match(obj: &DynamicObject, selector: &str) -> bool {
    selector.split(',').filter(|s| !s.is_empty()).all(|req| match req.split_once('=') {
        Some(("involvedObject.uid", uid)) => {
            obj.data.pointer("/involvedObject/uid").and_then(|v| v.as_str()) == Some(uid)
        }
        Some(("spec.nodeName", node)) => obj.data.pointer("/spec/nodeName").and_then(|v| v.as_str()) == Some(node),
        Some(("metadata.name", name)) => obj.metadata.name.as_deref() == Some(name),
        // An event's type (`type=Warning`), as Pulses watches them.
        Some(("type", t)) => obj.data.pointer("/type").and_then(|v| v.as_str()) == Some(t),
        _ => true,
    })
}

#[async_trait]
impl Cluster for FakeCluster {
    fn info(&self) -> &ClusterInfo {
        &self.info
    }

    fn set_readonly(&self, on: bool) {
        self.readonly_set.lock().unwrap().push(on);
        *self.readonly.lock().unwrap() = on;
    }

    async fn server_version(&self) -> Result<String, ClusterError> {
        let scripted = self.version_script.lock().unwrap().pop_front();
        // A refusal fails as a real one does: nothing answered.
        scripted.unwrap_or_else(|| self.version.clone()).map_err(|e| match e.contains("refused") {
            true => ClusterError::Kube(kube::Error::Service(Box::new(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                e,
            )))),
            false => ClusterError::Other(e),
        })
    }

    async fn kubeconfig_now(&self) -> KubeconfigNow {
        *self.kubeconfig_reads.lock().unwrap() += 1;
        *self.kubeconfig_now.lock().unwrap()
    }

    fn exec_failure(&self) -> Option<super::exec::ExecFailure> {
        self.exec_failure.lock().unwrap().clone()
    }

    fn reset_exec_failure(&self) {
        *self.exec_failure.lock().unwrap() = None;
    }

    async fn discover(&self) -> Result<Vec<ResourceKind>, ClusterError> {
        Ok(self.kinds.clone())
    }

    fn contexts(&self) -> Vec<ClusterInfo> {
        let other = ClusterInfo { context: "kind-other".into(), cluster: "kind-other".into(), ..Self::info() };
        vec![Self::info(), other]
    }

    async fn get(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<DynamicObject, ClusterError> {
        if *self.get_failing.lock().unwrap() {
            return Err(ClusterError::Other("the server is unavailable".into()));
        }
        if self.get_gone.iter().any(|n| n == name) {
            return Err(ClusterError::NotFound(format!("{} {name:?} not found", kind.plural)));
        }
        if self.get_hanging.iter().any(|n| n == name) {
            std::future::pending::<()>().await;
        }
        let key = format!("{}/{name}", namespace.unwrap_or(""));
        if kind.plural == "pods" {
            let mut terminating = self.terminating.lock().unwrap();
            if let Some(n) = terminating.get_mut(&key) {
                if *n == 0 {
                    terminating.remove(&key);
                    self.remove_pod(&key);
                } else if *n != usize::MAX {
                    *n -= 1;
                }
            }
        }
        let mut objects = self.objects.lock().unwrap();
        if kind.plural == "pods"
            && let Some(status) = self.pod_statuses.lock().unwrap().pop_front()
            && let Some(pod) = objects.get_mut("pods").into_iter().flatten().find(|o| {
                o.metadata.name.as_deref() == Some(name)
                    && (namespace.is_none() || o.metadata.namespace.as_deref() == namespace)
            })
        {
            pod.data["status"] = status;
        }
        objects
            .get(&kind.plural)
            .into_iter()
            .flatten()
            .find(|o| {
                o.metadata.name.as_deref() == Some(name)
                    && (namespace.is_none() || o.metadata.namespace.as_deref() == namespace)
            })
            .cloned()
            .ok_or_else(|| ClusterError::NotFound(format!("{} {name:?} not found", kind.plural)))
    }

    /// Filters by namespace and an equality-only label selector
    /// (`k=v,k2=v2`; anything else matches nothing). Of the field selectors
    /// only `involvedObject.uid=`, `spec.nodeName=`, `metadata.name=` and `type=` are understood.
    async fn list(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> Result<Vec<DynamicObject>, ClusterError> {
        self.list_calls.lock().unwrap().push((kind.plural.clone(), namespace.map(str::to_owned)));
        self.listed(kind, namespace, label_selector, field_selector).await
    }

    /// As `list`, each object stripped to its metadata.
    async fn list_metadata(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
    ) -> Result<Vec<DynamicObject>, ClusterError> {
        self.metadata_lists.lock().unwrap().push(kind.plural.clone());
        let found = self.listed(kind, namespace, None, None).await?;
        let stripped = |o: DynamicObject| DynamicObject {
            metadata: super::names_only(o.metadata),
            data: serde_json::json!({}),
            ..o
        };
        Ok(found.into_iter().map(stripped).collect())
    }

    async fn usage(
        &self,
        kind: UsageKind,
        namespace: Option<&str>,
        _: Option<&str>,
    ) -> Result<Vec<Usage>, ClusterError> {
        let set = match kind {
            UsageKind::Pods => &self.pod_usage,
            UsageKind::Nodes => &self.node_usage,
        };
        let all = set.lock().unwrap().clone().ok_or(ClusterError::MetricsNotServed)?;
        Ok(all.into_iter().filter(|u| kind == UsageKind::Nodes || namespace.is_none_or(|n| n == u.namespace)).collect())
    }

    async fn events_for(&self, _namespace: Option<&str>, uid: &str) -> Result<Vec<Event>, ClusterError> {
        Ok(self.events.iter().filter(|e| e.involved_object.uid.as_deref() == Some(uid)).cloned().collect())
    }

    fn logs(&self, target: &LogTarget, opts: LogOpts) -> BoxStream<'static, Result<String, String>> {
        let key = format!("{}/{}/{}", target.namespace, target.pod, target.container.as_deref().unwrap_or(""));
        self.log_calls.lock().unwrap().push(opts);
        if let Some(session) = self.log_sessions.lock().unwrap().get_mut(&key).and_then(VecDeque::pop_front) {
            return stream::iter(session).boxed();
        }
        let lines = self.log_lines.get(&key).cloned().unwrap_or_default();
        stream::iter(lines.into_iter().map(Ok)).boxed()
    }

    async fn delete(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
        force: bool,
    ) -> Result<(), ClusterError> {
        self.writable()?;
        if self.delete_hanging.iter().any(|n| n == name) {
            std::future::pending::<()>().await;
        }
        if self.failing_deletes.iter().any(|n| n == name) {
            return Err(ClusterError::Other(format!("{name} is protected")));
        }
        if self.delete_not_found.iter().any(|n| n == name) {
            self.remove_pod(&format!("{}/{name}", namespace.unwrap_or("")));
            return Err(ClusterError::NotFound(format!("{} {name:?} not found", kind.plural)));
        }
        let verb = if force { "kill" } else { "delete" };
        self.change(format!("{verb} {} {}/{name}", kind.plural, namespace.unwrap_or("")));
        if kind.plural == "pods" {
            self.remove_pod(&format!("{}/{name}", namespace.unwrap_or("")));
        }
        Ok(())
    }

    /// As `delete` of a pod, but allowed in read-only mode, and NotFound
    /// unless the pod is stored.
    async fn delete_helper(&self, namespace: &str, name: &str) -> Result<(), ClusterError> {
        if self.delete_hanging.iter().any(|n| n == name) {
            std::future::pending::<()>().await;
        }
        if self.failing_deletes.iter().any(|n| n == name) {
            return Err(ClusterError::Other(format!("{name} is protected")));
        }
        let key = format!("{namespace}/{name}");
        let stored = self.objects.lock().unwrap().get("pods").is_some_and(|p| p.iter().any(|o| pod_key(o) == key));
        if !stored {
            return Err(ClusterError::NotFound(format!("pods {name:?} not found")));
        }
        self.change(format!("delete pods {key}"));
        self.remove_pod(&key);
        Ok(())
    }

    async fn replace(&self, kind: &ResourceKind, obj: DynamicObject) -> Result<(), ClusterError> {
        self.writable()?;
        self.change(format!("replace {} {}", kind.plural, obj.metadata.name.unwrap_or_default()));
        Ok(())
    }

    async fn scale(&self, kind: &ResourceKind, namespace: &str, name: &str, replicas: i32) -> Result<(), ClusterError> {
        self.writable()?;
        self.change(format!("scale {} {namespace}/{name} {replicas}", kind.plural));
        Ok(())
    }

    async fn restart(&self, kind: &ResourceKind, namespace: &str, name: &str) -> Result<(), ClusterError> {
        self.writable()?;
        self.change(format!("restart {} {namespace}/{name}", kind.plural));
        Ok(())
    }

    async fn create(&self, kind: &ResourceKind, obj: DynamicObject) -> Result<(), ClusterError> {
        self.writable()?;
        if let Some(message) = &self.create_forbidden {
            let status = kube::core::Status::failure(message, "Forbidden").with_code(403);
            return Err(ClusterError::Kube(kube::Error::Api(Box::new(status))));
        }
        let ns = obj.metadata.namespace.as_deref().unwrap_or("");
        self.change(format!("create {} {ns}/{}", kind.plural, obj.metadata.name.as_deref().unwrap_or("")));
        if kind.plural == "pods" {
            let mut stored = obj.clone();
            stored.metadata.uid = Some(format!("uid-{}", obj.metadata.name.as_deref().unwrap_or("")));
            self.insert("pods", stored);
        }
        self.created.lock().unwrap().push(obj);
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
        self.patches.lock().unwrap().push(patch);
        self.change(format!("patch {} {namespace}/{name}", kind.plural));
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
        self.merge_into(kind, namespace, name, &patch, false)?;
        self.patches_merge.lock().unwrap().push((
            kind.plural.clone(),
            namespace.map(str::to_owned),
            name.to_owned(),
            patch,
        ));
        self.change(format!("patch {} {}/{name}", kind.plural, namespace.unwrap_or("")));
        Ok(())
    }

    async fn patch_status_merge(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
        patch: serde_json::Value,
    ) -> Result<(), ClusterError> {
        self.writable()?;
        if self.status_hanging {
            std::future::pending::<()>().await;
        }
        if let Some(message) = &self.status_forbidden {
            let status = ::kube::core::Status::failure(message, "Forbidden").with_code(403);
            return Err(ClusterError::Kube(::kube::Error::Api(status.boxed())));
        }
        self.merge_into(kind, namespace, name, &patch, true)?;
        self.patches_status.lock().unwrap().push((
            kind.plural.clone(),
            namespace.map(str::to_owned),
            name.to_owned(),
            patch,
        ));
        self.change(format!("patch status {} {}/{name}", kind.plural, namespace.unwrap_or("")));
        Ok(())
    }

    async fn cordon(&self, node: &str, on: bool) -> Result<(), ClusterError> {
        self.writable()?;
        if self.cordon_hanging {
            std::future::pending::<()>().await;
        }
        self.change(format!("cordon nodes {node} {}", if on { "on" } else { "off" }));
        Ok(())
    }

    async fn evict(&self, namespace: &str, pod: &str) -> Result<(), ClusterError> {
        self.writable()?;
        let key = format!("{namespace}/{pod}");
        if self.evict_hanging.contains(&key) {
            std::future::pending::<()>().await;
        }
        if self.evict_throttled.contains(&key) {
            return Err(ClusterError::Blocked(format!("{key}: too many requests")));
        }
        {
            let mut blocked = self.evict_blocked.lock().unwrap();
            if let Some(n) = blocked.get_mut(&key).filter(|n| **n > 0) {
                if *n != usize::MAX {
                    *n -= 1;
                }
                return Err(ClusterError::Blocked(format!("{key}: disruption budget")));
            }
        }
        self.change(format!("evict pods {key}"));
        if self.evict_recreates.contains(&key) {
            let mut objects = self.objects.lock().unwrap();
            for pod in objects.get_mut("pods").into_iter().flatten().filter(|o| pod_key(o) == key) {
                pod.metadata.uid = Some(format!("{}-next", pod.metadata.uid.as_deref().unwrap_or("")));
            }
        } else if let Some(n) = self.evict_lingering.lock().unwrap().get(&key) {
            self.terminating.lock().unwrap().insert(key, *n);
        } else {
            self.remove_pod(&key);
        }
        Ok(())
    }

    async fn shell(
        &self,
        _target: &LogTarget,
        _command: &str,
        _size: (u16, u16),
    ) -> Result<kube::api::AttachedProcess, ClusterError> {
        Err(ClusterError::Other("the fake cluster has no shell".into()))
    }

    /// An in-memory stream that echoes what it is sent.
    async fn can_i(&self, check: &Check) -> Result<Answer, ClusterError> {
        // Not behind `writable()`: a review changes nothing.
        self.access_asked.lock().unwrap().push(check.clone());
        let key = format!("{} {}", check.verb, check.resource_name());
        if self.access_hanging.contains(&key) {
            std::future::pending::<()>().await;
        }
        if self.access_failing.contains(&key) {
            return Err(ClusterError::Other(format!("can't review {key}")));
        }
        Ok(Answer { allowed: !self.access_denied.contains(&key), reason: String::new() })
    }

    async fn port_forward(
        &self,
        namespace: &str,
        pod: &str,
        port: u16,
    ) -> Result<Box<dyn AsyncReadWrite>, ClusterError> {
        if self.port_forward_hanging {
            std::future::pending::<()>().await;
        }
        // Its credential plugin fails: every request fails with it.
        if let Some(failed) = self.exec_failure.lock().unwrap().clone() {
            return Err(ClusterError::Other(failed.message));
        }
        if let Some(msg) = self.port_forward_stream_error.lock().unwrap().clone() {
            return Ok(Box::new(BrokenStream(msg)));
        }
        {
            let mut failures = self.port_forward_failures.lock().unwrap();
            if *failures > 0 {
                if *failures != usize::MAX {
                    *failures -= 1;
                }
                return Err(ClusterError::Other(format!("{namespace}/{pod}:{port}: pod not found")));
            }
        }
        let (ours, mut theirs) = tokio::io::duplex(64 * 1024);
        let (reply_after, silent) = (self.port_forward_reply_after, self.port_forward_silent);
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            let mut buf = [0u8; 1024];
            if silent {
                // Until the client's side closes.
                while theirs.read(&mut buf).await.is_ok_and(|n| n > 0) {}
            } else if let Some(delay) = reply_after {
                if theirs.read(&mut buf).await.is_ok_and(|n| n > 0) {
                    let wait = tokio::time::sleep(delay);
                    tokio::pin!(wait);
                    loop {
                        tokio::select! {
                            () = &mut wait => {
                                let _ = theirs.write_all(b"pong").await;
                                let _ = theirs.shutdown().await;
                                break;
                            }
                            n = theirs.read(&mut buf) => {
                                // Closed before the answer: the stream is gone.
                                if n.map_or(true, |n| n == 0) {
                                    break;
                                }
                            }
                        }
                    }
                }
            } else {
                let (mut r, mut w) = tokio::io::split(&mut theirs);
                let _ = tokio::io::copy(&mut r, &mut w).await;
            }
        });
        Ok(Box::new(ours))
    }

    async fn printer_columns(&self, kind: &ResourceKind) -> Result<Option<Vec<PrinterColumn>>, ClusterError> {
        Ok(self.printer_columns.get(&kind.full_name()).cloned())
    }

    fn watch(&self, kind: &ResourceKind, params: &WatchParams) -> BoxStream<'static, WatchEvent> {
        let plural = kind.plural.clone();
        let params = params.clone();
        let listed: Vec<_> = self.objects.lock().unwrap().get(&plural).cloned().unwrap_or_default();
        let listed: Vec<_> = listed.into_iter().filter(|o| in_scope(o, &params)).map(WatchEvent::InitApply).collect();
        let init = std::iter::once(WatchEvent::Init).chain(listed).chain(std::iter::once(WatchEvent::InitDone));
        let rx = self.live.subscribe();
        let live = stream::unfold(rx, |mut rx| async move {
            loop {
                match rx.recv().await {
                    Ok(item) => return Some((item, rx)),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        })
        .filter_map(move |(p, ev)| {
            let keep = p == plural
                && match &ev {
                    WatchEvent::Apply(o) | WatchEvent::Delete(o) | WatchEvent::InitApply(o) => in_scope(o, &params),
                    _ => true,
                };
            async move { keep.then_some(ev) }
        });
        stream::iter(init).chain(live).boxed()
    }
}

/// A stream whose reads fail, and whose writes go nowhere.
struct BrokenStream(String);

impl tokio::io::AsyncRead for BrokenStream {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        _: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Err(std::io::Error::other(self.0.clone())))
    }
}

impl tokio::io::AsyncWrite for BrokenStream {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buf: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::task::Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn usage(ns: &str, name: &str, cpu: u64) -> Usage {
        Usage { namespace: ns.into(), name: name.into(), cpu_milli: cpu, mem_bytes: cpu * 1024 }
    }

    #[tokio::test]
    async fn usage_is_what_was_set_and_absent_is_not_served() {
        let fake = FakeCluster::new();
        assert!(matches!(fake.usage(UsageKind::Pods, None, None).await, Err(ClusterError::MetricsNotServed)));
        *fake.pod_usage.lock().unwrap() = Some(vec![usage("shop", "web-1", 5), usage("infra", "dns", 7)]);
        assert_eq!(fake.usage(UsageKind::Pods, None, None).await.unwrap().len(), 2);
        assert_eq!(fake.usage(UsageKind::Pods, Some("shop"), None).await.unwrap(), vec![usage("shop", "web-1", 5)]);
        // Nodes are a separate answer, still absent.
        assert!(matches!(fake.usage(UsageKind::Nodes, None, None).await, Err(ClusterError::MetricsNotServed)));
        *fake.node_usage.lock().unwrap() = Some(vec![usage("", "n1", 100)]);
        assert_eq!(fake.usage(UsageKind::Nodes, Some("ignored"), None).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_type_field_selector_keeps_only_events_of_that_type() {
        let fake = FakeCluster::new();
        let ev = Registry::builtin().lookup("events").unwrap().clone();
        for (name, type_) in [("a", "Warning"), ("b", "Normal"), ("c", "Warning")] {
            let mut obj = DynamicObject::new(name, &ev.api_resource());
            obj.metadata.namespace = Some("shop".into());
            obj.data = serde_json::json!({ "type": type_, "reason": "R" });
            fake.insert("events", obj);
        }
        let names = |list: Vec<DynamicObject>| list.into_iter().filter_map(|o| o.metadata.name).collect::<Vec<_>>();
        let warnings = fake.list(&ev, Some("shop"), None, Some("type=Warning")).await.unwrap();
        assert_eq!(names(warnings), ["a", "c"]);
        let params = WatchParams { namespace: None, label_selector: None, field_selector: Some("type=Normal".into()) };
        let normal: Vec<String> = fake.objects.lock().unwrap()["events"]
            .iter()
            .filter(|o| in_scope(o, &params))
            .filter_map(|o| o.metadata.name.clone())
            .collect();
        assert_eq!(normal, ["b"], "watches filter the same way");
    }

    #[tokio::test]
    async fn a_merge_patch_is_recorded_and_merged_into_the_stored_object() {
        let fake = FakeCluster::new();
        let cm = Registry::builtin().lookup("cm").unwrap().clone();
        let mut obj = DynamicObject::new("x", &cm.api_resource());
        obj.metadata.namespace = Some("shop".into());
        obj.data = serde_json::json!({ "data": { "a": "1" } });
        fake.insert("configmaps", obj);
        let patch = serde_json::json!({ "metadata": { "annotations": { "k": "v" } }, "data": { "b": "2" } });
        fake.patch_merge(&cm, Some("shop"), "x", patch.clone()).await.unwrap();
        assert_eq!(
            fake.patches_merge(),
            [("configmaps".to_string(), Some("shop".to_string()), "x".to_string(), patch)]
        );
        let got = fake.get(&cm, Some("shop"), "x").await.unwrap();
        assert_eq!(got.metadata.annotations.unwrap()["k"], "v");
        assert_eq!(got.data["data"], serde_json::json!({ "a": "1", "b": "2" }));
    }

    #[tokio::test]
    async fn a_status_patch_is_recorded_and_merged_into_status_only() {
        let fake = FakeCluster::new();
        let ro = Registry::builtin().lookup("cm").unwrap().clone();
        let mut obj = DynamicObject::new("x", &ro.api_resource());
        obj.metadata.namespace = Some("shop".into());
        obj.data = serde_json::json!({ "spec": { "a": 1 }, "status": { "pauseConditions": [{}], "keep": true } });
        fake.insert("configmaps", obj);
        let patch = serde_json::json!({ "spec": { "a": 2 }, "status": { "pauseConditions": null, "abort": true } });
        fake.patch_status_merge(&ro, Some("shop"), "x", patch.clone()).await.unwrap();
        assert_eq!(
            fake.patches_status(),
            [("configmaps".to_string(), Some("shop".to_string()), "x".to_string(), patch)]
        );
        assert!(fake.patches_merge().is_empty());
        let got = fake.get(&ro, Some("shop"), "x").await.unwrap();
        assert_eq!(got.data["status"], serde_json::json!({ "keep": true, "abort": true }));
        assert_eq!(got.data["spec"], serde_json::json!({ "a": 1 }));
    }

    #[tokio::test]
    async fn read_only_refuses_a_status_patch() {
        let fake = FakeCluster::new();
        let cm = Registry::builtin().lookup("cm").unwrap().clone();
        fake.set_readonly(true);
        let r = fake.patch_status_merge(&cm, Some("shop"), "x", serde_json::json!({})).await;
        assert!(matches!(r, Err(ClusterError::ReadOnly)));
        assert!(fake.patches_status().is_empty());
    }

    #[tokio::test]
    async fn a_status_patch_without_a_status_keeps_the_stored_one() {
        let fake = FakeCluster::new();
        let cm = Registry::builtin().lookup("cm").unwrap().clone();
        let mut obj = DynamicObject::new("x", &cm.api_resource());
        obj.metadata.namespace = Some("shop".into());
        obj.data = serde_json::json!({ "status": { "keep": true } });
        fake.insert("configmaps", obj);
        let patch = serde_json::json!({ "metadata": { "labels": { "a": "b" } } });
        fake.patch_status_merge(&cm, Some("shop"), "x", patch).await.unwrap();
        let got = fake.get(&cm, Some("shop"), "x").await.unwrap();
        assert_eq!(got.data["status"], serde_json::json!({ "keep": true }));
    }

    #[tokio::test]
    async fn a_status_patch_with_a_stale_resource_version_conflicts() {
        let fake = FakeCluster::new();
        let cm = Registry::builtin().lookup("cm").unwrap().clone();
        let mut obj = DynamicObject::new("x", &cm.api_resource());
        obj.metadata.namespace = Some("shop".into());
        obj.metadata.resource_version = Some("7".into());
        fake.insert("configmaps", obj);
        let stale = serde_json::json!({ "metadata": { "resourceVersion": "6" }, "status": { "abort": true } });
        let r = fake.patch_status_merge(&cm, Some("shop"), "x", stale).await;
        assert!(matches!(r, Err(ClusterError::Conflict(_))));
        assert!(fake.patches_status().is_empty());
        let fresh = serde_json::json!({ "metadata": { "resourceVersion": "7" }, "status": { "abort": true } });
        fake.patch_status_merge(&cm, Some("shop"), "x", fresh).await.unwrap();
        assert_eq!(fake.patches_status().len(), 1);
    }

    #[tokio::test]
    async fn a_simulated_conflict_refuses_a_status_patch() {
        let mut fake = FakeCluster::new();
        fake.merge_conflict = Some("changed".into());
        let cm = Registry::builtin().lookup("cm").unwrap().clone();
        let r = fake.patch_status_merge(&cm, Some("shop"), "x", serde_json::json!({})).await;
        assert!(matches!(r, Err(ClusterError::Conflict(_))));
        assert!(fake.patches_status().is_empty());
    }

    #[tokio::test]
    async fn read_only_refuses_a_merge_patch() {
        let fake = FakeCluster::new();
        let cm = Registry::builtin().lookup("cm").unwrap().clone();
        fake.set_readonly(true);
        let r = fake.patch_merge(&cm, Some("shop"), "x", serde_json::json!({})).await;
        assert!(matches!(r, Err(ClusterError::ReadOnly)));
        assert!(fake.patches_merge().is_empty());
    }

    #[tokio::test]
    async fn read_only_refuses_writes_until_turned_off() {
        let fake = FakeCluster::new();
        let cm = Registry::builtin().lookup("cm").unwrap().clone();
        fake.set_readonly(true);
        assert!(matches!(fake.delete(&cm, Some("shop"), "x", false).await, Err(ClusterError::ReadOnly)));
        assert!(matches!(fake.scale(&cm, "shop", "x", 1).await, Err(ClusterError::ReadOnly)));
        assert!(matches!(fake.cordon("n1", true).await, Err(ClusterError::ReadOnly)));
        assert!(fake.changes.lock().unwrap().is_empty());
        fake.set_readonly(false);
        fake.delete(&cm, Some("shop"), "x", false).await.unwrap();
        assert_eq!(*fake.changes.lock().unwrap(), ["delete configmaps shop/x"]);
        assert_eq!(*fake.readonly_set.lock().unwrap(), [true, false]);
    }

    #[tokio::test]
    async fn access_reviews_answer_as_configured_and_work_read_only() {
        let mut fake = FakeCluster::new();
        fake.access_denied = vec!["delete pods".into()];
        fake.access_failing = vec!["get pods/log".into()];
        fake.set_readonly(true);
        let ask = |verb: &str, sub: Option<&str>| crate::model::access::Check {
            verb: verb.into(),
            group: String::new(),
            resource: "pods".into(),
            subresource: sub.map(Into::into),
            namespace: Some("shop".into()),
        };
        assert!(fake.can_i(&ask("get", None)).await.unwrap().allowed);
        assert!(!fake.can_i(&ask("delete", None)).await.unwrap().allowed);
        assert!(fake.can_i(&ask("get", Some("log"))).await.is_err());
        assert!(fake.changes.lock().unwrap().is_empty(), "a review changes nothing");
        assert_eq!(fake.access_asked.lock().unwrap().len(), 3);
    }
}
