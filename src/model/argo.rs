//! What Argo CD Applications and Argo Rollouts say about themselves, read from
//! the objects' `status` and `spec`. Nothing here talks to Argo; it all comes
//! from the Kubernetes objects.

use k8s_openapi::jiff::Timestamp;
use kube::core::DynamicObject;
use serde_json::{Value, json};

use super::registry::Registry;
use super::row::{Health, Row, RowRef};

pub mod history;
pub mod managed;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppSummary {
    /// `status.sync.status`: Synced, OutOfSync, Unknown; `Unknown` if absent.
    pub sync: String,
    /// `status.health.status`: Healthy, Progressing, Degraded, Suspended,
    /// Missing, Unknown; `Unknown` if absent.
    pub health: String,
    /// The first source's revision, 7 characters for a commit; `+N` after it
    /// when the app has N more sources.
    pub revision: String,
    /// "off", "on", "on+prune", "on+heal" or "on+prune+heal".
    pub auto_sync: &'static str,
    /// The latest operation's phase and when it finished (when it started,
    /// while it runs), Unix seconds.
    pub last_op: Option<(String, i64)>,
    /// An error condition's message, else a failed operation's, else empty.
    pub message: String,
    /// An operation is running or being terminated, or one is queued.
    pub operation_running: bool,
    pub health_kind: Health,
}

pub fn app_summary(obj: &DynamicObject) -> AppSummary {
    let d = &obj.data;
    let text = |ptr: &str| d.pointer(ptr).and_then(Value::as_str).unwrap_or_default();
    let or_unknown = |s: &str| if s.is_empty() { "Unknown".to_owned() } else { s.to_owned() };
    let sync = or_unknown(text("/status/sync/status"));
    let health = or_unknown(text("/status/health/status"));

    let op = d.pointer("/status/operationState");
    let phase = op.and_then(|o| o["phase"].as_str()).unwrap_or_default();
    let last_op = op.filter(|_| !phase.is_empty()).and_then(|o| {
        let at = |k: &str| o[k].as_str().and_then(|s| s.parse::<Timestamp>().ok()).map(|t| t.as_second());
        Some((phase.to_owned(), at("finishedAt").or_else(|| at("startedAt"))?))
    });
    let op_failed = matches!(phase, "Failed" | "Error");
    let operation_running =
        matches!(phase, "Running" | "Terminating") || d.get("operation").is_some_and(|o| !o.is_null());

    let error_condition = d
        .pointer("/status/conditions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|c| c["type"].as_str().is_some_and(|t| t.ends_with("Error")));
    // A condition with no message says nothing: the failed operation may.
    let message = match error_condition.and_then(|c| c["message"].as_str()).filter(|m| !m.is_empty()) {
        Some(m) => m,
        None if op_failed => op.and_then(|o| o["message"].as_str()).unwrap_or_default(),
        None => "",
    };
    let message = message.replace('\n', " ");

    let health_kind = if health == "Degraded" || op_failed || error_condition.is_some() {
        Health::Error
    } else if matches!(sync.as_str(), "OutOfSync") || matches!(health.as_str(), "Progressing" | "Missing") {
        Health::Warn
    } else if health == "Suspended" {
        Health::Done
    } else {
        Health::Ok
    };

    AppSummary {
        sync,
        health,
        revision: revision(d),
        auto_sync: auto_sync(d),
        last_op,
        message,
        operation_running,
        health_kind,
    }
}

/// The cluster an app deploys to, when it isn't the one Argo CD runs in
/// (the one its Application is in): `spec.destination`'s name, else its
/// server. Every source of a multi-source app shares that destination.
pub fn remote_cluster(app: &DynamicObject) -> Option<String> {
    let text = |ptr: &str| app.data.pointer(ptr).and_then(Value::as_str).unwrap_or_default();
    let (name, server) = (text("/spec/destination/name"), text("/spec/destination/server"));
    if !name.is_empty() && name != "in-cluster" {
        Some(name.to_owned())
    } else if !server.is_empty() && server != "https://kubernetes.default.svc" {
        Some(server.to_owned())
    } else {
        None
    }
}

/// The revision the app is synced to: the first source's, then `+N` for the
/// other sources.
fn revision(d: &Value) -> String {
    let revisions = d.pointer("/status/sync/revisions").and_then(Value::as_array);
    let first = revisions
        .and_then(|r| r.first())
        .and_then(Value::as_str)
        .or_else(|| d.pointer("/status/sync/revision").and_then(Value::as_str))
        .unwrap_or_default();
    let sources = d.pointer("/spec/sources").and_then(Value::as_array).map_or(0, Vec::len);
    let extra = sources.max(revisions.map_or(0, Vec::len)).saturating_sub(1);
    let first = short_revision(first);
    match (first.is_empty(), extra) {
        (_, 0) => first.to_owned(),
        (true, n) => format!("+{n}"),
        (false, n) => format!("{first} +{n}"),
    }
}

/// A commit's (40 hex) or a SHA-256 commit's (64 hex) first 7 characters;
/// anything else (a branch, a tag such as `20260101`) as it is.
pub fn short_revision(rev: &str) -> &str {
    if matches!(rev.len(), 40 | 64) && rev.bytes().all(|b| b.is_ascii_hexdigit()) { &rev[..7] } else { rev }
}

fn auto_sync(d: &Value) -> &'static str {
    let Some(auto) = d.pointer("/spec/syncPolicy/automated").filter(|a| !a.is_null()) else { return "off" };
    let on = |k: &str| auto[k].as_bool().unwrap_or(false);
    match (on("prune"), on("selfHeal")) {
        (false, false) => "on",
        (true, false) => "on+prune",
        (false, true) => "on+heal",
        (true, true) => "on+prune+heal",
    }
}

