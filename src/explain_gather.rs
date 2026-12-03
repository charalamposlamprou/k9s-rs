//! Collects what [`crate::model::explain::explain`] needs: the object, its
//! pods or child jobs, and the events about all of them.

use std::collections::HashSet;

use k8s_openapi::api::core::v1::{Event, Pod};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use kube::core::DynamicObject;
use serde::de::DeserializeOwned;

use crate::app::ObjectRef;
use crate::cluster::Cluster;
use crate::model::columns::selector_string;
use crate::model::explain::ExplainInput;
use crate::model::registry::{Registry, ResourceKind};

/// The kinds [`gather`] looks up besides the target's own, so an effect can
/// carry them to the runtime, which has no registry.
#[derive(Debug, Clone)]
pub struct ExplainKinds {
    pub pods: ResourceKind,
    pub jobs: ResourceKind,
    pub events: ResourceKind,
}

impl ExplainKinds {
    /// From `registry`, falling back to the builtin kinds.
    pub fn from_registry(registry: &Registry) -> Self {
        let builtin = Registry::builtin();
        let find = |name: &str| registry.lookup(name).or_else(|| builtin.lookup(name)).cloned().expect("builtin");
        Self { pods: find("pods"), jobs: find("jobs"), events: find("events") }
    }

    /// A registry of just these, for [`gather`].
    pub fn registry(&self) -> Registry {
        Registry::new(vec![self.pods.clone(), self.jobs.clone(), self.events.clone()])
    }
}

/// Everything [`explain`](crate::model::explain::explain) reads about
/// `target`. The target is fetched first, so a deleted object is an error
/// (its message) rather than a report on stale data. Pods that can't be
/// listed fail the report; events that can't are left out (a missing RBAC
/// grant shouldn't hide the rest).
pub async fn gather(
    cluster: &dyn Cluster,
    registry: &Registry,
    target: &ObjectRef,
    now: i64,
) -> Result<ExplainInput, String> {
    let obj = cluster.get(&target.kind, target.namespace.as_deref(), &target.name).await.map_err(|e| e.to_string())?;
    let namespace = obj.metadata.namespace.clone().or_else(|| target.namespace.clone());
    let kind = obj.types.as_ref().map_or("", |t| t.kind.as_str()).to_owned();
    let pods_kind = registry.lookup("pods").ok_or("pods are not served")?;

    let mut children = Vec::new();
    let pods = match kind.as_str() {
        "Deployment" | "StatefulSet" | "ReplicaSet" | "DaemonSet" | "Job" => {
            pods_of(cluster, pods_kind, namespace.as_deref(), &obj).await?
        }
        "CronJob" => {
            let jobs_kind = registry.lookup("jobs").ok_or("jobs are not served")?;
            children = owned_jobs(cluster, jobs_kind, namespace.as_deref(), &obj).await?;
            match children.first() {
                Some(newest) => pods_of(cluster, pods_kind, namespace.as_deref(), newest).await?,
                None => Vec::new(),
            }
        }
        _ => Vec::new(),
    };

    let uids: HashSet<String> = std::iter::once(&obj)
        .chain(&children)
        .filter_map(|o| o.metadata.uid.clone())
        .chain(pods.iter().filter_map(|p| p.metadata.uid.clone()))
        .collect();
    let events = events_about(cluster, registry, namespace.as_deref(), &uids).await;
    Ok(ExplainInput { target: obj, pods, children, events, now })
}

fn typed<K: DeserializeOwned>(obj: &DynamicObject) -> Option<K> {
    serde_json::to_value(obj).ok().and_then(|v| serde_json::from_value(v).ok())
}

/// The pods `owner`'s `spec.selector` picks. No selector, no pods: an empty
/// one would match every pod in the namespace.
async fn pods_of(
    cluster: &dyn Cluster,
    pods: &ResourceKind,
    namespace: Option<&str>,
    owner: &DynamicObject,
) -> Result<Vec<Pod>, String> {
    let selector = owner
        .data
        .pointer("/spec/selector")
        .and_then(|v| serde_json::from_value::<LabelSelector>(v.clone()).ok())
        .and_then(|s| selector_string(&s));
    let Some(selector) = selector else { return Ok(Vec::new()) };
    let listed =
        cluster.list(pods, namespace, Some(&selector), None).await.map_err(|e| format!("listing pods: {e}"))?;
    Ok(listed.iter().filter_map(typed).collect())
}

/// The jobs a CronJob created, newest first.
async fn owned_jobs(
    cluster: &dyn Cluster,
    jobs: &ResourceKind,
    namespace: Option<&str>,
    cronjob: &DynamicObject,
) -> Result<Vec<DynamicObject>, String> {
    let Some(uid) = cronjob.metadata.uid.as_deref() else { return Ok(Vec::new()) };
    let mut owned: Vec<_> = cluster
        .list(jobs, namespace, None, None)
        .await
        .map_err(|e| format!("listing jobs: {e}"))?
        .into_iter()
        .filter(|j| j.metadata.owner_references.iter().flatten().any(|o| o.uid == uid))
        .collect();
    owned.sort_by(|a, b| b.metadata.creation_timestamp.cmp(&a.metadata.creation_timestamp));
    Ok(owned)
}

