use super::*;
use crate::model::registry::{Registry, ResourceKind};
use serde_json::json;

fn object(value: serde_json::Value) -> DynamicObject {
    serde_json::from_value(value).unwrap()
}

fn row(kind: &str, value: serde_json::Value) -> Row {
    let kind = Registry::builtin().lookup(kind).unwrap().clone();
    let cols = ColumnSet::for_kind(&kind);
    let row = cols.project(&object(value));
    assert_eq!(row.cells.len(), cols.columns.len(), "one cell per column");
    row
}

fn cells(r: &Row) -> Vec<&str> {
    r.cells.iter().map(String::as_str).collect()
}

#[test]
fn generic_row_from_metadata() {
    let kind = Registry::builtin().lookup("sa").unwrap().clone();
    let cols = ColumnSet::for_kind(&kind);
    assert!(cols.is_generic());
    let row = cols.project(&object(json!({
        "apiVersion": "v1", "kind": "ServiceAccount",
        "metadata": {"name": "sa", "namespace": "shop", "uid": "u1",
                     "creationTimestamp": "2026-01-01T00:00:00Z", "labels": {"app": "web"}}
    })));
    assert_eq!((row.key.as_str(), row.namespace.as_str(), row.name.as_str()), ("u1", "shop", "sa"));
    assert_eq!(row.created, Some(1767225600));
    assert_eq!(&*row.labels, &[("app".to_string(), "web".to_string())]);
    assert_eq!(cells(&row), vec![""]);
}

#[test]
fn pod() {
    let r = row(
        "po",
        json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "web-1", "namespace": "shop"},
            "spec": {"nodeName": "node-a", "containers": [{"name": "a"}]},
            "status": {"phase": "Running", "podIP": "10.0.0.7", "containerStatuses": [
                {"name": "a", "ready": true, "restartCount": 2, "image": "x", "imageID": "", "state": {"running": {}}}]}
        }),
    );
    assert_eq!(cells(&r), vec!["1/1", "Running", "2", "10.0.0.7", "node-a", "", "", ""]);
    assert_eq!(r.health, Health::Ok);
}

#[test]
fn a_pod_without_an_ip_or_node_shows_none() {
    for (spec, status) in [
        (json!({"containers": [{"name": "a"}]}), json!({"phase": "Pending"})),
        (json!({"nodeName": "", "containers": [{"name": "a"}]}), json!({"phase": "Pending", "podIP": null})),
    ] {
        let r = row(
            "po",
            json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "web-1"}, "spec": spec, "status": status}),
        );
        assert_eq!(&cells(&r)[3..5], ["<none>", "<none>"], "IP and NODE");
    }
}

#[test]
fn a_pod_that_is_not_a_valid_pod_still_gets_its_cells_best_effort() {
    // Intentional: the untyped projection reads what it can, where the typed
    // round trip used to give up with no cells and a warning.
    let r = row(
        "po",
        json!({
            "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "odd"},
            "spec": {"nodeName": "node-a", "containers": "nope"},
            "status": {"phase": "Running", "podIP": 7}
        }),
    );
    assert_eq!(&cells(&r)[3..5], ["<none>", "node-a"], "a non-string IP is none, the node is still read");
}

#[test]
fn deployment_not_ready_is_a_warning() {
    let r = row(
        "deploy",
        json!({
            "apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web"},
            "spec": {"replicas": 3, "selector": {}, "template": {}},
            "status": {"readyReplicas": 1, "updatedReplicas": 3, "availableReplicas": 1}
        }),
    );
    assert_eq!(cells(&r), vec!["1/3", "Progressing", "3", "1", ""]);
    assert_eq!(r.health, Health::Warn);
}

#[test]
fn service() {
    let r = row(
        "svc",
        json!({
            "apiVersion": "v1", "kind": "Service", "metadata": {"name": "web"},
            "spec": {"type": "NodePort", "clusterIP": "10.96.0.10",
                     "ports": [{"port": 80, "nodePort": 30080}, {"port": 53, "protocol": "UDP"}]}
        }),
    );
    assert_eq!(cells(&r), vec!["NodePort", "10.96.0.10", "<none>", "80:30080/TCP,53/UDP", ""]);
    let lb = row(
        "svc",
        json!({
            "apiVersion": "v1", "kind": "Service", "metadata": {"name": "lb"},
            "spec": {"type": "LoadBalancer", "clusterIP": "10.96.0.11", "ports": [{"port": 443}]}
        }),
    );
    assert_eq!(lb.cells[2], "<pending>");
}

