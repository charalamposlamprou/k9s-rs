//! A pod's description: what it is and how its containers do, then its
//! conditions, volumes and events. A wide screen shows the second half
//! beside the first, from the `Conditions:` line on. The YAML has the rest.

use k8s_openapi::jiff::Timestamp;
use serde_json::Value;

use super::{EventLine, annotations, field_at, scalar, title};
use model::table::format_age;

/// Column where values start.
const VALUE_COLUMN: usize = 20;

pub fn describe(pod: &Value, events: &[EventLine], now: i64) -> String {
    let (meta, spec, status) = (&pod["metadata"], &pod["spec"], &pod["status"]);
    let mut out = Vec::new();
    top(&mut out, meta, spec, status);
    for (list, statuses, heading) in [
        ("initContainers", "initContainerStatuses", "Init Containers"),
        ("containers", "containerStatuses", "Containers"),
        ("ephemeralContainers", "ephemeralContainerStatuses", "Ephemeral Containers"),
    ] {
        let containers = items(&spec[list]);
        if containers.is_empty() {
            continue;
        }
        out.push(String::new());
        out.push(format!("{heading}:"));
        for c in containers {
            let state = items(&status[statuses]).iter().find(|s| s["name"] == c["name"]);
            container(&mut out, c, state.unwrap_or(&Value::Null));
        }
    }

    out.push(String::new());
    out.push("Conditions:".into());
    let rows = items(&status["conditions"])
        .iter()
        .map(|c| vec![text(&c["type"]), text(&c["status"])])
        .collect();
    table(&mut out, &["Type", "Status"], rows);
    out.push(String::new());
    out.push("Volumes:".into());
    let rows = items(&spec["volumes"])
        .iter()
        .map(|v| vec![format!("{}:", text(&v["name"])), volume(v)])
        .collect();
    table(&mut out, &[], rows);
    out.push(String::new());
    out.push("Events:".into());
    // The newest first, so what is wrong now needs no scrolling.
    let rows = events.iter().rev().map(|e| event(e, now)).collect();
    table(&mut out, &["Type", "Reason", "Age", "Message"], rows);
    let annotations = annotations(&meta["annotations"]);
    if let Some(map) = annotations.as_object().filter(|m| !m.is_empty()) {
        out.push(String::new());
        out.push("Annotations:".into());
        out.extend(map.iter().map(|(k, v)| format!("  {k}={}", one_line(&scalar(v)))));
    }
    out.join("\n")
}

fn top(out: &mut Vec<String>, meta: &Value, spec: &Value, status: &Value) {
    let mut field = |key: &str, value: String| {
        if !value.is_empty() {
            field_at(out, 0, key, &one_line(&value), VALUE_COLUMN);
        }
    };
    field("Name", text(&meta["name"]));
    field("Namespace", text(&meta["namespace"]));
    let node = [text(&spec["nodeName"]), text(&status["hostIP"])];
    field("Node", or_none(node.iter().filter(|s| !s.is_empty()).cloned().collect(), "/"));
    match status["startTime"].as_str() {
        Some(t) => field("Start Time", time(t)),
        None => field("Created", time(meta["creationTimestamp"].as_str().unwrap_or(""))),
    }
    let labels = meta["labels"].as_object().into_iter().flatten();
    field("Labels", or_none(labels.map(|(k, v)| format!("{k}={}", scalar(v))).collect(), ", "));
    let deleting = !meta["deletionTimestamp"].is_null();
    field("Status", if deleting { "Terminating".into() } else { text(&status["phase"]) });
    // Why the pod was evicted, or can't be scheduled.
    let unscheduled = items(&status["conditions"])
        .iter()
        .find(|c| c["type"] == "PodScheduled" && c["status"] == "False");
    let why = if status["reason"].is_null() { unscheduled.unwrap_or(status) } else { status };
    field("Reason", text(&why["reason"]));
    field("Message", text(&why["message"]));
    field("IP", text(&status["podIP"]));
    let owners = items(&meta["ownerReferences"]).iter();
    let owners: Vec<String> =
        owners.map(|o| format!("{}/{}", text(&o["kind"]), text(&o["name"]))).collect();
    field("Controlled By", owners.join(", "));
    field("QoS Class", text(&status["qosClass"]));
    field("Service Account", text(&spec["serviceAccountName"]));
}