/// With at most this many uids, one server-side `events_for` each is cheaper
/// than listing (and filtering) every event of the namespace.
const FEW_UIDS: usize = 10;

/// Events whose involved object has one of `uids`. A few uids are looked up
/// one by one through the field selector; many (a big workload) take one
/// list of the namespace's events, filtered before they are converted.
async fn events_about(
    cluster: &dyn Cluster,
    registry: &Registry,
    namespace: Option<&str>,
    uids: &HashSet<String>,
) -> Vec<Event> {
    if let (Some(ns), Some(kind)) = (namespace, registry.lookup("events"))
        && uids.len() > FEW_UIDS
    {
        return match cluster.list(kind, Some(ns), None, None).await {
            Ok(list) => list
                .iter()
                .filter(|o| {
                    o.data.pointer("/involvedObject/uid").and_then(|u| u.as_str()).is_some_and(|u| uids.contains(u))
                })
                .filter_map(typed::<Event>)
                .collect(),
            Err(e) => {
                tracing::warn!("events in {ns}: {e}");
                Vec::new()
            }
        };
    }
    let mut all = Vec::new();
    for uid in uids {
        match cluster.events_for(namespace, uid).await {
            Ok(list) => all.extend(list),
            Err(e) => tracing::warn!("events for {uid}: {e}"),
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::fake::FakeCluster;
    use serde_json::json;

    fn obj(v: serde_json::Value) -> DynamicObject {
        serde_json::from_value(v).unwrap()
    }

    fn pod(name: &str, uid: &str, app: &str) -> DynamicObject {
        obj(json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": "shop", "uid": uid, "labels": {"app": app}}}))
    }

    fn event(uid: &str, reason: &str) -> DynamicObject {
        obj(json!({"apiVersion": "v1", "kind": "Event",
            "metadata": {"name": format!("ev-{uid}-{reason}"), "namespace": "shop"},
            "involvedObject": {"uid": uid, "kind": "Pod", "name": "x"},
            "reason": reason, "type": "Warning", "message": "m"}))
    }

    fn target(registry: &Registry, plural: &str, name: &str) -> ObjectRef {
        let kind = registry.lookup(plural).unwrap().clone();
        let namespace = kind.namespaced.then(|| "shop".to_owned());
        ObjectRef { kind, namespace, name: name.into() }
    }

    #[tokio::test]
    async fn gather_a_deployment_collects_its_pods_and_their_events() {
        let mut c = FakeCluster::new();
        c.insert(
            "deployments",
            obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "web", "namespace": "shop", "uid": "d1"},
                "spec": {"selector": {"matchLabels": {"app": "web"}}}})),
        );
        c.insert("pods", pod("web-1", "p1", "web"));
        c.insert("pods", pod("web-2", "p2", "web"));
        c.insert("pods", pod("db-1", "p3", "db"));
        for (uid, reason) in [("d1", "ScalingReplicaSet"), ("p1", "BackOff"), ("p2", "Failed"), ("p3", "Unhealthy")] {
            c.events.push(typed(&event(uid, reason)).unwrap());
        }
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "deploy", "web"), 42).await.unwrap();
        assert_eq!(input.now, 42);
        assert_eq!(input.target.metadata.name.as_deref(), Some("web"));
        let mut pods: Vec<_> = input.pods.iter().filter_map(|p| p.metadata.name.clone()).collect();
        pods.sort();
        assert_eq!(pods, ["web-1", "web-2"], "the other pod is not selected");
        let mut reasons: Vec<_> = input.events.iter().filter_map(|e| e.reason.clone()).collect();
        reasons.sort();
        assert_eq!(reasons, ["BackOff", "Failed", "ScalingReplicaSet"], "the db pod's event is left out");
    }

    #[tokio::test]
    async fn gather_reports_a_missing_object() {
        let c = FakeCluster::new();
        let registry = Registry::builtin();
        let err = gather(&c, &registry, &target(&registry, "pods", "gone"), 0).await.err().unwrap();
        assert!(err.contains("not found"), "{err}");
    }

    #[tokio::test]
    async fn gather_a_cronjob_takes_the_newest_owned_jobs_pods() {
        let mut c = FakeCluster::new();
        c.insert(
            "cronjobs",
            obj(json!({"apiVersion": "batch/v1", "kind": "CronJob",
                "metadata": {"name": "nightly", "namespace": "shop", "uid": "c1"}})),
        );
        let job = |name: &str, uid: &str, owner: &str, at: &str| {
            obj(json!({"apiVersion": "batch/v1", "kind": "Job",
                "metadata": {"name": name, "namespace": "shop", "uid": uid, "creationTimestamp": at,
                    "ownerReferences": [{"apiVersion": "batch/v1", "kind": "CronJob", "name": "x", "uid": owner}]},
                "spec": {"selector": {"matchLabels": {"controller-uid": uid}}}}))
        };
        c.insert("jobs", job("nightly-1", "j1", "c1", "2026-01-01T00:00:00Z"));
        c.insert("jobs", job("nightly-2", "j2", "c1", "2026-01-02T00:00:00Z"));
        c.insert("jobs", job("other", "j3", "zzz", "2026-01-03T00:00:00Z"));
        c.insert("pods", pod("nightly-1-a", "pa", "x"));
        let mut newest = pod("nightly-2-a", "pb", "x");
        newest.metadata.labels = Some([("controller-uid".to_owned(), "j2".to_owned())].into());
        c.insert("pods", newest);
        c.events.push(typed(&event("j2", "BackoffLimitExceeded")).unwrap());
        c.events.push(typed(&event("j1", "Old")).unwrap());
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "cj", "nightly"), 0).await.unwrap();
        let jobs: Vec<_> = input.children.iter().filter_map(|j| j.metadata.name.clone()).collect();
        assert_eq!(jobs, ["nightly-2", "nightly-1"], "owned jobs, newest first");
        let pods: Vec<_> = input.pods.iter().filter_map(|p| p.metadata.name.clone()).collect();
        assert_eq!(pods, ["nightly-2-a"]);
        assert!(input.events.iter().any(|e| e.reason.as_deref() == Some("BackoffLimitExceeded")));
    }

    #[tokio::test]
    async fn gather_a_pod_takes_only_its_own_events() {
        let mut c = FakeCluster::new();
        c.insert("pods", pod("web-1", "p1", "web"));
        c.events.push(typed(&event("p1", "BackOff")).unwrap());
        c.events.push(typed(&event("p2", "Other")).unwrap());
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        assert!(input.pods.is_empty());
        assert_eq!(input.events.len(), 1);
    }

    #[tokio::test]
    async fn gather_with_few_uids_asks_the_server_per_uid_not_the_namespace() {
        let mut c = FakeCluster::new();
        c.insert("pods", pod("web-1", "p1", "web"));
        c.events.push(typed(&event("p1", "BackOff")).unwrap());
        // Only in the store, so only a namespace list would find it.
        c.insert("events", event("p1", "ListedOnly"));
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        let reasons: Vec<_> = input.events.iter().filter_map(|e| e.reason.as_deref()).collect();
        assert_eq!(reasons, ["BackOff"]);
    }

    #[tokio::test]
    async fn gather_with_many_uids_lists_the_namespace_and_filters_before_converting() {
        let c = FakeCluster::new();
        c.insert(
            "deployments",
            obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "web", "namespace": "shop", "uid": "d1"},
                "spec": {"selector": {"matchLabels": {"app": "web"}}}})),
        );
        for i in 0..12 {
            c.insert("pods", pod(&format!("web-{i}"), &format!("p{i}"), "web"));
        }
        c.insert("events", event("p11", "BackOff"));
        c.insert("events", event("zz", "Other"));
        // Not even an event: converting it would fail, so it must be filtered first.
        c.insert(
            "events",
            obj(json!({"apiVersion": "v1", "kind": "Event", "metadata": {"name": "junk", "namespace": "shop"},
            "involvedObject": {"uid": "zz"}, "count": "not a number"})),
        );
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "deploy", "web"), 0).await.unwrap();
        assert_eq!(input.pods.len(), 12);
        let reasons: Vec<_> = input.events.iter().filter_map(|e| e.reason.as_deref()).collect();
        assert_eq!(reasons, ["BackOff"]);
    }

    #[tokio::test]
    async fn gather_a_node_looks_its_events_up_by_uid() {
        let mut c = FakeCluster::new();
        c.insert("nodes", obj(json!({"apiVersion": "v1", "kind": "Node", "metadata": {"name": "n1", "uid": "n-uid"}})));
        c.events.push(
            serde_json::from_value(
                json!({"metadata": {"name": "e"}, "involvedObject": {"uid": "n-uid"}, "reason": "NodeNotReady"}),
            )
            .unwrap(),
        );
        c.events.push(
            serde_json::from_value(
                json!({"metadata": {"name": "f"}, "involvedObject": {"uid": "zz"}, "reason": "Other"}),
            )
            .unwrap(),
        );
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "no", "n1"), 0).await.unwrap();
        assert!(input.pods.is_empty());
        let reasons: Vec<_> = input.events.iter().filter_map(|e| e.reason.as_deref()).collect();
        assert_eq!(reasons, ["NodeNotReady"]);
    }

    #[tokio::test]
    async fn fake_list_filters_by_namespace_and_equality_labels() {
        let c = FakeCluster::new();
        c.insert("pods", pod("a", "1", "web"));
        let mut other_ns = pod("b", "2", "web");
        other_ns.metadata.namespace = Some("other".into());
        c.insert("pods", other_ns);
        let registry = Registry::builtin();
        let pods = registry.lookup("pods").unwrap();
        assert_eq!(c.list(pods, Some("shop"), Some("app=web"), None).await.unwrap().len(), 1);
        assert_eq!(c.list(pods, None, Some("app=web"), None).await.unwrap().len(), 2);
        assert_eq!(c.list(pods, None, Some("app=db"), None).await.unwrap().len(), 0);
        assert_eq!(c.list(pods, None, Some("app=web,tier=x"), None).await.unwrap().len(), 0);
    }
}
