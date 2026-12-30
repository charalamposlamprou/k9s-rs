//! The app's state machine. [`App::update`] takes key and cluster events and
//! returns [`Effect`]s for the runtime to carry out; rendering only reads the
//! state. No I/O happens here.

mod access;
pub mod actions;
mod argo;
mod contexts;
mod counts;
mod crds;
pub mod docs;
mod follow;
pub mod guard;
mod helm;
pub mod keys;
pub mod layout;
mod namespaces;
mod nodes;
pub mod pod_text;
pub mod pulses;
mod trail;
pub mod workload_logs;
pub mod xray;

use std::collections::HashMap;

use model::feed::{
    ClusterInfo, LogEvent, LogRequest, Metric, MetricsOf, ObjectRef, Rollback, Scope, Usage,
    WatchEvent,
};
use model::kinds::{KindInfo, Registry, Suggestion};
use model::logs::LogBuffer;
use model::table::{Row, Table};

use keys::{Code, Key};

/// Ties an effect to the events it produces, so events for a view that has
/// gone are dropped.
pub type Id = u64;

const MAX_FAVOURITES: usize = 9;
/// Ticks (seconds) a flash message stays.
const FLASH_TICKS: u64 = 5;
/// Commands kept for `[` and `]`.
const MAX_HISTORY: usize = 50;
/// Ticks a start-up notice stays.
const NOTICE_TICKS: u64 = 15;
/// Ticks between metrics refreshes.
const USAGE_TICKS: u64 = 30;

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The config file changed: its settings, or why they can't be used.
    Config(Result<Box<Settings>, String>),
    Key(Key),
    Resize {
        width: u16,
        height: u16,
    },
    /// Once a second, with the time in Unix seconds.
    Tick {
        now: i64,
    },
    Info(Result<ClusterInfo, String>),
    /// The contexts in the kubeconfig now.
    Contexts(Result<Vec<model::feed::ListedContext>, String>),
    /// What the config says of the contexts there are now: comes before
    /// contexts it hadn't seen.
    ContextRules(Box<Settings>),
    /// What would go with a context, to ask before it does.
    ContextRemoval(String, Result<model::feed::Removal, String>),
    ContextDeleted(Result<String, String>),
    /// The answer to a health check: the server answered, or why not.
    Pong(Result<(), String>),
    /// The kubeconfig named another server for the context, and that one is
    /// connected now.
    Moved(String),
    Usage(Option<Usage>),
    Discovered(Result<Vec<KindInfo>, String>),
    Watch(Id, WatchEvent),
    Text(Id, Result<String, String>),
    Containers(Id, Result<Vec<String>, String>),
    /// The pods of the workload whose logs were asked for, and again each
    /// time they change.
    LogPods(Id, Result<Vec<model::feed::LogPod>, String>),
    Log(Id, LogEvent),
    /// An action finished: what to flash.
    Done(Id, Result<String, String>),
    Ports(Id, Result<Vec<u16>, String>),
    /// Metrics for the table whose watch is `Id`; `None` without
    /// metrics-server.
    Metrics(Id, Option<Vec<Metric>>),
    /// What `ctrl-l` would roll back to, or why it can't.
    RollbackPlan(Id, Result<Rollback, String>),
    /// What rolling a Helm release back would change, or why it can't be.
    HelmRollbackPlan(Id, Result<model::feed::HelmRollback, String>),
    History(Id, Result<Vec<model::feed::Revision>, String>),
    /// The Argo CD app managing the object a dialog is about.
    ManagedBy(Id, Option<model::feed::ManagedBy>),
    Xray(Id, Result<Vec<model::feed::XrayNode>, String>),
    AppResources(Id, Result<model::feed::AppResources, String>),
    AppHistory(Id, Result<Vec<model::feed::ArgoDeploy>, String>),
    /// Answers to `:can-i`, in the order asked.
    CanI(Id, Vec<model::feed::Access>),
    /// Helm releases or a release's revisions.
    Helm(Id, Result<Vec<model::feed::HelmRelease>, String>),
    /// A workload's or service's label selector, for its pods.
    Selector(Id, Result<Option<String>, String>),
    /// How many there are of each kind, by qualified name, for the `:`
    /// prompt; `None` when the server didn't say.
    Counts {
        id: Id,
        namespace: Option<String>,
        counts: Vec<(String, Option<usize>)>,
    },
    /// A port-forward is listening, or could not start.
    Forwarding(Id, Result<(), String>),
    ContextSwitched(Result<(), String>),
    /// A release newer than this one exists (its version, without `v`).
    NewRelease(String),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    Discover,
    Info,
    /// Ask the server something small, with a short timeout.
    Ping {
        context: String,
    },
    Usage,
    Watch {
        id: Id,
        kind: KindInfo,
        scope: Scope,
    },
    /// Stops a watch or a log stream.
    Stop(Id),
    Counts {
        id: Id,
        kinds: Vec<KindInfo>,
        namespace: Option<String>,
    },
    Containers {
        id: Id,
        namespace: String,
        pod: String,
    },
    /// Read the kubeconfig's contexts.
    Contexts,
    /// Find what goes with a context.
    ContextRemoval {
        name: String,
    },
    DeleteContext {
        name: String,
        removal: model::feed::Removal,
    },
    Logs {
        id: Id,
        request: LogRequest,
    },
    /// Follow which pods a workload has, for its logs.
    LogPods {
        id: Id,
        object: ObjectRef,
    },
    Describe {
        id: Id,
        object: ObjectRef,
        /// Show a Secret's values, not their sizes.
        decode: bool,
    },
    Explain {
        id: Id,
        object: ObjectRef,
    },
    /// Hand the terminal to an editor on the config file.
    EditConfig {
        path: String,
    },
    History {
        id: Id,
        object: ObjectRef,
    },
    Xray {
        id: Id,
        kind: String,
        namespace: Option<String>,
        name: Option<String>,
    },
    HelmReleases {
        id: Id,
        namespace: Option<String>,
    },
    CanI {
        id: Id,
        checks: Vec<model::feed::AccessCheck>,
    },
    AppResources {
        id: Id,
        app: ObjectRef,
    },
    AppHistory {
        id: Id,
        app: ObjectRef,
    },
    Drift {
        id: Id,
        app: ObjectRef,
        object: ObjectRef,
    },
    HelmHistory {
        id: Id,
        namespace: String,
        name: String,
    },
    HelmDoc {
        id: Id,
        helm: HelmRef,
    },
    Yaml {
        id: Id,
        object: ObjectRef,
        decode: bool,
    },
    SwitchContext(String),
    /// Text for the clipboard.
    Copy(String),
    /// A pod's container ports, or a service's ports.
    Ports {
        id: Id,
        namespace: String,
        pod: String,
        service: bool,
    },
    Selector {
        id: Id,
        object: ObjectRef,
    },
    /// Ask metrics-server; the answer comes back with the table's watch id.
    Metrics {
        id: Id,
        of: MetricsOf,
        namespace: Option<String>,
    },
    /// Listen on localhost:`local` and forward each connection to the pod
    /// (or the service, through one of its pods).
    Forward {
        id: Id,
        namespace: String,
        pod: String,
        service: bool,
        local: u16,
        remote: u16,
    },
    /// Save what to remember for a context (the binary writes the state
    /// file).
    Remember {
        context: String,
        state: Remembered,
    },
    /// Hand the terminal to an editor on the object until it is saved,
    /// given up, or accepted by the server.
    Edit {
        object: ObjectRef,
    },
    /// Start a helper pod with the claim read-only, shell into it, and
    /// delete it when the shell ends.
    Browse {
        namespace: String,
        pvc: String,
    },
    /// Hand the terminal to a shell in the container until it ends.
    Shell {
        namespace: String,
        pod: String,
        container: String,
    },
    Delete {
        id: Id,
        objects: Vec<ObjectRef>,
        /// No grace period: `ctrl-k` on pods.
        now: bool,
    },
    Scale {
        id: Id,
        object: ObjectRef,
        replicas: u32,
    },
    Restart {
        id: Id,
        object: ObjectRef,
    },
    Cordon {
        id: Id,
        node: String,
        on: bool,
    },
    /// Which Argo CD app, if any, manages the object.
    ManagedBy {
        id: Id,
        object: ObjectRef,
    },
    /// Ask Argo CD or Argo Rollouts to act.
    ArgoOp {
        id: Id,
        object: ObjectRef,
        op: model::feed::ArgoOp,
    },
    Trigger {
        id: Id,
        object: ObjectRef,
    },
    /// Work out a Helm release's rollback, for the dialog.
    HelmRollbackPlan {
        id: Id,
        namespace: String,
        name: String,
        revision: i64,
    },
    HelmRollback {
        id: Id,
        namespace: String,
        name: String,
        plan: model::feed::HelmRollback,
    },
    /// Work out a Deployment's rollback, for the dialog.
    RollbackPlan {
        id: Id,
        object: ObjectRef,
    },
    Rollback {
        id: Id,
        object: ObjectRef,
        plan: Rollback,
    },
    Drain {
        id: Id,
        node: String,
    },
    Quit,
}

/// What the app starts from: flags and config, already merged.
#[derive(Debug, Clone, Default)]
pub struct Startup {
    pub contexts: Vec<String>,
    pub context: String,
    /// `None` for all namespaces.
    pub namespace: Option<String>,
    /// `--readonly`: no reload of the config lifts it.
    pub cli_readonly: bool,
    /// `--readonly`, or the config's `readonly`.
    pub readonly: bool,
    /// Contexts the config makes read-only.
    pub readonly_contexts: Vec<String>,
    pub aliases: Vec<(String, String)>,
    /// The kind opened first, e.g. `pods`.
    pub view: String,
    pub favourites: Vec<String>,
    /// Shown as a warning when the app starts, e.g. a config problem.
    pub notice: Option<String>,
    /// The program's version, for the header.
    pub version: String,
    /// Start on the contexts table, connected to nothing, and say why:
    /// `k9s-rs ctx`, or no usable current context.
    pub pick_context: Option<String>,
    /// The context's credentials failed: stay on it, say why, and try to
    /// connect again every few seconds.
    pub retry_connect: Option<String>,
    /// What was last used per context, from the state file.
    pub remembered: HashMap<String, Remembered>,
    /// Namespaces the config sets per context.
    pub context_namespaces: HashMap<String, String>,
    /// What each context is shown as: its alias, or a short name.
    pub context_labels: HashMap<String, String>,
    /// `[[guardrail]]` rules.
    pub guardrails: Vec<guard::Rule>,
    /// The skin where no context section names one, and those that do.
    pub skin: String,
    pub context_skins: HashMap<String, String>,
    /// What the config file says, for `:config`.
    pub config: docs::ConfigInfo,
    /// The CHANGELOG compiled in, for `:whatsnew`.
    pub changelog: String,
}

/// The part of `Startup` that comes from the config file, read again when
/// the file changes.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    /// `--readonly`, or the config's `readonly`.
    pub readonly: bool,
    pub readonly_contexts: Vec<String>,
    pub aliases: Vec<(String, String)>,
    pub view: Option<String>,
    pub favourites: Vec<String>,
    pub context_namespaces: HashMap<String, String>,
    pub context_labels: HashMap<String, String>,
    pub context_skins: HashMap<String, String>,
    pub guardrails: Vec<guard::Rule>,
    pub skin: String,
    pub info: docs::ConfigInfo,
    /// What the file holds that was ignored.
    pub warning: Option<String>,
}

/// What is remembered per context between runs: the namespace last used
/// (`None` for all) and the recent ones behind the `1`–`9` keys.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Remembered {
    pub namespace: Option<String>,
    pub favourites: Vec<String>,
}

/// What a container is picked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerUse {
    Logs,
    /// The run before the last restart.
    PreviousLogs,
    Shell,
    /// `enter` on a pod: the containers, to open logs, previous logs or a
    /// shell from; shown even for one.
    List,
}

// One per view on the stack; boxing would buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum Source {
    Kind {
        kind: KindInfo,
        scope: Scope,
        /// The object a scoped view is about, for the title: `pod/web-1`.
        about: Option<String>,
        watch: Id,
    },
    Contexts,
    /// The running port-forwards.
    Forwards,
    /// The resources an Argo CD Application manages, read again every few
    /// seconds while shown.
    AppResources {
        app: ObjectRef,
        id: Id,
        resources: model::feed::AppResources,
    },
    /// What an Argo CD Application deployed (`h`), followed while shown.
    AppHistory {
        app: ObjectRef,
        id: Id,
        deploys: Vec<model::feed::ArgoDeploy>,
    },
    /// What the user may do with a kind (`:can-i`).
    CanI {
        id: Id,
        checks: Vec<model::feed::AccessCheck>,
    },
    /// Helm releases (`:helm`), read once; `None` for all namespaces.
    Helm {
        namespace: Option<String>,
        id: Id,
    },
    /// A Helm release's revisions.
    HelmHistory {
        namespace: String,
        name: String,
        id: Id,
    },
    /// A workload's revisions (`h`), read once.
    History {
        object: ObjectRef,
        id: Id,
        revisions: Vec<model::feed::Revision>,
    },
    /// Picking a container for logs or a shell.
    Containers {
        namespace: String,
        pod: String,
        purpose: ContainerUse,
    },
}

#[derive(Debug, Clone)]
pub struct TableView {
    pub source: Source,
    pub table: Table,
    /// Why the watch is retrying, while it is.
    pub stale: Option<String>,
    /// When it went stale, in Unix seconds.
    pub stale_since: Option<i64>,
    /// No list has arrived yet.
    pub loading: bool,
    /// Columns the server does not send, appended in order: CPU and MEM from
    /// metrics-server, PODS on nodes.
    pub extras: Vec<Extra>,
    /// A second watch feeding an extra column (the pods behind PODS).
    pub aux_watch: Option<Id>,
}

/// One appended column: its cells by (namespace, name), and what rows
/// without one show.
#[derive(Debug, Clone)]
pub struct Extra {
    pub column: &'static str,
    pub cells: HashMap<(Option<String>, String), String>,
    pub missing: &'static str,
}
/// The `:` commands that aren't kinds, each with its other spellings.
const COMMANDS: [&[&str]; 11] = [
    &["ctx", "context", "contexts"],
    &["pulses", "pulse", "pu"],
    &["pf", "portforwards", "port-forwards"],
    &["xray", "x"],
    &["helm", "charts"],
    &["can-i", "cani"],
    &["config"],
    &["skin", "skins"],
    &["whatsnew", "changelog"],
    &["help", "h"],
    &["quit", "q", "q!"],
];

/// Ticks between health checks: an idle watch never notices a server that
/// stopped answering.
const PING_TICKS: u64 = 10;
/// How a health check failure reads, to tell it from a watch's own error.
const NOT_ANSWERING: &str = "server not answering";
/// Ticks between attempts to connect while the first discovery fails.
const RETRY_TICKS: u64 = 10;
/// Ticks between reads of an app's resources while they are shown.
const APP_RESOURCES_TICKS: u64 = 5;
/// Ticks between metrics polls (metrics-server has no watch).
const METRICS_TICKS: u64 = 15;

impl TableView {
    /// The table's watch from the start, with a new id.
    fn watch_again(&mut self, next_id: &mut Id) -> Vec<Effect> {
        let Source::Kind { kind, scope, watch, .. } = &mut self.source else { return vec![] };
        let stop = Effect::Stop(*watch);
        *next_id += 1;
        *watch = *next_id;
        vec![stop, Effect::Watch { id: *next_id, kind: kind.clone(), scope: scope.clone() }]
    }

    /// The server refused the watch (a forbidden namespace, say), as opposed
    /// to not answering.
    pub fn forbidden(&self) -> bool {
        self.stale.as_ref().is_some_and(|r| r.to_lowercase().contains("forbidden"))
    }

    /// Pods or nodes: the kinds metrics-server measures.
    fn metrics_of(&self) -> Option<MetricsOf> {
        let kind = self.kind()?;
        match (kind.group.as_str(), kind.plural.as_str()) {
            ("", "pods") => Some(MetricsOf::Pods),
            ("", "nodes") => Some(MetricsOf::Nodes),
            _ => None,
        }
    }

