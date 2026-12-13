//! One revision of a Helm release in full: what Helm deployed (its
//! manifest), the chart's notes and the values, decoded from the
//! revision's record only when a view asks for them, and shown with every
//! value and every Secret's values masked until revealed.
//!
//! None of it is logged, and [`ReleaseDetail`]'s `Debug` prints none of it.

use std::collections::{BTreeSet, HashMap};
use std::sync::LazyLock;

use base64::Engine;
use kube::core::DynamicObject;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{decode_json, release_of};
use crate::config::HelmValues;
use crate::model::drift::line_diff;

/// What a masked value shows.
const MASK: &str = "••••";

/// The shortest of the user's strings the notes hide: shorter ones match
/// too much ordinary text.
const MIN_HIDDEN: usize = 6;

const NO_NOTES: &str = "(no notes)";
const NO_VALUES: &str = "(no values)";
const NO_MANIFEST: &str = "(no manifest)";
const NO_DIFFERENCES: &str = "No differences.";
const UNREADABLE: &str = "# (not readable as YAML: hidden until revealed)\n";
const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// A revision's manifest, notes and values: decoded on demand, kept only
/// while it is shown. Its content is reachable only through the documents
/// below, masked unless revealed.
pub struct ReleaseDetail {
    pub namespace: String,
    pub release: String,
    pub revision: i64,
    /// The rendered objects, as Helm stored them (multi-document YAML).
    manifest: String,
    notes: String,
    /// What the user set (`config`): `{}` when nothing.
    values: Value,
    /// The chart's defaults (`chart.values`): `{}` when none.
    defaults: Value,
}

/// Its content may be secrets: never printed.
impl std::fmt::Debug for ReleaseDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReleaseDetail")
            .field("namespace", &self.namespace)
            .field("release", &self.release)
            .field("revision", &self.revision)
            .field("content", &format_args!("<manifest, notes and values redacted>"))
            .finish()
    }
}

/// The fields of a release record a detail reads; serde skips the rest
/// (the chart's templates and files, hooks) without keeping them.
#[derive(Deserialize)]
struct DetailRecord {
    name: Option<String>,
    namespace: Option<String>,
    version: Option<i64>,
    manifest: Option<String>,
    info: Option<DetailInfo>,
    config: Option<Value>,
    chart: Option<DetailChart>,
}

#[derive(Deserialize)]
struct DetailInfo {
    notes: Option<String>,
}

#[derive(Deserialize)]
struct DetailChart {
    values: Option<Value>,
}

/// `v`, or `{}` when it is nothing.
fn or_empty(v: Option<Value>) -> Value {
    v.filter(|v| !v.is_null()).unwrap_or_else(|| Value::Object(Map::new()))
}

/// A release record's revision in full; `None` when it doesn't decode (as
/// the release list's decoding, the same 64 MiB cap).
pub fn decode_detail(record: &DynamicObject) -> Option<ReleaseDetail> {
    let r: DetailRecord = decode_json(record)?;
    if r.manifest.is_none() && r.info.is_none() && r.config.is_none() && r.chart.is_none() {
        return None;
    }
    let (namespace, release, revision) = match release_of(record) {
        Some((ns, name, version)) => (ns.to_owned(), name.to_owned(), version),
        None => (r.namespace.unwrap_or_default(), r.name.unwrap_or_default(), r.version.unwrap_or_default()),
    };
    Some(ReleaseDetail {
        namespace,
        release,
        revision,
        manifest: r.manifest.unwrap_or_default(),
        notes: r.info.and_then(|i| i.notes).unwrap_or_default(),
        values: or_empty(r.config),
        defaults: or_empty(r.chart.and_then(|c| c.values)),
    })
}

/// `manifest: web rev 3`.
pub fn manifest_title(release: &str, revision: i64) -> String {
    format!("manifest: {release} rev {revision}")
}

/// `notes: web rev 3`.
pub fn notes_title(release: &str, revision: i64) -> String {
    format!("notes: {release} rev {revision}")
}

/// `values: web rev 3 (user)`, or `(computed)`.
pub fn values_title(release: &str, revision: i64, computed: bool) -> String {
    format!("values: {release} rev {revision} ({})", if computed { "computed" } else { "user" })
}

/// `compare: web rev 2 → 3`.
pub fn compare_title(release: &str, a: i64, b: i64) -> String {
    format!("compare: {release} rev {a} → {b}")
}

