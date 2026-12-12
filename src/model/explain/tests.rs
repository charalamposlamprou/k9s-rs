use super::*;
use serde_json::{Value, json};

const NOW: i64 = 1_800_000_000;

fn ts(offset: i64) -> String {
    k8s_openapi::jiff::Timestamp::from_second(NOW + offset).unwrap().to_string()
}

fn obj(v: Value) -> DynamicObject {
    serde_json::from_value(v).unwrap()
}

fn pod(v: Value) -> Pod {
    serde_json::from_value(v).unwrap()
}

fn event(v: Value) -> Event {
    serde_json::from_value(v).unwrap()
}

fn input(target: Value) -> ExplainInput {
    ExplainInput {
        target: obj(target),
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

fn pod_json(name: &str, status: Value) -> Value {
    json!({"apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}"), "creationTimestamp": ts(-9999)},
        "spec": {"containers": [{"name": "web", "image": "x"}]},
        "status": status})
}

fn pod_target(name: &str, status: Value) -> ExplainInput {
    input(pod_json(name, status))
}

fn pod_evidence(name: &str) -> Evidence {
    Evidence::Object {
        kind: "pods".into(),
        namespace: Some("shop".into()),
        name: name.into(),
        uid: Some(format!("uid-{name}")),
    }
}

fn container_evidence(name: &str, previous: bool) -> Evidence {
    Evidence::Container {
        namespace: "shop".into(),
        pod: name.into(),
        container: "web".into(),
        previous,
        uid: Some(format!("uid-{name}")),
    }
}

fn warning(reason: &str, message: &str, last: Option<i64>, count: Option<i32>) -> Value {
    let mut e = json!({"metadata": {"name": format!("e-{reason}"), "namespace": "shop", "creationTimestamp": ts(-9000)},
        "type": "Warning", "reason": reason, "message": message,
        "involvedObject": {"kind": "Pod", "name": "web-1", "namespace": "shop", "uid": "uid-web-1"}});
    if let Some(l) = last {
        e["lastTimestamp"] = json!(ts(l));
    }
    if let Some(c) = count {
        e["count"] = json!(c);
    }
    e
}

fn first(input: &ExplainInput) -> Finding {
    explain(input).into_iter().next().expect("never empty")
}

#[test]
fn healthy_pod_has_one_info_finding() {
    let i = pod_target(
        "web-1",
        json!({"phase": "Running",
            "conditions": [{"type": "Ready", "status": "True"}],
            "containerStatuses": [{"name": "web", "ready": true, "restartCount": 0, "image": "x", "imageID": "",
                "state": {"running": {"startedAt": ts(-500)}}}]}),
    );
    let f = explain(&i);
    assert_eq!(
        f,
        vec![Finding {
            severity: Severity::Info,
            title: "No problems found".into(),
            detail: String::new(),
            evidence: Evidence::None,
            group: Group::Healthy,
            restart: false,
            note: false,
        }]
    );
}

#[test]
fn unschedulable_pod() {
    let i = pod_target(
        "web-1",
        json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False",
            "reason": "Unschedulable", "message": "0/3 nodes are available: insufficient cpu."}]}),
    );
    let f = first(&i);
    assert_eq!(f.severity, Severity::Error);
    assert!(f.title.contains("can't be scheduled"), "{}", f.title);
    assert_eq!(f.detail, "0/3 nodes are available: insufficient cpu.");
    assert_eq!(f.evidence, pod_evidence("web-1"));
}

#[test]
fn image_pull_backoff() {
    let i = pod_target(
        "web-1",
        json!({"phase": "Pending", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "",
            "state": {"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image \"x\""}}}]}),
    );
    let f = first(&i);
    assert_eq!(f.severity, Severity::Error);
    assert!(f.title.contains("image can't be pulled"), "{}", f.title);
    assert_eq!(f.detail, "Back-off pulling image \"x\"");
    assert_eq!(f.evidence, container_evidence("web-1", false));
}

#[test]
fn err_image_pull() {
    let i = pod_target(
        "web-1",
        json!({"phase": "Pending", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "",
            "state": {"waiting": {"reason": "ErrImagePull", "message": "denied"}}}]}),
    );
    assert!(first(&i).title.contains("image can't be pulled"));
}

fn crash(reason: &str, exit: i32) -> ExplainInput {
    pod_target(
        "web-1",
        json!({"phase": "Running", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 5,
            "image": "x", "imageID": "",
            "state": {"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 5m0s restarting failed container"}},
            "lastState": {"terminated": {"exitCode": exit, "reason": reason, "message": "boom"}}}]}),
    )
}

#[test]
fn crash_loop_reports_exit_code() {
    let f = first(&crash("Error", 1));
    assert_eq!(f.severity, Severity::Error);
    assert_eq!(f.title, "web: crash loop");
    assert_eq!(f.detail, "exited with code 1 (Error), 5 restarts\nboom");
    assert_eq!(f.evidence, container_evidence("web-1", true));
}

#[test]
fn oom_killed_is_out_of_memory() {
    let f = first(&crash("OOMKilled", 137));
    assert_eq!(f.severity, Severity::Error);
    assert!(f.title.contains("out of memory"), "{}", f.title);
    assert!(f.detail.contains("137"), "{}", f.detail);
    assert_eq!(f.evidence, container_evidence("web-1", true));
}

#[test]
fn create_container_config_error() {
    let i = pod_target(
        "web-1",
        json!({"phase": "Pending", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "",
            "state": {"waiting": {"reason": "CreateContainerConfigError", "message": "secret \"db\" not found"}}}]}),
    );
    let f = first(&i);
    assert_eq!(f.severity, Severity::Error);
    assert_eq!(f.detail, "secret \"db\" not found");
    assert_eq!(f.evidence, container_evidence("web-1", false));
}

#[test]
fn running_not_ready_with_unhealthy_events() {
    let mut i = pod_target(
        "web-1",
        json!({"phase": "Running", "conditions": [{"type": "Ready", "status": "False"}],
            "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                "state": {"running": {"startedAt": ts(-500)}}}]}),
    );
    i.events = vec![event(warning("Unhealthy", "Readiness probe failed: 503", Some(-30), Some(4)))];
    let f = first(&i);
    assert_eq!(f.severity, Severity::Warn);
    assert!(f.title.contains("readiness probe failing"), "{}", f.title);
    assert_eq!(f.detail, "Readiness probe failed: 503");
    assert_eq!(f.evidence, container_evidence("web-1", false));
}

#[test]
fn failing_init_container() {
    let mut p = pod_json(
        "web-1",
        json!({"phase": "Pending", "initContainerStatuses": [{"name": "migrate", "ready": false, "restartCount": 3,
            "image": "x", "imageID": "",
            "state": {"terminated": {"exitCode": 2, "reason": "Error", "message": "db unreachable"}}}]}),
    );
    p["spec"]["initContainers"] = json!([{"name": "migrate", "image": "x"}]);
    let f = first(&input(p));
    assert_eq!(f.severity, Severity::Error);
    assert!(f.title.contains("init container migrate failing"), "{}", f.title);
    assert!(f.detail.contains("db unreachable"), "{}", f.detail);
    assert_eq!(
        f.evidence,
        Evidence::Container {
            namespace: "shop".into(),
            pod: "web-1".into(),
            container: "migrate".into(),
            previous: false,
            uid: Some("uid-web-1".into())
        }
    );
}

#[test]
fn evicted_pod() {
    let i = pod_target(
        "web-1",
        json!({"phase": "Failed", "reason": "Evicted", "message": "The node was low on resource: memory."}),
    );
    let f = first(&i);
    assert_eq!(f.severity, Severity::Error);
    assert!(f.title.contains("evicted"), "{}", f.title);
    assert_eq!(f.detail, "The node was low on resource: memory.");
    assert_eq!(f.evidence, pod_evidence("web-1"));
}

#[test]
fn stuck_terminating_pod() {
    let mut p = pod_json("web-1", json!({"phase": "Running"}));
    p["metadata"]["deletionTimestamp"] = json!(ts(-120));
    let f = first(&input(p.clone()));
    assert_eq!(f.severity, Severity::Warn);
    assert!(f.title.contains("stuck terminating"), "{}", f.title);
    assert_eq!(f.evidence, pod_evidence("web-1"));

    // Still within the grace window: not stuck yet.
    p["metadata"]["deletionTimestamp"] = json!(ts(-10));
    assert_eq!(first(&input(p)).title, "No problems found");
}

fn deploy(status: Value) -> Value {
    json!({"apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "shop", "uid": "uid-web", "creationTimestamp": ts(-9999)},
        "spec": {"replicas": 3, "selector": {"matchLabels": {"a": "b"}}, "template": {"spec": {"containers": []}}},
        "status": status})
}

#[test]
fn deployment_rollout_stuck_then_pod_findings() {
    let mut i = input(deploy(json!({"replicas": 3, "unavailableReplicas": 2, "conditions": [
        {"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded",
         "message": "ReplicaSet \"web-2\" has timed out progressing."}]})));
    i.pods = vec![pod(pod_json(
        "web-2-abc",
        json!({"phase": "Pending", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "", "state": {"waiting": {"reason": "ImagePullBackOff", "message": "nope"}}}]}),
    ))];
    let f = found(&i);
    let stuck = f.iter().find(|x| x.title.contains("rollout stuck")).expect("rollout stuck");
    assert_eq!(stuck.severity, Severity::Error);
    assert_eq!(stuck.detail, "ReplicaSet \"web-2\" has timed out progressing.");
    assert_eq!(
        stuck.evidence,
        Evidence::Object {
            kind: "deployments".into(),
            namespace: Some("shop".into()),
            name: "web".into(),
            uid: Some("uid-web".into())
        }
    );
    assert!(f.iter().any(|x| x.severity == Severity::Warn && x.title.contains("2 of 3 replicas unavailable")));
    let pod_f = f.iter().find(|x| x.title.contains("image can't be pulled")).unwrap();
    assert_eq!(pod_f.evidence, container_evidence("web-2-abc", false));
    assert!(pod_f.title.contains("web-2-abc"), "workload findings name the pod: {}", pod_f.title);
    // Ranked: groups in order, errors before warnings within one.
    assert!(f.windows(2).all(|w| (w[0].group, w[0].severity) <= (w[1].group, w[1].severity)));
}

#[test]
fn deployment_scaled_to_zero_is_healthy() {
    let mut d = deploy(json!({"replicas": 0}));
    d["spec"]["replicas"] = json!(0);
    let f = explain(&input(d));
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].title, "No problems found");
}

#[test]
fn deployment_scaled_to_zero_still_reports_rollout() {
    let mut d = deploy(json!({"replicas": 0, "conditions": [
        {"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded", "message": "late"}]}));
    d["spec"]["replicas"] = json!(0);
    let f = explain(&input(d));
    assert_eq!(f.len(), 1);
    assert!(f[0].title.contains("rollout stuck"));
}

/// One of `uid-web`'s ReplicaSets, at revision `revision`, made `ago` seconds before NOW.
fn web_rs(revision: &str, ago: i64, image: &str) -> DynamicObject {
    obj(json!({"apiVersion": "apps/v1", "kind": "ReplicaSet",
        "metadata": {"name": format!("web-{revision}"), "namespace": "shop", "uid": format!("rs-{revision}"),
            "creationTimestamp": ts(-ago), "annotations": {"deployment.kubernetes.io/revision": revision},
            "ownerReferences": [{"apiVersion": "apps/v1", "kind": "Deployment", "name": "web",
                "uid": "uid-web", "controller": true}]},
        "spec": {"template": {"spec": {"containers": [{"name": "web", "image": image}]}}},
        "status": {"replicas": 0}}))
}

fn web_revisions() -> Vec<DynamicObject> {
    vec![web_rs("4", 7200, "nginx:1.27.2"), web_rs("5", 720, "nginx:1.27.3")]
}

#[test]
fn a_workload_that_is_not_fine_names_its_last_change_in_a_note() {
    let mut i = input(deploy(json!({"replicas": 3, "unavailableReplicas": 2})));
    i.target.metadata.annotations = Some([("deployment.kubernetes.io/revision".to_owned(), "5".to_owned())].into());
    i.revisions = web_revisions();
    let f = found(&i);
    let line = "last change: revision 5 (nginx:1.27.3), 12m ago; before: revision 4 (nginx:1.27.2)";
    let note = f.iter().find(|x| x.title == line).unwrap_or_else(|| panic!("no last change in {f:?}"));
    assert_eq!((note.severity, note.group, note.note, note.counts()), (Severity::Info, Group::Rollout, true, false));
    assert_eq!(
        note.evidence,
        Evidence::Object {
            kind: "deployments".into(),
            namespace: Some("shop".into()),
            name: "web".into(),
            uid: Some("uid-web".into())
        }
    );
    assert_eq!(f.iter().filter(|x| x.counts()).count(), 1, "it doesn't count");
}

#[test]
fn a_fine_workload_or_one_without_revisions_has_no_last_change() {
    let mut fine = input(deploy(json!({"replicas": 3})));
    fine.revisions = web_revisions();
    let f = explain(&fine);
    assert_eq!(f.iter().map(|x| x.title.as_str()).collect::<Vec<_>>(), ["No problems found"]);
    let bare = found(&input(deploy(json!({"replicas": 3, "unavailableReplicas": 2}))));
    assert!(!bare.iter().any(|x| x.title.starts_with("last change")), "{bare:?}");
}

#[test]
fn revisions_that_did_not_come_in_time_are_said_only_when_not_fine() {
    let mut broken = input(deploy(json!({"replicas": 3, "unavailableReplicas": 2})));
    broken.revisions_timed_out = true;
    let f = explain(&broken);
    assert_eq!(f.iter().filter(|x| x.title == "some details timed out").count(), 1, "{f:?}");
    broken.timed_out = true;
    assert_eq!(explain(&broken).iter().filter(|x| x.title == "some details timed out").count(), 1, "said once");
    let mut fine = input(deploy(json!({"replicas": 3})));
    fine.revisions_timed_out = true;
    let f = explain(&fine);
    assert_eq!(f.iter().map(|x| x.title.as_str()).collect::<Vec<_>>(), ["No problems found"]);
}

