use std::sync::Arc;

use super::*;
use crate::model::container_choice::{ContainerInfo, ContainerKind};
use crate::model::pod_status::LastTermination;

const NOW: i64 = 1_000_000;

fn row(name: &str, cells: &[&str], health: Health) -> RowRef {
    Arc::new(Row { name: name.into(), cells: cells.iter().map(|c| c.to_string()).collect(), health, ..Row::default() })
}

/// A pod row restarted once, its last run ended `ago` seconds before NOW.
fn restarted(name: &str, ago: i64) -> RowRef {
    let last = LastTermination {
        exit_code: 1,
        signal: None,
        reason: None,
        finished_at: Some(k8s_openapi::jiff::Timestamp::from_second(NOW - ago).unwrap()),
    };
    let info = ContainerInfo { name: "app".into(), kind: ContainerKind::Regular, restarts: 1, last: Some(last) };
    let mut r = Row::clone(&row(name, &["1/1", "Running"], Health::Ok));
    r.container_info = vec![info].into();
    Arc::new(r)
}

fn pod_columns() -> ColumnSet {
    ColumnSet::fixed(&["READY", "STATUS", "RESTARTS"])
}

fn extra(t: &Tally, label: &str) -> usize {
    t.extra.iter().find(|(l, _)| *l == label).unwrap_or_else(|| panic!("no `{label}` in {:?}", t.extra)).1
}

fn ready(t: Tally) -> TileState {
    TileState::Ready(t)
}

#[test]
fn the_tiles_come_in_the_documented_order_with_titles() {
    let titles: Vec<_> = TileKind::ORDER.iter().map(|k| k.title()).collect();
    assert_eq!(
        titles,
        [
            "Nodes",
            "Pods",
            "Deployments",
            "StatefulSets",
            "DaemonSets",
            "Jobs",
            "CronJobs",
            "PVCs",
            "Argo CD apps",
            "Rollouts"
        ]
    );
}

#[test]
fn pods_are_counted_by_health_and_status() {
    let rows = vec![
        row("ok", &["1/1", "Running"], Health::Ok),
        row("slow", &["0/1", "ContainerCreating"], Health::Warn),
        row("pend", &["0/1", "Pending"], Health::Warn),
        row("init", &["0/1", "Init:0/1"], Health::Warn),
        row("loop", &["0/1", "CrashLoopBackOff"], Health::Error),
        row("done", &["0/1", "Completed"], Health::Done),
    ];
    let t = tally(TileKind::Pods, &pod_columns(), &rows, None, NOW);
    assert_eq!((t.total, t.ok, t.warn, t.error, t.done), (6, 1, 3, 1, 1));
    assert_eq!(extra(&t, "running"), 1);
    assert_eq!(extra(&t, "pending"), 3);
    assert_eq!(extra(&t, "failing"), 1);
    assert_eq!(extra(&t, "completed"), 1);
    assert_eq!(extra(&t, "restarted 1h"), 0);
    assert!(t.usage.is_none());
}

#[test]
fn a_pod_restarted_59_minutes_ago_counts_and_one_61_minutes_ago_does_not() {
    let rows =
        vec![restarted("recent", 59 * 60), restarted("old", 61 * 60), row("calm", &["1/1", "Running"], Health::Ok)];
    let t = tally(TileKind::Pods, &pod_columns(), &rows, None, NOW);
    assert_eq!(extra(&t, "restarted 1h"), 1);
}

#[test]
fn nodes_are_ready_not_ready_or_cordoned() {
    let cols = ColumnSet::fixed(&["STATUS", "ROLES"]);
    let rows = vec![
        row("a", &["Ready", "worker"], Health::Ok),
        row("b", &["Ready,SchedulingDisabled", "worker"], Health::Warn),
        row("c", &["NotReady", "worker"], Health::Error),
        row("d", &["Unknown,SchedulingDisabled", "worker"], Health::Error),
    ];
    let t = tally(TileKind::Nodes, &cols, &rows, None, NOW);
    assert_eq!(t.total, 4);
    assert_eq!(extra(&t, "ready"), 2);
    assert_eq!(extra(&t, "not ready"), 2);
    assert_eq!(extra(&t, "cordoned"), 2);
}

fn node(name: &str, cpu_alloc: u64, mem_alloc: u64) -> RowRef {
    let mut r = Row::clone(&row(name, &["Ready"], Health::Ok));
    r.allocatable = Some((cpu_alloc, mem_alloc));
    Arc::new(r)
}

fn usage(list: &[(&str, u64, u64)]) -> UsageMap {
    let mut m = UsageMap::new();
    for (name, cpu, mem) in list {
        m.entry(String::new()).or_default().insert((*name).into(), (*cpu, *mem));
    }
    m
}

