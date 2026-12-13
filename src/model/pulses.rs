//! Pulses: a cluster's objects counted by health, for a one-screen summary.
//! Each kind of object is a tile; its rows come from the same projectors the
//! tables use, so the counts agree with what the tables colour. Nothing here
//! talks to the cluster.

use std::collections::HashMap;

use super::columns::ColumnSet;
use super::row::{Health, Row, RowRef};
use super::table::UsageMap;

/// A restart or a warning counts for this long (seconds).
const RECENT: i64 = 3600;

/// What a tile counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TileKind {
    Nodes,
    Pods,
    Deployments,
    StatefulSets,
    DaemonSets,
    Jobs,
    CronJobs,
    Pvcs,
    ArgoApps,
    Rollouts,
}

impl TileKind {
    /// The tiles in the order the screen draws them.
    pub const ORDER: [TileKind; 10] = [
        Self::Nodes,
        Self::Pods,
        Self::Deployments,
        Self::StatefulSets,
        Self::DaemonSets,
        Self::Jobs,
        Self::CronJobs,
        Self::Pvcs,
        Self::ArgoApps,
        Self::Rollouts,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Self::Nodes => "Nodes",
            Self::Pods => "Pods",
            Self::Deployments => "Deployments",
            Self::StatefulSets => "StatefulSets",
            Self::DaemonSets => "DaemonSets",
            Self::Jobs => "Jobs",
            Self::CronJobs => "CronJobs",
            Self::Pvcs => "PVCs",
            Self::ArgoApps => "Argo CD apps",
            Self::Rollouts => "Rollouts",
        }
    }
}

/// Where a tile stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TileState {
    /// Nothing listed yet.
    Loading,
    /// The user may not list the kind.
    Forbidden,
    Ready(Tally),
}

/// One kind's objects, counted.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Tally {
    pub total: usize,
    /// By the rows' [`Health`]: `warn` is progressing, `error` failing.
    pub ok: usize,
    pub warn: usize,
    pub error: usize,
    pub done: usize,
    /// The kind's own breakdown, labelled as drawn; zeros kept so a tile's
    /// shape doesn't change as objects come and go.
    pub extra: Vec<(&'static str, usize)>,
    /// Nodes only, and only when metrics are served.
    pub usage: Option<NodeUsage>,
}

/// The cluster's CPU and memory use, in whole percent, and the busiest node
/// of each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeUsage {
    /// Summed use over summed allocatable, over the nodes that have a sample.
    pub cpu_pct: u8,
    pub mem_pct: u8,
    pub busiest_cpu: Option<(String, u8)>,
    pub busiest_mem: Option<(String, u8)>,
}

/// A node's name and its share, in whole percent.
type Busiest = (String, u8);

/// The cell of `row` in the column named `name`, or `""`.
fn cell<'a>(columns: &ColumnSet, row: &'a Row, name: &str) -> &'a str {
    columns.columns.iter().position(|c| c.name == name).and_then(|i| row.cells.get(i)).map_or("", String::as_str)
}