/// The cells of an app's managed resources, after NAMESPACE and NAME
/// (KIND is drawn before them).
pub const MANAGED_COLUMNS: [&str; 4] = ["KIND", "SYNC", "HEALTH", "MESSAGE"];
const SYNC_CELL: usize = 1;
const HEALTH_CELL: usize = 2;
const MESSAGE_CELL: usize = 3;

/// An app's managed resources, one row each from `status.resources`, with
/// the kind the cluster serves for it. Problems first (Degraded or Missing,
/// or OutOfSync), then by kind and name. The key is `group/kind/ns/name`.
pub fn managed_rows(app: &DynamicObject, registry: &Registry) -> Vec<RowRef> {
    let cluster = remote_cluster(app);
    let resources = app.data.pointer("/status/resources").and_then(Value::as_array);
    let mut rows: Vec<Row> = resources
        .into_iter()
        .flatten()
        .map(|r| {
            let text = |ptr: &str| r.pointer(ptr).and_then(Value::as_str).unwrap_or_default();
            let (group, kind, namespace, name) = (text("/group"), text("/kind"), text("/namespace"), text("/name"));
            let (sync, health) = (text("/status"), text("/health/status"));
            let row_health = match health {
                "Degraded" => Health::Error,
                "Missing" | "Progressing" => Health::Warn,
                _ if sync == "OutOfSync" => Health::Warn,
                "Suspended" => Health::Done,
                _ => Health::Ok,
            };
            let dash = |s: &str| if s.is_empty() { "-".to_owned() } else { s.to_owned() };
            Row {
                key: format!("{group}/{kind}/{namespace}/{name}"),
                namespace: namespace.to_owned(),
                name: name.to_owned(),
                cells: vec![kind.to_owned(), dash(sync), dash(health), text("/health/message").replace('\n', " ")]
                    .into(),
                health: row_health,
                kind: registry.lookup_kind(group, kind).cloned().map(Box::new),
                cluster: cluster.clone(),
                ..Row::default()
            }
        })
        .collect();
    rank(&mut rows);
    rows.into_iter().map(RowRef::new).collect()
}

