use super::*;
use base64::Engine;
use k8s_openapi::jiff::Timestamp;
use serde_json::json;

const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";
const APPLIED_AT: &str = "2026-12-11T09:00:00Z";
const FOOTER: &str = "Only fields Argo CD set are compared; fields added by hand aren't shown.";

fn at(t: &str) -> i64 {
    t.parse::<Timestamp>().unwrap().as_second()
}

fn now() -> i64 {
    at(APPLIED_AT) + 3 * 3600
}

fn object(value: Value) -> DynamicObject {
    serde_json::from_value(value).unwrap()
}

fn b64(s: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(s)
}

fn app(spec_extra: Value) -> DynamicObject {
    let mut spec = json!({
        "destination": {"namespace": "default", "server": "https://kubernetes.default.svc"},
        "project": "default",
        "source": {"path": "guestbook", "repoURL": "https://example.com/r.git", "targetRevision": "HEAD"}
    });
    if let Value::Object(extra) = spec_extra {
        spec.as_object_mut().unwrap().extend(extra);
    }
    object(json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": "guestbook", "namespace": "argocd"},
        "spec": spec,
        "status": {"sync": {"status": "OutOfSync"}}
    }))
}

fn plain_app() -> DynamicObject {
    app(json!({}))
}

fn reference(group: &str, kind: &str, name: &str) -> ManagedRef {
    ManagedRef {
        group: group.into(),
        kind: kind.into(),
        namespace: "default".into(),
        name: name.into(),
        version: "v1".into(),
        out_of_sync: true,
        requires_pruning: false,
    }
}

fn deployment_ref() -> ManagedRef {
    reference("apps", "Deployment", "guestbook-ui")
}

/// `managedFields` as the API server keeps them after Argo CD's (client-side)
/// apply, with `manager` owning the annotation, and the controller's status.
fn managed_fields(manager: &str, operation: &str) -> Value {
    json!([
        {"apiVersion": "apps/v1", "fieldsType": "FieldsV1", "manager": manager, "operation": operation,
         "time": APPLIED_AT,
         "fieldsV1": {"f:metadata": {"f:annotations": {".": {}, ("f:".to_owned() + LAST_APPLIED): {}},
                                     "f:labels": {".": {}, "f:app.kubernetes.io/instance": {}}},
                      "f:spec": {"f:replicas": {}}}},
        {"apiVersion": "apps/v1", "fieldsType": "FieldsV1", "manager": "kube-controller-manager",
         "operation": "Update", "subresource": "status", "time": "2026-12-11T09:00:05Z",
         "fieldsV1": {"f:status": {"f:replicas": {}}}}
    ])
}

/// What Argo CD applied for the guestbook example (as the annotation holds
/// it: `kubectl apply`'s record, `creationTimestamp: null` and all).
fn deployment_applied() -> Value {
    json!({
        "apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"annotations": {}, "labels": {"app.kubernetes.io/instance": "guestbook"},
                     "name": "guestbook-ui", "namespace": "default"},
        "spec": {
            "replicas": 1, "revisionHistoryLimit": 3,
            "selector": {"matchLabels": {"app": "guestbook-ui"}},
            "template": {
                "metadata": {"creationTimestamp": null, "labels": {"app": "guestbook-ui"}},
                "spec": {
                    "containers": [
                        {"name": "guestbook-ui", "image": "gcr.io/heptio-images/ks-guestbook-demo:0.2",
                         "ports": [{"containerPort": 80}],
                         "env": [{"name": "WORKERS", "value": "1"}],
                         "args": ["--port", "80"],
                         "resources": {"limits": {"cpu": "0.5", "memory": "1Gi"}, "requests": {"cpu": 0.1}}},
                        {"name": "sidecar", "image": "busybox:1.36", "resources": {}}
                    ],
                    "volumes": []
                }
            }
        },
        "status": {}
    })
}

