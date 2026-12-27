//! A description of any object, built from its JSON: what it is and how it
//! does, then its conditions and events. A Secret's values show as their sizes
//! unless decoding is asked for.

mod kinds;
mod parts;
mod pod;

use serde_json::Value;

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

pub fn describe(object: &Value, events: &[EventLine], now: i64, decode: bool) -> String {
    if object["kind"] == "Pod" && object["apiVersion"] == "v1" {
        return pod::describe(object, events, now);
    }
    kinds::describe_with(object, events, now, decode)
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
                // `""` is a name of its own: the core API group.
                let item = |v: &Value| if v == "" { "\"\"".to_string() } else { scalar(v) };
                field(out, &items.iter().map(item).collect::<Vec<_>>().join(", "))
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
    fn secrets_show_sizes_and_values_only_when_asked() {
        let secret = json!({
            "apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": "db-creds", "namespace": "shop"},
            "type": "Opaque",
            "data": {"password": "bm90LWEtcmVhbC1wYXNzd29yZA==", "username": "c2hvcA==",
                "cert": "b25lCnR3bwo=", "raw": "//79", "none": ""}
        });
        let text = describe(&secret, &[], 0, false);
        assert!(text.contains("password:  19 bytes"), "{text}");
        assert!(text.contains("username:  4 bytes"));
        assert!(!text.contains("bm90") && !text.contains("not-a-real"));

        let text = describe(&secret, &[], 0, true);
        assert!(text.contains("  password:  not-a-real-password\n"), "{text}");
        assert!(text.contains("  cert:\n    one\n    two\n"), "{text}");
        assert!(text.contains("  raw:  3 bytes, not text\n"), "{text}");
        assert!(text.contains("  none:\n"), "{text}");
    }
}
