use std::io::Write;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};

use super::*;
use crate::config::HelmValues::{self, All, Secrets, Strings};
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
            assert_eq!(values_doc(d, true, reveal, Strings), values_doc(&from_secret, true, reveal, Strings));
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
    let masked = values_doc(&d, false, false, Strings);
    assert_hidden(&masked);
    for key in ["image:", "tag: \"1.1\"", "db:", "password: ••••", "users:", "- ••••", "ports:", "- 8080", "x: true"]
    {
        assert!(masked.contains(key), "{key} in {masked}");
    }
    assert!(masked.contains("removed: null"), "{masked}");
    assert!(!masked.contains("admin"), "{masked}");

    let revealed = values_doc(&d, false, true, Strings);
    assert!(revealed.contains(SECRET), "{revealed}");
    assert!(revealed.contains("admin"), "{revealed}");
}

/// The values `doc` shows, as JSON.
fn shown_values(values: Value) -> Value {
    let mut r = release(1, "x", "");
    r["config"] = values;
    let d = decode_detail(&record(&r)).unwrap();
    serde_saphyr::from_str(&values_doc(&d, false, false, Strings)).unwrap()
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
        assert_hidden(&values_doc(&b, computed, false, Strings));
        assert!(values_doc(&b, computed, true, Strings).contains(SECRET));
    }
    assert_hidden(&compare_doc(&a, &b, false, Strings));
    assert!(compare_doc(&a, &b, true, Strings).contains(SECRET));
}

#[test]
fn computed_values_merge_deeply_lists_replace_and_the_user_wins() {
    let d = detail(1, "nginx:1.1");
    let computed: Value = serde_saphyr::from_str(&values_doc(&d, true, true, Strings)).unwrap();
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
    let masked = values_doc(&d, true, false, Strings);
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
    assert_eq!(values_doc(&d, false, false, Strings), "(no values)");
    assert_eq!(values_doc(&d, true, true, Strings), "(no values)");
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
    assert_eq!(compare_doc(&a, &b, false, Strings), "No differences.");
    assert_eq!(compare_doc(&a, &a, true, Strings), "No differences.");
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
    let doc = compare_doc(&a, &b, false, Strings);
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

    let revealed = compare_doc(&a, &b, true, Strings);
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
        compare_doc(&a, &b, true, Strings),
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
    let doc = compare_doc(&a, &b, false, Strings);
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
    assert_eq!(compare_doc(&a, &rel(2, cm("one") + &cm("two")), false, Strings), "No differences.");
    assert_eq!(
        compare_doc(&a, &rel(2, cm("one") + &cm("three")), false, Strings),
        "Manifest\n  ConfigMap same (2)\n    -   v: two\n    +   v: three"
    );
    assert_eq!(compare_doc(&a, &rel(2, cm("one")), false, Strings), "Manifest\n  ConfigMap same (2): removed");
}

/// The values `doc` shows in `mode`, as JSON.
fn shown_in(mode: HelmValues, values: Value) -> Value {
    let mut r = release(1, "x", "");
    r["config"] = values;
    let d = decode_detail(&record(&r)).unwrap();
    serde_saphyr::from_str(&values_doc(&d, false, false, mode)).unwrap()
}

/// Whether the default mode masks `value` under `key` (at the top level,
/// and nested).
fn masks_key(key: &str, value: Value) -> bool {
    let got = shown_in(Secrets, json!({ key: value.clone(), "nested": { key: value } }));
    let (top, nested) = (got[key] == json!(MASK), got["nested"][key] == json!(MASK));
    assert_eq!(top, nested, "{key}: the same at any depth");
    top
}

#[test]
fn secrets_is_the_default_mode() {
    assert_eq!(HelmValues::default(), Secrets);
}

#[test]
fn every_secret_looking_key_is_masked_whatever_its_case_or_separators() {
    let exact = [
        "password",
        "passwd",
        "pwd",
        "pass",
        "passphrase",
        "secret",
        "token",
        "credential",
        "credentials",
        "apikey",
        "accesskey",
        "secretkey",
        "privatekey",
        "encryptionkey",
        "clientsecret",
        "auth",
        "authorization",
        "dsn",
        "connectionstring",
        "cookie",
        "salt",
        "jwt",
        "tlskey",
        "sshkey",
    ];
    let variants = [
        "Password",
        "PASSWORD",
        "apiKey",
        "api_key",
        "API-KEY",
        "client.secret",
        "Client_Secret",
        "tls-key",
        "sshKey",
        "connection_string",
        "DB_PASSWORD",
        "db-password",
        "dbPassword",
        "adminPassword",
        "mongodbRootPassword",
        "awsSecretAccessKey",
        "githubToken",
        "slackApiKey",
        "awsAccessKey",
        "gpgPrivateKey",
        "dbPasswd",
        "aws_credentials",
        "redisConnectionString",
    ];
    for key in exact.iter().chain(&variants) {
        assert!(masks_key(key, json!("plain")), "{key} masked");
        assert!(masks_key(key, json!(1234)), "{key}: a number under it too");
    }
}