/// What comparing `release`'s `revision` with the one before it says when
/// there is none.
pub fn no_previous(release: &str, revision: i64) -> String {
    format!("{release} rev {revision} has no earlier revision to compare it with (space marks two to compare).")
}

/// The chart's rendered notes, or `(no notes)`; unless `reveal`, every
/// string the user set (of 6 characters or more), and its base64, masked
/// wherever the notes print it.
pub fn notes_doc(d: &ReleaseDetail, reveal: bool) -> String {
    if d.notes.trim().is_empty() {
        return NO_NOTES.to_owned();
    }
    let mut notes = d.notes.trim_end().to_owned();
    if !reveal {
        let mut secrets = Vec::new();
        user_strings(&d.values, &mut secrets);
        secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
        secrets.dedup();
        for s in secrets {
            notes = notes.replace(&s, MASK);
        }
    }
    notes
}

/// The strings among `v`'s leaves long enough to be worth hiding, each
/// also as base64 (as a Secret's `data` would print it).
fn user_strings(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Object(map) => map.values().for_each(|v| user_strings(v, out)),
        Value::Array(items) => items.iter().for_each(|v| user_strings(v, out)),
        Value::String(s) if s.chars().count() >= MIN_HIDDEN => {
            out.push(base64::engine::general_purpose::STANDARD.encode(s));
            out.push(s.clone());
        }
        _ => {}
    }
}

/// Every object Helm deployed: revealed, as Helm stored it; else each
/// Secret's `data`/`stringData` values masked (the Secret re-written, its
/// `# Source:` line kept) and any document that isn't YAML hidden.
pub fn manifest_doc(d: &ReleaseDetail, reveal: bool) -> String {
    if d.manifest.trim().is_empty() {
        return NO_MANIFEST.to_owned();
    }
    if reveal {
        return d.manifest.clone();
    }
    documents(&d.manifest).into_iter().map(|doc| format!("---\n{}", masked_document(doc).0)).collect()
}

/// The user's values (`computed` false) or the chart's defaults with them
/// merged in (as Helm does: maps merge deeply, anything else, lists too,
/// is replaced; a user `null` removes the key), as YAML; unless `reveal`,
/// every key kept and what `mode` hides masked (see [`shown`]).
pub fn values_doc(d: &ReleaseDetail, computed: bool, reveal: bool, mode: HelmValues) -> String {
    let mut v = if computed { merged(&d.defaults, &d.values) } else { d.values.clone() };
    if v.as_object().is_some_and(Map::is_empty) {
        return NO_VALUES.to_owned();
    }
    if !reveal {
        mask_values(&mut v, Slot::root(mode));
    }
    // The error may quote a value: never shown.
    serde_saphyr::to_string(&v).unwrap_or_else(|_| "(the values can't be shown as YAML)".to_owned())
}

/// What changed from `a` to `b`: the user's values by path (`- db.password:
/// ••••`, `+ …`) and the manifest by object (`Kind ns/name`: `added`,
/// `removed` or a line diff of its YAML), values and Secret values masked
/// unless `reveal`; `No differences.` when nothing did.
pub fn compare_doc(a: &ReleaseDetail, b: &ReleaseDetail, reveal: bool, mode: HelmValues) -> String {
    let mut values = Vec::new();
    diff_values(Some(&a.values), Some(&b.values), "", Slot::root(mode), reveal, &mut values);
    let manifest = diff_manifests(&a.manifest, &b.manifest, reveal);
    let mut out = Vec::new();
    if !values.is_empty() {
        out.push("Values (user)".to_owned());
        out.extend(values);
    }
    if !manifest.is_empty() {
        if !out.is_empty() {
            out.push(String::new());
        }
        out.push("Manifest".to_owned());
        out.extend(manifest);
    }
    if out.is_empty() { NO_DIFFERENCES.to_owned() } else { out.join("\n") }
}

/// `user` merged into `defaults`, as Helm coalesces values.
fn merged(defaults: &Value, user: &Value) -> Value {
    match (defaults, user) {
        (Value::Object(d), Value::Object(u)) => {
            let mut out = d.clone();
            for (k, uv) in u {
                if uv.is_null() {
                    out.remove(k);
                    continue;
                }
                let v = match out.get(k) {
                    Some(dv) => merged(dv, uv),
                    None => uv.clone(),
                };
                out.insert(k.clone(), v);
            }
            Value::Object(out)
        }
        (d, Value::Null) => d.clone(),
        (_, u) => u.clone(),
    }
}

