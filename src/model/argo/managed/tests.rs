use serde_json::{Value, json};

use super::*;
use crate::model::registry::Registry;

fn object(value: Value) -> DynamicObject {
    serde_json::from_value(value).unwrap()
}

fn apps_kind() -> ResourceKind {
    ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: "Application".into(),
        plural: "applications".into(),
        singular: "application".into(),
        short_names: vec![],
        namespaced: true,
        verbs: vec!["get".into(), "list".into(), "watch".into()],
    }
}

fn kind(name: &str) -> ResourceKind {
    Registry::builtin().lookup(name).cloned().unwrap()
}

/// Deployment `shop/web` with `labels` and `annotations`.
fn web(labels: Value, annotations: Value) -> DynamicObject {
    object(json!({"apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "shop", "labels": labels, "annotations": annotations}}))
}

fn labelled(instance: &str) -> DynamicObject {
    web(json!({"app.kubernetes.io/instance": instance}), json!({}))
}

fn resource(group: &str, kind: &str, ns: &str, name: &str) -> Value {
    json!({"group": group, "version": "v1", "kind": kind, "namespace": ns, "name": name, "status": "Synced"})
}

/// Application `ns/name` with `sync_policy`, managing `resources`.
fn app_in(ns: &str, name: &str, sync_policy: Value, resources: Value) -> DynamicObject {
    object(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": name, "namespace": ns, "uid": format!("uid-{ns}-{name}")},
        "spec": {"destination": {"server": "https://kubernetes.default.svc", "namespace": "shop"},
            "syncPolicy": sync_policy},
        "status": {"resources": resources}}))
}

fn self_healing() -> Value {
    json!({"automated": {"prune": true, "selfHeal": true}})
}

fn guestbook(sync_policy: Value) -> DynamicObject {
    app_in("argocd", "guestbook", sync_policy, json!([resource("apps", "Deployment", "shop", "web")]))
}

#[test]
fn the_tracking_annotation_names_the_app_before_the_label() {
    let both = web(
        json!({"app.kubernetes.io/instance": "helm-release"}),
        json!({"argocd.argoproj.io/tracking-id": "guestbook:apps/Deployment:shop/web"}),
    );
    assert_eq!(tracked_app_name(&both).as_deref(), Some("guestbook"));
    assert_eq!(tracked_app_name(&labelled("guestbook")).as_deref(), Some("guestbook"));
    let any_ns = web(json!({}), json!({"argocd.argoproj.io/tracking-id": "team_guestbook:apps/Deployment:shop/web"}));
    assert_eq!(tracked_app_name(&any_ns).as_deref(), Some("team_guestbook"));
    assert_eq!(tracked_app_name(&web(json!({}), json!({}))), None);
    assert_eq!(tracked_app_name(&labelled("")), None);
}

#[test]
fn a_tracked_name_with_a_namespace_is_split_at_the_underscore() {
    assert_eq!(split_tracked("team_guestbook"), (Some("team"), "guestbook"));
    assert_eq!(split_tracked("guestbook"), (None, "guestbook"));
}

#[test]
fn an_app_that_lists_the_object_manages_it() {
    let m =
        managed_by(&labelled("guestbook"), &kind("deployments"), &apps_kind(), &[guestbook(self_healing())]).unwrap();
    assert_eq!(m.app.name, "guestbook");
    assert_eq!(m.app.namespace.as_deref(), Some("argocd"));
    assert!(m.app.kind.is("argoproj.io", "applications"));
    assert!(m.self_heal);
}

#[test]
fn self_heal_is_on_only_with_auto_sync_and_self_heal() {
    let heal = |policy: Value| {
        managed_by(&labelled("guestbook"), &kind("deployments"), &apps_kind(), &[guestbook(policy)])
            .map(|m| m.self_heal)
    };
    assert_eq!(heal(self_healing()), Some(true));
    assert_eq!(heal(json!({"automated": {"prune": true}})), Some(false));
    assert_eq!(heal(json!({})), Some(false));
    assert_eq!(heal(Value::Null), Some(false));
    // Argo CD 3.x can keep the settings with auto-sync turned off.
    assert_eq!(heal(json!({"automated": {"selfHeal": true, "enabled": false}})), Some(false));
}

/// Review focus 1: Helm sets the same label.
#[test]
fn a_helm_label_alone_is_never_enough() {
    let podinfo = labelled("podinfo");
    assert_eq!(managed_by(&podinfo, &kind("deployments"), &apps_kind(), &[]), None);
    // An app of that name that doesn't list the object doesn't manage it.
    let other = app_in("argocd", "podinfo", self_healing(), json!([resource("apps", "Deployment", "other", "web")]));
    assert_eq!(managed_by(&podinfo, &kind("deployments"), &apps_kind(), &[other]), None);
    // Nor one that lists something else of the same name.
    let service = app_in("argocd", "podinfo", self_healing(), json!([resource("", "Service", "shop", "web")]));
    assert_eq!(managed_by(&podinfo, &kind("deployments"), &apps_kind(), &[service]), None);
}

/// Review focus 2: apps in any namespace.
#[test]
fn of_two_apps_with_the_same_name_only_the_one_listing_the_object_counts() {
    let lists = json!([resource("apps", "Deployment", "shop", "web")]);
    let other = app_in("argocd", "guestbook", self_healing(), json!([]));
    let team = app_in("team", "guestbook", json!({}), lists.clone());
    let m =
        managed_by(&labelled("guestbook"), &kind("deployments"), &apps_kind(), &[other.clone(), team.clone()]).unwrap();
    assert_eq!((m.app.namespace.as_deref(), m.self_heal), (Some("team"), false));
    // The tracked name says which namespace, when both list it.
    let both = app_in("argocd", "guestbook", self_healing(), lists);
    let m = managed_by(&labelled("team_guestbook"), &kind("deployments"), &apps_kind(), &[both, team]).unwrap();
    assert_eq!(m.app.namespace.as_deref(), Some("team"));
    // And an app in another namespace than it names doesn't count.
    assert_eq!(
        managed_by(&labelled("team_guestbook"), &kind("deployments"), &apps_kind(), &[guestbook(self_healing())]),
        None
    );
}

#[test]
fn pods_are_never_managed() {
    let pod = object(json!({"apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": "web", "namespace": "shop", "labels": {"app.kubernetes.io/instance": "guestbook"}}}));
    let app = app_in("argocd", "guestbook", self_healing(), json!([resource("", "Pod", "shop", "web")]));
    assert_eq!(managed_by(&pod, &kind("pods"), &apps_kind(), &[app]), None);
}

