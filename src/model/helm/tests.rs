use std::io::Write;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};

use super::*;
use crate::model::columns::ColKind;
use crate::model::row::Health;

/// What a record's values hold, and must never be shown.
pub(super) const SECRET: &str = "s3cr3t-value";

/// A release as Helm stores it: the chart (with its values and templates),
/// the user's values, the rendered manifest and `info`. Values everywhere.
fn release(name: &str, version: i64, chart_version: &str, status: &str, description: &str) -> Value {
    json!({
        "name": name,
        "namespace": "shop",
        "version": version,
        "info": {
            "first_deployed": "2026-12-01T10:00:00.123456+02:00",
            "last_deployed": "2026-12-11T15:16:29.693379+02:00",
            "deleted": "",
            "description": description,
            "status": status,
            "notes": format!("password: {SECRET}"),
        },
        "chart": {
            "metadata": {"name": "web", "version": chart_version, "appVersion": "1.27.3", "apiVersion": "v2"},
            "templates": [{"name": "templates/secret.yaml", "data": STANDARD.encode(format!("pw: {SECRET}"))}],
            "values": {"password": SECRET},
        },
        "config": {"password": SECRET, "nested": {"token": SECRET}},
        "manifest": format!("apiVersion: v1\nkind: Secret\nstringData:\n  password: {SECRET}\n"),
        "hooks": [{"name": "pre", "manifest": SECRET}],
    })
}

pub(super) fn gzip(bytes: &[u8]) -> Vec<u8> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    gz.write_all(bytes).unwrap();
    gz.finish().unwrap()
}

/// Helm's own encoding of `release`: base64 of its gzipped JSON, or of the
/// JSON itself (older records, or a record written uncompressed).
pub(super) fn helm_encoded(release: &Value, gzipped: bool) -> String {
    let json = serde_json::to_vec(release).unwrap();
    STANDARD.encode(if gzipped { gzip(&json) } else { json })
}

pub(super) fn labels(name: &str, version: &str, status: &str) -> Value {
    json!({"name": name, "owner": "helm", "status": status, "version": version, "modifiedAt": "1796994989"})
}

/// A Helm Secret as the API serves it: `data.release` is the API's base64
/// of Helm's base64.
pub(super) fn secret_with(ns: &str, name: &str, version: &str, status: &str, helm: &str) -> DynamicObject {
    serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "Secret",
        "metadata": {"name": format!("sh.helm.release.v1.{name}.v{version}"), "namespace": ns,
            "creationTimestamp": "2026-12-11T13:16:29Z", "labels": labels(name, version, status)},
        "type": "helm.sh/release.v1",
        "data": {"release": STANDARD.encode(helm)},
    }))
    .unwrap()
}

/// A Helm ConfigMap: `data.release` is Helm's base64 as it is.
pub(super) fn configmap_with(ns: &str, name: &str, version: &str, status: &str, helm: &str) -> DynamicObject {
    serde_json::from_value(json!({
        "apiVersion": "v1", "kind": "ConfigMap",
        "metadata": {"name": format!("{name}.v{version}"), "namespace": ns,
            "creationTimestamp": "2026-12-11T13:16:29Z", "labels": labels(name, version, status)},
        "data": {"release": helm},
    }))
    .unwrap()
}

fn secret(ns: &str, name: &str, version: i64, chart_version: &str, status: &str) -> DynamicObject {
    let r = release(name, version, chart_version, status, "Upgrade complete");
    secret_with(ns, name, &version.to_string(), status, &helm_encoded(&r, true))
}

fn configmap(ns: &str, name: &str, version: i64, chart_version: &str, status: &str) -> DynamicObject {
    let r = release(name, version, chart_version, status, "Upgrade complete");
    configmap_with(ns, name, &version.to_string(), status, &helm_encoded(&r, true))
}

/// 2026-12-11T15:16:29+02:00.
const DEPLOYED_AT: i64 = 1_796_994_989;

fn cells(row: &RowRef) -> Vec<&str> {
    row.cells.iter().map(String::as_str).collect()
}

