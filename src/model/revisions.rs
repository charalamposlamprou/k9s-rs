//! A workload's revisions, from the objects that hold them: a Rollout's or
//! Deployment's ReplicaSets, a StatefulSet's or DaemonSet's
//! ControllerRevisions. Nothing here talks to the cluster.

use kube::core::DynamicObject;
use serde_json::Value;

use crate::model::age;
use crate::model::argo::{rollout_aborted, rollout_rs_hash};
use crate::model::columns::{ColKind, ColumnSet};
use crate::model::row::{Row, RowRef};

/// A ReplicaSet's revision, as a Deployment's controller writes it.
const DEPLOYMENT_REVISION: &str = "deployment.kubernetes.io/revision";
/// A ReplicaSet's revision, as Argo Rollouts writes it.
const ROLLOUT_REVISION: &str = "rollout.argoproj.io/revision";

/// A kind whose revisions [`workload_revisions`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkloadKind {
    Rollout,
    Deployment,
    StatefulSet,
    DaemonSet,
}

impl WorkloadKind {
    /// The workload kind a resource is, by its group and plural.
    pub fn of(group: &str, plural: &str) -> Option<Self> {
        match (group, plural) {
            ("argoproj.io", "rollouts") => Some(Self::Rollout),
            ("apps", "deployments") => Some(Self::Deployment),
            ("apps", "statefulsets") => Some(Self::StatefulSet),
            ("apps", "daemonsets") => Some(Self::DaemonSet),
            _ => None,
        }
    }

    /// The plural of the `apps` kind that holds its revisions.
    pub fn owned_plural(&self) -> &'static str {
        match self {
            Self::Rollout | Self::Deployment => "replicasets",
            Self::StatefulSet | Self::DaemonSet => "controllerrevisions",
        }
    }

    /// The kind that holds its revisions.
    fn held_kind(self) -> &'static str {
        match self {
            Self::Rollout | Self::Deployment => "ReplicaSet",
            Self::StatefulSet | Self::DaemonSet => "ControllerRevision",
        }
    }

    /// Its revisions are ReplicaSets, with pods of their own.
    fn has_pods(self) -> bool {
        matches!(self, Self::Rollout | Self::Deployment)
    }
}

/// One revision of a workload.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    pub revision: i64,
    /// The holding object's creation time, Unix seconds. After a rollback
    /// the reused ReplicaSet keeps its own, older than newer revisions'.
    pub created: Option<i64>,
    /// The pod template's container images, in order (no init containers);
    /// empty when they can't be read.
    pub images: Vec<String>,
    /// A ReplicaSet's (ready, replicas); none for a ControllerRevision.
    pub pods: Option<(i64, i64)>,
    /// `stable`, `canary`, `active`, `preview`, `aborted`, `current` or `old`.
    pub state: &'static str,
    /// The one running as the workload: its stable, active or current revision.
    pub current: bool,
}

/// `workload`'s revisions, newest first, from the `owned` objects (its
/// ReplicaSets or ControllerRevisions; others' are left out by owner uid).
/// A ReplicaSet without a revision annotation is skipped.
pub fn workload_revisions(kind: WorkloadKind, workload: &DynamicObject, owned: &[DynamicObject]) -> Vec<Revision> {
    let mut out: Vec<Revision> = with_states(kind, workload, owned.iter())
        .into_iter()
        .map(|(revision, o, state)| Revision {
            revision,
            created: o.metadata.creation_timestamp.as_ref().map(|t| t.0.as_second()),
            images: images(kind, o),
            pods: kind.has_pods().then(|| pods(o)),
            state,
            current: matches!(state, "stable" | "active" | "current"),
        })
        .collect();
    // A StatefulSet whose status names neither of its revisions: its newest is current.
    if kind == WorkloadKind::StatefulSet
        && !out.iter().any(|r| r.current)
        && let Some(r) = out.first_mut()
    {
        (r.state, r.current) = ("current", true);
    }
    out
}

