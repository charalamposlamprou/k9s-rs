//! Collects what [`crate::model::explain::explain`] needs: the object, its
//! pods or child jobs, the events about all of them, a pod's claims, the
//! last lines of the runs that crashed and, for a pod that can't be
//! scheduled, the cluster's nodes.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use futures::TryStreamExt;
use futures::future::join_all;
use futures::stream::BoxStream;
use k8s_openapi::api::core::v1::{Event, Node, PersistentVolumeClaim, Pod};
use k8s_openapi::apimachinery::pkg::apis::meta::v1::LabelSelector;
use kube::core::DynamicObject;
use serde::de::DeserializeOwned;

use crate::app::views::is_error;
use crate::app::{LogView, ObjectRef};
use crate::cluster::{Cluster, ClusterError, LogOpts, LogTarget};
use crate::model::argo::managed::{Managed, managing_app, split_tracked, tracked_app_name};
use crate::model::argo::remote_cluster;
use crate::model::columns::selector_string;
use crate::model::drift::{DriftReport, ManagedRef, drift, render};
use crate::model::explain::argo::{
    MAX_DEEP, child_apps, deep_candidates, drift_candidates, failed_jobs, rollout_candidates,
};
use crate::model::explain::{ExplainInput, LastRun, MAX_CLAIMS, explain, last_runs, unplaced_pods, wants_nodes};
use crate::model::registry::{Registry, ResourceKind};

/// The kinds [`gather`] looks up besides the target's own, so an effect can
/// carry them to the runtime, which has no registry.
#[derive(Debug, Clone)]
pub struct ExplainKinds {
    pub pods: ResourceKind,
    pub jobs: ResourceKind,
    pub events: ResourceKind,
    pub claims: ResourceKind,
    pub nodes: ResourceKind,
    /// The kinds an Application's deep explains fetch: Deployments,
    /// StatefulSets, DaemonSets, and Rollouts when the cluster serves them.
    pub workloads: Vec<ResourceKind>,
    /// What a Rollout's explain fetches besides its pods: its ReplicaSets,
    /// and its AnalysisRuns when the cluster serves them.
    pub replicasets: ResourceKind,
    pub analysis_runs: Option<ResourceKind>,
    /// What a StatefulSet's or DaemonSet's revisions are; a Deployment's are
    /// its ReplicaSets.
    pub controller_revisions: ResourceKind,
    /// Every kind the cluster serves: an Application's drift may be of any.
    pub all: Vec<ResourceKind>,
}

impl ExplainKinds {
    /// From `registry`, falling back to the builtin kinds.
    pub fn from_registry(registry: &Registry) -> Self {
        let builtin = Registry::builtin();
        let find = |name: &str| registry.lookup(name).or_else(|| builtin.lookup(name)).cloned().expect("builtin");
        Self {
            pods: find("pods"),
            jobs: find("jobs"),
            events: find("events"),
            claims: find("persistentvolumeclaims"),
            nodes: find("nodes"),
            workloads: ["deployments", "statefulsets", "daemonsets"]
                .into_iter()
                .map(find)
                .chain(registry.lookup_kind("argoproj.io", "Rollout").cloned())
                .collect(),
            replicasets: find("replicasets"),
            analysis_runs: registry.lookup_kind("argoproj.io", "AnalysisRun").cloned(),
            controller_revisions: registry
                .lookup_kind("apps", "ControllerRevision")
                .cloned()
                .unwrap_or_else(controller_revisions),
            all: registry.kinds().to_vec(),
        }
    }

    /// A registry of just these, for [`gather`].
    pub fn registry(&self) -> Registry {
        let mut kinds =
            vec![self.pods.clone(), self.jobs.clone(), self.events.clone(), self.claims.clone(), self.nodes.clone()];
        kinds.extend(self.workloads.iter().cloned());
        kinds.push(self.replicasets.clone());
        kinds.extend(self.analysis_runs.clone());
        kinds.push(self.controller_revisions.clone());
        kinds.extend(self.all.iter().cloned());
        Registry::new(kinds)
    }
}

/// `apps/v1` ControllerRevisions, which every cluster serves, for before
/// the cluster's kinds are known (`k9s-rs explain`).
pub(crate) fn controller_revisions() -> ResourceKind {
    ResourceKind {
        group: "apps".into(),
        version: "v1".into(),
        kind: "ControllerRevision".into(),
        plural: "controllerrevisions".into(),
        singular: "controllerrevision".into(),
        short_names: Vec::new(),
        namespaced: true,
        verbs: ["get", "list", "watch"].map(String::from).into(),
    }
}

/// Everything [`explain`](crate::model::explain::explain) reads about
/// `target`. The target is fetched first, so a deleted object is an error
/// (its message) rather than a report on stale data. Pods that can't be
/// listed fail the report; events, claims, log lines and nodes that can't
/// are left out (a missing RBAC grant shouldn't hide the rest). Those are
/// fetched at the same time, each claim and run in parallel.
///
/// An Argo CD Application's also has its child apps (an app of apps) and
/// up to [`MAX_DEEP`] deep explains of its broken workloads and pods, and
/// up to as many of its paused or progressing Rollouts (see [`app_extras`]);
/// a healthy app needs none of that, so nothing more is fetched.
pub async fn gather(
    cluster: &dyn Cluster,
    registry: &Registry,
    target: &ObjectRef,
    now: i64,
) -> Result<ExplainInput, String> {
    let mut input = gather_one(cluster, registry, target, now, true).await?;
    let managed = managed_extra(cluster, registry, target, &input.target);
    let extras = async {
        if target.kind.is("argoproj.io", "applications") {
            app_extras(cluster, registry, target, &mut input).await;
        }
    };
    let (managed, ()) = futures::join!(managed, extras);
    match managed {
        Some(Ok(managed)) => input.managed = managed,
        Some(Err(_)) => input.timed_out = true,
        None => {}
    }
    Ok(input)
}

/// An Argo CD app that takes longer to say whether it manages the target is left out.
const MANAGED_TIMEOUT: Duration = Duration::from_secs(2);

/// Which Argo CD app manages the target (`obj`), when its tracking names
/// one and the cluster serves Applications (a pod never is managed);
/// `None` when nothing is asked, `Err` when the answer didn't come in time.
fn managed_extra<'a>(
    cluster: &'a dyn Cluster,
    registry: &'a Registry,
    target: &'a ObjectRef,
    obj: &DynamicObject,
) -> impl Future<Output = Option<Result<Option<Managed>, tokio::time::error::Elapsed>>> + 'a {
    let apps_kind = registry.lookup_kind("argoproj.io", "Application").filter(|_| registry.has_applications());
    let tracked = tracked_app_name(obj).filter(|_| !target.kind.is("", "pods"));
    async move {
        let (apps_kind, tracked) = (apps_kind?, tracked?);
        Some(tokio::time::timeout(MANAGED_TIMEOUT, lookup_managed(cluster, apps_kind, &tracked, target)).await)
    }
}

/// A deep explain (the whole gather of one workload or pod) that takes
/// longer is left out: it is several fetches, each of them bounded.
const DEEP_TIMEOUT: Duration = Duration::from_secs(5);
/// An app of apps' child apps that take longer are left out.
const CHILDREN_TIMEOUT: Duration = Duration::from_secs(2);
/// An app's paused or progressing Rollout that takes longer is left out.
const ROLLOUT_TIMEOUT: Duration = Duration::from_secs(2);
/// An app's OutOfSync resource whose drift takes longer is left out.
const DRIFT_TIMEOUT: Duration = Duration::from_secs(2);

/// Fills an Application's child apps (one list per namespace they live in),
/// its deep explains, its paused or progressing Rollouts and its OutOfSync
/// resources' drift, all at the same time. What fails is left out; what
/// doesn't come in time too, and `timed_out` says so.
async fn app_extras(cluster: &dyn Cluster, registry: &Registry, target: &ObjectRef, input: &mut ExplainInput) {
    let app = &input.target;
    let wanted = child_apps(app);
    let mut namespaces: Vec<&str> = wanted.iter().map(|(ns, _)| ns.as_str()).collect();
    namespaces.sort_unstable();
    namespaces.dedup();
    let children = join_all(namespaces.into_iter().map(|ns| async move {
        let ns = (!ns.is_empty()).then_some(ns);
        match tokio::time::timeout(CHILDREN_TIMEOUT, cluster.list(&target.kind, ns, None, None)).await {
            Ok(Ok(list)) => Some(list),
            Ok(Err(e)) => {
                tracing::debug!("child apps: {e}");
                Some(Vec::new())
            }
            Err(_) => None,
        }
    }));
    let deep_targets: Vec<ObjectRef> = deep_candidates(app)
        .into_iter()
        .filter_map(|(group, kind, ns, name)| {
            let kind = registry.lookup_kind(&group, &kind)?.clone();
            let namespace = (kind.namespaced && !ns.is_empty()).then_some(ns);
            Some(ObjectRef { kind, namespace, name })
        })
        .take(MAX_DEEP)
        .collect();
    let now = input.now;
    let deep = join_all(deep_targets.into_iter().map(|t| async move {
        match tokio::time::timeout(DEEP_TIMEOUT, gather_one(cluster, registry, &t, now, false)).await {
            Ok(Ok(found)) => Some(Some((t, explain(&found)))),
            Ok(Err(e)) => {
                tracing::debug!("deep explain of {}: {e}", t.label());
                Some(None)
            }
            Err(_) => None,
        }
    }));
    let rollout_kind = registry.lookup_kind("argoproj.io", "Rollout");
    let wanted_rollouts = rollout_kind.map(|_| rollout_candidates(app)).unwrap_or_default();
    let rollouts = join_all(wanted_rollouts.into_iter().take(MAX_DEEP).filter_map(|(ns, name)| {
        let kind = rollout_kind?;
        Some(async move {
            let ns = (kind.namespaced && !ns.is_empty()).then_some(ns);
            match tokio::time::timeout(ROLLOUT_TIMEOUT, cluster.get(kind, ns.as_deref(), &name)).await {
                Ok(Ok(found)) => Some(Some(found)),
                Ok(Err(e)) => {
                    tracing::debug!("rollout {name}: {e}");
                    Some(None)
                }
                Err(_) => None,
            }
        })
    }));
    let drifted = join_all(drift_candidates(app).into_iter().filter_map(|r| {
        let kind = registry.lookup_kind(&r.group, &r.kind)?;
        Some(async move {
            match tokio::time::timeout(DRIFT_TIMEOUT, drift_of(cluster, app, kind, &r)).await {
                Ok(Ok(report)) => Some(Some((r, report))),
                Ok(Err(e)) => {
                    tracing::debug!("drift of {}/{}: {e}", r.kind, r.name);
                    Some(None)
                }
                Err(_) => None,
            }
        })
    }));
    let (children, deep, rollouts, drifted) = futures::join!(children, deep, rollouts, drifted);
    input.timed_out = children.iter().any(Option::is_none)
        || deep.iter().any(Option::is_none)
        || rollouts.iter().any(Option::is_none)
        || drifted.iter().any(Option::is_none);
    input.rollouts = rollouts.into_iter().flatten().flatten().collect();
    input.drift = drifted.into_iter().flatten().flatten().collect();
    input.children = children
        .into_iter()
        .flatten()
        .flatten()
        .filter(|c| {
            let key = (c.metadata.namespace.clone().unwrap_or_default(), c.metadata.name.clone().unwrap_or_default());
            wanted.contains(&key)
        })
        .collect();
    input.deep = deep.into_iter().flatten().flatten().collect();
}

