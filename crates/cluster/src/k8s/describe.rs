//! A kubectl-style description of any object, built from its JSON: the
//! metadata first, then spec and status as indented key/value pairs, then
//! the object's events. Secret values are never shown, only their sizes. Pods
//! have a layout of their own.

mod pod;

use serde_json::Value;

use model::table::format_age;

/// Column where top-level values start.
const VALUE_COLUMN: usize = 16;

/// One event about the object, already reduced to what is shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EventLine {
    pub kind: String,
    pub reason: String,
    /// Unix seconds of the first occurrence.
    pub first: Option<i64>,
    /// Unix seconds of the last occurrence.
    pub last: Option<i64>,
    pub count: i64,
    pub message: String,
}

pub fn describe(object: &Value, events: &[EventLine], now: i64) -> String {
    let kind = object["kind"].as_str().unwrap_or("");
    if kind == "Pod" && object["apiVersion"] == "v1" {
        return pod::describe(object, events, now);
    }
    let mut out = Vec::new();
    let meta = &object["metadata"];
    field(&mut out, 0, "Name", meta["name"].as_str().unwrap_or(""));
    if let Some(ns) = meta["namespace"].as_str() {
        field(&mut out, 0, "Namespace", ns);
    }
    map_field(&mut out, "Labels", &meta["labels"]);
    map_field(&mut out, "Annotations", &annotations(&meta["annotations"]));
    if let Some(created) = meta["creationTimestamp"].as_str() {
        field(&mut out, 0, "Created", created);
    }
    if let Some(owners) = meta["ownerReferences"].as_array() {
        let list: Vec<String> = owners
            .iter()
            .map(|o| {
                format!("{}/{}", o["kind"].as_str().unwrap_or(""), o["name"].as_str().unwrap_or(""))
            })
            .collect();
        field(&mut out, 0, "Controlled By", &list.join(", "));
    }

    if kind == "Secret" {
        field(&mut out, 0, "Type", object["type"].as_str().unwrap_or(""));
        out.push(String::new());
        out.push("Data".to_string());
        out.push("====".to_string());
        let data = object["data"].as_object();
        match data {
            Some(data) if !data.is_empty() => {
                for (key, value) in data {
                    let size = value.as_str().map_or(0, base64_len);
                    out.push(format!("{key}:  {size} bytes"));
                }
            }
            _ => out.push("<none>".to_string()),
        }
    } else {
        for section in ["spec", "data", "status"] {
            let value = &object[section];
            if value.is_null() {
                continue;
            }
            out.push(format!("{}:", title(section)));
            nested(&mut out, 1, value);
        }
    }

    out.push(String::new());
    if events.is_empty() {
        field(&mut out, 0, "Events", "<none>");
    } else {
        out.push("Events:".to_string());
        let rows: Vec<[String; 4]> = events
            .iter()
            .map(|e| {
                let age = e.last.map_or_else(|| "<unknown>".into(), |t| format_age(now - t));
                let age = if e.count > 1 { format!("{age} (x{})", e.count) } else { age };
                [e.kind.clone(), e.reason.clone(), age, e.message.trim().to_string()]
            })
            .collect();
        let header = ["Type", "Reason", "Age", "Message"].map(String::from);
        let widths: Vec<usize> = (0..3)
            .map(|i| rows.iter().chain([&header]).map(|r| r[i].chars().count()).max().unwrap_or(0))
            .collect();
        for r in std::iter::once(&header).chain(&rows) {
            out.push(format!(
                "  {:w0$}  {:w1$}  {:w2$}  {}",
                r[0],
                r[1],
                r[2],
                r[3],
                w0 = widths[0],
                w1 = widths[1],
                w2 = widths[2]
            ));
        }
    }
    out.join("\n")
}

/// A top-level `key:` with its value at the value column.
fn field(out: &mut Vec<String>, indent: usize, key: &str, value: &str) {
    field_at(out, indent, key, value, VALUE_COLUMN);
}

/// `key:` padded so its value starts at `column`, at `indent` levels of two
/// spaces.
fn field_at(out: &mut Vec<String>, indent: usize, key: &str, value: &str, column: usize) {
    let label = format!("{}{key}:", "  ".repeat(indent));
    let pad = column.saturating_sub(label.chars().count()).max(1);
    let mut lines = value.lines();
    out.push(format!("{label}{}{}", " ".repeat(pad), lines.next().unwrap_or("")));
    let cont = " ".repeat(label.chars().count() + pad);
    for line in lines {
        out.push(format!("{cont}{line}"));
    }
}

fn map_field(out: &mut Vec<String>, key: &str, map: &Value) {
    let pairs: Vec<String> = map
        .as_object()
        .map(|m| m.iter().map(|(k, v)| format!("{k}={}", scalar(v))).collect())
        .unwrap_or_default();
    field(out, 0, key, &if pairs.is_empty() { "<none>".into() } else { pairs.join("\n") });
}

/// Drops the large last-applied annotation kubectl writes.
fn annotations(map: &Value) -> Value {
    let mut map = map.clone();
    if let Some(m) = map.as_object_mut() {
        m.remove("kubectl.kubernetes.io/last-applied-configuration");
    }
    map
}

