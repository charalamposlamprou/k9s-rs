//! `:config`: the settings in effect for the current context, and where
//! each one comes from, as a document view (search, wrap, fullscreen).

use super::{App, Effect, ObjectRef, ServerVersion, TextKind, TextView, View};
use crate::config::{GuardRule, Guardrail};
use crate::model::registry::ResourceKind;

impl App {
    pub(super) fn open_config(&mut self) -> Vec<Effect> {
        let lines = self.config_lines();
        // The view has no object; the kind only gives the target a shape.
        let kind = ResourceKind {
            group: String::new(),
            version: String::new(),
            kind: "Config".into(),
            plural: "config".into(),
            singular: "config".into(),
            short_names: Vec::new(),
            namespaced: false,
            verbs: Vec::new(),
        };
        let id = self.next_id();
        self.views.push(View::Text(TextView {
            id,
            target: ObjectRef { kind, namespace: None, name: "config".into() },
            what: TextKind::Config,
            lines,
            loading: false,
            error: None,
            top: 0,
            height: 20,
            wrap: false,
            search: None,
            reveal_match: false,
        }));
        Vec::new()
    }

    fn config_lines(&self) -> Vec<String> {
        let file = match (&self.config_path, self.config_exists) {
            (Some(p), true) => p.display().to_string(),
            (Some(p), false) => format!("{} (not created yet)", p.display()),
            (None, _) => "(none: neither HOME nor XDG_CONFIG_HOME is set)".into(),
        };
        let context = if self.server_version == ServerVersion::NoContext {
            "(none picked yet)".to_string()
        } else {
            self.info.context.clone()
        };
        let mut lines = vec![format!("file     {file}"), format!("context  {context}"), String::new()];
        let explained = self.config.explain(&context, self.cli_readonly);
        let width = explained.iter().map(|e| e.key.len()).max().unwrap_or(0);
        let value = explained.iter().map(|e| e.value.chars().count()).max().unwrap_or(0);
        for e in &explained {
            lines.push(format!("{:<width$}  {:<value$}  ({})", e.key, e.value, e.source.describe()));
        }
        lines.push(String::new());
        lines.push("aliases".into());
        if self.config.aliases.is_empty() {
            lines.push("  (none)".into());
        }
        lines.extend(self.config.aliases.iter().map(|(name, to)| format!("  {name} = {to}")));
        lines.push(String::new());
        lines.push("guardrails".into());
        if self.config.guardrails.is_empty() {
            lines.push("  (none)".into());
        }
        lines.extend(self.config.guardrails.iter().enumerate().map(|(i, g)| format!("  #{} {}", i + 1, guardrail(g))));
        lines
    }
}

/// "deny delete, kill on contexts *prod*, namespaces kube-*: reason".
fn guardrail(g: &Guardrail) -> String {
    let rule = match g.rule {
        GuardRule::Deny => "deny",
        GuardRule::TypeName => "type the name for",
    };
    let list = |label: &str, items: Vec<&str>| (!items.is_empty()).then(|| format!("{label} {}", items.join(", ")));
    let actions = g.actions.iter().map(|a| format!("{a:?}").to_lowercase()).collect::<Vec<_>>();
    let actions = if actions.is_empty() { "any action".to_string() } else { actions.join(", ") };
    let scopes: Vec<String> = [
        list("contexts", g.contexts.iter().map(String::as_str).collect()),
        list("namespaces", g.namespaces.iter().map(String::as_str).collect()),
        list("resources", g.resources.iter().map(String::as_str).collect()),
    ]
    .into_iter()
    .flatten()
    .collect();
    let mut out = format!("{rule} {actions}");
    if !scopes.is_empty() {
        out.push_str(&format!(" on {}", scopes.join("; ")));
    }
    if let Some(reason) = &g.reason {
        out.push_str(&format!(": {reason}"));
    }
    out
}
