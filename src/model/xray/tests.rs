use serde_json::{Value, json};

use super::*;

const NS: &str = "shop";
const RO_REV: &str = "rollout.argoproj.io/revision";
const DP_REV: &str = "deployment.kubernetes.io/revision";

pub(crate) fn obj(v: Value) -> DynamicObject {
    serde_json::from_value(v).unwrap()
}

fn oref(group: &str, kind: &str, name: &str) -> ObjectRef {
    ObjectRef { kind: known_kind(group, kind), namespace: Some(NS.into()), name: name.into() }
}

/// Metadata as the cluster has it: uid `uid-<name>`, owned by `owner`
/// (kind, name) through its uid `uid-<owner name>`.
pub(crate) fn meta(name: &str, owner: Option<(&str, &str)>, labels: Value) -> Value {
    let mut m = json!({"name": name, "namespace": NS, "uid": format!("uid-{name}"), "labels": labels,
        "creationTimestamp": "2026-12-01T10:00:00Z"});
    if let Some((kind, owner)) = owner {
        let api = match kind {
            "Rollout" => "argoproj.io/v1alpha1",
            "Job" | "CronJob" => "batch/v1",
            "Node" => "v1",
            "ReplicaSet" | "Deployment" | "StatefulSet" | "DaemonSet" => "apps/v1",
            _ => "example.com/v1",
        };
        m["ownerReferences"] = json!([{"apiVersion": api, "kind": kind, "name": owner, "uid": format!("uid-{owner}"), "controller": true}]);
    }
    m
}

pub(crate) fn container(name: &str) -> Value {
    json!({"name": name, "image": format!("{name}:1")})
}

/// A pod spec: the containers given, plus the auto-injected token volume.
pub(crate) fn pod_spec(containers: Value) -> Value {
    let mut containers = containers;
    let token = json!({"name": "kube-api-access-x7k2p", "mountPath": "/var/run/secrets/kubernetes.io/serviceaccount"});
    for c in containers.as_array_mut().unwrap() {
        match c["volumeMounts"].as_array_mut() {
            Some(mounts) => mounts.push(token.clone()),
            None => c["volumeMounts"] = json!([token.clone()]),
        }
    }
    json!({"serviceAccountName": "default", "containers": containers, "volumes": [
        {"name": "kube-api-access-x7k2p", "projected": {"sources": [
            {"serviceAccountToken": {"path": "token"}},
            {"configMap": {"name": "kube-root-ca.crt", "items": [{"key": "ca.crt", "path": "ca.crt"}]}}]}}]})
}

pub(crate) fn running(names: &[&str]) -> Value {
    let statuses: Vec<Value> = names
        .iter()
        .map(|n| json!({"name": n, "ready": true, "restartCount": 0, "state": {"running": {"startedAt": "2026-12-01T10:00:00Z"}}}))
        .collect();
    json!({"phase": "Running", "containerStatuses": statuses})
}

pub(crate) fn crashing(name: &str) -> Value {
    json!({"phase": "Running", "containerStatuses": [{"name": name, "ready": false, "restartCount": 7,
        "state": {"waiting": {"reason": "CrashLoopBackOff"}}}]})
}

pub(crate) fn pod(name: &str, owner: Option<(&str, &str)>, labels: Value, spec: Value, status: Value) -> DynamicObject {
    obj(
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": meta(name, owner, labels), "spec": spec, "status": status}),
    )
}

pub(crate) fn simple_pod(name: &str, owner: Option<(&str, &str)>, labels: Value) -> DynamicObject {
    pod(name, owner, labels, pod_spec(json!([container("app")])), running(&["app"]))
}

/// A Service; its uid apart from its namesake workload's, as in a cluster.
pub(crate) fn service(name: &str, selector: Value, type_: &str) -> DynamicObject {
    let mut m = meta(name, None, json!({}));
    m["uid"] = json!(format!("uid-svc-{name}"));
    obj(json!({"apiVersion": "v1", "kind": "Service", "metadata": m,
        "spec": {"type": type_, "selector": selector, "clusterIP": "10.0.0.1"}}))
}

pub(crate) fn rs(
    name: &str,
    owner: (&str, &str),
    revision: (&str, &str),
    labels: Value,
    replicas: i64,
    ready: i64,
) -> DynamicObject {
    let mut annotations = serde_json::Map::new();
    annotations.insert(revision.0.into(), json!(revision.1));
    let mut m = meta(name, Some(owner), labels.clone());
    m["annotations"] = Value::Object(annotations);
    obj(json!({"apiVersion": "apps/v1", "kind": "ReplicaSet", "metadata": m,
        "spec": {"replicas": replicas, "template": {"metadata": {"labels": labels}, "spec": pod_spec(json!([container("app")]))}},
        "status": {"replicas": replicas, "readyReplicas": ready, "availableReplicas": ready}}))
}

fn labels(nodes: &[Node]) -> Vec<&str> {
    nodes.iter().map(|n| n.label.as_str()).collect()
}

/// The first node, depth first, whose label is `label`.
fn find<'a>(n: &'a Node, label: &str) -> &'a Node {
    fn go<'a>(n: &'a Node, label: &str) -> Option<&'a Node> {
        if n.label == label {
            return Some(n);
        }
        n.children.iter().find_map(|c| go(c, label))
    }
    go(n, label).unwrap_or_else(|| panic!("no {label:?} in\n{}", render(std::slice::from_ref(n)).join("\n")))
}

fn has(n: &Node, label: &str) -> bool {
    n.label == label || n.children.iter().any(|c| has(c, label))
}

/// The tree as text, the way the view draws it (without colour).
fn render(roots: &[Node]) -> Vec<String> {
    flatten(roots, "", false).iter().map(|f| line(roots, f)).collect()
}

