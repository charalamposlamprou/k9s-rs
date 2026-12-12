use std::collections::HashMap;

use serde_json::{Value, json};

use super::*;
use crate::model::explain::{Evidence, ExplainInput, Group, Severity, explain, headline};
use crate::model::registry::{Registry, ResourceKind};

const NOW: i64 = 1_800_000_000;
const SHA: &str = "8088f4c0d970abb09e250248cc97e35623447cb5";

fn ts(offset: i64) -> String {
    k8s_openapi::jiff::Timestamp::from_second(NOW + offset).unwrap().to_string()
}

fn obj(v: Value) -> DynamicObject {
    serde_json::from_value(v).unwrap()
}

fn app(name: &str, spec: Value, status: Value) -> DynamicObject {
    obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": name, "namespace": "argocd", "uid": format!("uid-{name}")},
        "spec": spec, "status": status}))
}

fn source(path: &str) -> Value {
    json!({"path": path, "repoURL": "https://github.com/argoproj/argocd-example-apps.git", "targetRevision": "HEAD"})
}

fn auto_spec(path: &str) -> Value {
    json!({"source": source(path), "syncPolicy": {"automated": {}, "syncOptions": ["CreateNamespace=true"]}})
}

fn succeeded(finished: i64) -> Value {
    json!({"phase": "Succeeded", "message": "successfully synced (all tasks run)",
        "startedAt": ts(finished - 3), "finishedAt": ts(finished),
        "syncResult": {"revision": SHA, "resources": []}})
}

/// The dev cluster's `ok-guestbook`, synced 5 minutes ago.
fn ok_guestbook() -> DynamicObject {
    app(
        "ok-guestbook",
        auto_spec("guestbook"),
        json!({"health": {"status": "Healthy"}, "operationState": succeeded(-300),
            "resources": [
                {"health": {"status": "Healthy"}, "kind": "Service", "name": "guestbook-ui",
                 "namespace": "ok-guestbook", "status": "Synced", "version": "v1"},
                {"group": "apps", "health": {"status": "Healthy"}, "kind": "Deployment", "name": "guestbook-ui",
                 "namespace": "ok-guestbook", "status": "Synced", "version": "v1"}],
            "sync": {"revision": SHA, "status": "Synced"}}),
    )
}

/// The dev cluster's `degraded`: its Deployment's image doesn't exist.
fn degraded() -> DynamicObject {
    app(
        "degraded",
        auto_spec("kustomize-guestbook"),
        json!({"health": {"status": "Degraded"}, "operationState": succeeded(-300),
            "resources": [
                {"health": {"status": "Healthy"}, "kind": "Service", "name": "kustomize-guestbook-ui",
                 "namespace": "degraded", "status": "Synced", "version": "v1"},
                {"group": "apps", "health": {"status": "Degraded",
                    "message": "Deployment \"kustomize-guestbook-ui\" exceeded its progress deadline"},
                 "kind": "Deployment", "name": "kustomize-guestbook-ui", "namespace": "degraded",
                 "status": "Synced", "version": "v1"}],
            "sync": {"revision": SHA, "status": "Synced"}}),
    )
}

const INVALID: &str = "Deployment.apps \"sync-failed-helm-guestbook\" is invalid: \
    spec.template.spec.containers[0].imagePullPolicy: Unsupported value: \"Bogus\": \
    supported values: \"Always\", \"IfNotPresent\", \"Never\"";

/// The dev cluster's `sync-failed`: the API server rejects its Deployment.
fn sync_failed() -> DynamicObject {
    let op_message = format!("one or more objects failed to apply, reason: {INVALID} (retried 5 times).");
    app(
        "sync-failed",
        auto_spec("helm-guestbook"),
        json!({
            "conditions": [{"lastTransitionTime": ts(-60), "type": "SyncError",
                "message": format!("Failed sync attempt to {SHA}: {op_message}")}],
            "health": {"status": "Missing"},
            "operationState": {"phase": "Failed", "message": op_message, "retryCount": 5,
                "startedAt": ts(-360), "finishedAt": ts(-60),
                "syncResult": {"revision": SHA, "resources": [
                    {"group": "", "hookPhase": "Running", "kind": "Service",
                     "message": "service/sync-failed-helm-guestbook unchanged", "name": "sync-failed-helm-guestbook",
                     "namespace": "sync-failed", "status": "Synced", "syncPhase": "Sync", "version": "v1"},
                    {"group": "apps", "hookPhase": "Failed", "kind": "Deployment", "message": INVALID,
                     "name": "sync-failed-helm-guestbook", "namespace": "sync-failed", "status": "SyncFailed",
                     "syncPhase": "Sync", "version": "v1"}]}},
            "resources": [
                {"health": {"status": "Healthy"}, "kind": "Service", "name": "sync-failed-helm-guestbook",
                 "namespace": "sync-failed", "status": "Synced", "version": "v1"},
                {"group": "apps", "health": {"status": "Missing"}, "kind": "Deployment",
                 "name": "sync-failed-helm-guestbook", "namespace": "sync-failed", "status": "OutOfSync",
                 "version": "v1"}],
            "sync": {"revision": SHA, "status": "OutOfSync"}}),
    )
}

const NO_PATH: &str = "Failed to load target state: failed to generate manifest for source 1 of 1: rpc error: \
    code = Unknown desc = Manifest generation error (cached): no/such/path: app path does not exist";

/// The dev cluster's `comparison-error`: its path doesn't exist.
fn comparison_error() -> DynamicObject {
    app(
        "comparison-error",
        auto_spec("no/such/path"),
        json!({"conditions": [{"lastTransitionTime": ts(-60), "message": NO_PATH, "type": "ComparisonError"}],
            "health": {"status": "Healthy"}, "sync": {"status": "Unknown"}}),
    )
}

/// The dev cluster's `out-of-sync`: auto-sync off, its Deployment scaled by hand.
fn out_of_sync() -> DynamicObject {
    app(
        "out-of-sync",
        json!({"source": source("guestbook"), "syncPolicy": {"syncOptions": ["CreateNamespace=true"]}}),
        json!({"health": {"status": "Healthy"}, "operationState": succeeded(-600),
            "resources": [
                {"health": {"status": "Healthy"}, "kind": "Service", "name": "guestbook-ui",
                 "namespace": "out-of-sync", "status": "Synced", "version": "v1"},
                {"group": "apps", "health": {"status": "Healthy"}, "kind": "Deployment", "name": "guestbook-ui",
                 "namespace": "out-of-sync", "status": "OutOfSync", "version": "v1"}],
            "sync": {"revision": SHA, "status": "OutOfSync"}}),
    )
}

fn input(target: DynamicObject) -> ExplainInput {
    ExplainInput {
        target,
        pods: vec![],
        children: vec![],
        events: vec![],
        claims: vec![],
        previous_tail: HashMap::new(),
        nodes: vec![],
        deep: vec![],
        rollouts: vec![],
        drift: vec![],
        revisions: vec![],
        timed_out: false,
        revisions_timed_out: false,
        managed: None,
        now: NOW,
    }
}

fn titles(found: &[Finding]) -> Vec<&str> {
    found.iter().map(|f| f.title.as_str()).collect()
}

fn find<'a>(found: &'a [Finding], title: &str) -> &'a Finding {
    found.iter().find(|f| f.title == title).unwrap_or_else(|| panic!("no {title:?} in {:?}", titles(found)))
}

#[test]
fn the_headline_says_sync_health_and_revision() {
    assert_eq!(headline(&input(degraded())), "Application/degraded is Synced and Degraded (revision 8088f4c)");
    assert_eq!(headline(&input(ok_guestbook())), "Application/ok-guestbook is Synced and Healthy (revision 8088f4c)");
    // No revision known: none shown.
    assert_eq!(headline(&input(comparison_error())), "Application/comparison-error is Unknown and Healthy");
}

#[test]
fn an_error_condition_is_an_error_with_its_message() {
    let found = explain(&input(comparison_error()));
    let f = find(&found, "ComparisonError");
    assert_eq!((f.severity, f.group), (Severity::Error, Group::Rollout));
    assert_eq!(f.detail, NO_PATH);
    assert_eq!(
        f.evidence,
        Evidence::Object {
            kind: "applications".into(),
            namespace: Some("argocd".into()),
            name: "comparison-error".into(),
            uid: Some("uid-comparison-error".into()),
        }
    );
    assert!(!found.iter().any(|f| f.title == "No problems found"));
}

