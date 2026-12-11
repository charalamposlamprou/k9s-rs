//! Helm v3 releases, from the records Helm keeps in the cluster: Secrets
//! (its default) or ConfigMaps labelled `owner=helm`, one per revision.
//! Nothing here talks to the cluster.
//!
//! A record holds the release's values, which may be secrets. Decoding
//! keeps only the chart's name and versions and the revision's status,
//! description and time ([`ReleaseInfo`]); nothing else is kept, shown or
//! logged.

use std::collections::BTreeMap;
use std::io::Read;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::read::GzDecoder;
use k8s_openapi::jiff::Timestamp;
use kube::core::DynamicObject;
use serde::Deserialize;

use crate::model::columns::{ColKind, ColumnSet};
use crate::model::row::{Health, Row, RowRef};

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

/// The record's chart and info; `None` when it doesn't decode. A Secret's
/// `data.release` is the API's base64 of Helm's base64, a ConfigMap's only
/// Helm's; under it, gzipped JSON (by its magic bytes, as Helm tells) or
/// plain JSON.
pub fn decode_record(obj: &DynamicObject) -> Option<ReleaseInfo> {
    let field = obj.data.pointer("/data/release")?.as_str()?;
    let api;
    let helm = if is_secret(obj) {
        api = STANDARD.decode(field).ok()?;
        api.as_slice()
    } else {
        field.as_bytes()
    };
    let raw = STANDARD.decode(helm).ok()?;
    let record: Option<Record> = if raw.starts_with(&[0x1f, 0x8b]) {
        serde_json::from_reader(GzDecoder::new(raw.as_slice()).take(MAX_RECORD)).ok()
    } else {
        serde_json::from_slice(&raw).ok()
    };
    drop(raw);
    let Record { chart, info } = record?;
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

/// What a row shows of `obj`: decoded, else its label status and dashes.
fn shown(obj: &DynamicObject) -> ReleaseInfo {
    decode_record(obj).unwrap_or_else(|| ReleaseInfo {
        status: label(obj, "status").unwrap_or_default().to_owned(),
        ..ReleaseInfo::default()
    })
}

/// Keeps `obj` in `slot` unless what's there is a Secret and it isn't: the
/// same revision in both, the Secret wins.
fn prefer_secret<'a>(slot: &mut Option<&'a DynamicObject>, obj: &'a DynamicObject) {
    if slot.is_none_or(|old| !is_secret(old)) {
        *slot = Some(obj);
    }
}

/// The releases as `helm list` has them, cells as [`release_columns`]: the
/// latest revision (highest `version` label) of each (namespace, name), the
/// Secret's when a ConfigMap has it too; uninstalled ones (kept with
/// `--keep-history`) hidden. Only those records are decoded. Sorted by
/// namespace and name; the key is `namespace/name`.
pub fn release_rows(records: &[DynamicObject]) -> Vec<RowRef> {
    let mut latest: BTreeMap<(&str, &str), (i64, Option<&DynamicObject>)> = BTreeMap::new();
    for obj in records {
        let Some((ns, name, version)) = release_of(obj) else { continue };
        let slot = latest.entry((ns, name)).or_insert((version, None));
        if version > slot.0 {
            *slot = (version, None);
        }
        if version == slot.0 {
            prefer_secret(&mut slot.1, obj);
        }
    }
    latest
        .into_iter()
        .filter_map(|((ns, name), (version, obj))| Some((ns, name, version, obj?)))
        .filter(|(_, _, _, obj)| label(obj, "status") != Some("uninstalled"))
        .map(|(ns, name, version, obj)| {
            let info = shown(obj);
            RowRef::new(Row {
                key: format!("{ns}/{name}"),
                namespace: ns.to_owned(),
                name: name.to_owned(),
                cells: vec![
                    version.to_string(),
                    or_dash(&info.status),
                    chart_cell(&info),
                    or_dash(&info.app_version),
                    info.updated.map(|t| t.to_string()).unwrap_or_default(),
                ]
                .into(),
                created: obj.metadata.creation_timestamp.as_ref().map(|t| t.0.as_second()),
                health: health(&info.status),
                ..Row::default()
            })
        })
        .collect()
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

/// Release `name`'s revisions in `ns`, newest first, cells as
/// [`release_history_columns`]; each record decoded, the Secret's when a
/// ConfigMap has the same revision. The key and name are the revision; the
/// `deployed` one gets the `●` lead.
pub fn release_history_rows(records: &[DynamicObject], ns: &str, name: &str) -> Vec<RowRef> {
    let mut revisions: BTreeMap<i64, Option<&DynamicObject>> = BTreeMap::new();
    for obj in records {
        match release_of(obj) {
            Some((n, r, version)) if n == ns && r == name => prefer_secret(revisions.entry(version).or_default(), obj),
            _ => {}
        }
    }
    revisions
        .into_iter()
        .rev()
        .filter_map(|(version, obj)| Some((version, obj?)))
        .map(|(version, obj)| {
            let info = shown(obj);
            RowRef::new(Row {
                key: version.to_string(),
                namespace: ns.to_owned(),
                name: version.to_string(),
                cells: vec![
                    version.to_string(),
                    info.updated.map(|t| t.to_string()).unwrap_or_default(),
                    or_dash(&info.status),
                    chart_cell(&info),
                    or_dash(&info.app_version),
                    or_dash(&info.description),
                ]
                .into(),
                created: obj.metadata.creation_timestamp.as_ref().map(|t| t.0.as_second()),
                health: health(&info.status),
                current: info.status == "deployed",
                ..Row::default()
            })
        })
        .collect()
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
