//! [`Cluster`] backed by a real API server.

use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow};
use async_trait::async_trait;
use futures::stream::{self, BoxStream};
use futures::{AsyncBufReadExt, StreamExt, TryStreamExt, future};
use k8s_openapi::api::core::v1::{Event, Pod};
use kube::api::{ListParams, LogParams};
use kube::config::{Config, KubeConfigOptions, Kubeconfig};
use kube::core::DynamicObject;
use kube::core::discovery::v2::APIGroupDiscovery;
use kube::runtime::{WatchStreamExt, watcher};
use kube::{Api, Client};

use super::{Cluster, ClusterError, ClusterInfo, LogOpts, LogTarget, WatchEvent, WatchParams, error_chain};
use crate::model::columns::PrinterColumn;
use crate::model::registry::ResourceKind;
use k8s_openapi::apiextensions_apiserver::pkg::apis::apiextensions::v1::CustomResourceDefinition;

#[derive(Debug, Clone, Default)]
pub struct ConnectOpts {
    pub kubeconfig: Option<PathBuf>,
    pub context: Option<String>,
}

pub struct KubeCluster {
    info: ClusterInfo,
    contexts: Vec<ClusterInfo>,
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
        let contexts = kubeconfig
            .contexts
            .iter()
            .filter_map(|c| resolve_info(&kubeconfig, Some(&c.name)).ok())
            .map(|mut i| {
                i.server = kubeconfig
                    .clusters
                    .iter()
                    .find(|c| c.name == i.cluster)
                    .and_then(|c| c.cluster.as_ref())
                    .and_then(|c| c.server.clone())
                    .unwrap_or_default();
                i
            })
            .collect();
        let options = KubeConfigOptions { context: Some(info.context.clone()), ..Default::default() };
        let config = Config::from_custom_kubeconfig(kubeconfig, &options).await?;
        let info = ClusterInfo { server: config.cluster_url.to_string(), ..info };
        let client = Client::try_from(config)?;
        Ok(Self { info, contexts, client })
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

    fn contexts(&self) -> Vec<ClusterInfo> {
        self.contexts.clone()
    }

    async fn get(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<DynamicObject, ClusterError> {
        Ok(self.dynamic_api(kind, namespace).get(name).await?)
    }

    async fn events_for(&self, namespace: Option<&str>, uid: &str) -> Result<Vec<Event>, ClusterError> {
        let api: Api<Event> = match namespace {
            Some(ns) => Api::namespaced(self.client.clone(), ns),
            None => Api::all(self.client.clone()),
        };
        let lp = ListParams::default().fields(&format!("involvedObject.uid={uid}"));
        Ok(api.list(&lp).await?.items)
    }

    fn logs(&self, target: &LogTarget, opts: LogOpts) -> BoxStream<'static, Result<String, String>> {
        let api: Api<Pod> = Api::namespaced(self.client.clone(), &target.namespace);
        let lp = LogParams {
            container: target.container.clone(),
            follow: opts.follow,
            tail_lines: opts.tail_lines,
            previous: opts.previous,
            timestamps: true,
            ..LogParams::default()
        };
        let pod = target.pod.clone();
        stream::once(async move { api.log_stream(&pod, &lp).await })
            .flat_map(|res| match res {
                Ok(reader) => reader.lines().map_err(|e| e.to_string()).boxed(),
                Err(e) => stream::once(future::ready(Err(error_chain(&e)))).boxed(),
            })
            .boxed()
    }

    async fn discover(&self) -> Result<Vec<ResourceKind>, ClusterError> {
        // Aggregated discovery (k8s >= 1.30) is two requests for everything.
        let aggregated =
            future::try_join(self.client.list_core_api_versions_aggregated(), self.client.list_api_groups_aggregated())
                .await;
        match aggregated {
            Ok((core, groups)) => Ok(from_aggregated(core.items.iter().chain(&groups.items))),
            Err(e) => {
                tracing::info!("aggregated discovery unavailable, asking each group: {}", error_chain(&e));
                self.discover_per_group().await
            }
        }
    }

    async fn printer_columns(&self, kind: &ResourceKind) -> Result<Option<Vec<PrinterColumn>>, ClusterError> {
        let api: Api<CustomResourceDefinition> = Api::all(self.client.clone());
        let Some(crd) = api.get_opt(&kind.full_name()).await? else { return Ok(None) };
        let version = crd.spec.versions.into_iter().find(|v| v.name == kind.version);
        Ok(version.map(|v| {
            v.additional_printer_columns
                .unwrap_or_default()
                .into_iter()
                .map(|c| PrinterColumn {
                    name: c.name,
                    type_: c.type_,
                    json_path: c.json_path,
                    priority: c.priority.unwrap_or(0),
                })
                .collect()
        }))
    }

