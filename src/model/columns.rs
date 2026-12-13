//! Which columns a kind shows, and how an object becomes a [`Row`].
//!
//! Core kinds get the columns `kubectl get` shows. CRDs get their
//! `additionalPrinterColumns`. Anything else gets NAME and AGE.

use std::collections::BTreeMap;

use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, ReplicaSet, StatefulSet};
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::core::v1::{
    ConfigMap, ContainerStatus, Event, Namespace, Node, PersistentVolume, PersistentVolumeClaim, Pod, Secret, Service,
};
use k8s_openapi::api::networking::v1::Ingress;
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::Time;
use k8s_openapi::jiff::Timestamp;
use kube::core::DynamicObject;
use serde::de::DeserializeOwned;

use super::argo;
use super::container_choice;
use super::jsonpath::JsonPath;
use super::pod_status;
use super::quantity;
use super::registry::ResourceKind;
use super::row::{Health, OwnerRef, Row};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColKind {
    Text,
    /// Sorted numerically, right-aligned.
    Number,
    /// A time, drawn as an age. The cell holds Unix seconds, or is empty
    /// for the object's creation time.
    Age,
    /// A pod's or node's CPU use, in millicores. Not in the row: drawn from
    /// the table's usage map (metrics.k8s.io), and absent without one.
    Cpu,
    /// Memory use, in bytes; like [`ColKind::Cpu`].
    Mem,
    /// A node's CPU use as a share of its allocatable CPU.
    CpuPct,
    /// A node's memory use as a share of its allocatable memory.
    MemPct,
    /// An Argo CD operation: the cell is `<phase> <unix seconds>` (empty:
    /// none), drawn as `<phase> <age>` so the age keeps counting.
    Op,
}

impl ColKind {
    /// A column of live usage, whose cells are empty in the row.
    pub fn is_metric(self) -> bool {
        matches!(self, Self::Cpu | Self::Mem | Self::CpuPct | Self::MemPct)
    }

    /// Right-aligned: numbers and usage.
    pub fn right(self) -> bool {
        self == Self::Number || self.is_metric()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub kind: ColKind,
    /// Hidden first when the table doesn't fit (kubectl's `-o wide` ones).
    pub optional: bool,
}

impl Column {
    /// The column that shows the object's age (empty cell: creation time).
    pub fn is_creation(&self) -> bool {
        self.kind == ColKind::Age && self.name == "AGE"
    }

