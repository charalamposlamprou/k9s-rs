//! Explain for Argo CD Applications: what the Application says about itself
//! (conditions, the latest operation, its resources' sync and health), and
//! for its broken workloads what their own explain found. All of it from the
//! Application object; when Argo CD gives no message, only what is known.

use std::collections::HashMap;

use k8s_openapi::api::core::v1::Pod;
use kube::core::DynamicObject;
use serde_json::Value;

use super::{Evidence, Finding, Group, Severity, finding, object_evidence};
use crate::model::age;
use crate::model::argo::history::last_deploy_line;
use crate::model::argo::managed::{Managed, explain_line};
use crate::model::argo::{
    RolloutSummary, app_summary, is_inconclusive_pause, remote_cluster, rollout_aborted, rollout_pause_conditions,
    rollout_paused_by_hand, rollout_rs_hash, rollout_summary,
};
use crate::model::drift::{DriftReport, ManagedRef, summary};
use crate::model::registry::{ObjectRef, Registry};

/// Deep explains per Application explain, at most.
pub const MAX_DEEP: usize = 3;
/// The kinds a deep explain goes into: their own explain knows them.
pub const DEEP_KINDS: [&str; 5] = ["Deployment", "StatefulSet", "DaemonSet", "Rollout", "Pod"];
/// An operation running longer than this is stuck, or waiting on something (seconds).
const RUNNING_TOO_LONG: i64 = 300;
/// OutOfSync resources listed, before `… and N more`.
const MAX_OUT_OF_SYNC: usize = 10;
/// OutOfSync resources whose drift an Application's explain looks at, at most.
pub const MAX_DRIFT: usize = 5;

/// How the note on an app on another cluster starts.
pub const IN_CLUSTER: &str = "resources are in cluster ";
/// How the note on an object an Argo CD app manages starts.
pub const MANAGED_BY: &str = "managed by Argo CD app ";

/// The note on an object `m` manages: it doesn't count, and enter opens
/// the app's resources.
pub fn managed_finding(m: &Managed) -> Finding {
    let evidence = Evidence::Object {
        kind: m.app.kind.plural.clone(),
        namespace: m.app.namespace.clone(),
        name: m.app.name.clone(),
        uid: None,
    };
    let found = finding(Severity::Info, explain_line(m), "", evidence).in_group(Group::Healthy);
    Finding { note: true, ..found }
}

/// The detail of an app that is not fine with no finding saying why.
pub const NO_MESSAGE: &str = "Argo CD gives no message";

/// How [`Evidence::Object`] names a resource's kind: by its plural, from the
/// deep explain's target or the built-in kinds; a kind neither knows, by its
/// lowercase name (the registry knows that too, as the singular).
fn plural(group: &str, kind: &str, deep: Option<&ObjectRef>) -> String {
    match deep {
        Some(o) => o.kind.plural.clone(),
        None => Registry::builtin().lookup_kind(group, kind).map_or_else(|| kind.to_lowercase(), |k| k.plural.clone()),
    }
}

/// One of `status.resources`.
struct Resource<'a> {
    group: &'a str,
    kind: &'a str,
    namespace: &'a str,
    name: &'a str,
    /// `status`: Synced, OutOfSync.
    sync: &'a str,
    /// `health.status`; empty for a kind Argo CD has no health check for.
    health: &'a str,
    health_message: &'a str,
}

impl Resource<'_> {
    fn label(&self) -> String {
        label(self.kind, self.namespace, self.name)
    }

    fn is_app(&self) -> bool {
        self.group == "argoproj.io" && self.kind == "Application"
    }

    /// A Rollout Argo CD says is Suspended (paused) or Progressing: where it
    /// is in its update is read from it.
    fn is_rollout_under_way(&self) -> bool {
        self.group == "argoproj.io" && self.kind == "Rollout" && matches!(self.health, "Suspended" | "Progressing")
    }

    /// Its health is a problem: not Healthy, Progressing or Suspended.
    fn unhealthy(&self) -> bool {
        !matches!(self.health, "" | "Healthy" | "Progressing" | "Suspended")
    }
}

/// `Deployment shop/web`, `Namespace shop`.
fn label(kind: &str, namespace: &str, name: &str) -> String {
    match namespace {
        "" => format!("{kind} {name}"),
        ns => format!("{kind} {ns}/{name}"),
    }
}

