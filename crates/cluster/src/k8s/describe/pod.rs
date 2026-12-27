//! A pod's description: what it is and how its containers do, then its
//! conditions, volumes and events. A wide screen shows the second half
//! beside the first, from the `Conditions:` line on. The YAML has the rest.

use serde_json::Value;

use super::EventLine;
use super::parts::{
    containers, field, items, or_none, owners, pairs, table, tail, text, time, volumes,
};

pub fn describe(pod: &Value, events: &[EventLine], now: i64) -> String {
    let (meta, spec, status) = (&pod["metadata"], &pod["spec"], &pod["status"]);
    let mut out = Vec::new();
    top(&mut out, meta, spec, status);
    containers(&mut out, spec, status);
    out.push(String::new());
    out.push("Conditions:".into());
    let rows = items(&status["conditions"])
        .iter()
        .map(|c| vec![text(&c["type"]), text(&c["status"])])
        .collect();
    table(&mut out, &["Type", "Status"], rows);
    volumes(&mut out, spec);
    tail(&mut out, meta, events, now);
    out.join("\n")
}

fn top(out: &mut Vec<String>, meta: &Value, spec: &Value, status: &Value) {
    field(out, 0, "Name", text(&meta["name"]));
    field(out, 0, "Namespace", text(&meta["namespace"]));
    let node = [text(&spec["nodeName"]), text(&status["hostIP"])];
    let node = or_none(node.into_iter().filter(|s| !s.is_empty()).collect(), "/");
    field(out, 0, "Node", node);
    match time(&status["startTime"]) {
        t if t.is_empty() => field(out, 0, "Created", time(&meta["creationTimestamp"])),
        t => field(out, 0, "Start Time", t),
    }
    field(out, 0, "Labels", or_none(pairs(&meta["labels"]), ", "));
    let deleting = !meta["deletionTimestamp"].is_null();
    field(out, 0, "Status", if deleting { "Terminating".into() } else { text(&status["phase"]) });
    // Why the pod was evicted, or can't be scheduled.
    let unscheduled = items(&status["conditions"])
        .iter()
        .find(|c| c["type"] == "PodScheduled" && c["status"] == "False");
    let why = if status["reason"].is_null() { unscheduled.unwrap_or(status) } else { status };
    field(out, 0, "Reason", text(&why["reason"]));
    field(out, 0, "Message", text(&why["message"]));
    field(out, 0, "IP", text(&status["podIP"]));
    field(out, 0, "Controlled By", owners(meta));
    field(out, 0, "QoS Class", text(&status["qosClass"]));
    field(out, 0, "Service Account", text(&spec["serviceAccountName"]));
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_798_279_200;

    fn happened(kind: &str, reason: &str, ago: i64, count: i64, message: &str) -> EventLine {
        EventLine {
            kind: kind.into(),
            reason: reason.into(),
            first: Some(NOW - 6 * 3600),
            last: Some(NOW - ago),
            count,
            message: message.into(),
        }
    }

    #[test]
    fn a_crashing_pod() {
        let pod = json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {
                "name": "checkout-6b8f7c9d4-x7p3k", "namespace": "shop",
                "labels": {"app": "checkout", "pod-template-hash": "6b8f7c9d4"},
                "annotations": {"team": "payments",
                    "kubectl.kubernetes.io/last-applied-configuration": "{...}"},
                "ownerReferences": [{"kind": "ReplicaSet", "name": "checkout-6b8f7c9d4"}]
            },
            "spec": {
                "nodeName": "worker-1", "serviceAccountName": "checkout",
                "containers": [
                    {"name": "checkout", "image": "ghcr.io/acme/checkout:2.14.0",
                     "ports": [{"containerPort": 8080}],
                     "resources": {"requests": {"cpu": "250m", "memory": "256Mi"},
                                   "limits": {"memory": "512Mi"}},
                     "env": [{"name": "DB_HOST", "value": "db:5432"},
                             {"name": "MOTD", "value": "two\nConditions:"},
                             {"name": "STRIPE_KEY", "valueFrom":
                                {"secretKeyRef": {"name": "stripe", "key": "api-key"}}}],
                     "volumeMounts": [{"name": "config", "mountPath": "/etc/flags"},
                        {"name": "kube-api", "mountPath": "/var/run/secrets/kubernetes.io/serviceaccount"}]},
                    {"name": "envoy", "image": "envoyproxy/envoy:v1.33.2"}
                ],
                "volumes": [{"name": "config", "configMap": {"name": "checkout-flags"}},
                            {"name": "kube-api", "projected": {"sources": [{}, {}, {}]}}]
            },
            "status": {
                "phase": "Running", "podIP": "10.42.2.40", "hostIP": "10.0.14.7",
                "qosClass": "Burstable", "startTime": "2026-12-26T08:14:03Z",
                "conditions": [{"type": "Initialized", "status": "True"},
                               {"type": "Ready", "status": "False"}],
                "containerStatuses": [
                    {"name": "envoy", "ready": true, "restartCount": 0,
                     "state": {"running": {"startedAt": "2026-12-26T08:14:05Z"}}},
                    {"name": "checkout", "ready": false, "restartCount": 14,
                     "state": {"waiting": {"reason": "CrashLoopBackOff", "message": "back-off 5m0s"}},
                     "lastState": {"terminated": {"reason": "Error", "exitCode": 1}}}]
            }
        });
        let events = [
            happened("Normal", "Pulled", 420, 15, "Container image already present"),
            happened("Warning", "BackOff", 120, 58, "Back-off restarting failed container"),
        ];
        insta::assert_snapshot!(super::super::describe(&pod, &events, NOW, false));
    }

    #[test]
    fn a_pod_that_cannot_be_scheduled_says_why() {
        let pod = json!({
            "metadata": {"name": "payments", "creationTimestamp": "2026-12-26T08:14:03Z"},
            "spec": {"containers": [{"name": "app", "image": "app:1"}]},
            "status": {"phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "reason": "Unschedulable",
                "message": "0/1 nodes are available"}]}
        });
        let text = describe(&pod, &[], NOW);
        assert!(text.contains("\nReason:             Unschedulable\n"), "{text}");
        assert!(text.contains("\nMessage:            0/1 nodes are available\n"), "{text}");
        assert!(text.contains("\nNode:               <none>\n"), "{text}");
        assert!(text.contains("\nCreated:            Sat, 26 Dec 2026 08:14:03 +0000\n"), "{text}");
        assert!(text.ends_with("Volumes:\n  <none>\n\nEvents:\n  <none>"), "{text}");
    }
}
