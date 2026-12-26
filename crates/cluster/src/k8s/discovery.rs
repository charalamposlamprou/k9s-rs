//! Every resource kind the server offers: the core group, then each group's
//! preferred version, fetched in parallel.

use std::time::Duration;

use anyhow::{Context, Result};
use futures::future::join_all;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{APIResource, APIResourceList};
use kube::Client;
use model::kinds::KindInfo;

/// An aggregated API that is down (metrics-server starting, say) answers 503
/// and the client retries; give up on that group rather than wait.
const GROUP_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn discover(client: &Client) -> Result<Vec<KindInfo>> {
    let core = client.list_core_api_resources("v1").await.context("listing core resources")?;
    let groups = client.list_api_groups().await.context("listing API groups")?;
    let versions: Vec<String> = groups
        .groups
        .iter()
        .filter_map(|g| g.preferred_version.as_ref().or(g.versions.first()))
        .map(|v| v.group_version.clone())
        .collect();
    let lists = join_all(versions.iter().map(|gv| async move {
        match tokio::time::timeout(GROUP_TIMEOUT, client.list_api_group_resources(gv)).await {
            Ok(list) => list.map_err(|e| e.to_string()),
            Err(_) => Err(format!("no answer in {GROUP_TIMEOUT:?}")),
        }
    }))
    .await;
    let mut kinds = kinds_of("", "v1", &core);
    for (gv, list) in versions.iter().zip(lists) {
        match list {
            Ok(list) => {
                let (group, version) = gv.split_once('/').unwrap_or(("", gv));
                kinds.extend(kinds_of(group, version, &list));
            }
            // An unavailable aggregated API (a broken metrics-server, say)
            // should not hide everything else.
            Err(e) => tracing::warn!("discovery of {gv} failed: {e}"),
        }
    }
    Ok(kinds)
}

pub fn kinds_of(group: &str, version: &str, list: &APIResourceList) -> Vec<KindInfo> {
    list.resources
        .iter()
        .filter(|r| !r.name.contains('/'))
        .map(|r| {
            let mut kind = kind_of(group, version, r);
            let prefix = format!("{}/", r.name);
            kind.subresources = list
                .resources
                .iter()
                .filter_map(|s| s.name.strip_prefix(&prefix).map(String::from))
                .collect();
            kind
        })
        .collect()
}

fn kind_of(group: &str, version: &str, r: &APIResource) -> KindInfo {
    KindInfo {
        group: group.to_string(),
        version: version.to_string(),
        kind: r.kind.clone(),
        plural: r.name.clone(),
        short_names: r.short_names.clone().unwrap_or_default(),
        namespaced: r.namespaced,
        verbs: r.verbs.clone(),
        subresources: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subresources_are_skipped_and_fields_carried() {
        let list: APIResourceList = serde_json::from_value(serde_json::json!({
            "groupVersion": "apps/v1",
            "resources": [
                {"name": "deployments", "singularName": "deployment", "namespaced": true,
                 "kind": "Deployment", "verbs": ["list", "watch"], "shortNames": ["deploy"]},
                {"name": "deployments/scale", "singularName": "", "namespaced": true,
                 "kind": "Scale", "verbs": ["get", "patch"]}
            ]
        }))
        .unwrap();
        let kinds = kinds_of("apps", "v1", &list);
        assert_eq!(kinds.len(), 1);
        let k = &kinds[0];
        assert_eq!(
            (k.group.as_str(), k.version.as_str(), k.plural.as_str()),
            ("apps", "v1", "deployments")
        );
        assert_eq!(k.short_names, ["deploy"]);
        assert!(k.scalable(), "deployments/scale is a subresource");
        assert!(k.namespaced && k.can("watch"));
    }
}