fn resources(app: &DynamicObject) -> Vec<Resource<'_>> {
    let list = app.data.pointer("/status/resources").and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .map(|r| {
            let text = |ptr: &str| r.pointer(ptr).and_then(Value::as_str).unwrap_or_default();
            Resource {
                group: text("/group"),
                kind: text("/kind"),
                namespace: text("/namespace"),
                name: text("/name"),
                sync: text("/status"),
                health: text("/health/status"),
                health_message: text("/health/message"),
            }
        })
        .collect()
}

/// The resources of `app` worth a deep explain, worst first: unhealthy
/// ones of [`DEEP_KINDS`] that exist (a Missing one has nothing to explain),
/// as `(group, kind, namespace, name)`; the caller takes [`MAX_DEEP`].
/// None for an app on another cluster: they aren't in this one.
pub fn deep_candidates(app: &DynamicObject) -> Vec<(String, String, String, String)> {
    if remote_cluster(app).is_some() {
        return Vec::new();
    }
    let mut found: Vec<Resource> = resources(app)
        .into_iter()
        .filter(|r| r.unhealthy() && r.health != "Missing" && DEEP_KINDS.contains(&r.kind))
        .collect();
    found.sort_by_key(|r| r.health != "Degraded");
    found.into_iter().map(|r| (r.group.into(), r.kind.into(), r.namespace.into(), r.name.into())).collect()
}

/// The Rollouts of `app` Argo CD says are Suspended (paused) or
/// Progressing, as `(namespace, name)`: where each is in its update is read
/// from it. None for an app on another cluster; the caller takes [`MAX_DEEP`].
pub fn rollout_candidates(app: &DynamicObject) -> Vec<(String, String)> {
    if remote_cluster(app).is_some() {
        return Vec::new();
    }
    resources(app)
        .into_iter()
        .filter(Resource::is_rollout_under_way)
        .map(|r| (r.namespace.into(), r.name.into()))
        .collect()
}

/// The line of an app's OutOfSync finding when Argo CD won't undo drift.
const NO_SELF_HEAL: &str = "auto-sync is on without self-heal: changes made outside git stay until the next git change";

/// ` at step 1/8 (20%)` or ` (blueGreen)`, after `paused`.
fn paused_place(s: &RolloutSummary) -> String {
    match (s.strategy, s.step, s.weight) {
        ("Canary", Some((index, total)), Some(w)) => format!(" at step {index}/{total} ({w}%)"),
        ("Canary", Some((index, total)), None) => format!(" at step {index}/{total}"),
        ("Canary", None, Some(w)) => format!(" at {w}%"),
        ("BlueGreen", _, _) => " (blueGreen)".to_owned(),
        _ => String::new(),
    }
}

/// An app's Rollout `r`, read as `ro`: paused (a warning: it waits for a
/// promote, resumes by itself after a timed pause step, or waits on an
/// inconclusive analysis), else where its
/// update is (a note).
fn rollout_place_finding(r: &Resource, ro: &DynamicObject, now: i64) -> Finding {
    let s = rollout_summary(ro);
    let evidence = object_evidence("rollouts", ro);
    let by_hand = rollout_paused_by_hand(ro);
    let conditions = rollout_pause_conditions(ro);
    if by_hand || !conditions.is_empty() {
        let at_step = conditions.iter().all(|c| c["reason"].as_str() == Some("CanaryPauseStep"));
        let timed = s.step.filter(|_| !by_hand && at_step).and_then(|(index, _)| pause_duration(ro, index));
        let inconclusive = conditions.iter().any(|c| is_inconclusive_pause(c));
        let until = match timed {
            Some(dur) => format!("resumes by itself after {dur}"),
            None if inconclusive => "analysis inconclusive".to_owned(),
            None => "until promoted".to_owned(),
        };
        let since = conditions
            .iter()
            .filter_map(|c| c["startTime"].as_str()?.parse::<k8s_openapi::jiff::Timestamp>().ok())
            .map(|t| t.as_second())
            .min();
        let mut buf = age::AgeBuf::default();
        let detail = since.map(|t| format!("paused {} ago", age::format(t, now, &mut buf))).unwrap_or_default();
        let title = format!("{} paused{}, {until}", r.label(), paused_place(&s));
        return finding(Severity::Warn, title, detail, evidence);
    }
    let place = match (s.strategy, s.step, s.weight) {
        ("Canary", Some((index, total)), Some(w)) => format!("at canary step {index}/{total} ({w}%)"),
        ("Canary", Some((index, total)), None) => format!("at canary step {index}/{total}"),
        ("Canary", None, Some(w)) => format!("at canary weight {w}%"),
        ("BlueGreen", _, _) => "progressing (blueGreen)".to_owned(),
        _ => "progressing".to_owned(),
    };
    Finding { note: true, ..finding(Severity::Info, format!("{} {place}", r.label()), "", evidence) }
}