/// The Application named by `tracked` (an object's tracking label or
/// annotation) that manages `target`: one list of the apps of that name in
/// every namespace. Unbounded: the caller bounds it. One that can't be
/// listed (Argo CD not installed, not allowed) manages nothing.
pub async fn lookup_managed(
    cluster: &dyn Cluster,
    apps_kind: &ResourceKind,
    tracked: &str,
    target: &ObjectRef,
) -> Option<Managed> {
    let (_, name) = split_tracked(tracked);
    let selector = format!("metadata.name={name}");
    let apps = match cluster.list(apps_kind, None, None, Some(&selector)).await {
        Ok(apps) => apps,
        Err(e) => {
            tracing::debug!("argo cd apps named {name}: {e}");
            return None;
        }
    };
    managing_app(tracked, &target.kind, target.namespace.as_deref(), &target.name, apps_kind, &apps)
}

/// `kind` at `version` (an Application's `status.resources[].version`, the
/// one Argo CD applied), so a CRD served at several doesn't differ only in
/// its apiVersion; with none, as served.
fn at_version(kind: &ResourceKind, version: &str) -> ResourceKind {
    let mut kind = kind.clone();
    if !version.is_empty() {
        kind.version = version.to_owned();
    }
    kind
}

/// Resource `r` of `app` (of `kind`) live, against what was last applied to it.
async fn drift_of(
    cluster: &dyn Cluster,
    app: &DynamicObject,
    kind: &ResourceKind,
    r: &ManagedRef,
) -> Result<DriftReport, String> {
    let kind = at_version(kind, &r.version);
    let namespace = (kind.namespaced && !r.namespace.is_empty()).then_some(r.namespace.as_str());
    let live = match cluster.get(&kind, namespace, &r.name).await {
        Ok(live) => Some(live),
        Err(ClusterError::NotFound(_)) => None,
        Err(e) => return Err(e.to_string()),
    };
    Ok(drift(app, r, live.as_ref()))
}

/// What `D` shows: `target`, one of the resources of the Application `app`,
/// against what was last applied to it, as text. The app is fetched first,
/// for its rules and what it says of the resource now.
pub async fn drift_view(
    cluster: &dyn Cluster,
    app: &ObjectRef,
    target: &ObjectRef,
    now: i64,
) -> Result<String, String> {
    let found = cluster.get(&app.kind, app.namespace.as_deref(), &app.name).await.map_err(|e| e.to_string())?;
    let label = format!("{}/{}", target.kind.kind, target.name);
    if let Some(cluster) = remote_cluster(&found) {
        return Err(format!("{label} is in cluster {cluster}, not this one"));
    }
    let namespace = target.namespace.as_deref().unwrap_or_default();
    let resource = found
        .data
        .pointer("/status/resources")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .map(ManagedRef::from_status)
        .find(|r| {
            r.group == target.kind.group
                && r.kind == target.kind.kind
                && r.name == target.name
                && r.namespace == namespace
        })
        .ok_or_else(|| format!("{label} isn't one of {}'s resources", app.name))?;
    let report = drift_of(cluster, &found, &target.kind, &resource).await?;
    Ok(render(&report, now).join("\n"))
}

/// [`gather`] for one object, without an Application's extras. A
/// workload's revisions (for its last change) only `with_revisions`: a deep
/// explain shows just its top finding, never them.
async fn gather_one(
    cluster: &dyn Cluster,
    registry: &Registry,
    target: &ObjectRef,
    now: i64,
    with_revisions: bool,
) -> Result<ExplainInput, String> {
    let obj = cluster.get(&target.kind, target.namespace.as_deref(), &target.name).await.map_err(|e| e.to_string())?;
    let namespace = obj.metadata.namespace.clone().or_else(|| target.namespace.clone());
    let kind = obj.types.as_ref().map_or("", |t| t.kind.as_str()).to_owned();
    let pods_kind = registry.lookup("pods").ok_or("pods are not served")?;

    let mut children = Vec::new();
    let (mut revisions, mut revisions_timed_out) = (Vec::new(), false);
    let mut timed_out = false;
    let pods = match kind.as_str() {
        "Deployment" | "StatefulSet" | "DaemonSet" if with_revisions => {
            let held = if kind == "Deployment" { "ReplicaSet" } else { "ControllerRevision" };
            let (pods, (owned, hung)) = futures::join!(
                pods_of(cluster, pods_kind, namespace.as_deref(), &obj),
                revision_holders(cluster, registry, namespace.as_deref(), &obj, held),
            );
            (revisions, revisions_timed_out) = (owned, hung);
            pods?
        }
        "Deployment" | "StatefulSet" | "DaemonSet" => pods_of(cluster, pods_kind, namespace.as_deref(), &obj).await?,
        "ReplicaSet" | "Job" => pods_of(cluster, pods_kind, namespace.as_deref(), &obj).await?,
        "CronJob" => {
            let jobs_kind = registry.lookup("jobs").ok_or("jobs are not served")?;
            children = owned_jobs(cluster, jobs_kind, namespace.as_deref(), &obj).await?;
            match children.first() {
                Some(newest) => pods_of(cluster, pods_kind, namespace.as_deref(), newest).await?,
                None => Vec::new(),
            }
        }
        "Rollout" if target.kind.group == "argoproj.io" => {
            let (pods, (owned, hung)) = futures::join!(
                pods_of(cluster, pods_kind, namespace.as_deref(), &obj),
                rollout_owned(cluster, registry, namespace.as_deref(), &obj),
            );
            children = owned;
            let (job_pods, jobs_hung) = failed_job_pods(cluster, pods_kind, &obj, &children).await;
            children.extend(job_pods);
            timed_out = hung || jobs_hung;
            pods?
        }
        _ => Vec::new(),
    };

    let uids: HashSet<String> = std::iter::once(&obj)
        .chain(&children)
        .filter_map(|o| o.metadata.uid.clone())
        .chain(pods.iter().filter_map(|p| p.metadata.uid.clone()))
        .collect();
    let mut input = ExplainInput {
        target: obj,
        pods,
        children,
        events: Vec::new(),
        claims: Vec::new(),
        previous_tail: HashMap::new(),
        nodes: Vec::new(),
        deep: Vec::new(),
        rollouts: Vec::new(),
        drift: Vec::new(),
        revisions,
        timed_out,
        revisions_timed_out,
        managed: None,
        now,
    };
    let runs = last_runs(&input);
    let unscheduled = wants_nodes(&input);
    // A pod's own claims; a workload's are those of its pods that can't be scheduled.
    let mut claim_names: Vec<String> = match kind.as_str() {
        "Pod" => typed::<Pod>(&input.target).iter().flat_map(claim_names).collect(),
        _ => unplaced_pods(&input).into_iter().flat_map(claim_names).collect(),
    };
    let mut seen = HashSet::new();
    claim_names.retain(|n| seen.insert(n.clone()));
    claim_names.truncate(MAX_CLAIMS);
    let ns = namespace.as_deref();
    let (events, claims, tails, nodes) = futures::join!(
        events_about(cluster, registry, ns, &uids),
        // Claims that don't come in time just aren't findings.
        async {
            tokio::time::timeout(CLAIMS_TIMEOUT, claims_of(cluster, registry, ns, &claim_names))
                .await
                .unwrap_or_default()
        },
        last_words(cluster, &runs),
        // Only a pod that can't be scheduled needs them; late ones are left out.
        async {
            match unscheduled {
                true => tokio::time::timeout(NODES_TIMEOUT, nodes(cluster, registry)).await.unwrap_or_default(),
                false => Vec::new(),
            }
        },
    );
    (input.events, input.claims, input.previous_tail, input.nodes) = (events, claims, tails, nodes);
    Ok(input)
}

/// The claims a pod's volumes use, ephemeral ones (`<pod>-<volume>`) too; at most `MAX_CLAIMS`.
fn claim_names(pod: &Pod) -> Vec<String> {
    let name = pod.metadata.name.clone().unwrap_or_default();
    let volumes = pod.spec.iter().flat_map(|s| s.volumes.iter().flatten());
    volumes
        .cloned()
        .filter_map(|v| match (v.persistent_volume_claim, v.ephemeral) {
            (Some(c), _) => Some(c.claim_name),
            (None, Some(_)) => Some(format!("{name}-{}", v.name)),
            _ => None,
        })
        .take(MAX_CLAIMS)
        .collect()
}

/// The claims named, each with its events; one that can't be read is left out.
async fn claims_of(
    cluster: &dyn Cluster,
    registry: &Registry,
    namespace: Option<&str>,
    names: &[String],
) -> Vec<(PersistentVolumeClaim, Vec<Event>)> {
    let Some(kind) = registry.lookup("persistentvolumeclaims") else { return Vec::new() };
    let found = join_all(names.iter().map(|name| async move {
        let obj = match cluster.get(kind, namespace, name).await {
            Ok(obj) => obj,
            Err(e) => {
                tracing::debug!("claim {name}: {e}");
                return None;
            }
        };
        let events = match obj.metadata.uid.as_deref() {
            Some(uid) => cluster.events_for(namespace, uid).await.unwrap_or_else(|e| {
                tracing::warn!("events for claim {name}: {e}");
                Vec::new()
            }),
            None => Vec::new(),
        };
        Some((typed::<PersistentVolumeClaim>(&obj)?, events))
    }))
    .await;
    found.into_iter().flatten().collect()
}

/// Claims (with their events) that take longer are left out.
const CLAIMS_TIMEOUT: Duration = Duration::from_secs(2);

/// Nodes that take longer are left out.
const NODES_TIMEOUT: Duration = Duration::from_secs(2);

/// The cluster's nodes; none when they can't be listed.
async fn nodes(cluster: &dyn Cluster, registry: &Registry) -> Vec<Node> {
    let Some(kind) = registry.lookup("nodes") else { return Vec::new() };
    match cluster.list(kind, None, None, None).await {
        Ok(list) => list.iter().filter_map(typed).collect(),
        Err(e) => {
            tracing::debug!("nodes: {e}");
            Vec::new()
        }
    }
}

/// Lines asked of a run's log, of which up to `KEEP_LINES` non-empty ones are kept.
const TAIL_LINES: i64 = 20;
const KEEP_LINES: usize = 3;
/// A kept line longer than this is cut (with `…`).
const LINE_CHARS: usize = 200;
/// A run's lines that take longer are left out: explain stays fast.
const LAST_WORDS_TIMEOUT: Duration = Duration::from_secs(2);

/// The last lines of each run, by (pod, container); runs without any are left out.
async fn last_words(cluster: &dyn Cluster, runs: &[LastRun]) -> HashMap<(String, String), Vec<String>> {
    let fetched = join_all(runs.iter().map(|r| async move {
        let target =
            LogTarget { namespace: r.namespace.clone(), pod: r.pod.clone(), container: Some(r.container.clone()) };
        let opts = LogOpts {
            follow: false,
            tail_lines: Some(TAIL_LINES),
            previous: r.previous,
            since_time: None,
            since_seconds: None,
        };
        let lines = last_lines(cluster.logs(&target, opts)).await?;
        (!lines.is_empty()).then(|| ((r.pod.clone(), r.container.clone()), lines))
    }))
    .await;
    fetched.into_iter().flatten().collect()
}

