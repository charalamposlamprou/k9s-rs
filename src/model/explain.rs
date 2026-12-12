//! Rule-based triage: what is wrong with an object, worst first.

use std::collections::{BTreeMap, HashMap, HashSet};

use k8s_openapi::api::apps::v1::{DaemonSet, Deployment, ReplicaSet, StatefulSet};
use k8s_openapi::api::batch::v1::{CronJob, Job};
use k8s_openapi::api::core::v1::{
    Container, ContainerStateTerminated, ContainerStatus, Event, Node, PersistentVolumeClaim, Pod, Probe,
};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;
use kube::core::DynamicObject;
use serde::de::DeserializeOwned;

use super::revisions::{WorkloadKind, last_change_line, workload_revisions};
use super::{age, columns, pod_status, quantity};
use crate::model::registry::ObjectRef;

pub mod argo;
mod placement;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Error,
    Warn,
    Info,
}

/// What a finding is about; the view draws one heading per group, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    /// The placeholder `No problems found`; drawn without a heading.
    Healthy,
    Containers,
    Scheduling,
    Rollout,
    Volumes,
    Other,
    /// The object's recent Warning events, newest first; always last.
    Evidence,
}

impl Group {
    pub fn heading(self) -> &'static str {
        match self {
            Group::Healthy => "",
            Group::Containers => "Containers",
            Group::Scheduling => "Scheduling / placement",
            Group::Rollout => "Owner / rollout",
            Group::Volumes => "Volumes",
            Group::Other => "Other",
            Group::Evidence => "Recent evidence",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Evidence {
    None,
    Object { kind: String, namespace: Option<String>, name: String, uid: Option<String> },
    Container { namespace: String, pod: String, container: String, previous: bool, uid: Option<String> },
    Events { namespace: Option<String>, uid: String, label: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub severity: Severity,
    pub title: String,
    pub detail: String,
    pub evidence: Evidence,
    pub group: Group,
    /// A restart that already recovered (recent: Warn, older: Info): its story
    /// is in the previous run's logs, so enter opens them. (A crash loop, an
    /// error, still describes.)
    pub restart: bool,
    /// Only for information, wherever it is: not counted (a Rollout of an
    /// app that is progressing as it should).
    pub note: bool,
}

impl Finding {
    pub fn opens_previous_logs(&self) -> bool {
        self.restart
    }

    /// Whether the title counts it: an older restart is only for information.
    pub fn counts(&self) -> bool {
        !matches!(self.group, Group::Evidence | Group::Healthy)
            && !self.note
            && (!self.restart || self.severity != Severity::Info)
    }

    fn in_group(mut self, group: Group) -> Self {
        self.group = group;
        self
    }
}

pub struct ExplainInput {
    pub target: DynamicObject,
    pub pods: Vec<Pod>,
    /// A CronJob's jobs, newest first; an Application's child apps; a
    /// Rollout's ReplicaSets, its latest AnalysisRuns and the pods of their
    /// failed jobs.
    pub children: Vec<DynamicObject>,
    pub events: Vec<Event>,
    /// A pod target's, or a workload's unscheduled pods' claims (at most `MAX_CLAIMS`), each with its own events.
    pub claims: Vec<(PersistentVolumeClaim, Vec<Event>)>,
    /// The last lines of the runs [`last_runs`] asks for, by (pod, container),
    /// oldest first; a container missing here just has none shown.
    pub previous_tail: HashMap<(String, String), Vec<String>>,
    /// The cluster's nodes, listed only for a pod target (or a workload with a pod) that can't be
    /// scheduled ([`wants_nodes`]); empty when not listed or the list failed.
    pub nodes: Vec<Node>,
    /// An Application target's deep explains: up to [`argo::MAX_DEEP`] of its
    /// unhealthy workloads and pods, each with what [`explain`] found for it.
    pub deep: Vec<(ObjectRef, Vec<Finding>)>,
    /// An Application target's Rollouts that Argo CD says are Suspended or
    /// Progressing (at most [`argo::MAX_DEEP`]): where each is in its update.
    pub rollouts: Vec<DynamicObject>,
    /// An Application target's OutOfSync resources (at most
    /// [`argo::MAX_DRIFT`]) against what Argo CD last applied to them.
    pub drift: Vec<(crate::model::drift::ManagedRef, crate::model::drift::DriftReport)>,
    /// A Deployment's ReplicaSets, a StatefulSet's or DaemonSet's
    /// ControllerRevisions, owned by it: its revisions, for its last change.
    /// (A Rollout's ReplicaSets are among its `children`.)
    pub revisions: Vec<DynamicObject>,
    /// An extra fetch (a deep explain, an app's child apps) didn't come in time.
    pub timed_out: bool,
    /// The `revisions` didn't come in time: said only when the last change
    /// would be (the object isn't fine).
    pub revisions_timed_out: bool,
    /// The Argo CD Application that manages the target, if one does: a
    /// note that doesn't count, whatever else is found.
    pub managed: Option<crate::model::argo::managed::Managed>,
    pub now: i64,
}

/// Whether [`explain`] would use the cluster's nodes: the target is a pod
/// the scheduler couldn't place, or a workload with such a pod.
pub fn wants_nodes(input: &ExplainInput) -> bool {
    let t = &input.target;
    match t.types.as_ref().map_or("", |t| t.kind.as_str()) {
        "Pod" => typed::<Pod>(t).is_some_and(|p| is_unplaced(&p)),
        _ => input.pods.iter().any(is_unplaced),
    }
}

/// `pod` is on no node and the scheduler said it can't place it (PodScheduled False, Unschedulable).
fn is_unplaced(pod: &Pod) -> bool {
    pod.spec.as_ref().and_then(|s| s.node_name.as_deref()).is_none_or(str::is_empty) && unschedulable(pod).is_some()
}

/// The pods of `input` that [`is_unplaced`].
pub fn unplaced_pods(input: &ExplainInput) -> Vec<&Pod> {
    input.pods.iter().filter(|p| is_unplaced(p)).collect()
}

/// The PodScheduled condition saying the scheduler couldn't place `pod`.
fn unschedulable(pod: &Pod) -> Option<&k8s_openapi::api::core::v1::PodCondition> {
    pod.status
        .as_ref()?
        .conditions
        .as_ref()?
        .iter()
        .find(|c| c.type_ == "PodScheduled" && c.status == "False" && c.reason.as_deref() == Some("Unschedulable"))
}

/// A container run whose last lines explain a finding: a crash loop, a
/// failing init container or a recent restart.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastRun {
    pub namespace: String,
    pub pod: String,
    pub container: String,
    /// The run is the previous instance (the current one restarted or waits).
    pub previous: bool,
}

/// A pod target's (or a workload's unscheduled pods') claims looked up, at most.
pub const MAX_CLAIMS: usize = 5;
/// Runs whose last lines are fetched per explain, at most.
pub const MAX_LAST_RUNS: usize = 3;
/// Pods whose older restarts a workload's explain lists, at most.
const MAX_OLDER_PODS: usize = 3;

/// How soon a run's last lines are fetched, first first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Urgency {
    /// A crash loop, a failing init container, a recent restart.
    Crash,
    /// A run that failed and is not restarted (a Job's), an init container still running.
    Stopped,
    /// An older restart.
    Older,
}

/// The runs whose last lines [`explain`] shows, at most `MAX_LAST_RUNS`:
/// those of crash loops (an OOMKilled one too), failing init containers and
/// recent restarts first; then failed runs that are not restarted and init
/// containers still running (their current run); then older restarts. Pod
/// by pod, init containers first.
pub fn last_runs(input: &ExplainInput) -> Vec<LastRun> {
    let target = input.target.types.as_ref().filter(|t| t.kind == "Pod").and_then(|_| typed::<Pod>(&input.target));
    let (mut crash, mut stopped, mut older) = (Vec::new(), Vec::new(), Vec::new());
    let mut older_pods = 0;
    let job_pods = job_pods(input);
    for pod in target.iter().chain(&input.pods).chain(&job_pods) {
        let restarted = restarts_failed(pod);
        let status = pod.status.as_ref();
        let init = status.and_then(|s| s.init_container_statuses.as_deref()).unwrap_or_default();
        let main = status.and_then(|s| s.container_statuses.as_deref()).unwrap_or_default();
        let none = |_: &str, _: bool| Evidence::None;
        // (previous, urgency)
        let restart = |cs| {
            restart_finding(cs, input.now, "", &none)
                .map(|f| (true, if f.severity == Severity::Info { Urgency::Older } else { Urgency::Crash }))
        };
        let init_runs = init.iter().map(|cs| match init_failure(cs) {
            Some(_) => (cs, ended_run(cs, true).map(|(_, previous)| (previous, Urgency::Crash))),
            None if init_still_running(pod, cs, input.now).is_some() => (cs, Some((false, Urgency::Stopped))),
            None => (cs, restart(cs)),
        });
        let main_runs = main.iter().map(|cs| match container_finding(cs, "", restarted, None, &none) {
            Some(_) => {
                let failed = failed_run(cs).map(|_| (false, Urgency::Stopped));
                (cs, ended_run(cs, restarted).map(|(_, previous)| (previous, Urgency::Crash)).or(failed))
            }
            None => (cs, restart(cs)),
        });
        let mut pod_older = false;
        for (cs, run) in init_runs.chain(main_runs) {
            let Some((previous, urgency)) = run else { continue };
            let run = LastRun {
                namespace: pod.metadata.namespace.clone().unwrap_or_default(),
                pod: pod.metadata.name.clone().unwrap_or_default(),
                container: cs.name.clone(),
                previous,
            };
            match urgency {
                Urgency::Crash => crash.push(run),
                Urgency::Stopped => stopped.push(run),
                Urgency::Older if target.is_some() || older_pods < MAX_OLDER_PODS => {
                    pod_older = true;
                    older.push(run);
                }
                Urgency::Older => {}
            }
        }
        older_pods += usize::from(pod_older);
    }
    crash.extend(stopped);
    crash.extend(older);
    crash.truncate(MAX_LAST_RUNS);
    crash
}

/// A Rollout's failed analysis jobs' pods, among its children: their
/// output says why a job metric failed. Not the target's own pods.
fn job_pods(input: &ExplainInput) -> Vec<Pod> {
    let pods = input.children.iter().filter(|o| o.types.as_ref().is_some_and(|t| t.kind == "Pod"));
    pods.filter_map(typed).collect()
}

/// The note a partial result adds (an extra fetch didn't come in time).
const TIMED_OUT: &str = "some details timed out";

/// Warning events older than this no longer say anything about now.
const EVENT_WINDOW: i64 = 3600;
/// `deletionTimestamp` already includes the grace period; this much longer means a hung finalizer or kubelet.
const TERMINATING_SLACK: i64 = 60;

/// What is wrong with `input.target`, worst first. Never empty: a healthy
/// object yields a single `No problems found`.
pub fn explain(input: &ExplainInput) -> Vec<Finding> {
    let t = &input.target;
    let kind = t.types.as_ref().map_or("", |t| t.kind.as_str());
    // (object uid or name, reason) pairs a specific finding already explains.
    let mut consumed = Consumed::new();
    let mut out = match kind {
        "Pod" => typed::<Pod>(t)
            .map(|p| {
                let mut out = pod_findings(&p, input, "", &mut consumed);
                out.extend(unbound_claims(&input.claims, input.now));
                out
            })
            .unwrap_or_default(),
        "Deployment" => typed::<Deployment>(t).map(|d| deployment(&d, t)).unwrap_or_default(),
        "StatefulSet" => typed::<StatefulSet>(t).map(|s| statefulset(&s, t)).unwrap_or_default(),
        "ReplicaSet" => typed::<ReplicaSet>(t).map(|r| replicaset(&r, t)).unwrap_or_default(),
        "DaemonSet" => typed::<DaemonSet>(t).map(|d| daemonset(&d, t)).unwrap_or_default(),
        "Job" => typed::<Job>(t).map(|j| job(&j, t, &mut consumed)).unwrap_or_default(),
        "CronJob" => typed::<CronJob>(t).map(|c| cronjob(&c, &input.children)).unwrap_or_default(),
        "PersistentVolumeClaim" => {
            typed::<PersistentVolumeClaim>(t).map(|p| pvc(&p, t, &input.events, &mut consumed)).unwrap_or_default()
        }
        "Node" => typed::<Node>(t).map(|n| node(&n, t)).unwrap_or_default(),
        "Application" if is_argo(t) => {
            // Only the latest operationState counts: its finding says what an
            // OperationCompleted warning says, and an older one is history.
            consume(&mut consumed, t, &["OperationCompleted"]);
            let mut out = argo::app_findings(t, &input.deep, &input.rollouts, &input.drift, input.now);
            let children = argo::child_findings(t, &input.children);
            // Its children say why an app of apps is not fine.
            if !children.is_empty() {
                out.retain(|f| f.detail != argo::NO_MESSAGE);
            }
            out.extend(children);
            out
        }
        "Rollout" if is_argo(t) => {
            // The findings say what these warnings say.
            consume(&mut consumed, t, &["RolloutAborted", "AnalysisRunFailed"]);
            let of = |kind: &str| -> Vec<DynamicObject> {
                let is = |o: &&DynamicObject| o.types.as_ref().is_some_and(|t| t.kind == kind);
                input.children.iter().filter(is).cloned().collect()
            };
            let (runs, sets) = (of("AnalysisRun"), of("ReplicaSet"));
            argo::rollout_findings(t, &runs, &sets, &job_pods(input), &input.previous_tail, input.now)
        }
        _ => Vec::new(),
    };
    // Which Argo CD app manages it: a note, whatever else is found.
    out.extend(input.managed.as_ref().map(argo::managed_finding));
    // A note, not a finding: it stays beside what was found, or nothing.
    if input.timed_out {
        out.push(finding(Severity::Info, TIMED_OUT, "", Evidence::None).in_group(Group::Healthy));
    }
    // A workload's own pods; a pod target is already covered above.
    if kind != "Pod" {
        let mut per_pod = Vec::new();
        let mut older_pods = 0;
        for p in &input.pods {
            let label = format!("{}: ", p.metadata.name.as_deref().unwrap_or("?"));
            let mut found = pod_findings(p, input, &label, &mut consumed);
            // Older restarts are only for information: just the first few pods'.
            let is_older = |f: &Finding| f.restart && f.severity == Severity::Info;
            if found.iter().any(is_older) {
                older_pods += 1;
                if older_pods > MAX_OLDER_PODS {
                    found.retain(|f| !is_older(f));
                }
            }
            per_pod.extend(found.into_iter().map(|f| (f.title.strip_prefix(&label).unwrap_or(&f.title).to_owned(), f)));
        }
        out.extend(group_pod_findings(per_pod));
        out.extend(workload_claims(&input.claims, input.now));
    }
    let pods: Vec<Pod> = match kind {
        "Pod" => typed::<Pod>(t).into_iter().collect(),
        _ => input.pods.clone(),
    };
    out.extend(warning_events(&input.events, input.now, &consumed, &pods));
    // A healthy object's notes (an app's last sync) are only for when nothing is wrong;
    // a timeout's, an app's other cluster and the app that manages it, always.
    if out.iter().any(Finding::counts) {
        out.retain(|f| {
            f.group != Group::Healthy
                || f.title == TIMED_OUT
                || f.title.starts_with(argo::IN_CLUSTER)
                || f.title.starts_with(argo::MANAGED_BY)
        });
    }
    if out.iter().all(|f| f.group == Group::Healthy || f.note) {
        out.insert(0, finding(Severity::Info, "No problems found", "", Evidence::None).in_group(Group::Healthy));
    } else if kind == "Application" && is_argo(t) {
        // Not fine: what was deployed last, and before it, to see what changed.
        out.extend(argo::last_deploy(t, input.now));
    } else {
        // Not fine: what changed last in a workload, and before it.
        out.extend(last_change(input));
        if input.revisions_timed_out && !input.timed_out {
            out.push(finding(Severity::Info, TIMED_OUT, "", Evidence::None).in_group(Group::Healthy));
        }
    }
    // Grouped, worst first within a group. Stable: rule order survives within a severity.
    out.sort_by_key(|f| (f.group, f.severity));
    // What the findings above already quote: their details' first lines.
    let quoted: HashSet<&str> =
        out.iter().filter_map(|f| f.detail.lines().next().map(str::trim)).filter(|l| !l.is_empty()).collect();
    let evidence = recent_evidence(&input.target, &input.events, input.now, &quoted);
    out.extend(evidence);
    out
}

/// A workload's last change and the revision before it ([`last_change_line`]),
/// a note that doesn't count: from a Rollout's ReplicaSets among its
/// children, else from `input.revisions`.
fn last_change(input: &ExplainInput) -> Option<Finding> {
    let t = &input.target;
    let (kind, plural, owned) = match t.types.as_ref().map_or("", |t| t.kind.as_str()) {
        "Rollout" if is_argo(t) => (WorkloadKind::Rollout, "rollouts", &input.children),
        "Deployment" => (WorkloadKind::Deployment, "deployments", &input.revisions),
        "StatefulSet" => (WorkloadKind::StatefulSet, "statefulsets", &input.revisions),
        "DaemonSet" => (WorkloadKind::DaemonSet, "daemonsets", &input.revisions),
        _ => return None,
    };
    let title = last_change_line(&workload_revisions(kind, t, owned), input.now)?;
    let found = finding(Severity::Info, title, "", object_evidence(plural, t)).in_group(Group::Rollout);
    Some(Finding { note: true, ..found })
}

/// The one-line summary above the findings: `Pod/web is ImagePullBackOff (0/1 ready)`,
/// `Deployment/web is Ready (3/3)`, `Job/etl is Failed (BackoffLimitExceeded)`,
/// `PersistentVolumeClaim/data is Pending`, else `<Kind>/<name>`.
pub fn headline(input: &ExplainInput) -> String {
    let t = &input.target;
    let kind = t.types.as_ref().map_or("", |t| t.kind.as_str());
    let name = t.metadata.name.as_deref().unwrap_or("?");
    let summary = match kind {
        "Pod" => {
            let s = pod_status::summarize(t);
            let pod = typed::<Pod>(t);
            let node = pod.as_ref().and_then(|p| p.spec.as_ref()?.node_name.clone()).filter(|n| !n.is_empty());
            // A pod that has ended has nothing to be ready for.
            let phase = pod.as_ref().and_then(|p| p.status.as_ref()?.phase.clone());
            let ready = match phase.as_deref() {
                Some("Succeeded" | "Failed") => String::new(),
                _ => format!(" ({} ready)", s.ready),
            };
            Some(match node {
                Some(n) => format!("{}{ready} on {n}", s.status),
                None => format!("{}{ready}", s.status),
            })
        }
        "Deployment" => typed::<Deployment>(t).map(|d| {
            let desired = d.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
            let ready = d.status.as_ref().and_then(|s| s.ready_replicas).unwrap_or(0);
            format!("{} ({ready}/{desired})", columns::deployment_status(&d).0)
        }),
        "StatefulSet" => typed::<StatefulSet>(t).map(|s| {
            let desired = s.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
            let st = s.status.unwrap_or_default();
            let ready = st.ready_replicas.unwrap_or(0);
            format!(
                "{} ({ready}/{desired})",
                columns::rollout_status(desired, ready, st.updated_replicas.unwrap_or(0)).0
            )
        }),
        "DaemonSet" => typed::<DaemonSet>(t).map(|d| {
            let s = d.status.unwrap_or_default();
            let status = columns::rollout_status(
                s.desired_number_scheduled,
                s.number_ready,
                s.updated_number_scheduled.unwrap_or(0),
            );
            format!("{} ({}/{})", status.0, s.number_ready, s.desired_number_scheduled)
        }),
        "Job" => typed::<Job>(t).map(|j| {
            let reason = failed_condition(&j).and_then(|c| c.reason.clone()).filter(|r| !r.is_empty());
            match (columns::job_status(&j).0, reason) {
                ("Failed", Some(r)) => format!("Failed ({r})"),
                (s @ ("Failed" | "Complete"), _) => s.to_owned(),
                (s, _) => format!("{s} ({})", columns::job_completions(&j)),
            }
        }),
        "PersistentVolumeClaim" => typed::<PersistentVolumeClaim>(t).and_then(|p| p.status?.phase),
        "Application" if is_argo(t) => Some(argo::headline(t)),
        "Rollout" if is_argo(t) => Some(argo::rollout_headline(t)),
        _ => None,
    };
    match summary {
        Some(s) => format!("{kind}/{name} is {s}"),
        None => format!("{kind}/{name}"),
    }
}

/// More pods than this with the same problem collapse into one finding.
const MAX_PER_PROBLEM: usize = 3;

/// Scheduling findings (pods of one workload share a template) collapse from this many pods.
const MAX_PER_PLACEMENT_PROBLEM: usize = 1;

/// Findings of many pods, `(title without the pod prefix, finding)`: a problem
/// shared by more than `MAX_PER_PROBLEM` pods (2 or more in the Scheduling group) becomes one `<title> (<n> pods)`
/// finding pointing at the first pod; the rest stay as they are, in order.
fn group_pod_findings(found: Vec<(String, Finding)>) -> Vec<Finding> {
    let mut groups: Vec<((Severity, String), Vec<Finding>)> = Vec::new();
    for (title, f) in found {
        let key = (f.severity, title);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => v.push(f),
            None => groups.push((key, vec![f])),
        }
    }
    let mut out = Vec::new();
    for ((severity, title), mut v) in groups {
        // A workload's pods share a template, so they can't be scheduled for
        // the same reason; evictions happen per node, so they stay apart.
        let max = if title == "can't be scheduled" { MAX_PER_PLACEMENT_PROBLEM } else { MAX_PER_PROBLEM };
        if v.len() > max {
            let n = v.len();
            let first = v.swap_remove(0);
            out.push(Finding {
                restart: first.restart,
                note: first.note,
                ..finding(severity, format!("{title} ({n} pods)"), first.detail, first.evidence).in_group(first.group)
            });
        } else {
            out.extend(v);
        }
    }
    out
}