/// The live object for `applied`, as the API server and the controller
/// leave it: defaults everywhere, quantities canonical, status.
fn live_from(applied: &Value, manager: &str) -> Value {
    let mut live = applied.clone();
    let m = &mut live["metadata"];
    m["annotations"] = json!({
        "deployment.kubernetes.io/revision": "3",
        LAST_APPLIED: applied.to_string(),
    });
    m["creationTimestamp"] = json!("2026-12-01T08:00:00Z");
    m["generation"] = json!(4);
    m["resourceVersion"] = json!("81234");
    m["uid"] = json!("0b8f0c3e-9f8a-4d0e-8a7c-2d4f1c6e5a11");
    m["managedFields"] = managed_fields(manager, "Update");
    let spec = &mut live["spec"];
    spec["progressDeadlineSeconds"] = json!(600);
    spec["strategy"] = json!({"rollingUpdate": {"maxSurge": "25%", "maxUnavailable": "25%"}, "type": "RollingUpdate"});
    let t = &mut spec["template"];
    t["metadata"].as_object_mut().unwrap().remove("creationTimestamp");
    let ps = &mut t["spec"];
    ps.as_object_mut().unwrap().remove("volumes");
    ps["dnsPolicy"] = json!("ClusterFirst");
    ps["restartPolicy"] = json!("Always");
    ps["schedulerName"] = json!("default-scheduler");
    ps["securityContext"] = json!({});
    ps["terminationGracePeriodSeconds"] = json!(30);
    // The API server keeps the containers in order, but a later edit may not.
    let containers = ps["containers"].as_array_mut().unwrap();
    for c in containers.iter_mut() {
        c["imagePullPolicy"] = json!("IfNotPresent");
        c["terminationMessagePath"] = json!("/dev/termination-log");
        c["terminationMessagePolicy"] = json!("File");
        if let Some(ports) = c["ports"].as_array_mut() {
            for p in ports {
                p["protocol"] = json!("TCP");
            }
        }
    }
    containers[0]["resources"] = json!({"limits": {"cpu": "500m", "memory": "1Gi"}, "requests": {"cpu": "100m"}});
    live["status"] = json!({"availableReplicas": 1, "observedGeneration": 4, "readyReplicas": 1, "replicas": 1,
                            "updatedReplicas": 1,
                            "conditions": [{"type": "Available", "status": "True", "reason": "MinimumReplicasAvailable"}]});
    live
}

fn deployment_live() -> Value {
    live_from(&deployment_applied(), "argocd-controller")
}

fn report(app: &DynamicObject, r: &ManagedRef, live: Value) -> DriftReport {
    drift(app, r, Some(&object(live)))
}

fn entries(report: &DriftReport) -> &[DriftEntry] {
    match &report.outcome {
        DriftOutcome::Drift(e) => e,
        other => panic!("no drift: {other:?}"),
    }
}

fn paths(report: &DriftReport) -> Vec<&str> {
    entries(report)
        .iter()
        .map(|e| match e {
            DriftEntry::Changed { path, .. } | DriftEntry::Removed { path, .. } | DriftEntry::Lines { path, .. } => {
                path.as_str()
            }
        })
        .collect()
}

fn value(s: &str) -> Shown {
    Shown::Value(s.into())
}

const IMAGE: &str = "spec.template.spec.containers[name=guestbook-ui].image";

// Review Focus 1: a live object full of defaults, nothing changed.

#[test]
fn defaults_the_server_added_are_not_drift() {
    let r = report(&plain_app(), &deployment_ref(), deployment_live());
    assert_eq!(r.outcome, DriftOutcome::NoDrift);
    assert_eq!(r.applied_by, Some(("argocd-controller".into(), true, Some(at(APPLIED_AT)))));
    assert_eq!((r.kind.as_str(), r.namespace.as_str(), r.name.as_str()), ("Deployment", "default", "guestbook-ui"));
    assert!(!r.partial_ignores);
}

#[test]
fn a_rollout_with_its_defaults_has_no_drift() {
    let applied = json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"annotations": {"argocd.argoproj.io/tracking-id": "canary:argoproj.io/Rollout:default/canary-demo"},
                     "name": "canary-demo", "namespace": "default"},
        "spec": {"replicas": 5, "revisionHistoryLimit": 2, "selector": {"matchLabels": {"app": "canary-demo"}},
            "strategy": {"canary": {"steps": [{"setWeight": 20}, {"pause": {}}, {"setWeight": 40}]}},
            "template": {"metadata": {"labels": {"app": "canary-demo"}},
                "spec": {"containers": [{"image": "argoproj/rollouts-demo:yellow", "name": "canary-demo",
                    "ports": [{"containerPort": 8080, "name": "http", "protocol": "TCP"}],
                    "resources": {"requests": {"cpu": "5m", "memory": "32Mi"}}}]}}}
    });
    let mut live = applied.clone();
    live["metadata"]["annotations"][LAST_APPLIED] = json!(applied.to_string());
    live["metadata"]["managedFields"] = managed_fields("argocd-controller", "Update");
    let c = &mut live["spec"]["template"]["spec"]["containers"][0];
    c["imagePullPolicy"] = json!("IfNotPresent");
    c["terminationMessagePath"] = json!("/dev/termination-log");
    live["spec"]["template"]["metadata"]["creationTimestamp"] = Value::Null;
    live["status"] = json!({"phase": "Healthy", "stableRS": "7bf84f9696", "HPAReplicas": 5});
    let r = report(&plain_app(), &reference("argoproj.io", "Rollout", "canary-demo"), live);
    assert_eq!(r.outcome, DriftOutcome::NoDrift);
}

