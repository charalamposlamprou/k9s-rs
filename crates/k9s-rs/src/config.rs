//! `~/.config/k9s-rs/config.toml`, merged with the command line.
//!
//! ```toml
//! namespace = "shop"            # default namespace
//! view = "deploy"               # first view
//! favourites = ["default", "kube-system"]
//! readonly = false
//!
//! [aliases]
//! dp = "deployments"
//!
//! [[context]]                  # matched by glob; per key, the first that sets it wins
//! match = "*prod*"
//! readonly = true
//! namespace = "payments"
//! alias = "payments-eu"         # a short name shown for the context
//!
//! [contexts."kind-dev"]         # an exact name, as before (checked first)
//! namespace = "shop"
//!
//! skin = "dark"                 # classic | dark | light | high-contrast
//! # or colours over a skin:
//! # [skin]
//! # base = "light"
//! # label = 214                 # 256-colour index, or white/black/reset
//! ```

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use ratatui::style::Color;
use serde::Deserialize;

use crate::cli::Cli;

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub namespace: Option<String>,
    pub view: Option<String>,
    pub favourites: Vec<String>,
    pub readonly: bool,
    pub aliases: BTreeMap<String, String>,
    pub contexts: BTreeMap<String, ContextConfig>,
    /// `[[context]]` sections, matched by glob on the context's name.
    pub context: Vec<ContextSection>,
    pub skin: Skin,
    /// `[[guardrail]]` rules.
    pub guardrail: Vec<Guardrail>,
    /// Look for a newer release once a day (default on).
    pub update_check: Option<bool>,
}

/// One `[[guardrail]]`: which changes it refuses (`deny`) or wants the
/// name typed for (`confirm = "type-name"`), and why.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct Guardrail {
    pub contexts: Vec<String>,
    pub namespaces: Vec<String>,
    pub resources: Vec<String>,
    pub actions: Vec<String>,
    pub deny: bool,
    pub confirm: Option<String>,
    pub reason: Option<String>,
}

/// `skin = "dark"`, or `[skin]` colours over a `base` skin (classic).
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum Skin {
    Name(String),
    Colours(BTreeMap<String, ColorValue>),
}

impl Default for Skin {
    fn default() -> Self {
        Skin::Colours(BTreeMap::new())
    }
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ContextConfig {
    pub readonly: Option<bool>,
    pub namespace: Option<String>,
    pub alias: Option<String>,
    pub skin: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ContextSection {
    #[serde(rename = "match")]
    pub pattern: String,
    #[serde(flatten)]
    pub settings: ContextConfig,
}

/// What the config says for one context, each key from the first section
/// that sets it (an exact `[contexts."name"]` first, then `[[context]]`
/// globs in order), and where it came from.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ContextSettings {
    pub readonly: Option<(bool, String)>,
    pub namespace: Option<(String, String)>,
    pub alias: Option<(String, String)>,
    pub skin: Option<(String, String)>,
}

/// `*` any run of characters, `?` one; the rest literal.
pub fn glob(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match (p.first(), t.first()) {
            (None, None) => true,
            (Some('*'), _) => go(&p[1..], t) || (!t.is_empty() && go(p, &t[1..])),
            (Some('?'), Some(_)) => go(&p[1..], &t[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &t[1..]),
            _ => false,
        }
    }
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    go(&p, &t)
}

/// The short name shown for a context without an alias: an EKS ARN's
/// cluster, a GKE context's cluster, a kind context's cluster.
pub fn short_context(name: &str) -> String {
    if let Some(rest) = name.strip_prefix("arn:aws:eks:")
        && let Some((_, cluster)) = rest.rsplit_once("cluster/")
    {
        return cluster.to_string();
    }
    if name.starts_with("gke_") && name.matches('_').count() >= 3 {
        return name.splitn(4, '_').nth(3).unwrap_or(name).to_string();
    }
    name.strip_prefix("kind-").unwrap_or(name).to_string()
}

#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(untagged)]
pub enum ColorValue {
    Index(u8),
    Name(String),
}

impl ColorValue {
    fn color(&self) -> Option<Color> {
        match self {
            ColorValue::Index(i) => Some(Color::Indexed(*i)),
            ColorValue::Name(n) => match n.to_ascii_lowercase().as_str() {
                "white" => Some(Color::White),
                "black" => Some(Color::Black),
                "reset" | "default" => Some(Color::Reset),
                _ => None,
            },
        }
    }
}

/// `$XDG_CONFIG_HOME/k9s-rs/config.toml`, else `~/.config/k9s-rs/config.toml`.
pub fn default_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|h| h.join(".config")))?;
    Some(base.join("k9s-rs").join("config.toml"))
}

