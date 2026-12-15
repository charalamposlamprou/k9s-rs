//! Application state. [`App::update`] is synchronous and does no I/O: it
//! changes state and returns [`Effect`]s for the runtime to carry out, whose
//! results come back as further [`AppEvent`]s.

pub mod command;
mod config_view;
mod explain;
mod helm_docs;
pub mod keymap;
pub mod overlay;
pub mod prompt;
mod pulses;
pub mod views;
mod xray;

use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crossterm::event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;

use crate::cluster::{Cluster, ClusterInfo, LogOpts, LogTarget, Usage, UsageKind, WatchParams};
use crate::config::{Config, GuardAction, Settings, Skin};
use crate::explain_gather::ExplainKinds;
use crate::feed::history::HistorySource;
use crate::feed::{PodCounts, WatchHealth};
use crate::model::access;
use crate::model::age;
use crate::model::argo;
use crate::model::columns::{ColKind, ColumnSet};
use crate::model::container_choice;
use crate::model::drain::{DrainPlan, count};
use crate::model::explain::Finding;
use crate::model::filter::Filter;
use crate::model::guardrail::{Verdict, evaluate};
use crate::model::helm;
use crate::model::identity;
use crate::model::pod_status::LastTermination;
use crate::model::ports::{ForwardInfo, ForwardState, ForwardTarget, default_local};
use crate::model::pvc_browse::Placement;
use crate::model::registry::{Registry, ResourceKind};
use crate::model::revisions::{self, WorkloadKind};
use crate::model::rollout::RollbackTarget;
use crate::model::row::{Health, Row, RowRef};
use crate::model::table::{Sort, SortKey, TableModel};
use crate::state::Remembered;
use command::{Command, NsArg};
use keymap::Action;
use overlay::{Confirm, ForwardChoice, ForwardStart, HelpState, Input, InputFor, Overlay, Pending, PickFor, Picker};
use prompt::{Args, Prompt, PromptKind};
pub use views::{
    ExplainView, HelmDoc, HelmText, LogLine, LogView, ObjectRef, TableMode, TableView, TextKind, TextView, View,
    XrayView, combined_selector, explain_title,
};

pub use pulses::{PulseFocus, PulseTile, PulsesView, TileFeed};

pub type ViewId = u64;

const FLASH_FOR: Duration = Duration::from_secs(5);
/// In the picker, what marks a cluster and the user of the same name,
/// paired because the kubeconfig has no contexts.
const PAIRED: &str = "cluster + user";
/// Namespaces reachable with 1-9.
const MAX_FAVORITES: usize = 9;
const MAX_HISTORY: usize = 50;
/// Objects a bulk confirmation names before "…and N more".
const MAX_LISTED: usize = 5;
/// The longest Kubernetes name: what a guardrail's typed confirmation takes.
const MAX_TYPED: usize = 253;
/// Log lines asked for when a log view opens.
const LOG_TAIL: i64 = 200;
/// How often the table on screen asks for CPU and memory use.
pub const USAGE_EVERY: Duration = Duration::from_secs(15);
/// How often a cluster without a metrics API is asked again, in case
/// metrics-server was installed since discovery.
pub const PROBE_EVERY: Duration = Duration::from_secs(60);

/// The time windows `1`-`5` pick in logs, in seconds; `0` is the tail.
const LOG_WINDOWS: [i64; 5] = [60, 5 * 60, 15 * 60, 3600, 6 * 3600];

/// How a log stream is opened: the tail, or everything in a time window.
pub(crate) fn log_opts(previous: bool, window: Option<i64>) -> LogOpts {
    LogOpts {
        follow: !previous,
        tail_lines: if window.is_some() { None } else { Some(LOG_TAIL) },
        previous,
        since_time: None,
        since_seconds: window,
    }
}

/// The label selector a table's usage poll carries: the drill-down's and
/// the user's, as the table's own watch has them.
fn usage_selector(t: &TableView) -> Option<String> {
    combined_selector(t.selector.as_deref(), t.label_filter.as_deref())
}

/// What a table's usage is polled as: pods and nodes lists only.
fn usage_kind(t: &TableView) -> Option<UsageKind> {
    match &t.mode {
        TableMode::Resource if t.kind.is("", "pods") => Some(UsageKind::Pods),
        TableMode::Resource if t.kind.is("", "nodes") => Some(UsageKind::Nodes),
        _ => None,
    }
}

/// A credential plugin that failed, for `L` to run with the terminal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecLogin {
    pub context: String,
    /// Its own first error line.
    pub message: String,
    /// The kubeconfig lets it be interactive.
    pub interactive: bool,
    /// What it failed, so what follows a login.
    pub after: LoginAfter,
    /// Its AWS SSO session ran out: `L` runs this (`aws sso login
    /// --profile P`) rather than the plugin.
    pub sso: Option<String>,
}

impl ExecLogin {
    /// `L` can do something: run the plugin (the kubeconfig lets it have
    /// the terminal), or `aws sso login`, a command of its own.
    pub fn offered(&self) -> bool {
        self.interactive || self.sso.is_some()
    }
}

/// What a credential plugin failed, so what a login is followed by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoginAfter {
    /// The connected cluster's token refresh: its client just lets
    /// requests through again; the views stay.
    Refresh,
    /// A `:ctx` connect, so there's no client yet: the connect follows.
    Switch,
    /// Reconnecting to the same context as the kubeconfig now has it: the
    /// reconnect follows, keeping the views.
    Follow,
}

/// Why the server version couldn't be read. `unreachable`: nothing
/// answered (refused, unreachable, DNS, TLS), as opposed to a refusal or a
/// failed credential plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionError {
    pub message: String,
    pub unreachable: bool,
}

/// How many failed connects in a row, at least, before the kubeconfig is
/// read again, and how often at most.
const FOLLOW_AFTER: u32 = 2;
const FOLLOW_EVERY: Duration = Duration::from_secs(5);

/// The answer to one `:ctx` connect: the cluster and its settings, or why
/// not. `generation` numbers the switch, so an older one finishing late is
/// dropped.
pub struct Connected {
    pub generation: u64,
    pub result: Result<(Arc<dyn Cluster>, Settings), String>,
    pub remembered: Remembered,
    /// The connect failed because the context's credential plugin did: a
    /// login (`L`) is offered instead of a plain failure.
    pub exec_failure: Option<crate::cluster::exec::ExecFailure>,
    /// Not a `:ctx`: the same context, reconnected because the kubeconfig
    /// moved it ([`Effect::FollowKubeconfig`]) to these details (their
    /// fingerprint); the views are kept.
    pub follow: Option<u64>,
}

impl std::fmt::Debug for Connected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let context = self.result.as_ref().map(|(c, _)| &c.info().context);
        f.debug_struct("Connected").field("generation", &self.generation).field("context", &context).finish()
    }
}

/// One container's log stream, as an all-containers view hears it: what
/// [`AppEvent::LogLines`] and its kin say of a one-container view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogEvent {
    Lines(Vec<String>),
    /// The stream dropped and was reopened.
    Resumed,
    /// Such as that the container is down.
    Notice(String),
    /// The stream is over: `error` if the pod is gone; else the container
    /// has exited, `how` being e.g. " (Completed, code 0)", or empty.
    Ended {
        error: Option<String>,
        how: String,
    },
}

/// What a key on an app's managed resource does once the object is
/// fetched: what it does in the object's own table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ManagedAction {
    Enter,
    Logs,
    PreviousLogs,
}

/// Everything the UI loop reacts to.
#[derive(Debug)]
pub enum AppEvent {
    Input(Event),
    /// Once a second: ages and clocks move on, and change highlights
    /// expire, as of this instant.
    Tick(Instant),
    ServerVersion(Result<String, VersionError>),
    /// The current context's connection details changed in the kubeconfig
    /// while nothing answered, and the runtime connected with the new ones
    /// (the same context): the views run on, on the new cluster.
    Reconnected {
        info: ClusterInfo,
        contexts: Vec<ClusterInfo>,
    },
    /// The current context isn't in the kubeconfig any more.
    KubeconfigContextGone {
        context: String,
    },
    /// What deleting the picker's row `name` would remove, or why nothing.
    ContextDeletePlanned {
        name: String,
        result: Result<crate::cluster::kubeconfig_edit::Removal, String>,
    },
    /// The delete is over: what it says (done, or the kubectl error), and
    /// the kubeconfig's contexts now, if it could be read.
    ContextDeleted {
        result: Result<String, crate::cluster::kubeconfig_edit::Failed>,
        contexts: Option<Vec<ClusterInfo>>,
    },
    /// The kubeconfig's contexts as read again for the `:ctx` picker (or why
    /// they couldn't be).
    ContextsRead(Result<Vec<ClusterInfo>, String>),
    /// Connecting with the kubeconfig's new details for the context failed
    /// (not its credential plugin: that offers a login).
    FollowFailed {
        context: String,
        error: String,
    },
    /// The names of the namespaces (or why not), from a `context` that may
    /// not be the current one by now.
    Namespaces {
        context: String,
        result: Result<Vec<String>, String>,
    },
    /// Discovery results: `fresh` is false for the on-disk cache.
    Discovered {
        kinds: Vec<ResourceKind>,
        fresh: bool,
    },
    /// `quiet`: a cached registry is serving completion, so don't flash.
    DiscoveryFailed {
        error: String,
        quiet: bool,
    },
    /// A table's rows. `relist`: a full (re)list, which marks nothing as
    /// changed; otherwise live changes, which highlight as of `at`.
    Rows {
        view: ViewId,
        rows: Vec<RowRef>,
        relist: bool,
        at: Instant,
    },
    /// A CRD's printer columns, found before its watch started.
    Columns {
        view: ViewId,
        columns: Arc<ColumnSet>,
    },
    WatchHealth {
        view: ViewId,
        health: WatchHealth,
    },
    /// A nodes table's pods per node, for its PODS column.
    PodCounts {
        view: ViewId,
        counts: PodCounts,
    },
    /// The Rollouts in `namespace` of an app's resources view, as read by
    /// [`Effect::WatchRollouts`], for their canary step: they replace that
    /// namespace's.
    Rollouts {
        view: ViewId,
        namespace: String,
        rollouts: argo::Rollouts,
    },
    /// The answer to [`Effect::PollUsage`]: the use of every pod or node,
    /// or why it couldn't be had. Only the newest poll's answer counts
    /// (`generation`), and only while its view is still open.
    Usage {
        view: ViewId,
        generation: u64,
        rows: Result<Vec<Usage>, String>,
    },
    /// The records a Helm document view asked for, decoded, in its order
    /// (or why not). Their `Debug` prints none of their content.
    Release {
        view: ViewId,
        details: Result<Vec<helm::ReleaseDetail>, String>,
    },
    /// YAML or describe output.
    Text {
        view: ViewId,
        text: Result<String, String>,
    },
    LogLines {
        view: ViewId,
        lines: Vec<String>,
    },
    LogEnded {
        view: ViewId,
        error: Option<String>,
    },
    /// How the container whose previous logs a view shows ended; comes
    /// before that view's `LogEnded`.
    LastTermination {
        view: ViewId,
        info: LastTermination,
    },
    /// A release newer than this one is out, such as `v0.14.0`.
    NewerRelease(String),
    /// What an Xray fetch came to; `merge`: a child app's, added to what
    /// the view has.
    Xrayed {
        view: ViewId,
        merge: bool,
        result: Result<Box<crate::xray_gather::Gathered>, String>,
    },
    /// What gathering and judging an object came to.
    Explained {
        view: ViewId,
        /// The one-line summary above the findings.
        headline: String,
        report: Result<Vec<Finding>, String>,
    },
    /// A line the stream puts in the log view itself, such as that the
    /// container is down.
    LogNotice {
        view: ViewId,
        text: String,
    },
    /// The log stream dropped and was reopened.
    LogResumed {
        view: ViewId,
    },
    /// What the stream of one container of an all-containers log view
    /// says: container `source`, by index into the view's containers.
    ContainerLog {
        view: ViewId,
        source: u8,
        event: LogEvent,
    },
    /// Connected to a context: its settings from the config, and the
    /// namespaces remembered for it.
    ContextSwitched {
        info: ClusterInfo,
        contexts: Vec<ClusterInfo>,
        settings: Box<Settings>,
        remembered: Remembered,
    },
    ContextFailed(String),
    /// A context's credential plugin failed, quietly: on a `:ctx` connect,
    /// or on a token refresh mid-session. `message` is its own first error
    /// line; `interactive`: the kubeconfig lets it have the terminal, so
    /// `L` can run it for a login. `after`: what it failed (a `:ctx`
    /// connect or a reconnect, from the runtime's adopt; a refresh, from a
    /// tick). `sso`: the `aws sso login` that fixes it, if that's why.
    ExecLoginNeeded {
        context: String,
        message: String,
        interactive: bool,
        after: LoginAfter,
        sso: Option<String>,
    },
    /// The connected cluster's plugin works again (a request got through,
    /// e.g. after a login outside k9s-rs): `L` isn't needed any more.
    ExecLoginCleared,
    /// SIGINT while the TUI is up (not during a takeover): quit, as `q`.
    Interrupt,
    /// Back from running a credential plugin with the terminal (`L`).
    LoggedIn {
        context: String,
        result: Result<(), String>,
    },
    /// A `:ctx` connect came back. For the runtime only: it adopts the
    /// cluster if this is still the newest switch, and tells the app with
    /// `ContextSwitched` or `ContextFailed`.
    Connected(Box<Connected>),
    /// What draining a node would do, or why that couldn't be found out.
    DrainPlanned {
        /// The context the plan was made in: one from before a switch is
        /// dropped.
        context: String,
        node: String,
        plan: Result<DrainPlan, String>,
    },
    /// An Argo CD Application as it is now, fetched for `action`, or why
    /// it couldn't be.
    AppActionPlanned {
        context: String,
        target: ObjectRef,
        action: argo::AppAction,
        app: Result<Box<kube::core::DynamicObject>, String>,
    },
    /// An Argo Rollout as it is now, fetched for `action`, or why it
    /// couldn't be.
    RolloutActionPlanned {
        context: String,
        target: ObjectRef,
        action: argo::RolloutAction,
        rollout: Result<Box<kube::core::DynamicObject>, String>,
    },
    /// Argo CD has done the refresh asked from the explain view `view` (or
    /// stopped being waited for), or a Rollout action asked from it has had
    /// time to be acted on: it can look again.
    AppRefreshed {
        view: ViewId,
    },
    /// Where a deployment could be rolled back to, or why it can't be.
    RollbackPlanned {
        context: String,
        target: ObjectRef,
        plan: Result<RollbackTarget, String>,
        /// The Argo CD app that manages the deployment, if one does.
        managed: Option<Box<argo::managed::Managed>>,
    },
    /// The answer to [`Effect::PreparePvcBrowse`], from `context`: where a
    /// helper pod for `pvc` can run (or why it can't), and the name it
    /// would get.
    PvcBrowsePlan {
        context: String,
        namespace: String,
        pvc: String,
        placement: Result<Placement, String>,
        name: String,
    },
    /// The helper pod `name` for `pvc`, started on `context`, is running
    /// (its shell opens) or won't be: [`BrowseStart`].
    PvcBrowseStarted {
        context: String,
        namespace: String,
        pvc: String,
        name: String,
        start: BrowseStart,
    },
    /// Whether Argo CD manages what `confirm` asks about: the
    /// confirmation for `action` can open.
    ManagedLooked {
        context: String,
        action: GuardAction,
        confirm: Box<Confirm>,
        managed: Option<Box<argo::managed::Managed>>,
    },
    /// A change to the cluster went through (a message for the user) or
    /// didn't.
    Done(Result<String, String>),
    /// A long action (a drain, a bulk delete, a restart…) is running:
    /// what it is doing now. The runtime numbers its actions; the first
    /// `Progress` of an id starts it, and its `Finished` ends it.
    Progress {
        id: u64,
        text: String,
    },
    /// A long action ended: as [`AppEvent::Done`], and its progress goes.
    /// `context` is where it ran: a result from a context since left is
    /// flashed with that context's name, so it isn't taken for this one's.
    Finished {
        id: u64,
        context: String,
        result: Result<String, String>,
    },
    /// Back from a shell or the editor.
    Resumed(Result<String, String>),
    /// The config file was edited and saved: the new config, its
    /// warnings, and whether its help comments were brought up to date.
    ConfigReloaded {
        config: Config,
        warnings: Vec<String>,
        help_updated: bool,
    },
    /// A config edit that didn't parse was given up; the file is as it
    /// was. The error.
    ConfigDiscarded(String),
    /// After a config edit: the failed save's kept copy, if one is on disk.
    KeptEdit(Option<std::path::PathBuf>),
    /// The clipboard command failed or stalled: the runtime tries OSC 52.
    CopyFallback {
        text: String,
        note: Option<String>,
    },
    /// The running port-forwards, by id, whenever one is added, stopped or
    /// changes.
    Forwards(Vec<ForwardInfo>),
    /// A forward couldn't start (e.g. its local port is taken).
    ForwardFailed(String),
    /// The ports `shift-f` can forward on a pod or service.
    ForwardPlanned {
        context: String,
        target: ObjectRef,
        choices: Result<Vec<ForwardChoice>, String>,
    },
    /// The answer to [`Effect::FetchManaged`]: the object as a row of its
    /// own kind's table, or why not.
    ManagedFetched {
        view: ViewId,
        target: Box<ObjectRef>,
        then: ManagedAction,
        row: Result<Box<Row>, String>,
    },
    /// The answer to [`Effect::CanIAsk`], as it is flashed.
    CanIAnswer {
        /// The context it was asked in; an answer from another one is dropped.
        context: String,
        text: String,
        level: FlashLevel,
    },
    /// The pod (and its port) a service's `port` reaches.
    ServiceResolved {
        context: String,
        service: ObjectRef,
        port: u16,
        pod: Result<(String, u16), String>,
    },
}

/// The cluster's namespaces, as `:` completes them. It lives and dies with
/// the connection: a context switch builds a new app.
#[derive(Debug, Default)]
struct NamespaceCache {
    /// What the last good list found; `None` until a list succeeds (never,
    /// when it's forbidden), and completion falls back to what the app
    /// already knows. A failed refresh keeps the last good list.
    listed: Option<Vec<String>>,
    /// When the last list answered, by the event clock.
    fetched: Option<Instant>,
    /// A list is on its way.
    loading: bool,
    /// A failure was logged already.
    warned: bool,
}

/// How long a list of namespaces serves completion before `:` asks again.
const NAMESPACES_TTL: Duration = Duration::from_secs(30);

/// What to ask before a change dialog opens: whether the Argo CD app an
/// object's tracking names (`tracked`) manages it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManagedLookup {
    pub apps_kind: ResourceKind,
    pub tracked: String,
    pub target: ObjectRef,
}

/// Work the app asks the runtime to do off the UI thread.
#[derive(Debug, Clone)]
pub enum Effect {
    FetchServerVersion,
    Discover,
    /// Lists the namespaces for `:` completion; the answer is
    /// [`AppEvent::Namespaces`] for the same `context`.
    ListNamespaces {
        context: String,
        kind: Box<ResourceKind>,
    },
    Watch {
        view: ViewId,
        kind: Box<ResourceKind>,
        params: WatchParams,
        columns: Arc<ColumnSet>,
        /// A nodes table's: also watch these pods (all of them) and report
        /// how many run on each node, as [`AppEvent::PodCounts`]. It runs
        /// and stops with the view's watch.
        count_pods: Option<Box<ResourceKind>>,
    },
    /// An app's resources view: reads the Rollouts in `namespaces` (those
    /// of its Rollout rows), one watch per namespace, as
    /// [`AppEvent::Rollouts`]; a namespace no longer listed stops, one
    /// still listed runs on, and none stops all. `kind` is needed only to
    /// start one. They stop with the view too, on [`Effect::Unwatch`].
    WatchRollouts {
        view: ViewId,
        kind: Option<Box<ResourceKind>>,
        namespaces: std::collections::BTreeSet<String>,
    },
    /// A history view or `:helm`: reads `source`, sending the view's rows
    /// as [`AppEvent::Rows`] and its health as [`AppEvent::WatchHealth`],
    /// until [`Effect::Unwatch`].
    WatchHistory {
        view: ViewId,
        source: Box<HistorySource>,
    },
    /// Stops whatever runs for the view: a watch, a log stream, a usage poll
    /// or its Rollouts watch.
    Unwatch(ViewId),
    /// Fetches the CPU and memory use of the pods (in `namespace`) or nodes
    /// a table shows; the answer is [`AppEvent::Usage`] with `generation`.
    PollUsage {
        view: ViewId,
        kind: UsageKind,
        namespace: Option<String>,
        /// The table's label selector, so a filtered pod list is not
        /// measured whole.
        label_selector: Option<String>,
        generation: u64,
    },
    Fetch {
        view: ViewId,
        target: Box<ObjectRef>,
        what: TextKind,
    },
    Logs {
        view: ViewId,
        target: LogTarget,
        opts: LogOpts,
    },
    /// A stream per container of `target`'s pod, `containers` in order,
    /// each tagged with its index ([`AppEvent::ContainerLog`]).
    AllLogs {
        view: ViewId,
        target: LogTarget,
        containers: Vec<String>,
        opts: LogOpts,
    },
    /// Fetches what an Xray view's trees are built from
    /// ([`AppEvent::Xrayed`]); `merge`: a child app opened.
    Xray {
        view: ViewId,
        request: Box<crate::xray_gather::XrayRequest>,
        merge: bool,
    },
    /// Gathers what `target` needs to be explained and reports the findings.
    Explain {
        view: ViewId,
        target: Box<ObjectRef>,
        kinds: Box<ExplainKinds>,
    },
    SwitchContext(String),
    /// Nothing answers: reads the kubeconfig again and, if `context`'s
    /// connection details changed, reconnects to it keeping the views
    /// ([`AppEvent::Reconnected`]); if it's gone, says so
    /// ([`AppEvent::KubeconfigContextGone`]).
    FollowKubeconfig {
        context: String,
    },
    /// Makes the current cluster refuse every change (or allow them again)
    /// in place, after a config reload: no reconnect, so the views,
    /// port-forwards and running actions stay. `--readonly` can't be lowered.
    SetClusterReadonly(bool),
    /// Switches the palette; the runtime resolves `auto`.
    SetSkin(Skin),
    /// Sets the terminal's title (the runtime saved the old one at start,
    /// and restores it on exit).
    SetTitle(String),
    /// Remembers the context's namespaces for the next run.
    SaveNamespaces {
        context: String,
        favorites: Vec<String>,
        /// The last namespace used; all namespaces is never saved.
        namespace: String,
    },
    /// Deletes (or, with `force`, kills) every target, reporting
    /// [`AppEvent::Progress`] as it goes; one summary comes back as
    /// [`AppEvent::Finished`].
    DeleteMany {
        targets: Vec<ObjectRef>,
        force: bool,
    },
    /// Reads the kubeconfig and plans what deleting the picker's row
    /// `name` removes: [`AppEvent::ContextDeletePlanned`].
    PlanContextDelete {
        name: String,
    },
    /// Reads the kubeconfig's contexts again (it is only read), pairs and
    /// all: [`AppEvent::ContextsRead`].
    ReadContexts,
    /// Backs the kubeconfig up, then removes what the confirm listed with
    /// `kubectl config delete-*`: [`AppEvent::ContextDeleted`].
    DeleteContext(Box<crate::cluster::kubeconfig_edit::Removal>),
    Scale(Box<ObjectRef>, i32),
    Restart(Box<ObjectRef>),
    /// Creates a Job from a CronJob, as a manual run.
    Trigger {
        target: Box<ObjectRef>,
        jobs_kind: Box<ResourceKind>,
    },
    /// Finds the revision a deployment can go back to; the answer is
    /// [`AppEvent::RollbackPlanned`].
    PlanRollback {
        target: Box<ObjectRef>,
        replicasets_kind: Box<ResourceKind>,
        /// Whether Argo CD manages the deployment, asked at the same time.
        argo: Option<Box<ManagedLookup>>,
    },
    /// Asks (for at most a second) whether the Argo CD app `lookup` names
    /// manages its target, then opens `confirm` for `action`; the answer
    /// is [`AppEvent::ManagedLooked`].
    ConfirmManaged {
        lookup: Box<ManagedLookup>,
        action: GuardAction,
        confirm: Box<Confirm>,
    },
    /// Replaces the deployment's pod template with that of `revision`, if
    /// it is still at revision `current`.
    Rollback {
        target: Box<ObjectRef>,
        current: i64,
        revision: i64,
        template: serde_json::Value,
    },
    /// Cordons (`on`) or uncordons a node.
    Cordon {
        node: String,
        on: bool,
    },
    /// Gets an Argo CD Application, to confirm `action` on it as it is
    /// now; the answer is [`AppEvent::AppActionPlanned`].
    PlanAppAction {
        target: Box<ObjectRef>,
        action: argo::AppAction,
    },
    /// Merge-patches an Argo CD Application with `patch`, which asks for
    /// `action`. A sync or terminate is checked against the app as it is
    /// right then, and pinned to the version checked. A refresh asked from
    /// the explain view `explain` reports [`AppEvent::AppRefreshed`] once
    /// Argo CD has it.
    AppAction {
        target: Box<ObjectRef>,
        action: argo::AppAction,
        patch: serde_json::Value,
        explain: Option<ViewId>,
    },
    /// Gets an Argo Rollout, to confirm `action` on it as it is now; the
    /// answer is [`AppEvent::RolloutActionPlanned`].
    PlanRolloutAction {
        target: Box<ObjectRef>,
        action: argo::RolloutAction,
    },
    /// Patches an Argo Rollout to ask for `action`: before each patch, the
    /// Rollout is read again, refused if the action no longer applies or
    /// would no longer be the one `confirmed`, and the patch pinned to the
    /// version read. One asked from the explain view `explain` reports
    /// [`AppEvent::AppRefreshed`] a moment after it went through.
    RolloutAction {
        target: Box<ObjectRef>,
        action: argo::RolloutAction,
        confirmed: String,
        explain: Option<ViewId>,
    },
    /// Lists the pods on a node and plans their eviction; the answer is
    /// [`AppEvent::DrainPlanned`].
    PlanDrain {
        node: String,
        pods_kind: Box<ResourceKind>,
    },
    /// Cordons the node, then lists its pods again and evicts them,
    /// retrying the ones a disruption budget refuses, reporting
    /// [`AppEvent::Progress`]; one summary comes back as
    /// [`AppEvent::Finished`].
    Drain {
        node: String,
        pods_kind: Box<ResourceKind>,
    },
    /// Lists the pods of `namespace` to see where a helper pod for `pvc`
    /// can run, and picks its name; the answer is
    /// [`AppEvent::PvcBrowsePlan`]. Reads only.
    PreparePvcBrowse {
        namespace: String,
        pvc: String,
    },
    /// Starts the helper pod `name` (mounting `pvc` read-only, with
    /// `image`, as root if `root`, at `placement`), opens a shell in it
    /// with the TUI suspended, and deletes it when the shell ends.
    BrowsePvc {
        namespace: String,
        pvc: String,
        image: String,
        root: bool,
        placement: Placement,
        name: String,
    },
    /// `esc` while the helper pod `name` starts: it is deleted, and the
    /// start ends with [`BrowseStart::Over`].
    CancelPvcBrowse {
        name: String,
    },
    /// Deletes the running helper pod `name` without opening its shell:
    /// it came up just after `esc` cancelled it (`cancelled`), or on a
    /// context since left.
    EndPvcBrowse {
        name: String,
        cancelled: bool,
    },
    /// The shell in the running helper pod `name`, which is deleted when
    /// the shell ends (a takeover, like [`Effect::Shell`]).
    PvcShell {
        namespace: String,
        pvc: String,
        name: String,
    },
    /// These take over the terminal: the TUI is suspended meanwhile. An
    /// edit, with Argo CD's Applications kind when the cluster serves it:
    /// the editor then says whether an app will undo the change.
    Edit(Box<ObjectRef>, Option<Box<ResourceKind>>),
    Shell(LogTarget),
    /// Edits the config file in the editor; a valid result is saved and
    /// comes back as [`AppEvent::ConfigReloaded`].
    EditConfig {
        path: std::path::PathBuf,
    },
    /// Runs the context's credential plugin with the terminal (the TUI
    /// suspended) so the user can log in; comes back as
    /// [`AppEvent::LoggedIn`].
    ExecLogin {
        context: String,
        /// `aws sso login …` to run instead of the plugin.
        sso: Option<String>,
    },
    /// After a login following a failed kubeconfig follow: connects to
    /// `context` again as the kubeconfig now has it, keeping the views
    /// (answered as [`AppEvent::Reconnected`] or a failure).
    Reconnect {
        context: String,
    },
    /// After a login: the current cluster's client lets requests reach the
    /// plugin again (its breaker closes); watches recover by themselves.
    ClearExecFailure,
    /// Puts text on the clipboard; reports the result as [`AppEvent::Done`],
    /// `note` after it (why a revision was copied rather than a link).
    Copy {
        text: String,
        note: Option<String>,
    },
    /// Listens on 127.0.0.1:`local` and forwards each connection to a pod
    /// port; the list of forwards comes back as [`AppEvent::Forwards`], a
    /// failure to bind as [`AppEvent::ForwardFailed`].
    StartForward {
        namespace: String,
        pod: String,
        remote: u16,
        local: u16,
        target_label: String,
        kind: ForwardTarget,
    },
    StopForward(u64),
    /// Gets a resource an app manages, from the app's resources table
    /// `view`, and projects it as its own kind's table would, for `then`;
    /// the answer is [`AppEvent::ManagedFetched`].
    FetchManaged {
        view: ViewId,
        target: Box<ObjectRef>,
        then: ManagedAction,
    },
    /// Gets the Application `app`, then its resource `target` live, for
    /// the drift view `view`; the answer is [`AppEvent::Text`].
    FetchDrift {
        view: ViewId,
        app: Box<ObjectRef>,
        target: Box<ObjectRef>,
    },
    /// Gets a Helm revision's record (`D`: two, older first) for the
    /// document view `view`; the answer is [`AppEvent::Release`].
    FetchRelease {
        view: ViewId,
        records: Vec<ObjectRef>,
    },
    /// Asks the access reviews of a `:can-i` table, for the text view
    /// `view`; the answer is [`AppEvent::Text`].
    CanI {
        view: ViewId,
        checks: Vec<access::Check>,
    },
    /// Asks one access review; `what` is where ("pods in shop"). The answer
    /// is [`AppEvent::CanIAnswer`].
    CanIAsk {
        check: access::Check,
        what: String,
    },
    /// Gets a pod or service and lists the ports it offers; the answer is
    /// [`AppEvent::ForwardPlanned`].
    PlanForward(Box<ObjectRef>),
    /// Finds a ready pod behind the service and the container port
    /// `target_port` means on it; the answer is [`AppEvent::ServiceResolved`].
    ResolveService {
        service: Box<ObjectRef>,
        port: u16,
        target_port: IntOrString,
        pods_kind: Box<ResourceKind>,
    },
}

