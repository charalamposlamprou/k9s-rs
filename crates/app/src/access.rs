//! `:can-i`: what the user may do, from the API server's access reviews
//! (answered, not stored, so it works read-only too).

use model::feed::{Access, AccessCheck};
use model::kinds::KindInfo;
use model::table::{Row, Table};

use crate::{App, Effect, Id, Source, TableView, View};

/// The verbs asked for every kind.
const VERBS: [&str; 7] = ["get", "list", "watch", "create", "update", "patch", "delete"];

impl App {
    /// `:can-i` alone: a table for the kind on top. `:can-i <verb>
    /// <resource>[/<sub>] [<namespace>|all]`: one answer on the status line.
    pub(crate) fn can_i(&mut self, words: Vec<&str>) -> Vec<Effect> {
        match words.as_slice() {
            [] => self.can_i_table(),
            [verb, resource, rest @ ..] if rest.len() <= 1 => {
                self.can_i_one(verb, resource, rest.first().copied())
            }
            _ => {
                self.flash_warn(":can-i, or :can-i <verb> <resource> [namespace|all]".into());
                vec![]
            }
        }
    }

    fn can_i_table(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else {
            self.flash_warn(":can-i asks about the kind of the table on top".into());
            return vec![];
        };
        let Some(kind) = view.kind().cloned() else {
            self.flash_warn(":can-i asks about the kind of the table on top".into());
            return vec![];
        };
        let namespace = if kind.namespaced { view.namespace().map(String::from) } else { None };
        let mut checks: Vec<AccessCheck> =
            VERBS.iter().map(|verb| check(verb, &kind, None, namespace.clone())).collect();
        for (verb, sub) in subresources(&kind) {
            checks.push(check(verb, &kind, Some(sub), namespace.clone()));
        }
        let id = self.next_id();
        self.stack.push(View::Table(TableView {
            source: Source::CanI { id, checks: checks.clone() },
            table: Table::new(["VERB", "RESOURCE", "ALLOWED", "REASON"].map(String::from).to_vec()),
            stale: None,
            stale_since: None,
            loading: true,
            extras: Vec::new(),
            aux_watch: None,
        }));
        self.resize_viewports();
        vec![Effect::CanI { id, checks }]
    }

    fn can_i_one(&mut self, verb: &str, resource: &str, scope: Option<&str>) -> Vec<Effect> {
        let (name, sub) = match resource.split_once('/') {
            Some((name, sub)) => (name, Some(sub)),
            None => (resource, None),
        };
        let Some(kind) = self.registry.resolve(name).cloned() else {
            self.flash_error(format!("no kind named {name:?}"));
            return vec![];
        };
        let namespace = match scope {
            _ if !kind.namespaced => None,
            Some("all" | "-A") => None,
            Some(ns) => Some(ns.to_string()),
            None => self.namespace.clone(),
        };
        let what = match sub {
            Some(sub) => format!("{}/{sub}", kind.plural),
            None => kind.plural.clone(),
        };
        let place = match (&namespace, kind.namespaced) {
            (_, false) => "cluster-wide".to_string(),
            (Some(ns), _) => format!("in {ns}"),
            (None, _) => "in all namespaces".to_string(),
        };
        let id = self.next_id();
        self.pending_can_i = Some((id, format!("{verb} {what}"), place));
        vec![Effect::CanI { id, checks: vec![check(verb, &kind, sub, namespace)] }]
    }

    pub(crate) fn can_i_event(&mut self, id: Id, answers: Vec<Access>) {
        if let Some((pending, question, place)) = self.pending_can_i.take() {
            if pending == id {
                match answers.first() {
                    Some(Access { allowed: Some(true), .. }) => {
                        self.flash_info(format!("yes: you can {question} {place}"))
                    }
                    Some(Access { allowed: Some(false), .. }) => {
                        self.flash_warn(format!("no: you can't {question} {place}"))
                    }
                    Some(Access { reason, .. }) => {
                        self.flash_warn(format!("unknown: {question} {place}: {reason}"))
                    }
                    None => {}
                }
                return;
            }
            self.pending_can_i = Some((pending, question, place));
        }
        let Some(view) = self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) if matches!(&t.source, Source::CanI { id: i, .. } if *i == id) => {
                Some(t)
            }
            _ => None,
        }) else {
            return;
        };
        let Source::CanI { checks, .. } = &view.source else { return };
        view.loading = false;
        let rows: Vec<Row> = checks
            .iter()
            .zip(answers)
            .enumerate()
            .map(|(i, (c, a))| {
                let resource = match &c.subresource {
                    Some(sub) => format!("{}/{sub}", c.resource),
                    None => c.resource.clone(),
                };
                let allowed = match a.allowed {
                    Some(true) => "yes",
                    Some(false) => "no",
                    None => "unknown",
                };
                // The order asked, kept by a sortable uid.
                let uid = format!("{i:03}");
                Row::new(
                    uid.clone(),
                    None,
                    uid,
                    vec![c.verb.clone(), resource, allowed.into(), a.reason],
                )
            })
            .collect();
        view.table.clear();
        view.table.apply(rows, &[]);
        view.table.top();
    }
}

fn check(verb: &str, kind: &KindInfo, sub: Option<&str>, namespace: Option<String>) -> AccessCheck {
    AccessCheck {
        verb: verb.to_string(),
        group: kind.group.clone(),
        resource: kind.plural.clone(),
        subresource: sub.map(String::from),
        namespace,
    }
}

/// The subresources k9s-rs uses, with the verb each needs.
fn subresources(kind: &KindInfo) -> Vec<(&'static str, &'static str)> {
    match (kind.group.as_str(), kind.plural.as_str()) {
        ("", "pods") => vec![
            ("create", "exec"),
            ("get", "log"),
            ("create", "portforward"),
            ("create", "eviction"),
        ],
        ("apps", "deployments" | "statefulsets" | "replicasets") => vec![("update", "scale")],
        _ => vec![],
    }
}
