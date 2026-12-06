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
    /// For a context in the `:ctx` picker: its TAG, alias and colour.
    pub pill: Option<crate::model::identity::Pill>,
    /// For a context in the `:ctx` picker: the one in use.
    pub current: bool,
}

/// An `ownerReferences` entry with `controller: true`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnerRef {
    pub api_version: String,
    pub kind: String,
    pub name: String,
}

impl Row {
    /// The time an Age column shows: the cell's Unix seconds, or the
    /// creation time when the cell is empty.
    pub fn time(&self, cell: usize) -> Option<i64> {
        match self.cells.get(cell).map(String::as_str) {
            None | Some("") => self.created,
            Some(s) => s.parse().ok(),
        }
    }
}

pub type RowRef = Arc<Row>;
