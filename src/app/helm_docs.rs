//! `m`, `n`, `v` and `D` on a Helm release's revision: its manifest, notes
//! and values, and what changed between two revisions, as document views.
//! Read-only: nothing here changes the cluster.
//!
//! A view's revisions are read (one get each) when it opens and on `r`,
//! kept in that view only and dropped with it. Each document is made when
//! they arrive and when `x` or `a` changes how it is shown, never per
//! frame; values are masked until `x`, and again once the view is left.

use super::overlay::{Confirm, Overlay, Pending};
use super::{App, Effect, HelmDoc, HelmText, ObjectRef, TableMode, TextKind, TextView, View, ViewId};
use crate::model::helm::{self, ReleaseDetail};
use crate::model::row::Row;

/// A revision row's revision (its name).
fn revision(row: &Row) -> i64 {
    row.name.parse().unwrap_or_default()
}

impl App {
    /// `m`, `n`, `v` or `D` (`Compare`) in a release's history: the
    /// document view of the selected revision; `D` compares it with the
    /// one before it, or the two revisions marked with each other.
    pub(super) fn open_helm_doc(&mut self, doc: HelmDoc) -> Vec<Effect> {
        let Some((t, row)) = self.selected() else { return Vec::new() };
        let TableMode::ReleaseHistory { namespace, name } = t.mode.clone() else { return Vec::new() };
        // Two marked compare those: each is checked for its record below.
        let two_marked = doc == HelmDoc::Compare && t.model.marked_count() == 2;
        if row.record.is_none() && !two_marked {
            self.flash_info(format!("revision {}'s record isn't known yet", row.name));
            return Vec::new();
        }
        let mut rows = vec![row.clone()];
        if doc == HelmDoc::Compare {
            let mut marked = t.model.marked_rows();
            match marked.len() {
                0 => {
                    let at = revision(&row);
                    let before = t.model.rows().iter().filter(|r| revision(r) < at).max_by_key(|r| revision(r));
                    match before {
                        Some(before) => rows.insert(0, before.clone()),
                        None => {
                            self.flash_info(helm::no_previous(&name, at));
                            return Vec::new();
                        }
                    }
                }
                2 => {
                    marked.sort_by_key(|r| revision(r));
                    rows = marked;
                }
                n => {
                    self.flash_info(format!("space marks two revisions to compare: {n} marked"));
                    return Vec::new();
                }
            }
        }
        let (secrets, configmaps) = self.helm_kinds();
        let mut records = Vec::new();
        for r in &rows {
            let Some(record) = &r.record else {
                self.flash_info(format!("revision {}'s record isn't known yet", r.name));
                return Vec::new();
            };
            let kind = if record.secret { secrets.clone() } else { configmaps.clone() };
            records.push(ObjectRef { kind, namespace: Some(namespace.clone()), name: record.name.clone() });
        }
        let id = self.next_id();
        let helm = HelmText {
            doc,
            release: name,
            revisions: rows.iter().map(|r| revision(r)).collect(),
            records: records.clone(),
            details: Vec::new(),
            reveal: false,
            computed: false,
            mode: self.settings.helm_values,
        };
        self.views.push(View::Text(TextView {
            id,
            target: records.last().cloned().expect("a record"),
            app: None,
            what: TextKind::Helm(doc),
            lines: Vec::new(),
            loading: true,
            error: None,
            top: 0,
            height: 20,
            wrap: false,
            search: None,
            reveal_match: false,
            helm: Some(Box::new(helm)),
        }));
        vec![Effect::FetchRelease { view: id, records }]
    }

    /// A key in a Helm document view: `x` reveals (asking first) or masks,
    /// `a` in values switches between the user's and the computed ones,
    /// `r` reads the revisions again; `e` does nothing. `None`: the
    /// document's own (moving, searching, wrapping, back).
    pub(super) fn helm_doc_key(&mut self, action: super::keymap::Action) -> Option<Vec<Effect>> {
        use super::keymap::Action;
        let Some(View::Text(t)) = self.views.last_mut() else { return None };
        let h = t.helm.as_mut()?;
        match action {
            Action::Reveal if h.reveal => {
                h.reveal = false;
                t.show_helm();
            }
            Action::Reveal => {
                let revisions: Vec<String> = h.revisions.iter().map(i64::to_string).collect();
                let (id, which) = (t.id, format!("{} rev {}", h.release, revisions.join(" and ")));
                self.overlay = Some(Overlay::Confirm(Confirm {
                    title: "Reveal values".into(),
                    lines: vec![
                        format!("Show the values of {which} as they are?"),
                        "They stay on screen until you leave this view.".into(),
                    ],
                    yes: "Reveal".into(),
                    focus_yes: false,
                    typed: None,
                    input: String::new(),
                    action: Pending::Reveal { view: id },
                }));
            }
            Action::Computed if h.doc == HelmDoc::Values => {
                h.computed = !h.computed;
                t.show_helm();
            }
            Action::Computed => {
                self.flash_info("a works in values only: the user's values, or computed with the chart's");
            }
            Action::Refresh => {
                t.loading = true;
                return Some(vec![Effect::FetchRelease { view: t.id, records: h.records.clone() }]);
            }
            Action::Edit => {}
            _ => return None,
        }
        Some(Vec::new())
    }

    /// `x` confirmed in Helm document view `view`: its values as they are.
    /// Whether it was one.
    pub(super) fn helm_revealed(&mut self, view: ViewId) -> bool {
        match self.views.last_mut() {
            Some(View::Text(t)) if t.id == view && t.helm.is_some() => {
                if let Some(h) = t.helm.as_mut() {
                    h.reveal = true;
                }
                t.show_helm();
                true
            }
            _ => false,
        }
    }

    /// The revisions view `view` asked for, read (or why not).
    pub(super) fn release_read(&mut self, view: ViewId, details: Result<Vec<ReleaseDetail>, String>) {
        let Some(View::Text(t)) = self.views.iter_mut().find(|v| v.id() == view) else { return };
        let Some(h) = t.helm.as_mut() else { return };
        t.loading = false;
        match details {
            Ok(details) if details.len() == h.records.len() => {
                h.details = details;
                t.show_helm();
            }
            Ok(_) => {
                h.details.clear();
                t.lines.clear();
                t.error = Some("the revisions read are not those asked for".into());
            }
            Err(e) => {
                h.details.clear();
                t.lines.clear();
                t.error = Some(e);
            }
        }
        self.dirty = true;
    }

    /// A Helm document view no longer on top shows its values masked again.
    pub(super) fn mask_left_helm_docs(&mut self) {
        let below = self.views.len().saturating_sub(1);
        for v in &mut self.views[..below] {
            if let View::Text(t) = v
                && let Some(h) = t.helm.as_mut()
                && h.reveal
            {
                h.reveal = false;
                t.show_helm();
            }
        }
    }
}