/// The duration of a canary's pause step `index`, when it has one (`30m`; a bare number is seconds).
fn pause_duration(ro: &DynamicObject, index: u32) -> Option<String> {
    let steps = ro.data.pointer("/spec/strategy/canary/steps").and_then(Value::as_array);
    let step = steps.and_then(|s| s.get(index as usize));
    step.and_then(|s| s.pointer("/pause/duration")).and_then(|v| match v {
        Value::String(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => Some(format!("{s}s")),
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(format!("{n}s")),
        _ => None,
    })
}

/// The OutOfSync resources of `app` whose drift is worth a look, in its
/// order, at most [`MAX_DRIFT`]: not one that doesn't exist (Missing) or that
/// Argo CD would prune, which the OutOfSync list already explains. None for
/// an app on another cluster: they aren't in this one.
pub fn drift_candidates(app: &DynamicObject) -> Vec<ManagedRef> {
    if remote_cluster(app).is_some() {
        return Vec::new();
    }
    let list = app.data.pointer("/status/resources").and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter(|r| r.pointer("/health/status").and_then(Value::as_str) != Some("Missing"))
        .map(ManagedRef::from_status)
        .filter(|r| r.out_of_sync && !r.requires_pruning)
        .take(MAX_DRIFT)
        .collect()
}

/// A note per resource in `drift` that changed outside git (or has no record
/// to tell), pointing at it so `D` opens its drift.
fn drift_notes(drift: &[(ManagedRef, DriftReport)]) -> impl Iterator<Item = Finding> + '_ {
    drift.iter().filter_map(|(r, report)| {
        let evidence = Evidence::Object {
            kind: plural(&r.group, &r.kind, None),
            namespace: Some(r.namespace.clone()).filter(|n| !n.is_empty()),
            name: r.name.clone(),
            uid: None,
        };
        let found = finding(Severity::Info, summary(report)?, "", evidence);
        Some(Finding { note: true, ..found })
    })
}

/// The namespaces and names of the child Applications `app` manages (an app of apps).
pub fn child_apps(app: &DynamicObject) -> Vec<(String, String)> {
    resources(app).into_iter().filter(Resource::is_app).map(|r| (r.namespace.into(), r.name.into())).collect()
}

/// What is wrong with an Application, from its own status: error
/// conditions, a failed or long-running latest operation, OutOfSync and
/// unhealthy resources (with the top finding of their `deep` explain), and
/// where its paused or progressing `rollouts` are in their update, and under
/// the OutOfSync finding a note per resource in `drift` that changed outside
/// git. With none of that, an info line saying when it last synced, in the
/// Healthy group. An app on another cluster says so in a note, whatever else
/// is found.
pub fn app_findings(
    app: &DynamicObject,
    deep: &[(ObjectRef, Vec<Finding>)],
    rollouts: &[DynamicObject],
    drift: &[(ManagedRef, DriftReport)],
    now: i64,
) -> Vec<Finding> {
    let mut out = own_findings(app, deep, rollouts, drift, now);
    if let Some(cluster) = remote_cluster(app) {
        let title = format!("{IN_CLUSTER}{cluster}, so they aren't explained here");
        out.push(finding(Severity::Info, title, "", Evidence::None).in_group(Group::Healthy));
    }
    out
}

