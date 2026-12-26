//! The log goes to a file, never to stdout or stderr: the terminal belongs to
//! the UI. The filter is `--log-level` or `K9SRS_LOG` (an `EnvFilter` string),
//! default `info`.
//!
//! Some dependencies log what they carry: kube-client writes whole response
//! bodies (secrets among them) at warn and below, and the HTTP stack writes
//! headers (bearer tokens) at trace. Those are capped whatever `K9SRS_LOG`
//! says.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

/// `$XDG_STATE_HOME/k9s-rs/k9s-rs.log`, else `~/.local/state/k9s-rs/k9s-rs.log`.
pub fn default_path() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|h| h.join(".local/state")))?;
    Some(state.join("k9s-rs").join("k9s-rs.log"))
}

/// Starts logging to `path`. Keep the guard alive until exit so lines flush.
pub fn init(path: &Path, level: Option<&str>) -> Result<WorkerGuard> {
    let dir = path.parent().context("log path has no directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .with_context(|| format!("opening {}", path.display()))?;
    let (writer, guard) = tracing_appender::non_blocking(file);
    let filter = filter(level);
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .try_init()
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(guard)
}

/// Directives that always apply, after the user's.
const CAPS: [&str; 6] = [
    "kube_client=error",
    "kube=error",
    "hyper=warn",
    "hyper_util=warn",
    "h2=warn",
    "tower_http=warn",
];

fn filter(user: Option<&str>) -> EnvFilter {
    let mut filter =
        user.and_then(|u| EnvFilter::try_new(u).ok()).unwrap_or_else(|| EnvFilter::new("info"));
    for cap in CAPS {
        filter = filter.add_directive(cap.parse().expect("valid directive"));
    }
    filter
}

/// Panics are logged before the default hook runs.
pub fn log_panics() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!("panic: {info}");
        default(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_bodies_never_reach_the_log() {
        use tracing_subscriber::layer::SubscriberExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("caps.log");
        let file = std::fs::File::create(&path).unwrap();
        let subscriber = tracing_subscriber::registry()
            .with(tracing_subscriber::fmt::layer().with_writer(std::sync::Mutex::new(file)))
            .with(filter(Some("trace")));
        tracing::subscriber::with_default(subscriber, || {
            tracing::warn!(target: "kube_client::client", "{{\"data\":{{\"password\":\"hunter2\"}}}}");
            tracing::trace!(target: "h2::frame", "authorization: Bearer abc");
            tracing::error!(target: "kube_client::client::builder", "failed with status 503");
            tracing::trace!(target: "k9s_rs", "our own trace");
        });
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("hunter2") && !text.contains("Bearer"), "{text}");
        assert!(
            text.contains("failed with status 503") && text.contains("our own trace"),
            "{text}"
        );
    }

    #[test]
    fn lines_go_to_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/k9s-rs.log");
        let guard = init(&path, None).unwrap();
        tracing::info!("hello from the test");
        drop(guard);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("hello from the test"), "{text}");
    }
}
