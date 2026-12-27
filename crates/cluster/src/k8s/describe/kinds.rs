//! The descriptions of the kinds with facts worth picking out; any other
//! object shows its status, then the rest of its fields.

use base64::Engine as _;
use serde_json::Value;

use super::parts::{
    conditions, containers, field, head, items, one_line, or_none, pairs, table, tail, text, time,
    volumes,
};
use super::{EventLine, base64_len, nested, scalar, title};

#[cfg(test)]
fn describe(object: &Value, events: &[EventLine], now: i64) -> String {
    describe_with(object, events, now, false)
}

/// `decode` shows a Secret's values instead of their sizes.
pub fn describe_with(object: &Value, events: &[EventLine], now: i64, decode: bool) -> String {
    let (meta, spec, status) = (&object["metadata"], &object["spec"], &object["status"]);
    let group = object["apiVersion"].as_str().and_then(|v| v.split_once('/')).map_or("", |v| v.0);
    let mut out = Vec::new();
    head(&mut out, meta);
    // The pod template of what runs pods.
    let mut template = None;
    match (group, text(&object["kind"]).as_str()) {
        ("apps", kind @ ("Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet"))
        | ("argoproj.io", kind @ "Rollout") => {
            workload(&mut out, kind, object);
            template = Some(&spec["template"]["spec"]);
        }
        ("batch", "Job") => {
            job(&mut out, spec, status);
            template = Some(&spec["template"]["spec"]);
        }
        ("batch", "CronJob") => {
            cron_job(&mut out, spec, status);
            template = Some(&spec["jobTemplate"]["spec"]["template"]["spec"]);
        }
        ("", "Service") => service(&mut out, spec, status),
        ("networking.k8s.io", "Ingress") => ingress(&mut out, spec, status),
        ("", "Node") => node(&mut out, meta, spec, status),
        ("", "PersistentVolumeClaim") => claim(&mut out, spec, status),
        ("", "ConfigMap") => config_map(&mut out, object),
        ("", "Secret") => secret(&mut out, object, decode),
        _ => other(&mut out, object),
    }
    // A Rollout can take its template from a Deployment.
    let template = template.filter(|t| t.is_object());
    if let Some(template) = template {
        containers(&mut out, template, &Value::Null);
    }
    conditions(&mut out, &status["conditions"]);
    if let Some(template) = template.filter(|t| !items(&t["volumes"]).is_empty()) {
        volumes(&mut out, template);
    }
    tail(&mut out, meta, events, now);
    out.join("\n")
}

fn workload(out: &mut Vec<String>, kind: &str, object: &Value) {
    let (spec, status) = (&object["spec"], &object["status"]);
    let count = |key: &str| status[key].as_i64().unwrap_or(0);
    let (want, ready, updated, available) = if kind == "DaemonSet" {
        let updated = count("updatedNumberScheduled");
        (count("desiredNumberScheduled"), count("numberReady"), Some(updated), "numberAvailable")
    } else {
        let updated = (kind != "ReplicaSet").then(|| count("updatedReplicas"));
        let want = spec["replicas"].as_i64().unwrap_or(1);
        (want, count("readyReplicas"), updated, "availableReplicas")
    };
    field(out, 0, "Status", text(&status["phase"]));
    field(out, 0, "Message", text(&status["message"]));
    let updated = updated.map_or(String::new(), |n| format!(", {n} updated"));
    let available = count(available);
    field(out, 0, "Replicas", format!("{ready}/{want} ready{updated}, {available} available"));
    if spec["paused"] == true {
        field(out, 0, "Paused", "True".into());
    }
    let revision = &object["metadata"]["annotations"]["deployment.kubernetes.io/revision"];
    field(out, 0, "Revision", text(revision));
    let strategy = if spec["strategy"].is_object() { "strategy" } else { "updateStrategy" };
    field(out, 0, "Strategy", self::strategy(&spec[strategy]));
    field(out, 0, "Selector", selector(&spec["selector"]));
    field(out, 0, "Service", text(&spec["serviceName"]));
    let reference = &spec["workloadRef"];
    if reference.is_object() {
        let template = format!("{}/{}", text(&reference["kind"]), text(&reference["name"]));
        field(out, 0, "Template From", template);
    }
    let claims = items(&spec["volumeClaimTemplates"]).iter().map(|c| {
        let size = text(&c["spec"]["resources"]["requests"]["storage"]);
        format!("{} {size}", text(&c["metadata"]["name"]))
    });
    field(out, 0, "Claims", claims.collect::<Vec<_>>().join(", "));
    pod_fields(out, &spec["template"]["spec"]);
}