    /// Appends the extra columns' cells to rows the server sent.
    fn with_extras(&self, mut rows: Vec<Row>) -> Vec<Row> {
        if self.extras.is_empty() {
            return rows;
        }
        for row in &mut rows {
            let key = (row.namespace.clone(), row.name.clone());
            let mut new = row.cells.clone();
            new.extend(
                self.extras
                    .iter()
                    .map(|e| e.cells.get(&key).map_or(e.missing, String::as_str).to_string()),
            );
            *row = Row::new(row.uid.clone(), row.namespace.clone(), row.name.clone(), new)
                .with_created(row.created)
                .with_owner(row.owner.clone());
        }
        rows
    }

    /// Sets an extra column's cells, adding the column the first time, and
    /// refills every row.
    fn set_extra(
        &mut self,
        column: &'static str,
        cells: HashMap<(Option<String>, String), String>,
        missing: &'static str,
    ) {
        match self.extras.iter_mut().find(|e| e.column == column) {
            Some(extra) => {
                extra.cells = cells;
                extra.missing = missing;
            }
            None => {
                self.extras.push(Extra { column, cells, missing });
                self.table.add_columns(&[column]);
            }
        }
        let base = self.table.columns().len() - self.extras.len();
        let rows: Vec<Row> = self
            .table
            .rows()
            .map(|r| {
                let mut r = r.clone();
                r.cells.truncate(base);
                r
            })
            .collect();
        let rows = self.with_extras(rows);
        self.table.apply(rows, &[]);
    }

    pub fn kind(&self) -> Option<&KindInfo> {
        match &self.source {
            Source::Kind { kind, .. } => Some(kind),
            _ => None,
        }
    }

    pub fn namespace(&self) -> Option<&str> {
        match &self.source {
            Source::Kind { kind, scope, .. } if kind.namespaced => {
                Some(scope.namespace.as_deref().unwrap_or("all"))
            }
            _ => None,
        }
    }