// The view's text.

#[test]
fn a_changed_image_shows_what_argo_applied_and_what_is_live() {
    let mut live = deployment_live();
    live["spec"]["template"]["spec"]["containers"][0]["image"] = json!("gcr.io/heptio-images/ks-guestbook-demo:0.3");
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(
        entries(&r),
        [DriftEntry::Changed {
            path: IMAGE.into(),
            applied: value("gcr.io/heptio-images/ks-guestbook-demo:0.2"),
            live: value("gcr.io/heptio-images/ks-guestbook-demo:0.3"),
        }]
    );
    assert_eq!(
        render(&r, now()),
        [
            "Last applied by Argo CD at 2026-12-11 09:00 UTC (3h ago).",
            "",
            IMAGE,
            "-  gcr.io/heptio-images/ks-guestbook-demo:0.2      (what Argo CD applied)",
            "+  gcr.io/heptio-images/ks-guestbook-demo:0.3      (live now)",
            "",
            FOOTER,
        ]
    );
}

#[test]
fn values_of_different_widths_line_up() {
    let mut live = deployment_live();
    live["spec"]["replicas"] = json!(10);
    let r = report(&plain_app(), &deployment_ref(), live);
    let lines = render(&r, now());
    assert_eq!(&lines[2..5], ["spec.replicas", "-  1       (what Argo CD applied)", "+  10      (live now)"]);
}

#[test]
fn the_view_is_titled_with_kind_and_name() {
    let r = report(&plain_app(), &deployment_ref(), deployment_live());
    assert_eq!(title(&r), "drift: Deployment default/guestbook-ui");
}

#[test]
fn no_drift_says_so_and_on_out_of_sync_points_at_git() {
    let r = report(&plain_app(), &deployment_ref(), deployment_live());
    assert_eq!(
        render(&r, now()),
        [
            "Last applied by Argo CD at 2026-12-11 09:00 UTC (3h ago).",
            "",
            "No drift in the fields Argo CD set. git may have changed since the last sync (h shows the history).",
            "",
            FOOTER,
        ]
    );
    let synced = ManagedRef { out_of_sync: false, ..deployment_ref() };
    let r = report(&plain_app(), &synced, deployment_live());
    assert!(!r.out_of_sync);
    assert_eq!(render(&r, now())[2], "No drift in the fields Argo CD set.");
    assert_eq!(summary(&r), None);
}

