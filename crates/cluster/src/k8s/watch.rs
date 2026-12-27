//! Live tables: list then watch as server-side Tables, so every kind (CRDs
//! too) gets kubectl's columns. Rows are formatted here, once per event.
//! A broken watch reports `Stale`, backs off, and resumes or relists.

use std::time::Duration;

use futures::AsyncBufReadExt;
use futures::stream::{BoxStream, StreamExt};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::ObjectMeta;
use kube::Client;
use model::feed::{Scope, WatchEvent};
use model::kinds::KindInfo;
use model::table::Row;
use serde::Deserialize;

const ACCEPT_TABLE: &str = "application/json;as=Table;v=v1;g=meta.k8s.io,application/json";
const PAGE: u32 = 500;
/// Servers end watches after this long; we then resume from the last version.
const WATCH_TIMEOUT_SECS: u32 = 290;
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// Events taken together into one batch when they arrive at once.
const BATCH: usize = 512;
/// Wide columns worth showing anyway.
const EXTRA_COLUMNS: [&str; 2] = ["IP", "Node"];

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableObject {
    #[serde(default, deserialize_with = "null_as_empty")]
    column_definitions: Vec<ColumnDefinition>,
    #[serde(default, deserialize_with = "null_as_empty")]
    rows: Vec<TableRow>,
    #[serde(default)]
    metadata: ListMeta,
}

/// Servers send `"rows": null` for an empty list.
fn null_as_empty<'de, D, T>(d: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Option::<Vec<T>>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ListMeta {
    #[serde(rename = "resourceVersion")]
    resource_version: Option<String>,
    #[serde(rename = "continue")]
    next: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ColumnDefinition {
    name: String,
    #[serde(default)]
    priority: i32,
}

#[derive(Debug, Clone, Deserialize)]
struct TableRow {
    cells: Vec<serde_json::Value>,
    object: Option<RowObject>,
}

#[derive(Debug, Clone, Deserialize)]
struct RowObject {
    #[serde(default)]
    metadata: ObjectMeta,
    /// The rest of the object, asked for only for kinds formatted here.
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

/// Which server columns to show, and under what names.
#[derive(Debug, Clone, PartialEq)]
pub struct Columns {
    keep: Vec<usize>,
    names: Vec<String>,
    namespace: bool,
    /// Where a STATUS worked out from the counts goes (deployments,
    /// stateful sets and daemon sets have none of their own).
    status_at: Option<usize>,
    /// Rows formatted here from the object, not from the server's cells.
    custom: Option<super::argo::Custom>,
    /// An event's last-seen age and its count, among the server's columns.
    event: Option<(usize, Option<usize>)>,
}

impl Columns {
    /// kubectl's default columns plus IP and NODE; NAMESPACE first when
    /// listing a namespaced kind across all namespaces.
    pub fn pick(table: &TableObject, all_namespaces: bool, kind: &KindInfo) -> Columns {
        if let Some(custom) = super::argo::Custom::of(&kind.group, &kind.plural) {
            let mut names: Vec<String> = custom.columns().iter().map(|c| c.to_string()).collect();
            if all_namespaces {
                names.insert(0, "NAMESPACE".into());
            }
            return Columns {
                keep: vec![],
                names,
                namespace: all_namespaces,
                status_at: None,
                custom: Some(custom),
                event: None,
            };
        }
        let keep: Vec<usize> = table
            .column_definitions
            .iter()
            .enumerate()
            .filter(|(_, c)| c.priority == 0 || EXTRA_COLUMNS.contains(&c.name.as_str()))
            .map(|(i, _)| i)
            .collect();
        let mut names: Vec<String> =
            keep.iter().map(|&i| table.column_definitions[i].name.to_uppercase()).collect();
        if all_namespaces {
            names.insert(0, "NAMESPACE".into());
        }
        let workload = kind.group == "apps"
            && matches!(kind.plural.as_str(), "deployments" | "statefulsets" | "daemonsets");
        let status_at = if workload && !names.iter().any(|n| n == "STATUS") {
            let at = names.iter().position(|n| n == "READY").map_or(names.len(), |i| i + 1);
            names.insert(at, "STATUS".into());
            Some(at)
        } else {
            None
        };
        let find = |name: &str| table.column_definitions.iter().position(|c| c.name == name);
        let event = (kind.plural == "events")
            .then(|| find("Last Seen").map(|seen| (seen, find("Count"))))
            .flatten();
        Columns { keep, names, namespace: all_namespaces, status_at, custom: None, event }
    }

    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// The table's rows, formatted; rows without object metadata are skipped.
    pub fn rows(&self, table: &TableObject) -> Vec<Row> {
        table.rows.iter().filter_map(|r| self.row(r)).collect()
    }

