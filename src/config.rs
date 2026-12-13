//! The config file: our own TOML schema, parsed and validated at startup.
//!
//! A broken file is a startup error; unknown keys are only warned about, so
//! a newer config still loads on an older build. [`Config::settings_for`]
//! folds the file and the command line into the settings for one context.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Deserialize;

mod past_help;
pub use past_help::PAST_HELP;

const TOP_KEYS: &[&str] = &[
    "default_namespace",
    "default_view",
    "readonly",
    "skin",
    "update_check",
    "helm_values",
    "pvc_browser_image",
    "pvc_browser_root",
    "aliases",
    "context",
    "guardrail",
];
const CONTEXT_KEYS: &[&str] = &[
    "match",
    "readonly",
    "skin",
    "default_namespace",
    "alias",
    "helm_values",
    "pvc_browser_image",
    "pvc_browser_root",
];
/// The PVC browser's helper image when nothing sets one.
pub const PVC_BROWSER_IMAGE: &str = "busybox:1.36";
/// Keys of the context badges, which are gone: still accepted anywhere,
/// and ignored, so an old config loads.
const OLD_BADGE_KEYS: &[&str] = &["badge", "badge_color"];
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

/// What a Helm values view hides until `x`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HelmValues {
    /// What looks like a secret: by key name, by env name, by value shape.
    #[default]
    Secrets,
    /// Every string; numbers, booleans and image references shown.
    Strings,
    /// Every value.
    All,
}

