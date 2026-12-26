//! The real cluster, through kube-rs.

mod describe;
mod discovery;
mod logs;
mod quantity;
mod watch;
mod yaml;

use anyhow::{Context as _, Result, anyhow};
use async_trait::async_trait;
use futures::stream::BoxStream;
use kube::Client;
use kube::config::{Config, KubeConfigOptions, Kubeconfig};
use model::feed::{
    ClusterInfo, LogEvent, LogRequest, Metric, MetricsOf, ObjectRef, Scope, Usage, WatchEvent,
};
use model::kinds::{KindInfo, Registry};
use std::path::Path;
use std::sync::RwLock;

use crate::Cluster;

/// The kubeconfig at `path`, else as kubectl finds it (`$KUBECONFIG`, then
/// `~/.kube/config`).
fn read_kubeconfig(path: Option<&Path>) -> Result<Kubeconfig> {
    match path {
        Some(path) => {
            Kubeconfig::read_from(path).with_context(|| format!("reading {}", path.display()))
        }
        None => Kubeconfig::read().context("reading kubeconfig"),
    }
}

/// The contexts in the kubeconfig and the current one.
pub fn contexts(path: Option<&Path>) -> Result<(Vec<String>, Option<String>)> {
    let config = read_kubeconfig(path)?;
    let names = config.contexts.iter().map(|c| c.name.clone()).collect();
    Ok((names, config.current_context))
}

pub struct KubeCluster {
    client: Client,
    info: ClusterInfo,
    /// The last discovery, to find an object's API path.
    registry: RwLock<Registry>,
    /// The context's default namespace.
    namespace: String,
}

impl KubeCluster {
    /// Connects with `context`, or the kubeconfig's current one, from the
    /// kubeconfig at `path` or the usual one.
    pub async fn connect(context: Option<&str>, path: Option<&Path>) -> Result<KubeCluster> {
        let kubeconfig = read_kubeconfig(path)?;
        let name = context
            .map(String::from)
            .or_else(|| kubeconfig.current_context.clone())
            // `kubectl config unset current-context` leaves an empty one.
            .filter(|c| !c.is_empty())
            .ok_or_else(|| anyhow!("no current context in the kubeconfig"))?;
        let named = kubeconfig
            .contexts
            .iter()
            .find(|c| c.name == name)
            .ok_or_else(|| anyhow!("context {name:?} is not in the kubeconfig"))?;
        let ctx = named.context.clone().unwrap_or_default();
        let options =
            KubeConfigOptions { context: Some(name.clone()), ..KubeConfigOptions::default() };
        let config = Config::from_custom_kubeconfig(kubeconfig.clone(), &options)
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
        Ok(KubeCluster { client, info, namespace, registry: RwLock::default() })
    }

    /// The context's name, known without asking the server.
    pub fn context(&self) -> &str {
        &self.info.context
    }

    pub fn default_namespace(&self) -> &str {
        &self.namespace
    }
}

impl KubeCluster {
    fn kind(&self, name: &str) -> Result<KindInfo> {
        let registry = self.registry.read().expect("registry lock");
        registry.resolve(name).cloned().ok_or_else(|| anyhow!("unknown kind {name:?}"))
    }

    async fn get(&self, object: &ObjectRef) -> Result<serde_json::Value> {
        let kind = self.kind(&object.kind)?;
        let uri = format!("{}/{}", watch::path(&kind, object.namespace.as_deref()), object.name);
        let request = http::Request::get(uri).body(Vec::new())?;
        self.client.request(request).await.with_context(|| format!("getting {}", object.name))
    }

    async fn events_about(&self, object: &serde_json::Value) -> Result<Vec<describe::EventLine>> {
        let uid = object["metadata"]["uid"].as_str().context("object has no uid")?;
        let base = match object["metadata"]["namespace"].as_str() {
            Some(ns) => format!("/api/v1/namespaces/{ns}/events"),
            None => "/api/v1/events".to_string(),
        };
        let selector = watch::encode(&format!("involvedObject.uid={uid}"));
        let request =
            http::Request::get(format!("{base}?fieldSelector={selector}")).body(Vec::new())?;
        let list: serde_json::Value = self.client.request(request).await?;
        let mut events: Vec<describe::EventLine> = list["items"]
            .as_array()
            .map(|items| items.iter().map(event_line).collect())
            .unwrap_or_default();
        events.sort_by_key(|e| e.last);
        Ok(events)
    }
}