/// Every scalar, at any depth, as [`MASK`]; maps and lists stay.
fn mask_leaves(v: &mut Value) {
    match v {
        Value::Object(map) => map.values_mut().for_each(mask_leaves),
        Value::Array(items) => items.iter_mut().for_each(mask_leaves),
        leaf => *leaf = Value::String(MASK.to_owned()),
    }
}

/// Where a value sits in the values: its key, its parent's key (neither for
/// a list's item), whether the key is at the top level, and whether its
/// name, an ancestor's or the flag before it says it is a secret.
#[derive(Clone, Copy)]
struct Slot<'a> {
    mode: HelmValues,
    key: Option<&'a str>,
    parent: Option<&'a str>,
    top: bool,
    root: bool,
    secret: bool,
}

impl<'a> Slot<'a> {
    fn root(mode: HelmValues) -> Slot<'static> {
        Slot { mode, key: None, parent: None, top: false, root: true, secret: false }
    }

    /// A list's item; `after_flag`: the item before it is a flag naming a
    /// secret (`--token`), so this one is its value.
    fn item(self, after_flag: bool) -> Slot<'static> {
        let secret = self.secret || (after_flag && self.mode == HelmValues::Secrets);
        Slot { mode: self.mode, key: None, parent: None, top: false, root: false, secret }
    }

    /// `key`'s slot in an object; `named_secret`: whether the object (either
    /// of the pair, when comparing) has a `name` that looks secret, so its
    /// `value` is masked (an env pair).
    fn child(self, key: &'a str, named_secret: bool) -> Slot<'a> {
        let secrets = self.mode == HelmValues::Secrets;
        let secret = if secrets && names_existing(key) {
            false
        } else {
            self.secret || (secrets && (secret_key(key) || (key == "value" && named_secret)))
        };
        Slot { mode: self.mode, key: Some(key), parent: self.key, top: self.root, root: false, secret }
    }
}

/// Whether a list's item is a flag naming a secret with its value in the
/// next item (`--token`, not `--token=x`).
fn secret_flag(v: Option<&Value>) -> bool {
    v.and_then(Value::as_str).is_some_and(|s| {
        let name = s.strip_prefix("--").or_else(|| s.strip_prefix('-')).unwrap_or_default();
        !name.is_empty() && !name.contains(['=', ' ']) && secret_key(name)
    })
}

/// Whether any of `maps` has a `name` that looks like a secret's.
fn named_secret(maps: &[&Map<String, Value>]) -> bool {
    maps.iter().any(|m| m.get("name").and_then(Value::as_str).is_some_and(secret_key))
}

