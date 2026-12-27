//! Changing the cluster. Every action asks first in a dialog; in a context
//! whose name says "prod" the answer has to be typed out. Read-only contexts
//! never get as far as the dialog.

use model::feed::ObjectRef;

use crate::keys::{Code, Key};
use model::table::{Row, Table};

use crate::{App, Effect, Forward, Id, Source, TableView, View};

/// What a dialog will do when confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Delete(Vec<ObjectRef>),
    /// Delete pods with no grace period.
    Kill(Vec<ObjectRef>),
    /// The replica count is the dialog's input.
    Scale(ObjectRef),
    Restart(ObjectRef),
    Cordon {
        node: String,
        on: bool,
    },
    Trigger(ObjectRef),
    Argo(ObjectRef, model::feed::ArgoOp),
    Rollback(ObjectRef, model::feed::Rollback),
    /// A Helm release, back to an older revision.
    HelmRollback {
        namespace: String,
        name: String,
        plan: model::feed::HelmRollback,
    },
    Browse {
        namespace: String,
        pvc: String,
    },
    Drain(String),
    /// Edit or shell, asked only when a guardrail wants the name typed.
    Edit(ObjectRef),
    Shell {
        namespace: String,
        pod: String,
    },
    /// The ports are the dialog's input.
    Forward {
        namespace: String,
        pod: String,
        service: bool,
    },
    /// Takes a context out of the kubeconfig.
    DeleteContext {
        name: String,
        removal: model::feed::Removal,
    },
    /// Show the values a text view masks. Changes nothing in the cluster, so
    /// read-only allows it.
    Reveal(Id),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    pub title: String,
    pub lines: Vec<String>,
    pub action: Action,
    /// What must be typed to confirm, in a production context.
    pub expect: Option<String>,
    /// The input is a number (replicas), not a confirmation.
    pub number: bool,
    /// The input is `local:remote` ports.
    pub ports: bool,
    pub input: String,
    /// The input is the prefilled value: the first digit typed replaces it
    /// rather than adding to it.
    pub prefilled: bool,
    /// A guardrail wants the name typed once the number or ports are in.
    pub guard: Option<TypeNext>,
}

/// The second step of a number or ports dialog under a `type-name`
/// guardrail: the name to type, why, and the value given in the first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypeNext {
    pub name: String,
    pub reason: String,
    pub value: Option<String>,
}

impl Dialog {
    /// Whether Enter would go ahead.
    pub fn ready(&self) -> bool {
        if self.number {
            return self.input.parse::<u32>().is_ok();
        }
        if self.ports {
            return parse_ports(&self.input).is_some();
        }
        self.expect.as_ref().is_none_or(|e| self.input == *e)
    }

    /// The dialog has an input line: typed confirmations and numbers.
    pub fn typed(&self) -> bool {
        self.expect.is_some() || self.number || self.ports
    }

    /// After the number or ports, the guardrail's step: the dialog names the
    /// value and waits for the object's name. False when there is none.
    fn ask_name(&mut self) -> bool {
        let Some(guard) = self.guard.as_mut().filter(|g| g.value.is_none()) else { return false };
        let value = std::mem::take(&mut self.input);
        self.lines[0] = match &self.action {
            Action::Scale(_) => {
                let s = if value == "1" { "" } else { "s" };
                self.lines[0].replace("how many replicas", &format!("{value} replica{s}"))
            }
            _ => format!("{} ({value})", self.lines[0]),
        };
        self.lines.retain(|l| !l.starts_with("Guardrail:") && l != PORTS_HINT);
        self.lines.push(String::new());
        self.lines.push(format!("Guardrail: {}.", guard.reason));
        self.lines.push(format!("Type {} to confirm.", guard.name));
        self.expect = Some(guard.name.clone());
        guard.value = Some(value);
        (self.number, self.ports, self.prefilled) = (false, false, false);
        true
    }

    /// The number or ports given, in the first step or the only one.
    fn value(&self) -> &str {
        self.guard.as_ref().and_then(|g| g.value.as_deref()).unwrap_or(&self.input)
    }

    /// Deletes something: drawn in the error colour.
    pub fn destructive(&self) -> bool {
        matches!(
            self.action,
            Action::Delete(_) | Action::Kill(_) | Action::Drain(_) | Action::DeleteContext { .. }
        )
    }

    /// The label of the go-ahead key.
    pub fn verb(&self) -> &str {
        &self.title
    }
}

/// How the ports are typed.
const PORTS_HINT: &str = "as local:remote";