#[test]
fn a_field_gone_live_is_removed() {
    let mut live = deployment_live();
    live["spec"]["template"]["spec"]["containers"][0].as_object_mut().unwrap().remove("env");
    live["spec"].as_object_mut().unwrap().remove("revisionHistoryLimit");
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(
        entries(&r),
        [
            DriftEntry::Removed { path: "spec.revisionHistoryLimit".into(), applied: value("3") },
            DriftEntry::Removed {
                path: "spec.template.spec.containers[name=guestbook-ui].env".into(),
                applied: value(r#"[{"name":"WORKERS","value":"1"}]"#),
            },
        ]
    );
    let lines = render(&r, now());
    assert_eq!(&lines[2..5], ["spec.revisionHistoryLimit", "-  3      (what Argo CD applied)", "+  (removed)"]);
}

#[test]
fn an_element_of_a_name_keyed_list_gone_live_is_removed_by_name() {
    let mut live = deployment_live();
    live["spec"]["template"]["spec"]["containers"].as_array_mut().unwrap().remove(1);
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(paths(&r), ["spec.template.spec.containers[name=sidecar]"]);
}

#[test]
fn positional_lists_use_indexes() {
    let mut live = deployment_live();
    live["spec"]["template"]["spec"]["containers"][0]["args"] = json!(["--port", "8080"]);
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(paths(&r), ["spec.template.spec.containers[name=guestbook-ui].args[1]"]);
}

#[test]
fn keys_with_dots_are_quoted_in_paths() {
    let mut live = deployment_live();
    live["metadata"]["labels"]["app.kubernetes.io/instance"] = json!("other");
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(paths(&r), [r#"metadata.labels["app.kubernetes.io/instance"]"#]);
    assert_eq!(summary(&r).unwrap(), "guestbook-ui: 1 field changed outside git (app.kubernetes.io/instance)");
}

// Review Focus 2: no false drift from how Kubernetes keeps things.

#[test]
fn reordered_containers_are_matched_by_name() {
    let mut live = deployment_live();
    live["spec"]["template"]["spec"]["containers"].as_array_mut().unwrap().reverse();
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(r.outcome, DriftOutcome::NoDrift);
}

#[test]
fn quantities_compare_by_value_where_kubernetes_normalises_them() {
    let mut applied = deployment_applied();
    applied["spec"]["template"]["spec"]["containers"][0]["resources"] =
        json!({"limits": {"cpu": "0.5", "memory": "1024Mi"}, "requests": {"cpu": 0.1}});
    let mut live = live_from(&applied, "argocd-controller");
    live["spec"]["template"]["spec"]["containers"][0]["resources"] =
        json!({"limits": {"cpu": "500m", "memory": "1Gi"}, "requests": {"cpu": "100m"}});
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(r.outcome, DriftOutcome::NoDrift);
}

#[test]
fn a_real_quantity_change_is_drift() {
    let mut live = deployment_live();
    live["spec"]["template"]["spec"]["containers"][0]["resources"]["limits"]["cpu"] = json!("1");
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(
        entries(&r),
        [DriftEntry::Changed {
            path: "spec.template.spec.containers[name=guestbook-ui].resources.limits.cpu".into(),
            applied: value("0.5"),
            live: value("1"),
        }]
    );
}

#[test]
fn an_env_value_is_a_string_not_a_number() {
    let mut live = deployment_live();
    live["spec"]["template"]["spec"]["containers"][0]["env"][0]["value"] = json!("1.0");
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(
        entries(&r),
        [DriftEntry::Changed {
            path: "spec.template.spec.containers[name=guestbook-ui].env[name=WORKERS].value".into(),
            applied: value("1"),
            live: value("1.0"),
        }]
    );
}

#[test]
fn quantities_are_not_normalised_in_free_strings() {
    let applied = json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"labels": {"app.kubernetes.io/instance": "guestbook"}, "name": "limits", "namespace": "default"},
        "data": {"cpu": "0.5", "port": "80"}});
    let mut live = applied.clone();
    live["metadata"]["annotations"] = json!({LAST_APPLIED: applied.to_string()});
    live["data"] = json!({"cpu": "500m", "port": "80"});
    let r = report(&plain_app(), &reference("", "ConfigMap", "limits"), live);
    assert_eq!(paths(&r), ["data.cpu"]);
}

fn service_applied() -> Value {
    json!({"apiVersion": "v1", "kind": "Service",
        "metadata": {"labels": {"app.kubernetes.io/instance": "guestbook"}, "name": "dns", "namespace": "default"},
        "spec": {"ports": [{"port": 53, "targetPort": "53"}, {"port": 53, "protocol": "UDP", "targetPort": 53}],
                 "selector": {"app": "dns"}}})
}

fn service_live(applied: &Value) -> Value {
    json!({"apiVersion": "v1", "kind": "Service",
        "metadata": {"annotations": {LAST_APPLIED: applied.to_string()},
                     "labels": {"app.kubernetes.io/instance": "guestbook"}, "name": "dns", "namespace": "default",
                     "managedFields": managed_fields("argocd-controller", "Update"),
                     "uid": "5d1e", "resourceVersion": "77", "creationTimestamp": "2026-12-01T08:00:00Z"},
        "spec": {"clusterIP": "10.96.12.7", "clusterIPs": ["10.96.12.7"], "internalTrafficPolicy": "Cluster",
                 "ipFamilies": ["IPv4"], "ipFamilyPolicy": "SingleStack", "sessionAffinity": "None", "type": "ClusterIP",
                 "ports": [{"port": 53, "protocol": "UDP", "targetPort": 53},
                           {"port": 53, "protocol": "TCP", "targetPort": 53}],
                 "selector": {"app": "dns"}},
        "status": {"loadBalancer": {}}})
}