fn pod_fields(out: &mut Vec<String>, pod: &Value) {
    field(out, 0, "Service Account", text(&pod["serviceAccountName"]));
    field(out, 0, "Node Selector", pairs(&pod["nodeSelector"]).join(", "));
}

/// `RollingUpdate, 25% max surge, 25% max unavailable`; a Rollout's `Canary`.
fn strategy(s: &Value) -> String {
    let Some(kind) = s["type"].as_str() else {
        let name = s.as_object().and_then(|m| m.keys().next());
        return name.map_or(String::new(), |k| title(k));
    };
    let mut out = kind.to_string();
    for (key, what) in [
        ("maxSurge", "max surge"),
        ("maxUnavailable", "max unavailable"),
        ("partition", "partition"),
    ] {
        let value = &s["rollingUpdate"][key];
        if !value.is_null() {
            out.push_str(&format!(", {} {what}", scalar(value)));
        }
    }
    out
}

/// `app=web, tier in (a, b)`.
fn selector(s: &Value) -> String {
    let mut all = pairs(&s["matchLabels"]);
    for e in items(&s["matchExpressions"]) {
        let values = items(&e["values"]).iter().map(text).collect::<Vec<_>>().join(", ");
        let key = text(&e["key"]);
        all.push(match e["operator"].as_str().unwrap_or("") {
            "Exists" => key,
            "DoesNotExist" => format!("!{key}"),
            "NotIn" => format!("{key} notin ({values})"),
            _ => format!("{key} in ({values})"),
        });
    }
    all.join(", ")
}

fn job(out: &mut Vec<String>, spec: &Value, status: &Value) {
    let count = |key: &str| status[key].as_i64().unwrap_or(0);
    let is = |kind: &str| {
        items(&status["conditions"]).iter().any(|c| c["type"] == kind && c["status"] == "True")
    };
    let state = match () {
        _ if is("Failed") => "Failed",
        _ if is("Complete") => "Complete",
        _ if spec["suspend"] == true => "Suspended",
        _ if count("active") > 0 => "Running",
        _ => "Pending",
    };
    field(out, 0, "Status", state.into());
    let want = spec["completions"].as_i64().unwrap_or(1);
    field(out, 0, "Completions", format!("{}/{want}", count("succeeded")));
    let pods = ["active", "succeeded", "failed"].map(|k| format!("{} {k}", count(k)));
    field(out, 0, "Pods", pods.join(", "));
    field(out, 0, "Parallelism", number(&spec["parallelism"]));
    field(out, 0, "Backoff Limit", number(&spec["backoffLimit"]));
    field(out, 0, "Started", time(&status["startTime"]));
    field(out, 0, "Finished", time(&status["completionTime"]));
    pod_fields(out, &spec["template"]["spec"]);
}

fn cron_job(out: &mut Vec<String>, spec: &Value, status: &Value) {
    field(out, 0, "Schedule", text(&spec["schedule"]));
    field(out, 0, "Time Zone", text(&spec["timeZone"]));
    field(out, 0, "Suspended", if spec["suspend"] == true { "Yes" } else { "No" }.into());
    field(out, 0, "Concurrency", text(&spec["concurrencyPolicy"]));
    let never = |t: String| if t.is_empty() { "<never>".into() } else { t };
    field(out, 0, "Last Run", never(time(&status["lastScheduleTime"])));
    field(out, 0, "Last Success", never(time(&status["lastSuccessfulTime"])));
    let active = items(&status["active"]).iter().map(|j| text(&j["name"])).collect();
    field(out, 0, "Active Jobs", or_none(active, ", "));
    let job = &spec["jobTemplate"]["spec"];
    field(out, 0, "Backoff Limit", number(&job["backoffLimit"]));
    pod_fields(out, &job["template"]["spec"]);
}