    pub fn new(name: &str, kind: ColKind) -> Self {
        Self { name: name.into(), kind, optional: false }
    }
}

/// Columns kubectl only shows with `-o wide`.
const OPTIONAL: &[&str] = &["IP", "NODE", "INTERNAL-IP", "VOLUME", "ACCESS MODES", "ADDRESS", "PORTS", "CLAIM"];

/// A CRD's `additionalPrinterColumns` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrinterColumn {
    pub name: String,
    /// "string", "integer", "number", "boolean" or "date".
    pub type_: String,
    pub json_path: String,
    pub priority: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Builtin {
    Pod,
    Deployment,
    StatefulSet,
    DaemonSet,
    ReplicaSet,
    Service,
    Node,
    Namespace,
    ConfigMap,
    Secret,
    Job,
    CronJob,
    Ingress,
    Pvc,
    Pv,
    Event,
    /// Argo CD's `argoproj.io` Application.
    Application,
    /// Argo Rollouts' `argoproj.io` Rollout.
    Rollout,
    /// One row per container of a pod.
    Containers,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Projector {
    /// Rows are made by the app, not from objects (contexts).
    None,
    Generic,
    Builtin(Builtin),
    /// One path per column; `None` for the creation-time AGE column.
    Printer(Vec<Option<JsonPath>>),
    /// An Argo CD Application's managed resources, their kinds resolved
    /// with the registry.
    AppResources(std::sync::Arc<super::registry::Registry>),
    /// An Argo CD Application's deploys, from its `status.history`.
    AppHistory,
}

/// The columns after NAMESPACE and NAME, which every table has.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColumnSet {
    pub columns: Vec<Column>,
    projector: Projector,
}

use ColKind::{Age, Cpu, CpuPct, Mem, MemPct, Number, Op, Text};

fn cols(spec: &[(&str, ColKind)]) -> Vec<Column> {
    spec.iter().map(|(n, k)| Column { optional: OPTIONAL.contains(n), ..Column::new(n, *k) }).collect()
}

impl ColumnSet {
    pub fn for_kind(kind: &ResourceKind) -> Self {
        let builtin = match (kind.group.as_str(), kind.plural.as_str()) {
            ("", "pods") => Builtin::Pod,
            ("apps", "deployments") => Builtin::Deployment,
            ("apps", "statefulsets") => Builtin::StatefulSet,
            ("apps", "daemonsets") => Builtin::DaemonSet,
            ("apps", "replicasets") => Builtin::ReplicaSet,
            ("", "services") => Builtin::Service,
            ("", "nodes") => Builtin::Node,
            ("", "namespaces") => Builtin::Namespace,
            ("", "configmaps") => Builtin::ConfigMap,
            ("", "secrets") => Builtin::Secret,
            ("batch", "jobs") => Builtin::Job,
            ("batch", "cronjobs") => Builtin::CronJob,
            ("networking.k8s.io", "ingresses") => Builtin::Ingress,
            ("", "persistentvolumeclaims") => Builtin::Pvc,
            ("", "persistentvolumes") => Builtin::Pv,
            ("", "events") => Builtin::Event,
            ("argoproj.io", "applications") => Builtin::Application,
            ("argoproj.io", "rollouts") => Builtin::Rollout,
            _ => return Self { columns: cols(&[("AGE", Age)]), projector: Projector::Generic },
        };
        let columns = cols(match builtin {
            Builtin::Pod => &[
                ("READY", Text),
                ("STATUS", Text),
                ("RESTARTS", Number),
                ("IP", Text),
                ("NODE", Text),
                ("CPU", Cpu),
                ("MEM", Mem),
                ("AGE", Age),
            ],
            Builtin::Deployment => {
                &[("READY", Text), ("STATUS", Text), ("UP-TO-DATE", Number), ("AVAILABLE", Number), ("AGE", Age)]
            }
            Builtin::StatefulSet => &[("READY", Text), ("STATUS", Text), ("AGE", Age)],
            Builtin::DaemonSet => &[
                ("DESIRED", Number),
                ("CURRENT", Number),
                ("READY", Number),
                ("STATUS", Text),
                ("UP-TO-DATE", Number),
                ("AVAILABLE", Number),
                ("AGE", Age),
            ],
            Builtin::ReplicaSet => &[("DESIRED", Number), ("CURRENT", Number), ("READY", Number), ("AGE", Age)],
            Builtin::Service => {
                &[("TYPE", Text), ("CLUSTER-IP", Text), ("EXTERNAL-IP", Text), ("PORT(S)", Text), ("AGE", Age)]
            }
            Builtin::Node => &[
                ("STATUS", Text),
                ("ROLES", Text),
                ("PODS", Number),
                ("VERSION", Text),
                ("INTERNAL-IP", Text),
                ("CPU", Cpu),
                ("MEM", Mem),
                ("%CPU", CpuPct),
                ("%MEM", MemPct),
                ("AGE", Age),
            ],
            Builtin::Namespace => &[("STATUS", Text), ("AGE", Age)],
            Builtin::ConfigMap => &[("DATA", Number), ("AGE", Age)],
            Builtin::Secret => &[("TYPE", Text), ("DATA", Number), ("AGE", Age)],
            Builtin::Job => &[("STATUS", Text), ("COMPLETIONS", Text), ("AGE", Age)],
            Builtin::CronJob => {
                &[("SCHEDULE", Text), ("SUSPEND", Text), ("ACTIVE", Number), ("LAST SCHEDULE", Age), ("AGE", Age)]
            }
            Builtin::Ingress => &[("CLASS", Text), ("HOSTS", Text), ("ADDRESS", Text), ("PORTS", Text), ("AGE", Age)],
            Builtin::Pvc => &[
                ("STATUS", Text),
                ("VOLUME", Text),
                ("CAPACITY", Text),
                ("ACCESS MODES", Text),
                ("STORAGECLASS", Text),
                ("AGE", Age),
            ],
            Builtin::Pv => &[
                ("CAPACITY", Text),
                ("ACCESS MODES", Text),
                ("RECLAIM POLICY", Text),
                ("STATUS", Text),
                ("CLAIM", Text),
                ("STORAGECLASS", Text),
                ("AGE", Age),
            ],
            Builtin::Event => {
                &[("LAST SEEN", Age), ("TYPE", Text), ("REASON", Text), ("OBJECT", Text), ("MESSAGE", Text)]
            }
            Builtin::Application => &[
                ("SYNC", Text),
                ("HEALTH", Text),
                ("REVISION", Text),
                ("AUTO-SYNC", Text),
                ("LAST SYNC", Op),
                ("MESSAGE", Text),
            ],
            Builtin::Rollout => &[
                ("DESIRED", Number),
                ("CURRENT", Number),
                ("UP-TO-DATE", Number),
                ("AVAILABLE", Number),
                ("STRATEGY", Text),
                ("STEP", Text),
                ("WEIGHT", Text),
                ("PHASE", Text),
                ("MESSAGE", Text),
            ],
            Builtin::Containers => unreachable!("built by ColumnSet::containers"),
        });
        Self { columns, projector: Projector::Builtin(builtin) }
    }