/// Up to `KEEP_LINES` of `lines`: the last error lines, then the lines right
/// after the last of them to fill up (a panic's first frame); with no error
/// line, the last lines.
fn pick(mut lines: Vec<String>) -> Vec<String> {
    let errors: Vec<usize> = (0..lines.len()).filter(|&i| is_error(&lines[i])).collect();
    let Some(&last) = errors.last() else {
        return lines.split_off(lines.len().saturating_sub(KEEP_LINES));
    };
    let mut at: Vec<usize> = errors.split_at(errors.len().saturating_sub(KEEP_LINES)).1.to_vec();
    at.extend((last + 1..lines.len()).take(KEEP_LINES - at.len()));
    at.into_iter().map(|i| std::mem::take(&mut lines[i])).collect()
}

/// The error lines of a finished run's log (else its last lines), at most
/// `KEEP_LINES`, without kubelet timestamps or control characters, each cut
/// to `LINE_CHARS`;
/// `None` when the log fails or doesn't arrive within `LAST_WORDS_TIMEOUT`.
async fn last_lines(log: BoxStream<'static, Result<String, String>>) -> Option<Vec<String>> {
    let lines: Vec<String> = match tokio::time::timeout(LAST_WORDS_TIMEOUT, log.try_collect()).await {
        Ok(Ok(lines)) => lines,
        Ok(Err(e)) => {
            tracing::debug!("last words: {e}");
            return None;
        }
        Err(_) => return None,
    };
    let all: Vec<String> = lines
        .iter()
        .map(|l| LogView::message(l).chars().filter(|c| !c.is_control()).collect::<String>())
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect();
    let mut kept = pick(all);
    for l in &mut kept {
        if let Some((at, _)) = l.char_indices().nth(LINE_CHARS) {
            l.truncate(at);
            l.push('…');
        }
    }
    Some(kept)
}

fn typed<K: DeserializeOwned>(obj: &DynamicObject) -> Option<K> {
    serde_json::to_value(obj).ok().and_then(|v| serde_json::from_value(v).ok())
}

/// `owner`'s `spec.selector`, else its `status.selector` (a Rollout with a
/// `workloadRef` has only that), as a label selector.
pub(crate) fn selector_of(owner: &DynamicObject) -> Option<String> {
    owner
        .data
        .pointer("/spec/selector")
        .and_then(|v| serde_json::from_value::<LabelSelector>(v.clone()).ok())
        .and_then(|s| selector_string(&s))
        .or_else(|| owner.data.pointer("/status/selector")?.as_str().filter(|s| !s.is_empty()).map(str::to_owned))
}

/// The pods [`selector_of`] `owner` picks. No selector, no pods: an empty
/// one would match every pod in the namespace.
async fn pods_of(
    cluster: &dyn Cluster,
    pods: &ResourceKind,
    namespace: Option<&str>,
    owner: &DynamicObject,
) -> Result<Vec<Pod>, String> {
    let Some(selector) = selector_of(owner) else { return Ok(Vec::new()) };
    let listed =
        cluster.list(pods, namespace, Some(&selector), None).await.map_err(|e| format!("listing pods: {e}"))?;
    Ok(listed.iter().filter_map(typed).collect())
}

/// The jobs a CronJob created, newest first.
async fn owned_jobs(
    cluster: &dyn Cluster,
    jobs: &ResourceKind,
    namespace: Option<&str>,
    cronjob: &DynamicObject,
) -> Result<Vec<DynamicObject>, String> {
    let Some(uid) = cronjob.metadata.uid.as_deref() else { return Ok(Vec::new()) };
    let mut owned: Vec<_> = cluster
        .list(jobs, namespace, None, None)
        .await
        .map_err(|e| format!("listing jobs: {e}"))?
        .into_iter()
        .filter(|j| j.metadata.owner_references.iter().flatten().any(|o| o.uid == uid))
        .collect();
    owned.sort_by(|a, b| b.metadata.creation_timestamp.cmp(&a.metadata.creation_timestamp));
    Ok(owned)
}

/// A Rollout's AnalysisRuns looked at, newest first, at most.
const MAX_ANALYSIS_RUNS: usize = 3;
/// A Rollout's ReplicaSets or AnalysisRuns that take longer are left out.
const OWNED_TIMEOUT: Duration = Duration::from_secs(2);

/// A Rollout's ReplicaSets, then its newest [`MAX_ANALYSIS_RUNS`]
/// AnalysisRuns, found by owner reference. Those that can't be listed, or
/// don't come in time, are left out: the Rollout's own status still says
/// what is wrong. True when a list didn't come in time.
async fn rollout_owned(
    cluster: &dyn Cluster,
    registry: &Registry,
    namespace: Option<&str>,
    rollout: &DynamicObject,
) -> (Vec<DynamicObject>, bool) {
    let Some(uid) = rollout.metadata.uid.as_deref() else { return (Vec::new(), false) };
    let owned = |kind: Option<&ResourceKind>| {
        let kind = kind.cloned();
        async move {
            let Some(kind) = kind else { return (Vec::new(), false) };
            owned_by(cluster, &kind, namespace, None, uid, "a rollout").await
        }
    };
    let ((mut sets, sets_hung), (mut runs, runs_hung)) = futures::join!(
        owned(registry.lookup_kind("apps", "ReplicaSet")),
        owned(registry.lookup_kind("argoproj.io", "AnalysisRun")),
    );
    runs.truncate(MAX_ANALYSIS_RUNS);
    sets.append(&mut runs);
    (sets, sets_hung || runs_hung)
}

/// The objects of `kind` in `namespace` (those `selector` picks, when
/// given) that `uid` owns, newest first, each with its kind. One list, in
/// [`OWNED_TIMEOUT`]: what fails is left out (`what` owns them, for the
/// log), as is what doesn't come in time (true).
async fn owned_by(
    cluster: &dyn Cluster,
    kind: &ResourceKind,
    namespace: Option<&str>,
    selector: Option<&str>,
    uid: &str,
    what: &str,
) -> (Vec<DynamicObject>, bool) {
    let mut found: Vec<DynamicObject> =
        match tokio::time::timeout(OWNED_TIMEOUT, cluster.list(kind, namespace, selector, None)).await {
            Ok(Ok(list)) => list
                .into_iter()
                .filter(|o| o.metadata.owner_references.iter().flatten().any(|r| r.uid == uid))
                // A list's items may come without their kind: explain tells them apart by it.
                .map(|o| with_kind(o, kind))
                .collect(),
            Ok(Err(e)) => {
                tracing::debug!("{} of {what}: {e}", kind.plural);
                Vec::new()
            }
            Err(_) => return (Vec::new(), true),
        };
    found.sort_by(|a, b| b.metadata.creation_timestamp.cmp(&a.metadata.creation_timestamp));
    (found, false)
}

/// A Deployment's ReplicaSets, a StatefulSet's or DaemonSet's
/// ControllerRevisions (`held`): the objects that hold its revisions, for
/// its last change. Picked by its selector, then by owner reference; none
/// without a selector. True when they didn't come in time. A Rollout's are
/// among its children.
async fn revision_holders(
    cluster: &dyn Cluster,
    registry: &Registry,
    namespace: Option<&str>,
    workload: &DynamicObject,
    held: &str,
) -> (Vec<DynamicObject>, bool) {
    let uid = workload.metadata.uid.as_deref();
    let (Some(uid), Some(held), Some(selector)) = (uid, registry.lookup_kind("apps", held), selector_of(workload))
    else {
        return (Vec::new(), false);
    };
    owned_by(cluster, held, namespace, Some(&selector), uid, "a workload").await
}

/// A list's items may come without their kind: explain tells a Rollout's
/// children apart by it.
fn with_kind(mut o: DynamicObject, kind: &ResourceKind) -> DynamicObject {
    o.types.get_or_insert_with(|| kube::core::TypeMeta { api_version: kind.api_version(), kind: kind.kind.clone() });
    o
}

/// The pods of the jobs whose failed measurements ended `rollout`'s
/// current analysis (see [`failed_jobs`]), by their `job-name` label, each
/// list bounded. A job whose pods are gone has none; true when a list
/// didn't come in time.
async fn failed_job_pods(
    cluster: &dyn Cluster,
    pods: &ResourceKind,
    rollout: &DynamicObject,
    children: &[DynamicObject],
) -> (Vec<DynamicObject>, bool) {
    let runs: Vec<DynamicObject> =
        children.iter().filter(|o| o.types.as_ref().is_some_and(|t| t.kind == "AnalysisRun")).cloned().collect();
    let listed = join_all(failed_jobs(rollout, &runs).into_iter().map(|(ns, job)| async move {
        let selector = format!("job-name={job}");
        match tokio::time::timeout(OWNED_TIMEOUT, cluster.list(pods, Some(&ns), Some(&selector), None)).await {
            Ok(Ok(list)) => Some(list.into_iter().map(|p| with_kind(p, pods)).collect()),
            Ok(Err(e)) => {
                tracing::debug!("pods of job {job}: {e}");
                Some(Vec::new())
            }
            Err(_) => None,
        }
    }))
    .await;
    let hung = listed.iter().any(Option::is_none);
    (listed.into_iter().flatten().flatten().collect(), hung)
}

/// With at most this many uids, one server-side `events_for` each is cheaper
/// than listing (and filtering) every event of the namespace.
const FEW_UIDS: usize = 10;

