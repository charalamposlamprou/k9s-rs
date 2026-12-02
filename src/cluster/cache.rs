//! Discovery results kept on disk per context, so `:` completes every kind
//! (CRDs too) from the first keypress while fresh discovery runs.

use std::fs;
use std::path::PathBuf;

use crate::model::registry::ResourceKind;

/// `$XDG_CACHE_HOME/k9s-rs/<context>/discovery.json`, `~/.cache` by default.
pub fn discovery_path(context: &str) -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    let dir: String =
        context.chars().map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' }).collect();
    Some(base.join("k9s-rs").join(dir).join("discovery.json"))
}

pub fn load(path: &PathBuf) -> Option<Vec<ResourceKind>> {
    let data = fs::read(path).ok()?;
    serde_json::from_slice(&data).map_err(|e| tracing::warn!("ignoring {}: {e}", path.display())).ok()
}

pub fn save(path: &PathBuf, kinds: &[ResourceKind]) {
    let res = path
        .parent()
        .map_or(Ok(()), fs::create_dir_all)
        .and_then(|_| fs::write(path, serde_json::to_vec(kinds).unwrap_or_default()));
    if let Err(e) = res {
        tracing::warn!("caching discovery to {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::registry::Registry;

    #[test]
    fn round_trip() {
        let dir = std::env::temp_dir().join(format!("k9srs-cache-{}", std::process::id()));
        let path = dir.join("ctx").join("discovery.json");
        let kinds = Registry::builtin().kinds().to_vec();
        save(&path, &kinds);
        assert_eq!(load(&path), Some(kinds));
        fs::write(&path, "not json").unwrap();
        assert_eq!(load(&path), None);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn context_names_become_safe_directories() {
        let p = discovery_path("arn:aws:eks:eu-west-1:123:cluster/prod").unwrap();
        assert!(p.to_string_lossy().contains("arn_aws_eks_eu-west-1_123_cluster_prod"));
    }
}