/// The Job `kubectl create job --from=cronjob/…` makes: the CronJob's job
/// template, marked as started by hand and owned by the CronJob.
fn job_from_cronjob(cronjob: &serde_json::Value, stamp: &str) -> Result<serde_json::Value> {
    let meta = &cronjob["metadata"];
    let name = meta["name"].as_str().context("cronjob without a name")?;
    let template = &cronjob["spec"]["jobTemplate"];
    // Job names are DNS labels: at most 63 characters.
    let suffix = format!("-manual-{stamp}");
    let prefix: String = name.chars().take(63 - suffix.len()).collect();
    let mut annotations =
        template["metadata"]["annotations"].as_object().cloned().unwrap_or_default();
    annotations.insert("cronjob.kubernetes.io/instantiate".into(), "manual".into());
    Ok(serde_json::json!({
        "apiVersion": "batch/v1",
        "kind": "Job",
        "metadata": {
            "name": format!("{}{suffix}", prefix.trim_end_matches('-')),
            "namespace": meta["namespace"],
            "labels": template["metadata"]["labels"],
            "annotations": annotations,
            "ownerReferences": [{
                "apiVersion": "batch/v1",
                "kind": "CronJob",
                "name": name,
                "uid": meta["uid"],
                "controller": true,
                "blockOwnerDeletion": true
            }]
        },
        "spec": template["spec"]
    }))
}

/// Pods a drain leaves alone: DaemonSet pods (they would come straight
/// back) and static pods (their mirror can't be evicted).
fn drain_skips(pod: &k8s_openapi::api::core::v1::Pod) -> bool {
    let meta = &pod.metadata;
    let daemon = meta.owner_references.iter().flatten().any(|o| o.kind == "DaemonSet");
    let mirror =
        meta.annotations.as_ref().is_some_and(|a| a.contains_key("kubernetes.io/config.mirror"));
    daemon || mirror
}

