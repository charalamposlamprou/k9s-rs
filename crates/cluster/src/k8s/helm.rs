//! Helm releases, read from Helm's own records: Secrets labelled
//! `owner=helm` whose `release` is base64 of gzipped JSON. No `helm` binary
//! runs. A record holds the release's values, which may be secrets: lists
//! keep only the chart's name and versions and the revision's status,
//! description and time; manifests, notes and values are decoded for the
//! view that asks and are masked unless revealed. Nothing here is logged.

use std::io::Read as _;
use std::sync::LazyLock;

use anyhow::{Context as _, Result};
use base64::Engine as _;
use model::feed::HelmRelease;
use regex::Regex;
use serde_json::Value;

/// What stands for a hidden value.
pub const MASK: &str = "••••";

/// The release JSON in a record.
pub fn decode(secret: &Value) -> Result<Value> {
    let data = secret["data"]["release"].as_str().context("no release in the record")?;
    let b64 = base64::engine::general_purpose::STANDARD;
    // The Secret's own base64, then Helm's.
    let inner = b64.decode(data).context("record is not base64")?;
    let mut bytes = b64.decode(inner).context("release is not base64")?;
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        flate2::read::GzDecoder::new(bytes.as_slice())
            .read_to_end(&mut out)
            .context("release does not gunzip")?;
        bytes = out;
    }
    serde_json::from_slice(&bytes).context("release is not JSON")
}

/// The record's revision as a list shows it; `-` where it doesn't decode.
pub fn summary(secret: &Value) -> HelmRelease {
    let labels = &secret["metadata"]["labels"];
    let label = |k: &str| labels[k].as_str().unwrap_or("-").to_string();
    let mut r = HelmRelease {
        name: label("name"),
        namespace: secret["metadata"]["namespace"].as_str().unwrap_or_default().to_string(),
        revision: labels["version"].as_str().and_then(|v| v.parse().ok()).unwrap_or(0),
        status: label("status"),
        chart: "-".into(),
        app_version: "-".into(),
        updated: None,
        description: "-".into(),
    };
    if let Ok(release) = decode(secret) {
        let meta = &release["chart"]["metadata"];
        let s = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(String::from);
        if let (Some(name), Some(version)) = (s(&meta["name"]), s(&meta["version"])) {
            r.chart = format!("{name}-{version}");
        }
        r.app_version = s(&meta["appVersion"]).unwrap_or_else(|| "-".into());
        r.description = s(&release["info"]["description"]).unwrap_or_else(|| "-".into());
        r.updated = s(&release["info"]["last_deployed"])
            .and_then(|t| t.parse::<k8s_openapi::jiff::Timestamp>().ok())
            .map(|t| t.as_second());
        if let Some(status) = s(&release["info"]["status"]) {
            r.status = status;
        }
    }
    r
}

/// Every object Helm deployed, as rendered; each Secret's `data` and
/// `stringData` values masked unless `reveal`.
pub fn manifest(release: &Value, reveal: bool) -> String {
    let text = release["manifest"].as_str().unwrap_or_default();
    if reveal {
        return text.to_string();
    }
    let mut out = Vec::new();
    for doc in split_docs(text) {
        let secret = doc.lines().any(|l| l.trim_end() == "kind: Secret");
        if !secret {
            out.push(doc.to_string());
            continue;
        }
        let mut lines = Vec::new();
        let mut under: Option<usize> = None;
        for line in doc.lines() {
            let indent = line.len() - line.trim_start().len();
            match under {
                Some(level) if indent > level && !line.trim().is_empty() => {
                    match line.find(':') {
                        Some(colon) => lines.push(format!("{}: {MASK}", &line[..colon])),
                        None => lines.push(format!("{}{MASK}", &line[..indent])),
                    }
                    continue;
                }
                Some(_) if line.trim().is_empty() => {}
                _ => under = None,
            }
            let key = line.trim();
            if key == "data:" || key == "stringData:" {
                under = Some(indent);
            }
            lines.push(line.to_string());
        }
        out.push(lines.join("\n"));
    }
    out.join("\n---")
}

fn split_docs(text: &str) -> Vec<&str> {
    text.split("\n---").collect()
}