/// An app's resources in their order: problems first (Degraded or
/// Missing, OutOfSync, or an Error row such as a child app whose sync
/// failed), then by kind and name.
pub fn rank(rows: &mut [Row]) {
    let problem = |r: &Row| {
        matches!(r.cells.get(HEALTH_CELL).map(String::as_str), Some("Degraded" | "Missing"))
            || r.cells.get(SYNC_CELL).is_some_and(|s| s == "OutOfSync")
            || r.health == Health::Error
    };
    rows.sort_by(|a, b| {
        problem(b)
            .cmp(&problem(a))
            .then_with(|| a.cells[0].cmp(&b.cells[0]))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.namespace.cmp(&b.namespace))
    });
}

/// What the applications table knows of a child app: its HEALTH cell,
/// row health and MESSAGE, by (namespace, name).
pub type ChildApps = std::collections::HashMap<(String, String), (String, Health, String)>;

/// An app's resources with each child Application's health laid over
/// from `children` (`status.resources` has none for them), ranked again.
pub fn with_children(rows: &[RowRef], children: &ChildApps) -> Vec<RowRef> {
    let child = |r: &Row| r.key.starts_with("argoproj.io/Application/");
    if !rows.iter().any(|r| child(r)) {
        return rows.to_vec();
    }
    let mut rows: Vec<Row> = rows.iter().map(|r| Row::clone(r)).collect();
    for r in rows.iter_mut().filter(|r| child(r)) {
        if let Some((health, kind, message)) = children.get(&(r.namespace.clone(), r.name.clone())) {
            let mut cells = r.cells.to_vec();
            cells[HEALTH_CELL] = health.clone();
            if cells[MESSAGE_CELL].is_empty() {
                cells[MESSAGE_CELL] = message.clone();
            }
            r.cells = cells.into();
            r.health = *kind;
        }
    }
    rank(&mut rows);
    rows.into_iter().map(RowRef::new).collect()
}

/// Each Rollout read from the cluster, by (namespace, name).
pub type Rollouts = std::collections::HashMap<(String, String), RolloutSummary>;

/// Where a Rollout has got to, for the MESSAGE of its row:
/// `canary step 1/3 · 50%`, `blueGreen`; none for a spec with neither.
pub fn rollout_progress(s: &RolloutSummary) -> Option<String> {
    match (s.strategy, s.step) {
        ("Canary", Some((index, total))) => Some(match s.weight {
            Some(w) => format!("canary step {index}/{total} · {w}%"),
            None => format!("canary step {index}/{total}"),
        }),
        ("Canary", None) => Some(s.weight.map_or("canary".to_owned(), |w| format!("canary · {w}%"))),
        ("BlueGreen", _) => Some("blueGreen".to_owned()),
        _ => None,
    }
}

/// An app's resources with each Rollout's progress put before Argo CD's
/// message. Health is Argo's, so the ranking stands.
pub fn with_rollouts(rows: &[RowRef], rollouts: &Rollouts) -> Vec<RowRef> {
    if rollouts.is_empty() {
        return rows.to_vec();
    }
    rows.iter()
        .map(|r| {
            let progress = r
                .key
                .starts_with(ROLLOUT_KEY)
                .then(|| rollouts.get(&(r.namespace.clone(), r.name.clone())))
                .flatten()
                .and_then(rollout_progress);
            let Some(progress) = progress else { return r.clone() };
            let mut row = Row::clone(r);
            let mut cells = row.cells.to_vec();
            let message = &mut cells[MESSAGE_CELL];
            *message = if message.is_empty() { progress } else { format!("{progress} · {message}") };
            row.cells = cells.into();
            RowRef::new(row)
        })
        .collect()
}

