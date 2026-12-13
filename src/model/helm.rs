//! Helm v3 releases, from the records Helm keeps in the cluster: Secrets
//! (its default) or ConfigMaps labelled `owner=helm`, one per revision.
//! Nothing here talks to the cluster.
//!
//! A record holds the release's values, which may be secrets. Decoding
//! for the lists keeps only the chart's name and versions and the
//! revision's status, description and time ([`ReleaseInfo`]); nothing else
//! is kept, shown or logged. One revision's manifest, notes and values are
//! decoded only when asked for ([`decode_detail`]), and shown masked.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufReader, Read};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::read::GzDecoder;
use k8s_openapi::jiff::Timestamp;
use kube::core::DynamicObject;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::model::columns::{ColKind, ColumnSet};
use crate::model::row::{Health, Row, RowRef};

mod detail;

pub use detail::{
    ReleaseDetail, compare_doc, compare_title, decode_detail, manifest_doc, manifest_title, no_previous, notes_doc,
    notes_title, values_doc, values_title,
};

/// Where a revision's record is: a Secret (Helm's default) or a ConfigMap,
/// by name in the release's namespace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordRef {
    pub secret: bool,
    pub name: String,
}

/// The most of a gzipped record decoded: far more than any release (a
/// Secret holds at most 1 MiB), so a hostile one can't fill memory.
const MAX_RECORD: u64 = 64 << 20;

/// What a record shows: its chart and how its revision went. Nothing else
/// of the record is kept.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ReleaseInfo {
    pub chart: String,
    pub chart_version: String,
    pub app_version: String,
    /// The record's `status` label (Helm rewrites it when a revision is
    /// superseded; the record keeps what it was written with).
    pub status: String,
    pub description: String,
    /// `info.last_deployed`, Unix seconds.
    pub updated: Option<i64>,
}

/// The fields of a release record read; serde skips every other one
/// without keeping it.
#[derive(Deserialize)]
struct Record {
    chart: Option<Chart>,
    info: Option<Info>,
}

#[derive(Deserialize)]
struct Chart {
    metadata: Option<Metadata>,
}

#[derive(Deserialize)]
struct Metadata {
    name: Option<String>,
    version: Option<String>,
    #[serde(rename = "appVersion")]
    app_version: Option<String>,
}

#[derive(Deserialize)]
struct Info {
    status: Option<String>,
    description: Option<String>,
    last_deployed: Option<String>,
}

fn label<'a>(obj: &'a DynamicObject, key: &str) -> Option<&'a str> {
    obj.metadata.labels.as_ref()?.get(key).map(String::as_str)
}

/// A Secret's record, or a ConfigMap's. List items come without `kind`:
/// a Secret has a `type` (Helm's `helm.sh/release.v1`), a ConfigMap none.
fn is_secret(obj: &DynamicObject) -> bool {
    match &obj.types {
        Some(t) if !t.kind.is_empty() => t.kind == "Secret",
        _ => obj.data.get("type").is_some(),
    }
}

/// A record's release: its namespace, name and revision, from its labels.
fn release_of(obj: &DynamicObject) -> Option<(&str, &str, i64)> {
    let ns = obj.metadata.namespace.as_deref().unwrap_or_default();
    Some((ns, label(obj, "name")?, label(obj, "version")?.parse().ok()?))
}

/// The record's JSON as `T` (which keeps only the fields it names); `None`
/// when it doesn't decode. A Secret's `data.release` is the API's base64 of
/// Helm's base64, a ConfigMap's only Helm's; under it, gzipped JSON (by its
/// magic bytes, as Helm tells) or plain JSON.
fn decode_json<T: DeserializeOwned>(obj: &DynamicObject) -> Option<T> {
    let field = obj.data.pointer("/data/release")?.as_str()?;
    let api;
    let helm = if is_secret(obj) {
        api = STANDARD.decode(field).ok()?;
        api.as_slice()
    } else {
        field.as_bytes()
    };
    let raw = STANDARD.decode(helm).ok()?;
    if raw.starts_with(&[0x1f, 0x8b]) {
        // Buffered: serde_json reads a byte at a time.
        serde_json::from_reader(BufReader::new(GzDecoder::new(raw.as_slice()).take(MAX_RECORD))).ok()
    } else {
        serde_json::from_slice(&raw).ok()
    }
}

