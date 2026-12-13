use std::io::Write;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};

use super::*;
use crate::model::helm::tests::{SECRET, configmap_with, gzip, helm_encoded, secret_with};

/// `SECRET` as a Secret's `data` holds it.
fn secret_b64() -> String {
    STANDARD.encode(SECRET)
}

fn manifest(image: &str) -> String {
    format!(
        "---\n# Source: web/templates/secret.yaml\napiVersion: v1\nkind: Secret\nmetadata:\n  name: db\n  namespace: shop\n\
         type: Opaque\ndata:\n  password: {b64}\nstringData:\n  token: {SECRET}\n  multi: |\n    line one {SECRET}\n    line two\n\
         ---\n# Source: web/templates/deployment.yaml\napiVersion: apps/v1\nkind: Deployment\nmetadata:\n  name: web\n  namespace: shop\n\
         spec:\n  replicas: 2\n  template:\n    spec:\n      containers:\n        - name: web\n          image: {image}\n",
        b64 = secret_b64()
    )
}

/// A release record's JSON: the secret in the user's values (a map, a
/// list) and in the manifest's Secret (`data` and `stringData`).
fn release(version: i64, image: &str, notes: &str) -> Value {
    json!({
        "name": "web",
        "namespace": "shop",
        "version": version,
        "info": {"status": "deployed", "description": "Upgrade complete", "notes": notes},
        "chart": {
            "metadata": {"name": "web", "version": "1.0.0"},
            "values": {
                "replicas": 1,
                "image": {"repository": "nginx", "tag": "1.0", "pullPolicy": "IfNotPresent"},
                "ports": [80, 443],
                "removed": "by-user",
                "db": {"host": "db.local", "password": ""},
            },
        },
        "config": {
            "image": {"tag": "1.1"},
            "ports": [8080],
            "removed": null,
            "db": {"password": SECRET, "users": ["admin", SECRET]},
            "dotted.key": {"x": true},
        },
        "manifest": manifest(image),
    })
}

fn record(release: &Value) -> DynamicObject {
    secret_with("shop", "web", &release["version"].to_string(), "deployed", &helm_encoded(release, true))
}

fn detail(version: i64, image: &str) -> ReleaseDetail {
    decode_detail(&record(&release(version, image, "Visit http://web.local"))).unwrap()
}

fn assert_hidden(text: &str) {
    assert!(!text.contains(SECRET), "{text}");
    assert!(!text.contains(&secret_b64()), "{text}");
}

#[test]
fn a_secret_and_a_configmap_record_decode_to_the_same_detail() {
    let r = release(3, "nginx:1.1", "Visit http://web.local");
    let from_secret = decode_detail(&record(&r)).unwrap();
    let from_cm = decode_detail(&configmap_with("shop", "web", "3", "deployed", &helm_encoded(&r, true))).unwrap();
    let uncompressed =
        decode_detail(&configmap_with("shop", "web", "3", "deployed", &helm_encoded(&r, false))).unwrap();
    for d in [&from_secret, &from_cm, &uncompressed] {
        assert_eq!((d.namespace.as_str(), d.release.as_str(), d.revision), ("shop", "web", 3));
        for reveal in [false, true] {
            assert_eq!(manifest_doc(d, reveal), manifest_doc(&from_secret, reveal));
            assert_eq!(values_doc(d, true, reveal), values_doc(&from_secret, true, reveal));
        }
        assert_eq!(notes_doc(d, false), "Visit http://web.local");
    }
}

#[test]
fn a_record_that_does_not_decode_has_no_detail() {
    let gz = gzip(serde_json::to_string(&release(1, "x", "")).unwrap().as_bytes());
    assert!(
        decode_detail(&secret_with("shop", "web", "1", "deployed", &STANDARD.encode(&gz[..gz.len() / 2]))).is_none()
    );
    assert!(decode_detail(&secret_with("shop", "web", "1", "deployed", &STANDARD.encode("[1]"))).is_none());
    assert!(decode_detail(&secret_with("shop", "web", "1", "deployed", &STANDARD.encode("{}"))).is_none());
}