#[test]
fn ordinary_keys_and_bare_key_name_value_are_shown() {
    for key in [
        "key",
        "name",
        "value",
        "host",
        "port",
        "username",
        "user",
        "replicas",
        "passive",
        "authEnabled",
        "tokenTtl",
        "secretName",
        "keyRef",
        "path",
        "level",
        "ingressClassName",
        "storageClass",
    ] {
        assert!(!masks_key(key, json!("plain")), "{key} shown");
    }
}

#[test]
fn a_secret_key_masks_its_whole_subtree() {
    let got = shown_in(
        Secrets,
        json!({
            "auth": {"user": "x", "pass": "y", "enabled": true, "list": ["a", 1], "deep": {"n": 3}, "none": {}},
            "app": {"credentials": [{"id": "a", "key": "b"}]},
            "plain": {"user": "x"},
        }),
    );
    assert_eq!(
        got,
        json!({
            "auth": {"user": MASK, "pass": MASK, "enabled": true, "list": [MASK, MASK], "deep": {"n": MASK}, "none": {}},
            "app": {"credentials": [{"id": MASK, "key": MASK}]},
            "plain": {"user": "x"},
        })
    );
}

#[test]
fn a_bare_key_name_or_value_is_not_masked_by_name_alone() {
    let got = shown_in(
        Secrets,
        json!({
            "tolerations": [{"key": "dedicated", "operator": "Equal", "value": "infra", "effect": "NoSchedule"}],
            "env": [
                {"name": "CONFIG", "valueFrom": {"configMapKeyRef": {"name": "app-config", "key": "config.yaml"}}},
                {"name": "DB_PASSWORD", "valueFrom": {"secretKeyRef": {"name": "db", "key": "password"}}},
            ],
            "labels": {"name": "web", "value": "x"},
        }),
    );
    assert_eq!(got["tolerations"][0]["key"], "dedicated");
    assert_eq!(got["tolerations"][0]["value"], "infra");
    assert_eq!(got["env"][0]["valueFrom"]["configMapKeyRef"]["key"], "config.yaml");
    assert_eq!(got["env"][1]["valueFrom"]["secretKeyRef"], json!({"name": "db", "key": "password"}));
    assert_eq!(got["labels"], json!({"name": "web", "value": "x"}));
}

#[test]
fn an_env_pair_masks_its_value_when_its_name_looks_secret() {
    let got = shown_in(
        Secrets,
        json!({
            "env": [
                {"name": "DB_PASSWORD", "value": "hunter2"},
                {"name": "API_TOKEN", "value": SECRET},
                {"name": "LOG_LEVEL", "value": "debug"},
                {"name": "awsSecretAccessKey", "value": 42},
            ],
            "extraEnv": {"DB_PASSWORD": "hunter2", "LOG_LEVEL": "info"},
        }),
    );
    assert_eq!(
        got,
        json!({
            "env": [
                {"name": "DB_PASSWORD", "value": MASK},
                {"name": "API_TOKEN", "value": MASK},
                {"name": "LOG_LEVEL", "value": "debug"},
                {"name": "awsSecretAccessKey", "value": MASK},
            ],
            "extraEnv": {"DB_PASSWORD": MASK, "LOG_LEVEL": "info"},
        })
    );
}

#[test]
fn a_secret_looking_value_is_masked_whatever_its_key() {
    let pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA\n-----END RSA PRIVATE KEY-----\n";
    let jwt = "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2lnbmF0dXJl";
    let masked = [
        pem,
        "  -----BEGIN CERTIFICATE----- inline",
        jwt,
        "postgres://u:p@h",
        "postgres://app:s3cr3t@db.local:5432/shop?sslmode=require",
        "redis://:pw@redis:6379",
        "ghp_aB3dE6gH9jK2mN5pQ8rS1tU4vW7xY0zA1bC4",
        "AKIAIOSFODNN7EXAMPLEwJalrXUtnFEMIK7MDENGbPxRfiCY",
        "dGhpcyBpcyBhIHNlY3JldCB2YWx1ZSAxMjM0NTY3ODkw==",
        "0123456789abcdef0123456789abcdef01234567",
    ];
    let shown = [
        "demo.example.com",
        "512Mi",
        "library/nginx",
        "https://demo.example.com/path",
        "postgres://u@h/db",
        "http://user@host",
        "info",
        "abcdefghijklmnopqrstuvwxyzabcdefghijklmn",
        "my-service-name-for-production-in-eu-west-1",
        "550e8400-e29b-41d4-a716-446655440000",
        "ghcr.io/org/team/image-name:v1.2.3-20240101",
        "eyJ-not.a-jwt",
        "s3cr3t-value",
    ];
    for v in masked {
        assert_eq!(shown_in(Secrets, json!({"x": {"note": v}}))["x"]["note"], json!(MASK), "{v:?} masked");
    }
    for v in shown {
        assert_eq!(shown_in(Secrets, json!({"x": {"note": v}}))["x"]["note"], json!(v), "{v:?} shown");
    }
}