/// The record's chart and info; `None` when it doesn't decode (as
/// [`decode_json`]).
pub fn decode_record(obj: &DynamicObject) -> Option<ReleaseInfo> {
    let Record { chart, info } = decode_json(obj)?;
    if chart.is_none() && info.is_none() {
        return None;
    }
    let meta = chart.and_then(|c| c.metadata);
    let (chart, chart_version, app_version) = match meta {
        Some(m) => (m.name, m.version, m.app_version),
        None => (None, None, None),
    };
    let info = info.unwrap_or(Info { status: None, description: None, last_deployed: None });
    let updated = info
        .last_deployed
        .and_then(|t| t.parse::<Timestamp>().ok())
        .map(|t| t.as_second())
        // Go's zero time: never deployed.
        .filter(|&t| t > 0);
    Some(ReleaseInfo {
        chart: chart.unwrap_or_default(),
        chart_version: chart_version.unwrap_or_default(),
        app_version: app_version.unwrap_or_default(),
        status: label(obj, "status").map(str::to_owned).or(info.status).unwrap_or_default(),
        description: info.description.unwrap_or_default(),
        updated,
    })
}

/// `text`, or `-` when empty.
fn or_dash(text: &str) -> String {
    if text.is_empty() { "-".to_owned() } else { text.to_owned() }
}

/// `web-1.2.0`; `-` when the record didn't decode.
fn chart_cell(info: &ReleaseInfo) -> String {
    match (info.chart.as_str(), info.chart_version.as_str()) {
        ("", _) => "-".to_owned(),
        (chart, "") => chart.to_owned(),
        (chart, version) => format!("{chart}-{version}"),
    }
}

fn health(status: &str) -> Health {
    match status {
        "failed" => Health::Error,
        s if s.starts_with("pending") || s == "uninstalling" => Health::Warn,
        _ => Health::Ok,
    }
}

/// A record as the rows need it: whose revision it is, its labels, and what
/// decoding it found. Never the record itself.
#[derive(Debug, Clone)]
struct Kept {
    /// Its resourceVersion: unchanged, it isn't decoded again.
    rv: Option<String>,
    namespace: String,
    release: String,
    version: i64,
    secret: bool,
    /// The record's own name.
    object: String,
    /// The `status` label.
    status: String,
    created: Option<i64>,
    /// What decoding found; `None` before it is decoded, or when it didn't decode.
    info: Option<ReleaseInfo>,
    decoded: bool,
}

impl Kept {
    /// Its labels only: nothing is decoded yet.
    fn of(obj: &DynamicObject) -> Option<Self> {
        let (ns, release, version) = release_of(obj)?;
        Some(Self {
            rv: obj.metadata.resource_version.clone(),
            namespace: ns.to_owned(),
            release: release.to_owned(),
            version,
            secret: is_secret(obj),
            object: obj.metadata.name.clone().unwrap_or_default(),
            status: label(obj, "status").unwrap_or_default().to_owned(),
            created: obj.metadata.creation_timestamp.as_ref().map(|t| t.0.as_second()),
            info: None,
            decoded: false,
        })
    }

    fn of_release(&self, ns: &str, name: &str) -> bool {
        self.namespace == ns && self.release == name
    }

    /// Whether `other` is a later record of the same release: a higher
    /// revision, or the same one from a Secret where this is a ConfigMap.
    fn superseded_by(&self, other: &Kept) -> bool {
        other.of_release(&self.namespace, &self.release)
            && (other.version > self.version || (other.version == self.version && other.secret && !self.secret))
    }