fn line(roots: &[Node], f: &Flat) -> String {
    let n = node(roots, &f.node_path).unwrap();
    let mut s = String::new();
    for (i, last) in f.last.iter().enumerate().skip(1) {
        let end = i == f.last.len() - 1;
        s.push_str(match (end, *last) {
            (true, true) => "└─ ",
            (true, false) => "├─ ",
            (false, true) => "   ",
            (false, false) => "│  ",
        });
    }
    s.push_str(&n.label);
    if !n.state.is_empty() {
        s.push_str(&format!("  {}", n.state));
    }
    if let Some(how) = &n.how {
        s.push_str(&format!("  [{how}]"));
    }
    if n.collapsed && !n.children.is_empty() {
        s.push_str("  (+)");
    }
    s
}

// ---- a Rollout mid-canary (Review Focus 1) ----

pub(crate) fn rollout() -> DynamicObject {
    obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": meta("web", None, json!({})),
        "spec": {"replicas": 4, "selector": {"matchLabels": {"app": "web"}},
            "template": {"metadata": {"labels": {"app": "web"}}, "spec": pod_spec(json!([container("app")]))},
            "strategy": {"canary": {"canaryService": "web-canary", "stableService": "web-stable",
                "steps": [{"setWeight": 20}, {"pause": {}}, {"setWeight": 50}, {"pause": {}}]}}},
        "status": {"stableRS": "aaa111", "currentPodHash": "bbb222", "phase": "Paused", "currentStepIndex": 1,
            "replicas": 4, "updatedReplicas": 1, "availableReplicas": 4, "readyReplicas": 4,
            "pauseConditions": [{"reason": "CanaryPauseStep"}]}}))
}

pub(crate) fn rollout_objects() -> Objects {
    let hash = |h: &str| json!({"app": "web", "rollouts-pod-template-hash": h});
    let mut pods: Vec<DynamicObject> = (1..=3)
        .map(|i| simple_pod(&format!("web-aaa111-x{i}"), Some(("ReplicaSet", "web-aaa111")), hash("aaa111")))
        .collect();
    pods.push(simple_pod("web-bbb222-y1", Some(("ReplicaSet", "web-bbb222")), hash("bbb222")));
    pods.push(simple_pod("api-1", None, json!({"app": "api"})));
    Objects::default()
        .with("argoproj.io", "Rollout", vec![rollout()])
        .with(
            "apps",
            "ReplicaSet",
            vec![
                rs("web-aaa111", ("Rollout", "web"), (RO_REV, "4"), hash("aaa111"), 3, 3),
                rs("web-bbb222", ("Rollout", "web"), (RO_REV, "5"), hash("bbb222"), 1, 1),
                rs("web-ccc333", ("Rollout", "web"), (RO_REV, "3"), hash("ccc333"), 0, 0),
                rs("web-ddd444", ("Rollout", "web"), (RO_REV, "2"), hash("ddd444"), 0, 0),
            ],
        )
        .with("", "Pod", pods)
        .with(
            "",
            "Service",
            vec![
                service("web", json!({"app": "web"}), "ClusterIP"),
                service("web-stable", hash("aaa111"), "ClusterIP"),
                service("web-canary", hash("bbb222"), "ClusterIP"),
                service("web-ext", json!({"app": "web"}), "ExternalName"),
                service("no-selector", json!({}), "ClusterIP"),
                service("api", json!({"app": "api"}), "ClusterIP"),
            ],
        )
}

#[test]
fn a_canary_rollout_has_its_roles_and_the_canary_service_under_the_canary_replicaset() {
    let tree = down(&oref("argoproj.io", "Rollout", "web"), &rollout_objects());
    assert_eq!(tree.label, "Rollout web");
    assert_eq!(tree.state, "4/4 Paused, step 1/4, 20%");
    assert_eq!(tree.health, Health::Warn, "a paused canary is progressing");
    assert_eq!(
        labels(&tree.children),
        ["Service web", "ReplicaSet web-aaa111 (stable)", "ReplicaSet web-bbb222 (canary)", "2 old ReplicaSets",],
        "a Service matching every pod sits under the Rollout; ExternalName, empty selectors and others' are left out"
    );
    let stable = find(&tree, "ReplicaSet web-aaa111 (stable)");
    assert_eq!(stable.state, "3/3");
    assert_eq!(labels(&stable.children)[0], "Service web-stable");
    assert_eq!(stable.children.len(), 4, "its Service, then its three pods");
    let canary = find(&tree, "ReplicaSet web-bbb222 (canary)");
    assert_eq!(labels(&canary.children), ["Service web-canary", "Pod web-bbb222-y1"]);
    let old = find(&tree, "2 old ReplicaSets");
    assert!(old.collapsed, "old empty ReplicaSets are folded away");
    assert_eq!(labels(&old.children), ["ReplicaSet web-ccc333 (old)", "ReplicaSet web-ddd444 (old)"]);
    assert!(matches!(old.kind, NodeKind::Note(_)));
}

#[test]
fn a_blue_green_rollout_has_active_and_preview() {
    let mut objs = rollout_objects();
    let ro = &mut objs.by_kind.get_mut(&("argoproj.io".into(), "Rollout".into())).unwrap()[0];
    ro.data["spec"]["strategy"] = json!({"blueGreen": {"activeService": "web-stable", "previewService": "web-canary"}});
    ro.data["status"]["blueGreen"] = json!({"activeSelector": "aaa111", "previewSelector": "bbb222"});
    let tree = down(&oref("argoproj.io", "Rollout", "web"), &objs);
    assert!(has(&tree, "ReplicaSet web-aaa111 (active)"));
    assert!(has(&tree, "ReplicaSet web-bbb222 (preview)"));
}

// ---- a Deployment ----

pub(crate) fn deployment(name: &str, replicas: i64, spec: Value) -> DynamicObject {
    let mut m = meta(name, None, json!({}));
    m["annotations"] = json!({DP_REV: "3"});
    obj(json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": m,
        "spec": {"replicas": replicas, "selector": {"matchLabels": {"app": name}},
            "template": {"metadata": {"labels": {"app": name}}, "spec": spec}},
        "status": {"replicas": replicas, "readyReplicas": replicas, "updatedReplicas": replicas, "availableReplicas": replicas}}))
}

