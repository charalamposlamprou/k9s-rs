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
#[serde(default, deny_unknown_fields)]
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
#[serde(default, deny_unknown_fields)]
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

/// The config at `path`; a missing file is the default config.
pub fn load(path: &Path) -> Result<Config> {
    match std::fs::read_to_string(path) {
        Ok(text) => toml::from_str(&text).with_context(|| format!("reading {}", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

impl Config {
    /// The namespace to start in: `-A`, then `-n`, then the context's
    /// configured namespace, then the config's, then the kubeconfig's.
    pub fn namespace(&self, cli: &Cli, context: &str, kubeconfig_default: &str) -> Option<String> {
        if cli.all_namespaces {
            return None;
        }
        cli.namespace
            .clone()
            .or_else(|| self.contexts.get(context).and_then(|c| c.namespace.clone()))
            .or_else(|| self.namespace.clone())
            .or_else(|| Some(kubeconfig_default.to_string()))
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
    fn unknown_keys_and_colours_are_errors() {
        assert!(toml::from_str::<Config>("namespaces = 'x'").is_err());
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
        assert_eq!(c.namespace(&cli(&["-A"]), "prod-eu", "default"), None);
        assert_eq!(c.namespace(&cli(&["-n", "x"]), "prod-eu", "default").as_deref(), Some("x"));
        assert_eq!(c.namespace(&cli(&[]), "prod-eu", "default").as_deref(), Some("payments"));
        assert_eq!(c.namespace(&cli(&[]), "kind-dev", "default").as_deref(), Some("shop"));
        let empty = Config::default();
        assert_eq!(empty.namespace(&cli(&[]), "kind-dev", "default").as_deref(), Some("default"));
    }

    #[test]
    fn a_missing_file_is_the_default() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(&dir.path().join("nope.toml")).unwrap(), Config::default());
        let path = dir.path().join("bad.toml");
        std::fs::write(&path, "view = [").unwrap();
        assert!(load(&path).is_err());
    }
}