/// Counts `rows` of `kind`. `usage` is the metrics, if served; `now` is Unix
/// seconds.
pub fn tally(kind: TileKind, columns: &ColumnSet, rows: &[RowRef], usage: Option<&UsageMap>, now: i64) -> Tally {
    let mut t = Tally { total: rows.len(), ..Tally::default() };
    for r in rows {
        match r.health {
            Health::Ok => t.ok += 1,
            Health::Warn => t.warn += 1,
            Health::Error => t.error += 1,
            Health::Done => t.done += 1,
        }
    }
    // How many rows have `name`'s cell satisfying `f`.
    let count = |name: &str, f: &dyn Fn(&str) -> bool| rows.iter().filter(|r| f(cell(columns, r, name))).count();
    t.extra = match kind {
        TileKind::Nodes => {
            let ready = count("STATUS", &|s| s.starts_with("Ready"));
            t.usage = usage.and_then(|u| node_usage(rows, u));
            vec![
                ("ready", ready),
                ("not ready", rows.len() - ready),
                ("cordoned", count("STATUS", &|s| s.contains("SchedulingDisabled"))),
            ]
        }
        TileKind::Pods => {
            let pending = |r: &&RowRef| {
                let s = cell(columns, r, "STATUS");
                r.health == Health::Warn
                    && (matches!(s, "Pending" | "ContainerCreating" | "PodInitializing") || s.starts_with("Init:"))
            };
            let restarted = rows.iter().filter(|r| r.last_restart().is_some_and(|at| now - at <= RECENT)).count();
            vec![
                ("running", count("STATUS", &|s| s == "Running")),
                ("pending", rows.iter().filter(pending).count()),
                ("failing", t.error),
                ("completed", t.done),
                ("restarted 1h", restarted),
            ]
        }
        TileKind::CronJobs => vec![
            ("active", count("ACTIVE", &|s| s.parse::<u32>().is_ok_and(|n| n > 0))),
            ("suspended", count("SUSPEND", &|s| s == "true")),
        ],
        TileKind::Pvcs => vec![
            ("bound", count("STATUS", &|s| s == "Bound")),
            ("pending", count("STATUS", &|s| s == "Pending")),
            ("lost", count("STATUS", &|s| s == "Lost")),
        ],
        TileKind::ArgoApps => {
            vec![("synced", count("SYNC", &|s| s == "Synced")), ("out of sync", count("SYNC", &|s| s == "OutOfSync"))]
        }
        _ => Vec::new(),
    };
    t
}

/// The Argo CD Applications among `rows` that deploy into `namespace` of
/// this cluster, wherever they live.
pub fn deploying_into(rows: &[RowRef], namespace: &str) -> Vec<RowRef> {
    rows.iter().filter(|r| r.destination.as_deref() == Some(namespace)).cloned().collect()
}

/// Whole percent of `total` that `used` is, rounded, capped at `u8::MAX`.
fn pct(used: u128, total: u128) -> u8 {
    ((used * 100 + total / 2) / total).min(u8::MAX as u128) as u8
}

/// The summed share and the busiest node, over the nodes that have both a
/// sample and an allocatable; `None` if there are none.
fn node_usage(rows: &[RowRef], usage: &UsageMap) -> Option<NodeUsage> {
    let (mut cpu, mut mem, mut cpu_alloc, mut mem_alloc) = (0u128, 0u128, 0u128, 0u128);
    let (mut busiest_cpu, mut busiest_mem): (Option<Busiest>, Option<Busiest>) = (None, None);
    let mut seen = false;
    for r in rows {
        let Some((alloc_cpu, alloc_mem)) = r.allocatable.filter(|(c, m)| *c > 0 && *m > 0) else { continue };
        let Some(&(use_cpu, use_mem)) = usage.get(&r.namespace).and_then(|m| m.get(&r.name)) else { continue };
        seen = true;
        cpu += use_cpu as u128;
        mem += use_mem as u128;
        cpu_alloc += alloc_cpu as u128;
        mem_alloc += alloc_mem as u128;
        // The first node wins a tie.
        let (p_cpu, p_mem) = (pct(use_cpu as u128, alloc_cpu as u128), pct(use_mem as u128, alloc_mem as u128));
        if busiest_cpu.as_ref().is_none_or(|(_, p)| p_cpu > *p) {
            busiest_cpu = Some((r.name.clone(), p_cpu));
        }
        if busiest_mem.as_ref().is_none_or(|(_, p)| p_mem > *p) {
            busiest_mem = Some((r.name.clone(), p_mem));
        }
    }
    seen.then(|| NodeUsage { cpu_pct: pct(cpu, cpu_alloc), mem_pct: pct(mem, mem_alloc), busiest_cpu, busiest_mem })
}