#[test]
fn a_secret_record_decodes_to_its_chart_and_info() {
    let info = decode_record(&secret("shop", "web", 3, "2.1.0", "deployed")).unwrap();
    assert_eq!(
        info,
        ReleaseInfo {
            chart: "web".into(),
            chart_version: "2.1.0".into(),
            app_version: "1.27.3".into(),
            status: "deployed".into(),
            description: "Upgrade complete".into(),
            updated: Some(DEPLOYED_AT),
        }
    );
}

#[test]
fn a_configmap_record_decodes_with_one_base64_layer() {
    let info = decode_record(&configmap("shop", "web", 3, "2.1.0", "deployed")).unwrap();
    assert_eq!((info.chart.as_str(), info.chart_version.as_str()), ("web", "2.1.0"));
    assert_eq!(info.updated, Some(DEPLOYED_AT));
}

#[test]
fn an_uncompressed_record_decodes_too() {
    let r = release("web", 1, "1.0.0", "deployed", "Install complete");
    let info = decode_record(&secret_with("shop", "web", "1", "deployed", &helm_encoded(&r, false))).unwrap();
    assert_eq!((info.chart_version.as_str(), info.description.as_str()), ("1.0.0", "Install complete"));
    let info = decode_record(&configmap_with("shop", "web", "1", "deployed", &helm_encoded(&r, false))).unwrap();
    assert_eq!(info.chart_version, "1.0.0");
}

#[test]
fn the_status_is_the_label_not_the_record() {
    // Helm rewrites the label when a release is superseded; the record keeps
    // what it was written with.
    let r = release("web", 1, "1.0.0", "deployed", "Install complete");
    let info = decode_record(&secret_with("shop", "web", "1", "superseded", &helm_encoded(&r, true))).unwrap();
    assert_eq!(info.status, "superseded");
}

#[test]
fn a_record_helm_wrote_decodes() {
    // Captured from `helm install` (v4) of a tiny chart, values `password: s3cr3t-value`;
    // as list items come, without `kind`.
    let obj: DynamicObject = serde_json::from_str(include_str!("real-secret.json")).unwrap();
    assert!(obj.types.is_none());
    let info = decode_record(&obj).unwrap();
    assert_eq!(
        info,
        ReleaseInfo {
            chart: "tiny".into(),
            chart_version: "0.1.0".into(),
            app_version: "1.2.3".into(),
            status: "deployed".into(),
            description: "Install complete".into(),
            updated: Some(DEPLOYED_AT),
        }
    );
    let rows = release_rows(&[obj]);
    assert_eq!(cells(&rows[0]), ["1", "deployed", "tiny-0.1.0", "1.2.3", &DEPLOYED_AT.to_string()]);
    assert!(!format!("{rows:?}").contains(SECRET));
}

#[test]
fn a_secret_list_item_without_kind_is_still_a_secret() {
    let mut obj = secret("shop", "web", 3, "2.1.0", "deployed");
    obj.types = None;
    assert_eq!(decode_record(&obj).unwrap().chart_version, "2.1.0");
    let mut obj = configmap("shop", "web", 3, "2.1.0", "deployed");
    obj.types = None;
    assert_eq!(decode_record(&obj).unwrap().chart_version, "2.1.0");
}