#[test]
fn a_statefulset_that_is_not_fine_names_its_last_change_from_its_controller_revisions() {
    let mut i = input(json!({"apiVersion": "apps/v1", "kind": "StatefulSet",
        "metadata": {"name": "db", "namespace": "shop", "uid": "uid-db"},
        "spec": {"replicas": 3}, "status": {"replicas": 3, "readyReplicas": 1, "updateRevision": "db-2"}}));
    let cr = |name: &str, revision: i64, ago: i64, image: &str| {
        obj(json!({"apiVersion": "apps/v1", "kind": "ControllerRevision",
            "metadata": {"name": name, "namespace": "shop", "creationTimestamp": ts(-ago),
                "ownerReferences": [{"apiVersion": "apps/v1", "kind": "StatefulSet", "name": "db",
                    "uid": "uid-db", "controller": true}]},
            "revision": revision,
            "data": {"spec": {"template": {"spec": {"containers": [{"name": "db", "image": image}]}}}}}))
    };
    i.revisions = vec![cr("db-1", 1, 86400, "postgres:16.3"), cr("db-2", 2, 300, "postgres:16.4")];
    let f = found(&i);
    assert!(
        f.iter()
            .any(|x| x.title == "last change: revision 2 (postgres:16.4), 5m ago; before: revision 1 (postgres:16.3)"
                && x.note),
        "{f:?}"
    );
}

#[test]
fn statefulset_unavailable_replicas() {
    let f = first(&input(json!({"apiVersion": "apps/v1", "kind": "StatefulSet",
        "metadata": {"name": "db", "namespace": "shop"},
        "spec": {"replicas": 3}, "status": {"replicas": 3, "readyReplicas": 1}})));
    assert_eq!(f.severity, Severity::Warn);
    assert!(f.title.contains("2 of 3 replicas unavailable"), "{}", f.title);
    assert_eq!(
        f.evidence,
        Evidence::Object { kind: "statefulsets".into(), namespace: Some("shop".into()), name: "db".into(), uid: None }
    );
}

#[test]
fn daemonset_unavailable() {
    let f = first(&input(json!({"apiVersion": "apps/v1", "kind": "DaemonSet",
        "metadata": {"name": "agent", "namespace": "kube-system"},
        "status": {"desiredNumberScheduled": 5, "numberReady": 3, "numberUnavailable": 2,
            "currentNumberScheduled": 5, "numberMisscheduled": 0}})));
    assert_eq!(f.severity, Severity::Warn);
    assert!(f.title.contains("2 of 5 replicas unavailable"), "{}", f.title);
    assert_eq!(
        f.evidence,
        Evidence::Object {
            kind: "daemonsets".into(),
            namespace: Some("kube-system".into()),
            name: "agent".into(),
            uid: None
        }
    );
}

#[test]
fn replicaset_unavailable() {
    let f = first(&input(json!({"apiVersion": "apps/v1", "kind": "ReplicaSet",
        "metadata": {"name": "web-1", "namespace": "shop"},
        "spec": {"replicas": 2, "selector": {"matchLabels": {}}}, "status": {"replicas": 2, "readyReplicas": 1}})));
    assert_eq!(f.severity, Severity::Warn);
    assert!(f.title.contains("1 of 2 replicas unavailable"), "{}", f.title);
}

fn job(name: &str, created: i64, failed: bool) -> Value {
    let conditions = if failed {
        json!([{"type": "Failed", "status": "True", "reason": "BackoffLimitExceeded",
            "message": "Job has reached the specified backoff limit"}])
    } else {
        json!([])
    };
    json!({"apiVersion": "batch/v1", "kind": "Job",
        "metadata": {"name": name, "namespace": "shop", "creationTimestamp": ts(created)},
        "spec": {"template": {"spec": {"containers": []}}}, "status": {"conditions": conditions}})
}

#[test]
fn failed_job() {
    let f = first(&input(job("etl", -100, true)));
    assert_eq!(f.severity, Severity::Error);
    assert!(f.title.contains("job failed"), "{}", f.title);
    assert_eq!(f.detail, "Job has reached the specified backoff limit");
    assert_eq!(
        f.evidence,
        Evidence::Object { kind: "jobs".into(), namespace: Some("shop".into()), name: "etl".into(), uid: None }
    );
}

fn cronjob(suspend: bool) -> Value {
    json!({"apiVersion": "batch/v1", "kind": "CronJob",
        "metadata": {"name": "nightly", "namespace": "shop"},
        "spec": {"schedule": "* * * * *", "suspend": suspend,
            "jobTemplate": {"spec": {"template": {"spec": {"containers": []}}}}}})
}

#[test]
fn cronjob_newest_child_failed() {
    let mut i = input(cronjob(false));
    // Newest failed, older succeeded; supplied out of order.
    i.children = vec![obj(job("nightly-1", -5000, false)), obj(job("nightly-2", -100, true))];
    let f = first(&i);
    assert_eq!(f.severity, Severity::Error);
    assert_eq!(
        f.evidence,
        Evidence::Object { kind: "jobs".into(), namespace: Some("shop".into()), name: "nightly-2".into(), uid: None }
    );

    // Newest succeeded: the older failure no longer matters.
    i.children = vec![obj(job("nightly-1", -5000, true)), obj(job("nightly-2", -100, false))];
    assert_eq!(first(&i).title, "No problems found");
}

#[test]
fn suspended_cronjob_is_info() {
    let f = explain(&input(cronjob(true)));
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].severity, Severity::Info);
    assert_eq!(f[0].title, "suspended");
}

fn pvc(class: Option<&str>) -> Value {
    let mut v = json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
        "metadata": {"name": "data", "namespace": "shop", "uid": "uid-data"},
        "spec": {"accessModes": ["ReadWriteOnce"]}, "status": {"phase": "Pending"}});
    if let Some(c) = class {
        v["spec"]["storageClassName"] = json!(c);
    }
    v
}

#[test]
fn pending_pvc_without_storage_class() {
    let f = first(&input(pvc(None)));
    assert_eq!(f.severity, Severity::Error);
    assert!(f.title.contains("no StorageClass"), "{}", f.title);
    assert_eq!(
        f.evidence,
        Evidence::Object {
            kind: "persistentvolumeclaims".into(),
            namespace: Some("shop".into()),
            name: "data".into(),
            uid: Some("uid-data".into())
        }
    );
}

#[test]
fn pending_pvc_with_provisioning_failed_event() {
    let mut i = input(pvc(Some("fast")));
    let mut e = warning("ProvisioningFailed", "storageclass \"fast\" not found", Some(-60), None);
    e["involvedObject"] =
        json!({"kind": "PersistentVolumeClaim", "name": "data", "namespace": "shop", "uid": "uid-data"});
    i.events = vec![event(e)];
    let f = first(&i);
    assert_eq!(f.severity, Severity::Error);
    assert_eq!(f.detail, "storageclass \"fast\" not found");
}

fn node(extra: Value, conditions: Value) -> Value {
    let mut v = json!({"apiVersion": "v1", "kind": "Node", "metadata": {"name": "n1", "uid": "uid-n1"},
        "spec": {}, "status": {"conditions": conditions}});
    if let Some(m) = extra.as_object() {
        for (k, val) in m {
            v["spec"][k] = val.clone();
        }
    }
    v
}

fn node_evidence() -> Evidence {
    Evidence::Object { kind: "nodes".into(), namespace: None, name: "n1".into(), uid: Some("uid-n1".into()) }
}

#[test]
fn node_not_ready() {
    let f = first(&input(node(
        json!({}),
        json!([{"type": "Ready", "status": "Unknown", "message": "Kubelet stopped posting node status."}]),
    )));
    assert_eq!(f.severity, Severity::Error);
    assert!(f.title.contains("node not ready"), "{}", f.title);
    assert_eq!(f.detail, "Kubelet stopped posting node status.");
    assert_eq!(f.evidence, node_evidence());
}

#[test]
fn node_pressure_is_warn() {
    let f = first(&input(node(
        json!({}),
        json!([{"type": "Ready", "status": "True"},
            {"type": "DiskPressure", "status": "True", "message": "kubelet has disk pressure"}]),
    )));
    assert_eq!(f.severity, Severity::Warn);
    assert!(f.title.to_lowercase().contains("disk pressure"), "{}", f.title);
    assert_eq!(f.detail, "kubelet has disk pressure");
    assert_eq!(f.evidence, node_evidence());
}

#[test]
fn cordoned_node_is_info() {
    let f = explain(&input(node(json!({"unschedulable": true}), json!([{"type": "Ready", "status": "True"}]))));
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].severity, Severity::Info);
    assert_eq!(f[0].title, "cordoned");
}

fn configmap() -> Value {
    json!({"apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "cfg", "namespace": "shop"}})
}

#[test]
fn recent_warning_events_grouped_by_reason() {
    let mut i = input(configmap());
    i.events = vec![
        event(warning("BackOff", "older message", Some(-300), Some(3))),
        event(warning("BackOff", "latest message", Some(-60), None)),
        event(warning("FailedMount", "mount failed", Some(-100), Some(2))),
        // Older than an hour: ignored.
        event(warning("Stale", "ancient", Some(-7200), Some(9))),
        // Not a warning: ignored.
        event(json!({"metadata": {"name": "n"}, "type": "Normal", "reason": "Pulled", "message": "ok",
            "lastTimestamp": ts(-10), "involvedObject": {"kind": "Pod", "name": "web-1"}})),
    ];
    let f = found(&i);
    assert_eq!(f.len(), 2);
    assert_eq!(f[0].severity, Severity::Warn);
    assert_eq!(f[0].title, "BackOff ×4");
    assert_eq!(f[0].detail, "latest message");
    assert_eq!(
        f[0].evidence,
        Evidence::Events { namespace: Some("shop".into()), uid: "uid-web-1".into(), label: "pod/web-1".into() }
    );
    assert_eq!(f[1].title, "FailedMount ×2");
}

#[test]
fn event_time_falls_back_to_creation_timestamp() {
    let mut i = input(configmap());
    let mut recent = warning("Recent", "m", None, None);
    recent["metadata"]["creationTimestamp"] = json!(ts(-60));
    let mut old = warning("Old", "m", None, None);
    old["metadata"]["creationTimestamp"] = json!(ts(-5000));
    i.events = vec![event(recent), event(old)];
    let f = found(&i);
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].title, "Recent ×1");
}

#[test]
fn event_time_prefers_event_time_over_creation() {
    let mut i = input(configmap());
    let mut e = warning("Series", "m", None, None);
    e["eventTime"] = json!(ts(-30).replace('Z', ".000000Z"));
    e["metadata"]["creationTimestamp"] = json!(ts(-9000));
    i.events = vec![event(e)];
    assert_eq!(first(&i).title, "Series ×1");
}

#[test]
fn configmap_without_events_is_healthy() {
    let f = explain(&input(configmap()));
    assert_eq!(f.len(), 1);
    assert_eq!(f[0].severity, Severity::Info);
    assert_eq!(f[0].title, "No problems found");
    assert_eq!(f[0].evidence, Evidence::None);
}

fn running_unready(name: &str) -> ExplainInput {
    pod_target(
        name,
        json!({"phase": "Running", "conditions": [{"type": "Ready", "status": "False"}],
            "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                "state": {"running": {"startedAt": ts(-500)}}}]}),
    )
}

#[test]
fn liveness_probe_failing_is_warn_on_the_named_container() {
    let mut i = pod_target(
        "web-1",
        json!({"phase": "Running", "containerStatuses": [{"name": "web", "ready": true, "restartCount": 2,
            "image": "x", "imageID": "", "state": {"running": {"startedAt": ts(-50)}}}]}),
    );
    let mut e = warning("Unhealthy", "Liveness probe failed: HTTP probe failed with statuscode: 500", Some(-30), None);
    e["involvedObject"]["fieldPath"] = json!("spec.containers{web}");
    i.events = vec![event(e)];
    let f = found(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].severity, Severity::Warn);
    assert!(f[0].title.contains("liveness probe failing"));
    assert!(f[0].detail.contains("statuscode: 500"));
    assert_eq!(f[0].evidence, container_evidence("web-1", false));
}

#[test]
fn liveness_failure_ranks_below_crash_loop() {
    let mut i = crash("Error", 1);
    i.events = vec![event(warning("Unhealthy", "Liveness probe failed: timeout", Some(-30), None))];
    let f = explain(&i);
    assert_eq!(f[0].severity, Severity::Error);
    assert!(f[0].title.contains("crash loop"));
    assert!(f.iter().any(|x| x.severity == Severity::Warn && x.title.contains("liveness probe failing")));
}

#[test]
fn terminated_main_container_nonzero_exit() {
    let i = pod_target(
        "web-1",
        json!({"phase": "Failed", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "",
            "state": {"terminated": {"exitCode": 1, "reason": "Error", "message": "bad input"}}}]}),
    );
    let f = first(&i);
    assert_eq!(f.severity, Severity::Error);
    assert!(f.title.contains("web") && f.title.contains("failed (Error)"), "{}", f.title);
    assert!(f.detail.contains("exit code 1") && f.detail.contains("bad input"), "{}", f.detail);
    assert_eq!(f.evidence, container_evidence("web-1", false));
}

#[test]
fn terminated_container_without_reason_reports_exit_code() {
    let i = pod_target(
        "web-1",
        json!({"phase": "Failed", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "", "state": {"terminated": {"exitCode": 3}}}]}),
    );
    assert!(first(&i).title.contains("exited with code 3"));
}

#[test]
fn job_pod_failed_before_job_condition() {
    let mut i = input(job("etl", -100, false));
    i.pods = vec![pod(pod_json(
        "etl-abc",
        json!({"phase": "Failed", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "",
            "state": {"terminated": {"exitCode": 1, "reason": "Error", "message": "boom"}}}]}),
    ))];
    let f = first(&i);
    assert_eq!(f.severity, Severity::Error);
    assert!(f.title.contains("etl-abc"), "{}", f.title);
    assert_eq!(f.evidence, container_evidence("etl-abc", false));
}