/// The one line that says how the cluster is, and how bad: `All healthy`, or
/// `N failing · N progressing · N node(s) not ready` with zero parts left out.
/// Tiles still loading or forbidden aren't counted. A node that isn't ready
/// is only a node not ready, not also a failing object, and cordoning a node
/// is a choice, not progress.
pub fn headline(tiles: &[(TileKind, TileState)]) -> (String, Health) {
    let (mut failing, mut progressing, mut nodes_down) = (0, 0, 0);
    for (kind, state) in tiles {
        let TileState::Ready(t) = state else { continue };
        if *kind == TileKind::Nodes {
            nodes_down += t.extra.iter().find(|(l, _)| *l == "not ready").map_or(0, |(_, n)| *n);
        } else {
            failing += t.error;
            progressing += t.warn;
        }
    }
    let mut parts = Vec::new();
    if failing > 0 {
        parts.push(format!("{failing} failing"));
    }
    if progressing > 0 {
        parts.push(format!("{progressing} progressing"));
    }
    if nodes_down > 0 {
        parts.push(format!("{nodes_down} node{} not ready", if nodes_down == 1 { "" } else { "s" }));
    }
    let health = if failing > 0 || nodes_down > 0 {
        Health::Error
    } else if progressing > 0 {
        Health::Warn
    } else {
        Health::Ok
    };
    if parts.is_empty() { ("All healthy".to_owned(), health) } else { (parts.join(" · "), health) }
}

/// Warning events of one reason on one object, folded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Warning {
    pub reason: String,
    /// The events' namespace, which is the object's (empty for a
    /// cluster-scoped object's events outside any).
    pub namespace: String,
    /// `kind/name`, as the Events table shows it.
    pub object: String,
    /// The newest event's message.
    pub message: String,
    /// How often the newest event happened (its series' count, else its
    /// own, else once): kubelet's events for one failure (`Failed to pull`,
    /// `ErrImagePull`, `ImagePullBackOff`) each count the same retries, so
    /// a sum would count them over.
    pub count: usize,
    /// When the newest was seen, Unix seconds.
    pub last_seen: i64,
}

/// The Warning events seen in the last hour, one per reason, namespace and
/// object, newest first. An event with no time is left out.
pub fn warnings(columns: &ColumnSet, events: &[RowRef], now: i64) -> Vec<Warning> {
    let mut folded: HashMap<(&str, &str, &str), Warning> = HashMap::new();
    for e in events {
        if cell(columns, e, "TYPE") != "Warning" {
            continue;
        }
        let Ok(seen) = cell(columns, e, "LAST SEEN").parse::<i64>() else { continue };
        if now - seen > RECENT {
            continue;
        }
        let (reason, object) = (cell(columns, e, "REASON"), cell(columns, e, "OBJECT"));
        let w = folded.entry((reason, e.namespace.as_str(), object)).or_insert_with(|| Warning {
            reason: reason.to_owned(),
            namespace: e.namespace.clone(),
            object: object.to_owned(),
            message: String::new(),
            count: 0,
            last_seen: i64::MIN,
        });
        // The count and the message are the newest event's, together; of
        // events seen the same second, the higher count's, then the first
        // message, whatever order they come in. The API server merges
        // repeats into one event with a count.
        let (count, message) = (e.occurrences.map_or(1, |n| n.max(1) as usize), cell(columns, e, "MESSAGE"));
        let newer =
            (seen, count, std::cmp::Reverse(message)) > (w.last_seen, w.count, std::cmp::Reverse(w.message.as_str()));
        if newer {
            w.last_seen = seen;
            w.message = message.to_owned();
            w.count = count;
        }
    }
    let mut list: Vec<Warning> = folded.into_values().collect();
    list.sort_by(|a, b| {
        b.last_seen
            .cmp(&a.last_seen)
            .then_with(|| (&a.reason, &a.namespace, &a.object).cmp(&(&b.reason, &b.namespace, &b.object)))
    });
    list
}

#[cfg(test)]
mod tests;
