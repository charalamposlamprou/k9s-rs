//! The last discovery of each context, so the first view (a CRD included)
//! opens before discovery answers. Kept in
//! `$XDG_CACHE_HOME/k9s-rs/<context>/discovery.json`, else under `~/.cache`.

use std::path::{Path, PathBuf};

use model::kinds::KindInfo;

pub fn dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| dirs::home_dir().map(|h| h.join(".cache")))?;
    Some(base.join("k9s-rs"))
}

/// The file for `context`; names are made safe for a path (EKS ARNs have
/// slashes and colons).
pub fn path(dir: &Path, context: &str) -> PathBuf {
    let safe: String = context
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "-_.".contains(c) { c } else { '_' })
        .collect();
    dir.join(safe).join("discovery.json")
}

/// The cached kinds; anything wrong with the file is no cache.
pub fn load(path: &Path) -> Option<Vec<KindInfo>> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).map_err(|e| tracing::debug!("{}: {e}", path.display())).ok()
}

pub fn save(path: &Path, kinds: &[KindInfo]) {
    let write = || -> std::io::Result<()> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec(kinds).map_err(std::io::Error::other)?)?;
        std::fs::rename(&tmp, path)
    };
    if let Err(e) = write() {
        tracing::warn!("caching discovery in {}: {e}", path.display());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_round_trip_under_a_safe_name() {
        let dir = tempfile::tempdir().unwrap();
        let path = path(dir.path(), "arn:aws:eks:eu-west-1:1:cluster/prod");
        assert!(
            path.ends_with("arn_aws_eks_eu-west-1_1_cluster_prod/discovery.json"),
            "{}",
            path.display()
        );
        let kinds = vec![KindInfo {
            group: "cert-manager.io".into(),
            version: "v1".into(),
            kind: "Certificate".into(),
            plural: "certificates".into(),
            short_names: vec!["cert".into()],
            namespaced: true,
            verbs: vec!["list".into(), "watch".into()],
            subresources: vec!["status".into()],
        }];
        save(&path, &kinds);
        assert_eq!(load(&path), Some(kinds));
        std::fs::write(&path, "{bad").unwrap();
        assert_eq!(load(&path), None);
    }
}