/// The state (as [`Revision::state`]) of each of `workload`'s ReplicaSets
/// among `owned`, by name: the same rules as its history. A ReplicaSet
/// without a revision annotation has none.
pub fn replicaset_roles<'a>(
    kind: WorkloadKind,
    workload: &DynamicObject,
    owned: impl IntoIterator<Item = &'a DynamicObject>,
) -> Vec<(String, &'static str)> {
    with_states(kind, workload, owned.into_iter())
        .into_iter()
        .filter_map(|(_, o, state)| Some((o.metadata.name.clone()?, state)))
        .collect()
}

/// `workload`'s revisions among `owned`, newest first, each with its state.
fn with_states<'a>(
    kind: WorkloadKind,
    workload: &DynamicObject,
    owned: impl Iterator<Item = &'a DynamicObject>,
) -> Vec<(i64, &'a DynamicObject, &'static str)> {
    let Some(uid) = workload.metadata.uid.as_deref() else { return Vec::new() };
    // A list's items may come without their kind; a Rollout's AnalysisRuns carry its revision too.
    let held = kind.held_kind();
    let mine = |o: &&DynamicObject| {
        o.types.as_ref().is_none_or(|t| t.kind == held)
            && o.metadata.owner_references.iter().flatten().any(|r| r.uid == uid)
    };
    let mut found: Vec<(i64, &DynamicObject)> =
        owned.filter(mine).filter_map(|o| Some((revision_of(kind, o)?, o))).collect();
    found.sort_by(|(a, x), (b, y)| b.cmp(a).then(y.metadata.creation_timestamp.cmp(&x.metadata.creation_timestamp)));
    let highest = found.first().map(|(r, _)| *r);
    found.into_iter().map(|(revision, o)| (revision, o, state(kind, workload, o, revision, highest))).collect()
}

fn revision_of(kind: WorkloadKind, o: &DynamicObject) -> Option<i64> {
    let annotation = |key: &str| o.metadata.annotations.as_ref()?.get(key)?.trim().parse().ok();
    match kind {
        WorkloadKind::Deployment => annotation(DEPLOYMENT_REVISION),
        WorkloadKind::Rollout => annotation(ROLLOUT_REVISION),
        WorkloadKind::StatefulSet | WorkloadKind::DaemonSet => o.data.get("revision")?.as_i64(),
    }
}

/// A ReplicaSet's pod template's images; a ControllerRevision's, from the
/// template its `data` holds (a JSON object, or text of one).
fn images(kind: WorkloadKind, o: &DynamicObject) -> Vec<String> {
    let parsed;
    let template = if kind.has_pods() {
        o.data.get("spec")
    } else {
        match o.data.get("data") {
            Some(Value::String(text)) => {
                parsed = serde_json::from_str::<Value>(text).ok();
                parsed.as_ref().and_then(|d| d.get("spec"))
            }
            data => data.and_then(|d| d.get("spec")),
        }
    };
    let containers = template.and_then(|s| s.pointer("/template/spec/containers")).and_then(Value::as_array);
    containers.into_iter().flatten().filter_map(|c| c.get("image")?.as_str().map(str::to_owned)).collect()
}

/// A ReplicaSet's ready pods and pods.
fn pods(rs: &DynamicObject) -> (i64, i64) {
    let int = |p: &str| rs.data.pointer(p).and_then(Value::as_i64).unwrap_or(0);
    (int("/status/readyReplicas"), int("/status/replicas"))
}

fn state(
    kind: WorkloadKind,
    workload: &DynamicObject,
    o: &DynamicObject,
    revision: i64,
    highest: Option<i64>,
) -> &'static str {
    let current = match kind {
        WorkloadKind::Rollout => return rollout_state(workload, rollout_rs_hash(o)),
        WorkloadKind::Deployment => match revision_of(WorkloadKind::Deployment, workload) {
            Some(r) => r == revision,
            None => Some(revision) == highest,
        },
        WorkloadKind::StatefulSet => {
            let status = |key: &str| workload.data.pointer(&format!("/status/{key}")).and_then(Value::as_str);
            let name = o.metadata.name.as_deref();
            name.is_some() && (name == status("updateRevision") || name == status("currentRevision"))
        }
        WorkloadKind::DaemonSet => Some(revision) == highest,
    };
    if current { "current" } else { "old" }
}