    fn watch_id(&self) -> Option<Id> {
        match self.source {
            Source::Kind { watch, .. } => Some(watch),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextKind {
    Describe,
    Yaml,
    Help,
    Explain,
    /// A Helm revision's manifest, notes or values.
    Helm,
    Config,
    WhatsNew,
    /// What changed outside git on an Argo CD app's resource.
    Drift,
}

#[derive(Debug, Clone)]
pub struct TextView {
    pub id: Id,
    pub kind: TextKind,
    pub object: Option<ObjectRef>,
    pub lines: Vec<String>,
    pub scroll: usize,
    pub loading: bool,
    pub error: Option<String>,
    /// A Secret's values shown decoded; masked otherwise.
    pub decoded: bool,
    /// The `/` search: case-insensitive, matched once when it changes.
    pub filter: String,
    /// Indices of the lines that match the search; all lines without one.
    shown: Option<Vec<usize>>,
    /// What a Helm document shows.
    pub helm: Option<HelmRef>,
    /// The Argo CD app a drift document is about.
    pub app: Option<ObjectRef>,
    rows: pod_text::Rows,
}

/// A Helm revision's document: which, and whether values are shown as
/// they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelmRef {
    pub namespace: String,
    pub name: String,
    pub revision: i64,
    pub doc: model::feed::HelmDoc,
    pub reveal: bool,
}

impl TextView {
    /// A text view still loading.
    pub(crate) fn empty(id: Id, kind: TextKind) -> TextView {
        TextView {
            id,
            kind,
            object: None,
            lines: vec![],
            scroll: 0,
            loading: true,
            error: None,
            decoded: false,
            filter: String::new(),
            shown: None,
            helm: None,
            app: None,
            rows: Default::default(),
        }
    }

    /// A Secret's describe or YAML, whose values `x` shows.
    fn masks_secret(&self) -> bool {
        matches!(self.kind, TextKind::Describe | TextKind::Yaml)
            && self.object.as_ref().is_some_and(|o| o.kind == "secrets")
    }

    /// How many lines are shown: all, or those matching the search.
    pub fn shown_len(&self) -> usize {
        self.shown.as_ref().map_or(self.lines.len(), Vec::len)
    }

    /// The shown lines from `skip`, at most `take`.
    pub fn shown_lines(&self, skip: usize, take: usize) -> Vec<&str> {
        match &self.shown {
            Some(shown) => {
                shown.iter().skip(skip).take(take).map(|&i| self.lines[i].as_str()).collect()
            }
            None => self.lines.iter().skip(skip).take(take).map(String::as_str).collect(),
        }
    }

    /// New lines for the same document: the search and the scroll stay.
    pub(crate) fn replace_lines(&mut self, lines: Vec<String>) {
        self.lines = lines;
        self.rows = Default::default();
        let (filter, scroll) = (std::mem::take(&mut self.filter), self.scroll);
        self.set_filter(&filter);
        // Past the end of a shorter text, drawing stops at its last rows.
        self.scroll = scroll;
    }

    fn set_filter(&mut self, text: &str) {
        self.filter = text.to_string();
        self.scroll = 0;
        self.shown = (!text.is_empty()).then(|| {
            let text = text.to_lowercase();
            (0..self.lines.len())
                .filter(|&i| self.lines[i].to_lowercase().contains(&text))
                .collect()
        });
    }
}

/// Lines to start a log view with.
const LOG_TAIL: i64 = 1000;

#[derive(Debug, Clone)]
pub struct LogView {
    pub id: Id,
    pub namespace: String,
    pub pod: String,
    pub container: String,
    /// The pod has other containers to pick from.
    pub several: bool,
    pub buffer: LogBuffer,
    /// Keep the newest lines in view.
    pub follow: bool,
    pub wrap: bool,
    /// `J`: JSON lines pretty-printed.
    pub json: bool,
    pub timestamps: bool,
    /// The previous run of a restarted container.
    pub previous: bool,
    /// Index of the top line when not following.
    pub scroll: usize,
    /// A time window instead of the tail: (seconds, label).
    pub since: Option<(i64, &'static str)>,
    pub stale: Option<String>,
    pub ended: bool,
    /// The pod's containers, when known: for `c`, and for all at once.
    pub containers: Vec<String>,
    /// Every container at once, each line marked with its own.
    pub all: bool,
    /// With `all`: each container's stream.
    streams: Vec<(Id, String)>,
    /// Streams that sent their first lines, and those that ended.
    loaded: Vec<Id>,
    finished: Vec<Id>,
    /// The logs are of all this workload's pods; `pod` is its name then.
    pub workload: Option<workload_logs::Workload>,
}

impl LogView {
    /// Logs of a pod not asked for yet.
    fn new(namespace: String, pod: String) -> LogView {
        LogView {
            id: 0,
            namespace,
            pod,
            container: String::new(),
            several: false,
            buffer: LogBuffer::default(),
            follow: true,
            wrap: false,
            json: false,
            timestamps: false,
            previous: false,
            scroll: 0,
            since: None,
            stale: None,
            ended: false,
            containers: Vec::new(),
            all: false,
            streams: Vec::new(),
            loaded: Vec::new(),
            finished: Vec::new(),
            workload: None,
        }
    }

    fn request_for(&self, container: &str) -> LogRequest {
        LogRequest {
            namespace: self.namespace.clone(),
            pod: self.pod.clone(),
            container: Some(container.to_string()),
            follow: !self.previous,
            previous: self.previous,
            tail: Some(LOG_TAIL),
            since_seconds: self.since.map(|(secs, _)| secs),
        }
    }

    /// Streams this view needs: one per container when showing all.
    fn streams_needed(&self) -> usize {
        if self.all { self.containers.len() } else { 1 }
    }

    /// Every stream id, to stop them.
    fn ids(&self) -> Vec<Id> {
        if let Some(workload) = &self.workload {
            return workload.stream_ids().chain([workload.watch_id()]).collect();
        }
        let mut ids: Vec<Id> = self.streams.iter().map(|(id, _)| *id).collect();
        if !ids.contains(&self.id) {
            ids.push(self.id);
        }
        ids
    }

    /// Starts the streams with these ids (one each).
    fn start(&mut self, ids: Vec<Id>) -> Vec<Effect> {
        self.id = ids[0];
        self.loaded.clear();
        self.finished.clear();
        if self.all {
            self.streams = ids.into_iter().zip(self.containers.clone()).collect();
            self.streams
                .iter()
                .map(|(id, c)| Effect::Logs { id: *id, request: self.request_for(c) })
                .collect()
        } else {
            self.streams.clear();
            vec![Effect::Logs { id: self.id, request: self.request_for(&self.container) }]
        }
    }

    /// Starts again (after previous, a time window or the container
    /// changed) with fresh ids.
    fn restart(&mut self, ids: Vec<Id>) -> Vec<Effect> {
        let mut effects: Vec<Effect> = self.ids().into_iter().map(Effect::Stop).collect();
        self.buffer.clear();
        self.ended = false;
        self.stale = None;
        self.follow = true;
        effects.extend(self.start(ids));
        effects
    }

    /// The container behind a stream id, in an all-containers view.
    fn source_of(&self, id: Id) -> Option<&str> {
        self.streams.iter().find(|(s, _)| *s == id).map(|(_, c)| c.as_str())
    }
}

/// `1`–`5` in logs: the last 1m, 5m, 15m, 1h, 6h.
const LOG_WINDOWS: [(i64, &str); 5] =
    [(60, "1m"), (300, "5m"), (900, "15m"), (3600, "1h"), (21600, "6h")];

// A handful of views sit on the stack; boxing would buy nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum View {
    Table(TableView),
    Text(TextView),
    Logs(LogView),
    Pulses(pulses::PulsesView),
    Xray(xray::XrayView),
}

impl View {
    /// The crumb for this view.
    pub fn crumb(&self) -> String {
        match self {
            View::Table(t) => match &t.source {
                Source::Kind { kind, .. } => kind.plural.clone(),
                Source::Contexts => "contexts".into(),
                Source::Containers { .. } => "containers".into(),
                Source::Forwards => "port-forwards".into(),
                Source::History { .. } | Source::HelmHistory { .. } => "history".into(),
                Source::Helm { .. } => "helm".into(),
                Source::CanI { .. } => "can-i".into(),
                Source::AppResources { .. } => "resources".into(),
                Source::AppHistory { .. } => "history".into(),
            },
            View::Text(t) => match t.kind {
                TextKind::Describe => "describe".into(),
                TextKind::Yaml => "yaml".into(),
                TextKind::Help => "help".into(),
                TextKind::Explain => "explain".into(),
                TextKind::Config => "config".into(),
                TextKind::Drift => "drift".into(),
                TextKind::WhatsNew => "whatsnew".into(),
                TextKind::Helm => match t.helm.as_ref().map(|h| h.doc) {
                    Some(model::feed::HelmDoc::Manifest) => "manifest".into(),
                    Some(model::feed::HelmDoc::Notes) => "notes".into(),
                    Some(model::feed::HelmDoc::Compare { .. }) => "compare".into(),
                    _ => "values".into(),
                },
            },
            View::Logs(_) => "logs".into(),
            View::Pulses(_) => "pulses".into(),
            View::Xray(_) => "xray".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptMode {
    Command,
    Filter,
}

#[derive(Debug, Clone)]
pub struct Prompt {
    pub mode: PromptMode,
    pub input: String,
    pub suggestions: Vec<PromptSuggestion>,
    pub selected: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptSuggestion {
    pub suggestion: Suggestion,
    /// How many there are in the current namespace, once known.
    pub count: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flash {
    pub text: String,
    pub level: Level,
    expires: u64,
}

#[derive(Debug)]
pub struct App {
    pub registry: Registry,
    pub info: ClusterInfo,
    /// `None` without metrics-server, once `usage_known`.
    pub usage: Option<Usage>,
    pub usage_known: bool,
    pub contexts: Vec<String>,
    /// Those of them that are a cluster with a user of the same name.
    pairs: Vec<String>,
    /// Asked for by a name nobody knew: read the kubeconfig first.
    wanted_context: Option<String>,
    /// `None` for all namespaces.
    pub namespace: Option<String>,
    /// Namespace keys 1 to 5, most recent first.
    pub favourites: Vec<String>,
    pub stack: Vec<View>,
    /// Port-forwards started this session.
    pub forwards: Vec<Forward>,
    pub prompt: Option<Prompt>,
    /// An action waiting to be confirmed.
    pub dialog: Option<actions::Dialog>,
    pub flash: Option<Flash>,
    pub readonly: bool,
    pub version: String,
    pub width: u16,
    pub height: u16,
    /// Unix seconds as of the last tick; ages are drawn against it.
    pub now: i64,
    default_view: String,
    cli_readonly: bool,
    always_readonly: bool,
    readonly_contexts: Vec<String>,
    remembered: HashMap<String, Remembered>,
    context_namespaces: HashMap<String, String>,
    config_info: docs::ConfigInfo,
    context_labels: HashMap<String, String>,
    guardrails: Vec<guard::Rule>,
    /// The skin drawn now; `:skin` changes it until the next context switch.
    skin: String,
    default_skin: String,
    context_skins: HashMap<String, String>,
    changelog: String,
    aliases: Vec<(String, String)>,
    /// The last namespaced kind browsed, reopened after picking a namespace.
    last_kind: String,
    next_id: Id,
    /// A containers request for `l`: (id, namespace, pod).
    pending_containers: Option<(Id, String, String, ContainerUse)>,
    /// The workload whose logs were asked for, until its pods are known.
    pending_workload: Option<workload_logs::AskedLogs>,
    /// A selector request for `enter` on a workload: (id, namespace, about).
    pending_selector: Option<(Id, Option<String>, String)>,
    /// Resource commands typed at `:`, oldest first, and where `[` `]` are.
    history: Vec<String>,
    history_pos: usize,
    /// The command behind the current view and the one before, for `-`.
    current_view: Option<String>,
    previous_view: Option<String>,
    /// What `:` commands replaced, for `esc` on the first view.
    trail: Vec<trail::Place>,
    /// `ctrl-e`: no header in any view.
    pub compact: bool,
    /// `F`: describe, YAML, logs or events alone.
    pub fullscreen: bool,
    /// Pod watches behind the PODS column of nodes tables, by watch id.
    node_pods: HashMap<Id, nodes::NodePods>,
    /// Helm and Xray views on the stack, and the watches that keep them live.
    follows: Vec<follow::Follow>,
    /// The watch that says which kinds the cluster has.
    crds: crds::Crds,
    namespaces: namespaces::Namespaces,
    /// A managed-by lookup for the open dialog: (id, whether it deletes).
    pending_managed: Option<(Id, bool)>,
    /// The first discovery failed; it is tried again every `RETRY_TICKS`.
    retrying: bool,
    /// Connecting to this context failed on its credentials; tried again
    /// every `RETRY_TICKS`.
    connect_retry: Option<String>,
    counts: counts::Counts,
    /// A newer release, once the update check found one.
    pub newer: Option<String>,
    /// The first view named nothing in the cached kinds, so pods opened.
    start_fallback: bool,
    /// A one-question `:can-i`: (id, how to say the question).
    pending_can_i: Option<(Id, String, String)>,
    /// A rollback plan request for `ctrl-l`: (id, the deployment).
    pending_rollback: Option<(Id, ObjectRef)>,
    /// The same for a Helm release.
    pending_helm_rollback: Option<Id>,
    /// A ports request for `shift-f`: (id, namespace, pod).
    pending_ports: Option<(Id, String, String, bool)>,
    ticks: u64,
    discovered: bool,
    /// A context is connected; false while the picker waits for one.
    connected: bool,
}

impl App {
    /// Whether the context in use may be changed: while switching, by the
    /// rules of both.
    pub fn changes_allowed(&self) -> bool {
        let context = &self.info.context;
        let readonly =
            self.readonly || self.always_readonly || self.readonly_contexts.contains(context);
        !readonly
    }

    pub fn new(startup: Startup) -> (App, Vec<Effect>) {
        let mut registry = Registry::default();
        registry.set_aliases(startup.aliases.clone());
        let mut app = App {
            registry,
            info: ClusterInfo { context: startup.context.clone(), ..ClusterInfo::default() },
            usage: None,
            usage_known: false,
            contexts: startup.contexts,
            pairs: Vec::new(),
            wanted_context: None,
            namespace: startup.namespace.clone(),
            favourites: Vec::new(),
            stack: Vec::new(),
            prompt: None,
            dialog: None,
            flash: None,
            readonly: startup.cli_readonly
                || startup.readonly
                || startup.readonly_contexts.contains(&startup.context),
            cli_readonly: startup.cli_readonly,
            always_readonly: startup.cli_readonly || startup.readonly,
            readonly_contexts: startup.readonly_contexts,
            remembered: startup.remembered,
            context_namespaces: startup.context_namespaces,
            config_info: startup.config,
            context_labels: startup.context_labels,
            guardrails: startup.guardrails,
            skin: startup
                .context_skins
                .get(&startup.context)
                .cloned()
                .unwrap_or_else(|| startup.skin.clone()),
            default_skin: startup.skin,
            context_skins: startup.context_skins,
            changelog: startup.changelog,
            version: startup.version.clone(),
            width: 80,
            height: 24,
            now: 0,
            default_view: startup.view.clone(),
            aliases: startup.aliases,
            last_kind: startup.view,
            next_id: 1,
            pending_containers: None,
            pending_workload: None,
            pending_ports: None,
            pending_rollback: None,
            pending_helm_rollback: None,
            pending_can_i: None,
            start_fallback: false,
            retrying: false,
            connect_retry: None,
            counts: counts::Counts::default(),
            newer: None,
            pending_managed: None,
            node_pods: HashMap::new(),
            follows: Vec::new(),
            crds: crds::Crds::default(),
            namespaces: Default::default(),
            compact: false,
            fullscreen: false,
            history: Vec::new(),
            history_pos: 0,
            current_view: None,
            previous_view: None,
            trail: Vec::new(),
            pending_selector: None,
            forwards: Vec::new(),
            ticks: 0,
            discovered: false,
            connected: true,
        };
        for ns in startup.favourites.iter().rev().chain(startup.namespace.iter()) {
            app.remember(ns);
        }
        if let Some(notice) = startup.notice {
            app.flash = Some(Flash { text: notice, level: Level::Warn, expires: NOTICE_TICKS });
        }
        if let Some(why) = startup.retry_connect {
            app.connected = false;
            app.connect_retry = Some(app.info.context.clone());
            app.connect_failed(why);
            return (app, vec![]);
        }
        if let Some(why) = startup.pick_context {
            app.connected = false;
            app.open_contexts();
            app.flash = Some(Flash { text: why, level: Level::Warn, expires: NOTICE_TICKS });
            return (app, vec![]);
        }
        (app, vec![Effect::Info, Effect::Discover, Effect::Usage])
    }

    /// What the next start finds for a context.
    pub fn remembered(&self, context: &str) -> Option<&Remembered> {
        self.remembered.get(context)
    }

    pub fn update(&mut self, event: Event) -> Vec<Effect> {
        let mut effects = self.handle(event);
        // Whatever changed the namespace or the recent ones, remember it.
        if self.connected && !self.info.context.is_empty() {
            let now = Remembered {
                namespace: self.namespace_to_remember(),
                favourites: self.favourites.clone(),
            };
            if self.remembered.get(&self.info.context) != Some(&now) {
                self.remembered.insert(self.info.context.clone(), now.clone());
                effects.push(Effect::Remember { context: self.info.context.clone(), state: now });
            }
        }
        effects
    }

    fn handle(&mut self, event: Event) -> Vec<Effect> {
        match event {
            Event::Key(key) => self.key(key),
            Event::Resize { width, height } => {
                self.width = width;
                self.height = height;
                self.resize_viewports();
                vec![]
            }
            Event::Tick { now } => {
                self.now = now;
                self.ticks += 1;
                if self.flash.as_ref().is_some_and(|f| f.expires <= self.ticks) {
                    self.flash = None;
                }
                self.refresh_config_view();
                self.workload_tick();
                let mut effects = Vec::new();
                if self.ticks.is_multiple_of(USAGE_TICKS) {
                    effects.push(Effect::Usage);
                }
                if self.connected && self.ticks.is_multiple_of(PING_TICKS) {
                    effects.push(Effect::Ping { context: self.info.context.clone() });
                }
                if self.ticks.is_multiple_of(METRICS_TICKS) {
                    effects.extend(self.top_table().and_then(metrics_effect));
                }
                effects.extend(self.ask_counts());
                effects.extend(self.pulse_tick());
                effects.extend(self.follow_tick());
                effects.extend(self.crds_tick());
                if let Some(context) = &self.connect_retry
                    && self.ticks.is_multiple_of(RETRY_TICKS)
                {
                    effects.push(Effect::SwitchContext(context.clone()));
                }
                if self.retrying && self.ticks.is_multiple_of(RETRY_TICKS) {
                    effects.extend([Effect::Info, Effect::Discover]);
                }
                if self.ticks.is_multiple_of(APP_RESOURCES_TICKS) {
                    effects.extend(self.refresh_app_resources());
                }
                effects
            }
            Event::Info(Ok(info)) => {
                self.info = info;
                vec![]
            }
            Event::Info(Err(e)) => {
                self.flash_error(format!("cluster info: {e}"));
                vec![]
            }
            Event::Pong(result) => self.pong(result),
            Event::Moved(server) => self.moved(&server),
            Event::Contexts(result) => self.contexts_event(result),
            Event::ContextRules(rules) => {
                self.context_rules(*rules);
                vec![]
            }
            Event::ContextRemoval(name, result) => {
                self.removal_event(name, result);
                vec![]
            }
            Event::ContextDeleted(result) => {
                match result {
                    Ok(done) => self.flash_info(done),
                    Err(e) => self.flash_error(e),
                }
                vec![Effect::Contexts]
            }
            Event::Usage(usage) => {
                self.usage = usage;
                self.usage_known = true;
                vec![]
            }
            Event::Discovered(Ok(kinds)) => {
                self.registry = {
                    let mut r = Registry::new(kinds);
                    r.set_aliases(self.aliases.clone());
                    r
                };
                let view = self.default_view.clone();
                if std::mem::take(&mut self.retrying) {
                    self.flash_info(format!(
                        "✓ connected to {}",
                        self.context_label(&self.info.context)
                    ));
                }
                if self.discovered {
                    // The cached kinds lacked the first view (a CRD added
                    // since): open it now, if pods is still all there is.
                    let known = view
                        .split_whitespace()
                        .next()
                        .is_some_and(|w| self.registry.resolve(w).is_some());
                    let mut effects = self.crds_discovered();
                    if self.start_fallback && known && self.crumbs() == ["pods"] {
                        self.start_fallback = false;
                        effects.extend(self.command(&view));
                    }
                    return effects;
                }
                self.discovered = true;
                let mut effects = self.crds_discovered();
                effects.extend(self.command(&view));
                // A first view that names nothing still opens something.
                if self.stack.is_empty() {
                    self.start_fallback = true;
                    effects.extend(self.command("pods"));
                }
                effects
            }
            Event::Discovered(Err(e)) => {
                self.crds_undiscovered();
                // Not connected yet (credentials, say): try again every few
                // seconds, the reason kept on screen until it works.
                if !self.discovered
                    || self.retrying
                    || e.starts_with("AWS credentials")
                    || e.starts_with("credentials:")
                {
                    self.retrying = true;
                    self.flash = Some(Flash {
                        text: format!(
                            "can't connect to {}: {e}",
                            self.context_label(&self.info.context)
                        ),
                        level: Level::Error,
                        expires: self.ticks + RETRY_TICKS + 2,
                    });
                } else {
                    self.flash_error(format!("discovery failed: {e}"));
                }
                vec![]
            }
            Event::Watch(id, event) => {
                let effects = self.watch_event(id, event);
                self.pulse_breakdown(id);
                effects
            }
            Event::Text(id, result) => {
                self.text_event(id, result);
                vec![]
            }
            Event::LogPods(id, result) => self.log_pods_event(id, result),
            Event::Containers(id, result) => self.containers_event(id, result),
            Event::Log(id, event) => {
                if let Some(effects) = self.pod_log_event(id, &event) {
                    return effects;
                }
                self.log_event(id, event);
                vec![]
            }
            Event::ContextSwitched(Ok(())) => {
                self.discovered = false;
                self.connected = true;
                let next = self.next_id();
                self.counts.clear(next);
                self.readonly =
                    self.always_readonly || self.readonly_contexts.contains(&self.info.context);
                self.skin = self.configured_skin();
                self.flash_info(format!("Switched to {}", self.context_label(&self.info.context)));
                if self.connect_retry.take().is_some() {
                    self.flash_info(format!(
                        "✓ connected to {}",
                        self.context_label(&self.info.context)
                    ));
                }
                vec![Effect::Info, Effect::Discover, Effect::Usage]
            }
            Event::Config(settings) => {
                self.config_event(settings);
                vec![]
            }
            Event::NewRelease(version) => {
                self.newer = Some(version);
                vec![]
            }
            Event::ContextSwitched(Err(e))
                if self.connect_retry.is_some()
                    || e.contains("AWS credentials")
                    || e.contains("credentials:") =>
            {
                self.connected = false;
                self.connect_retry = Some(self.info.context.clone());
                let why = e.rsplit(": AWS").next().map_or(e.clone(), |rest| {
                    if e.contains(": AWS") { format!("AWS{rest}") } else { e.clone() }
                });
                self.connect_failed(why);
                vec![]
            }
            Event::ContextSwitched(Err(e)) => {
                self.connected = false;
                // Stay on the picker to try another.
                let effects = self.open_contexts();
                self.flash_error(format!("cannot connect to {}: {e}", self.info.context));
                effects
            }
            Event::Done(id, result) => {
                self.done_event(id, result);
                vec![]
            }
            Event::Counts { id, namespace, counts } => {
                self.counts.answer(id, namespace, counts, self.ticks);
                self.count_suggestions();
                vec![]
            }
            Event::Selector(id, result) => self.selector_event(id, result),
            Event::AppHistory(id, result) => {
                self.app_history_event(id, result);
                vec![]
            }
            Event::AppResources(id, result) => {
                self.app_resources_event(id, result);
                vec![]
            }
            Event::CanI(id, answers) => {
                self.can_i_event(id, answers);
                vec![]
            }
            Event::Helm(id, result) => {
                self.helm_event(id, result);
                vec![]
            }
            Event::Xray(id, result) => {
                self.xray_event(id, result);
                vec![]
            }
            Event::History(id, result) => {
                self.history_event(id, result);
                vec![]
            }
            Event::RollbackPlan(id, result) => {
                let effects = self.rollback_plan_event(id, result);
                self.guard_dialog();
                effects
            }
            Event::HelmRollbackPlan(id, result) => {
                self.helm_rollback_plan_event(id, result);
                self.guard_dialog();
                vec![]
            }
            Event::ManagedBy(id, managed) => {
                self.managed_event(id, managed);
                vec![]
            }
            Event::Metrics(id, metrics) => {
                self.metrics_event(id, metrics);
                vec![]
            }
            Event::Ports(id, result) => {
                let had_dialog = self.dialog.is_some();
                self.ports_event(id, result);
                if !had_dialog {
                    self.guard_dialog();
                }
                vec![]
            }
            Event::Forwarding(id, result) => {
                self.forwarding_event(id, result);
                vec![]
            }
        }
    }

    // ----- reading, for the renderer -----

    pub fn top(&self) -> Option<&View> {
        self.stack.last()
    }

    pub fn top_table(&self) -> Option<&TableView> {
        match self.stack.last() {
            Some(View::Table(t)) => Some(t),
            _ => None,
        }
    }

    pub fn crumbs(&self) -> Vec<String> {
        self.stack.iter().map(View::crumb).collect()
    }

    /// The completion shown greyed after the prompt input.
    pub fn ghost(&self) -> Option<String> {
        let prompt = self.prompt.as_ref()?;
        let s = prompt.suggestions.get(prompt.selected)?;
        let rest = s.suggestion.name.strip_prefix(prompt.input.trim())?;
        (!rest.is_empty()).then(|| rest.to_string())
    }

    /// Hints for the current view's actions: (key, label).
    pub fn view_hints(&self) -> Vec<(&'static str, &'static str)> {
        match self.stack.last() {
            Some(View::Table(t)) => match &t.source {
                Source::Contexts => {
                    let mut hints = vec![("enter", "Switch")];
                    if !self.always_readonly {
                        hints.push(("ctrl-d", "Delete"));
                    }
                    hints.extend([("c", "Copy"), ("space", "Mark")]);
                    hints
                }
                Source::Forwards => vec![("ctrl-d", "Stop"), ("c", "Copy"), ("space", "Mark")],
                Source::History { .. } => vec![("c", "Copy images"), ("space", "Mark")],
                Source::Helm { .. } => {
                    vec![("enter", "History"), ("r", "Refresh"), ("c", "Copy"), ("space", "Mark")]
                }
                Source::CanI { .. } => vec![("c", "Copy"), ("space", "Mark")],
                Source::AppHistory { .. } => {
                    vec![("c", "Copy compare link"), ("C", "Copy commit link"), ("space", "Mark")]
                }
                Source::AppResources { .. } => {
                    let mut hints = vec![
                        ("enter", "Open"),
                        ("D", "Drift"),
                        ("d", "Describe"),
                        ("y", "YAML"),
                        ("X", "Explain"),
                    ];
                    let found = self.selected_resource();
                    if found.is_ok_and(|(_, k)| is_pods(&k) || selects_pods(&k)) {
                        hints.push(("l", "Logs"));
                    }
                    if !on_rollout(t) {
                        hints.push(("r", "Refresh"));
                    } else if !self.readonly {
                        hints.extend(ROLLOUT_KEYS);
                    }
                    if app_history_here(t) {
                        hints.push(("h", "History"));
                    }
                    hints.extend([("c", "Copy"), ("space", "Mark")]);
                    hints
                }
                Source::HelmHistory { .. } => {
                    let mut hints =
                        vec![("m", "Manifest"), ("n", "Notes"), ("v", "Values"), ("D", "Compare")];
                    if !self.readonly && App::helm_older_revision(t).is_some() {
                        hints.push(("ctrl-l", "Rollback"));
                    }
                    hints.extend([("c", "Copy revision"), ("space", "Mark"), ("r", "Refresh")]);
                    hints
                }
                Source::Containers { purpose, .. } => {
                    let enter = match purpose {
                        ContainerUse::Logs | ContainerUse::List => "Logs",
                        ContainerUse::PreviousLogs => "Prev logs",
                        ContainerUse::Shell => "Shell",
                    };
                    let mut hints = vec![("enter", enter), ("l", "Logs"), ("p", "Prev logs")];
                    if !self.readonly {
                        hints.push(("s", "Shell"));
                    }
                    hints.extend([("c", "Copy"), ("space", "Mark")]);
                    hints
                }
                Source::Kind { kind, .. } => self.kind_hints(kind, t),
            },
            Some(View::Text(t)) => {
                // First, as the header has no room for the last ones.
                let mut hints = vec![];
                if t.masks_secret() {
                    hints.push(("x", if t.decoded { "Mask" } else { "Reveal" }));
                }
                if let Some(helm) = &t.helm {
                    hints.push(("x", if helm.reveal { "Mask" } else { "Reveal" }));
                }
                hints.extend(self.sibling_hints(t));
                if let Some(helm) = &t.helm
                    && matches!(helm.doc, model::feed::HelmDoc::Values { .. })
                {
                    hints.push(("a", "User/computed"));
                }
                if matches!(t.kind, TextKind::Helm | TextKind::Explain | TextKind::Drift) {
                    hints.push(("r", "Refresh"));
                }
                if t.kind == TextKind::Config && self.config_info.path.is_some() {
                    hints.push(("e", "Edit"));
                }
                hints.push(("c", "Copy"));
                hints.extend([("↑↓", "Scroll"), ("home", "Top"), ("end", "Bottom")]);
                hints
            }
            Some(View::Logs(l)) => {
                let mut hints = vec![
                    ("f", if l.follow { "Pause" } else { "Follow" }),
                    ("w", "Wrap"),
                    ("t", "Timestamps"),
                ];
                match &l.workload {
                    Some(w) if w.has_choices() => hints.push(("c", "One/all")),
                    Some(_) => {}
                    None => hints.push(("p", if l.previous { "Current" } else { "Previous" })),
                }
                if l.several {
                    hints.push(("c", "Container"));
                }
                hints.extend([
                    ("!", "Warnings"),
                    ("J", if l.json { "Raw" } else { "JSON" }),
                    ("↑↓", "Scroll"),
                ]);
                hints
            }
            Some(View::Pulses(_)) => vec![
                ("←→↑↓", "Move"),
                ("enter", "Open"),
                ("d", "Describe"),
                ("y", "YAML"),
                ("r", "Refresh"),
            ],
            Some(View::Xray(x)) => {
                let opens = x.opens();
                let mut hints: Vec<_> = opens.map(|o| ("enter", o.label())).into_iter().collect();
                // A container has none of these, a note neither.
                if opens.is_some_and(|o| o != xray::Opens::Logs) {
                    hints.extend([("d", "Describe"), ("y", "YAML"), ("X", "Explain")]);
                }
                if matches!(opens, Some(xray::Opens::Containers | xray::Opens::Pods)) {
                    hints.push(("l", "Logs"));
                }
                if x.on_other_app() {
                    hints.push(("x", "Xray"));
                }
                hints.push(("r", "Refresh"));
                hints
            }
            None => vec![],
        }
    }

    /// Every key that acts on a row of `kind`, those that fit it best first:
    /// a narrow header shows only the start.
    fn kind_hints(&self, kind: &KindInfo, t: &TableView) -> Vec<(&'static str, &'static str)> {
        let changes = !self.readonly;
        let core = |plural: &str| kind.group.is_empty() && kind.plural == plural;
        let opens = match opens(kind) {
            "containers" => Some("Containers"),
            "resources" => Some("Resources"),
            "pods" => Some("Pods"),
            "use" => Some("Use"),
            "objects" => Some("Objects"),
            _ => None,
        };
        let mut hints: Vec<_> = opens.map(|label| ("enter", label)).into_iter().collect();
        hints.extend([("d", "Describe"), ("y", "YAML")]);
        if is_pods(kind) || selects_pods(kind) {
            hints.push(("l", "Logs"));
        }
        if changes {
            if is_pods(kind) {
                hints.push(("s", "Shell"));
            }
            if core("nodes") {
                hints.extend([("u", "Cordon"), ("r", "Drain")]);
            }
            if core("persistentvolumeclaims") {
                hints.push(("b", "Browse"));
            }
            if view_is_cronjobs(&t.source) {
                hints.push(("t", "Trigger"));
            }
            if is_argo_apps(kind) {
                hints.extend([
                    ("s", "Sync"),
                    ("r", "Refresh"),
                    ("R", "Hard refresh"),
                    ("t", "Terminate"),
                ]);
            }
            if on_rollout(t) {
                hints.extend(ROLLOUT_KEYS);
            }
            if kind.scalable() {
                hints.push(("s", "Scale"));
            }
            if kind.restartable() {
                hints.push(("r", "Restart"));
            }
            if view_is_deployments(&t.source) {
                hints.push(("ctrl-l", "Rollback"));
            }
        }
        if view_has_history(&t.source) || app_history_here(t) {
            hints.push(("h", "History"));
        }
        let events = kind.plural == "events";
        if !events {
            hints.push(("X", "Explain"));
        }
        if changes && kind.can("delete") {
            hints.push(("ctrl-d", "Delete"));
        }
        if xray::xray_kind(&kind.plural, &kind.group) {
            hints.push(("x", "Xray"));
        }
        if !events {
            hints.push(("E", "Events"));
        }
        if changes && kind.can("update") && !events {
            hints.push(("e", "Edit"));
        }
        if is_pods(kind) {
            hints.push(("p", "Prev logs"));
        }
        if is_pods(kind) || view_is_services(&t.source) {
            hints.push(("shift-f", "Forward"));
        }
        if changes && is_pods(kind) && kind.can("delete") {
            hints.push(("ctrl-k", "Kill"));
        }
        if t.table.selected().is_some_and(|r| r.owner.is_some()) {
            hints.push(("J", "Owner"));
        }
        hints.extend([("c", "Copy"), ("space", "Mark")]);
        if opens.is_none() {
            hints.push(("enter", "Describe"));
        }
        hints
    }

    /// What the digits do on this view: the namespaces, or how far back a
    /// log goes. Empty where they do nothing.
    pub fn digit_hints(&self) -> Vec<(String, String)> {
        let namespaced = match self.stack.last() {
            Some(View::Table(t)) => t.kind().is_some_and(|k| k.namespaced),
            Some(View::Pulses(_)) => true,
            Some(View::Logs(_)) => {
                let windows = LOG_WINDOWS.iter().map(|(_, w)| format!("last {w}"));
                let all = std::iter::once("tail".to_string()).chain(windows);
                return all.enumerate().map(|(i, w)| (i.to_string(), w)).collect();
            }
            _ => false,
        };
        if !namespaced {
            return vec![];
        }
        let names = std::iter::once("all".to_string()).chain(self.favourites.iter().cloned());
        names.take(10).enumerate().map(|(i, ns)| (i.to_string(), ns)).collect()
    }

    /// The keys to know on this view, for the bottom line; the way back last.
    pub fn footer_hints(&self) -> Vec<(&'static str, &'static str)> {
        let mut hints = match self.stack.last() {
            Some(View::Table(t)) => {
                let mut hints = match &t.source {
                    Source::Kind { kind, .. } => {
                        let mut hints = vec![("enter", opens(kind))];
                        if is_pods(kind) {
                            hints.push(("l", "logs"));
                        }
                        hints
                    }
                    Source::Contexts => vec![("enter", "switch")],
                    Source::Forwards => vec![("ctrl-d", "stop")],
                    Source::Helm { .. } => vec![("enter", "history")],
                    Source::HelmHistory { .. } => vec![("m", "manifest"), ("v", "values")],
                    Source::AppResources { .. } => vec![("enter", "open"), ("D", "drift")],
                    Source::Containers { purpose, .. } => match purpose {
                        ContainerUse::Shell => vec![("enter", "shell")],
                        _ => vec![("enter", "logs")],
                    },
                    Source::History { .. } | Source::CanI { .. } | Source::AppHistory { .. } => {
                        vec![]
                    }
                };
                hints.push((":", "command"));
                hints
            }
            Some(View::Text(t)) => {
                let mut hints = self.sibling_hints(t);
                for hint in &mut hints {
                    hint.1 = match hint.1 {
                        "Logs" => "logs",
                        "Describe" => "describe",
                        "YAML" => "yaml",
                        _ => "explain",
                    };
                }
                if hints.is_empty() {
                    hints.extend([("/", "filter"), ("c", "copy")]);
                }
                hints
            }
            Some(View::Logs(l)) => vec![
                ("f", if l.follow { "pause" } else { "follow" }),
                ("w", "wrap"),
                ("!", "warn+"),
                ("0-5", "since"),
            ],
            Some(View::Pulses(_)) => vec![("enter", "open"), (":", "command")],
            Some(View::Xray(_)) => vec![("d", "describe"), ("/", "filter"), (":", "command")],
            None => vec![],
        };
        hints.push(if self.can_go_back() { ("esc", "back") } else { ("?", "help") });
        hints
    }

    /// The other views of the object a describe, YAML or explain is about.
    fn sibling_hints(&self, t: &TextView) -> Vec<(&'static str, &'static str)> {
        let Some(object) = t.object.as_ref().filter(|_| has_siblings(t.kind)) else {
            return vec![];
        };
        let mut hints = Vec::new();
        if object.kind == "pods" {
            hints.push(("l", "Logs"));
        }
        for (kind, hint) in [
            (TextKind::Describe, ("d", "Describe")),
            (TextKind::Yaml, ("y", "YAML")),
            (TextKind::Explain, ("X", "Explain")),
        ] {
            // An event has nothing to explain.
            let explains = kind != TextKind::Explain || !object.kind.starts_with("events");
            if kind != t.kind && explains {
                hints.push(hint);
            }
        }
        hints
    }

    /// `d`, `y`, `X` and `l` in a describe, YAML or explain: the same
    /// object's other view, or back to it when that is where this came from.
    fn open_sibling(&mut self, key: char) -> Vec<Effect> {
        let Some(View::Text(t)) = self.stack.last() else { return vec![] };
        if !self.sibling_hints(t).iter().any(|(k, _)| k.starts_with(key)) {
            return vec![];
        }
        let Some(object) = t.object.clone() else { return vec![] };
        let kind = match key {
            'd' => TextKind::Describe,
            'y' => TextKind::Yaml,
            'X' => TextKind::Explain,
            _ => {
                let namespace = object.namespace.unwrap_or_default();
                return self.ask_containers_of(namespace, object.name, ContainerUse::Logs);
            }
        };
        let below = self.stack.len().checked_sub(2).map(|i| &self.stack[i]);
        if matches!(below, Some(View::Text(b)) if b.kind == kind && b.object.as_ref() == Some(&object))
        {
            return self.pop();
        }
        self.push_text(kind, object)
    }

    pub fn global_hints(&self) -> Vec<(&'static str, &'static str)> {
        let mut hints = vec![("?", "All keys"), (":", "Command")];
        if !matches!(self.stack.last(), Some(View::Pulses(_)) | None) {
            hints.push(("/", "Filter"));
        }
        if matches!(self.stack.last(), Some(View::Table(_) | View::Xray(_))) {
            hints.push(("ctrl-z", "Faults"));
        }
        hints.extend([("esc", "Back"), ("ctrl-c", "Quit")]);
        hints
    }

    // ----- keys -----

    fn key(&mut self, key: Key) -> Vec<Effect> {
        if key == Key::ctrl('c') {
            return vec![Effect::Quit];
        }
        if key == Key::ctrl('e') && self.dialog.is_none() && self.prompt.is_none() {
            self.compact = !self.compact;
            self.resize_viewports();
            return vec![];
        }
        if self.dialog.is_some() {
            return self.dialog_key(key);
        }
        if self.prompt.is_some() {
            return self.prompt_key(key);
        }
        match key.code {
            Code::Char(':') => {
                self.open_prompt(PromptMode::Command);
                return vec![];
            }
            Code::Char('/')
                if matches!(
                    self.top(),
                    Some(View::Table(_) | View::Text(_) | View::Logs(_) | View::Xray(_))
                ) =>
            {
                self.open_prompt(PromptMode::Filter);
                return vec![];
            }
            Code::Char('?') => {
                self.push_help();
                return vec![];
            }
            Code::Char('q') if !key.ctrl => return vec![Effect::Quit],
            Code::Char('[') if !key.ctrl => return self.step_history(-1),
            Code::Char(']') if !key.ctrl => return self.step_history(1),
            Code::Char('-') if !key.ctrl && !matches!(self.top(), Some(View::Logs(_))) => {
                return self.toggle_view();
            }
            _ => {}
        }
        let had_dialog = self.dialog.is_some();
        let effects = match self.stack.last() {
            Some(View::Table(_)) => self.table_key(key),
            Some(View::Text(_)) => self.text_key(key),
            Some(View::Logs(_)) => self.logs_key(key),
            Some(View::Pulses(_)) => self.pulses_key(key),
            Some(View::Xray(_)) => self.xray_key(key),
            None => vec![],
        };
        // A confirmation just opened: the guardrails have their say.
        if !had_dialog && self.dialog.is_some() {
            self.guard_dialog();
        }
        effects
    }

    fn table_key(&mut self, key: Key) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last_mut() else {
            return vec![];
        };
        let history_here = app_history_here(view);
        let app_history = matches!(view.source, Source::AppHistory { .. });
        let argo_op = match key.code {
            Code::Char(c) => argo_op_for(view, c, key.ctrl),
            _ => None,
        };
        let t = &mut view.table;
        match (key.code, key.ctrl) {
            _ if argo_op.is_some() => return self.ask_argo(argo_op.expect("checked")),
            (Code::Char(c @ ('c' | 'C')), false) if app_history => {
                return self.copy_deploy_link(c == 'C');
            }
            (Code::Char('h'), false) if history_here => return self.open_app_history(),
            (Code::Up, _) | (Code::Char('k'), false) => t.move_by(-1),
            (Code::Down, _) | (Code::Char('j'), false) => t.move_by(1),
            (Code::PageUp, _) | (Code::Char('b'), true) => t.page(-1),
            (Code::PageDown, _) | (Code::Char('f'), true) => t.page(1),
            (Code::Left, _) => t.scroll_columns(-1),
            (Code::Right, _) => t.scroll_columns(1),
            (Code::Home, _) | (Code::Char('g'), false) => t.top(),
            (Code::End, _) | (Code::Char('G'), false) => t.bottom(),
            (Code::Char(' '), false) => {
                t.toggle_mark();
                t.move_by(1);
            }
            (Code::Char(' '), true) => t.mark_range(),
            // ctrl-\ comes as ctrl-4 from most terminals.
            (Code::Char('\\' | '4'), true) => t.clear_marks(),
            (Code::Char('z'), true) => {
                let on = !t.faults_only();
                t.set_faults_only(on);
            }
            (Code::Char('F'), false) if fullscreen_kind(&view.source) => {
                self.toggle_fullscreen();
                return vec![];
            }
            (Code::Esc, _) if self.fullscreen => {
                self.toggle_fullscreen();
                return vec![];
            }
            (Code::Char('F'), false)
                if view_is_pods(&view.source) || view_is_services(&view.source) =>
            {
                return self.ask_ports();
            }
            (Code::Char(c @ ('N' | 'A' | 'S' | 'P' | 'C' | 'M')), false) => {
                if let Some(column) = sort_column(t.columns(), c) {
                    t.sort_by(column);
                }
            }
            (Code::Char(c @ '0'..='9'), false) => return self.namespace_key(c),
            (Code::Char(c @ ('d' | 'y' | 'X' | 'l' | 'r' | 'D')), false)
                if matches!(view.source, Source::AppResources { .. }) =>
            {
                return self.app_resource_key(c);
            }
            (Code::Enter, _) => return self.enter(),
            (Code::Char('d'), false) => return self.open_text(TextKind::Describe),
            (Code::Char('y'), false) => return self.open_text(TextKind::Yaml),
            (Code::Char(c @ ('l' | 'p' | 's')), false)
                if matches!(view.source, Source::Containers { .. }) =>
            {
                return self.container_key(c);
            }
            (Code::Char('l'), false) => return self.ask_containers(ContainerUse::Logs),
            (Code::Char('p'), false) => return self.ask_containers(ContainerUse::PreviousLogs),
            (Code::Char('E'), false) => return self.open_events(),
            (Code::Char('x'), false) => return self.open_xray_row(),
            (Code::Char('X'), false) => return self.open_text(TextKind::Explain),
            (Code::Char('e'), false) => return self.ask_edit(),
            (Code::Char('J'), false) => return self.jump_to_owner(),
            (Code::Char('d'), true) => return self.ask_delete(false),
            (Code::Char('k'), true) if view_is_pods(&view.source) => return self.ask_delete(true),
            (Code::Char('s'), false) => return self.shell_or_scale(),
            (Code::Char('r'), false) if view_is_nodes(&view.source) => return self.ask_drain(),
            (Code::Char('u'), false) if view_is_nodes(&view.source) => return self.ask_cordon(),
            (Code::Char('t'), false) if view_is_cronjobs(&view.source) => {
                return self.ask_trigger();
            }
            (Code::Char('b'), false) if view_is_pvcs(&view.source) => {
                return self.ask_browse();
            }
            (Code::Char('l'), true) if view_is_deployments(&view.source) => {
                return self.ask_rollback();
            }
            (Code::Char('l'), true) if matches!(view.source, Source::HelmHistory { .. }) => {
                return self.ask_helm_rollback();
            }
            (Code::Char('r'), false)
                if matches!(view.source, Source::Helm { .. } | Source::HelmHistory { .. }) =>
            {
                return self.follow_now();
            }
            (Code::Char('r'), false) => return self.ask_restart(),
            (Code::Char('c'), false) if matches!(view.source, Source::History { .. }) => {
                return self.copy_images();
            }
            (Code::Char('h'), false) if matches!(view.source, Source::Helm { .. }) => {
                return self.open_helm_history();
            }
            (Code::Char('c'), false) if matches!(view.source, Source::HelmHistory { .. }) => {
                return self.copy_revision();
            }
            (Code::Char('D'), false) if matches!(view.source, Source::HelmHistory { .. }) => {
                return self.open_helm_compare();
            }
            (Code::Char(c @ ('m' | 'n' | 'v')), false)
                if matches!(view.source, Source::HelmHistory { .. }) =>
            {
                let doc = match c {
                    'm' => model::feed::HelmDoc::Manifest,
                    'n' => model::feed::HelmDoc::Notes,
                    _ => model::feed::HelmDoc::Values { computed: false },
                };
                return self.open_helm_doc(doc);
            }
            (Code::Char('c'), false) => return self.copy_names(),
            (Code::Char('h'), false) if view_has_history(&view.source) => {
                return self.open_history();
            }
            (Code::Esc, _) => {
                // A selector typed with /-l clears first; one that came with a
                // drill-down (`about`) goes with the view.
                let labelled = matches!(&view.source,
                    Source::Kind { scope, about: None, .. } if scope.labels.is_some());
                if !t.filter_text().is_empty() {
                    t.set_filter("");
                } else if labelled {
                    return self.set_labels(None);
                } else if t.marked().next().is_some() {
                    t.clear_marks();
                } else {
                    return self.pop();
                }
            }
            _ => {}
        }
        vec![]
    }

    fn text_key(&mut self, key: Key) -> Vec<Effect> {
        let rows = layout::body_inner_rows(self.height, self.chrome(), false) as usize;
        let width = layout::text_width(self.width);
        let Some(View::Text(view)) = self.stack.last_mut() else {
            return vec![];
        };
        let max = view.row_count(width).saturating_sub(rows);
        let scroll = |v: &mut TextView, delta: isize| {
            v.scroll = (v.scroll as isize + delta).clamp(0, max as isize) as usize;
        };
        match (key.code, key.ctrl) {
            (Code::Up, _) | (Code::Char('k'), false) => scroll(view, -1),
            (Code::Down, _) | (Code::Char('j'), false) => scroll(view, 1),
            (Code::PageUp, _) | (Code::Char('b'), true) => scroll(view, -(rows as isize)),
            (Code::PageDown, _) | (Code::Char('f'), true) => scroll(view, rows as isize),
            (Code::Home, _) | (Code::Char('g'), false) => view.scroll = 0,
            (Code::End, _) | (Code::Char('G'), false) => view.scroll = max,
            (Code::Char('c'), false) if !view.lines.is_empty() => {
                let text = view.lines.join("\n");
                let what = if view.kind == TextKind::Yaml { "YAML" } else { "text" };
                self.flash_info(format!("Copied the {what}"));
                return vec![Effect::Copy(text)];
            }
            (Code::Char('x'), false) if view.kind == TextKind::Helm => return self.ask_reveal(),
            (Code::Char(c @ ('a' | 'r')), false) if view.kind == TextKind::Helm => {
                let Some(mut helm) = view.helm.clone() else { return vec![] };
                match (c, helm.doc) {
                    ('a', model::feed::HelmDoc::Values { computed }) => {
                        helm.doc = model::feed::HelmDoc::Values { computed: !computed }
                    }
                    ('a', _) => return vec![],
                    _ => {}
                }
                return self.reload_helm_doc(helm);
            }
            (Code::Char('e'), false) if view.kind == TextKind::Config => {
                let Some(path) = self.config_info.path.clone() else { return vec![] };
                return vec![Effect::EditConfig { path }];
            }
            (Code::Char('r'), false) if view.kind == TextKind::Drift => {
                let (Some(object), Some(app)) = (view.object.clone(), view.app.clone()) else {
                    return vec![];
                };
                view.loading = true;
                let id = self.next_id();
                if let Some(View::Text(view)) = self.stack.last_mut() {
                    view.id = id;
                }
                return vec![Effect::Drift { id, app, object }];
            }
            (Code::Char('r'), false) if view.kind == TextKind::Explain => {
                let Some(object) = view.object.clone() else { return vec![] };
                view.loading = true;
                let id = self.next_id();
                if let Some(View::Text(view)) = self.stack.last_mut() {
                    view.id = id;
                }
                return vec![Effect::Explain { id, object }];
            }
            (Code::Char('x'), false) if view.masks_secret() => return self.ask_reveal(),
            (Code::Char(c @ ('d' | 'y' | 'X' | 'l')), false) => return self.open_sibling(c),
            (Code::Char('F'), false) => self.toggle_fullscreen(),
            (Code::Esc, _) if !view.filter.is_empty() => view.set_filter(""),
            (Code::Esc, _) if self.fullscreen => self.toggle_fullscreen(),
            (Code::Esc, _) => return self.pop(),
            _ => {}
        }
        vec![]
    }

    fn prompt_key(&mut self, key: Key) -> Vec<Effect> {
        let Some(prompt) = self.prompt.as_mut() else {
            return vec![];
        };
        match key.code {
            Code::Esc => {
                let mode = prompt.mode;
                self.close_prompt();
                if mode == PromptMode::Filter {
                    self.set_filter("");
                }
            }
            Code::Enter => {
                let prompt = self.prompt.clone().expect("prompt is open");
                self.close_prompt();
                if prompt.mode == PromptMode::Command {
                    let mut input = prompt.input.trim().to_string();
                    // A prefix that names nothing runs the selected suggestion.
                    let first = input.split_whitespace().next().unwrap_or("");
                    if self.registry.resolve(first).is_none()
                        && !COMMANDS.iter().any(|words| words.contains(&first))
                        && let Some(s) = prompt.suggestions.get(prompt.selected)
                    {
                        let rest = input.split_once(' ').map(|(_, r)| r.to_string());
                        input = match rest {
                            Some(rest) => format!("{} {rest}", s.suggestion.name),
                            None => s.suggestion.name.clone(),
                        };
                    }
                    return self.typed_command(&input);
                }
                if let Some(labels) = label_selector(&prompt.input) {
                    return self.set_labels(labels);
                }
            }
            Code::Tab | Code::Right => {
                if let Some(ghost) = self.ghost() {
                    let prompt = self.prompt.as_mut().expect("prompt is open");
                    prompt.input = format!("{}{ghost}", prompt.input.trim());
                    self.refresh_suggestions();
                }
            }
            Code::Up => prompt.selected = prompt.selected.saturating_sub(1),
            Code::Down => {
                prompt.selected =
                    (prompt.selected + 1).min(prompt.suggestions.len().saturating_sub(1))
            }
            Code::Backspace => {
                prompt.input.pop();
                self.prompt_changed();
            }
            Code::Char(c) if !key.ctrl => {
                prompt.input.push(c);
                self.prompt_changed();
            }
            _ => {}
        }
        vec![]
    }

    fn prompt_changed(&mut self) {
        let Some(prompt) = self.prompt.as_ref() else {
            return;
        };
        match prompt.mode {
            // A label selector is sent to the server on enter, not matched
            // against rows as it is typed.
            PromptMode::Filter if label_selector(&prompt.input).is_some() => self.set_filter(""),
            PromptMode::Filter => {
                let input = prompt.input.clone();
                self.set_filter(&input);
            }
            PromptMode::Command => self.refresh_suggestions(),
        }
    }

    fn open_prompt(&mut self, mode: PromptMode) {
        let input = match mode {
            PromptMode::Filter => match self.stack.last() {
                Some(View::Table(t)) => Some(t.table.filter_text().to_string()),
                Some(View::Text(t)) => Some(t.filter.clone()),
                Some(View::Logs(l)) => Some(l.buffer.filter_text().to_string()),
                Some(View::Xray(x)) => Some(x.filter.clone()),
                _ => None,
            },
            PromptMode::Command => None,
        };
        self.prompt = Some(Prompt {
            mode,
            input: input.unwrap_or_default(),
            suggestions: vec![],
            selected: 0,
        });
        self.refresh_suggestions();
        self.resize_viewports();
    }

    fn close_prompt(&mut self) {
        self.prompt = None;
        self.resize_viewports();
    }

    fn refresh_suggestions(&mut self) {
        let Some(prompt) = self.prompt.as_ref() else {
            return;
        };
        if prompt.mode != PromptMode::Command {
            if let Some(p) = self.prompt.as_mut() {
                p.suggestions.clear();
                p.selected = 0;
            }
            return;
        }
        // The recent commands while the line is empty; namespaces (or
        // contexts) after a kind.
        let input = prompt.input.clone();
        let other = |name: String, kind: &str| PromptSuggestion {
            suggestion: Suggestion {
                name,
                alias: None,
                kind: kind.to_string(),
                group: String::new(),
            },
            count: None,
        };
        let extra: Option<Vec<PromptSuggestion>> = if input.trim().is_empty() {
            Some(self.history.iter().rev().take(10).map(|h| other(h.clone(), "recent")).collect())
        } else if let Some((first, rest)) = input.split_once(' ') {
            let rest = rest.trim_start();
            let names: Vec<String> = if matches!(first, "ctx" | "context" | "contexts") {
                self.contexts.clone()
            } else if self.registry.resolve(first).is_some_and(|k| k.namespaced)
                && !rest.contains(' ')
            {
                std::iter::once("all".to_string()).chain(self.favourites.iter().cloned()).collect()
            } else {
                Vec::new()
            };
            let kind = if matches!(first, "ctx" | "context" | "contexts") {
                "context"
            } else {
                "namespace"
            };
            Some(
                names
                    .into_iter()
                    .filter(|n| n.starts_with(rest))
                    .map(|n| other(format!("{first} {n}"), kind))
                    .collect(),
            )
        } else {
            None
        };
        if let Some(extra) = extra {
            let prompt = self.prompt.as_mut().expect("prompt is open");
            prompt.suggestions = extra;
            prompt.selected = 0;
            return;
        }
        let word = input.trim().to_string();
        let commands = COMMANDS
            .iter()
            .filter(|words| !word.is_empty() && words[0].starts_with(&word))
            .map(|words| Suggestion {
                name: words[0].to_string(),
                alias: None,
                kind: "command".into(),
                group: String::new(),
            });
        // A command typed in full comes first.
        let (exact, others): (Vec<Suggestion>, Vec<Suggestion>) =
            commands.partition(|c| c.name == word);
        let suggestions = exact
            .into_iter()
            .chain(self.registry.suggest(&word))
            .chain(others)
            .map(|suggestion| PromptSuggestion { suggestion, count: None })
            .collect();
        let prompt = self.prompt.as_mut().expect("prompt is open");
        prompt.suggestions = suggestions;
        prompt.selected = 0;
        self.count_suggestions();
    }

    fn set_filter(&mut self, text: &str) {
        match self.stack.last_mut() {
            Some(View::Table(t)) => t.table.set_filter(text),
            Some(View::Text(t)) => t.set_filter(text),
            Some(View::Xray(x)) => x.set_filter(text),
            Some(View::Logs(l)) => {
                l.buffer.set_filter(text);
                l.scroll = 0;
            }
            _ => {}
        }
    }

    // ----- commands and navigation -----

    /// Runs a `:` command: a kind with an optional namespace (`pods shop`,
    /// `deploy -A`), `ctx`, or `q`.
    fn command(&mut self, input: &str) -> Vec<Effect> {
        let mut words = input.split_whitespace();
        let Some(word) = words.next() else {
            return vec![];
        };
        match word {
            "q" | "q!" | "quit" => return vec![Effect::Quit],
            "ctx" | "context" | "contexts" => {
                return match words.next() {
                    Some(name) if self.contexts.iter().any(|c| c == name) => {
                        self.switch_context(name.to_string())
                    }
                    // It may have come since.
                    Some(name) => {
                        self.wanted_context = Some(name.to_string());
                        vec![Effect::Contexts]
                    }
                    None => self.open_contexts(),
                };
            }
            "help" | "h" => {
                self.push_help();
                return vec![];
            }
            "config" => return self.open_config(),
            "skin" | "skins" => {
                self.skin_command(words.next());
                return vec![];
            }
            "whatsnew" | "changelog" => return self.open_whatsnew(),
            _ if !self.connected => {
                self.flash_warn("pick a context first: enter on a row, or :ctx".into());
                return vec![];
            }
            "pulses" | "pulse" | "pu" => return self.open_pulses(),
            "xray" | "x" => return self.xray_command(words.next(), words.next()),
            "helm" | "charts" => return self.open_helm(words.next()),
            "diff" | "drift" => return self.app_resource_key('D'),
            "can-i" | "cani" => return self.can_i(words.collect()),
            "pf" | "portforwards" | "port-forwards" => {
                self.open_forwards();
                return vec![];
            }
            _ => {}
        }
        let Some(kind) = self.registry.resolve(word).cloned() else {
            if let Some(discover) = self.discover_for(input) {
                self.flash_info(format!("Asking the cluster for {word}…"));
                return vec![discover];
            }
            self.flash_error(format!("no resource named {word:?}"));
            return vec![];
        };
        let args = parse_args(&words.collect::<Vec<_>>());
        self.leave();
        match args.namespace {
            Some(None) => self.namespace = None,
            Some(Some(ns)) => {
                self.remember(&ns);
                if kind.namespaced && self.lacks_namespace(&ns) {
                    self.warn_no_namespace(&ns);
                }
                self.namespace = Some(ns);
            }
            None => {}
        }
        let mut effects = self.clear_stack();
        if kind.namespaced {
            self.last_kind = kind.qualified();
        }
        let namespace = if kind.namespaced { self.namespace.clone() } else { None };
        let scope = Scope { namespace, labels: args.labels, fields: None };
        effects.extend(self.push_scoped(kind, scope, None));
        if let Some(filter) = args.filter {
            self.set_filter(&filter);
        }
        // For `-`: the view before this one.
        if self.current_view.as_deref() != Some(input) {
            self.previous_view = self.current_view.replace(input.to_string());
        }
        effects
    }

    /// A command typed at `:`: run, and kept in the history when it opened a
    /// view.
    fn typed_command(&mut self, input: &str) -> Vec<Effect> {
        let before = self.current_view.clone();
        let effects = self.command(input);
        if self.current_view != before || self.current_view.as_deref() == Some(input) {
            self.history.retain(|h| h != input);
            self.history.push(input.to_string());
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
            }
            self.history_pos = self.history.len() - 1;
        }
        effects
    }

    /// `[` and `]`: the previous or next command in the history.
    fn step_history(&mut self, delta: isize) -> Vec<Effect> {
        let target = self.history_pos as isize + delta;
        if target < 0 || target as usize >= self.history.len() {
            return vec![];
        }
        self.history_pos = target as usize;
        let input = self.history[self.history_pos].clone();
        self.command(&input)
    }

    /// `-`: back to the view before the last move, and again to return.
    fn toggle_view(&mut self) -> Vec<Effect> {
        match self.previous_view.clone() {
            Some(input) => self.command(&input),
            None => vec![],
        }
    }

    fn push_kind(&mut self, kind: KindInfo) -> Vec<Effect> {
        if kind.namespaced {
            self.last_kind = kind.qualified();
        }
        let namespace = if kind.namespaced { self.namespace.clone() } else { None };
        self.push_scoped(kind, Scope { namespace, ..Scope::default() }, None)
    }

    fn push_scoped(&mut self, kind: KindInfo, scope: Scope, about: Option<String>) -> Vec<Effect> {
        let id = self.next_id();
        let source = Source::Kind { kind: kind.clone(), scope: scope.clone(), about, watch: id };
        self.stack.push(View::Table(TableView {
            source,
            table: Table::default(),
            stale: None,
            stale_since: None,
            extras: Vec::new(),
            aux_watch: None,
            loading: true,
        }));
        self.resize_viewports();
        let nodes = kind.plural == "nodes" && kind.group.is_empty();
        let mut effects = vec![Effect::Watch { id, kind, scope }];
        if nodes {
            effects.extend(self.watch_node_pods(id));
        }
        effects
    }

    /// Watches the current kind again with a label selector (or none).
    fn set_labels(&mut self, labels: Option<String>) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Source::Kind { kind, scope, about, .. } = &view.source else { return vec![] };
        let (kind, mut scope, about) = (kind.clone(), scope.clone(), about.clone());
        if scope.labels == labels {
            return vec![];
        }
        scope.labels = labels;
        let mut effects = self.pop_view();
        effects.extend(self.push_scoped(kind, scope, about));
        effects
    }

    /// `e`: the selected object in `$KUBE_EDITOR`, `$EDITOR` or `vi`.
    fn ask_edit(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let (Some(kind), Some(row)) = (view.kind(), view.table.selected()) else { return vec![] };
        if !kind.can("update") || kind.plural == "events" {
            return vec![];
        }
        if self.readonly {
            self.flash_warn(format!("{} is read-only: nothing is edited", self.info.context));
            return vec![];
        }
        let object = ObjectRef {
            kind: kind.qualified(),
            namespace: row.namespace.clone(),
            name: row.name.clone(),
        };
        if let Some(effects) = self.guard_unasked(actions::Action::Edit(object.clone())) {
            return effects;
        }
        vec![Effect::Edit { object }]
    }

    /// `J`: the controller that owns the selected object, alone in a view
    /// of its kind; `esc` comes back.
    fn jump_to_owner(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let Some((kind, name)) = row.owner.clone() else {
            let what = row.name.clone();
            self.flash_warn(format!("{what} has no owner"));
            return vec![];
        };
        let Some(owner_kind) = self.registry.by_kind(&kind).cloned() else {
            self.flash_warn(format!("{kind} is not a kind this cluster serves"));
            return vec![];
        };
        let scope = Scope {
            namespace: row.namespace.clone().filter(|_| owner_kind.namespaced),
            labels: None,
            fields: Some(format!("metadata.name={name}")),
        };
        let about = format!("owner of {}", row.name);
        self.push_scoped(owner_kind, scope, Some(about))
    }

    /// `e`: the events about the selected object.
    fn open_events(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let (Some(kind), Some(row)) = (view.kind(), view.table.selected()) else { return vec![] };
        if kind.plural == "events" {
            return vec![];
        }
        let Some(events) = self.registry.resolve("events").cloned() else { return vec![] };
        let scope = Scope {
            namespace: row.namespace.clone(),
            labels: None,
            fields: Some(format!(
                "involvedObject.name={},involvedObject.kind={}",
                row.name, kind.kind
            )),
        };
        let about = format!("{}/{}", kind.kind.to_lowercase(), row.name);
        self.push_scoped(events, scope, Some(about))
    }

    fn enter(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else {
            return vec![];
        };
        let Some(row) = view.table.selected() else {
            return vec![];
        };
        match &view.source {
            Source::Forwards
            | Source::History { .. }
            | Source::HelmHistory { .. }
            | Source::CanI { .. }
            | Source::AppHistory { .. } => vec![],
            Source::AppResources { .. } => self.open_app_resource(),
            Source::Kind { kind, .. } if is_argo_apps(kind) => self.open_app_resources_row(),
            Source::Helm { .. } => self.open_helm_history(),
            Source::Contexts => {
                let name = row.name.clone();
                self.switch_context(name)
            }
            Source::Kind { kind, .. } if kind.plural == "namespaces" && kind.group.is_empty() => {
                let ns = row.name.clone();
                self.namespace = Some(ns.clone());
                self.remember(&ns);
                let last = self.last_kind.clone();
                self.command(&last)
            }
            Source::Containers { namespace, pod, purpose } => {
                let containers = container_names(&view.table);
                let (namespace, pod, container) =
                    (namespace.clone(), pod.clone(), row.name.clone());
                match purpose {
                    ContainerUse::Logs | ContainerUse::List => {
                        self.open_logs(namespace, pod, Some(container), containers, false)
                    }
                    ContainerUse::PreviousLogs => {
                        self.open_logs(namespace, pod, Some(container), containers, true)
                    }
                    ContainerUse::Shell => {
                        let mut effects = self.pop_view();
                        effects.push(Effect::Shell { namespace, pod, container });
                        effects
                    }
                }
            }
            Source::Kind { kind, .. } if selects_pods(kind) => {
                let (kind, namespace, name) =
                    (kind.clone(), row.namespace.clone(), row.name.clone());
                self.open_pods_of(&kind, namespace, name)
            }
            Source::Kind { kind, .. } if kind.plural == "nodes" && kind.group.is_empty() => {
                let Some(pods) = self.registry.resolve("pods").cloned() else { return vec![] };
                let scope = Scope {
                    namespace: None,
                    labels: None,
                    fields: Some(format!("spec.nodeName={}", row.name)),
                };
                let about = format!("node/{}", row.name);
                self.push_scoped(pods, scope, Some(about))
            }
            Source::Kind { kind, .. } if is_pods(kind) => self.ask_containers(ContainerUse::List),
            Source::Kind { kind, .. }
                if kind.plural == "customresourcedefinitions"
                    && kind.group == "apiextensions.k8s.io" =>
            {
                let name = row.name.clone();
                match self.registry.resolve(&name).cloned() {
                    Some(objects) => self.push_kind(objects),
                    None => {
                        self.flash_warn(format!("{name} is not served (yet): try again shortly"));
                        vec![]
                    }
                }
            }
            Source::Kind { .. } => self.open_text(TextKind::Describe),
        }
    }

    /// `c`: the marked rows' names, one per line, or the selected row's.
    /// `h` on a workload: its revisions, newest first.
    fn open_history(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let (Some(kind), Some(row)) = (view.kind(), view.table.selected()) else { return vec![] };
        let object = ObjectRef {
            kind: kind.qualified(),
            namespace: row.namespace.clone(),
            name: row.name.clone(),
        };
        let id = self.next_id();
        let columns = ["REVISION", "AGE", "IMAGES", "PODS", "STATE"];
        self.stack.push(View::Table(TableView {
            source: Source::History { object: object.clone(), id, revisions: vec![] },
            table: Table::new(columns.map(String::from).to_vec()),
            stale: None,
            stale_since: None,
            loading: true,
            extras: Vec::new(),
            aux_watch: None,
        }));
        self.resize_viewports();
        vec![Effect::History { id, object }]
    }

    fn history_event(&mut self, id: Id, result: Result<Vec<model::feed::Revision>, String>) {
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) if matches!(&t.source, Source::History { id: i, .. } if *i == id) => {
                Some(t)
            }
            _ => None,
        }) else {
            return;
        };
        view.loading = false;
        let revisions = match result {
            Ok(revisions) => revisions,
            Err(e) => {
                self.flash_error(format!("history: {e}"));
                return;
            }
        };
        let namespace = view.namespace().map(String::from);
        let rows: Vec<Row> = revisions
            .iter()
            .map(|r| {
                let images = match r.images.as_slice() {
                    [] => "-".to_string(),
                    [one] => one.clone(),
                    [first, rest @ ..] => format!("{first} +{}", rest.len()),
                };
                let pods =
                    r.pods.map_or("-".to_string(), |(ready, want)| format!("{ready}/{want}"));
                let state = r.role.as_deref().unwrap_or(if r.current { "current" } else { "old" });
                let state = if r.current { format!("◆ {state}") } else { state.to_string() };
                let n = r.revision.to_string();
                let mut row = Row::new(
                    n.clone(),
                    namespace.clone(),
                    n.clone(),
                    vec![n, String::new(), images, pods, state],
                );
                row.created = r.created;
                row
            })
            .collect();
        view.table.clear();
        view.table.apply(rows, &[]);
        // Newest first: by revision, descending.
        view.table.sort_by(0);
        view.table.sort_by(0);
        view.table.top();
        if let Source::History { revisions: kept, .. } = &mut view.source {
            *kept = revisions;
        }
    }

    /// `c` in a history: the selected revision's images, one per line.
    fn copy_images(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Source::History { revisions, .. } = &view.source else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let Some(r) = revisions.iter().find(|r| r.revision.to_string() == row.name) else {
            return vec![];
        };
        let text = r.images.join("\n");
        self.flash_info(format!("Copied the images of revision {}", r.revision));
        vec![Effect::Copy(text)]
    }

    fn copy_names(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let marked: Vec<&str> = view.table.marked().map(|r| r.name.as_str()).collect();
        let names = if marked.is_empty() {
            match view.table.selected() {
                Some(row) => vec![row.name.as_str()],
                None => return vec![],
            }
        } else {
            marked
        };
        let text = names.join("\n");
        let message = match names.as_slice() {
            [one] => format!("Copied {one}"),
            many => format!("Copied {} names", many.len()),
        };
        self.flash_info(message);
        vec![Effect::Copy(text)]
    }

    // ----- logs -----

    /// `l`, `p` or `s` on a row of a pod's containers.
    fn container_key(&mut self, c: char) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Source::Containers { namespace, pod, .. } = &view.source else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let containers = container_names(&view.table);
        let (namespace, pod, container) = (namespace.clone(), pod.clone(), row.name.clone());
        match c {
            'l' => self.open_logs(namespace, pod, Some(container), containers, false),
            'p' => self.open_logs(namespace, pod, Some(container), containers, true),
            _ if self.readonly => {
                self.flash_warn(format!("{} is read-only: no shells", self.info.context));
                vec![]
            }
            _ => {
                let shell =
                    actions::Action::Shell { namespace: namespace.clone(), pod: pod.clone() };
                if let Some(effects) = self.guard_unasked(shell) {
                    return effects;
                }
                vec![Effect::Shell { namespace, pod, container }]
            }
        }
    }

