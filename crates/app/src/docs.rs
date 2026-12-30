//! `:config` and `:whatsnew`: documents about k9s-rs itself.

use model::table::format_age;

use crate::{App, Effect, Flash, Level, NOTICE_TICKS, Settings, TextKind, TextView, View};

/// What the config file says, for `:config`. The binary reads the file;
/// the app says what is in effect for the context it is on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ConfigInfo {
    pub path: Option<String>,
    pub exists: bool,
    /// When the file was last read again while running (unix seconds).
    pub reloaded: Option<i64>,
    /// Why the file as it is now isn't in effect.
    pub reload_error: Option<String>,
    /// `--readonly` on the command line.
    pub cli_readonly: bool,
    pub readonly: bool,
    pub namespace: Option<String>,
    pub view: Option<String>,
    pub favourites: Vec<String>,
    /// Each context section, described (`context 1 (match = "*prod*")
    /// readonly, alias payments`).
    pub sections: Vec<String>,
    /// For each known context, what its sections set and which set it.
    pub per_context: std::collections::HashMap<String, ContextInfo>,
    pub aliases: Vec<(String, String)>,
    /// Each guardrail, described.
    pub guardrails: Vec<String>,
    /// The skin's colour names.
    pub skin: Vec<String>,
}

/// One context's settings from its sections: each value and where it came
/// from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ContextInfo {
    pub readonly: Option<(bool, String)>,
    pub namespace: Option<(String, String)>,
    pub alias: Option<(String, String)>,
}

impl ConfigInfo {
    /// The document for `context`, as of `now`.
    pub fn lines(&self, context: &str, now: i64) -> Vec<String> {
        let mut out = Vec::new();
        match (&self.path, self.exists) {
            (Some(path), true) => out.push(format!("Config file: {path}")),
            (Some(path), false) => out.push(format!("Config file: {path} (not created yet)")),
            (None, _) => out.push("Config file: none (no home directory)".into()),
        }
        if let Some(at) = self.reloaded {
            out.push(format!("Reloaded {} ago", format_age(now - at)));
        }
        if let Some(e) = &self.reload_error {
            out.push(format!("Not reloaded: {e}"));
            out.push("What follows is from before; fix the file to apply it.".into());
        }
        out.push(String::new());
        out.push(format!("In effect for context {context}"));
        let section = self.per_context.get(context).cloned().unwrap_or_default();
        let (readonly, from) = if self.cli_readonly {
            (true, "--readonly".to_string())
        } else if self.readonly {
            // No context section lifts it.
            (true, "top level".into())
        } else if let Some((ro, from)) = section.readonly.clone() {
            (ro, from)
        } else {
            (false, "default".into())
        };
        let row = |key: &str, value: String, from: &str| format!("  {key:<12} {value:<24} {from}");
        out.push(row("readonly", readonly.to_string(), &from));
        if let Some((alias, from)) = &section.alias {
            out.push(row("alias", alias.clone(), from));
        }
        let (ns, from) = match (section.namespace.clone(), &self.namespace) {
            (Some((ns, from)), _) => (ns, from),
            (None, Some(ns)) => (ns.clone(), "top level".into()),
            (None, None) => ("(last used, else the kubeconfig's)".into(), "default".into()),
        };
        out.push(row("namespace", ns, &from));
        let (view, from) = match &self.view {
            Some(v) => (v.clone(), "top level"),
            None => ("pods".to_string(), "default"),
        };
        out.push(row("view", view, from));
        let (favs, from) = if self.favourites.is_empty() {
            ("(none)".to_string(), "default")
        } else {
            (self.favourites.join(", "), "top level")
        };
        out.push(row("favourites", favs, from));
        if !self.sections.is_empty() {
            out.push(String::new());
            out.push("Context sections".into());
            out.extend(self.sections.iter().map(|s| format!("  {s}")));
        }
        out.push(String::new());
        out.push("Aliases".into());
        if self.aliases.is_empty() {
            out.push("  (none)".into());
        }
        out.extend(self.aliases.iter().map(|(a, t)| format!("  {a} = {t}")));
        out.push(String::new());
        out.push("Guardrails".into());
        if self.guardrails.is_empty() {
            out.push("  (none)".into());
        }
        out.extend(self.guardrails.iter().map(|g| format!("  {g}")));
        out.push(String::new());
        out.push("Skin".into());
        out.push(if self.skin.is_empty() {
            "  (default colours)".into()
        } else {
            format!("  {}", self.skin.join(", "))
        });
        out.push(String::new());
        out.push("e edits the file; changes apply when it is saved.".into());
        out
    }
}