#[test]
fn a_deployment_has_its_current_replicaset_an_old_one_with_pods_and_folded_empty_ones() {
    let l = json!({"app": "web"});
    let objs = Objects::default()
        .with("apps", "Deployment", vec![deployment("web", 2, pod_spec(json!([container("app")])))])
        .with(
            "apps",
            "ReplicaSet",
            vec![
                rs("web-new", ("Deployment", "web"), (DP_REV, "3"), l.clone(), 1, 1),
                rs("web-mid", ("Deployment", "web"), (DP_REV, "2"), l.clone(), 1, 1),
                rs("web-old", ("Deployment", "web"), (DP_REV, "1"), l.clone(), 0, 0),
            ],
        )
        .with(
            "",
            "Pod",
            vec![
                simple_pod("web-new-a", Some(("ReplicaSet", "web-new")), l.clone()),
                pod(
                    "web-mid-b",
                    Some(("ReplicaSet", "web-mid")),
                    l.clone(),
                    pod_spec(json!([container("app")])),
                    crashing("app"),
                ),
            ],
        );
    let tree = down(&oref("apps", "Deployment", "web"), &objs);
    assert_eq!(tree.state, "2/2");
    assert_eq!(
        labels(&tree.children),
        ["ReplicaSet web-new (current)", "ReplicaSet web-mid (old)", "1 old ReplicaSet"],
        "an old ReplicaSet that still has pods stays in view"
    );
    let bad = find(&tree, "Pod web-mid-b");
    assert_eq!((bad.state.as_str(), bad.health), ("0/1 CrashLoopBackOff, 7 restarts", Health::Error));
    let c = find(&tree, "Container app");
    assert!(matches!(&c.kind, NodeKind::Container { name, init: false, .. } if name == "app"));
}

// ---- a StatefulSet with PVCs ----

#[test]
fn a_statefulset_has_its_pods_and_their_claims() {
    let l = json!({"app": "db"});
    let mut spec =
        pod_spec(json!([{"name": "pg", "image": "pg:16", "volumeMounts": [{"name": "data", "mountPath": "/data"}]}]));
    let sts = obj(json!({"apiVersion": "apps/v1", "kind": "StatefulSet", "metadata": meta("db", None, json!({})),
        "spec": {"replicas": 2, "serviceName": "db", "selector": {"matchLabels": l},
            "template": {"metadata": {"labels": l}, "spec": spec.clone()},
            "volumeClaimTemplates": [{"metadata": {"name": "data"}, "spec": {"accessModes": ["ReadWriteOnce"]}}]},
        "status": {"replicas": 2, "readyReplicas": 1, "updatedReplicas": 2}}));
    let mut pods = Vec::new();
    for i in 0..2 {
        spec["volumes"].as_array_mut().unwrap().retain(|v| v["name"] != "data");
        spec["volumes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name": "data", "persistentVolumeClaim": {"claimName": format!("data-db-{i}")}}));
        let status = if i == 0 { running(&["pg"]) } else { json!({"phase": "Pending"}) };
        pods.push(pod(&format!("db-{i}"), Some(("StatefulSet", "db")), l.clone(), spec.clone(), status));
    }
    let pvc = |name: &str, phase: &str| {
        obj(json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": meta(name, None, json!({})),
            "spec": {"accessModes": ["ReadWriteOnce"]}, "status": {"phase": phase, "capacity": {"storage": "1Gi"}}}))
    };
    let objs = Objects::default().with("apps", "StatefulSet", vec![sts]).with("", "Pod", pods).with(
        "",
        "PersistentVolumeClaim",
        vec![pvc("data-db-0", "Bound"), pvc("data-db-1", "Pending"), pvc("data-db-2", "Bound")],
    );
    let tree = down(&oref("apps", "StatefulSet", "db"), &objs);
    assert_eq!((tree.state.as_str(), tree.health), ("1/2 Progressing", Health::Warn));
    assert_eq!(
        labels(&tree.children),
        ["Pod db-1", "Pod db-0", "PersistentVolumeClaim data-db-2"],
        "problems first; a claim of a pod that's gone (scaled down) still shows under the StatefulSet"
    );
    let db0 = find(&tree, "Pod db-0");
    assert_eq!(labels(&db0.children), ["Container pg", "ServiceAccount default", "PersistentVolumeClaim data-db-0"]);
    let claim = &db0.children[2];
    assert_eq!((claim.state.as_str(), claim.how.as_deref()), ("Bound 1Gi", Some("volume")));
    assert_eq!(find(&tree, "PersistentVolumeClaim data-db-1").health, Health::Warn);
    assert!(find(&tree, "Container pg").children.is_empty(), "a claim is the pod's, not the container's");
}

// ---- CronJob → Job → Pod ----

fn cronjob(name: &str, suspend: bool, spec: Value) -> DynamicObject {
    obj(json!({"apiVersion": "batch/v1", "kind": "CronJob", "metadata": meta(name, None, json!({})),
        "spec": {"schedule": "*/5 * * * *", "suspend": suspend,
            "jobTemplate": {"spec": {"template": {"spec": spec}}}}, "status": {}}))
}

fn job(name: &str, owner: Option<(&str, &str)>, spec: Value, complete: bool) -> DynamicObject {
    let status = if complete {
        json!({"succeeded": 1, "conditions": [{"type": "Complete", "status": "True"}]})
    } else {
        json!({"active": 1})
    };
    obj(json!({"apiVersion": "batch/v1", "kind": "Job", "metadata": meta(name, owner, json!({})),
        "spec": {"completions": 1, "template": {"spec": spec}}, "status": status}))
}