impl Effect {
    /// Runs with the TUI suspended, on the UI thread.
    pub fn takes_terminal(&self) -> bool {
        matches!(
            self,
            Effect::Edit(..)
                | Effect::Shell(_)
                | Effect::PvcShell { .. }
                | Effect::EditConfig { .. }
                | Effect::ExecLogin { .. }
        )
    }
}

/// How the start of a PVC browser's helper pod ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseStart {
    /// Running: its shell opens.
    Ready,
    /// Cancelled, failed or refused, with what to flash (a cancel is `Ok`).
    Over(Result<String, String>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerVersion {
    Loading,
    Known(String),
    Failed(String),
    /// No context is selected yet, so there's no server to ask.
    NoContext,
}

/// How a flash reads: a success or a hint, a refusal (read-only, a
/// guardrail), or a failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlashLevel {
    Info,
    Warn,
    Error,
}

impl FlashLevel {
    /// Shown before the text, so the level never rests on colour alone.
    pub fn marker(self) -> &'static str {
        match self {
            FlashLevel::Info => "✓",
            FlashLevel::Warn => "!",
            FlashLevel::Error => "✗",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flash {
    pub text: String,
    pub level: FlashLevel,
    /// The context it came from, when that isn't the current one.
    pub origin: Option<String>,
    until: Instant,
}

impl Flash {
    pub fn is_error(&self) -> bool {
        self.level == FlashLevel::Error
    }
}

/// A long action that hasn't finished: a drain, a bulk delete, a restart,
/// or the app itself waiting for discovery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InFlight {
    pub id: u64,
    pub text: String,
    /// When it started, by the event clock; `None` if it started before
    /// the clock's first reading, which then stands in.
    pub started: Option<Instant>,
}

/// The progress line: spinner frame, the newest action's text, and
/// " · 14s · +1 more".
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressLine<'a> {
    pub frame: char,
    pub text: &'a str,
    pub tail: String,
}

/// The id of the app's own wait for discovery; the runtime numbers its
/// actions from 1.
pub const DISCOVERY_WAIT: u64 = 0;

/// A braille spinner, one frame per second of an action's age.
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// "14s", "1m05s", "1h02m".
fn elapsed_text(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m{:02}s", s / 60, s % 60),
        _ => format!("{}h{:02}m", s / 3600, s / 60 % 60),
    }
}

/// What the command line asked to open first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StartView {
    /// Any resource name or alias; `None` is pods.
    pub resource: Option<String>,
    /// `-n`; applied to the first context picked from a picker start.
    pub namespace: Option<String>,
    /// `-A`.
    pub all_namespaces: bool,
}

pub struct App {
    pub info: ClusterInfo,
    /// The kubeconfig's contexts, for `:ctx`.
    pub contexts: Vec<ClusterInfo>,
    /// The loaded config, for each context's own alias in `:ctx` (from
    /// that context's section, not the current one's).
    pub config: Config,
    /// The namespace new views open in; `None` is all namespaces.
    pub namespace: Option<String>,
    pub readonly: bool,
    /// `--readonly` was passed: it overrides the file.
    pub cli_readonly: bool,
    /// The config file's path (`--config` or the default); `None` with nowhere to look.
    pub config_path: Option<std::path::PathBuf>,
    /// Whether that file exists.
    pub config_exists: bool,
    /// A failed config save's kept edit (`<file>.k9srs-failed`), if one is
    /// on disk; `:config` says where.
    pub kept_edit: Option<std::path::PathBuf>,
    /// A newer release than this one, such as `v0.14.0`: the key grid's
    /// version and `:config` say so.
    pub newer_release: Option<String>,
    /// The running version, such as `0.38.0`: `:whatsnew` marks it.
    pub version: &'static str,
    /// The changelog `:whatsnew` shows: the one compiled in (tests use a
    /// fixed one, so a release's new entry doesn't change them).
    pub changelog: &'static str,
    /// A `:ctx` switch is on its way: its connector read the config when it
    /// started.
    switch_pending: bool,
    /// The config was reloaded while a switch was on its way, so the
    /// settings it brings may be the old file's.
    reloaded_mid_switch: bool,
    /// Failed connects in a row (the server version's), and when the
    /// kubeconfig was last read again for them.
    unreachable_streak: u32,
    kubeconfig_checked: Option<Instant>,
    /// Said once that the context left the kubeconfig.
    context_gone_told: bool,
    /// The server version is being asked for (until it answers).
    version_asked: bool,
    /// A credential plugin failed and a login may fix it: `L` runs it.
    /// Cleared by a login or a new connection.
    pub exec_login: Option<ExecLogin>,
    /// The config as it applies to this context.
    pub settings: Settings,
    pub server_version: ServerVersion,
    pub registry: Registry,
    pub views: Vec<View>,
    pub prompt: Option<Prompt>,
    pub overlay: Option<Overlay>,
    pub flash: Option<Flash>,
    /// Rows `?` is scrolled by; the view clamps it to what the screen allows.
    pub help_scroll: Cell<u16>,
    /// The search and pending section jump of `?`.
    pub help: HelpState,
    /// The running port-forwards, as the runtime last reported them.
    pub forwards: Vec<ForwardInfo>,
    /// Long actions still running, oldest first; the progress line shows
    /// the newest.
    pub in_flight: Vec<InFlight>,
    /// The PVC browser's helper pod being started, if one is: `esc`
    /// cancels it.
    pub browse_starting: Option<String>,
    /// The helper pod `esc` cancelled, until its start is heard of: one
    /// that ran before the cancel reached it is deleted, not opened.
    browse_cancelled: Option<String>,
    /// The local-port input of the forward just asked for, and the port
    /// typed: reopened, with the error, if the bind fails.
    pending_forward: Option<(Input, u16)>,
    /// Resource commands typed at `:`, oldest first, for `[`, `]` and `-`.
    pub history: Vec<String>,
    /// The entry showing now; a new command truncates what follows it.
    pub history_pos: usize,
    /// The entry the user was on before their last move, for `-`.
    pub history_prev: Option<usize>,
    /// Unix seconds, refreshed every tick; ages are drawn against it.
    pub now: i64,
    /// The latest instant a tick or row update brought; change highlights
    /// are drawn against it. None until the first one: the App never reads
    /// the clock itself.
    pub clock: Option<Instant>,
    /// Rows the table showed in the last frame, for page up/down.
    pub page: usize,
    /// Namespaces for 1-9, in the order they were first used.
    pub favorites: Vec<String>,
    /// For `:` completion.
    namespace_cache: NamespaceCache,
    /// Opened by `start()`; a picker start keeps it for the first context.
    pub start_view: StartView,
    /// A start resource discovery hasn't (yet) told us about.
    pending_start: Option<String>,
    /// Set by a picker start: the next `ContextSwitched` is the first
    /// connection and gets `start_view`.
    first_context: bool,
    /// The last namespace that wasn't "all".
    last_namespace: String,
    /// What was last saved (or loaded) of the favorites and last namespace.
    saved: (Vec<String>, String),
    /// `ctrl-e`: no header and no key grid, in every view.
    pub compact: bool,
    /// `F` in a document view: the view alone (see [`App::fullscreen_now`]).
    pub fullscreen: bool,
    /// The namespace the terminal title last named: a change sends a new
    /// title. (A context switch starts over, and sends one from `start`.)
    titled_ns: Option<String>,
    next_view: ViewId,
    /// The table whose usage is polled, and when it is next due. Only the
    /// table on top polls, so this is one slot.
    usage_due: Option<(ViewId, Instant)>,
    /// The number of the newest poll: an older answer is dropped.
    usage_generation: u64,
    /// When a cluster without a metrics API is next probed with a poll.
    probe_due: Option<Instant>,
    /// A poll answered although discovery found no metrics API: it was
    /// installed since, so keep polling as if discovery had seen it.
    probed: bool,
    /// Effects made outside `handle`'s returns (a view's first usage poll),
    /// sent with the next result of `update`.
    queued: Vec<Effect>,
    quit: bool,
    dirty: bool,
}

impl App {
    pub fn new(info: ClusterInfo, namespace: String, readonly: bool) -> Self {
        let mut app = Self {
            info,
            contexts: Vec::new(),
            config: Config::default(),
            namespace: Some(namespace.clone()),
            readonly,
            cli_readonly: false,
            config_path: None,
            config_exists: false,
            kept_edit: None,
            newer_release: None,
            version: env!("CARGO_PKG_VERSION"),
            changelog: crate::model::changelog::CHANGELOG,
            switch_pending: false,
            reloaded_mid_switch: false,
            unreachable_streak: 0,
            kubeconfig_checked: None,
            context_gone_told: false,
            version_asked: false,
            exec_login: None,
            settings: Settings { readonly, ..Settings::default() },
            server_version: ServerVersion::Loading,
            registry: Registry::builtin(),
            views: Vec::new(),
            prompt: None,
            overlay: None,
            flash: None,
            help_scroll: Cell::new(0),
            help: HelpState::default(),
            forwards: Vec::new(),
            in_flight: Vec::new(),
            browse_starting: None,
            browse_cancelled: None,
            pending_forward: None,
            history: Vec::new(),
            history_pos: 0,
            history_prev: None,
            now: age::now(),
            clock: None,
            page: 20,
            favorites: Vec::new(),
            namespace_cache: NamespaceCache::default(),
            start_view: StartView::default(),
            pending_start: None,
            first_context: false,
            last_namespace: namespace.clone(),
            saved: (Vec::new(), String::new()),
            compact: false,
            fullscreen: false,
            titled_ns: Some(namespace.clone()),
            next_view: 1,
            usage_due: None,
            usage_generation: 0,
            probe_due: None,
            probed: false,
            queued: Vec::new(),
            quit: false,
            dirty: true,
        };
        for ns in [namespace.as_str(), "default", "kube-system"] {
            app.remember_namespace(ns);
        }
        app.saved = (app.favorites.clone(), namespace);
        app
    }

    /// Connected to `info`'s context with its `settings`. The namespace is
    /// the command line's, else the config's, else the one last used
    /// there, else the kubeconfig's; the remembered favorites come first.
    pub fn connected(info: ClusterInfo, settings: Settings, remembered: Remembered, start_view: StartView) -> Self {
        let namespace = start_view
            .namespace
            .clone()
            .or_else(|| settings.default_namespace.clone())
            .or_else(|| remembered.namespace.clone())
            .unwrap_or_else(|| info.namespace.clone());
        let mut app = Self::new(info, namespace.clone(), settings.readonly);
        if !remembered.favorites.is_empty() {
            app.favorites = remembered.favorites;
            app.favorites.truncate(MAX_FAVORITES);
            app.remember_namespace(&namespace);
            app.saved = (app.favorites.clone(), namespace);
        }
        app.start_view = start_view;
        app.apply_settings(settings);
        app
    }

    /// Applies a context's settings: read-only mode, the aliases, and what
    /// open Helm values views mask (shown again so).
    pub fn apply_settings(&mut self, settings: Settings) {
        self.readonly = settings.readonly;
        for view in &mut self.views {
            if let View::Text(t) = view
                && let Some(helm) = t.helm.as_mut()
                && helm.mode != settings.helm_values
            {
                helm.mode = settings.helm_values;
                t.show_helm();
            }
        }
        self.settings = settings;
        self.registry = std::mem::take(&mut self.registry).with_aliases(&self.aliases());
    }

    /// The config's aliases, less any that would hide a `:` command.
    fn aliases(&self) -> Vec<(String, String)> {
        self.settings.aliases.iter().filter(|(name, _)| !command::is_command_word(name)).cloned().collect()
    }

    /// The config's warnings, once, at startup: the rest are in the log.
    pub fn flash_config_warnings(&mut self, warnings: &[String]) {
        let Some(first) = warnings.first() else { return };
        let more = warnings.len() - 1;
        self.flash_warn(if more == 0 { first.clone() } else { format!("{first} (+{more} more in the log)") });
    }

    /// Asks for the favorites and last namespace to be saved if they changed.
    fn save_namespaces(&mut self) -> Option<Effect> {
        if let Some(ns) = &self.namespace {
            self.last_namespace.clone_from(ns);
        }
        if self.server_version == ServerVersion::NoContext
            || (self.favorites == self.saved.0 && self.last_namespace == self.saved.1)
        {
            return None;
        }
        self.saved = (self.favorites.clone(), self.last_namespace.clone());
        Some(Effect::SaveNamespaces {
            context: self.info.context.clone(),
            favorites: self.saved.0.clone(),
            namespace: self.saved.1.clone(),
        })
    }

    /// Puts the cursor of the contexts table on `name`, when it is listed.
    /// Nothing is marked as connected.
    pub fn select_context(&mut self, name: &str) {
        for view in &mut self.views {
            if let View::Table(t) = view
                && t.mode == TableMode::Contexts
                && let Some(pos) = (0..t.model.len()).find(|&i| t.model.row(i).is_some_and(|r| r.key == name))
            {
                t.model.move_to(pos);
            }
        }
    }

    /// Launches without a cluster, on the contexts table; picking one
    /// connects ([`Effect::SwitchContext`]). `reason` says why we're asking.
    /// The config comes first: the pills are built from it.
    pub fn picker(contexts: Vec<ClusterInfo>, readonly: bool, reason: Option<String>, config: Config) -> Self {
        let mut app = Self::new(crate::cluster::disconnected::placeholder_info(), "default".into(), readonly);
        app.config = config;
        app.cli_readonly = readonly;
        app.server_version = ServerVersion::NoContext;
        app.first_context = true;
        let empty = contexts.is_empty();
        app.contexts = contexts;
        app.open_contexts();
        if empty {
            // Nothing to pick: the table says why, and how to add a context.
            if let Some(View::Table(t)) = app.views.last_mut() {
                t.note = reason;
            }
        } else if let Some(reason) = reason {
            // Why there's no context yet: something to fix, not a success.
            app.flash_warn(reason);
        }
        app
    }

    fn remember_namespace(&mut self, ns: &str) {
        if !self.favorites.iter().any(|f| f == ns) {
            self.favorites.push(ns.to_owned());
            if self.favorites.len() > MAX_FAVORITES {
                self.favorites.remove(0);
            }
        }
    }

    /// The effects to run once, before the first event: pods in the start
    /// namespace, as k9s users expect.
    pub fn start(&mut self) -> Vec<Effect> {
        // The picker is already showing; nothing can reach a cluster yet.
        if self.server_version == ServerVersion::NoContext {
            return vec![Effect::SetTitle(self.title_text())];
        }
        let mut effects = vec![Effect::FetchServerVersion, Effect::Discover];
        let name = (self.start_view.resource.clone())
            .or_else(|| self.settings.default_view.clone())
            .unwrap_or_else(|| "pods".into());
        if self.registry.is_alias(&name) {
            // Runs as typed at `:`; a bad expansion is flashed, and pods open.
            let line = if self.start_view.all_namespaces { format!("{name} all") } else { name };
            let (opened, ok) = self.run_line(&line, true);
            effects.extend(opened);
            if !ok {
                effects.extend(self.open_start("pods"));
            }
        } else if self.registry.lookup(&name).is_some() {
            effects.extend(self.open_start(&name));
        } else {
            // A CRD's name: discovery may know it. Pending, so a spinner.
            self.start_action(DISCOVERY_WAIT, waiting_text(&name));
            self.pending_start = Some(name);
        }
        effects.extend(self.list_namespaces());
        // Last, with the namespace the start view settled on.
        self.titled_ns.clone_from(&self.namespace);
        effects.push(Effect::SetTitle(self.title_text()));
        effects
    }

    /// "k9s-rs: ctx/ns", "k9s-rs: ctx/all"; just "k9s-rs" before a context
    /// is picked.
    fn title_text(&self) -> String {
        if self.server_version == ServerVersion::NoContext {
            return "k9s-rs".into();
        }
        let alias = identity::alias(&self.info.context, &self.settings);
        format!("k9s-rs: {alias}/{}", self.namespace.as_deref().unwrap_or("all"))
    }

    /// What kind of view is on top, as a small key that compares without
    /// allocating: the view's type, a table's mode, a hash of its kind.
    fn view_kind(&self) -> Option<(u8, u8, u64)> {
        use std::hash::{Hash, Hasher};
        self.top().map(|v| match v {
            View::Table(t) => {
                let mode = match t.mode {
                    TableMode::Resource => 0,
                    TableMode::Containers { .. } => 1,
                    TableMode::Contexts => 2,
                    TableMode::Forwards => 3,
                    TableMode::AppResources { .. } => 4,
                    TableMode::AppHistory { .. } => 5,
                    TableMode::WorkloadHistory { .. } => 6,
                    TableMode::Releases => 7,
                    TableMode::ReleaseHistory { .. } => 8,
                };
                let mut h = std::collections::hash_map::DefaultHasher::new();
                t.kind.plural.hash(&mut h);
                (0, mode, h.finish())
            }
            View::Text(_) => (1, 0, 0),
            View::Logs(_) => (2, 0, 0),
            View::Explain(_) => (3, 0, 0),
            View::Xray(_) => (4, 0, 0),
            View::Pulses(_) => (5, 0, 0),
        })
    }

    /// Whether the view on top is a document (YAML, describe, logs,
    /// explain, events), where `F` is fullscreen.
    pub fn document_on_top(&self) -> bool {
        match self.top() {
            Some(View::Text(_) | View::Logs(_) | View::Explain(_)) => true,
            Some(View::Table(t)) => t.mode == TableMode::Resource && t.kind.is("", "events"),
            Some(View::Xray(_) | View::Pulses(_)) | None => false,
        }
    }

    /// Fullscreen applies: it is on and the view on top is a document.
    pub fn fullscreen_now(&self) -> bool {
        self.fullscreen && self.document_on_top()
    }

    fn open_start(&mut self, name: &str) -> Vec<Effect> {
        let ns = self.start_view.all_namespaces.then_some(NsArg::All);
        let Ok(effects) = self.open(name, ns, None, None) else { return Vec::new() };
        // The start view is where `-` returns to after the first command.
        let mut line = name.to_owned();
        if self.top_table().is_some_and(|t| t.kind.namespaced) {
            line.push(' ');
            line.push_str(self.namespace.as_deref().unwrap_or("all"));
        }
        self.record(&line);
        effects
    }

    /// Opens a start view discovery was holding back, unless the user has
    /// already opened something meanwhile.
    fn open_pending_start(&mut self, name: &str) -> Vec<Effect> {
        self.finish_action(DISCOVERY_WAIT);
        if self.views.is_empty() { self.open_start(name) } else { Vec::new() }
    }

    /// The start resource discovery hasn't found yet, while nothing is open.
    pub fn waiting_for(&self) -> Option<&str> {
        self.pending_start.as_deref().filter(|_| self.views.is_empty())
    }

    pub fn top(&self) -> Option<&View> {
        self.views.last()
    }

    pub fn top_mut(&mut self) -> Option<&mut View> {
        self.views.last_mut()
    }

    pub fn update(&mut self, event: AppEvent) -> Vec<Effect> {
        let before = self.view_kind();
        let mut effects = self.handle(event);
        self.mask_left_helm_docs();
        // Fullscreen holds only while you stay in that kind of view.
        if self.view_kind() != before {
            self.fullscreen = false;
        }
        effects.append(&mut self.queued);
        effects.extend(self.save_namespaces());
        if self.titled_ns != self.namespace {
            self.titled_ns.clone_from(&self.namespace);
            effects.push(Effect::SetTitle(self.title_text()));
        }
        effects
    }

