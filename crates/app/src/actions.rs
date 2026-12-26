//! Changing the cluster. Every action asks first in a dialog; in a context
//! whose name says "prod" the answer has to be typed out. Read-only contexts
//! never get as far as the dialog.

use model::feed::ObjectRef;

use crate::keys::{Code, Key};
use crate::{App, Effect, Id, Source, View};

/// What a dialog will do when confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Delete(Vec<ObjectRef>),
    /// The replica count is the dialog's input.
    Scale(ObjectRef),
    Restart(ObjectRef),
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
    pub input: String,
    /// The input is the prefilled value: the first digit typed replaces it
    /// rather than adding to it.
    pub prefilled: bool,
}

impl Dialog {
    /// Whether Enter would go ahead.
    pub fn ready(&self) -> bool {
        if self.number {
            return self.input.parse::<u32>().is_ok();
        }
        self.expect.as_ref().is_none_or(|e| self.input == *e)
    }

    /// The dialog has an input line: typed confirmations and numbers.
    pub fn typed(&self) -> bool {
        self.expect.is_some() || self.number
    }

    /// Deletes something: drawn in the error colour.
    pub fn destructive(&self) -> bool {
        matches!(self.action, Action::Delete(_))
    }

    /// The label of the go-ahead key.
    pub fn verb(&self) -> &str {
        &self.title
    }
}

/// Contexts that ask for the name to be typed.
pub fn is_production(context: &str) -> bool {
    context.to_lowercase().contains("prod")
}

/// Most names a bulk dialog lists.
const LISTED: usize = 5;

impl App {
    /// `ctrl-d`: delete the marked rows, or the selected one.
    pub(crate) fn ask_delete(&mut self) -> Vec<Effect> {
        let Some(View::Table(view)) = self.stack.last() else { return vec![] };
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
        let (mut lines, expect) = if let [one] = objects.as_slice() {
            let line = format!("Delete {singular} {}?", path(one));
            (vec![line], production.then(|| one.name.clone()))
        } else {
            let mut lines = vec![format!("Delete {} {}?", objects.len(), kind.plural)];
            lines.extend(objects.iter().take(LISTED).map(|o| format!("  {}", path(o))));
            if objects.len() > LISTED {
                lines.push(format!("  and {} more", objects.len() - LISTED));
            }
            (lines, production.then(|| objects.len().to_string()))
        };
        if let Some(expect) = &expect {
            lines.push(String::new());
            lines.push(format!(
                "{} is a production context. Type {expect} to confirm.",
                self.info.context
            ));
        }
        self.dialog = Some(Dialog {
            title: "Delete".into(),
            lines,
            action: Action::Delete(objects),
            expect,
            number: false,
            input: String::new(),
            prefilled: false,
        });
        vec![]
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
            input: String::new(),
            prefilled: false,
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
            input: current.to_string(),
            prefilled: true,
        });
        vec![]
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
                let dialog = self.dialog.take().expect("dialog is open");
                return self.run_action(dialog);
            }
            Code::Backspace if typed => {
                dialog.prefilled = false;
                dialog.input.pop();
            }
            Code::Char(c) if dialog.number && !c.is_ascii_digit() => {}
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
        match dialog.action {
            Action::Delete(objects) => {
                if let Some(View::Table(view)) = self.stack.last_mut() {
                    view.table.clear_marks();
                }
                vec![Effect::Delete { id, objects }]
            }
            Action::Restart(object) => vec![Effect::Restart { id, object }],
            Action::Scale(object) => {
                let replicas = dialog.input.parse().expect("ready() checked the number");
                vec![Effect::Scale { id, object, replicas }]
            }
        }
    }

    pub(crate) fn done_event(&mut self, _id: Id, result: Result<String, String>) {
        match result {
            Ok(message) => self.flash_info(message),
            Err(message) => self.flash_error(message),
        }
    }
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
            input: "web-".into(),
            prefilled: false,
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
    fn desired_replicas_from_the_columns() {
        let v = |c: &[&str]| c.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(desired_replicas(&v(&["NAME", "READY"]), &v(&["web", "1/3"])), Some(3));
        assert_eq!(desired_replicas(&v(&["NAME", "DESIRED"]), &v(&["rs", "2"])), Some(2));
        assert_eq!(desired_replicas(&v(&["NAME"]), &v(&["x"])), None);
    }
}