#[test]
fn node() {
    let r = row(
        "no",
        json!({
            "apiVersion": "v1", "kind": "Node",
            "metadata": {"name": "cp", "labels": {"node-role.kubernetes.io/control-plane": ""}},
            "spec": {"unschedulable": true},
            "status": {"conditions": [{"type": "Ready", "status": "True"}],
                       "nodeInfo": {"kubeletVersion": "v1.33.1", "architecture": "", "bootID": "", "containerRuntimeVersion": "",
                                    "kernelVersion": "", "kubeProxyVersion": "", "machineID": "", "operatingSystem": "",
                                    "osImage": "", "systemUUID": ""},
                       "addresses": [{"type": "InternalIP", "address": "172.18.0.2"}],
                       "allocatable": {"cpu": "4", "memory": "8Gi"}}
        }),
    );
    assert_eq!(
        cells(&r),
        vec!["Ready,SchedulingDisabled", "control-plane", "…", "v1.33.1", "172.18.0.2", "", "", "", "", ""]
    );
    assert_eq!(r.allocatable, Some((4000, 8 << 30)), "what %CPU and %MEM divide by");
    assert_eq!(r.health, Health::Warn);
}

#[test]
fn secret_shows_only_a_count() {
    let r = row(
        "secret",
        json!({
            "apiVersion": "v1", "kind": "Secret", "metadata": {"name": "db"},
            "type": "Opaque", "data": {"password": "aHVudGVyMg==", "user": "YWRtaW4="}
        }),
    );
    assert_eq!(cells(&r), vec!["Opaque", "2", ""]);
    assert!(!format!("{r:?}").contains("aHVudGVyMg"), "no value in the row");
}

#[test]
fn job_and_cronjob() {
    let r = row(
        "job",
        json!({
            "apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "j"},
            "spec": {"completions": 1, "template": {}},
            "status": {"succeeded": 1, "conditions": [{"type": "Complete", "status": "True"}]}
        }),
    );
    assert_eq!((cells(&r), r.health), (vec!["Complete", "1/1", ""], Health::Done));
    let r = row(
        "cj",
        json!({
            "apiVersion": "batch/v1", "kind": "CronJob", "metadata": {"name": "c"},
            "spec": {"schedule": "*/5 * * * *", "jobTemplate": {}},
            "status": {"lastScheduleTime": "2026-01-01T00:00:00Z"}
        }),
    );
    assert_eq!(cells(&r), vec!["*/5 * * * *", "false", "0", "1767225600", ""]);
}

#[test]
fn pvc_and_event() {
    let r = row(
        "pvc",
        json!({
            "apiVersion": "v1", "kind": "PersistentVolumeClaim", "metadata": {"name": "data"},
            "spec": {"volumeName": "pv-1", "storageClassName": "standard"},
            "status": {"phase": "Bound", "accessModes": ["ReadWriteOnce"], "capacity": {"storage": "1Gi"}}
        }),
    );
    assert_eq!(cells(&r), vec!["Bound", "pv-1", "1Gi", "RWO", "standard", ""]);
    let r = row(
        "ev",
        json!({
            "apiVersion": "v1", "kind": "Event", "metadata": {"name": "e"},
            "involvedObject": {"kind": "Pod", "name": "web-1"},
            "type": "Warning", "reason": "BackOff", "message": "Back-off\nrestarting",
            "lastTimestamp": "2026-01-01T00:00:00Z"
        }),
    );
    assert_eq!(cells(&r), vec!["1767225600", "Warning", "BackOff", "pod/web-1", "Back-off restarting"]);
    assert_eq!(r.health, Health::Warn);
}