/// Key names (lower-cased, without `-`, `_`, `.`) that are secrets as they are.
const SECRET_KEYS: &[&str] = &[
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

/// Key names' endings that make them secrets (`dbPassword`, `githubToken`,
/// `webserverSecretKey`, `sentryDsn`).
const SECRET_ENDINGS: &[&str] = &[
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

/// A key name's last word (camelCase, or after `-`, `_`, `.`) that makes it
/// a secret (`adminPwd`, `DB_PASS`, `sasl.client.passwords`, `secrets`).
const SECRET_LAST_WORDS: &[&str] = &[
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

/// Whether a key names an existing object (`existingSecret`,
/// `existingSecretPasswordKey`): shown, even under a secret key.
fn names_existing(key: &str) -> bool {
    key.get(..8).is_some_and(|p| p.eq_ignore_ascii_case("existing"))
}

/// Whether a key's name says its value is a secret. A bare `key`, `name` or
/// `value` is not, nor a name starting with `existing` (it names a Secret)
/// or `imagePullSecrets` (Secrets' names).
fn secret_key(key: &str) -> bool {
    let k: String = key.chars().filter(|c| !matches!(c, '-' | '_' | '.')).flat_map(char::to_lowercase).collect();
    if names_existing(&k) || k.ends_with("pullsecrets") {
        return false;
    }
    let k = without_value(&k);
    SECRET_KEYS.contains(&k)
        || SECRET_ENDINGS.iter().any(|e| k.ends_with(e))
        || last_word(key).is_some_and(|w| SECRET_LAST_WORDS.contains(&without_value(&w)))
}

/// A name without its trailing digits, then a trailing `value`/`values`
/// when something is left (`rootTokenValue` → `roottoken`, `token2` →
/// `token`).
fn without_value(k: &str) -> &str {
    let k = k.trim_end_matches(|c: char| c.is_ascii_digit());
    k.strip_suffix("values").or_else(|| k.strip_suffix("value")).filter(|r| !r.is_empty()).unwrap_or(k)
}

/// A key's last word, lower-cased: after the last `-`, `_`, `.` or camelCase
/// boundary (`adminPwd` → `pwd`, `APIToken` → `token`).
fn last_word(key: &str) -> Option<String> {
    let part = key.rsplit(['-', '_', '.']).find(|p| !p.is_empty())?;
    let chars: Vec<char> = part.chars().collect();
    let mut start = 0;
    for i in 1..chars.len() {
        let (prev, cur) = (chars[i - 1], chars[i]);
        let next_lower = chars.get(i + 1).is_some_and(|c| c.is_lowercase());
        if cur.is_uppercase() && (!prev.is_uppercase() || next_lower) {
            start = i;
        }
    }
    Some(chars[start..].iter().collect::<String>().to_lowercase())
}

/// A JWT (`eyJ…` with two dots) anywhere.
static JWT: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"eyJ[\w-]+\.[\w-]+\.").expect("regex"));
/// A password hash: bcrypt, Apache MD5, MD5/SHA-256/SHA-512 crypt,
/// yescrypt, Argon2, LDAP `{SHA}`/`{SSHA}`.
static HTPASSWD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\$(2[aby]|apr1|1|5|6|y|argon2(id|i|d))\$|\{S?SHA\}").expect("regex"));
/// A URL with a password: `scheme://user:pass@` (the user may be empty).
static URL_PASSWORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"://[^\s/?#@:]*:[^\s/?#@]+@").expect("regex"));
/// An `Authorization` header's value.
static HEADER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(bearer|basic|token)\s+\S{8,}$").expect("regex"));
/// A known token's prefix, whatever its length.
static PREFIXED: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^((glpat-|glrt-|gldt-|glptt-|ghp_|gho_|ghs_|ghu_|ghr_|github_pat_|xoxb-|xoxp-|xoxa-|xoxe|xapp-|sk-|sk_live_|sk_test_|rk_live_|rk_test_|npm_|hvs\.|hvb\.|SG\.)[\w.~-]{6,}|AKIA[A-Z0-9]{12,}|token-[a-z0-9]+:[A-Za-z0-9]{20,})$",
    )
    .expect("regex")
});
/// `<key> = ` or `<key>: ` in a config, a flag (`--db-password=`), JSON
/// (`"password":`), a query (`?token=`, `&password=`) or a connection
/// string (`;Password=`): the key, up to its separator.
static KEY_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)(?:^|[^A-Za-z0-9_.\-])-{0,2}["']?([A-Za-z_][A-Za-z0-9_.\-]*)["']?[ \t]*[:=]"#).expect("regex")
});
/// A flag and its value after a space: `--client-secret abc`.
static SPACED_FLAG: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?:^|\s)--?([A-Za-z][A-Za-z0-9_.\-]*)[ \t]+[^\s-]").expect("regex"));
/// A URL's user (`https://<user>@` or `https://<user>:…@`).
static URL_USER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"://([^\s/?#@:]+)[^\s/?#@]*@").expect("regex"));
/// An env pair in YAML text: `- name: <key>` and `value:` on the next line.
static ENV_PAIR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^[ \t]*-[ \t]*name:[ \t]*["']?([A-Za-z_][A-Za-z0-9_.\-]*)["']?[ \t]*\r?\n[ \t]*value:"#)
        .expect("regex")
});
/// A canonical UUID.
static UUID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$").expect("regex"));
/// A plain dotted host name, with a port or not.
static HOSTNAME: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^([A-Za-z0-9-]{1,63}\.)+[A-Za-z]{2,63}(:\d{1,5})?$").expect("regex"));

/// Whether a string looks like a secret whatever its key: a PEM block, a
/// JWT, an htpasswd hash, a URL with a password, a Slack or Discord webhook,
/// an `Authorization` header's value, a known token prefix (`ghp_`, `glpat-`,
/// `AKIA`, `hvs.`, …), a `<secret key> = value` inside it (a config, flag,
/// JSON, query or connection string; see [`secret_assignment`]), a URL path
/// segment that looks random, or a random-looking token (see [`token_like`]).
fn secret_shaped(s: &str) -> bool {
    let s = s.trim();
    s.contains("-----BEGIN")
        || JWT.is_match(s)
        || HTPASSWD.is_match(s)
        || URL_PASSWORD.is_match(s)
        || s.contains("hooks.slack.com/services/")
        || s.contains("/api/webhooks/")
        || HEADER.is_match(s)
        || (PREFIXED.is_match(s)
            && !(s.starts_with("sk-") && !s.chars().any(|c| c.is_ascii_uppercase()) && dashed_name(s)))
        || URL_USER.captures_iter(s).any(|c| secret_user(&c[1]))
        || secret_assignment(s)
        || random_path_segment(s)
        || wrapped_token(s)
}