fn own_findings(
    app: &DynamicObject,
    deep: &[(ObjectRef, Vec<Finding>)],
    rollouts: &[DynamicObject],
    drift: &[(ManagedRef, DriftReport)],
    now: i64,
) -> Vec<Finding> {
    let d = &app.data;
    let summary = app_summary(app);
    let this = object_evidence("applications", app);
    let mut out = Vec::new();

    let op = d.pointer("/status/operationState");
    let text = |key: &str| op.and_then(|o| o[key].as_str()).unwrap_or_default();
    let failed_with =
        Some(text("message").trim()).filter(|m| matches!(text("phase"), "Failed" | "Error") && !m.is_empty());

    // Conditions are the app's, whatever source they come from: all of them.
    for c in d.pointer("/status/conditions").and_then(Value::as_array).into_iter().flatten() {
        let Some(kind) = c["type"].as_str().filter(|t| t.ends_with("Error")) else { continue };
        let message = c["message"].as_str().unwrap_or_default().trim();
        // A SyncError quoting the failed operation: `last sync failed` says it, with the resources.
        if kind == "SyncError" && failed_with.is_some_and(|m| message.contains(m)) {
            continue;
        }
        out.push(finding(Severity::Error, kind, message, this.clone()));
    }

    match text("phase") {
        "Failed" | "Error" => {
            let mut lines = vec![text("message").trim().to_owned()];
            let results = op.and_then(|o| o.pointer("/syncResult/resources")).and_then(Value::as_array);
            for r in results.into_iter().flatten() {
                let failed = matches!(r["status"].as_str(), Some("SyncFailed"))
                    || matches!(r["hookPhase"].as_str(), Some("Failed" | "Error"));
                if !failed {
                    continue;
                }
                let s = |k: &str| r[k].as_str().unwrap_or_default();
                let what = label(s("kind"), s("namespace"), s("name"));
                lines.push(match s("message").trim() {
                    "" => what,
                    m => format!("{what}: {m}"),
                });
            }
            lines.retain(|l| !l.is_empty());
            out.push(finding(Severity::Error, "last sync failed", lines.join("\n"), this.clone()));
        }
        phase @ ("Running" | "Terminating") => {
            let started = text("startedAt").parse::<k8s_openapi::jiff::Timestamp>().ok().map(|t| t.as_second());
            if let Some(started) = started.filter(|s| now - s > RUNNING_TOO_LONG) {
                let mut buf = age::AgeBuf::default();
                let title = format!("sync running for {}", age::format(started, now, &mut buf));
                let message = text("message").trim();
                let detail = if message.is_empty() { phase.to_owned() } else { format!("{phase}: {message}") };
                out.push(finding(Severity::Warn, title, detail, this.clone()));
            }
        }
        _ => {}
    }

    let all = resources(app);
    let out_of_sync: Vec<&Resource> = all.iter().filter(|r| r.sync == "OutOfSync").collect();
    let app_out_of_sync = d.pointer("/status/sync/status").and_then(Value::as_str) == Some("OutOfSync");
    if !out_of_sync.is_empty() || app_out_of_sync {
        let title = match out_of_sync.len() {
            0 => "OutOfSync".to_owned(),
            1 => "1 resource OutOfSync".to_owned(),
            n => format!("{n} resources OutOfSync"),
        };
        let mut lines: Vec<String> = out_of_sync.iter().take(MAX_OUT_OF_SYNC).map(|r| r.label()).collect();
        if out_of_sync.len() > MAX_OUT_OF_SYNC {
            lines.push(format!("… and {} more", out_of_sync.len() - MAX_OUT_OF_SYNC));
        }
        // Then nothing will bring it back by itself.
        match summary.auto_sync {
            "off" => lines.push("auto-sync is off".into()),
            // Argo CD syncs only when git changes: drift made by hand stays. Not
            // while a sync runs, or after one failed: that is what keeps it OutOfSync.
            "on" | "on+prune" if !matches!(text("phase"), "Running" | "Terminating" | "Failed" | "Error") => {
                lines.push(NO_SELF_HEAL.into())
            }
            _ => {}
        }
        out.push(finding(Severity::Warn, title, lines.join("\n"), this.clone()));
        out.extend(drift_notes(drift));
    }

    for r in all.iter().filter(|r| r.unhealthy() && !r.is_app()) {
        let severity = if r.health == "Degraded" { Severity::Error } else { Severity::Warn };
        let mut lines: Vec<String> =
            Some(r.health_message.trim()).filter(|m| !m.is_empty()).map(Into::into).into_iter().collect();
        let explained = deep.iter().find(|(o, _)| {
            o.kind.group == r.group
                && o.kind.kind == r.kind
                && o.name == r.name
                && o.namespace.as_deref().unwrap_or_default() == r.namespace
        });
        // What the object's own explain found first, indented under it.
        let top = explained.and_then(|(_, found)| found.iter().find(|f| f.counts()));
        if let Some(top) = top {
            lines.push(format!("  {}", top.title));
            lines.extend(top.detail.lines().map(str::trim_end).filter(|l| !l.is_empty()).map(|l| format!("    {l}")));
        }
        // The failing pod or container, when the deep explain found it; else the resource.
        let evidence = match top {
            Some(top) => top.evidence.clone(),
            None => Evidence::Object {
                kind: plural(r.group, r.kind, explained.map(|(o, _)| o)),
                namespace: Some(r.namespace.to_owned()).filter(|n| !n.is_empty()),
                name: r.name.to_owned(),
                uid: None,
            },
        };
        out.push(finding(severity, format!("{} {}", r.label(), r.health), lines.join("\n"), evidence));
    }

    // Where its paused or progressing Rollouts are; a broken one is above, with its own explain.
    let progress: Vec<Finding> = if remote_cluster(app).is_some() {
        Vec::new()
    } else {
        all.iter()
            .filter(|r| r.is_rollout_under_way())
            .filter_map(|r| {
                let ro = rollouts.iter().find(|o| {
                    o.metadata.name.as_deref() == Some(r.name)
                        && o.metadata.namespace.as_deref().unwrap_or_default() == r.namespace
                })?;
                Some(rollout_place_finding(r, ro, now))
            })
            .collect()
    };
    out.extend(progress);

    // Nothing wrong (a progressing Rollout is a note): what is known, or when it last synced.
    if !out.iter().any(Finding::counts) {
        let notes = std::mem::take(&mut out);
        let fine =
            matches!(summary.health.as_str(), "Healthy" | "Progressing" | "Suspended") && summary.sync != "Unknown";
        if !fine {
            // Not fine, and Argo CD says nothing about why: what is known, and no guess.
            let severity = if summary.health == "Degraded" { Severity::Error } else { Severity::Warn };
            let title = format!("Application is {} and {}", summary.sync, summary.health);
            out.push(finding(severity, title, NO_MESSAGE, this));
        } else if let Some((phase, at)) = summary.last_op {
            let mut buf = age::AgeBuf::default();
            let mut title = format!("last sync {phase} {} ago", age::format(at, now, &mut buf));
            if !summary.revision.is_empty() {
                title.push_str(&format!(" at {}", summary.revision));
            }
            let notes = notes.into_iter().map(|f| f.in_group(Group::Rollout));
            return std::iter::once(finding(Severity::Info, title, "", this).in_group(Group::Healthy))
                .chain(notes)
                .collect();
        }
        out.extend(notes);
    }
    out.into_iter().map(|f| f.in_group(Group::Rollout)).collect()
}

