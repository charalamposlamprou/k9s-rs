use serde_json::{Value, json};

use super::*;
use crate::cluster::fake::FakeCluster;
use crate::model::xray::{NodeKind, down, forest};

fn obj(v: Value) -> DynamicObject {
    serde_json::from_value(v).unwrap()
}

fn argo(kind: &str, plural: &str) -> ResourceKind {
    ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: kind.into(),
        plural: plural.into(),
        singular: kind.to_lowercase(),
        short_names: Vec::new(),
        namespaced: true,
        verbs: ["get", "list", "watch"].map(String::from).into(),
    }
}

fn registry() -> Registry {
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.extend([argo("Rollout", "rollouts"), argo("Application", "applications")]);
    Registry::new(kinds)
}

fn kind(name: &str) -> ResourceKind {
    registry().lookup(name).unwrap().clone()
}

fn object(plural: &str, ns: &str, name: &str) -> ObjectRef {
    ObjectRef { kind: kind(plural), namespace: Some(ns.into()), name: name.into() }
}

fn request(root: XrayRoot) -> XrayRequest {
    XrayRequest { root, apps: Vec::new(), skip: BTreeSet::new(), kinds: XrayKinds::from_registry(&registry()) }
}

fn deployment(ns: &str, name: &str, secret: &str, replicas: i64) -> DynamicObject {
    obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": name, "namespace": ns, "uid": format!("uid-{name}")},
        "spec": {"replicas": replicas, "selector": {"matchLabels": {"app": name}},
            "template": {"metadata": {"labels": {"app": name}}, "spec": {"containers": [{"name": "app", "image": "a:1",
                "env": [{"name": "K", "valueFrom": {"secretKeyRef": {"name": secret, "key": "k"}}}]}]}}},
        "status": {"replicas": replicas, "readyReplicas": replicas, "updatedReplicas": replicas, "availableReplicas": replicas}}))
}

fn secret(ns: &str, name: &str) -> DynamicObject {
    obj(
        json!({"apiVersion": "v1", "kind": "Secret", "metadata": {"name": name, "namespace": ns, "uid": format!("uid-{name}")},
        "type": "Opaque", "data": {"password": "aHVudGVyMg=="}}),
    )
}

fn application(name: &str, resources: Value) -> DynamicObject {
    obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": name, "namespace": "argocd", "uid": format!("uid-app-{name}")},
        "spec": {"destination": {"server": "https://kubernetes.default.svc"}},
        "status": {"sync": {"status": "Synced"}, "health": {"status": "Healthy"}, "resources": resources}}))
}

fn res(group: &str, kind: &str, ns: &str, name: &str) -> Value {
    json!({"group": group, "version": "v1", "kind": kind, "namespace": ns, "name": name, "status": "Synced",
        "health": {"status": "Healthy"}})
}

fn listed(fake: &FakeCluster) -> Vec<(String, Option<String>)> {
    let mut calls = fake.list_calls.lock().unwrap().clone();
    calls.sort();
    calls
}

#[tokio::test]
async fn a_workload_lists_what_it_needs_in_its_namespace_only() {
    let fake = FakeCluster::new();
    fake.insert("deployments", deployment("shop", "web", "db", 1));
    let got = gather(&fake, &request(XrayRoot::Object(object("deployments", "shop", "web")))).await.unwrap();
    let ns = Some("shop".to_owned());
    let calls = listed(&fake);
    let plurals: Vec<&str> = calls.iter().filter(|(_, n)| *n == ns).map(|(p, _)| p.as_str()).collect();
    assert_eq!(plurals, ["deployments", "persistentvolumeclaims", "pods", "replicasets", "services"]);
    assert_eq!(listed(&fake).len(), 5, "nothing elsewhere");
    assert!(got.notes.is_empty());
    assert_eq!(got.namespaces, BTreeSet::from([ns]));
    let tree = down(&object("deployments", "shop", "web"), &got.objects);
    assert_eq!(tree.label, "Deployment web");
}