/// Whether `s` assigns a value to a key that looks secret (`token = "…"`,
/// `"password": "…"`, `--db-password=…`, `?token=…`, `;Password=…`), or
/// holds an env pair (`- name: DB_PASSWORD` / `value: …`). A `true`,
/// `false`, `null` or `""` assigned is not a secret, nor a block of only
/// those (`auth:` / `  enabled: true`).
fn secret_assignment(s: &str) -> bool {
    if ENV_PAIR.captures_iter(s).chain(SPACED_FLAG.captures_iter(s)).any(|c| secret_key(&c[1])) {
        return true;
    }
    KEY_VALUE.captures_iter(s).any(|c| {
        if !secret_key(&c[1]) {
            return false;
        }
        let end = c.get(0).map_or(s.len(), |m| m.end());
        let rest = s[end..].trim_start_matches([' ', '\t']);
        match plain_value(rest) {
            Some(value) => !harmless(&value),
            None if rest.is_empty() || rest.starts_with(['\n', '\r']) => {
                let start = c.get(1).map_or(0, |m| m.start());
                let line_start = s[..start].rfind('\n').map_or(0, |i| i + 1);
                let after = rest.find('\n').map_or("", |i| &rest[i + 1..]);
                !harmless_block(&s[line_start..], after)
            }
            None => true,
        }
    })
}

/// The value a key is set to on its line, unquoted; `None` when nothing is
/// there; `Some("")` for `""`.
fn plain_value(rest: &str) -> Option<String> {
    let quoted = rest.starts_with(['"', '\'']);
    let value: String = rest
        .chars()
        .take_while(|c| !c.is_whitespace() && !matches!(c, ',' | ';' | '&' | '}' | ']'))
        .filter(|c| !matches!(c, '"' | '\''))
        .collect();
    (quoted || !value.is_empty()).then_some(value)
}

/// `true`, `false`, `null`, `~` or nothing.
fn harmless(value: &str) -> bool {
    matches!(value.to_ascii_lowercase().as_str(), "" | "true" | "false" | "null" | "~")
}

/// Whether the block under a key (`line` starts at the key's line, `after`
/// is what follows it) holds only keys set to [`harmless`] values or to
/// blocks; an empty block is not harmless (the value may be the next line).
fn harmless_block(line: &str, after: &str) -> bool {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let base = indent(line);
    let block: Vec<&str> = after.lines().filter(|l| !l.trim().is_empty()).take_while(|l| indent(l) > base).collect();
    !block.is_empty()
        && block.iter().all(|l| {
            let l = l.trim();
            !l.starts_with('-')
                && l.split_once([':', '=']).is_some_and(|(_, v)| harmless(v.trim().trim_matches(['"', '\''])))
        })
}

/// Whether a URL's user is a token: a known prefix (`ghp_…@github.com`) or
/// 20 or more letters and digits mixed (a Sentry DSN's key).
fn secret_user(user: &str) -> bool {
    PREFIXED.is_match(user)
        || (user.len() >= 20
            && user.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            && user.chars().any(|c| c.is_ascii_alphabetic())
            && user.chars().any(|c| c.is_ascii_digit()))
}

/// Whether a URL's path has a segment of 20 or more letters and digits mixed
/// (`/T0AB1CD2E/B0FG3HI4J/aBcDeF…`), not a dashed name (see [`dashed_name`]).
fn random_path_segment(s: &str) -> bool {
    let Some((_, rest)) = s.split_once("://") else {
        return false;
    };
    let path = rest.split(['?', '#']).next().unwrap_or_default();
    path.split('/').skip(1).any(|seg| {
        seg.len() >= 20
            && seg.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | ':'))
            && seg.chars().any(|c| c.is_ascii_alphabetic())
            && seg.chars().any(|c| c.is_ascii_digit())
            && !dashed_name(seg)
    })
}