/// What changed in each version, newest first, from the CHANGELOG compiled
/// in; the running version marked.
pub fn whatsnew(changelog: &str, version: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut in_version = false;
    for line in changelog.lines() {
        if let Some(rest) = line.strip_prefix("## [") {
            let (v, date) = rest.split_once(']').unwrap_or((rest, ""));
            in_version = v != "Unreleased";
            if in_version {
                if !out.is_empty() {
                    out.push(String::new());
                }
                let date = date.trim_start_matches(" - ").trim();
                let current = if v == version { " (current)" } else { "" };
                out.push(format!("{v}{current}  {date}").trim_end().to_string());
            }
            continue;
        }
        if in_version && !line.trim().is_empty() {
            out.push(match line.strip_prefix("### ") {
                Some(heading) => format!("  {heading}"),
                None => format!("    {line}"),
            });
        }
    }
    if out.is_empty() {
        out.push("No release notes in this build.".into());
    }
    out
}

/// `0.7.2` as numbers, to tell an upgrade from a downgrade.
pub fn version_tuple(v: &str) -> Vec<u64> {
    v.trim_start_matches('v').split('.').map(|p| p.parse().unwrap_or(0)).collect()
}

impl App {
    fn config_lines(&self) -> Vec<String> {
        let mut lines = self.config_info.lines(&self.info.context, self.now);
        if let Some(newer) = &self.newer {
            lines.insert(1, format!("Newer release: v{newer} — brew upgrade k9s-rs"));
        }
        lines
    }

    pub(crate) fn open_config(&mut self) -> Vec<Effect> {
        let lines = self.config_lines();
        self.push_document(TextKind::Config, lines);
        vec![]
    }

    /// `:config`, when it is open, kept up to date.
    pub(crate) fn refresh_config_view(&mut self) {
        if !matches!(self.top(), Some(View::Text(t)) if t.kind == TextKind::Config) {
            return;
        }
        let lines = self.config_lines();
        if let Some(View::Text(t)) = self.stack.last_mut() {
            t.replace_lines(lines);
        }
    }

    /// The config file changed. A bad one changes nothing. A good one
    /// applies at once: views, the namespace and port-forwards stay as they
    /// are, and `--readonly` holds.
    pub(crate) fn config_event(&mut self, settings: Result<Box<Settings>, String>) {
        let settings = match settings {
            Ok(settings) => *settings,
            Err(e) => {
                self.flash = Some(Flash {
                    text: format!("Config not reloaded: {e}"),
                    level: Level::Error,
                    expires: self.ticks + NOTICE_TICKS,
                });
                self.config_info.reload_error = Some(e);
                self.refresh_config_view();
                return;
            }
        };
        let (was_readonly, skin) = (self.readonly, self.configured_skin());
        self.always_readonly = self.cli_readonly || settings.readonly;
        self.readonly_contexts = settings.readonly_contexts;
        self.readonly = self.always_readonly || self.readonly_contexts.contains(&self.info.context);
        let stricter = (self.readonly && !was_readonly) || self.guardrails != settings.guardrails;
        self.guardrails = settings.guardrails;
        self.registry.set_aliases(settings.aliases.clone());
        self.aliases = settings.aliases;
        // One given on the command line stays unless the config's changed.
        if let Some(view) = settings.view.filter(|v| self.config_info.view.as_ref() != Some(v)) {
            self.default_view = view;
        }
        for ns in settings.favourites {
            if !self.lacks_namespace(&ns)
                && !self.favourites.contains(&ns)
                && self.favourites.len() < crate::MAX_FAVOURITES
            {
                self.favourites.push(ns);
            }
        }
        self.context_namespaces = settings.context_namespaces;
        self.context_labels = settings.context_labels;
        self.context_skins = settings.context_skins;
        self.default_skin = settings.skin;
        // One picked with `:skin` stays unless the config's own changed.
        if self.configured_skin() != skin {
            self.skin = self.configured_skin();
        }
        self.config_info = ConfigInfo {
            cli_readonly: self.cli_readonly,
            reloaded: Some(self.now),
            ..settings.info
        };
        // What was asked under the old rules is asked again under the new.
        let dropped = stricter && self.drop_questions();
        match settings.warning {
            Some(warning) => self.flash_warn(format!("Config reloaded; {warning}")),
            None if dropped => {
                self.flash_warn("Config reloaded; ask again: the rules changed".into())
            }
            None => self.flash_info("Config reloaded".into()),
        }
        self.refresh_config_view();
    }