fn nested(out: &mut Vec<String>, indent: usize, value: &Value) {
    let Some(map) = value.as_object() else {
        out.push(format!("{}{}", "  ".repeat(indent), scalar(value)));
        return;
    };
    // Values of the one-line fields in this map line up.
    let column = map
        .iter()
        .filter(|(_, v)| one_line(v))
        .map(|(k, _)| 2 * indent + title(k).chars().count() + 3)
        .max()
        .unwrap_or(0);
    for (key, v) in map {
        let key = title(key);
        let field = |out: &mut Vec<String>, value: &str| field_at(out, indent, &key, value, column);
        match v {
            Value::Object(m) if m.is_empty() => field(out, "<none>"),
            Value::Object(_) => {
                out.push(format!("{}{key}:", "  ".repeat(indent)));
                nested(out, indent + 1, v);
            }
            Value::Array(items) if items.is_empty() => field(out, "<none>"),
            Value::Array(items) if items.iter().all(|i| !i.is_object()) => {
                field(out, &items.iter().map(scalar).collect::<Vec<_>>().join(", "))
            }
            Value::Array(items) => {
                out.push(format!("{}{key}:", "  ".repeat(indent)));
                for item in items {
                    match item["name"].as_str() {
                        // Items with a name get it as their heading.
                        Some(name) => {
                            out.push(format!("{}{name}:", "  ".repeat(indent + 1)));
                            let mut rest = item.clone();
                            if let Some(m) = rest.as_object_mut() {
                                m.remove("name");
                            }
                            nested(out, indent + 2, &rest);
                        }
                        // Small flat items fit on one line.
                        None if flat(item) => {
                            out.push(format!("{}- {}", "  ".repeat(indent + 1), inline(item)))
                        }
                        None => {
                            out.push(format!("{}-", "  ".repeat(indent + 1)));
                            nested(out, indent + 2, item);
                        }
                    }
                }
            }
            other => field(out, &scalar(other)),
        }
    }
}

fn one_line(v: &Value) -> bool {
    match v {
        Value::Object(m) => m.is_empty(),
        Value::Array(items) => items.iter().all(|i| !i.is_object()),
        _ => true,
    }
}

fn flat(v: &Value) -> bool {
    v.as_object().is_some_and(|m| m.values().all(|v| !v.is_object() && !v.is_array()))
}

/// `containerPort=80, protocol=TCP`.
fn inline(v: &Value) -> String {
    v.as_object()
        .map(|m| m.iter().map(|(k, v)| format!("{k}={}", scalar(v))).collect::<Vec<_>>().join(", "))
        .unwrap_or_default()
}

fn scalar(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Null => "<none>".into(),
        other => other.to_string(),
    }
}

/// `restartCount` to `Restart Count`, `podIP` to `Pod IP`.
pub fn title(key: &str) -> String {
    let mut out = String::new();
    let chars: Vec<char> = key.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| chars[j]);
        let next = chars.get(i + 1);
        // A trailing `s` after capitals is a plural (`IPs`), not a new word.
        let plural = next == Some(&'s') && chars.get(i + 2).is_none_or(|c| c.is_uppercase());
        let starts_word = next.is_some_and(|n| n.is_lowercase()) && !plural;
        let boundary = c.is_uppercase()
            && prev.is_some_and(|p| p.is_lowercase() || (p.is_uppercase() && starts_word));
        if boundary {
            out.push(' ');
        }
        if i == 0 { out.extend(c.to_uppercase()) } else { out.push(c) }
    }
    out
}

/// Decoded size of a base64 string.
fn base64_len(s: &str) -> usize {
    let padding = s.bytes().rev().take_while(|&b| b == b'=').count();
    (s.len() / 4 * 3).saturating_sub(padding)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn titles() {
        assert_eq!(title("restartCount"), "Restart Count");
        assert_eq!(title("podIP"), "Pod IP");
        assert_eq!(title("hostIPs"), "Host IPs");
        assert_eq!(title("spec"), "Spec");
    }

    #[test]
    fn a_pod() {
        let pod = json!({
            "kind": "Pod",
            "metadata": {
                "name": "web-1", "namespace": "shop",
                "labels": {"app": "web", "tier": "front"},
                "annotations": {"kubectl.kubernetes.io/last-applied-configuration": "{...}"},
                "creationTimestamp": "2026-12-26T10:00:00Z",
                "ownerReferences": [{"kind": "ReplicaSet", "name": "web-5f6d8c"}]
            },
            "spec": {
                "nodeName": "kind-worker",
                "containers": [{"name": "web", "image": "nginx:1.27", "ports": [{"containerPort": 80}]}]
            },
            "status": {
                "phase": "Running",
                "podIP": "10.244.0.15",
                "containerStatuses": [{"name": "web", "ready": true, "restartCount": 0,
                    "state": {"running": {"startedAt": "2026-12-26T10:00:05Z"}}}]
            }
        });
        let events = vec![EventLine {
            kind: "Normal".into(),
            reason: "Pulled".into(),
            first: None,
            last: Some(1_798_279_200),
            count: 3,
            message: "Container image already present".into(),
        }];
        insta::assert_snapshot!(describe(&pod, &events, 1_798_279_200 + 300));
    }

    #[test]
    fn secrets_show_sizes_never_values() {
        let secret = json!({
            "kind": "Secret",
            "metadata": {"name": "db-creds", "namespace": "shop"},
            "type": "Opaque",
            "data": {"password": "bm90LWEtcmVhbC1wYXNzd29yZA==", "username": "c2hvcA=="}
        });
        let text = describe(&secret, &[], 0);
        assert!(text.contains("password:  19 bytes"), "{text}");
        assert!(text.contains("username:  4 bytes"));
        assert!(!text.contains("bm90") && !text.contains("not-a-real"));
    }
}