/// A Rollout's ReplicaSet with pod template hash `hash`: canary `stable`
/// (`status.stableRS`) or `canary` (`status.currentPodHash`); blue-green
/// `active` (`status.blueGreen.activeSelector`) or `preview` (its
/// `previewSelector`, or the new one); the new one of an aborted update
/// `aborted`; else `old`.
fn rollout_state(ro: &DynamicObject, hash: Option<&str>) -> &'static str {
    let text = |p: &str| ro.data.pointer(p).and_then(Value::as_str).filter(|s| !s.is_empty());
    let Some(hash) = hash.filter(|h| !h.is_empty()) else { return "old" };
    let blue_green = ro.data.pointer("/spec/strategy/blueGreen").is_some();
    let stable = match blue_green {
        true => text("/status/blueGreen/activeSelector").or_else(|| text("/status/stableRS")),
        false => text("/status/stableRS"),
    };
    let new = Some(hash) == text("/status/currentPodHash")
        || (blue_green && Some(hash) == text("/status/blueGreen/previewSelector"));
    if Some(hash) == stable {
        if blue_green { "active" } else { "stable" }
    } else if !new {
        "old"
    } else if rollout_aborted(ro) {
        "aborted"
    } else if blue_green {
        "preview"
    } else {
        "canary"
    }
}

/// The columns of a `kind`'s history: REVISION, CREATED, IMAGES, PODS (for
/// ReplicaSets), STATE.
pub fn revision_columns(kind: WorkloadKind) -> ColumnSet {
    let pods = kind.has_pods().then_some(("PODS", ColKind::Text));
    let spec: Vec<(&str, ColKind)> =
        [("REVISION", ColKind::Number), ("CREATED", ColKind::Age), ("IMAGES", ColKind::Text)]
            .into_iter()
            .chain(pods)
            .chain([("STATE", ColKind::Text)])
            .collect();
    ColumnSet::fixed_kinds(&spec)
}

/// `nginx:1.27.3`, `nginx:1.27.3 +1` with more, `-` for none.
fn images_cell(images: &[String]) -> String {
    match images {
        [] => "-".to_owned(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} +{}", rest.len()),
    }
}

/// `revisions` as rows, cells as [`revision_columns`]; the key and name are
/// the revision, CREATED is Unix seconds, `current` gets the `●` lead, and
/// the row keeps every image for `c`.
pub fn revision_rows(kind: WorkloadKind, revisions: &[Revision]) -> Vec<RowRef> {
    revisions
        .iter()
        .map(|r| {
            let mut cells = vec![
                r.revision.to_string(),
                r.created.map(|t| t.to_string()).unwrap_or_default(),
                images_cell(&r.images),
            ];
            if kind.has_pods() {
                let (ready, replicas) = r.pods.unwrap_or_default();
                cells.push(format!("{ready}/{replicas}"));
            }
            cells.push(r.state.to_owned());
            RowRef::new(Row {
                key: r.revision.to_string(),
                name: r.revision.to_string(),
                cells: cells.into(),
                created: r.created,
                current: r.current,
                images: r.images.clone().into(),
                ..Row::default()
            })
        })
        .collect()
}

/// `revision 5 (nginx:1.27.3)`; without images, `revision 5`.
fn revision_text(r: &Revision) -> String {
    match r.images.is_empty() {
        true => format!("revision {}", r.revision),
        false => format!("revision {} ({})", r.revision, images_cell(&r.images)),
    }
}

/// `last change: revision 5 (nginx:1.27.3), 12m ago; before: revision 4
/// (nginx:1.27.2)`, from `revisions` newest first. A newest one older than
/// the one before it was rolled back to: `rolled back`, not its age. One
/// revision: no `before`; none: no line.
pub fn last_change_line(revisions: &[Revision], now: i64) -> Option<String> {
    let last = revisions.first()?;
    let before = revisions.get(1);
    let mut line = format!("last change: {}", revision_text(last));
    match (last.created, before.and_then(|b| b.created)) {
        (Some(at), Some(earlier)) if at < earlier => line.push_str(", rolled back"),
        (Some(at), _) => line.push_str(&format!(", {} ago", age::format(at, now, &mut age::AgeBuf::default()))),
        (None, _) => {}
    }
    if let Some(before) = before {
        line.push_str(&format!("; before: {}", revision_text(before)));
    }
    Some(line)
}

#[cfg(test)]
mod tests;