    /// What the row shows: decoded, else its label status and dashes.
    fn shown(&self) -> ReleaseInfo {
        self.info.clone().unwrap_or_else(|| ReleaseInfo { status: self.status.clone(), ..ReleaseInfo::default() })
    }
}

/// The key a record is kept by: its uid, else where it is.
fn record_key(obj: &DynamicObject) -> String {
    let m = &obj.metadata;
    m.uid.clone().unwrap_or_else(|| {
        let kind = if is_secret(obj) { "secret" } else { "configmap" };
        format!("{kind}/{}/{}", m.namespace.as_deref().unwrap_or_default(), m.name.as_deref().unwrap_or_default())
    })
}

/// Helm's records as a watch delivers them (Secrets and ConfigMaps, each
/// listed on its own), kept as what the rows need and never as the records.
/// A record is decoded only when it is (or may soon be) shown and has
/// changed since it was last decoded (by its resourceVersion): in a release
/// list, only the latest two records of each release (a relist's at its
/// end, when they are known), the one before the latest so that it shows
/// at once when the latest is deleted by hand (the usual fix for a stuck
/// `pending-upgrade`); in a release's history, every record.
#[derive(Default)]
pub struct Releases {
    /// A release's history: every record is shown, so decoded.
    all: bool,
    /// By key ([`record_key`]).
    records: HashMap<String, Kept>,
    /// A relist in progress, of the Secrets (`[0]`) or the ConfigMaps
    /// (`[1]`): the records so far, which replace that kind's when it ends.
    relisting: [Option<HashMap<String, Kept>>; 2],
    /// While a release list is relisted: the latest record of each release
    /// so far, by its key, to decode when the list is in.
    pending: [HashMap<String, DynamicObject>; 2],
    /// How many records were decoded.
    decoded: u64,
}

/// The records awaiting decoding hold release values: never printed.
impl std::fmt::Debug for Releases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pending = self.pending.iter().map(HashMap::len).sum::<usize>();
        f.debug_struct("Releases")
            .field("all", &self.all)
            .field("records", &self.records)
            .field("relisting", &self.relisting)
            .field("pending", &format_args!("<{pending} records redacted>"))
            .field("decoded", &self.decoded)
            .finish()
    }
}

/// How many of each release's newest records a release list decodes.
const DECODED_PER_RELEASE: usize = 2;

fn source(secrets: bool) -> usize {
    usize::from(!secrets)
}

impl Releases {
    /// For a release list (`all` false) or one release's history.
    pub fn new(all: bool) -> Self {
        Self { all, ..Self::default() }
    }

    /// A list of the Secrets (`secrets`) or the ConfigMaps begins: what
    /// they had stays shown until it ends.
    pub fn relist(&mut self, secrets: bool) {
        self.relisting[source(secrets)] = Some(HashMap::new());
        self.pending[source(secrets)].clear();
    }

    /// The list began by [`Releases::relist`] is in: its records replace
    /// that kind's, the latest of each release decoded.
    pub fn relisted(&mut self, secrets: bool) {
        let i = source(secrets);
        let Some(mut listed) = self.relisting[i].take() else { return };
        for (key, obj) in std::mem::take(&mut self.pending[i]) {
            let newest = listed.get(&key).is_some_and(|r| self.among_newest(r, &listed, secrets, false));
            if newest && let Some(r) = listed.get_mut(&key) {
                self.decoded += 1;
                (r.info, r.decoded) = (decode_record(&obj), true);
            }
        }
        self.records.retain(|_, r| r.secret != secrets);
        self.records.extend(listed);
    }

    /// The Secrets or ConfigMaps can't be read: what they had goes.
    pub fn forget(&mut self, secrets: bool) {
        let i = source(secrets);
        self.relisting[i] = None;
        self.pending[i].clear();
        self.records.retain(|_, r| r.secret != secrets);
    }