#[test]
fn the_default_mode_shows_the_rest() {
    let got = shown_in(
        Secrets,
        json!({
            "replicas": 3, "debug": false, "none": null,
            "ingress": {"host": "demo.example.com", "tls": true},
            "resources": {"limits": {"memory": "512Mi", "cpu": "500m"}},
            "image": {"repository": "library/nginx", "tag": "1.27"},
            "db": {"host": "db.local", "user": "app", "password": SECRET},
            "list": ["x", 1],
        }),
    );
    assert_eq!(
        got,
        json!({
            "replicas": 3, "debug": false, "none": null,
            "ingress": {"host": "demo.example.com", "tls": true},
            "resources": {"limits": {"memory": "512Mi", "cpu": "500m"}},
            "image": {"repository": "library/nginx", "tag": "1.27"},
            "db": {"host": "db.local", "user": "app", "password": MASK},
            "list": ["x", 1],
        })
    );
}

#[test]
fn strings_mode_is_v0_43() {
    let got = shown_in(
        Strings,
        json!({
            "replicas": 3, "host": "demo.example.com", "password": 1234,
            "image": {"tag": "1.0"}, "nameOverride": "n",
            "env": [{"name": "LOG_LEVEL", "value": "debug"}],
        }),
    );
    assert_eq!(
        got,
        json!({
            "replicas": 3, "host": MASK, "password": 1234,
            "image": {"tag": "1.0"}, "nameOverride": "n",
            "env": [{"name": MASK, "value": MASK}],
        })
    );
}

#[test]
fn all_mode_masks_every_leaf() {
    let got = shown_in(
        All,
        json!({"replicas": 3, "debug": false, "none": null, "image": {"tag": "1.0"}, "nameOverride": "n",
               "list": ["x", 1], "empty": {}, "nothing": []}),
    );
    assert_eq!(
        got,
        json!({"replicas": MASK, "debug": MASK, "none": MASK, "image": {"tag": MASK}, "nameOverride": MASK,
               "list": [MASK, MASK], "empty": {}, "nothing": []})
    );
}

/// Two revisions whose user values differ by `a` and `b`.
fn values_pair(a: Value, b: Value) -> (ReleaseDetail, ReleaseDetail) {
    let (mut ra, mut rb) = (release(1, "x", ""), release(2, "x", ""));
    ra["config"] = a;
    rb["config"] = b;
    (decode_detail(&record(&ra)).unwrap(), decode_detail(&record(&rb)).unwrap())
}

#[test]
fn compare_masks_values_as_the_mode_does() {
    let (a, b) = values_pair(
        json!({"host": "a.example.com", "password": "old", "auth": {"user": "u1"}, "replicas": 1,
               "env": [{"name": "API_TOKEN", "value": "t1"}, {"name": "LOG_LEVEL", "value": "info"}]}),
        json!({"host": "b.example.com", "password": SECRET, "auth": {"user": "u2"}, "replicas": 2,
               "env": [{"name": "API_TOKEN", "value": SECRET}, {"name": "LOG_LEVEL", "value": "debug"}]}),
    );
    let lines = |mode| {
        compare_doc(&a, &b, false, mode).lines().filter(|l| l.starts_with("  ")).map(str::to_owned).collect::<Vec<_>>()
    };
    assert_eq!(
        lines(Secrets),
        [
            "  - auth.user: ••••",
            "  + auth.user: ••••",
            "  - env[0].value: ••••",
            "  + env[0].value: ••••",
            "  - env[1].value: info",
            "  + env[1].value: debug",
            "  - host: a.example.com",
            "  + host: b.example.com",
            "  - password: ••••",
            "  + password: ••••",
            "  - replicas: 1",
            "  + replicas: 2",
        ]
    );
    assert_eq!(
        lines(Strings),
        [
            "  - auth.user: ••••",
            "  + auth.user: ••••",
            "  - env[0].value: ••••",
            "  + env[0].value: ••••",
            "  - env[1].value: ••••",
            "  + env[1].value: ••••",
            "  - host: ••••",
            "  + host: ••••",
            "  - password: ••••",
            "  + password: ••••",
            "  - replicas: 1",
            "  + replicas: 2",
        ]
    );
    assert!(lines(All).iter().all(|l| l.ends_with(": ••••")), "{:?}", lines(All));
    // An env value whose name became secret-looking: masked on both sides.
    let (a, b) = values_pair(
        json!({"env": [{"name": "LOG_LEVEL", "value": "v1"}]}),
        json!({"env": [{"name": "DB_PASSWORD", "value": "v2"}]}),
    );
    let doc = compare_doc(&a, &b, false, Secrets);
    assert!(doc.contains("  - env[0].value: ••••") && doc.contains("  + env[0].value: ••••"), "{doc}");
    assert!(doc.contains("  + env[0].name: DB_PASSWORD"), "{doc}");
}