    /// The pods a workload or service selects, scoped by its selector.
    /// `enter` on a workload or Service: finds what it selects, then opens
    /// those pods.
    pub(crate) fn open_pods_of(
        &mut self,
        kind: &KindInfo,
        namespace: Option<String>,
        name: String,
    ) -> Vec<Effect> {
        let about = format!("{}/{name}", kind.singular());
        let object = ObjectRef { kind: kind.qualified(), namespace: namespace.clone(), name };
        let id = self.next_id();
        self.pending_selector = Some((id, namespace, about));
        vec![Effect::Selector { id, object }]
    }

    fn selector_event(&mut self, id: Id, result: Result<Option<String>, String>) -> Vec<Effect> {
        let Some((pending, namespace, about)) = self.pending_selector.take() else { return vec![] };
        if pending != id {
            self.pending_selector = Some((pending, namespace, about));
            return vec![];
        }
        match result {
            Ok(Some(labels)) => {
                let Some(pods) = self.registry.resolve("pods").cloned() else { return vec![] };
                let scope = Scope { namespace, labels: Some(labels), fields: None };
                self.push_scoped(pods, scope, Some(about))
            }
            Ok(None) => {
                self.flash_warn(format!("{about} selects no pods"));
                vec![]
            }
            Err(e) => {
                self.flash_error(format!("{about}: {e}"));
                vec![]
            }
        }
    }