    fn row(&self, row: &TableRow) -> Option<Row> {
        let meta = &row.object.as_ref()?.metadata;
        let name = meta.name.clone()?;
        let uid = meta
            .uid
            .clone()
            .unwrap_or_else(|| format!("{}/{name}", meta.namespace.as_deref().unwrap_or("")));
        let mut cells = Vec::with_capacity(self.names.len());
        if self.namespace {
            cells.push(meta.namespace.clone().unwrap_or_default());
        }
        let mut deploys_to = None;
        match self.custom {
            Some(custom) => {
                let object = row.object.as_ref()?;
                let mut whole = serde_json::Value::Object(object.rest.clone());
                whole["metadata"] = serde_json::to_value(meta).unwrap_or_default();
                cells.extend(custom.cells(&whole));
                deploys_to = custom.deploys_to(&whole);
            }
            None => cells
                .extend(self.keep.iter().map(|&i| row.cells.get(i).map(cell).unwrap_or_default())),
        }
        if let Some(at) = self.status_at {
            let mut names = self.names.clone();
            names.remove(at);
            let status = model::health::workload_status(&names, &cells).unwrap_or_default();
            cells.insert(at.min(cells.len()), status.to_string());
        }
        let mut created = meta.creation_timestamp.as_ref().map(|t| t.0.as_second());
        let mut count = None;
        if let Some((seen, count_at)) = self.event {
            // The age as of now, kept as a time so that it goes on ageing.
            let age = row.cells.get(seen).map(cell).and_then(|c| model::table::age_seconds(&c));
            created = age.map(|a| k8s_openapi::jiff::Timestamp::now().as_second() - a as i64);
            count = count_at.and_then(|i| row.cells.get(i)?.as_u64());
        }
        // The controller first, else any owner.
        let owners = meta.owner_references.as_deref().unwrap_or_default();
        let owner = owners
            .iter()
            .find(|o| o.controller == Some(true))
            .or(owners.first())
            .map(|o| (o.kind.clone(), o.name.clone()));
        Some(
            Row::new(uid, meta.namespace.clone(), name, cells)
                .with_created(created)
                .with_owner(owner)
                .with_count(count)
                .with_deploys_to(deploys_to),
        )
    }
}

fn cell(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        other => other.to_string(),
    }
}

fn uid_of(row: &TableRow) -> Option<String> {
    let meta = &row.object.as_ref()?.metadata;
    meta.uid.clone().or_else(|| {
        Some(format!("{}/{}", meta.namespace.as_deref().unwrap_or(""), meta.name.as_deref()?))
    })
}

/// `/api/v1/namespaces/shop/pods` and the like.
pub fn path(kind: &KindInfo, namespace: Option<&str>) -> String {
    let base = if kind.group.is_empty() {
        format!("/api/{}", kind.version)
    } else {
        format!("/apis/{}/{}", kind.group, kind.version)
    };
    match namespace.filter(|_| kind.namespaced) {
        Some(ns) => format!("{base}/namespaces/{ns}/{}", kind.plural),
        None => format!("{base}/{}", kind.plural),
    }
}

fn request(uri: String) -> http::Request<Vec<u8>> {
    http::Request::get(uri)
        .header(http::header::ACCEPT, ACCEPT_TABLE)
        // Watch streams are read line by line; keep them uncompressed.
        .header(http::header::ACCEPT_ENCODING, "identity")
        .body(Vec::new())
        .expect("valid request")
}

/// One line of a watch stream.
#[derive(Debug, Deserialize)]
struct RawEvent {
    #[serde(rename = "type")]
    kind: String,
    object: serde_json::Value,
}

#[derive(Debug)]
enum Event {
    Upsert(TableObject),
    Delete(TableObject),
    Bookmark(String),
    /// The server's Status: code and message.
    Error(u16, String),
}