/// Records that don't decode, each holding the secret somewhere.
fn corrupt() -> Vec<DynamicObject> {
    let plain = serde_json::to_string(&release("web", 1, "1.0.0", "deployed", "x")).unwrap();
    let gz = gzip(plain.as_bytes());
    vec![
        // Not base64 at all: the JSON as it is.
        secret_with("shop", "a", "1", "deployed", &plain),
        configmap_with("shop", "b", "1", "deployed", &plain),
        // Gzip cut short.
        secret_with("shop", "c", "1", "deployed", &STANDARD.encode(&gz[..gz.len() / 2])),
        // Base64 of something that isn't JSON.
        secret_with("shop", "d", "1", "deployed", &STANDARD.encode(format!("not json {SECRET}"))),
        // JSON, but not a release.
        secret_with("shop", "e", "1", "deployed", &STANDARD.encode(format!("[\"{SECRET}\"]"))),
        // Only one base64 layer on a Secret.
        serde_json::from_value(json!({"kind": "Secret", "apiVersion": "v1",
            "metadata": {"name": "f", "namespace": "shop", "labels": labels("f", "1", "failed")},
            "type": "helm.sh/release.v1", "data": {"release": STANDARD.encode(&gz)}}))
        .unwrap(),
        // No release at all.
        serde_json::from_value(json!({"kind": "Secret", "apiVersion": "v1",
            "metadata": {"name": "g", "namespace": "shop", "labels": labels("g", "1", "deployed")},
            "type": "helm.sh/release.v1", "data": {}}))
        .unwrap(),
    ]
}

#[test]
fn a_corrupt_record_shows_dashes_and_its_label_status() {
    let records = corrupt();
    for r in &records {
        assert_eq!(decode_record(r), None, "{:?}", r.metadata.name);
    }
    let rows = release_rows(&records);
    assert_eq!(rows.len(), records.len());
    for row in &rows {
        assert_eq!(&cells(row)[..4], ["1", if row.name == "f" { "failed" } else { "deployed" }, "-", "-"]);
        assert_eq!(cells(row)[4], "-", "no time: UPDATED says so");
    }
    let history = release_history_rows(&records, "shop", "a");
    assert_eq!(cells(&history[0]), ["1", "-", "deployed", "-", "-", "-"]);
}

#[test]
fn values_never_reach_a_row_or_its_debug() {
    let mut records = vec![
        secret("shop", "web", 1, "1.0.0", "superseded"),
        secret("shop", "web", 2, "1.1.0", "deployed"),
        configmap("shop", "api", 1, "1.0.0", "failed"),
    ];
    records.extend(corrupt());
    let mut rows = release_rows(&records);
    rows.extend(release_history_rows(&records, "shop", "web"));
    rows.extend(release_history_rows(&records, "shop", "a"));
    assert!(rows.len() > records.len());
    for row in &rows {
        let all = row.cells.iter().chain([&row.key, &row.name, &row.namespace]);
        for text in all.chain(row.labels.iter().flat_map(|(k, v)| [k, v])) {
            assert!(!text.contains(SECRET), "{text}");
        }
    }
    assert!(!format!("{rows:?}").contains(SECRET));
    for r in &records {
        assert!(!format!("{:?}", decode_record(r)).contains(SECRET));
    }
}

#[test]
fn the_latest_revision_of_each_release_is_its_row() {
    let records = vec![
        secret("shop", "web", 2, "1.1.0", "superseded"),
        secret("shop", "web", 10, "1.9.0", "deployed"),
        secret("shop", "web", 9, "1.8.0", "superseded"),
        // Same name, another namespace: another release.
        secret("prod", "web", 1, "1.0.0", "failed"),
        secret("shop", "api", 4, "0.4.0", "pending-upgrade"),
    ];
    let rows = release_rows(&records);
    let got: Vec<(&str, &str, Vec<&str>)> =
        rows.iter().map(|r| (r.namespace.as_str(), r.name.as_str(), cells(r)[..4].to_vec())).collect();
    let at = DEPLOYED_AT.to_string();
    assert_eq!(
        got,
        [
            ("prod", "web", vec!["1", "failed", "web-1.0.0", "1.27.3"]),
            ("shop", "api", vec!["4", "pending-upgrade", "web-0.4.0", "1.27.3"]),
            ("shop", "web", vec!["10", "deployed", "web-1.9.0", "1.27.3"]),
        ]
    );
    assert!(rows.iter().all(|r| r.cells[4] == at));
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["prod/web", "shop/api", "shop/web"]);
    let health: Vec<Health> = rows.iter().map(|r| r.health).collect();
    assert_eq!(health, [Health::Error, Health::Warn, Health::Ok]);
    assert!(rows.iter().all(|r| !r.current), "no lead in the release list");
}