/// Event reasons that a specific finding already covers, per involved object.
type Consumed = HashSet<(String, &'static str)>;

/// Marks `reasons` about `obj` (by name and uid) as explained.
fn consume(consumed: &mut Consumed, obj: &DynamicObject, reasons: &[&'static str]) {
    for r in reasons {
        consumed.insert((obj.metadata.name.clone().unwrap_or_default(), *r));
        if let Some(uid) = &obj.metadata.uid {
            consumed.insert((uid.clone(), *r));
        }
    }
}

/// An Argo CD Application, not another group's kind of that name.
fn is_argo(obj: &DynamicObject) -> bool {
    obj.types.as_ref().is_some_and(|t| t.api_version.starts_with("argoproj.io/"))
}

fn typed<K: DeserializeOwned>(obj: &DynamicObject) -> Option<K> {
    serde_json::to_value(obj).ok().and_then(|v| serde_json::from_value(v).ok())
}

fn finding(severity: Severity, title: impl Into<String>, detail: impl Into<String>, evidence: Evidence) -> Finding {
    Finding {
        severity,
        title: title.into(),
        detail: detail.into(),
        evidence,
        group: Group::Other,
        restart: false,
        note: false,
    }
}

/// Evidence pointing at the explained object itself, with a plural resource name.
fn object_evidence(kind: &str, obj: &DynamicObject) -> Evidence {
    Evidence::Object {
        kind: kind.into(),
        namespace: obj.metadata.namespace.clone(),
        name: obj.metadata.name.clone().unwrap_or_default(),
        uid: obj.metadata.uid.clone(),
    }
}

// --- pods ---------------------------------------------------------------

/// `label` prefixes titles ("web-1: ") when the pod is not the explained object.
fn pod_findings(pod: &Pod, input: &ExplainInput, label: &str, consumed: &mut Consumed) -> Vec<Finding> {
    let (events, now) = (&input.events, input.now);
    let name = pod.metadata.name.clone().unwrap_or_default();
    let ns = pod.metadata.namespace.clone().unwrap_or_default();
    let this = Evidence::Object {
        kind: "pods".into(),
        namespace: pod.metadata.namespace.clone(),
        name: name.clone(),
        uid: pod.metadata.uid.clone(),
    };
    let container = |c: &str, previous: bool| Evidence::Container {
        namespace: ns.clone(),
        pod: name.clone(),
        container: c.into(),
        previous,
        uid: pod.metadata.uid.clone(),
    };
    // A container's finding, with its run's last lines when they were fetched.
    let last_words = |mut f: Finding, c: &str| {
        for line in input.previous_tail.get(&(name.clone(), c.to_owned())).into_iter().flatten() {
            if !f.detail.is_empty() {
                f.detail.push('\n');
            }
            f.detail.push_str(&format!("last output: {line}"));
        }
        f
    };
    let restarted = restarts_failed(pod);
    let status = pod.status.as_ref();
    let mut out = Vec::new();
    let mut consume = |reasons: &[&'static str]| {
        for r in reasons {
            consumed.insert((name.clone(), *r));
            if let Some(uid) = pod.metadata.uid.clone() {
                consumed.insert((uid, *r));
            }
        }
    };

    if let Some(s) = status
        && s.reason.as_deref() == Some("Evicted")
    {
        consume(&["Evicted"]);
        out.push(
            finding(Severity::Error, format!("{label}evicted"), s.message.clone().unwrap_or_default(), this.clone())
                .in_group(Group::Scheduling),
        );
    }
    if let Some(c) = unschedulable(pod) {
        consume(&["FailedScheduling"]);
        let title = format!("{label}can't be scheduled");
        // The scheduler's message first, then what the nodes say about it.
        let mut detail = c.message.clone().unwrap_or_default();
        for line in placement::reasons(pod, &input.nodes) {
            detail.push('\n');
            detail.push_str(&line);
        }
        out.push(finding(Severity::Error, title, detail, this.clone()).in_group(Group::Scheduling));
    }
    if let Some(del) = pod.metadata.deletion_timestamp.as_ref()
        && now > del.0.as_second() + TERMINATING_SLACK
    {
        let detail =
            "The pod is still present well past its grace period; a finalizer or the kubelet is not finishing.";
        out.push(finding(Severity::Warn, format!("{label}stuck terminating"), detail, this.clone()));
    }

    // Containers a worse finding already speaks for.
    let mut covered: HashSet<&str> = HashSet::new();
    let init: &[ContainerStatus] = status.and_then(|s| s.init_container_statuses.as_deref()).unwrap_or_default();
    for cs in init {
        if let Some((detail, previous)) = init_failure(cs) {
            consume(IMAGE_AND_BACK_OFF);
            let title = format!("{label}init container {} failing", cs.name);
            let f = finding(Severity::Error, title, detail, container(&cs.name, previous));
            out.push(last_words(f, &cs.name).in_group(Group::Containers));
            covered.insert(cs.name.as_str());
        } else if let Some(started) = init_still_running(pod, cs, now) {
            let mut buf = age::AgeBuf::default();
            let ran = age::format(started, now, &mut buf);
            let waiting = waiting_on_init(pod, &cs.name);
            let wait = if waiting.len() == 1 { "waits" } else { "wait" };
            let title = format!(
                "{label}init container {} still running for {ran}; {} {wait} for it",
                cs.name,
                waiting.join(", ")
            );
            let f = finding(Severity::Warn, title, "", container(&cs.name, false));
            out.push(last_words(f, &cs.name).in_group(Group::Containers));
            covered.insert(cs.name.as_str());
        }
    }

    let statuses: &[ContainerStatus] = status.and_then(|s| s.container_statuses.as_deref()).unwrap_or_default();
    let spec_of = |name: &str| pod.spec.as_ref().and_then(|s| s.containers.iter().find(|c| c.name == name));
    for cs in statuses {
        if let Some(f) = container_finding(cs, label, restarted, spec_of(&cs.name), &container) {
            consume(IMAGE_AND_BACK_OFF);
            out.push(last_words(f, &cs.name).in_group(Group::Containers));
            covered.insert(cs.name.as_str());
        }
    }

    // Probe failures come from `Unhealthy` events; only recent ones describe now.
    let probe = |what: &str| {
        events
            .iter()
            .filter(|e| about_pod(e, pod) && e.reason.as_deref() == Some("Unhealthy"))
            .filter(|e| event_time(e).is_some_and(|t| t >= now - EVENT_WINDOW))
            .filter(|e| e.message.as_deref().is_some_and(|m| m.contains(what)))
            .max_by_key(|e| event_time(e))
    };
    // Running but not serving: still starting, or not ready.
    let unready: Vec<&ContainerStatus> =
        statuses.iter().filter(|c| !c.ready && c.state.as_ref().is_some_and(|s| s.running.is_some())).collect();
    if let Some(&first) = unready.first() {
        // The unready container an event is about: the one its fieldPath names, else the first.
        let about = |e: &Event| {
            probed_container(e).and_then(|n| unready.iter().copied().find(|c| c.name == n)).unwrap_or(first)
        };
        type Def = fn(&Container) -> Option<&Probe>;
        let startup = probe("Startup probe")
            .map(|e| (e, about(e)))
            // A container that has started is past its startup probe: that event is stale.
            .filter(|(_, cs)| cs.started != Some(true))
            .map(|(e, cs)| (e, cs, "startup probe failing", (|c| c.startup_probe.as_ref()) as Def));
        let readiness = || {
            probe("Readiness probe")
                .map(|e| (e, about(e), "readiness probe failing", (|c| c.readiness_probe.as_ref()) as Def))
        };
        let (cs, title, detail) = match startup.or_else(readiness) {
            Some((e, cs, title, def)) => {
                consume(&["Unhealthy"]);
                let spec = spec_of(&cs.name);
                (cs, title, probe_detail(e.message.as_deref().unwrap_or_default(), spec.and_then(def), spec))
            }
            None => (first, "not ready", String::new()),
        };
        out.push(
            finding(Severity::Warn, format!("{label}{title}"), detail, container(&cs.name, false))
                .in_group(Group::Containers),
        );
    }
    // Placed here, but only once the restarts below are known: a kill it explains takes it in.
    let mut liveness = None;
    if let Some(e) = probe("Liveness probe") {
        consume(&["Unhealthy"]);
        // The message does not name the container; the event's fieldPath does.
        let named = probed_container(e);
        let evidence = named.map_or_else(|| this.clone(), |c| container(c, false));
        // Unnamed, the container with a liveness probe.
        let spec = match named {
            Some(n) => spec_of(n),
            None => pod.spec.as_ref().and_then(|s| s.containers.iter().find(|c| c.liveness_probe.is_some())),
        };
        let probe = spec.and_then(|c| c.liveness_probe.as_ref());
        let detail = probe_detail(e.message.as_deref().unwrap_or_default(), probe, spec);
        let f = finding(Severity::Warn, format!("{label}liveness probe failing"), detail, evidence)
            .in_group(Group::Containers);
        liveness = Some((out.len(), named.or(spec.map(|c| c.name.as_str())), f));
    }
    // Failed for a reason no container shows (shutdown, node affinity, admission, deadline).
    if out.is_empty()
        && let Some(s) = status.filter(|s| s.phase.as_deref() == Some("Failed"))
    {
        let title = match s.reason.as_deref().filter(|r| !r.is_empty()) {
            Some(r) => format!("{label}failed ({r})"),
            None => format!("{label}failed"),
        };
        out.push(finding(Severity::Error, title, s.message.clone().unwrap_or_default(), this.clone()));
    }
    for cs in init.iter().chain(statuses) {
        if !covered.contains(cs.name.as_str())
            && let Some(f) = restart_finding(cs, now, label, &container)
        {
            out.push(last_words(f, &cs.name).in_group(Group::Containers));
        }
    }
    if let Some((at, name, f)) = liveness {
        // A container its liveness probe killed: one finding says both.
        let killed = name.and_then(|n| {
            out.iter_mut().find(|f| {
                matches!(&f.evidence, Evidence::Container { container, .. } if container == n)
                    && f.detail.lines().any(|l| l.ends_with(KILLED))
            })
        });
        match killed {
            Some(k) => k.detail = by_liveness(&k.detail, &f.detail),
            None => out.insert(at.min(out.len()), f),
        }
    }
    out
}

/// What a SIGKILL line says when nothing more is known.
const KILLED: &str = "killed (SIGKILL) \u{2014} a failed liveness probe, the node out of memory, or a kill from inside";

/// The line a run killed by a signal adds: `exit 137: killed (SIGKILL) — …`,
/// `exit 143: stopped (SIGTERM)`. None for an OOM kill, which says so itself.
fn kill_line(t: &ContainerStateTerminated) -> Option<String> {
    if t.reason.as_deref() == Some("OOMKilled") {
        return None;
    }
    let by = |code: i32, signal: i32| match t.exit_code == code {
        true => format!("exit {code}"),
        false => format!("signal {signal}"),
    };
    match (t.exit_code, t.signal) {
        (137, _) | (_, Some(9)) => Some(format!("{}: {KILLED}", by(137, 9))),
        (143, _) | (_, Some(15)) => Some(format!("{}: stopped (SIGTERM)", by(143, 15))),
        _ => None,
    }
}

/// `detail` with its SIGKILL line saying the liveness probe did it,
/// followed by all the probe finding said (`probe`: the failure, what the
/// probe checks, what a refused connection proves).
fn by_liveness(detail: &str, probe: &str) -> String {
    let mut lines = Vec::new();
    for line in detail.lines() {
        match line.strip_suffix(KILLED) {
            Some(head) => {
                lines.push(format!("{head}killed by its liveness probe"));
                lines.extend(probe.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned));
            }
            None => lines.push(line.to_owned()),
        }
    }
    lines.join("\n")
}

/// Init containers that have run this long are holding the pod up, not starting it.
const INIT_STARTUP: i64 = 30;

/// When an init container of a pod not yet started began the run that still
/// holds the pod up, if it has gone on for `INIT_STARTUP`. A native sidecar
/// (an init container with restartPolicy Always) runs on by design.
fn init_still_running(pod: &Pod, cs: &ContainerStatus, now: i64) -> Option<i64> {
    if pod.status.as_ref().and_then(|s| s.phase.as_deref()) != Some("Pending") {
        return None;
    }
    let spec = pod.spec.as_ref().and_then(|s| s.init_containers.as_ref());
    if spec.into_iter().flatten().any(|c| c.name == cs.name && c.restart_policy.as_deref() == Some("Always")) {
        return None;
    }
    let started = cs.state.as_ref()?.running.as_ref()?.started_at.as_ref()?.0.as_second();
    (now - started >= INIT_STARTUP).then_some(started)
}

/// The containers waiting for init container `init` to finish
/// (PodInitializing); without statuses saying so, the pod's containers.
fn waiting_on_init(pod: &Pod, init: &str) -> Vec<String> {
    let status = pod.status.as_ref();
    let statuses = status.and_then(|s| s.init_container_statuses.as_deref()).unwrap_or_default().iter();
    let statuses = statuses.chain(status.and_then(|s| s.container_statuses.as_deref()).unwrap_or_default());
    let waiting: Vec<String> = statuses
        .filter(|c| c.name != init)
        .filter(|c| {
            let w = c.state.as_ref().and_then(|s| s.waiting.as_ref());
            w.and_then(|w| w.reason.as_deref()) == Some("PodInitializing")
        })
        .map(|c| c.name.clone())
        .collect();
    if !waiting.is_empty() {
        return waiting;
    }
    pod.spec.as_ref().map(|s| s.containers.iter().map(|c| c.name.clone()).collect()).unwrap_or_default()
}

/// The current run of a container that ended badly (a run that is not restarted, or not yet).
fn failed_run(cs: &ContainerStatus) -> Option<&ContainerStateTerminated> {
    cs.state.as_ref()?.terminated.as_ref().filter(|t| t.exit_code != 0)
}

/// Events a failing container's finding explains: pulls, inspections, back-offs.
const IMAGE_AND_BACK_OFF: &[&str] = &["BackOff", "Failed", "ErrImagePull", "InspectFailed", "ErrImageNeverPull"];

/// Whether the kubelet starts `pod`'s failed containers again: its restart
/// policy says so and the pod has neither ended nor is being deleted.
fn restarts_failed(pod: &Pod) -> bool {
    if pod.metadata.deletion_timestamp.is_some() {
        return false;
    }
    let policy = pod.spec.as_ref().and_then(|s| s.restart_policy.as_deref()).unwrap_or("Always");
    let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref());
    policy != "Never" && !matches!(phase, Some("Failed" | "Succeeded"))
}