#[test]
fn a_cronjob_has_its_jobs_and_their_pods() {
    let spec = pod_spec(json!([container("report")]));
    let objs = Objects::default()
        .with("batch", "CronJob", vec![cronjob("report", false, spec.clone())])
        .with(
            "batch",
            "Job",
            vec![
                job("report-100", Some(("CronJob", "report")), spec.clone(), true),
                job("other", None, spec.clone(), true),
            ],
        )
        .with(
            "",
            "Pod",
            vec![pod(
                "report-100-z",
                Some(("Job", "report-100")),
                json!({}),
                spec,
                json!({"phase": "Succeeded", "containerStatuses": [{"name": "report", "ready": false, "restartCount": 0,
                    "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}}]}),
            )],
        );
    let tree = down(&oref("batch", "CronJob", "report"), &objs);
    assert_eq!(tree.state, "schedule */5 * * * *");
    assert_eq!(labels(&tree.children), ["Job report-100"]);
    let job = &tree.children[0];
    assert_eq!((job.state.as_str(), job.health), ("Complete 1/1", Health::Done));
    assert_eq!(labels(&job.children), ["Pod report-100-z"]);
    let c = find(&tree, "Container report");
    assert_eq!((c.state.as_str(), c.health), ("Completed", Health::Done));
}

// ---- what a pod uses ----

fn busy_pod() -> DynamicObject {
    let spec = json!({
        "serviceAccountName": "web-sa",
        "imagePullSecrets": [{"name": "regcred"}],
        "initContainers": [{"name": "migrate", "image": "m:1",
            "envFrom": [{"secretRef": {"name": "db-creds"}}],
            "volumeMounts": [{"name": "kube-api-access-x7k2p", "mountPath": "/var/run/secrets/kubernetes.io/serviceaccount"}]}],
        "containers": [
            {"name": "app", "image": "app:1",
                "env": [
                    {"name": "PASS", "valueFrom": {"secretKeyRef": {"name": "db-creds", "key": "password"}}},
                    {"name": "MODE", "valueFrom": {"configMapKeyRef": {"name": "settings", "key": "mode"}}},
                    {"name": "POD", "valueFrom": {"fieldRef": {"fieldPath": "metadata.name"}}},
                    {"name": "PLAIN", "value": "x"}],
                "envFrom": [{"configMapRef": {"name": "settings"}}],
                "volumeMounts": [
                    {"name": "bundle", "mountPath": "/etc/bundle"},
                    {"name": "vault", "mountPath": "/mnt/vault"},
                    {"name": "scratch", "mountPath": "/tmp"},
                    {"name": "kube-api-access-x7k2p", "mountPath": "/var/run/secrets/kubernetes.io/serviceaccount"}]},
            {"name": "sidecar", "image": "s:1", "volumeMounts": [{"name": "bundle", "mountPath": "/b"}]}],
        "volumes": [
            {"name": "bundle", "projected": {"sources": [{"configMap": {"name": "ca-bundle"}}, {"secret": {"name": "tls"}},
                {"downwardAPI": {"items": []}}]}},
            {"name": "vault", "csi": {"driver": "secrets-store.csi.k8s.io", "nodePublishSecretRef": {"name": "vault-auth"}}},
            {"name": "scratch", "emptyDir": {}},
            {"name": "unused-cm", "configMap": {"name": "leftover"}},
            {"name": "cache", "ephemeral": {"volumeClaimTemplate": {"spec": {}}}},
            {"name": "kube-api-access-x7k2p", "projected": {"sources": [{"serviceAccountToken": {"path": "token"}},
                {"configMap": {"name": "kube-root-ca.crt"}}]}}]
    });
    pod("busy", None, json!({"app": "busy"}), spec, running(&["app", "sidecar"]))
}

#[test]
fn a_pod_shows_what_each_container_uses_and_what_the_pod_itself_uses() {
    let objs = Objects::default().with("", "Pod", vec![busy_pod()]);
    let tree = down(&oref("", "Pod", "busy"), &objs);
    let lines = render(std::slice::from_ref(&tree));
    assert_eq!(
        lines,
        [
            "Pod busy  2/2 Running",
            "├─ Container migrate (init)  Pending",
            "│  └─ Secret db-creds  [envFrom]",
            "├─ Container app  Running",
            "│  ├─ Secret db-creds  [env]",
            "│  ├─ ConfigMap settings  [env, envFrom]",
            "│  ├─ ConfigMap ca-bundle  [volume]",
            "│  ├─ Secret tls  [volume]",
            "│  └─ Secret vault-auth  [volume]",
            "├─ Container sidecar  Running",
            "│  ├─ ConfigMap ca-bundle  [volume]",
            "│  └─ Secret tls  [volume]",
            "├─ ServiceAccount web-sa  [serviceAccount]",
            "├─ Secret regcred  [imagePullSecrets]",
            "├─ PersistentVolumeClaim busy-cache  [volume]",
            "└─ ConfigMap leftover  [volume]",
        ],
        "the token volume is hidden; init containers are marked; unmounted volumes are the pod's"
    );
}

#[test]
fn a_static_pod_says_so() {
    let mut p = simple_pod("kube-apiserver-cp", Some(("Node", "cp")), json!({}));
    p.metadata.annotations = Some([("kubernetes.io/config.mirror".to_owned(), "abc".to_owned())].into());
    p.data["spec"]["nodeName"] = json!("cp");
    let objs = Objects::default().with("", "Pod", vec![p]);
    let tree = down(&oref("", "Pod", "kube-apiserver-cp"), &objs);
    assert_eq!(tree.children[0].label, "static pod on cp");
    assert!(matches!(tree.children[0].kind, NodeKind::Note(_)));
}

#[test]
fn a_root_that_is_not_there_says_so() {
    let tree = down(&oref("apps", "Deployment", "gone"), &Objects::default());
    assert_eq!(tree.label, "Deployment gone");
    assert_eq!(labels(&tree.children), ["not found in shop"]);
}

#[test]
fn a_service_shows_the_pods_it_selects() {
    let tree = down(&oref("", "Service", "web-canary"), &rollout_objects());
    assert_eq!(labels(&tree.children), ["Pod web-bbb222-y1"]);
}

// ---- used by (Review Focus 2) ----

pub(crate) fn uses_secret(secret: &str) -> Value {
    pod_spec(json!([{"name": "app", "image": "app:1",
        "env": [{"name": "K", "valueFrom": {"secretKeyRef": {"name": secret, "key": "k"}}}]}]))
}

#[test]
fn a_secret_used_only_by_a_scaled_down_deployment_and_a_suspended_cronjob_is_still_used() {
    let objs = Objects::default()
        .with(
            "apps",
            "Deployment",
            vec![deployment("idle", 0, uses_secret("api-key")), deployment("busy", 1, uses_secret("other"))],
        )
        .with("batch", "CronJob", vec![cronjob("nightly", true, uses_secret("api-key"))])
        .with("", "Pod", vec![]);
    let tree = up(&oref("", "Secret", "api-key"), &objs);
    assert_eq!(tree.label, "Secret api-key");
    assert_eq!(
        render(std::slice::from_ref(&tree)),
        ["Secret api-key", "├─ CronJob nightly  suspended  [env]", "└─ Deployment idle  0 pods (scaled to 0)  [env]",]
    );
}

#[test]
fn a_configmap_is_used_by_pods_shown_under_their_owner_chain() {
    let l = json!({"app": "web"});
    let spec = pod_spec(json!([{"name": "app", "image": "a:1", "envFrom": [{"configMapRef": {"name": "settings"}}]}]));
    let mut objs = Objects::default()
        .with("apps", "Deployment", vec![deployment("web", 1, spec.clone())])
        .with("apps", "ReplicaSet", vec![rs("web-new", ("Deployment", "web"), (DP_REV, "3"), l.clone(), 1, 1)])
        .with(
            "",
            "Pod",
            vec![
                pod("web-new-a", Some(("ReplicaSet", "web-new")), l.clone(), spec.clone(), running(&["app"])),
                pod("debug", None, json!({}), spec.clone(), running(&["app"])),
                simple_pod("unrelated", None, json!({})),
            ],
        );
    // A pod of another kind's: the chain ends at that kind.
    objs.by_kind.get_mut(&(String::new(), "Pod".into())).unwrap().push(pod(
        "spark-exec-1",
        Some(("SparkApplication", "etl")),
        json!({}),
        spec.clone(),
        running(&["app"]),
    ));
    let tree = up(&oref("", "ConfigMap", "settings"), &objs);
    assert_eq!(
        render(std::slice::from_ref(&tree)),
        [
            "ConfigMap settings",
            "├─ Deployment web  1/1  [envFrom]",
            "│  └─ ReplicaSet web-new  1/1  [envFrom]",
            "│     └─ Pod web-new-a  1/1 Running  [envFrom]",
            "├─ Pod debug  1/1 Running  [envFrom]",
            "└─ SparkApplication/etl",
            "   └─ Pod spark-exec-1  1/1 Running  [envFrom]",
        ]
    );
    assert!(matches!(find(&tree, "SparkApplication/etl").kind, NodeKind::Note(_)));
}

#[test]
fn a_secret_nobody_uses_says_so() {
    let objs = Objects::default().with("", "Pod", vec![simple_pod("a", None, json!({}))]);
    let tree = up(&oref("", "Secret", "lonely"), &objs);
    assert_eq!(labels(&tree.children), ["not used by any pod in shop"]);
}

#[test]
fn each_way_of_using_is_noted() {
    let objs = Objects::default().with("", "Pod", vec![busy_pod()]);
    let how = |group: &str, kind: &str, name: &str| up(&oref(group, kind, name), &objs).children[0].how.clone();
    assert_eq!(how("", "Secret", "db-creds").as_deref(), Some("env, envFrom"));
    assert_eq!(how("", "Secret", "regcred").as_deref(), Some("imagePullSecrets"));
    assert_eq!(how("", "Secret", "tls").as_deref(), Some("volume"));
    assert_eq!(how("", "Secret", "vault-auth").as_deref(), Some("volume"));
    assert_eq!(how("", "ConfigMap", "ca-bundle").as_deref(), Some("volume"));
    assert_eq!(how("", "ServiceAccount", "web-sa").as_deref(), Some("serviceAccount"));
    assert_eq!(how("", "PersistentVolumeClaim", "busy-cache").as_deref(), Some("volume"));
    let root_ca = up(&oref("", "ConfigMap", "kube-root-ca.crt"), &objs);
    assert_eq!(
        labels(&root_ca.children),
        ["used by every pod's service account token"],
        "the token volume isn't listed pod by pod, but the ConfigMap is in use"
    );
}

#[test]
fn a_finished_job_and_a_bare_replicaset_are_users_but_an_old_revision_is_not() {
    let l = json!({"app": "web"});
    let mut bare = rs("standalone", ("Deployment", "x"), (DP_REV, "1"), json!({"app": "s"}), 0, 0);
    bare.metadata.owner_references = None;
    bare.data["spec"]["template"]["spec"] = uses_secret("api-key");
    let mut old = rs("web-old", ("Deployment", "web"), (DP_REV, "2"), l.clone(), 0, 0);
    old.data["spec"]["template"]["spec"] = uses_secret("api-key");
    let objs = Objects::default()
        .with("batch", "Job", vec![job("migrate", None, uses_secret("api-key"), true)])
        .with("apps", "ReplicaSet", vec![bare, old])
        .with("apps", "Deployment", vec![deployment("web", 1, uses_secret("other"))])
        .with("", "Pod", vec![]);
    let tree = up(&oref("", "Secret", "api-key"), &objs);
    assert_eq!(labels(&tree.children), ["Job migrate", "ReplicaSet standalone"]);
    assert_eq!(tree.children[0].how.as_deref(), Some("env"), "a Complete Job still uses it");
}

#[test]
fn a_pod_root_shows_the_services_selecting_it() {
    let objs = Objects::default().with("", "Pod", vec![simple_pod("web-1", None, json!({"app": "web"}))]).with(
        "",
        "Service",
        vec![service("web", json!({"app": "web"}), "ClusterIP"), service("db", json!({"app": "db"}), "ClusterIP")],
    );
    let tree = down(&oref("", "Pod", "web-1"), &objs);
    assert_eq!(tree.children[0].label, "Service web");
    assert!(!has(&tree, "Service db"));
}

#[test]
fn down_on_an_application_is_its_app_tree() {
    let a = application("shop", json!({}), json!([res("", "Service", NS, "web", "Healthy")]));
    let objs = Objects::default().with("argoproj.io", "Application", vec![a]);
    let r = ObjectRef {
        kind: known_kind("argoproj.io", "Application"),
        namespace: Some("argocd".into()),
        name: "shop".into(),
    };
    let tree = down(&r, &objs);
    assert_eq!(labels(&tree.children), ["Service shop/web"]);
}

#[test]
fn a_claim_of_a_scaled_down_statefulset_is_used_by_its_template() {
    let sts = obj(json!({"apiVersion": "apps/v1", "kind": "StatefulSet", "metadata": meta("db", None, json!({})),
        "spec": {"replicas": 0, "selector": {"matchLabels": {"app": "db"}},
            "template": {"metadata": {"labels": {"app": "db"}}, "spec": pod_spec(json!([container("pg")]))},
            "volumeClaimTemplates": [{"metadata": {"name": "data"}}]},
        "status": {"replicas": 0}}));
    let objs = Objects::default().with("apps", "StatefulSet", vec![sts]).with("", "Pod", vec![]);
    let tree = up(&oref("", "PersistentVolumeClaim", "data-db-3"), &objs);
    assert_eq!(render(std::slice::from_ref(&tree))[1], "└─ StatefulSet db  0 pods (scaled to 0)  [volume]");
    let other = up(&oref("", "PersistentVolumeClaim", "data-dbx-3"), &objs);
    assert_eq!(labels(&other.children), ["not used by any pod in shop"]);
}

#[test]
fn a_rollout_with_a_workload_ref_uses_the_referenced_deployments_template() {
    let ro =
        obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout", "metadata": meta("web", None, json!({})),
        "spec": {"replicas": 0, "workloadRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": "web-template"}},
        "status": {}}));
    let objs = Objects::default()
        .with("argoproj.io", "Rollout", vec![ro])
        .with("apps", "Deployment", vec![deployment("web-template", 0, uses_secret("api-key"))])
        .with("", "Pod", vec![]);
    let tree = up(&oref("", "Secret", "api-key"), &objs);
    assert_eq!(labels(&tree.children), ["Deployment web-template", "Rollout web"]);
}

