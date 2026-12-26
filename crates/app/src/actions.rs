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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    pub title: String,
    pub lines: Vec<String>,
    pub action: Action,
    /// What must be typed to confirm, in a production context.
    pub expect: Option<String>,
    pub input: String,
}

impl Dialog {
    /// Whether Enter would go ahead.
    pub fn ready(&self) -> bool {
        self.expect.as_ref().is_none_or(|e| self.input == *e)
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
            input: String::new(),
        });
        vec![]
    }

    pub(crate) fn dialog_key(&mut self, key: Key) -> Vec<Effect> {
        let Some(dialog) = self.dialog.as_mut() else { return vec![] };
        let typed = dialog.expect.is_some();
        match key.code {
            Code::Esc => self.dialog = None,
            Code::Char('n') if !typed => self.dialog = None,
            Code::Enter | Code::Char('y') if !typed || key.code == Code::Enter => {
                if !dialog.ready() {
                    return vec![];
                }
                let dialog = self.dialog.take().expect("dialog is open");
                return self.run_action(dialog.action);
            }
            Code::Backspace if typed => {
                dialog.input.pop();
            }
            Code::Char(c) if typed && !key.ctrl => dialog.input.push(c),
            _ => {}
        }
        vec![]
    }

    fn run_action(&mut self, action: Action) -> Vec<Effect> {
        let id = self.next_id();
        match action {
            Action::Delete(objects) => {
                if let Some(View::Table(view)) = self.stack.last_mut() {
                    view.table.clear_marks();
                }
                vec![Effect::Delete { id, objects }]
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
            input: "web-".into(),
        };
        assert!(!d.ready());
        d.input.push('1');
        assert!(d.ready());
        d.expect = None;
        assert!(d.ready());
    }
}