/// The namespaces holding the app's Rollouts, which is where to read them
/// (one without a namespace is nowhere to look).
pub fn rollout_namespaces(rows: &[RowRef]) -> std::collections::BTreeSet<String> {
    rows.iter()
        .filter(|r| r.key.starts_with(ROLLOUT_KEY) && !r.namespace.is_empty())
        .map(|r| r.namespace.clone())
        .collect()
}

const ROLLOUT_KEY: &str = "argoproj.io/Rollout/";

/// A managed resource that is an Argo Rollout, by its key
/// (`group/kind/ns/name`): known whether or not the cluster serves Rollouts.
pub fn is_rollout_row(row: &Row) -> bool {
    row.key.starts_with("argoproj.io/Rollout/")
}

/// A managed resource Argo CD hasn't created (yet).
pub fn is_missing(row: &Row) -> bool {
    row.cells.get(HEALTH_CELL).is_some_and(|h| h == "Missing")
}

/// What can be asked of an Application: each is a patch to it, which Argo
/// CD's controller acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppAction {
    /// Compare with git again (`argocd.argoproj.io/refresh: normal`).
    Refresh,
    /// The same, with the manifests generated again (`hard`).
    HardRefresh,
    /// Sync to each source's target revision, as the UI's Sync button does.
    Sync,
    /// Stop the running operation, as `argocd app terminate-op` does.
    Terminate,
}

/// Each source's `targetRevision`, in order; empty where none is given
/// (Argo CD's default then: `HEAD` for git, the latest for a Helm chart).
fn target_revisions(app: &DynamicObject) -> Vec<String> {
    let rev = |s: &Value| s["targetRevision"].as_str().unwrap_or_default().to_owned();
    match app.data.pointer("/spec/sources").and_then(Value::as_array) {
        Some(sources) if !sources.is_empty() => sources.iter().map(rev).collect(),
        _ => vec![rev(app.data.pointer("/spec/source").unwrap_or(&Value::Null))],
    }
}

fn multi_source(app: &DynamicObject) -> bool {
    app.data.pointer("/spec/sources").and_then(Value::as_array).is_some_and(|s| !s.is_empty())
}

/// Whether a sync prunes: as the automated sync policy says, else not.
fn prunes(app: &DynamicObject) -> bool {
    app.data.pointer("/spec/syncPolicy/automated/prune").and_then(Value::as_bool).unwrap_or(false)
}

fn app_name(app: &DynamicObject) -> &str {
    app.metadata.name.as_deref().unwrap_or_default()
}

/// The JSON merge patch that asks for `action` on `app`.
pub fn app_patch(action: AppAction, app: &DynamicObject) -> Value {
    let refresh = |how: &str| json!({"metadata": {"annotations": {"argocd.argoproj.io/refresh": how}}});
    match action {
        AppAction::Refresh => refresh("normal"),
        AppAction::HardRefresh => refresh("hard"),
        AppAction::Sync => {
            let options = app.data.pointer("/spec/syncPolicy/syncOptions").cloned().unwrap_or_else(|| json!([]));
            let mut sync = json!({"prune": prunes(app), "syncOptions": options});
            let revisions = target_revisions(app);
            if multi_source(app) {
                sync["revisions"] = json!(revisions);
            } else if !revisions[0].is_empty() {
                sync["revision"] = json!(revisions[0]);
            }
            let mut operation = json!({"initiatedBy": {"username": "k9s-rs"}, "sync": sync});
            if let Some(retry) = app.data.pointer("/spec/syncPolicy/retry").filter(|r| !r.is_null()) {
                operation["retry"] = retry.clone();
            }
            json!({ "operation": operation })
        }
        AppAction::Terminate => json!({"status": {"operationState": {"phase": "Terminating"}}}),
    }
}

