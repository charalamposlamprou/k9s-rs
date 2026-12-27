//! `:helm`: Helm releases and their revisions, from Helm's own records,
//! and a revision's manifest, notes and values. `ctrl-l` rolls a release
//! back to one, which `helm` does; nothing else here changes anything.

use model::feed::{HelmDoc, HelmRelease, HelmRollback, ObjectRef, Scope};
use model::kinds::KindInfo;
use model::table::{Row, Table};

use crate::actions::{Action, Dialog, is_production};
use crate::{App, Effect, HelmRef, Id, Source, TableView, TextKind, TextView, View};

/// How guardrails name releases, which are no kind of the cluster's.
pub(crate) const RELEASES: &str = "releases.helm";

pub(crate) fn release_ref(namespace: &str, name: &str) -> ObjectRef {
    ObjectRef { kind: RELEASES.into(), namespace: Some(namespace.into()), name: name.into() }
}

/// A Helm release as a kind, for the guardrails: `releases` or `helm`.
pub(crate) fn release_kind() -> KindInfo {
    KindInfo {
        group: "helm".into(),
        version: "v1".into(),
        kind: "Release".into(),
        plural: "releases".into(),
        short_names: vec!["helm".into()],
        namespaced: true,
        verbs: vec![],
        subresources: vec![],
    }
}

impl App {
    /// `:helm [namespace|-A|all]`.
    pub(crate) fn open_helm(&mut self, scope: Option<&str>) -> Vec<Effect> {
        let namespace = match scope {
            Some("-A" | "all") => None,
            Some(ns) => Some(ns.to_string()),
            None => self.namespace.clone(),
        };
        let id = self.next_id();
        let columns = ["NAME", "NAMESPACE", "REVISION", "STATUS", "CHART", "APP VERSION", "AGE"];
        self.push_local(Source::Helm { namespace: namespace.clone(), id }, &columns);
        self.follow_records(namespace, "owner=helm".into())
    }

    /// Reads the view just pushed, again whenever Helm's records change. The
    /// watch sends their names only, never what is in them.
    fn follow_records(&mut self, namespace: Option<String>, labels: String) -> Vec<Effect> {
        let secrets = |k: &&KindInfo| k.group_matches("secrets");
        let kind = self.registry.kinds().iter().find(secrets).cloned();
        let scope = Scope { namespace, labels: Some(labels), fields: None };
        let partial = kind.is_none();
        self.follow(kind.map(|k| (k, scope)).into_iter().collect(), partial)
    }

    /// `enter` on a release: its revisions, newest first.
    pub(crate) fn open_helm_history(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let (namespace, name) = (row.namespace.clone().unwrap_or_default(), row.name.clone());
        let id = self.next_id();
        let columns = ["REVISION", "AGE", "STATUS", "CHART", "APP VERSION", "DESCRIPTION"];
        self.push_local(
            Source::HelmHistory { namespace: namespace.clone(), name: name.clone(), id },
            &columns,
        );
        self.follow_records(Some(namespace), format!("owner=helm,name={name}"))
    }

    fn push_local(&mut self, source: Source, columns: &[&str]) {
        self.stack.push(View::Table(TableView {
            source,
            table: Table::new(columns.iter().map(|c| c.to_string()).collect()),
            stale: None,
            stale_since: None,
            loading: true,
            extras: Vec::new(),
            aux_watch: None,
        }));
        self.resize_viewports();
    }