#[test]
fn crash_loop_suppresses_backoff_events() {
    let mut i = crash("Error", 1);
    i.events = vec![
        event(warning("BackOff", "Back-off restarting failed container", Some(-30), Some(8))),
        event(warning("FailedMount", "mount failed", Some(-30), None)),
    ];
    let f = explain(&i);
    assert!(f[0].title.contains("crash loop"));
    assert!(!f.iter().any(|x| x.title.starts_with("BackOff")), "{f:?}");
    assert!(f.iter().any(|x| x.title == "FailedMount ×1"), "unrelated events stay");
}

#[test]
fn scheduling_and_readiness_events_are_not_repeated() {
    let mut i = pod_target(
        "web-1",
        json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False",
            "reason": "Unschedulable", "message": "no nodes"}]}),
    );
    i.events = vec![event(warning("FailedScheduling", "no nodes", Some(-30), None))];
    assert_eq!(findings_only(&i), 1);

    let mut i = running_unready("web-1");
    i.events = vec![event(warning("Unhealthy", "Readiness probe failed: 503", Some(-30), None))];
    assert_eq!(findings_only(&i), 1);
}

#[test]
fn provisioning_failed_event_not_repeated_for_pvc() {
    let mut i = input(pvc(Some("fast")));
    let mut e = warning("ProvisioningFailed", "nope", Some(-60), None);
    e["involvedObject"] =
        json!({"kind": "PersistentVolumeClaim", "name": "data", "namespace": "shop", "uid": "uid-data"});
    i.events = vec![event(e)];
    assert_eq!(findings_only(&i), 1);
}

#[test]
fn old_probe_event_is_ignored_for_readiness() {
    let mut i = running_unready("web-1");
    i.events = vec![event(warning("Unhealthy", "Readiness probe failed: 503", Some(-7200), None))];
    let f = first(&i);
    assert!(f.title.contains("not ready") && !f.title.contains("probe"), "{}", f.title);
    assert_eq!(f.detail, "");
}

#[test]
fn failed_pod_without_container_status_reports_its_reason() {
    for reason in ["Shutdown", "OutOfcpu", "NodeAffinity", "DeadlineExceeded"] {
        let i = pod_target("web-1", json!({"phase": "Failed", "reason": reason, "message": "gone"}));
        let f = first(&i);
        assert_eq!(f.severity, Severity::Error);
        assert_eq!(f.title, format!("failed ({reason})"));
        assert_eq!(f.detail, "gone");
        assert_eq!(f.evidence, pod_evidence("web-1"));
    }
    let f = first(&pod_target("web-1", json!({"phase": "Failed"})));
    assert_eq!(f.title, "failed");
}

#[test]
fn failed_pod_with_a_container_failure_has_no_extra_fallback() {
    let i = pod_target(
        "web-1",
        json!({"phase": "Failed", "reason": "Error", "containerStatuses": [{"name": "web", "ready": false,
            "restartCount": 0, "image": "x", "imageID": "",
            "state": {"terminated": {"exitCode": 1, "reason": "Error"}}}]}),
    );
    let f = explain(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert!(f[0].title.contains("failed (Error)"));
}

#[test]
fn cronjob_with_a_running_newest_job_shows_that_jobs_pod_findings() {
    let mut i = input(cronjob(false));
    i.children = vec![obj(job("nightly-1", -100, false))];
    i.pods = vec![pod(pod_json(
        "nightly-1-abc",
        json!({"phase": "Pending", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "",
            "state": {"waiting": {"reason": "ImagePullBackOff", "message": "no such image"}}}]}),
    ))];
    let f = explain(&i);
    assert!(f[0].title.contains("image can't be pulled"), "{f:?}");

    // A failed newest job is the first of its group.
    i.children = vec![obj(job("nightly-1", -100, true))];
    let f = explain(&i);
    assert_eq!(f.iter().find(|f| f.group == Group::Rollout).unwrap().title, "last job failed");
    assert!(f.iter().any(|f| f.title.contains("image can't be pulled")));
}

#[test]
fn newer_core_events_use_the_series_time_and_count() {
    let mut i = input(configmap());
    let mut e = warning("Series", "m", None, None);
    e["metadata"]["creationTimestamp"] = json!(ts(-9000));
    e["series"] = json!({"count": 7, "lastObservedTime": ts(-30).replace('Z', ".000000Z")});
    i.events = vec![event(e)];
    assert_eq!(first(&i).title, "Series ×7");
}

#[test]
fn many_pods_with_the_same_problem_collapse_into_one_finding() {
    let unschedulable = |n: usize| {
        pod(pod_json(
            &format!("web-{n}"),
            json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False",
                "reason": "Unschedulable", "message": "0/3 nodes are available."}]}),
        ))
    };
    let mut i = input(deploy(json!({})));
    i.pods = (0..10).map(unschedulable).collect();
    let f = explain(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].title, "can't be scheduled (10 pods)");
    assert_eq!(f[0].detail, "0/3 nodes are available.");
    assert_eq!(f[0].evidence, pod_evidence("web-0"));

    // Scheduling findings collapse from two pods up (see the placement tests).
    i.pods = (0..3).map(unschedulable).collect();
    assert_eq!(explain(&i).len(), 1);
}

#[test]
fn suspended_job_is_info() {
    let mut j = job("etl", -100, false);
    j["spec"]["suspend"] = json!(true);
    let f = explain(&input(j));
    assert_eq!(f.len(), 1);
    assert_eq!((f[0].severity, f[0].title.as_str()), (Severity::Info, "suspended"));
}

// --- groups, headline, evidence ----------------------------------------------

fn groups_of(i: &ExplainInput) -> Vec<(Group, String)> {
    explain(i).into_iter().filter(|f| f.group != Group::Evidence).map(|f| (f.group, f.title)).collect()
}

fn found(i: &ExplainInput) -> Vec<Finding> {
    explain(i).into_iter().filter(|f| f.group != Group::Evidence).collect()
}

fn findings_only(i: &ExplainInput) -> usize {
    found(i).len()
}

fn badimage() -> ExplainInput {
    pod_target(
        "web-1",
        json!({"phase": "Pending", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "",
            "state": {"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image \"x\""}}}]}),
    )
}

#[test]
fn container_findings_are_in_the_containers_group() {
    assert_eq!(first(&badimage()).group, Group::Containers);
    assert_eq!(first(&crash("Error", 1)).group, Group::Containers);
    assert_eq!(first(&crash("OOMKilled", 137)).group, Group::Containers);
    let mut unready = running_unready("web-1");
    unready.events = vec![event(warning("Unhealthy", "Readiness probe failed: 503", Some(-30), None))];
    assert_eq!(first(&unready).group, Group::Containers);
    let mut live = running_unready("web-1");
    live.events = vec![event(warning("Unhealthy", "Liveness probe failed: 503", Some(-30), None))];
    assert!(explain(&live).iter().any(|f| f.title.contains("liveness") && f.group == Group::Containers));
}

#[test]
fn scheduling_findings_are_in_the_scheduling_group() {
    let i = pod_target(
        "web-1",
        json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False",
            "reason": "Unschedulable", "message": "no nodes"}]}),
    );
    assert_eq!(first(&i).group, Group::Scheduling);
    // A FailedScheduling event nothing else explains.
    let mut i = pod_target("web-1", json!({"phase": "Running"}));
    i.events = vec![event(warning("FailedScheduling", "no nodes", Some(-30), None))];
    assert_eq!(groups_of(&i), [(Group::Scheduling, "FailedScheduling ×1".to_string())]);
    let n = input(node(json!({}), json!([{"type": "DiskPressure", "status": "True"}])));
    assert_eq!(first(&n).group, Group::Scheduling);
    let n = input(node(json!({}), json!([{"type": "Ready", "status": "False"}])));
    assert_eq!(first(&n).group, Group::Scheduling, "a node that is not ready affects placement");
}

#[test]
fn rollout_findings_are_in_the_rollout_group() {
    let stalled = json!({"replicas": 3, "unavailableReplicas": 1, "conditions": [{"type": "Progressing",
        "status": "False", "reason": "ProgressDeadlineExceeded", "message": "timed out"}]});
    let i = input(deploy(stalled));
    assert!(groups_of(&i).iter().all(|(g, _)| *g == Group::Rollout), "{:?}", groups_of(&i));
    assert_eq!(groups_of(&i).len(), 2);
    let job = input(json!({"apiVersion": "batch/v1", "kind": "Job",
        "metadata": {"name": "j", "namespace": "shop", "uid": "uid-j"}, "spec": {"template": {"spec": {"containers": []}}},
        "status": {"conditions": [{"type": "Failed", "status": "True", "reason": "BackoffLimitExceeded"}]}}));
    assert_eq!(first(&job).group, Group::Rollout);
}

#[test]
fn volume_findings_are_in_the_volumes_group_and_the_rest_is_not() {
    assert_eq!(first(&input(pvc(None))).group, Group::Volumes);
    let evicted = pod_target("web-1", json!({"phase": "Failed", "reason": "Evicted", "message": "low on memory"}));
    assert_eq!(first(&evicted).group, Group::Scheduling);
    assert_eq!(
        first(&input(json!({"apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": "c"}})))
        .group,
        Group::Healthy
    );
}

#[test]
fn findings_are_ordered_by_group_then_worst_first_with_evidence_last() {
    // A warn in Containers, an error in Scheduling-less Other (evicted would replace); use a deployment
    // with a warning pod and a stuck rollout: Containers (warn) comes before Rollout (error).
    let mut i = input(deploy(json!({"replicas": 3, "conditions": [{"type": "Progressing", "status": "False",
        "reason": "ProgressDeadlineExceeded", "message": "timed out"}]})));
    i.pods = vec![pod(pod_json(
        "web-9",
        json!({"phase": "Running", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "", "state": {"running": {"startedAt": ts(-500)}}}]}),
    ))];
    let found = explain(&i);
    let order: Vec<(Group, Severity)> = found.iter().map(|f| (f.group, f.severity)).collect();
    assert_eq!(order[0], (Group::Containers, Severity::Warn), "{found:?}");
    assert_eq!(order[1], (Group::Rollout, Severity::Error));
    assert!(order.windows(2).all(|w| w[0].0 <= w[1].0), "{order:?}");
}

#[test]
fn headline_of_a_pod_names_its_status_and_readiness() {
    assert_eq!(headline(&badimage()), "Pod/web-1 is ImagePullBackOff (0/1 ready)");
}

#[test]
fn headline_of_a_deployment_uses_its_status_column() {
    let healthy = input(deploy(json!({"replicas": 3, "readyReplicas": 3, "updatedReplicas": 3})));
    assert_eq!(headline(&healthy), "Deployment/web is Ready (3/3)");
    let rolling = input(deploy(json!({"replicas": 3, "readyReplicas": 1, "updatedReplicas": 2})));
    assert_eq!(headline(&rolling), "Deployment/web is Progressing (1/3)");
    let stalled = input(deploy(json!({"replicas": 3, "conditions": [{"type": "Progressing", "status": "False",
        "reason": "ProgressDeadlineExceeded"}]})));
    assert_eq!(headline(&stalled), "Deployment/web is Stalled (0/3)");
}

#[test]
fn headline_of_other_kinds_is_kind_and_name() {
    assert_eq!(headline(&input(node(json!({}), json!([])))), "Node/n1");
    assert_eq!(headline(&input(configmap())), "ConfigMap/cfg");
}

#[test]
fn recent_evidence_lists_warnings_newest_first_with_utc_times() {
    let mut i = badimage();
    // NOW is 2027-01-15 08:00:00 UTC.
    i.events = vec![
        event(warning("Failed", "Failed to pull image \"x\"", Some(-120), None)),
        event(warning("BackOff", "Back-off pulling image \"x\"", Some(-30), None)),
        event(warning("Failed", "too old", Some(-7200), None)),
        event(json!({"metadata": {"name": "n", "namespace": "shop", "creationTimestamp": ts(-10)},
            "type": "Normal", "reason": "Pulling", "message": "pulling",
            "involvedObject": {"kind": "Pod", "name": "web-1", "uid": "uid-web-1"}})),
    ];
    let found = explain(&i);
    let ev: Vec<&Finding> = found.iter().filter(|f| f.group == Group::Evidence).collect();
    let at = |off: i64| k8s_openapi::jiff::Timestamp::from_second(NOW + off).unwrap().strftime("%H:%M:%S").to_string();
    assert_eq!(
        ev.iter().map(|f| f.title.clone()).collect::<Vec<_>>(),
        [format!("{}  BackOff (see above)", at(-30)), format!("{}  Failed", at(-120)),]
    );
    assert_eq!(ev[0].detail, "", "the finding above quotes it");
    assert_eq!(ev[1].detail, "Failed to pull image \"x\"");
    assert!(ev.iter().all(|f| f.severity == Severity::Info));
    assert!(matches!(&ev[0].evidence, Evidence::Events { uid, .. } if uid == "uid-web-1"));
    // Evidence is last, after the finding.
    assert_eq!(found.iter().position(|f| f.group == Group::Evidence), Some(found.len() - 2));
}

#[test]
fn consumed_events_are_evidence_but_not_findings() {
    let mut i = badimage();
    i.events = vec![event(warning("BackOff", "Back-off pulling image \"x\"", Some(-30), None))];
    let found = explain(&i);
    assert_eq!(found.iter().filter(|f| f.group != Group::Evidence).count(), 1, "{found:?}");
    assert_eq!(found.iter().filter(|f| f.group == Group::Evidence).count(), 1);
}

#[test]
fn a_healthy_object_has_no_evidence() {
    let i = pod_target("web-1", json!({"phase": "Running"}));
    let found = explain(&i);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].group, Group::Healthy);
    assert_eq!(findings_only(&i), 1);
}

fn n_warnings(n: i64) -> Vec<Event> {
    (0..n).map(|k| event(warning("BackOff", &format!("msg {k}"), Some(-10 - k), None))).collect()
}