/// `spec.selector` as a label selector: a service's plain map, or a
/// workload's `matchLabels` and `matchExpressions`.
pub fn selector_of(object: &serde_json::Value) -> Option<String> {
    let selector = &object["spec"]["selector"];
    let pairs = |map: &serde_json::Value| -> Vec<String> {
        map.as_object()
            .map(|m| {
                m.iter().map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default())).collect()
            })
            .unwrap_or_default()
    };
    let mut parts =
        if selector.get("matchLabels").is_some() || selector.get("matchExpressions").is_some() {
            pairs(&selector["matchLabels"])
        } else {
            pairs(selector)
        };
    for e in selector["matchExpressions"].as_array().into_iter().flatten() {
        let key = e["key"].as_str().unwrap_or_default();
        let values: Vec<&str> =
            e["values"].as_array().into_iter().flatten().filter_map(|v| v.as_str()).collect();
        parts.push(match e["operator"].as_str().unwrap_or_default() {
            "In" => format!("{key} in ({})", values.join(",")),
            "NotIn" => format!("{key} notin ({})", values.join(",")),
            "Exists" => key.to_string(),
            "DoesNotExist" => format!("!{key}"),
            _ => continue,
        });
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

/// The patch `kubectl rollout restart` sends.
fn restart_patch(now: &str) -> serde_json::Value {
    serde_json::json!({
        "spec": {"template": {"metadata": {"annotations": {
            "kubectl.kubernetes.io/restartedAt": now
        }}}}
    })
}

fn event_line(e: &serde_json::Value) -> describe::EventLine {
    let time = ["lastTimestamp", "eventTime", "firstTimestamp"]
        .iter()
        .find_map(|k| e[*k].as_str())
        .and_then(|t| t.parse::<k8s_openapi::jiff::Timestamp>().ok())
        .map(|t| t.as_second());
    describe::EventLine {
        kind: e["type"].as_str().unwrap_or("").to_string(),
        reason: e["reason"].as_str().unwrap_or("").to_string(),
        last: time,
        count: e["count"].as_i64().unwrap_or(1),
        message: e["message"].as_str().unwrap_or("").to_string(),
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[async_trait]
impl Cluster for KubeCluster {
    async fn info(&self) -> Result<ClusterInfo> {
        let version =
            self.client.apiserver_version().await.context("asking the server's version")?;
        Ok(ClusterInfo { server_version: version.git_version, ..self.info.clone() })
    }

    async fn discover(&self) -> Result<Vec<KindInfo>> {
        let kinds = discovery::discover(&self.client).await?;
        *self.registry.write().expect("registry lock") = Registry::new(kinds.clone());
        Ok(kinds)
    }

    fn watch(&self, kind: &KindInfo, scope: &Scope) -> BoxStream<'static, WatchEvent> {
        watch::watch(self.client.clone(), kind.clone(), scope.clone())
    }

    async fn describe(&self, object: &ObjectRef) -> Result<String> {
        let value = self.get(object).await?;
        let events = self.events_about(&value).await.unwrap_or_else(|e| {
            tracing::debug!("events for {}: {e:#}", object.name);
            Vec::new()
        });
        Ok(describe::describe(&value, &events, now()))
    }

    async fn yaml(&self, object: &ObjectRef, decode: bool) -> Result<String> {
        Ok(yaml::to_yaml(self.get(object).await?, decode))
    }

    async fn containers(&self, namespace: &str, pod: &str) -> Result<Vec<String>> {
        logs::containers(self.client.clone(), namespace, pod).await
    }

    fn logs(&self, request: LogRequest) -> BoxStream<'static, LogEvent> {
        logs::logs(self.client.clone(), request)
    }

    async fn usage(&self) -> Result<Option<Usage>> {
        quantity::usage(&self.client).await
    }

    async fn metrics(&self, of: MetricsOf, namespace: Option<&str>) -> Result<Option<Vec<Metric>>> {
        quantity::metrics(&self.client, of, namespace).await
    }

    async fn restart(&self, object: &ObjectRef) -> Result<()> {
        let kind = self.kind(&object.kind)?;
        let uri = format!("{}/{}", watch::path(&kind, object.namespace.as_deref()), object.name);
        let now = k8s_openapi::jiff::Timestamp::now().to_string();
        let body = serde_json::to_vec(&restart_patch(&now))?;
        let request = http::Request::patch(uri)
            .header(http::header::CONTENT_TYPE, "application/merge-patch+json")
            .body(body)?;
        let _: serde_json::Value = self
            .client
            .request(request)
            .await
            .with_context(|| format!("restarting {}", object.name))?;
        Ok(())
    }

    async fn shell(&self, namespace: &str, pod: &str, container: &str) -> Result<crate::Session> {
        use futures::{FutureExt, SinkExt};
        use kube::api::{AttachParams, TerminalSize};

        let pods: kube::Api<k8s_openapi::api::core::v1::Pod> =
            kube::Api::namespaced(self.client.clone(), namespace);
        let params = AttachParams::interactive_tty().container(container);
        let mut process = pods
            .exec(pod, crate::session::SHELL, &params)
            .await
            .with_context(|| format!("opening a shell in {pod}/{container}"))?;
        let input = process.stdin().context("no stdin")?;
        let output = process.stdout().context("no stdout")?;
        let mut sizes = process.terminal_size().context("no terminal")?;
        let (resize, mut asked) = tokio::sync::mpsc::unbounded_channel::<(u16, u16)>();
        tokio::spawn(async move {
            while let Some((width, height)) = asked.recv().await {
                if sizes.send(TerminalSize { width, height }).await.is_err() {
                    break;
                }
            }
        });
        let done = async move { process.join().await.map_err(anyhow::Error::from) }.boxed();
        Ok(crate::Session { input: Box::pin(input), output: Box::pin(output), resize, done })
    }

    async fn selector(&self, object: &ObjectRef) -> Result<Option<String>> {
        Ok(selector_of(&self.get(object).await?))
    }

    async fn ports(&self, namespace: &str, pod: &str) -> Result<Vec<u16>> {
        let pods: kube::Api<k8s_openapi::api::core::v1::Pod> =
            kube::Api::namespaced(self.client.clone(), namespace);
        let pod = pods.get(pod).await.with_context(|| format!("getting {pod}"))?;
        let containers = pod.spec.map(|s| s.containers).unwrap_or_default();
        Ok(containers
            .iter()
            .flat_map(|c| c.ports.iter().flatten())
            .filter_map(|p| u16::try_from(p.container_port).ok())
            .collect())
    }

    async fn connect(
        &self,
        namespace: &str,
        pod: &str,
        port: u16,
    ) -> Result<Box<dyn crate::Duplex>> {
        let pods: kube::Api<k8s_openapi::api::core::v1::Pod> =
            kube::Api::namespaced(self.client.clone(), namespace);
        let mut forwarder = pods
            .portforward(pod, &[port])
            .await
            .with_context(|| format!("forwarding to {pod}:{port}"))?;
        let stream = forwarder.take_stream(port).context("no stream for the port")?;
        let errors = forwarder.take_error(port);
        tokio::spawn(async move {
            if let Some(errors) = errors
                && let Some(e) = errors.await
            {
                tracing::warn!("port-forward: {e}");
            }
            let _ = forwarder.join().await;
        });
        Ok(Box::new(stream))
    }

    async fn trigger(&self, cronjob: &ObjectRef) -> Result<String> {
        let source = self.get(cronjob).await?;
        let stamp = k8s_openapi::jiff::Timestamp::now().strftime("%Y%m%d%H%M%S").to_string();
        let job = job_from_cronjob(&source, &stamp)?;
        let name = job["metadata"]["name"].as_str().unwrap_or_default().to_string();
        let ns = cronjob.namespace.as_deref().context("a cronjob has a namespace")?;
        let request = http::Request::post(format!("/apis/batch/v1/namespaces/{ns}/jobs"))
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(serde_json::to_vec(&job)?)?;
        let _: serde_json::Value =
            self.client.request(request).await.with_context(|| format!("creating {name}"))?;
        Ok(name)
    }

    async fn cordon(&self, node: &str, on: bool) -> Result<()> {
        let request = http::Request::patch(format!("/api/v1/nodes/{node}"))
            .header(http::header::CONTENT_TYPE, "application/merge-patch+json")
            .body(serde_json::to_vec(&serde_json::json!({"spec": {"unschedulable": on}}))?)?;
        let _: serde_json::Value =
            self.client.request(request).await.with_context(|| format!("cordoning {node}"))?;
        Ok(())
    }

    async fn drain(&self, node: &str) -> Result<String> {
        use k8s_openapi::api::core::v1::Pod;
        use kube::api::{EvictParams, ListParams};
        self.cordon(node, true).await?;
        let pods: kube::Api<Pod> = kube::Api::all(self.client.clone());
        let on_node =
            pods.list(&ListParams::default().fields(&format!("spec.nodeName={node}"))).await?;
        let (mut evicted, mut deleted, mut failed) = (0, 0, Vec::new());
        for pod in on_node.items {
            let (name, ns) = (
                pod.metadata.name.clone().unwrap_or_default(),
                pod.metadata.namespace.clone().unwrap_or_default(),
            );
            if drain_skips(&pod) {
                continue;
            }
            let api: kube::Api<Pod> = kube::Api::namespaced(self.client.clone(), &ns);
            let phase = pod.status.as_ref().and_then(|s| s.phase.as_deref()).unwrap_or_default();
            let result = if matches!(phase, "Succeeded" | "Failed") {
                api.delete(&name, &Default::default()).await.map(|_| deleted += 1)
            } else {
                api.evict(&name, &EvictParams::default()).await.map(|_| evicted += 1)
            };
            if let Err(e) = result {
                let why = match e {
                    kube::Error::Api(status) => status.message.clone(),
                    other => other.to_string(),
                };
                failed.push(format!("{ns}/{name}: {why}"));
            }
        }
        if failed.is_empty() {
            Ok(format!("Drained {node}: {evicted} evicted, {deleted} finished deleted"))
        } else {
            anyhow::bail!(
                "{} of the pods on {node} could not go; first: {}",
                failed.len(),
                failed[0]
            )
        }
    }

    async fn scale(&self, object: &ObjectRef, replicas: u32) -> Result<()> {
        let kind = self.kind(&object.kind)?;
        let path = watch::path(&kind, object.namespace.as_deref());
        let uri = format!("{path}/{}/scale", object.name);
        let body = serde_json::to_vec(&serde_json::json!({"spec": {"replicas": replicas}}))?;
        let request = http::Request::patch(uri)
            .header(http::header::CONTENT_TYPE, "application/merge-patch+json")
            .body(body)?;
        let _: serde_json::Value = self
            .client
            .request(request)
            .await
            .with_context(|| format!("scaling {}", object.name))?;
        Ok(())
    }

    async fn delete(&self, object: &ObjectRef, now: bool) -> Result<()> {
        let kind = self.kind(&object.kind)?;
        let uri = format!("{}/{}", watch::path(&kind, object.namespace.as_deref()), object.name);
        let mut options = serde_json::json!({
            "kind": "DeleteOptions",
            "apiVersion": "v1",
            "propagationPolicy": "Background"
        });
        if now {
            options["gracePeriodSeconds"] = 0.into();
        }
        let body = serde_json::to_vec(&options)?;
        let request = http::Request::delete(uri)
            .header(http::header::CONTENT_TYPE, "application/json")
            .body(body)?;
        let _: serde_json::Value = self
            .client
            .request(request)
            .await
            .with_context(|| format!("deleting {}", object.name))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selectors_of_services_and_workloads() {
        let svc = serde_json::json!({"spec": {"selector": {"app": "web", "tier": "front"}}});
        assert_eq!(selector_of(&svc).as_deref(), Some("app=web,tier=front"));
        let deploy = serde_json::json!({"spec": {"selector": {
            "matchLabels": {"app": "web"},
            "matchExpressions": [
                {"key": "env", "operator": "In", "values": ["a", "b"]},
                {"key": "canary", "operator": "DoesNotExist"}
            ]
        }}});
        assert_eq!(selector_of(&deploy).as_deref(), Some("app=web,env in (a,b),!canary"));
        assert_eq!(selector_of(&serde_json::json!({"spec": {}})), None);
    }

    #[test]
    fn a_manual_job_comes_from_the_cronjobs_template() {
        let cj = serde_json::json!({
            "metadata": {"name": "nightly-report", "namespace": "shop", "uid": "cj-1"},
            "spec": {"jobTemplate": {
                "metadata": {"labels": {"app": "report"}},
                "spec": {"template": {"spec": {"containers": [{"name": "r", "image": "busybox"}]}}}
            }}
        });
        let job = job_from_cronjob(&cj, "20261226120000").unwrap();
        assert_eq!(job["metadata"]["name"], "nightly-report-manual-20261226120000");
        assert_eq!(job["metadata"]["annotations"]["cronjob.kubernetes.io/instantiate"], "manual");
        assert_eq!(job["metadata"]["ownerReferences"][0]["uid"], "cj-1");
        assert_eq!(job["spec"]["template"]["spec"]["containers"][0]["image"], "busybox");
        let long = serde_json::json!({"metadata": {"name": "x".repeat(70), "namespace": "a", "uid": "u"}, "spec": {"jobTemplate": {}}});
        assert!(
            job_from_cronjob(&long, "20261226120000").unwrap()["metadata"]["name"]
                .as_str()
                .unwrap()
                .len()
                <= 63
        );
    }

    #[test]
    fn the_restart_patch_stamps_the_template() {
        let p = restart_patch("2026-12-26T13:00:00Z");
        assert_eq!(
            p["spec"]["template"]["metadata"]["annotations"]["kubectl.kubernetes.io/restartedAt"],
            "2026-12-26T13:00:00Z"
        );
    }
}