#[test]
fn node_usage_is_the_summed_share_and_the_busiest_node() {
    let cols = ColumnSet::fixed(&["STATUS"]);
    let rows = vec![node("a", 4000, 8 << 30), node("b", 4000, 8 << 30), node("c", 4000, 8 << 30)];
    // a: 50% cpu 10% mem; b: 90% cpu 20% mem; c: no sample.
    let u = usage(&[("a", 2000, (8u64 << 30) / 10), ("b", 3600, (8u64 << 30) / 5)]);
    let t = tally(TileKind::Nodes, &cols, &rows, Some(&u), NOW);
    let nu = t.usage.expect("usage");
    // Summed over the nodes that have a sample: 5600 / 8000 = 70%, 30% mem / 2 = 15%.
    assert_eq!((nu.cpu_pct, nu.mem_pct), (70, 15));
    assert_eq!(nu.busiest_cpu, Some(("b".to_owned(), 90)));
    assert_eq!(nu.busiest_mem, Some(("b".to_owned(), 20)));
}

#[test]
fn node_usage_is_absent_without_metrics_or_samples() {
    let cols = ColumnSet::fixed(&["STATUS"]);
    let rows = vec![node("a", 4000, 8 << 30)];
    assert!(tally(TileKind::Nodes, &cols, &rows, None, NOW).usage.is_none());
    assert!(tally(TileKind::Nodes, &cols, &rows, Some(&usage(&[])), NOW).usage.is_none());
}

#[test]
fn workload_tiles_count_by_health_only() {
    let cols = ColumnSet::fixed(&["READY", "STATUS"]);
    let rows = vec![
        row("a", &["1/1", "Available"], Health::Ok),
        row("b", &["0/1", "Progressing"], Health::Warn),
        row("c", &["0/1", "Failed"], Health::Error),
    ];
    for kind in
        [TileKind::Deployments, TileKind::StatefulSets, TileKind::DaemonSets, TileKind::Jobs, TileKind::Rollouts]
    {
        let t = tally(kind, &cols, &rows, None, NOW);
        assert_eq!((t.total, t.ok, t.warn, t.error, t.done), (3, 1, 1, 1, 0), "{kind:?}");
        assert!(t.extra.is_empty(), "{kind:?}");
    }
}

#[test]
fn cronjobs_are_active_or_suspended() {
    let cols = ColumnSet::fixed(&["SCHEDULE", "SUSPEND", "ACTIVE"]);
    let rows = vec![
        row("a", &["* * * * *", "false", "1"], Health::Ok),
        row("b", &["* * * * *", "false", "0"], Health::Ok),
        row("c", &["* * * * *", "true", "0"], Health::Done),
    ];
    let t = tally(TileKind::CronJobs, &cols, &rows, None, NOW);
    assert_eq!((t.total, t.ok, t.done), (3, 2, 1));
    assert_eq!(extra(&t, "active"), 1);
    assert_eq!(extra(&t, "suspended"), 1);
}

#[test]
fn pvcs_are_bound_pending_or_lost() {
    let cols = ColumnSet::fixed(&["STATUS", "VOLUME"]);
    let rows = vec![
        row("a", &["Bound", "pv"], Health::Ok),
        row("b", &["Pending", ""], Health::Warn),
        row("c", &["Lost", "pv"], Health::Error),
        row("d", &["Bound", "pv"], Health::Ok),
    ];
    let t = tally(TileKind::Pvcs, &cols, &rows, None, NOW);
    assert_eq!((extra(&t, "bound"), extra(&t, "pending"), extra(&t, "lost")), (2, 1, 1));
}

#[test]
fn argo_apps_are_synced_or_out_of_sync() {
    let cols = ColumnSet::fixed(&["SYNC", "HEALTH"]);
    let rows = vec![
        row("a", &["Synced", "Healthy"], Health::Ok),
        row("b", &["OutOfSync", "Healthy"], Health::Warn),
        row("c", &["Unknown", "Healthy"], Health::Ok),
    ];
    let t = tally(TileKind::ArgoApps, &cols, &rows, None, NOW);
    assert_eq!((extra(&t, "synced"), extra(&t, "out of sync")), (1, 1));
}

#[test]
fn a_missing_column_counts_health_and_leaves_breakdowns_at_zero() {
    let rows = vec![row("a", &[], Health::Warn)];
    let t = tally(TileKind::Pods, &ColumnSet::fixed(&["NAME"]), &rows, None, NOW);
    assert_eq!((t.total, t.warn), (1, 1));
    assert_eq!(extra(&t, "running"), 0);
}