    /// Releases or revisions, read the first time or again: the cursor,
    /// scroll, sort, filter and marks stay.
    pub(crate) fn helm_event(&mut self, id: Id, result: Result<Vec<HelmRelease>, String>) {
        self.follow_answered(id, result.is_ok());
        let now = self.now;
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) => match &t.source {
                Source::Helm { id: i, .. } | Source::HelmHistory { id: i, .. } if *i == id => {
                    Some(t)
                }
                _ => None,
            },
            _ => None,
        }) else {
            return;
        };
        let first = std::mem::take(&mut view.loading);
        let releases = match result {
            Ok(releases) => releases,
            Err(e) => {
                // What was read before stays, marked as not current.
                view.stale_since.get_or_insert(now);
                view.stale = Some(e.clone());
                if first {
                    self.flash_error(format!("helm: {e}"));
                }
                return;
            }
        };
        (view.stale, view.stale_since) = (None, None);
        let history = matches!(view.source, Source::HelmHistory { .. });
        let newest_deployed =
            releases.iter().filter(|r| r.status == "deployed").map(|r| r.revision).max();
        let rows: Vec<Row> = releases
            .iter()
            .map(|r| {
                let revision = r.revision.to_string();
                let (uid, name, cells) = if history {
                    let status = if Some(r.revision) == newest_deployed {
                        format!("◆ {}", r.status)
                    } else {
                        r.status.clone()
                    };
                    let cells = vec![
                        revision.clone(),
                        String::new(),
                        status,
                        r.chart.clone(),
                        r.app_version.clone(),
                        r.description.clone(),
                    ];
                    (revision.clone(), revision, cells)
                } else {
                    let cells = vec![
                        r.name.clone(),
                        r.namespace.clone(),
                        revision,
                        r.status.clone(),
                        r.chart.clone(),
                        r.app_version.clone(),
                        String::new(),
                    ];
                    (format!("{}/{}", r.namespace, r.name), r.name.clone(), cells)
                };
                let mut row = Row::new(uid, Some(r.namespace.clone()), name, cells);
                row.created = r.updated;
                row
            })
            .collect();
        let gone: Vec<String> = view
            .table
            .rows()
            .filter(|old| !rows.iter().any(|r| r.uid == old.uid))
            .map(|r| r.uid.clone())
            .collect();
        let sorted = view.table.total() > 0;
        view.table.apply(rows, &gone);
        if history && !sorted {
            view.table.sort_by(0);
            view.table.sort_by(0);
            view.table.top();
        }
    }

    /// `c` in a release's revisions: the revision number (for `helm rollback`).
    pub(crate) fn copy_revision(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Some(row) = view.table.selected() else { return vec![] };
        let revision = row.name.clone();
        self.flash_info(format!("Copied revision {revision}"));
        vec![Effect::Copy(revision)]
    }

    /// The revision under the cursor, when it is one to go back to.
    pub(crate) fn helm_older_revision(view: &TableView) -> Option<i64> {
        let of = |r: &Row| r.name.parse::<i64>().ok();
        let selected = view.table.selected().and_then(of)?;
        view.table.rows().filter_map(of).any(|r| r > selected).then_some(selected)
    }

    /// `ctrl-l` on a revision: first work out what going back to it changes.
    pub(crate) fn ask_helm_rollback(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Source::HelmHistory { namespace, name, .. } = &view.source else { return vec![] };
        let (namespace, name) = (namespace.clone(), name.clone());
        let Some(row) = view.table.selected() else { return vec![] };
        let selected = row.name.clone();
        let older = App::helm_older_revision(view);
        if self.readonly {
            self.flash_warn(format!("{} is read-only: nothing is rolled back", self.info.context));
            return vec![];
        }
        let Some(revision) = older else {
            self.flash_warn(format!(
                "revision {selected} is the newest: pick an older one to go back to"
            ));
            return vec![];
        };
        if let Some(why) = self.guard_denies("rollback", &release_ref(&namespace, &name)) {
            self.flash_error(format!("blocked by guardrail: {why}"));
            return vec![];
        }
        let id = self.next_id();
        self.pending_helm_rollback = Some(id);
        vec![Effect::HelmRollbackPlan { id, namespace, name, revision }]
    }

    /// What it changes is known: ask, if the revisions are still on screen.
    pub(crate) fn helm_rollback_plan_event(
        &mut self,
        id: Id,
        result: Result<HelmRollback, String>,
    ) {
        if self.pending_helm_rollback.take_if(|pending| *pending == id).is_none() {
            return;
        }
        let Some(View::Table(view)) = self.stack.last() else { return };
        let Source::HelmHistory { namespace, name, .. } = &view.source else { return };
        let (namespace, name) = (namespace.clone(), name.clone());
        let plan = match result {
            Ok(plan) => plan,
            Err(e) => return self.flash_warn(format!("no rollback: {e}")),
        };
        let status = match plan.status.as_str() {
            "deployed" => String::new(),
            other => format!(", {other}"),
        };
        let mut lines = vec![format!(
            "Roll back Helm release {namespace}/{name} to revision {} (now {}{status})?",
            plan.revision, plan.newest
        )];
        let (now, then) = &plan.charts;
        lines.push(if now == then {
            format!("Chart: {now}, the same")
        } else {
            format!("Chart: {now} → {then}")
        });
        lines.extend(plan.changes.iter().cloned());
        // Not refused: it is also the way out of a release that is stuck.
        if plan.status.starts_with("pending-") {
            lines.push(format!(
                "Revision {} is {}: helm may still be at it.",
                plan.newest, plan.status
            ));
            lines.push("Go on only if it isn't.".into());
        }
        lines.push(format!("Helm runs its hooks and makes it revision {}.", plan.newest + 1));
        lines.push("Stored data isn't rolled back.".into());
        let expect = is_production(&self.info.context).then(|| name.clone());
        if expect.is_some() {
            lines.push(String::new());
            lines.push(format!(
                "{} is a production context. Type {name} to confirm.",
                self.info.context
            ));
        }
        self.dialog = Some(Dialog {
            title: "Rollback".into(),
            lines,
            action: Action::HelmRollback { namespace, name, plan },
            expect,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
    }

    /// `m`, `n`, `v` on a revision: that document, masked.
    pub(crate) fn open_helm_doc(&mut self, doc: HelmDoc) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Source::HelmHistory { namespace, name, .. } = &view.source else { return vec![] };
        let Some(revision) = view.table.selected().and_then(|r| r.name.parse().ok()) else {
            return vec![];
        };
        let helm = HelmRef {
            namespace: namespace.clone(),
            name: name.clone(),
            revision,
            doc,
            reveal: false,
        };
        let id = self.next_id();
        let mut text = TextView::empty(id, TextKind::Helm);
        text.helm = Some(helm.clone());
        self.stack.push(View::Text(text));
        vec![Effect::HelmDoc { id, helm }]
    }

    /// `D`: what changed between the two marked revisions, or from the
    /// revision before the selected one.
    pub(crate) fn open_helm_compare(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
        let Source::HelmHistory { namespace, name, .. } = &view.source else { return vec![] };
        let marked: Vec<i64> = view.table.marked().filter_map(|r| r.name.parse().ok()).collect();
        let (from, to) = match marked.as_slice() {
            [a, b] => (*a.min(b), *a.max(b)),
            [] => {
                let Some(to) = view.table.selected().and_then(|r| r.name.parse::<i64>().ok())
                else {
                    return vec![];
                };
                let before = view
                    .table
                    .rows()
                    .filter_map(|r| r.name.parse::<i64>().ok())
                    .filter(|r| *r < to)
                    .max();
                match before {
                    Some(from) => (from, to),
                    None => {
                        self.flash_warn(format!(
                            "revision {to} is the first: there is none before it"
                        ));
                        return vec![];
                    }
                }
            }
            _ => {
                self.flash_warn("mark two revisions to compare them, or none".into());
                return vec![];
            }
        };
        let helm = HelmRef {
            namespace: namespace.clone(),
            name: name.clone(),
            revision: to,
            doc: HelmDoc::Compare { from },
            reveal: false,
        };
        let id = self.next_id();
        let mut text = TextView::empty(id, TextKind::Helm);
        text.helm = Some(helm.clone());
        self.stack.push(View::Text(text));
        vec![Effect::HelmDoc { id, helm }]
    }

    /// The document on top again, as `helm` now asks (revealed, computed).
    pub(crate) fn reload_helm_doc(&mut self, helm: HelmRef) -> Vec<Effect> {
        let id = self.next_id();
        let Some(View::Text(view)) = self.stack.last_mut() else { return vec![] };
        view.id = id;
        view.loading = true;
        view.helm = Some(helm.clone());
        vec![Effect::HelmDoc { id, helm }]
    }
}

impl HelmRef {
    /// `values: web rev 3 (user)`.
    pub fn title(&self) -> String {
        let (what, extra) = match self.doc {
            HelmDoc::Manifest => ("manifest", ""),
            HelmDoc::Notes => ("notes", ""),
            HelmDoc::Values { computed: false } => ("values", " (user)"),
            HelmDoc::Values { computed: true } => ("values", " (computed)"),
            HelmDoc::Compare { from } => {
                let shown = if self.reveal { " · shown as they are" } else { "" };
                return format!("compare: {} rev {from} → {}{shown}", self.name, self.revision);
            }
        };
        let shown = if self.reveal { " · shown as they are" } else { "" };
        format!("{what}: {} rev {}{extra}{shown}", self.name, self.revision)
    }
}