/// The app's last deploy and the revision before it, a note that doesn't
/// count: for an app that is not fine, to see what changed. None without history.
pub fn last_deploy(app: &DynamicObject, now: i64) -> Option<Finding> {
    let title = last_deploy_line(app, now)?;
    let found = finding(Severity::Info, title, "", object_evidence("applications", app)).in_group(Group::Rollout);
    Some(Finding { note: true, ..found })
}

/// An app of apps' child Applications that are Degraded, OutOfSync or in
/// error, by name, from the fetched `children`; one not fetched, from what
/// its resource entry says. Never deeper: each child has its own explain.
pub fn child_findings(app: &DynamicObject, children: &[DynamicObject]) -> Vec<Finding> {
    let mut out = Vec::new();
    for r in resources(app).into_iter().filter(Resource::is_app) {
        let child = children.iter().find(|c| {
            c.metadata.name.as_deref() == Some(r.name)
                && c.metadata.namespace.as_deref().unwrap_or_default() == r.namespace
        });
        let (sync, health, message, severity) = match child {
            Some(c) => {
                let s = app_summary(c);
                let error = s.health_kind == crate::model::row::Health::Error;
                if !error && s.sync != "OutOfSync" {
                    continue;
                }
                let severity = if error { Severity::Error } else { Severity::Warn };
                (s.sync, Some(s.health), s.message, severity)
            }
            None => {
                let degraded = r.health == "Degraded";
                if !degraded && r.sync != "OutOfSync" {
                    continue;
                }
                let health = Some(r.health.to_owned()).filter(|h| !h.is_empty());
                let severity = if degraded { Severity::Error } else { Severity::Warn };
                (r.sync.to_owned(), health, r.health_message.to_owned(), severity)
            }
        };
        let state = match health {
            Some(h) => format!("{sync} and {h}"),
            None => sync,
        };
        let evidence = Evidence::Object {
            kind: "applications".into(),
            namespace: Some(r.namespace.to_owned()).filter(|n| !n.is_empty()),
            name: r.name.to_owned(),
            uid: child.and_then(|c| c.metadata.uid.clone()),
        };
        let title = format!("child app {} is {state}", r.name);
        out.push(finding(severity, title, message, evidence).in_group(Group::Rollout));
    }
    out
}