#[test]
fn past_64_mib_a_record_does_not_decode() {
    // Gzip of a 65 MiB manifest of `a`s: a few hundred KiB.
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(b"{\"manifest\":\"").unwrap();
    let chunk = vec![b'a'; 1 << 20];
    for _ in 0..65 {
        gz.write_all(&chunk).unwrap();
    }
    gz.write_all(b"\"}").unwrap();
    let helm = STANDARD.encode(gz.finish().unwrap());
    assert!(decode_detail(&configmap_with("shop", "web", "1", "deployed", &helm)).is_none());
}

#[test]
fn its_debug_prints_no_content() {
    let d = detail(1, "nginx:1.1");
    let debug = format!("{d:?}");
    assert_hidden(&debug);
    for content in ["Visit", "nginx", "Deployment", "db.local", "IfNotPresent"] {
        assert!(!debug.contains(content), "{debug}");
    }
    assert!(debug.contains("ReleaseDetail"), "{debug}");
    assert!(debug.contains("redacted"), "{debug}");
    assert_hidden(&format!("{:?}", Some(&d)));
    assert_hidden(&format!("{d:#?}"));
}

#[test]
fn the_manifest_masks_secret_values_until_revealed() {
    let d = detail(1, "nginx:1.1");
    let masked = manifest_doc(&d, false);
    assert_hidden(&masked);
    assert!(masked.contains("password: ••••"), "{masked}");
    assert!(masked.contains("token: ••••"), "{masked}");
    assert!(masked.contains("multi: ••••"), "{masked}");
    assert!(!masked.contains("line two"), "{masked}");
    // The rest stands as Helm rendered it.
    assert!(masked.contains("# Source: web/templates/secret.yaml"), "{masked}");
    assert!(
        masked.contains("# Source: web/templates/deployment.yaml\napiVersion: apps/v1\nkind: Deployment\n"),
        "{masked}"
    );
    assert!(masked.contains("          image: nginx:1.1\n"), "{masked}");
    assert!(masked.contains("name: db"), "{masked}");
    assert_eq!(masked.matches("---\n").count(), 2, "{masked}");

    let revealed = manifest_doc(&d, true);
    assert_eq!(revealed, manifest("nginx:1.1"), "revealed, the manifest as Helm stored it");
}

#[test]
fn secrets_in_a_list_and_unreadable_documents_stay_hidden() {
    let manifest = format!(
        "---\napiVersion: v1\nkind: List\nitems:\n  - apiVersion: v1\n    kind: Secret\n    metadata:\n      name: a\n    \
         stringData:\n      pw: {SECRET}\n---\nkind: Secret\nstringData: {{pw: {SECRET}\n"
    );
    let mut r = release(1, "x", "");
    r["manifest"] = json!(manifest);
    let d = decode_detail(&record(&r)).unwrap();
    let masked = manifest_doc(&d, false);
    assert_hidden(&masked);
    assert!(masked.contains("pw: ••••"), "{masked}");
    assert!(masked.contains("(not readable as YAML: hidden until revealed)"), "{masked}");
    assert!(manifest_doc(&d, true).contains(&format!("{{pw: {SECRET}")));
}

#[test]
fn the_values_keep_their_keys_and_mask_every_string() {
    let d = detail(1, "nginx:1.1");
    let masked = values_doc(&d, false, false);
    assert_hidden(&masked);
    for key in ["image:", "tag: \"1.1\"", "db:", "password: ••••", "users:", "- ••••", "ports:", "- 8080", "x: true"]
    {
        assert!(masked.contains(key), "{key} in {masked}");
    }
    assert!(masked.contains("removed: null"), "{masked}");
    assert!(!masked.contains("admin"), "{masked}");

    let revealed = values_doc(&d, false, true);
    assert!(revealed.contains(SECRET), "{revealed}");
    assert!(revealed.contains("admin"), "{revealed}");
}

/// The values `doc` shows, as JSON.
fn shown_values(values: Value) -> Value {
    let mut r = release(1, "x", "");
    r["config"] = values;
    let d = decode_detail(&record(&r)).unwrap();
    serde_saphyr::from_str(&values_doc(&d, false, false)).unwrap()
}