#[test]
fn recent_evidence_is_capped_at_twenty_with_a_more_line_for_the_targets_events() {
    let mut i = badimage();
    i.events = n_warnings(25);
    let found = explain(&i);
    let ev: Vec<&Finding> = found.iter().filter(|f| f.group == Group::Evidence).collect();
    assert_eq!(ev.len(), 21);
    assert!(ev[0].title.ends_with("  BackOff") && ev[0].detail == "msg 0", "newest first: {:?}", ev[0]);
    assert_eq!(ev[19].detail, "msg 19");
    assert_eq!(ev[20].title, "… 5 more (E for all)");
    assert!(
        matches!(&ev[20].evidence, Evidence::Events { uid, label, .. } if uid == "uid-web-1" && label == "pod/web-1")
    );
    // Exactly twenty: no more line.
    i.events = n_warnings(20);
    assert_eq!(explain(&i).iter().filter(|f| f.group == Group::Evidence).count(), 20);
}

#[test]
fn evidence_about_another_object_names_it() {
    let mut i = input(deploy(json!({"replicas": 3})));
    let mut own = warning("ScalingReplicaSet", "scaled up", Some(-20), None);
    own["involvedObject"] = json!({"kind": "Deployment", "name": "web", "namespace": "shop", "uid": "uid-web"});
    i.events = vec![event(own), event(warning("BackOff", "pulling", Some(-60), None))];
    let found = explain(&i);
    let ev: Vec<&Finding> = found.iter().filter(|f| f.group == Group::Evidence).collect();
    // Both are quoted by the `ScalingReplicaSet ×1` and `BackOff ×1` findings above.
    assert!(ev[0].title.ends_with("  ScalingReplicaSet (see above)") && !ev[0].title.contains("deployment/"), "{ev:?}");
    assert_eq!(ev[0].detail, "");
    assert!(ev[1].title.ends_with("  pod/web-1  BackOff (see above)"), "{ev:?}");
    assert_eq!(ev[1].detail, "");
}

#[test]
fn node_and_eviction_findings_group_under_scheduling() {
    let not_ready = first(&input(node(json!({}), json!([{"type": "Ready", "status": "Unknown"}]))));
    assert_eq!(not_ready.group, Group::Scheduling);
    let cordoned = first(&input(node(json!({"unschedulable": true}), json!([{"type": "Ready", "status": "True"}]))));
    assert_eq!(cordoned.group, Group::Scheduling);
    let evicted = first(&pod_target("web-1", json!({"phase": "Failed", "reason": "Evicted", "message": "m"})));
    assert_eq!(evicted.group, Group::Scheduling);
    // Stuck terminating stays in Other.
    let mut p = pod_json("web-1", json!({"phase": "Running"}));
    p["metadata"]["deletionTimestamp"] = json!(ts(-120));
    assert_eq!(first(&input(p)).group, Group::Other);
}

#[test]
fn warning_events_are_grouped_by_what_they_say() {
    let mut i = input(deploy(json!({"replicas": 3})));
    i.events = ["FailedMount", "FailedAttachVolume", "BackOff", "Unhealthy", "Failed", "FailedScheduling", "Mystery"]
        .iter()
        .enumerate()
        .map(|(k, r)| event(warning(r, "m", Some(-10 - k as i64), None)))
        .collect();
    let found = explain(&i);
    let group_of = |r: &str| found.iter().find(|f| f.title.starts_with(&format!("{r} "))).map(|f| f.group);
    for (r, g) in [
        ("FailedMount", Group::Volumes),
        ("FailedAttachVolume", Group::Volumes),
        ("BackOff", Group::Containers),
        ("Unhealthy", Group::Containers),
        ("Failed", Group::Containers),
        ("FailedScheduling", Group::Scheduling),
        ("Mystery", Group::Other),
    ] {
        assert_eq!(group_of(r), Some(g), "{r}");
    }
}

#[test]
fn the_more_line_says_what_e_opens() {
    let mut i = input(deploy(json!({"replicas": 3})));
    let mut evs = Vec::new();
    for k in 0..25 {
        let mut e = warning("ScalingReplicaSet", &format!("m{k}"), Some(-10 - k), None);
        e["involvedObject"] = json!({"kind": "Deployment", "name": "web", "namespace": "shop", "uid": "uid-web"});
        evs.push(event(e));
    }
    i.events = evs;
    let found = explain(&i);
    let more = found.last().unwrap();
    assert_eq!(more.title, "… 5 more (E: this object's events)");
}

fn sts(status: Value) -> Value {
    json!({"apiVersion": "apps/v1", "kind": "StatefulSet",
        "metadata": {"name": "db", "namespace": "shop", "uid": "uid-db"},
        "spec": {"replicas": 3, "selector": {"matchLabels": {"a": "b"}}, "serviceName": "db",
            "template": {"spec": {"containers": []}}},
        "status": status})
}

#[test]
fn headline_of_a_statefulset_and_daemonset_uses_the_rollout_status() {
    let ready = input(sts(json!({"replicas": 3, "readyReplicas": 3, "updatedReplicas": 3})));
    assert_eq!(headline(&ready), "StatefulSet/db is Ready (3/3)");
    let rolling = input(sts(json!({"replicas": 3, "readyReplicas": 3, "updatedReplicas": 1})));
    assert_eq!(headline(&rolling), "StatefulSet/db is Progressing (3/3)");
    let ds = input(json!({"apiVersion": "apps/v1", "kind": "DaemonSet",
        "metadata": {"name": "agent", "namespace": "shop"},
        "spec": {"selector": {"matchLabels": {"a": "b"}}, "template": {"spec": {"containers": []}}},
        "status": {"desiredNumberScheduled": 4, "currentNumberScheduled": 4, "numberMisscheduled": 0,
            "numberReady": 2, "updatedNumberScheduled": 4}}));
    assert_eq!(headline(&ds), "DaemonSet/agent is Progressing (2/4)");
}

// --- a recent restart --------------------------------------------------------

/// A running container whose previous run ended `ago` seconds before NOW.
fn restarted(name: &str, ago: i64, last: Value) -> ExplainInput {
    input(restarted_pod(name, ago, last))
}

fn restarted_pod(name: &str, ago: i64, mut last: Value) -> Value {
    last["finishedAt"] = json!(ts(-ago));
    pod_json(
        name,
        json!({"phase": "Running", "containerStatuses": [{"name": "web", "ready": true, "restartCount": 1,
            "image": "x", "imageID": "", "state": {"running": {"startedAt": ts(-ago + 1)}},
            "lastState": {"terminated": last}}]}),
    )
}

#[test]
fn a_restart_seconds_ago_is_a_warning_with_previous_logs() {
    let i = restarted("web-1", 4, json!({"exitCode": 1, "reason": "Error", "startedAt": ts(-4 - 3 * 60 - 2)}));
    let f = found(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].severity, Severity::Warn);
    assert_eq!(f[0].group, Group::Containers);
    assert_eq!(f[0].title, "web: restarted 4s ago (Error, exit code 1)");
    assert_eq!(f[0].detail, "Previous run ended 07:59:56 UTC after 3m2s");
    assert_eq!(f[0].evidence, container_evidence("web-1", true));
}

#[test]
fn a_restart_names_a_signal_and_omits_what_is_missing() {
    let f = found(&restarted("web-1", 352, json!({"exitCode": 143, "signal": 15})));
    assert_eq!(f[0].title, "web: restarted 5m52s ago (signal 15, exit code 143)");
    assert!(f[0].detail.starts_with("Previous run ended ") && !f[0].detail.contains("after"), "{}", f[0].detail);
}

#[test]
fn a_restart_older_than_ten_minutes_is_an_info_line_that_opens_previous_logs() {
    let f =
        found(&restarted("web-1", 72 * 60, json!({"exitCode": 20, "reason": "Error", "startedAt": ts(-72 * 60 - 90)})));
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].severity, Severity::Info);
    assert_eq!(f[0].group, Group::Containers);
    assert_eq!(f[0].title, "web: last restarted 72m ago (Error, exit code 20)");
    assert_eq!(f[0].detail, "Previous run ended 06:48:00 UTC after 90s");
    assert_eq!(f[0].evidence, container_evidence("web-1", true));
    assert!(f[0].opens_previous_logs());
    assert!(!f[0].counts(), "an info line is not a finding");
    // Just past the recent window.
    let old = pod_status::RECENT_RESTART;
    let at = found(&restarted("web-1", old, json!({"exitCode": 1, "reason": "Error"})));
    assert_eq!(at[0].severity, Severity::Info);
    let just = found(&restarted("web-1", old - 1, json!({"exitCode": 1, "reason": "Error"})));
    assert_eq!((just[0].severity, just[0].counts()), (Severity::Warn, true));
    assert!(just[0].title.contains(": restarted "), "{just:?}");
}

#[test]
fn a_pod_that_never_restarted_has_no_problems() {
    let mut i = restarted("web-1", 72 * 60, json!({"exitCode": 1}));
    i.target.data["status"]["containerStatuses"][0]["restartCount"] = json!(0);
    assert_eq!(found(&i).iter().map(|f| f.title.as_str()).collect::<Vec<_>>(), ["No problems found"]);
}

#[test]
fn an_older_restart_is_not_added_to_a_crash_loop() {
    let mut i = crash("Error", 1);
    i.target.data["status"]["containerStatuses"][0]["lastState"]["terminated"]["finishedAt"] = json!(ts(-72 * 60));
    let f = found(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert!(f[0].title.contains("crash loop"), "{}", f[0].title);
}

#[test]
fn many_pods_restarted_recently_collapse_into_a_line_that_still_opens_previous_logs() {
    let mut i = input(deploy(json!({"replicas": 4, "readyReplicas": 4})));
    i.pods =
        (0..4).map(|n| pod(restarted_pod(&format!("web-{n}"), 4, json!({"exitCode": 1, "reason": "Error"})))).collect();
    let f = found(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].title, "web: restarted 4s ago (Error, exit code 1) (4 pods)");
    assert!(f[0].opens_previous_logs() && f[0].counts());
}

#[test]
fn a_workload_lists_the_older_restarts_of_three_pods_at_most() {
    let mut i = input(deploy(json!({"replicas": 5, "readyReplicas": 5})));
    i.pods = (0..5)
        .map(|n| pod(restarted_pod(&format!("web-{n}"), 72 * 60, json!({"exitCode": 20, "reason": "Error"}))))
        .collect();
    let f = found(&i);
    let titles: Vec<_> = f.iter().map(|x| x.title.as_str()).collect();
    assert_eq!(titles.len(), 3, "{titles:?}");
    assert_eq!(titles[0], "web-0: web: last restarted 72m ago (Error, exit code 20)");
    assert!(f.iter().all(|x| x.severity == Severity::Info && !x.counts()));
}

#[test]
fn a_crash_loop_is_not_reported_twice() {
    let mut i = crash("Error", 1);
    let t = ts(-5);
    i.target.data["status"]["containerStatuses"][0]["lastState"]["terminated"]["finishedAt"] = json!(t);
    let f = found(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert!(f[0].title.contains("crash loop"), "{}", f[0].title);
}

#[test]
fn a_deployments_pods_with_recent_restarts_are_named() {
    let mut i = input(deploy(json!({"replicas": 2, "readyReplicas": 2})));
    let last = json!({"exitCode": 1, "reason": "Error"});
    i.pods = vec![pod(restarted_pod("web-a", 4, last.clone())), pod(restarted_pod("web-b", 90, last))];
    let f = found(&i);
    let titles: Vec<_> = f.iter().map(|x| x.title.as_str()).collect();
    assert_eq!(
        titles,
        ["web-a: web: restarted 4s ago (Error, exit code 1)", "web-b: web: restarted 90s ago (Error, exit code 1)"]
    );
    assert_eq!(f[0].evidence, container_evidence("web-a", true));
}

// --- crash loops, init failures, claims, jobs, last words ---------------------

/// A container of a restarting pod caught between two runs: terminated, not yet waiting.
fn between_restarts(policy: Option<&str>, phase: &str) -> ExplainInput {
    let mut p = pod_json(
        "web-1",
        json!({"phase": phase, "containerStatuses": [{"name": "web", "ready": false, "restartCount": 3,
            "image": "x", "imageID": "", "state": {"terminated": {"exitCode": 2, "reason": "Error"}}}]}),
    );
    if let Some(policy) = policy {
        p["spec"]["restartPolicy"] = json!(policy);
    }
    input(p)
}

#[test]
fn a_restarting_container_between_runs_is_a_crash_loop() {
    for policy in [None, Some("Always"), Some("OnFailure")] {
        let f = found(&between_restarts(policy, "Running"));
        assert_eq!(f.len(), 1, "{f:?}");
        assert_eq!(f[0].title, "web: crash loop", "{policy:?}");
        assert_eq!(f[0].detail, "exited with code 2 (Error), 3 restarts");
        // The run that ended is still the current instance.
        assert_eq!(f[0].evidence, container_evidence("web-1", false));
    }
}

#[test]
fn a_crash_loop_without_a_reason_or_restarts_says_what_it_knows() {
    let mut i = crash("", 1);
    let cs = &mut i.target.data["status"]["containerStatuses"][0];
    cs["restartCount"] = json!(1);
    cs["lastState"]["terminated"]["message"] = json!("");
    assert_eq!(first(&i).detail, "exited with code 1, 1 restart");
}

#[test]
fn a_container_that_is_not_restarted_failed() {
    let f = first(&between_restarts(Some("Never"), "Running"));
    assert_eq!(f.title, "web: failed (Error)");
    let f = first(&between_restarts(None, "Failed"));
    assert_eq!(f.title, "web: failed (Error)", "a failed pod restarts nothing");
}

fn init_pod(state: Value, last: Value) -> ExplainInput {
    let mut p = pod_json(
        "web-1",
        json!({"phase": "Pending", "initContainerStatuses": [{"name": "migrate", "ready": false, "restartCount": 3,
            "image": "x", "imageID": "", "state": state, "lastState": last}]}),
    );
    p["spec"]["initContainers"] = json!([{"name": "migrate", "image": "x"}]);
    input(p)
}

fn init_evidence(previous: bool) -> Evidence {
    Evidence::Container {
        namespace: "shop".into(),
        pod: "web-1".into(),
        container: "migrate".into(),
        previous,
        uid: Some("uid-web-1".into()),
    }
}

#[test]
fn an_init_crash_loop_shows_its_last_termination_not_the_back_off() {
    let i = init_pod(
        json!({"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 1m20s restarting failed container"}}),
        json!({"terminated": {"exitCode": 1, "reason": "Error"}}),
    );
    let f = first(&i);
    assert_eq!(f.title, "init container migrate failing");
    assert_eq!(f.detail, "exited with code 1 (Error), 3 restarts");
    assert_eq!(f.evidence, init_evidence(true));

    let f = first(&init_pod(json!({"terminated": {"exitCode": 1, "reason": "Error"}}), json!({})));
    assert_eq!(f.detail, "exited with code 1 (Error), 3 restarts");
    assert_eq!(f.evidence, init_evidence(false));
}