#[test]
fn an_events_last_seen_is_its_series_last_observation_first() {
    let ev = |extra: serde_json::Value| {
        let mut v = json!({
            "apiVersion": "v1", "kind": "Event",
            "metadata": {"name": "e", "creationTimestamp": "2026-01-01T00:00:00Z"},
            "involvedObject": {"kind": "Pod", "name": "web-1"}, "type": "Warning", "reason": "FailedScheduling"
        });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let r = row("ev", v);
        cells(&r)[0].to_string()
    };
    // A scheduler event: eventTime once, then its series moves on.
    let series = json!({"eventTime": "2026-01-01T01:00:00.000000Z",
                        "series": {"count": 9, "lastObservedTime": "2026-01-01T02:58:00.000000Z"},
                        "lastTimestamp": null});
    assert_eq!(ev(series), (1_767_225_600 + 2 * 3600 + 58 * 60).to_string());
    let legacy = json!({"lastTimestamp": "2026-01-01T00:30:00Z", "eventTime": "2026-01-01T00:10:00.000000Z"});
    assert_eq!(ev(legacy), (1_767_225_600 + 1800).to_string());
    assert_eq!(ev(json!({"eventTime": "2026-01-01T00:10:00.000000Z"})), (1_767_225_600 + 600).to_string());
    assert_eq!(ev(json!({})), "1767225600", "creation, last");
}

#[test]
fn an_event_carries_how_often_it_happened_outside_its_cells() {
    let ev = |extra: serde_json::Value| {
        let mut v = json!({
            "apiVersion": "v1", "kind": "Event", "metadata": {"name": "e"},
            "involvedObject": {"kind": "Pod", "name": "web-1"}, "type": "Warning", "reason": "BackOff"
        });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        row("ev", v)
    };
    assert_eq!(ev(json!({"count": 12})).occurrences, Some(12));
    assert_eq!(ev(json!({"count": 1, "series": {"count": 40}})).occurrences, Some(40), "a series counts more");
    assert_eq!(ev(json!({})).occurrences, None);
    assert!(!ev(json!({"count": 12})).cells.iter().any(|c| c == "12"));
}

#[test]
fn crd_printer_columns() {
    let pc = |name: &str, type_: &str, path: &str, priority| PrinterColumn {
        name: name.into(),
        type_: type_.into(),
        json_path: path.into(),
        priority,
    };
    let cols = ColumnSet::from_printer_columns(&[
        pc("Spec", "string", ".spec.cronSpec", 0),
        pc("Replicas", "integer", ".spec.replicas", 0),
        pc("Image", "string", ".spec.image", 1),
        pc("Ready", "string", r#".status.conditions[?(@.type=="Ready")].status"#, 0),
        pc("Synced", "date", ".status.lastSync", 0),
        pc("Age", "date", ".metadata.creationTimestamp", 0),
    ]);
    let names: Vec<_> = cols.columns.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["SPEC", "REPLICAS", "READY", "SYNCED", "AGE"]);
    assert_eq!(cols.columns[1].kind, ColKind::Number);
    let row = cols.project(&object(json!({
        "apiVersion": "stable.example.com/v1", "kind": "CronTab",
        "metadata": {"name": "c", "creationTimestamp": "2026-01-01T00:00:00Z"},
        "spec": {"cronSpec": "0 1 * * *", "replicas": 2, "image": "busybox"},
        "status": {"lastSync": "2026-01-01T00:00:00Z", "conditions": [{"type": "Ready", "status": "True"}]}
    })));
    assert_eq!(cells(&row), vec!["0 1 * * *", "2", "True", "1767225600", ""]);
}

#[test]
fn printer_columns_without_age_get_one() {
    let cols = ColumnSet::from_printer_columns(&[PrinterColumn {
        name: "Phase".into(),
        type_: "string".into(),
        json_path: ".status.phase".into(),
        priority: 0,
    }]);
    assert_eq!(cols.columns.last().unwrap().name, "AGE");
}