#[test]
fn without_the_rollouts_list_a_chain_ends_at_the_rollouts_name() {
    let mut objs = rollout_objects();
    objs.by_kind.remove(&("argoproj.io".into(), "Rollout".into()));
    let tree = up(&oref("", "ServiceAccount", "default"), &objs);
    assert!(has(&tree, "Rollout/web"), "{}", render(std::slice::from_ref(&tree)).join("\n"));
}

#[test]
fn the_default_service_account_groups_by_workload_and_stops_at_fifty() {
    let mut deployments = Vec::new();
    let mut sets = Vec::new();
    let mut pods = Vec::new();
    for i in 0..60 {
        let name = format!("svc{i:02}");
        let l = json!({"app": name});
        deployments.push(deployment(&name, 2, pod_spec(json!([container("app")]))));
        sets.push(rs(&format!("{name}-rs"), ("Deployment", &name), (DP_REV, "3"), l.clone(), 2, 2));
        for p in 0..2 {
            pods.push(simple_pod(&format!("{name}-rs-{p}"), Some(("ReplicaSet", &format!("{name}-rs"))), l.clone()));
        }
    }
    let objs = Objects::default()
        .with("apps", "Deployment", deployments)
        .with("apps", "ReplicaSet", sets)
        .with("", "Pod", pods);
    let tree = up(&oref("", "ServiceAccount", "default"), &objs);
    assert_eq!(tree.children.len(), 51);
    assert_eq!(tree.children[0].label, "Deployment svc00");
    assert!(tree.children[0].collapsed, "each workload folded: the default account is noise");
    assert_eq!(tree.children[50].label, "… and 10 more");
    assert_eq!(tree.children[50].kind, NodeKind::More(10));
    let other = up(&oref("", "ServiceAccount", "web-sa"), &objs);
    assert_eq!(labels(&other.children), ["not used by any pod in shop"]);
}