fn container(out: &mut Vec<String>, c: &Value, status: &Value) {
    out.push(format!("  {}:", text(&c["name"])));
    let mut field = |indent: usize, key: &str, value: String| {
        if !value.is_empty() {
            field_at(out, indent, key, &one_line(&value), VALUE_COLUMN);
        }
    };
    field(2, "Image", text(&c["image"]));
    for (key, from) in [("State", "state"), ("Last State", "lastState")] {
        let Some((name, state)) = status[from].as_object().and_then(|m| m.iter().next()) else {
            continue;
        };
        field(2, key, title(name));
        let reason = text(&state["reason"]);
        // The kubelet's back-off text says no more than the reason does.
        let message =
            if reason == "CrashLoopBackOff" { String::new() } else { text(&state["message"]) };
        field(3, "Reason", reason);
        field(3, "Exit Code", state["exitCode"].as_i64().map_or(String::new(), |c| c.to_string()));
        field(3, "Message", message);
    }
    if let Some(ready) = status["ready"].as_bool() {
        field(2, "Ready", if ready { "True" } else { "False" }.into());
        field(2, "Restart Count", scalar(&status["restartCount"]));
    }
    let ports = items(&c["ports"]).iter().map(|p| {
        let protocol = p["protocol"].as_str().unwrap_or("TCP");
        format!("{}/{protocol}", scalar(&p["containerPort"]))
    });
    field(2, "Ports", ports.collect::<Vec<_>>().join(", "));
    for (key, from) in [("Command", "command"), ("Args", "args")] {
        field(2, key, items(&c[from]).iter().map(text).collect::<Vec<_>>().join(" "));
    }
    for (key, from) in [("Requests", "requests"), ("Limits", "limits")] {
        let amounts = c["resources"][from].as_object().into_iter().flatten();
        let amounts: Vec<String> = amounts.map(|(k, v)| format!("{k} {}", scalar(v))).collect();
        field(2, key, amounts.join(", "));
    }
    let sources = items(&c["envFrom"]).iter().filter_map(|e| {
        [("secretRef", "secret"), ("configMapRef", "configmap")]
            .iter()
            .find_map(|(k, kind)| Some(format!("{kind} {}", e[*k]["name"].as_str()?)))
    });
    field(2, "Env From", sources.collect::<Vec<_>>().join(", "));
    let mounts = items(&c["volumeMounts"])
        .iter()
        .map(|m| (text(&m["mountPath"]), text(&m["name"])))
        .filter(|(path, _)| path != "/var/run/secrets/kubernetes.io/serviceaccount")
        .map(|(path, name)| format!("{path} from {name}"));
    field(2, "Mounts", mounts.collect::<Vec<_>>().join(", "));
    for (i, e) in items(&c["env"]).iter().enumerate() {
        let line = format!("{}={}", text(&e["name"]), one_line(&env_value(e)));
        match i {
            0 => field_at(out, 2, "Env", &line, VALUE_COLUMN),
            _ => out.push(format!("{}{line}", " ".repeat(VALUE_COLUMN))),
        }
    }
}

/// A plain value, or where it comes from: `<secret stripe/api-key>`. What a
/// Secret holds is never read.
fn env_value(e: &Value) -> String {
    let from = &e["valueFrom"];
    for (key, kind) in [("secretKeyRef", "secret"), ("configMapKeyRef", "configmap")] {
        if from[key].is_object() {
            return format!("<{kind} {}/{}>", text(&from[key]["name"]), text(&from[key]["key"]));
        }
    }
    if let Some(path) = from["fieldRef"]["fieldPath"].as_str() {
        return format!("<field {path}>");
    }
    if let Some(resource) = from["resourceFieldRef"]["resource"].as_str() {
        return format!("<resource {resource}>");
    }
    if from.is_object() { "<reference>".into() } else { text(&e["value"]) }
}