#[test]
fn workloads_and_services_carry_their_pod_selector() {
    let r = row(
        "deploy",
        json!({
            "apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web"},
            "spec": {"selector": {"matchLabels": {"app": "web"},
                                  "matchExpressions": [{"key": "tier", "operator": "In", "values": ["a", "b"]}]},
                     "template": {}}
        }),
    );
    assert_eq!(r.selector.as_deref(), Some("app=web,tier in (a,b)"));
    let r = row(
        "svc",
        json!({
            "apiVersion": "v1", "kind": "Service", "metadata": {"name": "web"}, "spec": {"selector": {"app": "web"}}
        }),
    );
    assert_eq!(r.selector.as_deref(), Some("app=web"));
    let r = row("cm", json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "c"}}));
    assert_eq!(r.selector, None);
}

#[test]
fn pods_list_their_containers_and_container_rows() {
    let pod = json!({
        "apiVersion": "v1", "kind": "Pod", "metadata": {"name": "duo", "namespace": "shop", "uid": "u"},
        "spec": {"initContainers": [{"name": "setup", "image": "busybox"}],
                 "containers": [{"name": "main", "image": "app:1"}, {"name": "sidecar", "image": "envoy"}]},
        "status": {"phase": "Running",
            "initContainerStatuses": [{"name": "setup", "ready": true, "restartCount": 0, "image": "x", "imageID": "",
                                       "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}}],
            "containerStatuses": [
                {"name": "main", "ready": true, "restartCount": 2, "image": "x", "imageID": "",
                 "state": {"running": {"startedAt": "2026-01-01T00:00:00Z"}}},
                {"name": "sidecar", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                 "state": {"waiting": {"reason": "CrashLoopBackOff"}}}]}
    });
    let r = row("po", pod.clone());
    assert_eq!(&*r.containers, &["setup".to_string(), "main".into(), "sidecar".into()]);

    let rows = ColumnSet::containers().rows(&object(pod));
    let view: Vec<(&str, Vec<&str>, Health)> = rows.iter().map(|r| (r.name.as_str(), cells(r), r.health)).collect();
    assert_eq!(view[0], ("setup", vec!["init", "busybox", "true", "Completed", "0", ""], Health::Done));
    assert_eq!(view[1], ("main", vec!["main", "app:1", "true", "Running", "2", "1767225600"], Health::Ok));
    assert_eq!(view[2].2, Health::Error);
    assert_eq!(rows[1].key, "u/main");
    let restarts: Vec<(&str, i32)> = r.container_info.iter().map(|c| (c.name.as_str(), c.restarts)).collect();
    assert_eq!(restarts, [("setup", 0), ("main", 2), ("sidecar", 0)]);
    assert_eq!(rows[1].container_info.len(), 1);
    assert_eq!(rows[1].container_info[0].restarts, 2);
}

#[test]
fn only_the_controller_owner_is_kept() {
    let r = row(
        "pods",
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "p", "namespace": "shop",
            "ownerReferences": [
                {"apiVersion": "v1", "kind": "Node", "name": "n1", "uid": "a"},
                {"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web-5d", "uid": "b", "controller": true}
            ]}, "spec": {}}),
    );
    let owner = r.owner.expect("controller");
    assert_eq!(
        (owner.api_version.as_str(), owner.kind.as_str(), owner.name.as_str()),
        ("apps/v1", "ReplicaSet", "web-5d")
    );
    let r = row(
        "pods",
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "p", "namespace": "shop",
            "ownerReferences": [{"apiVersion": "v1", "kind": "Node", "name": "n1", "uid": "a"}]}, "spec": {}}),
    );
    assert_eq!(r.owner, None, "a non-controller owner is not the owner");
}

fn deploy(replicas: i64, status: serde_json::Value) -> Row {
    row(
        "deploy",
        json!({
            "apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web"},
            "spec": {"replicas": replicas, "selector": {}, "template": {}},
            "status": status
        }),
    )
}

fn workload_status(r: &Row) -> (&str, Health) {
    (r.cells[1].as_str(), r.health)
}