    /// `l` or `s` on a pod: find its containers first.
    fn ask_containers(&mut self, purpose: ContainerUse) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let (Some(kind), Some(row)) = (view.kind(), view.table.selected()) else { return vec![] };
        if purpose == ContainerUse::Logs && selects_pods(kind) {
            let object = ObjectRef {
                kind: kind.qualified(),
                namespace: row.namespace.clone(),
                name: row.name.clone(),
            };
            return self.ask_workload_logs(object);
        }
        if !is_pods(kind) {
            return vec![];
        }
        let namespace = row.namespace.clone().unwrap_or_default();
        let pod = row.name.clone();
        self.ask_containers_of(namespace, pod, purpose)
    }

    /// Asks for a pod's containers, then does `purpose` with them.
    pub(crate) fn ask_containers_of(
        &mut self,
        namespace: String,
        pod: String,
        purpose: ContainerUse,
    ) -> Vec<Effect> {
        let id = self.next_id();
        self.pending_containers = Some((id, namespace.clone(), pod.clone(), purpose));
        vec![Effect::Containers { id, namespace, pod }]
    }

    /// `s`: a shell for pods, scaling for the rest.
    fn shell_or_scale(&mut self) -> Vec<Effect> {
        let pods = self.top_table().and_then(|t| t.kind()).is_some_and(is_pods);
        if !pods {
            return self.ask_scale();
        }
        if self.readonly {
            self.flash_warn(format!("{} is read-only: no shells", self.info.context));
            return vec![];
        }
        let Some(row) = self.top_table().and_then(|t| t.table.selected()) else { return vec![] };
        let (namespace, pod) = (row.namespace.clone().unwrap_or_default(), row.name.clone());
        if let Some(effects) = self.guard_unasked(actions::Action::Shell { namespace, pod }) {
            return effects;
        }
        self.ask_containers(ContainerUse::Shell)
    }

    fn containers_event(&mut self, id: Id, result: Result<Vec<String>, String>) -> Vec<Effect> {
        let Some((pending, namespace, pod, purpose)) = self.pending_containers.take() else {
            return vec![];
        };
        if pending != id {
            self.pending_containers = Some((pending, namespace, pod, purpose));
            return vec![];
        }
        match result {
            Err(e) => {
                self.flash_error(format!("containers of {pod}: {e}"));
                vec![]
            }
            Ok(containers) if containers.is_empty() => {
                self.flash_error(format!("{pod} has no containers"));
                vec![]
            }
            Ok(mut containers) if containers.len() == 1 => {
                let container = containers.remove(0);
                let containers = vec![container.clone()];
                match purpose {
                    ContainerUse::Logs => {
                        self.open_logs(namespace, pod, Some(container), containers, false)
                    }
                    ContainerUse::PreviousLogs => {
                        self.open_logs(namespace, pod, Some(container), containers, true)
                    }
                    ContainerUse::Shell => vec![Effect::Shell { namespace, pod, container }],
                    ContainerUse::List => {
                        self.push_container_picker(namespace, pod, vec![container], purpose);
                        vec![]
                    }
                }
            }
            // `l` on a pod with several: all of them in one view.
            Ok(containers) if purpose == ContainerUse::Logs => {
                self.open_logs(namespace, pod, None, containers, false)
            }
            Ok(containers) => {
                self.push_container_picker(namespace, pod, containers, purpose);
                vec![]
            }
        }
    }

    fn push_container_picker(
        &mut self,
        namespace: String,
        pod: String,
        containers: Vec<String>,
        purpose: ContainerUse,
    ) {
        let mut table = Table::new(vec!["NAME".to_string()]);
        let rows =
            containers.into_iter().map(|c| Row::new(c.clone(), None, c.clone(), vec![c])).collect();
        table.apply(rows, &[]);
        let source = Source::Containers { namespace, pod, purpose };
        self.stack.push(View::Table(TableView {
            source,
            table,
            stale: None,
            stale_since: None,
            extras: Vec::new(),
            aux_watch: None,
            loading: false,
        }));
        self.resize_viewports();
    }

    /// Logs of a pod's `container` (all of them with `None`), from Xray.
    pub(crate) fn open_logs_of(
        &mut self,
        namespace: String,
        pod: String,
        container: Option<String>,
        containers: Vec<String>,
    ) -> Vec<Effect> {
        self.open_logs(namespace, pod, container, containers, false)
    }

    /// Opens logs of `container`, or of every container when `None`.
    fn open_logs(
        &mut self,
        namespace: String,
        pod: String,
        container: Option<String>,
        containers: Vec<String>,
        previous: bool,
    ) -> Vec<Effect> {
        let mut view = LogView {
            all: container.is_none(),
            container: container.unwrap_or_default(),
            several: containers.len() > 1,
            previous,
            containers,
            ..LogView::new(namespace, pod)
        };
        let ids = (0..view.streams_needed()).map(|_| self.next_id()).collect();
        let effects = view.start(ids);
        self.stack.push(View::Logs(view));
        effects
    }

    /// Restarts the log view on top with fresh stream ids.
    fn restart_logs(&mut self) -> Vec<Effect> {
        let Some(View::Logs(view)) = self.stack.last_mut() else { return vec![] };
        if view.workload.is_some() {
            return view.restart_workload(&mut self.next_id);
        }
        let n = view.streams_needed();
        let ids = (0..n).map(|_| self.next_id()).collect();
        let Some(View::Logs(view)) = self.stack.last_mut() else { return vec![] };
        view.restart(ids)
    }

    fn logs_key(&mut self, key: Key) -> Vec<Effect> {
        let rows = layout::body_inner_rows(self.height, self.chrome(), false) as usize;
        let Some(View::Logs(view)) = self.stack.last_mut() else { return vec![] };
        let last_top = view.buffer.visible_len().saturating_sub(rows);
        let scroll = |v: &mut LogView, delta: isize| {
            let from = if v.follow { last_top } else { v.scroll };
            v.follow = false;
            v.scroll = (from as isize + delta).clamp(0, last_top as isize) as usize;
        };
        match (key.code, key.ctrl) {
            (Code::Up, _) | (Code::Char('k'), false) => scroll(view, -1),
            (Code::Down, _) | (Code::Char('j'), false) => scroll(view, 1),
            (Code::PageUp, _) | (Code::Char('b'), true) => scroll(view, -(rows as isize)),
            (Code::PageDown, _) | (Code::Char('f'), true) => scroll(view, rows as isize),
            (Code::Home, _) | (Code::Char('g'), false) => {
                view.follow = false;
                view.scroll = 0;
            }
            (Code::End, _) | (Code::Char('G'), false) => view.follow = true,
            (Code::Char('f'), false) => {
                view.follow = !view.follow;
                view.scroll = last_top;
            }
            (Code::Char('w'), false) => view.wrap = !view.wrap,
            (Code::Char('J'), false) => view.json = !view.json,
            (Code::Char('!'), false) => {
                let on = !view.buffer.errors_only();
                view.buffer.set_errors_only(on);
                view.scroll = 0;
            }
            (Code::Esc, _) if !view.buffer.filter_text().is_empty() => {
                view.buffer.set_filter("");
            }
            (Code::Esc, _) if view.buffer.errors_only() => view.buffer.set_errors_only(false),
            (Code::Char('t'), false) => view.timestamps = !view.timestamps,
            // The pods of a workload each have a previous run of their own.
            (Code::Char('p'), false) if view.workload.is_none() => {
                view.previous = !view.previous;
                return self.restart_logs();
            }
            (Code::Char(c @ '0'..='5'), false) => {
                let since =
                    c.to_digit(10).and_then(|d| d.checked_sub(1)).map(|i| LOG_WINDOWS[i as usize]);
                if since == view.since {
                    return vec![];
                }
                view.since = since;
                return self.restart_logs();
            }
            (Code::Char('c'), false) if view.workload.is_some() => view.next_only(),
            // All, then each container in turn, then all again.
            (Code::Char('c'), false) if view.containers.len() > 1 => {
                let next = if view.all {
                    Some(0)
                } else {
                    view.containers.iter().position(|c| *c == view.container).map(|i| i + 1)
                };
                match next.filter(|&i| i < view.containers.len()) {
                    Some(i) => {
                        view.all = false;
                        view.container = view.containers[i].clone();
                    }
                    None => {
                        view.all = true;
                        view.container.clear();
                    }
                }
                return self.restart_logs();
            }
            (Code::Char('F'), false) => self.toggle_fullscreen(),
            (Code::Esc, _) if self.fullscreen => self.toggle_fullscreen(),
            (Code::Esc, _) => return self.pop(),
            _ => {}
        }
        vec![]
    }

    fn log_event(&mut self, id: Id, event: LogEvent) {
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Logs(l) if l.id == id || l.source_of(id).is_some() => Some(l),
            _ => None,
        }) else {
            return;
        };
        let source = view.source_of(id).map(String::from);
        match event {
            LogEvent::Lines(lines) => {
                let dropped = view.buffer.shown_dropped();
                for line in &lines {
                    view.buffer.push_from(source.as_deref(), line);
                }
                // Each container's first lines go in time order with the rest.
                if view.all && !view.loaded.contains(&id) {
                    view.loaded.push(id);
                    view.buffer.sort_by_time();
                }
                // A paused view stays on the same lines as old ones drop.
                view.scroll = view.scroll.saturating_sub(view.buffer.shown_dropped() - dropped);
                view.stale = None;
            }
            LogEvent::Stale(reason) => view.stale = Some(reason),
            LogEvent::Ended if view.all => {
                if !view.finished.contains(&id) {
                    view.finished.push(id);
                }
                view.ended = view.finished.len() == view.streams.len();
            }
            LogEvent::Ended => view.ended = true,
            LogEvent::Note(text) => {
                match &source {
                    Some(container) => view.buffer.push_note(&format!("{container}: {text}")),
                    None => view.buffer.push_note(&text),
                }
                view.stale = None;
            }
        }
    }

    /// `0` is all namespaces, `1`–`9` the favourites.
    fn namespace_key(&mut self, c: char) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else {
            return vec![];
        };
        let Source::Kind { kind, scope, about, .. } = &view.source else { return vec![] };
        if !kind.namespaced {
            return vec![];
        }
        let (kind, mut scope, about) = (kind.clone(), scope.clone(), about.clone());
        let ns = match c.to_digit(10).unwrap_or(0) as usize {
            0 => None,
            n => match self.favourites.get(n - 1) {
                Some(ns) => Some(ns.clone()),
                None => return vec![],
            },
        };
        if let Some(ns) = &ns {
            self.remember(ns);
        }
        self.namespace = ns.clone();
        scope.namespace = ns;
        let mut effects = self.pop_view();
        effects.extend(self.push_scoped(kind, scope, about));
        effects
    }

    fn open_text(&mut self, kind: TextKind) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else {
            return vec![];
        };
        let (Some(k), Some(row)) = (view.kind(), view.table.selected()) else {
            return vec![];
        };
        if kind == TextKind::Explain && k.plural == "events" {
            return vec![];
        }
        let object = ObjectRef {
            kind: k.qualified(),
            namespace: row.namespace.clone(),
            name: row.name.clone(),
        };
        self.push_text(kind, object)
    }

    fn push_text(&mut self, kind: TextKind, object: ObjectRef) -> Vec<Effect> {
        let id = self.next_id();
        self.stack.push(View::Text(TextView {
            id,
            kind,
            object: Some(object.clone()),
            lines: vec![],
            scroll: 0,
            loading: true,
            error: None,
            decoded: false,
            filter: String::new(),
            shown: None,
            helm: None,
            app: None,
            rows: Default::default(),
        }));
        match kind {
            TextKind::Describe => vec![Effect::Describe { id, object, decode: false }],
            TextKind::Yaml => vec![Effect::Yaml { id, object, decode: false }],
            TextKind::Explain => vec![Effect::Explain { id, object }],
            // Opened by `open_helm_doc`, never for an object.
            TextKind::Help
            | TextKind::Helm
            | TextKind::Config
            | TextKind::WhatsNew
            | TextKind::Drift => vec![],
        }
    }

    /// The help section for what is on screen.
    fn help_first(&self) -> HelpFirst {
        match self.stack.last() {
            Some(View::Logs(_)) => HelpFirst::Logs,
            Some(View::Text(_)) => HelpFirst::Documents,
            _ => HelpFirst::Tables,
        }
    }

    fn push_help(&mut self) {
        if matches!(self.stack.last(), Some(View::Text(t)) if t.kind == TextKind::Help) {
            return;
        }
        // What the view offers right now, in full: a header may be too narrow.
        let here = self.crumbs().pop().unwrap_or_default();
        let mut lines = vec![format!("Here ({here})")];
        lines.extend(self.view_hints().iter().map(|(k, l)| format!("  {k:<14} {l}")));
        lines.extend(self.digit_hints().iter().map(|(k, l)| format!("  {k:<14} {l}")));
        lines.push(String::new());
        lines.extend(help_lines(self.help_first()));
        let id = self.next_id();
        self.stack.push(View::Text(TextView {
            id,
            kind: TextKind::Help,
            object: None,
            lines,
            scroll: 0,
            loading: false,
            error: None,
            decoded: false,
            filter: String::new(),
            shown: None,
            helm: None,
            app: None,
            rows: Default::default(),
        }));
    }

    /// Esc: back to the previous view; from the first, to what the last `:`
    /// command replaced.
    fn pop(&mut self) -> Vec<Effect> {
        if self.stack.len() <= 1 {
            return self.go_back();
        }
        self.pop_view()
    }

    /// A health check came back. A failure marks every table as
    /// reconnecting; the first success after one restarts every watch, as
    /// a connection that lived through the outage may be dead.
    fn pong(&mut self, result: Result<(), String>) -> Vec<Effect> {
        let now = self.now;
        match result {
            Err(e) => {
                for view in &mut self.stack {
                    if let View::Table(t) = view
                        && t.watch_id().is_some()
                        && t.stale.is_none()
                    {
                        t.stale = Some(format!("{NOT_ANSWERING}: {e}"));
                        t.stale_since = Some(now);
                    }
                }
                vec![]
            }
            Ok(()) => {
                let lost = self.stack.iter().any(|v| {
                    matches!(v, View::Table(t) if t.stale.as_deref().is_some_and(|r| r.starts_with(NOT_ANSWERING)))
                });
                if !lost {
                    return vec![];
                }
                self.watch_again()
            }
        }
    }

    /// Every watch behind the views from the start, with new ids.
    fn watch_again(&mut self) -> Vec<Effect> {
        let mut effects = self.follow_again();
        effects.extend(self.watch_crds_again());
        effects.extend(self.watch_namespaces_again());
        for view in &mut self.stack {
            if let View::Table(t) = view {
                effects.extend(t.watch_again(&mut self.next_id));
            }
        }
        effects
    }

    /// The same context at another address: the views stay and are filled
    /// from there.
    fn moved(&mut self, server: &str) -> Vec<Effect> {
        // Asked of the cluster that was there.
        let dropped = self.drop_questions();
        let mut effects = self.watch_again();
        for view in &mut self.stack {
            match view {
                View::Pulses(p) => {
                    let tiles = p.tiles.iter_mut().map(|t| &mut t.view);
                    for t in tiles.chain([&mut p.warnings]) {
                        effects.extend(t.watch_again(&mut self.next_id));
                    }
                }
                View::Logs(l) if l.workload.is_some() => {
                    effects.extend(l.restart_workload(&mut self.next_id));
                    effects
                        .extend(l.workload.as_ref().map(|w| w.ask_again()).into_iter().flatten());
                }
                View::Logs(l) => {
                    let first = self.next_id + 1;
                    self.next_id += l.streams_needed() as Id;
                    effects.extend(l.restart((first..=self.next_id).collect()));
                }
                _ => {}
            }
        }
        // The nodes tables' pods are counted by a watch of their own.
        let nodes: Vec<(Id, Id)> = (self.stack.iter())
            .filter_map(|v| match v {
                View::Table(t) => t.watch_id().zip(t.aux_watch),
                _ => None,
            })
            .collect();
        for (watch, aux) in nodes {
            self.node_pods.remove(&aux);
            effects.push(Effect::Stop(aux));
            effects.extend(self.watch_node_pods(watch));
        }
        // They lead to pods of the cluster that was there.
        effects.extend(self.forwards.drain(..).map(|f| Effect::Stop(f.id)));
        self.refresh_forwards();
        let context = self.context_label(&self.info.context);
        let reconnected = format!("reconnected to {context} ({server})");
        if dropped {
            self.flash_warn(format!("ask again: another cluster, {reconnected}"));
        } else {
            self.flash_info(format!("✓ kubeconfig changed: {reconnected}"));
        }
        effects.extend([Effect::Info, Effect::Discover, Effect::Usage]);
        effects
    }

    /// Every watch on screen has lost the server (not just been refused).
    pub fn unreachable(&self) -> bool {
        let mut tables = self.stack.iter().filter_map(|v| match v {
            View::Table(t) if t.watch_id().is_some() => Some(t),
            _ => None,
        });
        let first = tables.next();
        first.is_some_and(|t| t.stale.is_some() && !t.forbidden())
            && tables.all(|t| t.stale.is_some() && !t.forbidden())
    }

    /// Which rows around the body are drawn now.
    pub fn chrome(&self) -> layout::Chrome {
        let fullscreen_view = match self.stack.last() {
            Some(View::Text(_) | View::Logs(_)) => true,
            Some(View::Table(t)) => fullscreen_kind(&t.source),
            _ => false,
        };
        if self.fullscreen && fullscreen_view {
            layout::Chrome::FULLSCREEN
        } else if self.compact {
            layout::Chrome::COMPACT
        } else {
            layout::Chrome::FULL
        }
    }

    /// `F`: the view alone, and back.
    fn toggle_fullscreen(&mut self) {
        self.fullscreen = !self.fullscreen;
        self.resize_viewports();
    }

    fn pop_view(&mut self) -> Vec<Effect> {
        self.fullscreen = false;
        let Some(view) = self.stack.pop() else { return vec![] };
        let mut effects = self.unfollow(&view);
        let watches = match view {
            View::Table(t) => {
                if let Some(aux) = t.aux_watch {
                    self.node_pods.remove(&aux);
                }
                t.watch_id().into_iter().chain(t.aux_watch).collect()
            }
            View::Logs(l) => l.ids(),
            View::Pulses(p) => p.watch_ids(),
            _ => vec![],
        };
        effects.extend(watches.into_iter().map(Effect::Stop));
        effects
    }

    fn clear_stack(&mut self) -> Vec<Effect> {
        let mut effects = Vec::new();
        while !self.stack.is_empty() {
            effects.extend(self.pop_view());
        }
        effects
    }

    // ----- cluster events -----

    fn watch_event(&mut self, id: Id, event: WatchEvent) -> Vec<Effect> {
        if self.node_pods_event(id, &event)
            || self.follow_event(id, &event)
            || self.crds_event(id, &event)
            || self.namespaces_event(id, &event)
        {
            return vec![];
        }
        let event = match self.pulse_event(id, event) {
            Ok(event) => event,
            Err(effects) => return effects,
        };
        let now = self.now;
        if !matches!(event, WatchEvent::Stale(_)) {
            // Rows again: the watch is back.
            if let Some(view) = self.stack.iter_mut().find_map(|v| match v {
                View::Table(t) if t.watch_id() == Some(id) => Some(t),
                _ => None,
            }) {
                view.stale_since = None;
            }
        }
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) if t.watch_id() == Some(id) => Some(t),
            View::Pulses(p) => p.tables_mut().find(|t| t.watch_id() == Some(id)),
            _ => None,
        }) else {
            return vec![];
        };
        match event {
            WatchEvent::Columns(mut columns) => {
                columns.extend(view.extras.iter().map(|e| e.column.to_string()));
                view.table.set_columns(columns);
            }
            WatchEvent::Replace(rows) => {
                let first = view.loading;
                view.table.clear();
                let rows = view.with_extras(rows);
                view.table.apply(rows, &[]);
                view.loading = false;
                view.stale = None;
                // Ask metrics-server as soon as the first list is in.
                if first {
                    return metrics_effect(view).into_iter().collect();
                }
            }
            WatchEvent::Changes { upserts, deletes } => {
                let upserts = view.with_extras(upserts);
                view.table.apply(upserts, &deletes);
                view.stale = None;
            }
            WatchEvent::Stale(reason) => {
                view.stale_since.get_or_insert(now);
                view.stale = Some(reason);
            }
        }
        vec![]
    }

    /// New metrics: the table gains CPU and MEM once, and every row's cells
    /// are filled; the next watch batches keep them filled.
    fn metrics_event(&mut self, id: Id, metrics: Option<Vec<Metric>>) {
        let Some(metrics) = metrics else { return };
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) if t.watch_id() == Some(id) => Some(t),
            _ => None,
        }) else {
            return;
        };
        let mut cpu = HashMap::new();
        let mut mem = HashMap::new();
        for m in metrics {
            let key = (m.namespace, m.name);
            cpu.insert(key.clone(), format!("{}m", m.cpu_millis));
            mem.insert(key, format!("{}Mi", (m.mem_bytes as f64 / 1048576.0).round() as u64));
        }
        view.set_extra("CPU", cpu, "");
        view.set_extra("MEM", mem, "");
    }

    fn text_event(&mut self, id: Id, result: Result<String, String>) {
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Text(t) if t.id == id => Some(t),
            _ => None,
        }) else {
            return;
        };
        view.loading = false;
        match result {
            Ok(text) => {
                view.replace_lines(text.lines().map(String::from).collect());
                view.error = None;
            }
            Err(e) => view.error = Some(e),
        }
    }

    // ----- helpers -----

    /// Why connecting failed, kept on screen until the next attempt.
    fn connect_failed(&mut self, why: String) {
        self.flash = Some(Flash {
            text: format!("can't connect to {}: {why}", self.context_label(&self.info.context)),
            level: Level::Error,
            expires: self.ticks + RETRY_TICKS + 2,
        });
    }

    /// The skin the config gives the current context.
    fn configured_skin(&self) -> String {
        let skin = self.context_skins.get(&self.info.context);
        skin.unwrap_or(&self.default_skin).clone()
    }

    /// The skin drawn now.
    pub fn skin(&self) -> &str {
        &self.skin
    }

    /// `:skin` names the skins; `:skin <name>` draws with one until the next
    /// context switch.
    fn skin_command(&mut self, name: Option<&str>) {
        const SKINS: [&str; 4] = ["classic", "dark", "light", "high-contrast"];
        match name {
            None => self.flash_info(format!("skins: {} (now {})", SKINS.join(", "), self.skin)),
            Some(name) if SKINS.contains(&name) => {
                self.skin = name.to_string();
                self.flash_info(format!("Skin {name}"));
            }
            Some(name) => self.flash_error(format!("no skin named {name:?}: {}", SKINS.join(", "))),
        }
    }

    /// What a context is shown as: its alias, a short name, or the name.
    pub fn context_label(&self, name: &str) -> String {
        self.context_labels.get(name).cloned().unwrap_or_else(|| name.to_string())
    }

    fn next_id(&mut self) -> Id {
        self.next_id += 1;
        self.next_id
    }

    /// Connects to `name`, unless it is the one connected already.
    fn switch_context(&mut self, name: String) -> Vec<Effect> {
        if name == self.info.context && self.connected {
            return vec![];
        }
        self.info = ClusterInfo { context: name.clone(), ..ClusterInfo::default() };
        (self.usage, self.usage_known) = (None, false);
        self.use_context_namespace(&name);
        let next = self.next_id();
        self.counts.clear(next);
        // Another cluster: nothing here to come back to.
        self.trail.clear();
        self.crds = Default::default();
        self.namespaces = Default::default();
        let mut effects = self.clear_stack();
        effects.push(Effect::SwitchContext(name));
        effects
    }

    /// On switching to `context`: its namespace from the config, else the
    /// one remembered for it; its recent namespaces come along.
    fn use_context_namespace(&mut self, context: &str) {
        let remembered = self.remembered.get(context).cloned();
        if let Some(r) = &remembered {
            self.favourites = r.favourites.clone();
        }
        if let Some(ns) = self.context_namespaces.get(context).cloned() {
            self.namespace = Some(ns.clone());
            self.remember(&ns);
        } else if let Some(r) = remembered {
            self.namespace = r.namespace;
        }
    }

    /// Gives `ns` the first number key, if the cluster has it.
    fn remember(&mut self, ns: &str) {
        if self.lacks_namespace(ns) {
            return;
        }
        self.favourites.retain(|f| f != ns);
        self.favourites.insert(0, ns.to_string());
        self.favourites.truncate(MAX_FAVOURITES);
    }

    fn resize_viewports(&mut self) {
        let rows = layout::table_rows(self.height, self.chrome(), self.prompt.is_some());
        for view in &mut self.stack {
            if let View::Table(t) = view {
                t.table.set_viewport(rows);
            }
        }
        self.pulse_viewports();
    }

    fn flash_info(&mut self, text: String) {
        self.flash = Some(Flash { text, level: Level::Info, expires: self.ticks + FLASH_TICKS });
    }

    fn flash_warn(&mut self, text: String) {
        self.flash = Some(Flash { text, level: Level::Warn, expires: self.ticks + FLASH_TICKS });
    }

    fn flash_error(&mut self, text: String) {
        self.flash = Some(Flash { text, level: Level::Error, expires: self.ticks + FLASH_TICKS });
    }
}