/// Whether `s`, its whitespace removed, is [`token_like`]: wrapped base64
/// (`MIIE…\n  MIIE…`) too. Only when every chunk but the last is 16 or more
/// characters long, so a sentence isn't one.
fn wrapped_token(s: &str) -> bool {
    let chunks: Vec<&str> = s.split_whitespace().collect();
    let Some((_, init)) = chunks.split_last() else {
        return false;
    };
    chunks.iter().all(|c| !c.starts_with('-')) && init.iter().all(|c| c.len() >= 16) && token_like(&chunks.concat())
}

/// A random-looking token: 32 or more of `[A-Za-z0-9+/=_-]`, letters and
/// digits mixed, not a dashed name (see [`dashed_name`]); `.`, `~` and `:`
/// too when upper case, lower case and digits are all in it and it isn't a
/// host name or an image reference (a `/` segment with a `.`).
fn token_like(s: &str) -> bool {
    let base = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '=' | '_' | '-');
    let (upper, lower) = (s.chars().any(|c| c.is_ascii_uppercase()), s.chars().any(|c| c.is_ascii_lowercase()));
    let charset = s.chars().all(base)
        || (upper
            && lower
            && s.chars().all(|c| base(c) || matches!(c, '.' | '~' | ':'))
            && !HOSTNAME.is_match(s)
            && !(s.contains('/') && s.split('/').any(|seg| seg.contains('.'))));
    !s.starts_with('/')
        && !s.starts_with("arn:")
        && s.len() >= 32
        && charset
        && (upper || lower)
        && s.chars().any(|c| c.is_ascii_digit())
        && (upper || !dashed_name(s))
}

/// A lower-case name with hyphens (`my-service-eu-west-1`) or a UUID: every
/// `-` segment all letters or all digits.
fn dashed_name(s: &str) -> bool {
    s.contains('-')
        && (UUID.is_match(s)
            || s.split('-')
                .all(|seg| seg.chars().all(|c| c.is_ascii_alphabetic()) || seg.chars().all(|c| c.is_ascii_digit())))
}

/// Whether a values leaf is shown while masked. `all`: none. `strings`:
/// numbers, booleans and null (they can't be a secret's text), an image
/// reference's string (`tag`, `repository`, `registry`, `digest`,
/// `pullPolicy` under `image` or a key ending in `image`/`Image`) and the
/// top-level `nameOverride` and `fullnameOverride`; every other string,
/// multi-line too, is masked. `secrets`: booleans and null; anything else
/// unless it is under a secret key (or an env pair named like one) or is
/// shaped like a secret.
fn shown(v: &Value, at: Slot) -> bool {
    match at.mode {
        HelmValues::All => false,
        HelmValues::Secrets => match v {
            Value::Bool(_) | Value::Null => true,
            Value::String(s) => !at.secret && !secret_shaped(s),
            _ => !at.secret,
        },
        HelmValues::Strings => match v {
            Value::String(s) => {
                let (Some(key), false) = (at.key, s.contains('\n')) else {
                    return false;
                };
                let image = at.parent.is_some_and(|p| p == "image" || p.ends_with("image") || p.ends_with("Image"));
                (image && matches!(key, "tag" | "repository" | "registry" | "digest" | "pullPolicy"))
                    || (at.top && matches!(key, "nameOverride" | "fullnameOverride"))
            }
            _ => true,
        },
    }
}

/// The values with every leaf [`shown`] doesn't show as [`MASK`].
fn mask_values(v: &mut Value, at: Slot) {
    match v {
        Value::Object(map) => {
            let named = named_secret(&[map]);
            map.iter_mut().for_each(|(k, child)| mask_values(child, at.child(k, named)));
        }
        Value::Array(items) => {
            let mut after_flag = false;
            for item in items {
                let flag = secret_flag(Some(item));
                mask_values(item, at.item(after_flag));
                after_flag = flag;
            }
        }
        leaf if shown(leaf, at) => {}
        leaf => *leaf = Value::String(MASK.to_owned()),
    }
}

/// `key` after `path`: `a.b`, or `a["x.y"]` when it isn't a plain name.
fn child_path(path: &str, key: &str) -> String {
    let plain = !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-');
    match (plain, path.is_empty()) {
        (true, true) => key.to_owned(),
        (true, false) => format!("{path}.{key}"),
        (false, _) => format!("{path}[{}]", Value::String(key.to_owned())),
    }
}

/// A leaf as one line: masked unless `reveal` (an empty map or list shows
/// as it is: there is nothing in it).
fn leaf_text(v: &Value, at: Slot, reveal: bool) -> String {
    match v {
        Value::Object(m) if m.is_empty() => "{}".to_owned(),
        Value::Array(a) if a.is_empty() => "[]".to_owned(),
        _ if !reveal && !shown(v, at) => MASK.to_owned(),
        Value::String(s) if !s.contains('\n') => s.clone(),
        other => other.to_string(),
    }
}

