//! [`Cluster`] backed by a real API server.

use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow};
use async_trait::async_trait;
use kube::Client;
use kube::config::{Config, KubeConfigOptions, Kubeconfig};

use super::{Cluster, ClusterError, ClusterInfo};

#[derive(Debug, Clone, Default)]
pub struct ConnectOpts {
    pub kubeconfig: Option<PathBuf>,
    pub context: Option<String>,
}

pub struct KubeCluster {
    info: ClusterInfo,
    client: Client,
}

impl KubeCluster {
    /// Builds a client for a kubeconfig context. Nothing is sent to the API
    /// server yet, so this doesn't fail when the cluster is down.
    pub async fn connect(opts: ConnectOpts) -> Result<Self> {
        let kubeconfig = match &opts.kubeconfig {
            Some(path) => Kubeconfig::read_from(path).with_context(|| format!("reading {}", path.display()))?,
            None => Kubeconfig::read()?,
        };
        let info = resolve_info(&kubeconfig, opts.context.as_deref())?;
        let options = KubeConfigOptions { context: Some(info.context.clone()), ..Default::default() };
        let config = Config::from_custom_kubeconfig(kubeconfig, &options).await?;
        let info = ClusterInfo { server: config.cluster_url.to_string(), ..info };
        let client = Client::try_from(config)?;
        Ok(Self { info, client })
    }

    pub fn client(&self) -> &Client {
        &self.client
    }
}

/// Picks the context (`wanted`, else the current one) and reads what the
/// header shows from it. `server` is filled in by the caller.
fn resolve_info(kubeconfig: &Kubeconfig, wanted: Option<&str>) -> Result<ClusterInfo> {
    let names = || kubeconfig.contexts.iter().map(|c| c.name.as_str()).collect::<Vec<_>>().join(", ");
    let name = wanted
        .or(kubeconfig.current_context.as_deref())
        .filter(|n| !n.is_empty())
        .ok_or_else(|| anyhow!("the kubeconfig has no current context; pass --context (available: {})", names()))?;
    let ctx = kubeconfig
        .contexts
        .iter()
        .find(|c| c.name == name)
        .ok_or_else(|| anyhow!("context {name:?} not found in the kubeconfig (available: {})", names()))?
        .context
        .as_ref()
        .ok_or_else(|| anyhow!("context {name:?} is empty"))?;
    Ok(ClusterInfo {
        context: name.to_owned(),
        cluster: ctx.cluster.clone(),
        user: ctx.user.clone().unwrap_or_default(),
        namespace: ctx.namespace.clone().filter(|n| !n.is_empty()).unwrap_or_else(|| "default".into()),
        server: String::new(),
    })
}

#[async_trait]
impl Cluster for KubeCluster {
    fn info(&self) -> &ClusterInfo {
        &self.info
    }

    async fn server_version(&self) -> Result<String, ClusterError> {
        Ok(self.client.apiserver_version().await?.git_version)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KUBECONFIG: &str = r#"
apiVersion: v1
kind: Config
current-context: a
contexts:
  - name: a
    context: { cluster: cluster-a, user: user-a }
  - name: b
    context: { cluster: cluster-b, user: user-b, namespace: shop }
clusters:
  - name: cluster-a
    cluster: { server: "https://a.example:6443" }
  - name: cluster-b
    cluster: { server: "https://b.example:6443" }
users:
  - name: user-a
    user: { token: x }
  - name: user-b
    user: { token: y }
"#;

    fn kubeconfig() -> Kubeconfig {
        Kubeconfig::from_yaml(KUBECONFIG).unwrap()
    }

    #[test]
    fn uses_current_context_by_default() {
        let info = resolve_info(&kubeconfig(), None).unwrap();
        assert_eq!((info.context.as_str(), info.cluster.as_str(), info.user.as_str()), ("a", "cluster-a", "user-a"));
        assert_eq!(info.namespace, "default");
    }

    #[test]
    fn explicit_context_wins_and_carries_its_namespace() {
        let info = resolve_info(&kubeconfig(), Some("b")).unwrap();
        assert_eq!((info.cluster.as_str(), info.namespace.as_str()), ("cluster-b", "shop"));
    }

    #[test]
    fn unknown_context_lists_the_available_ones() {
        let err = resolve_info(&kubeconfig(), Some("nope")).unwrap_err().to_string();
        assert!(err.contains("\"nope\" not found") && err.contains("a, b"), "{err}");
    }

    #[test]
    fn missing_current_context_asks_for_flag() {
        let mut kc = kubeconfig();
        kc.current_context = None;
        let err = resolve_info(&kc, None).unwrap_err().to_string();
        assert!(err.contains("pass --context"), "{err}");
    }

    #[tokio::test]
    async fn connect_reads_server_url() {
        let dir = std::env::temp_dir().join(format!("k9srs-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("kubeconfig");
        std::fs::write(&path, KUBECONFIG).unwrap();
        let c = KubeCluster::connect(ConnectOpts { kubeconfig: Some(path), context: Some("b".into()) }).await.unwrap();
        assert_eq!(c.info().server, "https://b.example:6443/");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