#[test]
fn an_uninstalled_release_is_hidden() {
    let records = vec![
        // Uninstalled with --keep-history: gone, like `helm list`.
        secret("shop", "old", 1, "1.0.0", "superseded"),
        secret("shop", "old", 2, "1.0.0", "uninstalled"),
        // Uninstalled once, installed again since.
        secret("shop", "web", 1, "1.0.0", "uninstalled"),
        secret("shop", "web", 2, "1.0.0", "deployed"),
    ];
    let rows = release_rows(&records);
    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["web"]);
    // Its history still has every revision.
    assert_eq!(release_history_rows(&records, "shop", "old").len(), 2);
}

#[test]
fn a_record_in_both_a_secret_and_a_configmap_reads_from_the_secret() {
    for records in [
        vec![configmap("shop", "web", 3, "from-cm", "deployed"), secret("shop", "web", 3, "from-secret", "deployed")],
        vec![secret("shop", "web", 3, "from-secret", "deployed"), configmap("shop", "web", 3, "from-cm", "deployed")],
    ] {
        let rows = release_rows(&records);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].cells[2], "web-from-secret");
        let history = release_history_rows(&records, "shop", "web");
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].cells[3], "web-from-secret");
    }
}

#[test]
fn records_without_a_name_or_version_label_are_not_releases() {
    let mut a = secret("shop", "web", 1, "1.0.0", "deployed");
    a.metadata.labels.as_mut().unwrap().remove("version");
    let mut b = secret("shop", "api", 1, "1.0.0", "deployed");
    b.metadata.labels.as_mut().unwrap().insert("version".into(), "one".into());
    let mut c = secret("shop", "db", 1, "1.0.0", "deployed");
    c.metadata.labels.as_mut().unwrap().remove("name");
    assert!(release_rows(&[a, b, c]).is_empty());
}

#[test]
fn a_release_history_is_its_revisions_newest_first_with_the_deployed_one_led() {
    let records = vec![
        secret("shop", "web", 1, "1.0.0", "superseded"),
        secret("shop", "web", 3, "1.2.0", "failed"),
        secret("shop", "web", 2, "1.1.0", "deployed"),
        configmap("shop", "web", 4, "1.3.0", "pending-upgrade"),
        // Not this release.
        secret("prod", "web", 7, "9.0.0", "deployed"),
        secret("shop", "api", 8, "9.0.0", "deployed"),
    ];
    let rows = release_history_rows(&records, "shop", "web");
    let at = DEPLOYED_AT.to_string();
    let got: Vec<Vec<&str>> = rows.iter().map(cells).collect();
    assert_eq!(
        got,
        [
            vec!["4", at.as_str(), "pending-upgrade", "web-1.3.0", "1.27.3", "Upgrade complete"],
            vec!["3", &at, "failed", "web-1.2.0", "1.27.3", "Upgrade complete"],
            vec!["2", &at, "deployed", "web-1.1.0", "1.27.3", "Upgrade complete"],
            vec!["1", &at, "superseded", "web-1.0.0", "1.27.3", "Upgrade complete"],
        ]
    );
    let current: Vec<bool> = rows.iter().map(|r| r.current).collect();
    assert_eq!(current, [false, false, true, false]);
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(keys, ["4", "3", "2", "1"]);
    assert!(rows.iter().all(|r| r.namespace == "shop"));
    assert!(release_history_rows(&records, "shop", "nope").is_empty());
}

#[test]
fn the_columns() {
    let spec = |c: ColumnSet| c.columns.iter().map(|c| (c.name.clone(), c.kind)).collect::<Vec<_>>();
    let s = |n: &str, k| (n.to_owned(), k);
    use ColKind::{Age, Number, Text};
    // NAME and NAMESPACE are the rows' own.
    assert_eq!(
        spec(release_columns()),
        [s("REVISION", Number), s("STATUS", Text), s("CHART", Text), s("APP VERSION", Text), s("UPDATED", Age)]
    );
    assert_eq!(
        spec(release_history_columns()),
        [
            s("REVISION", Number),
            s("UPDATED", Age),
            s("STATUS", Text),
            s("CHART", Text),
            s("APP VERSION", Text),
            s("DESCRIPTION", Text)
        ]
    );
}