fn about_web_1(reason: &str) -> Event {
    event(warning(reason, "m", Some(-30), Some(2)))
}

#[test]
fn image_findings_consume_their_events() {
    for (waiting, events) in [
        ("InvalidImageName", ["InspectFailed", "Failed"]),
        ("ErrImageNeverPull", ["ErrImageNeverPull", "Failed"]),
        ("ImagePullBackOff", ["BackOff", "Failed"]),
    ] {
        let mut i = pod_target(
            "web-1",
            json!({"phase": "Pending", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
                "image": "x", "imageID": "", "state": {"waiting": {"reason": waiting, "message": "bad"}}}]}),
        );
        i.events = events.iter().map(|r| about_web_1(r)).collect();
        let f = found(&i);
        assert_eq!(f.iter().map(|f| f.title.as_str()).collect::<Vec<_>>(), ["web: image can't be pulled"], "{waiting}");
        assert_eq!(explain(&i).iter().filter(|f| f.group == Group::Evidence).count(), 2, "still evidence");
    }
}

#[test]
fn a_failed_jobs_finding_consumes_its_event() {
    for reason in ["BackoffLimitExceeded", "DeadlineExceeded"] {
        let mut j = job("etl", -100, true);
        j["metadata"]["uid"] = json!("uid-etl");
        j["status"]["conditions"][0]["reason"] = json!(reason);
        let mut i = input(j);
        let mut e = warning(reason, "Job has reached the specified backoff limit", Some(-30), None);
        e["involvedObject"] = json!({"kind": "Job", "name": "etl", "namespace": "shop", "uid": "uid-etl"});
        i.events = vec![event(e)];
        let f = found(&i);
        assert_eq!(f.iter().map(|f| f.title.clone()).collect::<Vec<_>>(), [format!("job failed ({reason})")]);
    }
}

#[test]
fn headline_of_a_job_says_how_it_ended_or_how_far_it_got() {
    assert_eq!(headline(&input(job("etl", -100, true))), "Job/etl is Failed (BackoffLimitExceeded)");
    let mut j = job("etl", -100, false);
    j["status"] = json!({"succeeded": 1, "conditions": [{"type": "Complete", "status": "True"}]});
    assert_eq!(headline(&input(j)), "Job/etl is Complete");
    let mut j = job("etl", -100, false);
    j["spec"]["completions"] = json!(3);
    j["status"] = json!({"succeeded": 1, "active": 1});
    assert_eq!(headline(&input(j.clone())), "Job/etl is Running (1/3)");
    j["spec"]["suspend"] = json!(true);
    assert_eq!(headline(&input(j)), "Job/etl is Suspended (1/3)");
}

#[test]
fn headline_of_a_claim_is_its_phase() {
    assert_eq!(headline(&input(pvc(Some("fast")))), "PersistentVolumeClaim/data is Pending");
    let mut p = pvc(Some("fast"));
    p["status"] = json!({});
    assert_eq!(headline(&input(p)), "PersistentVolumeClaim/data");
}

fn claim(name: &str, phase: &str) -> PersistentVolumeClaim {
    serde_json::from_value(json!({"metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}")},
        "spec": {"storageClassName": "no-such-class"}, "status": {"phase": phase}}))
    .unwrap()
}

fn claim_warning(name: &str, reason: &str, message: &str, last: i64) -> Event {
    let mut e = warning(reason, message, Some(last), None);
    e["involvedObject"] =
        json!({"kind": "PersistentVolumeClaim", "name": name, "namespace": "shop", "uid": format!("uid-{name}")});
    event(e)
}

#[test]
fn a_pods_unbound_claims_are_volume_findings_with_their_own_latest_warning() {
    let mut i = pod_target(
        "web-1",
        json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False",
            "reason": "Unschedulable", "message": "pod has unbound immediate PersistentVolumeClaims"}]}),
    );
    i.claims = vec![
        (
            claim("data", "Pending"),
            vec![
                claim_warning("data", "ProvisioningFailed", "old", -300),
                claim_warning("data", "ProvisioningFailed", "storageclass \"no-such-class\" not found", -20),
            ],
        ),
        (claim("logs", "Lost"), vec![]),
        (claim("ok", "Bound"), vec![claim_warning("ok", "Whatever", "x", -20)]),
    ];
    let f = found(&i);
    let volumes: Vec<_> = f.iter().filter(|f| f.group == Group::Volumes).collect();
    assert_eq!(volumes.len(), 2, "{f:?}");
    assert_eq!(volumes[0].severity, Severity::Error);
    assert_eq!(volumes[0].title, "claim data is Pending");
    assert_eq!(volumes[0].detail, "ProvisioningFailed: storageclass \"no-such-class\" not found");
    assert_eq!(
        volumes[0].evidence,
        Evidence::Object {
            kind: "persistentvolumeclaims".into(),
            namespace: Some("shop".into()),
            name: "data".into(),
            uid: Some("uid-data".into())
        }
    );
    assert_eq!((volumes[1].title.as_str(), volumes[1].detail.as_str()), ("claim logs is Lost", ""));
    assert!(f.iter().any(|f| f.title == "can't be scheduled"), "the scheduling finding stays");
}

fn tail(i: &mut ExplainInput, pod: &str, container: &str, lines: &[&str]) {
    i.previous_tail.insert((pod.into(), container.into()), lines.iter().map(|l| l.to_string()).collect());
}

#[test]
fn a_crash_loop_shows_the_last_words_of_its_run() {
    let mut i = crash("Error", 1);
    tail(&mut i, "web-1", "web", &["starting", "fatal: config missing"]);
    assert_eq!(
        first(&i).detail,
        "exited with code 1 (Error), 5 restarts\nboom\nlast output: starting\nlast output: fatal: config missing"
    );
}

#[test]
fn a_failing_init_container_and_a_restart_show_their_last_words() {
    let mut i = init_pod(json!({"terminated": {"exitCode": 1, "reason": "Error"}}), json!({}));
    tail(&mut i, "web-1", "migrate", &["migration failed: table locked"]);
    assert_eq!(first(&i).detail, "exited with code 1 (Error), 3 restarts\nlast output: migration failed: table locked");

    let mut i = restarted("web-1", 4, json!({"exitCode": 3, "reason": "Error"}));
    tail(&mut i, "web-1", "web", &["panic: first start"]);
    assert_eq!(first(&i).detail, "Previous run ended 07:59:56 UTC\nlast output: panic: first start");
}

#[test]
fn last_runs_are_crash_loops_failing_init_containers_and_restarts() {
    let run = |pod: &str, container: &str, previous: bool| LastRun {
        namespace: "shop".into(),
        pod: pod.into(),
        container: container.into(),
        previous,
    };
    assert_eq!(last_runs(&crash("Error", 1)), [run("web-1", "web", true)]);
    assert_eq!(last_runs(&between_restarts(None, "Running")), [run("web-1", "web", false)]);
    let init = init_pod(json!({"waiting": {"reason": "CrashLoopBackOff"}}), json!({"terminated": {"exitCode": 1}}));
    assert_eq!(last_runs(&init), [run("web-1", "migrate", true)]);
    let restart = restarted("web-1", 4, json!({"exitCode": 3}));
    assert_eq!(last_runs(&restart), [run("web-1", "web", true)]);

    // Nothing ran, or nothing ended badly: no logs to ask for.
    assert!(last_runs(&badimage()).is_empty());
    let older = restarted("web-1", pod_status::RECENT_RESTART, json!({"exitCode": 3}));
    assert_eq!(last_runs(&older), [run("web-1", "web", true)], "an older restart is asked for too");
    let no_last = init_pod(json!({"waiting": {"reason": "CrashLoopBackOff"}}), json!({}));
    assert!(last_runs(&no_last).is_empty());
    // A failure that is not restarted: the run that failed, still the current one.
    assert_eq!(last_runs(&between_restarts(Some("Never"), "Running")), [run("web-1", "web", false)]);

    // A workload's pods, at most three.
    let mut i = input(deploy(json!({"replicas": 5})));
    i.pods = (0..5).map(|n| pod(restarted_pod(&format!("web-{n}"), 4, json!({"exitCode": 1})))).collect();
    let pods: Vec<_> = last_runs(&i).into_iter().map(|r| r.pod).collect();
    assert_eq!(pods, ["web-0", "web-1", "web-2"]);
}

#[test]
fn recent_runs_take_the_last_output_slots_before_older_restarts() {
    let mut i = input(deploy(json!({"replicas": 5})));
    let last = json!({"exitCode": 1});
    i.pods = vec![
        pod(restarted_pod("old-0", 72 * 60, last.clone())),
        pod(restarted_pod("old-1", 72 * 60, last.clone())),
        pod(restarted_pod("new-0", 4, last.clone())),
        pod(restarted_pod("new-1", 4, last)),
    ];
    let pods: Vec<_> = last_runs(&i).into_iter().map(|r| r.pod).collect();
    assert_eq!(pods, ["new-0", "new-1", "old-0"]);
    // And an older restart shows what was fetched.
    let mut one = restarted("web-1", 72 * 60, json!({"exitCode": 3}));
    tail(&mut one, "web-1", "web", &["panic: boom"]);
    assert_eq!(first(&one).detail, "Previous run ended 06:48:00 UTC\nlast output: panic: boom");
}

#[test]
fn a_container_that_fails_to_start_again_is_a_crash_loop() {
    let mut i = crash("StartError", 128);
    let cs = &mut i.target.data["status"]["containerStatuses"][0];
    cs["state"] = json!({"waiting": {"reason": "RunContainerError", "message": "failed to create containerd task"}});
    cs["lastState"]["terminated"]["message"] = json!("exec: \"/no/such/binary\": not found");
    i.events = vec![about_web_1("BackOff"), about_web_1("Failed")];
    let f = found(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].title, "web: crash loop");
    assert_eq!(f[0].detail, "exited with code 128 (StartError), 5 restarts\nexec: \"/no/such/binary\": not found");
    assert_eq!(f[0].evidence, container_evidence("web-1", true));
}

#[test]
fn a_run_that_never_started_has_no_duration() {
    // The kubelet reports a run that failed to start as started at the epoch.
    let f = found(&restarted(
        "web-1",
        4,
        json!({"exitCode": 128, "reason": "StartError", "startedAt": "1970-01-01T00:00:00Z"}),
    ));
    assert_eq!(f[0].detail, "Previous run ended 07:59:56 UTC");
}

#[test]
fn a_first_failure_or_one_during_deletion_is_not_a_crash_loop() {
    let mut first_failure = between_restarts(None, "Running");
    first_failure.target.data["status"]["containerStatuses"][0]["restartCount"] = json!(0);
    assert_eq!(first(&first_failure).title, "web: failed (Error)");
    // Its current run is the failed one.
    assert_eq!(last_runs(&first_failure), [run("web-1", "web", false)]);

    let mut deleting = between_restarts(None, "Running");
    deleting.target.metadata.deletion_timestamp = serde_json::from_value(json!(ts(-5))).unwrap();
    assert_eq!(first(&deleting).title, "web: failed (Error)");
    assert_eq!(last_runs(&deleting), [run("web-1", "web", false)]);
}

// --- warnings a pod has since overcome ------------------------------------------

fn running_on_node(conditions: Value) -> ExplainInput {
    let mut p = pod_json(
        "web-1",
        json!({"phase": "Running", "conditions": conditions,
            "containerStatuses": [{"name": "web", "ready": true, "restartCount": 0, "image": "x", "imageID": "",
                "state": {"running": {"startedAt": ts(-500)}}}]}),
    );
    p["spec"]["nodeName"] = json!("local-k8s-cluster-worker2");
    input(p)
}

fn conditions(scheduled: i64, ready: i64) -> Value {
    json!([{"type": "PodScheduled", "status": "True", "lastTransitionTime": ts(scheduled)},
        {"type": "Ready", "status": "True", "lastTransitionTime": ts(ready)}])
}

fn titles(i: &ExplainInput) -> Vec<String> {
    explain(i).into_iter().filter(|f| f.counts()).map(|f| f.title).collect()
}

#[test]
fn failed_scheduling_before_the_pod_was_scheduled_is_evidence_only() {
    let mut i = running_on_node(conditions(-1001, -960));
    i.events = vec![event(warning("FailedScheduling", "untolerated taint", Some(-1002), None))];
    assert!(titles(&i).is_empty(), "{:?}", titles(&i));
    let f = explain(&i);
    assert!(f.iter().any(|f| f.title == "No problems found"));
    assert!(f.iter().any(|f| f.group == Group::Evidence && f.title.ends_with("FailedScheduling")));
    assert_eq!(headline(&i), "Pod/web-1 is Running (1/1 ready) on local-k8s-cluster-worker2");
}

#[test]
fn failed_scheduling_after_the_scheduled_transition_stays_a_finding() {
    let mut i = running_on_node(conditions(-1001, -960));
    i.events = vec![event(warning("FailedScheduling", "rescheduling", Some(-30), None))];
    assert_eq!(titles(&i), ["FailedScheduling ×1"]);
}

#[test]
fn a_readiness_warning_before_ready_is_evidence_only() {
    let mut i = running_on_node(conditions(-1001, -960));
    i.events = vec![event(warning("Unhealthy", "Readiness probe failed", Some(-980), None))];
    assert!(titles(&i).is_empty());
    assert!(explain(&i).iter().any(|f| f.group == Group::Evidence && f.title.ends_with("Unhealthy")));
}

#[test]
fn a_warning_after_ready_stays_a_finding() {
    let mut i = running_on_node(conditions(-1001, -960));
    i.events = vec![event(warning("Unhealthy", "Liveness probe failed", Some(-30), None))];
    assert_eq!(titles(&i), ["liveness probe failing"]);
}