/// The confirmation's question: the app and what will happen.
pub fn app_confirmation(action: AppAction, app: &DynamicObject) -> String {
    let name = app_name(app);
    match action {
        AppAction::Refresh => format!("Refresh {name}?"),
        AppAction::HardRefresh => format!("Hard refresh {name}?"),
        AppAction::Sync => {
            let prune = if prunes(app) { "on" } else { "off" };
            let revisions: Vec<String> =
                target_revisions(app).into_iter().map(|r| if r.is_empty() { "HEAD".to_owned() } else { r }).collect();
            format!("Sync {name} to {}? prune: {prune}", revisions.join(", "))
        }
        AppAction::Terminate => format!("Stop the running sync of {name}?"),
    }
}

/// Why `action` can't be asked of `app` as it is now, if it can't. A
/// terminate wants what `argocd app terminate-op` does: an `operation` set
/// and an operation state whose phase hasn't completed.
pub fn app_refusal(action: AppAction, app: &DynamicObject) -> Option<String> {
    match action {
        AppAction::Sync if app_summary(app).operation_running => Some(already_running(app_name(app))),
        AppAction::Terminate => {
            let operation = app.data.get("operation").is_some_and(|o| !o.is_null());
            let phase = app.data.pointer("/status/operationState/phase").and_then(Value::as_str).unwrap_or_default();
            let ongoing = !phase.is_empty() && !matches!(phase, "Succeeded" | "Failed" | "Error");
            (!(operation && ongoing)).then(|| no_operation(app_name(app)))
        }
        _ => None,
    }
}

fn no_operation(name: &str) -> String {
    format!("no operation is running on {name}")
}

/// A refusal of an app or Rollout action, rather than a failure: flashed as
/// a warning wherever it comes from.
pub fn is_refusal(message: &str) -> bool {
    message.starts_with("an operation is already running on ")
        || message.starts_with("no operation is running on ")
        || message.ends_with(KEPT_CHANGING)
        || message.ends_with(CHANGED_SINCE_CONFIRMED)
        || ROLLOUT_REFUSALS.iter().any(|r| message.ends_with(r))
        || is_rollout_forbidden(message)
}

/// The server's own answer to a Rollout patch it forbids (`rollouts.argoproj.io
/// "x" is forbidden: User …`): the user's rights, not a failure.
fn is_rollout_forbidden(message: &str) -> bool {
    message.starts_with("rollouts.argoproj.io ") && message.contains(" is forbidden: ")
}

const KEPT_CHANGING: &str = " kept changing; try again";
const CHANGED_SINCE_CONFIRMED: &str = " changed since you confirmed; try again";

/// A sync or terminate whose pinned patch conflicted again after its one
/// retry; a Rollout's after its third attempt.
pub fn kept_changing(name: &str) -> String {
    format!("{name}{KEPT_CHANGING}")
}

/// A sync or terminate whose app would now be asked something else than
/// what was confirmed (a target revision bumped while the dialog was open);
/// a Rollout action whose question would now be another (paused again at a
/// later step).
pub fn changed_since_confirmed(name: &str) -> String {
    format!("{name}{CHANGED_SINCE_CONFIRMED}")
}

/// A sync refused because one is under way (Review Focus 3).
pub fn already_running(name: &str) -> String {
    format!("an operation is already running on {name}")
}