#[test]
fn invalid_spec_is_an_error_and_a_warning_condition_is_not() {
    let a = app(
        "a",
        auto_spec("x"),
        json!({"conditions": [
            {"type": "InvalidSpecError", "message": "application destination can't have both name and server"},
            {"type": "SharedResourceWarning", "message": "shared"}],
            "health": {"status": "Healthy"}, "sync": {"status": "Unknown"}}),
    );
    let found = app_findings(&a, &[], &[], &[], NOW);
    assert_eq!(titles(&found), ["InvalidSpecError"]);
    assert_eq!(found[0].detail, "application destination can't have both name and server");
}

#[test]
fn a_failed_latest_operation_says_why_and_names_each_failed_resource() {
    let found = explain(&input(sync_failed()));
    let f = find(&found, "last sync failed");
    assert_eq!((f.severity, f.group), (Severity::Error, Group::Rollout));
    let lines: Vec<&str> = f.detail.lines().collect();
    assert_eq!(
        lines,
        [
            format!("one or more objects failed to apply, reason: {INVALID} (retried 5 times)."),
            format!("Deployment sync-failed/sync-failed-helm-guestbook: {INVALID}"),
        ],
        "the Service that synced is not listed"
    );
    // Auto-sync is on without self-heal, but it's the sync that fails: no word on drift.
    assert_eq!(find(&found, "1 resource OutOfSync").detail, "Deployment sync-failed/sync-failed-helm-guestbook");
}

#[test]
fn a_failed_operation_of_a_synced_healthy_app_still_says_why() {
    // Review Focus 1: synced and healthy since, but the latest operation failed.
    let mut a = ok_guestbook();
    a.data["status"]["operationState"] =
        json!({"phase": "Error", "message": "ComparisonError: rpc error", "startedAt": ts(-90), "finishedAt": ts(-60)});
    let found = explain(&input(a));
    assert_eq!(find(&found, "last sync failed").detail, "ComparisonError: rpc error");
}

fn running(started: i64) -> DynamicObject {
    let mut a = ok_guestbook();
    a.data["status"]["operationState"] = json!({"phase": "Running", "message": "waiting for healthy state of apps/Deployment/web", "startedAt": ts(started)});
    a
}

#[test]
fn an_operation_running_over_five_minutes_is_a_warning() {
    let found = explain(&input(running(-720)));
    let f = find(&found, "sync running for 12m");
    assert_eq!((f.severity, f.group), (Severity::Warn, Group::Rollout));
    assert_eq!(f.detail, "Running: waiting for healthy state of apps/Deployment/web");
    let found = explain(&input(running(-120)));
    assert!(!found.iter().any(|f| f.title.starts_with("sync running")), "{:?}", titles(&found));
}

#[test]
fn out_of_sync_resources_are_listed_and_auto_sync_off_is_said() {
    let found = explain(&input(out_of_sync()));
    let f = find(&found, "1 resource OutOfSync");
    assert_eq!((f.severity, f.group), (Severity::Warn, Group::Rollout));
    assert_eq!(f.detail, "Deployment out-of-sync/guestbook-ui\nauto-sync is off");
}

#[test]
fn more_than_ten_out_of_sync_resources_end_in_and_n_more() {
    let resources: Vec<Value> = (0..12)
        .map(|i| json!({"kind": "ConfigMap", "name": format!("cm-{i:02}"), "namespace": "x", "status": "OutOfSync"}))
        .collect();
    let a = app(
        "big",
        auto_spec("x"),
        json!({"health": {"status": "Healthy"}, "resources": resources, "sync": {"revision": SHA, "status": "OutOfSync"}}),
    );
    let found = app_findings(&a, &[], &[], &[], NOW);
    let f = find(&found, "12 resources OutOfSync");
    let lines: Vec<&str> = f.detail.lines().collect();
    assert_eq!(lines.len(), 12, "{lines:?}");
    assert_eq!(lines[0], "ConfigMap x/cm-00");
    assert_eq!(lines[9], "ConfigMap x/cm-09");
    assert_eq!(lines[10], "… and 2 more");
    assert!(lines[11].starts_with("auto-sync is on without self-heal"), "{lines:?}");
}

#[test]
fn an_unhealthy_resource_is_a_finding_with_its_health_message() {
    let found = explain(&input(degraded()));
    let f = find(&found, "Deployment degraded/kustomize-guestbook-ui Degraded");
    assert_eq!((f.severity, f.group), (Severity::Error, Group::Rollout));
    assert_eq!(f.detail, "Deployment \"kustomize-guestbook-ui\" exceeded its progress deadline");
    assert_eq!(
        f.evidence,
        Evidence::Object {
            kind: "deployments".into(),
            namespace: Some("degraded".into()),
            name: "kustomize-guestbook-ui".into(),
            uid: None,
        }
    );
    // A Missing one is a warning; Healthy, Progressing and Suspended ones are fine.
    let found = explain(&input(sync_failed()));
    let f = find(&found, "Deployment sync-failed/sync-failed-helm-guestbook Missing");
    assert_eq!(f.severity, Severity::Warn);
    let mut a = degraded();
    a.data["status"]["resources"][0]["health"] = json!({"status": "Suspended"});
    a.data["status"]["resources"][1]["health"] = json!({"status": "Progressing"});
    let found = app_findings(&a, &[], &[], &[], NOW);
    assert_eq!(titles(&found), ["Application is Synced and Degraded"], "no resource is a problem");
}

fn deployments() -> ResourceKind {
    Registry::builtin().lookup("deployments").unwrap().clone()
}

fn deep_ref(name: &str) -> ObjectRef {
    ObjectRef { kind: deployments(), namespace: Some("degraded".into()), name: name.into() }
}

fn f(severity: Severity, group: Group, title: &str, detail: &str) -> Finding {
    Finding {
        severity,
        title: title.into(),
        detail: detail.into(),
        evidence: Evidence::None,
        group,
        restart: false,
        note: false,
    }
}

#[test]
fn a_deep_explain_adds_its_top_finding_indented() {
    let deep = vec![(
        deep_ref("kustomize-guestbook-ui"),
        vec![
            f(Severity::Info, Group::Healthy, "No problems found", ""),
            f(
                Severity::Error,
                Group::Containers,
                "kustomize-guestbook-ui-58b45f7d66-r89qf: guestbook-ui: image can't be pulled",
                "Back-off pulling image \"nginx:does-not-exist-k9srs\"\nnot found",
            ),
            f(Severity::Error, Group::Rollout, "rollout stuck", "timed out progressing"),
        ],
    )];
    let found = app_findings(&degraded(), &deep, &[], &[], NOW);
    let f = find(&found, "Deployment degraded/kustomize-guestbook-ui Degraded");
    assert_eq!(
        f.detail,
        "Deployment \"kustomize-guestbook-ui\" exceeded its progress deadline\n\
         \x20 kustomize-guestbook-ui-58b45f7d66-r89qf: guestbook-ui: image can't be pulled\n\
         \x20   Back-off pulling image \"nginx:does-not-exist-k9srs\"\n\
         \x20   not found"
    );
    // Another object's deep explain is not this one's.
    let found = app_findings(&degraded(), &[(deep_ref("other"), deep[0].1.clone())], &[], &[], NOW);
    let f = find(&found, "Deployment degraded/kustomize-guestbook-ui Degraded");
    assert_eq!(f.detail.lines().count(), 1);
}

fn root(children: &[(&str, &str)]) -> DynamicObject {
    let resources: Vec<Value> = children
        .iter()
        .map(|(name, sync)| {
            json!({"group": "argoproj.io", "kind": "Application", "name": name, "namespace": "argocd",
                "status": sync, "version": "v1alpha1"})
        })
        .collect();
    app(
        "root-apps",
        auto_spec("apps"),
        json!({"health": {"status": "Healthy"}, "operationState": succeeded(-300), "resources": resources,
            "sync": {"revision": SHA, "status": "Synced"}}),
    )
}

#[test]
fn an_app_of_apps_lists_degraded_and_out_of_sync_children_by_name() {
    let a = root(&[("example.guestbook", "Synced"), ("example.ok", "Synced"), ("example.drift", "Synced")]);
    let mut sick = degraded();
    sick.metadata.name = Some("example.guestbook".into());
    let mut drift = out_of_sync();
    drift.metadata.name = Some("example.drift".into());
    let mut ok = ok_guestbook();
    ok.metadata.name = Some("example.ok".into());
    let mut i = input(a);
    i.children = vec![sick, ok, drift];
    let found = explain(&i);
    let sick = find(&found, "child app example.guestbook is Synced and Degraded");
    assert_eq!((sick.severity, sick.group), (Severity::Error, Group::Rollout));
    assert_eq!(
        sick.evidence,
        Evidence::Object {
            kind: "applications".into(),
            namespace: Some("argocd".into()),
            name: "example.guestbook".into(),
            uid: Some("uid-degraded".into()),
        }
    );
    let drift = find(&found, "child app example.drift is OutOfSync and Healthy");
    assert_eq!(drift.severity, Severity::Warn);
    assert!(!found.iter().any(|f| f.title.contains("example.ok")), "{:?}", titles(&found));
    assert!(!found.iter().any(|f| f.title == "No problems found" || f.title.starts_with("last sync")));
}