#[test]
fn service_ports_are_matched_by_port_and_protocol() {
    let applied = service_applied();
    let r = report(&plain_app(), &reference("", "Service", "dns"), service_live(&applied));
    assert_eq!(r.outcome, DriftOutcome::NoDrift);

    let mut live = service_live(&applied);
    live["spec"]["ports"][0]["targetPort"] = json!(5353);
    let r = report(&plain_app(), &reference("", "Service", "dns"), live);
    assert_eq!(
        entries(&r),
        [DriftEntry::Changed {
            path: "spec.ports[port=53/UDP].targetPort".into(),
            applied: value("53"),
            live: value("5353")
        }]
    );
}

// Review Focus 3: a Secret's values never show.

const PLANTED: &str = "hunter2-planted-applied";
const PLANTED_LIVE: &str = "s3cret-planted-live";

fn secret_applied() -> Value {
    json!({"apiVersion": "v1", "kind": "Secret",
        "metadata": {"labels": {"app.kubernetes.io/instance": "guestbook"}, "name": "db", "namespace": "default"},
        "type": "Opaque",
        "stringData": {"password": PLANTED, "user": "admin-planted"},
        "data": {"token": b64("tok-planted")}})
}

fn secret_live(applied: &Value) -> Value {
    json!({"apiVersion": "v1", "kind": "Secret",
        "metadata": {"annotations": {LAST_APPLIED: applied.to_string()},
                     "labels": {"app.kubernetes.io/instance": "guestbook"}, "name": "db", "namespace": "default",
                     "managedFields": managed_fields("argocd-controller", "Update")},
        "type": "Opaque",
        "data": {"password": b64(PLANTED), "user": b64("admin-planted"), "token": b64("tok-planted")}})
}

#[test]
fn applied_string_data_is_compared_with_live_data() {
    let applied = secret_applied();
    let r = report(&plain_app(), &reference("", "Secret", "db"), secret_live(&applied));
    assert_eq!(r.outcome, DriftOutcome::NoDrift);
}

#[test]
fn a_secret_changed_by_hand_shows_only_paths() {
    let applied = secret_applied();
    let mut live = secret_live(&applied);
    live["data"]["password"] = json!(b64(PLANTED_LIVE));
    live["data"]["token"] = json!(b64("tok-planted-live"));
    live["data"].as_object_mut().unwrap().remove("user");
    let r = report(&plain_app(), &reference("", "Secret", "db"), live);
    assert_eq!(
        entries(&r),
        [
            DriftEntry::Changed { path: "data.password".into(), applied: Shown::Hidden, live: Shown::Hidden },
            DriftEntry::Changed { path: "data.token".into(), applied: Shown::Hidden, live: Shown::Hidden },
            DriftEntry::Removed { path: "data.user".into(), applied: Shown::Hidden },
        ]
    );
    let lines = render(&r, now());
    assert_eq!(&lines[2..5], ["data.password changed", "data.token changed", "data.user removed"]);
    let everything = format!("{}\n{:?}\n{}", lines.join("\n"), r, summary(&r).unwrap_or_default());
    for secret in [PLANTED, PLANTED_LIVE, "admin-planted", "tok-planted", "tok-planted-live"] {
        assert!(!everything.contains(secret), "{secret} shown");
        assert!(!everything.contains(&b64(secret)), "{secret} shown in base64");
    }
}

#[test]
fn a_secrets_multi_line_value_is_hidden_too() {
    let applied = json!({"apiVersion": "v1", "kind": "Secret",
        "metadata": {"labels": {"app.kubernetes.io/instance": "guestbook"}, "name": "db", "namespace": "default"},
        "stringData": {"config": "user=a\npassword=planted-one\n"}});
    let mut live = secret_live(&applied);
    live["data"] = json!({"config": b64("user=a\npassword=planted-two\n")});
    let r = report(&plain_app(), &reference("", "Secret", "db"), live);
    assert_eq!(
        entries(&r),
        [DriftEntry::Changed { path: "data.config".into(), applied: Shown::Hidden, live: Shown::Hidden }]
    );
    assert!(!format!("{r:?}{:?}", render(&r, now())).contains("planted-"));
}

// Review Focus 4: the app's ignoreDifferences.

