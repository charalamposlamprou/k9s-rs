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
    ExplainInput { target: obj(target), pods: vec![], children: vec![], events: vec![], now: NOW }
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
    assert!(f.title.contains("crash loop"), "{}", f.title);
    assert!(f.detail.contains("exit code 1"), "{}", f.detail);
    assert!(f.detail.contains("boom"), "{}", f.detail);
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

    // Three or fewer stay individual.
    i.pods = (0..3).map(unschedulable).collect();
    assert_eq!(explain(&i).len(), 3);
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
    assert_eq!(headline(&input(pvc(None))), "PersistentVolumeClaim/data");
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
        [format!("{}  BackOff", at(-30)), format!("{}  Failed", at(-120)),]
    );
    assert_eq!(ev[0].detail, "Back-off pulling image \"x\"");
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
    assert!(ev[0].title.ends_with("  ScalingReplicaSet") && !ev[0].title.contains("deployment/"), "{ev:?}");
    assert_eq!(ev[0].detail, "scaled up");
    assert!(ev[1].title.ends_with("  pod/web-1  BackOff"), "{ev:?}");
    assert_eq!(ev[1].detail, "pulling");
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
fn a_restart_older_than_ten_minutes_is_not_a_finding() {
    let old = pod_status::RECENT_RESTART;
    let f = found(&restarted("web-1", old, json!({"exitCode": 1, "reason": "Error"})));
    assert_eq!(f.iter().map(|f| f.title.as_str()).collect::<Vec<_>>(), ["No problems found"]);
    let just = found(&restarted("web-1", old - 1, json!({"exitCode": 1, "reason": "Error"})));
    assert!(just[0].title.contains("restarted"), "{just:?}");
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