    fn watch(&self, kind: &ResourceKind, params: &WatchParams) -> BoxStream<'static, WatchEvent> {
        let api = self.dynamic_api(kind, params.namespace.as_deref());
        let mut config = watcher::Config::default().page_size(500);
        if let Some(selector) = &params.label_selector {
            config = config.labels(selector);
        }
        if let Some(selector) = &params.field_selector {
            config = config.fields(selector);
        }
        watcher(api, config)
            .default_backoff()
            .map(|event| match event {
                Ok(watcher::Event::Init) => WatchEvent::Init,
                Ok(watcher::Event::InitApply(o)) => WatchEvent::InitApply(o),
                Ok(watcher::Event::InitDone) => WatchEvent::InitDone,
                Ok(watcher::Event::Apply(o)) => WatchEvent::Apply(o),
                Ok(watcher::Event::Delete(o)) => WatchEvent::Delete(o),
                Err(e) => WatchEvent::Error(error_chain(&e)),
            })
            .boxed()
    }
}

impl KubeCluster {
    fn dynamic_api(&self, kind: &ResourceKind, namespace: Option<&str>) -> Api<DynamicObject> {
        let ar = kind.api_resource();
        match (namespace, kind.namespaced) {
            (Some(ns), true) => Api::namespaced_with(self.client.clone(), ns, &ar),
            _ => Api::all_with(self.client.clone(), &ar),
        }
    }

    /// Discovery for servers without the aggregated endpoint: one request
    /// per group, all at once.
    async fn discover_per_group(&self) -> Result<Vec<ResourceKind>, ClusterError> {
        let client = &self.client;
        let mut lists = vec![("v1".to_owned(), client.list_core_api_resources("v1").await?)];
        let groups = client.list_api_groups().await?;
        let versions = groups.groups.iter().filter_map(|g| g.preferred_version.as_ref().or(g.versions.first()));
        let fetched = future::join_all(versions.map(|gv| async move {
            (gv.group_version.clone(), client.list_api_group_resources(&gv.group_version).await)
        }))
        .await;
        for (gv, res) in fetched {
            match res {
                Ok(list) => lists.push((gv, list)),
                // One broken aggregated API (a common sight with
                // metrics-server down) shouldn't hide everything else.
                Err(e) => tracing::warn!("discovery of {gv} failed: {}", error_chain(&e)),
            }
        }
        let mut kinds = Vec::new();
        for (gv, list) in lists {
            let (group, version) = gv.rsplit_once('/').unwrap_or(("", &gv));
            for r in list.resources.into_iter().filter(|r| !r.name.contains('/')) {
                kinds.push(ResourceKind {
                    group: group.to_owned(),
                    version: version.to_owned(),
                    singular: if r.singular_name.is_empty() { r.kind.to_lowercase() } else { r.singular_name },
                    kind: r.kind,
                    plural: r.name,
                    short_names: r.short_names.unwrap_or_default(),
                    namespaced: r.namespaced,
                    verbs: r.verbs,
                });
            }
        }
        Ok(kinds)
    }
}

/// Each group's preferred (first) version's resources.
fn from_aggregated<'a>(groups: impl Iterator<Item = &'a APIGroupDiscovery>) -> Vec<ResourceKind> {
    let mut kinds = Vec::new();
    for g in groups {
        let group = g.metadata.as_ref().and_then(|m| m.name.clone()).unwrap_or_default();
        let Some(v) = g.versions.first() else { continue };
        let Some(version) = v.version.clone() else { continue };
        for r in &v.resources {
            let (Some(plural), Some(kind)) = (&r.resource, r.response_kind.as_ref().and_then(|k| k.kind.clone()))
            else {
                continue;
            };
            kinds.push(ResourceKind {
                group: group.clone(),
                version: version.clone(),
                singular: r.singular_resource.clone().unwrap_or_else(|| kind.to_lowercase()),
                kind,
                plural: plural.clone(),
                short_names: r.short_names.clone(),
                namespaced: r.scope.as_deref() == Some("Namespaced"),
                verbs: r.verbs.clone(),
            });
        }
    }
    kinds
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
