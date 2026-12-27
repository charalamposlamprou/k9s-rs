//! What the cluster sends to the app: plain data, so the app's state machine
//! can be driven by a fake in tests.

use crate::table::Row;

/// Which object an action or view is about.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ObjectRef {
    /// `plural` or `plural.group`, as `Registry::resolve` takes it.
    pub kind: String,
    pub namespace: Option<String>,
    pub name: String,
}

/// What a watch covers within a kind.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct Scope {
    /// `None` for all namespaces.
    pub namespace: Option<String>,
    /// A label selector, `app=web,tier!=db`.
    pub labels: Option<String>,
    /// A field selector, `involvedObject.name=web-1`.
    pub fields: Option<String>,
}

/// One message from a watch on a kind.
#[derive(Debug, Clone, PartialEq)]
pub enum WatchEvent {
    /// The table's columns; sent first, and again if they change.
    Columns(Vec<String>),
    /// A complete list, after the first list or a relist: replaces all rows.
    Replace(Vec<Row>),
    /// Changes since the last message.
    Changes { upserts: Vec<Row>, deletes: Vec<String> },
    /// The watch broke and is retrying; the rows on screen may be out of date.
    Stale(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LogRequest {
    pub namespace: String,
    pub pod: String,
    pub container: Option<String>,
    pub follow: bool,
    pub previous: bool,
    /// Lines from the end to start with.
    pub tail: Option<i64>,
    /// Only the lines of the last this many seconds, instead of a tail.
    pub since_seconds: Option<i64>,
}

/// A pod of a workload, as its logs need it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LogPod {
    /// A StatefulSet's pod comes back under its name as another one.
    pub uid: String,
    pub name: String,
    /// What its ReplicaSet is to an Argo Rollout: `stable`, `canary`, …;
    /// `None` as well while the Rollout hasn't told of it yet.
    pub role: Option<String>,
    /// Creation time in Unix seconds: the newest pods come first.
    pub created: i64,
    /// Its containers and sidecars; init containers are left to its own logs.
    pub containers: Vec<String>,
    /// Those of them that have started, so have a log.
    pub started: Vec<String>,
    /// Why one hasn't, when it is more than a matter of time:
    /// `ImagePullBackOff`.
    pub waiting: Option<String>,
}

/// One message from a log stream. Lines carry the server's RFC 3339
/// timestamp in front, so a stream can resume after the last one it saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEvent {
    Lines(Vec<String>),
    /// The stream broke and is reconnecting.
    Stale(String),
    /// The container stopped and the stream is over.
    Ended,
    /// A line of our own between the log lines: `reconnected`, `container
    /// exited (…); waiting for restart`.
    Note(String),
}

/// A context that can be connected to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedContext {
    pub name: String,
    /// Not a context in the kubeconfig, but a cluster with a user of the
    /// same name.
    pub pair: bool,
}

/// What goes from the kubeconfig with a context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    pub context: Option<String>,
    pub cluster: Option<String>,
    pub user: Option<String>,
}

/// What the header's context block shows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ClusterInfo {
    pub context: String,
    pub cluster: String,
    pub user: String,
    pub server_version: String,
}

/// The Argo CD app that manages an object: it tracks it and lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedBy {
    pub app: String,
    pub self_heal: bool,
}

impl ManagedBy {
    /// What a change here leads to, for a confirmation: a delete is undone
    /// by recreating, anything else by reverting.
    pub fn warning(&self, delete: bool) -> String {
        match (self.self_heal, delete) {
            (true, true) => format!("Argo CD app {} (self-heal) will recreate it.", self.app),
            (true, false) => format!("Argo CD app {} (self-heal) will undo this.", self.app),
            (false, _) => format!("This makes Argo CD app {} OutOfSync.", self.app),
        }
    }

    /// The note explain adds.
    pub fn note(&self) -> String {
        if self.self_heal {
            format!(
                "managed by Argo CD app {} (self-heal on): changes made here are undone within seconds",
                self.app
            )
        } else {
            format!(
                "managed by Argo CD app {}: changes here make it OutOfSync until the next sync",
                self.app
            )
        }
    }

    /// The editor's first comment line.
    pub fn edit_comment(&self) -> String {
        if self.self_heal {
            format!("# Argo CD app {} (self-heal on) will undo changes made here.", self.app)
        } else {
            format!("# Saving this makes Argo CD app {} OutOfSync.", self.app)
        }
    }
}

/// What `r`, `R`, `s`, `t` ask of an Argo CD app, and `p`, `ctrl-p`, `a`,
/// `r` of an Argo Rollout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgoOp {
    Refresh,
    HardRefresh,
    Sync,
    Terminate,
    Promote,
    FullPromote,
    Abort,
    Retry,
}