#[test]
fn a_child_app_not_fetched_falls_back_to_its_resource_entry() {
    let a = root(&[("example.a", "OutOfSync"), ("example.b", "Synced")]);
    let found = child_findings(&a, &[]);
    assert_eq!(titles(&found), ["child app example.a is OutOfSync"]);
    assert_eq!(found[0].severity, Severity::Warn);
}

#[test]
fn a_healthy_app_says_no_problems_and_when_it_last_synced() {
    let found = explain(&input(ok_guestbook()));
    assert_eq!(titles(&found), ["No problems found", "last sync Succeeded 5m ago at 8088f4c"]);
    assert!(found.iter().all(|f| f.severity == Severity::Info && f.group == Group::Healthy));
    // Never synced: nothing to say about it.
    let mut a = ok_guestbook();
    a.data["status"].as_object_mut().unwrap().remove("operationState");
    assert_eq!(titles(&explain(&input(a))), ["No problems found"]);
}

#[test]
fn an_app_on_another_cluster_is_explained_from_its_status_and_says_where_its_resources_are() {
    let mut a = degraded();
    a.data["spec"]["destination"] = json!({"name": "prod", "namespace": "degraded"});
    assert!(deep_candidates(&a).is_empty(), "not looked up in this cluster");
    let found = explain(&input(a.clone()));
    let remote = find(&found, "resources are in cluster prod, so they aren't explained here");
    assert_eq!((remote.severity, remote.group), (Severity::Info, Group::Healthy));
    // What its status says still counts.
    find(&found, "Deployment degraded/kustomize-guestbook-ui Degraded");
    // A healthy one, by server: beside its last sync.
    let mut ok = ok_guestbook();
    ok.data["spec"]["destination"] = json!({"server": "https://prod.example.com:6443"});
    assert_eq!(
        titles(&explain(&input(ok))),
        [
            "No problems found",
            "last sync Succeeded 5m ago at 8088f4c",
            "resources are in cluster https://prod.example.com:6443, so they aren't explained here"
        ]
    );
    // This cluster, by name or server: looked up here.
    for local in [json!({"name": "in-cluster"}), json!({"server": "https://kubernetes.default.svc"})] {
        a.data["spec"]["destination"] = local;
        assert_eq!(deep_candidates(&a).len(), 1);
        assert!(!titles(&explain(&input(a.clone()))).iter().any(|t| t.starts_with("resources are in cluster")));
    }
}

#[test]
fn a_multi_source_app_lists_every_sources_condition() {
    let a = app(
        "multi",
        json!({"sources": [source("a"), source("b")]}),
        json!({"conditions": [
            {"type": "ComparisonError", "message": "failed to generate manifest for source 1 of 2: a: app path does not exist"},
            {"type": "ComparisonError", "message": "failed to generate manifest for source 2 of 2: b: app path does not exist"}],
            "health": {"status": "Healthy"},
            "sync": {"revisions": [SHA, "1111111222222"], "status": "Unknown"}}),
    );
    let found = explain(&input(a.clone()));
    let details: Vec<&str> = found.iter().filter(|f| f.title == "ComparisonError").map(|f| f.detail.as_str()).collect();
    assert_eq!(details.len(), 2, "{details:?}");
    assert!(details[0].contains("source 1 of 2") && details[1].contains("source 2 of 2"));
    assert_eq!(headline(&input(a)), "Application/multi is Unknown and Healthy (revision 8088f4c +1)");
}

#[test]
fn a_partial_result_says_some_details_timed_out() {
    let mut i = input(degraded());
    i.timed_out = true;
    let found = explain(&i);
    let f = find(&found, "some details timed out");
    assert_eq!(f.severity, Severity::Info);
}

#[test]
fn the_apps_own_warning_events_are_evidence_not_a_second_finding() {
    let mut i = input(sync_failed());
    i.events = vec![
        serde_json::from_value(json!({"metadata": {"name": "e1", "namespace": "argocd"},
            "involvedObject": {"kind": "Application", "name": "sync-failed", "namespace": "argocd",
                "uid": "uid-sync-failed"},
            "type": "Warning", "reason": "OperationCompleted", "count": 1, "lastTimestamp": ts(-60),
            "message": format!("Sync operation to {SHA} failed: one or more objects failed to apply")}))
        .unwrap(),
    ];
    let found = explain(&i);
    assert!(!found.iter().any(|f| f.title.starts_with("OperationCompleted")), "{:?}", titles(&found));
    let ev: Vec<&Finding> = found.iter().filter(|f| f.group == Group::Evidence).collect();
    assert_eq!(ev.len(), 1);
    assert!(ev[0].title.ends_with("  OperationCompleted"), "{}", ev[0].title);
}

#[test]
fn a_sync_error_repeating_the_failed_operation_is_left_to_that_finding() {
    let found = explain(&input(sync_failed()));
    assert!(!found.iter().any(|f| f.title == "SyncError"), "{:?}", titles(&found));
    // One that says something else still counts.
    let mut a = sync_failed();
    a.data["status"]["conditions"][0]["message"] = json!("error setting up sync: permission denied");
    let found = explain(&input(a));
    assert_eq!(find(&found, "SyncError").detail, "error setting up sync: permission denied");
}

#[test]
fn an_app_of_apps_lists_a_drifted_child_app_among_its_out_of_sync_resources() {
    let a = root(&[("example.guestbook", "OutOfSync"), ("example.ok", "Synced")]);
    let found = app_findings(&a, &[], &[], &[], NOW);
    assert_eq!(
        find(&found, "1 resource OutOfSync").detail,
        "Application argocd/example.guestbook\n\
         auto-sync is on without self-heal: changes made outside git stay until the next git change"
    );
}

#[test]
fn an_unhealthy_app_with_no_message_says_what_is_known_and_no_more() {
    let a = app(
        "quiet",
        auto_spec("x"),
        json!({"health": {"status": "Degraded"}, "operationState": succeeded(-300), "resources": [],
            "sync": {"revision": SHA, "status": "Synced"}}),
    );
    let found = explain(&input(a));
    assert_eq!(titles(&found), ["Application is Synced and Degraded"]);
    assert_eq!((found[0].severity, found[0].group), (Severity::Error, Group::Rollout));
    assert_eq!(found[0].detail, "Argo CD gives no message");
    // Unknown sync, or Missing health: a warning.
    let a = app("u", auto_spec("x"), json!({"health": {"status": "Healthy"}, "sync": {"status": "Unknown"}}));
    let found = explain(&input(a));
    assert_eq!(titles(&found), ["Application is Unknown and Healthy"]);
    assert_eq!(found[0].severity, Severity::Warn);
    let a = app("m", auto_spec("x"), json!({"health": {"status": "Missing"}, "sync": {"status": "Synced"}}));
    assert_eq!(titles(&explain(&input(a))), ["Application is Synced and Missing"]);
    // Progressing and Suspended are not problems.
    let a = app("p", auto_spec("x"), json!({"health": {"status": "Progressing"}, "sync": {"status": "Synced"}}));
    assert_eq!(titles(&explain(&input(a))), ["No problems found"]);
}

#[test]
fn a_degraded_app_of_apps_is_explained_by_its_children_not_the_no_message_line() {
    let mut a = root(&[("example.guestbook", "Synced")]);
    a.data["status"]["health"]["status"] = json!("Degraded");
    let mut sick = degraded();
    sick.metadata.name = Some("example.guestbook".into());
    let mut i = input(a);
    i.children = vec![sick];
    assert_eq!(titles(&explain(&i)), ["child app example.guestbook is Synced and Degraded"]);
}

#[test]
fn some_details_timed_out_is_a_note_not_a_finding() {
    let mut i = input(ok_guestbook());
    i.timed_out = true;
    let found = explain(&i);
    assert_eq!(
        titles(&found),
        ["No problems found", "last sync Succeeded 5m ago at 8088f4c", "some details timed out"]
    );
    assert!(!found.iter().any(Finding::counts));
    // Beside problems it stays, still not counted.
    let mut i = input(degraded());
    i.timed_out = true;
    let found = explain(&i);
    assert!(!find(&found, "some details timed out").counts());
    assert_eq!(found.iter().filter(|f| f.counts()).count(), 1);
}