#[test]
fn ignored_differences_are_not_drift() {
    let app = app(
        json!({"ignoreDifferences": [{"group": "apps", "kind": "Deployment", "jsonPointers": ["/spec/replicas"]}]}),
    );
    let mut live = deployment_live();
    live["spec"]["replicas"] = json!(4);
    let r = report(&app, &deployment_ref(), live);
    assert_eq!(r.outcome, DriftOutcome::NoDrift);
    assert!(!r.partial_ignores);
}

#[test]
fn ignore_rules_are_scoped_by_kind_group_name_and_namespace() {
    let mut live = deployment_live();
    live["spec"]["replicas"] = json!(4);
    for rule in [
        json!({"kind": "Deployment", "jsonPointers": ["/spec/replicas"]}),
        json!({"group": "apps", "kind": "StatefulSet", "jsonPointers": ["/spec/replicas"]}),
        json!({"group": "apps", "kind": "Deployment", "name": "other", "jsonPointers": ["/spec/replicas"]}),
        json!({"group": "apps", "kind": "Deployment", "namespace": "prod", "jsonPointers": ["/spec/replicas"]}),
    ] {
        let app = app(json!({"ignoreDifferences": [rule]}));
        let r = report(&app, &deployment_ref(), live.clone());
        assert_eq!(paths(&r), ["spec.replicas"], "{rule}");
    }
    let rule = json!({"group": "apps", "kind": "Deployment", "name": "guestbook-ui", "namespace": "default",
                      "jsonPointers": ["/spec/template/spec/containers/0", "/spec/replicas"]});
    live["spec"]["template"]["spec"]["containers"][0]["image"] = json!("x");
    let r = report(&app(json!({"ignoreDifferences": [rule]})), &deployment_ref(), live);
    assert_eq!(r.outcome, DriftOutcome::NoDrift);
}

#[test]
fn ignore_pointers_unescape_slashes() {
    let app = app(json!({"ignoreDifferences": [{"group": "apps", "kind": "Deployment",
        "jsonPointers": ["/metadata/labels/app.kubernetes.io~1instance"]}]}));
    let mut live = deployment_live();
    live["metadata"]["labels"]["app.kubernetes.io/instance"] = json!("other");
    let r = report(&app, &deployment_ref(), live);
    assert_eq!(r.outcome, DriftOutcome::NoDrift);
}

#[test]
fn rules_that_cant_be_applied_here_are_said() {
    let app = app(json!({"ignoreDifferences": [
        {"group": "apps", "kind": "Deployment", "jqPathExpressions": [".spec.template.spec.initContainers[]"]},
        {"kind": "Service", "managedFieldsManagers": ["kube-controller-manager"]}
    ]}));
    let r = report(&app, &deployment_ref(), deployment_live());
    assert!(r.partial_ignores);
    let lines = render(&r, now());
    assert_eq!(
        &lines[..3],
        [
            "Last applied by Argo CD at 2026-12-11 09:00 UTC (3h ago).",
            "Some of this app's ignore rules can't be applied here; Argo CD may not count all of this as drift.",
            "",
        ]
    );
    let service = report(&app, &reference("apps", "StatefulSet", "x"), deployment_live());
    assert!(!service.partial_ignores, "rules for other kinds don't count");
}

// Review Focus 5: who wrote the record.

#[test]
fn a_record_written_by_hand_is_said() {
    let mut live = deployment_live();
    live["metadata"]["managedFields"] = managed_fields("kubectl-client-side-apply", "Update");
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(r.applied_by, Some(("kubectl-client-side-apply".into(), false, Some(at(APPLIED_AT)))));
    assert_eq!(
        render(&r, now())[0],
        "Last applied by kubectl-client-side-apply at 2026-12-11 09:00 UTC (3h ago), not by Argo CD: the comparison is against that."
    );
}

#[test]
fn the_application_controller_counts_as_argo_cd() {
    let mut live = deployment_live();
    live["metadata"]["managedFields"] = managed_fields("argocd-application-controller", "Update");
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(r.applied_by, Some(("argocd-application-controller".into(), true, Some(at(APPLIED_AT)))));
    assert!(render(&r, now())[0].starts_with("Last applied by Argo CD at "));
}

#[test]
fn no_owner_of_the_record_leaves_out_the_header() {
    let mut live = deployment_live();
    live["metadata"].as_object_mut().unwrap().remove("managedFields");
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(r.applied_by, None);
    assert_eq!(
        render(&r, now())[0],
        "No drift in the fields Argo CD set. git may have changed since the last sync (h shows the history)."
    );
}

