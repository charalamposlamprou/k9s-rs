//! An object as YAML, the way `kubectl get -o yaml` shows it, minus
//! `managedFields`. A Secret's values are masked unless `reveal` is set.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use kube::core::DynamicObject;
use serde_json::Value;

pub const MASK: &str = "••••••";
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

pub fn is_secret(obj: &DynamicObject) -> bool {
    obj.types.as_ref().is_some_and(|t| t.kind == "Secret" && t.api_version == "v1")
}

/// For editing: the object as it is (no masking, which would write the
/// mask back), minus server-owned noise.
pub fn for_edit(obj: &DynamicObject) -> Result<String, String> {
    let mut v = serde_json::to_value(obj).map_err(|e| e.to_string())?;
    strip(&mut v);
    to_yaml(&v)
}

pub fn render(obj: &DynamicObject, reveal: bool) -> Result<String, String> {
    let mut v = serde_json::to_value(obj).map_err(|e| e.to_string())?;
    strip(&mut v);
    if is_secret(obj) {
        // kubectl apply leaves a full copy of the Secret, values included,
        // in this annotation.
        if let Some(Value::Object(ann)) = v.pointer_mut("/metadata/annotations")
            && let Some(last) = ann.get_mut(LAST_APPLIED)
        {
            *last = Value::String(if reveal { "<hidden: a copy of the Secret>" } else { MASK }.to_owned());
        }
        for field in ["data", "stringData"] {
            let Some(Value::Object(map)) = v.get_mut(field) else { continue };
            for val in map.values_mut() {
                *val = Value::String(match (reveal, field, val.as_str()) {
                    (false, _, _) => MASK.to_owned(),
                    (true, "data", Some(b64)) => decode(b64),
                    (true, _, Some(s)) => s.to_owned(),
                    (true, _, None) => String::new(),
                });
            }
        }
    }
    to_yaml(&v)
}

/// A base64 value as text, or a note if it isn't UTF-8.
fn decode(b64: &str) -> String {
    match STANDARD.decode(b64) {
        Ok(bytes) => String::from_utf8(bytes).unwrap_or_else(|e| format!("<{} bytes of binary>", e.as_bytes().len())),
        Err(_) => "<not base64>".into(),
    }
}

fn strip(v: &mut Value) {
    if let Some(Value::Object(meta)) = v.get_mut("metadata") {
        meta.remove("managedFields");
    }
}

fn to_yaml(v: &Value) -> Result<String, String> {
    serde_saphyr::to_string(v).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn secret() -> DynamicObject {
        serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "Secret",
            "metadata": {"name": "db", "namespace": "shop", "managedFields": [{"manager": "kubectl"}],
                         "annotations": {"kubectl.kubernetes.io/last-applied-configuration":
                             "{\"data\":{\"password\":\"aHVudGVyMg==\"}}", "team": "payments"}},
            "type": "Opaque",
            "data": {"password": "aHVudGVyMg==", "user": "YWRtaW4=", "blob": "//79"}
        }))
        .unwrap()
    }

    #[test]
    fn secrets_are_masked_by_default() {
        let y = render(&secret(), false).unwrap();
        assert!(y.contains("password: ••••••"), "{y}");
        assert!(!y.contains("aHVudGVyMg") && !y.contains("hunter2"), "{y}");
        assert!(!y.contains("managedFields"), "{y}");
        assert!(y.contains("name: db"));
        assert!(y.contains("team: payments"), "other annotations stay: {y}");
    }

    #[test]
    fn no_secret_value_survives_masking_anywhere() {
        for reveal in [false, true] {
            let y = render(&secret(), reveal).unwrap();
            assert!(!y.contains("aHVudGVyMg"), "base64 value leaked (reveal={reveal}):\n{y}");
        }
    }

    #[test]
    fn reveal_decodes() {
        let y = render(&secret(), true).unwrap();
        assert!(y.contains("password: hunter2"), "{y}");
        assert!(y.contains("user: admin"), "{y}");
        assert!(y.contains("<3 bytes of binary>"), "{y}");
    }

    #[test]
    fn edit_keeps_the_real_base64() {
        let y = for_edit(&secret()).unwrap();
        assert!(y.contains("aHVudGVyMg=="), "{y}");
        assert!(!y.contains("managedFields"));
    }

    #[test]
    fn other_kinds_are_untouched() {
        let cm: DynamicObject = serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "ConfigMap", "metadata": {"name": "c"}, "data": {"mode": "dev"}
        }))
        .unwrap();
        assert!(render(&cm, false).unwrap().contains("mode: dev"));
    }
}