    fn handle(&mut self, event: AppEvent) -> Vec<Effect> {
        match event {
            AppEvent::Input(Event::Key(key)) if key.kind != KeyEventKind::Release => {
                self.dirty = true;
                // A jump to the last error shows it until the next key.
                for v in &mut self.views {
                    if let View::Logs(l) = v {
                        l.highlight = None;
                    }
                }
                if keymap::global(key) == Some(Action::Quit) {
                    self.quit = true;
                    return Vec::new();
                }
                if self.overlay.is_some() {
                    return self.overlay_key(key);
                }
                if self.prompt.is_some() {
                    return self.prompt_key(key);
                }
                if key.code == KeyCode::Esc
                    && key.modifiers.is_empty()
                    && let Some(name) = self.browse_starting.take()
                {
                    self.browse_cancelled = Some(name.clone());
                    return vec![Effect::CancelPvcBrowse { name }];
                }
                return self.view_key(key);
            }
            AppEvent::Input(Event::Resize(..)) => self.dirty = true,
            AppEvent::Input(_) => {}
            AppEvent::Tick(at) => {
                self.now = age::now();
                let clock = self.advance_clock(at);
                for v in &mut self.views {
                    if let View::Table(t) = v {
                        t.model.prune(clock);
                    }
                }
                if self.flash.as_ref().is_some_and(|f| f.until <= Instant::now()) {
                    self.flash = None;
                }
                // Ages moved on.
                self.dirty = true;
                return self.poll_usage(clock);
            }
            AppEvent::ServerVersion(res) => {
                self.dirty = true;
                match res {
                    Ok(v) => {
                        self.server_version = ServerVersion::Known(v);
                        (self.version_asked, self.unreachable_streak, self.context_gone_told) = (false, 0, false);
                    }
                    Err(e) => {
                        self.unreachable_streak = if e.unreachable { self.unreachable_streak + 1 } else { 0 };
                        self.server_version = ServerVersion::Failed(e.message);
                        return self.follow_kubeconfig();
                    }
                }
            }
            AppEvent::Reconnected { info, contexts } => return self.reconnected(info, contexts),
            AppEvent::FollowFailed { context, error } => {
                if context == self.info.context {
                    self.flash_error(format!("reconnecting to {context} as the kubeconfig now has it: {error}"));
                }
            }
            AppEvent::ContextDeletePlanned { name, result } => return self.context_delete_planned(name, result),
            AppEvent::ContextsRead(result) => match result {
                Ok(contexts) => {
                    self.contexts = contexts;
                    self.refresh_context_rows();
                }
                // The list shown stays: it may still be right.
                Err(e) => self.flash_warn(format!("reading the kubeconfig's contexts again: {e}")),
            },
            AppEvent::ContextDeleted { result, contexts } => {
                match result {
                    Ok(done) => self.flash_info(done),
                    // Some of it is gone: the rest isn't, which needs fixing.
                    Err(e) if e.partial => self.flash_error(e.message),
                    Err(e) => self.flash_warn(e.message),
                }
                if let Some(contexts) = contexts {
                    self.contexts = contexts;
                    self.refresh_context_rows();
                }
            }
            AppEvent::KubeconfigContextGone { context } => {
                if context == self.info.context && !std::mem::replace(&mut self.context_gone_told, true) {
                    self.flash_warn(format!("{context} is no longer in the kubeconfig: :ctx to pick another"));
                }
            }
            AppEvent::Namespaces { context, result } => {
                // A late answer from the cluster before a switch.
                if context != self.info.context {
                    return Vec::new();
                }
                let cache = &mut self.namespace_cache;
                cache.loading = false;
                cache.fetched = self.clock;
                match result {
                    Ok(names) => cache.listed = Some(names),
                    // A failed refresh keeps what was listed before.
                    Err(e) => {
                        if !std::mem::replace(&mut cache.warned, true) {
                            tracing::warn!("listing namespaces for completion: {e}");
                        }
                    }
                }
                let args = self.prompt_args();
                if let Some(p) = &mut self.prompt {
                    p.set_args(args, &self.registry);
                }
                self.dirty = true;
            }
            AppEvent::Discovered { kinds, fresh } => {
                self.registry = Registry::new(kinds).with_aliases(&self.aliases());
                if !self.registry.has_metrics() && !self.probed {
                    // The API went away: the columns do too.
                    for v in &mut self.views {
                        match v {
                            View::Table(t) => t.model.set_usage(None),
                            View::Pulses(p) => p.tiles.iter_mut().for_each(|t| t.feed.model.set_usage(None)),
                            _ => {}
                        }
                    }
                }
                let mut effects = Vec::new();
                if let Some(name) = self.pending_start.clone() {
                    if self.registry.lookup(&name).is_some() {
                        self.pending_start = None;
                        effects = self.open_pending_start(&name);
                    } else if fresh {
                        self.pending_start = None;
                        effects = self.open_pending_start("pods");
                        self.flash_error(format!("unknown resource {name:?}"));
                    }
                }
                // A pulses view opened before discovery gets the kinds it found.
                effects.extend(self.sync_pulse_tiles());
                let args = self.prompt_args();
                if let Some(p) = &mut self.prompt
                    && p.kind == PromptKind::Command
                {
                    let input = std::mem::take(&mut p.input);
                    *p = Prompt::new(&self.registry, &self.history);
                    p.set_args(args.clone(), &self.registry);
                    input.chars().for_each(|c| p.push(c, &self.registry));
                }
                self.dirty = true;
                return effects;
            }
            AppEvent::DiscoveryFailed { error, quiet } => {
                // Nothing will resolve the start resource now, cached
                // registry or not.
                let effects =
                    if self.pending_start.take().is_some() { self.open_pending_start("pods") } else { Vec::new() };
                if !quiet {
                    self.flash_error(format!("discovery failed: {error}"));
                }
                self.dirty = true;
                return effects;
            }
            AppEvent::Rows { view, rows, relist, at } => {
                // A pulses tile's: counted, never highlighted.
                if let Some(feed) = self.tile_feed(view) {
                    let first = !feed.model.loaded();
                    feed.model.set_rows(rows);
                    self.advance_clock(at);
                    self.dirty = true;
                    if first {
                        self.poll_usage_loaded(view);
                    }
                    return Vec::new();
                }
                let mut first = false;
                // Only an app's resources need the child apps' health.
                let managed = self.views.iter().any(
                    |v| matches!(v, View::Table(t) if t.id == view && matches!(t.mode, TableMode::AppResources { .. })),
                );
                let children = if managed { self.child_apps() } else { argo::ChildApps::new() };
                let rollouts_kind = if managed { self.rollouts_kind() } else { None };
                let mut apps_changed = false;
                let mut effects = Vec::new();
                if let Some(t) = self.table_by_id(view) {
                    first = !t.model.loaded();
                    apps_changed = t.mode == TableMode::Resource && t.kind.is("argoproj.io", "applications");
                    let rows = match (&t.pod_counts, &t.mode) {
                        (Some(counts), _) => with_pod_counts(&t.model, rows, counts),
                        (None, TableMode::AppResources { .. }) => {
                            t.managed = rows;
                            effects.extend(t.watch_rollouts(rollouts_kind));
                            t.managed_rows(&children)
                        }
                        (None, _) => rows,
                    };
                    if relist {
                        t.model.set_rows(rows);
                    } else {
                        t.model.apply_rows(rows, at);
                    }
                    self.advance_clock(at);
                    self.dirty = true;
                }
                if first {
                    self.poll_usage_loaded(view);
                }
                if apps_changed {
                    self.overlay_child_apps();
                }
                return effects;
            }
            AppEvent::Columns { view, columns } => {
                if let Some(feed) = self.tile_feed(view) {
                    feed.model = TableModel::new(columns);
                    self.dirty = true;
                } else if let Some(t) = self.table_by_id(view) {
                    let filter = t.model.filter().cloned();
                    let faults = t.model.faults_only();
                    let mut old = std::mem::replace(&mut t.model, TableModel::new(columns));
                    t.model.inherit_marks(&mut old);
                    t.model.set_filter_to(filter);
                    t.model.set_faults_only(faults);
                    self.dirty = true;
                }
            }
            AppEvent::WatchHealth { view, health } => {
                // The version answered before: ask again, so a server that
                // went away is noticed (and followed if it moved).
                let mut effects = Vec::new();
                if matches!(health, WatchHealth::Reconnecting { unreachable: true, .. })
                    && matches!(self.server_version, ServerVersion::Known(_))
                    && !self.version_asked
                {
                    self.version_asked = true;
                    effects.push(Effect::FetchServerVersion);
                }
                if matches!(health, WatchHealth::Forbidden { .. })
                    && let Some(effects) = self.pulses_refused(view)
                {
                    return effects;
                }
                if let Some(feed) = self.tile_feed(view) {
                    feed.health = health;
                    self.dirty = true;
                } else if let Some(t) = self.table_by_id(view) {
                    t.health = health;
                    self.dirty = true;
                }
                return effects;
            }
            AppEvent::PodCounts { view, counts } => {
                if let Some(t) = self.table_by_id(view)
                    && t.pod_counts.is_some()
                {
                    if t.model.loaded() {
                        let rows = with_pod_counts(&t.model, t.model.rows().to_vec(), &counts);
                        t.model.set_rows(rows);
                    }
                    t.pod_counts = Some(counts);
                    self.dirty = true;
                }
            }
            AppEvent::Rollouts { view, namespace, rollouts } => {
                let managed = self.views.iter().any(
                    |v| matches!(v, View::Table(t) if t.id == view && matches!(t.mode, TableMode::AppResources { .. })),
                );
                if managed {
                    let children = self.child_apps();
                    if let Some(t) = self.table_by_id(view) {
                        // Only what is still watched: a namespace dropped since may
                        // answer late. All of its Rollouts, for one joining the app.
                        t.rollouts.retain(|(ns, _), _| *ns != namespace);
                        if t.rollout_namespaces.contains(&namespace) {
                            t.rollouts.extend(rollouts);
                        }
                        if t.model.loaded() {
                            let rows = t.managed_rows(&children);
                            t.model.set_rows(rows);
                        }
                        self.dirty = true;
                    }
                }
            }
            AppEvent::Usage { view, generation, rows } => {
                // A newer poll, another table on top since, or a new context
                // (whose views have new ids): this answer is not for what is shown.
                let (ok, discovered) = (rows.is_ok(), self.registry.has_metrics());
                let clock = self.clock;
                if generation == self.usage_generation
                    && let Some(model) = self.model_by_id(view)
                {
                    model.set_usage(rows.as_deref().ok());
                    self.dirty = true;
                    if ok && !discovered && !self.probed {
                        // Installed since discovery: poll on from now.
                        self.probed = true;
                        self.usage_due = clock.map(|c| (view, c + USAGE_EVERY));
                    }
                }
            }
            AppEvent::Release { view, details } => self.release_read(view, details),
            AppEvent::Text { view, text } => {
                if let Some(View::Text(t)) = self.views.iter_mut().find(|v| v.id() == view) {
                    t.loading = false;
                    match text {
                        Ok(s) => t.set_text(&s),
                        Err(e) => t.error = Some(e),
                    }
                    self.dirty = true;
                }
            }
            AppEvent::CanIAnswer { context, text, level } => {
                if context == self.info.context {
                    self.flash_at(level, text);
                }
            }
            AppEvent::Explained { view, headline, report } => self.explained(view, headline, report),
            AppEvent::Xrayed { view, merge, result } => self.xrayed(view, merge, result),
            AppEvent::LogLines { view, lines } => {
                if let Some(View::Logs(l)) = self.views.iter_mut().find(|v| v.id() == view) {
                    l.push(lines);
                    self.dirty = true;
                }
            }
            AppEvent::LogNotice { view, text } => {
                if let Some(View::Logs(l)) = self.views.iter_mut().find(|v| v.id() == view) {
                    l.push(vec![LogView::notice(&text)]);
                    self.dirty = true;
                }
            }
            AppEvent::LogResumed { view } => {
                if let Some(View::Logs(l)) = self.views.iter_mut().find(|v| v.id() == view) {
                    l.push(vec![LogView::MARK.to_owned()]);
                    self.dirty = true;
                }
            }
            AppEvent::ContainerLog { view, source, event } => {
                if let Some(View::Logs(l)) = self.views.iter_mut().find(|v| v.id() == view) {
                    match event {
                        LogEvent::Lines(lines) => l.push_from(source, lines),
                        LogEvent::Resumed => l.mark_from(Some(source), LogView::MARK),
                        LogEvent::Notice(text) => l.mark_from(Some(source), &LogView::notice(&text)),
                        LogEvent::Ended { error, how } => l.container_ended(source, error, &how),
                    }
                    self.dirty = true;
                }
            }
            AppEvent::NewerRelease(v) => {
                self.newer_release = Some(v);
                self.refresh_config_view();
                self.dirty = true;
            }
            AppEvent::LastTermination { view, info } => {
                if let Some(View::Logs(l)) = self.views.iter_mut().find(|v| v.id() == view) {
                    l.set_last_termination(info, self.now);
                    self.dirty = true;
                }
            }
            AppEvent::LogEnded { view, error } => {
                if let Some(View::Logs(l)) = self.views.iter_mut().find(|v| v.id() == view) {
                    let previous = l.previous && error.is_none();
                    l.ended = Some(error);
                    self.dirty = true;
                    match if previous { l.jump_to_last_error() } else { None } {
                        Some((text, true)) => self.flash_warn(text),
                        Some((text, false)) => self.flash_info(text),
                        None => {}
                    }
                }
            }
            AppEvent::ContextSwitched { info, contexts, settings, remembered } => {
                return self.context_switched(info, contexts, *settings, remembered);
            }
            AppEvent::ContextFailed(e) => {
                (self.switch_pending, self.reloaded_mid_switch) = (false, false);
                self.flash_error(format!("switching context: {e}"));
            }
            AppEvent::ExecLoginNeeded { context, message, interactive, after, sso } => {
                let mut text = match &sso {
                    Some(fix) => format!("{} — L runs {fix}", crate::cluster::exec::SSO_EXPIRED),
                    None if interactive => format!("{message} (L log in)"),
                    None => message.clone(),
                };
                match after {
                    LoginAfter::Refresh => {}
                    // Only the switch's own answer ends it: a refresh failure
                    // of the cluster in use can arrive while a `:ctx` is out.
                    LoginAfter::Switch => {
                        (self.switch_pending, self.reloaded_mid_switch) = (false, false);
                        text = format!("switching to {context}: {text}");
                    }
                    LoginAfter::Follow => text = format!("reconnecting to {context}: {text}"),
                }
                self.flash_error(text);
                self.exec_login = Some(ExecLogin { context, message, interactive, after, sso });
            }
            AppEvent::Interrupt => {
                self.quit = true;
                return Vec::new();
            }
            AppEvent::ExecLoginCleared => {
                if self
                    .exec_login
                    .as_ref()
                    .is_some_and(|l| l.after == LoginAfter::Refresh && l.context == self.info.context)
                {
                    self.exec_login = None;
                    self.dirty = true;
                }
            }
            AppEvent::LoggedIn { context, result } => {
                let pending = self.exec_login.as_ref().filter(|l| l.context == context);
                let after = pending.map_or(LoginAfter::Refresh, |l| l.after);
                let sso = pending.is_some_and(|l| l.sso.is_some());
                match result {
                    Ok(()) => {
                        self.exec_login = None;
                        if context != self.info.context || after == LoginAfter::Switch {
                            return self.switch_context(&context);
                        }
                        if after == LoginAfter::Follow {
                            self.flash_info(format!("logged in: reconnecting to {context}…"));
                            return vec![Effect::Reconnect { context }];
                        }
                        self.flash_info(format!("logged in to {context}"));
                        return vec![Effect::ClearExecFailure];
                    }
                    // Its own words: `aws sso login failed (exit N)`.
                    Err(e) if sso => self.flash_error(e),
                    Err(e) => self.flash_error(format!("logging in to {context}: {e} (L to try again)")),
                }
            }
            AppEvent::ConfigReloaded { config, warnings, help_updated } => {
                return self.reload_config(config, warnings, help_updated);
            }
            AppEvent::KeptEdit(kept) => {
                self.kept_edit = kept;
                self.refresh_config_view();
            }
            AppEvent::ConfigDiscarded(e) => self.flash_warn(format!("config edit discarded: {e}")),
            AppEvent::CopyFallback { .. } | AppEvent::Connected(_) => {}
            AppEvent::AppActionPlanned { context, target, action, app } => {
                if context != self.info.context {
                    return Vec::new();
                }
                match app {
                    Ok(_) if self.busy() => self.flash_info(format!("{} fetched; press the key again", target.name)),
                    Ok(app) => self.confirm_app_action(target, action, &app),
                    Err(e) => self.flash_error(e),
                }
            }
            AppEvent::RolloutActionPlanned { context, target, action, rollout } => {
                if context != self.info.context {
                    return Vec::new();
                }
                match rollout {
                    Ok(_) if self.busy() => self.flash_info(format!("{} fetched; press the key again", target.name)),
                    Ok(ro) => return self.confirm_rollout_action(target, action, &ro),
                    Err(e) => self.flash_error(e),
                }
            }
            AppEvent::AppRefreshed { view } => return self.explain_again(view),
            AppEvent::RollbackPlanned { context, target, plan, managed } => {
                if context != self.info.context {
                    return Vec::new();
                }
                match plan {
                    Ok(_) if self.busy() => self.flash_info("rollback plan ready; press ctrl-l again"),
                    Ok(plan) => self.confirm_rollback(target, plan, managed.as_deref()),
                    Err(e) => self.flash_error(e),
                }
            }
            AppEvent::PvcBrowsePlan { context, namespace, pvc, placement, name } => {
                if context != self.info.context {
                    return Vec::new();
                }
                match placement {
                    Ok(_) if self.busy() => self.flash_info("browse plan ready; press b again"),
                    Ok(placement) => self.confirm_browse(namespace, pvc, placement, name),
                    Err(why) => self.flash_warn(why),
                }
            }
            AppEvent::PvcBrowseStarted { context, namespace, pvc, name, start } => {
                if self.browse_starting.as_ref() == Some(&name) {
                    self.browse_starting = None;
                }
                let cancelled = self.browse_cancelled.as_ref() == Some(&name);
                if cancelled {
                    self.browse_cancelled = None;
                }
                match start {
                    BrowseStart::Ready if cancelled => {
                        return vec![Effect::EndPvcBrowse { name, cancelled: true }];
                    }
                    // Opened on another cluster than the one shown: never.
                    BrowseStart::Ready if context != self.info.context => {
                        return vec![Effect::EndPvcBrowse { name, cancelled: false }];
                    }
                    BrowseStart::Ready => return vec![Effect::PvcShell { namespace, pvc, name }],
                    BrowseStart::Over(Ok(msg)) => self.flash_info(msg),
                    BrowseStart::Over(Err(e)) => self.flash_error(e),
                }
            }
            AppEvent::ManagedLooked { context, action, confirm, managed } => {
                if context != self.info.context {
                    return Vec::new();
                }
                if self.busy() {
                    self.flash_info(format!("{} wasn't asked: another dialog is open", confirm.title));
                    return Vec::new();
                }
                self.overlay = Some(Overlay::Confirm(with_managed(*confirm, action, managed.as_deref())));
            }
            AppEvent::DrainPlanned { context, node, plan } => {
                if context != self.info.context {
                    return Vec::new();
                }
                match plan {
                    Ok(_) if self.busy() => self.flash_info("drain plan ready; press r again"),
                    Ok(plan) => self.confirm_drain(node, plan),
                    Err(e) => self.flash_error(e),
                }
            }
            AppEvent::Forwards(forwards) => {
                let known = |id: u64| self.forwards.iter().find(|o| o.id == id);
                // The pending forward is bound once a new one like it shows up.
                let started = self.pending_forward.as_ref().and_then(|(i, local)| {
                    let InputFor::LocalPort(s) = &i.action else { return None };
                    forwards.iter().find(|f| {
                        f.local == *local && f.remote == s.remote && f.target == s.target_label && known(f.id).is_none()
                    })
                });
                let started = started
                    .map(|f| format!("forwarding 127.0.0.1:{} → {}:{} · :pf to manage", f.local, f.target, f.remote));
                // A forward that was listening and now fails, said once.
                let mut failed = forwards.iter().filter_map(|f| {
                    let ForwardState::Error(e) = &f.state else { return None };
                    known(f.id)
                        .is_some_and(|o| o.state == ForwardState::Listening)
                        .then(|| format!("forward :{} → {}: {}", f.local, f.target, forward_error(e)))
                });
                let failed = failed.next().map(|first| match failed.count() {
                    0 => first,
                    more => format!("{first} (+{more} more)"),
                });
                if let Some(text) = started {
                    self.pending_forward = None;
                    self.flash_info(text);
                }
                if let Some(text) = failed {
                    self.flash_warn(text);
                }
                self.forwards = forwards;
                self.refresh_forwards();
                self.dirty = true;
            }
            AppEvent::ForwardFailed(msg) => {
                self.flash_error(msg.clone());
                // The same input again, with what was typed and why it failed.
                if let Some((input, _)) = self.pending_forward.take()
                    && !self.busy()
                {
                    self.overlay = Some(Overlay::Input(Input { error: Some(msg), ..input }));
                }
            }
            AppEvent::ForwardPlanned { context, target, choices } => {
                if context != self.info.context {
                    return Vec::new();
                }
                match choices {
                    Ok(_) if self.busy() => self.flash_info("ports ready; press F again"),
                    Ok(choices) => return self.choose_port(target, choices),
                    Err(e) => self.flash_error(e),
                }
            }
            AppEvent::ServiceResolved { context, service, port, pod } => {
                if context != self.info.context {
                    return Vec::new();
                }
                match pod {
                    Ok(_) if self.busy() => self.flash_info("service resolved; press F again"),
                    Ok((pod, remote)) => {
                        // Pinned to this pod, as kubectl does: say which.
                        let label = format!(
                            "svc {}/{} → {pod}",
                            service.namespace.as_deref().unwrap_or_default(),
                            service.name
                        );
                        let title = format!("Port-forward {label}:{port} (pod {pod}:{remote})");
                        let namespace = service.namespace.unwrap_or_default();
                        let kind = ForwardTarget::Service { namespace: namespace.clone(), name: service.name };
                        let start = ForwardStart { namespace, pod, remote, target_label: label, kind };
                        self.ask_local_port(title, start, default_local(port));
                    }
                    Err(e) => self.flash_error(e),
                }
            }
            AppEvent::ManagedFetched { view, target, then, row } => {
                // Only while the app's resources it was asked from are on
                // top, and nothing else is being asked.
                if self.top().map(View::id) != Some(view) || self.busy() {
                    return Vec::new();
                }
                match row {
                    Ok(row) => {
                        let row: RowRef = Arc::new(*row);
                        return match then {
                            // Nothing to drill into: the fetched object's YAML, as its
                            // own table would (not the row under the cursor by now).
                            ManagedAction::Enter if !drills_down(&target.kind, &row) => {
                                self.push_text(*target, TextKind::Yaml { reveal: false })
                            }
                            ManagedAction::Enter => self.enter_on(target.kind, TableMode::Resource, row),
                            ManagedAction::Logs => self.logs_on(&target.kind, TableMode::Resource, row, false),
                            ManagedAction::PreviousLogs => self.logs_on(&target.kind, TableMode::Resource, row, true),
                        };
                    }
                    Err(e) => self.flash_error(format!("{}/{}: {e}", target.kind.kind, target.name)),
                }
            }
            AppEvent::Progress { id, text } => self.start_action(id, text),
            AppEvent::Finished { id, context, result } => {
                self.finish_action(id);
                let flashed = match result {
                    Ok(msg) if !msg.is_empty() => {
                        self.flash_info(msg);
                        true
                    }
                    Ok(_) => false,
                    // A refusal, wherever it was found: as the row's.
                    Err(e) if argo::is_refusal(&e) => {
                        self.flash_warn(e);
                        true
                    }
                    Err(e) => {
                        self.flash_error(e);
                        true
                    }
                };
                // Only on its own flash, never on one already showing.
                if flashed
                    && context != self.info.context
                    && let Some(f) = &mut self.flash
                {
                    f.origin = Some(context);
                }
            }
            AppEvent::Done(res) | AppEvent::Resumed(res) => match res {
                Ok(msg) if !msg.is_empty() => self.flash_info(msg),
                Ok(_) => self.dirty = true,
                Err(e) => self.flash_error(e),
            },
        }
        Vec::new()
    }

    pub fn should_quit(&self) -> bool {
        self.quit
    }

