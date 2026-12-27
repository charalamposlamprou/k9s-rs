//! What the descriptions share: fields, tables, containers, and the
//! conditions, volumes and events a wide screen shows beside the rest.

use k8s_openapi::jiff::Timestamp;
use model::health::{Health, condition_health};
use model::table::format_age;
use serde_json::Value;

use super::{EventLine, annotations, field_at, scalar, title};

/// Column where values start.
const VALUE_COLUMN: usize = 20;

/// `Key:   value` on one line; nothing without a value.
pub fn field(out: &mut Vec<String>, indent: usize, key: &str, value: String) {
    if !value.is_empty() {
        field_at(out, indent, key, &one_line(&value), VALUE_COLUMN);
    }
}

/// The metadata every description starts with.
pub fn head(out: &mut Vec<String>, meta: &Value) {
    field(out, 0, "Name", text(&meta["name"]));
    field(out, 0, "Namespace", text(&meta["namespace"]));
    field(out, 0, "Created", time(&meta["creationTimestamp"]));
    field(out, 0, "Labels", or_none(pairs(&meta["labels"]), ", "));
    field(out, 0, "Controlled By", owners(meta));
}

pub fn owners(meta: &Value) -> String {
    let owners = items(&meta["ownerReferences"]).iter();
    let owners = owners.map(|o| format!("{}/{}", text(&o["kind"]), text(&o["name"])));
    owners.collect::<Vec<_>>().join(", ")
}

/// The containers of a pod, or of a pod template (`status` null).
pub fn containers(out: &mut Vec<String>, spec: &Value, status: &Value) {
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
            container(out, c, state.unwrap_or(&Value::Null));
        }
    }
}

/// Conditions with their reason, and the message of those that are bad.
pub fn conditions(out: &mut Vec<String>, list: &Value) {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for c in items(list) {
        // Argo CD lists only what is wrong, without a status.
        let status = c["status"].as_str().unwrap_or("True").to_string();
        let kind = text(&c["type"]);
        let bad = condition_health(&kind, &status) != Health::Ok;
        let reason = c["reason"].as_str().filter(|r| !r.is_empty()).unwrap_or("-").to_string();
        let message = if bad { one_line(&text(&c["message"])) } else { String::new() };
        rows.push(vec![kind, status, reason, message]);
    }
    if rows.is_empty() {
        return;
    }
    out.push(String::new());
    out.push("Conditions:".into());
    let messages = rows.iter().any(|r| !r[3].is_empty());
    let header = ["Type", "Status", "Reason", if messages { "Message" } else { "" }];
    table(out, &header, rows);
}

pub fn volumes(out: &mut Vec<String>, spec: &Value) {
    out.push(String::new());
    out.push("Volumes:".into());
    let rows = items(&spec["volumes"])
        .iter()
        .map(|v| vec![format!("{}:", text(&v["name"])), volume(v)])
        .collect();
    table(out, &[], rows);
}

/// Events, the newest first so what is wrong now needs no scrolling, then
/// the annotations, which can be long.
pub fn tail(out: &mut Vec<String>, meta: &Value, events: &[EventLine], now: i64) {
    out.push(String::new());
    out.push("Events:".into());
    let rows = events.iter().rev().map(|e| event(e, now)).collect();
    table(out, &["Type", "Reason", "Age", "Message"], rows);
    let annotations = pairs(&annotations(&meta["annotations"]));
    if !annotations.is_empty() {
        out.push(String::new());
        out.push("Annotations:".into());
        out.extend(annotations.iter().map(|a| format!("  {}", one_line(a))));
    }
}

/// `key=value` of each entry.
pub fn pairs(map: &Value) -> Vec<String> {
    map.as_object().into_iter().flatten().map(|(k, v)| format!("{k}={}", scalar(v))).collect()
}

fn container(out: &mut Vec<String>, c: &Value, status: &Value) {
    out.push(format!("  {}:", text(&c["name"])));
    field(out, 2, "Image", text(&c["image"]));
    for (key, from) in [("State", "state"), ("Last State", "lastState")] {
        let Some((name, state)) = status[from].as_object().and_then(|m| m.iter().next()) else {
            continue;
        };
        field(out, 2, key, title(name));
        let reason = text(&state["reason"]);
        // The kubelet's back-off text says no more than the reason does.
        let message =
            if reason == "CrashLoopBackOff" { String::new() } else { text(&state["message"]) };
        field(out, 3, "Reason", reason);
        field(
            out,
            3,
            "Exit Code",
            state["exitCode"].as_i64().map_or(String::new(), |c| c.to_string()),
        );
        field(out, 3, "Message", message);
    }
    if let Some(ready) = status["ready"].as_bool() {
        field(out, 2, "Ready", if ready { "True" } else { "False" }.into());
        field(out, 2, "Restart Count", scalar(&status["restartCount"]));
    }
    let ports = items(&c["ports"]).iter().map(|p| {
        let protocol = p["protocol"].as_str().unwrap_or("TCP");
        format!("{}/{protocol}", scalar(&p["containerPort"]))
    });
    field(out, 2, "Ports", ports.collect::<Vec<_>>().join(", "));
    for (key, from) in [("Command", "command"), ("Args", "args")] {
        field(out, 2, key, items(&c[from]).iter().map(text).collect::<Vec<_>>().join(" "));
    }
    for (key, from) in [("Requests", "requests"), ("Limits", "limits")] {
        let amounts = c["resources"][from].as_object().into_iter().flatten();
        let amounts: Vec<String> = amounts.map(|(k, v)| format!("{k} {}", scalar(v))).collect();
        field(out, 2, key, amounts.join(", "));
    }
    let sources = items(&c["envFrom"]).iter().filter_map(|e| {
        [("secretRef", "secret"), ("configMapRef", "configmap")]
            .iter()
            .find_map(|(k, kind)| Some(format!("{kind} {}", e[*k]["name"].as_str()?)))
    });
    field(out, 2, "Env From", sources.collect::<Vec<_>>().join(", "));
    let mounts = items(&c["volumeMounts"])
        .iter()
        .map(|m| (text(&m["mountPath"]), text(&m["name"])))
        .filter(|(path, _)| path != "/var/run/secrets/kubernetes.io/serviceaccount")
        .map(|(path, name)| format!("{path} from {name}"));
    field(out, 2, "Mounts", mounts.collect::<Vec<_>>().join(", "));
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
pub fn table(out: &mut Vec<String>, header: &[&str], mut rows: Vec<Vec<String>>) {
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
pub fn time(t: &Value) -> String {
    let t = t.as_str().unwrap_or("");
    t.parse::<Timestamp>()
        .map_or_else(|_| t.to_string(), |t| t.strftime("%a, %d %b %Y %H:%M:%S +0000").to_string())
}

pub fn or_none(list: Vec<String>, separator: &str) -> String {
    if list.is_empty() { "<none>".into() } else { list.join(separator) }
}

/// Line breaks as spaces: a value never starts a line of its own.
pub fn one_line(s: &str) -> String {
    s.split(['\n', '\r']).map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join(" ")
}

pub fn items(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

pub fn text(v: &Value) -> String {
    v.as_str().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