/// What the flash says once the patch went through.
pub fn app_requested(action: AppAction, name: &str) -> String {
    match action {
        AppAction::Refresh => format!("refresh of {name} requested"),
        AppAction::HardRefresh => format!("hard refresh of {name} requested"),
        AppAction::Sync => format!("sync of {name} requested"),
        AppAction::Terminate => format!("stop of {name}'s sync requested"),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RolloutSummary {
    pub desired: i64,
    pub current: i64,
    pub up_to_date: i64,
    pub available: i64,
    /// "Canary" or "BlueGreen"; "" if the spec has neither.
    pub strategy: &'static str,
    /// A canary's current step index and how many steps it has.
    pub step: Option<(u32, u32)>,
    /// A canary's share of traffic, percent: as the controller reports it,
    /// else the weight the steps so far have set.
    pub weight: Option<u32>,
    pub phase: String,
    pub message: String,
    pub health_kind: Health,
}

pub fn rollout_summary(obj: &DynamicObject) -> RolloutSummary {
    let d = &obj.data;
    let int = |ptr: &str| d.pointer(ptr).and_then(Value::as_i64);
    let strategy = match d.pointer("/spec/strategy") {
        Some(s) if s.get("canary").is_some() => "Canary",
        Some(s) if s.get("blueGreen").is_some() => "BlueGreen",
        _ => "",
    };
    let steps = d.pointer("/spec/strategy/canary/steps").and_then(Value::as_array);
    let index = int("/status/currentStepIndex").unwrap_or(0).max(0) as usize;
    let (step, weight) = match (strategy, steps) {
        ("Canary", Some(steps)) if !steps.is_empty() => {
            let reported = int("/status/canary/weights/canary/weight");
            let set_so_far = steps.iter().take(index).filter_map(|s| s["setWeight"].as_i64()).next_back().unwrap_or(0);
            let weight = reported.unwrap_or(if index >= steps.len() { 100 } else { set_so_far });
            (Some((index as u32, steps.len() as u32)), Some(weight.clamp(0, 100) as u32))
        }
        ("Canary", _) => (None, Some(int("/status/canary/weights/canary/weight").unwrap_or(0).clamp(0, 100) as u32)),
        _ => (None, None),
    };
    let phase = d.pointer("/status/phase").and_then(Value::as_str).unwrap_or_default().to_owned();
    let health_kind = if rollout_aborted(obj) || phase == "Degraded" {
        Health::Error
    } else if matches!(phase.as_str(), "Progressing" | "Paused") {
        Health::Warn
    } else {
        Health::Ok
    };
    RolloutSummary {
        desired: int("/spec/replicas").unwrap_or(1),
        current: int("/status/replicas").unwrap_or(0),
        up_to_date: int("/status/updatedReplicas").unwrap_or(0),
        available: int("/status/availableReplicas").unwrap_or(0),
        strategy,
        step,
        weight,
        phase,
        message: d.pointer("/status/message").and_then(Value::as_str).unwrap_or_default().replace('\n', " "),
        health_kind,
    }
}

/// `spec.paused`: paused by hand (`kubectl argo rollouts pause`).
pub fn rollout_paused_by_hand(ro: &DynamicObject) -> bool {
    ro.data.pointer("/spec/paused").and_then(Value::as_bool).unwrap_or(false)
}

/// `status.pauseConditions`: what the controller paused it for (a pause
/// step, `BlueGreenPause`, an inconclusive analysis).
pub fn rollout_pause_conditions(ro: &DynamicObject) -> Vec<&Value> {
    ro.data.pointer("/status/pauseConditions").and_then(Value::as_array).into_iter().flatten().collect()
}

/// A Rollout's ReplicaSet's pod template hash: its label, else the end of its name.
pub fn rollout_rs_hash(rs: &DynamicObject) -> Option<&str> {
    let label = rs.metadata.labels.as_ref().and_then(|l| l.get("rollouts-pod-template-hash"));
    label.map(String::as_str).or_else(|| rs.metadata.name.as_deref()?.rsplit('-').next())
}

/// `status.abort`: its update was aborted, until retried.
pub fn rollout_aborted(ro: &DynamicObject) -> bool {
    ro.data.pointer("/status/abort").and_then(Value::as_bool).unwrap_or(false)
}

fn rollout_paused(ro: &DynamicObject) -> bool {
    rollout_paused_by_hand(ro) || !rollout_pause_conditions(ro).is_empty()
}

/// An update is under way: the pods it makes aren't the stable ones yet (as
/// the kubectl plugin sees it; a pause alone isn't an update).
fn rollout_updating(ro: &DynamicObject) -> bool {
    let text = |ptr: &str| ro.data.pointer(ptr).and_then(Value::as_str).unwrap_or_default();
    text("/status/currentPodHash") != text("/status/stableRS")
}

/// A pause condition for an analysis that couldn't decide.
pub fn is_inconclusive_pause(condition: &Value) -> bool {
    matches!(condition["reason"].as_str(), Some("InconclusiveAnalysisRun" | "AnalysisRunInconclusive"))
}

/// The canary step a Rollout paused on an inconclusive analysis is at, which
/// a promote skips (as the plugin does): none for one without a step to go
/// past.
fn inconclusive_step(ro: &DynamicObject) -> Option<u32> {
    let s = rollout_summary(ro);
    let (index, total) = s.step.filter(|_| s.strategy == "Canary")?;
    (index < total && rollout_pause_conditions(ro).into_iter().any(is_inconclusive_pause)).then_some(index)
}

/// The Rollout's name, for the texts.
fn rollout_name(ro: &DynamicObject) -> &str {
    ro.metadata.name.as_deref().unwrap_or("this Rollout")
}

/// What can be asked of an Argo Rollout: each is a patch to it (mostly to
/// its status), which the Rollouts controller acts on, as the kubectl
/// plugin does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RolloutAction {
    /// Go on past the current pause (a pause step, blue-green's wait before
    /// promotion, or a pause by hand).
    Promote,
    /// Skip all remaining steps: all traffic to the new version.
    PromoteFull,
    /// Stop the update: traffic back to the stable version.
    Abort,
    /// Start an aborted update again.
    Retry,
}

impl RolloutAction {
    /// The action's name for guardrails: a full promote is a promote.
    pub fn guardrail(&self) -> &'static str {
        match self {
            Self::Promote | Self::PromoteFull => "promote",
            Self::Abort => "abort",
            Self::Retry => "retry",
        }
    }

    /// The action as the flash names it (`full promote of x requested`).
    pub fn verb(&self) -> &'static str {
        match self {
            Self::Promote => "promote",
            Self::PromoteFull => "full promote",
            Self::Abort => "abort",
            Self::Retry => "retry",
        }
    }
}