/// `-l app=web` in the filter prompt: the selector, or `None` to clear it
/// (`-l` alone). Not a label filter: `None` outside.
fn label_selector(input: &str) -> Option<Option<String>> {
    let rest = input.trim().strip_prefix("-l")?;
    if !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    let rest = rest.trim();
    Some((!rest.is_empty()).then(|| rest.to_string()))
}

/// kpilot's sort keys: name, age, status, namespace, CPU, memory.
fn sort_column(columns: &[String], key: char) -> Option<usize> {
    let names: &[&str] = match key {
        'N' => &["NAME"],
        'A' => &["AGE", "LAST SEEN"],
        'S' => &["STATUS", "PHASE", "READY"],
        'P' => &["NAMESPACE"],
        'C' => &["CPU", "CPU(CORES)"],
        'M' => &["MEM", "MEMORY", "MEMORY(BYTES)"],
        _ => return None,
    };
    names.iter().find_map(|n| columns.iter().position(|c| c.eq_ignore_ascii_case(n)))
}

/// Kinds whose `enter` lists the pods they select.
/// `h` opens an app's history: in the Applications table, or on a child
/// app among an app's resources.
fn app_history_here(view: &TableView) -> bool {
    match &view.source {
        Source::Kind { kind, .. } => is_argo_apps(kind),
        Source::AppResources { .. } => view
            .table
            .selected()
            .is_some_and(|r| r.cells.first().is_some_and(|k| k == "Application")),
        _ => false,
    }
}

