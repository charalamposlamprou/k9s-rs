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
//! [contexts."prod-eu"]
//! readonly = true
//! namespace = "payments"
//!
//! [skin]
//! label = 214                   # 256-colour index, or white/black/reset
//! cursor_bg = 33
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
    pub skin: BTreeMap<String, ColorValue>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(default)]
pub struct ContextConfig {
    pub readonly: bool,
    pub namespace: Option<String>,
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

const KEYS: [&str; 7] =
    ["namespace", "view", "favourites", "readonly", "aliases", "contexts", "skin"];
const CONTEXT_KEYS: [&str; 2] = ["readonly", "namespace"];

/// The config at `path`, and what is wrong with it. A missing file is the
/// default config; a broken one is too, with the error as the warning, so a
/// bad config never keeps the app from starting.
pub fn load(path: &Path) -> (Config, Option<String>) {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return (Config::default(), None),
        Err(e) => return (Config::default(), Some(format!("{}: {e}", path.display()))),
    };
    match parse(&text) {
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
    let config = toml::Value::Table(table).try_into::<Config>().map_err(|e| e.to_string())?;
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
            .or_else(|| self.contexts.get(context).and_then(|c| c.namespace.clone()))
            .or_else(|| self.namespace.clone());
        match (configured, remembered) {
            (Some(ns), _) => Some(ns),
            (None, Some(r)) => r.namespace.clone(),
            (None, None) => Some(kubeconfig_default.to_string()),
        }
    }

    /// What `:config` shows.
    pub fn info(&self, path: Option<&Path>, cli_readonly: bool) -> app::docs::ConfigInfo {
        app::docs::ConfigInfo {
            path: path.map(|p| p.display().to_string()),
            exists: path.is_some_and(Path::exists),
            cli_readonly,
            readonly: self.readonly,
            namespace: self.namespace.clone(),
            view: self.view.clone(),
            favourites: self.favourites.clone(),
            contexts: self
                .contexts
                .iter()
                .map(|(name, c)| (name.clone(), c.readonly, c.namespace.clone()))
                .collect(),
            aliases: self.aliases.clone().into_iter().collect(),
            skin: self.skin.keys().cloned().collect(),
        }
    }

    /// Namespaces the config sets per context.
    pub fn context_namespaces(&self) -> std::collections::HashMap<String, String> {
        self.contexts
            .iter()
            .filter_map(|(name, c)| c.namespace.clone().map(|ns| (name.clone(), ns)))
            .collect()
    }

    /// Contexts that are read-only by config.
    pub fn readonly_contexts(&self) -> Vec<String> {
        self.contexts.iter().filter(|(_, c)| c.readonly).map(|(name, _)| name.clone()).collect()
    }

    /// The theme with the skin's colours applied; unknown names are errors.
    pub fn theme(&self) -> Result<ui::Theme> {
        let mut theme = ui::Theme::default();
        for (name, value) in &self.skin {
            let color =
                value.color().with_context(|| format!("skin.{name}: unknown colour {value:?}"))?;
            anyhow::ensure!(theme.set(name, color), "skin: no colour named {name:?}");
        }
        Ok(theme)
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
        assert_eq!(c.readonly_contexts(), ["prod-eu"]);
        let theme = c.theme().unwrap();
        assert_eq!(theme.label, Color::Indexed(208));
        assert_eq!(theme.cursor_fg, Color::White);
    }

    #[test]
    fn unknown_keys_are_named_not_fatal() {
        let (c, unknown) =
            parse("view = 'svc'\n[[context]]\nmatch = 'x'\n[contexts.a]\nro = true").unwrap();
        assert_eq!(c.view.as_deref(), Some("svc"));
        assert_eq!(unknown, ["context", "contexts.a.ro"]);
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
    fn missing_and_broken_files_give_the_default() {
        let dir = tempfile::tempdir().unwrap();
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