#[test]
fn a_warning_on_a_pod_that_is_not_ready_stays_a_finding() {
    let mut i = pod_target(
        "web-1",
        json!({"phase": "Running", "conditions": [{"type": "Ready", "status": "False", "lastTransitionTime": ts(-100)}]}),
    );
    i.events = vec![event(warning("Unhealthy", "Readiness probe failed", Some(-30), None))];
    assert_eq!(titles(&i), ["Unhealthy ×1"]);
}

#[test]
fn overcome_uses_event_time_or_series_when_last_timestamp_is_absent() {
    let mut i = running_on_node(conditions(-1001, -960));
    let mut by_event_time = warning("Unhealthy", "early", None, None);
    by_event_time["eventTime"] = json!(ts(-980));
    let mut late_series = warning("BackOff", "late", None, None);
    late_series["series"] = json!({"count": 2, "lastObservedTime": ts(-20)});
    i.events = vec![event(by_event_time), event(late_series)];
    assert_eq!(titles(&i), ["BackOff ×2"]);
}

#[test]
fn a_workloads_pod_events_it_overcame_are_not_findings() {
    let mut d = input(json!({"apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "shop", "uid": "uid-d"},
        "spec": {"replicas": 1}, "status": {"replicas": 1, "readyReplicas": 1, "availableReplicas": 1}}));
    d.pods = vec![typed::<Pod>(&running_on_node(conditions(-1001, -960)).target).unwrap()];
    d.events = vec![event(warning("FailedScheduling", "untolerated taint", Some(-1002), None))];
    assert!(titles(&d).is_empty(), "{:?}", titles(&d));
}

// --- scheduling with numbers and names -------------------------------------------

fn k8s_node(name: &str, cpu: &str, memory: &str, labels: Value, spec: Value) -> Node {
    serde_json::from_value(json!({"metadata": {"name": name, "labels": labels}, "spec": spec,
        "status": {"allocatable": {"cpu": cpu, "memory": memory, "pods": "110"}}}))
    .unwrap()
}

fn plain_node(name: &str) -> Node {
    k8s_node(name, "8", "16Gi", json!({"kubernetes.io/hostname": name}), json!({}))
}

fn taint(key: &str, effect: &str) -> Value {
    json!({"key": key, "effect": effect})
}

fn tainted(name: &str, taints: Value) -> Node {
    k8s_node(name, "8", "16Gi", json!({}), json!({"taints": taints}))
}

const SCHEDULER: &str = "0/4 nodes are available: preemption is not helpful for scheduling.";

/// A pod the scheduler couldn't place, with `spec` merged into its spec.
fn unscheduled(spec: Value) -> ExplainInput {
    let mut p = pod_json(
        "web-1",
        json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False",
            "reason": "Unschedulable", "message": SCHEDULER}]}),
    );
    for (k, v) in spec.as_object().into_iter().flatten() {
        p["spec"][k] = v.clone();
    }
    input(p)
}

fn scheduling_detail(i: &ExplainInput) -> String {
    found(i).into_iter().find(|f| f.title == "can't be scheduled").expect("a scheduling finding").detail
}

fn requesting(containers: Value) -> Value {
    json!({"containers": containers})
}

#[test]
fn wants_nodes_only_for_a_pod_that_cannot_be_scheduled() {
    assert!(wants_nodes(&unscheduled(json!({}))));
    assert!(!wants_nodes(&unscheduled(json!({"nodeName": "n1"}))));
    assert!(!wants_nodes(&badimage()));
    assert!(!wants_nodes(&input(deploy(json!({"replicas": 1})))));
}

#[test]
fn a_pod_too_big_for_every_node_says_what_it_requests_and_the_largest_node_allows() {
    let mut i = unscheduled(requesting(json!([
        {"name": "web", "image": "x", "resources": {"requests": {"cpu": "60", "memory": "512Gi"}}},
        {"name": "side", "image": "x", "resources": {"requests": {"cpu": "4"}}}])));
    let mut cordoned = k8s_node("big", "96", "1Ti", json!({}), json!({"unschedulable": true}));
    cordoned.spec.as_mut().unwrap().taints =
        Some(vec![serde_json::from_value(taint("node.kubernetes.io/unschedulable", "NoSchedule")).unwrap()]);
    i.nodes = vec![
        k8s_node("n1", "8", "8000000Ki", json!({}), json!({})),
        k8s_node("n2", "4", "4Gi", json!({}), json!({})),
        cordoned,
    ];
    assert_eq!(
        scheduling_detail(&i),
        format!(
            "{SCHEDULER}\nrequests cpu 64, memory 512Gi; largest node allows cpu 8, memory 7.6Gi\nnode big: cordoned"
        )
    );
}

#[test]
fn an_init_container_bigger_than_the_rest_sets_the_request() {
    let mut i = unscheduled(json!({
        "initContainers": [{"name": "migrate", "image": "x", "resources": {"requests": {"cpu": "100"}}}],
        "containers": [{"name": "web", "image": "x", "resources": {"requests": {"cpu": "2", "memory": "1Gi"}}}]}));
    i.nodes = vec![plain_node("n1")];
    assert_eq!(scheduling_detail(&i), format!("{SCHEDULER}\nrequests cpu 100; largest node allows cpu 8"));
}

#[test]
fn a_node_selector_no_node_matches_is_named() {
    let mut i = unscheduled(json!({"nodeSelector": {"disk": "nvme-k9srs", "zone": "a"}}));
    i.nodes = vec![
        k8s_node("n1", "8", "16Gi", json!({"zone": "a"}), json!({})),
        k8s_node("n2", "8", "16Gi", json!({"zone": "b", "disk": "ssd"}), json!({})),
        k8s_node("n3", "8", "16Gi", json!({"zone": "b", "disk": "hdd"}), json!({})),
    ];
    assert_eq!(
        scheduling_detail(&i),
        format!("{SCHEDULER}\nnodeSelector: no node has disk=nvme-k9srs (nodes have: hdd, ssd)")
    );
    // No node has the key at all.
    i.nodes.truncate(1);
    assert_eq!(scheduling_detail(&i), format!("{SCHEDULER}\nnodeSelector disk=nvme-k9srs: no node has this label"));
}

#[test]
fn the_largest_node_is_among_those_the_selector_picks() {
    let mut i = unscheduled(json!({"nodeSelector": {"zone": "a"},
        "containers": [{"name": "web", "image": "x", "resources": {"requests": {"cpu": "8"}}}]}));
    i.nodes = vec![
        k8s_node("n1", "4", "16Gi", json!({"zone": "a"}), json!({})),
        k8s_node("n2", "16", "16Gi", json!({"zone": "b"}), json!({})),
    ];
    assert_eq!(scheduling_detail(&i), format!("{SCHEDULER}\nrequests cpu 8; largest node allows cpu 4"));
}

#[test]
fn a_pod_tolerating_cordons_may_use_a_cordoned_node() {
    let mut i = unscheduled(json!({
        "tolerations": [{"key": "node.kubernetes.io/unschedulable", "operator": "Exists", "effect": "NoSchedule"}],
        "containers": [{"name": "web", "image": "x", "resources": {"requests": {"cpu": "64"}}}]}));
    i.nodes = vec![k8s_node(
        "n1",
        "8",
        "16Gi",
        json!({}),
        json!({"unschedulable": true, "taints": [taint("node.kubernetes.io/unschedulable", "NoSchedule")]}),
    )];
    assert_eq!(scheduling_detail(&i), format!("{SCHEDULER}\nrequests cpu 64; largest node allows cpu 8"));
}

#[test]
fn amounts_that_would_read_the_same_use_the_finer_unit() {
    let mut i = unscheduled(requesting(json!([
        {"name": "web", "image": "x", "resources": {"requests": {"cpu": "8040m", "memory": "8200Mi"}}}])));
    i.nodes = vec![k8s_node("n1", "8", "8Gi", json!({}), json!({}))];
    assert_eq!(
        scheduling_detail(&i),
        format!("{SCHEDULER}\nrequests cpu 8040m, memory 8200Mi; largest node allows cpu 8000m, memory 8192Mi")
    );
}

#[test]
fn required_node_affinity_that_matches_no_node_is_said() {
    let affinity = json!({"nodeAffinity": {"requiredDuringSchedulingIgnoredDuringExecution": {"nodeSelectorTerms": [
        {"matchExpressions": [{"key": "gpu", "operator": "In", "values": ["a100"]}]},
        {"matchExpressions": [{"key": "zone", "operator": "NotIn", "values": ["a", "b"]},
            {"key": "zone", "operator": "Exists"}]}]}}});
    let mut i = unscheduled(json!({"affinity": affinity}));
    i.nodes = vec![
        k8s_node("n1", "8", "16Gi", json!({"zone": "a", "gpu": "t4"}), json!({})),
        k8s_node("n2", "8", "16Gi", json!({"zone": "b"}), json!({})),
    ];
    assert_eq!(scheduling_detail(&i), format!("{SCHEDULER}\nrequired node affinity matches no node"));
    // A node in another zone satisfies the second term: schedulable elsewhere.
    i.nodes.push(k8s_node("n3", "8", "16Gi", json!({"zone": "c"}), json!({})));
    assert_eq!(scheduling_detail(&i), SCHEDULER);
}

/// The default tolerations an admission plugin adds to every pod.
fn default_tolerations() -> Value {
    json!([{"key": "node.kubernetes.io/not-ready", "operator": "Exists", "effect": "NoExecute", "tolerationSeconds": 300},
        {"key": "node.kubernetes.io/unreachable", "operator": "Exists", "effect": "NoExecute", "tolerationSeconds": 300}])
}

#[test]
fn nodes_rejected_by_taints_are_named_three_at_most() {
    let not_ready = || {
        json!([
            taint("node.kubernetes.io/not-ready", "NoSchedule"),
            taint("node.kubernetes.io/unreachable", "NoExecute")
        ])
    };
    let mut i = unscheduled(json!({"tolerations": default_tolerations()}));
    i.nodes = vec![
        tainted(
            "local-k8s-cluster-control-plane",
            json!([taint("node-role.kubernetes.io/control-plane", "NoSchedule")]),
        ),
        tainted("local-k8s-cluster-worker", not_ready()),
        tainted("local-k8s-cluster-worker2", json!([{"key": "dedicated", "value": "infra", "effect": "NoSchedule"}])),
        tainted("local-k8s-cluster-worker3", not_ready()),
    ];
    assert_eq!(
        scheduling_detail(&i),
        [
            SCHEDULER,
            "node local-k8s-cluster-control-plane: taint node-role.kubernetes.io/control-plane:NoSchedule not tolerated",
            "node local-k8s-cluster-worker: taint node.kubernetes.io/not-ready:NoSchedule not tolerated",
            "node local-k8s-cluster-worker2: taint dedicated=infra:NoSchedule not tolerated",
            "… and 1 more",
        ]
        .join("\n")
    );
}

#[test]
fn a_tolerated_taint_leaves_the_pod_schedulable_elsewhere() {
    let mut tolerations = default_tolerations();
    tolerations
        .as_array_mut()
        .unwrap()
        .push(json!({"key": "node-role.kubernetes.io/control-plane", "operator": "Exists"}));
    let mut i = unscheduled(json!({"tolerations": tolerations}));
    i.nodes = vec![
        tainted("cp", json!([taint("node-role.kubernetes.io/control-plane", "NoSchedule")])),
        tainted("w1", json!([taint("node.kubernetes.io/not-ready", "NoSchedule")])),
    ];
    assert_eq!(scheduling_detail(&i), SCHEDULER, "cp takes it; the reason is elsewhere");
}

#[test]
fn a_cordoned_node_is_named() {
    let mut i = unscheduled(json!({}));
    i.nodes = vec![k8s_node(
        "n1",
        "8",
        "16Gi",
        json!({}),
        json!({"unschedulable": true, "taints": [taint("node.kubernetes.io/unschedulable", "NoSchedule")]}),
    )];
    assert_eq!(scheduling_detail(&i), format!("{SCHEDULER}\nnode n1: cordoned"));
}

#[test]
fn a_pod_some_node_could_take_gets_no_extra_lines() {
    let mut i = unscheduled(requesting(json!([
        {"name": "web", "image": "x", "resources": {"requests": {"cpu": "2", "memory": "1Gi"}}}])));
    i.nodes = vec![plain_node("n1"), tainted("n2", json!([taint("x", "NoSchedule")]))];
    assert_eq!(scheduling_detail(&i), SCHEDULER);
}

#[test]
fn without_nodes_the_scheduler_message_is_all() {
    let i = unscheduled(requesting(json!([
        {"name": "web", "image": "x", "resources": {"requests": {"cpu": "64"}}}])));
    assert!(i.nodes.is_empty());
    assert_eq!(scheduling_detail(&i), SCHEDULER);
}

// --- probe definitions -------------------------------------------------------------

/// A running, unready pod whose container `web` has `probes` (and `ports`).
fn probed(probes: Value, message: &str) -> ExplainInput {
    let mut i = running_unready("web-1");
    let mut p = serde_json::to_value(&i.target).unwrap();
    for (k, v) in probes.as_object().into_iter().flatten() {
        p["spec"]["containers"][0][k] = v.clone();
    }
    i.target = obj(p);
    let mut e = warning("Unhealthy", message, Some(-30), None);
    e["involvedObject"]["fieldPath"] = json!("spec.containers{web}");
    i.events = vec![event(e)];
    i
}

fn probe_detail(i: &ExplainInput, title: &str) -> String {
    found(i).into_iter().find(|f| f.title == title).unwrap_or_else(|| panic!("{title} in {:?}", found(i))).detail
}

#[test]
fn an_http_readiness_probe_shows_what_it_checks() {
    let i = probed(
        json!({"readinessProbe": {"httpGet": {"path": "/healthz", "port": 8080}, "periodSeconds": 5}}),
        "Readiness probe failed: HTTP probe failed with statuscode: 503",
    );
    assert_eq!(
        probe_detail(&i, "readiness probe failing"),
        "Readiness probe failed: HTTP probe failed with statuscode: 503\nchecks: GET :8080/healthz every 5s, fails after 3"
    );
}