/// The failed run behind a crash loop, and whether it is the previous
/// instance: caught between restarts (only when `restarted` and it has
/// restarted before: a first failure is not a loop yet), the current one,
/// terminated; in back-off or failing to start again, the last one.
fn ended_run(cs: &ContainerStatus, restarted: bool) -> Option<(&ContainerStateTerminated, bool)> {
    let state = cs.state.as_ref()?;
    if let Some(t) = state.terminated.as_ref().filter(|t| t.exit_code != 0) {
        return (restarted && cs.restart_count > 0).then_some((t, false));
    }
    if !matches!(state.waiting.as_ref()?.reason.as_deref(), Some("CrashLoopBackOff" | "RunContainerError")) {
        return None;
    }
    Some((cs.last_state.as_ref()?.terminated.as_ref()?, true))
}

/// `exited with code 2 (Error), 3 restarts`, then the termination message
/// on a line of its own.
fn exited(t: &ContainerStateTerminated, restarts: i32) -> String {
    let mut s = format!("exited with code {}", t.exit_code);
    if let Some(r) = t.reason.as_deref().filter(|r| !r.is_empty()) {
        s.push_str(&format!(" ({r})"));
    }
    if restarts > 0 {
        s.push_str(&format!(", {restarts} restart{}", if restarts == 1 { "" } else { "s" }));
    }
    if let Some(m) = t.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        s.push('\n');
        s.push_str(m);
    }
    if let Some(k) = kill_line(t) {
        s.push('\n');
        s.push_str(&k);
    }
    s
}