    /// A pod's containers, one row each.
    pub fn containers() -> Self {
        Self {
            columns: cols(&[
                ("TYPE", Text),
                ("IMAGE", Text),
                ("READY", Text),
                ("STATE", Text),
                ("RESTARTS", Number),
                ("AGE", Age),
            ]),
            projector: Projector::Builtin(Builtin::Containers),
        }
    }

    /// An Argo CD Application's managed resources, a row each.
    pub fn app_resources(registry: std::sync::Arc<super::registry::Registry>) -> Self {
        Self { columns: cols(&argo::MANAGED_COLUMNS.map(|n| (n, Text))), projector: Projector::AppResources(registry) }
    }

    /// An Argo CD Application's deploys, a row each, newest first.
    pub fn app_history() -> Self {
        let kind = |n: &str| if n == "DEPLOYED" { Age } else { Text };
        Self { columns: cols(&argo::history::HISTORY_COLUMNS.map(|n| (n, kind(n)))), projector: Projector::AppHistory }
    }

    /// Columns for rows the app makes itself.
    pub fn fixed(names: &[&str]) -> Self {
        Self { columns: names.iter().map(|n| Column::new(n, Text)).collect(), projector: Projector::None }
    }

    /// Columns, each of its kind, for rows the app makes itself.
    pub fn fixed_kinds(spec: &[(&str, ColKind)]) -> Self {
        Self { columns: cols(spec), projector: Projector::None }
    }

    /// A CRD's printer columns. Wide-only ones (priority > 0) and paths we
    /// can't evaluate are left out; AGE is added if the CRD has none.
    pub fn from_printer_columns(printer: &[PrinterColumn]) -> Self {
        let mut columns = Vec::new();
        let mut paths = Vec::new();
        for p in printer.iter().filter(|p| p.priority == 0) {
            let path = p.json_path.trim();
            if path == ".metadata.name" || path == ".metadata.namespace" {
                continue;
            }
            let kind = match p.type_.as_str() {
                "date" => Age,
                "integer" | "number" => Number,
                _ => Text,
            };
            if kind == Age && path == ".metadata.creationTimestamp" {
                columns.push(Column::new(&p.name.to_uppercase(), Age));
                paths.push(None);
                continue;
            }
            match JsonPath::parse(path) {
                Ok(jp) => {
                    columns.push(Column::new(&p.name.to_uppercase(), kind));
                    paths.push(Some(jp));
                }
                Err(e) => tracing::debug!("skipping printer column {}: {e}", p.name),
            }
        }
        if !columns.iter().any(|c| c.kind == Age && c.name == "AGE") {
            columns.push(Column::new("AGE", Age));
            paths.push(None);
        }
        Self { columns, projector: Projector::Printer(paths) }
    }

    /// No kind-specific columns: worth asking whether it's a CRD with
    /// printer columns.
    pub fn is_generic(&self) -> bool {
        self.projector == Projector::Generic
    }

    /// The rows for one object: one, except for containers, an app's
    /// resources and an app's deploys.
    pub fn rows(&self, obj: &DynamicObject) -> Vec<Row> {
        match self.projector {
            Projector::Builtin(Builtin::Containers) => container_rows(obj),
            Projector::AppResources(ref registry) => {
                argo::managed_rows(obj, registry).into_iter().map(std::sync::Arc::unwrap_or_clone).collect()
            }
            Projector::AppHistory => {
                argo::history::history_rows(obj).into_iter().map(std::sync::Arc::unwrap_or_clone).collect()
            }
            Projector::None => Vec::new(),
            _ => vec![self.project(obj)],
        }
    }