impl HelmValues {
    pub fn parse(name: &str) -> Option<HelmValues> {
        Some(match name {
            "secrets" => HelmValues::Secrets,
            "strings" => HelmValues::Strings,
            "all" => HelmValues::All,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            HelmValues::Secrets => "secrets",
            HelmValues::Strings => "strings",
            HelmValues::All => "all",
        }
    }
}

fn parse_helm_values(name: &str, place: &str) -> Result<HelmValues, String> {
    HelmValues::parse(name)
        .ok_or_else(|| format!("{place}: unknown helm_values \"{name}\" (expected secrets, strings or all)"))
}

/// Declares [`GuardAction`] from one list of variants and their names in the
/// config, so [`GuardAction::ALL`] (and the template's list, tested against
/// it) can't miss one.
macro_rules! guard_actions {
    ($($(#[$doc:meta])* $variant:ident = $name:literal,)*) => {
        /// What a guardrail can apply to. Not `Action`: that is the app keymap's.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum GuardAction {
            $($(#[$doc])* $variant,)*
        }

        impl GuardAction {
            /// Every action, in the order the template lists them.
            pub const ALL: &[GuardAction] = &[$(GuardAction::$variant),*];

            /// Its name in the config.
            pub fn name(self) -> &'static str {
                match self {
                    $(GuardAction::$variant => $name,)*
                }
            }
        }
    };
}

guard_actions! {
    Delete = "delete",
    Kill = "kill",
    Edit = "edit",
    Shell = "shell",
    Scale = "scale",
    Restart = "restart",
    Cordon = "cordon",
    Drain = "drain",
    Trigger = "trigger",
    Rollback = "rollback",
    /// An Argo CD Application: refresh or hard refresh.
    Refresh = "refresh",
    Sync = "sync",
    /// An Argo CD Application's running operation.
    Terminate = "terminate",
    /// An Argo Rollout: promote or full promote.
    Promote = "promote",
    Abort = "abort",
    /// An aborted Rollout's update, started again.
    Retry = "retry",
    /// `b` on a PVC: a helper pod that mounts it read-only.
    Browse = "browse",
}

impl GuardAction {
    pub fn parse(name: &str) -> Option<GuardAction> {
        GuardAction::ALL.iter().copied().find(|a| a.name() == name)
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
    /// A short name for the context, shown instead of its full name.
    pub alias: Option<String>,
    pub helm_values: Option<HelmValues>,
    pub pvc_browser_image: Option<String>,
    pub pvc_browser_root: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Config {
    pub default_namespace: Option<String>,
    pub default_view: Option<String>,
    pub readonly: Option<bool>,
    pub skin: Option<Skin>,
    pub helm_values: Option<HelmValues>,
    pub pvc_browser_image: Option<String>,
    pub pvc_browser_root: Option<bool>,
    pub aliases: BTreeMap<String, String>,
    pub contexts: Vec<ContextSection>,
    pub guardrails: Vec<Guardrail>,
    /// Look for a newer release once a day; on unless `false`.
    pub update_check: Option<bool>,
    /// The file still sets `badge` or `badge_color`, which do nothing now.
    pub old_badge_keys: bool,
}

/// The config as last loaded or saved from `:config`, shared with the
/// `:ctx` connector, so a switch after a reload uses the new file.
pub type SharedConfig = std::sync::Arc<std::sync::RwLock<Config>>;

/// The effective settings for one context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub readonly: bool,
    pub default_namespace: Option<String>,
    pub default_view: Option<String>,
    pub skin: Skin,
    pub aliases: Vec<(String, String)>,
    pub guardrails: Vec<Guardrail>,
    pub alias: Option<String>,
    pub helm_values: HelmValues,
    /// The PVC browser's helper pod: its image, and whether it runs as root.
    pub pvc_browser_image: String,
    pub pvc_browser_root: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            readonly: false,
            default_namespace: None,
            default_view: None,
            skin: Skin::default(),
            aliases: Vec::new(),
            guardrails: Vec::new(),
            alias: None,
            helm_values: HelmValues::default(),
            pvc_browser_image: PVC_BROWSER_IMAGE.into(),
            pvc_browser_root: false,
        }
    }
}

/// The top level; the `[[context]]` and `[[guardrail]]` sections are
/// taken out first and read one by one, so an error names its section.
#[derive(Deserialize)]
struct RawConfig {
    default_namespace: Option<String>,
    default_view: Option<String>,
    readonly: Option<bool>,
    skin: Option<String>,
    update_check: Option<bool>,
    helm_values: Option<String>,
    pvc_browser_image: Option<String>,
    pvc_browser_root: Option<bool>,
    #[serde(default)]
    aliases: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct RawContext {
    #[serde(rename = "match")]
    pattern: String,
    readonly: Option<bool>,
    skin: Option<String>,
    default_namespace: Option<String>,
    alias: Option<String>,
    helm_values: Option<String>,
    pvc_browser_image: Option<String>,
    pvc_browser_root: Option<bool>,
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

/// An alias, trimmed; `None` if that leaves nothing.
fn alias_text(raw: &str) -> Option<String> {
    let text = raw.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// An image name, trimmed; it can't be empty.
fn pvc_browser_image(raw: Option<String>, place: &str) -> Result<Option<String>, String> {
    raw.map(|i| {
        let i = i.trim();
        if i.is_empty() { Err(format!("{place}: pvc_browser_image is empty")) } else { Ok(i.to_string()) }
    })
    .transpose()
}

fn unknown_keys(table: &toml::Table, known: &[&str], place: &str, warnings: &mut Vec<String>) {
    for key in table.keys().filter(|k| !known.contains(&k.as_str())) {
        warnings.push(format!("{place}: unknown key \"{key}\" ignored"));
    }
}

/// Takes the [`OLD_BADGE_KEYS`] out of `table`; whether there were any.
fn take_old_badge_keys(table: &mut toml::Table) -> bool {
    let mut found = false;
    for key in OLD_BADGE_KEYS {
        found |= table.remove(*key).is_some();
    }
    found
}

/// One section's values, with the section named in an error.
fn section<T: serde::de::DeserializeOwned>(place: &str, table: toml::Table) -> Result<T, String> {
    table.try_into().map_err(|e: toml::de::Error| format!("{place}: {e}"))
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
    let mut table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
    let mut warnings = Vec::new();
    let mut old_badge_keys = take_old_badge_keys(&mut table);
    unknown_keys(&table, TOP_KEYS, "config", &mut warnings);
    let mut sections = |key: &str, known: &[&str]| -> Result<Vec<(String, toml::Table)>, String> {
        let Some(value) = table.remove(key) else { return Ok(Vec::new()) };
        let toml::Value::Array(items) = value else { return Err(format!("config: {key} must be [[{key}]] sections")) };
        items
            .into_iter()
            .enumerate()
            .map(|(i, item)| {
                let place = format!("{key} {}", i + 1);
                let toml::Value::Table(mut t) = item else { return Err(format!("{place}: not a table")) };
                if key == "context" {
                    old_badge_keys |= take_old_badge_keys(&mut t);
                }
                unknown_keys(&t, known, &place, &mut warnings);
                Ok((place, t))
            })
            .collect()
    };
    let contexts = sections("context", CONTEXT_KEYS)?;
    let guardrails = sections("guardrail", GUARDRAIL_KEYS)?;
    let raw: RawConfig = section("config", table)?;

    let mut config = Config {
        default_namespace: raw.default_namespace,
        default_view: raw.default_view,
        readonly: raw.readonly,
        skin: raw.skin.as_deref().map(|s| parse_skin(s, "skin")).transpose()?,
        helm_values: raw.helm_values.as_deref().map(|s| parse_helm_values(s, "helm_values")).transpose()?,
        pvc_browser_image: pvc_browser_image(raw.pvc_browser_image, "config")?,
        pvc_browser_root: raw.pvc_browser_root,
        aliases: raw.aliases,
        update_check: raw.update_check,
        old_badge_keys,
        ..Config::default()
    };
    for (place, t) in contexts {
        let c: RawContext = section(&place, t)?;
        config.contexts.push(ContextSection {
            pattern: c.pattern,
            readonly: c.readonly,
            skin: c.skin.as_deref().map(|s| parse_skin(s, &place)).transpose()?,
            default_namespace: c.default_namespace,
            alias: c.alias.as_deref().and_then(alias_text),
            helm_values: c.helm_values.as_deref().map(|s| parse_helm_values(s, &place)).transpose()?,
            pvc_browser_image: pvc_browser_image(c.pvc_browser_image, &place)?,
            pvc_browser_root: c.pvc_browser_root,
        });
    }
    for (i, (place, t)) in guardrails.into_iter().enumerate() {
        config.guardrails.push(guardrail(section(&place, t)?, i + 1)?);
    }
    Ok((config, warnings))
}

/// `xdg` if it is set and absolute, else `home`/`home_rel`; `None` rather
/// than a path relative to the current directory, where a checked-out repo
/// could supply the file.
pub(crate) fn base_dir(
    xdg: Option<std::ffi::OsString>,
    home: Option<std::ffi::OsString>,
    home_rel: &str,
) -> Option<PathBuf> {
    let absolute = |v: std::ffi::OsString| Some(PathBuf::from(v)).filter(|p| p.is_absolute());
    xdg.and_then(absolute).or_else(|| home.and_then(absolute).map(|h| h.join(home_rel)))
}

/// `--config`, else `$XDG_CONFIG_HOME/k9s-rs/config.toml`, else
/// `~/.config/k9s-rs/config.toml` (also on macOS); `None` when neither
/// variable is set.
pub fn config_path(explicit: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = explicit {
        return Some(p.to_path_buf());
    }
    let base = base_dir(std::env::var_os("XDG_CONFIG_HOME"), std::env::var_os("HOME"), ".config")?;
    Some(base.join("k9s-rs").join("config.toml"))
}

/// Load the config; unknown-key warnings go to the log, and are returned
/// for the app to mention. A missing file is an empty config, unless the
/// path was given explicitly; so is having nowhere to look (with a warning).
pub fn load(explicit: Option<&Path>) -> Result<(Config, Vec<String>), String> {
    let Some(path) = config_path(explicit) else {
        let w = "neither HOME nor XDG_CONFIG_HOME is set: no config file read".to_string();
        tracing::warn!("{w}");
        return Ok((Config::default(), vec![w]));
    };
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

/// What `e` in `:config` opens when there is no file yet: every setting,
/// commented out, so as saved it is an empty config. Changing it? Add the
/// old text to [`PAST_HELP`], so files that start with it are refreshed.
pub const TEMPLATE: &str = r##"# k9s-rs config. Every setting below is commented out: remove the "# " in
# front of one to turn it on. Saved from k9s-rs (e in :config), it applies at
# once; a file that doesn't parse is never saved.

# Colours: auto (ask the terminal), dark, light or high-contrast.
# skin = "auto"

# Refuse every change to the cluster. --readonly always wins.
# readonly = false

# Look for a newer k9s-rs release once a day (GitHub's API, in the
# background; K9SRS_NO_UPDATE_CHECK also turns it off).
# update_check = true

# What Helm values views (v, and D's values) hide until x: "secrets" (what
# looks like one: keys such as password, token, apiKey; env pairs named like
# them; keys' whole subtrees; PEM, JWT, URLs with a password, long random
# tokens), "strings" (every string) or "all" (every value). Per context too.
# helm_values = "secrets"

# The PVC browser (b on a PVC): the helper pod's image, and whether it runs
# as root, for files owned by root and unreadable by others (with every
# capability dropped, root can't read other users' private files; a
# namespace that enforces Pod Security "restricted" refuses root). The
# volume stays read-only either way. Per context too.
# pvc_browser_image = "busybox:1.36"
# pvc_browser_root = false

# Where to start (-n and -A still win), and what to open (a RESOURCE on the
# command line still wins).
# default_namespace = "default"
# default_view = "pods"

# Your own names: :dp opens deployments, :web opens pods in shop with app=web.
# [aliases]
# dp = "deployments"
# web = "pods shop app=web"

# Per context, matched on its name: `*` is any text, `?` one character; the
# pattern must match the whole name, and case matters. For each key, the
# first matching section that sets it wins, so put exceptions first: here
# preprod contexts stay writable, other prod ones are read-only.
# [[context]]
# match = "*preprod*"
# readonly = false
#
# [[context]]
# match = "*prod*"
# alias = "payments-eu"
# readonly = true
# skin = "light"
# default_namespace = "payments"
# helm_values = "all"
# pvc_browser_image = "registry.example.com/busybox:1.36"

# Stop or slow down changes. Empty or left out means any; entries are globs
# (as above).
# Actions: delete kill edit shell scale restart cordon drain trigger rollback
# refresh sync terminate promote abort retry browse.
# Use deny = true to refuse, or (instead) confirm = "type-name" to ask for
# the object's name.
# [[guardrail]]
# contexts = ["*prod*"]
# namespaces = ["*"]
# resources = ["deployments"]
# actions = ["delete", "kill"]
# deny = true
# reason = "never delete in prod"
"##;

/// `text` with its help brought up to date: when it starts with a help
/// block an earlier k9s-rs wrote ([`PAST_HELP`]), exactly, that block is
/// replaced by [`TEMPLATE`] and the rest is kept byte for byte. CRLF line
/// ends (all of the block's) are kept too. `None` when there's nothing to
/// update: no old block, or one the user has edited.
pub fn refresh_help(text: &str) -> Option<String> {
    PAST_HELP.iter().find_map(|old| {
        if let Some(rest) = text.strip_prefix(old) {
            return Some(format!("{TEMPLATE}{rest}"));
        }
        let rest = text.strip_prefix(&old.replace('\n', "\r\n"))?;
        Some(format!("{}{rest}", TEMPLATE.replace('\n', "\r\n")))
    })
}

/// Writes the config file atomically: a temp file in the same directory,
/// then a rename, so the file is either the old text or the new. Creates
/// the directory if needed. A symlink is written through (the file it
/// points at is replaced, the link stays), even one whose file doesn't
/// exist yet, and the old file's mode is kept. A kept failed edit
/// ([`failed_edit_path`]) is never removed here: the editor doesn't open it,
/// so only the user knows whether it's still wanted.
pub fn save(path: &Path, text: &str) -> std::io::Result<()> {
    save_file(path, text)
}

/// Where a failed save leaves the user's edit: `<file>.k9srs-failed`.
pub fn failed_edit_path(path: &Path) -> PathBuf {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "config.toml".into());
    path.with_file_name(format!("{name}.k9srs-failed"))
}

fn save_file(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    let target = save_target(path)?;
    let name = target.file_name().ok_or_else(|| std::io::Error::other("no file name"))?.to_string_lossy().into_owned();
    let dir = target.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{name}.k9s-rs-save-{}", std::process::id()));
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        if let Ok(old) = std::fs::metadata(&target) {
            f.set_permissions(old.permissions())?;
        }
        f.sync_all()?;
        std::fs::rename(&tmp, &target)
    };
    let res = write();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

/// The file a save replaces: `path`, or the file its symlinks lead to.
/// A dangling link is followed by hand (`canonicalize` needs the file to
/// exist), so its file is created rather than the link replaced.
fn save_target(path: &Path) -> std::io::Result<PathBuf> {
    if let Ok(real) = std::fs::canonicalize(path) {
        return Ok(real);
    }
    let mut target = path.to_path_buf();
    // As the kernel does, give up on a loop.
    for _ in 0..40 {
        match std::fs::symlink_metadata(&target) {
            Ok(m) if m.file_type().is_symlink() => {
                let to = std::fs::read_link(&target)?;
                target = match target.parent() {
                    Some(dir) if to.is_relative() => dir.join(to),
                    _ => to,
                };
            }
            _ => return Ok(target),
        }
    }
    Err(std::io::Error::other(format!("{}: too many levels of symbolic links", path.display())))
}

impl Config {
    /// Whether any context could get the `auto` skin, so the terminal's
    /// background is worth asking about.
    pub fn may_use_auto_skin(&self) -> bool {
        self.skin.unwrap_or_default() == Skin::Auto || self.contexts.iter().any(|c| c.skin == Some(Skin::Auto))
    }

    /// Precedence per key: `--readonly`, the first matching `[[context]]`
    /// that sets it, the top level, the default. Aliases, the default view
    /// and guardrails are global; the alias is only set per context.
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
            alias: matching().find_map(|c| c.alias.clone()),
            helm_values: matching().find_map(|c| c.helm_values).or(self.helm_values).unwrap_or_default(),
            pvc_browser_image: matching()
                .find_map(|c| c.pvc_browser_image.clone())
                .or_else(|| self.pvc_browser_image.clone())
                .unwrap_or_else(|| PVC_BROWSER_IMAGE.into()),
            pvc_browser_root: matching().find_map(|c| c.pvc_browser_root).or(self.pvc_browser_root).unwrap_or(false),
        }
    }
}

/// Where a setting's value comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// `--readonly`.
    Flag,
    /// A `[[context]]` section: its number (from 1, as in the file) and its `match`.
    Context(usize, String),
    TopLevel,
    /// Nothing sets it.
    Default,
}

impl Source {
    /// "from [[context]] #1 match \"*payments*\"".
    pub fn describe(&self) -> String {
        match self {
            Source::Flag => "from --readonly".into(),
            Source::Context(n, pattern) => format!("from [[context]] #{n} match \"{pattern}\""),
            Source::TopLevel => "from the top level of the file".into(),
            Source::Default => "default".into(),
        }
    }
}

/// One setting in effect, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Explained {
    pub key: &'static str,
    pub value: String,
    pub source: Source,
}

impl Config {
    /// The settings [`Config::settings_for`] gives for `context`, each with
    /// where it comes from. Every value is taken from those settings (so
    /// `:config` can't disagree with the app); only the source is looked up
    /// here. Aliases and guardrails are counted.
    pub fn explain(&self, context: &str, cli_readonly: bool) -> Vec<Explained> {
        let settings = self.settings_for(context, cli_readonly);
        // The first matching section that sets a key, else the top level if
        // it does, else the default.
        let source = |in_section: &dyn Fn(&ContextSection) -> bool, at_top: bool| {
            self.contexts
                .iter()
                .enumerate()
                .find(|(_, c)| glob(&c.pattern, context) && in_section(c))
                .map(|(i, c)| Source::Context(i + 1, c.pattern.clone()))
                .unwrap_or(if at_top { Source::TopLevel } else { Source::Default })
        };
        let none = || "(none)".to_string();
        let readonly =
            if cli_readonly { Source::Flag } else { source(&|c| c.readonly.is_some(), self.readonly.is_some()) };
        let count = |n: usize| (n.to_string(), if n > 0 { Source::TopLevel } else { Source::Default });
        let row = |key, (value, source)| Explained { key, value, source };
        vec![
            row("readonly", (settings.readonly.to_string(), readonly)),
            row("skin", (settings.skin.name().to_string(), source(&|c| c.skin.is_some(), self.skin.is_some()))),
            row(
                "default_namespace",
                (
                    settings.default_namespace.clone().unwrap_or_else(none),
                    source(&|c| c.default_namespace.is_some(), self.default_namespace.is_some()),
                ),
            ),
            row(
                "default_view",
                (
                    settings.default_view.clone().unwrap_or_else(none),
                    if settings.default_view.is_some() { Source::TopLevel } else { Source::Default },
                ),
            ),
            row("alias", (settings.alias.clone().unwrap_or_else(none), source(&|c| c.alias.is_some(), false))),
            row(
                "helm_values",
                (
                    settings.helm_values.name().to_string(),
                    source(&|c| c.helm_values.is_some(), self.helm_values.is_some()),
                ),
            ),
            row(
                "pvc_browser_image",
                (
                    settings.pvc_browser_image.clone(),
                    source(&|c| c.pvc_browser_image.is_some(), self.pvc_browser_image.is_some()),
                ),
            ),
            row(
                "pvc_browser_root",
                (
                    settings.pvc_browser_root.to_string(),
                    source(&|c| c.pvc_browser_root.is_some(), self.pvc_browser_root.is_some()),
                ),
            ),
            row("aliases", count(settings.aliases.len())),
            row("guardrails", count(settings.guardrails.len())),
            row(
                "update_check",
                (
                    self.update_check.unwrap_or(true).to_string(),
                    if self.update_check.is_some() { Source::TopLevel } else { Source::Default },
                ),
            ),
        ]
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

    fn explained(toml: &str, ctx: &str, cli: bool) -> Vec<Explained> {
        parse(toml).unwrap().0.explain(ctx, cli)
    }

    fn of<'a>(all: &'a [Explained], key: &str) -> &'a Explained {
        all.iter().find(|e| e.key == key).unwrap()
    }