/// `ConfigMap checkout-flags`, `Projected (3 sources)`.
fn volume(v: &Value) -> String {
    let source = v.as_object().and_then(|m| m.iter().find(|(k, _)| *k != "name"));
    let Some((kind, s)) = source else { return "EmptyDir".into() };
    let named = |kind: &str, field: &str| format!("{kind} {}", text(&s[field])).trim_end().into();
    match kind.as_str() {
        "configMap" => named("ConfigMap", "name"),
        "secret" => named("Secret", "secretName"),
        "persistentVolumeClaim" => named("Claim", "claimName"),
        "hostPath" => named("HostPath", "path"),
        "csi" => named("CSI", "driver"),
        "emptyDir" => named("EmptyDir", "medium"),
        "projected" => {
            let n = items(&s["sources"]).len();
            format!("Projected ({n} source{})", if n == 1 { "" } else { "s" })
        }
        other => title(other),
    }
}

/// `2m (x58 over 6h)`: when it last happened, how often and since when.
fn event(e: &EventLine, now: i64) -> Vec<String> {
    let mut age = e.last.map_or_else(|| "<unknown>".into(), |t| format_age(now - t));
    if e.count > 1 {
        let over = e.first.map_or(String::new(), |t| format!(" over {}", format_age(now - t)));
        age = format!("{age} (x{}{over})", e.count);
    }
    vec![e.kind.clone(), e.reason.clone(), age, one_line(&e.message)]
}

/// Rows at one indent, every column but the last padded; `<none>` without
/// rows.
fn table(out: &mut Vec<String>, header: &[&str], mut rows: Vec<Vec<String>>) {
    if rows.is_empty() {
        out.push("  <none>".into());
        return;
    }
    if !header.is_empty() {
        rows.insert(0, header.iter().map(|h| h.to_string()).collect());
    }
    let last = rows[0].len() - 1;
    let widths: Vec<usize> =
        (0..last).map(|i| rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0)).collect();
    for row in &rows {
        let mut line = String::from("  ");
        for (cell, w) in row.iter().zip(&widths) {
            line.push_str(&format!("{cell:w$}  "));
        }
        line.push_str(&row[last]);
        out.push(line.trim_end().to_string());
    }
}

/// `Sat, 26 Dec 2026 08:14:03 +0000`.
fn time(t: &str) -> String {
    t.parse::<Timestamp>()
        .map_or_else(|_| t.to_string(), |t| t.strftime("%a, %d %b %Y %H:%M:%S +0000").to_string())
}

fn or_none(list: Vec<String>, separator: &str) -> String {
    if list.is_empty() { "<none>".into() } else { list.join(separator) }
}

/// Line breaks as spaces: a value never starts a line of its own.
fn one_line(s: &str) -> String {
    s.split(['\n', '\r']).map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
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
        insta::assert_snapshot!(super::super::describe(&pod, &events, NOW));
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

    #[test]
    fn volumes_say_what_backs_them() {
        let is = |v: Value, want: &str| assert_eq!(volume(&v), want);
        is(json!({"name": "a", "secret": {"secretName": "tls"}}), "Secret tls");
        is(json!({"name": "a", "persistentVolumeClaim": {"claimName": "data"}}), "Claim data");
        is(json!({"name": "a", "emptyDir": {}}), "EmptyDir");
        is(json!({"name": "a", "emptyDir": {"medium": "Memory"}}), "EmptyDir Memory");
        is(json!({"name": "a", "projected": {"sources": [{}]}}), "Projected (1 source)");
        is(json!({"name": "a", "downwardAPI": {}}), "Downward API");
    }
}
