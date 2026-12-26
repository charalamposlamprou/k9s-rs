//! Once a day at most, in the background, asks GitHub for the latest
//! release. The last check and its answer are kept in `update.toml` beside
//! `state.toml`, so a newer release shows at once on later starts. Any
//! failure is silent, and nothing waits for it.

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

const LATEST: &str = "https://api.github.com/repos/charalamposlamprou/k9s-rs/releases/latest";
const DAY: i64 = 86_400;

#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
struct Checked {
    /// Unix seconds of the last check.
    at: i64,
    /// The latest release then, without the `v`.
    latest: String,
}

pub fn path() -> Option<PathBuf> {
    crate::state::default_path().map(|p| p.with_file_name("update.toml"))
}

/// Starts the check unless it is turned off; a newer release than
/// `current` arrives as an event.
pub fn spawn(current: &'static str, path: PathBuf, events: UnboundedSender<app::Event>) {
    std::thread::spawn(move || {
        if let Some(newer) = check(current, &path, now(), fetch) {
            let _ = events.send(app::Event::NewRelease(newer));
        }
    });
}

/// What to announce: the remembered answer when it is fresh, else a new
/// one (remembered for a day). `fetch` gives the latest tag.
fn check(current: &str, path: &Path, now: i64, fetch: fn() -> Option<String>) -> Option<String> {
    let kept: Option<Checked> =
        std::fs::read_to_string(path).ok().and_then(|t| toml::from_str(&t).ok());
    let latest = match kept {
        Some(k) if now - k.at < DAY && now >= k.at => k.latest,
        _ => {
            let latest = fetch()?.trim_start_matches('v').to_string();
            let text = toml::to_string(&Checked { at: now, latest: latest.clone() }).ok()?;
            if let Some(dir) = path.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(path, text);
            latest
        }
    };
    (app::docs::version_tuple(&latest) > app::docs::version_tuple(current)).then_some(latest)
}

/// The latest release's tag, through the proxy the environment names; 3 s.
fn fetch() -> Option<String> {
    // ring, as the cluster connection (kube's rustls) uses: one crypto
    // provider in the binary. rustls calls ring deprecated for lacking
    // post-quantum key exchange; this is one GET to GitHub.
    #[allow(deprecated)]
    let ring = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let tls = ureq::tls::TlsConfig::builder().unversioned_rustls_crypto_provider(ring).build();
    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .timeout_global(Some(Duration::from_secs(3)))
            .tls_config(tls)
            .build(),
    );
    let mut answer = agent
        .get(LATEST)
        .header("Accept", "application/vnd.github+json")
        .header("User-Agent", concat!("k9s-rs/", env!("CARGO_PKG_VERSION")))
        .call()
        .ok()?;
    let release: serde_json::Value = answer.body_mut().read_json().ok()?;
    release["tag_name"].as_str().map(String::from)
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fresh_answer_is_used_and_an_old_one_asked_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k9s-rs/update.toml");
        assert_eq!(
            check("0.8.10", &path, 1_000_000, || Some("v0.9.0".into())),
            Some("0.9.0".into())
        );
        // Within a day: the kept answer, no asking (a failing fetch shows it).
        assert_eq!(check("0.8.10", &path, 1_000_000 + 3600, || None), Some("0.9.0".into()));
        assert_eq!(check("0.9.0", &path, 1_000_000 + 3600, || None), None, "not newer");
        // A day later it asks again; a failure says nothing.
        assert_eq!(check("0.8.10", &path, 1_000_000 + DAY + 1, || None), None);
        assert_eq!(check("0.8.10", &path, 1_000_000 + DAY + 1, || Some("v0.8.9".into())), None);
    }
}

#[cfg(test)]
mod one_crypto_provider {
    /// The update check's TLS must not bring in a second rustls provider:
    /// with two, rustls can't pick one and building the cluster client
    /// panics at startup.
    #[tokio::test]
    async fn the_cluster_client_builds_with_this_binarys_features() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kubeconfig");
        let config = "apiVersion: v1\nkind: Config\ncurrent-context: c\nclusters:\n- name: c\n  cluster: {server: \"https://127.0.0.1:1\"}\nusers:\n- name: u\n  user: {token: t}\ncontexts:\n- name: c\n  context: {cluster: c, user: u}\n";
        std::fs::write(&path, config).unwrap();
        assert!(cluster::k8s::KubeCluster::connect(None, Some(&path)).await.is_ok());
    }
}