const KEYS: [&str; 10] = [
    "namespace",
    "view",
    "favourites",
    "readonly",
    "aliases",
    "contexts",
    "context",
    "skin",
    "guardrail",
    "update_check",
];
const CONTEXT_KEYS: [&str; 4] = ["readonly", "namespace", "alias", "skin"];

/// What the config file holds, `None` when there is none, or why it can't
/// be read.
pub type FileText = Result<Option<String>, String>;

pub fn read(path: &Path) -> FileText {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

/// The config in `text` and the keys it does not know, or all that is wrong
/// with it, colours included, on one line.
pub fn check(text: &str) -> Result<(Config, Vec<String>), String> {
    let (config, unknown) = parse(text).map_err(|e| one_line(&e))?;
    config.theme().map_err(|e| format!("{e:#}"))?;
    Ok((config, unknown))
}

/// A TOML error without the lines that draw where it is.
fn one_line(error: &str) -> String {
    let lines: Vec<&str> =
        error.lines().map(str::trim).filter(|l| !l.is_empty() && !l.contains('|')).collect();
    lines.join(", ").replace("TOML parse error at ", "")
}

/// The config read from `path`, and what is wrong with it. A missing file is
/// the default config; a broken one is too, with the error as the warning,
/// so a bad config never keeps the app from starting.
pub fn load(path: &Path, text: &FileText) -> (Config, Option<String>) {
    let text = match text {
        Ok(Some(text)) => text,
        Ok(None) => return (Config::default(), None),
        Err(e) => return (Config::default(), Some(format!("{}: {e}", path.display()))),
    };
    match parse(text) {
        Ok((config, unknown)) if unknown.is_empty() => (config, None),
        Ok((config, unknown)) => {
            let warning =
                format!("{}: ignoring unknown keys {}", path.display(), unknown.join(", "));
            (config, Some(warning))
        }
        Err(e) => {
            let first = e.lines().next().unwrap_or_default().to_string();
            (Config::default(), Some(format!("{}: {first}; using defaults", path.display())))
        }
    }
}

/// The config and the keys it does not know.
fn parse(text: &str) -> Result<(Config, Vec<String>), String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut unknown: Vec<String> =
        table.keys().filter(|k| !KEYS.contains(&k.as_str())).cloned().collect();
    if let Some(contexts) = table.get("contexts").and_then(|c| c.as_table()) {
        for (name, ctx) in contexts {
            for key in ctx.as_table().into_iter().flat_map(|t| t.keys()) {
                if !CONTEXT_KEYS.contains(&key.as_str()) {
                    unknown.push(format!("contexts.{name}.{key}"));
                }
            }
        }
    }
    if let Some(sections) = table.get("context").and_then(|c| c.as_array()) {
        for (i, section) in sections.iter().enumerate() {
            for key in section.as_table().into_iter().flat_map(|t| t.keys()) {
                if key != "match" && !CONTEXT_KEYS.contains(&key.as_str()) {
                    unknown.push(format!("context {}: {key}", i + 1));
                }
            }
            if section.get("match").is_none() {
                return Err(format!("context {}: no match = \"<glob>\"", i + 1));
            }
        }
    }
    let config = toml::Value::Table(table).try_into::<Config>().map_err(|e| e.to_string())?;
    for (i, g) in config.guardrail.iter().enumerate() {
        for a in
            g.actions.iter().filter(|a| !app::guard::ACTIONS.contains(&a.to_lowercase().as_str()))
        {
            unknown.push(format!("guardrail {}: action {a:?}", i + 1));
        }
        if !g.deny && g.confirm.as_deref() != Some("type-name") {
            unknown.push(format!(
                "guardrail {}: neither deny = true nor confirm = \"type-name\"",
                i + 1
            ));
        }
        if g.actions.is_empty() {
            unknown.push(format!("guardrail {}: no actions", i + 1));
        }
    }
    Ok((config, unknown))
}