#[test]
fn a_static_pod_user_shows_its_node() {
    let mut p = pod("etcd-cp", Some(("Node", "cp")), json!({}), uses_secret("etcd-certs"), running(&["app"]));
    p.data["spec"]["nodeName"] = json!("cp");
    let objs = Objects::default().with("", "Pod", vec![p]);
    let tree = up(&oref("", "Secret", "etcd-certs"), &objs);
    assert_eq!(
        render(std::slice::from_ref(&tree)),
        ["Secret etcd-certs", "└─ static pod on cp", "   └─ Pod etcd-cp  1/1 Running  [env]"]
    );
}

#[test]
fn secret_values_never_show() {
    let secret = obj(json!({"apiVersion": "v1", "kind": "Secret", "metadata": meta("api-key", None, json!({})),
        "type": "Opaque", "data": {"k": "c3VwZXJzZWNyZXQ="}, "stringData": {"k2": "supersecret"}}));
    let objs = Objects::default().with("", "Secret", vec![secret]).with(
        "",
        "Pod",
        vec![pod("p", None, json!({}), uses_secret("api-key"), running(&["app"]))],
    );
    let text = [render(&[up(&oref("", "Secret", "api-key"), &objs)]), render(&[down(&oref("", "Pod", "p"), &objs)])]
        .concat()
        .join("\n");
    assert!(!text.contains("c3VwZXJzZWNyZXQ") && !text.contains("supersecret"), "{text}");
}

// ---- Argo CD apps ----

