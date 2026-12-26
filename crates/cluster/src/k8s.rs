//! The real cluster, through kube-rs.

mod discovery;
mod quantity;
mod watch;

use anyhow::{Context as _, Result, anyhow};
use async_trait::async_trait;
use futures::stream::{self, BoxStream, StreamExt};
use kube::Client;
use kube::config::{Config, KubeConfigOptions, Kubeconfig};
use model::feed::{ClusterInfo, LogEvent, LogRequest, ObjectRef, Usage, WatchEvent};
use model::kinds::KindInfo;

use crate::Cluster;

/// The contexts in the kubeconfig and the current one.
pub fn contexts() -> Result<(Vec<String>, Option<String>)> {
    let config = Kubeconfig::read().context("reading kubeconfig")?;
    let names = config.contexts.iter().map(|c| c.name.clone()).collect();
    Ok((names, config.current_context))
}

pub struct KubeCluster {
    client: Client,
    info: ClusterInfo,
    /// The context's default namespace.
    namespace: String,
}

impl KubeCluster {
    /// Connects with `context`, or the kubeconfig's current one.
    pub async fn connect(context: Option<&str>) -> Result<KubeCluster> {
        let kubeconfig = Kubeconfig::read().context("reading kubeconfig")?;
        let name = context
            .map(String::from)
            .or_else(|| kubeconfig.current_context.clone())
            .ok_or_else(|| anyhow!("no context given and no current-context in the kubeconfig"))?;
        let named = kubeconfig
            .contexts
            .iter()
            .find(|c| c.name == name)
            .ok_or_else(|| anyhow!("context {name:?} is not in the kubeconfig"))?;
        let ctx = named.context.clone().unwrap_or_default();
        let options = KubeConfigOptions {
            context: Some(name.clone()),
            ..KubeConfigOptions::default()
        };
        let config = Config::from_kubeconfig(&options)
            .await
            .with_context(|| format!("loading context {name:?}"))?;
        let namespace = config.default_namespace.clone();
        let client = Client::try_from(config).context("building the client")?;
        let info = ClusterInfo {
            context: name,
            cluster: ctx.cluster,
            user: ctx.user.unwrap_or_default(),
            server_version: String::new(),
        };
        Ok(KubeCluster {
            client,
            info,
            namespace,
        })
    }

    pub fn default_namespace(&self) -> &str {
        &self.namespace
    }
}

#[async_trait]
impl Cluster for KubeCluster {
    async fn info(&self) -> Result<ClusterInfo> {
        let version = self
            .client
            .apiserver_version()
            .await
            .context("asking the server's version")?;
        Ok(ClusterInfo {
            server_version: version.git_version,
            ..self.info.clone()
        })
    }

    async fn discover(&self) -> Result<Vec<KindInfo>> {
        discovery::discover(&self.client).await
    }

    fn watch(&self, kind: &KindInfo, namespace: Option<&str>) -> BoxStream<'static, WatchEvent> {
        watch::watch(
            self.client.clone(),
            kind.clone(),
            namespace.map(String::from),
        )
    }

    async fn describe(&self, _object: &ObjectRef) -> Result<String> {
        Err(anyhow!("describe is not implemented yet"))
    }

    async fn yaml(&self, _object: &ObjectRef, _decode: bool) -> Result<String> {
        Err(anyhow!("YAML is not implemented yet"))
    }

    async fn containers(&self, _namespace: &str, _pod: &str) -> Result<Vec<String>> {
        Err(anyhow!("containers are not implemented yet"))
    }

    fn logs(&self, _request: LogRequest) -> BoxStream<'static, LogEvent> {
        stream::iter([LogEvent::Stale("logs are not implemented yet".into())]).boxed()
    }

    async fn usage(&self) -> Result<Option<Usage>> {
        quantity::usage(&self.client).await
    }
}