    #[test]
    fn explain_says_where_readonly_comes_from() {
        let toml = "readonly = false\n[[context]]\nmatch = \"*payments*\"\nreadonly = true\n";
        let e = explained(toml, "payments-prod", false);
        assert_eq!(of(&e, "readonly").value, "true");
        assert_eq!(of(&e, "readonly").source, Source::Context(1, "*payments*".into()));
        assert_eq!(of(&e, "readonly").source.describe(), "from [[context]] #1 match \"*payments*\"");
        assert_eq!(of(&explained(toml, "other", false), "readonly").source, Source::TopLevel);
        assert_eq!(of(&explained(toml, "payments-prod", true), "readonly").source, Source::Flag);
        assert_eq!(of(&explained("", "x", false), "readonly").source, Source::Default);
    }

    #[test]
    fn explain_agrees_with_settings_for() {
        let toml = "skin = \"dark\"\ndefault_namespace = \"a\"\n[[context]]\nmatch = \"x*\"\nskin = \"light\"\n\
                    [[context]]\nmatch = \"x*\"\nskin = \"auto\"\ndefault_namespace = \"b\"\nalias = \"xx\"\n";
        let e = explained(toml, "x1", false);
        assert_eq!(of(&e, "skin").value, "light");
        assert_eq!(of(&e, "default_namespace").source, Source::Context(2, "x*".into()));
        assert_eq!(of(&e, "alias").value, "xx");
        assert_eq!(of(&explained(toml, "y", false), "skin").source, Source::TopLevel);
    }