/// A container that restarted: a Warn when within `RECENT_RESTART`, as the
/// pods table shows it, else an Info line saying when it last did.
fn restart_finding(
    cs: &ContainerStatus,
    now: i64,
    label: &str,
    evidence: &dyn Fn(&str, bool) -> Evidence,
) -> Option<Finding> {
    let t = cs.last_state.as_ref()?.terminated.as_ref()?;
    let finished = t.finished_at.as_ref()?.0.as_second();
    if cs.restart_count <= 0 {
        return None;
    }
    let recent = now - finished < pod_status::RECENT_RESTART;
    let mut buf = age::AgeBuf::default();
    let mut why: Vec<String> = t.reason.clone().filter(|r| !r.is_empty()).into_iter().collect();
    if let Some(sig) = t.signal.filter(|s| *s != 0) {
        why.push(format!("signal {sig}"));
    }
    why.push(format!("exit code {}", t.exit_code));
    let (severity, when) = if recent { (Severity::Warn, "restarted") } else { (Severity::Info, "last restarted") };
    let title = format!("{label}{}: {when} {} ago ({})", cs.name, age::format(finished, now, &mut buf), why.join(", "));
    let at = t.finished_at.as_ref()?.0.strftime("%H:%M:%S");
    let mut detail = format!("Previous run ended {at} UTC");
    // A run that never started (StartError) is stamped with the epoch.
    if let Some(started) = t.started_at.as_ref().map(|s| s.0.as_second()).filter(|s| *s > 0 && *s <= finished) {
        detail.push_str(&format!(" after {}", age::format(started, finished, &mut buf)));
    }
    if let Some(k) = kill_line(t) {
        detail.push('\n');
        detail.push_str(&k);
    }
    Some(Finding { restart: true, ..finding(severity, title, detail, evidence(&cs.name, true)) })
}

