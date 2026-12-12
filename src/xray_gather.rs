//! Fetches what an Xray tree ([`crate::model::xray`]) is built from: one
//! list per kind it needs, per namespace, at most [`PARALLEL`] at a time,
//! each bounded by [`LIST_TIMEOUT`]. A list that fails (forbidden, say) is
//! a note at the top of the tree, which is built from the rest. Secrets are
//! only ever listed as metadata: their data never comes.

use std::collections::BTreeSet;
use std::time::Duration;

use futures::StreamExt;
use kube::core::DynamicObject;
use serde_json::Value;

use crate::cluster::{Cluster, ClusterError};
use crate::model::argo::remote_cluster;
use crate::model::registry::{ObjectRef, Registry, ResourceKind};
use crate::model::xray::{Objects, known_kind, needs};

/// How long one list (or the get of an app) may take.
pub const LIST_TIMEOUT: Duration = Duration::from_secs(5);
/// Lists in flight at once.
pub const PARALLEL: usize = 16;

/// What an Xray view shows: one object's tree, or one tree per object of a
/// kind in a namespace (`None`: every namespace).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum XrayRoot {
    Object(ObjectRef),
    Forest { kind: ResourceKind, namespace: Option<String> },
}

impl XrayRoot {
    pub fn kind(&self) -> &ResourceKind {
        match self {
            XrayRoot::Object(r) => &r.kind,
            XrayRoot::Forest { kind, .. } => kind,
        }
    }
}

/// (group, kind) of everything Xray lists.
const LISTED: [(&str, &str); 14] = [
    ("", "Pod"),
    ("", "Service"),
    ("", "PersistentVolumeClaim"),
    ("", "ConfigMap"),
    ("", "ServiceAccount"),
    ("", "Secret"),
    ("apps", "ReplicaSet"),
    ("apps", "Deployment"),
    ("apps", "StatefulSet"),
    ("apps", "DaemonSet"),
    ("batch", "Job"),
    ("batch", "CronJob"),
    ("argoproj.io", "Rollout"),
    ("argoproj.io", "Application"),
];

/// The kinds Xray lists that the cluster serves, so an effect can carry
/// them to the runtime, which has no registry. Rollouts and Applications
/// only when discovery found them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct XrayKinds {
    pub kinds: Vec<ResourceKind>,
}

impl XrayKinds {
    pub fn from_registry(registry: &Registry) -> Self {
        let builtin = Registry::builtin();
        let kinds = LISTED
            .iter()
            .filter_map(|(g, k)| registry.lookup_kind(g, k).or_else(|| builtin.lookup_kind(g, k)).cloned())
            .collect();
        Self { kinds }
    }

    fn get(&self, group: &str, plural: &str) -> Option<&ResourceKind> {
        self.kinds.iter().find(|k| k.is(group, plural))
    }
}

/// What to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XrayRequest {
    pub root: XrayRoot,
    /// Child apps opened with `space`: their resources' namespaces too.
    pub apps: Vec<ObjectRef>,
    /// Namespaces fetched before (`None`: all of them), not listed again.
    pub skip: BTreeSet<Option<String>>,
    pub kinds: XrayKinds,
}

/// What came back.
#[derive(Debug, Default)]
pub struct Gathered {
    pub objects: Objects,
    /// `can't list rollouts: forbidden`, one per kind.
    pub notes: Vec<String>,
    /// The namespaces listed (`None`: all), skipped ones included.
    pub namespaces: BTreeSet<Option<String>>,
}

