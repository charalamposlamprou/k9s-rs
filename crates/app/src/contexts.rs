//! `:ctx`: the kubeconfig's contexts, read each time they are shown, and
//! deleting one.

use model::feed::{ListedContext, Removal};
use model::kinds::KindInfo;
use model::table::{Row, Table};

use crate::actions::{Action, Dialog, is_production};
use crate::guard::{self, Verdict};
use crate::{App, Effect, Settings, Source, TableView, View};

impl App {
    pub(crate) fn open_contexts(&mut self) -> Vec<Effect> {
        let mut table = self.contexts_table();
        table.select(&self.info.context.clone());
        self.leave();
        let mut effects = self.clear_stack();
        self.stack.push(View::Table(TableView {
            source: Source::Contexts,
            table,
            stale: None,
            stale_since: None,
            extras: Vec::new(),
            aux_watch: None,
            loading: false,
        }));
        self.resize_viewports();
        effects.push(Effect::Contexts);
        effects
    }

    fn contexts_table(&self) -> Table {
        // An ALIAS column when any context is shown by another name, and an
        // ENTRY one when some aren't contexts in the kubeconfig.
        let aliased = self.contexts.iter().any(|c| self.context_label(c) != *c);
        let paired = !self.pairs.is_empty();
        let columns = [("NAME", true), ("ALIAS", aliased), ("ENTRY", paired), ("CURRENT", true)];
        let shown = |cells: [String; 4]| -> Vec<String> {
            let cells = cells.into_iter().zip(columns).filter(|(_, (_, shown))| *shown);
            cells.map(|(cell, _)| cell).collect()
        };
        let mut table = Table::new(shown(columns.map(|(name, _)| name.to_string())));
        let row = |c: &String| {
            let current = if *c == self.info.context && self.connected { "*" } else { "" };
            let entry = if self.pairs.contains(c) { "cluster + user" } else { "context" };
            let cells = [c.clone(), self.context_label(c), entry.into(), current.into()];
            Row::new(c.clone(), None, c.clone(), shown(cells))
        };
        table.apply(self.contexts.iter().map(row).collect(), &[]);
        table
    }

    pub(crate) fn contexts_event(
        &mut self,
        result: Result<Vec<ListedContext>, String>,
    ) -> Vec<Effect> {
        let wanted = self.wanted_context.take();
        match result {
            Ok(all) => {
                self.pairs = all.iter().filter(|c| c.pair).map(|c| c.name.clone()).collect();
                self.contexts = all.into_iter().map(|c| c.name).collect();
            }
            // Those known stay.
            Err(e) => {
                self.flash_warn(e);
                return vec![];
            }
        }
        if let Some(name) = wanted {
            if self.contexts.contains(&name) {
                return self.switch_context(name);
            }
            self.flash_error(format!("no context named {name:?}"));
        }
        let mut table = self.contexts_table();
        let shown = self.stack.iter_mut().find_map(|v| match v {
            View::Table(t) if matches!(t.source, Source::Contexts) => Some(t),
            _ => None,
        });
        if let Some(view) = shown {
            // The cursor stays on its context, the filter stays.
            table.set_filter(view.table.filter_text());
            if let Some(row) = view.table.selected() {
                table.select(&row.uid);
            }
            view.table = table;
            self.resize_viewports();
        }
        vec![]
    }

    /// The config's word on the contexts there are now.
    pub(crate) fn context_rules(&mut self, rules: Settings) {
        self.readonly_contexts = rules.readonly_contexts;
        self.context_namespaces = rules.context_namespaces;
        self.context_labels = rules.context_labels;
        self.context_skins = rules.context_skins;
    }

    /// `ctrl-d` on a context: asks what goes with it.
    pub(crate) fn ask_delete_context(&mut self) -> Vec<Effect> {
        // A context marked read-only in the config is no reason: the
        // kubeconfig isn't the cluster.
        if self.always_readonly {
            self.flash_warn("read-only: no context is deleted".into());
            return vec![];
        }
        let Some(table) = self.top_table().map(|t| &t.table) else { return vec![] };
        if table.marked().next().is_some() {
            self.flash_warn("contexts are deleted one at a time: ctrl-\\ clears the marks".into());
            return vec![];
        }
        let Some(name) = table.selected().map(|r| r.name.clone()) else { return vec![] };
        vec![Effect::ContextRemoval { name }]
    }

    pub(crate) fn removal_event(&mut self, name: String, result: Result<Removal, String>) {
        let here = |t: &TableView| {
            matches!(t.source, Source::Contexts)
                && t.table.selected().is_some_and(|r| r.name == name)
        };
        // Moved on since.
        if self.dialog.is_some() || !self.top_table().is_some_and(here) {
            return;
        }
        let removal = match result {
            Ok(removal) => removal,
            Err(e) => return self.flash_error(e),
        };
        let what = if removal.context.is_some() { "context" } else { "cluster and user" };
        let mut lines = vec![format!("Delete {what} {name} from the kubeconfig?")];
        for (kind, entry) in [("cluster", &removal.cluster), ("user", &removal.user)] {
            match entry {
                Some(entry) => lines.push(format!("  and its {kind} {entry}")),
                None => lines.push(format!("  its {kind} stays (used elsewhere, or not there)")),
            }
        }
        lines.push("The cluster itself isn't touched. A copy of the file is kept.".into());
        if name == self.info.context && self.connected {
            lines.push("It is the one in use: k9s-rs stays connected until you switch.".into());
        }
        let mut expect = is_production(&name).then(|| name.clone());
        if expect.is_some() {
            lines.push(String::new());
            lines.push(format!("{name} is a production context. Type its name to confirm."));
        }
        let kind = KindInfo {
            group: String::new(),
            version: "v1".into(),
            kind: "Context".into(),
            plural: "contexts".into(),
            short_names: vec!["ctx".into()],
            namespaced: false,
            verbs: vec![],
            subresources: vec![],
        };
        match guard::check(&self.guardrails, "delete", &name, &kind, &[None]) {
            Verdict::Allow => {}
            Verdict::Deny(why) => {
                return self.flash_error(format!("blocked by guardrail: {why}"));
            }
            Verdict::TypeName(why) => {
                lines.push(format!("Guardrail: {why}. Type {name} to confirm."));
                expect = Some(name.clone());
            }
        }
        self.dialog = Some(Dialog {
            title: "Delete".into(),
            lines,
            action: Action::DeleteContext { name, removal },
            expect,
            number: false,
            ports: false,
            input: String::new(),
            prefilled: false,
            guard: None,
        });
    }
}