#[test]
fn an_unhealthy_resources_evidence_is_its_deep_top_finding_else_the_resource_by_plural() {
    let pod = Evidence::Container {
        namespace: "degraded".into(),
        pod: "web-1".into(),
        container: "web".into(),
        previous: false,
        uid: Some("uid-web-1".into()),
    };
    let top = Finding { evidence: pod.clone(), ..f(Severity::Error, Group::Containers, "web-1: web: crash loop", "") };
    let found = app_findings(&degraded(), &[(deep_ref("kustomize-guestbook-ui"), vec![top])], &[], &[], NOW);
    assert_eq!(find(&found, "Deployment degraded/kustomize-guestbook-ui Degraded").evidence, pod);
    let a = app(
        "pods",
        auto_spec("x"),
        json!({"health": {"status": "Degraded"}, "resources": [{"version": "v1", "kind": "Pod", "name": "p",
            "namespace": "shop", "status": "Synced", "health": {"status": "Degraded"}}],
            "sync": {"revision": SHA, "status": "Synced"}}),
    );
    let found = app_findings(&a, &[], &[], &[], NOW);
    assert_eq!(
        find(&found, "Pod shop/p Degraded").evidence,
        Evidence::Object { kind: "pods".into(), namespace: Some("shop".into()), name: "p".into(), uid: None }
    );
}

#[test]
fn a_failed_resource_without_a_message_has_no_dangling_colon() {
    let mut a = sync_failed();
    a.data["status"]["operationState"]["syncResult"]["resources"][1]["message"] = json!("");
    let found = explain(&input(a));
    let lines: Vec<&str> = find(&found, "last sync failed").detail.lines().collect();
    assert_eq!(lines[1], "Deployment sync-failed/sync-failed-helm-guestbook");
}

// ---- Argo Rollouts ---------------------------------------------------------

const PAUSED_UID: &str = "941f3f73-8ade-4d93-ba1d-bec1aa5d612b";
const ABORTED_UID: &str = "7526579d-333d-4bd6-a432-8bf103742c55";
const ANALYSIS_MESSAGE: &str = "Metric \"always-fail\" assessed Failed due to failed (1) > failureLimit (0)";

fn rollout(name: &str, uid: &str, spec: Value, status: Value) -> DynamicObject {
    obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": name, "namespace": "rollouts", "uid": uid},
        "spec": spec, "status": status}))
}

fn canary_spec(app: &str, steps: Value) -> Value {
    json!({"replicas": 2, "revisionHistoryLimit": 2, "selector": {"matchLabels": {"app": app}},
        "strategy": {"canary": {"steps": steps}},
        "template": {"metadata": {"labels": {"app": app}},
            "spec": {"containers": [{"image": "nginx:1.27.2-alpine", "name": "app"}]}}})
}

/// The dev cluster's `canary-paused`: at its indefinite pause step, paused 10 minutes ago.
fn canary_paused() -> DynamicObject {
    rollout(
        "canary-paused",
        PAUSED_UID,
        canary_spec("canary-paused", json!([{"setWeight": 50}, {"pause": {}}])),
        json!({"HPAReplicas": 2, "availableReplicas": 2, "blueGreen": {}, "canary": {},
            "conditions": [
                {"message": "Rollout has minimum availability", "reason": "AvailableReason",
                 "status": "True", "type": "Available"},
                {"message": "Rollout is paused", "reason": "RolloutPaused", "status": "Unknown",
                 "type": "Progressing"},
                {"message": "Rollout is paused", "reason": "RolloutPaused", "status": "True", "type": "Paused"}],
            "controllerPause": true, "currentPodHash": "86d6ff55b9", "currentStepHash": "757f5f97b",
            "currentStepIndex": 1, "message": "CanaryPauseStep", "observedGeneration": "3",
            "pauseConditions": [{"reason": "CanaryPauseStep", "startTime": ts(-600)}],
            "phase": "Paused", "readyReplicas": 2, "replicas": 2, "selector": "app=canary-paused",
            "stableRS": "78c8b78cf7", "updatedReplicas": 1}),
    )
}

/// The dev cluster's `canary-aborted`: its analysis step failed and it aborted.
fn canary_aborted() -> DynamicObject {
    rollout(
        "canary-aborted",
        ABORTED_UID,
        canary_spec(
            "canary-aborted",
            json!([{"setWeight": 50},
                {"analysis": {"analysisRunMetadata": {}, "templates": [{"templateName": "always-fail"}]}},
                {"setWeight": 100}]),
        ),
        json!({"HPAReplicas": 2, "abort": true, "abortedAt": ts(-600), "availableReplicas": 2, "blueGreen": {},
            "canary": {"currentStepAnalysisRunStatus": {"message": ANALYSIS_MESSAGE,
                "name": "canary-aborted-c7496c9dd-2-1", "status": "Failed"}},
            "conditions": [
                {"message": "Rollout has minimum availability", "reason": "AvailableReason",
                 "status": "True", "type": "Available"},
                {"message": format!("Rollout aborted update to revision 2: {ANALYSIS_MESSAGE}"),
                 "reason": "RolloutAborted", "status": "False", "type": "Progressing"}],
            "currentPodHash": "c7496c9dd", "currentStepHash": "5b8dcdf9df", "currentStepIndex": 0,
            "message": format!("RolloutAborted: Rollout aborted update to revision 2: {ANALYSIS_MESSAGE}"),
            "observedGeneration": "3", "phase": "Degraded", "readyReplicas": 2, "replicas": 2,
            "selector": "app=canary-aborted", "stableRS": "564c84b75b"}),
    )
}

fn analysis_run(name: &str, owner: &str, hash: &str, status: Value) -> DynamicObject {
    obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "AnalysisRun",
        "metadata": {"name": name, "namespace": "rollouts", "uid": format!("uid-{name}"),
            "labels": {"rollout-type": "Step", "rollouts-pod-template-hash": hash, "step-index": "1"},
            "ownerReferences": [{"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout", "controller": true,
                "name": "canary-aborted", "uid": owner}]},
        "spec": {"metrics": [{"count": 1, "failureLimit": 0, "interval": "5s", "name": "always-fail",
            "provider": {"job": {"spec": {"backoffLimit": 0}}}}]},
        "status": status}))
}

/// `canary-aborted`'s AnalysisRun: its job metric failed.
fn always_fail() -> DynamicObject {
    analysis_run(
        "canary-aborted-c7496c9dd-2-1",
        ABORTED_UID,
        "c7496c9dd",
        json!({"completedAt": ts(-600), "dryRunSummary": {}, "message": ANALYSIS_MESSAGE,
            "metricResults": [{"count": 1, "failed": 1, "name": "always-fail", "phase": "Failed",
                "measurements": [{"finishedAt": ts(-600), "phase": "Failed", "startedAt": ts(-608),
                    "metadata": {"job-name": "424c41c6-2709-47ed-85db-29cb58c28e6a.always-fail.1",
                        "job-namespace": "rollouts"}}]}],
            "phase": "Failed", "runSummary": {"count": 1, "failed": 1}, "startedAt": ts(-608)}),
    )
}

fn replicaset(name: &str, owner: &str, replicas: i64, ready: i64) -> DynamicObject {
    obj(json!({"apiVersion": "apps/v1", "kind": "ReplicaSet",
        "metadata": {"name": name, "namespace": "rollouts", "uid": format!("uid-{name}"),
            "ownerReferences": [{"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout", "controller": true,
                "name": "x", "uid": owner}]},
        "spec": {"replicas": replicas},
        "status": {"replicas": replicas, "readyReplicas": ready, "availableReplicas": ready}}))
}

fn paused_replicasets() -> Vec<DynamicObject> {
    vec![
        replicaset("canary-paused-78c8b78cf7", PAUSED_UID, 1, 1),
        replicaset("canary-paused-86d6ff55b9", PAUSED_UID, 1, 1),
    ]
}

fn aborted_replicasets() -> Vec<DynamicObject> {
    vec![
        replicaset("canary-aborted-564c84b75b", ABORTED_UID, 2, 2),
        replicaset("canary-aborted-c7496c9dd", ABORTED_UID, 0, 0),
    ]
}

/// What a Rollout's explain is given: its ReplicaSets and AnalysisRuns as children.
fn rollout_input(target: DynamicObject, children: Vec<DynamicObject>) -> ExplainInput {
    ExplainInput { children, ..input(target) }
}