/// `is Synced and Healthy (revision 8088f4c)`, after `Application/<name>`.
pub fn headline(app: &DynamicObject) -> String {
    let s = app_summary(app);
    match s.revision.is_empty() {
        true => format!("{} and {}", s.sync, s.health),
        false => format!("{} and {} (revision {})", s.sync, s.health, s.revision),
    }
}

// --- Argo Rollouts ---------------------------------------------------------

/// What is wrong with an Argo Rollout, from its own status and what it owns:
/// aborted (with why), a failed AnalysisRun of its current revision (which
/// metric, and its last measurement), paused (by a step or by hand),
/// Degraded with no other reason, and unavailable replicas. The paused and
/// aborted ones list its canary and stable ReplicaSets. Its pods' findings
/// are added by [`explain`](super::explain), as for a Deployment.
pub fn rollout_findings(
    ro: &DynamicObject,
    analysis: &[DynamicObject],
    replicasets: &[DynamicObject],
    job_pods: &[Pod],
    tails: &HashMap<(String, String), Vec<String>>,
    now: i64,
) -> Vec<Finding> {
    let d = &ro.data;
    let summary = rollout_summary(ro);
    let this = object_evidence("rollouts", ro);
    let text = |ptr: &str| d.pointer(ptr).and_then(Value::as_str).unwrap_or_default();
    let sets = replicaset_lines(ro, summary.strategy, replicasets);
    let with_sets = |first: Vec<String>| {
        first.into_iter().chain(sets.iter().cloned()).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
    };
    let mut out = Vec::new();

    if rollout_aborted(ro) {
        let detail = with_sets(vec![text("/status/message").trim().to_owned()]);
        out.push(finding(Severity::Error, "update aborted", detail, this.clone()));
    }

    let current: Vec<&DynamicObject> = current_runs(ro, analysis).collect();
    for run in &current {
        out.extend(analysis_findings(run, job_pods, tails));
    }

    let mut buf = age::AgeBuf::default();
    if rollout_paused_by_hand(ro) {
        out.push(finding(Severity::Warn, "paused by user", with_sets(vec![]), this.clone()));
    }
    for c in rollout_pause_conditions(ro) {
        let since = c["startTime"].as_str().and_then(|t| t.parse::<k8s_openapi::jiff::Timestamp>().ok());
        let since = since.map(|t| format!("paused {} ago", age::format(t.as_second(), now, &mut buf)));
        let mut evidence = this.clone();
        let mut more = Vec::new();
        let (title, until) = match c["reason"].as_str().unwrap_or_default() {
            "CanaryPauseStep" => {
                let (index, total) = summary.step.unwrap_or_default();
                match pause_duration(ro, index) {
                    Some(dur) => (format!("paused at step {index}/{total} (pause step, {dur})"), None),
                    // A pause step without a duration waits for a promote.
                    None => (format!("paused at step {index}/{total} (pause step)"), Some("until promoted")),
                }
            }
            "BlueGreenPause" => ("paused before promotion".to_owned(), Some("until promoted")),
            "InconclusiveAnalysisRun" | "AnalysisRunInconclusive" => {
                // Which metric couldn't decide, and what it measured.
                for run in current.iter().filter(|r| phase_of(r) == "Inconclusive") {
                    if evidence == this {
                        evidence = object_evidence("analysisruns", run);
                    }
                    let name = run.metadata.name.as_deref().unwrap_or("?");
                    for m in metrics(run).filter(|m| m["phase"].as_str() == Some("Inconclusive")) {
                        let mut line = format!("analysis {name}: metric {} Inconclusive", str_of(m, "name"));
                        if let Some(said) = last_said(m) {
                            line.push_str(&format!(" ({said})"));
                        }
                        more.push(line);
                    }
                }
                ("paused: analysis inconclusive".to_owned(), None)
            }
            "" => ("paused".to_owned(), None),
            reason => (format!("paused ({reason})"), None),
        };
        let first = match (since, until) {
            (Some(s), Some(u)) => format!("{s}, {u}"),
            (Some(s), None) => s,
            (None, u) => u.unwrap_or_default().to_owned(),
        };
        let lines = std::iter::once(first).chain(more).collect();
        out.push(finding(Severity::Warn, title, with_sets(lines), evidence));
    }

    // Degraded, with nothing above saying why: its message.
    if summary.phase == "Degraded" && out.iter().all(|f| f.severity != Severity::Error) {
        out.push(finding(Severity::Error, "Degraded", with_sets(vec![summary.message.clone()]), this.clone()));
    }
    let unavailable = (summary.desired - summary.available).max(0);
    out.extend(super::unavailable(unavailable as i32, summary.desired as i32, &this));
    out.into_iter().map(|f| f.in_group(Group::Rollout)).collect()
}

