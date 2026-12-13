//! What changed outside git: an Argo CD managed object compared with what
//! Argo CD last applied to it (`kubectl.kubernetes.io/last-applied-configuration`).

use k8s_openapi::jiff::Timestamp;
use kube::core::DynamicObject;
use serde_json::Value;
use unicode_width::UnicodeWidthStr;

use super::age;

/// A value as it may be shown: a Secret's never is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    Value(String),
    Hidden,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriftEntry {
    Changed { path: String, applied: Shown, live: Shown },
    Removed { path: String, applied: Shown },
    Lines { path: String, lines: Vec<(char, String)> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DriftOutcome {
    Drift(Vec<DriftEntry>),
    NoDrift,
    Missing,
    NotInGit,
    NoRecordSsa,
    NoRecord,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftReport {
    pub kind: String,
    pub namespace: String,
    pub name: String,
    pub applied_by: Option<(String, bool, Option<i64>)>,
    pub outcome: DriftOutcome,
    pub partial_ignores: bool,
    pub out_of_sync: bool,
    /// Argo CD now applies this server-side, after the record was written.
    pub stale_record: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ManagedRef {
    pub group: String,
    /// The API version, to fetch it with.
    pub version: String,
    pub kind: String,
    pub namespace: String,
    pub name: String,
    pub out_of_sync: bool,
    /// Argo CD would prune it: it isn't in git.
    pub requires_pruning: bool,
}

impl ManagedRef {
    /// An entry of an Application's `status.resources`.
    pub fn from_status(r: &Value) -> Self {
        let text = |k: &str| r[k].as_str().unwrap_or_default().to_owned();
        ManagedRef {
            group: text("group"),
            version: text("version"),
            kind: text("kind"),
            namespace: text("namespace"),
            name: text("name"),
            out_of_sync: r["status"] == "OutOfSync",
            requires_pruning: r["requiresPruning"] == true,
        }
    }
}

const LAST_APPLIED: &str = "kubectl.kubernetes.io/last-applied-configuration";
/// The managers Argo CD's application controller applies as.
const ARGO_CD: [&str; 2] = ["argocd-controller", "argocd-application-controller"];
/// Single-line values longer than this are cut.
const MAX_VALUE: usize = 200;
/// Past this many line pairs, a changed text is shown as all removed, then all added.
const MAX_LINE_DIFF: usize = 1_000_000;

const FOOTER: &str = "Only fields Argo CD set are compared; fields added by hand aren't shown.";
const NO_DRIFT: &str = "No drift in the fields Argo CD set.";
const GIT_MAY_HAVE_CHANGED: &str = " git may have changed since the last sync (h shows the history).";
const PARTIAL_IGNORES: &str =
    "Some of this app's ignore rules can't be applied here; Argo CD may not count all of this as drift.";

/// `resource` of `app` live (`None`: it doesn't exist) against what was last
/// applied to it, as Argo CD would see it: only the fields in that record,
/// less what the app's `ignoreDifferences` leave out.
pub fn drift(app: &DynamicObject, resource: &ManagedRef, live: Option<&DynamicObject>) -> DriftReport {
    let (ignored, partial_ignores) = ignore_rules(app, resource);
    let mut report = DriftReport {
        kind: resource.kind.clone(),
        namespace: resource.namespace.clone(),
        name: resource.name.clone(),
        applied_by: None,
        outcome: DriftOutcome::Missing,
        partial_ignores,
        out_of_sync: resource.out_of_sync,
        stale_record: false,
    };
    let Some(live) = live else { return report };
    let live = serde_json::to_value(live).unwrap_or_default();
    let meta = &live["metadata"];
    if resource.requires_pruning {
        report.outcome = DriftOutcome::NotInGit;
        return report;
    }
    let record = meta["annotations"][LAST_APPLIED].as_str().and_then(|s| serde_json::from_str::<Value>(s).ok());
    let Some(mut applied) = record.filter(Value::is_object) else {
        report.outcome =
            if argo_applies_server_side(meta) { DriftOutcome::NoRecordSsa } else { DriftOutcome::NoRecord };
        return report;
    };
    report.applied_by = record_owner(meta);
    let recorded_at = report.applied_by.as_ref().and_then(|(_, _, at)| *at);
    report.stale_record = argo_applied_server_side_at(meta).is_some_and(|ssa| recorded_at.is_none_or(|r| ssa > r));
    let secret = (resource.group.is_empty() && resource.kind == "Secret")
        || (live["kind"] == "Secret" && live["apiVersion"] == "v1");
    if secret {
        fold_string_data(&mut applied);
    }
    let mut walk = Walk { ignored: &ignored, secret, entries: Vec::new() };
    walk.node(&applied, Some(&live), &At::default());
    report.outcome = if walk.entries.is_empty() { DriftOutcome::NoDrift } else { DriftOutcome::Drift(walk.entries) };
    report
}

/// The app's `ignoreDifferences` JSON pointers for `resource`, and whether
/// any rule for it has parts that can't be applied here (jq, managers).
fn ignore_rules(app: &DynamicObject, resource: &ManagedRef) -> (Vec<String>, bool) {
    let rules = app.data.pointer("/spec/ignoreDifferences").and_then(Value::as_array);
    let mut pointers = Vec::new();
    let mut partial = false;
    for rule in rules.into_iter().flatten() {
        let field = |k: &str| rule[k].as_str().unwrap_or_default();
        let any_or = |k: &str, want: &str| glob(field(k), want);
        let unset_or = |k: &str, want: &str| field(k).is_empty() || field(k) == want;
        let applies = any_or("group", &resource.group)
            && any_or("kind", &resource.kind)
            && unset_or("name", &resource.name)
            && unset_or("namespace", &resource.namespace);
        if !applies {
            continue;
        }
        let list = |k: &str| rule[k].as_array().into_iter().flatten().filter_map(Value::as_str);
        pointers.extend(list("jsonPointers").map(str::to_owned));
        partial |= list("jqPathExpressions").next().is_some() || list("managedFieldsManagers").next().is_some();
    }
    (pointers, partial)
}

/// Who last wrote the record (the `managedFields` entry owning the
/// annotation), whether that is Argo CD, and when.
fn record_owner(meta: &Value) -> Option<(String, bool, Option<i64>)> {
    let owns = |f: &&Value| f["fieldsV1"]["f:metadata"]["f:annotations"].get(format!("f:{LAST_APPLIED}")).is_some();
    let time = entry_time;
    let entry = managed_fields(meta).filter(owns).max_by_key(|f| time(f))?;
    let manager = entry["manager"].as_str().unwrap_or_default();
    Some((manager.to_owned(), ARGO_CD.contains(&manager), time(entry)))
}

fn argo_applies_server_side(meta: &Value) -> bool {
    argo_ssa_entries(meta).next().is_some()
}

/// When Argo CD last applied this server-side, if it has.
fn argo_applied_server_side_at(meta: &Value) -> Option<i64> {
    argo_ssa_entries(meta).filter_map(entry_time).max()
}

fn argo_ssa_entries(meta: &Value) -> impl Iterator<Item = &Value> {
    managed_fields(meta)
        .filter(|f| f["operation"] == "Apply" && f["manager"].as_str().is_some_and(|m| ARGO_CD.contains(&m)))
}

fn entry_time(f: &Value) -> Option<i64> {
    f["time"].as_str().and_then(|t| t.parse::<Timestamp>().ok()).map(|t| t.as_second())
}

/// `text` against a pattern where `*` matches anything (`*`, `*.io`, `Deploy*`).
fn glob(pattern: &str, text: &str) -> bool {
    let Some((first, rest)) = pattern.split_once('*') else { return pattern == text };
    let Some(mut text) = text.strip_prefix(first) else { return false };
    let mut parts: Vec<&str> = rest.split('*').collect();
    let last = parts.pop().unwrap_or_default();
    for part in parts {
        match text.find(part) {
            Some(i) => text = &text[i + part.len()..],
            None => return false,
        }
    }
    text.ends_with(last)
}

fn managed_fields(meta: &Value) -> impl Iterator<Item = &Value> {
    meta["managedFields"].as_array().into_iter().flatten()
}

/// A Secret's applied `stringData` as the `data` the API server keeps it as.
fn fold_string_data(applied: &mut Value) {
    use base64::Engine;
    let Some(Value::Object(strings)) = applied.as_object_mut().and_then(|o| o.remove("stringData")) else { return };
    if !applied["data"].is_object() {
        applied["data"] = Value::Object(Default::default());
    }
    for (k, v) in strings {
        let text = v.as_str().map_or_else(|| v.to_string(), str::to_owned);
        applied["data"][k] = Value::String(base64::engine::general_purpose::STANDARD.encode(text));
    }
}

/// Where the walk is: the path shown, the live object's JSON pointer (what
/// `ignoreDifferences` names) and the map keys on the way (`""` for a list
/// element), which decide where Kubernetes normalises values.
#[derive(Default)]
struct At {
    path: String,
    pointer: String,
    keys: Vec<String>,
}

impl At {
    fn key(&self, k: &str) -> At {
        let quote = k.is_empty() || k.contains(['.', '[', ']', '"']) || k.contains(char::is_whitespace);
        let path = match (self.path.is_empty(), quote) {
            (_, true) => format!("{}[\"{k}\"]", self.path),
            (true, false) => k.to_owned(),
            (false, false) => format!("{}.{k}", self.path),
        };
        let token = k.replace('~', "~0").replace('/', "~1");
        let mut keys = self.keys.clone();
        keys.push(k.to_owned());
        At { path, pointer: format!("{}/{token}", self.pointer), keys }
    }

    /// The list element shown as `[selector]`, at `index` in the live list.
    fn element(&self, selector: &str, index: usize) -> At {
        let mut keys = self.keys.clone();
        keys.push(String::new());
        At { path: format!("{}[{selector}]", self.path), pointer: format!("{}/{index}", self.pointer), keys }
    }

    fn last_keys(&self, n: usize) -> &[String] {
        &self.keys[self.keys.len().saturating_sub(n)..]
    }
}

struct Walk<'a> {
    ignored: &'a [String],
    secret: bool,
    entries: Vec<DriftEntry>,
}

impl Walk<'_> {
    fn node(&mut self, applied: &Value, live: Option<&Value>, at: &At) {
        if self.is_ignored(&at.pointer) || is_empty(applied) {
            return;
        }
        match (applied, live.filter(|l| !l.is_null())) {
            (_, None) => self.removed(applied, at),
            (Value::Object(a), Some(Value::Object(l))) => {
                for (k, v) in a {
                    self.node(v, l.get(k), &at.key(k));
                }
            }
            (Value::Array(a), Some(Value::Array(l))) => self.list(a, l, at),
            (_, Some(l)) if !same(applied, l, at) => self.changed(applied, l, at),
            _ => {}
        }
    }

    /// A list, its elements matched by `name` when every applied element has
    /// its own, else ports by port and protocol, else by position.
    fn list(&mut self, applied: &[Value], live: &[Value], at: &At) {
        let names: Vec<&str> = applied.iter().filter_map(|e| e["name"].as_str()).collect();
        let unique = names.len() == applied.len() && names.iter().enumerate().all(|(i, n)| !names[..i].contains(n));
        if unique {
            for (e, name) in applied.iter().zip(names) {
                let i = live.iter().position(|l| l["name"] == name);
                self.node(e, i.map(|i| &live[i]), &at.element(&format!("name={name}"), i.unwrap_or(live.len())));
            }
        } else if applied.iter().all(|e| port_key(e).is_some()) {
            for e in applied {
                let key = port_key(e);
                let i = live.iter().position(|l| port_key(l) == key);
                let Some((field, port, protocol)) = key else { continue };
                let selector =
                    if protocol == "TCP" { format!("{field}={port}") } else { format!("{field}={port}/{protocol}") };
                self.node(e, i.map(|i| &live[i]), &at.element(&selector, i.unwrap_or(live.len())));
            }
        } else {
            for (i, e) in applied.iter().enumerate() {
                self.node(e, live.get(i), &at.element(&i.to_string(), i));
            }
        }
    }

    fn is_ignored(&self, pointer: &str) -> bool {
        self.ignored.iter().any(|p| {
            !p.is_empty()
                && pointer.strip_prefix(p.as_str()).is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    fn changed(&mut self, applied: &Value, live: &Value, at: &At) {
        let path = at.path.clone();
        let entry = match (applied, live) {
            _ if self.secret => DriftEntry::Changed { path, applied: Shown::Hidden, live: Shown::Hidden },
            (Value::String(a), Value::String(l)) if a.contains('\n') || l.contains('\n') => {
                DriftEntry::Lines { path, lines: line_diff(a, l) }
            }
            _ => DriftEntry::Changed { path, applied: shown(applied), live: shown(live) },
        };
        self.entries.push(entry);
    }

    fn removed(&mut self, applied: &Value, at: &At) {
        let path = at.path.clone();
        let entry = match applied {
            _ if self.secret => DriftEntry::Removed { path, applied: Shown::Hidden },
            Value::String(a) if a.contains('\n') => {
                let mut lines: Vec<(char, String)> = a.lines().map(|l| ('-', cut(l))).collect();
                lines.push(('+', "(removed)".to_owned()));
                DriftEntry::Lines { path, lines }
            }
            _ => DriftEntry::Removed { path, applied: shown(applied) },
        };
        self.entries.push(entry);
    }
}

/// An applied `null`, `{}` or `[]`: the same as nothing live.
fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(o) => o.is_empty(),
        Value::Array(a) => a.is_empty(),
        _ => false,
    }
}

/// A port's key: which field, its value (a number or its string), and the
/// protocol (TCP when unset).
fn port_key(e: &Value) -> Option<(&'static str, String, &str)> {
    let field = ["containerPort", "port"].into_iter().find(|f| e.get(*f).is_some())?;
    let protocol = e["protocol"].as_str().unwrap_or("TCP");
    Some((field, scalar_text(&e[field])?, protocol))
}

fn scalar_text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Equal as Kubernetes keeps them: numbers by value, quantities by value only
/// under `resources.{limits,requests}`, `capacity`, `hard` and `storage`, and
/// int-or-string only in port fields.
fn same(applied: &Value, live: &Value, at: &At) -> bool {
    if applied == live {
        return true;
    }
    if let (Value::Number(a), Value::Number(l)) = (applied, live) {
        return a.as_f64() == l.as_f64();
    }
    let last = at.last_keys(1).first().map_or("", String::as_str);
    if matches!(last, "port" | "targetPort" | "containerPort") {
        return scalar_text(applied).is_some() && scalar_text(applied) == scalar_text(live);
    }
    let is_quantity = match at.last_keys(3) {
        [r, lr, _] if r == "resources" && (lr == "limits" || lr == "requests") => true,
        [.., parent, _] if parent == "capacity" || parent == "hard" => true,
        _ => last == "storage",
    };
    let quantity = |v: &Value| match v {
        Value::String(s) => super::quantity::parse(s),
        Value::Number(n) => n.as_f64(),
        _ => None,
    };
    match (is_quantity, quantity(applied), quantity(live)) {
        (true, Some(a), Some(l)) => (a - l).abs() <= 1e-12 * a.abs().max(l.abs()),
        _ => false,
    }
}

/// A value on one line: a string as it is, anything else as JSON; cut.
fn shown(v: &Value) -> Shown {
    Shown::Value(match v {
        Value::String(s) => cut(s),
        _ => cut(&v.to_string()),
    })
}

fn cut(s: &str) -> String {
    match s.char_indices().nth(MAX_VALUE) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

/// The lines removed (`-`) and added (`+`) from `a` to `b`, unchanged ones left out.
pub(crate) fn line_diff(a: &str, b: &str) -> Vec<(char, String)> {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[prefix..a.len() - suffix], &b[prefix..b.len() - suffix]);
    let line = |c: char, l: &str| (c, cut(l));
    if a.len().saturating_mul(b.len()) > MAX_LINE_DIFF {
        return a.iter().map(|l| line('-', l)).chain(b.iter().map(|l| line('+', l))).collect();
    }
    // lcs[i][j]: the longest common subsequence of a[i..] and b[j..].
    let mut lcs = vec![vec![0u32; b.len() + 1]; a.len() + 1];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            lcs[i][j] = if a[i] == b[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            (i, j) = (i + 1, j + 1);
        } else if j == b.len() || (i < a.len() && lcs[i + 1][j] >= lcs[i][j + 1]) {
            out.push(line('-', a[i]));
            i += 1;
        } else {
            out.push(line('+', b[j]));
            j += 1;
        }
    }
    out
}

/// The view's title: `drift: Rollout canary-demo/canary-demo`.
pub fn title(report: &DriftReport) -> String {
    match report.namespace.as_str() {
        "" => format!("drift: {} {}", report.kind, report.name),
        ns => format!("drift: {} {ns}/{}", report.kind, report.name),
    }
}

/// The drift view's text at `now` (Unix seconds).
pub fn render(report: &DriftReport, now: i64) -> Vec<String> {
    let mut out = Vec::new();
    if let Some((manager, argo, at)) = &report.applied_by {
        let when = at.map(|t| format!(" at {}", when(t, now))).unwrap_or_default();
        out.push(if *argo {
            format!("Last applied by Argo CD{when}.")
        } else {
            format!("Last applied by {manager}{when}, not by Argo CD: the comparison is against that.")
        });
    }
    if report.stale_record {
        out.push("The record may be out of date: Argo CD now applies this with server-side apply.".to_owned());
    }
    if report.partial_ignores {
        out.push(PARTIAL_IGNORES.to_owned());
    }
    if !out.is_empty() {
        out.push(String::new());
    }
    match &report.outcome {
        DriftOutcome::Drift(entries) => {
            let mut previous_block = false;
            for (n, entry) in entries.iter().enumerate() {
                let block = entry_lines(entry);
                if n > 0 && (previous_block || block.len() > 1) {
                    out.push(String::new());
                }
                previous_block = block.len() > 1;
                out.extend(block);
            }
        }
        DriftOutcome::NoDrift if report.out_of_sync => out.push(format!("{NO_DRIFT}{GIT_MAY_HAVE_CHANGED}")),
        DriftOutcome::NoDrift => out.push(NO_DRIFT.to_owned()),
        DriftOutcome::Missing => {
            out.push(format!("{}/{} doesn't exist live: Argo CD will create it.", report.kind, report.name))
        }
        DriftOutcome::NotInGit => out.push("Not in git: Argo CD would prune it.".to_owned()),
        DriftOutcome::NoRecordSsa => {
            out.push("Argo CD applies this with server-side apply; there's no record to compare.".to_owned())
        }
        DriftOutcome::NoRecord => out.push(
            "No record of what was applied (server-side apply, Replace, or an object too large for the \
             annotation); nothing to compare."
                .to_owned(),
        ),
    }
    if matches!(report.outcome, DriftOutcome::Drift(_) | DriftOutcome::NoDrift) {
        out.push(String::new());
        out.push(FOOTER.to_owned());
    }
    out
}

/// `2026-12-11 09:00 UTC (3h ago)`.
fn when(t: i64, now: i64) -> String {
    let clock = Timestamp::from_second(t).map(|ts| ts.strftime("%Y-%m-%d %H:%M UTC").to_string()).unwrap_or_default();
    format!("{clock} ({} ago)", age::format(t, now, &mut age::AgeBuf::default()))
}

/// One entry's lines: a Secret's only its path.
fn entry_lines(entry: &DriftEntry) -> Vec<String> {
    const APPLIED: &str = "(what Argo CD applied)";
    const LIVE: &str = "(live now)";
    let pad = |s: &str, width: usize| format!("{s}{}", " ".repeat(width - s.width()));
    match entry {
        DriftEntry::Changed { path, applied: Shown::Value(a), live: Shown::Value(l) } => {
            let w = a.width().max(l.width());
            vec![path.clone(), format!("-  {}      {APPLIED}", pad(a, w)), format!("+  {}      {LIVE}", pad(l, w))]
        }
        DriftEntry::Changed { path, .. } => vec![format!("{path} changed")],
        DriftEntry::Removed { path, applied: Shown::Value(a) } => {
            vec![path.clone(), format!("-  {a}      {APPLIED}"), "+  (removed)".to_owned()]
        }
        DriftEntry::Removed { path, applied: Shown::Hidden } => vec![format!("{path} removed")],
        DriftEntry::Lines { path, lines } if lines.is_empty() => {
            vec![path.clone(), "only the line endings or the final newline differ".to_owned()]
        }
        DriftEntry::Lines { path, lines } => {
            std::iter::once(path.clone()).chain(lines.iter().map(|(c, l)| format!("{c}  {l}"))).collect()
        }
    }
}

/// Explain's line for an OutOfSync resource: `canary-demo: 2 fields changed
/// outside git (replicas, image)` (fields in path order), or that there's no record; nothing when
/// there's no drift to tell.
pub fn summary(report: &DriftReport) -> Option<String> {
    let name = &report.name;
    match &report.outcome {
        DriftOutcome::Drift(entries) => {
            let mut fields: Vec<&str> = Vec::new();
            for e in entries {
                let (DriftEntry::Changed { path, .. }
                | DriftEntry::Removed { path, .. }
                | DriftEntry::Lines { path, .. }) = e;
                let field = last_field(path);
                if !fields.contains(&field) {
                    fields.push(field);
                }
            }
            let mut list = fields.iter().take(3).copied().collect::<Vec<_>>().join(", ");
            if fields.len() > 3 {
                list.push_str(&format!(" +{}", fields.len() - 3));
            }
            let n = entries.len();
            let count = if n == 1 { "1 field".to_owned() } else { format!("{n} fields") };
            Some(format!("{name}: {count} changed outside git ({list})"))
        }
        DriftOutcome::NoRecord | DriftOutcome::NoRecordSsa => {
            Some(format!("{name}: no record of what Argo CD applied"))
        }
        DriftOutcome::NoDrift | DriftOutcome::Missing | DriftOutcome::NotInGit => None,
    }
}

/// A path's last field: `image` of `…containers[name=x].image`, `args` of
/// `args[1]`, `nginx.conf` of `data["nginx.conf"]`.
fn last_field(path: &str) -> &str {
    let mut p = path;
    while let Some(open) = p.strip_suffix(']').and_then(|rest| rest.rfind('[')) {
        let inside = &p[open + 1..p.len() - 1];
        if let Some(key) = inside.strip_prefix('"').and_then(|k| k.strip_suffix('"')) {
            return key;
        }
        p = &p[..open];
    }
    p.rsplit('.').next().unwrap_or(p)
}

#[cfg(test)]
mod tests;