/// Events whose involved object has one of `uids`. A few uids are looked up
/// one by one through the field selector; many (a big workload) take one
/// list of the namespace's events, filtered before they are converted.
async fn events_about(
    cluster: &dyn Cluster,
    registry: &Registry,
    namespace: Option<&str>,
    uids: &HashSet<String>,
) -> Vec<Event> {
    if let (Some(ns), Some(kind)) = (namespace, registry.lookup("events"))
        && uids.len() > FEW_UIDS
    {
        return match cluster.list(kind, Some(ns), None, None).await {
            Ok(list) => list
                .iter()
                .filter(|o| {
                    o.data.pointer("/involvedObject/uid").and_then(|u| u.as_str()).is_some_and(|u| uids.contains(u))
                })
                .filter_map(typed::<Event>)
                .collect(),
            Err(e) => {
                tracing::warn!("events in {ns}: {e}");
                Vec::new()
            }
        };
    }
    let mut all = Vec::new();
    for uid in uids {
        match cluster.events_for(namespace, uid).await {
            Ok(list) => all.extend(list),
            Err(e) => tracing::warn!("events for {uid}: {e}"),
        }
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::fake::FakeCluster;
    use futures::StreamExt;
    use serde_json::json;

    fn obj(v: serde_json::Value) -> DynamicObject {
        serde_json::from_value(v).unwrap()
    }

    fn pod(name: &str, uid: &str, app: &str) -> DynamicObject {
        obj(json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": "shop", "uid": uid, "labels": {"app": app}}}))
    }

    fn event(uid: &str, reason: &str) -> DynamicObject {
        obj(json!({"apiVersion": "v1", "kind": "Event",
            "metadata": {"name": format!("ev-{uid}-{reason}"), "namespace": "shop"},
            "involvedObject": {"uid": uid, "kind": "Pod", "name": "x"},
            "reason": reason, "type": "Warning", "message": "m"}))
    }

    fn target(registry: &Registry, plural: &str, name: &str) -> ObjectRef {
        let kind = registry.lookup(plural).unwrap().clone();
        let namespace = kind.namespaced.then(|| "shop".to_owned());
        ObjectRef { kind, namespace, name: name.into() }
    }

    #[tokio::test]
    async fn gather_a_deployment_collects_its_pods_and_their_events() {
        let mut c = FakeCluster::new();
        c.insert(
            "deployments",
            obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "web", "namespace": "shop", "uid": "d1"},
                "spec": {"selector": {"matchLabels": {"app": "web"}}}})),
        );
        c.insert("pods", pod("web-1", "p1", "web"));
        c.insert("pods", pod("web-2", "p2", "web"));
        c.insert("pods", pod("db-1", "p3", "db"));
        for (uid, reason) in [("d1", "ScalingReplicaSet"), ("p1", "BackOff"), ("p2", "Failed"), ("p3", "Unhealthy")] {
            c.events.push(typed(&event(uid, reason)).unwrap());
        }
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "deploy", "web"), 42).await.unwrap();
        assert_eq!(input.now, 42);
        assert_eq!(input.target.metadata.name.as_deref(), Some("web"));
        let mut pods: Vec<_> = input.pods.iter().filter_map(|p| p.metadata.name.clone()).collect();
        pods.sort();
        assert_eq!(pods, ["web-1", "web-2"], "the other pod is not selected");
        let mut reasons: Vec<_> = input.events.iter().filter_map(|e| e.reason.clone()).collect();
        reasons.sort();
        assert_eq!(reasons, ["BackOff", "Failed", "ScalingReplicaSet"], "the db pod's event is left out");
    }

    /// `o`, controlled by the `kind` with `uid`, with the `app: web` label its selector picks.
    fn controlled_by(mut o: DynamicObject, kind: &str, uid: &str) -> DynamicObject {
        o.metadata.labels = Some([("app".to_owned(), "web".to_owned())].into());
        o.metadata.owner_references = Some(vec![
            serde_json::from_value(json!({"apiVersion": "apps/v1", "kind": kind, "name": "x", "uid": uid,
                "controller": true}))
            .unwrap(),
        ]);
        o
    }

    fn workload(kind: &str, uid: &str) -> DynamicObject {
        obj(json!({"apiVersion": "apps/v1", "kind": kind,
            "metadata": {"name": "web", "namespace": "shop", "uid": uid},
            "spec": {"selector": {"matchLabels": {"app": "web"}}}}))
    }

    #[tokio::test]
    async fn gather_a_deployment_lists_its_own_replicasets_as_its_revisions_once() {
        let mut c = FakeCluster::new();
        c.insert("deployments", workload("Deployment", "d1"));
        // A list's items come without their kind.
        let mut mine =
            controlled_by(named("apps/v1", "ReplicaSet", "web-a", "2026-01-01T00:00:00Z"), "Deployment", "d1");
        mine.types = None;
        c.insert("replicasets", mine);
        c.insert(
            "replicasets",
            controlled_by(named("apps/v1", "ReplicaSet", "web-b", "2026-01-02T00:00:00Z"), "Deployment", "d1"),
        );
        c.insert(
            "replicasets",
            controlled_by(named("apps/v1", "ReplicaSet", "other", "2026-01-01T00:00:00Z"), "Deployment", "zz"),
        );
        // Its own, but not what its selector picks (as no controller would make it): it isn't listed.
        let mut unlabelled =
            controlled_by(named("apps/v1", "ReplicaSet", "web-c", "2026-01-03T00:00:00Z"), "Deployment", "d1");
        unlabelled.metadata.labels = None;
        c.insert("replicasets", unlabelled);
        // Its ReplicaSets' events are not asked for: they are its history, not its findings.
        c.events.push(typed(&event("uid-web-a", "FailedCreate")).unwrap());
        let registry = ExplainKinds::from_registry(&Registry::builtin()).registry();
        let input = gather(&c, &registry, &target(&registry, "deploy", "web"), 0).await.unwrap();
        let mut names: Vec<_> = input.revisions.iter().filter_map(|o| o.metadata.name.clone()).collect();
        names.sort();
        assert_eq!(names, ["web-a", "web-b"], "its own only");
        assert!(input.revisions.iter().all(|o| o.types.as_ref().is_some_and(|t| t.kind == "ReplicaSet")));
        assert!(input.children.is_empty());
        assert!(input.events.is_empty(), "{:?}", input.events);
    }

    #[tokio::test]
    async fn gather_a_statefulset_or_daemonset_lists_its_controller_revisions() {
        for (kind, plural) in [("StatefulSet", "statefulsets"), ("DaemonSet", "daemonsets")] {
            let c = FakeCluster::new();
            c.insert(plural, workload(kind, "s1"));
            c.insert(
                "controllerrevisions",
                controlled_by(named("apps/v1", "ControllerRevision", "web-1", "2026-01-01T00:00:00Z"), kind, "s1"),
            );
            c.insert(
                "controllerrevisions",
                controlled_by(named("apps/v1", "ControllerRevision", "db-1", "2026-01-01T00:00:00Z"), kind, "s2"),
            );
            // The cluster's kinds before discovery: ControllerRevisions are still known.
            let registry = ExplainKinds::from_registry(&Registry::builtin()).registry();
            let input = gather(&c, &registry, &target(&registry, plural, "web"), 0).await.unwrap();
            let names: Vec<_> = input.revisions.iter().filter_map(|o| o.metadata.name.clone()).collect();
            assert_eq!(names, ["web-1"], "{kind}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn revisions_that_fail_or_hang_are_left_out_and_a_hang_is_said_apart() {
        let mut c = FakeCluster::new();
        c.insert("deployments", workload("Deployment", "d1"));
        c.insert(
            "replicasets",
            controlled_by(named("apps/v1", "ReplicaSet", "web-a", "2026-01-01T00:00:00Z"), "Deployment", "d1"),
        );
        let registry = ExplainKinds::from_registry(&Registry::builtin()).registry();
        c.list_failing = vec!["replicasets".into()];
        let input = gather(&c, &registry, &target(&registry, "deploy", "web"), 0).await.unwrap();
        assert!(input.revisions.is_empty() && !input.timed_out);
        c.list_failing = vec![];
        c.list_hanging = vec!["replicasets".into()];
        let input = gather(&c, &registry, &target(&registry, "deploy", "web"), 0).await.unwrap();
        assert!(input.revisions.is_empty() && input.revisions_timed_out);
        assert!(!input.timed_out, "only explain knows whether it would show them");
    }

    #[tokio::test(start_paused = true)]
    async fn a_deep_explain_lists_no_revisions() {
        let mut c = FakeCluster::new();
        c.insert("deployments", workload("Deployment", "d1"));
        c.insert(
            "replicasets",
            controlled_by(named("apps/v1", "ReplicaSet", "web-a", "2026-01-01T00:00:00Z"), "Deployment", "d1"),
        );
        // A list of them would take the whole time limit.
        c.list_hanging = vec!["replicasets".into(), "controllerrevisions".into()];
        let registry = ExplainKinds::from_registry(&Registry::builtin()).registry();
        let start = tokio::time::Instant::now();
        let input = gather_one(&c, &registry, &target(&registry, "deploy", "web"), 0, false).await.unwrap();
        assert!(input.revisions.is_empty() && !input.revisions_timed_out && !input.timed_out);
        assert!(start.elapsed() < OWNED_TIMEOUT, "nothing was listed: {:?}", start.elapsed());
    }

    #[tokio::test(start_paused = true)]
    async fn an_apps_deep_explains_list_no_revisions() {
        let mut c = FakeCluster::new();
        c.insert("applications", application("degraded", json!([managed("Deployment", "web", "Degraded")])));
        c.insert("deployments", deployment_of("web"));
        c.list_hanging = vec!["replicasets".into(), "controllerrevisions".into()];
        let registry = ExplainKinds::from_registry(&Registry::builtin()).registry();
        let start = tokio::time::Instant::now();
        let input = gather(&c, &registry, &app_target("degraded"), 0).await.unwrap();
        assert_eq!(deep_names(&input), ["Deployment/web"]);
        assert!(start.elapsed() < OWNED_TIMEOUT, "nothing was listed: {:?}", start.elapsed());
        assert!(!input.timed_out);
    }

    #[tokio::test]
    async fn gather_reports_a_missing_object() {
        let c = FakeCluster::new();
        let registry = Registry::builtin();
        let err = gather(&c, &registry, &target(&registry, "pods", "gone"), 0).await.err().unwrap();
        assert!(err.contains("not found"), "{err}");
    }

    #[tokio::test]
    async fn gather_a_cronjob_takes_the_newest_owned_jobs_pods() {
        let mut c = FakeCluster::new();
        c.insert(
            "cronjobs",
            obj(json!({"apiVersion": "batch/v1", "kind": "CronJob",
                "metadata": {"name": "nightly", "namespace": "shop", "uid": "c1"}})),
        );
        let job = |name: &str, uid: &str, owner: &str, at: &str| {
            obj(json!({"apiVersion": "batch/v1", "kind": "Job",
                "metadata": {"name": name, "namespace": "shop", "uid": uid, "creationTimestamp": at,
                    "ownerReferences": [{"apiVersion": "batch/v1", "kind": "CronJob", "name": "x", "uid": owner}]},
                "spec": {"selector": {"matchLabels": {"controller-uid": uid}}}}))
        };
        c.insert("jobs", job("nightly-1", "j1", "c1", "2026-01-01T00:00:00Z"));
        c.insert("jobs", job("nightly-2", "j2", "c1", "2026-01-02T00:00:00Z"));
        c.insert("jobs", job("other", "j3", "zzz", "2026-01-03T00:00:00Z"));
        c.insert("pods", pod("nightly-1-a", "pa", "x"));
        let mut newest = pod("nightly-2-a", "pb", "x");
        newest.metadata.labels = Some([("controller-uid".to_owned(), "j2".to_owned())].into());
        c.insert("pods", newest);
        c.events.push(typed(&event("j2", "BackoffLimitExceeded")).unwrap());
        c.events.push(typed(&event("j1", "Old")).unwrap());
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "cj", "nightly"), 0).await.unwrap();
        let jobs: Vec<_> = input.children.iter().filter_map(|j| j.metadata.name.clone()).collect();
        assert_eq!(jobs, ["nightly-2", "nightly-1"], "owned jobs, newest first");
        let pods: Vec<_> = input.pods.iter().filter_map(|p| p.metadata.name.clone()).collect();
        assert_eq!(pods, ["nightly-2-a"]);
        assert!(input.events.iter().any(|e| e.reason.as_deref() == Some("BackoffLimitExceeded")));
    }

    #[tokio::test]
    async fn gather_a_pod_takes_only_its_own_events() {
        let mut c = FakeCluster::new();
        c.insert("pods", pod("web-1", "p1", "web"));
        c.events.push(typed(&event("p1", "BackOff")).unwrap());
        c.events.push(typed(&event("p2", "Other")).unwrap());
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        assert!(input.pods.is_empty());
        assert_eq!(input.events.len(), 1);
    }

    #[tokio::test]
    async fn gather_with_few_uids_asks_the_server_per_uid_not_the_namespace() {
        let mut c = FakeCluster::new();
        c.insert("pods", pod("web-1", "p1", "web"));
        c.events.push(typed(&event("p1", "BackOff")).unwrap());
        // Only in the store, so only a namespace list would find it.
        c.insert("events", event("p1", "ListedOnly"));
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        let reasons: Vec<_> = input.events.iter().filter_map(|e| e.reason.as_deref()).collect();
        assert_eq!(reasons, ["BackOff"]);
    }

    #[tokio::test]
    async fn gather_with_many_uids_lists_the_namespace_and_filters_before_converting() {
        let c = FakeCluster::new();
        c.insert(
            "deployments",
            obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
                "metadata": {"name": "web", "namespace": "shop", "uid": "d1"},
                "spec": {"selector": {"matchLabels": {"app": "web"}}}})),
        );
        for i in 0..12 {
            c.insert("pods", pod(&format!("web-{i}"), &format!("p{i}"), "web"));
        }
        c.insert("events", event("p11", "BackOff"));
        c.insert("events", event("zz", "Other"));
        // Not even an event: converting it would fail, so it must be filtered first.
        c.insert(
            "events",
            obj(json!({"apiVersion": "v1", "kind": "Event", "metadata": {"name": "junk", "namespace": "shop"},
            "involvedObject": {"uid": "zz"}, "count": "not a number"})),
        );
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "deploy", "web"), 0).await.unwrap();
        assert_eq!(input.pods.len(), 12);
        let reasons: Vec<_> = input.events.iter().filter_map(|e| e.reason.as_deref()).collect();
        assert_eq!(reasons, ["BackOff"]);
    }

    #[tokio::test]
    async fn gather_a_node_looks_its_events_up_by_uid() {
        let mut c = FakeCluster::new();
        c.insert("nodes", obj(json!({"apiVersion": "v1", "kind": "Node", "metadata": {"name": "n1", "uid": "n-uid"}})));
        c.events.push(
            serde_json::from_value(
                json!({"metadata": {"name": "e"}, "involvedObject": {"uid": "n-uid"}, "reason": "NodeNotReady"}),
            )
            .unwrap(),
        );
        c.events.push(
            serde_json::from_value(
                json!({"metadata": {"name": "f"}, "involvedObject": {"uid": "zz"}, "reason": "Other"}),
            )
            .unwrap(),
        );
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "no", "n1"), 0).await.unwrap();
        assert!(input.pods.is_empty());
        let reasons: Vec<_> = input.events.iter().filter_map(|e| e.reason.as_deref()).collect();
        assert_eq!(reasons, ["NodeNotReady"]);
    }

    fn claim(name: &str, uid: &str) -> DynamicObject {
        obj(json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
            "metadata": {"name": name, "namespace": "shop", "uid": uid}, "status": {"phase": "Pending"}}))
    }

    #[tokio::test]
    async fn gather_a_pod_fetches_its_claims_and_their_events() {
        let mut c = FakeCluster::new();
        let mut p = pod("web-1", "p1", "web");
        p.data["spec"] = json!({"containers": [], "volumes": [
            {"name": "d", "persistentVolumeClaim": {"claimName": "data"}},
            {"name": "cfg", "configMap": {"name": "cfg"}},
            {"name": "gone", "persistentVolumeClaim": {"claimName": "missing"}},
            {"name": "scratch", "ephemeral": {"volumeClaimTemplate": {"spec": {}}}}]});
        c.insert("pods", p);
        c.insert("persistentvolumeclaims", claim("data", "c1"));
        c.insert("persistentvolumeclaims", claim("web-1-scratch", "c2"));
        c.insert("persistentvolumeclaims", claim("unrelated", "c3"));
        c.events.push(typed(&event("c1", "ProvisioningFailed")).unwrap());
        c.events.push(typed(&event("c3", "ProvisioningFailed")).unwrap());
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        let claims: Vec<_> = input.claims.iter().map(|(c, e)| (c.metadata.name.clone().unwrap(), e.len())).collect();
        assert_eq!(claims, [("data".to_owned(), 1), ("web-1-scratch".to_owned(), 0)], "a missing claim is left out");
        assert!(input.events.is_empty(), "the claims' events are theirs, not the pod's");
    }

    #[tokio::test]
    async fn gather_looks_up_at_most_five_claims() {
        let c = FakeCluster::new();
        let mut p = pod("web-1", "p1", "web");
        let volumes: Vec<_> = (0..7)
            .map(|i| json!({"name": format!("v{i}"), "persistentVolumeClaim": {"claimName": format!("c{i}")}}))
            .collect();
        p.data["spec"] = json!({"containers": [], "volumes": volumes});
        c.insert("pods", p);
        for i in 0..7 {
            c.insert("persistentvolumeclaims", claim(&format!("c{i}"), &format!("u{i}")));
        }
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        assert_eq!(input.claims.len(), MAX_CLAIMS);
    }

    fn deployment_of(name: &str) -> DynamicObject {
        obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": name, "namespace": "shop", "uid": "d1"},
            "spec": {"selector": {"matchLabels": {"app": "web"}}}}))
    }

    #[tokio::test]
    async fn gather_a_workload_lists_the_nodes_once_if_any_pod_cannot_be_scheduled() {
        let c = FakeCluster::new();
        c.insert("deployments", deployment_of("web"));
        c.insert("pods", unscheduled("web-1"));
        let mut second = unscheduled("web-2");
        second.metadata.uid = Some("p2".into());
        c.insert("pods", second);
        c.insert("pods", pod("web-3", "p3", "web"));
        c.insert("nodes", node("n1"));
        c.insert("nodes", node("n2"));
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "deploy", "web"), 0).await.unwrap();
        assert_eq!(node_names(&input), ["n1", "n2"]);
        let c = FakeCluster::new();
        c.insert("deployments", deployment_of("web"));
        c.insert("pods", pod("web-3", "p3", "web"));
        c.insert("nodes", node("n1"));
        let input = gather(&c, &registry, &target(&registry, "deploy", "web"), 0).await.unwrap();
        assert!(input.nodes.is_empty(), "no unscheduled pod, no nodes");
    }

    #[tokio::test]
    async fn gather_a_workload_fetches_the_claims_of_its_unscheduled_pods_deduped_and_capped() {
        let c = FakeCluster::new();
        c.insert("statefulsets", {
            let mut d = deployment_of("db");
            d.types = Some(kube::core::TypeMeta { api_version: "apps/v1".into(), kind: "StatefulSet".into() });
            d
        });
        for i in 0..4 {
            let mut p = unscheduled(&format!("web-{i}"));
            p.metadata.uid = Some(format!("p{i}"));
            // Two claims each: one shared by every pod, one of its own.
            p.data["spec"]["volumes"] = json!([
                {"name": "shared", "persistentVolumeClaim": {"claimName": "shared"}},
                {"name": "d", "persistentVolumeClaim": {"claimName": format!("data-{i}")}}]);
            c.insert("pods", p);
            c.insert("persistentvolumeclaims", claim(&format!("data-{i}"), &format!("c{i}")));
        }
        let mut ok = pod("web-ok", "pok", "web");
        ok.data["spec"] = json!({"containers": [], "volumes": [
            {"name": "d", "persistentVolumeClaim": {"claimName": "scheduled-only"}}]});
        c.insert("pods", ok);
        c.insert("persistentvolumeclaims", claim("shared", "cs"));
        c.insert("persistentvolumeclaims", claim("scheduled-only", "cx"));
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "sts", "db"), 0).await.unwrap();
        let names: Vec<_> = input.claims.iter().map(|(c, _)| c.metadata.name.clone().unwrap()).collect();
        assert_eq!(names, ["shared", "data-0", "data-1", "data-2", "data-3"], "{names:?}");
        assert!(names.len() <= MAX_CLAIMS);
    }

    fn crash_looping(name: &str, uid: &str) -> DynamicObject {
        let mut p = pod(name, uid, "web");
        p.data["status"] = json!({"phase": "Running", "containerStatuses": [{"name": "web", "ready": false,
            "restartCount": 3, "image": "x", "imageID": "",
            "state": {"waiting": {"reason": "CrashLoopBackOff"}},
            "lastState": {"terminated": {"exitCode": 2, "reason": "Error"}}}]});
        p
    }

    #[tokio::test]
    async fn gather_fetches_the_last_words_of_a_crashed_run() {
        let mut c = FakeCluster::new();
        c.insert("pods", crash_looping("web-1", "p1"));
        let long = "x".repeat(300);
        c.log_lines.insert(
            "shop/web-1/web".into(),
            [
                "2026-12-08T20:14:22.000000001Z starting",
                "2026-12-08T20:14:22.1Z ",
                "fatal: config missing",
                "loading config",
                "  ",
                &long,
            ]
            .map(String::from)
            .to_vec(),
        );
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        let cut = format!("{}…", "x".repeat(LINE_CHARS));
        assert_eq!(
            input.previous_tail.get(&("web-1".to_owned(), "web".to_owned())),
            Some(&vec!["fatal: config missing".to_owned(), "loading config".to_owned(), cut])
        );
        let calls = c.log_calls.lock().unwrap().clone();
        assert_eq!(calls.len(), 1);
        assert!(calls[0].previous && !calls[0].follow, "{calls:?}");
        assert_eq!(calls[0].tail_lines, Some(20));
    }

    #[tokio::test]
    async fn gather_leaves_out_last_words_it_cannot_read_and_healthy_pods_ask_for_none() {
        let c = FakeCluster::new();
        c.insert("pods", crash_looping("web-1", "p1"));
        c.log_sessions
            .lock()
            .unwrap()
            .insert("shop/web-1/web".into(), [vec![Err("previous terminated container not found".into())]].into());
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        assert!(input.previous_tail.is_empty());

        let c = FakeCluster::new();
        c.insert("pods", pod("web-2", "p2", "web"));
        gather(&c, &registry, &target(&registry, "po", "web-2"), 0).await.unwrap();
        assert!(c.log_calls.lock().unwrap().is_empty());
    }

    async fn kept(lines: &[&str]) -> Vec<String> {
        let log = futures::stream::iter(lines.iter().map(|l| Ok(l.to_string())).collect::<Vec<_>>()).boxed();
        last_lines(log).await.unwrap()
    }

    #[tokio::test]
    async fn last_lines_start_at_the_error_not_the_stack_trace() {
        let got = kept(&[
            "starting worker",
            r#"level=error msg="connection failed" error="dial tcp 10.96.12.7:5432: connect: connection refused""#,
            "panic: could not initialise database pool after 3 attempts",
            "",
            "goroutine 1 [running]:",
            "main.main()",
            "\t/app/cmd/worker/main.go:42 +0x1c4",
        ])
        .await;
        assert_eq!(
            got,
            [
                r#"level=error msg="connection failed" error="dial tcp 10.96.12.7:5432: connect: connection refused""#,
                "panic: could not initialise database pool after 3 attempts",
                "goroutine 1 [running]:",
            ]
        );
    }

    #[tokio::test]
    async fn last_lines_keep_the_last_three_errors() {
        let got = kept(&["error 1", "error 2", "error 3", "error 4", "error 5", "after"]).await;
        assert_eq!(got, ["error 3", "error 4", "error 5"]);
    }

    #[tokio::test]
    async fn last_lines_let_a_level_decide() {
        let got = kept(&[
            r#"{"level":"info","msg":"fine"}"#,
            r#"{"level":"error","msg":"bad"}"#,
            "level=info msg=\"no error here\"",
            "tail",
        ])
        .await;
        assert_eq!(got, [r#"{"level":"error","msg":"bad"}"#, "level=info msg=\"no error here\"", "tail"]);
        let got = kept(&["level=info msg=\"error handled\"", "b", "c", "d"]).await;
        assert_eq!(got, ["b", "c", "d"]);
    }

    #[tokio::test]
    async fn last_lines_without_errors_are_the_last_three() {
        assert_eq!(kept(&["a", "", "b", "c", "d"]).await, ["b", "c", "d"]);
        assert_eq!(kept(&["", "  "]).await, Vec::<String>::new());
    }

    #[tokio::test(start_paused = true)]
    async fn last_words_that_do_not_come_in_time_are_left_out() {
        let hanging = futures::stream::pending::<Result<String, String>>().boxed();
        assert_eq!(last_lines(hanging).await, None);
        let some = futures::stream::iter([Ok("a".to_owned())]).boxed();
        assert_eq!(last_lines(some).await, Some(vec!["a".to_owned()]));
    }

    #[tokio::test(start_paused = true)]
    async fn claims_that_do_not_come_in_time_are_left_out() {
        let mut c = FakeCluster::new();
        let mut p = pod("web-1", "p1", "web");
        p.data["spec"] =
            json!({"containers": [], "volumes": [{"name": "d", "persistentVolumeClaim": {"claimName": "data"}}]});
        c.insert("pods", p);
        c.insert("persistentvolumeclaims", claim("data", "c1"));
        c.get_hanging = vec!["data".into()];
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        assert!(input.claims.is_empty());
    }

    fn unscheduled(name: &str) -> DynamicObject {
        let mut p = pod(name, "p1", "web");
        p.data["spec"] = json!({"containers": [{"name": "web", "image": "x"}]});
        p.data["status"] = json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False",
            "reason": "Unschedulable", "message": "0/2 nodes are available"}]});
        p
    }

    fn node(name: &str) -> DynamicObject {
        obj(json!({"apiVersion": "v1", "kind": "Node", "metadata": {"name": name, "uid": format!("uid-{name}")},
            "status": {"allocatable": {"cpu": "4", "memory": "8Gi"}}}))
    }

    fn node_names(input: &ExplainInput) -> Vec<String> {
        input.nodes.iter().filter_map(|n| n.metadata.name.clone()).collect()
    }

    #[tokio::test]
    async fn gather_lists_the_nodes_only_for_a_pod_that_cannot_be_scheduled() {
        let c = FakeCluster::new();
        c.insert("pods", unscheduled("web-1"));
        c.insert("pods", pod("web-2", "p2", "web"));
        c.insert("nodes", node("n1"));
        c.insert("nodes", node("n2"));
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        assert_eq!(node_names(&input), ["n1", "n2"]);
        let input = gather(&c, &registry, &target(&registry, "po", "web-2"), 0).await.unwrap();
        assert!(input.nodes.is_empty(), "a scheduled pod needs no nodes");
    }

    #[tokio::test]
    async fn nodes_that_cannot_be_listed_are_left_out() {
        let mut c = FakeCluster::new();
        c.insert("pods", unscheduled("web-1"));
        c.insert("nodes", node("n1"));
        c.list_failing = vec!["nodes".into()];
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        assert!(input.nodes.is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn nodes_that_do_not_come_in_time_are_left_out() {
        let mut c = FakeCluster::new();
        c.insert("pods", unscheduled("web-1"));
        c.insert("nodes", node("n1"));
        c.list_hanging = vec!["nodes".into()];
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &target(&registry, "po", "web-1"), 0).await.unwrap();
        assert!(input.nodes.is_empty());
    }

    fn argo_applications() -> ResourceKind {
        ResourceKind {
            group: "argoproj.io".into(),
            version: "v1alpha1".into(),
            kind: "Application".into(),
            plural: "applications".into(),
            singular: "application".into(),
            short_names: vec![],
            namespaced: true,
            verbs: vec!["get".into(), "list".into(), "watch".into()],
        }
    }

    /// An Application in `argocd` managing `resources`.
    fn application(name: &str, resources: serde_json::Value) -> DynamicObject {
        obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": {"name": name, "namespace": "argocd", "uid": format!("uid-{name}")},
            "spec": {"source": {"repoURL": "https://example.com/r.git", "path": "x", "targetRevision": "HEAD"}},
            "status": {"health": {"status": "Degraded"}, "sync": {"status": "Synced"}, "resources": resources}}))
    }

    fn managed(kind: &str, name: &str, health: &str) -> serde_json::Value {
        let group = if kind == "Pod" || kind == "Service" { "" } else { "apps" };
        json!({"group": group, "version": "v1", "kind": kind, "namespace": "shop", "name": name,
            "status": "Synced", "health": {"status": health}})
    }

    fn app_target(name: &str) -> ObjectRef {
        ObjectRef { kind: argo_applications(), namespace: Some("argocd".into()), name: name.into() }
    }

    fn deep_names(input: &ExplainInput) -> Vec<String> {
        input.deep.iter().map(|(r, _)| format!("{}/{}", r.kind.kind, r.name)).collect()
    }

    #[tokio::test]
    async fn gather_an_application_deep_explains_at_most_three_unhealthy_workloads_and_pods() {
        let c = FakeCluster::new();
        let mut resources = vec![
            managed("Service", "svc", "Degraded"),
            managed("Deployment", "fine", "Healthy"),
            managed("Deployment", "starting", "Progressing"),
            managed("Deployment", "missing", "Missing"),
        ];
        for i in 0..4 {
            resources.push(managed("Deployment", &format!("d{i}"), "Degraded"));
            c.insert("deployments", deployment_of(&format!("d{i}")));
        }
        resources.insert(0, managed("Pod", "p", "Degraded"));
        c.insert("pods", pod("p", "p1", "solo"));
        c.insert("applications", application("web", json!(resources)));
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &app_target("web"), 0).await.unwrap();
        assert_eq!(deep_names(&input), ["Pod/p", "Deployment/d0", "Deployment/d1"]);
        assert!(!input.timed_out);
    }

    #[tokio::test]
    async fn gather_a_degraded_app_follows_its_deployment_down_to_the_pod() {
        let c = FakeCluster::new();
        c.insert("applications", application("degraded", json!([managed("Deployment", "web", "Degraded")])));
        c.insert("deployments", deployment_of("web"));
        let mut p = pod("web-1", "p1", "web");
        p.data["spec"] = json!({"containers": [{"name": "web", "image": "nginx:nope"}]});
        p.data["status"] = json!({"phase": "Pending", "containerStatuses": [{"name": "web", "ready": false,
            "restartCount": 0, "image": "nginx:nope", "imageID": "",
            "state": {"waiting": {"reason": "ImagePullBackOff", "message": "Back-off pulling image"}}}]});
        c.insert("pods", p);
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &app_target("degraded"), 0).await.unwrap();
        assert_eq!(deep_names(&input), ["Deployment/web"]);
        let titles: Vec<&str> = input.deep[0].1.iter().map(|f| f.title.as_str()).collect();
        assert_eq!(titles[0], "web-1: web: image can't be pulled", "{titles:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn gather_a_healthy_app_fetches_nothing_more() {
        let mut c = FakeCluster::new();
        c.insert("applications", application("ok", json!([managed("Deployment", "web", "Healthy")])));
        c.insert("deployments", deployment_of("web"));
        // Asked for, it would never come.
        c.get_hanging = vec!["web".into()];
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &app_target("ok"), 0).await.unwrap();
        assert!(input.deep.is_empty() && input.children.is_empty() && !input.timed_out);
    }

    #[tokio::test(start_paused = true)]
    async fn a_deep_explain_that_does_not_come_in_time_is_left_out_and_said() {
        let mut c = FakeCluster::new();
        let resources = json!([managed("Deployment", "slow", "Degraded"), managed("Deployment", "web", "Degraded")]);
        c.insert("applications", application("web", resources));
        c.insert("deployments", deployment_of("slow"));
        c.insert("deployments", deployment_of("web"));
        c.get_hanging = vec!["slow".into()];
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &app_target("web"), 0).await.unwrap();
        assert_eq!(deep_names(&input), ["Deployment/web"]);
        assert!(input.timed_out);
    }

    #[tokio::test(start_paused = true)]
    async fn gather_an_app_of_apps_lists_its_child_apps_once() {
        let mut c = FakeCluster::new();
        let child = |name: &str| {
            json!({"group": "argoproj.io", "version": "v1alpha1", "kind": "Application", "namespace": "argocd",
                "name": name, "status": "Synced"})
        };
        c.insert("applications", application("root", json!([child("a"), child("b")])));
        c.insert("applications", application("a", json!([])));
        c.insert("applications", application("b", json!([])));
        c.insert("applications", application("unrelated", json!([])));
        let registry = Registry::builtin();
        let input = gather(&c, &registry, &app_target("root"), 0).await.unwrap();
        let mut names: Vec<_> = input.children.iter().filter_map(|a| a.metadata.name.clone()).collect();
        names.sort();
        assert_eq!(names, ["a", "b"]);
        assert!(input.deep.is_empty(), "child apps are not deep-explained");
        assert!(!input.timed_out);

        c.list_hanging = vec!["applications".into()];
        let input = gather(&c, &registry, &app_target("root"), 0).await.unwrap();
        assert!(input.children.is_empty() && input.timed_out);
    }

    fn argo_kind(kind: &str, plural: &str) -> ResourceKind {
        ResourceKind { kind: kind.into(), plural: plural.into(), singular: kind.to_lowercase(), ..argo_applications() }
    }

    /// The builtin kinds, and Argo's Rollouts and AnalysisRuns.
    fn with_rollouts() -> Registry {
        let mut all = Registry::builtin().kinds().to_vec();
        all.extend([argo_kind("Rollout", "rollouts"), argo_kind("AnalysisRun", "analysisruns")]);
        Registry::new(all)
    }

    fn owned_by(mut o: DynamicObject, uid: &str) -> DynamicObject {
        o.metadata.owner_references = Some(vec![
            serde_json::from_value(json!({"apiVersion": "argoproj.io/v1alpha1",
            "kind": "Rollout", "name": "x", "uid": uid}))
            .unwrap(),
        ]);
        o
    }

    fn named(api_version: &str, kind: &str, name: &str, at: &str) -> DynamicObject {
        obj(json!({"apiVersion": api_version, "kind": kind,
            "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}"), "creationTimestamp": at}}))
    }

    fn rollout_target(name: &str) -> ObjectRef {
        ObjectRef { kind: argo_kind("Rollout", "rollouts"), namespace: Some("shop".into()), name: name.into() }
    }

    #[tokio::test]
    async fn gather_a_rollout_collects_its_pods_replicasets_and_latest_three_analysis_runs() {
        let c = FakeCluster::new();
        c.insert(
            "rollouts",
            obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
                "metadata": {"name": "web", "namespace": "shop", "uid": "r1"},
                "spec": {"selector": {"matchLabels": {"app": "web"}}}})),
        );
        c.insert("pods", pod("web-1", "p1", "web"));
        c.insert("pods", pod("db-1", "p2", "db"));
        // A list's items come without their kind.
        let mut web_a = owned_by(named("apps/v1", "ReplicaSet", "web-a", "2026-01-01T00:00:00Z"), "r1");
        web_a.types = None;
        c.insert("replicasets", web_a);
        c.insert("replicasets", owned_by(named("apps/v1", "ReplicaSet", "other", "2026-01-01T00:00:00Z"), "zzz"));
        for (i, day) in ["01", "02", "03", "04"].into_iter().enumerate() {
            let at = format!("2026-01-{day}T00:00:00Z");
            c.insert(
                "analysisruns",
                owned_by(named("argoproj.io/v1alpha1", "AnalysisRun", &format!("run-{i}"), &at), "r1"),
            );
        }
        c.insert(
            "analysisruns",
            owned_by(named("argoproj.io/v1alpha1", "AnalysisRun", "not-ours", "2026-02-01T00:00:00Z"), "zzz"),
        );
        let registry = ExplainKinds::from_registry(&with_rollouts()).registry();
        let input = gather(&c, &registry, &rollout_target("web"), 0).await.unwrap();
        let pods: Vec<_> = input.pods.iter().filter_map(|p| p.metadata.name.clone()).collect();
        assert_eq!(pods, ["web-1"]);
        let children: Vec<_> = input.children.iter().filter_map(|o| o.metadata.name.clone()).collect();
        assert_eq!(children, ["web-a", "run-3", "run-2", "run-1"], "its own, the newest three runs");
        let kinds: Vec<_> = input.children.iter().map(|o| o.types.as_ref().map(|t| t.kind.as_str())).collect();
        assert_eq!(kinds, [Some("ReplicaSet"), Some("AnalysisRun"), Some("AnalysisRun"), Some("AnalysisRun")]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_rollouts_replicasets_or_runs_that_fail_or_hang_are_left_out() {
        let mut c = FakeCluster::new();
        c.insert(
            "rollouts",
            obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
                "metadata": {"name": "web", "namespace": "shop", "uid": "r1"},
                "spec": {"selector": {"matchLabels": {"app": "web"}}}})),
        );
        c.insert("replicasets", owned_by(named("apps/v1", "ReplicaSet", "web-a", "2026-01-01T00:00:00Z"), "r1"));
        let registry = with_rollouts();
        // An error is just left out.
        c.list_failing = vec!["analysisruns".into(), "replicasets".into()];
        let input = gather(&c, &registry, &rollout_target("web"), 0).await.unwrap();
        assert!(input.children.is_empty() && !input.timed_out);
        // One that doesn't come in time is said.
        c.list_failing = vec!["analysisruns".into()];
        c.list_hanging = vec!["replicasets".into()];
        let input = gather(&c, &registry, &rollout_target("web"), 0).await.unwrap();
        assert!(input.children.is_empty() && input.timed_out);
    }

    /// A Rollout `web` (current revision `abc`) whose AnalysisRun's job metric failed in job `job-1`.
    fn rollout_with_failed_job(c: &FakeCluster, spec: serde_json::Value) {
        c.insert(
            "rollouts",
            obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
                "metadata": {"name": "web", "namespace": "shop", "uid": "r1"},
                "spec": spec,
                "status": {"currentPodHash": "abc", "phase": "Degraded", "abort": true}})),
        );
        let mut run = owned_by(named("argoproj.io/v1alpha1", "AnalysisRun", "run", "2026-01-01T00:00:00Z"), "r1");
        run.metadata.labels = Some([("rollouts-pod-template-hash".to_owned(), "abc".to_owned())].into());
        run.data["status"] = json!({"phase": "Failed", "metricResults": [{"name": "check", "phase": "Failed",
            "measurements": [{"phase": "Failed",
                "metadata": {"job-name": "job-1", "job-namespace": "shop"}}]}]});
        c.insert("analysisruns", run);
    }

    fn job_pod(name: &str, job: &str) -> DynamicObject {
        obj(json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}"), "labels": {"job-name": job}},
            "spec": {"restartPolicy": "Never", "containers": [{"name": "fail", "image": "busybox"}]},
            "status": {"phase": "Failed", "containerStatuses": [{"name": "fail", "ready": false, "restartCount": 0,
                "image": "busybox", "imageID": "",
                "state": {"terminated": {"exitCode": 1, "reason": "Error"}}}]}}))
    }

    #[tokio::test]
    async fn gather_a_rollout_fetches_its_failed_analysis_jobs_pod_and_last_output() {
        let mut c = FakeCluster::new();
        rollout_with_failed_job(&c, json!({"selector": {"matchLabels": {"app": "web"}}}));
        c.insert("pods", job_pod("job-1-x", "job-1"));
        c.insert("pods", job_pod("job-2-x", "job-2"));
        c.log_lines.insert("shop/job-1-x/fail".into(), vec!["check failed".into()]);
        let registry = ExplainKinds::from_registry(&with_rollouts()).registry();
        let input = gather(&c, &registry, &rollout_target("web"), 0).await.unwrap();
        let pods: Vec<_> = input
            .children
            .iter()
            .filter(|o| o.types.as_ref().is_some_and(|t| t.kind == "Pod"))
            .filter_map(|o| o.metadata.name.clone())
            .collect();
        assert_eq!(pods, ["job-1-x"], "only the failed job's");
        assert!(input.pods.is_empty(), "not one of the Rollout's own pods");
        assert_eq!(
            input.previous_tail.get(&("job-1-x".to_owned(), "fail".to_owned())),
            Some(&vec!["check failed".to_owned()])
        );
        assert!(!input.timed_out);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_jobs_pods_that_do_not_come_in_time_are_left_out_and_said() {
        let mut c = FakeCluster::new();
        // No selector: the Rollout's own pods aren't listed (a hang there would fail the report).
        rollout_with_failed_job(&c, json!({}));
        c.insert("pods", job_pod("job-1-x", "job-1"));
        c.list_hanging = vec!["pods".into()];
        let registry = with_rollouts();
        let input = gather(&c, &registry, &rollout_target("web"), 0).await.unwrap();
        assert!(input.children.iter().all(|o| o.types.as_ref().is_none_or(|t| t.kind != "Pod")));
        assert!(input.timed_out);
    }

    #[tokio::test]
    async fn gather_a_rollout_without_a_spec_selector_uses_its_status_selector() {
        let c = FakeCluster::new();
        c.insert(
            "rollouts",
            obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
                "metadata": {"name": "web", "namespace": "shop", "uid": "r1"},
                "spec": {"workloadRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": "web"}},
                "status": {"selector": "app=web"}})),
        );
        c.insert("pods", pod("web-1", "p1", "web"));
        c.insert("pods", pod("db-1", "p2", "db"));
        let registry = with_rollouts();
        let input = gather(&c, &registry, &rollout_target("web"), 0).await.unwrap();
        let pods: Vec<_> = input.pods.iter().filter_map(|p| p.metadata.name.clone()).collect();
        assert_eq!(pods, ["web-1"]);
    }

    /// An app managing the Rollout `shop/web`, with that health.
    fn app_with_rollout(health: &str) -> DynamicObject {
        application(
            "canary",
            json!([{"group": "argoproj.io", "version": "v1alpha1", "kind": "Rollout", "namespace": "shop",
                "name": "web", "status": "OutOfSync", "health": {"status": health}}]),
        )
    }

    fn paused_rollout() -> DynamicObject {
        obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
            "metadata": {"name": "web", "namespace": "shop", "uid": "r1"},
            "spec": {"strategy": {"canary": {"steps": [{"setWeight": 20}, {"pause": {}}]}}},
            "status": {"phase": "Paused", "currentStepIndex": 1,
                "pauseConditions": [{"reason": "CanaryPauseStep", "startTime": "2026-01-01T00:00:00Z"}]}}))
    }

    #[tokio::test(start_paused = true)]
    async fn gather_an_app_reads_its_paused_rollout() {
        let mut c = FakeCluster::new();
        c.insert("applications", app_with_rollout("Suspended"));
        c.insert("rollouts", paused_rollout());
        let registry = with_rollouts();
        let input = gather(&c, &registry, &app_target("canary"), 0).await.unwrap();
        let names: Vec<_> = input.rollouts.iter().filter_map(|r| r.metadata.name.clone()).collect();
        assert_eq!(names, ["web"]);
        assert!(input.deep.is_empty() && !input.timed_out);
        // One that can't be read is left out; one that doesn't come in time, said.
        c.get_gone = vec!["web".into()];
        let input = gather(&c, &registry, &app_target("canary"), 0).await.unwrap();
        assert!(input.rollouts.is_empty() && !input.timed_out);
        c.get_gone = vec![];
        c.get_hanging = vec!["web".into()];
        let input = gather(&c, &registry, &app_target("canary"), 0).await.unwrap();
        assert!(input.rollouts.is_empty() && input.timed_out);
    }

    #[tokio::test(start_paused = true)]
    async fn gather_a_healthy_apps_rollout_is_not_read() {
        let mut c = FakeCluster::new();
        // Synced too: no drift to look at either.
        let mut app = app_with_rollout("Healthy");
        app.data["status"]["resources"][0]["status"] = json!("Synced");
        c.insert("applications", app);
        c.insert("rollouts", paused_rollout());
        // Asked for, it would never come.
        c.get_hanging = vec!["web".into()];
        let input = gather(&c, &with_rollouts(), &app_target("canary"), 0).await.unwrap();
        assert!(input.rollouts.is_empty() && !input.timed_out);
    }

    #[test]
    fn explain_kinds_carry_the_workloads_a_deep_explain_fetches() {
        let kinds = ExplainKinds::from_registry(&Registry::builtin());
        let registry = kinds.registry();
        for (group, kind) in [("apps", "Deployment"), ("apps", "StatefulSet"), ("apps", "DaemonSet")] {
            assert!(registry.lookup_kind(group, kind).is_some(), "{kind}");
        }
        assert!(registry.lookup_kind("argoproj.io", "Rollout").is_none(), "not served, not carried");
        let mut all = Registry::builtin().kinds().to_vec();
        all.push(ResourceKind { kind: "Rollout".into(), plural: "rollouts".into(), ..argo_applications() });
        let registry = ExplainKinds::from_registry(&Registry::new(all)).registry();
        assert!(registry.lookup_kind("argoproj.io", "Rollout").is_some());
        // What a Rollout's explain fetches besides its pods.
        let registry = ExplainKinds::from_registry(&with_rollouts()).registry();
        assert!(registry.lookup_kind("argoproj.io", "AnalysisRun").is_some());
        assert!(registry.lookup_kind("apps", "ReplicaSet").is_some());
    }

    #[test]
    fn explain_kinds_carry_nodes() {
        let kinds = ExplainKinds::from_registry(&Registry::builtin());
        assert!(kinds.registry().lookup("nodes").is_some());
    }

    #[tokio::test]
    async fn fake_list_filters_by_namespace_and_equality_labels() {
        let c = FakeCluster::new();
        c.insert("pods", pod("a", "1", "web"));
        let mut other_ns = pod("b", "2", "web");
        other_ns.metadata.namespace = Some("other".into());
        c.insert("pods", other_ns);
        let registry = Registry::builtin();
        let pods = registry.lookup("pods").unwrap();
        assert_eq!(c.list(pods, Some("shop"), Some("app=web"), None).await.unwrap().len(), 1);
        assert_eq!(c.list(pods, None, Some("app=web"), None).await.unwrap().len(), 2);
        assert_eq!(c.list(pods, None, Some("app=db"), None).await.unwrap().len(), 0);
        assert_eq!(c.list(pods, None, Some("app=web,tier=x"), None).await.unwrap().len(), 0);
    }
    // ---- drift ---------------------------------------------------------------

    /// `kind`/`name` in `shop`, live as `live` with `applied` as its last-applied record.
    fn applied_object(
        api: &str,
        kind: &str,
        name: &str,
        applied: serde_json::Value,
        live: serde_json::Value,
    ) -> DynamicObject {
        let mut record = json!({"apiVersion": api, "kind": kind, "metadata": {"name": name, "namespace": "shop"}});
        let mut o = json!({"apiVersion": api, "kind": kind, "metadata": {"name": name, "namespace": "shop",
            "annotations": {"kubectl.kubernetes.io/last-applied-configuration": ""}}});
        for (k, v) in applied.as_object().unwrap() {
            record[k] = v.clone();
        }
        for (k, v) in live.as_object().unwrap() {
            o[k] = v.clone();
        }
        o["metadata"]["annotations"]["kubectl.kubernetes.io/last-applied-configuration"] = json!(record.to_string());
        obj(o)
    }

    fn out_of_sync(kind: &str, name: &str) -> serde_json::Value {
        let mut r = managed(kind, name, "Healthy");
        r["status"] = json!("OutOfSync");
        if kind == "Secret" {
            r["group"] = json!("");
        }
        r
    }

    #[tokio::test(start_paused = true)]
    async fn an_apps_drift_is_looked_at_for_five_out_of_sync_resources_each_within_two_seconds() {
        let mut c = FakeCluster::new();
        let names = ["d0", "d1", "d2", "d3", "d4", "d5", "d6"];
        let resources: Vec<_> = names.iter().map(|n| out_of_sync("Deployment", n)).collect();
        c.insert("applications", application("drifted", json!(resources)));
        c.insert(
            "deployments",
            applied_object(
                "apps/v1",
                "Deployment",
                "d0",
                json!({"spec": {"replicas": 1}}),
                json!({"spec": {"replicas": 3}}),
            ),
        );
        // No record of what was applied.
        c.insert(
            "deployments",
            obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "d3", "namespace": "shop"}, "spec": {"replicas": 1}})),
        );
        c.get_hanging = vec!["d1".into()];
        let registry = ExplainKinds::from_registry(&Registry::builtin()).registry();
        let start = tokio::time::Instant::now();
        let input = gather(&c, &registry, &app_target("drifted"), 0).await.unwrap();
        assert!(start.elapsed() <= DRIFT_TIMEOUT + Duration::from_millis(100), "{:?}", start.elapsed());
        assert!(input.timed_out, "d1 didn't come in time");
        let got: Vec<(&str, Option<String>)> =
            input.drift.iter().map(|(r, d)| (r.name.as_str(), crate::model::drift::summary(d))).collect();
        assert_eq!(
            got,
            [
                ("d0", Some("d0: 1 field changed outside git (replicas)".to_owned())),
                ("d2", None),
                ("d3", Some("d3: no record of what Argo CD applied".to_owned())),
                ("d4", None),
            ],
            "at most five, d1 left out; d2 and d4 don't exist"
        );
    }

    #[tokio::test]
    async fn an_apps_drift_is_not_looked_for_on_another_cluster_or_without_out_of_sync_resources() {
        let c = FakeCluster::new();
        let mut remote = application("remote", json!([out_of_sync("Deployment", "web")]));
        remote.data["spec"]["destination"] = json!({"server": "https://prod.example.com:6443"});
        c.insert("applications", remote);
        c.insert("applications", application("fine", json!([managed("Deployment", "web", "Healthy")])));
        let registry = ExplainKinds::from_registry(&Registry::builtin()).registry();
        for name in ["remote", "fine"] {
            let input = gather(&c, &registry, &app_target(name), 0).await.unwrap();
            assert!(input.drift.is_empty(), "{name}");
        }
    }

    fn secret_app_cluster() -> FakeCluster {
        let c = FakeCluster::new();
        c.insert("applications", application("creds", json!([out_of_sync("Secret", "db")])));
        let b64 = |s: &str| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, s);
        c.insert(
            "secrets",
            applied_object(
                "v1",
                "Secret",
                "db",
                json!({"data": {"password": b64("hunter2")}, "type": "Opaque"}),
                json!({"data": {"password": b64("swordfish")}, "type": "Opaque"}),
            ),
        );
        c
    }

    fn secret_ref(name: &str) -> ObjectRef {
        let kind = Registry::builtin().lookup("secrets").unwrap().clone();
        ObjectRef { kind, namespace: Some("shop".into()), name: name.into() }
    }

    #[tokio::test]
    async fn the_drift_view_of_a_secret_names_its_paths_never_a_value() {
        let c = secret_app_cluster();
        let text = drift_view(&c, &app_target("creds"), &secret_ref("db"), 0).await.unwrap();
        assert_eq!(
            text,
            "data.password changed\n\nOnly fields Argo CD set are compared; fields added by hand aren't shown."
        );
        // Nor in explain.
        let registry = ExplainKinds::from_registry(&Registry::builtin()).registry();
        let input = gather(&c, &registry, &app_target("creds"), 0).await.unwrap();
        let found = explain(&input);
        let all = format!("{found:?}");
        assert!(all.contains("db: 1 field changed outside git (password)"), "{all}");
        let b64 = |s: &str| base64::Engine::encode(&base64::engine::general_purpose::STANDARD, s);
        for secret in ["hunter2", "swordfish", &b64("hunter2"), &b64("swordfish")] {
            assert!(!text.contains(secret) && !all.contains(secret), "{secret}");
        }
    }

    #[tokio::test]
    async fn the_drift_view_is_only_of_the_apps_own_resources_in_this_cluster() {
        let c = secret_app_cluster();
        let err = drift_view(&c, &app_target("creds"), &secret_ref("other"), 0).await.unwrap_err();
        assert_eq!(err, "Secret/other isn't one of creds's resources");
        let mut remote = application("creds", json!([out_of_sync("Secret", "db")]));
        remote.data["spec"]["destination"] = json!({"name": "prod"});
        c.replace("applications", remote);
        let err = drift_view(&c, &app_target("creds"), &secret_ref("db"), 0).await.unwrap_err();
        assert_eq!(err, "Secret/db is in cluster prod, not this one");
        // Gone live: Argo CD will create it.
        let c = secret_app_cluster();
        c.insert("applications", application("gone", json!([out_of_sync("Secret", "nope")])));
        let text = drift_view(&c, &app_target("gone"), &secret_ref("nope"), 0).await.unwrap();
        assert_eq!(text, "Secret/nope doesn't exist live: Argo CD will create it.");
    }

    #[test]
    fn the_live_object_is_fetched_at_the_version_argo_cd_applied() {
        let registry = Registry::builtin();
        let deployments = registry.lookup("deployments").unwrap();
        assert_eq!(at_version(deployments, "v1beta1").api_version(), "apps/v1beta1");
        assert_eq!(at_version(deployments, "").api_version(), "apps/v1", "none given: the served one");
    }

    /// The builtin kinds and Argo CD's Applications.
    fn with_applications() -> Registry {
        let mut kinds = Registry::builtin().kinds().to_vec();
        kinds.push(argo_applications());
        Registry::new(kinds)
    }

    /// Deployment `shop/web` tracked as Argo CD app (or Helm release) `instance`.
    fn tracked_web(instance: &str) -> DynamicObject {
        obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop", "uid": "d1",
                "labels": {"app.kubernetes.io/instance": instance}},
            "spec": {"selector": {"matchLabels": {"app": "web"}}}}))
    }

    fn self_healing(ns: &str, name: &str, resources: serde_json::Value) -> DynamicObject {
        let mut app = application(name, resources);
        app.metadata.namespace = Some(ns.into());
        app.data["spec"]["syncPolicy"] = json!({"automated": {"selfHeal": true}});
        app
    }

    #[tokio::test]
    async fn gather_an_object_an_argo_app_lists_says_which_app_manages_it() {
        let c = FakeCluster::new();
        c.insert("deployments", tracked_web("guestbook"));
        c.insert("applications", self_healing("argocd", "guestbook", json!([managed("Deployment", "web", "Healthy")])));
        let registry = with_applications();
        let input = gather(&c, &registry, &target(&registry, "deployments", "web"), 0).await.unwrap();
        let m = input.managed.expect("managed");
        assert_eq!((m.app.namespace.as_deref(), m.app.name.as_str(), m.self_heal), (Some("argocd"), "guestbook", true));
        assert!(!input.timed_out);
    }

    /// Review focus 1 and 2.
    #[tokio::test]
    async fn gather_a_helm_release_or_an_app_that_does_not_list_it_says_nothing() {
        let c = FakeCluster::new();
        c.insert("deployments", tracked_web("podinfo"));
        // Same name, another namespace, listing something else.
        c.insert("applications", self_healing("team", "podinfo", json!([managed("Deployment", "other", "Healthy")])));
        let registry = with_applications();
        let input = gather(&c, &registry, &target(&registry, "deployments", "web"), 0).await.unwrap();
        assert_eq!(input.managed, None);
        assert!(!input.timed_out);
    }

    #[tokio::test]
    async fn the_lookup_finds_the_app_that_lists_the_object_among_apps_of_that_name() {
        let c = FakeCluster::new();
        c.insert("applications", self_healing("argocd", "guestbook", json!([])));
        c.insert("applications", self_healing("team", "guestbook", json!([managed("Deployment", "web", "Healthy")])));
        c.insert("applications", self_healing("team", "other", json!([managed("Deployment", "web", "Healthy")])));
        let registry = with_applications();
        let web = target(&registry, "deployments", "web");
        let m = lookup_managed(&c, &argo_applications(), "guestbook", &web).await.expect("managed");
        assert_eq!((m.app.namespace.as_deref(), m.app.name.as_str()), (Some("team"), "guestbook"));
        assert_eq!(lookup_managed(&c, &argo_applications(), "nope", &web).await, None);
    }

    /// Review focus 3.
    #[tokio::test(start_paused = true)]
    async fn gather_without_argo_cd_or_leave_to_list_apps_says_nothing_and_asks_nothing() {
        let mut c = FakeCluster::new();
        c.insert("deployments", tracked_web("guestbook"));
        c.insert("applications", self_healing("argocd", "guestbook", json!([managed("Deployment", "web", "Healthy")])));
        // Not served: never asked (it would never answer).
        c.list_hanging = vec!["applications".into()];
        let builtin = Registry::builtin();
        let input = gather(&c, &builtin, &target(&builtin, "deployments", "web"), 0).await.unwrap();
        assert!(input.managed.is_none() && !input.timed_out);
        // Forbidden: nothing said.
        c.list_hanging.clear();
        c.list_failing = vec!["applications".into()];
        let registry = with_applications();
        let input = gather(&c, &registry, &target(&registry, "deployments", "web"), 0).await.unwrap();
        assert!(input.managed.is_none() && !input.timed_out);
    }

    #[tokio::test(start_paused = true)]
    async fn gather_asks_nothing_of_an_untracked_object_or_a_pod() {
        let mut c = FakeCluster::new();
        c.insert("deployments", deployment_of("web"));
        let mut p = pod("web-1", "p1", "web");
        p.metadata.labels.get_or_insert_default().insert("app.kubernetes.io/instance".into(), "guestbook".into());
        c.insert("pods", p);
        c.list_hanging = vec!["applications".into()];
        let registry = with_applications();
        let input = gather(&c, &registry, &target(&registry, "deployments", "web"), 0).await.unwrap();
        assert!(input.managed.is_none() && !input.timed_out);
        let input = gather(&c, &registry, &target(&registry, "pods", "web-1"), 0).await.unwrap();
        assert!(input.managed.is_none() && !input.timed_out);
    }

    #[tokio::test(start_paused = true)]
    async fn an_app_lookup_that_does_not_come_in_time_is_left_out_and_said() {
        let mut c = FakeCluster::new();
        c.insert("deployments", tracked_web("guestbook"));
        c.list_hanging = vec!["applications".into()];
        let registry = with_applications();
        let input = gather(&c, &registry, &target(&registry, "deployments", "web"), 0).await.unwrap();
        assert!(input.managed.is_none() && input.timed_out);
    }
}