/// Failed jobs whose pods' last output a Rollout's explain fetches, at most.
pub const MAX_FAILED_JOBS: usize = 2;

/// The runs of `ro`'s current revision, by their pod template hash label:
/// an older one's failure is history.
fn current_runs<'a>(ro: &DynamicObject, analysis: &'a [DynamicObject]) -> impl Iterator<Item = &'a DynamicObject> {
    let current = ro.data.pointer("/status/currentPodHash").and_then(Value::as_str).unwrap_or_default().to_owned();
    analysis.iter().filter(move |r| {
        let hash = r.metadata.labels.as_ref().and_then(|l| l.get("rollouts-pod-template-hash"));
        current.is_empty() || hash.is_none_or(|h| *h == current)
    })
}

fn phase_of(run: &DynamicObject) -> &str {
    run.data.pointer("/status/phase").and_then(Value::as_str).unwrap_or_default()
}

fn metrics(run: &DynamicObject) -> impl Iterator<Item = &Value> {
    run.data.pointer("/status/metricResults").and_then(Value::as_array).into_iter().flatten()
}

fn str_of(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or_default().trim().to_owned()
}

fn last_measurement(metric: &Value) -> &Value {
    metric["measurements"].as_array().and_then(|ms| ms.last()).unwrap_or(&Value::Null)
}

/// A metric's last measurement's message, else its value.
fn last_said(metric: &Value) -> Option<String> {
    let last = last_measurement(metric);
    [str_of(last, "message"), str_of(last, "value")].into_iter().find(|t| !t.is_empty())
}

fn is_failed(v: &Value) -> bool {
    matches!(v["phase"].as_str(), Some("Failed" | "Error"))
}

/// The jobs (namespace, name) whose failed measurement ended a failed run
/// of `ro`'s current revision, at most [`MAX_FAILED_JOBS`]: their pods'
/// last output says why.
pub fn failed_jobs(ro: &DynamicObject, analysis: &[DynamicObject]) -> Vec<(String, String)> {
    let failed_runs = current_runs(ro, analysis).filter(|r| matches!(phase_of(r), "Failed" | "Error"));
    failed_runs
        .flat_map(|run| {
            let ns = run.metadata.namespace.clone().unwrap_or_default();
            metrics(run).filter(|m| is_failed(m)).filter_map(move |m| {
                let meta = &last_measurement(m)["metadata"];
                let job = meta["job-name"].as_str().filter(|j| !j.is_empty())?;
                let job_ns = meta["job-namespace"].as_str().filter(|n| !n.is_empty()).unwrap_or(&ns);
                Some((job_ns.to_owned(), job.to_owned()))
            })
        })
        .take(MAX_FAILED_JOBS)
        .collect()
}