/// `obj` as a watch delivers it: with its uid and resourceVersion.
fn stored(mut obj: DynamicObject, uid: &str, rv: &str) -> DynamicObject {
    obj.metadata.uid = Some(uid.into());
    obj.metadata.resource_version = Some(rv.into());
    obj
}

/// The (namespace, name, REVISION, CHART) of the release rows.
fn listed(store: &Releases) -> Vec<(String, String, String, String)> {
    store.rows().iter().map(|r| (r.namespace.clone(), r.name.clone(), r.cells[0].clone(), r.cells[2].clone())).collect()
}

fn row(ns: &str, name: &str, revision: &str, chart: &str) -> (String, String, String, String) {
    (ns.into(), name.into(), revision.into(), chart.into())
}

#[test]
fn a_relisted_release_list_decodes_only_the_latest_two_records_of_each_release() {
    let mut store = Releases::new(false);
    store.relist(true);
    // The order a list gives them: by name, so v1 before v2 before v3.
    for v in 1..=3 {
        store.apply(&stored(secret("shop", "web", v, &format!("1.{v}.0"), "deployed"), &format!("w{v}"), "1"));
    }
    store.apply(&stored(secret("shop", "api", 1, "0.1.0", "deployed"), "a1", "1"));
    assert_eq!(store.decoded(), 0, "nothing decoded before the list is in");
    store.relisted(true);
    assert_eq!(store.decoded(), 3, "web's v3 and v2, and api's v1 only");
    assert_eq!(listed(&store), [row("shop", "api", "1", "web-0.1.0"), row("shop", "web", "3", "web-1.3.0")]);
}

#[test]
fn an_unchanged_record_is_never_decoded_twice() {
    let mut store = Releases::new(false);
    let web = stored(secret("shop", "web", 1, "1.0.0", "deployed"), "w1", "7");
    store.relist(true);
    store.apply(&web);
    store.relisted(true);
    store.apply(&web);
    // A relist (the watch reconnected) delivers it again, unchanged.
    store.relist(true);
    store.apply(&web);
    store.relisted(true);
    assert_eq!(store.decoded(), 1);
    // Changed (Helm marked it failed): decoded again.
    store.apply(&stored(secret("shop", "web", 1, "1.0.0", "failed"), "w1", "8"));
    assert_eq!(store.decoded(), 2);
    assert_eq!(store.rows()[0].cells[1], "failed");
}

#[test]
fn a_new_revision_arriving_live_is_decoded_and_older_ones_are_not() {
    let mut store = Releases::new(false);
    store.relist(true);
    store.apply(&stored(secret("shop", "web", 2, "1.2.0", "deployed"), "w2", "1"));
    store.relisted(true);
    store.apply(&stored(secret("shop", "web", 3, "1.3.0", "pending-upgrade"), "w3", "2"));
    assert_eq!(store.decoded(), 2);
    assert_eq!(listed(&store), [row("shop", "web", "3", "web-1.3.0")]);
    // Helm marks the one before superseded: the second newest, decoded too.
    store.apply(&stored(secret("shop", "web", 2, "1.2.0", "superseded"), "w2", "3"));
    assert_eq!(store.decoded(), 3);
    // Deleted by hand (a stuck pending-upgrade): the one before shows in full at once.
    store.delete(&stored(secret("shop", "web", 3, "1.3.0", "pending-upgrade"), "w3", "2"));
    assert_eq!(listed(&store), [row("shop", "web", "2", "web-1.2.0")]);
    assert_eq!(store.rows()[0].cells[4], DEPLOYED_AT.to_string());
}