/// Review Focus 4: one kind refused, the tree from the rest, a note.
#[tokio::test]
async fn a_forbidden_kind_is_a_note_and_the_tree_builds_from_the_rest() {
    let mut fake = FakeCluster::new();
    fake.list_failing = vec!["rollouts".into()];
    fake.insert("deployments", deployment("shop", "idle", "api-key", 0));
    let got = gather(&fake, &request(XrayRoot::Object(object("secrets", "shop", "api-key")))).await.unwrap();
    assert_eq!(got.notes, ["can't list rollouts: forbidden"]);
    let tree = down(&object("secrets", "shop", "api-key"), &got.objects);
    assert_eq!(tree.children[0].label, "Deployment idle", "used by a Deployment scaled to 0");
    assert!(!listed(&fake).iter().any(|(p, _)| p == "secrets"), "a Secret's users never need Secrets listed");
}

#[tokio::test(start_paused = true)]
async fn a_list_that_hangs_times_out_as_a_note() {
    let mut fake = FakeCluster::new();
    fake.list_hanging = vec!["services".into()];
    let got = gather(&fake, &request(XrayRoot::Object(object("pods", "shop", "web-1")))).await.unwrap();
    assert_eq!(got.notes, ["can't list services: timed out"]);
}

/// Review Focus 5: an app's resources in two namespaces, both listed; a
/// child app's own resources listed when it is opened.
#[tokio::test]
async fn an_app_lists_every_namespace_its_resources_are_in_and_a_child_app_its_own() {
    let fake = FakeCluster::new();
    let parent = application(
        "parent",
        json!([
            res("apps", "Deployment", "shop", "web"),
            res("", "Service", "payments", "api"),
            res("argoproj.io", "Application", "argocd", "child"),
            res("", "Namespace", "", "shop"),
        ]),
    );
    let child = application("child", json!([res("apps", "Deployment", "billing", "worker")]));
    fake.insert("applications", parent);
    fake.insert("applications", child);
    fake.insert("deployments", deployment("shop", "web", "db", 1));
    fake.insert("deployments", deployment("billing", "worker", "db", 1));
    let root = object("applications", "argocd", "parent");
    let got = gather(&fake, &request(XrayRoot::Object(root.clone()))).await.unwrap();
    let namespaces: BTreeSet<Option<String>> = listed(&fake).into_iter().map(|(_, ns)| ns).collect();
    let want = ["argocd", "payments", "shop"].map(|n| Some(n.to_owned()));
    assert_eq!(namespaces, BTreeSet::from(want.clone()), "the app's own (child apps), and each of its resources'");
    assert_eq!(got.namespaces, BTreeSet::from(want));
    let tree = down(&root, &got.objects);
    let child_node = tree.children.iter().find(|n| n.label == "Application argocd/child").unwrap();
    assert!(child_node.collapsed, "a child app starts folded");
    // Opened: only the namespace not fetched yet is listed.
    fake.list_calls.lock().unwrap().clear();
    let mut more = request(XrayRoot::Object(root.clone()));
    more.apps = vec![object("applications", "argocd", "child")];
    more.skip = got.namespaces.clone();
    let extra = gather(&fake, &more).await.unwrap();
    let namespaces: BTreeSet<Option<String>> = listed(&fake).into_iter().map(|(_, ns)| ns).collect();
    assert_eq!(namespaces, BTreeSet::from([Some("billing".to_owned())]));
    let mut objects = got.objects;
    objects.merge(extra.objects);
    let tree = down(&root, &objects);
    let child_node = tree.children.iter().find(|n| n.label == "Application argocd/child").unwrap();
    let worker = &child_node.children[0];
    assert_eq!(worker.label, "Deployment billing/worker");
    assert!(matches!(&worker.kind, NodeKind::Object(r) if r.name == "worker"));
    assert_eq!(worker.state, "1/1", "its live state, from the list just made");
}

#[tokio::test]
async fn an_app_that_cannot_be_read_is_an_error() {
    let fake = FakeCluster::new();
    let err = gather(&fake, &request(XrayRoot::Object(object("applications", "argocd", "gone")))).await.unwrap_err();
    assert!(err.starts_with("Application/gone: "), "{err}");
}