#[test]
fn deployment_status_ready_progressing_and_scaled_to_zero() {
    let ready = deploy(2, json!({"readyReplicas": 2, "updatedReplicas": 2, "availableReplicas": 2}));
    assert_eq!(workload_status(&ready), ("Ready", Health::Ok));
    let rolling = deploy(2, json!({"readyReplicas": 2, "updatedReplicas": 1, "availableReplicas": 2}));
    assert_eq!(workload_status(&rolling), ("Progressing", Health::Warn));
    let waiting = deploy(2, json!({"readyReplicas": 1, "updatedReplicas": 2, "availableReplicas": 1}));
    assert_eq!(workload_status(&waiting), ("Progressing", Health::Warn));
    let zero = deploy(0, json!({}));
    assert_eq!(workload_status(&zero), ("Scaled to 0", Health::Done));
}

#[test]
fn deployment_status_stalled_and_unavailable_are_errors() {
    let stalled = json!({
        "readyReplicas": 1, "updatedReplicas": 1, "availableReplicas": 1,
        "conditions": [{"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded"}]
    });
    assert_eq!(workload_status(&deploy(2, stalled.clone())), ("Stalled", Health::Error));
    let unavailable =
        json!({"conditions": [{"type": "Available", "status": "False", "reason": "MinimumReplicasUnavailable"}]});
    assert_eq!(workload_status(&deploy(2, unavailable)), ("Unavailable", Health::Error));
    // Both at once: Unavailable wins, being the state the workload is in now.
    let both = json!({"conditions": [
        {"type": "Available", "status": "False"},
        {"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded"}
    ]});
    assert_eq!(workload_status(&deploy(2, both)), ("Unavailable", Health::Error));
    // An old ProgressDeadlineExceeded does not make a deployment scaled to 0 stalled.
    assert_eq!(workload_status(&deploy(0, stalled)), ("Scaled to 0", Health::Done));
}

#[test]
fn statefulset_status() {
    let sts = |replicas: i64, status: serde_json::Value| {
        row(
            "sts",
            json!({
                "apiVersion": "apps/v1", "kind": "StatefulSet", "metadata": {"name": "db"},
                "spec": {"replicas": replicas, "selector": {}, "template": {}, "serviceName": "db"},
                "status": status
            }),
        )
    };
    let r = sts(2, json!({"replicas": 2, "readyReplicas": 2, "updatedReplicas": 2}));
    assert_eq!(cells(&r), vec!["2/2", "Ready", ""]);
    assert_eq!(r.health, Health::Ok);
    let r = sts(2, json!({"replicas": 2, "readyReplicas": 1, "updatedReplicas": 2}));
    assert_eq!((r.cells[1].as_str(), r.health), ("Progressing", Health::Warn));
    let r = sts(2, json!({"replicas": 2, "readyReplicas": 2, "updatedReplicas": 1}));
    assert_eq!(r.cells[1], "Progressing");
    let r = sts(0, json!({"replicas": 0}));
    assert_eq!((r.cells[1].as_str(), r.health), ("Scaled to 0", Health::Done));
}

#[test]
fn daemonset_status() {
    let ds = |status: serde_json::Value| {
        row(
            "ds",
            json!({
                "apiVersion": "apps/v1", "kind": "DaemonSet", "metadata": {"name": "agent"},
                "spec": {"selector": {}, "template": {}},
                "status": status
            }),
        )
    };
    let base = |desired: i64, ready: i64, updated: i64| {
        json!({"desiredNumberScheduled": desired, "currentNumberScheduled": desired, "numberReady": ready,
               "updatedNumberScheduled": updated, "numberAvailable": ready})
    };
    let r = ds(base(3, 3, 3));
    assert_eq!(cells(&r), vec!["3", "3", "3", "Ready", "3", "3", ""]);
    assert_eq!(r.health, Health::Ok);
    let r = ds(base(3, 2, 3));
    assert_eq!((r.cells[3].as_str(), r.health), ("Progressing", Health::Warn));
    let r = ds(base(3, 3, 1));
    assert_eq!(r.cells[3], "Progressing");
    let r = ds(base(0, 0, 0));
    assert_eq!((r.cells[3].as_str(), r.health), ("Scaled to 0", Health::Done));
}

fn argo_kind(kind: &str, plural: &str) -> ResourceKind {
    ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: kind.into(),
        plural: plural.into(),
        singular: kind.to_lowercase(),
        short_names: Vec::new(),
        namespaced: true,
        verbs: vec!["list".into(), "watch".into(), "get".into()],
    }
}