#[test]
fn numbers_booleans_and_null_are_shown_strings_masked_at_any_depth() {
    let got = shown_values(json!({
        "replicas": 3, "ratio": 0.5, "debug": false, "none": null,
        "a": {"b": {"c": "deep", "d": 7}},
        "list": ["x", 1, {"k": "v", "n": true}],
        "multi": "line one\nline two",
        "empty": "",
    }));
    assert_eq!(
        got,
        json!({
            "replicas": 3, "ratio": 0.5, "debug": false, "none": null,
            "a": {"b": {"c": "••••", "d": 7}},
            "list": ["••••", 1, {"k": "••••", "n": true}],
            "multi": "••••",
            "empty": "••••",
        })
    );
}

#[test]
fn image_references_are_shown_and_a_tag_elsewhere_is_not() {
    let got = shown_values(json!({
        "image": {"tag": "2.0", "repository": "nginx", "registry": "ghcr.io", "digest": "sha256:ab", "pullPolicy": "Always", "other": "x"},
        "redis": {"image": {"tag": "7"}},
        "sidecarImage": {"tag": "9"},
        "cache": {"tag": "t", "image": "nginx:1"},
        "images": {"tag": "t"},
        "list": [{"image": {"tag": "in-list"}}],
        "nameOverride": "short",
        "fullnameOverride": "full",
        "x": {"nameOverride": "n", "fullnameOverride": "f"},
    }));
    assert_eq!(
        got,
        json!({
            "image": {"tag": "2.0", "repository": "nginx", "registry": "ghcr.io", "digest": "sha256:ab", "pullPolicy": "Always", "other": "••••"},
            "redis": {"image": {"tag": "7"}},
            "sidecarImage": {"tag": "9"},
            "cache": {"tag": "••••", "image": "••••"},
            "images": {"tag": "••••"},
            "list": [{"image": {"tag": "in-list"}}],
            "nameOverride": "short",
            "fullnameOverride": "full",
            "x": {"nameOverride": "••••", "fullnameOverride": "••••"},
        })
    );
}

#[test]
fn a_planted_secret_is_masked_everywhere_until_revealed() {
    let (a, b) = changed();
    for computed in [false, true] {
        assert_hidden(&values_doc(&b, computed, false));
        assert!(values_doc(&b, computed, true).contains(SECRET));
    }
    assert_hidden(&compare_doc(&a, &b, false));
    assert!(compare_doc(&a, &b, true).contains(SECRET));
}

#[test]
fn computed_values_merge_deeply_lists_replace_and_the_user_wins() {
    let d = detail(1, "nginx:1.1");
    let computed: Value = serde_saphyr::from_str(&values_doc(&d, true, true)).unwrap();
    assert_eq!(
        computed,
        json!({
            "replicas": 1,
            "image": {"repository": "nginx", "tag": "1.1", "pullPolicy": "IfNotPresent"},
            "ports": [8080],
            "db": {"host": "db.local", "password": SECRET, "users": ["admin", SECRET]},
            "dotted.key": {"x": true},
        }),
        "a user null removes the chart's key"
    );
    let masked = values_doc(&d, true, false);
    assert_hidden(&masked);
    assert!(masked.contains("repository: nginx"), "{masked}");
    assert!(masked.contains("host: ••••"), "{masked}");
    assert!(!masked.contains("removed"), "{masked}");
}

#[test]
fn empty_notes_and_values_say_so() {
    let mut r = release(1, "x", "");
    r["config"] = json!({});
    r["chart"]["values"] = Value::Null;
    r["manifest"] = json!("");
    let d = decode_detail(&record(&r)).unwrap();
    assert_eq!(notes_doc(&d, false), "(no notes)");
    let d = decode_detail(&record(&release(1, "x", "  \n"))).unwrap();
    assert_eq!(notes_doc(&d, false), "(no notes)");
    r.as_object_mut().unwrap().remove("info");
    let d = decode_detail(&record(&r)).unwrap();
    assert_eq!(notes_doc(&d, false), "(no notes)");
    assert_eq!(values_doc(&d, false, false), "(no values)");
    assert_eq!(values_doc(&d, true, true), "(no values)");
    assert_eq!(manifest_doc(&d, false), "(no manifest)");
}