fn rollout_evidence(name: &str, uid: &str) -> Evidence {
    Evidence::Object {
        kind: "rollouts".into(),
        namespace: Some("rollouts".into()),
        name: name.into(),
        uid: Some(uid.into()),
    }
}

#[test]
fn a_rollouts_headline_says_its_phase_step_and_weight() {
    assert_eq!(headline(&input(canary_paused())), "Rollout/canary-paused is Paused (canary, step 1/2, weight 50%)");
    assert_eq!(headline(&input(canary_aborted())), "Rollout/canary-aborted is Degraded (canary, step 0/3, weight 0%)");
    let steps: Vec<Value> =
        (0..8).map(|i| if i == 2 { json!({"setWeight": 20}) } else { json!({"pause": {}}) }).collect();
    let r =
        rollout("web", "u", canary_spec("web", json!(steps)), json!({"phase": "Progressing", "currentStepIndex": 3}));
    assert_eq!(headline(&input(r)), "Rollout/web is Progressing (canary, step 3/8, weight 20%)");
    let bg = rollout("bg", "u", json!({"strategy": {"blueGreen": {}}}), json!({"phase": "Healthy"}));
    assert_eq!(headline(&input(bg)), "Rollout/bg is Healthy (blueGreen)");
}

#[test]
fn a_rollout_at_a_pause_step_is_a_warning_naming_the_step_and_its_replicasets() {
    let found = explain(&rollout_input(canary_paused(), paused_replicasets()));
    let f = find(&found, "paused at step 1/2 (pause step)");
    assert_eq!((f.severity, f.group), (Severity::Warn, Group::Rollout));
    assert_eq!(
        f.detail,
        "paused 10m ago, until promoted\n\
         canary canary-paused-86d6ff55b9: 1/1 ready\n\
         stable canary-paused-78c8b78cf7: 1/1 ready"
    );
    assert_eq!(f.evidence, rollout_evidence("canary-paused", PAUSED_UID));
    assert!(!found.iter().any(|f| f.title == "No problems found"));
}

#[test]
fn a_pause_step_with_a_duration_says_it() {
    let mut r = canary_paused();
    r.data["spec"]["strategy"]["canary"]["steps"][1] = json!({"pause": {"duration": "30m"}});
    let found = rollout_findings(&r, &[], &[], &[], &HashMap::new(), NOW);
    assert_eq!(titles(&found), ["paused at step 1/2 (pause step, 30m)"]);
    assert_eq!(found[0].detail, "paused 10m ago");
}

#[test]
fn a_rollout_paused_by_hand_says_so() {
    let mut r = canary_paused();
    r.data["spec"]["paused"] = json!(true);
    r.data["status"]["pauseConditions"] = json!([]);
    r.data["status"]["message"] = json!("manually paused");
    let found = rollout_findings(&r, &[], &[], &[], &HashMap::new(), NOW);
    assert_eq!(titles(&found), ["paused by user"]);
    assert_eq!(found[0].severity, Severity::Warn);
}

#[test]
fn an_aborted_rollout_is_an_error_with_its_message() {
    let found = explain(&rollout_input(canary_aborted(), aborted_replicasets()));
    let f = find(&found, "update aborted");
    assert_eq!((f.severity, f.group), (Severity::Error, Group::Rollout));
    assert_eq!(
        f.detail,
        format!(
            "RolloutAborted: Rollout aborted update to revision 2: {ANALYSIS_MESSAGE}\n\
             canary canary-aborted-c7496c9dd: 0/0 ready\n\
             stable canary-aborted-564c84b75b: 2/2 ready"
        )
    );
    assert_eq!(f.evidence, rollout_evidence("canary-aborted", ABORTED_UID));
    // Aborted says why it's Degraded: no second finding for that.
    assert!(!found.iter().any(|f| f.title == "Degraded"), "{:?}", titles(&found));
}

/// The ReplicaSets the explain was given, with their revisions and images, as the cluster has them.
fn with_revision(mut rs: DynamicObject, revision: &str, at: i64, image: &str) -> DynamicObject {
    rs.metadata.annotations = Some([("rollout.argoproj.io/revision".to_owned(), revision.to_owned())].into());
    rs.metadata.creation_timestamp = serde_json::from_value(json!(ts(at))).unwrap();
    rs.data["spec"]["template"] = json!({"spec": {"containers": [{"name": "app", "image": image}]}});
    rs
}

#[test]
fn an_aborted_rollout_names_its_last_change_from_the_replicasets_it_lists() {
    let [stable, canary] = <[DynamicObject; 2]>::try_from(aborted_replicasets()).unwrap();
    let children = vec![
        with_revision(stable, "1", -3600, "nginx:1.27-alpine"),
        with_revision(canary, "2", -615, "nginx:1.27.2-alpine"),
    ];
    let found = explain(&rollout_input(canary_aborted(), children));
    let f =
        find(&found, "last change: revision 2 (nginx:1.27.2-alpine), 10m ago; before: revision 1 (nginx:1.27-alpine)");
    assert_eq!((f.severity, f.group, f.counts()), (Severity::Info, Group::Rollout, false));
    assert_eq!(f.evidence, rollout_evidence("canary-aborted", ABORTED_UID));
    // Without revisions on its ReplicaSets, none.
    let found = explain(&rollout_input(canary_aborted(), aborted_replicasets()));
    assert!(!titles(&found).iter().any(|t| t.starts_with("last change")), "{:?}", titles(&found));
}

#[test]
fn a_failed_analysis_names_its_metric_and_points_at_the_analysis_run() {
    let mut children = aborted_replicasets();
    children.push(always_fail());
    let found = explain(&rollout_input(canary_aborted(), children));
    let f = find(&found, "analysis canary-aborted-c7496c9dd-2-1 failed: metric always-fail Failed");
    assert_eq!((f.severity, f.group), (Severity::Error, Group::Rollout));
    assert_eq!(
        f.detail,
        format!("{ANALYSIS_MESSAGE}\nmeasured by job 424c41c6-2709-47ed-85db-29cb58c28e6a.always-fail.1")
    );
    assert_eq!(
        f.evidence,
        Evidence::Object {
            kind: "analysisruns".into(),
            namespace: Some("rollouts".into()),
            name: "canary-aborted-c7496c9dd-2-1".into(),
            uid: Some("uid-canary-aborted-c7496c9dd-2-1".into()),
        }
    );
}

#[test]
fn a_failed_metric_shows_its_last_measurements_message_else_value() {
    let status = |last: Value| {
        json!({"phase": "Failed", "message": "Metric \"job-check\" assessed Failed",
            "metricResults": [{"name": "job-check", "phase": "Failed",
                "measurements": [{"phase": "Successful", "value": "0"}, last]}]})
    };
    let r = canary_aborted();
    let ar = analysis_run(
        "smoke-test",
        ABORTED_UID,
        "c7496c9dd",
        status(json!({"phase": "Failed", "message": "exit code 1"})),
    );
    let found = rollout_findings(&r, &[ar], &[], &[], &HashMap::new(), NOW);
    find(&found, "analysis smoke-test failed: metric job-check Failed (exit code 1)");
    let ar = analysis_run("smoke-test", ABORTED_UID, "c7496c9dd", status(json!({"phase": "Failed", "value": "0.42"})));
    let found = rollout_findings(&r, &[ar], &[], &[], &HashMap::new(), NOW);
    find(&found, "analysis smoke-test failed: metric job-check Failed (0.42)");
}

#[test]
fn an_analysis_run_of_an_older_revision_is_history() {
    let mut old = always_fail();
    old.metadata.labels.as_mut().unwrap().insert("rollouts-pod-template-hash".into(), "564c84b75b".into());
    let found = rollout_findings(&canary_aborted(), &[old], &[], &[], &HashMap::new(), NOW);
    assert!(!found.iter().any(|f| f.title.starts_with("analysis")), "{:?}", titles(&found));
}

#[test]
fn a_degraded_rollout_includes_its_pods_findings_as_a_deployment_does() {
    let r = rollout(
        "web",
        "uid-web",
        canary_spec("web", json!([{"setWeight": 50}])),
        json!({"phase": "Degraded", "replicas": 2, "availableReplicas": 1, "currentPodHash": "abc",
            "stableRS": "abc", "message": "ProgressDeadlineExceeded: ReplicaSet \"web-abc\" has timed out progressing."}),
    );
    let mut i = input(r);
    i.pods = vec![
        serde_json::from_value(json!({"metadata": {"name": "web-1", "namespace": "rollouts", "uid": "uid-web-1"},
            "spec": {"containers": [{"name": "web", "image": "nginx:nope"}]},
            "status": {"phase": "Pending", "containerStatuses": [{"name": "web", "ready": false,
                "restartCount": 0, "image": "nginx:nope", "imageID": "",
                "state": {"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image"}}}]}}))
        .unwrap(),
    ];
    let found = explain(&i);
    let f = find(&found, "Degraded");
    assert_eq!(f.severity, Severity::Error);
    assert_eq!(f.detail, "ProgressDeadlineExceeded: ReplicaSet \"web-abc\" has timed out progressing.");
    find(&found, "1 of 2 replicas unavailable");
    find(&found, "web-1: web: image can't be pulled");
}