fn argo_row(kind: &str, plural: &str, value: serde_json::Value) -> (ColumnSet, Row) {
    let cols = ColumnSet::for_kind(&argo_kind(kind, plural));
    let row = cols.project(&object(value));
    assert_eq!(row.cells.len(), cols.columns.len(), "one cell per column");
    (cols, row)
}

fn names(cols: &ColumnSet) -> Vec<&str> {
    cols.columns.iter().map(|c| c.name.as_str()).collect()
}

#[test]
fn application() {
    let (cols, r) = argo_row(
        "Application",
        "applications",
        json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": {"name": "ok-guestbook", "namespace": "argocd", "uid": "u1"},
            "spec": {"syncPolicy": {"automated": {"prune": true, "selfHeal": true}}},
            "status": {
                "health": {"status": "Healthy"},
                "operationState": {"finishedAt": "2026-01-01T00:00:00Z", "phase": "Succeeded"},
                "sync": {"revision": "8088f4c0d970abb09e250248cc97e35623447cb5", "status": "Synced"}
            }
        }),
    );
    assert_eq!(names(&cols), vec!["SYNC", "HEALTH", "REVISION", "AUTO-SYNC", "LAST SYNC", "MESSAGE"]);
    assert_eq!(cols.columns[4].kind, ColKind::Op);
    assert_eq!(cells(&r), vec!["Synced", "Healthy", "8088f4c", "on+prune+heal", "Succeeded 1767225600", ""]);
    assert_eq!(r.health, Health::Ok);
}

#[test]
fn an_application_carries_where_it_deploys_out_of_sight() {
    let app = |spec: serde_json::Value| {
        argo_row(
            "Application",
            "applications",
            json!({
                "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
                "metadata": {"name": "web", "namespace": "argocd"}, "spec": spec
            }),
        )
        .1
    };
    let r = app(json!({"destination": {"namespace": "shop-ns", "server": "https://kubernetes.default.svc"}}));
    assert_eq!(r.destination.as_deref(), Some("shop-ns"));
    assert!(!r.cells.iter().any(|c| c.contains("shop-ns")), "not a cell: a filter never matches it");
    assert_eq!(app(json!({})).destination, None);
    // In this cluster only: by its name, or its server.
    let r = app(json!({"destination": {"namespace": "shop-ns", "name": "in-cluster"}}));
    assert_eq!(r.destination.as_deref(), Some("shop-ns"));
    let r = app(json!({"destination": {"namespace": "shop-ns", "server": "https://prod.example:6443"}}));
    assert_eq!(r.destination, None, "another cluster's shop-ns is not this one's");
    let r = app(json!({"destination": {"namespace": "shop-ns", "name": "prod"}}));
    assert_eq!(r.destination, None);
    assert_eq!(app(json!({"destination": {"namespace": "shop-ns"}})).destination, None);
    // Only Applications carry one.
    let r = row(
        "pods",
        json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "p", "namespace": "x"},
                                 "spec": {"destination": {"namespace": "y"}}}),
    );
    assert_eq!(r.destination, None);
}

#[test]
fn an_application_without_an_operation_shows_dashes_and_the_error_message() {
    let (_, r) = argo_row(
        "Application",
        "applications",
        json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": {"name": "ce", "namespace": "argocd"},
            "status": {"conditions": [{"type": "ComparisonError", "message": "app path does not exist"}],
                       "health": {"status": "Healthy"}, "sync": {"status": "Unknown"}}
        }),
    );
    assert_eq!(cells(&r), vec!["Unknown", "Healthy", "-", "off", "", "app path does not exist"]);
    assert_eq!(r.health, Health::Error);
}

#[test]
fn a_synced_healthy_application_whose_latest_operation_failed_is_an_error_row() {
    let (_, r) = argo_row(
        "Application",
        "applications",
        json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": {"name": "x", "namespace": "argocd"},
            "status": {"health": {"status": "Healthy"}, "sync": {"status": "Synced", "revision": "main"},
                       "operationState": {"phase": "Failed", "message": "hook failed",
                                          "finishedAt": "2026-01-01T00:00:00Z"}}
        }),
    );
    assert_eq!(r.health, Health::Error);
    assert_eq!(r.cells[4], "Failed 1767225600");
    assert_eq!(r.cells[5], "hook failed");
}