impl Config {
    /// The namespace to start in: `-A`, then `-n`, then the context's
    /// configured namespace, then the config's, then the one last used in
    /// the context (all namespaces included), then the kubeconfig's.
    pub fn namespace(
        &self,
        cli: &Cli,
        context: &str,
        remembered: Option<&app::Remembered>,
        kubeconfig_default: &str,
    ) -> Option<String> {
        if cli.all_namespaces {
            return None;
        }
        let configured = cli
            .namespace
            .clone()
            .or_else(|| self.for_context(context).namespace.map(|(ns, _)| ns))
            .or_else(|| self.namespace.clone());
        match (configured, remembered) {
            (Some(ns), _) => Some(ns),
            (None, Some(r)) => r.namespace.clone(),
            (None, None) => Some(kubeconfig_default.to_string()),
        }
    }

    /// What the app takes from the file, at the start and on a reload.
    pub fn settings(
        &self,
        path: Option<&Path>,
        cli_readonly: bool,
        contexts: &[String],
    ) -> app::Settings {
        app::Settings {
            readonly: cli_readonly || self.readonly,
            readonly_contexts: self.readonly_contexts(contexts),
            aliases: self.aliases.clone().into_iter().collect(),
            view: self.view.clone(),
            favourites: self.favourites.clone(),
            context_namespaces: self.context_namespaces(contexts),
            context_labels: self.context_labels(contexts),
            context_skins: self.context_skins(contexts),
            guardrails: self.guardrails(),
            skin: self.skin_name(),
            info: self.info(path, cli_readonly, contexts),
            warning: None,
        }
    }

    /// What `:config` shows.
    pub fn info(
        &self,
        path: Option<&Path>,
        cli_readonly: bool,
        contexts: &[String],
    ) -> app::docs::ConfigInfo {
        app::docs::ConfigInfo {
            path: path.map(|p| p.display().to_string()),
            reloaded: None,
            reload_error: None,
            exists: path.is_some_and(Path::exists),
            cli_readonly,
            readonly: self.readonly,
            namespace: self.namespace.clone(),
            view: self.view.clone(),
            favourites: self.favourites.clone(),
            sections: self.sections(),
            guardrails: self
                .guardrail
                .iter()
                .enumerate()
                .map(|(i, g)| {
                    let any =
                        |v: &[String]| if v.is_empty() { "any".to_string() } else { v.join(",") };
                    let what =
                        if g.deny { "deny".to_string() } else { "type the name".to_string() };
                    let reason = g.reason.as_deref().map(|r| format!(": {r}")).unwrap_or_default();
                    format!(
                        "{}. {what} {} on {} in contexts {} namespaces {}{reason}",
                        i + 1,
                        g.actions.join(","),
                        any(&g.resources),
                        any(&g.contexts),
                        any(&g.namespaces)
                    )
                })
                .collect(),
            per_context: contexts
                .iter()
                .map(|c| {
                    let s = self.for_context(c);
                    (
                        c.clone(),
                        app::docs::ContextInfo {
                            readonly: s.readonly,
                            namespace: s.namespace,
                            alias: s.alias,
                        },
                    )
                })
                .collect(),
            aliases: self.aliases.clone().into_iter().collect(),
            skin: match &self.skin {
                Skin::Name(name) => vec![name.clone()],
                Skin::Colours(colours) => {
                    let mut out = vec![self.skin_name()];
                    out.extend(colours.keys().filter(|k| *k != "base").cloned());
                    out
                }
            },
        }
    }