#[test]
fn the_titles() {
    assert_eq!(manifest_title("web", 3), "manifest: web rev 3");
    assert_eq!(notes_title("web", 3), "notes: web rev 3");
    assert_eq!(values_title("web", 3, false), "values: web rev 3 (user)");
    assert_eq!(values_title("web", 3, true), "values: web rev 3 (computed)");
    assert_eq!(compare_title("web", 2, 3), "compare: web rev 2 → 3");
    assert_eq!(
        no_previous("web", 1),
        "web rev 1 has no earlier revision to compare it with (space marks two to compare)."
    );
}

#[test]
fn comparing_a_revision_with_itself_finds_no_differences() {
    let (a, b) = (detail(1, "nginx:1.1"), detail(2, "nginx:1.1"));
    assert_eq!(compare_doc(&a, &b, false), "No differences.");
    assert_eq!(compare_doc(&a, &a, true), "No differences.");
}

fn changed() -> (ReleaseDetail, ReleaseDetail) {
    let a = release(1, "nginx:1.0", "");
    let mut b = release(2, "nginx:1.1", "");
    b["config"]["db"]["password"] = json!("n3w-pa55");
    b["config"]["image"] = json!({"tag": "2.0", "registry": "ghcr.io"});
    b["config"].as_object_mut().unwrap().remove("dotted.key");
    let m = manifest("nginx:1.1").replace(&secret_b64(), &STANDARD.encode("n3w-pa55"))
        + "---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: extra\n  namespace: shop\ndata:\n  a: b\n";
    b["manifest"] = json!(m);
    let mut a2 = a.clone();
    a2["manifest"] = json!(
        manifest("nginx:1.0")
            + "---\napiVersion: v1\nkind: Service\nmetadata:\n  name: old\nspec:\n  type: ClusterIP\n"
    );
    (decode_detail(&record(&a2)).unwrap(), decode_detail(&record(&b)).unwrap())
}

#[test]
fn a_comparison_has_values_by_path_and_objects_added_removed_or_changed() {
    let (a, b) = changed();
    let doc = compare_doc(&a, &b, false);
    assert_hidden(&doc);
    assert!(!doc.contains("n3w-pa55"), "{doc}");
    assert_eq!(
        doc,
        [
            "Values (user)",
            "  - db.password: ••••",
            "  + db.password: ••••",
            "  - [\"dotted.key\"].x: true",
            "  + image.registry: ghcr.io",
            "  - image.tag: 1.1",
            "  + image.tag: 2.0",
            "",
            "Manifest",
            "  Secret shop/db: values changed (x shows them)",
            "  Deployment shop/web",
            "    -           image: nginx:1.0",
            "    +           image: nginx:1.1",
            "  ConfigMap shop/extra: added",
            "  Service old: removed",
        ]
        .join("\n")
    );

    let revealed = compare_doc(&a, &b, true);
    assert!(revealed.contains(&format!("  - db.password: {SECRET}")), "{revealed}");
    assert!(revealed.contains("  + db.password: n3w-pa55"), "{revealed}");
    assert!(revealed.contains("  + image.registry: ghcr.io"), "{revealed}");
    assert!(revealed.contains("  + image.tag: 2.0"), "{revealed}");
    assert!(revealed.contains(&format!("    -   password: {}", secret_b64())), "{revealed}");
}

#[test]
fn list_values_compare_by_index() {
    let a = release(1, "x", "");
    let mut b = release(2, "x", "");
    b["config"]["db"]["users"] = json!(["root"]);
    let (a, b) = (decode_detail(&record(&a)).unwrap(), decode_detail(&record(&b)).unwrap());
    assert_eq!(
        compare_doc(&a, &b, true),
        format!("Values (user)\n  - db.users[0]: admin\n  + db.users[0]: root\n  - db.users[1]: {SECRET}")
    );
}

#[test]
fn a_huge_manifest_renders_and_compares_quickly() {
    let objects = |image: &str| -> String {
        (0..3000)
            .map(|i| {
                format!(
                    "---\n# Source: web/templates/cm.yaml\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: cm-{i}\n\
                     data:\n  image: {image}\n  a: \"1\"\n  b: \"2\"\n"
                )
            })
            .collect()
    };
    let mut a = release(1, "x", "");
    a["manifest"] = json!(objects("nginx:1.0"));
    let mut b = release(2, "x", "");
    b["manifest"] = json!(objects("nginx:1.1"));
    let (a, b) = (decode_detail(&record(&a)).unwrap(), decode_detail(&record(&b)).unwrap());
    let start = Instant::now();
    assert!(manifest_doc(&b, false).lines().count() > 25_000);
    let doc = compare_doc(&a, &b, false);
    assert_eq!(doc.matches("+   image: nginx:1.1").count(), 3000);
    assert!(start.elapsed() < Duration::from_secs(10), "{:?}", start.elapsed());
}

