//! Cluster CPU and memory use from metrics-server, as percentages of what
//! the nodes can allocate.

use anyhow::{Context, Result};
use k8s_openapi::api::core::v1::Node;
use kube::Client;
use kube::api::{Api, DynamicObject, ListParams};
use kube::core::{ApiResource, GroupVersionKind};
use model::feed::{Metric, MetricsOf, Usage};

const METRICS_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Pod or node metrics now, or `None` without metrics-server.
pub async fn metrics(
    client: &Client,
    of: MetricsOf,
    namespace: Option<&str>,
) -> Result<Option<Vec<Metric>>> {
    let (kind, plural) = match of {
        MetricsOf::Pods => ("PodMetrics", "pods"),
        MetricsOf::Nodes => ("NodeMetrics", "nodes"),
    };
    let gvk = GroupVersionKind::gvk("metrics.k8s.io", "v1beta1", kind);
    let resource = ApiResource::from_gvk_with_plural(&gvk, plural);
    let api: Api<DynamicObject> = match (of, namespace) {
        (MetricsOf::Pods, Some(ns)) => Api::namespaced_with(client.clone(), ns, &resource),
        _ => Api::all_with(client.clone(), &resource),
    };
    let listed = tokio::time::timeout(METRICS_TIMEOUT, api.list(&ListParams::default())).await;
    let Ok(Ok(list)) = listed else { return Ok(None) };
    Ok(Some(list.items.iter().map(metric).collect()))
}

/// One item of a metrics list: a node's `usage`, or the sum of a pod's
/// containers'.
fn metric(item: &DynamicObject) -> Metric {
    let sum = |usages: Vec<&serde_json::Value>| {
        usages.iter().fold((0.0, 0.0), |(c, m), u| {
            (
                c + u["cpu"].as_str().and_then(cpu).unwrap_or(0.0),
                m + u["memory"].as_str().and_then(bytes).unwrap_or(0.0),
            )
        })
    };
    let (cores, mem) = match item.data["containers"].as_array() {
        Some(containers) => sum(containers.iter().map(|c| &c["usage"]).collect()),
        None => sum(vec![&item.data["usage"]]),
    };
    Metric {
        namespace: item.metadata.namespace.clone(),
        name: item.metadata.name.clone().unwrap_or_default(),
        cpu_millis: (cores * 1000.0).round() as u64,
        mem_bytes: mem.round() as u64,
    }
}

pub async fn usage(client: &Client) -> Result<Option<Usage>> {
    let gvk = GroupVersionKind::gvk("metrics.k8s.io", "v1beta1", "NodeMetrics");
    let resource = ApiResource::from_gvk_with_plural(&gvk, "nodes");
    let metrics: Api<DynamicObject> = Api::all_with(client.clone(), &resource);
    let listed = tokio::time::timeout(METRICS_TIMEOUT, metrics.list(&ListParams::default())).await;
    let Ok(Ok(metrics)) = listed else {
        // No metrics-server: the header says n/a.
        return Ok(None);
    };
    let nodes: Api<Node> = Api::all(client.clone());
    let nodes = nodes.list(&ListParams::default()).await.context("listing nodes")?;

    let (mut cpu_used, mut mem_used) = (0.0, 0.0);
    for m in &metrics.items {
        let usage = &m.data["usage"];
        cpu_used += usage["cpu"].as_str().and_then(cpu).unwrap_or(0.0);
        mem_used += usage["memory"].as_str().and_then(bytes).unwrap_or(0.0);
    }
    let (mut cpu_total, mut mem_total) = (0.0, 0.0);
    for n in &nodes.items {
        let Some(alloc) = n.status.as_ref().and_then(|s| s.allocatable.as_ref()) else {
            continue;
        };
        cpu_total += alloc.get("cpu").and_then(|q| cpu(&q.0)).unwrap_or(0.0);
        mem_total += alloc.get("memory").and_then(|q| bytes(&q.0)).unwrap_or(0.0);
    }
    Ok(Some(Usage { cpu: percent(cpu_used, cpu_total), mem: percent(mem_used, mem_total) }))
}

fn percent(used: f64, total: f64) -> u8 {
    if total <= 0.0 { 0 } else { (used / total * 100.0).round().clamp(0.0, 255.0) as u8 }
}

/// CPU in cores: `2`, `250m`, `123456789n`, `1500u`.
pub fn cpu(q: &str) -> Option<f64> {
    let (num, scale) = match q.char_indices().find(|(_, c)| c.is_ascii_alphabetic()) {
        Some((i, _)) => {
            let scale = match &q[i..] {
                "n" => 1e-9,
                "u" => 1e-6,
                "m" => 1e-3,
                "k" => 1e3,
                _ => return None,
            };
            (&q[..i], scale)
        }
        None => (q, 1.0),
    };
    num.parse::<f64>().ok().map(|n| n * scale)
}

/// Memory in bytes: `1024`, `512Ki`, `2Gi`, `1G`, `1e3`.
pub fn bytes(q: &str) -> Option<f64> {
    const SUFFIXES: [(&str, f64); 12] = [
        ("Ki", 1024.0),
        ("Mi", 1048576.0),
        ("Gi", 1073741824.0),
        ("Ti", 1099511627776.0),
        ("Pi", 1125899906842624.0),
        ("Ei", 1152921504606846976.0),
        ("k", 1e3),
        ("M", 1e6),
        ("G", 1e9),
        ("T", 1e12),
        ("P", 1e15),
        ("E", 1e18),
    ];
    for (suffix, scale) in SUFFIXES {
        if let Some(num) = q.strip_suffix(suffix) {
            return num.parse::<f64>().ok().map(|n| n * scale);
        }
    }
    if let Some(num) = q.strip_suffix('m') {
        return num.parse::<f64>().ok().map(|n| n / 1000.0);
    }
    q.parse::<f64>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_quantities() {
        assert_eq!(cpu("2"), Some(2.0));
        assert_eq!(cpu("250m"), Some(0.25));
        assert_eq!(cpu("500000000n"), Some(0.5));
        assert_eq!(cpu("1500u"), Some(0.0015));
        assert_eq!(cpu("x"), None);
    }

    #[test]
    fn memory_quantities() {
        assert_eq!(bytes("1024"), Some(1024.0));
        assert_eq!(bytes("512Ki"), Some(524288.0));
        assert_eq!(bytes("2Gi"), Some(2147483648.0));
        assert_eq!(bytes("1G"), Some(1e9));
        assert_eq!(bytes("1e3"), Some(1000.0));
        assert_eq!(bytes("lots"), None);
    }

    #[test]
    fn pod_metrics_sum_their_containers() {
        let item: DynamicObject = serde_json::from_value(serde_json::json!({
            "apiVersion": "metrics.k8s.io/v1beta1", "kind": "PodMetrics",
            "metadata": {"name": "db-0", "namespace": "shop"},
            "containers": [
                {"name": "db", "usage": {"cpu": "250m", "memory": "100Mi"}},
                {"name": "metrics", "usage": {"cpu": "1500000n", "memory": "28Mi"}}
            ]
        }))
        .unwrap();
        let m = metric(&item);
        assert_eq!((m.cpu_millis, m.mem_bytes), (252, 128 * 1024 * 1024));
        assert_eq!(m.namespace.as_deref(), Some("shop"));
    }

    #[test]
    fn percentages() {
        assert_eq!(percent(1.0, 4.0), 25);
        assert_eq!(percent(1.0, 0.0), 0);
    }
}