#[test]
fn rollout() {
    let (cols, r) = argo_row(
        "Rollout",
        "rollouts",
        json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
            "metadata": {"name": "canary-paused", "namespace": "rollouts"},
            "spec": {"replicas": 2, "strategy": {"canary": {"steps": [
                {"setWeight": 50}, {"pause": {}}, {"setWeight": 100}]}}},
            "status": {"availableReplicas": 2, "currentStepIndex": 1, "message": "CanaryPauseStep",
                       "phase": "Paused", "replicas": 2, "updatedReplicas": 1}
        }),
    );
    assert_eq!(
        names(&cols),
        vec!["DESIRED", "CURRENT", "UP-TO-DATE", "AVAILABLE", "STRATEGY", "STEP", "WEIGHT", "PHASE", "MESSAGE"]
    );
    assert_eq!(cells(&r), vec!["2", "2", "1", "2", "Canary", "1/3", "50%", "Paused", "CanaryPauseStep"]);
    assert_eq!(r.health, Health::Warn);
}

#[test]
fn a_rollout_without_a_spec_selector_opens_its_pods_by_its_status_selector() {
    let (_, r) = argo_row(
        "Rollout",
        "rollouts",
        json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
            "metadata": {"name": "web", "namespace": "rollouts"},
            "spec": {"workloadRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": "web"}},
            "status": {"selector": "app=web"}
        }),
    );
    assert_eq!(r.selector.as_deref(), Some("app=web"));
}

#[test]
fn rollout_health_and_blue_green() {
    let (_, r) = argo_row(
        "Rollout",
        "rollouts",
        json!({
            "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
            "metadata": {"name": "bg", "namespace": "rollouts"},
            "spec": {"strategy": {"blueGreen": {}}}, "status": {"phase": "Degraded"}
        }),
    );
    assert_eq!(r.health, Health::Error);
    assert_eq!((r.cells[4].as_str(), r.cells[5].as_str(), r.cells[6].as_str()), ("BlueGreen", "-", "-"));
}

#[test]
fn without_the_argo_group_the_projection_is_generic() {
    // Only `argoproj.io` applications and rollouts get these columns.
    let mut other = argo_kind("Application", "applications");
    other.group = "example.com".into();
    assert!(ColumnSet::for_kind(&other).is_generic());
    let mut rollouts = argo_kind("Rollout", "rollouts");
    rollouts.group = "example.com".into();
    assert!(ColumnSet::for_kind(&rollouts).is_generic());
    // A kind of Argo's group that gets no columns stays generic too.
    assert!(ColumnSet::for_kind(&argo_kind("AppProject", "appprojects")).is_generic());
    // The builtin registry has no Argo kinds, so nothing changes for it.
    assert!(Registry::builtin().lookup("applications").is_none());
}

#[test]
fn split_op_parses_the_cell() {
    assert_eq!(split_op("Failed 1767225600"), Some(("Failed", 1767225600)));
    assert_eq!(split_op(""), None);
    assert_eq!(split_op("Failed"), None);
}

#[test]
fn a_row_keeps_the_app_its_tracking_annotation_or_label_names() {
    let tracked = |metadata: serde_json::Value| {
        row("deploy", json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": metadata})).tracked_app
    };
    let annotated = json!({"name": "web", "namespace": "shop",
        "labels": {"app.kubernetes.io/instance": "release"},
        "annotations": {"argocd.argoproj.io/tracking-id": "guestbook:apps/Deployment:shop/web"}});
    assert_eq!(tracked(annotated).as_deref(), Some("guestbook"));
    let labelled = json!({"name": "web", "namespace": "shop", "labels": {"app.kubernetes.io/instance": "podinfo"}});
    assert_eq!(tracked(labelled).as_deref(), Some("podinfo"));
    assert_eq!(tracked(json!({"name": "web", "namespace": "shop"})), None);
}