fn is_argo_apps(kind: &KindInfo) -> bool {
    kind.group == "argoproj.io" && kind.plural == "applications"
}

fn selects_pods(kind: &KindInfo) -> bool {
    match kind.group.as_str() {
        "apps" => matches!(
            kind.plural.as_str(),
            "deployments" | "statefulsets" | "daemonsets" | "replicasets"
        ),
        "batch" => kind.plural == "jobs",
        "" => kind.plural == "services",
        "argoproj.io" => kind.plural == "rollouts",
        _ => false,
    }
}

/// What a `:` command says after the kind, in any order: a namespace (`all`
/// or `-A` for every one), `/filter`, and a label selector.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct CommandArgs {
    /// `Some(None)` for all namespaces; `None` to keep the current one.
    namespace: Option<Option<String>>,
    filter: Option<String>,
    labels: Option<String>,
}

fn parse_args(words: &[&str]) -> CommandArgs {
    let mut args = CommandArgs::default();
    // Label requirements: `a=b`, `a!=b`, `!a`, `a in (x,y)`, `a notin (x,y)`.
    let mut requirements: Vec<String> = Vec::new();
    let mut i = 0;
    while i < words.len() {
        let word = words[i];
        if let Some(filter) = word.strip_prefix('/') {
            args.filter = Some(filter.to_string());
        } else if matches!(words.get(i + 1), Some(&("in" | "notin"))) {
            let set = words.get(i + 2).copied().unwrap_or("()");
            requirements.push(format!("{word} {} {set}", words[i + 1]));
            i += 2;
        } else if word.contains('=') || word.starts_with('!') {
            requirements.push(word.to_string());
        } else if args.namespace.is_none() {
            args.namespace =
                Some(if matches!(word, "-A" | "all") { None } else { Some(word.to_string()) });
        }
        i += 1;
    }
    if !requirements.is_empty() {
        args.labels = Some(requirements.join(","));
    }
    args
}