#[test]
fn a_planted_secret_under_a_secret_key_or_env_stays_masked_until_revealed() {
    let values = json!({
        "password": SECRET,
        "db": {"password": SECRET},
        "env": [{"name": "API_TOKEN", "value": SECRET}],
    });
    let (a, b) = values_pair(json!({}), values.clone());
    let mut r = release(1, "x", "");
    r["config"] = values;
    r["chart"]["values"] = json!({"env": []});
    let d = decode_detail(&record(&r)).unwrap();
    for mode in [Secrets, Strings, All] {
        for computed in [false, true] {
            assert!(!values_doc(&d, computed, false, mode).contains(SECRET), "{mode:?} {computed}");
            assert!(values_doc(&d, computed, true, mode).contains(SECRET), "{mode:?} {computed}");
        }
        assert!(!compare_doc(&a, &b, false, mode).contains(SECRET), "{mode:?}");
        assert!(compare_doc(&a, &b, true, mode).contains(SECRET), "{mode:?}");
    }
}

/// `leaf` at `path` (`/`-separated keys; `[]` wraps what follows in a list).
fn nest(path: &str, leaf: Value) -> (Value, String) {
    let mut v = leaf;
    let mut pointer = String::new();
    for seg in path.rsplit('/') {
        if seg == "[]" {
            v = json!([v]);
            pointer = format!("/0{pointer}");
        } else {
            v = json!({ seg: v });
            pointer = format!("/{}{pointer}", seg.replace('~', "~0").replace('/', "~1"));
        }
    }
    (v, pointer)
}

/// Whether the default mode masks `leaf` at a chart's `path`; anything but
/// the mask or the leaf as set fails.
fn masked_at(path: &str, leaf: Value) -> bool {
    let (values, pointer) = nest(path, leaf.clone());
    let got = shown_in(Secrets, values);
    let v = got.pointer(&pointer).unwrap_or_else(|| panic!("{path}: {got}"));
    assert!(*v == json!(MASK) || *v == leaf, "{path}: {v}");
    *v == json!(MASK)
}

fn assert_masked(cases: &[(&str, Value)]) {
    for (path, leaf) in cases {
        assert!(masked_at(path, leaf.clone()), "{path} = {leaf} masked");
    }
}

fn assert_shown(cases: &[(&str, Value)]) {
    for (path, leaf) in cases {
        assert!(!masked_at(path, leaf.clone()), "{path} = {leaf} shown");
    }
}

#[test]
fn l1_secret_key_endings_from_charts_are_masked() {
    assert_masked(&[
        ("webserverSecretKey", json!("a1b2c3d4")),            // airflow
        ("fernetKey", json!("plain")),                        // airflow
        ("scaleway/scwSecretKey", json!("plain")),            // external-dns
        ("minio/minioSecretKey", json!("minio123")),          // mlflow/loki style
        ("global/appConfig/secret_key_base", json!("plain")), // gitlab
        ("config/server/signingKey", json!("plain")),         // dex/oauth
        ("webhook/hmacKey", json!("plain")),
        ("vault/encryptionKey", json!("plain")),
        ("git/sshKey", json!("plain")),
        ("ingress/tlsKey", json!("plain")),
        ("meilisearch/environment/MEILI_MASTER_KEY", json!("plain")),
        ("enterprise/licenseKey", json!("plain")),
    ]);
    let got = shown_in(
        Secrets,
        json!({
            "env": [{"name": "AWS_SECRET_KEY", "value": "plain"}, {"name": "DJANGO_SECRET_KEY", "value": "plain"}],
            "extraEnv": {"AWS_SECRET_KEY": "plain", "DJANGO_SECRET_KEY": "plain"},
        }),
    );
    assert_eq!(got["env"][0]["value"], json!(MASK));
    assert_eq!(got["env"][1]["value"], json!(MASK));
    assert_eq!(got["extraEnv"], json!({"AWS_SECRET_KEY": MASK, "DJANGO_SECRET_KEY": MASK}));
}