/// The chart's notes; any value set for the revision (a string of 6+
/// characters, or its base64) that they print is masked unless `reveal`.
pub fn notes(release: &Value, reveal: bool) -> String {
    let notes = release["info"]["notes"].as_str().unwrap_or_default();
    if notes.trim().is_empty() {
        return "(no notes)".into();
    }
    if reveal {
        return notes.to_string();
    }
    let mut secrets = Vec::new();
    collect_strings(&release["config"], &mut secrets);
    let b64 = base64::engine::general_purpose::STANDARD;
    let mut out = notes.to_string();
    let mut all: Vec<String> = secrets.iter().filter(|s| s.chars().count() >= 6).cloned().collect();
    all.extend(all.clone().iter().map(|s| b64.encode(s)));
    all.sort_by_key(|s| std::cmp::Reverse(s.len()));
    for s in all {
        out = out.replace(&s, MASK);
    }
    out
}

fn collect_strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::String(s) => out.push(s.clone()),
        Value::Array(items) => items.iter().for_each(|i| collect_strings(i, out)),
        Value::Object(map) => map.values().for_each(|i| collect_strings(i, out)),
        _ => {}
    }
}

/// The values set for the revision (`helm get values`), or with `computed`
/// the chart's defaults with them merged in; what looks like a secret
/// masked unless `reveal`.
pub fn values(release: &Value, computed: bool, reveal: bool) -> Result<String> {
    let user = release["config"].clone();
    let mut v = if computed {
        let mut defaults = release["chart"]["values"].clone();
        merge(&mut defaults, &user);
        defaults
    } else {
        user
    };
    if v.is_null() || v.as_object().is_some_and(|m| m.is_empty()) {
        return Ok("{}".into());
    }
    if !reveal {
        mask(&mut v, false);
    }
    Ok(yaml_serde::to_string(&v)?)
}

/// Helm's merge: maps merge, anything else is replaced, `null` removes.
fn merge(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                if v.is_null() {
                    b.remove(k);
                } else if let Some(existing) = b.get_mut(k) {
                    merge(existing, v);
                } else {
                    b.insert(k.clone(), v.clone());
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// Masks secrets in place: everything under a secret-looking key, the
/// value beside an env pair's secret-looking name, the item after a
/// `--token`-style item, and values that look like secrets whatever the key.
pub fn mask(v: &mut Value, all: bool) {
    match v {
        Value::Object(map) => {
            let env_secret = map.get("name").and_then(Value::as_str).is_some_and(secret_key);
            for (k, child) in map.iter_mut() {
                let under = all || secret_key(k) || (env_secret && k == "value");
                mask(child, under);
            }
        }
        Value::Array(items) => {
            let mut next_secret = false;
            for item in items.iter_mut() {
                let flag = item.as_str().and_then(|s| s.strip_prefix("--")).is_some_and(secret_key);
                mask(item, all || next_secret);
                next_secret = flag;
            }
        }
        Value::String(s) => {
            if all || secret_value(s) {
                *s = MASK.into();
            }
        }
        Value::Number(_) if all => *v = MASK.into(),
        _ => {}
    }
}

const EXACT: &[&str] = &[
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
    "basicauth",
    "dsn",
    "connectionstring",
    "cookie",
    "salt",
    "jwt",
    "tlskey",
    "sshkey",
    "securejsondata",
    "masterkey",
    "license",
    "licensekey",
    "appkey",
    "servicekey",
    "secretkeybase",
    "sig",
    "signature",
];
const SUFFIX: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "accesskey",
    "privatekey",
    "credentials",
    "connectionstring",
    "secretkey",
    "masterkey",
    "signingkey",
    "licensekey",
    "fernetkey",
    "hmackey",
    "encryptionkey",
    "sshkey",
    "tlskey",
    "routingkey",
    "integrationkey",
    "consumerkey",
    "secretkeybase",
    "bindpw",
    "passphrase",
    "accountkey",
    "dsn",
];
const LAST_WORD: &[&str] = &[
    "pass",
    "pwd",
    "pw",
    "password",
    "passwords",
    "passwd",
    "secret",
    "secrets",
    "token",
    "tokens",
    "credential",
    "credentials",
    "cookie",
];

/// Whether a key names a secret: by its normalised form, its ending, or
/// its last word (`adminPwd`, `DB_PASS`).
pub fn secret_key(key: &str) -> bool {
    let lower = key.to_lowercase();
    if lower.starts_with("existing") || lower.ends_with("pullsecrets") {
        return false;
    }
    let mut norm: String = lower.chars().filter(|c| !matches!(c, '-' | '_' | '.')).collect();
    norm = norm.trim_end_matches(|c: char| c.is_ascii_digit()).to_string();
    for tail in ["values", "value"] {
        if norm.len() > tail.len()
            && let Some(rest) = norm.strip_suffix(tail)
        {
            norm = rest.to_string();
            break;
        }
    }
    if matches!(norm.as_str(), "key" | "name" | "value" | "") {
        return false;
    }
    if EXACT.contains(&norm.as_str()) || SUFFIX.iter().any(|s| norm.ends_with(s)) {
        return true;
    }
    last_word(key).is_some_and(|w| LAST_WORD.contains(&w.as_str()))
}

/// The last word of `camelCase`, `kebab-case`, `snake_case` or `dot.case`.
fn last_word(key: &str) -> Option<String> {
    let tail = key.rsplit(['-', '_', '.']).next()?;
    let start = tail
        .char_indices()
        .filter(|(_, c)| c.is_uppercase())
        .map(|(i, _)| i)
        .next_back()
        .unwrap_or(0);
    let word = &tail[start..];
    // `DB_PASS`: all capitals is one word.
    let word = if tail.chars().all(|c| !c.is_lowercase()) { tail } else { word };
    Some(word.to_lowercase())
}

const PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghs_",
    "ghu_",
    "ghr_",
    "github_pat_",
    "glpat-",
    "glrt-",
    "gldt-",
    "glptt-",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxe",
    "xapp-",
    "sk_live_",
    "sk_test_",
    "rk_live_",
    "rk_test_",
    "npm_",
    "SG.",
    "AKIA",
    "hvs.",
    "hvb.",
];
const HASHES: &[&str] =
    &["$2a$", "$2b$", "$2y$", "$apr1$", "$1$", "$5$", "$6$", "$y$", "$argon2", "{SHA}", "{SSHA}"];