    /// Whether a redraw is needed; clears the flag.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::take(&mut self.dirty)
    }

    fn flash_at(&mut self, level: FlashLevel, text: impl Into<String>) {
        self.flash = Some(Flash { text: text.into(), level, origin: None, until: Instant::now() + FLASH_FOR });
        self.dirty = true;
    }

    /// The notice after an upgrade, unless something more urgent (a config
    /// warning) is already showing: that one isn't hidden.
    pub fn flash_upgrade_notice(&mut self, text: impl Into<String>) {
        if self.flash.is_none() {
            self.flash_info(text);
        }
    }

    pub fn flash_info(&mut self, text: impl Into<String>) {
        self.flash_at(FlashLevel::Info, text);
    }

    /// A refusal rather than a failure: read-only mode, a guardrail.
    pub fn flash_warn(&mut self, text: impl Into<String>) {
        self.flash_at(FlashLevel::Warn, text);
    }

    pub fn flash_error(&mut self, text: impl Into<String>) {
        self.flash_at(FlashLevel::Error, text);
    }

    fn next_id(&mut self) -> ViewId {
        let id = self.next_view;
        self.next_view += 1;
        id
    }

    /// Whether the cluster serves usage: discovery found the metrics API,
    /// or a probe got an answer since.
    pub fn metrics_served(&self) -> bool {
        self.registry.has_metrics() || self.probed
    }

    /// The poll for the table on top, when it lists pods or nodes: every 15 s
    /// while metrics are served (and at once for a table that was not the one
    /// polled last), else a probe every 60 s in case they are installed
    /// later. A failed probe shows nothing.
    fn poll_usage(&mut self, now: Instant) -> Vec<Effect> {
        let Some((view, kind, namespace, label_selector)) = self.usage_target() else { return Vec::new() };
        if self.registry.has_metrics() || self.probed {
            if self.usage_due.is_some_and(|(id, at)| id == view && now < at) {
                return Vec::new();
            }
            self.usage_due = Some((view, now + USAGE_EVERY));
        } else {
            if self.probe_due.is_some_and(|at| now < at) {
                return Vec::new();
            }
            self.probe_due = Some(now + PROBE_EVERY);
        }
        self.usage_generation += 1;
        vec![Effect::PollUsage { view, kind, namespace, label_selector, generation: self.usage_generation }]
    }

    /// The first poll of a table that was just loaded, if metrics are
    /// served: the columns shouldn't wait for the next tick.
    fn poll_usage_loaded(&mut self, id: ViewId) {
        let served = self.registry.has_metrics() || self.probed;
        if served
            && let Some((view, kind, namespace, label_selector)) = self.usage_target()
            && view == id
        {
            self.usage_generation += 1;
            self.usage_due = self.clock.map(|c| (id, c + USAGE_EVERY));
            let generation = self.usage_generation;
            self.queued.push(Effect::PollUsage { view: id, kind, namespace, label_selector, generation });
        }
    }

    /// What the view on top polls usage for, once its list is in (the poll
    /// must not compete with it): a pods or nodes table's, or Pulses' nodes
    /// tile's (by its watch's id). The id, kind, namespace and selector.
    fn usage_target(&self) -> Option<(ViewId, UsageKind, Option<String>, Option<String>)> {
        match self.views.last()? {
            View::Table(t) if t.model.loaded() => Some((t.id, usage_kind(t)?, t.namespace.clone(), usage_selector(t))),
            View::Pulses(p) => Some((p.nodes_loaded()?, UsageKind::Nodes, None, None)),
            _ => None,
        }
    }

    /// The rows of a table, or of a pulses tile, by its watch's id.
    fn model_by_id(&mut self, id: ViewId) -> Option<&mut TableModel> {
        if self.tile_feed(id).is_some() {
            return self.tile_feed(id).map(|f| &mut f.model);
        }
        self.table_by_id(id).map(|t| &mut t.model)
    }

    /// Moves the clock on to `at` (never back) and returns it.
    fn advance_clock(&mut self, at: Instant) -> Instant {
        let clock = self.clock.map_or(at, |c| c.max(at));
        self.clock = Some(clock);
        // What started before the first reading starts now.
        for a in &mut self.in_flight {
            a.started.get_or_insert(clock);
        }
        for v in &mut self.views {
            if let View::Table(t) = v {
                t.opened.get_or_insert(clock);
            }
        }
        clock
    }

    /// A long action started, or says what it's doing now.
    fn start_action(&mut self, id: u64, text: String) {
        match self.in_flight.iter_mut().find(|a| a.id == id) {
            Some(a) => a.text = text,
            None => self.in_flight.push(InFlight { id, text, started: self.clock }),
        }
        self.dirty = true;
    }

    fn finish_action(&mut self, id: u64) {
        let before = self.in_flight.len();
        self.in_flight.retain(|a| a.id != id);
        self.dirty |= self.in_flight.len() != before;
    }

    /// "⠹ draining node-a · evicted 7/11 · 14s", the newest action with
    /// how many more run; `None` while nothing does. The spinner turns
    /// with the action's own age, so only the clock moves it.
    pub fn progress_line(&self) -> Option<String> {
        let p = self.progress()?;
        Some(format!("{} {}{}", p.frame, p.text, p.tail))
    }

    /// The progress line in parts, so a narrow screen can cut the text
    /// and keep the time and count.
    pub fn progress(&self) -> Option<ProgressLine<'_>> {
        let newest = self.in_flight.last()?;
        let elapsed = match (self.clock, newest.started) {
            (Some(now), Some(started)) => now.saturating_duration_since(started),
            _ => Duration::ZERO,
        };
        let frame = SPINNER[(elapsed.as_secs() % SPINNER.len() as u64) as usize];
        let mut tail = format!(" · {}", elapsed_text(elapsed));
        if self.in_flight.len() > 1 {
            tail.push_str(&format!(" · +{} more", self.in_flight.len() - 1));
        }
        Some(ProgressLine { frame, text: &newest.text, tail })
    }

    fn table_by_id(&mut self, id: ViewId) -> Option<&mut TableView> {
        self.views.iter_mut().find_map(|v| match v {
            View::Table(t) if t.id == id => Some(t),
            _ => None,
        })
    }

    fn top_table(&mut self) -> Option<&mut TableView> {
        match self.views.last_mut() {
            Some(View::Table(t)) => Some(t),
            _ => None,
        }
    }

    // ---- keys -------------------------------------------------------------

    fn view_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let action = match self.top() {
            Some(View::Table(_)) | None => keymap::table(key),
            Some(View::Text(_)) => keymap::text(key),
            Some(View::Logs(_)) => keymap::logs(key),
            Some(View::Explain(_)) => keymap::explain(key),
            Some(View::Xray(_)) => keymap::xray(key),
            Some(View::Pulses(_)) => keymap::pulses(key),
        };
        let Some(action) = action else { return Vec::new() };
        match action {
            Action::Back if self.fullscreen_now() => self.fullscreen = false,
            Action::Compact => self.compact = !self.compact,
            Action::Fullscreen => self.fullscreen = !self.fullscreen_now(),
            // F is port-forward in tables, except an events table, a document.
            Action::PortForward if self.document_on_top() => self.fullscreen = !self.fullscreen_now(),
            Action::Quit => self.quit = true,
            Action::Command => return self.open_command_prompt(),
            Action::Help => {
                self.help_scroll.set(0);
                self.help = HelpState::default();
                self.overlay = Some(Overlay::Help);
            }
            _ => {
                return match self.top() {
                    Some(View::Table(_)) | None => self.table_action(action),
                    Some(View::Text(_)) => self.text_action(action),
                    Some(View::Logs(_)) => self.logs_action(action),
                    Some(View::Explain(_)) => self.explain_action(action),
                    Some(View::Xray(_)) => self.xray_action(action),
                    Some(View::Pulses(_)) => self.pulses_action(action),
                };
            }
        }
        Vec::new()
    }

    fn table_action(&mut self, action: Action) -> Vec<Effect> {
        if action == Action::Login {
            return self.exec_login();
        }
        let mode = self.top_table().map(|t| t.mode.clone());
        let keyed = match mode {
            Some(TableMode::AppHistory { .. }) => self.history_key(action),
            Some(TableMode::WorkloadHistory { .. }) => self.revision_key(action),
            Some(TableMode::Releases) => self.release_key(action),
            Some(TableMode::ReleaseHistory { .. }) => self.release_revision_key(action),
            _ => None,
        };
        if let Some(effects) = keyed {
            return effects;
        }
        if action == Action::Delete && self.top_table().is_some_and(|t| t.mode == TableMode::Contexts) {
            return self.delete_context();
        }
        // `r` (a restart elsewhere) reads the kubeconfig's contexts again.
        if action == Action::Restart && self.top_table().is_some_and(|t| t.mode == TableMode::Contexts) {
            return vec![Effect::ReadContexts];
        }
        if self.top_table().is_some_and(|t| t.mode == TableMode::Forwards) {
            match action {
                // Stopping changes nothing in the cluster: no confirmation,
                // and allowed read-only.
                Action::Delete => {
                    let id = self.selected().and_then(|(_, r)| r.key.parse().ok());
                    return id.map(Effect::StopForward).into_iter().collect();
                }
                Action::Kill
                | Action::Edit
                | Action::ShellOrScale
                | Action::Restart
                | Action::HardRefresh
                | Action::Cordon
                | Action::Trigger
                | Action::Rollback
                | Action::PortForward => return Vec::new(),
                _ => {}
            }
        }
        // An Argo Rollout's `p`, `ctrl-p`, `a` and `r`: in its table, or its
        // row among an app's resources.
        if let Some(rollout_action) = rollout_action(action)
            && self.selected().is_some_and(|(t, row)| is_rollout_row(t, &row))
        {
            return self.rollout_key(rollout_action);
        }
        // A key the grid doesn't offer for this kind does nothing but say so.
        if let Some(t) = self.top_table().filter(|t| t.mode == TableMode::Resource) {
            let kk = crate::ui::help::KindKeys::of(&t.kind);
            let why = match action {
                Action::Kill if !kk.kill => Some("kill works on pods"),
                Action::JumpToOwner if !kk.owner => Some("this kind has no owner to jump to"),
                Action::Events if !kk.explain => Some("events have no events"),
                Action::Explain if !kk.explain => Some("an event has nothing to explain"),
                _ => None,
            };
            if let Some(why) = why {
                self.flash_info(why);
                return Vec::new();
            }
        }
        let page = self.page.max(1) as isize;
        let resource_table = self.top_table().is_none_or(|t| t.mode == TableMode::Resource);
        // A release's revisions too: two marked are compared.
        let markable =
            resource_table || self.top_table().is_some_and(|t| matches!(t.mode, TableMode::ReleaseHistory { .. }));
        let refused = self.top_table().is_some_and(|t| matches!(t.health, WatchHealth::Forbidden { .. }));
        let model = self.top_table().map(|t| &mut t.model);
        match action {
            Action::Back => {
                if let Some(m) = model.filter(|m| m.filter().is_some()) {
                    m.set_filter("");
                } else if self.top_table().is_some_and(|t| t.label_filter.is_some()) {
                    return self.set_label_filter(None);
                } else if let Some(m) = self.top_table().map(|t| &mut t.model).filter(|m| m.faults_only()) {
                    m.set_faults_only(false);
                } else {
                    return self.back();
                }
            }
            Action::Up => model.into_iter().for_each(|m| m.move_by(-1)),
            Action::Down => model.into_iter().for_each(|m| m.move_by(1)),
            Action::PageUp => model.into_iter().for_each(|m| m.move_by(-page)),
            Action::PageDown => model.into_iter().for_each(|m| m.move_by(page)),
            Action::Top => model.into_iter().for_each(|m| m.move_to(0)),
            Action::Bottom => model.into_iter().for_each(TableModel::move_to_end),
            // The table clamps the offset as it draws.
            Action::ColumnsRight | Action::ColumnsLeft | Action::ColumnsEnd | Action::ColumnsStart => {
                if let Some(t) = self.top_table() {
                    t.col_offset = match action {
                        Action::ColumnsRight if t.hidden_cols.1 => t.col_offset + 1,
                        Action::ColumnsLeft => t.col_offset.saturating_sub(1),
                        Action::ColumnsEnd => usize::MAX,
                        Action::ColumnsStart => 0,
                        _ => t.col_offset,
                    };
                }
            }
            Action::Filter => {
                let current = model.and_then(|m| m.filter()).map(|f| f.raw.clone()).unwrap_or_default();
                self.prompt = Some(Prompt::filter(&current));
            }
            Action::Faults => {
                if let Some(m) = model {
                    m.set_faults_only(!m.faults_only());
                }
            }
            Action::SortName => model.into_iter().for_each(|m| m.sort_by(SortKey::Name)),
            Action::SortNamespace => {
                if let Some(t) = self.top_table().filter(|t| t.shows_namespace()) {
                    t.model.sort_by(SortKey::Namespace);
                }
            }
            Action::SortAge | Action::SortStatus => {
                if let Some(m) = model {
                    let col = if action == Action::SortAge {
                        // The creation-time AGE column, else the first time column.
                        m.column("AGE").or_else(|| m.columns.columns.iter().position(|c| c.kind == ColKind::Age))
                    } else {
                        m.column("STATUS").or_else(|| m.column("STATE"))
                    };
                    match col {
                        Some(c) => m.sort_by(SortKey::Column(c)),
                        None => self.flash_info("no such column here"),
                    }
                }
            }
            Action::SortCpu | Action::SortMem => {
                let name = if action == Action::SortCpu { "CPU" } else { "MEM" };
                // Columns that are not drawn (no metrics) don't count.
                match model.and_then(|m| m.has_usage().then(|| m.column(name)).flatten().map(|c| (m, c))) {
                    Some((m, c)) => m.sort_by(SortKey::Column(c)),
                    None => self.flash_info(format!("no {name} column here")),
                }
            }
            Action::Namespace(n) => return self.switch_namespace(n),
            Action::Enter => return self.enter(),
            Action::Yaml => return self.open_text(TextKind::Yaml { reveal: false }),
            Action::Describe => return self.open_text(TextKind::Describe),
            Action::Logs => return self.logs_for_selection(false),
            Action::PreviousLogs => return self.logs_for_selection(true),
            Action::Explain => return self.open_explain(),
            Action::Xray => return self.open_xray_selected(),
            // Only in an app's resources; elsewhere nothing.
            Action::Drift => return self.open_drift().unwrap_or_default(),
            Action::HistoryBack => return self.history_back(),
            Action::HistoryForward => return self.history_forward(),
            Action::HistoryToggle => return self.history_toggle(),
            Action::Events => return self.events_for_selection(),
            Action::JumpToOwner => return self.jump_to_owner(),
            Action::History => return self.history_for_selection(),
            Action::Copy => {
                let copy = |r: RowRef| Effect::Copy { text: r.name.clone(), note: None };
                return self.selected().map(|(_, r)| copy(r)).into_iter().collect();
            }
            // Not a change to the cluster: allowed read-only.
            Action::PortForward => return self.plan_forward(),
            // Marks are for resource lists (and a release's revisions), not
            // contexts or containers.
            Action::Mark | Action::MarkRange | Action::ClearMarks if !markable => {}
            // A refused table's rows are out of sight.
            Action::Mark | Action::MarkRange if refused => {}
            Action::Mark => model.into_iter().for_each(TableModel::toggle_mark),
            Action::MarkRange => model.into_iter().for_each(TableModel::mark_range),
            Action::ClearMarks => model.into_iter().for_each(TableModel::clear_marks),
            Action::Browse => return self.browse_pvc(),
            // An Argo CD Application's alone.
            Action::HardRefresh if !self.top_table().is_some_and(|t| t.kind.is("argoproj.io", "applications")) => {}
            Action::Delete
            | Action::Kill
            | Action::Edit
            | Action::ShellOrScale
            | Action::Restart
            | Action::HardRefresh
            | Action::Cordon
            | Action::Trigger
            | Action::Rollback => {
                return self.write_action(action);
            }
            _ => {}
        }
        Vec::new()
    }

    /// Delete, edit, shell, scale, restart: never in read-only mode, never
    /// against a guardrail's deny, and the destructive ones only after a
    /// confirmation.
    fn write_action(&mut self, action: Action) -> Vec<Effect> {
        if self.readonly {
            self.flash_warn("read-only mode: changes are disabled");
            return Vec::new();
        }
        let Some((t, row)) = self.selected() else { return Vec::new() };
        let (kind, mode) = (t.kind.clone(), t.mode.clone());
        let rollout_row = is_rollout_row(t, &row);
        let ns = (!row.namespace.is_empty()).then(|| row.namespace.clone());
        let target = match &mode {
            TableMode::Resource => ObjectRef { kind: kind.clone(), namespace: ns.clone(), name: row.name.clone() },
            TableMode::Containers { pod } => ObjectRef { kind: kind.clone(), namespace: ns.clone(), name: pod.clone() },
            TableMode::AppResources { .. } => {
                // A Rollout's row refuses scale and rollback as its table does.
                match rollout_unavailable(action).filter(|_| rollout_row) {
                    Some(why) => self.flash_warn(why),
                    None => self.flash_info("changes are made from the object's own table"),
                }
                return Vec::new();
            }
            TableMode::Contexts
            | TableMode::Forwards
            | TableMode::AppHistory { .. }
            | TableMode::WorkloadHistory { .. }
            | TableMode::Releases
            | TableMode::ReleaseHistory { .. } => return Vec::new(),
        };
        let workload = |k: &ResourceKind| {
            k.group == "apps" && ["deployments", "statefulsets", "replicasets"].contains(&k.plural.as_str())
        };
        match action {
            // Promote, abort and retry are what a Rollout wants; what is
            // built for Deployments mustn't be applied to one by mistake.
            Action::ShellOrScale | Action::Rollback if kind.is("argoproj.io", "rollouts") => {
                rollout_unavailable(action).into_iter().for_each(|why| self.flash_warn(why));
            }
            Action::Restart | Action::HardRefresh | Action::ShellOrScale | Action::Trigger
                if kind.is("argoproj.io", "applications") =>
            {
                let Some(action) = app_action(action) else { return Vec::new() };
                // The watched row first: a sync under way needs no fetch to refuse one.
                let last = t.model.column("LAST SYNC").and_then(|c| row.cells.get(c));
                if action == argo::AppAction::Sync
                    && last.is_some_and(|l| l.starts_with("Running") || l.starts_with("Terminating"))
                {
                    self.flash_warn(argo::already_running(&target.name));
                    return Vec::new();
                }
                return self.plan_app_action(target, action);
            }
            Action::Delete | Action::Kill => {
                let force = action == Action::Kill;
                let verb = if force { "Kill" } else { "Delete" };
                if let TableMode::Containers { .. } = mode {
                    self.flash_info("a container can't be deleted on its own; delete its pod");
                    return Vec::new();
                }
                if !kind.can("delete") {
                    self.flash_error(format!("{} can't be deleted", kind.plural));
                    return Vec::new();
                }
                let marked = self.selected().map(|(t, _)| t.model.marked_rows()).unwrap_or_default();
                let targets: Vec<ObjectRef> = if marked.is_empty() {
                    vec![target]
                } else {
                    marked
                        .iter()
                        .map(|r| ObjectRef {
                            kind: kind.clone(),
                            namespace: (!r.namespace.is_empty()).then(|| r.namespace.clone()),
                            name: r.name.clone(),
                        })
                        .collect()
                };
                let namespaces: Vec<Option<&str>> = targets.iter().map(guard_scope).collect();
                let action = if force { GuardAction::Kill } else { GuardAction::Delete };
                let Some(typed) = self.guard(action, &kind, &namespaces) else { return Vec::new() };
                // Several targets: their count is what's typed.
                let typed = typed.then(|| match &targets[..] {
                    [one] => one.name.clone(),
                    _ => targets.len().to_string(),
                });
                let grace = if force { " (grace period 0)" } else { "" };
                let mut lines = if let [one] = &targets[..] {
                    vec![format!("{verb} {}?{grace}", one.label())]
                } else {
                    let mut lines = vec![format!("{verb} {} {}?{grace}", targets.len(), kind.plural)];
                    lines.extend(targets.iter().take(MAX_LISTED).map(|t| match &t.namespace {
                        Some(ns) => format!("{ns}/{}", t.name),
                        None => t.name.clone(),
                    }));
                    if targets.len() > MAX_LISTED {
                        lines.push(format!("…and {} more", targets.len() - MAX_LISTED));
                    }
                    lines
                };
                if kind.is("", "namespaces") {
                    lines.push("Everything in the namespace is deleted with it.".into());
                }
                // One object: whether Argo CD will put it back (the one marked, else the one selected).
                let tracked = match &marked[..] {
                    [] => row.tracked_app.as_ref(),
                    [one] => one.tracked_app.as_ref(),
                    _ => None,
                };
                let lookup = match &targets[..] {
                    [one] => self.managed_lookup(one, tracked),
                    _ => None,
                };
                let confirm = confirmation(verb, lines, verb, typed, Pending::DeleteMany { targets, force });
                return self.confirm_change(action, lookup, confirm);
            }
            Action::Edit => return self.edit(target, row.tracked_app.as_ref()),
            Action::Restart if kind.is("", "nodes") => {
                // A drain: checked before the plan, so a denied one asks
                // the cluster nothing.
                if self.guard_one(GuardAction::Drain, &target).is_none() {
                    return Vec::new();
                }
                let Some(pods_kind) = self.registry.lookup("po").cloned() else {
                    self.flash_error("pods aren't known to this cluster");
                    return Vec::new();
                };
                return vec![Effect::PlanDrain { node: row.name.clone(), pods_kind: Box::new(pods_kind) }];
            }
            Action::Cordon if kind.is("", "nodes") => {
                let status = t.model.column("STATUS").and_then(|c| row.cells.get(c));
                let on = !status.is_some_and(|s| s.contains("SchedulingDisabled"));
                let (verb, line) = if on {
                    ("Cordon", "No new pods are scheduled on it; the ones running stay.")
                } else {
                    ("Uncordon", "New pods can be scheduled on it again.")
                };
                let Some(typed) = self.guard_one(GuardAction::Cordon, &target) else { return Vec::new() };
                let lines = vec![format!("{verb} node {}?", row.name), line.into()];
                self.confirm(verb, lines, verb, typed, Pending::Cordon { node: row.name.clone(), on });
            }
            Action::Cordon => self.flash_warn("u works on nodes only (cordon or uncordon)"),
            Action::Trigger if kind.is("batch", "cronjobs") => {
                let Some(typed) = self.guard_one(GuardAction::Trigger, &target) else { return Vec::new() };
                let Some(jobs_kind) = self.registry.lookup_kind("batch", "Job").cloned() else {
                    self.flash_error("jobs aren't known to this cluster");
                    return Vec::new();
                };
                let lines =
                    vec![format!("Trigger {} now?", target.label()), "It runs once, outside its schedule.".into()];
                self.confirm("Trigger", lines, "Trigger", typed, Pending::Trigger { target, jobs_kind });
            }
            Action::Trigger => self.flash_warn("t works on cronjobs only (run one now)"),
            Action::Rollback if kind.is("apps", "deployments") => {
                if self.guard_one(GuardAction::Rollback, &target).is_none() {
                    return Vec::new();
                }
                let Some(replicasets_kind) = self.registry.lookup_kind("apps", "ReplicaSet").cloned() else {
                    self.flash_error("replicasets aren't known to this cluster");
                    return Vec::new();
                };
                let argo = self.managed_lookup(&target, row.tracked_app.as_ref()).map(Box::new);
                return vec![Effect::PlanRollback {
                    target: Box::new(target),
                    replicasets_kind: Box::new(replicasets_kind),
                    argo,
                }];
            }
            Action::Rollback => self.flash_warn("ctrl-l works on deployments only (roll back)"),
            Action::Restart => {
                if !(kind.group == "apps"
                    && ["deployments", "statefulsets", "daemonsets"].contains(&kind.plural.as_str()))
                {
                    self.flash_warn("r works on deployments, statefulsets and daemonsets (restart) or nodes (drain)");
                    return Vec::new();
                }
                let Some(typed) = self.guard_one(GuardAction::Restart, &target) else { return Vec::new() };
                let lines = vec![format!("Restart {}?", target.label()), "Its pods are replaced by new ones.".into()];
                let lookup = self.managed_lookup(&target, row.tracked_app.as_ref());
                let confirm = confirmation("Restart", lines, "Restart", typed, Pending::Restart(target));
                return self.confirm_change(GuardAction::Restart, lookup, confirm);
            }
            Action::ShellOrScale if kind.is("", "pods") => {
                // In a pod's containers, the one selected.
                let containers = match &mode {
                    TableMode::Containers { .. } => vec![row.name.clone()],
                    _ => row.containers.to_vec(),
                };
                let (namespace, pod) = (row.namespace.clone(), target.name.clone());
                return match self.guard_one(GuardAction::Shell, &target) {
                    None => Vec::new(),
                    Some(None) => self.shell(namespace, pod, containers),
                    Some(typed) => {
                        let lines = vec![format!("Open a shell in {}?", target.label())];
                        self.confirm("Shell", lines, "Shell", typed, Pending::Shell { namespace, pod, containers });
                        Vec::new()
                    }
                };
            }
            Action::ShellOrScale if workload(&kind) => {
                let current = current_replicas(&kind, &row, &t.model);
                // The name, if a guardrail wants it, is asked for at the
                // confirmation that follows.
                if self.guard_one(GuardAction::Scale, &target).is_none() {
                    return Vec::new();
                }
                self.overlay = Some(Overlay::Input(Input {
                    title: format!("Scale {}", target.label()),
                    label: "replicas".into(),
                    input: current.map(|c| c.to_string()).unwrap_or_default(),
                    error: None,
                    action: InputFor::Scale { target, current, tracked: row.tracked_app.clone() },
                }));
            }
            Action::ShellOrScale => self.flash_warn(
                "s works on pods and containers (shell) or deployments, statefulsets and replicasets (scale)",
            ),
            _ => {}
        }
        Vec::new()
    }

    /// Fetches the Application to confirm `action` on it as it is now,
    /// unless a guardrail denies it. Read-only is refused before this.
    pub(super) fn plan_app_action(&mut self, target: ObjectRef, action: argo::AppAction) -> Vec<Effect> {
        if self.guard_one(guard_action(action), &target).is_none() {
            return Vec::new();
        }
        vec![Effect::PlanAppAction { target: Box::new(target), action }]
    }

    /// The fetched Application: refused if it can't be done as it is now
    /// (a sync while one runs), else confirmed.
    fn confirm_app_action(&mut self, target: ObjectRef, action: argo::AppAction, app: &kube::core::DynamicObject) {
        if let Some(why) = argo::app_refusal(action, app) {
            self.flash_warn(why);
            return;
        }
        let Some(typed) = self.guard_one(guard_action(action), &target) else { return };
        let (title, line) = match action {
            argo::AppAction::Refresh => ("Refresh", None),
            argo::AppAction::HardRefresh => ("Hard refresh", Some("The manifests are generated again, not cached.")),
            argo::AppAction::Sync => ("Sync", None),
            argo::AppAction::Terminate => ("Terminate", None),
        };
        let mut lines = vec![argo::app_confirmation(action, app)];
        lines.extend(line.map(str::to_owned));
        let patch = argo::app_patch(action, app);
        // Asked from the app's explain, a refresh is looked at again there.
        let refresh = matches!(action, argo::AppAction::Refresh | argo::AppAction::HardRefresh);
        let explain = match self.views.last() {
            Some(View::Explain(e)) if refresh && e.target == target => Some(e.id),
            _ => None,
        };
        self.confirm(title, lines, title, typed, Pending::AppAction { target, action, patch, explain });
    }

    /// `p`, `ctrl-p`, `a` or `r` on the selected Rollout (in its table, or
    /// a row of an app's resources): never read-only; one in another
    /// cluster, or not there yet, says so.
    fn rollout_key(&mut self, action: argo::RolloutAction) -> Vec<Effect> {
        if self.readonly {
            self.flash_warn("read-only mode: changes are disabled");
            return Vec::new();
        }
        let Some((t, row)) = self.selected() else { return Vec::new() };
        let own = match &t.mode {
            TableMode::Resource => Some(ObjectRef {
                kind: t.kind.clone(),
                namespace: (!row.namespace.is_empty()).then(|| row.namespace.clone()),
                name: row.name.clone(),
            }),
            TableMode::AppResources { .. } => None,
            TableMode::Containers { .. }
            | TableMode::Contexts
            | TableMode::Forwards
            | TableMode::AppHistory { .. }
            | TableMode::WorkloadHistory { .. }
            | TableMode::Releases
            | TableMode::ReleaseHistory { .. } => {
                return Vec::new();
            }
        };
        let target = match own {
            Some(target) => target,
            None => match self.managed_target() {
                Some((target, _)) => target,
                None => return Vec::new(),
            },
        };
        self.plan_rollout_action(target, action)
    }

    /// Fetches the Rollout to confirm `action` on it as it is now, unless a
    /// guardrail denies it. Read-only is refused before this.
    pub(super) fn plan_rollout_action(&mut self, target: ObjectRef, action: argo::RolloutAction) -> Vec<Effect> {
        if self.guard_one(rollout_guard(action), &target).is_none() {
            return Vec::new();
        }
        vec![Effect::PlanRolloutAction { target: Box::new(target), action }]
    }

    /// The fetched Rollout: refused if the action doesn't apply to it as it
    /// is now, else confirmed with the question its state asks. In its
    /// explain, `r` is also the report's refresh key: a retry refused there
    /// (nothing aborted) gathers the report again.
    fn confirm_rollout_action(
        &mut self,
        target: ObjectRef,
        action: argo::RolloutAction,
        ro: &kube::core::DynamicObject,
    ) -> Vec<Effect> {
        let explain = match self.views.last() {
            Some(View::Explain(e)) if e.target == target => Some(e.id),
            _ => None,
        };
        if let Some(why) = argo::rollout_refusal(action, ro) {
            self.flash_warn(why);
            return match explain {
                Some(view) if action == argo::RolloutAction::Retry => self.explain_again(view),
                _ => Vec::new(),
            };
        }
        let Some(typed) = self.guard_one(rollout_guard(action), &target) else { return Vec::new() };
        let title = match action {
            argo::RolloutAction::Promote => "Promote",
            argo::RolloutAction::PromoteFull => "Full promote",
            argo::RolloutAction::Abort => "Abort",
            argo::RolloutAction::Retry => "Retry",
        };
        let confirmed = argo::rollout_confirm(action, ro);
        // Asked from its explain: looked at again there afterwards.
        let lines = vec![confirmed.clone()];
        self.confirm(title, lines, title, typed, Pending::RolloutAction { target, action, confirmed, explain });
        Vec::new()
    }

    /// `typed`: what a guardrail wants typed before `yes` works.
    fn confirm(&mut self, title: &str, lines: Vec<String>, yes: &str, typed: Option<String>, action: Pending) {
        self.overlay = Some(Overlay::Confirm(confirmation(title, lines, yes, typed, action)));
    }

    /// What to ask before a change to `target`, whose tracking names Argo
    /// CD app `tracked`: nothing when the cluster has no Argo CD, nothing
    /// tracks it, or it's a pod (Argo CD manages what makes it).
    fn managed_lookup(&self, target: &ObjectRef, tracked: Option<&String>) -> Option<ManagedLookup> {
        if target.kind.is("", "pods") || !self.registry.has_applications() {
            return None;
        }
        let apps_kind = self.registry.lookup_kind("argoproj.io", "Application")?.clone();
        Some(ManagedLookup { apps_kind, tracked: tracked?.clone(), target: target.clone() })
    }

    /// Opens `confirm` for `action`; when `lookup` asks something of Argo CD
    /// first, once it has answered (in at most a second).
    fn confirm_change(&mut self, action: GuardAction, lookup: Option<ManagedLookup>, confirm: Confirm) -> Vec<Effect> {
        match lookup {
            Some(lookup) => {
                vec![Effect::ConfirmManaged { lookup: Box::new(lookup), action, confirm: Box::new(confirm) }]
            }
            None => {
                self.overlay = Some(Overlay::Confirm(confirm));
                Vec::new()
            }
        }
    }

    /// Consults the guardrails before `action` on `resource` objects in each
    /// of `namespaces` (`None` for a cluster-scoped one). A deny is flashed
    /// and gives `None`; otherwise whether the dialog needs something typed.
    fn guard(&mut self, action: GuardAction, kind: &ResourceKind, namespaces: &[Option<&str>]) -> Option<bool> {
        let mut typed = false;
        let names = kind.names();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        for ns in namespaces {
            match evaluate(&self.settings.guardrails, &self.info.context, *ns, &names, action) {
                Verdict::Allow => {}
                Verdict::TypeName => typed = true,
                Verdict::Deny(reason) => {
                    self.flash_warn(format!("blocked by guardrail: {reason}"));
                    return None;
                }
            }
        }
        Some(typed)
    }

    /// [`Self::guard`] for one object: the name to type, if any.
    fn guard_one(&mut self, action: GuardAction, target: &ObjectRef) -> Option<Option<String>> {
        let typed = self.guard(action, &target.kind, &[guard_scope(target)])?;
        Some(typed.then(|| target.name.clone()))
    }

    /// `e`: straight to the editor, unless a guardrail wants the name
    /// typed. `tracked`: the Argo CD app the object's tracking names.
    fn edit(&mut self, target: ObjectRef, tracked: Option<&String>) -> Vec<Effect> {
        match self.guard_one(GuardAction::Edit, &target) {
            None => Vec::new(),
            Some(None) => vec![self.edit_effect(target)],
            Some(typed) => {
                let lines = vec![format!("Edit {}?", target.label())];
                let lookup = self.managed_lookup(&target, tracked);
                let confirm = confirmation("Edit", lines, "Edit", typed, Pending::Edit(target));
                self.confirm_change(GuardAction::Edit, lookup, confirm)
            }
        }
    }

    /// The editor on `target`, with Argo CD's Applications to look up
    /// which app manages it, when the cluster serves them.
    fn edit_effect(&self, target: ObjectRef) -> Effect {
        // Pods are never managed by an app themselves: no lookup, no wait.
        let apps_kind = self
            .registry
            .lookup_kind("argoproj.io", "Application")
            .filter(|_| self.registry.has_applications() && !target.kind.is("", "pods"));
        Effect::Edit(Box::new(target), apps_kind.cloned().map(Box::new))
    }

    /// A shell in the pod's one container, or a pick of its containers.
    fn shell(&mut self, namespace: String, pod: String, containers: Vec<String>) -> Vec<Effect> {
        if containers.len() > 1 {
            self.overlay = Some(Overlay::Pick(Picker {
                title: format!("Shell in {pod}: which container?"),
                items: containers,
                selected: 0,
                action: PickFor::Shell { namespace, pod },
            }));
            return Vec::new();
        }
        vec![Effect::Shell(LogTarget { namespace, pod, container: containers.into_iter().next() })]
    }

    /// `b`: on a PVC in its own table, asks where a helper pod can run;
    /// anywhere else, nothing. Refused in read-only and by a guardrail
    /// before anything is asked of the cluster.
    fn browse_pvc(&mut self) -> Vec<Effect> {
        let Some((t, row)) = self.selected() else { return Vec::new() };
        if t.mode != TableMode::Resource || !t.kind.is("", "persistentvolumeclaims") {
            return Vec::new();
        }
        let target = ObjectRef { kind: t.kind.clone(), namespace: Some(row.namespace.clone()), name: row.name.clone() };
        if self.readonly {
            self.flash_warn("read-only mode: changes are disabled");
            return Vec::new();
        }
        if self.guard_one(GuardAction::Browse, &target).is_none() {
            return Vec::new();
        }
        vec![Effect::PreparePvcBrowse { namespace: row.namespace.clone(), pvc: row.name.clone() }]
    }

    /// The plan for `b` is in: asks, with the image and root mode of the
    /// settings now, which the dialog names and the pod then uses. Read-only
    /// and the guardrails are checked again: either may have changed since.
    fn confirm_browse(&mut self, namespace: String, pvc: String, placement: Placement, name: String) {
        if self.readonly {
            self.flash_warn("read-only mode: changes are disabled");
            return;
        }
        let Some(kind) = self.registry.lookup_kind("", "PersistentVolumeClaim").cloned() else {
            self.flash_error("persistentvolumeclaims aren't known to this cluster");
            return;
        };
        let target = ObjectRef { kind, namespace: Some(namespace.clone()), name: pvc.clone() };
        let Some(typed) = self.guard_one(GuardAction::Browse, &target) else { return };
        let (image, root) = (self.settings.pvc_browser_image.clone(), self.settings.pvc_browser_root);
        let node = match &placement {
            Placement::Node(node) => node.as_str(),
            Placement::Any => "any node",
        };
        let as_root = if root { " as root" } else { "" };
        let lines = vec![format!(
            "Browse PVC {namespace}/{pvc}? Starts pod {name} on {node} with image {image}{as_root}, \
             volume read-only; deleted when you leave."
        )];
        let pending = Pending::BrowsePvc { namespace, pvc, image, root, placement, name };
        self.confirm("Browse", lines, "Browse", typed, pending);
    }

    /// Whether the user is in a dialog or typing: a late answer mustn't
    /// replace what they're doing.
    fn busy(&self) -> bool {
        self.overlay.is_some() || self.prompt.is_some()
    }

    fn confirm_rollback(&mut self, target: ObjectRef, plan: RollbackTarget, managed: Option<&argo::managed::Managed>) {
        let Some(typed) = self.guard_one(GuardAction::Rollback, &target) else { return };
        let lines = vec![
            format!("Roll {} back to revision {}?", target.label(), plan.revision),
            format!("images: {}", plan.images.join(", ")),
        ];
        let pending =
            Pending::Rollback { target, current: plan.current, revision: plan.revision, template: plan.template };
        let confirm = confirmation("Roll back", lines, "Roll back", typed, pending);
        self.overlay = Some(Overlay::Confirm(with_managed(confirm, GuardAction::Rollback, managed)));
    }

    fn confirm_drain(&mut self, node: String, plan: DrainPlan) {
        let Some(pods_kind) = self.registry.lookup("po").cloned() else {
            self.flash_error("pods aren't known to this cluster");
            return;
        };
        let Some(nodes_kind) = self.registry.lookup("nodes").cloned() else {
            self.flash_error("nodes aren't known to this cluster");
            return;
        };
        let Some(typed) = self.guard(GuardAction::Drain, &nodes_kind, &[None]) else { return };
        let typed = typed.then(|| node.clone());
        let mut lines =
            vec![format!("Drain node {node}?"), format!("cordon it, then evict {}", count(plan.evict.len(), "pod"))];
        lines.extend(plan.evict.iter().take(MAX_LISTED).map(|(ns, name, _)| format!("{ns}/{name}")));
        if plan.evict.len() > MAX_LISTED {
            lines.push(format!("…and {} more", plan.evict.len() - MAX_LISTED));
        }
        if !plan.finished.is_empty() {
            lines.push(format!("removes {}", count(plan.finished.len(), "finished pod")));
        }
        if let Some(skipped) = plan.skipped() {
            lines.push(format!("skips {skipped}"));
        }
        if plan.emptydir > 0 {
            lines.push(if plan.emptydir == 1 {
                "1 pod uses emptyDir: its data is lost".to_owned()
            } else {
                format!("{} pods use emptyDir: their data is lost", plan.emptydir)
            });
        }
        if plan.unmanaged > 0 {
            lines.push(if plan.unmanaged == 1 {
                "1 pod has no controller: it won't come back".to_owned()
            } else {
                format!("{} pods have no controller: they won't come back", plan.unmanaged)
            });
        }
        self.confirm("Drain", lines, "Drain", typed, Pending::Drain { node, pods_kind });
    }

    fn text_action(&mut self, action: Action) -> Vec<Effect> {
        if let Some(effects) = self.helm_doc_key(action) {
            return effects;
        }
        let Some(View::Text(t)) = self.views.last_mut() else { return Vec::new() };
        let page = t.height.max(1) as isize;
        match action {
            Action::Back => {
                if t.search.is_some() {
                    t.search = None;
                } else {
                    return self.back();
                }
            }
            Action::Up => t.scroll(-1),
            Action::Down => t.scroll(1),
            Action::PageUp => t.scroll(-page),
            Action::PageDown => t.scroll(page),
            Action::Top => t.top = 0,
            Action::Bottom => t.scroll(isize::MAX / 2),
            Action::Wrap => t.wrap = !t.wrap,
            Action::Next => t.jump(1),
            Action::Prev => t.jump(-1),
            Action::Filter => {
                let current = t.search.as_ref().map(|s| s.raw.clone()).unwrap_or_default();
                self.prompt = Some(Prompt::filter(&current));
            }
            Action::Refresh if t.what == TextKind::Drift => return vec![self.refetch()],
            // What it shows isn't an object to edit.
            Action::Edit if matches!(t.what, TextKind::Drift | TextKind::WhatsNew | TextKind::CanI) => {}
            // The file, not the cluster: read-only mode doesn't apply.
            Action::Edit if t.what == TextKind::Config => match &self.config_path {
                Some(path) => return vec![Effect::EditConfig { path: path.clone() }],
                None => self.flash_warn("no config file: neither HOME nor XDG_CONFIG_HOME is set"),
            },
            Action::Edit => {
                if self.readonly {
                    self.flash_warn("read-only mode: changes are disabled");
                    return Vec::new();
                }
                let target = t.target.clone();
                return self.edit(target, None);
            }
            Action::Reveal => {
                let is_secret = t.target.kind.is("", "secrets");
                match t.what {
                    TextKind::Yaml { reveal: false } if is_secret => {
                        let (id, label) = (t.id, t.target.label());
                        self.overlay = Some(Overlay::Confirm(Confirm {
                            title: "Reveal secret".into(),
                            lines: vec![
                                format!("Show the decoded values of {label}?"),
                                "They stay on screen until you leave this view.".into(),
                            ],
                            yes: "Reveal".into(),
                            focus_yes: false,
                            typed: None,
                            input: String::new(),
                            action: Pending::Reveal { view: id },
                        }));
                    }
                    TextKind::Yaml { reveal: true } => {
                        t.what = TextKind::Yaml { reveal: false };
                        return vec![self.refetch()];
                    }
                    _ => self.flash_warn("x works in a Secret's YAML only (reveal its values)"),
                }
            }
            _ => {}
        }
        Vec::new()
    }

    fn logs_action(&mut self, action: Action) -> Vec<Effect> {
        let Some(View::Logs(l)) = self.views.last_mut() else { return Vec::new() };
        let page = l.height.max(1) as isize;
        let visible = l.lines.iter().filter(|x| l.visible(x)).count();
        let last_top = visible.saturating_sub(l.height.max(1));
        // Where the view is: while following, the last frame put its top
        // line in `top` (with wrapping, below `last_top`).
        let pause_here = |l: &mut LogView| {
            if l.follow {
                l.top = l.top.max(last_top).min(visible.saturating_sub(1));
                l.pause();
            }
        };
        let scroll = |l: &mut LogView, delta: isize| {
            if l.follow && delta < 0 {
                pause_here(l);
                // The first step up only pauses, so nothing jumps.
                if delta == -1 {
                    return;
                }
            }
            let from = if l.follow { last_top } else { l.top };
            l.top = (from as isize + delta).clamp(0, last_top.max(from) as isize) as usize;
            // Scrolling to the end resumes following, as a terminal does.
            if delta > 0 && l.top >= last_top {
                l.resume();
            }
        };
        match action {
            Action::Back => {
                if l.filter.is_some() {
                    l.clear_filter();
                } else {
                    return self.back();
                }
            }
            Action::Up => scroll(l, -1),
            Action::Down => scroll(l, 1),
            Action::PageUp => scroll(l, -page),
            Action::PageDown => scroll(l, page),
            Action::Top => {
                l.pause();
                l.top = 0;
            }
            Action::Bottom => l.resume(),
            Action::Follow => {
                if l.follow {
                    pause_here(l);
                } else {
                    l.resume();
                }
            }
            Action::Timestamps => l.timestamps = !l.timestamps,
            Action::Wrap => l.wrap = !l.wrap,
            Action::Json => l.json = !l.json,
            // A paused view stays paused: `+N new` recounts with it.
            Action::Severity => l.toggle_severe(),
            // A paused view keeps its top line, as with `!`.
            Action::Container => l.cycle_container(),
            Action::Since(n) => {
                if l.previous {
                    self.flash_warn("time windows don't apply to previous logs".to_owned());
                    return Vec::new();
                }
                let window = n.checked_sub(1).and_then(|i| LOG_WINDOWS.get(i as usize)).copied();
                // Already on the tail: keep the scrollback.
                if window.is_none() && l.window.is_none() {
                    return Vec::new();
                }
                let old = l.id;
                let (target, containers) = (l.target.clone(), l.containers.clone());
                let id = self.next_id();
                let Some(View::Logs(l)) = self.views.last_mut() else { return Vec::new() };
                l.reopen(id, window);
                let opts = log_opts(false, window);
                let open = if containers.is_empty() {
                    Effect::Logs { view: id, target, opts }
                } else {
                    Effect::AllLogs { view: id, target, containers, opts }
                };
                return vec![Effect::Unwatch(old), open];
            }
            Action::Filter => {
                let current = l.filter.as_ref().map(|f| f.raw.clone()).unwrap_or_default();
                self.prompt = Some(Prompt::filter(&current));
            }
            _ => {}
        }
        Vec::new()
    }

    fn help_key(&mut self, key: KeyEvent) {
        let reset = |app: &mut Self| app.help_scroll.set(0);
        if self.help.typing {
            match key.code {
                KeyCode::Esc => {
                    self.help.query.clear();
                    self.help.typing = false;
                    reset(self);
                }
                KeyCode::Enter => self.help.typing = false,
                KeyCode::Backspace => {
                    self.help.query.pop();
                    reset(self);
                }
                KeyCode::Char(ch) if !key.modifiers.contains(KeyModifiers::CONTROL) => {
                    if self.help.query.chars().count() < MAX_TYPED {
                        self.help.query.push(ch);
                    }
                    reset(self);
                }
                _ => {}
            }
            return;
        }
        let scroll = self.help_scroll.get();
        match key.code {
            KeyCode::Esc if !self.help.query.is_empty() => {
                self.help.query.clear();
                reset(self);
            }
            KeyCode::Esc | KeyCode::Char('?' | 'q') | KeyCode::Enter => self.overlay = None,
            KeyCode::Char('/') => self.help.typing = true,
            KeyCode::Char(']') => self.help.jump.set(self.help.jump.get().saturating_add(1)),
            KeyCode::Char('[') => self.help.jump.set(self.help.jump.get().saturating_sub(1)),
            KeyCode::Char('j') | KeyCode::Down => self.help_scroll.set(scroll.saturating_add(1)),
            KeyCode::Char('k') | KeyCode::Up => self.help_scroll.set(scroll.saturating_sub(1)),
            KeyCode::PageDown => self.help_scroll.set(scroll.saturating_add(10)),
            KeyCode::PageUp => self.help_scroll.set(scroll.saturating_sub(10)),
            KeyCode::Char('g') => reset(self),
            // Clamped to the end at draw time.
            KeyCode::Char('G') => self.help_scroll.set(u16::MAX),
            _ => {}
        }
    }

    fn overlay_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(overlay) = self.overlay.as_mut() else { return Vec::new() };
        match overlay {
            Overlay::Help => self.help_key(key),
            Overlay::Confirm(c) => match key.code {
                KeyCode::Esc => self.overlay = None,
                KeyCode::Tab | KeyCode::BackTab | KeyCode::Left | KeyCode::Right => c.focus_yes = !c.focus_yes,
                // Something to type: every letter is input, n, h and l too.
                KeyCode::Backspace if c.typed.is_some() => {
                    c.input.pop();
                }
                KeyCode::Char(ch) if c.typed.is_some() => {
                    if !key.modifiers.contains(KeyModifiers::CONTROL) && c.input.chars().count() < MAX_TYPED {
                        c.input.push(ch);
                    }
                }
                KeyCode::Char('n') => self.overlay = None,
                KeyCode::Char('h' | 'l') => c.focus_yes = !c.focus_yes,
                KeyCode::Enter => {
                    if c.focus_yes && c.typed.as_ref().is_some_and(|t| *t != c.input) {
                        return Vec::new();
                    }
                    let Some(Overlay::Confirm(c)) = self.overlay.take() else { return Vec::new() };
                    if c.focus_yes {
                        return self.confirmed(c.action);
                    }
                }
                _ => {}
            },
            Overlay::Input(i) => match key.code {
                KeyCode::Esc => self.overlay = None,
                KeyCode::Backspace => {
                    i.input.pop();
                }
                KeyCode::Char(c) if c.is_ascii_digit() && i.input.len() < 6 => i.input.push(c),
                KeyCode::Enter => {
                    let Some(Overlay::Input(i)) = self.overlay.take() else { return Vec::new() };
                    return self.input_entered(i);
                }
                _ => {}
            },
            Overlay::Pick(p) => match key.code {
                KeyCode::Esc => self.overlay = None,
                KeyCode::Up | KeyCode::Char('k') => p.selected = p.selected.saturating_sub(1),
                KeyCode::Down | KeyCode::Char('j') => {
                    p.selected = (p.selected + 1).min(p.items.len().saturating_sub(1))
                }
                KeyCode::Enter => {
                    let Some(Overlay::Pick(p)) = self.overlay.take() else { return Vec::new() };
                    if let Some(item) = p.items.get(p.selected).cloned() {
                        return self.picked(p.action, p.selected, item);
                    }
                }
                _ => {}
            },
        }
        Vec::new()
    }

    fn confirmed(&mut self, action: Pending) -> Vec<Effect> {
        match action {
            Pending::DeleteMany { targets, force } => {
                if let Some(t) = self.top_table() {
                    // What was asked for is done or failed; start clean.
                    t.model.clear_marks();
                }
                vec![Effect::DeleteMany { targets, force }]
            }
            Pending::Trigger { target, jobs_kind } => {
                vec![Effect::Trigger { target: Box::new(target), jobs_kind: Box::new(jobs_kind) }]
            }
            Pending::Rollback { target, current, revision, template } => {
                vec![Effect::Rollback { target: Box::new(target), current, revision, template }]
            }
            Pending::Cordon { node, on } => vec![Effect::Cordon { node, on }],
            Pending::Drain { node, pods_kind } => vec![Effect::Drain { node, pods_kind: Box::new(pods_kind) }],
            Pending::Scale(target, n) => vec![Effect::Scale(Box::new(target), n)],
            Pending::Restart(target) => vec![Effect::Restart(Box::new(target))],
            Pending::AppAction { target, action, patch, explain } => {
                vec![Effect::AppAction { target: Box::new(target), action, patch, explain }]
            }
            Pending::RolloutAction { target, action, confirmed, explain } => {
                vec![Effect::RolloutAction { target: Box::new(target), action, confirmed, explain }]
            }
            Pending::Edit(target) => vec![self.edit_effect(target)],
            Pending::DeleteContext(removal) => {
                self.flash_info(format!("deleting {} from the kubeconfig…", removal.what()));
                vec![Effect::DeleteContext(Box::new(removal))]
            }
            Pending::Shell { namespace, pod, containers } => self.shell(namespace, pod, containers),
            Pending::BrowsePvc { namespace, pvc, image, root, placement, name } => {
                self.browse_starting = Some(name.clone());
                vec![Effect::BrowsePvc { namespace, pvc, image, root, placement, name }]
            }
            Pending::Reveal { view } => {
                if self.helm_revealed(view) {
                    return Vec::new();
                }
                if let Some(View::Text(t)) = self.views.last_mut()
                    && t.id == view
                {
                    t.what = TextKind::Yaml { reveal: true };
                    return vec![self.refetch()];
                }
                Vec::new()
            }
        }
    }

    fn picked(&mut self, action: PickFor, index: usize, item: String) -> Vec<Effect> {
        match action {
            // The item may be a label ("dex   3 restarts · …"): only the
            // name behind it is a container.
            PickFor::Logs { namespace, pod, previous, containers } => match containers.into_iter().nth(index) {
                Some(container) => self.open_logs(LogTarget { namespace, pod, container: Some(container) }, previous),
                None => Vec::new(),
            },
            PickFor::Shell { namespace, pod } => {
                vec![Effect::Shell(LogTarget { namespace, pod, container: Some(item) })]
            }
            PickFor::Forward { target, choices } => match choices.into_iter().nth(index) {
                Some(choice) => self.port_picked(target, choice),
                None => Vec::new(),
            },
        }
    }

    /// Enter in an [`Input`], which is already closed; it is put back,
    /// with the reason, when what was typed doesn't do.
    fn input_entered(&mut self, i: Input) -> Vec<Effect> {
        match &i.action {
            InputFor::Scale { target, current, tracked } => match i.input.parse::<i32>() {
                Ok(n) if Some(n) == *current => self.flash_info(format!("{} already has {n} replicas", target.label())),
                Ok(n) => {
                    let from = current.map(|c| format!(" from {c}")).unwrap_or_default();
                    let mut lines = vec![format!("Scale {}{from} to {n} replicas?", target.label())];
                    if n == 0 {
                        lines.push("Zero stops every pod.".into());
                    }
                    let Some(typed) = self.guard_one(GuardAction::Scale, target) else { return Vec::new() };
                    let lookup = self.managed_lookup(target, tracked.as_ref());
                    let confirm = confirmation("Scale", lines, "Scale", typed, Pending::Scale(target.clone(), n));
                    return self.confirm_change(GuardAction::Scale, lookup, confirm);
                }
                Err(_) => self.flash_error("replicas must be a number"),
            },
            InputFor::RemotePort { pod } => match parse_port(&i.input) {
                Ok(remote) => {
                    let choice = ForwardChoice {
                        port: crate::model::ports::PortChoice { label: remote.to_string(), remote },
                        target_port: None,
                    };
                    return self.port_picked(pod.clone(), choice);
                }
                Err(e) => self.overlay = Some(Overlay::Input(Input { error: Some(e), ..i })),
            },
            InputFor::LocalPort(start) => match parse_port(&i.input) {
                Ok(local) => {
                    let effect = Effect::StartForward {
                        namespace: start.namespace.clone(),
                        pod: start.pod.clone(),
                        remote: start.remote,
                        local,
                        target_label: start.target_label.clone(),
                        kind: start.kind.clone(),
                    };
                    self.pending_forward = Some((Input { error: None, ..i }, local));
                    return vec![effect];
                }
                Err(e) => self.overlay = Some(Overlay::Input(Input { error: Some(e), ..i })),
            },
        }
        Vec::new()
    }

    // ---- port-forwards ----------------------------------------------------

    /// `shift-f`: asks for the ports the selected pod or service offers.
    fn plan_forward(&mut self) -> Vec<Effect> {
        let Some((t, row)) = self.selected() else { return Vec::new() };
        let namespace = Some(row.namespace.clone());
        let target = match &t.mode {
            TableMode::Resource if t.kind.is("", "pods") || t.kind.is("", "services") => {
                ObjectRef { kind: t.kind.clone(), namespace, name: row.name.clone() }
            }
            TableMode::Containers { pod } => ObjectRef { kind: t.kind.clone(), namespace, name: pod.clone() },
            _ => {
                self.flash_warn("F works on pods and services only (port-forward)");
                return Vec::new();
            }
        };
        vec![Effect::PlanForward(Box::new(target))]
    }

    /// The ports came: pick one, unless there's only one. A pod declaring
    /// none (common: `kubectl create deployment` declares none) is asked
    /// for one.
    fn choose_port(&mut self, target: ObjectRef, mut choices: Vec<ForwardChoice>) -> Vec<Effect> {
        let service = target.kind.is("", "services");
        match choices.len() {
            0 if service => self.flash_error(format!("{} has no TCP ports", forward_label(&target))),
            0 => {
                self.overlay = Some(Overlay::Input(Input {
                    title: format!("Port-forward {}: it declares no ports", forward_label(&target)),
                    label: "remote port".into(),
                    input: String::new(),
                    error: None,
                    action: InputFor::RemotePort { pod: target },
                }))
            }
            1 => return self.port_picked(target, choices.remove(0)),
            _ => {
                self.overlay = Some(Overlay::Pick(Picker {
                    title: format!("Port-forward {}: which port?", forward_label(&target)),
                    items: choices.iter().map(|c| c.port.label.clone()).collect(),
                    selected: 0,
                    action: PickFor::Forward { target, choices },
                }))
            }
        }
        Vec::new()
    }

    /// A pod's port asks for the local one; a service's is resolved to a
    /// pod first.
    fn port_picked(&mut self, target: ObjectRef, choice: ForwardChoice) -> Vec<Effect> {
        let remote = choice.port.remote;
        if target.kind.is("", "services") {
            let Some(pods_kind) = self.registry.lookup("po").cloned() else {
                self.flash_error("pods aren't known to this cluster");
                return Vec::new();
            };
            return vec![Effect::ResolveService {
                service: Box::new(target),
                port: remote,
                target_port: choice.target_port.unwrap_or(IntOrString::Int(remote.into())),
                pods_kind: Box::new(pods_kind),
            }];
        }
        let label = forward_label(&target);
        let title = format!("Port-forward {label}:{remote}");
        let namespace = target.namespace.unwrap_or_default();
        let kind = ForwardTarget::Pod { namespace: namespace.clone(), name: target.name.clone() };
        let start = ForwardStart { namespace, pod: target.name, remote, target_label: label, kind };
        self.ask_local_port(title, start, default_local(remote));
        Vec::new()
    }

    fn ask_local_port(&mut self, title: String, start: ForwardStart, suggested: u16) {
        self.overlay = Some(Overlay::Input(Input {
            title,
            label: "local port".into(),
            input: suggested.to_string(),
            error: None,
            action: InputFor::LocalPort(start),
        }));
    }

    /// `:pf`: a table of the forwards, kept up to date by
    /// [`AppEvent::Forwards`].
    fn open_forwards(&mut self) -> Vec<Effect> {
        if self.top_table().is_some_and(|t| t.mode == TableMode::Forwards) {
            return Vec::new();
        }
        let kind = ResourceKind {
            group: String::new(),
            version: String::new(),
            kind: "PortForward".into(),
            plural: "portforwards".into(),
            singular: "portforward".into(),
            short_names: Vec::new(),
            namespaced: false,
            verbs: Vec::new(),
        };
        let columns = Arc::new(ColumnSet::fixed(&["LOCAL", "REMOTE", "CONNECTIONS", "STATE"]));
        let mut model = TableModel::new(columns);
        model.set_rows(forward_rows(&self.forwards));
        let id = self.next_id();
        self.views.push(View::Table(TableView {
            id,
            kind,
            mode: TableMode::Forwards,
            namespace: None,
            selector: None,
            label_filter: None,
            field_selector: None,
            parent: None,
            pod_counts: None,
            model,
            health: WatchHealth::Live,
            opened: self.clock,
            col_offset: 0,
            hidden_cols: (false, false),
            managed: Vec::new(),
            rollout_namespaces: Default::default(),
            rollouts: Default::default(),
            note: None,
        }));
        Vec::new()
    }

    /// Rebuilds every `:pf` table from [`App::forwards`]; rows are keyed by
    /// id, so the selection stays on its forward.
    fn refresh_forwards(&mut self) {
        let rows = forward_rows(&self.forwards);
        for v in &mut self.views {
            if let View::Table(t) = v
                && t.mode == TableMode::Forwards
            {
                t.model.set_rows(rows.clone());
            }
        }
    }

    /// What `:` completes after the first word: the namespaces (or, when
    /// they can't be listed, the favourites and the current one) and contexts.
    fn prompt_args(&self) -> Args {
        let mut favorites: Vec<String> = self.favorites.iter().rev().cloned().collect();
        // A favourite since deleted is not offered, once the list is known.
        if let Some(listed) = &self.namespace_cache.listed {
            favorites.retain(|f| listed.contains(f));
        }
        let namespaces = self.namespace_cache.listed.clone().unwrap_or_else(|| {
            let mut fallback = favorites.clone();
            fallback.extend(self.namespace.clone().filter(|n| !fallback.contains(n)));
            fallback
        });
        Args { namespaces, favorites, contexts: self.contexts.iter().map(|c| c.context.clone()).collect() }
    }

    /// Opens `:`, and asks for the namespaces if they are unknown or old.
    fn open_command_prompt(&mut self) -> Vec<Effect> {
        let mut p = Prompt::new(&self.registry, &self.history);
        p.set_args(self.prompt_args(), &self.registry);
        self.prompt = Some(p);
        let cache = &self.namespace_cache;
        let stale = match (cache.fetched, self.clock) {
            (None, _) => true,
            (Some(at), Some(now)) => now.saturating_duration_since(at) >= NAMESPACES_TTL,
            (Some(_), None) => false,
        };
        if !stale {
            return Vec::new();
        }
        self.list_namespaces().into_iter().collect()
    }

    /// Asks for the namespaces, unless nothing can be asked or a list is on its way.
    fn list_namespaces(&mut self) -> Option<Effect> {
        if self.server_version == ServerVersion::NoContext || self.namespace_cache.loading {
            return None;
        }
        let kind = self.registry.lookup("namespaces")?.clone();
        self.namespace_cache.loading = true;
        Some(Effect::ListNamespaces { context: self.info.context.clone(), kind: Box::new(kind) })
    }

    fn prompt_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(p) = self.prompt.as_mut() else { return Vec::new() };
        if p.kind == PromptKind::Filter {
            return self.filter_key(key);
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let reg = &self.registry;
        match key.code {
            KeyCode::Esc => self.prompt = None,
            KeyCode::Enter => {
                let input = p.resolved(reg);
                self.prompt = None;
                return self.run(&input);
            }
            KeyCode::Tab | KeyCode::Right => p.complete(reg),
            KeyCode::Down => p.cycle(true),
            KeyCode::Up | KeyCode::BackTab => p.cycle(false),
            KeyCode::Backspace if p.input.is_empty() => self.prompt = None,
            KeyCode::Backspace => p.backspace(reg),
            KeyCode::Char('u') if ctrl => p.clear(reg),
            KeyCode::Char('w') if ctrl => p.delete_word(reg),
            KeyCode::Char(c) if !ctrl => p.push(c, reg),
            _ => {}
        }
        Vec::new()
    }

    /// Typing in `/`: the view follows every keystroke. `esc` drops the
    /// filter, `enter` keeps it.
    fn filter_key(&mut self, key: KeyEvent) -> Vec<Effect> {
        let Some(p) = self.prompt.as_mut() else { return Vec::new() };
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let reg = &self.registry;
        match key.code {
            KeyCode::Esc => {
                // A `-l` is not live, so just put back the row filter typing may have disturbed.
                let label = label_input(&self.views, &p.input).is_some();
                let before = p.before.clone();
                self.prompt = None;
                self.apply_filter(if label { &before } else { "" });
                return Vec::new();
            }
            KeyCode::Enter => {
                let (input, before) = (p.input.clone(), p.before.clone());
                self.prompt = None;
                return match label_input(&self.views, &input) {
                    Some(selector) => {
                        // Typing may have left a stray row filter behind.
                        self.apply_filter(&before);
                        self.set_label_filter(selector)
                    }
                    None => Vec::new(),
                };
            }
            KeyCode::Backspace if p.input.is_empty() => {
                self.prompt = None;
                return Vec::new();
            }
            KeyCode::Backspace => p.backspace(reg),
            KeyCode::Char('u') if ctrl => p.clear(reg),
            KeyCode::Char('w') if ctrl => p.delete_word(reg),
            KeyCode::Char(c) if !ctrl => p.push(c, reg),
            _ => return Vec::new(),
        }
        let input = p.input.clone();
        // `-l` waits for enter: the server does the filtering, and a half
        // typed selector would restart the watch on every key.
        let option_so_far = !input.is_empty() && "-l ".starts_with(input.as_str());
        if label_input(&self.views, &input).is_none() && !option_so_far {
            self.apply_filter(&input);
        }
        Vec::new()
    }

    /// Reopens the table on top with `label` as its label filter: the same
    /// view, row filter and faults, a new watch.
    fn set_label_filter(&mut self, label: Option<String>) -> Vec<Effect> {
        let Some(View::Table(t)) = self.views.last() else { return Vec::new() };
        if t.label_filter == label {
            return Vec::new();
        }
        let namespace = t.namespace.clone();
        self.rewatch_top(namespace, label)
    }

    /// Replaces the table on top with one watching `namespace` and `label`,
    /// keeping everything else about it: row filter, faults, sort, drill
    /// selector, field selector and parent.
    fn rewatch_top(&mut self, namespace: Option<String>, label: Option<String>) -> Vec<Effect> {
        let Some(View::Table(t)) = self.views.last() else { return Vec::new() };
        let (kind, parent, selector) = (t.kind.clone(), t.parent.clone(), t.selector.clone());
        let field_selector = t.field_selector.clone();
        let filter = t.model.filter().cloned();
        let (faults, sort) = (t.model.faults_only(), t.model.sort());
        let old_view = self.views.pop();
        let old = old_view.as_ref().map(|v| Effect::Unwatch(v.id()));
        // Same kind, so the usage stays on screen until the new table's poll.
        let usage = match old_view {
            Some(View::Table(mut t)) => t.model.take_usage(),
            _ => None,
        };
        let columns = Arc::new(ColumnSet::for_kind(&kind));
        let params = WatchParams {
            namespace: namespace.filter(|_| kind.namespaced),
            label_selector: combined_selector(selector.as_deref(), label.as_deref()),
            field_selector,
        };
        // The new table is a new watch: its marks start clean (marks are
        // kept per table model, and this one is built fresh).
        let watch = self.push_watched(kind, TableMode::Resource, params, columns, selector, parent);
        if let Some(t) = self.top_table() {
            t.label_filter = label;
            t.model.set_filter_to(filter);
            t.model.set_faults_only(faults);
            t.model.restore_usage(usage);
            t.model.set_sort(sort);
        }
        old.into_iter().chain([watch]).collect()
    }

    fn apply_filter(&mut self, raw: &str) {
        match self.views.last_mut() {
            Some(View::Table(t)) => t.model.set_filter(raw),
            Some(View::Text(t)) => t.set_search(raw),
            Some(View::Logs(l)) => {
                l.filter = Filter::new(raw);
                l.top = 0;
                l.resume();
            }
            Some(View::Xray(x)) => x.set_filter(raw),
            // Pulses has no filter.
            Some(View::Explain(_) | View::Pulses(_)) | None => {}
        }
    }

    // ---- commands and navigation ------------------------------------------

    /// Runs a `:` command line.
    pub fn run(&mut self, input: &str) -> Vec<Effect> {
        self.run_line(input, true).0
    }

    /// Records `line` as the newest history entry: what followed the current
    /// entry is dropped, a repeat of it is not stored twice. The entry we
    /// were on becomes the one `-` returns to.
    fn record(&mut self, line: &str) {
        let line = line.trim();
        let mut left = (!self.history.is_empty()).then_some(self.history_pos);
        self.history.truncate(self.history_pos + 1);
        if self.history.last().map(String::as_str) != Some(line) {
            self.history.push(line.to_owned());
            if self.history.len() > MAX_HISTORY {
                self.history.remove(0);
                left = left.and_then(|p| p.checked_sub(1));
            }
            self.history_prev = left;
        }
        self.history_pos = self.history.len() - 1;
    }

    /// Moves to history entry `to` and reopens it, without recording.
    fn replay(&mut self, to: usize) -> Vec<Effect> {
        let Some(line) = self.history.get(to).cloned() else { return Vec::new() };
        // The position only moves if the view did.
        let (effects, opened) = self.run_line(&line, false);
        if opened {
            if to != self.history_pos {
                self.history_prev = Some(self.history_pos);
            }
            self.history_pos = to;
        }
        effects
    }

    /// History keys act on resource tables only, not the contexts picker or a pod's containers.
    fn history_allowed(&mut self) -> bool {
        self.top_table().is_some_and(|t| matches!(t.mode, TableMode::Resource))
    }

    fn history_back(&mut self) -> Vec<Effect> {
        if !self.history_allowed() {
            return Vec::new();
        }
        match self.history_pos.checked_sub(1) {
            Some(to) => self.replay(to),
            None => Vec::new(),
        }
    }

    fn history_forward(&mut self) -> Vec<Effect> {
        if !self.history_allowed() {
            return Vec::new();
        }
        self.replay(self.history_pos + 1)
    }

    /// Like `cd -`: back to the entry we were on before the last move; the
    /// two swap, so pressing it again returns.
    fn history_toggle(&mut self) -> Vec<Effect> {
        if !self.history_allowed() {
            return Vec::new();
        }
        match self.history_prev {
            Some(to) => self.replay(to),
            None => Vec::new(),
        }
    }

    /// Runs a command line; the flag says a resource view was opened.
    fn run_line(&mut self, input: &str, record: bool) -> (Vec<Effect>, bool) {
        let expanded = self.registry.expand(input);
        let input = expanded.as_deref().unwrap_or(input);
        match command::parse(input) {
            Ok(None) => (Vec::new(), false),
            Ok(Some(Command::Quit)) => {
                self.quit = true;
                (Vec::new(), false)
            }
            Ok(Some(Command::Explain)) => {
                if self.selected().is_none() {
                    self.flash_error("nothing selected");
                    return (Vec::new(), false);
                }
                (self.open_explain(), false)
            }
            Ok(Some(Command::Diff)) => match self.open_drift() {
                Some(effects) => (effects, false),
                None => {
                    self.flash_warn("diff works on an Argo CD app's resources");
                    (Vec::new(), false)
                }
            },
            Ok(Some(Command::Context(None))) => (self.open_contexts(), false),
            Ok(Some(Command::Forwards)) => (self.open_forwards(), false),
            Ok(Some(Command::Config)) => (self.open_config(), false),
            Ok(Some(Command::WhatsNew)) => (self.open_whats_new(), false),
            Ok(Some(Command::CanI(_))) if self.server_version == ServerVersion::NoContext => {
                self.flash_error("pick a context first");
                (Vec::new(), false)
            }
            Ok(Some(Command::CanI(args))) => match self.open_can_i(args) {
                Ok(effects) => (effects, false),
                Err(e) => {
                    self.flash_error(e);
                    (Vec::new(), false)
                }
            },
            Ok(Some(Command::Skin(name))) => (self.set_skin(name.as_deref()), false),
            Ok(Some(Command::Xray { .. })) if self.server_version == ServerVersion::NoContext => {
                self.flash_error("pick a context first");
                (Vec::new(), false)
            }
            Ok(Some(Command::Xray { kind, namespace })) => (self.xray_command(&kind, namespace), false),
            Ok(Some(Command::Pulses(_))) if self.server_version == ServerVersion::NoContext => {
                self.flash_error("pick a context first");
                (Vec::new(), false)
            }
            Ok(Some(Command::Pulses(namespace))) => {
                let missing = namespace.and_then(|ns| self.scope_to(ns, true));
                let effects = self.open_pulses();
                if let Some(text) = missing {
                    self.flash_warn(text);
                }
                (effects, false)
            }
            Ok(Some(Command::Helm { .. })) if self.server_version == ServerVersion::NoContext => {
                self.flash_error("pick a context first");
                (Vec::new(), false)
            }
            Ok(Some(Command::Helm { namespace, filter })) => {
                let implicit_ns = namespace.is_none();
                let effects = self.open_helm(namespace, filter);
                if record {
                    // As a resource's: replayed in the namespace it opened in.
                    let mut line = input.trim().to_owned();
                    if implicit_ns {
                        line.push(' ');
                        line.push_str(self.namespace.as_deref().unwrap_or("all"));
                    }
                    self.record(&line);
                }
                (effects, true)
            }
            Ok(Some(Command::Context(Some(name)))) => (self.switch_context(&name), false),
            Ok(Some(Command::Resource { .. })) if self.server_version == ServerVersion::NoContext => {
                self.flash_error("pick a context first");
                (Vec::new(), false)
            }
            Ok(Some(Command::Resource { name, namespace, filter, labels })) => {
                let implicit_ns = namespace.is_none() && self.registry.lookup(&name).is_some_and(|k| k.namespaced);
                match self.open(&name, namespace, filter, labels) {
                    Ok(effects) => {
                        if record {
                            // Store the namespace the view opened in, so a replay
                            // doesn't depend on where the user is by then.
                            let mut line = input.trim().to_owned();
                            if implicit_ns {
                                line.push(' ');
                                line.push_str(self.namespace.as_deref().unwrap_or("all"));
                            }
                            self.record(&line);
                        }
                        (effects, true)
                    }
                    Err(e) => {
                        self.flash_error(e);
                        (Vec::new(), false)
                    }
                }
            }
            Err(e) => {
                self.flash_error(e);
                (Vec::new(), false)
            }
        }
    }

    fn stop_all(&mut self) -> Vec<Effect> {
        self.overlay = None;
        self.views.drain(..).flat_map(|v| unwatch(&v)).collect()
    }

    /// Replaces the view stack with a table of `name`.
    fn open(
        &mut self,
        name: &str,
        namespace: Option<NsArg>,
        filter: Option<String>,
        labels: Option<String>,
    ) -> Result<Vec<Effect>, String> {
        let kind = self.registry.lookup(name).cloned().ok_or_else(|| format!("unknown resource {name:?}"))?;
        let missing = namespace.and_then(|ns| self.scope_to(ns, kind.namespaced));
        let mut effects = self.stop_all();
        let ns = self.namespace.clone();
        effects.push(self.push_table(kind, ns, labels.clone(), None));
        if let Some(t) = self.top_table() {
            // The selector is the user's, not a drill-down's: it lives in `label_filter`.
            t.selector = None;
            t.label_filter = labels;
            t.model.set_filter(filter.as_deref().unwrap_or(""));
        }
        if let Some(text) = missing {
            self.flash_warn(text);
        }
        Ok(effects)
    }

    /// The namespace scope set to `ns`, as a kind's command sets it; the
    /// warning when `ns` (of a namespaced kind) isn't in the cluster's list.
    fn scope_to(&mut self, ns: NsArg, namespaced: bool) -> Option<String> {
        match ns {
            NsArg::All => {
                self.namespace = None;
                None
            }
            NsArg::Named(ns) => {
                let missing = if namespaced
                    && let Some(listed) = &self.namespace_cache.listed
                    && !listed.contains(&ns)
                {
                    Some(match prompt::closest(listed, &ns) {
                        Some(near) => format!("{ns:?} isn't a known namespace — did you mean {near}?"),
                        None => format!("{ns:?} isn't a known namespace"),
                    })
                } else {
                    None
                };
                self.remember_namespace(&ns);
                self.namespace = Some(ns);
                missing
            }
        }
    }

    /// Pushes a watched table of `kind`.
    fn push_table(
        &mut self,
        kind: ResourceKind,
        namespace: Option<String>,
        selector: Option<String>,
        parent: Option<String>,
    ) -> Effect {
        let namespace = if kind.namespaced { namespace } else { None };
        let columns = Arc::new(ColumnSet::for_kind(&kind));
        let params =
            WatchParams { namespace: namespace.clone(), label_selector: selector.clone(), field_selector: None };
        self.push_watched(kind, TableMode::Resource, params, columns, selector, parent)
    }

    fn push_watched(
        &mut self,
        kind: ResourceKind,
        mode: TableMode,
        params: WatchParams,
        columns: Arc<ColumnSet>,
        selector: Option<String>,
        parent: Option<String>,
    ) -> Effect {
        let id = self.next_id();
        let counts_pods = mode == TableMode::Resource && kind.is("", "nodes");
        let count_pods = counts_pods.then(|| self.registry.lookup("pods").cloned().expect("builtin")).map(Box::new);
        let effect = Effect::Watch {
            view: id,
            kind: Box::new(kind.clone()),
            params: params.clone(),
            columns: columns.clone(),
            count_pods,
        };
        let mut model = TableModel::new(columns);
        // Events open newest first, by LAST SEEN.
        if mode == TableMode::Resource
            && kind.is("", "events")
            && let Some(c) = model.column("LAST SEEN")
        {
            model.sort_by(SortKey::Column(c));
        }
        self.views.push(View::Table(TableView {
            id,
            kind,
            mode,
            namespace: params.namespace,
            selector,
            label_filter: None,
            field_selector: params.field_selector,
            parent,
            pod_counts: counts_pods.then_some(PodCounts::Loading),
            model,
            health: WatchHealth::Live,
            opened: self.clock,
            col_offset: 0,
            hidden_cols: (false, false),
            managed: Vec::new(),
            rollout_namespaces: Default::default(),
            rollouts: Default::default(),
            note: None,
        }));
        effect
    }

    fn back(&mut self) -> Vec<Effect> {
        if self.views.len() > 1 {
            let v = self.views.pop().expect("checked");
            return unwatch(&v);
        }
        Vec::new()
    }

    /// `0`: all namespaces; `1`-`9`: a remembered one. The table on top is
    /// reopened in it.
    fn switch_namespace(&mut self, n: u8) -> Vec<Effect> {
        let ns = match n {
            0 => None,
            n => match self.favorites.get(n as usize - 1) {
                Some(ns) => Some(ns.clone()),
                None => return Vec::new(),
            },
        };
        let Some(View::Table(t)) = self.views.last() else { return Vec::new() };
        // `:helm` is opened again there, as `:helm <ns>` would.
        if t.mode == TableMode::Releases {
            let filter = t.model.filter().map(|f| f.raw.clone());
            self.namespace = ns;
            return self.open_helm(None, filter);
        }
        if t.mode != TableMode::Resource || t.parent.is_some() {
            self.flash_warn("namespace keys work in a resource list only");
            return Vec::new();
        }
        self.namespace = ns;
        if !t.kind.namespaced || t.namespace == self.namespace {
            return Vec::new();
        }
        let (ns, label) = (self.namespace.clone(), t.label_filter.clone());
        self.rewatch_top(ns, label)
    }

    /// The row under the cursor. None on a table the server refused: its
    /// rows (from before the refusal) are out of sight, so nothing acts on
    /// them.
    fn selected(&self) -> Option<(&TableView, RowRef)> {
        match self.views.last() {
            Some(View::Table(t)) if matches!(t.health, WatchHealth::Forbidden { .. }) => None,
            Some(View::Table(t)) => t.model.selected().map(|r| (t, r.clone())),
            _ => None,
        }
    }

    /// `J`: the table of the controller that owns the selected object, with
    /// its row selected by a filter.
    fn jump_to_owner(&mut self) -> Vec<Effect> {
        let Some((t, row)) = self.selected() else { return Vec::new() };
        match t.mode {
            TableMode::Resource => {}
            TableMode::Containers { .. } => {
                self.flash_info("select the pod to jump to its owner");
                return Vec::new();
            }
            TableMode::Contexts
            | TableMode::Forwards
            | TableMode::AppResources { .. }
            | TableMode::AppHistory { .. }
            | TableMode::WorkloadHistory { .. }
            | TableMode::Releases
            | TableMode::ReleaseHistory { .. } => return Vec::new(),
        }
        let Some(owner) = &row.owner else {
            self.flash_info("no owner");
            return Vec::new();
        };
        let group = owner.api_version.rsplit_once('/').map_or("", |(g, _)| g);
        let Some(kind) = self.registry.lookup_kind(group, &owner.kind).cloned() else {
            self.flash_error(format!("{} isn't served by this cluster", owner.kind));
            return Vec::new();
        };
        let ns = (!row.namespace.is_empty()).then(|| row.namespace.clone());
        let effect = self.push_table(kind, ns, None, None);
        if let Some(t) = self.top_table() {
            t.model.set_filter(&format!("^{}$", regex::escape(&owner.name)));
        }
        vec![effect]
    }

    /// `enter`: one level down from the selected row.
    fn enter(&mut self) -> Vec<Effect> {
        let Some((t, row)) = self.selected() else { return Vec::new() };
        let (kind, mode) = (t.kind.clone(), t.mode.clone());
        if let TableMode::AppResources { .. } = mode {
            return self.managed(ManagedAction::Enter);
        }
        self.enter_on(kind, mode, row)
    }

    /// `enter` on `row`, a row of a `kind` table in `mode`.
    fn enter_on(&mut self, kind: ResourceKind, mode: TableMode, row: RowRef) -> Vec<Effect> {
        match mode {
            TableMode::Contexts => self.switch_context(&row.name),
            TableMode::Forwards
            | TableMode::AppResources { .. }
            | TableMode::AppHistory { .. }
            | TableMode::WorkloadHistory { .. }
            | TableMode::Releases
            | TableMode::ReleaseHistory { .. } => Vec::new(),
            TableMode::Resource if kind.is("argoproj.io", "applications") => {
                let ns = (!row.namespace.is_empty()).then(|| row.namespace.clone());
                self.open_app_resources(ObjectRef { kind, namespace: ns, name: row.name.clone() })
            }
            TableMode::Containers { pod } => self.open_logs(
                LogTarget { namespace: row.namespace.clone(), pod, container: Some(row.name.clone()) },
                false,
            ),
            TableMode::Resource if kind.is("", "namespaces") => {
                self.remember_namespace(&row.name);
                self.namespace = Some(row.name.clone());
                let pods = self.registry.lookup("pods").cloned().expect("builtin");
                vec![self.push_table(pods, Some(row.name.clone()), None, None)]
            }
            TableMode::Resource if kind.is("apiextensions.k8s.io", "customresourcedefinitions") => {
                match self.registry.lookup(&row.name).cloned() {
                    Some(k) => {
                        let ns = self.namespace.clone();
                        vec![self.push_table(k, ns, None, None)]
                    }
                    None => {
                        self.flash_error(format!("{} isn't served (yet)", row.name));
                        Vec::new()
                    }
                }
            }
            TableMode::Resource if kind.is("", "pods") => self.open_containers(&row),
            // The pods on the node, in every namespace.
            TableMode::Resource if kind.is("", "nodes") => {
                let pods = self.registry.lookup("pods").cloned().expect("builtin");
                let columns = Arc::new(ColumnSet::for_kind(&pods));
                let params = WatchParams {
                    namespace: None,
                    label_selector: None,
                    field_selector: Some(format!("spec.nodeName={}", row.name)),
                };
                let parent = format!("{}/{}", kind.singular, row.name);
                vec![self.push_watched(pods, TableMode::Resource, params, columns, None, Some(parent))]
            }
            TableMode::Resource if row.selector.is_some() => {
                let pods = self.registry.lookup("pods").cloned().expect("builtin");
                let parent = format!("{}/{}", kind.singular, row.name);
                let ns = (!row.namespace.is_empty()).then(|| row.namespace.clone());
                vec![self.push_table(pods, ns, row.selector.clone(), Some(parent))]
            }
            TableMode::Resource => self.open_text(TextKind::Yaml { reveal: false }),
        }
    }

    /// What the applications tables on the stack say of each app, for the
    /// child apps among an app's resources (the nearest table wins).
    fn child_apps(&self) -> argo::ChildApps {
        let mut children = argo::ChildApps::new();
        for v in &self.views {
            let View::Table(t) = v else { continue };
            if t.mode != TableMode::Resource || !t.kind.is("argoproj.io", "applications") {
                continue;
            }
            let (Some(h), Some(m)) = (t.model.column("HEALTH"), t.model.column("MESSAGE")) else { continue };
            for r in t.model.rows() {
                let cell = |i: usize| r.cells.get(i).cloned().unwrap_or_default();
                children.insert((r.namespace.clone(), r.name.clone()), (cell(h), r.health, cell(m)));
            }
        }
        children
    }

    /// Lays the applications tables' news over every app's resources open.
    fn overlay_child_apps(&mut self) {
        if !self.views.iter().any(|v| matches!(v, View::Table(t) if matches!(t.mode, TableMode::AppResources { .. }))) {
            return;
        }
        let children = self.child_apps();
        for v in &mut self.views {
            if let View::Table(t) = v
                && let TableMode::AppResources { .. } = t.mode
                && t.model.loaded()
            {
                let rows = t.managed_rows(&children);
                t.model.set_rows(rows);
            }
        }
    }

    /// The kind to read an app's Rollouts as, if the cluster serves them.
    fn rollouts_kind(&self) -> Option<ResourceKind> {
        if !self.registry.has_rollouts() {
            return None;
        }
        self.registry.lookup_kind("argoproj.io", "Rollout").cloned()
    }

    /// The resources `app` manages, from its watched status.
    fn open_app_resources(&mut self, app: ObjectRef) -> Vec<Effect> {
        let params = WatchParams {
            namespace: app.namespace.clone(),
            label_selector: None,
            field_selector: Some(format!("metadata.name={}", app.name)),
        };
        let columns = Arc::new(ColumnSet::app_resources(Arc::new(self.registry.clone())));
        let kind = app.kind.clone();
        let effect = self.push_watched(kind, TableMode::AppResources { app }, params, columns, None, None);
        if let Some(t) = self.top_table() {
            t.model.set_sort(Sort { key: SortKey::Given, desc: false });
        }
        vec![effect]
    }

    /// `h`: `app`'s deploys, from its watched `status.history`, newest
    /// first. `named`: what it is opened from doesn't name the app (its
    /// table), so the crumb does.
    pub(super) fn open_app_history(&mut self, app: ObjectRef, named: bool) -> Vec<Effect> {
        let params = WatchParams {
            namespace: app.namespace.clone(),
            label_selector: None,
            field_selector: Some(format!("metadata.name={}", app.name)),
        };
        let columns = Arc::new(ColumnSet::app_history());
        let (kind, parent) = (app.kind.clone(), named.then(|| app.name.clone()));
        let effect = self.push_watched(kind, TableMode::AppHistory { app }, params, columns, None, parent);
        if let Some(t) = self.top_table() {
            t.model.set_sort(Sort { key: SortKey::Given, desc: false });
        }
        vec![effect]
    }

    /// `h` in a table: the history of the selected Application, workload
    /// (Rollout, Deployment, StatefulSet, DaemonSet) or Helm release; among
    /// an app's resources, of the selected child app or workload in this
    /// cluster, else of the app itself; elsewhere nothing.
    fn history_for_selection(&mut self) -> Vec<Effect> {
        let Some(t) = self.top_table() else { return Vec::new() };
        let (mode, kind) = (t.mode.clone(), t.kind.clone());
        let row = self.selected().map(|(_, r)| r);
        let target = |kind: ResourceKind, r: &Row| ObjectRef {
            kind,
            namespace: (!r.namespace.is_empty()).then(|| r.namespace.clone()),
            name: r.name.clone(),
        };
        match mode {
            TableMode::AppResources { app } => {
                let local = row.filter(|r| r.cluster.is_none() && !argo::is_missing(r));
                match local.as_ref().and_then(|r| Some((r.kind.as_deref()?.clone(), r))) {
                    Some((k, r)) if k.is("argoproj.io", "applications") => self.open_app_history(target(k, r), true),
                    Some((k, r)) if WorkloadKind::of(&k.group, &k.plural).is_some() => {
                        self.open_workload_history(target(k, r))
                    }
                    _ => self.open_app_history(app, false),
                }
            }
            TableMode::Resource if kind.is("argoproj.io", "applications") => match row {
                Some(r) => self.open_app_history(target(kind, &r), true),
                None => Vec::new(),
            },
            TableMode::Resource if WorkloadKind::of(&kind.group, &kind.plural).is_some() => match row {
                Some(r) => self.open_workload_history(target(kind, &r)),
                None => Vec::new(),
            },
            TableMode::Releases => match row {
                Some(r) => self.open_release_history(r.namespace.clone(), r.name.clone()),
                None => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// The kind that holds a `kind` workload's revisions, as the cluster
    /// serves it.
    fn owned_kind(&self, kind: WorkloadKind) -> ResourceKind {
        let builtin = Registry::builtin();
        match kind.owned_plural() {
            "replicasets" => self.registry.lookup("replicasets").or_else(|| builtin.lookup("replicasets")).cloned(),
            _ => self.registry.lookup_kind("apps", "ControllerRevision").cloned(),
        }
        .unwrap_or_else(crate::explain_gather::controller_revisions)
    }

    /// Pushes a history view (or `:helm`) of `kind`, in `mode`, fed by
    /// `source`; its rows come in the order given (newest first).
    fn push_history(
        &mut self,
        kind: ResourceKind,
        mode: TableMode,
        namespace: Option<String>,
        columns: ColumnSet,
        parent: Option<String>,
        source: HistorySource,
    ) -> Effect {
        let id = self.next_id();
        let mut model = TableModel::new(Arc::new(columns));
        model.set_sort(Sort { key: SortKey::Given, desc: false });
        self.views.push(View::Table(TableView {
            id,
            kind,
            mode,
            namespace,
            selector: None,
            label_filter: None,
            field_selector: None,
            parent,
            pod_counts: None,
            model,
            health: WatchHealth::Live,
            opened: self.clock,
            col_offset: 0,
            hidden_cols: (false, false),
            managed: Vec::new(),
            rollout_namespaces: Default::default(),
            rollouts: Default::default(),
            note: None,
        }));
        Effect::WatchHistory { view: id, source: Box::new(source) }
    }

    /// `h` on a Rollout, Deployment, StatefulSet or DaemonSet: its
    /// revisions, newest first, live; the crumb names it.
    pub(super) fn open_workload_history(&mut self, workload: ObjectRef) -> Vec<Effect> {
        let Some(kind) = WorkloadKind::of(&workload.kind.group, &workload.kind.plural) else { return Vec::new() };
        let namespace = workload.namespace.clone().unwrap_or_default();
        let source = HistorySource::Workload {
            kind,
            workload: workload.kind.clone(),
            owned: self.owned_kind(kind),
            namespace: namespace.clone(),
            name: workload.name.clone(),
        };
        let (wkind, name) = (workload.kind.clone(), workload.name.clone());
        let mode = TableMode::WorkloadHistory { workload };
        let columns = revisions::revision_columns(kind);
        vec![self.push_history(wkind, mode, Some(namespace), columns, Some(name), source)]
    }

    /// Helm's own kinds: its records are Secrets, or ConfigMaps.
    fn helm_kinds(&self) -> (ResourceKind, ResourceKind) {
        let builtin = Registry::builtin();
        let find = |name: &str| self.registry.lookup(name).or_else(|| builtin.lookup(name)).cloned().expect("builtin");
        (find("secrets"), find("configmaps"))
    }

    /// `:helm`: the Helm releases in the current namespace (or `namespace`),
    /// in place of the views open.
    fn open_helm(&mut self, namespace: Option<NsArg>, filter: Option<String>) -> Vec<Effect> {
        match namespace {
            Some(NsArg::All) => self.namespace = None,
            Some(NsArg::Named(ns)) => {
                self.remember_namespace(&ns);
                self.namespace = Some(ns);
            }
            None => {}
        }
        let mut effects = self.stop_all();
        let (secrets, configmaps) = self.helm_kinds();
        let ns = self.namespace.clone();
        let source = HistorySource::Helm { secrets: secrets.clone(), configmaps, namespace: ns.clone(), release: None };
        effects.push(self.push_history(secrets, TableMode::Releases, ns, helm::release_columns(), None, source));
        if let (Some(f), Some(t)) = (filter, self.top_table()) {
            t.model.set_filter(&f);
        }
        effects
    }

    /// `enter` or `h` on a release: its revisions, newest first, live.
    fn open_release_history(&mut self, namespace: String, name: String) -> Vec<Effect> {
        let (secrets, configmaps) = self.helm_kinds();
        let source = HistorySource::Helm {
            secrets: secrets.clone(),
            configmaps,
            namespace: Some(namespace.clone()),
            release: Some(name.clone()),
        };
        let mode = TableMode::ReleaseHistory { namespace: namespace.clone(), name: name.clone() };
        let columns = helm::release_history_columns();
        vec![self.push_history(secrets, mode, Some(namespace), columns, Some(name), source)]
    }

    /// A key in an app's history: `c` copies the selected deploy's compare
    /// link, `C` its commit link (or the revision, saying why there is no
    /// link); a key about an object says a deploy isn't one. `None`: the key
    /// is the table's own (moving, filtering, sorting).
    fn history_key(&mut self, action: Action) -> Option<Vec<Effect>> {
        match action {
            Action::Copy | Action::SortCpu => {
                let links = self.selected().and_then(|(_, r)| r.deploy_links.clone());
                let link = links.map(|l| if action == Action::Copy { l.compare } else { l.commit });
                Some(link.map(copy_link).into_iter().collect())
            }
            Action::History => Some(Vec::new()),
            a if object_key(a) => {
                self.flash_info("a deploy isn't an object: c and C copy its links");
                Some(Vec::new())
            }
            _ => None,
        }
    }

    /// A key in a workload's history: `c` copies the selected revision's
    /// images, one per line; a key about an object says a revision isn't one.
    fn revision_key(&mut self, action: Action) -> Option<Vec<Effect>> {
        match action {
            Action::Copy => {
                let Some((_, row)) = self.selected() else { return Some(Vec::new()) };
                if row.images.is_empty() {
                    self.flash_info(format!("revision {} names no images", row.name));
                    return Some(Vec::new());
                }
                Some(vec![Effect::Copy { text: row.images.join("\n"), note: None }])
            }
            Action::History => Some(Vec::new()),
            a if object_key(a) => {
                self.flash_info("a revision isn't an object: c copies its images");
                Some(Vec::new())
            }
            _ => None,
        }
    }

    /// A key in `:helm`: `enter` and `h` open the release's history; a key
    /// about an object says a release isn't one (`c` copies its name).
    fn release_key(&mut self, action: Action) -> Option<Vec<Effect>> {
        match action {
            Action::Enter | Action::History => Some(self.history_for_selection()),
            a if object_key(a) => {
                self.flash_info("a release isn't an object: enter opens its history");
                Some(Vec::new())
            }
            _ => None,
        }
    }

    /// A key in a release's history: `m`, `n`, `v` show the revision's
    /// manifest, notes and values, `D` what changed; `c` copies the
    /// revision (for `helm rollback`); a key about an object says a
    /// revision isn't one.
    fn release_revision_key(&mut self, action: Action) -> Option<Vec<Effect>> {
        match action {
            Action::Manifest => Some(self.open_helm_doc(HelmDoc::Manifest)),
            Action::Notes => Some(self.open_helm_doc(HelmDoc::Notes)),
            Action::Values => Some(self.open_helm_doc(HelmDoc::Values)),
            Action::Drift => Some(self.open_helm_doc(HelmDoc::Compare)),
            Action::History => Some(Vec::new()),
            a if object_key(a) => {
                self.flash_info("a revision isn't an object: m, n, v and D show it, c copies its number");
                Some(Vec::new())
            }
            _ => None,
        }
    }

    /// The selected resource of an app's resources, with the kind the
    /// cluster serves it as; says why not, if it's in another cluster, isn't
    /// there or isn't known.
    pub(super) fn managed_target(&mut self) -> Option<(ObjectRef, RowRef)> {
        let (_, row) = self.selected()?;
        let kind_name = row.cells.first().cloned().unwrap_or_default();
        if let Some(cluster) = &row.cluster {
            self.flash_warn(format!("{kind_name}/{} is in cluster {cluster}, not this one", row.name));
            return None;
        }
        if argo::is_missing(&row) {
            self.flash_warn(format!("{kind_name}/{} doesn't exist yet", row.name));
            return None;
        }
        let Some(kind) = row.kind.as_deref().cloned() else {
            self.flash_warn(format!("unknown kind {kind_name}"));
            return None;
        };
        let namespace = (!row.namespace.is_empty()).then(|| row.namespace.clone());
        Some((ObjectRef { kind, namespace, name: row.name.clone() }, row))
    }

    /// `enter` or `l`/`p` on an app's resource: what they do in the
    /// object's own table. A child app opens its resources at once; anything
    /// else is fetched first, for what its own row knows (a selector, the
    /// containers).
    fn managed(&mut self, then: ManagedAction) -> Vec<Effect> {
        let Some((target, row)) = self.managed_target() else { return Vec::new() };
        let view = self.top().map_or(0, View::id);
        match then {
            ManagedAction::Enter if target.kind.is("argoproj.io", "applications") => self.open_app_resources(target),
            ManagedAction::Enter => vec![Effect::FetchManaged { view, target: Box::new(target), then }],
            // Only a pod's logs need its row; anything else says so at once.
            _ if target.kind.is("", "pods") => vec![Effect::FetchManaged { view, target: Box::new(target), then }],
            _ => self.logs_on(&target.kind, TableMode::Resource, row, then == ManagedAction::PreviousLogs),
        }
    }

    fn open_containers(&mut self, pod: &Row) -> Vec<Effect> {
        self.open_containers_of(&pod.namespace, &pod.name)
    }

    /// The watched containers table of one pod.
    fn open_containers_of(&mut self, namespace: &str, pod: &str) -> Vec<Effect> {
        let kind = self.registry.lookup("pods").cloned().expect("builtin");
        let params = WatchParams {
            namespace: Some(namespace.to_owned()),
            label_selector: None,
            field_selector: Some(format!("metadata.name={pod}")),
        };
        let mode = TableMode::Containers { pod: pod.to_owned() };
        vec![self.push_watched(kind, mode, params, Arc::new(ColumnSet::containers()), None, None)]
    }

    fn open_text(&mut self, what: TextKind) -> Vec<Effect> {
        let Some((t, row)) = self.selected() else { return Vec::new() };
        let target = match &t.mode {
            TableMode::Resource => ObjectRef {
                kind: t.kind.clone(),
                namespace: (!row.namespace.is_empty()).then(|| row.namespace.clone()),
                name: row.name.clone(),
            },
            // A container's YAML is its pod's.
            TableMode::Containers { pod } => {
                ObjectRef { kind: t.kind.clone(), namespace: Some(row.namespace.clone()), name: pod.clone() }
            }
            TableMode::AppResources { .. } => match self.managed_target() {
                Some((target, _)) => target,
                None => return Vec::new(),
            },
            TableMode::Contexts
            | TableMode::Forwards
            | TableMode::AppHistory { .. }
            | TableMode::WorkloadHistory { .. }
            | TableMode::Releases
            | TableMode::ReleaseHistory { .. } => return Vec::new(),
        };
        self.push_text(target, what)
    }

    /// Pushes a YAML or describe view of `target`, loading.
    fn push_text(&mut self, target: ObjectRef, what: TextKind) -> Vec<Effect> {
        let id = self.next_id();
        self.views.push(View::Text(TextView {
            id,
            target: target.clone(),
            app: None,
            what,
            lines: Vec::new(),
            loading: true,
            error: None,
            top: 0,
            height: 20,
            wrap: false,
            search: None,
            reveal_match: false,
            helm: None,
        }));
        vec![Effect::Fetch { view: id, target: Box::new(target), what }]
    }

    fn refetch(&mut self) -> Effect {
        let Some(View::Text(t)) = self.views.last_mut() else { unreachable!("called on a text view") };
        t.loading = true;
        match &t.app {
            Some(app) => {
                Effect::FetchDrift { view: t.id, app: Box::new(app.clone()), target: Box::new(t.target.clone()) }
            }
            None => Effect::Fetch { view: t.id, target: Box::new(t.target.clone()), what: t.what },
        }
    }

    /// `D` or `:diff`: the drift view of the selected resource of an app's
    /// resources, or of the one an app's explain finding points at. None
    /// where there's no such resource; a resource that can't be looked at
    /// here (on another cluster, of a kind not served) says why instead.
    pub(super) fn open_drift(&mut self) -> Option<Vec<Effect>> {
        let (app, target) = match self.top()? {
            View::Table(t) => {
                let TableMode::AppResources { app } = &t.mode else { return None };
                let app = app.clone();
                let Some((_, row)) = self.selected() else { return Some(Vec::new()) };
                let kind_name = row.cells.first().cloned().unwrap_or_default();
                if let Some(cluster) = &row.cluster {
                    self.flash_warn(format!("{kind_name}/{} is in cluster {cluster}, not this one", row.name));
                    return Some(Vec::new());
                }
                // A Missing one too: its view says Argo CD will create it.
                let Some(kind) = row.kind.as_deref().cloned() else {
                    self.flash_warn(format!("unknown kind {kind_name}"));
                    return Some(Vec::new());
                };
                let namespace = (!row.namespace.is_empty()).then(|| row.namespace.clone());
                (app, ObjectRef { kind, namespace, name: row.name.clone() })
            }
            View::Explain(e) => {
                let (plural, namespace, name) = e.drift_evidence()?;
                let kind = self.registry.lookup(plural)?.clone();
                (e.target.clone(), ObjectRef { kind, namespace: namespace.clone(), name: name.to_owned() })
            }
            _ => return None,
        };
        let id = self.next_id();
        self.views.push(View::Text(TextView {
            id,
            target: target.clone(),
            app: Some(app.clone()),
            what: TextKind::Drift,
            lines: Vec::new(),
            loading: true,
            error: None,
            top: 0,
            height: 20,
            wrap: false,
            search: None,
            reveal_match: false,
            helm: None,
        }));
        Some(vec![Effect::FetchDrift { view: id, app: Box::new(app), target: Box::new(target) }])
    }

    fn logs_for_selection(&mut self, previous: bool) -> Vec<Effect> {
        let Some((t, row)) = self.selected() else { return Vec::new() };
        let (kind, mode) = (t.kind.clone(), t.mode.clone());
        if let TableMode::AppResources { .. } = mode {
            return self.managed(if previous { ManagedAction::PreviousLogs } else { ManagedAction::Logs });
        }
        self.logs_on(&kind, mode, row, previous)
    }

    /// `l` (`p`: `previous`) on `row`, a row of a `kind` table in `mode`.
    fn logs_on(&mut self, kind: &ResourceKind, mode: TableMode, row: RowRef, previous: bool) -> Vec<Effect> {
        match mode {
            TableMode::Containers { pod } => {
                if previous && row.container_info.first().is_some_and(|c| c.restarts == 0) {
                    self.flash_warn(format!("container {} in {pod} has not restarted — nothing to show", row.name));
                    return Vec::new();
                }
                self.open_logs(
                    LogTarget { namespace: row.namespace.clone(), pod, container: Some(row.name.clone()) },
                    previous,
                )
            }
            TableMode::Resource if kind.is("", "pods") => {
                let row = Row::clone(&row);
                if row.container_info.is_empty() {
                    // Nothing known of the containers but their names.
                    return self.pick_container(&row, row.containers.to_vec(), row.containers.to_vec(), previous);
                }
                if previous { self.previous_logs_of_pod(&row) } else { self.logs_of_pod(&row) }
            }
            _ => {
                self.flash_info("logs are for pods and containers");
                Vec::new()
            }
        }
    }

    /// `l` on a pod: its default container, its only one, or all of them
    /// (init, sidecar and regular, in spec order) in one view.
    fn logs_of_pod(&mut self, row: &Row) -> Vec<Effect> {
        let infos = &row.container_info;
        let target = LogTarget { namespace: row.namespace.clone(), pod: row.name.clone(), container: None };
        match &infos[..] {
            [only] => self.open_logs(LogTarget { container: Some(only.name.clone()), ..target }, false),
            // Never none: `logs_for_selection` picks by name without them. The
            // annotated default comes first, the rest stay in spec order.
            _ => {
                let id = self.next_id();
                let mut containers: Vec<String> = infos.iter().map(|c| c.name.clone()).collect();
                if let Some(at) = row.default_container.as_deref().and_then(|d| containers.iter().position(|c| c == d))
                {
                    containers[..=at].rotate_right(1);
                }
                self.views.push(View::Logs(LogView::all(id, target.clone(), containers.clone())));
                vec![Effect::AllLogs { view: id, target, containers, opts: log_opts(false, None) }]
            }
        }
    }

    /// `p` on a pod: the container that restarted, or a pick of those that
    /// did, the latest to end first.
    fn previous_logs_of_pod(&mut self, row: &Row) -> Vec<Effect> {
        let restarted = container_choice::restarted(&row.container_info);
        match restarted.as_slice() {
            [] => {
                self.flash_warn(format!("no container in {} has restarted — nothing to show", row.name));
                Vec::new()
            }
            [only] => {
                let target = LogTarget {
                    namespace: row.namespace.clone(),
                    pod: row.name.clone(),
                    container: Some(only.name.clone()),
                };
                self.open_logs(target, true)
            }
            many => {
                let width = many.iter().map(|c| c.name.chars().count()).max().unwrap_or(0);
                let items = many
                    .iter()
                    .map(|c| format!("{:<width$}   {}", c.name, container_choice::restart_label(c)))
                    .collect();
                let names = many.iter().map(|c| c.name.clone()).collect();
                self.pick_container(row, items, names, true)
            }
        }
    }

    /// Opens the one container's logs, or asks which (`items` describe
    /// `names`).
    fn pick_container(&mut self, row: &Row, items: Vec<String>, names: Vec<String>, previous: bool) -> Vec<Effect> {
        if names.len() <= 1 {
            let target = LogTarget {
                namespace: row.namespace.clone(),
                pod: row.name.clone(),
                container: names.into_iter().next(),
            };
            return self.open_logs(target, previous);
        }
        let ask = if previous { "which restarted container?" } else { "which container?" };
        self.overlay = Some(Overlay::Pick(Picker {
            title: format!("{} of {}: {ask}", if previous { "Previous logs" } else { "Logs" }, row.name),
            items,
            selected: 0,
            action: PickFor::Logs {
                namespace: row.namespace.clone(),
                pod: row.name.clone(),
                previous,
                containers: names,
            },
        }));
        Vec::new()
    }

    fn open_logs(&mut self, target: LogTarget, previous: bool) -> Vec<Effect> {
        let id = self.next_id();
        self.views.push(View::Logs(LogView::new(id, target.clone(), previous)));
        vec![Effect::Logs { view: id, target, opts: log_opts(previous, None) }]
    }

    /// The `:ctx` rows: each context with its own alias, from its own
    /// config sections.
    pub(super) fn context_rows(&self) -> Vec<RowRef> {
        self.contexts
            .iter()
            .map(|c| {
                let alias = identity::alias(&c.context, &self.config.settings_for(&c.context, false));
                // The full name only when the alias doesn't already say it
                // (`kind-dev` is `dev`; an EKS ARN is not its cluster name).
                let same = c.context.eq_ignore_ascii_case(&alias)
                    || (c.context.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("kind-"))
                        && identity::short_name(&c.context).eq_ignore_ascii_case(&alias));
                let full = if same { String::new() } else { c.context.clone() };
                let namespace = if c.namespace.is_empty() { "default".to_owned() } else { c.namespace.clone() };
                let from = if c.paired { PAIRED.to_owned() } else { String::new() };
                Arc::new(Row {
                    alias: Some(alias),
                    current: c.context == self.info.context,
                    key: c.context.clone(),
                    name: c.context.clone(),
                    // A pair isn't a context of the kubeconfig: say what it is.
                    cells: vec![namespace, identity::short_name(&c.cluster), from, full].into(),
                    ..Row::default()
                })
            })
            .collect()
    }

    /// The `:ctx` tables' rows, from the contexts as they are now.
    fn refresh_context_rows(&mut self) {
        let rows = self.context_rows();
        for view in &mut self.views {
            if let View::Table(t) = view
                && t.mode == TableMode::Contexts
            {
                // The cursor stays on the same context while it's listed.
                let on = t.model.selected().map(|r| r.key.clone());
                t.model.set_rows(rows.clone());
                if let Some(pos) =
                    on.and_then(|k| (0..t.model.len()).find(|&i| t.model.row(i).is_some_and(|r| r.key == k)))
                {
                    t.model.move_to(pos);
                }
                // An empty picker's note (nothing to pick) is stale once there is.
                if !t.model.is_empty() {
                    t.note = None;
                }
            }
        }
        self.dirty = true;
    }

    /// The guardrails' word on deleting the context `name` from the
    /// kubeconfig (`delete` on `contexts`): `None` if denied (flashed),
    /// else whether its name must be typed.
    fn guard_context_delete(&mut self, name: &str) -> Option<bool> {
        let names = ["contexts", "context", "ctx"];
        match evaluate(&self.config.guardrails, name, None, &names, GuardAction::Delete) {
            Verdict::Allow => Some(false),
            Verdict::TypeName => Some(true),
            Verdict::Deny(reason) => {
                self.flash_warn(format!("blocked by guardrail: {reason}"));
                None
            }
        }
    }

    /// `ctrl-d` in `:ctx`: what goes is read from the kubeconfig first,
    /// then confirmed. Never with `--readonly` (a read-only context in the
    /// config doesn't stop it: the kubeconfig isn't the cluster).
    fn delete_context(&mut self) -> Vec<Effect> {
        if self.cli_readonly {
            self.flash_warn("read-only mode: changes are disabled");
            return Vec::new();
        }
        let Some((_, row)) = self.selected() else { return Vec::new() };
        if self.guard_context_delete(&row.name).is_none() {
            return Vec::new();
        }
        vec![Effect::PlanContextDelete { name: row.name.clone() }]
    }

    /// The confirm for deleting `name`, listing exactly what goes; Cancel
    /// first.
    fn context_delete_planned(
        &mut self,
        name: String,
        result: Result<crate::cluster::kubeconfig_edit::Removal, String>,
    ) -> Vec<Effect> {
        let removal = match result {
            Ok(r) => r,
            Err(e) => {
                self.flash_warn(e);
                return Vec::new();
            }
        };
        // Only over the picker it was asked from, and nothing else asking.
        let picker = self.top_table().is_some_and(|t| t.mode == TableMode::Contexts);
        if !picker || self.overlay.is_some() {
            return Vec::new();
        }
        // Asked again: the config may have been reloaded meanwhile.
        let Some(typed) = self.guard_context_delete(&name) else { return Vec::new() };
        let mut lines = vec!["Delete from the kubeconfig (backed up first):".to_owned()];
        lines.extend(removal.lines().into_iter().map(|l| format!("  {l}")));
        let connected = self.server_version != ServerVersion::NoContext && self.info.context == name;
        if removal.current || connected {
            lines.push(crate::cluster::kubeconfig_edit::CURRENT_NOTE.into());
        }
        let typed = typed.then(|| name.clone());
        let confirm = confirmation("Delete", lines, "Delete", typed, Pending::DeleteContext(removal));
        self.overlay = Some(Overlay::Confirm(confirm));
        Vec::new()
    }

    fn open_contexts(&mut self) -> Vec<Effect> {
        let kind = ResourceKind {
            group: String::new(),
            version: String::new(),
            kind: "Context".into(),
            plural: "contexts".into(),
            singular: "context".into(),
            short_names: Vec::new(),
            namespaced: false,
            verbs: Vec::new(),
        };
        // The user and server stay out: the header and the details say who
        // and where, and the picker is for telling contexts apart.
        let columns = Arc::new(ColumnSet::fixed(&["NAMESPACE", "CLUSTER", "FROM", "FULL NAME"]));
        let rows = self.context_rows();
        let mut model = TableModel::new(columns);
        model.set_rows(rows);
        // The cursor starts on the context in use.
        if let Some(pos) = (0..model.len()).find(|&i| model.row(i).is_some_and(|r| r.current)) {
            model.move_to(pos);
        }
        let id = self.next_id();
        self.views.push(View::Table(TableView {
            id,
            kind,
            mode: TableMode::Contexts,
            namespace: None,
            selector: None,
            label_filter: None,
            field_selector: None,
            parent: None,
            pod_counts: None,
            model,
            health: WatchHealth::Live,
            opened: self.clock,
            col_offset: 0,
            hidden_cols: (false, false),
            managed: Vec::new(),
            rollout_namespaces: Default::default(),
            rollouts: Default::default(),
            note: None,
        }));
        // The list shown at once is the one read at connect: read it again.
        vec![Effect::ReadContexts]
    }

    /// `L`: runs the failed credential plugin with the terminal, once per
    /// press, and only when the kubeconfig lets it be interactive.
    fn exec_login(&mut self) -> Vec<Effect> {
        match &self.exec_login {
            None => self.flash_info("no login needed"),
            Some(l) if !l.offered() => {
                let text = format!(
                    "{}'s credential plugin is non-interactive (interactiveMode: Never): log in outside k9s-rs, then :ctx {}",
                    l.context, l.context
                );
                self.flash_warn(text);
            }
            Some(l) => return vec![Effect::ExecLogin { context: l.context.clone(), sso: l.sso.clone() }],
        }
        Vec::new()
    }

    fn switch_context(&mut self, name: &str) -> Vec<Effect> {
        if !self.contexts.is_empty() && !self.contexts.iter().any(|c| c.context == name) {
            self.flash_error(format!("no context named {name:?}"));
            return Vec::new();
        }
        self.flash_info(format!("switching to {name}…"));
        self.switch_pending = true;
        vec![Effect::SwitchContext(name.to_owned())]
    }

    /// `:skin <name>` switches; with no name, says which is on.
    fn set_skin(&mut self, name: Option<&str>) -> Vec<Effect> {
        let Some(name) = name else {
            self.flash_info(format!("skin: {}", self.settings.skin.name()));
            return Vec::new();
        };
        let Some(skin) = Skin::parse(&name.to_lowercase()) else {
            self.flash_error(format!("unknown skin {name:?} (expected auto, dark, light or high-contrast)"));
            return Vec::new();
        };
        self.settings.skin = skin;
        self.flash_info(format!("skin: {}", skin.name()));
        vec![Effect::SetSkin(skin)]
    }

    /// After a failed connect: reads the kubeconfig again, in case the
    /// cluster moved, from the second failure in a row on, at most every
    /// [`FOLLOW_EVERY`] (as of the ticks: the App never reads the clock).
    /// Not while a `:ctx` or a plugin login is pending (but for one after
    /// a failed follow).
    fn follow_kubeconfig(&mut self) -> Vec<Effect> {
        let Some(now) = self.clock else { return Vec::new() };
        let due = self.kubeconfig_checked.is_none_or(|last| now.saturating_duration_since(last) >= FOLLOW_EVERY);
        // A login for a failed follow doesn't stop the next change being
        // followed (the same details aren't tried again).
        let login = self.exec_login.as_ref().is_some_and(|l| l.after != LoginAfter::Follow);
        if self.unreachable_streak < FOLLOW_AFTER || !due || self.switch_pending || login {
            return Vec::new();
        }
        self.kubeconfig_checked = Some(now);
        vec![Effect::FollowKubeconfig { context: self.info.context.clone() }]
    }

    /// The same context on a new cluster, as the kubeconfig now has it: the
    /// views run on (the runtime restarted their feeds there), and so do
    /// the scope, filters and marks.
    fn reconnected(&mut self, info: ClusterInfo, contexts: Vec<ClusterInfo>) -> Vec<Effect> {
        if info.context != self.info.context {
            return Vec::new();
        }
        let server = info.server.trim_end_matches('/').to_owned();
        self.info = info;
        self.contexts = contexts;
        (self.unreachable_streak, self.kubeconfig_checked, self.context_gone_told) = (0, None, false);
        if self.exec_login.as_ref().is_some_and(|l| l.after == LoginAfter::Follow) {
            self.exec_login = None;
        }
        self.server_version = ServerVersion::Loading;
        self.version_asked = true;
        // Their feeds start over there, and report only a failure.
        for v in &mut self.views {
            match v {
                View::Table(t) => t.health = WatchHealth::Live,
                View::Pulses(p) => {
                    p.events.health = WatchHealth::Live;
                    for tile in &mut p.tiles {
                        tile.feed.health = WatchHealth::Live;
                    }
                }
                _ => {}
            }
        }
        self.flash_info(format!("kubeconfig changed: reconnected to {} ({server})", self.info.context));
        let mut effects = vec![
            Effect::FetchServerVersion,
            Effect::Discover,
            // The new client starts as the config says: keep it as it is now.
            Effect::SetClusterReadonly(self.settings.readonly),
        ];
        effects.extend(self.list_namespaces());
        effects
    }

    /// A new cluster: everything starts over, as at launch, with that
    /// context's settings.
    fn context_switched(
        &mut self,
        info: ClusterInfo,
        contexts: Vec<ClusterInfo>,
        settings: Settings,
        remembered: Remembered,
    ) -> Vec<Effect> {
        // Pulses on top (or under the `:ctx` list it was switched from) is
        // opened again on the new cluster, fresh.
        let shown = self.views.iter().rev().find(|v| !matches!(v, View::Table(t) if t.mode == TableMode::Contexts));
        let pulses = matches!(shown, Some(View::Pulses(_)));
        let mut effects = self.stop_all();
        // Ids stay unique across clusters, so a late event from the old
        // one can't land on a new view.
        let next_view = self.next_view;
        // Only the first context picked from a picker start gets the
        // command line's view; later switches open the default view.
        let start_view = if self.first_context { std::mem::take(&mut self.start_view) } else { StartView::default() };
        let compact = self.compact;
        // The config file and the command line are the same for every context.
        let config = std::mem::take(&mut self.config);
        let (cli_readonly, config_path, config_exists) =
            (self.cli_readonly, self.config_path.take(), self.config_exists);
        let kept_edit = self.kept_edit.take();
        // A reload while the switch was on its way: the connector may have
        // read the old file, so the new context gets the new file's
        // settings, and its cluster the new file's read-only.
        let mut settings = settings;
        if self.reloaded_mid_switch {
            let fresh = config.settings_for(&info.context, cli_readonly);
            if fresh.readonly != settings.readonly {
                effects.push(Effect::SetClusterReadonly(fresh.readonly));
            }
            settings = fresh;
        }
        *self = App::connected(info, settings, remembered, start_view);
        self.next_view = next_view;
        self.compact = compact;
        self.config = config;
        self.cli_readonly = cli_readonly;
        self.config_path = config_path;
        self.config_exists = config_exists;
        self.kept_edit = kept_edit;
        self.contexts = contexts;
        self.flash_info(format!("switched to {}", self.info.context));
        effects.extend(self.start());
        if pulses {
            effects.extend(self.open_pulses());
        }
        effects.push(Effect::SetSkin(self.settings.skin));
        effects
    }
}

/// What stops everything `v` runs: its watch, or each of a pulses view's.
fn unwatch(v: &View) -> Vec<Effect> {
    match v {
        View::Pulses(p) => p.watch_ids().into_iter().map(Effect::Unwatch).collect(),
        v => vec![Effect::Unwatch(v.id())],
    }
}

/// Whether `enter` on `row` of a `kind` table goes one level down, rather
/// than to its YAML.
fn drills_down(kind: &ResourceKind, row: &Row) -> bool {
    kind.is("", "pods")
        || kind.is("", "nodes")
        || kind.is("", "namespaces")
        || kind.is("apiextensions.k8s.io", "customresourcedefinitions")
        || kind.is("argoproj.io", "applications")
        || row.selector.is_some()
}

/// `rows` with their PODS cell showing `counts`: `…` while they load, `?`
/// when the pods can't be listed.
fn with_pod_counts(model: &TableModel, rows: Vec<RowRef>, counts: &PodCounts) -> Vec<RowRef> {
    let Some(col) = model.column("PODS") else { return rows };
    rows.into_iter()
        .map(|r| {
            let text = match counts {
                PodCounts::Loading => "…".to_owned(),
                PodCounts::Forbidden => "?".to_owned(),
                PodCounts::Counted(by_node) => by_node.get(&r.name).copied().unwrap_or(0).to_string(),
            };
            if r.cells.get(col).is_none_or(|c| *c == text) {
                return r;
            }
            let mut row = Row::clone(&r);
            row.cells[col] = text;
            Arc::new(row)
        })
        .collect()
}

/// Whether `action` acts on the selected row as an object: inert where a
/// row is a deploy, a revision or a release.
fn object_key(action: Action) -> bool {
    matches!(
        action,
        Action::Enter
            | Action::Yaml
            | Action::Describe
            | Action::Logs
            | Action::PreviousLogs
            | Action::PromoteFull
            | Action::Abort
            | Action::Explain
            | Action::Xray
            | Action::Events
            | Action::JumpToOwner
            | Action::PortForward
            | Action::Delete
            | Action::Kill
            | Action::Edit
            | Action::ShellOrScale
            | Action::Restart
            | Action::HardRefresh
            | Action::Cordon
            | Action::Trigger
            | Action::Rollback
    )
}

/// Copies a deploy's link; without one, its revision, saying why.
fn copy_link(link: argo::history::Link) -> Effect {
    match link {
        argo::history::Link::Url(text) => Effect::Copy { text, note: None },
        argo::history::Link::Plain { text, why } => Effect::Copy { text, note: Some(why) },
    }
}

/// What a key asks of an Argo CD Application: `r`, `R`, `s` and `t`.
fn app_action(action: Action) -> Option<argo::AppAction> {
    Some(match action {
        Action::Restart | Action::Refresh => argo::AppAction::Refresh,
        Action::HardRefresh => argo::AppAction::HardRefresh,
        Action::ShellOrScale => argo::AppAction::Sync,
        Action::Trigger => argo::AppAction::Terminate,
        _ => return None,
    })
}

/// What a key asks of an Argo Rollout: `p`, `ctrl-p`, `a`, and `r` (in its
/// explain, the report's refresh key).
fn rollout_action(action: Action) -> Option<argo::RolloutAction> {
    Some(match action {
        Action::PreviousLogs => argo::RolloutAction::Promote,
        Action::PromoteFull => argo::RolloutAction::PromoteFull,
        Action::Abort => argo::RolloutAction::Abort,
        Action::Restart | Action::Refresh => argo::RolloutAction::Retry,
        _ => return None,
    })
}

/// The guardrail action a Rollout's action is matched as, by its name.
fn rollout_guard(action: argo::RolloutAction) -> GuardAction {
    GuardAction::parse(action.guardrail()).expect("a guardrail action")
}

/// What a workload key that doesn't apply to a Rollout says.
fn rollout_unavailable(action: Action) -> Option<&'static str> {
    match action {
        Action::ShellOrScale => Some("scale isn't available for Rollouts"),
        Action::Rollback => Some("rollback isn't available for Rollouts"),
        _ => None,
    }
}