/// One deploy of an Argo CD Application, from its `status.history`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArgoDeploy {
    pub id: i64,
    /// Every source's revision, in source order.
    pub revisions: Vec<String>,
    /// When the sync finished, in Unix seconds.
    pub deployed: Option<i64>,
    /// `automated` or the user.
    pub by: String,
    /// Seconds the sync took.
    pub took: Option<i64>,
    /// `<path or chart> @ <targetRevision>` of the first source.
    pub source: String,
    pub repo: String,
    /// A Helm chart's version, not a commit.
    pub chart: bool,
    /// The newest deploy, when it is the revision the app is synced to.
    pub synced: bool,
}

/// One resource an Argo CD Application manages, from its status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppResource {
    pub group: String,
    pub kind: String,
    pub namespace: Option<String>,
    pub name: String,
    pub sync: String,
    pub health: String,
    pub message: String,
}

/// An app's resources, and the cluster they are in when it isn't this one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppResources {
    pub resources: Vec<AppResource>,
    pub remote: Option<String>,
}

/// One `:can-i` question: may I `verb` the resource (or its subresource)?
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AccessCheck {
    pub verb: String,
    pub group: String,
    pub resource: String,
    pub subresource: Option<String>,
    /// `None`: all namespaces, or a cluster-wide kind.
    pub namespace: Option<String>,
}

/// The answer: allowed or not (`None` when the review failed or took over
/// 2 s), and the server's reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access {
    pub allowed: Option<bool>,
    pub reason: String,
}

/// One revision of a Helm release, as `:helm` lists show it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelmRelease {
    pub name: String,
    pub namespace: String,
    pub revision: i64,
    pub status: String,
    /// `name-version`.
    pub chart: String,
    pub app_version: String,
    /// Unix seconds.
    pub updated: Option<i64>,
    pub description: String,
}

/// Which document of a Helm revision to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelmDoc {
    Manifest,
    Notes,
    /// The values set for the revision, or (`computed`) merged with the
    /// chart's defaults.
    Values {
        computed: bool,
    },
    /// What changed from revision `from` to this one.
    Compare {
        from: i64,
    },
}

/// One line of an Xray tree (`x`), in order; `depth` 0 is a root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XrayNode {
    pub depth: usize,
    /// `Pod`, `Container`, …; empty for a note (`2 old ReplicaSets`).
    pub kind: String,
    pub name: String,
    pub namespace: Option<String>,
    /// The state in a word or two: `1/1 Running`, `ClusterIP`.
    pub info: String,
    pub health: crate::health::Health,
    /// How it is used: `env`, `volume`, …
    pub how: Option<String>,
    /// The kind's API group, where the kind alone could mean another one.
    pub group: Option<String>,
    /// The cluster it is in, when that isn't this one: nothing opens on it.
    pub remote: Option<String>,
}

/// One revision of a workload (`h`): from a Deployment's or Rollout's ReplicaSets or a
/// StatefulSet's or DaemonSet's ControllerRevisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    pub revision: i64,
    /// Unix seconds.
    pub created: Option<i64>,
    pub images: Vec<String>,
    /// Ready and wanted pods, for a ReplicaSet.
    pub pods: Option<(i64, i64)>,
    /// The revision the workload runs now: an Argo Rollout's stable or
    /// active one.
    pub current: bool,
    /// What it is to an Argo Rollout: `stable`, `canary`, `old`, ….
    pub role: Option<String>,
}

/// An explain report (`X`): the lines as shown, and how many findings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explained {
    pub findings: usize,
    pub lines: Vec<String>,
}

/// Where `ctrl-l` would take a Deployment: the revision before the current
/// one and the images it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rollback {
    pub current: i64,
    pub revision: i64,
    pub images: Vec<String>,
}

/// What rolling a Helm release back to `revision` would do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelmRollback {
    /// The newest revision now, and its status.
    pub newest: i64,
    pub status: String,
    pub revision: i64,
    /// The chart now and then.
    pub charts: (String, String),
    /// How many values and which objects change, never a value.
    pub changes: Vec<String>,
}

/// What metrics-server says one pod or node uses now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metric {
    /// `None` for nodes.
    pub namespace: Option<String>,
    pub name: String,
    pub cpu_millis: u64,
    pub mem_bytes: u64,
}

/// Which objects to ask metrics-server about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetricsOf {
    Pods,
    Nodes,
}

/// Cluster-wide CPU and memory use from metrics-server, in percent of
/// allocatable, and the node using the most of each.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Usage {
    pub cpu: u8,
    pub mem: u8,
    pub busiest_cpu: Option<NodeShare>,
    pub busiest_mem: Option<NodeShare>,
}

/// A node, and the percent of its allocatable in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeShare {
    pub node: String,
    pub percent: u8,
}