// The other cases.

#[test]
fn a_missing_object_will_be_created() {
    let r = drift(&plain_app(), &deployment_ref(), None);
    assert_eq!(r.outcome, DriftOutcome::Missing);
    assert_eq!(render(&r, now()), ["Deployment/guestbook-ui doesn't exist live: Argo CD will create it."]);
    assert_eq!(summary(&r), None);
}

#[test]
fn an_object_argo_cd_would_prune_is_not_in_git() {
    let prune = ManagedRef { requires_pruning: true, ..deployment_ref() };
    let r = report(&plain_app(), &prune, deployment_live());
    assert_eq!(r.outcome, DriftOutcome::NotInGit);
    assert_eq!(render(&r, now()), ["Not in git: Argo CD would prune it."]);
    assert_eq!(drift(&plain_app(), &prune, None).outcome, DriftOutcome::Missing);
}

#[test]
fn an_object_without_a_tracking_label_is_still_compared() {
    let mut live = deployment_live();
    live["metadata"].as_object_mut().unwrap().remove("labels");
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(paths(&r), ["metadata.labels"]);
}

#[test]
fn server_side_apply_leaves_no_record() {
    let mut live = deployment_live();
    live["metadata"]["annotations"].as_object_mut().unwrap().remove(LAST_APPLIED);
    live["metadata"]["managedFields"] = managed_fields("argocd-controller", "Apply");
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(r.outcome, DriftOutcome::NoRecordSsa);
    assert_eq!(r.applied_by, None);
    assert_eq!(render(&r, now()), ["Argo CD applies this with server-side apply; there's no record to compare."]);
    assert_eq!(summary(&r).unwrap(), "guestbook-ui: no record of what Argo CD applied");
}

#[test]
fn no_record_otherwise() {
    let mut live = deployment_live();
    live["metadata"]["annotations"].as_object_mut().unwrap().remove(LAST_APPLIED);
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(r.outcome, DriftOutcome::NoRecord);
    assert_eq!(render(&r, now()).len(), 1);
    assert_eq!(
        render(&r, now())[0],
        "No record of what was applied (server-side apply, Replace, or an object too large for the annotation); nothing to compare."
    );
    assert_eq!(summary(&r).unwrap(), "guestbook-ui: no record of what Argo CD applied");
}

#[test]
fn a_multi_line_value_is_a_line_diff() {
    let conf = "server {\n  listen 80;\n  root /srv;\n  gzip on;\n}\n";
    let applied = json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"labels": {"app.kubernetes.io/instance": "guestbook"}, "name": "nginx", "namespace": "default"},
        "data": {"nginx.conf": conf}});
    let mut live = applied.clone();
    live["metadata"]["annotations"] = json!({LAST_APPLIED: applied.to_string()});
    live["data"]["nginx.conf"] = json!("server {\n  listen 8080;\n  root /srv;\n}\n");
    let r = report(&plain_app(), &reference("", "ConfigMap", "nginx"), live);
    assert_eq!(
        entries(&r),
        [DriftEntry::Lines {
            path: r#"data["nginx.conf"]"#.into(),
            lines: vec![('-', "  listen 80;".into()), ('+', "  listen 8080;".into()), ('-', "  gzip on;".into()),],
        }]
    );
    assert_eq!(
        &render(&r, now())[..4],
        [r#"data["nginx.conf"]"#, "-    listen 80;", "+    listen 8080;", "-    gzip on;"]
    );
}

#[test]
fn long_values_are_cut() {
    let mut live = deployment_live();
    let long = "x".repeat(300);
    live["spec"]["template"]["spec"]["containers"][0]["image"] = json!(long);
    let r = report(&plain_app(), &deployment_ref(), live);
    let DriftEntry::Changed { live: Shown::Value(v), .. } = &entries(&r)[0] else { panic!() };
    assert_eq!(v.chars().count(), 201);
    assert!(v.ends_with('…'));
}

#[test]
fn applied_nulls_and_empties_equal_absent() {
    // deployment_applied has `creationTimestamp: null`, `status: {}`,
    // `resources: {}` and `volumes: []`; the live one has none of them.
    let r = report(&plain_app(), &deployment_ref(), deployment_live());
    assert_eq!(r.outcome, DriftOutcome::NoDrift);
}

