//! The explain view's keys, and opening it (and an events table) from
//! elsewhere.

use std::sync::Arc;

use super::keymap::Action;
use super::{App, Effect, ExplainView, LogTarget, ObjectRef, TableMode, TextKind, View, ViewId, WatchParams};
use crate::explain_gather::ExplainKinds;
use crate::model::columns::ColumnSet;
use crate::model::explain::{Evidence, Finding, Group};
use crate::model::registry::Registry;

impl App {
    /// `X`: explains the selected object (a container's pod, in a
    /// container table). Read-only, so allowed in `--readonly`.
    pub(super) fn open_explain(&mut self) -> Vec<Effect> {
        let Some((t, row)) = self.selected() else { return Vec::new() };
        let namespace = (!row.namespace.is_empty()).then(|| row.namespace.clone());
        let target = match &t.mode {
            TableMode::Resource => ObjectRef { kind: t.kind.clone(), namespace, name: row.name.clone() },
            TableMode::Containers { pod } => ObjectRef { kind: t.kind.clone(), namespace, name: pod.clone() },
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
        self.push_explain(target)
    }

    /// Pushes the explain view of `target`, gathering.
    pub(super) fn push_explain(&mut self, target: ObjectRef) -> Vec<Effect> {
        let id = self.next_id();
        self.views.push(View::Explain(ExplainView::new(id, target.clone())));
        vec![self.explain_effect(id, target)]
    }

    /// `E` on a table row: the events whose involvedObject is the selected
    /// object (a container row: its pod). Row keys are uids; the `ns/name`
    /// fallback (no uid) cannot be selected on.
    pub(super) fn events_for_selection(&mut self) -> Vec<Effect> {
        let Some((t, row)) = self.selected() else { return Vec::new() };
        let namespace = (!row.namespace.is_empty()).then(|| row.namespace.clone());
        let (uid, label) = match &t.mode {
            TableMode::Resource => (row.key.clone(), format!("{}/{}", t.kind.singular, row.name)),
            TableMode::Containers { pod } => {
                (row.key.split('/').next().unwrap_or_default().to_string(), format!("pod/{pod}"))
            }
            // A resource's events are found by its uid, which its own table has.
            TableMode::AppResources { .. } => {
                self.flash_info("events are in the object's own table");
                return Vec::new();
            }
            TableMode::Contexts
            | TableMode::Forwards
            | TableMode::AppHistory { .. }
            | TableMode::WorkloadHistory { .. }
            | TableMode::Releases
            | TableMode::ReleaseHistory { .. } => return Vec::new(),
        };
        if uid.is_empty() || uid.contains('/') {
            self.flash_error("no uid for this object");
            return Vec::new();
        }
        self.open_events(namespace, uid, label)
    }

    fn explain_effect(&self, view: ViewId, target: ObjectRef) -> Effect {
        Effect::Explain { view, target: Box::new(target), kinds: Box::new(ExplainKinds::from_registry(&self.registry)) }
    }

    /// A report arrived: it replaces the findings, or, if gathering failed,
    /// is shown as the error in their place (stale findings would mislead,
    /// e.g. about an object that was deleted meanwhile).
    pub(super) fn explained(&mut self, view: ViewId, headline: String, report: Result<Vec<Finding>, String>) {
        let Some(View::Explain(e)) = self.views.iter_mut().find(|v| v.id() == view) else { return };
        e.loading = false;
        match report {
            Ok(findings) => {
                e.findings = findings;
                e.headline = headline;
                e.error = None;
            }
            Err(msg) => {
                e.findings.clear();
                e.headline.clear();
                e.error = Some(msg);
            }
        }
        e.move_by(0);
        self.dirty = true;
    }

    /// Gathers the explain view `view` again, if it's still open; the old
    /// findings stay until the new report arrives.
    pub(super) fn explain_again(&mut self, view: ViewId) -> Vec<Effect> {
        let Some(View::Explain(e)) = self.views.iter_mut().find(|v| v.id() == view) else { return Vec::new() };
        e.loading = true;
        let target = e.target.clone();
        self.dirty = true;
        vec![self.explain_effect(view, target)]
    }

    pub(super) fn explain_action(&mut self, action: Action) -> Vec<Effect> {
        let Some(View::Explain(e)) = self.views.last_mut() else { return Vec::new() };
        // An Application's or workload's history, as from its table.
        if action == Action::History {
            let target = e.target.clone();
            return if target.kind.is("argoproj.io", "applications") {
                self.open_app_history(target, false)
            } else {
                self.open_workload_history(target)
            };
        }
        // An Argo CD Application's `r`, `R`, `s` and `t`, as in its table;
        // read-only, `r` is still the report's.
        if e.target.kind.is("argoproj.io", "applications")
            && let Some(app_action) = super::app_action(action)
            && !(self.readonly && action == Action::Refresh)
        {
            let target = e.target.clone();
            if self.readonly {
                self.flash_warn("read-only mode: changes are disabled");
                return Vec::new();
            }
            return self.plan_app_action(target, app_action);
        }
        // An Argo Rollout's `p`, `ctrl-p`, `a` and `r`, as in its table;
        // read-only, `r` is still the report's.
        if e.target.kind.is("argoproj.io", "rollouts")
            && let Some(rollout_action) = super::rollout_action(action)
            && !(self.readonly && action == Action::Refresh)
        {
            let target = e.target.clone();
            if self.readonly {
                self.flash_warn("read-only mode: changes are disabled");
                return Vec::new();
            }
            return self.plan_rollout_action(target, rollout_action);
        }
        let page = e.page();
        match action {
            Action::Back => return self.back(),
            Action::Up => e.move_by(-1),
            Action::Down => e.move_by(1),
            Action::PageUp => e.move_by(-page),
            Action::PageDown => e.move_by(page),
            Action::Top => e.selected = 0,
            Action::Bottom => e.move_by(isize::MAX / 2),
            Action::Wrap => e.wrap = !e.wrap,
            Action::Refresh => {
                let id = e.id;
                return self.explain_again(id);
            }
            Action::Drift => return self.open_drift().unwrap_or_default(),
            Action::Enter | Action::Logs | Action::Events => {
                let Some((evidence, recent, previous)) = e
                    .selected_finding()
                    .map(|f| (f.evidence.clone(), f.group == Group::Evidence, f.opens_previous_logs()))
                else {
                    return Vec::new();
                };
                return match action {
                    // A recent event is about the events behind it, not an object to describe.
                    Action::Enter if recent => self.events_of_evidence(&evidence),
                    // A crash or restart is explained by the run that ended.
                    Action::Enter if previous => self.logs_of_evidence(&evidence),
                    Action::Enter => self.describe_evidence(&evidence),
                    Action::Logs => self.logs_of_evidence(&evidence),
                    _ => self.events_of_evidence(&evidence),
                };
            }
            _ => {}
        }
        Vec::new()
    }

    /// The object a finding points at: a container's is its pod.
    fn evidence_target(&self, evidence: &Evidence) -> Option<ObjectRef> {
        let (plural, namespace, name) = match evidence {
            Evidence::Object { kind, namespace, name, .. } => (kind.as_str(), namespace.clone(), name.clone()),
            Evidence::Container { namespace, pod, .. } => ("pods", Some(namespace.clone()), pod.clone()),
            Evidence::None | Evidence::Events { .. } => return None,
        };
        let kind = self.registry.lookup(plural)?.clone();
        Some(ObjectRef { kind, namespace, name })
    }

    fn describe_evidence(&mut self, evidence: &Evidence) -> Vec<Effect> {
        match self.evidence_target(evidence) {
            // An app (the one that manages the object, a child app): its resources, as enter on its row.
            Some(target) if target.kind.is("argoproj.io", "applications") => self.open_app_resources(target),
            Some(target) => self.push_text(target, TextKind::Describe),
            None => {
                self.flash_info("nothing to describe for this finding");
                Vec::new()
            }
        }
    }

    fn logs_of_evidence(&mut self, evidence: &Evidence) -> Vec<Effect> {
        match evidence {
            Evidence::Container { namespace, pod, container, previous, .. } => self.open_logs(
                LogTarget { namespace: namespace.clone(), pod: pod.clone(), container: Some(container.clone()) },
                *previous,
            ),
            // Which container isn't known here: pick one from the pod's.
            Evidence::Object { kind, namespace, name, .. } if kind == "pods" => {
                self.open_containers_of(namespace.as_deref().unwrap_or_default(), name)
            }
            _ => {
                self.flash_info("logs are for pods and containers");
                Vec::new()
            }
        }
    }

    fn events_of_evidence(&mut self, evidence: &Evidence) -> Vec<Effect> {
        let (namespace, uid, label) = match evidence {
            Evidence::Events { namespace, uid, label } if !uid.is_empty() => {
                (namespace.clone(), uid.clone(), label.clone())
            }
            Evidence::Object { kind, namespace, name, uid: Some(uid) } => {
                let singular = self.registry.lookup(kind).map_or(kind.as_str(), |k| k.singular.as_str());
                (namespace.clone(), uid.clone(), format!("{singular}/{name}"))
            }
            Evidence::Container { namespace, pod, uid: Some(uid), .. } => {
                (Some(namespace.clone()), uid.clone(), format!("pod/{pod}"))
            }
            // Only an uid selects events.
            Evidence::Events { .. } => {
                self.flash_info("no events link for this finding");
                return Vec::new();
            }
            _ => {
                self.flash_info("no events link for this finding");
                return Vec::new();
            }
        };
        self.open_events(namespace, uid, label)
    }

    /// Pushes a watched table of the events about the object with `uid`,
    /// most recently seen first. `label` names it, e.g. "pod web-1".
    pub fn open_events(&mut self, namespace: Option<String>, uid: String, label: String) -> Vec<Effect> {
        let kind = self
            .registry
            .lookup("events")
            .cloned()
            .unwrap_or_else(|| Registry::builtin().lookup("events").cloned().expect("builtin"));
        let columns = Arc::new(ColumnSet::for_kind(&kind));
        let params = WatchParams {
            namespace: namespace.filter(|_| kind.namespaced),
            label_selector: None,
            field_selector: Some(format!("involvedObject.uid={uid}")),
        };
        let effect =
            self.push_watched(kind, TableMode::Resource, params, columns, None, Some(format!("events of {label}")));
        vec![effect]
    }
}