/// Whether `row` of the table `t` is an Argo Rollout: a row of `:rollouts`,
/// or one among an app's resources.
fn is_rollout_row(t: &TableView, row: &Row) -> bool {
    match &t.mode {
        TableMode::Resource => t.kind.is("argoproj.io", "rollouts"),
        TableMode::AppResources { .. } => argo::is_rollout_row(row),
        _ => false,
    }
}

/// The guardrail action an Application's action is matched as.
fn guard_action(action: argo::AppAction) -> GuardAction {
    match action {
        argo::AppAction::Refresh | argo::AppAction::HardRefresh => GuardAction::Refresh,
        argo::AppAction::Sync => GuardAction::Sync,
        argo::AppAction::Terminate => GuardAction::Terminate,
    }
}

/// A confirmation, starting on Cancel.
fn confirmation(title: &str, lines: Vec<String>, yes: &str, typed: Option<String>, action: Pending) -> Confirm {
    Confirm { title: title.into(), lines, yes: yes.into(), focus_yes: false, typed, input: String::new(), action }
}

/// `confirm` for `action`, with what Argo CD will do about it before the
/// question when an app manages its object. Only a warning.
fn with_managed(mut confirm: Confirm, action: GuardAction, managed: Option<&argo::managed::Managed>) -> Confirm {
    if let Some(m) = managed {
        confirm.lines.insert(0, argo::managed::dialog_line(m, action));
    }
    confirm
}

