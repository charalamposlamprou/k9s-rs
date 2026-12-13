use std::sync::Arc;

/// How a row is colored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Health {
    #[default]
    Ok,
    /// Progressing or degraded: pending, not all replicas ready.
    Warn,
    /// Failing: crash loops, image pull errors, failed jobs.
    Error,
    /// Finished: completed pods and jobs.
    Done,
}

/// One object as a table shows it, formatted once when the watch delivers
/// it, so drawing a frame only copies `&str`s.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Row {
    /// The object's uid (or namespace/name if it has none).
    pub key: String,
    pub namespace: String,
    pub name: String,
    /// One per column of the kind's column set. Age columns are left empty
    /// and drawn from `created`.
    pub cells: Box<[String]>,
    /// For nodes: allocatable CPU (millicores) and memory (bytes), which
    /// %CPU and %MEM divide the node's usage by. A field, not hidden cells,
    /// so a filter never matches them.
    pub allocatable: Option<(u64, u64)>,
    /// Creation time, Unix seconds.
    pub created: Option<i64>,
    pub health: Health,
    pub labels: Box<[(String, String)]>,
    /// For workloads and services: the label selector of their pods.
    pub selector: Option<String>,
    /// For pods: the container names, init containers first.
    pub containers: Box<[String]>,
    /// For pods: each container's kind, restarts and last end, in the
    /// order of `containers`; for a container row, that container alone.
    pub container_info: Box<[crate::model::container_choice::ContainerInfo]>,
    /// For pods: the `kubectl.kubernetes.io/default-container` annotation.
    pub default_container: Option<String>,
    /// The controller that owns the object, if any.
    pub owner: Option<OwnerRef>,
    /// For a context in the `:ctx` picker: its alias.
    pub alias: Option<String>,
    /// For a context in the `:ctx` picker: the one in use; for a deploy in
    /// an app's history: the one the app is synced to.
    pub current: bool,
    /// For a resource an Argo CD Application manages: its kind, as the
    /// cluster serves it; `None` if the cluster doesn't (yet).
    pub kind: Option<Box<crate::model::registry::ResourceKind>>,
    /// For a resource an Argo CD Application manages: the other cluster
    /// it's in, when that isn't this one.
    pub cluster: Option<String>,
    /// For a deploy in an app's history: what `c` and `C` copy.
    pub deploy_links: Option<Box<crate::model::argo::history::DeployLinks>>,
    /// For a revision in a workload's history: its containers' images, in
    /// order, which `c` copies.
    pub images: Box<[String]>,
    /// The Argo CD app the object's tracking annotation or label names
    /// (Helm sets the same label): whether that app manages it is asked
    /// before a change.
    pub tracked_app: Option<String>,
    /// For a revision in a Helm release's history: its record, which `m`,
    /// `n`, `v` and `D` read.
    pub record: Option<Box<crate::model::helm::RecordRef>>,
    /// For an event: how often it happened (the API server merges repeats
    /// into one Event, with `count` or `series.count`); `None` when it
    /// doesn't say. Not a cell, so a filter never matches it.
    pub occurrences: Option<u32>,
    /// For an Argo CD Application deploying into this cluster: the
    /// namespace it deploys into (`spec.destination.namespace`), wherever
    /// the Application itself lives; `None` for another cluster. Not a
    /// cell, so a filter never matches it.
    pub destination: Option<String>,
}

/// An `ownerReferences` entry with `controller: true`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerRef {
    pub api_version: String,
    pub kind: String,
    pub name: String,
}

impl Row {
    /// The time an Age column shows: the cell's Unix seconds. An empty cell
    /// is the creation time in the creation column (AGE), and no time in
    /// any other (a CronJob that never ran has no LAST SCHEDULE).
    pub fn time(&self, cell: usize, creation: bool) -> Option<i64> {
        match self.cells.get(cell).map(String::as_str) {
            None | Some("") => self.created.filter(|_| creation),
            Some(s) => s.parse().ok(),
        }
    }
}

impl Row {
    /// When the newest of the restarted containers' last terminations
    /// finished, Unix seconds: a restart's time, for a pod or a container row.
    pub fn last_restart(&self) -> Option<i64> {
        self.container_info
            .iter()
            .filter(|c| c.restarts > 0)
            .filter_map(|c| Some(c.last.as_ref()?.finished_at?.as_second()))
            .max()
    }
}

pub type RowRef = Arc<Row>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_creation_column_falls_back_to_the_creation_time() {
        let row = Row { cells: vec![String::new(), "100".into()].into(), created: Some(50), ..Row::default() };
        assert_eq!(row.time(0, true), Some(50), "AGE: empty is the creation time");
        assert_eq!(row.time(0, false), None, "any other time column: empty is no time");
        assert_eq!(row.time(1, false), Some(100));
        assert_eq!(row.time(1, true), Some(100));
        assert_eq!(row.time(9, false), None);
    }

    #[test]
    fn the_last_restart_is_the_newest_end_among_restarted_containers() {
        use crate::model::container_choice::{ContainerInfo, ContainerKind};
        use crate::model::pod_status::LastTermination;
        let at = |s: i64| LastTermination {
            exit_code: 1,
            signal: None,
            reason: None,
            finished_at: Some(k8s_openapi::jiff::Timestamp::from_second(s).unwrap()),
        };
        let c = |restarts, last| ContainerInfo { name: "c".into(), kind: ContainerKind::Regular, restarts, last };
        let row = Row {
            container_info: vec![c(1, Some(at(100))), c(2, Some(at(300))), c(0, Some(at(900)))].into(),
            ..Row::default()
        };
        assert_eq!(row.last_restart(), Some(300), "a container with no restarts does not count");
        assert_eq!(Row::default().last_restart(), None);
    }
}