#[test]
fn an_exec_liveness_probe_without_output_shows_its_command_and_no_dangling_line() {
    let i = probed(
        json!({"livenessProbe": {"exec": {"command": ["false"]}, "periodSeconds": 3, "failureThreshold": 1}}),
        "Liveness probe failed: ",
    );
    assert_eq!(
        probe_detail(&i, "liveness probe failing"),
        "Liveness probe failed (no output)\nchecks: exec false every 3s, fails after 1"
    );
}

#[test]
fn a_tcp_probe_refused_says_what_it_proves_with_default_period_and_threshold() {
    let i = probed(
        json!({"readinessProbe": {"tcpSocket": {"port": 5432}}}),
        "Readiness probe failed: dial tcp 10.244.0.5:5432: connect: connection refused",
    );
    assert_eq!(
        probe_detail(&i, "readiness probe failing"),
        "Readiness probe failed: dial tcp 10.244.0.5:5432: connect: connection refused\n\
         checks: TCP :5432 every 10s, fails after 3\n\
         nothing accepts connections on 10.244.0.5:5432 \u{2014} the app may listen on another port, or only on localhost\n\
         container declares no ports"
    );
}

#[test]
fn a_grpc_probe_and_a_named_http_port_are_shown() {
    let i = probed(
        json!({"livenessProbe": {"grpc": {"port": 9000}, "periodSeconds": 20, "failureThreshold": 6}}),
        "Liveness probe failed: timeout: failed to connect service \":9000\" within 1s",
    );
    assert!(
        probe_detail(&i, "liveness probe failing").ends_with("\nchecks: gRPC :9000 every 20s, fails after 6"),
        "{}",
        probe_detail(&i, "liveness probe failing")
    );
    let i = probed(
        json!({"ports": [{"name": "http", "containerPort": 8080}],
            "readinessProbe": {"httpGet": {"port": "http"}}}),
        "Readiness probe failed: Get \"http://10.244.0.5:8080/\": dial tcp 10.244.0.5:8080: connect: connection refused",
    );
    assert!(
        probe_detail(&i, "readiness probe failing")
            .ends_with(concat!(
                "\nchecks: GET :8080/ every 10s, fails after 3\n",
                "nothing accepts connections on 10.244.0.5:8080 \u{2014} the app may listen on another port, or only on localhost\n",
                "container declares port 8080 (http)"
            )),
        "{}",
        probe_detail(&i, "readiness probe failing")
    );
}

#[test]
fn a_failing_startup_probe_is_named_with_its_definition() {
    let i = probed(
        json!({"startupProbe": {"httpGet": {"path": "/started", "port": 8080}, "failureThreshold": 30}}),
        "Startup probe failed: HTTP probe failed with statuscode: 500",
    );
    assert_eq!(
        probe_detail(&i, "startup probe failing"),
        "Startup probe failed: HTTP probe failed with statuscode: 500\nchecks: GET :8080/started every 10s, fails after 30"
    );
}

#[test]
fn a_refused_connection_without_a_known_probe_takes_the_port_from_the_message() {
    let mut i = running_unready("web-1");
    i.events = vec![event(warning(
        "Unhealthy",
        "Readiness probe failed: dial tcp 10.244.0.5:6379: connect: connection refused",
        Some(-30),
        None,
    ))];
    assert_eq!(
        probe_detail(&i, "readiness probe failing"),
        "Readiness probe failed: dial tcp 10.244.0.5:6379: connect: connection refused\n\
         nothing accepts connections on 10.244.0.5:6379 \u{2014} the app may listen on another port, or only on localhost\n\
         container declares no ports"
    );
}

// --- memory limits ------------------------------------------------------------------

#[test]
fn out_of_memory_shows_the_memory_limit_and_request() {
    let mut i = crash("OOMKilled", 137);
    let mut p = serde_json::to_value(&i.target).unwrap();
    p["spec"]["containers"][0]["resources"] = json!({"limits": {"memory": "32Mi"}});
    i.target = obj(p.clone());
    assert_eq!(
        first(&i).detail,
        "container web was OOMKilled (exit code 137); raise its memory limit\nlimit 32Mi, request none"
    );
    p["spec"]["containers"][0]["resources"] = json!({"limits": {"memory": "1Gi"}, "requests": {"memory": "512Mi"}});
    i.target = obj(p);
    assert!(first(&i).detail.ends_with("\nlimit 1Gi, request 512Mi"), "{}", first(&i).detail);
    // No limit at all: the node ran out.
    assert!(first(&crash("OOMKilled", 137)).detail.ends_with("\nlimit none, request none"));
}

// --- evidence a finding already quotes -----------------------------------------------

#[test]
fn evidence_a_finding_quotes_is_one_line_and_the_rest_is_kept_in_full() {
    let mut i = badimage();
    i.events = vec![
        event(warning("BackOff", "  Back-off pulling image \"x\" ", Some(-30), None)),
        event(warning("Failed", "Failed to pull image \"x\": not found", Some(-60), None)),
    ];
    let ev: Vec<Finding> = explain(&i).into_iter().filter(|f| f.group == Group::Evidence).collect();
    let at = |off: i64| k8s_openapi::jiff::Timestamp::from_second(NOW + off).unwrap().strftime("%H:%M:%S").to_string();
    assert_eq!(ev[0].title, format!("{}  BackOff (see above)", at(-30)));
    assert_eq!(ev[0].detail, "");
    assert_eq!(ev[1].title, format!("{}  Failed", at(-60)));
    assert_eq!(ev[1].detail, "Failed to pull image \"x\": not found");
}

#[test]
fn an_empty_probe_message_quoted_above_is_one_line_too() {
    let i = probed(json!({"livenessProbe": {"exec": {"command": ["false"]}}}), "Liveness probe failed: ");
    let ev: Vec<Finding> = explain(&i).into_iter().filter(|f| f.group == Group::Evidence).collect();
    assert!(ev[0].title.ends_with("  Unhealthy (see above)") && ev[0].detail.is_empty(), "{ev:?}");
}

#[test]
fn a_started_container_failing_readiness_is_not_a_stale_startup_finding() {
    let mut i = probed(json!({"readinessProbe": {"tcpSocket": {"port": 5432}}}), "Readiness probe failed: x");
    let mut p = serde_json::to_value(&i.target).unwrap();
    p["status"]["containerStatuses"][0]["started"] = json!(true);
    i.target = obj(p);
    let mut old = warning("Unhealthy", "Startup probe failed: y", Some(-1000), None);
    old["metadata"]["name"] = json!("e-startup");
    i.events.push(event(old));
    assert!(found(&i).iter().any(|f| f.title == "readiness probe failing"), "{:?}", found(&i));
    assert!(!found(&i).iter().any(|f| f.title.contains("startup")));
}

#[test]
fn a_readiness_failure_is_about_the_container_its_event_names() {
    let mut i = running_unready("web-1");
    let mut p = serde_json::to_value(&i.target).unwrap();
    p["spec"]["containers"] = json!([{"name": "web", "image": "x", "readinessProbe": {"httpGet": {"port": 80}}},
        {"name": "side", "image": "x", "readinessProbe": {"tcpSocket": {"port": 5432}}}]);
    let unready = |name: &str| {
        json!({"name": name, "ready": false, "restartCount": 0, "image": "x", "imageID": "",
        "state": {"running": {"startedAt": ts(-500)}}})
    };
    p["status"]["containerStatuses"] = json!([unready("web"), unready("side")]);
    i.target = obj(p);
    let mut e = warning(
        "Unhealthy",
        "Readiness probe failed: dial tcp 10.0.0.5:5432: connect: connection refused",
        Some(-30),
        None,
    );
    e["involvedObject"]["fieldPath"] = json!("spec.containers{side}");
    i.events = vec![event(e)];
    let f = found(&i).into_iter().find(|f| f.title == "readiness probe failing").unwrap();
    assert!(f.detail.contains("checks: TCP :5432"), "{}", f.detail);
    assert!(matches!(&f.evidence, Evidence::Container { container, .. } if container == "side"), "{:?}", f.evidence);
}

#[test]
fn an_http_probe_names_its_host_when_set() {
    let i = probed(
        json!({"readinessProbe": {"httpGet": {"host": "10.0.0.1", "path": "/healthz", "port": 8080}}}),
        "Readiness probe failed: 503",
    );
    assert!(
        probe_detail(&i, "readiness probe failing")
            .ends_with("\nchecks: GET 10.0.0.1:8080/healthz every 10s, fails after 3")
    );
}

#[test]
fn an_unresolved_named_port_is_not_said_to_have_nothing_listening() {
    let i = probed(
        json!({"readinessProbe": {"tcpSocket": {"port": "db"}}}),
        "Readiness probe failed: dial tcp 10.0.0.5:5432: connect: connection refused",
    );
    assert!(
        probe_detail(&i, "readiness probe failing")
            .ends_with(concat!(
                "\nchecks: TCP :db every 10s, fails after 3\n",
                "nothing accepts connections on 10.0.0.5:5432 \u{2014} the app may listen on another port, or only on localhost\n",
                "container declares no ports"
            ))
    );
    let i =
        probed(json!({"readinessProbe": {"tcpSocket": {"port": "db"}}}), "Readiness probe failed: connection refused");
    assert!(!probe_detail(&i, "readiness probe failing").contains("nothing accepts"));
}

const REFUSED_TAIL: &str = "\u{2014} the app may listen on another port, or only on localhost";

#[test]
fn a_refused_probe_without_an_address_says_port() {
    let i =
        probed(json!({"readinessProbe": {"tcpSocket": {"port": 8080}}}), "Readiness probe failed: connection refused");
    let d = probe_detail(&i, "readiness probe failing");
    assert!(d.contains(&format!("\nnothing accepts connections on port 8080 {REFUSED_TAIL}\n")), "{d}");
}

#[test]
fn a_refused_probe_lists_declared_ports_with_names_and_non_tcp_protocols() {
    let i = probed(
        json!({"ports": [{"containerPort": 3000, "name": "http"}, {"containerPort": 53, "protocol": "UDP"},
                {"containerPort": 9090, "name": "metrics", "protocol": "TCP"}],
            "readinessProbe": {"tcpSocket": {"port": 8080}}}),
        "Readiness probe failed: dial tcp 10.244.1.15:8080: connect: connection refused",
    );
    let d = probe_detail(&i, "readiness probe failing");
    assert!(d.ends_with("\ncontainer declares ports 3000 (http), 53/UDP, 9090 (metrics)"), "{d}");
    assert!(d.contains(&format!("\nnothing accepts connections on 10.244.1.15:8080 {REFUSED_TAIL}\n")), "{d}");
}

#[test]
fn a_single_declared_port_is_singular_and_shown_even_when_it_is_the_probed_one() {
    let i = probed(
        json!({"ports": [{"containerPort": 8080}], "readinessProbe": {"tcpSocket": {"port": 8080}}}),
        "Readiness probe failed: dial tcp 10.244.1.15:8080: connect: connection refused",
    );
    assert!(probe_detail(&i, "readiness probe failing").ends_with("\ncontainer declares port 8080"));
}

#[test]
fn declared_ports_are_not_listed_for_other_probe_failures() {
    let i = probed(
        json!({"ports": [{"containerPort": 8080}], "readinessProbe": {"httpGet": {"port": 8080}}}),
        "Readiness probe failed: HTTP probe failed with statuscode: 503",
    );
    assert!(!probe_detail(&i, "readiness probe failing").contains("declares"));
}

// --- init containers still running, job failures, kills, completed pods -------

/// A Pending pod whose init container `wait` has run for `ran` seconds; `app` waits for it.
fn init_running(ran: i64, init_spec: Value) -> ExplainInput {
    let mut p = pod_json(
        "web-1",
        json!({"phase": "Pending",
            "initContainerStatuses": [{"name": "wait", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                "started": true, "state": {"running": {"startedAt": ts(-ran)}}}],
            "containerStatuses": [{"name": "app", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                "state": {"waiting": {"reason": "PodInitializing"}}}]}),
    );
    p["spec"]["initContainers"] = json!([init_spec]);
    p["spec"]["containers"] = json!([{"name": "app", "image": "x"}]);
    input(p)
}

/// The target of `i` as JSON, to build on.
fn json_of(i: &ExplainInput) -> Value {
    serde_json::to_value(&i.target).unwrap()
}

fn run(pod: &str, container: &str, previous: bool) -> LastRun {
    LastRun { namespace: "shop".into(), pod: pod.into(), container: container.into(), previous }
}

#[test]
fn an_init_container_still_running_after_a_while_holds_up_the_pod() {
    let mut i = init_running(12 * 60, json!({"name": "wait", "image": "x"}));
    let f = found(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(f[0].severity, Severity::Warn);
    assert_eq!(f[0].group, Group::Containers);
    assert_eq!(f[0].title, "init container wait still running for 12m; app waits for it");
    assert_eq!(
        f[0].evidence,
        Evidence::Container {
            namespace: "shop".into(),
            pod: "web-1".into(),
            container: "wait".into(),
            previous: false,
            uid: Some("uid-web-1".into())
        }
    );
    // Its current run's output is asked for, and shown.
    assert_eq!(last_runs(&i), [run("web-1", "wait", false)]);
    tail(&mut i, "web-1", "wait", &["waiting for db", "waiting for db"]);
    assert_eq!(first(&i).detail, "last output: waiting for db\nlast output: waiting for db");
}

#[test]
fn an_init_container_running_for_seconds_is_normal_startup() {
    let i = init_running(10, json!({"name": "wait", "image": "x"}));
    assert_eq!(first(&i).title, "No problems found");
    assert!(last_runs(&i).is_empty());
}

#[test]
fn a_native_sidecar_is_not_an_init_container_still_running() {
    let i = init_running(12 * 60, json!({"name": "wait", "image": "x", "restartPolicy": "Always"}));
    assert_eq!(first(&i).title, "No problems found");
    assert!(last_runs(&i).is_empty());
}

#[test]
fn several_containers_waiting_on_an_init_container_are_named() {
    let mut i = init_running(12 * 60, json!({"name": "wait", "image": "x"}));
    let status = &mut i.target.data["status"]["containerStatuses"];
    status.as_array_mut().unwrap().push(json!({"name": "proxy", "ready": false, "restartCount": 0, "image": "x",
        "imageID": "", "state": {"waiting": {"reason": "PodInitializing"}}}));
    assert_eq!(first(&i).title, "init container wait still running for 12m; app, proxy wait for it");
}

/// A Job's pod (restartPolicy Never) whose container exited `exit`.
fn job_pod(name: &str, exit: i32, reason: &str) -> Value {
    let mut p = pod_json(
        name,
        json!({"phase": "Failed", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "", "state": {"terminated": {"exitCode": exit, "reason": reason}}}]}),
    );
    p["spec"]["restartPolicy"] = json!("Never");
    p
}