    /// Whether `r` is among the newest [`DECODED_PER_RELEASE`] records of
    /// its release: among `listed` (a relist of its kind) and what is kept
    /// of the other kind, and with `own_kept` what is kept of its own.
    fn among_newest(&self, r: &Kept, listed: &HashMap<String, Kept>, secrets: bool, own_kept: bool) -> bool {
        let kept = self.records.values().filter(|o| own_kept || o.secret != secrets);
        listed.values().chain(kept).filter(|o| r.superseded_by(o)).count() < DECODED_PER_RELEASE
    }

    /// A record arrived or changed.
    pub fn apply(&mut self, obj: &DynamicObject) {
        let Some(mut record) = Kept::of(obj) else { return };
        let (key, secrets) = (record_key(obj), record.secret);
        let i = source(secrets);
        // Unchanged since it was decoded: what it decoded to stands.
        let known = self.relisting[i].as_ref().and_then(|l| l.get(&key)).or_else(|| self.records.get(&key));
        if let Some(k) = known.filter(|k| k.decoded && k.rv.is_some() && k.rv == record.rv) {
            (record.info, record.decoded) = (k.info.clone(), true);
        }
        match self.relisting[i].take() {
            Some(mut listed) => {
                let defer = !record.decoded && !self.all && self.among_newest(&record, &listed, secrets, false);
                if !record.decoded && self.all {
                    self.decode(&mut record, obj);
                }
                listed.insert(key.clone(), record);
                if defer {
                    // Only the newest so far wait for decoding.
                    self.pending[i].insert(key, obj.clone());
                    let newest: Vec<String> = self.pending[i]
                        .keys()
                        .filter(|k| listed.get(*k).is_some_and(|o| self.among_newest(o, &listed, secrets, false)))
                        .cloned()
                        .collect();
                    self.pending[i].retain(|k, _| newest.contains(k));
                }
                self.relisting[i] = Some(listed);
            }
            None => {
                if !record.decoded && (self.all || self.among_newest(&record, &HashMap::new(), secrets, true)) {
                    self.decode(&mut record, obj);
                }
                self.records.insert(key, record);
            }
        }
    }

    fn decode(&mut self, record: &mut Kept, obj: &DynamicObject) {
        self.decoded += 1;
        (record.info, record.decoded) = (decode_record(obj), true);
    }

    /// A record was deleted.
    pub fn delete(&mut self, obj: &DynamicObject) {
        self.records.remove(&record_key(obj));
    }

    /// How many records were decoded so far.
    pub fn decoded(&self) -> u64 {
        self.decoded
    }

    /// The latest record of each release kept, by (namespace, name).
    fn latest(&self) -> BTreeMap<(&str, &str), &Kept> {
        let mut latest: BTreeMap<(&str, &str), &Kept> = BTreeMap::new();
        for r in self.records.values() {
            let slot = latest.entry((r.namespace.as_str(), r.release.as_str())).or_insert(r);
            if slot.superseded_by(r) {
                *slot = r;
            }
        }
        latest
    }

    /// The releases as `helm list` has them, cells as [`release_columns`]:
    /// the latest revision (highest `version` label) of each (namespace,
    /// name), the Secret's when a ConfigMap has it too; uninstalled ones
    /// (kept with `--keep-history`) hidden. Sorted by namespace and name;
    /// the key is `namespace/name`.
    pub fn rows(&self) -> Vec<RowRef> {
        self.latest()
            .into_iter()
            .filter(|(_, r)| r.status != "uninstalled")
            .map(|((ns, name), r)| {
                let info = r.shown();
                RowRef::new(Row {
                    key: format!("{ns}/{name}"),
                    namespace: ns.to_owned(),
                    name: name.to_owned(),
                    cells: vec![
                        r.version.to_string(),
                        or_dash(&info.status),
                        chart_cell(&info),
                        or_dash(&info.app_version),
                        time_cell(info.updated),
                    ]
                    .into(),
                    created: r.created,
                    health: health(&info.status),
                    ..Row::default()
                })
            })
            .collect()
    }