#[test]
fn a_healthy_rollout_has_no_problems() {
    let r = rollout(
        "web",
        "uid-web",
        canary_spec("web", json!([{"setWeight": 50}])),
        json!({"phase": "Healthy", "replicas": 2, "availableReplicas": 2, "currentStepIndex": 1}),
    );
    assert_eq!(titles(&explain(&input(r))), ["No problems found"]);
}

#[test]
fn the_rollouts_own_abort_event_is_evidence_not_a_second_finding() {
    let mut i = rollout_input(canary_aborted(), aborted_replicasets());
    i.events = vec![
        serde_json::from_value(json!({"metadata": {"name": "e1", "namespace": "rollouts"},
            "involvedObject": {"kind": "Rollout", "name": "canary-aborted", "namespace": "rollouts",
                "uid": ABORTED_UID},
            "type": "Warning", "reason": "RolloutAborted", "count": 1, "lastTimestamp": ts(-600),
            "message": format!("Rollout aborted update to revision 2: {ANALYSIS_MESSAGE}")}))
        .unwrap(),
    ];
    let found = explain(&i);
    assert!(!found.iter().any(|f| f.title.starts_with("RolloutAborted")), "{:?}", titles(&found));
}

const JOB: &str = "424c41c6-2709-47ed-85db-29cb58c28e6a.always-fail.1";
const JOB_POD: &str = "424c41c6-2709-47ed-85db-29cb58c28e6a.always-fail.1-mcft4";

/// The dev cluster's `always-fail` job pod: its check exited 1.
fn always_fail_pod() -> DynamicObject {
    obj(json!({"apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": JOB_POD, "namespace": "rollouts", "uid": "da49d1b5-7bf9-42a5-8800-cb8be2793c94",
            "labels": {"batch.kubernetes.io/job-name": JOB, "job-name": JOB,
                "controller-uid": "89a5c661-0bbd-4fbe-b707-61da054b8d01"}},
        "spec": {"restartPolicy": "Never", "containers": [{"name": "fail", "image": "busybox:1.36",
            "command": ["sh", "-c", "echo 'check failed' >&2; exit 1"]}]},
        "status": {"phase": "Failed", "containerStatuses": [{"name": "fail", "ready": false, "restartCount": 0,
            "started": false, "image": "docker.io/library/busybox:1.36", "imageID": "", "lastState": {},
            "state": {"terminated": {"exitCode": 1, "reason": "Error",
                "startedAt": ts(-604), "finishedAt": ts(-604)}}}]}}))
}

#[test]
fn a_failed_job_metric_quotes_its_job_pods_last_output() {
    let mut children = aborted_replicasets();
    children.extend([always_fail(), always_fail_pod()]);
    let mut i = rollout_input(canary_aborted(), children);
    // The job pod's failed run is one of those whose last lines are fetched.
    let runs = crate::model::explain::last_runs(&i);
    assert!(runs.iter().any(|r| r.pod == JOB_POD && r.container == "fail" && !r.previous), "{runs:?}");
    i.previous_tail.insert((JOB_POD.into(), "fail".into()), vec!["check failed".into()]);
    let found = explain(&i);
    let f = find(&found, "analysis canary-aborted-c7496c9dd-2-1 failed: metric always-fail Failed");
    assert_eq!(f.detail, format!("{ANALYSIS_MESSAGE}\nmeasured by job {JOB}\nlast output: check failed"));
    // The job pod is the analysis's, not one of the Rollout's own pods.
    assert!(!found.iter().any(|f| f.title.starts_with(JOB_POD)), "{:?}", titles(&found));
}

#[test]
fn the_failed_jobs_of_a_rollout_are_its_current_runs_failed_job_measurements_at_most_two() {
    assert_eq!(failed_jobs(&canary_aborted(), &[always_fail()]), [("rollouts".to_owned(), JOB.to_owned())]);
    let mut old = always_fail();
    old.metadata.labels.as_mut().unwrap().insert("rollouts-pod-template-hash".into(), "564c84b75b".into());
    assert!(failed_jobs(&canary_aborted(), &[old]).is_empty());
    let mut three = always_fail();
    let m = three.data["status"]["metricResults"][0].clone();
    let mut metrics = vec![];
    for n in 0..3 {
        let mut m = m.clone();
        m["measurements"][0]["metadata"]["job-name"] = json!(format!("job-{n}"));
        metrics.push(m);
    }
    three.data["status"]["metricResults"] = json!(metrics);
    assert_eq!(failed_jobs(&canary_aborted(), &[three]).len(), 2);
}

#[test]
fn a_unitless_pause_duration_is_seconds() {
    let mut r = canary_paused();
    r.data["spec"]["strategy"]["canary"]["steps"][1] = json!({"pause": {"duration": "30"}});
    assert_eq!(
        titles(&rollout_findings(&r, &[], &[], &[], &HashMap::new(), NOW)),
        ["paused at step 1/2 (pause step, 30s)"]
    );
}

#[test]
fn a_pause_for_an_inconclusive_analysis_names_the_metric() {
    let mut r = canary_aborted();
    r.data["status"]["abort"] = json!(false);
    r.data["status"]["phase"] = json!("Paused");
    r.data["status"]["pauseConditions"] = json!([{"reason": "InconclusiveAnalysisRun", "startTime": ts(-600)}]);
    let ar = analysis_run(
        "error-rate-run",
        ABORTED_UID,
        "c7496c9dd",
        json!({"phase": "Inconclusive", "metricResults": [
            {"name": "success", "phase": "Successful", "measurements": [{"phase": "Successful", "value": "1"}]},
            {"name": "error-rate", "phase": "Inconclusive",
             "measurements": [{"phase": "Inconclusive", "value": "0.07"}]}]}),
    );
    let found = rollout_findings(&r, &[ar], &[], &[], &HashMap::new(), NOW);
    let f = find(&found, "paused: analysis inconclusive");
    assert_eq!(f.severity, Severity::Warn);
    assert_eq!(f.detail, "paused 10m ago\nanalysis error-rate-run: metric error-rate Inconclusive (0.07)");
    assert!(
        matches!(&f.evidence, Evidence::Object { kind, name, .. } if kind == "analysisruns" && name == "error-rate-run")
    );
}

#[test]
fn a_blue_green_paused_before_promotion_lists_its_preview_and_active_replicasets() {
    let r = rollout(
        "bg",
        "uid-bg",
        json!({"replicas": 2, "selector": {"matchLabels": {"app": "bg"}},
            "strategy": {"blueGreen": {"activeService": "bg-active", "previewService": "bg-preview",
                "autoPromotionEnabled": false}}}),
        json!({"phase": "Paused", "availableReplicas": 2, "replicas": 4, "currentPodHash": "7d9f8c6b5",
            "stableRS": "5c4b3a2f1", "message": "BlueGreenPause",
            "pauseConditions": [{"reason": "BlueGreenPause", "startTime": ts(-600)}],
            "blueGreen": {"activeSelector": "5c4b3a2f1", "previewSelector": "7d9f8c6b5"}}),
    );
    let sets = [replicaset("bg-5c4b3a2f1", "uid-bg", 2, 2), replicaset("bg-7d9f8c6b5", "uid-bg", 2, 2)];
    let found = rollout_findings(&r, &[], &sets, &[], &HashMap::new(), NOW);
    let f = find(&found, "paused before promotion");
    assert_eq!(f.severity, Severity::Warn);
    assert_eq!(
        f.detail,
        "paused 10m ago, until promoted\npreview bg-7d9f8c6b5: 2/2 ready\nactive bg-5c4b3a2f1: 2/2 ready"
    );
    assert_eq!(headline(&input(r)), "Rollout/bg is Paused (blueGreen)");
}

// ---- An app's Rollouts ------------------------------------------------------

/// An app managing the Rollout `rollouts/<name>`, OutOfSync, with that health, and `sync_policy`.
fn app_with_rollout(name: &str, health: &str, sync_policy: Value) -> DynamicObject {
    app(
        "canary-demo",
        json!({"source": source("canary"), "syncPolicy": sync_policy}),
        json!({"health": {"status": "Progressing"}, "operationState": succeeded(-300),
            "resources": [{"group": "argoproj.io", "health": {"status": health}, "kind": "Rollout",
                "name": name, "namespace": "rollouts", "status": "OutOfSync", "version": "v1alpha1"}],
            "sync": {"revision": SHA, "status": "OutOfSync"}}),
    )
}