#[test]
fn configmaps_relist_apart_from_secrets_and_can_be_forgotten() {
    let mut store = Releases::new(false);
    store.relist(true);
    store.apply(&stored(secret("shop", "web", 1, "1.0.0", "deployed"), "w1", "1"));
    store.relisted(true);
    store.relist(false);
    store.apply(&stored(configmap("shop", "api", 1, "0.1.0", "deployed"), "c1", "1"));
    // Mid-list: what was there stays until the list is in.
    assert_eq!(store.rows().len(), 1);
    store.relisted(false);
    assert_eq!(listed(&store), [row("shop", "api", "1", "web-0.1.0"), row("shop", "web", "1", "web-1.0.0")]);
    store.forget(false);
    assert_eq!(listed(&store), [row("shop", "web", "1", "web-1.0.0")]);
}

#[test]
fn a_release_history_store_decodes_every_record_once() {
    let mut store = Releases::new(true);
    store.relist(true);
    for v in 1..=3 {
        store.apply(&stored(secret("shop", "web", v, &format!("1.{v}.0"), "superseded"), &format!("w{v}"), "1"));
    }
    store.relisted(true);
    store.apply(&stored(secret("shop", "web", 3, "1.3.0", "superseded"), "w3", "1"));
    assert_eq!(store.decoded(), 3);
    let revisions: Vec<String> = store.history_rows("shop", "web").iter().map(|r| r.cells[3].clone()).collect();
    assert_eq!(revisions, ["web-1.3.0", "web-1.2.0", "web-1.1.0"]);
    assert!(!format!("{:?}", store.history_rows("shop", "web")).contains(SECRET));
}

#[test]
fn a_hand_deleted_latest_record_after_a_list_shows_the_one_before_in_full() {
    let mut store = Releases::new(false);
    store.relist(true);
    for v in 1..=4 {
        store.apply(&stored(secret("shop", "web", v, &format!("1.{v}.0"), "superseded"), &format!("w{v}"), "1"));
    }
    store.relisted(true);
    assert_eq!(store.decoded(), 2, "v4 and v3");
    store.delete(&stored(secret("shop", "web", 4, "1.4.0", "pending-upgrade"), "w4", "1"));
    assert_eq!(listed(&store), [row("shop", "web", "3", "web-1.3.0")]);
}

#[test]
fn the_store_never_prints_a_record_waiting_to_be_decoded() {
    let mut store = Releases::new(false);
    store.relist(true);
    store.relist(false);
    store.apply(&stored(secret("shop", "web", 1, "1.0.0", "deployed"), "w1", "1"));
    store.apply(&stored(configmap("shop", "api", 1, "1.0.0", "deployed"), "c1", "1"));
    let raw = STANDARD.decode(secret("shop", "web", 1, "1.0.0", "deployed").data["data"]["release"].as_str().unwrap());
    let shown = format!("{store:?}");
    assert!(shown.contains("<2 records redacted>"), "{shown}");
    assert!(!shown.contains(SECRET), "{shown}");
    assert!(!shown.contains(&String::from_utf8(raw.unwrap()).unwrap()), "no encoded record either");
    store.relisted(true);
    store.relisted(false);
    assert!(!format!("{store:?}").contains(SECRET));
}

#[test]
fn a_revision_row_names_its_record_the_secret_before_a_configmap() {
    let records = vec![
        secret("shop", "web", 2, "1.1.0", "deployed"),
        configmap("shop", "web", 2, "1.1.0", "deployed"),
        configmap("shop", "web", 1, "1.0.0", "superseded"),
    ];
    let history = release_history_rows(&records, "shop", "web");
    let refs: Vec<_> = history.iter().map(|r| r.record.as_deref().cloned()).collect();
    assert_eq!(
        refs,
        [
            Some(RecordRef { secret: true, name: "sh.helm.release.v1.web.v2".into() }),
            Some(RecordRef { secret: false, name: "web.v1".into() }),
        ]
    );
    // The release list's rows are releases: no record.
    assert!(release_rows(&records).iter().all(|r| r.record.is_none()));
}
