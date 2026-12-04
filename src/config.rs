//! The config file: our own TOML schema, parsed and validated at startup.
//!
//! A broken file is a startup error; unknown keys are only warned about, so
//! a newer config still loads on an older build. [`Config::settings_for`]
//! folds the file and the command line into the settings for one context.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

const TOP_KEYS: &[&str] = &["default_namespace", "default_view", "readonly", "skin", "aliases", "context", "guardrail"];
const CONTEXT_KEYS: &[&str] = &["match", "readonly", "skin", "default_namespace"];
const GUARDRAIL_KEYS: &[&str] = &["contexts", "namespaces", "resources", "actions", "deny", "confirm", "reason"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Skin {
    #[default]
    Auto,
    Dark,
    Light,
    HighContrast,
}

impl Skin {
    pub fn parse(name: &str) -> Option<Skin> {
        Some(match name {
            "auto" => Skin::Auto,
            "dark" => Skin::Dark,
            "light" => Skin::Light,
            "high-contrast" => Skin::HighContrast,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Skin::Auto => "auto",
            Skin::Dark => "dark",
            Skin::Light => "light",
            Skin::HighContrast => "high-contrast",
        }
    }
}

/// What a guardrail can apply to. Not `Action`: that is the app keymap's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardAction {
    Delete,
    Kill,
    Edit,
    Shell,
    Scale,
    Restart,
    Cordon,
    Drain,
    Trigger,
    Rollback,
}

impl GuardAction {
    pub fn parse(name: &str) -> Option<GuardAction> {
        Some(match name {
            "delete" => GuardAction::Delete,
            "kill" => GuardAction::Kill,
            "edit" => GuardAction::Edit,
            "shell" => GuardAction::Shell,
            "scale" => GuardAction::Scale,
            "restart" => GuardAction::Restart,
            "cordon" => GuardAction::Cordon,
            "drain" => GuardAction::Drain,
            "trigger" => GuardAction::Trigger,
            "rollback" => GuardAction::Rollback,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuardRule {
    /// Block the action.
    Deny,
    /// Ask for the object's name to be typed.
    TypeName,
}

/// One `[[guardrail]]`. Empty lists mean "any"; entries are globs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guardrail {
    pub contexts: Vec<String>,
    pub namespaces: Vec<String>,
    pub resources: Vec<String>,
    pub actions: Vec<GuardAction>,
    pub rule: GuardRule,
    pub reason: Option<String>,
}

/// One `[[context]]` section.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContextSection {
    pub pattern: String,
    pub readonly: Option<bool>,
    pub skin: Option<Skin>,
    pub default_namespace: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    pub default_namespace: Option<String>,
    pub default_view: Option<String>,
    pub readonly: Option<bool>,
    pub skin: Option<Skin>,
    pub aliases: BTreeMap<String, String>,
    pub contexts: Vec<ContextSection>,
    pub guardrails: Vec<Guardrail>,
}

/// The effective settings for one context.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Settings {
    pub readonly: bool,
    pub default_namespace: Option<String>,
    pub default_view: Option<String>,
    pub skin: Skin,
    pub aliases: Vec<(String, String)>,
    pub guardrails: Vec<Guardrail>,
}

#[derive(Deserialize)]
struct RawConfig {
    default_namespace: Option<String>,
    default_view: Option<String>,
    readonly: Option<bool>,
    skin: Option<String>,
    #[serde(default)]
    aliases: BTreeMap<String, String>,
    #[serde(default)]
    context: Vec<RawContext>,
    #[serde(default)]
    guardrail: Vec<RawGuardrail>,
}

#[derive(Deserialize)]
struct RawContext {
    #[serde(rename = "match")]
    pattern: String,
    readonly: Option<bool>,
    skin: Option<String>,
    default_namespace: Option<String>,
}

#[derive(Deserialize)]
struct RawGuardrail {
    #[serde(default)]
    contexts: Vec<String>,
    #[serde(default)]
    namespaces: Vec<String>,
    #[serde(default)]
    resources: Vec<String>,
    #[serde(default)]
    actions: Vec<String>,
    deny: Option<bool>,
    confirm: Option<String>,
    reason: Option<String>,
}

fn parse_skin(name: &str, place: &str) -> Result<Skin, String> {
    Skin::parse(name)
        .ok_or_else(|| format!("{place}: unknown skin \"{name}\" (expected auto, dark, light or high-contrast)"))
}

fn unknown_keys(table: &toml::Table, known: &[&str], place: &str, warnings: &mut Vec<String>) {
    for key in table.keys().filter(|k| !known.contains(&k.as_str())) {
        warnings.push(format!("{place}: unknown key \"{key}\" ignored"));
    }
}

fn guardrail(raw: RawGuardrail, n: usize) -> Result<Guardrail, String> {
    let place = format!("guardrail {n}");
    let rule = match (raw.deny, raw.confirm.as_deref()) {
        (Some(true), None) => GuardRule::Deny,
        (None | Some(false), Some("type-name")) => GuardRule::TypeName,
        (Some(true), Some(_)) => return Err(format!("{place}: set either deny or confirm, not both")),
        (_, Some(other)) => return Err(format!("{place}: unknown confirm \"{other}\" (expected \"type-name\")")),
        (_, None) => return Err(format!("{place}: needs deny = true or confirm = \"type-name\"")),
    };
    let actions = raw
        .actions
        .iter()
        .map(|a| GuardAction::parse(a).ok_or_else(|| format!("{place}: unknown action \"{a}\"")))
        .collect::<Result<_, _>>()?;
    Ok(Guardrail {
        contexts: raw.contexts,
        namespaces: raw.namespaces,
        resources: raw.resources,
        actions,
        rule,
        reason: raw.reason,
    })
}

/// Parse config text. Returns the config and the warnings (unknown keys) for
/// the caller to log; the error names the line for broken TOML and the
/// section for a bad value.
pub fn parse(text: &str) -> Result<(Config, Vec<String>), String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let mut warnings = Vec::new();
    unknown_keys(&table, TOP_KEYS, "config", &mut warnings);
    for (key, known, label) in [("context", CONTEXT_KEYS, "context"), ("guardrail", GUARDRAIL_KEYS, "guardrail")] {
        for (i, t) in table.get(key).and_then(|v| v.as_array()).into_iter().flatten().enumerate() {
            if let Some(t) = t.as_table() {
                unknown_keys(t, known, &format!("{label} {}", i + 1), &mut warnings);
            }
        }
    }
    let raw: RawConfig = table.try_into().map_err(|e: toml::de::Error| e.to_string())?;

    let mut config = Config {
        default_namespace: raw.default_namespace,
        default_view: raw.default_view,
        readonly: raw.readonly,
        skin: raw.skin.as_deref().map(|s| parse_skin(s, "skin")).transpose()?,
        aliases: raw.aliases,
        ..Config::default()
    };
    for (i, c) in raw.context.into_iter().enumerate() {
        let place = format!("context {}", i + 1);
        config.contexts.push(ContextSection {
            pattern: c.pattern,
            readonly: c.readonly,
            skin: c.skin.as_deref().map(|s| parse_skin(s, &place)).transpose()?,
            default_namespace: c.default_namespace,
        });
    }
    for (i, g) in raw.guardrail.into_iter().enumerate() {
        config.guardrails.push(guardrail(g, i + 1)?);
    }
    Ok((config, warnings))
}

/// `--config`, else `$XDG_CONFIG_HOME/k9s-rs/config.toml`, else
/// `~/.config/k9s-rs/config.toml` (also on macOS).
pub fn config_path(explicit: Option<&Path>) -> PathBuf {
    if let Some(p) = explicit {
        return p.to_path_buf();
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_default();
    base.join("k9s-rs").join("config.toml")
}

/// Load the config; unknown-key warnings go to the log, and are returned
/// for the app to mention. A missing file is an empty config, unless the
/// path was given explicitly.
pub fn load(explicit: Option<&Path>) -> Result<(Config, Vec<String>), String> {
    let path = config_path(explicit);
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && explicit.is_none() => {
            return Ok((Config::default(), Vec::new()));
        }
        Err(e) => return Err(e.to_string()),
    };
    let (config, warnings) = parse(&text)?;
    for w in &warnings {
        tracing::warn!(path = %path.display(), "{w}");
    }
    Ok((config, warnings))
}

impl Config {
    /// Whether any context could get the `auto` skin, so the terminal's
    /// background is worth asking about.
    pub fn may_use_auto_skin(&self) -> bool {
        self.skin.unwrap_or_default() == Skin::Auto || self.contexts.iter().any(|c| c.skin == Some(Skin::Auto))
    }

    /// Precedence per key: `--readonly`, the first matching `[[context]]`
    /// that sets it, the top level, the default. Aliases, the default view
    /// and guardrails are global.
    pub fn settings_for(&self, context: &str, cli_readonly: bool) -> Settings {
        let matching = || self.contexts.iter().filter(|c| glob(&c.pattern, context));
        Settings {
            readonly: cli_readonly || matching().find_map(|c| c.readonly).or(self.readonly).unwrap_or(false),
            default_namespace: matching()
                .find_map(|c| c.default_namespace.clone())
                .or_else(|| self.default_namespace.clone()),
            default_view: self.default_view.clone(),
            skin: matching().find_map(|c| c.skin).or(self.skin).unwrap_or_default(),
            aliases: self.aliases.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            guardrails: self.guardrails.clone(),
        }
    }
}

/// Match `text` against `pattern`: `*` is any run (possibly empty), `?` one
/// char; anchored at both ends, case-sensitive.
pub fn glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    // Where the last `*` was, and how much text it has swallowed so far.
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        match p.get(pi) {
            Some('*') => {
                star = Some((pi, ti));
                pi += 1;
            }
            Some(&c) if c == '?' || c == t[ti] => {
                pi += 1;
                ti += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    star = Some((sp, st + 1));
                    pi = sp + 1;
                    ti = st + 1;
                }
                None => return false,
            },
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"
default_namespace = "shop"
default_view = "deployments"
readonly = false
skin = "auto"
[aliases]
dp = "deployments"
web = "pods shop app=web"
[[context]]
match = "*prod*"
readonly = true
skin = "light"
default_namespace = "payments"
[[guardrail]]
contexts = ["*prod*"]
namespaces = ["*"]
resources = ["*"]
actions = ["delete", "kill"]
deny = true
reason = "never delete in prod"
[[guardrail]]
confirm = "type-name"
"#;

    fn ok(text: &str) -> Config {
        parse(text).unwrap().0
    }

    fn err(text: &str) -> String {
        parse(text).unwrap_err()
    }

    #[test]
    fn full_example_parses() {
        let (c, warnings) = parse(FULL).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(c.default_namespace.as_deref(), Some("shop"));
        assert_eq!(c.default_view.as_deref(), Some("deployments"));
        assert_eq!((c.readonly, c.skin), (Some(false), Some(Skin::Auto)));
        assert_eq!(c.aliases["web"], "pods shop app=web");
        assert_eq!(c.contexts.len(), 1);
        assert_eq!(c.contexts[0].pattern, "*prod*");
        assert_eq!((c.contexts[0].readonly, c.contexts[0].skin), (Some(true), Some(Skin::Light)));
        assert_eq!(
            c.guardrails[0],
            Guardrail {
                contexts: vec!["*prod*".into()],
                namespaces: vec!["*".into()],
                resources: vec!["*".into()],
                actions: vec![GuardAction::Delete, GuardAction::Kill],
                rule: GuardRule::Deny,
                reason: Some("never delete in prod".into()),
            }
        );
        assert_eq!(c.guardrails[1].rule, GuardRule::TypeName);
        assert!(c.guardrails[1].actions.is_empty());
    }

    #[test]
    fn empty_and_missing_are_empty_configs() {
        assert_eq!(ok(""), Config::default());
        let dir = std::env::temp_dir().join(format!("k9s-rs-cfg-missing-{}", std::process::id()));
        // Explicit and missing: an error.
        assert!(load(Some(&dir.join("nope.toml"))).is_err());
        // Default path, missing: empty.
        let prev = std::env::var_os("XDG_CONFIG_HOME");
        // SAFETY: only this test touches XDG_CONFIG_HOME.
        unsafe { std::env::set_var("XDG_CONFIG_HOME", &dir) };
        let loaded = load(None);
        match prev {
            Some(v) => unsafe { std::env::set_var("XDG_CONFIG_HOME", v) },
            None => unsafe { std::env::remove_var("XDG_CONFIG_HOME") },
        }
        assert_eq!(loaded, Ok((Config::default(), Vec::new())));
    }

    #[test]
    fn explicit_path_is_used_as_is() {
        assert_eq!(config_path(Some(Path::new("/x/c.toml"))), PathBuf::from("/x/c.toml"));
    }

    #[test]
    fn broken_toml_names_the_line() {
        let e = err("readonly = true\nskin = \n");
        assert!(e.contains("line 2"), "{e}");
    }

    #[test]
    fn unknown_keys_warn() {
        let (c, w) = parse(
            "colour = 1\nreadonly = true\n[[context]]\nmatch = \"a\"\nfoo = 2\n[[guardrail]]\ndeny = true\nbar = 3\n",
        )
        .unwrap();
        assert_eq!(c.readonly, Some(true));
        assert_eq!(w.len(), 3, "{w:?}");
        assert!(w[0].contains("colour"));
        assert!(w.iter().any(|m| m.contains("context 1") && m.contains("foo")));
        assert!(w.iter().any(|m| m.contains("guardrail 1") && m.contains("bar")));
    }

    #[test]
    fn unknown_action_and_skin_are_errors() {
        let e = err("[[guardrail]]\ndeny = true\n[[guardrail]]\nactions = [\"delet\"]\ndeny = true\n");
        assert_eq!(e, "guardrail 2: unknown action \"delet\"");
        assert!(err("skin = \"neon\"").contains("neon"));
        assert!(err("[[context]]\nmatch = \"a\"\nskin = \"neon\"").contains("context 1"));
    }

    #[test]
    fn rules_need_exactly_one_of_deny_or_confirm() {
        for body in [
            "",
            "deny = true\nconfirm = \"type-name\"",
            "confirm = \"yes\"",
            "deny = false",
            "deny = true\nconfirm = \"yes\"",
        ] {
            let e = err(&format!("[[guardrail]]\n{body}\n"));
            assert!(e.contains("guardrail 1"), "{body}: {e}");
        }
        assert_eq!(ok("[[guardrail]]\ndeny = false\nconfirm = \"type-name\"").guardrails[0].rule, GuardRule::TypeName);
    }

    fn layered() -> Config {
        ok(r#"
readonly = false
skin = "dark"
default_namespace = "top"
default_view = "pods"
[aliases]
b = "2"
a = "1"
[[context]]
match = "*prod*"
readonly = true
[[context]]
match = "kind-?"
skin = "light"
default_namespace = "kind"
[[context]]
match = "*"
skin = "high-contrast"
default_namespace = "any"
readonly = false
"#)
    }

    #[test]
    fn settings_precedence_and_first_match_per_key() {
        let c = layered();
        // The first section sets readonly; the catch-all sets the rest.
        let s = c.settings_for("eu-prod", false);
        assert_eq!((s.readonly, s.skin, s.default_namespace.as_deref()), (true, Skin::HighContrast, Some("any")));
        // The first section matches but doesn't set the key: the search goes on.
        let s = c.settings_for("kind-a", false);
        assert_eq!((s.readonly, s.skin, s.default_namespace.as_deref()), (false, Skin::Light, Some("kind")));
        // --readonly wins over a context that says false.
        assert!(c.settings_for("kind-a", true).readonly);
        // Global keys, sorted aliases.
        assert_eq!(s.default_view.as_deref(), Some("pods"));
        assert_eq!(s.aliases, vec![("a".into(), "1".into()), ("b".into(), "2".into())]);
    }

    #[test]
    fn auto_skin_is_possible_unless_every_skin_is_set() {
        assert!(Config::default().may_use_auto_skin());
        assert!(!ok("skin = \"dark\"\n[[context]]\nmatch = \"x\"\nskin = \"light\"\n").may_use_auto_skin());
        assert!(ok("skin = \"dark\"\n[[context]]\nmatch = \"x\"\nskin = \"auto\"\n").may_use_auto_skin());
    }

    #[test]
    fn non_matching_contexts_fall_back_to_top_then_default() {
        let c =
            ok("readonly = true\nskin = \"light\"\n[[context]]\nmatch = \"x\"\nreadonly = false\nskin = \"dark\"\n");
        let s = c.settings_for("y", false);
        assert_eq!((s.readonly, s.skin), (true, Skin::Light));
        let s = Config::default().settings_for("y", false);
        assert_eq!(s, Settings::default());
        assert_eq!((s.skin, s.readonly, s.default_namespace), (Skin::Auto, false, None));
    }

    #[test]
    fn glob_cases() {
        assert!(glob("*prod*", "eu-prod-1"));
        assert!(glob("*prod*", "prod"));
        assert!(!glob("*prod*", "eu-pro"));
        assert!(glob("kind-?", "kind-a"));
        assert!(!glob("kind-?", "kind-"));
        assert!(!glob("kind-?", "kind-ab"));
        assert!(glob("exact", "exact"));
        assert!(!glob("exact", "exactly"));
        assert!(!glob("Exact", "exact"));
        assert!(glob("", ""));
        assert!(!glob("", "x"));
        assert!(glob("*", ""));
        assert!(glob("*", "anything"));
        assert!(glob("a*b*c", "aXbYbZc"));
        assert!(!glob("a*b", "abc"));
    }
}