static JWT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"eyJ[A-Za-z0-9_-]+\.eyJ[A-Za-z0-9_-]+\.").expect("regex"));
static URL_PASSWORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[a-z][a-z0-9+.-]*://[^/\s:@]+:[^/\s@]+@").expect("regex"));
static WEBHOOK: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"hooks\.slack\.com/services/|discord(app)?\.com/api/webhooks/").expect("regex")
});
static AUTH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^(?i)(bearer|basic|token)\s+\S{8,}$").expect("regex"));
static SETTING: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)(?:^|[\s;?&,{])["']?(?:--)?([A-Za-z][A-Za-z0-9_.\-]*)["']?\s*[:=]\s*["']?([^"'\s,;&}]*)"#)
        .expect("regex")
});
static UUID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$")
        .expect("regex")
});

/// Whether a value looks like a secret whatever its key.
pub fn secret_value(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() {
        return false;
    }
    if t.contains("-----BEGIN")
        || JWT.is_match(t)
        || URL_PASSWORD.is_match(t)
        || WEBHOOK.is_match(t)
    {
        return true;
    }
    if HASHES.iter().any(|h| t.starts_with(h)) || AUTH.is_match(t) {
        return true;
    }
    if PREFIXES.iter().any(|p| t.starts_with(p)) {
        return true;
    }
    // `sk-…`, but not a lower-case dashed name like `sk-cluster-01`.
    if t.starts_with("sk-")
        && !t.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
    {
        return true;
    }
    // A config that sets a secret-looking key.
    if t.contains(['=', ':']) {
        for c in SETTING.captures_iter(t) {
            let value = &c[2];
            if secret_key(&c[1]) && !matches!(value, "" | "true" | "false" | "null" | "\"\"") {
                return true;
            }
        }
    }
    random_token(t)
}