pub(crate) fn application(name: &str, destination: Value, resources: Value) -> DynamicObject {
    obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": name, "namespace": "argocd", "uid": format!("uid-{name}")},
        "spec": {"destination": destination},
        "status": {"sync": {"status": "Synced"}, "health": {"status": "Healthy"}, "resources": resources}}))
}

pub(crate) fn res(group: &str, kind: &str, ns: &str, name: &str, health: &str) -> Value {
    json!({"group": group, "version": "v1", "kind": kind, "namespace": ns, "name": name, "status": "Synced",
        "health": {"status": health}})
}

#[test]
fn an_app_lists_its_resources_and_expands_its_workloads() {
    let mut objs = rollout_objects();
    let child = application(
        "child",
        json!({"server": "https://kubernetes.default.svc", "namespace": NS}),
        json!([res("", "Service", NS, "api", "Healthy")]),
    );
    let parent = application(
        "parent",
        json!({"server": "https://kubernetes.default.svc", "namespace": NS}),
        json!([
            res("argoproj.io", "Rollout", NS, "web", "Paused"),
            res("", "Service", NS, "web", "Healthy"),
            res("", "Namespace", "", NS, ""),
            res("argoproj.io", "Application", "argocd", "child", "Healthy"),
            res("apps", "Deployment", "other", "gone", "Missing"),
        ]),
    );
    objs = objs.with("argoproj.io", "Application", vec![parent.clone(), child]);
    let tree = app(&parent, &objs);
    assert_eq!((tree.label.as_str(), tree.state.as_str()), ("Application parent", "Synced Healthy"));
    assert_eq!(
        labels(&tree.children),
        ["Deployment other/gone", "Rollout shop/web", "Application argocd/child", "Namespace shop", "Service shop/web",],
        "problems first, then by kind and name"
    );
    let gone = &tree.children[0];
    assert_eq!((gone.state.as_str(), gone.health, gone.children.len()), ("Synced Missing", Health::Warn, 0));
    let ro = &tree.children[1];
    assert!(has(ro, "ReplicaSet web-bbb222 (canary)"), "a workload expands as from its own row");
    assert_eq!(ro.state, "4/4 Paused, step 1/4, 20%", "live state, not Argo's");
    let child = &tree.children[2];
    assert!(child.collapsed, "child apps start folded");
    assert_eq!(labels(&child.children), ["Service shop/api"]);
    assert!(tree.children[3].children.is_empty(), "cluster-scoped resources are listed, not expanded");
}

#[test]
fn an_app_on_another_cluster_lists_without_expanding() {
    let a = application(
        "remote",
        json!({"server": "https://prod.example.com"}),
        json!([res("argoproj.io", "Rollout", NS, "web", "Healthy")]),
    );
    let tree = app(&a, &rollout_objects());
    assert_eq!(labels(&tree.children), ["Rollout shop/web"]);
    assert!(tree.children[0].children.is_empty(), "the objects here are another cluster's namesakes");
    assert_eq!(tree.children[0].state, "Synced Healthy");
}

#[test]
fn an_app_of_apps_cycle_stops() {
    let a = application("a", json!({}), json!([res("argoproj.io", "Application", "argocd", "b", "Healthy")]));
    let b = application("b", json!({}), json!([res("argoproj.io", "Application", "argocd", "a", "Healthy")]));
    let objs = Objects::default().with("argoproj.io", "Application", vec![a.clone(), b]);
    let tree = app(&a, &objs);
    let b = &tree.children[0];
    assert_eq!(labels(&b.children), ["Application argocd/a"]);
    assert!(b.children[0].children.is_empty(), "an app already above is not expanded again");
}

// ---- forest ----

#[test]
fn a_forest_has_one_tree_per_object_of_the_kind_in_the_namespace() {
    let mut objs = rollout_objects();
    let mut elsewhere = rollout();
    elsewhere.metadata.namespace = Some("other".into());
    elsewhere.metadata.uid = Some("uid-other-web".into());
    objs.by_kind.get_mut(&("argoproj.io".into(), "Rollout".into())).unwrap().push(elsewhere);
    let kind = known_kind("argoproj.io", "Rollout");
    assert_eq!(labels(&forest(&kind, Some(NS), &objs)), ["Rollout web"]);
    assert_eq!(forest(&kind, None, &objs).len(), 2, "all namespaces");
    let pods = forest(&known_kind("", "Pod"), Some(NS), &objs);
    assert_eq!(pods.len(), 5);
}

