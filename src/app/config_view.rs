//! `:config`: the settings in effect for the current context, and where
//! each one comes from, as a document view (search, wrap, fullscreen).

use super::command::{CanIArgs, NsArg};
use super::{App, Effect, ObjectRef, ServerVersion, TableMode, TextKind, TextView, View, alias_warnings};
use crate::config::{Config, GuardRule, Guardrail, Settings};
use crate::model::access;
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
            app: None,
            what: TextKind::Config,
            lines,
            loading: false,
            error: None,
            top: 0,
            height: 20,
            wrap: false,
            search: None,
            reveal_match: false,
            helm: None,
        }));
        Vec::new()
    }

    /// `:whatsnew`: the changelog compiled into the binary, as a document view.
    pub(super) fn open_whats_new(&mut self) -> Vec<Effect> {
        let notes = crate::model::changelog::parse(self.changelog);
        let lines = crate::model::changelog::lines(&notes, self.version);
        let kind = ResourceKind {
            group: String::new(),
            version: String::new(),
            kind: "WhatsNew".into(),
            plural: "whatsnew".into(),
            singular: "whatsnew".into(),
            short_names: Vec::new(),
            namespaced: false,
            verbs: Vec::new(),
        };
        let id = self.next_id();
        self.views.push(View::Text(TextView {
            id,
            target: ObjectRef { kind, namespace: None, name: "whatsnew".into() },
            app: None,
            what: TextKind::WhatsNew,
            lines,
            loading: false,
            error: None,
            top: 0,
            height: 20,
            wrap: false,
            search: None,
            reveal_match: false,
            helm: None,
        }));
        Vec::new()
    }

    /// `:can-i`: the table of what the user may do with the kind on top
    /// (in its namespace), or one answer for `:can-i <verb> <resource> [ns]`.
    /// An access review is not a change, so read-only mode allows it.
    pub(super) fn open_can_i(&mut self, args: Option<CanIArgs>) -> Result<Vec<Effect>, String> {
        let Some(args) = args else {
            let top = match self.top() {
                Some(View::Table(t)) if t.mode == TableMode::Resource => Some((t.kind.clone(), t.namespace.clone())),
                _ => None,
            };
            let (kind, namespace) =
                top.ok_or(":can-i <verb> <resource> [<namespace>|all], or :can-i on a resource's table")?;
            let checks = access::checks(&kind, namespace.as_deref());
            let name = access::scope(&kind, None, namespace.as_deref());
            let id = self.next_id();
            let target = ObjectRef { kind: can_i_kind(), namespace: None, name };
            self.views.push(View::Text(TextView {
                id,
                target,
                app: None,
                what: TextKind::CanI,
                lines: Vec::new(),
                loading: true,
                error: None,
                top: 0,
                height: 20,
                wrap: false,
                search: None,
                reveal_match: false,
                helm: None,
            }));
            return Ok(vec![Effect::CanI { view: id, checks }]);
        };
        let (name, subresource) = match args.resource.split_once('/') {
            Some((name, sub)) if !sub.is_empty() => (name, Some(sub.to_owned())),
            _ => (args.resource.as_str(), None),
        };
        let kind = self.registry.lookup(name).ok_or_else(|| format!("unknown resource {name:?}"))?.clone();
        if !access::is_verb(&args.verb) {
            return Err(format!("{:?} isn't a verb: a lowercase word like get, delete, use or bind", args.verb));
        }
        let namespace = match args.namespace {
            Some(NsArg::All) => None,
            Some(NsArg::Named(ns)) => Some(ns),
            None => self.namespace.clone(),
        };
        let namespace = namespace.filter(|_| kind.namespaced);
        let what = access::scope(&kind, subresource.as_deref(), namespace.as_deref());
        let check = access::Check {
            verb: args.verb,
            group: kind.group.clone(),
            resource: kind.plural.clone(),
            subresource,
            namespace,
        };
        Ok(vec![Effect::CanIAsk { check, what }])
    }

    /// The config file was edited and saved: its settings for this context
    /// apply at once (aliases, guardrails, the pill, the skin, read-only),
    /// in place. A read-only change is set on the same cluster client, so
    /// the views, the namespace, port-forwards and running actions stay.
    pub fn reload_config(&mut self, config: Config, mut warnings: Vec<String>, help_updated: bool) -> Vec<Effect> {
        let aliases: Vec<_> = config.aliases.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        warnings.extend(alias_warnings(&aliases));
        let connected = self.server_version != ServerVersion::NoContext;
        let settings = if connected {
            config.settings_for(&self.info.context, self.cli_readonly)
        } else {
            // No context yet: the top level, as at a picker start.
            Settings {
                readonly: self.cli_readonly,
                skin: config.skin.unwrap_or_default(),
                aliases,
                guardrails: config.guardrails.clone(),
                pvc_browser_image: config
                    .pvc_browser_image
                    .clone()
                    .unwrap_or_else(|| crate::config::PVC_BROWSER_IMAGE.into()),
                pvc_browser_root: config.pvc_browser_root.unwrap_or(false),
                ..Settings::default()
            }
        };
        let was_readonly = self.readonly;
        self.config = config;
        self.config_exists = true;
        self.apply_settings(settings);
        if self.switch_pending {
            self.reloaded_mid_switch = true;
        }
        let mut effects = vec![Effect::SetSkin(self.settings.skin)];
        if connected && self.readonly != was_readonly {
            // `settings_for` already keeps `--readonly` on; and so does the cluster.
            effects.push(Effect::SetClusterReadonly(self.readonly || self.cli_readonly));
        }
        let rows = self.context_rows();
        for view in &mut self.views {
            if let View::Table(t) = view
                && t.mode == TableMode::Contexts
            {
                t.model.set_rows(rows.clone());
            }
        }
        self.refresh_config_view();
        match warnings.split_first() {
            None if help_updated => self.flash_info("config saved; its help comments were updated"),
            None => self.flash_info("config reloaded"),
            Some((first, rest)) => {
                let more = if rest.is_empty() { String::new() } else { format!(" (+{} more)", rest.len()) };
                let help = if help_updated { " (help comments updated)" } else { "" };
                self.flash_warn(format!("{first}{more}{help}"));
            }
        }
        effects
    }

    /// Rebuilds an open `:config` view in place.
    pub(super) fn refresh_config_view(&mut self) {
        let lines = self.config_lines();
        for view in &mut self.views {
            if let View::Text(t) = view
                && t.what == TextKind::Config
            {
                t.lines = lines.clone();
                if let Some(raw) = t.search.as_ref().map(|s| s.raw.clone()) {
                    t.set_search(&raw);
                }
                t.scroll(0);
            }
        }
    }

    fn config_lines(&self) -> Vec<String> {
        let file = match (&self.config_path, self.config_exists) {
            (Some(p), true) => p.display().to_string(),
            (Some(p), false) => format!("{} (not created yet)", p.display()),
            (None, _) => "(none: neither HOME nor XDG_CONFIG_HOME is set)".into(),
        };
        // Before a context is picked only the top level applies, as in the
        // app: no section is matched against a name that isn't one.
        let (context, explained) = if self.server_version == ServerVersion::NoContext {
            let top = Config { contexts: Vec::new(), ..self.config.clone() };
            ("(none picked yet)".to_string(), top.explain("", self.cli_readonly))
        } else {
            (self.info.context.clone(), self.config.explain(&self.info.context, self.cli_readonly))
        };
        let mut lines = vec![format!("file     {file}")];
        if let Some(kept) = &self.kept_edit {
            lines.push(format!("kept edit: {}", kept.display()));
        }
        lines.push(format!("context  {context}"));
        if let Some(v) = &self.newer_release {
            lines.push(format!("newer release: {v} — brew upgrade k9s-rs"));
        }
        if self.config.old_badge_keys {
            lines.push("badge and badge_color are no longer used; you can remove them".into());
        }
        lines.push(String::new());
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

/// The kind a `:can-i` view's target carries; it has no object.
fn can_i_kind() -> ResourceKind {
    ResourceKind {
        group: String::new(),
        version: String::new(),
        kind: "CanI".into(),
        plural: "can-i".into(),
        singular: "can-i".into(),
        short_names: Vec::new(),
        namespaced: false,
        verbs: Vec::new(),
    }
}