fn service(out: &mut Vec<String>, spec: &Value, status: &Value) {
    field(out, 0, "Type", text(&spec["type"]));
    field(out, 0, "Selector", or_none(pairs(&spec["selector"]), ", "));
    field(out, 0, "Cluster IP", strings(&spec["clusterIPs"]).join(", "));
    field(out, 0, "External Name", text(&spec["externalName"]));
    field(out, 0, "External IP", strings(&spec["externalIPs"]).join(", "));
    field(out, 0, "Load Balancer", balancer(status));
    if spec["sessionAffinity"] != "None" {
        field(out, 0, "Session Affinity", text(&spec["sessionAffinity"]));
    }
    let ports = items(&spec["ports"]);
    if ports.is_empty() {
        return;
    }
    section(out, "Ports");
    for p in ports {
        let name = p["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("port");
        let protocol = p["protocol"].as_str().unwrap_or("TCP");
        let target = match &p["targetPort"] {
            Value::Null => scalar(&p["port"]),
            target => scalar(target),
        };
        let mut line = format!("{}/{protocol} to {target}", scalar(&p["port"]));
        if let Some(node) = p["nodePort"].as_i64() {
            line.push_str(&format!(", on nodes {node}"));
        }
        field(out, 1, name, line);
    }
}

fn balancer(status: &Value) -> String {
    let at = |i: &Value| i["hostname"].as_str().or(i["ip"].as_str()).unwrap_or("").to_string();
    items(&status["loadBalancer"]["ingress"]).iter().map(at).collect::<Vec<_>>().join(", ")
}

fn ingress(out: &mut Vec<String>, spec: &Value, status: &Value) {
    let backend = |b: &Value| {
        let service = &b["service"];
        let port = [&service["port"]["name"], &service["port"]["number"]];
        match port.iter().find(|p| !p.is_null()) {
            Some(port) => format!("{}:{}", text(&service["name"]), scalar(port)),
            None => format!("{}/{}", text(&b["resource"]["kind"]), text(&b["resource"]["name"])),
        }
    };
    field(out, 0, "Class", text(&spec["ingressClassName"]));
    field(out, 0, "Address", balancer(status));
    if spec["defaultBackend"].is_object() {
        field(out, 0, "Default Backend", backend(&spec["defaultBackend"]));
    }
    let tls = items(&spec["tls"])
        .iter()
        .map(|t| format!("{} for {}", text(&t["secretName"]), or_none(strings(&t["hosts"]), ", ")));
    field(out, 0, "TLS", tls.collect::<Vec<_>>().join("; "));
    if !items(&spec["rules"]).is_empty() {
        section(out, "Rules");
    }
    for rule in items(&spec["rules"]) {
        out.push(format!("  {}:", rule["host"].as_str().unwrap_or("*")));
        for p in items(&rule["http"]["paths"]) {
            let path = p["path"].as_str().unwrap_or("/");
            field(out, 2, path, backend(&p["backend"]));
        }
    }
}

fn node(out: &mut Vec<String>, meta: &Value, spec: &Value, status: &Value) {
    let ready =
        items(&status["conditions"]).iter().any(|c| c["type"] == "Ready" && c["status"] == "True");
    let cordoned = if spec["unschedulable"] == true { ",SchedulingDisabled" } else { "" };
    field(out, 0, "Status", format!("{}{cordoned}", if ready { "Ready" } else { "NotReady" }));
    let labels = meta["labels"].as_object().into_iter().flatten();
    let roles = labels.filter_map(|(k, _)| k.strip_prefix("node-role.kubernetes.io/"));
    field(out, 0, "Roles", or_none(roles.map(String::from).collect(), ", "));
    let taints = items(&spec["taints"]).iter().map(|t| {
        let value = t["value"].as_str().map_or(String::new(), |v| format!("={v}"));
        format!("{}{value}:{}", text(&t["key"]), text(&t["effect"]))
    });
    field(out, 0, "Taints", or_none(taints.collect(), ", "));
    for a in items(&status["addresses"]) {
        field(out, 0, &title(&text(&a["type"])), text(&a["address"]));
    }
    let info = &status["nodeInfo"];
    for (key, from) in [
        ("Kubelet", "kubeletVersion"),
        ("Runtime", "containerRuntimeVersion"),
        ("OS", "osImage"),
        ("Kernel", "kernelVersion"),
        ("Architecture", "architecture"),
    ] {
        field(out, 0, key, text(&info[from]));
    }
    field(out, 0, "Pod CIDR", strings(&spec["podCIDRs"]).join(", "));
    field(out, 0, "Provider ID", text(&spec["providerID"]));
    section(out, "Resources");
    let capacity = status["capacity"].as_object().into_iter().flatten();
    let rows = capacity
        .map(|(key, c)| {
            let free = amount(&scalar(&status["allocatable"][key]));
            vec![key.clone(), amount(&scalar(c)), free]
        })
        // Huge pages nobody set up.
        .filter(|row| row[1] != "0")
        .collect();
    table(out, &["Name", "Capacity", "Allocatable"], rows);
}

/// `11977488Ki` as `11.4Gi`; anything else as it is.
fn amount(s: &str) -> String {
    let Some(ki) = s.strip_suffix("Ki").and_then(|n| n.parse::<f64>().ok()) else {
        return s.to_string();
    };
    match ki {
        _ if ki >= 1048576.0 => format!("{:.1}Gi", ki / 1048576.0),
        _ if ki >= 1024.0 => format!("{:.1}Mi", ki / 1024.0),
        _ => s.to_string(),
    }
}

fn claim(out: &mut Vec<String>, spec: &Value, status: &Value) {
    field(out, 0, "Status", text(&status["phase"]));
    field(out, 0, "Volume", text(&spec["volumeName"]));
    field(out, 0, "Storage Class", text(&spec["storageClassName"]));
    field(out, 0, "Requested", text(&spec["resources"]["requests"]["storage"]));
    field(out, 0, "Capacity", text(&status["capacity"]["storage"]));
    field(out, 0, "Access Modes", strings(&spec["accessModes"]).join(", "));
    field(out, 0, "Volume Mode", text(&spec["volumeMode"]));
}

/// A one-line value beside its key, a longer one under it.
fn data_value(out: &mut Vec<String>, key: &str, value: &str) {
    if value.trim_end().lines().count() > 1 {
        out.push(format!("  {key}:"));
        out.extend(value.trim_end().lines().map(|l| format!("    {}", l.replace('\t', "    "))));
    } else {
        out.push(format!("  {key}:  {}", one_line(value)).trim_end().to_string());
    }
}

fn config_map(out: &mut Vec<String>, object: &Value) {
    if object["immutable"] == true {
        field(out, 0, "Immutable", "Yes".into());
    }
    section(out, "Data");
    let (data, binary) = (object["data"].as_object(), object["binaryData"].as_object());
    if data.is_none_or(|d| d.is_empty()) && binary.is_none_or(|d| d.is_empty()) {
        out.push("  <none>".into());
    }
    for (key, value) in data.into_iter().flatten() {
        data_value(out, key, value.as_str().unwrap_or(""));
    }
    for (key, value) in binary.into_iter().flatten() {
        out.push(format!("  {key}:  {} bytes", value.as_str().map_or(0, base64_len)));
    }
}

/// The size of each value, or the values when asked.
fn secret(out: &mut Vec<String>, object: &Value, decode: bool) {
    field(out, 0, "Type", text(&object["type"]));
    section(out, "Data");
    match object["data"].as_object().filter(|d| !d.is_empty()) {
        Some(data) => {
            for (key, value) in data {
                let value = value.as_str().unwrap_or("");
                let size = base64_len(value);
                if !decode {
                    out.push(format!("  {key}:  {size} bytes"));
                    continue;
                }
                let bytes = base64::engine::general_purpose::STANDARD.decode(value);
                match bytes.ok().and_then(|b| String::from_utf8(b).ok()) {
                    Some(text) => data_value(out, key, &text),
                    None => out.push(format!("  {key}:  {size} bytes, not text")),
                }
            }
        }
        None => out.push("  <none>".into()),
    }
}

/// The status first, then every other field.
fn other(out: &mut Vec<String>, object: &Value) {
    let mut status = object["status"].clone();
    if let Some(m) = status.as_object_mut() {
        m.remove("conditions");
    }
    let mut rest = object.clone();
    if let Some(m) = rest.as_object_mut() {
        for key in ["apiVersion", "kind", "metadata", "status"] {
            m.remove(key);
        }
    }
    let fields = || {
        let rest = rest.as_object().into_iter().flatten().map(|(k, v)| (k.as_str(), v));
        std::iter::once(("status", &status)).chain(rest)
    };
    let nests = |v: &Value| match v {
        Value::Array(items) => items.iter().any(Value::is_object),
        other => other.is_object(),
    };
    for (key, value) in fields().filter(|(_, v)| !v.is_null() && !nests(v)) {
        let value = match value.as_array() {
            Some(items) => or_none(items.iter().map(scalar).collect(), ", "),
            None => scalar(value),
        };
        field(out, 0, &title(key), value);
    }
    for (key, value) in fields().filter(|(_, v)| nests(v)) {
        match value {
            Value::Object(m) if m.is_empty() => {}
            Value::Object(_) => {
                section(out, &title(key));
                nested(out, 1, value);
            }
            _ => {
                out.push(String::new());
                nested(out, 0, &serde_json::json!({ key: value }));
            }
        }
    }
}

fn section(out: &mut Vec<String>, heading: &str) {
    out.push(String::new());
    out.push(format!("{heading}:"));
}

fn strings(v: &Value) -> Vec<String> {
    items(v).iter().map(text).collect()
}

fn number(v: &Value) -> String {
    v.as_i64().map_or(String::new(), |n| n.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn template() -> Value {
        json!({"spec": {"containers": [{"name": "web", "image": "nginx:1.27",
            "resources": {"requests": {"cpu": "100m"}}}],
            "volumes": [{"name": "tls", "secret": {"secretName": "web-tls"}}]}})
    }

    #[test]
    fn a_deployment_that_is_stuck() {
        let o = json!({
            "apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop",
                "creationTimestamp": "2026-12-27T06:02:04Z", "labels": {"app": "web"},
                "annotations": {"deployment.kubernetes.io/revision": "3"}},
            "spec": {"replicas": 2, "selector": {"matchLabels": {"app": "web"}},
                "strategy": {"type": "RollingUpdate",
                    "rollingUpdate": {"maxSurge": "25%", "maxUnavailable": 1}},
                "template": template()},
            "status": {"readyReplicas": 1, "updatedReplicas": 1, "availableReplicas": 1,
                "conditions": [
                    {"type": "Available", "status": "True", "reason": "MinimumReplicasAvailable",
                     "message": "Deployment has minimum availability."},
                    {"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded",
                     "message": "ReplicaSet \"web-1\" has timed out progressing."}]}
        });
        insta::assert_snapshot!(describe(&o, &[], 0));
    }

    #[test]
    fn a_service_and_an_ingress() {
        let service = json!({
            "apiVersion": "v1", "kind": "Service",
            "metadata": {"name": "web", "namespace": "shop"},
            "spec": {"type": "LoadBalancer", "clusterIPs": ["10.96.1.2"], "selector": {"app": "web"},
                "sessionAffinity": "None",
                "ports": [{"name": "http", "port": 80, "targetPort": "web", "nodePort": 30080},
                          {"port": 53, "protocol": "UDP"}]},
            "status": {"loadBalancer": {"ingress": [{"hostname": "lb.example.com"}]}}
        });
        let ingress = json!({
            "apiVersion": "networking.k8s.io/v1", "kind": "Ingress",
            "metadata": {"name": "web", "namespace": "shop"},
            "spec": {"ingressClassName": "nginx",
                "tls": [{"secretName": "web-tls", "hosts": ["shop.example.com"]}],
                "rules": [{"host": "shop.example.com", "http": {"paths": [
                    {"path": "/", "backend": {"service": {"name": "web", "port": {"number": 80}}}},
                    {"path": "/api", "backend": {"service": {"name": "api", "port": {"name": "http"}}}}
                ]}}]}
        });
        let both = format!("{}\n\n{}", describe(&service, &[], 0), describe(&ingress, &[], 0));
        insta::assert_snapshot!(both);
    }

    #[test]
    fn a_cordoned_node_under_pressure() {
        let o = json!({
            "apiVersion": "v1", "kind": "Node",
            "metadata": {"name": "worker-1", "labels": {"node-role.kubernetes.io/worker": ""}},
            "spec": {"unschedulable": true, "podCIDRs": ["10.244.0.0/24"],
                "taints": [{"key": "node.kubernetes.io/unschedulable", "effect": "NoSchedule"},
                           {"key": "gpu", "value": "true", "effect": "NoExecute"}]},
            "status": {
                "addresses": [{"type": "InternalIP", "address": "172.18.0.2"}],
                "capacity": {"cpu": "8", "memory": "11977488Ki", "hugepages-2Mi": "0"},
                "allocatable": {"cpu": "7", "memory": "10977488Ki", "hugepages-2Mi": "0"},
                "nodeInfo": {"kubeletVersion": "v1.33.1", "osImage": "Debian 12"},
                "conditions": [
                    {"type": "MemoryPressure", "status": "True", "reason": "KubeletHasInsufficientMemory",
                     "message": "kubelet has insufficient memory available"},
                    {"type": "DiskPressure", "status": "False", "reason": "KubeletHasNoDiskPressure",
                     "message": "kubelet has no disk pressure"},
                    {"type": "Ready", "status": "True", "reason": "KubeletReady", "message": "ok"}]}
        });
        insta::assert_snapshot!(describe(&o, &[], 0));
    }

    #[test]
    fn jobs_and_cron_jobs() {
        let job = json!({
            "apiVersion": "batch/v1", "kind": "Job", "metadata": {"name": "migrate"},
            "spec": {"completions": 1, "parallelism": 1, "backoffLimit": 6, "template": template()},
            "status": {"failed": 7, "startTime": "2026-12-27T06:02:05Z", "conditions": [
                {"type": "Failed", "status": "True", "reason": "BackoffLimitExceeded",
                 "message": "Job has reached the specified backoff limit"}]}
        });
        let cron = json!({
            "apiVersion": "batch/v1", "kind": "CronJob", "metadata": {"name": "nightly"},
            "spec": {"schedule": "0 3 * * *", "suspend": true, "concurrencyPolicy": "Forbid",
                "jobTemplate": {"spec": {"template": template()}}},
            "status": {}
        });
        let both = format!("{}\n\n{}", describe(&job, &[], 0), describe(&cron, &[], 0));
        insta::assert_snapshot!(both);
    }

    #[test]
    fn a_config_map_keeps_its_lines() {
        let o = json!({
            "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "flags"},
            "data": {"LEVEL": "info", "app.yaml": "a: 1\nEvents:\n  b: 2\n"},
            "binaryData": {"logo": "bm90LWEtcmVhbC1wYXNzd29yZA=="}
        });
        let text = describe(&o, &[], 0);
        let want = "\nData:\n  LEVEL:  info\n  app.yaml:\n    a: 1\n    Events:\n      b: 2\n  logo:  19 bytes\n";
        assert!(text.contains(want), "{text}");
    }

    #[test]
    fn other_kinds_show_every_field_the_status_first() {
        let o = json!({
            "apiVersion": "example.com/v1", "kind": "Widget",
            "metadata": {"name": "w", "namespace": "shop"},
            "spec": {"size": 3, "parts": [{"name": "a", "kind": "x"}]},
            "status": {"phase": "Ready", "conditions": [
                {"type": "Synced", "status": "True", "reason": "Done"}]},
            "provisioner": "example.com/disk",
            "rules": [{"apiGroups": ["", "apps"], "verbs": ["get", "list"], "resources": ["pods"]}]
        });
        insta::assert_snapshot!(describe(&o, &[], 0));
    }
}