#[test]
fn a_forest_of_configmaps_is_their_users() {
    let cm = obj(json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": meta("settings", None, json!({}))}));
    let objs = Objects::default().with("", "ConfigMap", vec![cm]).with("", "Pod", vec![busy_pod()]);
    let trees = forest(&known_kind("", "ConfigMap"), Some(NS), &objs);
    assert_eq!(labels(&trees), ["ConfigMap settings"]);
    assert_eq!(labels(&trees[0].children), ["Pod busy"]);
}

// ---- what to fetch ----

#[test]
fn each_root_kind_needs_its_lists() {
    let need = |group: &str, kind: &str| {
        let mut n = needs(&known_kind(group, kind));
        n.sort();
        n.into_iter().map(|(g, p)| if g.is_empty() { p } else { format!("{p}.{g}") }).collect::<Vec<_>>()
    };
    assert_eq!(
        need("argoproj.io", "Rollout"),
        ["persistentvolumeclaims", "pods", "services", "replicasets.apps", "rollouts.argoproj.io"]
    );
    assert_eq!(
        need("batch", "CronJob"),
        ["persistentvolumeclaims", "pods", "services", "cronjobs.batch", "jobs.batch"]
    );
    assert_eq!(need("", "Pod"), ["persistentvolumeclaims", "pods", "services"]);
    let secret = need("", "Secret");
    assert!(!secret.contains(&"secrets".to_owned()), "never list Secrets: their data would come too");
    assert!(secret.contains(&"rollouts.argoproj.io".to_owned()) && secret.contains(&"cronjobs.batch".to_owned()));
    assert!(need("", "PersistentVolumeClaim").contains(&"persistentvolumeclaims".to_owned()));
    assert!(need("argoproj.io", "Application").contains(&"applications.argoproj.io".to_owned()));
    assert!(need("", "Node").is_empty(), "not a kind xray knows");
}

// ---- flatten ----

fn leaf(label: &str, health: Health) -> Node {
    Node {
        kind: NodeKind::Note(label.into()),
        label: label.into(),
        state: String::new(),
        health,
        how: None,
        collapsed: false,
        children: Vec::new(),
    }
}

fn branch(label: &str, health: Health, children: Vec<Node>) -> Node {
    Node { children, ..leaf(label, health) }
}

fn sample() -> Vec<Node> {
    vec![
        branch(
            "Deployment web",
            Health::Ok,
            vec![
                branch(
                    "ReplicaSet web-a",
                    Health::Ok,
                    vec![leaf("Pod web-a-1", Health::Ok), leaf("Pod web-a-2", Health::Error)],
                ),
                branch("ReplicaSet web-b", Health::Ok, vec![leaf("Pod web-b-1", Health::Ok)]),
            ],
        ),
        leaf("Deployment api", Health::Ok),
    ]
}

#[test]
fn flatten_walks_depth_first_with_tree_lines() {
    let roots = sample();
    assert_eq!(
        render(&roots),
        [
            "Deployment web",
            "├─ ReplicaSet web-a",
            "│  ├─ Pod web-a-1",
            "│  └─ Pod web-a-2",
            "└─ ReplicaSet web-b",
            "   └─ Pod web-b-1",
            "Deployment api",
        ]
    );
    let flats = flatten(&roots, "", false);
    assert_eq!((flats[3].depth, flats[3].node_path.clone()), (2, vec![0, 0, 1]));
}

#[test]
fn a_collapsed_node_hides_its_children_until_toggled() {
    let mut roots = sample();
    toggle(&mut roots, &[0, 0]);
    assert!(roots[0].children[0].collapsed);
    assert_eq!(
        render(&roots),
        ["Deployment web", "├─ ReplicaSet web-a  (+)", "└─ ReplicaSet web-b", "   └─ Pod web-b-1", "Deployment api"]
    );
    toggle(&mut roots, &[0, 0]);
    assert_eq!(render(&roots).len(), 7);
    toggle(&mut roots, &[9, 9]);
}

#[test]
fn a_filter_keeps_the_ancestors_of_matches_even_when_folded() {
    let mut roots = sample();
    toggle(&mut roots, &[0, 1]);
    let shown =
        |f: &str, faults: bool| -> Vec<String> { flatten(&roots, f, faults).iter().map(|x| line(&roots, x)).collect() };
    assert_eq!(shown("WEB-B-1", false), ["Deployment web", "└─ ReplicaSet web-b  (+)", "   └─ Pod web-b-1"]);
    assert_eq!(shown("api", false), ["Deployment api"]);
    assert!(shown("nothing", false).is_empty());
}

#[test]
fn faults_only_keeps_unhealthy_nodes_and_their_ancestors() {
    let mut roots = sample();
    roots[1].health = Health::Warn;
    let lines: Vec<String> = flatten(&roots, "", true).iter().map(|x| line(&roots, x)).collect();
    assert_eq!(lines, ["Deployment web", "└─ ReplicaSet web-a", "   └─ Pod web-a-2", "Deployment api"]);
    let both: Vec<String> = flatten(&roots, "web", true).iter().map(|x| line(&roots, x)).collect();
    assert_eq!(both, ["Deployment web", "└─ ReplicaSet web-a", "   └─ Pod web-a-2"]);
}

// ---- size (Review Focus 3) ----

#[test]
fn a_fifteen_hundred_pod_namespace_builds_quickly() {
    let mut deployments = Vec::new();
    let mut sets = Vec::new();
    let mut pods = Vec::new();
    for i in 0..300 {
        let name = format!("svc{i:03}");
        let l = json!({"app": name});
        deployments.push(deployment(&name, 5, uses_secret("shared")));
        sets.push(rs(&format!("{name}-rs"), ("Deployment", &name), (DP_REV, "3"), l.clone(), 5, 5));
        for p in 0..5 {
            pods.push(pod(
                &format!("{name}-rs-{p}"),
                Some(("ReplicaSet", &format!("{name}-rs"))),
                l.clone(),
                uses_secret("shared"),
                running(&["app"]),
            ));
        }
    }
    let services: Vec<DynamicObject> =
        (0..300).map(|i| service(&format!("svc{i:03}"), json!({"app": format!("svc{i:03}")}), "ClusterIP")).collect();
    let objs = Objects::default()
        .with("apps", "Deployment", deployments)
        .with("apps", "ReplicaSet", sets)
        .with("", "Pod", pods)
        .with("", "Service", services);
    let start = std::time::Instant::now();
    let pod_tree = down(&oref("", "Pod", "svc150-rs-3"), &objs);
    let deploy_tree = down(&oref("apps", "Deployment", "svc150"), &objs);
    let users = up(&oref("", "Secret", "shared"), &objs);
    let took = start.elapsed();
    assert_eq!(labels(&deploy_tree.children), ["Service svc150", "ReplicaSet svc150-rs (current)"]);
    assert_eq!(deploy_tree.children[1].children.len(), 5);
    assert_eq!(
        labels(&pod_tree.children),
        ["Service svc150", "Container app", "ServiceAccount default"],
        "the Service selecting it, its container and its ServiceAccount"
    );
    assert_eq!(users.children.len(), 201, "capped, with … and N more");
    assert_eq!(users.children[200].kind, NodeKind::More(100));
    // Debug builds are ~10× slower than release; the bound is for matching
    // in memory (indexed by owner), not scanning every pod per pod.
    assert!(took < std::time::Duration::from_millis(1500), "took {took:?}");
}