/// The metrics request for a pods or nodes table.
fn metrics_effect(view: &TableView) -> Option<Effect> {
    let of = view.metrics_of()?;
    let Source::Kind { scope, watch, .. } = &view.source else { return None };
    Some(Effect::Metrics { id: *watch, of, namespace: scope.namespace.clone() })
}

/// Tables that `F` makes fullscreen: events.
fn fullscreen_kind(source: &Source) -> bool {
    matches!(source, Source::Kind { kind, .. } if kind.plural == "events")
}

/// The containers listed in a pod's containers table, by name.
fn container_names(table: &Table) -> Vec<String> {
    let mut names: Vec<String> = table.rows().map(|r| r.name.clone()).collect();
    names.sort();
    names
}

fn view_has_history(source: &Source) -> bool {
    matches!(source, Source::Kind { kind, .. }
        if (kind.group == "apps" && matches!(kind.plural.as_str(), "deployments" | "statefulsets" | "daemonsets"))
            || (kind.group == "argoproj.io" && kind.plural == "rollouts"))
}

fn view_is_pvcs(source: &Source) -> bool {
    matches!(source, Source::Kind { kind, .. } if kind.plural == "persistentvolumeclaims" && kind.group.is_empty())
}

fn view_is_deployments(source: &Source) -> bool {
    matches!(source, Source::Kind { kind, .. } if kind.plural == "deployments" && kind.group == "apps")
}

/// The Argo operation a key asks for here: `r` `R` `s` `t` on apps, `p`
/// `ctrl-p` `a` `r` on Rollouts, in their table or among an app's resources
/// (where `r` on any other row refreshes the list).
fn argo_op_for(view: &TableView, c: char, ctrl: bool) -> Option<model::feed::ArgoOp> {
    use model::feed::ArgoOp;
    match &view.source {
        Source::Kind { kind, .. } if is_argo_apps(kind) => match (c, ctrl) {
            ('r', false) => Some(ArgoOp::Refresh),
            ('R', false) => Some(ArgoOp::HardRefresh),
            ('s', false) => Some(ArgoOp::Sync),
            ('t', false) => Some(ArgoOp::Terminate),
            _ => None,
        },
        _ if on_rollout(view) => match (c, ctrl) {
            ('p', false) => Some(ArgoOp::Promote),
            ('p', true) => Some(ArgoOp::FullPromote),
            ('a', false) => Some(ArgoOp::Abort),
            ('r', false) => Some(ArgoOp::Retry),
            _ => None,
        },
        _ => None,
    }
}

/// What `argo_op_for` does on a Rollout.
const ROLLOUT_KEYS: [(&str, &str); 4] =
    [("p", "Promote"), ("ctrl-p", "Full promote"), ("a", "Abort"), ("r", "Retry")];

/// The cursor is on a Rollout: any row of their table, or one among an
/// app's resources.
fn on_rollout(view: &TableView) -> bool {
    match &view.source {
        Source::Kind { kind, .. } => kind.group == "argoproj.io" && kind.plural == "rollouts",
        Source::AppResources { .. } => {
            view.table.selected().is_some_and(|r| r.cells.first().is_some_and(|k| k == "Rollout"))
        }
        _ => false,
    }
}

fn view_is_cronjobs(source: &Source) -> bool {
    matches!(source, Source::Kind { kind, .. } if kind.plural == "cronjobs" && kind.group == "batch")
}

fn view_is_nodes(source: &Source) -> bool {
    matches!(source, Source::Kind { kind, .. } if kind.plural == "nodes" && kind.group.is_empty())
}

fn view_is_services(source: &Source) -> bool {
    matches!(source, Source::Kind { kind, .. } if kind.plural == "services" && kind.group.is_empty())
}

fn view_is_pods(source: &Source) -> bool {
    matches!(source, Source::Kind { kind, .. } if is_pods(kind))
}

/// One port-forward: localhost:`local` to `remote` on the pod.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Forward {
    pub id: Id,
    pub namespace: String,
    /// The pod, or the service when `service`.
    pub pod: String,
    pub service: bool,
    pub local: u16,
    pub remote: u16,
}

/// What `enter` opens on a row of the kind.
fn opens(kind: &KindInfo) -> &'static str {
    match kind.plural.as_str() {
        _ if is_pods(kind) => "containers",
        _ if is_argo_apps(kind) => "resources",
        _ if selects_pods(kind) => "pods",
        "nodes" if kind.group.is_empty() => "pods",
        "namespaces" if kind.group.is_empty() => "use",
        "customresourcedefinitions" => "objects",
        _ => "describe",
    }
}

/// The texts that are views of one object, with keys between them.
fn has_siblings(kind: TextKind) -> bool {
    matches!(kind, TextKind::Describe | TextKind::Yaml | TextKind::Explain)
}

fn is_pods(kind: &KindInfo) -> bool {
    kind.plural == "pods" && kind.group.is_empty()
}

/// Which help section a view's keys are in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HelpFirst {
    Tables,
    Documents,
    Logs,
}

const HELP: [(&str, HelpFirst, &[&str]); 3] = [
    (
        "Tables",
        HelpFirst::Tables,
        &[
            "  enter          open: a workload's pods, a pod's containers, a node's pods",
            "  d  y           describe, YAML",
            "  l              logs of a pod, or of all the pods of a workload or service",
            "  p              previous logs of a pod",
            "  s              shell into a pod's container; elsewhere scale",
            "  E              events about the object",
            "  X              explain: what is wrong with it, worst first (r refreshes)",
            "  e              edit in $KUBE_EDITOR, $EDITOR or vi (a refusal reopens it)",
            "  J              jump to the owner (pod to replica set to deployment)",
            "  shift-f        port-forward a pod or service; :pf lists, ctrl-d stops",
            "  /<regex>       filter;  /!x  hides matches;  /-f x  fuzzy names",
            "  /-l app=web    label selector, sent to the server (esc clears it)",
            "  ctrl-z         faults only",
            "  N A S P C M    sort by name, age, status, namespace, CPU, memory",
            "  ← →            scroll columns sideways",
            "  space          mark",
            "  ctrl-space     mark from the last mark to here",
            "  ctrl-\\         clear the marks",
            "  c              copy the name (or the marked names)",
            "  ctrl-d         delete the marked rows, or this one (asks first)",
            "  ctrl-k         kill pods: delete with no grace period (asks first)",
            "  r              rollout restart (deployments, stateful and daemon sets)",
            "  u  r           on a node: cordon or uncordon; drain",
            "  t              on a cronjob: run it now (asks first)",
            "  ctrl-l         on a deployment: roll back to the revision before",
            "                 on a Helm release's revision: roll back to it (runs helm)",
            "  h              on a deployment, statefulset, daemonset, rollout: its revisions",
            "  x              xray: how the object relates, as a tree (:xray <kind> [ns|all])",
            "  h              on an Argo CD app: what it deployed; c, C copy compare, commit links",
            "  D              on an app's resource: what changed outside git (also :diff)",
            "  r R s t        on an Argo CD app: refresh, hard refresh, sync, terminate the sync",
            "  p ctrl-p a r   on an Argo Rollout: promote, full promote, abort, retry",
            "                 (also among an app's resources, where r refreshes other rows)",
            "  :can-i         what you may do with the kind on top; :can-i delete pods [ns|all]",
            "  :config        the settings in effect and where each comes from (e edits)",
            "  :skin [name]   switch the colours: classic, dark, light, high-contrast",
            "  :whatsnew      what changed in each version",
            "  :helm [ns|-A]  Helm releases; enter: revisions; m n v: manifest, notes, values",
            "                 D compares a revision with the one before, or two marked ones",
            "  b              on a pvc: browse it read-only in a helper pod",
            "  0-9            namespace: all, the recent ones",
        ],
    ),
    (
        "Documents (describe, YAML, help)",
        HelpFirst::Documents,
        &[
            "  /text          keep the lines with it; esc clears",
            "  c              copy the text",
            "  x              on a secret: show the values (asks first), or mask them",
        ],
    ),
    (
        "Logs",
        HelpFirst::Logs,
        &[
            "  f              follow, pause",
            "  w  t           wrap, timestamps",
            "  /text  !       keep matching lines; only warnings and errors",
            "  1-5  0         the last 1m, 5m, 15m, 1h, 6h; the tail again",
            "  J              JSON lines as LEVEL message key=value",
            "  p              previous run",
            "  c              all containers, then each in turn; in a workload's logs:",
            "                 all, each role of a Rollout's pods, then each pod",
        ],
    ),
];

const HELP_GLOBAL: &[&str] = &[
    "  ↑ ↓ j k        move",
    "  g G            first, last (home, end)",
    "  pgup pgdn      page",
    "  esc            back, clear filter",
    "  :<kind> [ns]   browse a kind: pods, deploy, svc, CRDs; add /filter, labels",
    "  :ctx [name]    contexts, or switch to one; ctrl-d there deletes one",
    "  :ns  :pulses   namespaces; the cluster at a glance",
    "  :pf            port-forwards",
    "  [ ]            back, forward through the commands typed",
    "  -              the view before, and back again",
    "  F              describe, YAML, logs, events alone; esc or F again",
    "  ctrl-e         compact: no header, in every view",
    "  ?              this help;  /  searches it",
    "  q  ctrl-c      quit",
];

/// The help, the section for `first` on top.
fn help_lines(first: HelpFirst) -> Vec<String> {
    let mut lines = Vec::new();
    let mut section = |title: &str, keys: &[&str]| {
        if !lines.is_empty() {
            lines.push(String::new());
        }
        lines.push(title.to_string());
        lines.extend(keys.iter().map(|k| k.to_string()));
    };
    for (title, _, keys) in HELP.iter().filter(|(_, w, _)| *w == first) {
        section(title, keys);
    }
    section("Global", HELP_GLOBAL);
    for (title, _, keys) in HELP.iter().filter(|(_, w, _)| *w != first) {
        section(title, keys);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_arguments_in_any_order() {
        let args = parse_args(&["shop", "/web", "app=web,tier!=db"]);
        assert_eq!(args.namespace, Some(Some("shop".into())));
        assert_eq!(args.filter.as_deref(), Some("web"));
        assert_eq!(args.labels.as_deref(), Some("app=web,tier!=db"));
        let args = parse_args(&["-A", "env", "in", "(a,b)"]);
        assert_eq!(args.namespace, Some(None));
        assert_eq!(args.labels.as_deref(), Some("env in (a,b)"));
        let args = parse_args(&["/web", "all"]);
        assert_eq!((args.namespace, args.filter.as_deref()), (Some(None), Some("web")));
        assert_eq!(parse_args(&[]), CommandArgs::default());
        assert_eq!(parse_args(&["!canary"]).labels.as_deref(), Some("!canary"));
        let args = parse_args(&["app=web", "shop", "tier", "notin", "(db)"]);
        assert_eq!(args.namespace, Some(Some("shop".into())));
        assert_eq!(args.labels.as_deref(), Some("app=web,tier notin (db)"));
    }

    #[test]
    fn label_selectors_in_the_filter_prompt() {
        assert_eq!(label_selector("-l app=web"), Some(Some("app=web".into())));
        assert_eq!(label_selector("  -l   tier in (a,b) "), Some(Some("tier in (a,b)".into())));
        assert_eq!(label_selector("-l"), Some(None));
        assert_eq!(label_selector("-lapp"), None);
        assert_eq!(label_selector("web"), None);
    }
}
