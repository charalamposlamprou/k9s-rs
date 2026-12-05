//! Which pods a drain evicts, and what it leaves alone.

use k8s_openapi::api::core::v1::Pod;

/// What draining a node does.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DrainPlan {
    /// (namespace, name, uid) of every pod to evict; the uid tells the pod
    /// apart from a new one that takes its name (a StatefulSet's).
    pub evict: Vec<(String, String, String)>,
    /// (namespace, name, uid) of every finished pod (Succeeded, Failed) to
    /// delete, as `kubectl drain` does; nothing evicts what isn't running.
    pub finished: Vec<(String, String, String)>,
    /// Skipped: managed by a DaemonSet, which would put them right back.
    pub daemonset: usize,
    /// Skipped: static (mirror) pods, which the kubelet owns.
    pub mirror: usize,
    /// Skipped: already being deleted.
    pub terminating: usize,
    /// Among `evict`: pods with an emptyDir volume, whose data is lost.
    pub emptydir: usize,
    /// Among `evict`: pods with no controller, which nothing recreates.
    pub unmanaged: usize,
}

/// "1 pod", "2 pods"; `noun` is what a pod is called, e.g. "static pod".
pub fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

impl DrainPlan {
    /// What the drain leaves alone, e.g. "2 DaemonSet pods and 1 static pod";
    /// `None` if it leaves nothing.
    pub fn skipped(&self) -> Option<String> {
        let parts: Vec<String> =
            [(self.daemonset, "DaemonSet pod"), (self.mirror, "static pod"), (self.terminating, "terminating pod")]
                .into_iter()
                .filter(|(n, _)| *n > 0)
                .map(|(n, noun)| count(n, noun))
                .collect();
        match &parts[..] {
            [] => None,
            [rest @ .., last] if !rest.is_empty() => Some(format!("{} and {last}", rest.join(", "))),
            [one] => Some(one.clone()),
            _ => unreachable!(),
        }
    }
}

const MIRROR: &str = "kubernetes.io/config.mirror";