fn parse_event(line: &str) -> Result<Event, String> {
    let raw: RawEvent = serde_json::from_str(line).map_err(|e| format!("bad watch event: {e}"))?;
    let table = |v: serde_json::Value| {
        serde_json::from_value::<TableObject>(v).map_err(|e| format!("bad watch event: {e}"))
    };
    match raw.kind.as_str() {
        "ADDED" | "MODIFIED" => table(raw.object).map(Event::Upsert),
        "DELETED" => table(raw.object).map(Event::Delete),
        "BOOKMARK" => Ok(Event::Bookmark(
            raw.object["metadata"]["resourceVersion"].as_str().unwrap_or_default().to_string(),
        )),
        "ERROR" => Ok(Event::Error(
            raw.object["code"].as_u64().unwrap_or(0) as u16,
            raw.object["message"].as_str().unwrap_or("watch error").to_string(),
        )),
        other => Err(format!("unknown watch event {other:?}")),
    }
}

/// Lists every page. Returns the first page's table shape, all rows and the
/// list's resource version.
/// `&labelSelector=…&fieldSelector=…` for the scope, already encoded.
pub fn selectors(scope: &Scope) -> String {
    let mut out = String::new();
    if let Some(labels) = scope.labels.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!("&labelSelector={}", encode(labels)));
    }
    if let Some(fields) = scope.fields.as_deref().filter(|s| !s.is_empty()) {
        out.push_str(&format!("&fieldSelector={}", encode(fields)));
    }
    out
}

async fn list(
    client: &Client,
    path: &str,
    selectors: &str,
) -> kube::Result<(TableObject, Vec<TableRow>, String)> {
    let mut next: Option<String> = None;
    let mut first: Option<TableObject> = None;
    let mut rows = Vec::new();
    loop {
        let mut uri = format!("{path}?limit={PAGE}{selectors}");
        if let Some(token) = &next {
            uri.push_str(&format!("&continue={}", encode(token)));
        }
        let mut page: TableObject = client.request(request(uri)).await?;
        rows.append(&mut page.rows);
        next = page.metadata.next.clone().filter(|t| !t.is_empty());
        first.get_or_insert(page);
        if next.is_none() {
            break;
        }
    }
    let first = first.unwrap_or_default();
    let version = first.metadata.resource_version.clone().unwrap_or_default();
    Ok((first, rows, version))
}

pub fn watch(client: Client, kind: KindInfo, scope: Scope) -> BoxStream<'static, WatchEvent> {
    let path = path(&kind, scope.namespace.as_deref());
    let mut selectors = selectors(&scope);
    // Kinds formatted here need the whole object in each row.
    if super::argo::Custom::of(&kind.group, &kind.plural).is_some() {
        selectors.push_str("&includeObject=Object");
    }
    let all_namespaces = kind.namespaced && scope.namespace.is_none();
    async_stream::stream! {
        let mut backoff = Duration::from_secs(1);
        let mut shown: Option<Columns> = None;
        'relist: loop {
            let (shape, rows, mut version) = match list(&client, &path, &selectors).await {
                Ok(listed) => listed,
                Err(e) => {
                    tracing::warn!("list {path}: {e}");
                    yield WatchEvent::Stale(short_error(&e));
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    continue 'relist;
                }
            };
            let columns = Columns::pick(&shape, all_namespaces, &kind);
            if shown.as_ref() != Some(&columns) {
                yield WatchEvent::Columns(columns.names().to_vec());
                shown = Some(columns.clone());
            }
            let table = TableObject { rows, ..TableObject::default() };
            yield WatchEvent::Replace(columns.rows(&table));
            backoff = Duration::from_secs(1);

            loop {
                let uri = format!(
                    "{path}?watch=1&resourceVersion={version}&timeoutSeconds={WATCH_TIMEOUT_SECS}{selectors}"
                );
                let body = match client.request_stream(request(uri)).await {
                    Ok(body) => body,
                    Err(e) => {
                        tracing::warn!("watch {path}: {e}");
                        yield WatchEvent::Stale(short_error(&e));
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(MAX_BACKOFF);
                        continue;
                    }
                };
                let mut batches = Box::pin(body.lines().ready_chunks(BATCH));
                while let Some(batch) = batches.next().await {
                    let mut upserts = Vec::new();
                    let mut deletes = Vec::new();
                    for line in batch {
                        let event = match line {
                            Ok(line) if line.trim().is_empty() => continue,
                            Ok(line) => parse_event(&line),
                            Err(e) => Err(e.to_string()),
                        };
                        match event {
                            Ok(Event::Upsert(t)) => {
                                if let Some(v) = latest_version(&t) {
                                    version = v;
                                }
                                upserts.extend(columns.rows(&t));
                            }
                            Ok(Event::Delete(t)) => {
                                if let Some(v) = latest_version(&t) {
                                    version = v;
                                }
                                deletes.extend(t.rows.iter().filter_map(uid_of));
                            }
                            Ok(Event::Bookmark(v)) if !v.is_empty() => version = v,
                            Ok(Event::Bookmark(_)) => {}
                            Ok(Event::Error(410, _)) => {
                                // Our version is too old: list again.
                                tracing::debug!("watch {path}: expired, relisting");
                                continue 'relist;
                            }
                            Ok(Event::Error(_, message)) | Err(message) => {
                                tracing::warn!("watch {path}: {message}");
                                yield WatchEvent::Stale(message);
                                tokio::time::sleep(backoff).await;
                                backoff = (backoff * 2).min(MAX_BACKOFF);
                                continue 'relist;
                            }
                        }
                    }
                    if !upserts.is_empty() || !deletes.is_empty() {
                        yield WatchEvent::Changes { upserts, deletes };
                    }
                }
                // The server closed the watch (its timeout): resume.
            }
        }
    }
    .boxed()
}