/// A failed (or errored) AnalysisRun: one Error per failed metric, naming
/// it, its phase and its last measurement's message or value, and for a
/// job metric the job and its pod's last output (from `job_pods` and
/// `tails`); one for the run when no metric says. Its evidence is the run.
fn analysis_findings(
    run: &DynamicObject,
    job_pods: &[Pod],
    tails: &HashMap<(String, String), Vec<String>>,
) -> Vec<Finding> {
    let phase = phase_of(run);
    if !matches!(phase, "Failed" | "Error") {
        return Vec::new();
    }
    let name = run.metadata.name.as_deref().unwrap_or("?");
    let evidence = object_evidence("analysisruns", run);
    let run_message = str_of(&run.data["status"], "message");
    let failed: Vec<&Value> = metrics(run).filter(|m| is_failed(m)).collect();
    if failed.is_empty() {
        let title = format!("analysis {name} {}", phase.to_lowercase());
        return vec![finding(Severity::Error, title, run_message, evidence)];
    }
    failed
        .into_iter()
        .map(|m| {
            let mut title = format!("analysis {name} failed: metric {} {}", str_of(m, "name"), str_of(m, "phase"));
            if let Some(said) = last_said(m) {
                title.push_str(&format!(" ({said})"));
            }
            let message = Some(str_of(m, "message")).filter(|t| !t.is_empty()).unwrap_or_else(|| run_message.clone());
            let mut lines = vec![message];
            if let Some(job) = last_measurement(m).pointer("/metadata/job-name").and_then(Value::as_str) {
                lines.push(format!("measured by job {job}"));
                lines.extend(job_output(job, job_pods, tails).into_iter().map(|l| format!("last output: {l}")));
            }
            lines.retain(|l| !l.is_empty());
            finding(Severity::Error, title, lines.join("\n"), evidence.clone())
        })
        .collect()
}

/// The last lines fetched of `job`'s pods' containers; none when its pods are gone.
fn job_output<'a>(job: &str, job_pods: &[Pod], tails: &'a HashMap<(String, String), Vec<String>>) -> Vec<&'a String> {
    let of_job = job_pods
        .iter()
        .filter(|p| p.metadata.labels.as_ref().and_then(|l| l.get("job-name")).is_some_and(|j| j == job));
    of_job
        .flat_map(|p| {
            let pod = p.metadata.name.clone().unwrap_or_default();
            let containers = p.spec.iter().flat_map(|s| s.init_containers.iter().flatten().chain(&s.containers));
            containers.filter_map(move |c| tails.get(&(pod.clone(), c.name.clone()))).collect::<Vec<_>>()
        })
        .flatten()
        .collect()
}

/// `canary <rs>: 1/1 ready` for the current revision's ReplicaSet (when it
/// isn't the stable one), then `stable <rs>: 2/2 ready`; a blue-green's are
/// its preview and active ones.
fn replicaset_lines(ro: &DynamicObject, strategy: &str, replicasets: &[DynamicObject]) -> Vec<String> {
    let text = |ptr: &str| ro.data.pointer(ptr).and_then(Value::as_str).unwrap_or_default();
    let (current, stable) = (text("/status/currentPodHash"), text("/status/stableRS"));
    let (new_role, stable_role) = if strategy == "BlueGreen" { ("preview", "active") } else { ("canary", "stable") };
    let by_hash = |hash: &str| replicasets.iter().find(|r| !hash.is_empty() && rollout_rs_hash(r) == Some(hash));
    let line = |role: &str, rs: &DynamicObject| {
        let int = |ptr: &str| rs.data.pointer(ptr).and_then(Value::as_i64).unwrap_or(0);
        let name = rs.metadata.name.as_deref().unwrap_or("?");
        format!("{role} {name}: {}/{} ready", int("/status/readyReplicas"), int("/spec/replicas"))
    };
    let mut lines = Vec::new();
    if current != stable
        && let Some(rs) = by_hash(current)
    {
        lines.push(line(new_role, rs));
    }
    if let Some(rs) = by_hash(stable) {
        lines.push(line(stable_role, rs));
    }
    lines
}

/// `Paused (canary, step 3/8, weight 20%)`, after `Rollout/<name> is`.
pub fn rollout_headline(ro: &DynamicObject) -> String {
    let s = rollout_summary(ro);
    let phase = if s.phase.is_empty() { "Unknown" } else { s.phase.as_str() };
    let mut parts = Vec::new();
    match s.strategy {
        "Canary" => parts.push("canary".to_owned()),
        "BlueGreen" => parts.push("blueGreen".to_owned()),
        _ => {}
    }
    if let Some((index, total)) = s.step {
        parts.push(format!("step {index}/{total}"));
    }
    if let Some(weight) = s.weight {
        parts.push(format!("weight {weight}%"));
    }
    match parts.is_empty() {
        true => phase.to_owned(),
        false => format!("{phase} ({})", parts.join(", ")),
    }
}

#[cfg(test)]
mod tests;