#[test]
fn the_notes_mask_the_users_string_values_until_revealed() {
    // A 6-character secret, its base64 and the long one; not short
    // strings, numbers, booleans or chart defaults.
    let mut r = release(1, "x", "");
    r["config"]["short"] = json!("pw6chr");
    r["config"]["tiny"] = json!("abc");
    r["config"]["port"] = json!(5432);
    let notes = format!(
        "Password: {SECRET}\nAlso: pw6chr ({b64})\nShort: abc on 5432 (true)\nHost: db.local\n",
        b64 = STANDARD.encode("pw6chr")
    );
    r["info"]["notes"] = json!(notes);
    let d = decode_detail(&record(&r)).unwrap();
    let masked = notes_doc(&d, false);
    assert_hidden(&masked);
    assert!(!masked.contains("pw6chr"), "{masked}");
    assert!(!masked.contains(&STANDARD.encode("pw6chr")), "{masked}");
    assert_eq!(masked, "Password: ••••\nAlso: •••• (••••)\nShort: abc on 5432 (true)\nHost: db.local");
    assert_eq!(notes_doc(&d, true), notes.trim_end());
}

#[test]
fn a_secret_nested_anywhere_in_a_document_is_masked() {
    let manifest = format!(
        "---\napiVersion: template.openshift.io/v1\nkind: Template\nmetadata:\n  name: t\nobjects:\n  - apiVersion: v1\n    \
         kind: Secret\n    metadata:\n      name: a\n    stringData:\n      pw: {SECRET}\n    other:\n      deep:\n        \
         - kind: Secret\n          data:\n            pw: {b64}\n",
        b64 = secret_b64()
    );
    let mut r = release(1, "x", "");
    r["manifest"] = json!(manifest);
    let d = decode_detail(&record(&r)).unwrap();
    let masked = manifest_doc(&d, false);
    assert_hidden(&masked);
    assert_eq!(masked.matches("pw: ••••").count(), 2, "{masked}");
}

#[test]
fn a_separator_with_a_comment_splits_documents() {
    let manifest = format!(
        "---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: b\ndata:\n  x: ---y\n--- # Source: s.yaml\n\
         apiVersion: v1\nkind: Secret\nmetadata:\n  name: a\nstringData:\n  pw: {SECRET}\n---\t\n---#c\n---x: 1\n"
    );
    let mut r = release(1, "x", "");
    r["manifest"] = json!(manifest);
    let d = decode_detail(&record(&r)).unwrap();
    let masked = manifest_doc(&d, false);
    assert_hidden(&masked);
    assert!(masked.contains("pw: ••••"), "{masked}");
    assert!(masked.contains("  x: ---y\n"), "{masked}");
    // `---x: 1` is not a separator: it is a key.
    assert_eq!(masked.matches("---\n").count(), 3, "{masked}");
}

#[test]
fn objects_with_the_same_key_are_compared_each() {
    let cm = |v: &str| format!("---\napiVersion: v1\nkind: ConfigMap\nmetadata:\n  name: same\ndata:\n  v: {v}\n");
    let rel = |version: i64, manifest: String| {
        let mut r = release(version, "x", "");
        r["manifest"] = json!(manifest);
        decode_detail(&record(&r)).unwrap()
    };
    let a = rel(1, cm("one") + &cm("two"));
    assert_eq!(compare_doc(&a, &rel(2, cm("one") + &cm("two")), false), "No differences.");
    assert_eq!(
        compare_doc(&a, &rel(2, cm("one") + &cm("three")), false),
        "Manifest\n  ConfigMap same (2)\n    -   v: two\n    +   v: three"
    );
    assert_eq!(compare_doc(&a, &rel(2, cm("one")), false), "Manifest\n  ConfigMap same (2): removed");
}