#[test]
fn an_app_deploying_to_another_cluster_never_manages_an_object_here() {
    let mut app = guestbook(self_healing());
    app.data["spec"]["destination"] = json!({"name": "prod", "namespace": "shop"});
    assert_eq!(managed_by(&labelled("guestbook"), &kind("deployments"), &apps_kind(), &[app]), None);
}

#[test]
fn a_cluster_scoped_object_is_listed_without_a_namespace() {
    let ns = object(json!({"apiVersion": "v1", "kind": "Namespace",
        "metadata": {"name": "shop", "labels": {"app.kubernetes.io/instance": "guestbook"}}}));
    let app = app_in("argocd", "guestbook", self_healing(), json!([resource("", "Namespace", "", "shop")]));
    assert!(managed_by(&ns, &kind("namespaces"), &apps_kind(), &[app]).is_some());
}

#[test]
fn the_dialog_line_says_what_argo_cd_will_do() {
    let m = |self_heal| Managed {
        app: ObjectRef { kind: kind("deployments"), namespace: Some("argocd".into()), name: "guestbook".into() },
        self_heal,
    };
    for action in [GuardAction::Edit, GuardAction::Scale, GuardAction::Restart, GuardAction::Rollback] {
        assert_eq!(dialog_line(&m(true), action), "Argo CD (self-heal) will undo this.");
        assert_eq!(dialog_line(&m(false), action), "This makes Argo CD app guestbook OutOfSync.");
    }
    for action in [GuardAction::Delete, GuardAction::Kill] {
        assert_eq!(dialog_line(&m(true), action), "Argo CD will recreate it.");
        assert_eq!(dialog_line(&m(false), action), "This makes Argo CD app guestbook OutOfSync.");
    }
}

#[test]
fn the_explain_line_says_whether_a_change_is_undone() {
    let m = |self_heal| Managed {
        app: ObjectRef { kind: kind("deployments"), namespace: Some("argocd".into()), name: "guestbook".into() },
        self_heal,
    };
    assert_eq!(
        explain_line(&m(true)),
        "managed by Argo CD app guestbook (self-heal on): changes made here are undone within seconds"
    );
    assert_eq!(
        explain_line(&m(false)),
        "managed by Argo CD app guestbook (self-heal off): changes here make guestbook OutOfSync until the next sync"
    );
}