/// Fetches what `req` needs. An Application root that can't be read is an
/// error (there's nothing to show); any list that fails or takes longer
/// than [`LIST_TIMEOUT`] is a note. Bounded by its steps, so it needs no
/// outer timeout sized to a guess: the root's get or list, the opened apps'
/// gets (in parallel), then ceil(lists / [`PARALLEL`]) rounds of lists, each
/// step at most [`LIST_TIMEOUT`].
pub async fn gather(cluster: &dyn Cluster, req: &XrayRequest) -> Result<Gathered, String> {
    let mut out = Gathered::default();
    let root_kind = req.root.kind();
    let is_app = |k: &ResourceKind| k.is("argoproj.io", "applications");
    let mut wanted: Vec<(String, String)> = needs(root_kind);
    let mut namespaces: BTreeSet<Option<String>> = BTreeSet::new();
    let mut apps: Vec<DynamicObject> = Vec::new();
    let skipped = |ns: &Option<String>| req.skip.contains(&None) || req.skip.contains(ns);
    // The apps of a forest's namespace, listed first to learn where their
    // resources are: not listed again with the rest.
    let mut apps_listed_in: Option<Option<String>> = None;
    match &req.root {
        XrayRoot::Object(r) if is_app(&r.kind) => {
            let app = get(cluster, r).await.map_err(|e| format!("{}/{}: {e}", r.kind.kind, r.name))?;
            apps.push(app);
        }
        XrayRoot::Object(r) => {
            namespaces.insert(r.namespace.clone());
        }
        XrayRoot::Forest { kind, namespace } if is_app(kind) && namespace.is_some() => {
            if !skipped(namespace) {
                match bounded(cluster.list(kind, namespace.as_deref(), None, None)).await {
                    Ok(list) => {
                        out.objects.add_list(kind, list.iter().cloned());
                        apps.extend(list);
                    }
                    Err(e) => out.notes.push(note(kind, &e)),
                }
                apps_listed_in = Some(namespace.clone());
            }
            namespaces.insert(namespace.clone());
        }
        XrayRoot::Forest { namespace, .. } => {
            namespaces.insert(namespace.clone());
        }
    }
    let opened: Vec<_> = futures::stream::iter(req.apps.iter().cloned())
        .map(|r| async move {
            let res = get(cluster, &r).await;
            (r, res)
        })
        .buffer_unordered(PARALLEL)
        .collect()
        .await;
    for (r, res) in opened {
        match res {
            Ok(app) => apps.push(app),
            Err(e) => out.notes.push(format!("can't read {} {}: {e}", r.kind.kind, r.name)),
        }
    }
    if !apps.is_empty() {
        for (g, p) in needs(&known_kind("argoproj.io", "Application")) {
            if !wanted.contains(&(g.clone(), p.clone())) {
                wanted.push((g, p));
            }
        }
    }
    for app in &apps {
        namespaces.extend(app_namespaces(app).into_iter().map(Some));
    }
    if namespaces.contains(&None) {
        namespaces = BTreeSet::from([None]);
    }
    let todo: Vec<&Option<String>> = namespaces.iter().filter(|ns| !skipped(ns)).collect();
    // A Secret is never listed whole: its names are its metadata.
    let secrets = matches!(&req.root, XrayRoot::Forest { kind, .. } if kind.is("", "secrets"));
    let mut jobs: Vec<(ResourceKind, Option<String>, bool)> = Vec::new();
    for ns in &todo {
        for (g, p) in &wanted {
            let again = apps_listed_in.as_ref() == Some(*ns);
            if let Some(kind) = req.kinds.get(g, p).filter(|k| !(k.is("", "secrets") || is_app(k) && again)) {
                jobs.push((kind.clone(), (*ns).clone(), false));
            }
        }
        if secrets && let Some(kind) = req.kinds.get("", "secrets") {
            jobs.push((kind.clone(), (*ns).clone(), true));
        }
    }
    let results: Vec<_> = futures::stream::iter(jobs)
        .map(|(kind, ns, meta)| async move {
            let res = if meta {
                bounded(cluster.list_metadata(&kind, ns.as_deref())).await
            } else {
                bounded(cluster.list(&kind, ns.as_deref(), None, None)).await
            };
            (kind, res)
        })
        .buffer_unordered(PARALLEL)
        .collect()
        .await;
    for (kind, res) in results {
        match res {
            Ok(items) => out.objects.add_list(&kind, items),
            Err(e) => {
                let n = note(&kind, &e);
                if !out.notes.contains(&n) {
                    out.notes.push(n);
                }
            }
        }
    }
    // An app read but not listed (its namespace's list refused): still shown.
    if let Some(kind) = req.kinds.get("argoproj.io", "applications") {
        let listed = out.objects.list(&kind.group, &kind.kind);
        let missing: Vec<DynamicObject> = apps
            .into_iter()
            .filter(|a| !listed.iter().any(|l| l.metadata.uid.is_some() && l.metadata.uid == a.metadata.uid))
            .collect();
        out.objects.add_list(kind, missing);
    }
    out.notes.sort();
    out.namespaces = namespaces;
    Ok(out)
}

async fn get(cluster: &dyn Cluster, r: &ObjectRef) -> Result<DynamicObject, String> {
    bounded(cluster.get(&r.kind, r.namespace.as_deref(), &r.name)).await
}

/// `fut`, or `timed out` after [`LIST_TIMEOUT`].
async fn bounded<T>(fut: impl Future<Output = Result<T, ClusterError>>) -> Result<T, String> {
    match tokio::time::timeout(LIST_TIMEOUT, fut).await {
        Ok(res) => res.map_err(|e| reason(&e)),
        Err(_) => Err("timed out".to_owned()),
    }
}

/// Why a request failed, short: `forbidden` for an RBAC refusal.
fn reason(e: &ClusterError) -> String {
    let text = e.to_string();
    if let ClusterError::Kube(kube::Error::Api(s)) = e
        && s.code == 403
    {
        return "forbidden".to_owned();
    }
    if text.contains("is forbidden") { "forbidden".to_owned() } else { text }
}

fn note(kind: &ResourceKind, reason: &str) -> String {
    format!("can't list {}: {reason}", kind.plural)
}

/// The namespaces an app's resources live in, and its own (its child apps
/// are there); none of a remote app's resources are here.
pub fn app_namespaces(app: &DynamicObject) -> BTreeSet<String> {
    let mut out: BTreeSet<String> = app.metadata.namespace.iter().cloned().collect();
    if remote_cluster(app).is_some() {
        return out;
    }
    let resources = app.data.pointer("/status/resources").and_then(Value::as_array);
    for r in resources.into_iter().flatten() {
        if let Some(ns) = r.get("namespace").and_then(Value::as_str).filter(|ns| !ns.is_empty()) {
            out.insert(ns.to_owned());
        }
    }
    out
}

#[cfg(test)]
mod tests;