/// Why an init container is failing and whether its logs live in the previous instance.
fn init_failure(cs: &ContainerStatus) -> Option<(String, bool)> {
    // Init containers are retried whatever the pod's policy, until it fails.
    if let Some((t, previous)) = ended_run(cs, true) {
        return Some((exited(t, cs.restart_count), previous));
    }
    let w = cs.state.as_ref()?.waiting.as_ref()?;
    let bad = matches!(
        w.reason.as_deref(),
        Some(
            "CrashLoopBackOff"
                | "ErrImagePull"
                | "ImagePullBackOff"
                | "InvalidImageName"
                | "ErrImageNeverPull"
                | "CreateContainerConfigError"
        )
    );
    bad.then(|| {
        let detail = w.message.clone().or_else(|| w.reason.clone()).unwrap_or_default();
        (detail, cs.last_state.as_ref().is_some_and(|l| l.terminated.is_some()))
    })
}

/// `restarted`: the kubelet starts this container again when it fails
/// ([`restarts_failed`]); `spec`: the container's spec, when known.
fn container_finding(
    cs: &ContainerStatus,
    label: &str,
    restarted: bool,
    spec: Option<&Container>,
    evidence: &dyn Fn(&str, bool) -> Evidence,
) -> Option<Finding> {
    let name = &cs.name;
    let state = cs.state.as_ref();
    let waiting = state.and_then(|s| s.waiting.as_ref());
    let last = cs.last_state.as_ref().and_then(|s| s.terminated.as_ref());
    let current = state.and_then(|s| s.terminated.as_ref());
    let waiting_message = || waiting.and_then(|w| w.message.clone().or_else(|| w.reason.clone())).unwrap_or_default();

    let oom = current
        .filter(|t| t.reason.as_deref() == Some("OOMKilled"))
        .map(|t| (t, false))
        .or_else(|| last.filter(|t| t.reason.as_deref() == Some("OOMKilled") && waiting.is_some()).map(|t| (t, true)));
    if let Some((t, previous)) = oom {
        let mut detail = format!("container {name} was OOMKilled (exit code {}); raise its memory limit", t.exit_code);
        if let Some(c) = spec {
            let resources = c.resources.as_ref();
            let memory = |set: Option<&BTreeMap<String, Quantity>>| {
                set.and_then(|m| m.get("memory"))
                    .and_then(|q| quantity::bytes(&q.0))
                    .map_or_else(|| "none".to_owned(), quantity::spec_mem)
            };
            let limit = memory(resources.and_then(|r| r.limits.as_ref()));
            let request = memory(resources.and_then(|r| r.requests.as_ref()));
            detail.push_str(&format!("\nlimit {limit}, request {request}"));
        }
        return Some(finding(
            Severity::Error,
            format!("{label}{name}: out of memory"),
            detail,
            evidence(name, previous),
        ));
    }
    if let Some((t, previous)) = ended_run(cs, restarted) {
        let title = format!("{label}{name}: crash loop");
        return Some(finding(Severity::Error, title, exited(t, cs.restart_count), evidence(name, previous)));
    }
    if let Some(t) = current.filter(|t| t.exit_code != 0) {
        let reason = t.reason.clone().filter(|r| !r.is_empty());
        let title = match &reason {
            Some(r) => format!("{label}{name}: failed ({r})"),
            None => format!("{label}{name}: exited with code {}", t.exit_code),
        };
        let mut detail = format!("exit code {}", t.exit_code);
        if let Some(r) = &reason {
            detail.push_str(&format!(", reason {r}"));
        }
        if let Some(m) = t.message.as_deref().filter(|m| !m.is_empty()) {
            detail.push_str(&format!(": {m}"));
        }
        if let Some(k) = kill_line(t) {
            detail.push('\n');
            detail.push_str(&k);
        }
        return Some(finding(Severity::Error, title, detail, evidence(name, false)));
    }
    match waiting?.reason.as_deref()? {
        // In back-off with no run on record; one with a run is an `ended_run` above.
        "CrashLoopBackOff" => Some(finding(
            Severity::Error,
            format!("{label}{name}: crash loop"),
            waiting_message(),
            evidence(name, false),
        )),
        "ErrImagePull" | "ImagePullBackOff" | "InvalidImageName" | "ErrImageNeverPull" => {
            let title = format!("{label}{name}: image can't be pulled");
            Some(finding(Severity::Error, title, waiting_message(), evidence(name, false)))
        }
        "CreateContainerConfigError" | "CreateContainerError" => {
            let title = format!("{label}{name}: container config error");
            Some(finding(Severity::Error, title, waiting_message(), evidence(name, false)))
        }
        _ => None,
    }
}