#[test]
fn a_failed_run_without_restarts_shows_its_last_output() {
    let mut i = input(job_pod("etl-abc", 3, "Error"));
    assert_eq!(last_runs(&i), [run("etl-abc", "web", false)]);
    tail(&mut i, "etl-abc", "web", &["boom"]);
    let f = first(&i);
    assert_eq!(f.title, "web: failed (Error)");
    assert_eq!(f.detail, "exit code 3, reason Error\nlast output: boom");

    // A Job's pods, too.
    let mut i = input(job("etl", -100, true));
    i.pods = vec![pod(job_pod("etl-a", 3, "Error")), pod(job_pod("etl-b", 3, "Error"))];
    assert_eq!(last_runs(&i), [run("etl-a", "web", false), run("etl-b", "web", false)]);
}

#[test]
fn crash_loops_take_the_last_output_slots_before_failed_runs_and_running_init_containers() {
    let mut i = input(deploy(json!({"replicas": 5})));
    i.pods = vec![
        pod(job_pod("failed-0", 1, "Error")),
        pod(json_of(&init_running(12 * 60, json!({"name": "wait", "image": "x"})))),
        pod(job_pod("failed-1", 1, "Error")),
    ];
    i.pods[1].metadata.name = Some("init-0".into());
    let mut crashing: Pod = pod(json_of(&crash("Error", 1)));
    crashing.metadata.name = Some("crash-0".into());
    i.pods.push(crashing);
    let pods: Vec<_> = last_runs(&i).into_iter().map(|r| r.pod).collect();
    assert_eq!(pods, ["crash-0", "failed-0", "init-0"]);
}

#[test]
fn exit_137_without_a_liveness_failure_says_what_kills() {
    let f = first(&crash("Error", 137));
    assert_eq!(
        f.detail,
        "exited with code 137 (Error), 5 restarts\nboom\n\
         exit 137: killed (SIGKILL) \u{2014} a failed liveness probe, the node out of memory, or a kill from inside"
    );
    // A signal 9 says the same.
    let mut i = crash("Error", 1);
    i.target.data["status"]["containerStatuses"][0]["lastState"]["terminated"]["signal"] = json!(9);
    assert!(first(&i).detail.contains("killed (SIGKILL)"), "{}", first(&i).detail);
    // OOMKilled has its own finding.
    assert!(!first(&crash("OOMKilled", 137)).detail.contains("SIGKILL"));
    // A run that is not restarted too.
    let f = first(&input(job_pod("etl-abc", 137, "Error")));
    assert!(f.detail.ends_with("a kill from inside"), "{}", f.detail);
}

#[test]
fn exit_143_says_stopped() {
    let f = first(&crash("Error", 143));
    assert_eq!(f.detail, "exited with code 143 (Error), 5 restarts\nboom\nexit 143: stopped (SIGTERM)");
}

#[test]
fn exit_137_with_its_liveness_probe_failing_is_one_finding() {
    let mut p = json_of(&crash("Error", 137));
    p["spec"]["containers"][0]["livenessProbe"] =
        json!({"exec": {"command": ["false"]}, "periodSeconds": 5, "failureThreshold": 2});
    let mut i = input(p);
    let mut e = warning("Unhealthy", "Liveness probe failed: ", Some(-30), Some(46));
    e["involvedObject"]["fieldPath"] = json!("spec.containers{web}");
    i.events = vec![event(e)];
    tail(&mut i, "web-1", "web", &["serving"]);
    let f = found(&i);
    assert_eq!(f.iter().map(|f| f.title.as_str()).collect::<Vec<_>>(), ["web: crash loop"], "{f:?}");
    assert_eq!(
        f[0].detail,
        "exited with code 137 (Error), 5 restarts\nboom\n\
         exit 137: killed by its liveness probe\nLiveness probe failed (no output)\n\
         checks: exec false every 5s, fails after 2\nlast output: serving"
    );

    // Another container's liveness failure is not merged.
    let mut i = crash("Error", 137);
    let mut e = warning("Unhealthy", "Liveness probe failed: ", Some(-30), Some(46));
    e["involvedObject"]["fieldPath"] = json!("spec.containers{other}");
    i.events = vec![event(e)];
    let f = found(&i);
    assert_eq!(f.len(), 2, "{f:?}");
    assert!(f[0].detail.contains("killed (SIGKILL)"), "{}", f[0].detail);
}

#[test]
fn headline_of_a_finished_pod_has_no_ready_count() {
    let mut p = pod_json(
        "etl-abc",
        json!({"phase": "Succeeded", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 0,
            "image": "x", "imageID": "", "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}}]}),
    );
    p["spec"]["nodeName"] = json!("worker2");
    assert_eq!(headline(&input(p)), "Pod/etl-abc is Completed on worker2");
    assert_eq!(headline(&input(job_pod("etl-abc", 3, "Error"))), "Pod/etl-abc is Error");
}

#[test]
fn a_liveness_kill_keeps_everything_the_probe_finding_said() {
    let mut p = json_of(&crash("Error", 137));
    p["spec"]["containers"][0]["livenessProbe"] = json!({"httpGet": {"path": "/healthz", "port": 8080}});
    p["spec"]["containers"][0]["ports"] = json!([{"containerPort": 3000, "name": "http"}]);
    let mut i = input(p);
    let mut e = warning(
        "Unhealthy",
        "Liveness probe failed: Get \"http://10.244.1.15:8080/healthz\": dial tcp 10.244.1.15:8080: connect: connection refused",
        Some(-30),
        Some(9),
    );
    e["involvedObject"]["fieldPath"] = json!("spec.containers{web}");
    i.events = vec![event(e)];
    let f = found(&i);
    assert_eq!(f.len(), 1, "{f:?}");
    assert_eq!(
        f[0].detail,
        "exited with code 137 (Error), 5 restarts\nboom\n\
         exit 137: killed by its liveness probe\n\
         Liveness probe failed: Get \"http://10.244.1.15:8080/healthz\": dial tcp 10.244.1.15:8080: connect: connection refused\n\
         checks: GET :8080/healthz every 10s, fails after 3\n\
         nothing accepts connections on 10.244.1.15:8080 \u{2014} the app may listen on another port, or only on localhost\n\
         container declares port 3000 (http)"
    );
}

// --- workloads whose pods can't be scheduled ----------------------------------

fn pending_pod(name: &str, claim: Option<&str>) -> Pod {
    let mut v = pod_json(
        name,
        json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False",
            "reason": "Unschedulable", "message": "0/1 nodes are available"}]}),
    );
    v["spec"]["nodeSelector"] = json!({"disk": "nvme"});
    v["spec"]["containers"][0]["resources"] = json!({"requests": {"cpu": "64"}});
    if let Some(c) = claim {
        v["spec"]["volumes"] = json!([{"name": "data", "persistentVolumeClaim": {"claimName": c}}]);
    }
    pod(v)
}

fn small_node() -> Node {
    serde_json::from_value(json!({"metadata": {"name": "n1", "labels": {"disk": "ssd"}},
        "status": {"allocatable": {"cpu": "4", "memory": "8Gi"}}}))
    .unwrap()
}

#[test]
fn a_workloads_unscheduled_pods_collapse_with_the_placement_lines_once() {
    let mut i = input(deploy(json!({"replicas": 4})));
    i.pods = (0..4).map(|n| pending_pod(&format!("web-{n}"), None)).collect();
    i.nodes = vec![small_node()];
    let f = found(&i);
    let scheduling: Vec<_> = f.iter().filter(|f| f.title.contains("can't be scheduled")).collect();
    assert_eq!(scheduling.len(), 1, "{f:?}");
    assert_eq!(scheduling[0].title, "can't be scheduled (4 pods)");
    let lines: Vec<&str> = scheduling[0].detail.lines().collect();
    assert_eq!(lines[0], "0/1 nodes are available");
    assert_eq!(lines.iter().filter(|l| l.starts_with("requests cpu 64")).count(), 1, "{lines:?}");
    assert_eq!(lines.iter().filter(|l| l.starts_with("nodeSelector")).count(), 1, "{lines:?}");
}

#[test]
fn a_workloads_scheduled_pod_gets_no_placement_lines() {
    let mut i = input(deploy(json!({"replicas": 2})));
    let mut running = pod_json("web-ok", json!({"phase": "Running"}));
    running["spec"]["nodeName"] = json!("n1");
    i.pods = vec![pod(running), pending_pod("web-1", None)];
    i.nodes = vec![small_node()];
    let f = found(&i);
    let s: Vec<_> = f.iter().filter(|f| f.title.contains("can't be scheduled")).collect();
    assert_eq!(s.len(), 1, "{f:?}");
    assert_eq!(s[0].title, "web-1: can't be scheduled");
    assert!(s[0].detail.contains("nodeSelector"), "{}", s[0].detail);
}

#[test]
fn a_workloads_unscheduled_pods_without_nodes_keep_the_schedulers_text() {
    let mut i = input(deploy(json!({"replicas": 3})));
    i.pods = (0..3).map(|n| pending_pod(&format!("web-{n}"), None)).collect();
    let f = found(&i);
    let s = f.iter().find(|f| f.title.contains("can't be scheduled")).unwrap();
    assert_eq!(s.detail, "0/1 nodes are available");
}

#[test]
fn a_statefulsets_unbound_claims_are_deduped_and_capped_at_three() {
    let mut i = input(deploy(json!({"replicas": 5})));
    i.pods = (0..5).map(|n| pending_pod(&format!("db-{n}"), Some(&format!("data-db-{n}")))).collect();
    i.claims = (0..5)
        .map(|n| (claim(&format!("data-db-{n}"), "Pending"), vec![]))
        .chain([(claim("data-db-0", "Pending"), vec![]), (claim("fine", "Bound"), vec![])])
        .collect();
    let f = found(&i);
    let titles: Vec<&str> = f.iter().filter(|f| f.group == Group::Volumes).map(|f| f.title.as_str()).collect();
    assert_eq!(
        titles,
        ["claim data-db-0 is Pending", "claim data-db-1 is Pending", "claim data-db-2 is Pending", "… and 2 more"]
    );
}

#[test]
fn two_or_three_unscheduled_pods_collapse_but_three_crash_loops_stay_separate() {
    for n in [2, 3] {
        let mut i = input(deploy(json!({"replicas": n})));
        i.pods = (0..n).map(|k| pending_pod(&format!("web-{k}"), None)).collect();
        i.nodes = vec![small_node()];
        let f = found(&i);
        let s: Vec<_> = f.iter().filter(|f| f.title.contains("can't be scheduled")).collect();
        assert_eq!(s.len(), 1, "{n} pods: {f:?}");
        assert_eq!(s[0].title, format!("can't be scheduled ({n} pods)"));
        assert_eq!(s[0].detail.matches("nodeSelector").count(), 1, "{}", s[0].detail);
        assert_eq!(s[0].evidence, pod_evidence("web-0"));
    }
    let mut i = input(deploy(json!({"replicas": 3})));
    i.pods = (0..3)
        .map(|k| {
            pod(pod_json(
                &format!("web-{k}"),
                json!({"phase": "Running", "containerStatuses": [{"name": "web", "ready": false, "restartCount": 5,
                    "image": "x", "imageID": "", "state": {"waiting": {"reason": "CrashLoopBackOff"}},
                    "lastState": {"terminated": {"exitCode": 1, "reason": "Error"}}}]}),
            ))
        })
        .collect();
    let f = found(&i);
    assert_eq!(f.iter().filter(|f| f.title.contains("crash")).count(), 3, "{f:?}");
}

fn managed_by_guestbook(self_heal: bool) -> crate::model::argo::managed::Managed {
    let apps = crate::model::registry::ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: "Application".into(),
        plural: "applications".into(),
        singular: "application".into(),
        short_names: vec![],
        namespaced: true,
        verbs: vec!["get".into(), "list".into(), "watch".into()],
    };
    crate::model::argo::managed::Managed {
        app: ObjectRef { kind: apps, namespace: Some("argocd".into()), name: "guestbook".into() },
        self_heal,
    }
}

#[test]
fn an_argo_managed_object_says_so_in_a_note_that_does_not_count() {
    let mut fine = deploy(json!({"replicas": 0}));
    fine["spec"]["replicas"] = json!(0);
    let mut i = input(fine);
    i.managed = Some(managed_by_guestbook(true));
    let f = explain(&i);
    let titles: Vec<&str> = f.iter().map(|f| f.title.as_str()).collect();
    let line = "managed by Argo CD app guestbook (self-heal on): changes made here are undone within seconds";
    assert_eq!(titles, ["No problems found", line]);
    let note = &f[1];
    assert!(!note.counts() && note.severity == Severity::Info);
    // Enter opens the app's resources.
    assert_eq!(
        note.evidence,
        Evidence::Object {
            kind: "applications".into(),
            namespace: Some("argocd".into()),
            name: "guestbook".into(),
            uid: None
        }
    );
}

#[test]
fn the_argo_note_stays_beside_what_is_found() {
    let mut i = input(deploy(json!({"replicas": 3, "unavailableReplicas": 2, "conditions": [
        {"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded", "message": "slow"}]})));
    i.managed = Some(managed_by_guestbook(false));
    let f = explain(&i);
    let line =
        "managed by Argo CD app guestbook (self-heal off): changes here make guestbook OutOfSync until the next sync";
    assert!(f.iter().any(|x| x.title == line), "{:?}", f.iter().map(|f| &f.title).collect::<Vec<_>>());
    assert!(f.iter().all(|x| x.title != "No problems found"));
    assert_eq!(f.iter().filter(|x| x.counts()).count(), f.iter().filter(|x| x.counts() && x.title != line).count());
}