fn paused_app() -> DynamicObject {
    app_with_rollout("canary-paused", "Suspended", json!({"automated": {}}))
}

#[test]
fn an_apps_paused_canary_says_its_step_weight_and_since_when() {
    let found = app_findings(&paused_app(), &[], &[canary_paused()], &[], NOW);
    let f = find(&found, "Rollout rollouts/canary-paused paused at step 1/2 (50%), until promoted");
    assert_eq!((f.severity, f.group), (Severity::Warn, Group::Rollout));
    assert_eq!(f.detail, "paused 10m ago");
    assert_eq!(f.evidence, rollout_evidence("canary-paused", PAUSED_UID));
    assert!(f.counts());
    // After the OutOfSync one.
    assert_eq!(
        titles(&found),
        ["1 resource OutOfSync", "Rollout rollouts/canary-paused paused at step 1/2 (50%), until promoted"]
    );
    // Through explain, the same.
    let mut i = input(paused_app());
    i.rollouts = vec![canary_paused()];
    let found = explain(&i);
    assert!(found.iter().any(|f| f.title.starts_with("Rollout rollouts/canary-paused paused")), "{found:?}");
}

#[test]
fn an_apps_canary_at_a_timed_pause_step_resumes_by_itself() {
    let mut r = canary_paused();
    r.data["spec"]["strategy"]["canary"]["steps"][1] = json!({"pause": {"duration": "30m"}});
    let found = app_findings(&paused_app(), &[], &[r], &[], NOW);
    find(&found, "Rollout rollouts/canary-paused paused at step 1/2 (50%), resumes by itself after 30m");
}

#[test]
fn an_apps_rollout_paused_by_hand_waits_too() {
    let mut r = canary_paused();
    r.data["spec"]["paused"] = json!(true);
    r.data["status"]["pauseConditions"] = json!([]);
    let found = app_findings(&paused_app(), &[], &[r], &[], NOW);
    let f = find(&found, "Rollout rollouts/canary-paused paused at step 1/2 (50%), until promoted");
    assert_eq!(f.detail, "", "no pause condition says since when");
}

#[test]
fn a_rollouts_place_leaves_out_a_weight_not_known() {
    let s = |strategy: &'static str, step: Option<(u32, u32)>, weight: Option<u32>| RolloutSummary {
        desired: 1,
        current: 1,
        up_to_date: 1,
        available: 1,
        strategy,
        step,
        weight,
        phase: "Paused".into(),
        message: String::new(),
        health_kind: crate::model::row::Health::Warn,
    };
    assert_eq!(paused_place(&s("Canary", Some((1, 8)), Some(20))), " at step 1/8 (20%)");
    assert_eq!(paused_place(&s("Canary", Some((1, 8)), None)), " at step 1/8");
    assert_eq!(paused_place(&s("BlueGreen", None, None)), " (blueGreen)");
}

#[test]
fn an_apps_paused_blue_green_waits_to_be_promoted() {
    let r = rollout(
        "bg",
        "uid-bg",
        json!({"replicas": 2, "strategy": {"blueGreen": {"activeService": "bg-active"}}}),
        json!({"phase": "Paused", "pauseConditions": [{"reason": "BlueGreenPause", "startTime": ts(-120)}]}),
    );
    let a = app_with_rollout("bg", "Suspended", json!({}));
    let found = app_findings(&a, &[], &[r], &[], NOW);
    let f = find(&found, "Rollout rollouts/bg paused (blueGreen), until promoted");
    assert_eq!((f.severity, f.detail.as_str()), (Severity::Warn, "paused 2m ago"));
}

#[test]
fn an_apps_progressing_canary_is_a_note_that_does_not_count() {
    let steps: Vec<Value> =
        (0..8).map(|i| if i == 0 { json!({"setWeight": 20}) } else { json!({"pause": {}}) }).collect();
    let r = rollout(
        "web",
        "uid-web",
        canary_spec("web", json!(steps)),
        json!({"phase": "Progressing", "currentStepIndex": 1}),
    );
    let mut a = app_with_rollout("web", "Progressing", json!({"automated": {"selfHeal": true}}));
    a.data["status"]["resources"][0]["status"] = json!("Synced");
    a.data["status"]["sync"]["status"] = json!("Synced");
    let found = app_findings(&a, &[], std::slice::from_ref(&r), &[], NOW);
    let f = find(&found, "Rollout rollouts/web at canary step 1/8 (20%)");
    assert_eq!((f.severity, f.group), (Severity::Info, Group::Rollout));
    assert_eq!(
        f.evidence,
        Evidence::Object {
            kind: "rollouts".into(),
            namespace: Some("rollouts".into()),
            name: "web".into(),
            uid: Some("uid-web".into()),
        }
    );
    assert!(!f.counts());
    let mut i = input(a);
    i.rollouts = vec![r];
    let found = explain(&i);
    assert!(!found.iter().any(Finding::counts), "{:?}", titles(&found));
    assert!(found.iter().any(|f| f.title == "Rollout rollouts/web at canary step 1/8 (20%)"), "{:?}", titles(&found));
}

#[test]
fn an_apps_degraded_rollout_keeps_its_deep_finding_only() {
    let a = app_with_rollout("canary-aborted", "Degraded", json!({}));
    let kind = ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: "Rollout".into(),
        plural: "rollouts".into(),
        singular: "rollout".into(),
        short_names: vec![],
        namespaced: true,
        verbs: vec![],
    };
    let deep = vec![(
        ObjectRef { kind, namespace: Some("rollouts".into()), name: "canary-aborted".into() },
        vec![f(Severity::Error, Group::Rollout, "update aborted", "")],
    )];
    let found = app_findings(&a, &deep, &[canary_aborted()], &[], NOW);
    assert_eq!(titles(&found), ["1 resource OutOfSync", "Rollout rollouts/canary-aborted Degraded"]);
}

#[test]
fn an_apps_rollouts_are_only_read_where_they_are_paused_or_progressing_here() {
    let mut a = app_with_rollout("canary-paused", "Suspended", json!({}));
    a.data["status"]["resources"].as_array_mut().unwrap().extend([
        json!({"group": "argoproj.io", "health": {"status": "Progressing"}, "kind": "Rollout", "name": "web",
            "namespace": "rollouts", "status": "Synced"}),
        json!({"group": "argoproj.io", "health": {"status": "Healthy"}, "kind": "Rollout", "name": "fine",
            "namespace": "rollouts", "status": "Synced"}),
        json!({"group": "argoproj.io", "health": {"status": "Degraded"}, "kind": "Rollout", "name": "broken",
            "namespace": "rollouts", "status": "Synced"}),
        json!({"group": "apps", "health": {"status": "Progressing"}, "kind": "Deployment", "name": "d",
            "namespace": "rollouts", "status": "Synced"}),
    ]);
    assert_eq!(
        rollout_candidates(&a),
        [("rollouts".to_owned(), "canary-paused".to_owned()), ("rollouts".to_owned(), "web".to_owned())]
    );
    a.data["spec"]["destination"] = json!({"server": "https://prod.example.com"});
    assert!(rollout_candidates(&a).is_empty(), "another cluster's");
    let found = app_findings(&a, &[], &[canary_paused()], &[], NOW);
    assert!(
        !found.iter().any(|f| f.title.starts_with("Rollout rollouts/canary-paused paused")),
        "{:?}",
        titles(&found)
    );
}

#[test]
fn an_out_of_sync_app_with_auto_sync_but_no_self_heal_says_drift_stays() {
    const NO_HEAL: &str = "auto-sync is on without self-heal: changes made outside git stay until the next git change";
    let detail = |policy: Value| {
        let found = app_findings(&app_with_rollout("canary-paused", "Healthy", policy), &[], &[], &[], NOW);
        find(&found, "1 resource OutOfSync").detail.clone()
    };
    assert_eq!(detail(json!({"automated": {}})), format!("Rollout rollouts/canary-paused\n{NO_HEAL}"));
    assert_eq!(
        detail(json!({"automated": {"prune": true, "selfHeal": false}})),
        format!("Rollout rollouts/canary-paused\n{NO_HEAL}")
    );
    assert_eq!(detail(json!({"automated": {"selfHeal": true}})), "Rollout rollouts/canary-paused");
    assert_eq!(detail(json!({})), "Rollout rollouts/canary-paused\nauto-sync is off");
    // While a sync runs, or after one failed, drift is not what keeps it OutOfSync.
    for phase in ["Running", "Terminating", "Failed", "Error"] {
        let mut a = app_with_rollout("canary-paused", "Healthy", json!({"automated": {}}));
        a.data["status"]["operationState"] =
            json!({"phase": phase, "message": "m", "startedAt": ts(-30), "finishedAt": ts(-10)});
        let found = app_findings(&a, &[], &[], &[], NOW);
        assert_eq!(find(&found, "1 resource OutOfSync").detail, "Rollout rollouts/canary-paused", "{phase}");
    }
}