    pub fn project(&self, obj: &DynamicObject) -> Row {
        let meta = &obj.metadata;
        let namespace = meta.namespace.clone().unwrap_or_default();
        let name = meta.name.clone().unwrap_or_default();
        let key = meta.uid.clone().unwrap_or_else(|| format!("{namespace}/{name}"));
        let created = meta.creation_timestamp.as_ref().map(|t| t.0.as_second());
        let labels = meta.labels.iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect();
        let (mut cells, health) = match &self.projector {
            Projector::Generic | Projector::None | Projector::AppResources(_) | Projector::AppHistory => {
                (Vec::new(), Health::Ok)
            }
            Projector::Builtin(b) => builtin_cells(*b, obj),
            Projector::Printer(paths) => {
                let value = serde_json::to_value(obj).unwrap_or_default();
                let cells = paths
                    .iter()
                    .zip(&self.columns)
                    .map(|(p, c)| match (p, c.kind) {
                        (None, _) => String::new(),
                        (Some(p), Age) => {
                            p.eval(&value).first().and_then(|v| v.as_str()).map(time_cell).unwrap_or_default()
                        }
                        (Some(p), _) => p.text(&value),
                    })
                    .collect();
                (cells, Health::Ok)
            }
        };
        cells.resize(self.columns.len(), String::new());
        let (selector, containers) = match &self.projector {
            Projector::Builtin(b) => (selector(*b, obj), container_names(*b, obj)),
            _ => (None, Box::default()),
        };
        let (container_info, default_container) = match &self.projector {
            Projector::Builtin(Builtin::Pod) => {
                (container_choice::summaries(obj), container_choice::default_container(obj))
            }
            _ => (Box::default(), None),
        };
        let owner = meta.owner_references.iter().flatten().find(|o| o.controller == Some(true)).map(|o| OwnerRef {
            api_version: o.api_version.clone(),
            kind: o.kind.clone(),
            name: o.name.clone(),
        });
        let allocatable = match &self.projector {
            Projector::Builtin(Builtin::Node) => node_allocatable(obj),
            _ => None,
        };
        let occurrences = match &self.projector {
            Projector::Builtin(Builtin::Event) => event_occurrences(obj),
            _ => None,
        };
        let destination = match &self.projector {
            Projector::Builtin(Builtin::Application) => in_cluster_destination(obj),
            _ => None,
        };
        Row {
            key,
            namespace,
            name,
            cells: cells.into(),
            allocatable,
            created,
            health,
            labels,
            selector,
            containers,
            container_info,
            default_container,
            owner,
            alias: None,
            current: false,
            kind: None,
            cluster: None,
            deploy_links: None,
            images: Box::default(),
            tracked_app: crate::model::argo::managed::tracked_app_name(obj),
            record: None,
            occurrences,
            destination,
        }
    }
}

/// The namespace an Argo CD Application deploys into, when that is in
/// this cluster (the one Argo CD runs in: destination `in-cluster`, or the
/// API server's in-cluster address); `None` for another cluster's.
fn in_cluster_destination(obj: &DynamicObject) -> Option<String> {
    let text = |ptr: &str| obj.data.pointer(ptr).and_then(|v| v.as_str());
    let here = text("/spec/destination/server") == Some("https://kubernetes.default.svc")
        || text("/spec/destination/name") == Some("in-cluster");
    here.then(|| text("/spec/destination/namespace")).flatten().map(str::to_owned)
}

/// How often an event happened: its series' count, else its own.
fn event_occurrences(obj: &DynamicObject) -> Option<u32> {
    let count = |path: &str| obj.data.pointer(path)?.as_u64().and_then(|n| u32::try_from(n).ok());
    count("/series/count").or_else(|| count("/count"))
}

/// A node's allocatable CPU (millicores) and memory (bytes), for %CPU and %MEM.
fn node_allocatable(obj: &DynamicObject) -> Option<(u64, u64)> {
    let at = |key: &str| obj.data.pointer(&format!("/status/allocatable/{key}"))?.as_str();
    Some((quantity::cpu_milli(at("cpu")?)?, quantity::bytes(at("memory")?)?))
}

/// `matchLabels` and `matchExpressions` as a label selector string.
pub fn selector_string(sel: &LabelSelector) -> Option<String> {
    let mut parts: Vec<String> = sel.match_labels.iter().flatten().map(|(k, v)| format!("{k}={v}")).collect();
    for e in sel.match_expressions.iter().flatten() {
        let values = e.values.clone().unwrap_or_default().join(",");
        parts.push(match e.operator.as_str() {
            "In" => format!("{} in ({values})", e.key),
            "NotIn" => format!("{} notin ({values})", e.key),
            "Exists" => e.key.clone(),
            "DoesNotExist" => format!("!{}", e.key),
            _ => continue,
        });
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

fn selector(b: Builtin, obj: &DynamicObject) -> Option<String> {
    let spec = obj.data.get("spec")?;
    match b {
        Builtin::Deployment | Builtin::StatefulSet | Builtin::DaemonSet | Builtin::ReplicaSet | Builtin::Job => {
            let sel: LabelSelector = serde_json::from_value(spec.get("selector")?.clone()).ok()?;
            selector_string(&sel)
        }
        // One with a `workloadRef` has only the selector its status reports.
        Builtin::Rollout => spec
            .get("selector")
            .and_then(|s| serde_json::from_value::<LabelSelector>(s.clone()).ok())
            .and_then(|s| selector_string(&s))
            .or_else(|| obj.data.pointer("/status/selector")?.as_str().filter(|s| !s.is_empty()).map(str::to_owned)),
        Builtin::Service => {
            let map: BTreeMap<String, String> = serde_json::from_value(spec.get("selector")?.clone()).ok()?;
            let parts: Vec<String> = map.iter().map(|(k, v)| format!("{k}={v}")).collect();
            (!parts.is_empty()).then(|| parts.join(","))
        }
        _ => None,
    }
}

fn container_names(b: Builtin, obj: &DynamicObject) -> Box<[String]> {
    if b != Builtin::Pod {
        return Box::default();
    }
    let names = |field: &str| {
        obj.data["spec"][field]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|c| c["name"].as_str().map(str::to_owned))
            .collect::<Vec<_>>()
    };
    let mut all = names("initContainers");
    all.extend(names("containers"));
    all.into()
}

fn container_rows(obj: &DynamicObject) -> Vec<Row> {
    let Some(pod) = typed::<Pod>(obj) else { return Vec::new() };
    let infos = container_choice::summaries(obj);
    let uid = pod.metadata.uid.clone().unwrap_or_default();
    let ns = pod.metadata.namespace.clone().unwrap_or_default();
    let spec = pod.spec.unwrap_or_default();
    let status = pod.status.unwrap_or_default();
    let statuses: Vec<ContainerStatus> = status
        .init_container_statuses
        .unwrap_or_default()
        .into_iter()
        .chain(status.container_statuses.unwrap_or_default())
        .collect();
    let init = spec.init_containers.unwrap_or_default().into_iter().map(|c| (c, true));
    let main = spec.containers.into_iter().map(|c| (c, false));
    init.chain(main)
        .map(|(c, is_init)| {
            let cs = statuses.iter().find(|s| s.name == c.name);
            let state = cs.and_then(|s| s.state.as_ref());
            let (text, started, health) = if let Some(r) = state.and_then(|s| s.running.as_ref()) {
                let ready = cs.is_some_and(|s| s.ready);
                ("Running".to_owned(), r.started_at.as_ref(), if ready { Health::Ok } else { Health::Warn })
            } else if let Some(w) = state.and_then(|s| s.waiting.as_ref()) {
                let reason = w.reason.clone().unwrap_or_else(|| "Waiting".into());
                let health = if reason == "ContainerCreating" || reason == "PodInitializing" {
                    Health::Warn
                } else {
                    Health::Error
                };
                (reason, None, health)
            } else if let Some(t) = state.and_then(|s| s.terminated.as_ref()) {
                let reason = t.reason.clone().unwrap_or_else(|| format!("ExitCode:{}", t.exit_code));
                (reason, t.started_at.as_ref(), if t.exit_code == 0 { Health::Done } else { Health::Error })
            } else {
                ("Pending".to_owned(), None, Health::Warn)
            };
            let cells = vec![
                if is_init { "init" } else { "main" }.to_owned(),
                c.image.clone().unwrap_or_default(),
                cs.is_some_and(|s| s.ready).to_string(),
                text,
                cs.map_or(0, |s| s.restart_count).to_string(),
                time(started),
            ];
            Row {
                key: format!("{uid}/{}", c.name),
                namespace: ns.clone(),
                name: c.name.clone(),
                cells: cells.into(),
                created: None,
                health,
                container_info: infos.iter().filter(|i| i.name == c.name).cloned().collect(),
                ..Row::default()
            }
        })
        .collect()
}

/// An RFC 3339 time as an Age cell (Unix seconds).
fn time_cell(s: &str) -> String {
    s.parse::<Timestamp>().map(|t| t.as_second().to_string()).unwrap_or_default()
}

fn time(t: Option<&Time>) -> String {
    t.map(|t| t.0.as_second().to_string()).unwrap_or_default()
}

fn typed<K: DeserializeOwned>(obj: &DynamicObject) -> Option<K> {
    serde_json::to_value(obj).ok().and_then(|v| serde_json::from_value(v).ok())
}

fn or_dash(s: String) -> String {
    if s.is_empty() { "-".into() } else { s }
}

/// An [`ColKind::Op`] cell's phase and Unix time.
pub fn split_op(cell: &str) -> Option<(&str, i64)> {
    let (phase, at) = cell.rsplit_once(' ')?;
    Some((phase, at.parse().ok()?))
}

fn or_none(s: String) -> String {
    if s.is_empty() { "<none>".into() } else { s }
}

fn quantity(q: Option<&Quantity>) -> String {
    q.map(|q| q.0.clone()).unwrap_or_default()
}

fn access_modes(modes: Option<&Vec<String>>) -> String {
    let short = |m: &str| {
        match m {
            "ReadWriteOnce" => "RWO",
            "ReadOnlyMany" => "ROX",
            "ReadWriteMany" => "RWX",
            "ReadWriteOncePod" => "RWOP",
            other => other,
        }
        .to_owned()
    };
    modes.map(|m| m.iter().map(|m| short(m)).collect::<Vec<_>>().join(",")).unwrap_or_default()
}

fn replicas_health(ready: i32, desired: i32) -> Health {
    if ready >= desired { Health::Ok } else { Health::Warn }
}

/// The STATUS cell and row health of a workload that rolls out replicas.
pub(crate) fn rollout_status(desired: i32, ready: i32, updated: i32) -> (&'static str, Health) {
    if desired == 0 {
        ("Scaled to 0", Health::Done)
    } else if updated < desired || ready < desired {
        ("Progressing", Health::Warn)
    } else {
        ("Ready", Health::Ok)
    }
}

/// A Job's STATUS: Complete, Failed, Suspended or Running.
pub(crate) fn job_status(job: &Job) -> (&'static str, Health) {
    let conditions = job.status.as_ref().and_then(|s| s.conditions.as_deref()).unwrap_or_default();
    let cond = |t: &str| conditions.iter().any(|c| c.type_ == t && c.status == "True");
    if cond("Complete") {
        ("Complete", Health::Done)
    } else if cond("Failed") {
        ("Failed", Health::Error)
    } else if job.spec.as_ref().and_then(|s| s.suspend).unwrap_or(false) {
        ("Suspended", Health::Warn)
    } else {
        ("Running", Health::Ok)
    }
}

/// A Job's COMPLETIONS: pods succeeded of those wanted, `1/3`.
pub(crate) fn job_completions(job: &Job) -> String {
    let done = job.status.as_ref().and_then(|s| s.succeeded).unwrap_or(0);
    format!("{done}/{}", job.spec.as_ref().and_then(|s| s.completions).unwrap_or(1))
}

/// A Deployment's STATUS. Scaled to 0 comes first so a stale failing condition on an idle deployment does not
/// show; then Unavailable (what the workload is now) before Stalled (why a rollout stopped); then the rollout.
pub(crate) fn deployment_status(d: &Deployment) -> (&'static str, Health) {
    let desired = d.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
    let st = d.status.clone().unwrap_or_default();
    if desired == 0 {
        return ("Scaled to 0", Health::Done);
    }
    let conditions = st.conditions.as_deref().unwrap_or_default();
    if conditions.iter().any(|c| c.type_ == "Available" && c.status == "False") {
        return ("Unavailable", Health::Error);
    }
    let deadline = |c: &&k8s_openapi::api::apps::v1::DeploymentCondition| {
        c.type_ == "Progressing" && c.reason.as_deref() == Some("ProgressDeadlineExceeded")
    };
    if conditions.iter().any(|c| deadline(&c)) {
        return ("Stalled", Health::Error);
    }
    rollout_status(desired, st.ready_replicas.unwrap_or(0), st.updated_replicas.unwrap_or(0))
}

fn builtin_cells(b: Builtin, obj: &DynamicObject) -> (Vec<String>, Health) {
    let n = |i: Option<i32>| i.unwrap_or(0).to_string();
    match b {
        Builtin::Pod => {
            let s = pod_status::summarize(obj);
            let at = |ptr: &str| obj.data.pointer(ptr).and_then(|v| v.as_str()).unwrap_or_default().to_owned();
            let cells = vec![
                s.ready,
                s.status,
                s.restarts.to_string(),
                or_none(at("/status/podIP")),
                or_none(at("/spec/nodeName")),
            ];
            (cells, s.health)
        }
        Builtin::Deployment => {
            let Some(d) = typed::<Deployment>(obj) else { return (Vec::new(), Health::Warn) };
            let desired = d.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
            let (status, health) = deployment_status(&d);
            let st = d.status.unwrap_or_default();
            let ready = st.ready_replicas.unwrap_or(0);
            let cells = vec![
                format!("{ready}/{desired}"),
                status.to_owned(),
                n(st.updated_replicas),
                n(st.available_replicas),
                String::new(),
            ];
            (cells, health)
        }
        Builtin::StatefulSet => {
            let Some(s) = typed::<StatefulSet>(obj) else { return (Vec::new(), Health::Warn) };
            let desired = s.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
            let st = s.status.unwrap_or_default();
            let ready = st.ready_replicas.unwrap_or(0);
            let (status, health) = rollout_status(desired, ready, st.updated_replicas.unwrap_or(0));
            (vec![format!("{ready}/{desired}"), status.to_owned(), String::new()], health)
        }
        Builtin::DaemonSet => {
            let Some(d) = typed::<DaemonSet>(obj) else { return (Vec::new(), Health::Warn) };
            let s = d.status.unwrap_or_default();
            let (status, health) =
                rollout_status(s.desired_number_scheduled, s.number_ready, s.updated_number_scheduled.unwrap_or(0));
            let cells = vec![
                s.desired_number_scheduled.to_string(),
                s.current_number_scheduled.to_string(),
                s.number_ready.to_string(),
                status.to_owned(),
                n(s.updated_number_scheduled),
                n(s.number_available),
                String::new(),
            ];
            (cells, health)
        }
        Builtin::ReplicaSet => {
            let Some(r) = typed::<ReplicaSet>(obj) else { return (Vec::new(), Health::Warn) };
            let desired = r.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
            let s = r.status.unwrap_or_default();
            let ready = s.ready_replicas.unwrap_or(0);
            let health = if desired == 0 { Health::Done } else { replicas_health(ready, desired) };
            (vec![desired.to_string(), s.replicas.to_string(), ready.to_string(), String::new()], health)
        }
        Builtin::Service => {
            let Some(svc) = typed::<Service>(obj) else { return (Vec::new(), Health::Ok) };
            let spec = svc.spec.unwrap_or_default();
            let type_ = spec.type_.clone().unwrap_or_else(|| "ClusterIP".into());
            let mut external: Vec<String> = svc
                .status
                .and_then(|s| s.load_balancer)
                .and_then(|lb| lb.ingress)
                .into_iter()
                .flatten()
                .filter_map(|i| i.ip.or(i.hostname))
                .collect();
            external.extend(spec.external_ips.clone().unwrap_or_default());
            if type_ == "ExternalName" {
                external.extend(spec.external_name.clone());
            }
            let external = if external.is_empty() && type_ == "LoadBalancer" {
                "<pending>".into()
            } else {
                or_none(external.join(","))
            };
            let ports = spec
                .ports
                .unwrap_or_default()
                .iter()
                .map(|p| {
                    let proto = p.protocol.as_deref().unwrap_or("TCP");
                    match p.node_port {
                        Some(np) => format!("{}:{np}/{proto}", p.port),
                        None => format!("{}/{proto}", p.port),
                    }
                })
                .collect::<Vec<_>>()
                .join(",");
            (
                vec![type_, or_none(spec.cluster_ip.unwrap_or_default()), external, or_none(ports), String::new()],
                Health::Ok,
            )
        }
        Builtin::Node => {
            let Some(node) = typed::<Node>(obj) else { return (Vec::new(), Health::Warn) };
            let status = node.status.unwrap_or_default();
            let ready = status.conditions.iter().flatten().find(|c| c.type_ == "Ready").map(|c| c.status == "True");
            let mut text = match ready {
                Some(true) => "Ready".to_owned(),
                Some(false) => "NotReady".to_owned(),
                None => "Unknown".to_owned(),
            };
            let unschedulable = node.spec.and_then(|s| s.unschedulable).unwrap_or(false);
            if unschedulable {
                text.push_str(",SchedulingDisabled");
            }
            let health = match (ready, unschedulable) {
                (Some(true), false) => Health::Ok,
                (Some(true), true) => Health::Warn,
                _ => Health::Error,
            };
            let roles: Vec<&str> = node
                .metadata
                .labels
                .iter()
                .flatten()
                .filter_map(|(k, _)| k.strip_prefix("node-role.kubernetes.io/"))
                .collect();
            let version = status.node_info.as_ref().map(|i| i.kubelet_version.clone()).unwrap_or_default();
            let ip = status
                .addresses
                .iter()
                .flatten()
                .find(|a| a.type_ == "InternalIP")
                .map(|a| a.address.clone())
                .unwrap_or_default();
            // PODS is the app's to fill, from its own pod watch.
            (vec![text, or_none(roles.join(",")), "…".to_owned(), version, or_none(ip)], health)
        }
        Builtin::Namespace => {
            let phase = typed::<Namespace>(obj).and_then(|n| n.status).and_then(|s| s.phase).unwrap_or_default();
            let health = if phase == "Active" { Health::Ok } else { Health::Warn };
            (vec![phase, String::new()], health)
        }
        Builtin::ConfigMap => {
            let cm = typed::<ConfigMap>(obj).unwrap_or_default();
            let count = cm.data.map_or(0, |d| d.len()) + cm.binary_data.map_or(0, |d| d.len());
            (vec![count.to_string(), String::new()], Health::Ok)
        }
        Builtin::Secret => {
            // Only the count of keys; values never leave the API object.
            let s = typed::<Secret>(obj).unwrap_or_default();
            let count = s.data.map_or(0, |d| d.len()) + s.string_data.map_or(0, |d| d.len());
            (vec![s.type_.unwrap_or_else(|| "Opaque".into()), count.to_string(), String::new()], Health::Ok)
        }
        Builtin::Job => {
            let Some(job) = typed::<Job>(obj) else { return (Vec::new(), Health::Warn) };
            let (status, health) = job_status(&job);
            (vec![status.into(), job_completions(&job), String::new()], health)
        }
        Builtin::CronJob => {
            let Some(cj) = typed::<CronJob>(obj) else { return (Vec::new(), Health::Ok) };
            let spec = cj.spec.unwrap_or_default();
            let status = cj.status.unwrap_or_default();
            let suspended = spec.suspend.unwrap_or(false);
            let active = status.active.map_or(0, |a| a.len());
            let cells = vec![
                spec.schedule,
                suspended.to_string(),
                active.to_string(),
                time(status.last_schedule_time.as_ref()),
                String::new(),
            ];
            (cells, if suspended { Health::Done } else { Health::Ok })
        }
        Builtin::Ingress => {
            let Some(ing) = typed::<Ingress>(obj) else { return (Vec::new(), Health::Ok) };
            let spec = ing.spec.unwrap_or_default();
            let hosts: Vec<String> = spec.rules.iter().flatten().filter_map(|r| r.host.clone()).collect();
            let address: Vec<String> = ing
                .status
                .and_then(|s| s.load_balancer)
                .and_then(|lb| lb.ingress)
                .into_iter()
                .flatten()
                .filter_map(|i| i.ip.or(i.hostname))
                .collect();
            let ports = if spec.tls.as_ref().is_some_and(|t| !t.is_empty()) { "80, 443" } else { "80" };
            let hosts = if hosts.is_empty() { "*".into() } else { hosts.join(",") };
            let class = or_none(spec.ingress_class_name.unwrap_or_default());
            (vec![class, hosts, address.join(","), ports.into(), String::new()], Health::Ok)
        }
        Builtin::Pvc => {
            let Some(pvc) = typed::<PersistentVolumeClaim>(obj) else { return (Vec::new(), Health::Warn) };
            let spec = pvc.spec.unwrap_or_default();
            let status = pvc.status.unwrap_or_default();
            let phase = status.phase.clone().unwrap_or_default();
            let capacity: BTreeMap<String, Quantity> = status.capacity.unwrap_or_default();
            let health = match phase.as_str() {
                "Bound" => Health::Ok,
                "Lost" => Health::Error,
                _ => Health::Warn,
            };
            let cells = vec![
                phase,
                spec.volume_name.unwrap_or_default(),
                quantity(capacity.get("storage")),
                access_modes(status.access_modes.as_ref()),
                spec.storage_class_name.unwrap_or_default(),
                String::new(),
            ];
            (cells, health)
        }
        Builtin::Pv => {
            let Some(pv) = typed::<PersistentVolume>(obj) else { return (Vec::new(), Health::Warn) };
            let spec = pv.spec.unwrap_or_default();
            let phase = pv.status.and_then(|s| s.phase).unwrap_or_default();
            let claim = spec
                .claim_ref
                .as_ref()
                .map(|c| format!("{}/{}", c.namespace.as_deref().unwrap_or(""), c.name.as_deref().unwrap_or("")))
                .unwrap_or_default();
            let health = match phase.as_str() {
                "Bound" | "Available" => Health::Ok,
                "Released" => Health::Done,
                _ => Health::Error,
            };
            let cells = vec![
                quantity(spec.capacity.as_ref().and_then(|c| c.get("storage"))),
                access_modes(spec.access_modes.as_ref()),
                spec.persistent_volume_reclaim_policy.unwrap_or_default(),
                phase,
                claim,
                spec.storage_class_name.unwrap_or_default(),
                String::new(),
            ];
            (cells, health)
        }
        Builtin::Containers => (Vec::new(), Health::Ok),
        Builtin::Application => {
            let a = argo::app_summary(obj);
            let last = a.last_op.map(|(phase, at)| format!("{phase} {at}")).unwrap_or_default();
            (vec![a.sync, a.health, or_dash(a.revision), a.auto_sync.to_owned(), last, a.message], a.health_kind)
        }
        Builtin::Rollout => {
            let r = argo::rollout_summary(obj);
            let cells = vec![
                r.desired.to_string(),
                r.current.to_string(),
                r.up_to_date.to_string(),
                r.available.to_string(),
                r.strategy.to_owned(),
                r.step.map_or_else(|| "-".into(), |(i, n)| format!("{i}/{n}")),
                r.weight.map_or_else(|| "-".into(), |w| format!("{w}%")),
                r.phase,
                r.message,
            ];
            (cells, r.health_kind)
        }
        Builtin::Event => {
            let Some(ev) = typed::<Event>(obj) else { return (Vec::new(), Health::Ok) };
            // A recurring event (the scheduler's) sets eventTime once and
            // moves its series on: the series' last observation is newest.
            let last = (ev.series.as_ref().and_then(|s| s.last_observed_time.as_ref()).map(|t| t.0.as_second()))
                .or_else(|| ev.last_timestamp.as_ref().map(|t| t.0.as_second()))
                .or_else(|| ev.event_time.as_ref().map(|t| t.0.as_second()))
                .or_else(|| ev.metadata.creation_timestamp.as_ref().map(|t| t.0.as_second()));
            let type_ = ev.type_.unwrap_or_default();
            let health = if type_ == "Warning" { Health::Warn } else { Health::Ok };
            let object = format!(
                "{}/{}",
                ev.involved_object.kind.as_deref().unwrap_or("").to_lowercase(),
                ev.involved_object.name.as_deref().unwrap_or("")
            );
            let message = ev.message.unwrap_or_default().replace('\n', " ");
            (
                vec![
                    last.map(|t| t.to_string()).unwrap_or_default(),
                    type_,
                    ev.reason.unwrap_or_default(),
                    object,
                    message,
                ],
                health,
            )
        }
    }
}

#[cfg(test)]
mod tests;
