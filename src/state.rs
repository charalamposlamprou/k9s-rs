//! What k9s-rs remembers between runs: per context, the namespaces on the
//! 1-9 keys and the last one used. Our own TOML, in
//! `$XDG_STATE_HOME/k9s-rs/state.toml`.
//!
//! Losing it costs little, so a missing or broken file is an empty state
//! and a failed save is only logged.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

/// One context's namespaces.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remembered {
    /// The namespaces on 1-9, in order.
    #[serde(default)]
    pub favorites: Vec<String>,
    /// The last namespace used (never "all").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// By context name.
    #[serde(default)]
    pub contexts: BTreeMap<String, Remembered>,
}

/// `$XDG_STATE_HOME/k9s-rs/state.toml`, falling back to `~/.local/state`,
/// like the log; `None` when neither variable is set (nothing is
/// remembered then).
pub fn state_path() -> Option<PathBuf> {
    let base = crate::config::base_dir(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"), ".local/state")?;
    Some(base.join("k9s-rs").join("state.toml"))
}

/// The state at `path`; empty if the file is missing or broken (logged).
pub fn load_state(path: &Path) -> State {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return State::default(),
        Err(e) => {
            tracing::warn!(path = %path.display(), "reading state: {e}");
            return State::default();
        }
    };
    toml::from_str(&text).unwrap_or_else(|e| {
        tracing::warn!(path = %path.display(), "ignoring a broken state file: {e}");
        State::default()
    })
}

/// Writes `state` to `path` atomically: a temp file in the same directory,
/// then a rename, so a crash never leaves half a file.
pub fn save_state(path: &Path, state: &State) -> Result<(), String> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let text = toml::to_string(state).map_err(|e| e.to_string())?;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "state.toml".into());
    let tmp = dir.join(format!(".{name}.{}.{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let write = || -> std::io::Result<()> {
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("writing {}: {e}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("k9s-rs-state-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn sample() -> State {
        let mut s = State::default();
        s.contexts.insert(
            "kind-x".into(),
            Remembered { favorites: vec!["shop".into(), "default".into()], namespace: Some("shop".into()) },
        );
        s.contexts.insert("prod".into(), Remembered { favorites: vec!["payments".into()], namespace: None });
        s
    }

    #[test]
    fn save_then_load_round_trips() {
        let d = dir("roundtrip");
        let path = d.join("nested").join("state.toml");
        save_state(&path, &sample()).unwrap();
        assert_eq!(load_state(&path), sample());
        // Saving again replaces it, and leaves no temp file behind.
        let mut s = sample();
        s.contexts.remove("prod");
        save_state(&path, &s).unwrap();
        assert_eq!(load_state(&path), s);
        let left: Vec<_> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, vec![std::ffi::OsString::from("state.toml")]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("[contexts.kind-x]"), "{text}");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn missing_or_broken_files_are_empty() {
        let d = dir("broken");
        assert_eq!(load_state(&d.join("none.toml")), State::default());
        std::fs::create_dir_all(&d).unwrap();
        let path = d.join("state.toml");
        std::fs::write(&path, "contexts = 3\n[[[").unwrap();
        assert_eq!(load_state(&path), State::default());
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn an_unwritable_path_is_an_error() {
        let d = dir("unwritable");
        std::fs::create_dir_all(&d).unwrap();
        // A file where the directory should be.
        let blocker = d.join("file");
        std::fs::write(&blocker, "").unwrap();
        let err = save_state(&blocker.join("state.toml"), &sample()).unwrap_err();
        assert!(err.contains("file"), "{err}");
        let _ = std::fs::remove_dir_all(d);
    }

    #[test]
    fn state_lives_next_to_the_log() {
        // The test environment has HOME.
        let path = state_path().unwrap();
        assert_eq!(path.file_name().unwrap(), "state.toml");
        assert_eq!(path.parent(), crate::logging::default_log_path().parent());
    }
}