// The explain line.

#[test]
fn the_summary_names_the_fields() {
    let mut live = deployment_live();
    live["spec"]["template"]["spec"]["containers"][0]["image"] = json!("x:1");
    live["spec"]["replicas"] = json!(3);
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(summary(&r).unwrap(), "guestbook-ui: 2 fields changed outside git (replicas, image)");
}

#[test]
fn the_summary_names_three_fields_then_counts() {
    let mut live = deployment_live();
    let c = &mut live["spec"]["template"]["spec"]["containers"];
    c[0]["image"] = json!("x:1");
    c[1]["image"] = json!("y:1");
    c[0]["args"] = json!(["--port", "81"]);
    c[0]["env"][0]["value"] = json!("2");
    live["spec"]["replicas"] = json!(3);
    live["spec"]["revisionHistoryLimit"] = json!(1);
    let r = report(&plain_app(), &deployment_ref(), live);
    assert_eq!(
        summary(&r).unwrap(),
        "guestbook-ui: 6 fields changed outside git (replicas, revisionHistoryLimit, args +2)"
    );
}

#[test]
fn a_managed_ref_comes_from_the_apps_status() {
    let r = ManagedRef::from_status(&json!({"group": "apps", "kind": "Deployment", "namespace": "default",
        "name": "guestbook-ui", "status": "OutOfSync", "version": "v1"}));
    assert_eq!(r, deployment_ref());
    let core = ManagedRef::from_status(&json!({"kind": "Service", "namespace": "default", "name": "dns",
        "status": "Synced", "version": "v1", "requiresPruning": true}));
    assert_eq!(
        (core.group.as_str(), core.version.as_str(), core.out_of_sync, core.requires_pruning),
        ("", "v1", false, true)
    );
}

#[test]
fn only_line_endings_or_the_final_newline_differing_is_said() {
    let applied = json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"labels": {"app.kubernetes.io/instance": "guestbook"}, "name": "nginx", "namespace": "default"},
        "data": {"a": "x\ny\n", "b": "x\ny"}});
    let mut live = applied.clone();
    live["metadata"]["annotations"] = json!({LAST_APPLIED: applied.to_string()});
    live["data"] = json!({"a": "x\r\ny\r\n", "b": "x\ny\n"});
    let r = report(&plain_app(), &reference("", "ConfigMap", "nginx"), live);
    assert_eq!(paths(&r), ["data.a", "data.b"]);
    assert_eq!(
        render(&r, now()),
        [
            "data.a",
            "only the line endings or the final newline differ",
            "",
            "data.b",
            "only the line endings or the final newline differ",
            "",
            FOOTER,
        ]
    );
    assert_eq!(summary(&r).unwrap(), "nginx: 2 fields changed outside git (a, b)");
}

#[test]
fn ignore_rule_groups_and_kinds_are_globs() {
    let mut live = deployment_live();
    live["spec"]["replicas"] = json!(4);
    for (group, kind, ignored) in
        [("*", "Deploy*", true), ("ap*", "*ment", true), ("*.io", "*", false), ("apps", "Stateful*", false)]
    {
        let app =
            app(json!({"ignoreDifferences": [{"group": group, "kind": kind, "jsonPointers": ["/spec/replicas"]}]}));
        let r = report(&app, &deployment_ref(), live.clone());
        assert_eq!(r.outcome == DriftOutcome::NoDrift, ignored, "{group} {kind}");
    }
}

#[test]
fn a_record_older_than_argo_cds_server_side_apply_may_be_out_of_date() {
    let mut live = deployment_live();
    live["metadata"]["managedFields"].as_array_mut().unwrap().push(json!(
        {"apiVersion": "apps/v1", "fieldsType": "FieldsV1", "manager": "argocd-controller", "operation": "Apply",
         "time": "2026-12-11T10:00:00Z", "fieldsV1": {"f:spec": {"f:replicas": {}}}}));
    let r = report(&plain_app(), &deployment_ref(), live);
    assert!(r.stale_record);
    assert_eq!(
        &render(&r, now())[..3],
        [
            "Last applied by Argo CD at 2026-12-11 09:00 UTC (3h ago).",
            "The record may be out of date: Argo CD now applies this with server-side apply.",
            "",
        ]
    );
    assert!(!report(&plain_app(), &deployment_ref(), deployment_live()).stale_record);
}
