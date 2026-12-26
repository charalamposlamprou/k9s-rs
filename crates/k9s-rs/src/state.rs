//! What is remembered between runs, per context: the namespace last used and
//! the recent ones behind the `1`–`5` keys. Kept in
//! `$XDG_STATE_HOME/k9s-rs/state.toml`, else `~/.local/state/k9s-rs/state.toml`.
//!
//! ```toml
//! [contexts."kind-dev"]
//! namespace = "shop"            # absent: all namespaces
//! favourites = ["shop", "default"]
//! ```

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use app::Remembered;
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Serialize, Deserialize)]
struct File {
    /// The version that last ran, for the notice after an upgrade.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(default)]
    contexts: BTreeMap<String, Entry>,
}

fn read(path: &Path) -> Option<File> {
    toml::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// The version that last ran; `None` on a first start.
pub fn last_version(path: &Path) -> Option<String> {
    read(path)?.version
}

/// Records `version` as the one that last ran, keeping the rest.
pub fn remember_version(path: &Path, version: &str) -> std::io::Result<()> {
    let mut file = read(path).unwrap_or_default();
    if file.version.as_deref() == Some(version) {
        return Ok(());
    }
    file.version = Some(version.to_string());
    write(path, &file)
}

fn write(path: &Path, file: &File) -> std::io::Result<()> {
    let text = toml::to_string(file).map_err(std::io::Error::other)?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Entry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    namespace: Option<String>,
    #[serde(default)]
    favourites: Vec<String>,
}

pub fn default_path() -> Option<PathBuf> {
    crate::logging::default_path().map(|log| log.with_file_name("state.toml"))
}

/// What is remembered; a missing or unreadable file remembers nothing.
pub fn load(path: &Path) -> HashMap<String, Remembered> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return HashMap::new(),
        Err(e) => {
            tracing::warn!("reading {}: {e}", path.display());
            return HashMap::new();
        }
    };
    match toml::from_str::<File>(&text) {
        Ok(file) => file
            .contexts
            .into_iter()
            .map(|(name, e)| {
                (name, Remembered { namespace: e.namespace, favourites: e.favourites })
            })
            .collect(),
        Err(e) => {
            tracing::warn!("{} is not valid, starting afresh: {e}", path.display());
            HashMap::new()
        }
    }
}

/// Writes the whole state, through a temporary file so a crash never leaves
/// half a file.
pub fn save(path: &Path, remembered: &HashMap<String, Remembered>) -> std::io::Result<()> {
    let file = File {
        version: read(path).and_then(|f| f.version),
        contexts: remembered
            .iter()
            .map(|(name, r)| {
                (
                    name.clone(),
                    Entry { namespace: r.namespace.clone(), favourites: r.favourites.clone() },
                )
            })
            .collect(),
    };
    write(path, &file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_version_survives_saving_the_namespaces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k9s-rs/state.toml");
        assert_eq!(last_version(&path), None, "a first start");
        remember_version(&path, "0.7.2").unwrap();
        save(&path, &HashMap::new()).unwrap();
        assert_eq!(last_version(&path).as_deref(), Some("0.7.2"));
    }

    #[test]
    fn state_round_trips_and_all_namespaces_is_no_namespace() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k9s-rs/state.toml");
        let mut state = HashMap::new();
        state.insert(
            "kind-dev".to_string(),
            Remembered {
                namespace: Some("shop".into()),
                favourites: vec!["shop".into(), "default".into()],
            },
        );
        state.insert("prod-eu".to_string(), Remembered { namespace: None, favourites: vec![] });
        save(&path, &state).unwrap();
        assert_eq!(load(&path), state);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.contains("[contexts.kind-dev]") && text.contains(r#"namespace = "shop""#),
            "{text}"
        );
    }

    #[test]
    fn missing_or_broken_files_remember_nothing() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load(&dir.path().join("none.toml")).is_empty());
        let path = dir.path().join("bad.toml");
        std::fs::write(&path, "contexts = 3").unwrap();
        assert!(load(&path).is_empty());
    }
}