#[test]
fn l2_a_keys_last_word_masks_it() {
    assert_masked(&[
        ("ldap/bindpw", json!("plain")), // postgresql
        ("nexus/adminPwd", json!("plain")),
        ("extraEnvVars/DB_PWD", json!("plain")),
        ("extraEnvVars/DB_PASS", json!("plain")),
        ("config/SMTP_PASS", json!("plain")),
        ("sasl/client/passwords", json!("u1pass,u2pass")), // kafka
        ("secrets/MY_APP_KEY", json!("plain")),            // a `secrets:` map
        ("app/apiTokens/[]", json!("plain")),
        ("db/userCredential", json!("plain")),
    ]);
    assert_shown(&[
        ("proxy/bypass", json!("localhost")),
        ("ui/compass", json!("north")),
        ("imagePullSecrets/[]/name", json!("regcred")),
        ("global/imagePullSecrets/[]", json!("regcred")),
    ]);
}

#[test]
fn l3_secrets_assigned_inside_config_strings_mask_them() {
    let dex = "connectors:\n- type: github\n  id: github\n  name: GitHub\n  config:\n    clientID: abc\n    clientSecret: s3cr3tv4lue\n";
    let runner = "[[runners]]\n  token = \"glrt-abc\"\n  [runners.cache.s3]\n    SecretKey = \"minio123\"\n";
    let runner_key = "[[runners]]\n  [runners.cache.s3]\n    AccessKey = \"x\"\n    SecretKey = \"minio123\"\n";
    let vault = "seal \"transit\" {\n  address = \"https://vault:8200\"\n  token = \"s.abc123\"\n}\n";
    let ldap = "[[servers]]\nhost = \"ldap\"\nbind_dn = \"cn=admin\"\nbind_password = 'hunter2'\n";
    let realm = r#"{"realm":"x","clients":[{"clientId":"app","secret":"abc"}]}"#;
    let scrape = "- job_name: x\n  basic_auth:\n    username: u\n    password: p\n";
    assert_masked(&[
        ("configs/cm/dex.config", json!(dex)), // argo-cd
        ("runners/config", json!(runner)),     // gitlab-runner
        ("runners/config", json!(runner_key)),
        ("server/ha/config", json!(vault)),                                    // vault
        ("ldap/config", json!(ldap)),                                          // grafana
        ("config/sentryConfPy", json!("SECRET_KEY = 'abc'\nDEBUG = False\n")), // sentry
        ("extraConfiguration", json!("default_user = admin\ndefault_pass = hunter2\n")), // rabbitmq
        ("extraEnv", json!("- name: AIRFLOW__CORE__FERNET_KEY\n  value: abc\n")), // airflow
        ("extraEnv", json!("- name: \"DB_PASSWORD\"\n  value: \"abc\"\n")),
        ("keycloakConfigCli/configuration/realm.json", json!(realm)), // keycloak
        ("extraScrapeConfigs", json!(scrape)),                        // prometheus
        (
            "imageCredentials/dockerconfigjson",
            json!(r#"{"auths":{"r.io":{"username":"u","password":"p","auth":"dTpw"}}}"#),
        ),
        ("imageCredentials/dockerconfigjson", json!(r#"{"auths":{"r.io":{"auth":"dTpw"}}}"#)),
        ("extraArgs/[]", json!("--db-password=hunter2")),
        ("server/extraArgs/[]", json!("-token=abc")),
        ("config", json!("DB_PASSWORD=hunter2")),
    ]);
    assert_shown(&[
        ("grafana.ini/server", json!("[server]\nhttp_port = 3000\n")),
        ("extraArgs/[]", json!("--token-file=/var/run/token")),
        ("extraArgs/[]", json!("--secret-name=db")),
        ("config", json!("auth_enabled: false\n")),
        ("config", json!("auth:\n  enabled: true\npassword: \"\"\nexistingSecret: db\nsecretName: tls\n")),
        ("config", json!("password: null\ntokenTTL: 5m\npasswordPolicy: strict\n")),
        ("extraEnv", json!("- name: LOG_LEVEL\n  value: debug\n")),
    ]);
}

#[test]
fn l4_urls_and_connection_strings_with_secrets_are_masked() {
    assert_masked(&[
        (
            "alertmanager/config/global/slack_api_url",
            json!("https://hooks.slack.com/services/T0AB1CD2E/B0FG3HI4J/aBcDeFgHiJkL"),
        ),
        ("notifications/webhookUrl", json!("https://discord.com/api/webhooks/1234567890/AbCdEf-ghIJkl")),
        ("webhook/url", json!("https://api.example.com/hook?token=abc123def456")),
        ("webhook/url", json!("https://api.example.com/v1?client=x&access_token=abc")),
        ("backup/blobUrl", json!("https://acct.blob.core.windows.net/c?sv=2022&sig=AbC%2Bd")),
        ("datasource/url", json!("jdbc:postgresql://db:5432/app?user=app&password=hunter2")),
        ("mssql/connection", json!("Server=db;Database=app;User Id=sa;Password=hunter2;")),
        ("monitor/url", json!("https://hc.example.com/ping/AbC123dEf456GhI789jK0")),
    ]);
    assert_shown(&[
        ("ingress/url", json!("https://demo.example.com/path?page=2&sort=name")),
        ("release/url", json!("https://github.com/org/repo/releases/download/v1.2.3/app-linux-amd64.tar.gz")),
        ("repo/url", json!("https://charts.example.com/kube-prometheus-stack-45")),
        ("db/url", json!("postgres://app@db.local:5432/shop")),
    ]);
}

#[test]
fn l5_wrapped_tokens_headers_and_secure_json_data_are_masked() {
    let b64 = "TUlJRXBBSUJBQUtDQVFFQTBHc2Y0TUlJRXBBSUJBQUtD";
    assert_masked(&[
        ("sso/key", json!(format!("{b64}\n{b64}\nQVFFQTBH\n"))),
        ("sso/key", json!(format!("{b64} {b64} QVFF"))), // folded plain scalar
        ("datasources/httpHeaderValue1", json!("Bearer abcdef0123456789")),
        ("probe/header", json!("Basic dXNlcjpwYXNzd29yZA==")),
        ("github/header", json!("token ghx0123456789abcdef")),
        ("probe/header", json!("Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.c2ln")),
        ("grafana/datasources/[]/secureJsonData/httpHeaderValue1", json!("x")),
    ]);
    assert_shown(&[
        ("docs/note", json!("Token rotation is enabled every hour for 2 users")),
        ("description", json!("Number of replicas for the API server in region 1 and 2 only")),
        ("probe/header", json!("Bearer")),
    ]);
}

#[test]
fn l6_tokens_with_dots_tildes_and_colons_are_masked_hosts_and_images_are_not() {
    assert_masked(&[
        ("vault/token", json!("plain")), // the key alone
        ("injector/agentDefaults/note", json!("hvs.CAESIJ1kQ2xR3sT4uV5wX6yZ7aB8cD9eF0gH1iJ2kL3mN4oP5qR")),
        ("smtp/apikey2", json!("SG.aBcDeFgHiJkLmNoPqRsTuV.wXyZ0123456789aBcDeFgHiJkLmNoPqRsTuVwXyZ01")), // SendGrid
        ("azure/clientSecretValue", json!("abc8Q~xYz1AbCdEfGhIjKlMnOpQrStUvWxYz0123")),
        ("tfc/note", json!("AbCdEfGhIjKlMn.atlasv1.0123456789aBcDeFgHiJkLmNoPqRsTuVwXyZ0123456789")),
        ("rancher/note", json!("token-x7k2m:abcdefghijklmnopqrstuvwxyz0123456789abcdefghijklmnopqr")),
    ]);
    assert_shown(&[
        ("image/full", json!("ghcr.io/org/team/image-name:v1.2.3-20240101")),
        ("image/full", json!("registry.example.com:5000/Team/App:V1.2.3-beta4567890")),
        ("service/host", json!("MyService2.Production.Example.com")),
        ("service/host", json!("demo.example.com:8443")),
        ("job/schedule", json!("2024-01-01T00:00:00.000Z")),
        ("logging/class", json!("org.apache.kafka.common.security.plain.PlainLoginModule")),
    ]);
}

#[test]
fn l7_dashed_names_and_uuids_are_shown_known_prefixes_are_masked() {
    assert_masked(&[
        ("mailgun/note", json!("key-3ax6xnjp29jd6fds4gc373sgvjxteol0")),
        ("x/a", json!("glpat-xY3zA9bC")),
        ("x/b", json!("glrt-t1_AbCdEf")),
        ("x/c", json!("ghp_aB3dE6gH")),
        ("x/d", json!("gho_aB3dE6gH")),
        ("x/e", json!("ghs_aB3dE6gH")),
        ("x/f", json!("xoxb-1234-5678")),
        ("x/g", json!("xoxp-1234-5678")),
        ("x/h", json!("xoxa-1234-5678")),
        ("x/i", json!("sk-proj-abc123")),
        ("x/j", json!("AKIAIOSFODNN7EXAMPLE")),
        ("x/k", json!("hvs.CAESIabc")),
    ]);
    assert_shown(&[
        ("service/name", json!("my-service-eu-west-1")),
        ("service/name", json!("my-service-name-for-production-in-eu-west-1")),
        ("cluster/id", json!("550e8400-e29b-41d4-a716-446655440000")),
        ("x/skip", json!("sk-")),
        ("x/task", json!("task-runner")),
    ]);
}

#[test]
fn l8_more_secret_names_and_htpasswd_hashes_are_masked() {
    assert_masked(&[
        ("parse/masterKey", json!("plain")),
        ("enterprise/licenseKey", json!("plain")),
        ("enterprise/license", json!("plain")),
        ("laravel/appKey", json!("plain")),
        ("alertmanager/config/receivers/[]/pagerduty_configs/[]/routing_key", json!("plain")),
        ("alertmanager/config/receivers/[]/pagerduty_configs/[]/service_key", json!("plain")),
        ("pagerduty/integrationKey", json!("plain")),
        ("twitter/consumerKey", json!("plain")),
        ("ingress/basicAuth", json!("plain")),
        ("app/sentryDsn", json!("plain")),
        ("extraEnv/SENTRY_DSN", json!("plain")),
        ("registry/htpasswd", json!("plain")),
        ("users/admin", json!("admin:$apr1$H6uskkkW$IgXLP6ewTrSuBkTrqE8wj/")),
        ("users/admin", json!("admin:$2y$05$abcdefghijklmnopqrstuv")),
        ("users/root", json!("$6$saltsalt$hash")),
    ]);
}

#[test]
fn names_of_secrets_flags_and_null_are_shown_numbers_masked() {
    assert_shown(&[
        ("auth/existingSecret", json!("db")), // bitnami: a Secret's name
        ("existingSecret", json!("db")),
        ("auth/existingSecretPasswordKey", json!("password")),
        ("existingSecretPasswordKey", json!("password")),
        ("serviceAccount/automountServiceAccountToken", json!(false)),
        ("auth/enabled", json!(true)),
        ("usePasswordFiles", json!(true)),
        ("password", json!(null)),
        ("tls/secretName", json!("web-tls")),
        ("vault/tokenTTL", json!("1h")),
        ("keycloak/passwordPolicy", json!("length(12)")),
        ("generator/passwordLength", json!(32)),
        ("tls/keyRef", json!("tls.key")),
        ("env/[]/valueFrom/secretKeyRef/key", json!("password")),
        ("env/[]/valueFrom/secretKeyRef/name", json!("db")),
        ("ingress/host", json!("demo.example.com")),
        ("resources/limits/memory", json!("512Mi")),
        ("image/repository", json!("ghcr.io/org/app")),
        ("cluster/uuid", json!("550e8400-e29b-41d4-a716-446655440000")),
    ]);
    assert_masked(&[("password", json!(1234)), ("auth/port", json!(5432)), ("redis/token", json!(1.5))]);
}

#[test]
fn key_names_lose_trailing_digits_and_value_cookies_passphrases_account_keys_mask() {
    assert_masked(&[
        ("server/dev/devRootTokenValue", json!("root")), // vault
        ("rootTokenValue", json!("s.9xQ2LmP7")),
        ("datadog/apiKeyValue", json!("plain")),
        ("auth/token2", json!("plain")),
        ("secretAccessKeyValue", json!("plain")),
        ("erlangCookie", json!("SWQOKODSQALRPCLNMEQG")), // rabbitmq
        ("extraEnvVars/RABBITMQ_ERLANG_COOKIE", json!("plain")),
        ("gpg/gpgPassphrase", json!("correct horse battery")), // flux/argo signing
        ("azure/storageAccountKey", json!("plain")),
        ("backup/connection", json!("DefaultEndpointsProtocol=https;AccountName=acct;AccountKey=Zm9v;")),
    ]);
    assert_shown(&[("value", json!("plain")), ("values", json!("plain")), ("replicas2", json!("x"))]);
}

#[test]
fn a_flags_value_after_a_space_or_in_the_next_list_item_is_masked() {
    assert_masked(&[
        ("controller/extraArgs", json!("--log-level=info --oidc-client-secret Tr0ub4dor")), // dex/oauth2-proxy
        ("server/extraArgs", json!("-password Tr0ub4dor")),
    ]);
    assert_shown(&[
        ("extraArgs", json!("--enable-leader-election --health-probe-bind-address=0")),
        ("extraArgs", json!("--v=2 --logtostderr")),
        ("javaOpts", json!("-Xms512m -Xmx2048m -XX:+UseG1GC")),
    ]);
    // oauth2-proxy `extraArgs: ["--client-secret", "x"]`.
    let got = shown_in(
        Secrets,
        json!({"extraArgs": ["--client-secret", "Tr0ub4dor", "--token", "abc", "--upstream", "http://x", "--auth", true]}),
    );
    assert_eq!(
        got["extraArgs"],
        json!(["--client-secret", MASK, "--token", MASK, "--upstream", "http://x", "--auth", true])
    );
    let (a, b) = values_pair(json!({"args": ["--token", "old"]}), json!({"args": ["--token", "new"]}));
    let doc = compare_doc(&a, &b, false, Secrets);
    assert!(doc.contains("  - args[1]: ••••") && doc.contains("  + args[1]: ••••"), "{doc}");
    let (a, b) = values_pair(json!({}), json!({"args": ["--token", "new"]}));
    assert!(compare_doc(&a, &b, false, Secrets).contains("  + args[1]: ••••"));
}

#[test]
fn more_hashes_and_token_prefixes_are_masked() {
    assert_masked(&[
        ("users/admin", json!("admin:{SHA}W6ph5Mm5Pz8GgiULbPgzG37mj9g=")), // registry htpasswd
        ("ldap/hash", json!("{SSHA}abcdefgh")),
        ("users/root", json!("$1$salt$hash")),
        ("users/root", json!("$5$rounds=5000$salt$hash")),
        ("users/root", json!("$y$j9T$salt$hash")),
        ("auth/hash", json!("$argon2id$v=19$m=65536,t=3,p=4$c29tZQ$Rdes")),
        ("x/a", json!("gldt-AbCdEf123456")),
        ("x/b", json!("glptt-abcdef123")),
        ("x/c", json!("xapp-1-A0123-4567-abcdef")),
        ("x/d", json!("xoxe.xoxp-1-Mi0yLTEy")),
        ("x/e", json!("rk_live_51HxYzAbCdEf")),
        ("x/f", json!("rk_test_51HxYzAbCdEf")),
        ("x/g", json!("sk_live_51HxYzAbCdEf")),
        ("x/h", json!("hvb.AAAAAQJqtzO0Fn3x")),
        ("x/i", json!("ghu_AbCdEf123456")),
        ("x/j", json!("ghr_AbCdEf123456")),
    ]);
}

#[test]
fn an_env_pair_masks_its_value_outside_a_list_too() {
    let got = shown_in(
        Secrets,
        json!({
            "envObj": {"name": "DB_PASSWORD", "value": "pw999abc"},
            "envNested": [{"envVar": {"name": "DB_PASSWORD", "value": "pw123abc"}}],
            "plain": {"name": "LOG_LEVEL", "value": "debug"},
        }),
    );
    assert_eq!(got["envObj"]["value"], json!(MASK));
    assert_eq!(got["envNested"][0]["envVar"]["value"], json!(MASK));
    assert_eq!(got["plain"]["value"], "debug");
}

#[test]
fn a_tokens_url_user_and_a_colon_path_segment_are_masked() {
    assert_masked(&[
        ("argocd/repo/url", json!("https://ghp_AbCdEf0123456789@github.com/o/r")),
        ("app/errorReporting", json!("https://0123456789abcdef0123456789abcdef@o123.ingest.sentry.io/456")),
        (
            "alertmanager/telegram/url",
            json!("https://api.telegram.org/bot123456789:AAHdqTcvCH1vGWJxfSeofSAs0K5PALDsaw/sendMessage"),
        ),
    ]);
    assert_shown(&[
        ("repo/url", json!("https://git@github.com/o/r")),
        ("repo/ssh", json!("ssh://git@github.com:22/o/r")),
        ("otel/endpoint", json!("http://mimir-distributor.mimir.svc:8080/api/v1/push")),
    ]);
}

#[test]
fn flags_paths_arns_dashed_sk_names_and_cert_keys_are_shown() {
    assert_shown(&[
        ("args", json!("--enable-leader-election --leader-elect-resource-name=abcdefgh01234567")),
        ("persistence/mountPath", json!("/var/lib/postgresql/data/pgdata1/AbCdEfGh0123456789")),
        ("serviceAccount/roleArn", json!("arn:aws:iam::123456789012:role/eks-AppRole-1A2B3C4D5E6F")),
        ("clusterName", json!("sk-cluster-01")),
        ("cluster/name", json!("sk-prod-eu-west-1-ab")),
        ("cert/duration", json!("2160h")),
        ("certificate/issuerRef/name", json!("letsencrypt")),
        ("cert", json!("web-tls")),
    ]);
    assert_masked(&[
        ("x/slack", json!("xoxb-1234-5678")),
        ("x/openai", json!("sk-proj-AbCdEf123")),
        ("tls/cert", json!("-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n")),
    ]);
}