/// Plans the drain of a node from the pods on it. Finished pods
/// (Succeeded, Failed) are deleted rather than evicted, unless a DaemonSet
/// or the kubelet owns them.
pub fn drain_plan(pods: &[Pod]) -> DrainPlan {
    let mut plan = DrainPlan::default();
    for pod in pods {
        if pod.metadata.deletion_timestamp.is_some() {
            plan.terminating += 1;
            continue;
        }
        let owners = pod.metadata.owner_references.as_deref().unwrap_or_default();
        if owners.iter().any(|o| o.kind == "DaemonSet") {
            plan.daemonset += 1;
            continue;
        }
        if pod.metadata.annotations.as_ref().is_some_and(|a| a.contains_key(MIRROR)) {
            plan.mirror += 1;
            continue;
        }
        let meta = &pod.metadata;
        let id = || {
            (
                meta.namespace.clone().unwrap_or_default(),
                meta.name.clone().unwrap_or_default(),
                meta.uid.clone().unwrap_or_default(),
            )
        };
        let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
        if matches!(phase, Some("Succeeded" | "Failed")) {
            plan.finished.push(id());
            continue;
        }
        let emptydir = pod.spec.as_ref().is_some_and(|s| s.volumes.iter().flatten().any(|v| v.empty_dir.is_some()));
        plan.emptydir += usize::from(emptydir);
        plan.unmanaged += usize::from(!owners.iter().any(|o| o.controller == Some(true)));
        plan.evict.push(id());
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod(v: serde_json::Value) -> Pod {
        let mut base = json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "p", "namespace": "shop"}});
        for (k, val) in v.as_object().unwrap() {
            if k == "metadata" {
                for (mk, mv) in val.as_object().unwrap() {
                    base["metadata"][mk] = mv.clone();
                }
            } else {
                base[k] = val.clone();
            }
        }
        serde_json::from_value(base).unwrap()
    }

    fn owned(kind: &str, controller: bool) -> serde_json::Value {
        json!({"metadata": {"ownerReferences": [{"apiVersion": "apps/v1", "kind": kind, "name": "o", "uid": "u", "controller": controller}]}})
    }

    #[test]
    fn evicts_ordinary_pods() {
        let mut p = pod(owned("ReplicaSet", true));
        p.metadata.uid = Some("u-1".into());
        let plan = drain_plan(&[p]);
        assert_eq!(plan, DrainPlan { evict: vec![("shop".into(), "p".into(), "u-1".into())], ..DrainPlan::default() });
    }

    #[test]
    fn skips_daemonset_and_mirror_pods() {
        let ds = pod(owned("DaemonSet", true));
        let mirror = pod(json!({"metadata": {"annotations": {"kubernetes.io/config.mirror": "abc"}}}));
        let plan = drain_plan(&[ds.clone(), ds, mirror]);
        assert_eq!(plan, DrainPlan { daemonset: 2, mirror: 1, ..DrainPlan::default() });
    }

    #[test]
    fn finished_pods_are_removed_unless_a_daemonset_or_the_kubelet_owns_them() {
        let done = pod(json!({"metadata": {"name": "done", "uid": "u-d"}, "status": {"phase": "Succeeded"}}));
        let failed = pod(json!({"metadata": {"name": "failed", "uid": "u-f"}, "status": {"phase": "Failed"}}));
        let mut ds_done = pod(owned("DaemonSet", true));
        ds_done.status = Some(serde_json::from_value(json!({"phase": "Succeeded"})).unwrap());
        let mirror_failed = pod(json!({
            "metadata": {"annotations": {"kubernetes.io/config.mirror": "abc"}}, "status": {"phase": "Failed"}
        }));
        let plan = drain_plan(&[done, failed, ds_done, mirror_failed]);
        assert_eq!(
            plan,
            DrainPlan {
                finished: vec![
                    ("shop".into(), "done".into(), "u-d".into()),
                    ("shop".into(), "failed".into(), "u-f".into())
                ],
                daemonset: 1,
                mirror: 1,
                ..DrainPlan::default()
            }
        );
    }

    #[test]
    fn skips_terminating_pods_and_words_the_skips() {
        let gone = pod(json!({"metadata": {"deletionTimestamp": "2026-01-01T00:00:00Z"}}));
        let plan = drain_plan(&[gone]);
        assert_eq!(plan, DrainPlan { terminating: 1, ..DrainPlan::default() });
        assert_eq!(plan.skipped().unwrap(), "1 terminating pod");
        let all = DrainPlan { daemonset: 2, mirror: 1, terminating: 3, ..DrainPlan::default() };
        assert_eq!(all.skipped().unwrap(), "2 DaemonSet pods, 1 static pod and 3 terminating pods");
        assert_eq!(DrainPlan::default().skipped(), None);
    }

    #[test]
    fn counts_emptydir_and_unmanaged_pods_among_those_evicted() {
        let scratch = pod(
            json!({"spec": {"containers": [], "volumes": [{"name": "v", "emptyDir": {}}]}, "metadata": owned("ReplicaSet", true)["metadata"]}),
        );
        let bare = pod(json!({}));
        let non_controller = pod(owned("Foo", false));
        let secret_vol = pod(
            json!({"spec": {"containers": [], "volumes": [{"name": "v", "secret": {"secretName": "s"}}]}, "metadata": owned("ReplicaSet", true)["metadata"]}),
        );
        let plan = drain_plan(&[scratch, bare, non_controller, secret_vol]);
        assert_eq!((plan.evict.len(), plan.emptydir, plan.unmanaged), (4, 1, 2));
    }

    #[test]
    fn a_node_of_only_daemonset_pods_evicts_nothing() {
        let plan = drain_plan(&[pod(owned("DaemonSet", true))]);
        assert!(plan.evict.is_empty());
        assert_eq!(plan.daemonset, 1);
    }
}