/// 32+ characters of letters and digits mixed with `+/=_-`, that isn't a
/// lower-case dashed name, a UUID, a path or an ARN.
fn random_token(t: &str) -> bool {
    let s: String = t.split_whitespace().collect();
    if s.len() < 32 || s.starts_with('/') || s.starts_with("arn:") || UUID.is_match(&s) {
        return false;
    }
    if !s.chars().all(|c| c.is_ascii_alphanumeric() || "+/=_-".contains(c)) {
        return false;
    }
    let lower_dashed = s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let letters = s.chars().any(|c| c.is_ascii_alphabetic());
    let digits = s.chars().any(|c| c.is_ascii_digit());
    letters && digits && !lower_dashed
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write as _;

    fn record(release: &Value) -> Value {
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(release.to_string().as_bytes()).unwrap();
        let b64 = base64::engine::general_purpose::STANDARD;
        let helm = b64.encode(gz.finish().unwrap());
        json!({
            "metadata": {"namespace": "shop", "labels": {"name": "web", "owner": "helm", "status": "deployed", "version": "3"}},
            "data": {"release": b64.encode(helm)}
        })
    }

    fn release() -> Value {
        json!({
            "name": "web",
            "info": {"status": "deployed", "description": "Upgrade complete", "last_deployed": "2026-12-26T10:00:00Z",
                     "notes": "Log in with admin / hunter2pass, or token aHVudGVyMnBhc3M="},
            "chart": {"metadata": {"name": "web", "version": "1.2.0", "appVersion": "2.0"},
                      "values": {"image": {"tag": "1.0"}, "replicas": 1, "db": {"host": "db"}}},
            "config": {"image": {"tag": "2.0"}, "db": {"password": "hunter2pass"}, "replicas": null},
            "manifest": "---\nkind: Secret\nmetadata:\n  name: web\ndata:\n  password: aHVudGVy\n  user: YWRtaW4=\ntype: Opaque\n---\nkind: Service\nmetadata:\n  name: web"
        })
    }

    #[test]
    fn a_record_decodes_to_its_summary() {
        let r = summary(&record(&release()));
        assert_eq!(
            (
                r.name.as_str(),
                r.revision,
                r.status.as_str(),
                r.chart.as_str(),
                r.app_version.as_str()
            ),
            ("web", 3, "deployed", "web-1.2.0", "2.0")
        );
        assert_eq!(r.description, "Upgrade complete");
        assert!(r.updated.is_some());
        let mut broken = record(&release());
        broken["data"]["release"] = "bm90IGJhc2U2NA==".into();
        assert_eq!(summary(&broken).chart, "-", "a record that doesn't decode shows -");
    }

    #[test]
    fn manifests_mask_secret_data_only() {
        let text = manifest(&release(), false);
        assert!(text.contains("  password: ••••") && text.contains("  user: ••••"), "{text}");
        assert!(text.contains("type: Opaque") && text.contains("kind: Service"));
        assert!(manifest(&release(), true).contains("aHVudGVy"));
    }

    #[test]
    fn notes_mask_the_values_set_and_their_base64() {
        let text = notes(&release(), false);
        assert_eq!(text, "Log in with admin / ••••, or token ••••");
    }

    #[test]
    fn values_mask_by_key_and_merge_when_computed() {
        let user = values(&release(), false, false).unwrap();
        assert!(user.contains("password: ••••") && user.contains("tag: '2.0'"), "{user}");
        let computed = values(&release(), true, false).unwrap();
        assert!(computed.contains("host: db") && computed.contains("tag: '2.0'"), "{computed}");
        assert!(!computed.contains("replicas"), "null removes: {computed}");
        assert!(values(&release(), false, true).unwrap().contains("hunter2pass"));
    }

    #[test]
    fn secret_keys() {
        for k in [
            "password",
            "adminPwd",
            "DB_PASS",
            "rootTokenValue",
            "token2",
            "erlangCookie",
            "clientSecret",
            "apiKey",
        ] {
            assert!(secret_key(k), "{k}");
        }
        for k in [
            "existingSecret",
            "imagePullSecrets",
            "key",
            "name",
            "host",
            "passive",
            "tokenizer",
            "replicas",
        ] {
            assert!(!secret_key(k), "{k}");
        }
    }

    #[test]
    fn secret_values() {
        for v in [
            "-----BEGIN RSA PRIVATE KEY-----",
            "postgres://u:p4ss@db:5432/x",
            "Bearer abcdefgh1234",
            "ghp_abc",
            "AKIAIOSFODNN7EXAMPLE",
            "$2b$10$abcdefghijk",
            "user=x\npassword=hunter2",
            "Xb7kQ9mZ2pL4vN8rT1yW6sD3fG5hJ0aE",
            "https://hooks.slack.com/services/T0/B0/x",
        ] {
            assert!(secret_value(v), "{v}");
        }
        for v in [
            "nginx:1.27-alpine",
            "sk-cluster-01",
            "my-long-lower-case-dashed-name-of-a-thing",
            "123e4567-e89b-12d3-a456-426614174000",
            "/var/lib/data/some/long/path/that/goes/on",
            "enabled: true",
            "hello world",
        ] {
            assert!(!secret_value(v), "{v}");
        }
    }

    #[test]
    fn env_pairs_and_flags_are_masked() {
        let mut v = json!({"env": [{"name": "API_TOKEN", "value": "x"}, {"name": "LOG", "value": "debug"}],
                           "args": ["--token", "abc", "--verbose"]});
        mask(&mut v, false);
        assert_eq!(v["env"][0]["value"], MASK);
        assert_eq!(v["env"][1]["value"], "debug");
        assert_eq!(v["args"], json!(["--token", MASK, "--verbose"]));
    }
}