#[tokio::test]
async fn a_secrets_forest_lists_their_names_never_their_data() {
    let fake = FakeCluster::new();
    fake.insert("secrets", secret("shop", "api-key"));
    fake.insert("deployments", deployment("shop", "idle", "api-key", 0));
    let root = XrayRoot::Forest { kind: kind("secrets"), namespace: Some("shop".into()) };
    let got = gather(&fake, &request(root)).await.unwrap();
    assert_eq!(*fake.metadata_lists.lock().unwrap(), ["secrets"]);
    assert!(!listed(&fake).iter().any(|(p, _)| p == "secrets"), "never a whole Secret");
    let secrets = got.objects.list("", "Secret");
    assert_eq!(secrets.len(), 1);
    assert_eq!(secrets[0].data, json!({}), "no data, no type: names only");
    let trees = forest(&kind("secrets"), Some("shop"), &got.objects);
    assert_eq!(trees[0].label, "Secret api-key");
    assert_eq!(trees[0].children[0].label, "Deployment idle");
}

#[tokio::test]
async fn an_apps_forest_lists_the_apps_then_their_namespaces() {
    let fake = FakeCluster::new();
    fake.insert("applications", application("a", json!([res("apps", "Deployment", "shop", "web")])));
    fake.insert("applications", application("b", json!([res("", "Service", "payments", "api")])));
    let root = XrayRoot::Forest { kind: kind("applications"), namespace: Some("argocd".into()) };
    let got = gather(&fake, &request(root)).await.unwrap();
    let want = ["argocd", "payments", "shop"].map(|n| Some(n.to_owned()));
    assert_eq!(got.namespaces, BTreeSet::from(want));
    assert_eq!(forest(&kind("applications"), Some("argocd"), &got.objects).len(), 2);
}

#[tokio::test]
async fn every_namespace_is_one_list_per_kind() {
    let fake = FakeCluster::new();
    let root = XrayRoot::Forest { kind: kind("pods"), namespace: None };
    let got = gather(&fake, &request(root)).await.unwrap();
    assert!(listed(&fake).iter().all(|(_, ns)| ns.is_none()));
    assert_eq!(got.namespaces, BTreeSet::from([None]));
}

#[tokio::test]
async fn without_rollouts_served_they_are_not_asked_for() {
    let fake = FakeCluster::new();
    let req = XrayRequest {
        kinds: XrayKinds::from_registry(&Registry::builtin()),
        ..request(XrayRoot::Object(object("secrets", "shop", "x")))
    };
    let got = gather(&fake, &req).await.unwrap();
    assert!(got.notes.is_empty());
    assert!(!listed(&fake).iter().any(|(p, _)| p == "rollouts"));
}

#[tokio::test]
async fn an_apps_forest_lists_its_namespaces_apps_once() {
    let fake = FakeCluster::new();
    fake.insert("applications", application("a", json!([res("apps", "Deployment", "shop", "web")])));
    let root = XrayRoot::Forest { kind: kind("applications"), namespace: Some("argocd".into()) };
    let got = gather(&fake, &request(root)).await.unwrap();
    let argocd = Some("argocd".to_owned());
    let apps = listed(&fake).into_iter().filter(|(p, ns)| p == "applications" && *ns == argocd).count();
    assert_eq!(apps, 1, "{:?}", listed(&fake));
    assert_eq!(got.objects.list("argoproj.io", "Application").len(), 1);
}

#[tokio::test]
async fn a_secrets_forest_drops_annotations_that_hold_values() {
    let fake = FakeCluster::new();
    let mut s = secret("shop", "api-key");
    let applied = r#"{"apiVersion":"v1","kind":"Secret","stringData":{"password":"hunter2"}}"#;
    s.metadata.annotations =
        Some([("kubectl.kubernetes.io/last-applied-configuration".to_owned(), applied.to_owned())].into());
    fake.insert("secrets", s);
    let root = XrayRoot::Forest { kind: kind("secrets"), namespace: Some("shop".into()) };
    let got = gather(&fake, &request(root)).await.unwrap();
    let secret = &got.objects.list("", "Secret")[0];
    assert_eq!(secret.metadata.name.as_deref(), Some("api-key"));
    let all = serde_json::to_string(secret).unwrap();
    assert!(!all.contains("hunter2") && !all.contains("aHVudGVyMg"), "{all}");
    assert!(secret.metadata.annotations.is_none() && secret.metadata.managed_fields.is_none());
}
