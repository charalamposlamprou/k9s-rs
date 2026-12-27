//! An object as YAML, without managed fields. A Secret's values are
//! masked unless decoding is asked for.

use base64::Engine;
use serde_json::Value;

use super::helm::MASK;

const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

pub fn to_yaml(mut object: Value, decode: bool) -> String {
    let secret = object["kind"] == "Secret";
    if let Some(meta) = object["metadata"].as_object_mut() {
        meta.remove("managedFields");
        // kubectl keeps the applied manifest, stringData and all, in plain
        // text: never show it for a secret that was not asked to be decoded.
        if secret
            && !decode
            && let Some(note) = meta.get_mut("annotations").and_then(|a| a.get_mut(LAST_APPLIED))
        {
            *note = Value::String("<hidden: holds secret data; press x to reveal>".into());
        }
    }
    // The core kind only: another API's `Secret` has no `x` to reveal it.
    if secret
        && object["apiVersion"] == "v1"
        && let Some(data) = object["data"].as_object_mut()
    {
        for value in data.values_mut() {
            if !decode {
                *value = Value::String(MASK.into());
            } else if let Some(encoded) = value.as_str() {
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(encoded)
                    .map(|b| String::from_utf8_lossy(&b).into_owned())
                    .unwrap_or_else(|_| encoded.to_string());
                *value = Value::String(decoded);
            }
        }
    }
    yaml_serde::to_string(&object).unwrap_or_else(|e| format!("# cannot show as YAML: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn secret() -> Value {
        json!({
            "apiVersion": "v1",
            "kind": "Secret",
            "metadata": {"name": "db-creds", "managedFields": [{"manager": "kubectl"}]},
            "data": {"password": "aHVudGVyMg=="}
        })
    }

    #[test]
    fn managed_fields_go_and_secret_values_are_masked() {
        let y = to_yaml(secret(), false);
        assert!(!y.contains("managedFields"), "{y}");
        assert!(y.contains("password: ••••"), "{y}");
        assert!(!y.contains("hunter2") && !y.contains("aHVudGVyMg"), "base64 hides nothing: {y}");
    }

    #[test]
    fn the_last_applied_manifest_of_a_secret_is_hidden_unless_decoding() {
        let mut s = secret();
        s["metadata"]["annotations"] = json!({
            LAST_APPLIED: "{\"kind\":\"Secret\",\"stringData\":{\"password\":\"hunter2\"}}"
        });
        let y = to_yaml(s.clone(), false);
        assert!(!y.contains("hunter2"), "{y}");
        assert!(y.contains("<hidden: holds secret data"));
        assert!(to_yaml(s, true).contains("hunter2"));
    }

    #[test]
    fn other_kinds_keep_their_last_applied_manifest() {
        let cm = json!({"kind": "ConfigMap", "metadata": {"name": "c", "annotations": {LAST_APPLIED: "{}"}}});
        assert!(to_yaml(cm, false).contains("last-applied-configuration: '{}'"));
    }

    #[test]
    fn secrets_decode_when_asked() {
        assert!(to_yaml(secret(), true).contains("password: hunter2"));
    }

    #[test]
    fn masking_and_decoding_only_touch_core_secrets() {
        let cm =
            json!({"kind": "ConfigMap", "metadata": {"name": "c"}, "data": {"k": "aHVudGVyMg=="}});
        let mut other = secret();
        other["apiVersion"] = json!("example.com/v1");
        for decode in [false, true] {
            assert!(to_yaml(cm.clone(), decode).contains("k: aHVudGVyMg=="));
            assert!(to_yaml(other.clone(), decode).contains("password: aHVudGVyMg=="));
        }
    }
}