    /// Release `name`'s revisions in `ns`, newest first, cells as
    /// [`release_history_columns`], the Secret's record when a ConfigMap
    /// has the same revision. The key and name are the revision; the
    /// `deployed` one gets the `●` lead.
    pub fn history_rows(&self, ns: &str, name: &str) -> Vec<RowRef> {
        let mut revisions: BTreeMap<i64, &Kept> = BTreeMap::new();
        for r in self.records.values().filter(|r| r.of_release(ns, name)) {
            let slot = revisions.entry(r.version).or_insert(r);
            if slot.superseded_by(r) {
                *slot = r;
            }
        }
        revisions
            .into_iter()
            .rev()
            .map(|(version, r)| {
                let info = r.shown();
                RowRef::new(Row {
                    key: version.to_string(),
                    namespace: ns.to_owned(),
                    name: version.to_string(),
                    cells: vec![
                        version.to_string(),
                        time_cell(info.updated),
                        or_dash(&info.status),
                        chart_cell(&info),
                        or_dash(&info.app_version),
                        or_dash(&info.description),
                    ]
                    .into(),
                    created: r.created,
                    health: health(&info.status),
                    current: info.status == "deployed",
                    record: Some(Box::new(RecordRef { secret: r.secret, name: r.object.clone() })),
                    ..Row::default()
                })
            })
            .collect()
    }
}

/// An UPDATED cell: Unix seconds, or `-` when the record didn't say (the
/// table draws a time column's `-` as it is).
fn time_cell(at: Option<i64>) -> String {
    at.map_or_else(|| "-".to_owned(), |t| t.to_string())
}

/// `records` as one list of Secrets and ConfigMaps, read at once.
fn stored(records: &[DynamicObject], all: bool) -> Releases {
    let mut store = Releases::new(all);
    store.relist(true);
    store.relist(false);
    records.iter().for_each(|r| store.apply(r));
    store.relisted(true);
    store.relisted(false);
    store
}

/// The release rows of `records`, as [`Releases::rows`]; only the records
/// shown are decoded.
pub fn release_rows(records: &[DynamicObject]) -> Vec<RowRef> {
    stored(records, false).rows()
}

/// The release list's columns: NAME and NAMESPACE are the rows' own, then
/// REVISION, STATUS, CHART, APP VERSION, UPDATED (an age, its cell Unix seconds).
pub fn release_columns() -> ColumnSet {
    ColumnSet::fixed_kinds(&[
        ("REVISION", ColKind::Number),
        ("STATUS", ColKind::Text),
        ("CHART", ColKind::Text),
        ("APP VERSION", ColKind::Text),
        ("UPDATED", ColKind::Age),
    ])
}

/// Release `name`'s revisions in `ns`, as [`Releases::history_rows`]; only
/// its records are decoded.
pub fn release_history_rows(records: &[DynamicObject], ns: &str, name: &str) -> Vec<RowRef> {
    let mine: Vec<DynamicObject> =
        records.iter().filter(|o| release_of(o).is_some_and(|(n, r, _)| n == ns && r == name)).cloned().collect();
    stored(&mine, true).history_rows(ns, name)
}

/// A release history's columns: REVISION, UPDATED (an age, its cell Unix
/// seconds), STATUS, CHART, APP VERSION, DESCRIPTION.
pub fn release_history_columns() -> ColumnSet {
    ColumnSet::fixed_kinds(&[
        ("REVISION", ColKind::Number),
        ("UPDATED", ColKind::Age),
        ("STATUS", ColKind::Text),
        ("CHART", ColKind::Text),
        ("APP VERSION", ColKind::Text),
        ("DESCRIPTION", ColKind::Text),
    ])
}

#[cfg(test)]
mod tests;