#[test]
fn an_apps_rollout_paused_on_an_inconclusive_analysis_says_so() {
    let mut r = canary_paused();
    r.data["status"]["pauseConditions"] = json!([{"reason": "InconclusiveAnalysisRun", "startTime": ts(-600)}]);
    let found = app_findings(&paused_app(), &[], &[r], &[], NOW);
    let f = find(&found, "Rollout rollouts/canary-paused paused at step 1/2 (50%), analysis inconclusive");
    assert_eq!((f.severity, f.detail.as_str()), (Severity::Warn, "paused 10m ago"));
}

/// `status.history` as the user's cluster records it: (id, revision, seconds before NOW), oldest first.
fn with_history(mut a: DynamicObject, entries: &[(i64, &str, i64)]) -> DynamicObject {
    a.data["status"]["history"] = entries
        .iter()
        .map(|&(id, rev, ago)| {
            json!({"deployStartedAt": ts(-ago - 13), "deployedAt": ts(-ago), "id": id,
                "initiatedBy": {"automated": true}, "revision": rev, "source": source("guestbook")})
        })
        .collect();
    a
}

const OLD: &str = "3b2c1d0e9f8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c";

#[test]
fn an_app_that_is_not_fine_names_its_last_deploy_in_a_note() {
    // No history: no line.
    assert!(!titles(&explain(&input(degraded()))).iter().any(|t| t.starts_with("last deploy")));
    // One entry: no `before`.
    let found = explain(&input(with_history(degraded(), &[(0, SHA, 720)])));
    let f = find(&found, "last deploy 12m ago at 8088f4c");
    assert_eq!((f.severity, f.group, f.note, f.counts()), (Severity::Info, Group::Rollout, true, false));
    assert_eq!(found.iter().filter(|f| f.counts()).count(), 1, "the line doesn't count: {:?}", titles(&found));
    // Several, with re-syncs of the newest on top: before is the last different revision.
    let a = with_history(degraded(), &[(0, OLD, 10_800), (1, SHA, 3000), (2, SHA, 720)]);
    find(&explain(&input(a)), "last deploy 12m ago at 8088f4c (before: 3b2c1d0, 3h ago)");
    // Not fine with nothing else to say: the line beside what is known.
    let mut a = with_history(degraded(), &[(0, SHA, 720)]);
    a.data["status"]["resources"] = json!([]);
    assert_eq!(titles(&explain(&input(a))), ["Application is Synced and Degraded", "last deploy 12m ago at 8088f4c"]);
}

#[test]
fn a_fine_app_has_no_last_deploy_line() {
    let found = explain(&input(with_history(ok_guestbook(), &[(0, OLD, 10_800), (1, SHA, 300)])));
    assert_eq!(titles(&found), ["No problems found", "last sync Succeeded 5m ago at 8088f4c"]);
}

// ---- drift -------------------------------------------------------------------

/// A drift report on `r`: `outcome`.
fn drifted(
    r: &crate::model::drift::ManagedRef,
    outcome: crate::model::drift::DriftOutcome,
) -> crate::model::drift::DriftReport {
    crate::model::drift::DriftReport {
        kind: r.kind.clone(),
        namespace: r.namespace.clone(),
        name: r.name.clone(),
        applied_by: None,
        outcome,
        partial_ignores: false,
        out_of_sync: r.out_of_sync,
        stale_record: false,
    }
}

fn changed(path: &str, applied: &str, live: &str) -> crate::model::drift::DriftEntry {
    use crate::model::drift::{DriftEntry, Shown};
    DriftEntry::Changed { path: path.into(), applied: Shown::Value(applied.into()), live: Shown::Value(live.into()) }
}

#[test]
fn an_out_of_sync_resources_drift_is_a_note_under_the_out_of_sync_finding() {
    use crate::model::drift::{DriftOutcome, ManagedRef};
    let a = out_of_sync();
    let deployment = ManagedRef::from_status(&a.data["status"]["resources"][1]);
    let image = "spec.template.spec.containers[name=guestbook-ui].image";
    let report = drifted(
        &deployment,
        DriftOutcome::Drift(vec![
            changed(image, "gcr.io/guestbook:0.2", "nginx:1.27"),
            changed("spec.replicas", "1", "3"),
        ]),
    );
    let found = explain(&ExplainInput { drift: vec![(deployment.clone(), report)], ..input(a.clone()) });
    let names = titles(&found);
    let at = names.iter().position(|t| *t == "1 resource OutOfSync").expect("the finding");
    assert_eq!(names[at + 1], "guestbook-ui: 2 fields changed outside git (image, replicas)", "{names:?}");
    let f = &found[at + 1];
    assert_eq!((f.severity, f.group, f.note, f.counts()), (Severity::Info, Group::Rollout, true, false));
    assert_eq!(
        f.evidence,
        Evidence::Object {
            kind: "deployments".into(),
            namespace: Some("out-of-sync".into()),
            name: "guestbook-ui".into(),
            uid: None
        },
        "D on it opens the resource's drift"
    );
    let counted = found.iter().filter(|f| f.counts()).count();
    let without = explain(&input(a.clone()));
    assert_eq!(counted, without.iter().filter(|f| f.counts()).count(), "a note doesn't count");
    // No record: said; no drift, missing or not in git: nothing more than the list says.
    let no_record = drifted(&deployment, DriftOutcome::NoRecord);
    let found = explain(&ExplainInput { drift: vec![(deployment.clone(), no_record)], ..input(a.clone()) });
    find(&found, "guestbook-ui: no record of what Argo CD applied");
    for outcome in [DriftOutcome::NoDrift, DriftOutcome::Missing, DriftOutcome::NotInGit] {
        let found = explain(&ExplainInput {
            drift: vec![(deployment.clone(), drifted(&deployment, outcome))],
            ..input(a.clone())
        });
        assert_eq!(titles(&found), titles(&without));
    }
}

#[test]
fn a_rollouts_drift_note_points_at_the_rollout() {
    use crate::model::drift::{DriftOutcome, ManagedRef};
    let a = paused_app();
    let rollout = ManagedRef::from_status(&a.data["status"]["resources"][0]);
    let report = drifted(&rollout, DriftOutcome::Drift(vec![changed("spec.replicas", "1", "2")]));
    let found = app_findings(&a, &[], &[], &[(rollout.clone(), report)], NOW);
    let f = find(&found, "canary-paused: 1 field changed outside git (replicas)");
    let Evidence::Object { kind, name, .. } = &f.evidence else { panic!("{:?}", f.evidence) };
    assert_eq!(
        (kind.as_str(), name.as_str()),
        ("rollout", "canary-paused"),
        "the registry knows a Rollout by its singular"
    );
}

#[test]
fn drift_is_looked_for_in_at_most_five_out_of_sync_resources_that_exist_here() {
    let resource = |name: &str, status: &str, health: &str| {
        json!({"group": "apps", "version": "v1", "kind": "Deployment", "namespace": "x", "name": name,
            "status": status, "health": {"status": health}})
    };
    let mut resources = vec![resource("synced", "Synced", "Healthy"), resource("missing", "OutOfSync", "Missing")];
    let mut prune = resource("prune", "OutOfSync", "Healthy");
    prune["requiresPruning"] = json!(true);
    resources.push(prune);
    for i in 0..7 {
        resources.push(resource(&format!("d{i}"), "OutOfSync", "Healthy"));
    }
    let a = app("big", auto_spec("x"), json!({"resources": resources, "sync": {"status": "OutOfSync"}}));
    let names: Vec<String> = drift_candidates(&a).into_iter().map(|r| r.name).collect();
    assert_eq!(names, ["d0", "d1", "d2", "d3", "d4"]);
    assert!(drift_candidates(&a).iter().all(|r| r.out_of_sync && r.version == "v1"));
    // Another cluster's: not here.
    let mut remote = a.clone();
    remote.data["spec"]["destination"] = json!({"server": "https://prod.example.com:6443"});
    assert!(drift_candidates(&remote).is_empty());
}