    /// What `:config` must show for each key, from the settings the app
    /// actually uses.
    fn from_settings(s: &Settings) -> Vec<(&'static str, String)> {
        let none = || "(none)".to_string();
        vec![
            ("readonly", s.readonly.to_string()),
            ("skin", s.skin.name().to_string()),
            ("default_namespace", s.default_namespace.clone().unwrap_or_else(none)),
            ("default_view", s.default_view.clone().unwrap_or_else(none)),
            ("alias", s.alias.clone().unwrap_or_else(none)),
            ("helm_values", s.helm_values.name().to_string()),
            ("pvc_browser_image", s.pvc_browser_image.clone()),
            ("pvc_browser_root", s.pvc_browser_root.to_string()),
            ("aliases", s.aliases.len().to_string()),
            ("guardrails", s.guardrails.len().to_string()),
        ]
    }

    #[test]
    fn explain_matches_settings_for_across_configs_contexts_and_the_flag() {
        let configs = [
            "",
            "readonly = true\nskin = \"light\"\ndefault_namespace = \"top\"\ndefault_view = \"deploy\"\n",
            "readonly = false\n[aliases]\ndp = \"deployments\"\n[[context]]\nmatch = \"*prod*\"\nreadonly = true\n\
             [[context]]\nmatch = \"*\"\nskin = \"dark\"\nalias = \"any\"\n",
            // The first match sets other keys only: the rest fall through.
            "readonly = true\nskin = \"light\"\n[[context]]\nmatch = \"*prod*\"\nalias = \"p\"\n\
             [[context]]\nmatch = \"eu-*\"\nreadonly = false\n\
             [[guardrail]]\ndeny = true\n",
            "[[context]]\nmatch = \"*staging*\"\ndefault_namespace = \"web\"\n\
             [[context]]\nmatch = \"*\"\nskin = \"high-contrast\"\n",
            "pvc_browser_image = \"a:1\"\n[[context]]\nmatch = \"*prod*\"\npvc_browser_root = true\n\
             [[context]]\nmatch = \"*staging*\"\npvc_browser_image = \"b:2\"\n",
        ];
        let contexts = ["eu-prod-1", "payments-staging", "sandbox", "dev", "arn:aws:eks:eu-west-1:1:cluster/prod-eu"];
        for toml in configs {
            let config = parse(toml).unwrap().0;
            for context in contexts {
                for cli in [false, true] {
                    let explained = config.explain(context, cli);
                    let want = from_settings(&config.settings_for(context, cli));
                    // `update_check` is the top level's alone: no context's setting.
                    let got: Vec<_> = explained
                        .iter()
                        .filter(|e| e.key != "update_check")
                        .map(|e| (e.key, e.value.clone()))
                        .collect();
                    assert_eq!(got, want, "{toml:?} {context} --readonly={cli}");
                    // And a section named as the source matches and sets it.
                    for e in &explained {
                        if let Source::Context(n, pattern) = &e.source {
                            let c = &config.contexts[n - 1];
                            assert!(glob(pattern, context) && c.pattern == *pattern, "{e:?}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_matching_section_without_readonly_falls_through() {
        let toml = "readonly = true\n[[context]]\nmatch = \"*prod*\"\nalias = \"p\"\n\
                    [[context]]\nmatch = \"eu-*\"\nreadonly = false\n";
        let config = parse(toml).unwrap().0;
        // eu-prod: #1 matches but doesn't set readonly; #2 does.
        let e = config.explain("eu-prod", false);
        assert_eq!(
            (of(&e, "readonly").value.as_str(), &of(&e, "readonly").source),
            ("false", &Source::Context(2, "eu-*".into()))
        );
        assert_eq!(of(&e, "alias").source, Source::Context(1, "*prod*".into()));
        assert!(!config.settings_for("eu-prod", false).readonly);
        // us-prod: only #1 matches: readonly from the top level.
        let e = config.explain("us-prod", false);
        assert_eq!((of(&e, "readonly").value.as_str(), &of(&e, "readonly").source), ("true", &Source::TopLevel));
        assert!(config.settings_for("us-prod", false).readonly);
        // With no top level either: the default.
        let config = parse("[[context]]\nmatch = \"*\"\nalias = \"a\"\n").unwrap().0;
        let e = config.explain("team-a", false);
        assert_eq!((of(&e, "readonly").value.as_str(), &of(&e, "readonly").source), ("false", &Source::Default));
        assert!(!config.settings_for("team-a", false).readonly);
    }

    #[test]
    fn explain_has_no_badge() {
        let e = explained("[[context]]\nmatch = \"*\"\nbadge = \"ops\"\n", "payments-prod", false);
        assert!(e.iter().all(|e| e.key != "badge"), "{e:?}");
    }

    #[test]
    fn explain_counts_aliases_and_guardrails() {
        let toml = "[aliases]\ndp = \"deployments\"\n[[guardrail]]\ndeny = true\n";
        let e = explained(toml, "x", false);
        assert_eq!((of(&e, "aliases").value.as_str(), &of(&e, "aliases").source), ("1", &Source::TopLevel));
        assert_eq!(of(&e, "guardrails").value, "1");
        assert_eq!(of(&explained("", "x", false), "guardrails").source, Source::Default);
    }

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
    fn type_errors_name_their_section() {
        let e = err("[[context]]\nmatch = \"a\"\n[[context]]\nmatch = \"b\"\nreadonly = \"yes\"\n");
        assert!(e.starts_with("context 2: "), "{e}");
        let e = err("[[guardrail]]\ndeny = true\nresources = \"pods\"\n");
        assert!(e.starts_with("guardrail 1: "), "{e}");
        let e = err("readonly = \"yes\"\n");
        assert!(e.starts_with("config: "), "{e}");
        assert!(err("context = 1\n").starts_with("config: "));
    }

    #[test]
    fn the_base_directory_is_never_relative() {
        let os = |s: &str| Some(std::ffi::OsString::from(s));
        assert_eq!(base_dir(os("/xdg"), os("/home/me"), ".config"), Some(PathBuf::from("/xdg")));
        assert_eq!(base_dir(os(""), os("/home/me"), ".config"), Some(PathBuf::from("/home/me/.config")));
        assert_eq!(base_dir(None, os("/home/me"), ".config"), Some(PathBuf::from("/home/me/.config")));
        // Neither set, or set to something relative: no file at all, rather
        // than one in the current directory.
        assert_eq!(base_dir(None, None, ".config"), None);
        assert_eq!(base_dir(os(""), os(""), ".config"), None);
        assert_eq!(base_dir(os("rel"), os("home"), ".config"), None);
    }

    #[test]
    fn explicit_path_is_used_as_is() {
        assert_eq!(config_path(Some(Path::new("/x/c.toml"))), Some(PathBuf::from("/x/c.toml")));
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
    fn argo_actions_are_guardrail_actions() {
        let (config, _) =
            parse("[[guardrail]]\ndeny = true\nactions = [\"refresh\", \"sync\", \"terminate\"]\n").unwrap();
        assert_eq!(config.guardrails[0].actions, [GuardAction::Refresh, GuardAction::Sync, GuardAction::Terminate]);
    }

    #[test]
    fn rollout_actions_are_guardrail_actions() {
        let (config, _) = parse("[[guardrail]]\ndeny = true\nactions = [\"promote\", \"abort\", \"retry\"]\n").unwrap();
        assert_eq!(config.guardrails[0].actions, [GuardAction::Promote, GuardAction::Abort, GuardAction::Retry]);
        // The names the Rollout actions go by.
        use crate::model::argo::RolloutAction::*;
        for (action, guard) in [
            (Promote, GuardAction::Promote),
            (PromoteFull, GuardAction::Promote),
            (Abort, GuardAction::Abort),
            (Retry, GuardAction::Retry),
        ] {
            assert_eq!(GuardAction::parse(action.guardrail()), Some(guard));
        }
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
    fn old_badge_keys_parse_and_are_ignored() {
        let (c, warnings) = parse(
            "badge = \"top\"\nbadge_color = \"red\"\n[[context]]\nmatch = \"*prod*\"\nbadge = 3\n\
             badge_color = \"pink\"\nalias = \"p\"\nreadonly = true\n",
        )
        .unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(c.old_badge_keys);
        let s = c.settings_for("eu-prod", false);
        assert_eq!((s.alias.as_deref(), s.readonly), (Some("p"), true), "the other keys still apply");
        // Either key alone, at either level, counts.
        assert!(ok("badge_color = \"blue\"\n").old_badge_keys);
        assert!(ok("[[context]]\nmatch = \"x\"\nbadge = \"dev\"\n").old_badge_keys);
        assert!(!ok("[[context]]\nmatch = \"x\"\nalias = \"dev\"\n").old_badge_keys);
        assert!(!ok("").old_badge_keys);
    }

    #[test]
    fn alias_is_first_match_wins_per_key() {
        let c = ok(
            "[[context]]\nmatch = \"eu-*\"\nalias = \"europe\"\n[[context]]\nmatch = \"eu-prod\"\nalias = \"nope\"\nreadonly = true\n",
        );
        let s = c.settings_for("eu-prod", false);
        assert_eq!(s.alias.as_deref(), Some("europe"));
        assert!(s.readonly, "other keys still fall through");
        assert_eq!(c.settings_for("us", false).alias, None);
        assert_eq!(ok("[[context]]\nmatch = \"x\"\nalias = \"  \"\n").settings_for("x", false).alias, None);
        assert!(err("[[context]]\nmatch = \"a\"\nalias = 3\n").starts_with("context 1: "));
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

    /// A temp dir of this test's own.
    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("k9srs-config-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// The template with its example settings turned on: a `# ` before a
    /// `key = ` or a `[section]` removed, prose left alone.
    fn uncommented(text: &str) -> String {
        text.lines()
            .map(|l| match l.strip_prefix("# ") {
                Some(rest)
                    if rest.starts_with('[')
                        || rest.split_once(" = ").is_some_and(|(k, _)| {
                            !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                        }) =>
                {
                    format!("{rest}\n")
                }
                _ => format!("{l}\n"),
            })
            .collect()
    }

    #[test]
    fn the_template_is_an_empty_config() {
        assert_eq!(parse(TEMPLATE), Ok((Config::default(), Vec::new())));
        assert!(TEMPLATE.lines().all(|l| l.is_empty() || l.starts_with('#')), "{TEMPLATE}");
    }

    #[test]
    fn helm_values_parses_per_context_and_the_first_matching_section_wins() {
        let c = ok("helm_values = \"strings\"\n[[context]]\nmatch = \"*prod*\"\nhelm_values = \"all\"\n\
                    [[context]]\nmatch = \"*\"\nhelm_values = \"secrets\"\n");
        assert_eq!((c.helm_values, c.contexts[0].helm_values), (Some(HelmValues::Strings), Some(HelmValues::All)));
        assert_eq!(c.settings_for("eu-prod", false).helm_values, HelmValues::All);
        assert_eq!(c.settings_for("dev", false).helm_values, HelmValues::Secrets);
        assert_eq!(ok("helm_values = \"strings\"\n").settings_for("dev", false).helm_values, HelmValues::Strings);
        assert_eq!(ok("").settings_for("dev", false).helm_values, HelmValues::Secrets, "the default");
        let e = err("helm_values = \"some\"\n");
        assert!(e.contains("helm_values") && e.contains("secrets, strings or all"), "{e}");
        assert!(err("[[context]]\nmatch = \"a\"\nhelm_values = 1\n").contains("context 1"));
    }

    #[test]
    fn the_pvc_browser_keys_parse_per_context_and_the_first_matching_section_wins() {
        let c = ok("pvc_browser_image = \"alpine:3.20\"\npvc_browser_root = false\n\
                    [[context]]\nmatch = \"*prod*\"\npvc_browser_root = true\n\
                    [[context]]\nmatch = \"*\"\npvc_browser_image = \"busybox:1.37\"\npvc_browser_root = false\n");
        assert_eq!((c.pvc_browser_image.as_deref(), c.pvc_browser_root), (Some("alpine:3.20"), Some(false)));
        assert_eq!(c.contexts[0].pvc_browser_root, Some(true));
        let s = c.settings_for("eu-prod", false);
        assert_eq!((s.pvc_browser_image.as_str(), s.pvc_browser_root), ("busybox:1.37", true));
        let s = c.settings_for("dev", false);
        assert_eq!((s.pvc_browser_image.as_str(), s.pvc_browser_root), ("busybox:1.37", false));
        let s = ok("pvc_browser_image = \"alpine:3.20\"\n").settings_for("dev", false);
        assert_eq!((s.pvc_browser_image.as_str(), s.pvc_browser_root), ("alpine:3.20", false));
        let s = ok("").settings_for("dev", false);
        assert_eq!((s.pvc_browser_image.as_str(), s.pvc_browser_root), ("busybox:1.36", false), "the defaults");
        assert_eq!(Settings::default().pvc_browser_image, "busybox:1.36");
    }

    #[test]
    fn wrong_pvc_browser_values_name_their_section() {
        assert!(err("pvc_browser_image = 3\n").starts_with("config: "));
        assert!(err("pvc_browser_root = \"yes\"\n").starts_with("config: "));
        assert!(err("[[context]]\nmatch = \"a\"\npvc_browser_root = 1\n").starts_with("context 1: "));
        let e = err("[[context]]\nmatch = \"a\"\n[[context]]\nmatch = \"b\"\npvc_browser_image = true\n");
        assert!(e.starts_with("context 2: "), "{e}");
        let e = err("pvc_browser_image = \"  \"\n");
        assert_eq!(e, "config: pvc_browser_image is empty");
        let e = err("[[context]]\nmatch = \"a\"\npvc_browser_image = \"\"\n");
        assert_eq!(e, "context 1: pvc_browser_image is empty");
    }

    #[test]
    fn browse_is_a_guardrail_action() {
        let c = ok("[[guardrail]]\ndeny = true\nactions = [\"browse\", \"shell\"]\n");
        assert_eq!(c.guardrails[0].actions, [GuardAction::Browse, GuardAction::Shell]);
        assert_eq!(GuardAction::Browse.name(), "browse");
    }

    #[test]
    fn explain_says_where_the_pvc_browser_keys_come_from() {
        let toml = "pvc_browser_image = \"alpine:3.20\"\n[[context]]\nmatch = \"*prod*\"\npvc_browser_root = true\n";
        let e = explained(toml, "eu-prod", false);
        assert_eq!(
            (of(&e, "pvc_browser_image").value.as_str(), &of(&e, "pvc_browser_image").source),
            ("alpine:3.20", &Source::TopLevel)
        );
        assert_eq!(
            (of(&e, "pvc_browser_root").value.as_str(), &of(&e, "pvc_browser_root").source),
            ("true", &Source::Context(1, "*prod*".into()))
        );
        let e = explained("", "dev", false);
        assert_eq!(
            (of(&e, "pvc_browser_image").value.as_str(), &of(&e, "pvc_browser_image").source),
            ("busybox:1.36", &Source::Default)
        );
        assert_eq!(
            (of(&e, "pvc_browser_root").value.as_str(), &of(&e, "pvc_browser_root").source),
            ("false", &Source::Default)
        );
    }

    #[test]
    fn explain_says_where_helm_values_comes_from() {
        let toml = "helm_values = \"strings\"\n[[context]]\nmatch = \"*prod*\"\nhelm_values = \"all\"\n";
        let e = explained(toml, "eu-prod", false);
        assert_eq!(of(&e, "helm_values").value, "all");
        assert_eq!(of(&e, "helm_values").source, Source::Context(1, "*prod*".into()));
        let e = explained(toml, "dev", false);
        assert_eq!(
            (of(&e, "helm_values").value.as_str(), &of(&e, "helm_values").source),
            ("strings", &Source::TopLevel)
        );
        let e = explained("", "dev", false);
        assert_eq!(
            (of(&e, "helm_values").value.as_str(), &of(&e, "helm_values").source),
            ("secrets", &Source::Default)
        );
    }

    #[test]
    fn the_template_shows_every_key() {
        let (c, warnings) = parse(&uncommented(TEMPLATE)).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert!(c.skin.is_some() && c.readonly.is_some() && c.update_check.is_some());
        assert!(c.default_namespace.is_some() && c.default_view.is_some());
        assert_eq!(c.helm_values, Some(HelmValues::Secrets));
        assert_eq!((c.pvc_browser_image.as_deref(), c.pvc_browser_root), (Some("busybox:1.36"), Some(false)));
        assert!(!c.aliases.is_empty());
        let ctx = c.contexts.last().unwrap();
        assert!(!ctx.pattern.is_empty());
        assert!(ctx.alias.is_some());
        assert!(ctx.readonly.is_some() && ctx.skin.is_some() && ctx.default_namespace.is_some());
        assert_eq!(ctx.helm_values, Some(HelmValues::All));
        // Root is no example for prod: a private registry's image is.
        assert_eq!(ctx.pvc_browser_root, None);
        assert_eq!(ctx.pvc_browser_image.as_deref(), Some("registry.example.com/busybox:1.36"));
        let g = &c.guardrails[0];
        assert!(!g.contexts.is_empty() && !g.namespaces.is_empty() && !g.resources.is_empty());
        assert!(!g.actions.is_empty() && g.reason.is_some());
    }

    #[test]
    fn the_template_lists_every_guardrail_action() {
        let from = TEMPLATE.find("# Actions: ").expect("an Actions line") + "# Actions: ".len();
        let end = from + TEMPLATE[from..].find('.').expect("the list ends with a full stop");
        let listed: Vec<&str> = TEMPLATE[from..end].split_whitespace().filter(|w| *w != "#").collect();
        let every: Vec<&str> = GuardAction::ALL.iter().map(|a| a.name()).collect();
        assert_eq!(listed, every);
        for a in GuardAction::ALL {
            assert_eq!(GuardAction::parse(a.name()), Some(*a));
        }
    }

    #[test]
    fn the_template_explains_context_matching_with_the_exception_first() {
        for words in ["`*` is any text", "`?` one character", "whole name", "case matters", "first matching section"] {
            assert!(TEMPLATE.contains(words), "{words:?} in {TEMPLATE}");
        }
        let (c, _) = parse(&uncommented(TEMPLATE)).unwrap();
        let patterns: Vec<_> = c.contexts.iter().map(|s| (s.pattern.as_str(), s.readonly)).collect();
        assert_eq!(patterns, [("*preprod*", Some(false)), ("*prod*", Some(true))]);
        assert!(!TEMPLATE.contains("badge"), "{TEMPLATE}");
    }

    const MINE: &str = "[[context]]\nmatch = \"*local*\"\nbadge_color = \"red\"\n";

    /// FNV-1a, 64-bit: a hash that is the same on every build, for pins.
    fn fnv1a(text: &str) -> u64 {
        text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3))
    }

    /// (length, FNV-1a) of each [`PAST_HELP`] entry, in order.
    const PAST_HELP_PINS: [(usize, u64); 6] = [
        (1363, 0x2616_5b3a_cc59_96f7),
        (1509, 0x3a97_de7d_79d0_3a68),
        (1534, 0x6173_438c_4510_c9f6),
        (1495, 0x18fb_06ca_fd08_856a),
        (1767, 0xd4d8_1355_2587_7d5f),
        (2119, 0xa0c1_f11c_977f_f384),
    ];
    /// (length, FNV-1a) of [`TEMPLATE`].
    const TEMPLATE_PIN: (usize, u64) = (2590, 0x2219_355d_89d9_e50e);

    #[test]
    fn the_template_and_every_past_help_block_are_pinned() {
        const HOW: &str = "append the old TEMPLATE text (`git show HEAD:src/config.rs`) to PAST_HELP, \
                           pin it in PAST_HELP_PINS, then re-pin TEMPLATE_PIN";
        let pin = |text: &str| (text.len(), fnv1a(text));
        assert_eq!(PAST_HELP.len(), PAST_HELP_PINS.len(), "PAST_HELP and PAST_HELP_PINS differ in length: {HOW}");
        for (i, (old, want)) in PAST_HELP.iter().zip(PAST_HELP_PINS).enumerate() {
            assert_eq!(
                pin(old),
                want,
                "PAST_HELP[{i}] changed: a past help block must stay as k9s-rs wrote it, byte for byte \
                 (or, if it was just appended, pin it: {HOW})"
            );
        }
        assert_eq!(pin(TEMPLATE), TEMPLATE_PIN, "TEMPLATE changed: {HOW}");
    }

    #[test]
    fn every_past_help_block_is_replaced_and_the_rest_kept() {
        for old in PAST_HELP {
            assert_eq!(refresh_help(&format!("{old}{MINE}")), Some(format!("{TEMPLATE}{MINE}")));
            assert_eq!(refresh_help(old), Some(TEMPLATE.to_owned()));
        }
        // The rest is kept byte for byte, odd bytes and all.
        let rest = "\n\n# my own note\r\nskin = \"dark\"   \n\t\n";
        assert_eq!(refresh_help(&format!("{}{rest}", PAST_HELP[0])), Some(format!("{TEMPLATE}{rest}")));
    }

    #[test]
    fn a_crlf_past_help_block_is_replaced_with_crlf_help() {
        let crlf = |s: &str| s.replace('\n', "\r\n");
        let text = format!("{}{}", crlf(PAST_HELP[2]), crlf(MINE));
        assert_eq!(refresh_help(&text), Some(format!("{}{}", crlf(TEMPLATE), crlf(MINE))));
    }

    #[test]
    fn an_edited_or_current_help_block_is_left_alone() {
        assert_eq!(refresh_help(&format!("{TEMPLATE}{MINE}")), None);
        assert_eq!(refresh_help(TEMPLATE), None);
        assert!(!PAST_HELP.contains(&TEMPLATE));
        for old in PAST_HELP {
            let edited = old.replacen("# Colours", "# Colors", 1);
            assert_ne!(edited, old);
            assert_eq!(refresh_help(&format!("{edited}{MINE}")), None);
            // Cut short, or not at the very start.
            assert_eq!(refresh_help(&old[..old.len() - 2]), None);
            assert_eq!(refresh_help(&format!("\n{old}")), None);
            assert_eq!(refresh_help(&format!("{MINE}{old}")), None);
        }
        assert_eq!(refresh_help(""), None);
        assert_eq!(refresh_help(MINE), None);
    }

    #[test]
    fn a_successful_save_leaves_a_failed_edit_kept_earlier() {
        let dir = std::env::temp_dir().join(format!("k9s-rs-failed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let kept = failed_edit_path(&path);
        assert_eq!(kept, dir.join("config.toml.k9srs-failed"));
        std::fs::write(&kept, "old edit").unwrap();
        save(&path, "skin = \"dark\"\n").unwrap();
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "old edit");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "skin = \"dark\"\n");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_save_leaves_the_kept_edit_in_place() {
        let dir = scratch("failed-keeps");
        // A directory where the file should be: the save fails.
        let path = dir.join("config.toml");
        std::fs::create_dir_all(path.join("inside")).unwrap();
        let kept = failed_edit_path(&path);
        std::fs::write(&kept, "my edit").unwrap();
        assert!(save(&path, "skin = \"dark\"\n").is_err());
        assert_eq!(std::fs::read_to_string(&kept).unwrap(), "my edit");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_creates_the_directory_and_leaves_no_temp_file() {
        let dir = scratch("save-new");
        let path = dir.join("k9s-rs").join("config.toml");
        save(&path, "skin = \"dark\"\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "skin = \"dark\"\n");
        save(&path, "skin = \"light\"\n").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "skin = \"light\"\n");
        let names: Vec<_> =
            std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["config.toml"]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_writes_through_a_dangling_symlink() {
        let dir = scratch("save-dangling");
        std::fs::create_dir_all(dir.join("cfg")).unwrap();
        // Relative, as dotfile managers often make them; the target's
        // directory doesn't exist yet either.
        let link = dir.join("cfg").join("config.toml");
        std::os::unix::fs::symlink("../dotfiles/k9s.toml", &link).unwrap();
        save(&link, "skin = \"light\"\n").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink(), "the link stays");
        assert_eq!(std::fs::read_to_string(dir.join("dotfiles").join("k9s.toml")).unwrap(), "skin = \"light\"\n");
        assert_eq!(std::fs::read_to_string(&link).unwrap(), "skin = \"light\"\n");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn save_keeps_the_mode_and_writes_through_a_symlink() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("save-link");
        let real = dir.join("dotfiles").join("k9s.toml");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o600)).unwrap();
        let link = dir.join("config.toml");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        save(&link, "readonly = true\n").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_to_string(&real).unwrap(), "readonly = true\n");
        assert_eq!(std::fs::metadata(&real).unwrap().permissions().mode() & 0o777, 0o600);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