/// `v`'s leaves under `path`, each as a `sign` line.
fn leaf_lines(v: &Value, path: &str, at: Slot, sign: char, reveal: bool, out: &mut Vec<String>) {
    match v {
        Value::Object(map) if !map.is_empty() => {
            let named = named_secret(&[map]);
            for (k, child) in map {
                leaf_lines(child, &child_path(path, k), at.child(k, named), sign, reveal, out);
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for (i, child) in items.iter().enumerate() {
                let after_flag = i > 0 && secret_flag(items.get(i - 1));
                leaf_lines(child, &format!("{path}[{i}]"), at.item(after_flag), sign, reveal, out);
            }
        }
        leaf => out.push(format!("  {sign} {path}: {}", leaf_text(leaf, at, reveal))),
    }
}

/// The leaves removed (`-`) and added (`+`) from `a` to `b` under `path`, in
/// key order; a changed leaf is removed, then added.
fn diff_values(a: Option<&Value>, b: Option<&Value>, path: &str, at: Slot, reveal: bool, out: &mut Vec<String>) {
    match (a, b) {
        (Some(a), Some(b)) if a == b => {}
        (Some(Value::Object(a)), Some(Value::Object(b))) => {
            let keys: BTreeSet<&String> = a.keys().chain(b.keys()).collect();
            let named = named_secret(&[a, b]);
            for k in keys {
                diff_values(a.get(k), b.get(k), &child_path(path, k), at.child(k, named), reveal, out);
            }
        }
        (Some(Value::Array(a)), Some(Value::Array(b))) => {
            for i in 0..a.len().max(b.len()) {
                let after_flag = i > 0 && (secret_flag(a.get(i - 1)) || secret_flag(b.get(i - 1)));
                diff_values(a.get(i), b.get(i), &format!("{path}[{i}]"), at.item(after_flag), reveal, out);
            }
        }
        (a, b) => {
            if let Some(a) = a {
                leaf_lines(a, path, at, '-', reveal, out);
            }
            if let Some(b) = b {
                leaf_lines(b, path, at, '+', reveal, out);
            }
        }
    }
}

/// A multi-document manifest's documents, those with nothing but comments
/// left out. As Helm splits them: on a line of `---` followed by nothing,
/// a space or a comment (`--- # Source: …`; the comment starts the next
/// document).
fn documents(manifest: &str) -> Vec<&str> {
    let (mut docs, mut start, mut at) = (Vec::new(), 0, 0);
    for line in manifest.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("---")
            && (rest.is_empty() || rest.starts_with(char::is_whitespace) || rest.starts_with('#'))
        {
            docs.push(&manifest[start..at]);
            let after = rest.trim_start_matches([' ', '\t']);
            start = if after.trim().is_empty() { at + line.len() } else { at + line.len() - after.len() };
        }
        at += line.len();
    }
    docs.push(&manifest[start..]);
    docs.retain(|d| !blank(d));
    docs
}

fn blank(doc: &str) -> bool {
    doc.lines().map(str::trim).all(|l| l.is_empty() || l.starts_with('#'))
}

/// Masks the values of every Secret in `v`: itself, or nested at any depth
/// (a list's `items`, a Template's `objects`); whether it held any.
fn mask_secrets(v: &mut Value) -> bool {
    let mut masked = false;
    match v {
        Value::Object(map) => {
            for child in map.values_mut() {
                masked |= mask_secrets(child);
            }
        }
        Value::Array(items) => {
            for item in items {
                masked |= mask_secrets(item);
            }
        }
        _ => return false,
    }
    if v.get("kind").and_then(Value::as_str) == Some("Secret") {
        for field in ["data", "stringData"] {
            if let Some(values) = v.get_mut(field) {
                mask_leaves(values);
                masked = true;
            }
        }
        // kubectl apply leaves a copy of the Secret, values included, here.
        if let Some(Value::Object(ann)) = v.pointer_mut("/metadata/annotations")
            && let Some(copy) = ann.get_mut(LAST_APPLIED)
        {
            *copy = Value::String(MASK.to_owned());
            masked = true;
        }
    }
    masked
}