/// The namespace a guardrail sees `target` in: a Namespace is in itself, so
/// a rule for `payments` protects deleting `payments`.
fn guard_scope(target: &ObjectRef) -> Option<&str> {
    if target.kind.is("", "namespaces") { Some(target.name.as_str()) } else { target.namespace.as_deref() }
}

/// A workload's desired replicas, from its row: READY "1/3" for
/// deployments and statefulsets, DESIRED for replicasets.
fn current_replicas(kind: &ResourceKind, row: &Row, model: &TableModel) -> Option<i32> {
    if kind.plural == "replicasets" {
        return row.cells.get(model.column("DESIRED")?)?.parse().ok();
    }
    row.cells.get(model.column("READY")?)?.split_once('/')?.1.parse().ok()
}

/// "pod shop/web-1", "svc shop/web": what a forward reaches.
fn forward_label(target: &ObjectRef) -> String {
    let what = if target.kind.is("", "services") { "svc" } else { "pod" };
    format!("{what} {}/{}", target.namespace.as_deref().unwrap_or_default(), target.name)
}

/// A forward's error as said in a flash: kube's `ApiError: ` prefix and
/// trailing `(Status { … })` struct dropped, and a pod or service that no
/// longer exists said plainly.
fn forward_error(e: &str) -> String {
    let e = e.strip_prefix("ApiError: ").unwrap_or(e);
    for (prefix, gone) in [("pods \"", "pod is gone"), ("services \"", "service is gone")] {
        if e.starts_with(prefix) && e.contains("\" not found") {
            return gone.to_owned();
        }
    }
    let end = [" (Status {", " (ErrorResponse {"].iter().filter_map(|m| e.find(m)).min().unwrap_or(e.len());
    e[..end].to_owned()
}