/// A probe finding's detail: the kubelet's message ([`quote`]d), what the
/// probe checks (`checks: GET :8080/healthz every 5s, fails after 3`) and,
/// for a refused connection, what that proves (`nothing accepts connections on
/// 10.244.1.15:8080 — …`) and the ports the container declares.
fn probe_detail(message: &str, probe: Option<&Probe>, container: Option<&Container>) -> String {
    let mut lines = vec![quote(message)];
    let def = probe.zip(container);
    lines.extend(def.and_then(|(p, c)| probe_definition(p, c)));
    if message.contains("connection refused") {
        let (host, msg_port) = refused_addr(message).unzip();
        if let Some(port) = def.and_then(|(p, c)| probe_port(p, c)).or(msg_port) {
            let on = match host {
                Some(h) => format!("{h}:{port}"),
                None => format!("port {port}"),
            };
            lines.push(format!(
                "nothing accepts connections on {on} \u{2014} the app may listen on another port, or only on localhost"
            ));
        }
        lines.extend(container.map(declared_ports));
    }
    lines.join("\n")
}

/// How a finding quotes an event's message: trimmed, and a probe failure
/// with no output (`Liveness probe failed:`) says so instead of dangling.
fn quote(message: &str) -> String {
    let m = message.trim();
    match m.strip_suffix(':') {
        Some(head) if head.ends_with("probe failed") => format!("{head} (no output)"),
        _ => m.to_owned(),
    }
}

/// Exec commands longer than this are cut (with `…`).
const COMMAND_CHARS: usize = 60;

/// `checks: GET :8080/healthz every 5s, fails after 3`, `checks: exec false …`,
/// `checks: TCP :5432 …`, `checks: gRPC :9000 …`; the kubelet's defaults when unset.
fn probe_definition(p: &Probe, c: &Container) -> Option<String> {
    let port = |p: &IntOrString| container_port(p, c);
    let what = if let Some(h) = &p.http_get {
        let scheme = if h.scheme.as_deref() == Some("HTTPS") { "HTTPS " } else { "" };
        let path = h.path.as_deref().filter(|p| !p.is_empty()).unwrap_or("/");
        format!("{scheme}GET {}:{}{path}", h.host.as_deref().unwrap_or_default(), port(&h.port))
    } else if let Some(e) = &p.exec {
        let mut cmd = e.command.as_deref().unwrap_or_default().join(" ");
        if let Some((at, _)) = cmd.char_indices().nth(COMMAND_CHARS) {
            cmd.truncate(at);
            cmd.push('…');
        }
        format!("exec {cmd}")
    } else if let Some(t) = &p.tcp_socket {
        format!("TCP :{}", port(&t.port))
    } else if let Some(g) = &p.grpc {
        match g.service.as_deref().filter(|s| !s.is_empty()) {
            Some(s) => format!("gRPC :{} (service {s})", g.port),
            None => format!("gRPC :{}", g.port),
        }
    } else {
        return None;
    };
    Some(format!(
        "checks: {what} every {}s, fails after {}",
        p.period_seconds.unwrap_or(10),
        p.failure_threshold.unwrap_or(3)
    ))
}

/// The port number a network probe connects to; `None` for a named port the container doesn't declare.
fn probe_port(p: &Probe, c: &Container) -> Option<String> {
    let port = p.http_get.as_ref().map(|h| &h.port).or(p.tcp_socket.as_ref().map(|t| &t.port));
    match port {
        Some(port) => port_number(port, c),
        None => p.grpc.as_ref().map(|g| g.port.to_string()),
    }
}

/// A probe's port as shown: its number, a named one looked up in the container's ports (else the name).
fn container_port(port: &IntOrString, c: &Container) -> String {
    port_number(port, c).unwrap_or_else(|| match port {
        IntOrString::String(name) => name.clone(),
        IntOrString::Int(n) => n.to_string(),
    })
}

fn port_number(port: &IntOrString, c: &Container) -> Option<String> {
    match port {
        IntOrString::Int(n) => Some(n.to_string()),
        IntOrString::String(name) => c
            .ports
            .iter()
            .flatten()
            .find(|p| p.name.as_deref() == Some(name.as_str()))
            .map(|p| p.container_port.to_string()),
    }
}

/// The address and port of `dial tcp 10.244.0.5:8080: connect: connection refused`.
fn refused_addr(message: &str) -> Option<(String, String)> {
    let addr = message.split("dial tcp ").nth(1)?.split(": ").next()?;
    let (host, port) = addr.rsplit_once(':')?;
    (!host.is_empty() && !port.is_empty() && port.chars().all(|c| c.is_ascii_digit()))
        .then(|| (host.to_owned(), port.to_owned()))
}

/// `container declares port 3000 (http)`, `container declares ports 3000 (http), 53/UDP`, or none.
fn declared_ports(c: &Container) -> String {
    let ports: Vec<String> = c
        .ports
        .iter()
        .flatten()
        .map(|p| {
            let proto = p.protocol.as_deref().filter(|x| *x != "TCP").map(|x| format!("/{x}")).unwrap_or_default();
            let name = p.name.as_deref().filter(|n| !n.is_empty()).map(|n| format!(" ({n})")).unwrap_or_default();
            format!("{}{proto}{name}", p.container_port)
        })
        .collect();
    match ports.len() {
        0 => "container declares no ports".to_owned(),
        1 => format!("container declares port {}", ports[0]),
        _ => format!("container declares ports {}", ports.join(", ")),
    }
}

/// The container a probe event is about, from its fieldPath (`spec.containers{web}`).
fn probed_container(e: &Event) -> Option<&str> {
    e.involved_object.field_path.as_deref().and_then(|f| f.strip_prefix("spec.containers{")?.strip_suffix('}'))
}

fn about_pod(e: &Event, pod: &Pod) -> bool {
    let o = &e.involved_object;
    match (o.uid.as_deref(), pod.metadata.uid.as_deref()) {
        (Some(a), Some(b)) => a == b,
        _ => o.name == pod.metadata.name,
    }
}

// --- workloads ----------------------------------------------------------