/// What `rollout_refusal` says after the Rollout's name.
const ROLLOUT_REFUSALS: [&str; 6] = [
    " is aborted; retry it first",
    " isn't paused",
    " has no update to promote",
    " is already aborted",
    " has no update to abort",
    " isn't aborted",
];

/// Why `action` can't be asked of `ro` as it is now, if it can't. An
/// aborted Rollout is only retried: promoting the version just aborted is
/// the wrong default (the plugin would). A Rollout paused by hand with no
/// update can be resumed, but has nothing to fully promote or abort.
pub fn rollout_refusal(action: RolloutAction, ro: &DynamicObject) -> Option<String> {
    let name = rollout_name(ro);
    let aborted = rollout_aborted(ro);
    let [aborted_first, not_paused, nothing_to_promote, already_aborted, nothing_to_abort, not_aborted] =
        ROLLOUT_REFUSALS;
    let refusal = match action {
        RolloutAction::Promote | RolloutAction::PromoteFull if aborted => aborted_first,
        RolloutAction::Promote if !rollout_paused(ro) => not_paused,
        RolloutAction::PromoteFull if !rollout_updating(ro) => nothing_to_promote,
        RolloutAction::Abort if aborted => already_aborted,
        RolloutAction::Abort if !rollout_updating(ro) => nothing_to_abort,
        RolloutAction::Retry if !aborted => not_aborted,
        _ => return None,
    };
    Some(format!("{name}{refusal}"))
}