/// A document masked, and what it parsed to (`None` when it isn't YAML):
/// one holding Secret values re-written with them masked (only its
/// `# Source:` lines kept of its comments), one that isn't YAML hidden,
/// any other as it is.
fn masked_document(doc: &str) -> (String, Option<Value>) {
    let Ok(parsed) = serde_saphyr::from_str::<Value>(doc) else {
        return (UNREADABLE.to_owned(), None);
    };
    let mut masked = parsed.clone();
    if !mask_secrets(&mut masked) {
        return (with_newline(doc), Some(parsed));
    }
    let Ok(yaml) = serde_saphyr::to_string(&masked) else {
        return (UNREADABLE.to_owned(), Some(parsed));
    };
    let sources: String = doc
        .lines()
        .map(str::trim_start)
        .take_while(|l| l.is_empty() || l.starts_with('#'))
        .filter(|l| l.starts_with("# Source: "))
        .map(|l| format!("{l}\n"))
        .collect();
    (sources + &with_newline(&yaml), Some(parsed))
}

fn with_newline(text: &str) -> String {
    if text.ends_with('\n') { text.to_owned() } else { format!("{text}\n") }
}

/// One object of a manifest, for comparing.
struct Object {
    /// apiVersion, kind, namespace and name; or where it is in the manifest.
    key: String,
    /// `Deployment shop/web`.
    label: String,
    /// As shown: masked unless revealed.
    text: String,
    /// What it parsed to, and the document: Secret values differ here even
    /// when masked alike.
    parsed: Option<Value>,
    raw: String,
}

/// A manifest's objects; one whose key an earlier one has too gets its
/// count after it (`ConfigMap same (2)`), so each is compared with its own.
fn objects(manifest: &str, reveal: bool) -> Vec<Object> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    documents(manifest)
        .into_iter()
        .enumerate()
        .map(|(i, doc)| {
            let (masked, parsed) = masked_document(doc);
            let text = if reveal { with_newline(doc) } else { masked };
            let field = |v: &Value, p: &str| v.pointer(p).and_then(Value::as_str).unwrap_or_default().to_owned();
            let named =
                parsed.as_ref().filter(|v| !field(v, "/kind").is_empty() && !field(v, "/metadata/name").is_empty());
            let (key, label) = match named {
                Some(v) => {
                    let (kind, ns, name) =
                        (field(v, "/kind"), field(v, "/metadata/namespace"), field(v, "/metadata/name"));
                    let label = if ns.is_empty() { format!("{kind} {name}") } else { format!("{kind} {ns}/{name}") };
                    (format!("{}/{kind}/{ns}/{name}", field(v, "/apiVersion")), label)
                }
                None => (format!("#{i}"), format!("document {}", i + 1)),
            };
            let n = seen.entry(key.clone()).and_modify(|n| *n += 1).or_insert(1);
            let (key, label) = if *n > 1 { (format!("{key}#{n}"), format!("{label} ({n})")) } else { (key, label) };
            Object { key, label, text, parsed, raw: doc.to_owned() }
        })
        .collect()
}

/// Whether what masking hides changed: the values (not their YAML's
/// layout), or the document when it isn't YAML.
fn hidden_change(old: &Object, new: &Object) -> bool {
    match (&old.parsed, &new.parsed) {
        (Some(a), Some(b)) => a != b,
        _ => old.raw != new.raw,
    }
}

/// The manifest's changes by object: `b`'s in its order, then those only
/// `a` had.
fn diff_manifests(a: &str, b: &str, reveal: bool) -> Vec<String> {
    let (a, b) = (objects(a, reveal), objects(b, reveal));
    let in_a: HashMap<&str, &Object> = a.iter().map(|o| (o.key.as_str(), o)).collect();
    let in_b: HashMap<&str, &Object> = b.iter().map(|o| (o.key.as_str(), o)).collect();
    let mut out = Vec::new();
    for new in &b {
        let Some(old) = in_a.get(new.key.as_str()) else {
            out.push(format!("  {}: added", new.label));
            continue;
        };
        let lines = line_diff(&old.text, &new.text);
        if !lines.is_empty() {
            out.push(format!("  {}", new.label));
            out.extend(lines.into_iter().map(|(sign, line)| format!("    {sign} {line}")));
        } else if !reveal && old.text == new.text && hidden_change(old, new) {
            out.push(format!("  {}: values changed (x shows them)", new.label));
        }
    }
    for old in a.iter().filter(|o| !in_b.contains_key(o.key.as_str())) {
        out.push(format!("  {}: removed", old.label));
    }
    out
}

#[cfg(test)]
mod tests;