    /// The guardrails, for the app.
    pub fn guardrails(&self) -> Vec<app::guard::Rule> {
        self.guardrail
            .iter()
            .map(|g| app::guard::Rule {
                contexts: g.contexts.clone(),
                namespaces: g.namespaces.clone(),
                resources: g.resources.clone(),
                actions: g.actions.iter().map(|a| a.to_lowercase()).collect(),
                deny: g.deny,
                type_name: g.confirm.as_deref() == Some("type-name"),
                reason: g.reason.clone(),
            })
            .collect()
    }

    /// Each context section, described for `:config`.
    fn sections(&self) -> Vec<String> {
        let describe = |c: &ContextConfig| {
            let mut what = Vec::new();
            if let Some(ro) = c.readonly {
                what.push(format!("readonly {ro}"));
            }
            if let Some(ns) = &c.namespace {
                what.push(format!("namespace {ns}"));
            }
            if let Some(a) = &c.alias {
                what.push(format!("alias {a}"));
            }
            if let Some(k) = &c.skin {
                what.push(format!("skin {k}"));
            }
            what.join(", ")
        };
        let exact =
            self.contexts.iter().map(|(name, c)| format!("[contexts.\"{name}\"]  {}", describe(c)));
        let globs = self.context.iter().enumerate().map(|(i, s)| {
            format!("context {} (match = \"{}\")  {}", i + 1, s.pattern, describe(&s.settings))
        });
        exact.chain(globs).collect()
    }

    /// The settings for `context`, each from the first section that sets it.
    pub fn for_context(&self, context: &str) -> ContextSettings {
        let mut sections: Vec<(String, &ContextConfig)> = Vec::new();
        if let Some(exact) = self.contexts.get(context) {
            sections.push((format!("[contexts.\"{context}\"]"), exact));
        }
        for (i, s) in self.context.iter().enumerate() {
            if glob(&s.pattern, context) {
                sections
                    .push((format!("context {} (match = \"{}\")", i + 1, s.pattern), &s.settings));
            }
        }
        let mut out = ContextSettings::default();
        for (from, s) in sections {
            if out.readonly.is_none() {
                out.readonly = s.readonly.map(|r| (r, from.clone()));
            }
            if out.namespace.is_none() {
                out.namespace = s.namespace.clone().map(|n| (n, from.clone()));
            }
            if out.alias.is_none() {
                out.alias = s.alias.clone().map(|a| (a, from.clone()));
            }
            if out.skin.is_none() {
                out.skin = s.skin.clone().map(|k| (k, from.clone()));
            }
        }
        out
    }

    /// Namespaces the config sets, for each of `contexts`.
    pub fn context_namespaces(
        &self,
        contexts: &[String],
    ) -> std::collections::HashMap<String, String> {
        contexts
            .iter()
            .filter_map(|c| Some((c.clone(), self.for_context(c).namespace?.0)))
            .collect()
    }

    /// Those of `contexts` the config makes read-only.
    pub fn readonly_contexts(&self, contexts: &[String]) -> Vec<String> {
        contexts
            .iter()
            .filter(|c| self.for_context(c).readonly.is_some_and(|(r, _)| r))
            .cloned()
            .collect()
    }

    /// What each of `contexts` is shown as: its alias, else a short name
    /// when that is shorter.
    pub fn context_labels(&self, contexts: &[String]) -> std::collections::HashMap<String, String> {
        contexts
            .iter()
            .map(|c| {
                (
                    c.clone(),
                    self.for_context(c).alias.map(|(a, _)| a).unwrap_or_else(|| short_context(c)),
                )
            })
            .collect()
    }

    /// The skin used where no context section names one.
    pub fn skin_name(&self) -> String {
        match &self.skin {
            Skin::Name(name) => name.clone(),
            Skin::Colours(c) => match c.get("base") {
                Some(ColorValue::Name(base)) => base.clone(),
                _ => "classic".into(),
            },
        }
    }

    /// The skins each of `contexts` uses, where a section names one.
    pub fn context_skins(&self, contexts: &[String]) -> std::collections::HashMap<String, String> {
        contexts.iter().filter_map(|c| Some((c.clone(), self.for_context(c).skin?.0))).collect()
    }