/// Percent-encodes a query value.
pub fn encode(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn latest_version(table: &TableObject) -> Option<String> {
    table.rows.iter().rev().find_map(|r| r.object.as_ref()?.metadata.resource_version.clone())
}

fn short_error(e: &kube::Error) -> String {
    match e {
        kube::Error::Api(status) => status.message.clone(),
        // Not the plugin's output: it can say anything.
        kube::Error::Auth(kube::client::AuthError::AuthExecRun { cmd, .. }) => {
            format!("credentials: the {cmd} plugin failed")
        }
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pods_table() -> TableObject {
        serde_json::from_value(json!({
            "kind": "Table",
            "apiVersion": "meta.k8s.io/v1",
            "metadata": {"resourceVersion": "123"},
            "columnDefinitions": [
                {"name": "Name", "type": "string", "priority": 0},
                {"name": "Ready", "type": "string", "priority": 0},
                {"name": "Status", "type": "string", "priority": 0},
                {"name": "Restarts", "type": "string", "priority": 0},
                {"name": "Age", "type": "string", "priority": 0},
                {"name": "IP", "type": "string", "priority": 1},
                {"name": "Node", "type": "string", "priority": 1},
                {"name": "Nominated Node", "type": "string", "priority": 1}
            ],
            "rows": [{
                "cells": ["web-1", "1/1", "Running", 0, "3h", "10.0.0.5", "kind-worker", "<none>"],
                "object": {"kind": "PartialObjectMetadata", "metadata": {
                    "name": "web-1", "namespace": "shop", "uid": "u-1",
                    "resourceVersion": "120", "creationTimestamp": "2026-12-26T10:00:00Z",
                    "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet",
                        "name": "web-5f6d8c", "uid": "rs-1", "controller": true}]
                }}
            }, {
                "cells": ["no-meta", "", "", 0, "", "", "", ""]
            }]
        }))
        .unwrap()
    }

    fn pods_kind() -> KindInfo {
        KindInfo {
            group: "".into(),
            version: "v1".into(),
            kind: "Pod".into(),
            plural: "pods".into(),
            short_names: vec![],
            namespaced: true,
            verbs: vec![],
            subresources: vec![],
        }
    }

    #[test]
    fn deployments_get_a_status_beside_ready() {
        let t: TableObject = serde_json::from_value(json!({
            "columnDefinitions": [
                {"name": "Name", "priority": 0}, {"name": "Ready", "priority": 0},
                {"name": "Up-to-date", "priority": 0}, {"name": "Available", "priority": 0},
                {"name": "Age", "priority": 0}
            ],
            "rows": [{"cells": ["web", "1/3", 3, 1, "1h"],
                "object": {"metadata": {"name": "web", "namespace": "shop", "uid": "d1"}}}]
        }))
        .unwrap();
        let deploy = KindInfo {
            group: "apps".into(),
            kind: "Deployment".into(),
            plural: "deployments".into(),
            ..pods_kind()
        };
        let c = Columns::pick(&t, false, &deploy);
        assert_eq!(c.names(), ["NAME", "READY", "STATUS", "UP-TO-DATE", "AVAILABLE", "AGE"]);
        assert_eq!(c.rows(&t)[0].cells, ["web", "1/3", "Progressing", "3", "1", "1h"]);
    }

    #[test]
    fn default_columns_plus_ip_and_node() {
        let c = Columns::pick(&pods_table(), false, &pods_kind());
        assert_eq!(c.names(), ["NAME", "READY", "STATUS", "RESTARTS", "AGE", "IP", "NODE"]);
    }

    #[test]
    fn rows_are_formatted_with_metadata() {
        let t = pods_table();
        let rows = Columns::pick(&t, false, &pods_kind()).rows(&t);
        assert_eq!(rows.len(), 1, "rows without metadata are skipped");
        let r = &rows[0];
        assert_eq!(
            (r.uid.as_str(), r.name.as_str(), r.namespace.as_deref()),
            ("u-1", "web-1", Some("shop"))
        );
        assert_eq!(r.cells, ["web-1", "1/1", "Running", "0", "3h", "10.0.0.5", "kind-worker"]);
        assert_eq!(r.created, Some(1_798_279_200));
        assert_eq!(r.owner, Some(("ReplicaSet".to_string(), "web-5f6d8c".to_string())));
    }

    #[test]
    fn all_namespaces_adds_a_namespace_column() {
        let t = pods_table();
        let c = Columns::pick(&t, true, &pods_kind());
        assert_eq!(c.names()[0], "NAMESPACE");
        assert_eq!(c.rows(&t)[0].cells[0], "shop");
    }

    #[test]
    fn paths() {
        let k = |group: &str, namespaced: bool| KindInfo {
            group: group.into(),
            version: "v1".into(),
            kind: "X".into(),
            plural: "xs".into(),
            short_names: vec![],
            namespaced,
            verbs: vec![],
            subresources: vec![],
        };
        assert_eq!(path(&k("", true), Some("shop")), "/api/v1/namespaces/shop/xs");
        assert_eq!(path(&k("", true), None), "/api/v1/xs");
        assert_eq!(path(&k("apps", true), Some("a")), "/apis/apps/v1/namespaces/a/xs");
        assert_eq!(path(&k("", false), Some("shop")), "/api/v1/xs", "cluster-scoped ignores ns");
    }

    #[test]
    fn empty_lists_may_have_null_rows() {
        let t: TableObject = serde_json::from_value(json!({
            "kind": "Table",
            "columnDefinitions": [{"name": "Name", "priority": 0}],
            "rows": null
        }))
        .unwrap();
        assert!(t.rows.is_empty());
    }

    #[test]
    fn selectors_go_in_the_query() {
        let scope = Scope {
            namespace: None,
            labels: Some("app=web".into()),
            fields: Some("involvedObject.name=web-1".into()),
        };
        assert_eq!(
            selectors(&scope),
            "&labelSelector=app%3Dweb&fieldSelector=involvedObject.name%3Dweb-1"
        );
        assert_eq!(selectors(&Scope::default()), "");
    }

    #[test]
    fn query_values_are_encoded() {
        assert_eq!(encode("eyJ2Ijoi+/=="), "eyJ2Ijoi%2B%2F%3D%3D");
        assert_eq!(encode("app=web,tier!=db"), "app%3Dweb%2Ctier%21%3Ddb");
    }

    #[test]
    fn watch_lines_parse() {
        let line = json!({"type": "MODIFIED", "object": {"kind": "Table", "rows": [{
            "cells": ["web-1"], "object": {"metadata": {"name": "web-1", "uid": "u-1", "resourceVersion": "130"}}
        }]}})
        .to_string();
        let Ok(Event::Upsert(t)) = parse_event(&line) else { panic!("{line}") };
        assert_eq!(latest_version(&t).as_deref(), Some("130"));
        let gone = json!({"type": "ERROR", "object": {"kind": "Status", "code": 410, "message": "too old"}});
        assert!(matches!(parse_event(&gone.to_string()), Ok(Event::Error(410, _))));
        let mark = json!({"type": "BOOKMARK", "object": {"metadata": {"resourceVersion": "140"}}});
        assert!(matches!(parse_event(&mark.to_string()), Ok(Event::Bookmark(v)) if v == "140"));
        assert!(parse_event("{not json").is_err());
    }

    #[test]
    fn deleted_rows_are_found_by_uid() {
        let t = pods_table();
        assert_eq!(uid_of(&t.rows[0]).as_deref(), Some("u-1"));
        assert_eq!(latest_version(&t).as_deref(), Some("120"));
    }
}