/// The confirmation's question: the Rollout and what will happen. Steps are
/// numbered as in the table (`currentStepIndex/steps`); the remaining steps
/// of a full promote are those from the current one (not yet done) to the
/// last: at `step 1/8`, 7.
pub fn rollout_confirm(action: RolloutAction, ro: &DynamicObject) -> String {
    let name = rollout_name(ro);
    let s = rollout_summary(ro);
    let skips = if inconclusive_step(ro).is_some() { " (skips the inconclusive analysis)" } else { "" };
    // A canary's step still to finish, and how many steps from it on.
    let at_step = s.step.filter(|&(index, total)| s.strategy == "Canary" && index < total);
    match action {
        RolloutAction::Promote if rollout_paused_by_hand(ro) && rollout_pause_conditions(ro).is_empty() => {
            format!("Resume {name}? (paused by hand)")
        }
        RolloutAction::Promote if s.strategy == "BlueGreen" => {
            format!("Promote {name}: switch traffic to the new version?")
        }
        RolloutAction::Promote => match (at_step, s.weight) {
            (Some((index, total)), Some(w)) => format!("Promote {name} past step {index}/{total} ({w}%){skips}?"),
            (Some((index, total)), None) => format!("Promote {name} past step {index}/{total}{skips}?"),
            (None, _) => format!("Promote {name}?"),
        },
        RolloutAction::PromoteFull => match at_step {
            Some((index, total)) => {
                let left = total - index;
                let steps = if left == 1 { "step" } else { "steps" };
                format!("Fully promote {name}? skips the remaining {left} {steps}; all traffic to the new version")
            }
            None => format!("Fully promote {name}? all traffic to the new version now"),
        },
        RolloutAction::Abort => format!("Abort {name}? traffic goes back to the stable version"),
        RolloutAction::Retry => format!("Retry {name}? starts the update again from the first step"),
    }
}

/// What the flash says once the action's last patch went through.
pub fn rollout_requested(action: RolloutAction, name: &str) -> String {
    format!("{} of {name} requested", action.verb())
}

/// A promote or full promote that resumed the Rollout (its `spec.paused`)
/// but whose status patch then failed for `reason`: what was done, and what
/// wasn't.
pub fn rollout_partial(action: RolloutAction, name: &str, reason: &str) -> String {
    match action {
        RolloutAction::PromoteFull => format!("{name} resumed, but its full promote wasn't requested: {reason}"),
        _ => format!("{name} resumed, but its pause step wasn't cleared: {reason}"),
    }
}

/// A JSON merge patch to a Rollout, whole body (`{"spec": …}` or
/// `{"status": …}`), not yet pinned to a `resourceVersion`.
#[derive(Debug, Clone, PartialEq)]
pub enum RolloutPatch {
    /// To the object itself.
    Spec(Value),
    /// To its `status` subresource.
    Status(Value),
}

/// The patches that ask for `action` on `ro`, in the order to send them. A
/// promote or full promote first unpauses the spec
/// if paused by hand. Then a promote clears the pause conditions if any
/// (past an inconclusive analysis, it also moves to the next step and lifts
/// the controller's pause); a full promote asks for `promoteFull`.
pub fn rollout_patches(action: RolloutAction, ro: &DynamicObject) -> Vec<RolloutPatch> {
    let status = |s: Value| RolloutPatch::Status(json!({ "status": s }));
    let unpause = rollout_paused_by_hand(ro).then(|| RolloutPatch::Spec(json!({"spec": {"paused": false}})));
    match action {
        RolloutAction::Promote => {
            let clear = match inconclusive_step(ro) {
                Some(i) => Some(json!({"pauseConditions": null, "controllerPause": false, "currentStepIndex": i + 1})),
                None if !rollout_pause_conditions(ro).is_empty() => Some(json!({"pauseConditions": null})),
                None => None,
            };
            unpause.into_iter().chain(clear.map(status)).collect()
        }
        RolloutAction::PromoteFull => unpause.into_iter().chain([status(json!({"promoteFull": true}))]).collect(),
        RolloutAction::Abort => vec![status(json!({"abort": true}))],
        RolloutAction::Retry => vec![status(json!({"abort": false}))],
    }
}

#[cfg(test)]
mod tests;