fn rollout_stuck(
    conditions: Option<&[k8s_openapi::api::apps::v1::DeploymentCondition]>,
    evidence: &Evidence,
) -> Vec<Finding> {
    let mut out = Vec::new();
    for c in conditions.unwrap_or_default() {
        if c.type_ == "Progressing" && c.status == "False" && c.reason.as_deref() == Some("ProgressDeadlineExceeded") {
            out.push(
                finding(Severity::Error, "rollout stuck", c.message.clone().unwrap_or_default(), evidence.clone())
                    .in_group(Group::Rollout),
            );
        }
        if c.type_ == "ReplicaFailure" && c.status == "True" {
            out.push(
                finding(
                    Severity::Error,
                    "replicas can't be created",
                    c.message.clone().unwrap_or_default(),
                    evidence.clone(),
                )
                .in_group(Group::Rollout),
            );
        }
    }
    out
}

fn unavailable(n: i32, of: i32, evidence: &Evidence) -> Option<Finding> {
    (n > 0).then(|| {
        finding(Severity::Warn, format!("{n} of {of} replicas unavailable"), "", evidence.clone())
            .in_group(Group::Rollout)
    })
}

fn deployment(d: &Deployment, t: &DynamicObject) -> Vec<Finding> {
    let ev = object_evidence("deployments", t);
    let status = d.status.as_ref();
    let mut out = rollout_stuck(status.and_then(|s| s.conditions.as_deref()), &ev);
    let want = d.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
    out.extend(unavailable(status.and_then(|s| s.unavailable_replicas).unwrap_or(0), want, &ev));
    out
}

fn statefulset(s: &StatefulSet, t: &DynamicObject) -> Vec<Finding> {
    let want = s.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
    let ready = s.status.as_ref().and_then(|s| s.ready_replicas).unwrap_or(0);
    unavailable((want - ready).max(0), want, &object_evidence("statefulsets", t)).into_iter().collect()
}

fn replicaset(r: &ReplicaSet, t: &DynamicObject) -> Vec<Finding> {
    let want = r.spec.as_ref().and_then(|s| s.replicas).unwrap_or(1);
    let ready = r.status.as_ref().map_or(0, |s| s.ready_replicas.unwrap_or(0));
    unavailable((want - ready).max(0), want, &object_evidence("replicasets", t)).into_iter().collect()
}

fn daemonset(d: &DaemonSet, t: &DynamicObject) -> Vec<Finding> {
    let Some(s) = d.status.as_ref() else { return Vec::new() };
    let n = s.number_unavailable.unwrap_or((s.desired_number_scheduled - s.number_ready).max(0));
    unavailable(n, s.desired_number_scheduled, &object_evidence("daemonsets", t)).into_iter().collect()
}

fn failed_condition(j: &Job) -> Option<&k8s_openapi::api::batch::v1::JobCondition> {
    j.status.as_ref()?.conditions.as_ref()?.iter().find(|c| c.type_ == "Failed" && c.status == "True")
}

fn job(j: &Job, t: &DynamicObject, consumed: &mut Consumed) -> Vec<Finding> {
    let Some(c) = failed_condition(j) else {
        if j.spec.as_ref().and_then(|s| s.suspend) == Some(true) {
            let detail = "No pods run while spec.suspend is true.";
            return vec![finding(Severity::Info, "suspended", detail, Evidence::None).in_group(Group::Rollout)];
        }
        return Vec::new();
    };
    consume(consumed, t, &["BackoffLimitExceeded", "DeadlineExceeded"]);
    let title = match c.reason.as_deref() {
        Some(r) if !r.is_empty() => format!("job failed ({r})"),
        _ => "job failed".into(),
    };
    vec![
        finding(Severity::Error, title, c.message.clone().unwrap_or_default(), object_evidence("jobs", t))
            .in_group(Group::Rollout),
    ]
}

fn cronjob(c: &CronJob, children: &[DynamicObject]) -> Vec<Finding> {
    let mut out = Vec::new();
    if c.spec.as_ref().and_then(|s| s.suspend) == Some(true) {
        out.push(
            finding(Severity::Info, "suspended", "No new Jobs are created while spec.suspend is true.", Evidence::None)
                .in_group(Group::Rollout),
        );
    }
    // Only the newest run says whether the schedule works now.
    let newest = children.iter().max_by_key(|o| o.metadata.creation_timestamp.as_ref().map(|t| t.0.as_second()));
    if let Some(obj) = newest
        && let Some(j) = typed::<Job>(obj)
        && let Some(cond) = failed_condition(&j)
    {
        out.insert(
            0,
            finding(
                Severity::Error,
                "last job failed",
                cond.message.clone().unwrap_or_default(),
                object_evidence("jobs", obj),
            )
            .in_group(Group::Rollout),
        );
    }
    out
}

// --- storage and nodes ----------------------------------------------------

fn pvc(p: &PersistentVolumeClaim, t: &DynamicObject, events: &[Event], consumed: &mut Consumed) -> Vec<Finding> {
    let ev = object_evidence("persistentvolumeclaims", t);
    let phase = p.status.as_ref().and_then(|s| s.phase.as_deref());
    let mut out = Vec::new();
    match phase {
        Some("Pending") => {
            let failed = events
                .iter()
                .filter(|e| e.reason.as_deref() == Some("ProvisioningFailed"))
                .max_by_key(|e| event_time(e));
            if let Some(e) = failed {
                consume(consumed, t, &["ProvisioningFailed"]);
                out.push(finding(
                    Severity::Error,
                    "provisioning failed",
                    e.message.clone().unwrap_or_default(),
                    events_evidence(e),
                ));
            }
            let spec = p.spec.as_ref();
            let unbound = spec.is_none_or(|s| s.volume_name.is_none());
            if unbound && spec.is_none_or(|s| s.storage_class_name.is_none()) {
                let detail =
                    "The claim names no storageClassName and the cluster has no default StorageClass to fill one in.";
                out.push(finding(Severity::Error, "no StorageClass", detail, ev));
            }
        }
        Some("Lost") => {
            out.push(finding(Severity::Error, "volume lost", "The bound PersistentVolume no longer exists.", ev))
        }
        _ => {}
    }
    out.into_iter().map(|f| f.in_group(Group::Volumes)).collect()
}

/// Claims listed per workload explain, before `… and N more`.
const MAX_WORKLOAD_CLAIMS: usize = 3;

/// The unbound claims of a workload's pods: one finding per claim name (a
/// StatefulSet has one per pod), at most `MAX_WORKLOAD_CLAIMS`, then `… and N more`.
fn workload_claims(claims: &[(PersistentVolumeClaim, Vec<Event>)], now: i64) -> Vec<Finding> {
    let mut seen = HashSet::new();
    let mut all: Vec<Finding> =
        unbound_claims(claims, now).into_iter().filter(|f| seen.insert(f.title.clone())).collect();
    if all.len() > MAX_WORKLOAD_CLAIMS {
        let more = all.len() - MAX_WORKLOAD_CLAIMS;
        all.truncate(MAX_WORKLOAD_CLAIMS);
        all.push(finding(Severity::Error, format!("… and {more} more"), "", Evidence::None).in_group(Group::Volumes));
    }
    all
}

/// A pod's claims that are not Bound, each with its own latest recent
/// warning (`ProvisioningFailed: …`) as the detail; enter describes the claim.
fn unbound_claims(claims: &[(PersistentVolumeClaim, Vec<Event>)], now: i64) -> Vec<Finding> {
    let mut out = Vec::new();
    for (claim, events) in claims {
        let phase = claim.status.as_ref().and_then(|s| s.phase.as_deref()).unwrap_or("Pending");
        if phase == "Bound" {
            continue;
        }
        let name = claim.metadata.name.as_deref().unwrap_or("?");
        let latest = events
            .iter()
            .filter(|e| e.type_.as_deref() == Some("Warning"))
            .filter(|e| event_time(e).is_some_and(|t| t >= now - EVENT_WINDOW))
            .max_by_key(|e| event_time(e));
        let detail = latest.map_or_else(String::new, |e| {
            format!("{}: {}", e.reason.as_deref().unwrap_or("Warning"), e.message.as_deref().unwrap_or_default().trim())
        });
        let evidence = Evidence::Object {
            kind: "persistentvolumeclaims".into(),
            namespace: claim.metadata.namespace.clone(),
            name: name.into(),
            uid: claim.metadata.uid.clone(),
        };
        out.push(
            finding(Severity::Error, format!("claim {name} is {phase}"), detail, evidence).in_group(Group::Volumes),
        );
    }
    out
}