    /// The theme for the default skin with the `[skin]` colours over it;
    /// unknown skins and colours are errors.
    pub fn theme(&self) -> Result<ui::Theme> {
        self.theme_for(&self.skin_name())
    }

    /// The named skin with the `[skin]` colours over it.
    pub fn theme_for(&self, name: &str) -> Result<ui::Theme> {
        let mut theme = ui::Theme::named(name).with_context(|| {
            format!("no skin named {name:?} (there are {})", ui::Theme::NAMES.join(", "))
        })?;
        if let Skin::Colours(colours) = &self.skin {
            for (key, value) in colours.iter().filter(|(k, _)| *k != "base") {
                let color = value
                    .color()
                    .with_context(|| format!("skin.{key}: unknown colour {value:?}"))?;
                anyhow::ensure!(theme.set(key, color), "skin: no colour named {key:?}");
            }
        }
        Ok(theme)
    }

    /// Every named skin with the `[skin]` colours over it, for `:skin`.
    pub fn themes(&self) -> std::collections::HashMap<String, ui::Theme> {
        ui::Theme::NAMES
            .iter()
            .map(|n| {
                (
                    n.to_string(),
                    self.theme_for(n).unwrap_or_else(|_| ui::Theme::named(n).unwrap_or_default()),
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    const FULL: &str = r#"
        namespace = "shop"
        view = "deploy"
        favourites = ["default", "kube-system"]

        [aliases]
        dp = "deployments"

        [contexts."prod-eu"]
        readonly = true
        namespace = "payments"

        [skin]
        label = 208
        cursor_fg = "white"
    "#;

    #[test]
    fn a_full_config_parses() {
        let c: Config = toml::from_str(FULL).unwrap();
        assert_eq!(c.view.as_deref(), Some("deploy"));
        assert_eq!(c.aliases["dp"], "deployments");
        assert_eq!(c.readonly_contexts(&["prod-eu".into(), "dev".into()]), ["prod-eu"]);
        let theme = c.theme().unwrap();
        assert_eq!(theme.label, Color::Indexed(208));
        assert_eq!(theme.cursor_fg, Color::White);
    }

    #[test]
    fn context_sections_match_by_glob_and_the_first_to_set_a_key_wins() {
        let c: Config = toml::from_str(
            r#"
            [contexts."prod-eu"]
            namespace = "payments"

            [[context]]
            match = "*prod*"
            readonly = true
            namespace = "ops"
            alias = "prod"

            [[context]]
            match = "*"
            readonly = false
            alias = "anything"
        "#,
        )
        .unwrap();
        let s = c.for_context("prod-eu");
        assert_eq!(s.namespace, Some(("payments".into(), "[contexts.\"prod-eu\"]".into())));
        assert_eq!(s.readonly.map(|r| r.0), Some(true));
        assert_eq!(s.alias.map(|a| a.0).as_deref(), Some("prod"));
        let dev = c.for_context("kind-dev");
        assert_eq!(dev.readonly.map(|r| r.0), Some(false));
        assert_eq!(c.readonly_contexts(&["prod-eu".into(), "kind-dev".into()]), ["prod-eu"]);
    }

    #[test]
    fn globs_and_short_names() {
        assert!(
            glob("*prod*", "eu-prod-1") && glob("kind-?ev", "kind-dev") && !glob("prod", "prod-eu")
        );
        assert_eq!(
            short_context("arn:aws:eks:eu-west-1:123456789012:cluster/payments"),
            "payments"
        );
        assert_eq!(short_context("gke_my-project_europe-west1_shop"), "shop");
        assert_eq!(short_context("kind-dev"), "dev");
        assert_eq!(short_context("minikube"), "minikube");
    }

    #[test]
    fn a_context_section_without_match_is_an_error() {
        assert!(
            parse("[[context]]\nreadonly = true\n").unwrap_err().contains("context 1: no match")
        );
    }

    #[test]
    fn unknown_keys_are_named_not_fatal() {
        let (c, unknown) =
            parse("view = 'svc'\n[[context]]\nmatch = 'x'\nbadge = 1\n[contexts.a]\nro = true")
                .unwrap();
        assert_eq!(c.view.as_deref(), Some("svc"));
        assert_eq!(unknown, ["contexts.a.ro", "context 1: badge"]);
    }

    #[test]
    fn skins_are_named_or_colours_over_a_base() {
        let c: Config = toml::from_str("skin = 'light'").unwrap();
        assert_eq!(c.theme().unwrap(), ui::Theme::named("light").unwrap());
        let c: Config = toml::from_str("[skin]\nbase = 'dark'\nlabel = 208").unwrap();
        assert_eq!(c.skin_name(), "dark");
        assert_eq!(c.theme().unwrap().label, Color::Indexed(208));
        assert_eq!(c.theme().unwrap().key, ui::Theme::named("dark").unwrap().key);
        let c: Config = toml::from_str("skin = 'neon'").unwrap();
        assert!(c.theme().unwrap_err().to_string().contains("no skin named \"neon\""));
        let c: Config =
            toml::from_str("[[context]]\nmatch = '*prod*'\nskin = 'high-contrast'").unwrap();
        assert_eq!(
            c.context_skins(&["eu-prod".into(), "dev".into()]).get("eu-prod").map(String::as_str),
            Some("high-contrast")
        );
    }

    #[test]
    fn unknown_colours_are_errors() {
        let c: Config = toml::from_str("[skin]\nlabel = 'mauve'").unwrap();
        assert!(c.theme().is_err());
        let c: Config = toml::from_str("[skin]\nlabels = 1").unwrap();
        assert!(c.theme().is_err());
    }

    #[test]
    fn namespace_precedence() {
        let c: Config = toml::from_str(FULL).unwrap();
        let cli =
            |args: &[&str]| Cli::parse_from(std::iter::once("k9s-rs").chain(args.iter().copied()));
        assert_eq!(c.namespace(&cli(&["-A"]), "prod-eu", None, "default"), None);
        assert_eq!(
            c.namespace(&cli(&["-n", "x"]), "prod-eu", None, "default").as_deref(),
            Some("x")
        );
        assert_eq!(c.namespace(&cli(&[]), "prod-eu", None, "default").as_deref(), Some("payments"));
        assert_eq!(c.namespace(&cli(&[]), "kind-dev", None, "default").as_deref(), Some("shop"));
        let empty = Config::default();
        assert_eq!(
            empty.namespace(&cli(&[]), "kind-dev", None, "default").as_deref(),
            Some("default")
        );
        let shop = app::Remembered { namespace: Some("shop".into()), favourites: vec![] };
        let all = app::Remembered { namespace: None, favourites: vec![] };
        assert_eq!(
            empty.namespace(&cli(&[]), "kind-dev", Some(&shop), "default").as_deref(),
            Some("shop")
        );
        assert_eq!(
            empty.namespace(&cli(&[]), "kind-dev", Some(&all), "default"),
            None,
            "all, remembered"
        );
        assert_eq!(
            empty.namespace(&cli(&["-n", "x"]), "kind-dev", Some(&shop), "default").as_deref(),
            Some("x")
        );
    }

    #[test]
    fn errors_say_where_and_what_on_one_line() {
        let e = check("view = 'svc'\nreadonly = 3").unwrap_err();
        assert!(!e.contains('\n') && e.contains("expected a boolean"), "{e}");
        let e = check("view = 'svc'\naliases = [").unwrap_err();
        assert!(e.starts_with("line 2, column") && !e.contains('|'), "{e}");
    }

    #[test]
    fn missing_and_broken_files_give_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let load = |path: &Path| load(path, &read(path));
        assert_eq!(load(&dir.path().join("nope.toml")), (Config::default(), None));
        let path = dir.path().join("bad.toml");
        std::fs::write(&path, "view = [").unwrap();
        let (config, warning) = load(&path);
        assert_eq!(config, Config::default());
        assert!(warning.unwrap().contains("using defaults"));
        std::fs::write(&path, "view = 3").unwrap();
        assert!(load(&path).1.is_some(), "a wrong type is a warning too");
    }
}
