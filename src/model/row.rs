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
}

pub type RowRef = Arc<Row>;
