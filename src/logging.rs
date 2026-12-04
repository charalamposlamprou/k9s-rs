//! File logging. Never stdout or stderr: either would corrupt the TUI.

use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

/// Keeps the background log writer alive; logs are flushed when it drops.
pub struct LogGuard {
    pub path: PathBuf,
    _guard: WorkerGuard,
}

/// `$XDG_STATE_HOME/k9s-rs/k9s-rs.log`, falling back to `~/.local/state`
/// (the state file's directory), then to the temp directory: unlike the
/// state, the log must go somewhere.
pub fn default_log_path() -> PathBuf {
    let state = crate::config::base_dir(std::env::var_os("XDG_STATE_HOME"), std::env::var_os("HOME"), ".local/state")
        .unwrap_or_else(std::env::temp_dir);
    state.join("k9s-rs").join("k9s-rs.log")
}

pub fn init(path: Option<&Path>, filter: &str) -> Result<LogGuard> {
    let path = path.map(Path::to_path_buf).unwrap_or_else(default_log_path);
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(dir).with_context(|| format!("creating log directory {}", dir.display()))?;
    let file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("opening log file {}", path.display()))?;
    let (writer, guard) = tracing_appender::non_blocking(file);
    let filter = EnvFilter::try_new(filter).with_context(|| format!("invalid log filter {filter:?}"))?;
    tracing_subscriber::fmt().with_env_filter(filter).with_writer(writer).with_ansi(false).init();
    Ok(LogGuard { path, _guard: guard })
}