/// Contexts that ask for the name to be typed.
pub fn is_production(context: &str) -> bool {
    context.to_lowercase().contains("prod")
}

/// Most names a bulk dialog lists.
const LISTED: usize = 5;

impl App {
    /// `ctrl-d`: delete the marked rows, or the selected one.
    /// `ctrl-d` (or `ctrl-k`, `kill`: pods with no grace period).
    pub(crate) fn ask_delete(&mut self, kill: bool) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        if matches!(view.source, Source::Forwards) {
            return self.stop_forward();
        }
        if matches!(view.source, Source::Contexts) {
            return self.ask_delete_context();
        }
        let Source::Kind { kind, .. } = &view.source else { return vec![] };
        if self.readonly {
            self.flash_warn(format!("{} is read-only: nothing is deleted", self.info.context));
            return vec![];
        }
        if !kind.can("delete") {
            self.flash_warn(format!("{} cannot be deleted", kind.plural));
            return vec![];
        }
        let rows: Vec<_> = match view.table.marked().collect::<Vec<_>>() {
            marked if !marked.is_empty() => marked,
            _ => view.table.selected().into_iter().collect(),
        };
        if rows.is_empty() {
            return vec![];
        }
        let objects: Vec<ObjectRef> = rows
            .iter()
            .map(|r| ObjectRef {
                kind: kind.qualified(),
                namespace: r.namespace.clone(),
                name: r.name.clone(),
            })
            .collect();
        let singular = kind.singular();
        let production = is_production(&self.info.context);
        let verb = if kill { "Kill" } else { "Delete" };
        let (mut lines, expect) = if let [one] = objects.as_slice() {
            let line = format!("{verb} {singular} {}?", path(one));
            (vec![line], production.then(|| one.name.clone()))
        } else {
            let mut lines = vec![format!("{verb} {} {}?", objects.len(), kind.plural)];
            lines.extend(objects.iter().take(LISTED).map(|o| format!("  {}", path(o))));
            if objects.len() > LISTED {
                lines.push(format!("  and {} more", objects.len() - LISTED));
            }
            (lines, production.then(|| objects.len().to_string()))
        };
        if kill {
            lines.push("No grace period: the containers stop at once.".into());
        }
        if let Some(expect) = &expect {
            lines.push(String::new());
            lines.push(format!(
                "{} is a production context. Type {expect} to confirm.",
                self.info.context
            ));
        }
        self.dialog = Some(Dialog {
            title: verb.into(),
            lines,
            action: if kill { Action::Kill(objects) } else { Action::Delete(objects) },
            expect,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
        self.argo_check()
    }

    /// `r`: rollout restart. Typed out in production, like a delete: every
    /// pod is replaced.
    pub(crate) fn ask_restart(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Source::Kind { kind, .. } = &view.source else { return vec![] };
        if !kind.restartable() {
            return vec![];
        }
        if self.readonly {
            self.flash_warn(format!("{} is read-only: nothing is restarted", self.info.context));
            return vec![];
        }
        let Some(row) = view.table.selected() else { return vec![] };
        let object = ObjectRef {
            kind: kind.qualified(),
            namespace: row.namespace.clone(),
            name: row.name.clone(),
        };
        let mut lines = vec![
            format!("Restart {} {}?", kind.singular(), path(&object)),
            "Its pods are replaced, one rollout step at a time.".to_string(),
        ];
        let expect = is_production(&self.info.context).then(|| object.name.clone());
        if let Some(expect) = &expect {
            lines.push(String::new());
            lines.push(format!(
                "{} is a production context. Type {expect} to confirm.",
                self.info.context
            ));
        }
        self.dialog = Some(Dialog {
            title: "Restart".into(),
            lines,
            action: Action::Restart(object),
            expect,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
        self.argo_check()
    }

    /// The node under the cursor, unless read-only (then say so).
    fn node_for(&mut self, what: &str) -> Option<(String, bool)> {
        let Some(View::Table(view)) = self.stack.last() else { return None };
        let row = view.table.selected()?;
        let status = view.table.columns().iter().position(|c| c == "STATUS");
        let cordoned =
            status.and_then(|i| row.cells.get(i)).is_some_and(|s| s.contains("SchedulingDisabled"));
        let node = row.name.clone();
        if self.readonly {
            self.flash_warn(format!("{} is read-only: no {what}", self.info.context));
            return None;
        }
        Some((node, cordoned))
    }

    /// `t` on a cronjob: run it now, as a Job from its template.
    pub(crate) fn ask_trigger(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let object = ObjectRef {
            kind: "cronjobs.batch".into(),
            namespace: row.namespace.clone(),
            name: row.name.clone(),
        };
        if self.readonly {
            self.flash_warn(format!("{} is read-only: nothing is run", self.info.context));
            return vec![];
        }
        self.dialog = Some(Dialog {
            title: "Trigger".into(),
            lines: vec![
                format!("Run cronjob {} now?", path(&object)),
                format!("A Job named {}-manual-<time> is created from its template.", object.name),
            ],
            action: Action::Trigger(object),
            expect: None,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
        vec![]
    }

    /// `b` on a pvc: ask before starting a helper pod to browse it.
    pub(crate) fn ask_browse(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let (namespace, pvc) = (row.namespace.clone().unwrap_or_default(), row.name.clone());
        if self.readonly {
            self.flash_warn(format!(
                "{} is read-only: no helper pod is started",
                self.info.context
            ));
            return vec![];
        }
        self.dialog = Some(Dialog {
            title: "Browse".into(),
            lines: vec![
                format!("Browse pvc {namespace}/{pvc}?"),
                "A busybox pod mounts it read-only at /data and opens a shell;".into(),
                "the pod is deleted when the shell ends.".into(),
            ],
            action: Action::Browse { namespace, pvc },
            expect: None,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
        vec![]
    }

    /// `x` on a Secret's describe or YAML, or a Helm document: hides the values at once,
    /// or asks before showing them.
    pub(crate) fn ask_reveal(&mut self) -> Vec<Effect> {
        let Some(View::Text(view)) = self.stack.last() else { return vec![] };
        let (shown, line) = match (&view.helm, &view.object) {
            (Some(h), _) => {
                (h.reveal, format!("Show the masked values of release {}/{}?", h.namespace, h.name))
            }
            (None, Some(o)) => {
                (view.decoded, format!("Show the decoded values of secret {}?", path(o)))
            }
            _ => return vec![],
        };
        let view = view.id;
        if shown {
            return self.reveal(view, false);
        }
        self.dialog = Some(Dialog {
            title: "Reveal".into(),
            lines: vec![line, "They stay on screen until x hides them or the view closes.".into()],
            action: Action::Reveal(view),
            expect: None,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
        vec![]
    }

    /// Reads the text on top again with its values shown or masked.
    fn reveal(&mut self, view: Id, on: bool) -> Vec<Effect> {
        let id = self.next_id();
        let view = match self.stack.last_mut() {
            Some(View::Text(t)) if t.id == view => t,
            _ => return vec![],
        };
        if !on {
            // Gone now, not when the cluster answers.
            view.replace_lines(vec![]);
        }
        if let Some(mut helm) = view.helm.clone() {
            helm.reveal = on;
            return self.reload_helm_doc(helm);
        }
        let Some(object) = view.object.clone() else { return vec![] };
        (view.id, view.decoded, view.loading) = (id, on, true);
        match view.kind {
            crate::TextKind::Describe => vec![Effect::Describe { id, object, decode: on }],
            _ => vec![Effect::Yaml { id, object, decode: on }],
        }
    }

    /// `ctrl-l` on a deployment: first work out where it would go.
    pub(crate) fn ask_rollback(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let object = ObjectRef {
            kind: "deployments.apps".into(),
            namespace: row.namespace.clone(),
            name: row.name.clone(),
        };
        if self.readonly {
            self.flash_warn(format!("{} is read-only: nothing is rolled back", self.info.context));
            return vec![];
        }
        // A denied rollback asks the cluster nothing.
        if let Some(why) = self.guard_denies("rollback", &object) {
            self.flash_error(format!("blocked by guardrail: {why}"));
            return vec![];
        }
        let id = self.next_id();
        self.pending_rollback = Some((id, object.clone()));
        vec![Effect::RollbackPlan { id, object }]
    }

    /// The rollback target is known: ask, naming the revision and images.
    pub(crate) fn rollback_plan_event(
        &mut self,
        id: Id,
        result: Result<model::feed::Rollback, String>,
    ) -> Vec<Effect> {
        let Some((pending, object)) = self.pending_rollback.take() else { return vec![] };
        if pending != id {
            self.pending_rollback = Some((pending, object));
            return vec![];
        }
        let plan = match result {
            Ok(plan) => plan,
            Err(e) => {
                self.flash_warn(format!("no rollback: {e}"));
                return vec![];
            }
        };
        let mut lines = vec![
            format!(
                "Roll back deployment {} to revision {} (now {})?",
                path(&object),
                plan.revision,
                plan.current
            ),
            format!("Images: {}", plan.images.join(", ")),
        ];
        let expect = is_production(&self.info.context).then(|| object.name.clone());
        if let Some(expect) = &expect {
            lines.push(String::new());
            lines.push(format!(
                "{} is a production context. Type {expect} to confirm.",
                self.info.context
            ));
        }
        self.dialog = Some(Dialog {
            title: "Rollback".into(),
            lines,
            action: Action::Rollback(object, plan),
            expect,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
        self.argo_check()
    }

    /// What a dialog's action is, for the guardrails: the action's name and
    /// the objects it acts on, and what to type for a typed confirmation.
    fn guarded(&self, action: &Action) -> Option<(String, Vec<ObjectRef>, String)> {
        let one =
            |name: &str, o: &ObjectRef| Some((name.to_string(), vec![o.clone()], o.name.clone()));
        let node = |name: &str, n: &str| {
            let o = ObjectRef { kind: "nodes".into(), namespace: None, name: n.to_string() };
            Some((name.to_string(), vec![o], n.to_string()))
        };
        match action {
            Action::Delete(o) | Action::Kill(o) => {
                let name = if matches!(action, Action::Kill(_)) { "kill" } else { "delete" };
                let expect = if o.len() == 1 { o[0].name.clone() } else { o.len().to_string() };
                Some((name.into(), o.clone(), expect))
            }
            Action::Scale(o) => one("scale", o),
            Action::Restart(o) => one("restart", o),
            Action::Trigger(o) => one("trigger", o),
            Action::Rollback(o, _) => one("rollback", o),
            Action::HelmRollback { namespace, name, .. } => {
                one("rollback", &crate::helm::release_ref(namespace, name))
            }
            Action::Edit(o) => one("edit", o),
            Action::Argo(o, op) => one(&format!("{op:?}").to_lowercase(), o),
            Action::Cordon { node: n, .. } => node("cordon", n),
            Action::Drain(n) => node("drain", n),
            Action::Browse { namespace, pvc } => {
                let o = ObjectRef {
                    kind: "persistentvolumeclaims".into(),
                    namespace: Some(namespace.clone()),
                    name: pvc.clone(),
                };
                one("browse", &o)
            }
            Action::Shell { namespace, pod } => {
                let o = ObjectRef {
                    kind: "pods".into(),
                    namespace: Some(namespace.clone()),
                    name: pod.clone(),
                };
                one("shell", &o)
            }
            Action::Forward { namespace, pod, service } => {
                one("port-forward", &forward_target(namespace, pod, *service))
            }
            Action::Reveal(_) | Action::DeleteContext { .. } => None,
        }
    }

    fn verdict(&self, action: &str, objects: &[ObjectRef]) -> crate::guard::Verdict {
        let release = crate::helm::release_kind();
        let kind = objects.first().and_then(|o| {
            if o.kind == crate::helm::RELEASES {
                Some(&release)
            } else {
                self.registry.resolve(&o.kind)
            }
        });
        let Some(kind) = kind else {
            return crate::guard::Verdict::Allow;
        };
        let mut namespaces: Vec<Option<String>> =
            objects.iter().map(|o| o.namespace.clone()).collect();
        // Deleting a namespace is matched by its own name too.
        if kind.plural == "namespaces" && kind.group.is_empty() {
            namespaces.extend(objects.iter().map(|o| Some(o.name.clone())));
        }
        crate::guard::check(&self.guardrails, action, &self.info.context, kind, &namespaces)
    }

    /// The reason a guardrail refuses `action` on `object`, if one does.
    pub(crate) fn guard_denies(&self, action: &str, object: &ObjectRef) -> Option<String> {
        match self.verdict(action, std::slice::from_ref(object)) {
            crate::guard::Verdict::Deny(why) => Some(why),
            _ => None,
        }
    }

    /// Closes an open dialog or a container picker for a shell, and forgets
    /// those still being prepared; whether there were any.
    pub(crate) fn drop_questions(&mut self) -> bool {
        let shell = |p: &(crate::Id, String, String, crate::ContainerUse)| {
            p.3 == crate::ContainerUse::Shell
        };
        let picking = self.pending_containers.take_if(|p| shell(p)).is_some();
        let helm = self.pending_helm_rollback.take().is_some();
        let rollback = self.pending_rollback.take().is_some() || helm;
        let ports = self.pending_ports.take().is_some();
        self.pending_managed = None;
        let views = self.stack.len();
        self.stack.retain(|v| {
            !matches!(
                v,
                View::Table(t) if matches!(
                    t.source,
                    Source::Containers { purpose: crate::ContainerUse::Shell, .. }
                )
            )
        });
        let picking = picking || self.stack.len() < views;
        self.dialog.take().is_some() || picking || rollback || ports
    }

    /// The guardrails on a dialog just opened: a deny closes it, saying why;
    /// a typed confirmation makes it wait for the name (or the count), after
    /// the number or ports where it asks for those.
    pub(crate) fn guard_dialog(&mut self) {
        let Some(dialog) = &self.dialog else { return };
        let Some((action, objects, expect)) = self.guarded(&dialog.action) else { return };
        match self.verdict(&action, &objects) {
            crate::guard::Verdict::Allow => {}
            crate::guard::Verdict::Deny(why) => {
                self.dialog = None;
                self.flash_error(format!("blocked by guardrail: {why}"));
            }
            crate::guard::Verdict::TypeName(why) => {
                let dialog = self.dialog.as_mut().expect("checked");
                if dialog.number || dialog.ports {
                    dialog.lines.push(format!("Guardrail: {why}. The name is typed next."));
                    dialog.guard = Some(TypeNext { name: expect, reason: why, value: None });
                } else if dialog.expect.is_none() {
                    dialog.lines.push(String::new());
                    dialog.lines.push(format!("Guardrail: {why}. Type {expect} to confirm."));
                    dialog.expect = Some(expect);
                } else if !dialog.lines.iter().any(|l| l.starts_with("Guardrail:")) {
                    dialog.lines.push(format!("Guardrail: {why}."));
                }
            }
        }
    }

    /// Edit and shell don't ask, unless a guardrail refuses them or wants
    /// the name typed. `None` goes ahead.
    pub(crate) fn guard_unasked(&mut self, action: Action) -> Option<Vec<Effect>> {
        let (name, objects, expect) = self.guarded(&action)?;
        match self.verdict(&name, &objects) {
            crate::guard::Verdict::Allow => None,
            crate::guard::Verdict::Deny(why) => {
                self.flash_error(format!("blocked by guardrail: {why}"));
                Some(vec![])
            }
            crate::guard::Verdict::TypeName(why) => {
                let what = if name == "edit" { "Edit" } else { "Shell into" };
                self.dialog = Some(Dialog {
                    title: if name == "edit" { "Edit".into() } else { "Shell".into() },
                    lines: vec![
                        format!("{what} {}?", path(&objects[0])),
                        String::new(),
                        format!("Guardrail: {why}. Type {expect} to confirm."),
                    ],
                    action,
                    expect: Some(expect),
                    number: false,
                    ports: false,
                    input: String::new(),
                    prefilled: false,
                    guard: None,
                });
                Some(vec![])
            }
        }
    }

    /// With a confirmation open on one object, asks whether an Argo CD app
    /// manages it (only when the cluster serves Applications).
    fn argo_check(&mut self) -> Vec<Effect> {
        let Some(dialog) = &self.dialog else { return vec![] };
        let (object, delete) = match &dialog.action {
            Action::Delete(o) | Action::Kill(o) if o.len() == 1 => (o[0].clone(), true),
            Action::Scale(o) | Action::Restart(o) | Action::Rollback(o, _) => (o.clone(), false),
            _ => return vec![],
        };
        if self.registry.resolve("applications.argoproj.io").is_none() {
            return vec![];
        }
        let id = self.next_id();
        self.pending_managed = Some((id, delete));
        vec![Effect::ManagedBy { id, object }]
    }

    /// The answer: a line in the dialog, if it is still open, saying what
    /// Argo CD will do. A warning only; the dialog still asks.
    pub(crate) fn managed_event(&mut self, id: Id, managed: Option<model::feed::ManagedBy>) {
        let Some((pending, delete)) = self.pending_managed.take() else { return };
        if pending != id {
            return;
        }
        if let (Some(m), Some(dialog)) = (managed, self.dialog.as_mut()) {
            dialog.lines.insert(1, m.warning(delete));
        }
    }

    /// `u` on a node: cordon it, or uncordon it if it is cordoned.
    pub(crate) fn ask_cordon(&mut self) -> Vec<Effect> {
        let Some((node, cordoned)) = self.node_for("cordoning") else { return vec![] };
        let (title, line) = if cordoned {
            ("Uncordon", format!("Uncordon node {node}? New pods may be scheduled on it again."))
        } else {
            ("Cordon", format!("Cordon node {node}? No new pods are scheduled on it."))
        };
        self.dialog = Some(Dialog {
            title: title.into(),
            lines: vec![line],
            action: Action::Cordon { node, on: !cordoned },
            expect: None,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
        vec![]
    }

    /// `r` on a node: drain it, typed out in production.
    pub(crate) fn ask_drain(&mut self) -> Vec<Effect> {
        let Some((node, _)) = self.node_for("drains") else { return vec![] };
        let mut lines = vec![
            format!("Drain node {node}?"),
            "It is cordoned, its pods are evicted (not DaemonSet or static ones)".into(),
            "and finished pods are deleted. Disruption budgets are respected.".into(),
        ];
        let expect = is_production(&self.info.context).then(|| node.clone());
        if let Some(expect) = &expect {
            lines.push(String::new());
            lines.push(format!(
                "{} is a production context. Type {expect} to confirm.",
                self.info.context
            ));
        }
        self.dialog = Some(Dialog {
            title: "Drain".into(),
            lines,
            action: Action::Drain(node),
            expect,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
        vec![]
    }

    /// `s`: scale a kind with a `scale` subresource, asking for the count.
    pub(crate) fn ask_scale(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Source::Kind { kind, .. } = &view.source else { return vec![] };
        if !kind.scalable() {
            return vec![];
        }
        if self.readonly {
            self.flash_warn(format!("{} is read-only: nothing is scaled", self.info.context));
            return vec![];
        }
        let Some(row) = view.table.selected() else { return vec![] };
        let object = ObjectRef {
            kind: kind.qualified(),
            namespace: row.namespace.clone(),
            name: row.name.clone(),
        };
        let current = desired_replicas(view.table.columns(), &row.cells).unwrap_or(1);
        self.dialog = Some(Dialog {
            title: "Scale".into(),
            lines: vec![format!(
                "Scale {} {} to how many replicas?",
                kind.singular(),
                path(&object)
            )],
            action: Action::Scale(object),
            expect: None,
            number: true,
            ports: false,
            input: current.to_string(),
            prefilled: true,
            guard: None,
        });
        self.argo_check()
    }

    pub(crate) fn dialog_key(&mut self, key: Key) -> Vec<Effect> {
        let Some(dialog) = self.dialog.as_mut() else { return vec![] };
        let typed = dialog.typed();
        match key.code {
            Code::Esc => self.dialog = None,
            Code::Char('n') if !typed => self.dialog = None,
            Code::Enter | Code::Char('y') if !typed || key.code == Code::Enter => {
                if !dialog.ready() {
                    return vec![];
                }
                if dialog.ask_name() {
                    return vec![];
                }
                let dialog = self.dialog.take().expect("dialog is open");
                return self.run_action(dialog);
            }
            Code::Backspace if typed => {
                dialog.prefilled = false;
                dialog.input.pop();
            }
            Code::Char(c) if dialog.number && !c.is_ascii_digit() => {}
            Code::Char(c) if dialog.ports && !(c.is_ascii_digit() || c == ':') => {}
            Code::Char(c) if typed && !key.ctrl => {
                if std::mem::take(&mut dialog.prefilled) {
                    dialog.input.clear();
                }
                dialog.input.push(c);
            }
            _ => {}
        }
        vec![]
    }

    fn run_action(&mut self, dialog: Dialog) -> Vec<Effect> {
        let id = self.next_id();
        let now = matches!(dialog.action, Action::Kill(_));
        let value = dialog.value().to_string();
        match dialog.action {
            Action::Delete(objects) | Action::Kill(objects) => {
                if let Some(View::Table(view)) = self.stack.last_mut() {
                    view.table.clear_marks();
                }
                vec![Effect::Delete { id, objects, now }]
            }
            Action::Restart(object) => vec![Effect::Restart { id, object }],
            Action::Cordon { node, on } => vec![Effect::Cordon { id, node, on }],
            Action::Trigger(object) => vec![Effect::Trigger { id, object }],
            Action::Argo(object, op) => vec![Effect::ArgoOp { id, object, op }],
            Action::Rollback(object, plan) => vec![Effect::Rollback { id, object, plan }],
            Action::HelmRollback { namespace, name, plan } => {
                // It can take minutes, with hooks.
                self.flash_info(format!("Rolling back {name} to revision {}…", plan.revision));
                vec![Effect::HelmRollback { id, namespace, name, plan }]
            }
            Action::Browse { namespace, pvc } => vec![Effect::Browse { namespace, pvc }],
            Action::Drain(node) => vec![Effect::Drain { id, node }],
            Action::Edit(object) => vec![Effect::Edit { object }],
            Action::Reveal(view) => self.reveal(view, true),
            Action::DeleteContext { name, removal } => {
                vec![Effect::DeleteContext { name, removal }]
            }
            Action::Shell { namespace, pod } => {
                self.ask_containers_of(namespace, pod, crate::ContainerUse::Shell)
            }
            Action::Forward { namespace, pod, service } => {
                let (local, remote) = parse_ports(&value).expect("ready() checked the ports");
                if self.forwards.iter().any(|f| f.local == local) {
                    self.flash_error(format!("localhost:{local} is already forwarded"));
                    return vec![];
                }
                self.forwards.push(Forward {
                    id,
                    namespace: namespace.clone(),
                    pod: pod.clone(),
                    service,
                    local,
                    remote,
                });
                self.refresh_forwards();
                vec![Effect::Forward { id, namespace, pod, service, local, remote }]
            }
            Action::Scale(object) => {
                let replicas = value.parse().expect("ready() checked the number");
                vec![Effect::Scale { id, object, replicas }]
            }
        }
    }

    /// `shift-f` on a pod or service: look up its ports, then ask which to
    /// forward.
    pub(crate) fn ask_ports(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let service = view.kind().is_some_and(|k| k.plural == "services");
        let Some(row) = view.table.selected() else { return vec![] };
        let namespace = row.namespace.clone().unwrap_or_default();
        let pod = row.name.clone();
        // A denied port-forward asks the cluster nothing.
        if let Some(why) =
            self.guard_denies("port-forward", &forward_target(&namespace, &pod, service))
        {
            self.flash_error(format!("blocked by guardrail: {why}"));
            return vec![];
        }
        let id = self.next_id();
        self.pending_ports = Some((id, namespace.clone(), pod.clone(), service));
        vec![Effect::Ports { id, namespace, pod, service }]
    }

    pub(crate) fn ports_event(&mut self, id: Id, result: Result<Vec<u16>, String>) {
        let Some((pending, namespace, pod, service)) = self.pending_ports.take() else { return };
        if pending != id {
            self.pending_ports = Some((pending, namespace, pod, service));
            return;
        }
        let ports = match result {
            Ok(ports) => ports,
            Err(e) => {
                self.flash_error(format!("ports of {pod}: {e}"));
                return;
            }
        };
        let mut lines = vec![
            format!(
                "Forward a local port to {}{namespace}/{pod}",
                if service { "service " } else { "" }
            ),
            PORTS_HINT.to_string(),
        ];
        if !ports.is_empty() {
            let list: Vec<String> = ports.iter().map(u16::to_string).collect();
            let what = if service { "Service ports" } else { "Container ports" };
            lines.push(format!("{what}: {}", list.join(", ")));
        }
        let input = ports.first().map(|p| format!("{p}:{p}")).unwrap_or_default();
        self.dialog = Some(Dialog {
            title: "Port-forward".into(),
            lines,
            action: Action::Forward { namespace, pod, service },
            expect: None,
            number: false,
            ports: true,
            prefilled: !input.is_empty(),
            guard: None,
            input,
        });
    }

    pub(crate) fn forwarding_event(&mut self, id: Id, result: Result<(), String>) {
        let Some(forward) = self.forwards.iter().find(|f| f.id == id).cloned() else { return };
        match result {
            Ok(()) => self.flash_info(format!(
                "Forwarding localhost:{} to {}/{}:{}",
                forward.local, forward.namespace, forward.pod, forward.remote
            )),
            Err(e) => {
                self.forwards.retain(|f| f.id != id);
                self.refresh_forwards();
                self.flash_error(format!("port-forward to {}: {e}", forward.pod));
            }
        }
    }

    /// `:pf`: the running port-forwards.
    pub(crate) fn open_forwards(&mut self) {
        if !matches!(self.stack.last(), Some(View::Table(t)) if matches!(t.source, Source::Forwards))
        {
            let table =
                Table::new(["NAMESPACE", "TARGET", "LOCAL", "REMOTE"].map(String::from).to_vec());
            self.stack.push(View::Table(TableView {
                source: Source::Forwards,
                table,
                stale: None,
                stale_since: None,
                extras: Vec::new(),
                aux_watch: None,
                loading: false,
            }));
            self.resize_viewports();
        }
        self.refresh_forwards();
    }

    /// Rebuilds the port-forwards view, wherever it is on the stack.
    pub(crate) fn refresh_forwards(&mut self) {
        let rows: Vec<Row> = self
            .forwards
            .iter()
            .map(|f| {
                let target = if f.service { format!("svc/{}", f.pod) } else { f.pod.clone() };
                let cells =
                    vec![f.namespace.clone(), target, f.local.to_string(), f.remote.to_string()];
                Row::new(f.id.to_string(), Some(f.namespace.clone()), f.pod.clone(), cells)
            })
            .collect();
        for view in &mut self.stack {
            if let View::Table(t) = view
                && matches!(t.source, Source::Forwards)
            {
                t.table.clear();
                t.table.apply(rows.clone(), &[]);
            }
        }
    }

    /// `ctrl-d` in the port-forwards view: stop one. Nothing in the cluster
    /// changes, so it does not ask.
    fn stop_forward(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Some(id) = view.table.selected().and_then(|r| r.uid.parse::<Id>().ok()) else {
            return vec![];
        };
        let Some(forward) = self.forwards.iter().find(|f| f.id == id).cloned() else {
            return vec![];
        };
        self.forwards.retain(|f| f.id != id);
        self.refresh_forwards();
        self.flash_info(format!("Stopped forwarding localhost:{}", forward.local));
        vec![Effect::Stop(id)]
    }

    pub(crate) fn done_event(&mut self, _id: Id, result: Result<String, String>) {
        match result {
            Ok(message) => self.flash_info(message),
            Err(message) => self.flash_error(message),
        }
    }
}

/// `8080:80`, or `80` for the same port on both ends.
pub fn parse_ports(input: &str) -> Option<(u16, u16)> {
    let (local, remote) = input.split_once(':').unwrap_or((input, input));
    let (local, remote) = (local.parse::<u16>().ok()?, remote.parse::<u16>().ok()?);
    (local > 0 && remote > 0).then_some((local, remote))
}

/// The replicas asked for: READY `2/3` gives 3, else a REPLICAS or
/// DESIRED column.
fn desired_replicas(columns: &[String], cells: &[String]) -> Option<u32> {
    let cell = |name: &str| {
        let i = columns.iter().position(|c| c.eq_ignore_ascii_case(name))?;
        cells.get(i).map(String::as_str)
    };
    if let Some((_, want)) = cell("READY").and_then(|r| r.split_once('/')) {
        return want.parse().ok();
    }
    cell("REPLICAS").or_else(|| cell("DESIRED")).and_then(|c| c.parse().ok())
}

/// What a port-forward is to, for the guardrails.
fn forward_target(namespace: &str, name: &str, service: bool) -> ObjectRef {
    ObjectRef {
        kind: if service { "services" } else { "pods" }.into(),
        namespace: Some(namespace.to_string()),
        name: name.to_string(),
    }
}

fn path(o: &ObjectRef) -> String {
    match &o.namespace {
        Some(ns) => format!("{ns}/{}", o.name),
        None => o.name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_contexts() {
        assert!(is_production("prod-eu"));
        assert!(is_production("arn:aws:eks:eu-west-1:1:cluster/PROD"));
        assert!(is_production("gke_shop_europe_production"));
        assert!(!is_production("kind-dev"));
    }

    #[test]
    fn typed_dialogs_need_the_exact_text() {
        let mut d = Dialog {
            title: "Delete".into(),
            lines: vec![],
            action: Action::Delete(vec![]),
            expect: Some("web-1".into()),
            number: false,
            ports: false,
            input: "web-".into(),
            prefilled: false,
            guard: None,
        };
        assert!(!d.ready());
        d.input.push('1');
        assert!(d.ready());
        d.expect = None;
        assert!(d.ready());
        d.number = true;
        d.input = "3".into();
        assert!(d.ready());
        d.input.clear();
        assert!(!d.ready(), "a number is needed");
    }

    #[test]
    fn ports_parse() {
        assert_eq!(parse_ports("8080:80"), Some((8080, 80)));
        assert_eq!(parse_ports("80"), Some((80, 80)));
        assert_eq!(parse_ports("0:80"), None);
        assert_eq!(parse_ports("70000:80"), None);
        assert_eq!(parse_ports("80:"), None);
    }

    #[test]
    fn desired_replicas_from_the_columns() {
        let v = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(desired_replicas(&v(&["NAME", "READY"]), &v(&["web", "1/3"])), Some(3));
        assert_eq!(desired_replicas(&v(&["NAME", "DESIRED"]), &v(&["rs", "2"])), Some(2));
        assert_eq!(desired_replicas(&v(&["NAME"]), &v(&["x"])), None);
    }
}