fn node(n: &Node, t: &DynamicObject) -> Vec<Finding> {
    let ev = object_evidence("nodes", t);
    let conditions = n.status.as_ref().and_then(|s| s.conditions.as_deref()).unwrap_or_default();
    let mut out = Vec::new();
    if let Some(c) = conditions.iter().find(|c| c.type_ == "Ready" && c.status != "True") {
        let detail = c.message.clone().unwrap_or_else(|| format!("Ready is {}", c.status));
        out.push(finding(Severity::Error, "node not ready", detail, ev.clone()).in_group(Group::Scheduling));
    }
    for c in conditions.iter().filter(|c| c.status == "True") {
        let title = match c.type_.as_str() {
            "MemoryPressure" => "memory pressure",
            "DiskPressure" => "disk pressure",
            "PIDPressure" => "PID pressure",
            _ => continue,
        };
        out.push(
            finding(Severity::Warn, title, c.message.clone().unwrap_or_default(), ev.clone())
                .in_group(Group::Scheduling),
        );
    }
    if n.spec.as_ref().and_then(|s| s.unschedulable) == Some(true) {
        out.push(
            finding(Severity::Info, "cordoned", "New pods are not scheduled here until it is uncordoned.", ev)
                .in_group(Group::Scheduling),
        );
    }
    out
}

// --- events -----------------------------------------------------------------

/// When an event last happened: the series' last observation, else
/// lastTimestamp, else eventTime, else creation.
fn event_time(e: &Event) -> Option<i64> {
    e.series
        .as_ref()
        .and_then(|s| s.last_observed_time.as_ref())
        .map(|t| t.0.as_second())
        .or_else(|| e.last_timestamp.as_ref().map(|t| t.0.as_second()))
        .or_else(|| e.event_time.as_ref().map(|t| t.0.as_second()))
        .or_else(|| e.metadata.creation_timestamp.as_ref().map(|t| t.0.as_second()))
}

fn events_evidence(e: &Event) -> Evidence {
    let o = &e.involved_object;
    Evidence::Events {
        namespace: o.namespace.clone(),
        uid: o.uid.clone().unwrap_or_default(),
        label: format!("{}/{}", o.kind.as_deref().unwrap_or("object").to_lowercase(), o.name.as_deref().unwrap_or("?")),
    }
}

/// Whether the pod has moved past the warning `e` since it happened: a
/// FailedScheduling once the pod was scheduled, any other warning once it
/// became Ready (both at or after the event's last time). Evidence, not a
/// finding; a warning after the transition still is one.
fn overcome(e: &Event, at: i64, pods: &[Pod]) -> bool {
    let Some(pod) = pods.iter().find(|p| about_pod(e, p)) else { return false };
    if e.involved_object.kind.as_deref().is_some_and(|k| k != "Pod") {
        return false;
    }
    let condition = if e.reason.as_deref() == Some("FailedScheduling") { "PodScheduled" } else { "Ready" };
    pod.status
        .as_ref()
        .and_then(|s| s.conditions.as_ref())
        .and_then(|cs| cs.iter().find(|c| c.type_ == condition))
        .is_some_and(|c| c.status == "True" && c.last_transition_time.as_ref().is_some_and(|t| t.0.as_second() >= at))
}

/// Recent Warning events, one finding per reason with the occurrences summed.
/// Those a pod has since overcome are left out (see [`overcome`]).
fn warning_events(events: &[Event], now: i64, consumed: &Consumed, pods: &[Pod]) -> Vec<Finding> {
    let mut groups: HashMap<&str, (i64, &Event)> = HashMap::new();
    let mut counts: HashMap<&str, i64> = HashMap::new();
    let mut order = Vec::new();
    let explained = |e: &Event| {
        let o = &e.involved_object;
        let reason = e.reason.as_deref().unwrap_or("Warning");
        consumed
            .iter()
            .any(|(key, r)| *r == reason && (o.uid.as_deref() == Some(key) || o.name.as_deref() == Some(key)))
    };
    for e in events.iter().filter(|e| e.type_.as_deref() == Some("Warning") && !explained(e)) {
        let Some(at) = event_time(e).filter(|t| *t >= now - EVENT_WINDOW) else { continue };
        if overcome(e, at, pods) {
            continue;
        }
        let reason = e.reason.as_deref().unwrap_or("Warning");
        *counts.entry(reason).or_default() +=
            i64::from(e.series.as_ref().and_then(|s| s.count).or(e.count).unwrap_or(1).max(1));
        match groups.get_mut(reason) {
            Some(g) if g.0 >= at => {}
            Some(g) => *g = (at, e),
            None => {
                order.push(reason);
                groups.insert(reason, (at, e));
            }
        }
    }
    // Most recent first.
    order.sort_by_key(|r| std::cmp::Reverse(groups[r].0));
    order
        .into_iter()
        .map(|r| {
            let (_, e) = groups[r];
            let group = match r {
                "FailedMount" | "FailedAttachVolume" => Group::Volumes,
                "BackOff" | "Unhealthy" | "Failed" => Group::Containers,
                "FailedScheduling" => Group::Scheduling,
                _ => Group::Other,
            };
            finding(
                Severity::Warn,
                format!("{r} ×{}", counts[r]),
                e.message.clone().unwrap_or_default(),
                events_evidence(e),
            )
            .in_group(group)
        })
        .collect()
}

/// The object's Warning events of the last hour, newest first, as Info entries
/// titled `HH:MM:SS  reason` (the message is the detail) (UTC, like the pod's last termination).
/// Unlike `warning_events` this includes events a specific finding already
/// explains: here they are the evidence, not a finding of their own.
/// Shows at most `MAX_EVIDENCE`, then one line saying how many more there are
/// (selectable: enter opens all the target's events). Events about another
/// object than `target` (a pod of a workload) name it after the time. One
/// whose message a finding above `quoted` (its detail's first line) is just
/// `HH:MM:SS  reason (see above)`.
fn recent_evidence(target: &DynamicObject, events: &[Event], now: i64, quoted: &HashSet<&str>) -> Vec<Finding> {
    let mut recent: Vec<(i64, &Event)> = events
        .iter()
        .filter(|e| e.type_.as_deref() == Some("Warning"))
        .filter_map(|e| event_time(e).filter(|t| *t >= now - EVENT_WINDOW).map(|t| (t, e)))
        .collect();
    recent.sort_by_key(|(t, _)| std::cmp::Reverse(*t));
    let more = recent.len().saturating_sub(MAX_EVIDENCE);
    let all = match (&target.metadata.uid, recent.first()) {
        (Some(uid), _) => Some(Evidence::Events {
            namespace: target.metadata.namespace.clone(),
            uid: uid.clone(),
            label: format!(
                "{}/{}",
                target.types.as_ref().map_or("object", |t| t.kind.as_str()).to_lowercase(),
                target.metadata.name.as_deref().unwrap_or("?")
            ),
        }),
        (None, Some((_, e))) => Some(events_evidence(e)),
        _ => None,
    };
    let own = |e: &Event| {
        let o = &e.involved_object;
        match (o.uid.as_deref(), target.metadata.uid.as_deref()) {
            (Some(a), Some(b)) => a == b,
            _ => o.name == target.metadata.name,
        }
    };
    let mut out: Vec<Finding> = recent
        .into_iter()
        .take(MAX_EVIDENCE)
        .map(|(at, e)| {
            let time = k8s_openapi::jiff::Timestamp::from_second(at).map(|t| t.strftime("%H:%M:%S").to_string());
            let ev = events_evidence(e);
            let who = match &ev {
                Evidence::Events { label, .. } if !own(e) => format!("{label}  "),
                _ => String::new(),
            };
            let mut title = format!("{}  {who}{}", time.unwrap_or_default(), e.reason.as_deref().unwrap_or("Warning"));
            let message = e.message.as_deref().unwrap_or_default().trim();
            let detail = if quoted.contains(quote(message).as_str()) {
                title.push_str(" (see above)");
                ""
            } else {
                message
            };
            finding(Severity::Info, title, detail, ev).in_group(Group::Evidence)
        })
        .collect();
    if let (true, Some(all)) = (more > 0, all) {
        // A pod's events are all there are; a workload's selector covers only its own.
        let what = if target.types.as_ref().is_some_and(|t| t.kind == "Pod") {
            "E for all"
        } else {
            "E: this object's events"
        };
        out.push(finding(Severity::Info, format!("… {more} more ({what})"), "", all).in_group(Group::Evidence));
    }
    out
}

/// Recent evidence entries shown before `… N more`.
const MAX_EVIDENCE: usize = 20;

#[cfg(test)]
mod tests;