/// A port typed by the user.
fn parse_port(input: &str) -> Result<u16, String> {
    input.parse::<u16>().ok().filter(|p| *p > 0).ok_or_else(|| "a port is a number from 1 to 65535".to_owned())
}

/// `:pf` rows: TARGET (the name), LOCAL, REMOTE, CONNECTIONS, STATE.
fn forward_rows(forwards: &[ForwardInfo]) -> Vec<RowRef> {
    forwards
        .iter()
        .map(|f| {
            let (state, health) = match &f.state {
                ForwardState::Listening => ("listening".to_owned(), Health::Ok),
                ForwardState::Error(e) => (format!("error: {e}"), Health::Error),
            };
            Arc::new(Row {
                key: f.id.to_string(),
                name: f.target.clone(),
                cells: vec![format!("127.0.0.1:{}", f.local), f.remote.to_string(), f.connections.to_string(), state]
                    .into(),
                health,
                ..Row::default()
            })
        })
        .collect()
}

const WAITING: &str = "waiting for discovery to find";

/// Config aliases that a `:` command or a built-in resource name keeps
/// from working, as warnings.
pub fn alias_warnings(aliases: &[(String, String)]) -> Vec<String> {
    let mut shadowed = Registry::builtin().shadowed(aliases);
    shadowed.extend(aliases.iter().filter(|(name, _)| command::is_command_word(name)).map(|(name, _)| name.clone()));
    shadowed.into_iter().map(|name| format!("alias {name:?} shadows a built-in name and is ignored")).collect()
}

pub fn waiting_text(name: &str) -> String {
    format!("{WAITING} {name:?}…")
}

/// `-l selector` typed in `/` over a resource list: the selector, empty
/// for none. `None` for anything else.
fn label_input(views: &[View], input: &str) -> Option<Option<String>> {
    let rest = input.strip_prefix("-l")?;
    if !rest.is_empty() && !rest.starts_with(' ') {
        return None;
    }
    let Some(View::Table(t)) = views.last() else { return None };
    if t.mode != TableMode::Resource {
        return None;
    }
    Some(Some(rest.trim().to_owned()).filter(|s| !s.is_empty()))
}

#[cfg(test)]
mod tests;