    pub(crate) fn open_whatsnew(&mut self) -> Vec<Effect> {
        let lines = whatsnew(&self.changelog, &self.version);
        self.push_document(TextKind::WhatsNew, lines);
        vec![]
    }

    fn push_document(&mut self, kind: TextKind, lines: Vec<String>) {
        let id = self.next_id();
        let mut view = TextView::empty(id, kind);
        view.loading = false;
        view.lines = lines;
        self.stack.push(View::Text(view));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_says_where_each_setting_comes_from() {
        let info = ConfigInfo {
            path: Some("/home/u/.config/k9s-rs/config.toml".into()),
            exists: true,
            namespace: Some("shop".into()),
            per_context: [(
                "prod".to_string(),
                ContextInfo {
                    readonly: Some((true, "[contexts.\"prod\"]".into())),
                    namespace: Some(("payments".into(), "[contexts.\"prod\"]".into())),
                    alias: None,
                },
            )]
            .into(),
            aliases: vec![("dp".into(), "deployments".into())],
            ..ConfigInfo::default()
        };
        let prod = info.lines("prod", 0);
        assert!(
            prod.iter().any(|l| l.starts_with("  readonly") && l.ends_with("[contexts.\"prod\"]")),
            "{prod:#?}"
        );
        assert!(prod.iter().any(|l| l.contains("payments") && l.ends_with("[contexts.\"prod\"]")));
        let dev = info.lines("dev", 0);
        assert!(
            dev.iter().any(|l| l.starts_with("  readonly")
                && l.contains("false")
                && l.ends_with("default"))
        );
        assert!(dev.iter().any(|l| l.contains("shop") && l.ends_with("top level")));
        assert!(dev.contains(&"  dp = deployments".to_string()));
        let missing = ConfigInfo { path: Some("/x/config.toml".into()), ..ConfigInfo::default() };
        assert_eq!(missing.lines("dev", 0)[0], "Config file: /x/config.toml (not created yet)");
    }

    #[test]
    fn whatsnew_lists_versions_newest_first_and_marks_the_running_one() {
        let changelog = "# Changelog\n\n## [Unreleased]\n\n### Added\n- soon\n\n## [0.2.0] - 2026-12-26\n\n### Added\n- `X` explains\n\n## [0.1.0] - 2026-12-25\n\n### Fixed\n- a bug\n";
        assert_eq!(
            whatsnew(changelog, "0.2.0"),
            [
                "0.2.0 (current)  2026-12-26",
                "  Added",
                "    - `X` explains",
                "",
                "0.1.0  2026-12-25",
                "  Fixed",
                "    - a bug"
            ]
        );
    }

    #[test]
    fn versions_compare_as_numbers() {
        assert!(version_tuple("0.10.0") > version_tuple("0.9.9"));
        assert!(version_tuple("v1.0.0") > version_tuple("0.99.0"));
    }
}