fn counts(ok: usize, warn: usize, error: usize, extra: Vec<(&'static str, usize)>) -> Tally {
    Tally { total: ok + warn + error, ok, warn, error, done: 0, extra, usage: None }
}

#[test]
fn a_healthy_cluster_says_so() {
    let tiles = vec![
        (TileKind::Pods, ready(counts(5, 0, 0, vec![]))),
        (TileKind::Nodes, ready(counts(2, 0, 0, vec![("not ready", 0)]))),
    ];
    assert_eq!(headline(&tiles), ("All healthy".to_owned(), Health::Ok));
    assert_eq!(headline(&[]), ("All healthy".to_owned(), Health::Ok));
}

#[test]
fn the_headline_lists_failing_progressing_and_not_ready_nodes() {
    let tiles = vec![
        (TileKind::Nodes, ready(counts(2, 0, 1, vec![("not ready", 1)]))),
        (TileKind::Pods, ready(counts(5, 1, 2, vec![]))),
        (TileKind::Deployments, ready(counts(3, 1, 1, vec![]))),
    ];
    assert_eq!(headline(&tiles), ("3 failing · 2 progressing · 1 node not ready".to_owned(), Health::Error));
}

#[test]
fn zero_parts_are_left_out_and_nodes_pluralise() {
    let progressing = vec![(TileKind::Pods, ready(counts(1, 2, 0, vec![])))];
    assert_eq!(headline(&progressing), ("2 progressing".to_owned(), Health::Warn));
    let nodes = vec![(TileKind::Nodes, ready(counts(1, 0, 2, vec![("not ready", 2)])))];
    assert_eq!(headline(&nodes), ("2 nodes not ready".to_owned(), Health::Error));
}

#[test]
fn loading_and_forbidden_tiles_are_left_out_of_the_headline() {
    let tiles = vec![
        (TileKind::Nodes, TileState::Forbidden),
        (TileKind::Pods, TileState::Loading),
        (TileKind::Jobs, ready(counts(1, 0, 0, vec![]))),
    ];
    assert_eq!(headline(&tiles), ("All healthy".to_owned(), Health::Ok));
}

fn event_columns() -> ColumnSet {
    ColumnSet::fixed(&["LAST SEEN", "TYPE", "REASON", "OBJECT", "MESSAGE"])
}

fn event(ago: i64, type_: &str, reason: &str, object: &str, message: &str) -> RowRef {
    row("e", &[&(NOW - ago).to_string(), type_, reason, object, message], Health::Ok)
}

#[test]
fn warnings_fold_by_reason_and_object_newest_first() {
    let mut events: Vec<RowRef> =
        (0..12).map(|i| event(600 + i * 10, "Warning", "BackOff", "pod/web", "Back-off")).collect();
    events.push(event(30, "Warning", "Failed", "pod/api", "pull failed"));
    events.push(event(100, "Warning", "BackOff", "pod/other", "Back-off"));
    let w = warnings(&event_columns(), &events, NOW);
    assert_eq!(w.len(), 3);
    assert_eq!((w[0].reason.as_str(), w[0].object.as_str(), w[0].count), ("Failed", "pod/api", 1));
    assert_eq!(w[0].last_seen, NOW - 30);
    assert_eq!((w[1].object.as_str(), w[1].count), ("pod/other", 1));
    // The newest event's own count, not the sum: these carry none, so once.
    assert_eq!((w[2].reason.as_str(), w[2].object.as_str(), w[2].count), ("BackOff", "pod/web", 1));
    assert_eq!(w[2].last_seen, NOW - 600, "the newest of the folded");
    assert_eq!(w[2].message, "Back-off");
}

#[test]
fn warnings_drop_old_and_normal_events() {
    let events = vec![
        event(3600, "Warning", "Edge", "pod/a", "m"),
        event(61 * 60, "Warning", "Old", "pod/b", "m"),
        event(10, "Normal", "Pulled", "pod/c", "m"),
    ];
    let w = warnings(&event_columns(), &events, NOW);
    assert_eq!(w.len(), 1);
    assert_eq!(w[0].reason, "Edge");
}

#[test]
fn an_event_without_a_time_is_skipped() {
    let events = vec![row("e", &["", "Warning", "X", "pod/a", "m"], Health::Warn)];
    assert!(warnings(&event_columns(), &events, NOW).is_empty());
}

#[test]
fn warnings_fold_per_namespace() {
    let in_ns = |ns: &str, ago: i64| {
        let mut r = (*event(ago, "Warning", "BackOff", "pod/web-1", "Back-off")).clone();
        r.namespace = ns.into();
        Arc::new(r)
    };
    let events = vec![in_ns("a", 10), in_ns("b", 20), in_ns("a", 30)];
    let w = warnings(&event_columns(), &events, NOW);
    let lines: Vec<(&str, &str, usize)> =
        w.iter().map(|w| (w.namespace.as_str(), w.object.as_str(), w.count)).collect();
    assert_eq!(lines, [("a", "pod/web-1", 1), ("b", "pod/web-1", 1)]);
}

#[test]
fn a_warning_counts_the_occurrences_its_events_carry() {
    let with = |n: Option<u32>, ago: i64| {
        let mut r = (*event(ago, "Warning", "BackOff", "pod/web", "Back-off")).clone();
        r.occurrences = n;
        Arc::new(r)
    };
    let w = warnings(&event_columns(), &[with(Some(12), 10)], NOW);
    assert_eq!(w[0].count, 12);
    // Folded, the newest event's count, not the sum; one without a count happened once.
    let w = warnings(&event_columns(), &[with(Some(3), 20), with(Some(12), 10), with(None, 30)], NOW);
    assert_eq!(w[0].count, 12);
    let w = warnings(&event_columns(), &[with(Some(12), 20), with(None, 10)], NOW);
    assert_eq!(w[0].count, 1);
}

#[test]
fn events_seen_the_same_second_fold_to_the_higher_count_then_the_message() {
    let at = |message: &str, n: u32| {
        let mut r = (*event(5, "Warning", "Failed", "pod/p", message)).clone();
        r.occurrences = Some(n);
        Arc::new(r)
    };
    let (a, b, c) = (at("Error: ErrImagePull", 4), at("Error: ImagePullBackOff", 7), at("Error: Z", 7));
    for order in [vec![a.clone(), b.clone(), c.clone()], vec![c.clone(), b.clone(), a.clone()], vec![b, a, c]] {
        let w = warnings(&event_columns(), &order, NOW);
        assert_eq!((w[0].count, w[0].message.as_str()), (7, "Error: ImagePullBackOff"), "whatever the order");
    }
}

#[test]
fn an_unpullable_image_reads_as_its_newest_event_with_that_events_count() {
    // kubelet's three Warning `Failed` events for one pod.
    let failed = |ago: i64, message: &str, n: u32| {
        let mut r = (*event(ago, "Warning", "Failed", "pod/mypod", message)).clone();
        r.namespace = "default".into();
        r.occurrences = Some(n);
        Arc::new(r)
    };
    let events = vec![
        failed(90, "Failed to pull image \"nope:latest\": not found", 4),
        failed(60, "Error: ErrImagePull", 4),
        failed(5, "Error: ImagePullBackOff", 7),
    ];
    for order in [events.clone(), events.iter().rev().cloned().collect()] {
        let w = warnings(&event_columns(), &order, NOW);
        assert_eq!(w.len(), 1);
        let w = &w[0];
        assert_eq!((w.reason.as_str(), w.namespace.as_str(), w.object.as_str()), ("Failed", "default", "pod/mypod"));
        assert_eq!((w.count, w.message.as_str()), (7, "Error: ImagePullBackOff"), "not ×15, not a flipping message");
        assert_eq!(w.last_seen, NOW - 5);
    }
}

#[test]
fn a_recurring_scheduler_event_counts_by_its_series_not_its_first_time() {
    let kind = crate::model::registry::Registry::builtin().lookup("events").unwrap().clone();
    let cols = ColumnSet::for_kind(&kind);
    let t0 = 1_767_225_600;
    let ts = |secs: i64| k8s_openapi::jiff::Timestamp::from_second(secs).unwrap().to_string();
    let event = |name: &str, reason: &str, extra: serde_json::Value| -> RowRef {
        let mut v = serde_json::json!({
            "apiVersion": "v1", "kind": "Event",
            "metadata": {"name": name, "namespace": "apps", "creationTimestamp": ts(t0)},
            "involvedObject": {"kind": "Pod", "name": name}, "type": "Warning", "reason": reason, "message": "m"
        });
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        Arc::new(cols.project(&serde_json::from_value(v).unwrap()))
    };
    let now = t0 + 4 * 3600;
    let events = vec![
        // First seen 2 h ago, last observed a minute ago.
        event(
            "api-1",
            "FailedScheduling",
            serde_json::json!({
                "eventTime": ts(now - 2 * 3600),
                "series": {"count": 30, "lastObservedTime": ts(now - 60)}
            }),
        ),
        event("web-1", "BackOff", serde_json::json!({"lastTimestamp": ts(now - 600), "count": 2})),
    ];
    let list = warnings(&cols, &events, now);
    let reasons: Vec<&str> = list.iter().map(|w| w.reason.as_str()).collect();
    assert_eq!(reasons, ["FailedScheduling", "BackOff"], "kept, and newest first");
    assert_eq!(list[0].last_seen, now - 60);
    assert_eq!(list[0].count, 30);
}
