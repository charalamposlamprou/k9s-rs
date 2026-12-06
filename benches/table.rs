//! Benchmarks for the table model: projecting pods into rows, sorting,
//! filtering and applying live updates. No cluster involved; the pods are
//! the same `DynamicObject`s the app builds from the API.

use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use k9s_rs::model::columns::ColumnSet;
use k9s_rs::model::registry::Registry;
use k9s_rs::model::row::RowRef;
use k9s_rs::model::table::{Sort, SortKey, TableModel};
use kube::api::DynamicObject;
use serde_json::json;

const NAMESPACES: usize = 50;
const APPS: [&str; 8] = ["web", "api", "worker", "cache", "billing", "search", "auth", "ingest"];
const PHASES: [(&str, bool); 5] =
    [("Running", true), ("Running", true), ("Pending", false), ("Succeeded", false), ("Failed", false)];

/// A small deterministic generator, so runs compare.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
}

fn pods(n: usize) -> Vec<DynamicObject> {
    let mut rng = Lcg(42);
    // 2026-12-01T00:00:00Z minus up to ~90 days.
    let now = 1_796_083_200_i64;
    (0..n)
        .map(|i| {
            let app = APPS[rng.next() as usize % APPS.len()];
            let ns = format!("team-{:02}", rng.next() as usize % NAMESPACES);
            let name = format!("{app}-{:08x}-{:05x}", rng.next() as u32, i);
            let (phase, ready) = PHASES[rng.next() as usize % PHASES.len()];
            let created = now - (rng.next() % (90 * 86_400)) as i64;
            let ts = rfc3339(created);
            serde_json::from_value(json!({
                "apiVersion": "v1", "kind": "Pod",
                "metadata": {
                    "name": name, "namespace": ns, "uid": format!("uid-{i}"),
                    "creationTimestamp": ts,
                    "labels": {"app": app, "tier": "backend"},
                    "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet",
                                         "name": format!("{app}-{:08x}", i / 3), "uid": "x", "controller": true}]
                },
                "spec": {"nodeName": format!("node-{}", rng.next() % 40),
                         "containers": [{"name": "main"}, {"name": "sidecar"}]},
                "status": {
                    "phase": phase, "podIP": format!("10.{}.{}.{}", rng.next() % 256, rng.next() % 256, i % 256),
                    "containerStatuses": [
                        {"name": "main", "ready": ready, "restartCount": rng.next() % 5, "image": "x", "imageID": "",
                         "state": {"running": {}}},
                        {"name": "sidecar", "ready": true, "restartCount": 0, "image": "y", "imageID": "",
                         "state": {"running": {}}}]
                }
            }))
            .unwrap()
        })
        .collect()
}

/// RFC 3339 UTC for epoch seconds (civil-from-days).
fn rfc3339(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

fn pod_columns() -> Arc<ColumnSet> {
    let kind = Registry::builtin().lookup("po").unwrap().clone();
    Arc::new(ColumnSet::for_kind(&kind))
}

fn project(cols: &ColumnSet, objs: &[DynamicObject]) -> Vec<RowRef> {
    objs.iter().map(|o| Arc::new(cols.project(o))).collect()
}

fn table_with(cols: &Arc<ColumnSet>, rows: Vec<RowRef>) -> TableModel {
    let mut t = TableModel::new(cols.clone());
    t.set_rows(rows);
    t
}

fn bench(c: &mut Criterion) {
    let cols = pod_columns();
    let age = cols.columns.iter().position(|c| c.name == "AGE").unwrap();
    let objs_5k = pods(5_000);
    let objs_50k = pods(50_000);

    let mut g = c.benchmark_group("project");
    for (label, objs) in [("5k", &objs_5k), ("50k", &objs_50k)] {
        g.bench_with_input(BenchmarkId::from_parameter(label), objs, |b, objs| {
            b.iter(|| black_box(project(&cols, objs)));
        });
    }
    g.finish();

    let rows_5k = project(&cols, &objs_5k);
    let rows_50k = project(&cols, &objs_50k);

    let mut g = c.benchmark_group("sort");
    for (label, rows) in [("5k", &rows_5k), ("50k", &rows_50k)] {
        for (what, key) in [("name", SortKey::Name), ("age", SortKey::Column(age))] {
            g.bench_function(BenchmarkId::new(what, label), |b| {
                // Start from the other order so every iteration really sorts.
                let mut t = table_with(&cols, rows.clone());
                t.set_sort(Sort { key: SortKey::Namespace, desc: false });
                b.iter(|| {
                    t.set_sort(Sort { key, desc: false });
                    t.set_sort(Sort { key: SortKey::Namespace, desc: false });
                });
            });
        }
    }
    g.finish();

    let mut g = c.benchmark_group("filter");
    for (label, rows) in [("5k", &rows_5k), ("50k", &rows_50k)] {
        for (what, raw) in [("regex", "^api-.*[0-4]$|crash"), ("fuzzy", "-f wrkr")] {
            g.bench_function(BenchmarkId::new(what, label), |b| {
                let mut t = table_with(&cols, rows.clone());
                b.iter(|| {
                    t.set_filter("");
                    t.set_filter(black_box(raw));
                    black_box(t.len())
                });
            });
        }
    }
    g.finish();

    // 1k of the 5k pods change status: a live-update batch.
    let mut changed = objs_5k.clone();
    for (i, o) in changed.iter_mut().enumerate().filter(|(i, _)| i % 5 == 0) {
        o.data["status"]["phase"] = json!("Failed");
        o.data["status"]["containerStatuses"][0]["restartCount"] = json!(i as u64 + 7);
    }
    let updated = project(&cols, &changed);
    c.bench_function("apply_rows/1k_updates_of_5k", |b| {
        b.iter_batched(
            || table_with(&cols, rows_5k.clone()),
            |mut t| {
                t.apply_rows(updated.clone(), Instant::now());
                black_box(t.len())
            },
            BatchSize::LargeInput,
        );
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
