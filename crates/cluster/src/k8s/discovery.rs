//! Every resource kind the server offers: the core group, then every
//! version of each group, fetched in parallel. A kind in several versions is
//! the preferred one's; some are only in another (Prometheus's `v1alpha1`).

use std::collections::HashSet;
use std::time::Duration;

use anyhow::{Context, Result};
use futures::future::join_all;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{APIGroupList, APIResource, APIResourceList};
use kube::Client;
use model::kinds::KindInfo;

/// An aggregated API that is down (metrics-server starting, say) answers 503
/// and the client retries; give up on that group rather than wait.
const GROUP_TIMEOUT: Duration = Duration::from_secs(5);

pub async fn discover(client: &Client) -> Result<Vec<KindInfo>> {
    let core = client.list_core_api_resources("v1").await.context("listing core resources")?;
    let groups = client.list_api_groups().await.context("listing API groups")?;
    let versions = group_versions(&groups);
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
    Ok(once(kinds))
}

/// Every version of every group, each group's preferred one first.
fn group_versions(groups: &APIGroupList) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for group in &groups.groups {
        for v in group.preferred_version.iter().chain(&group.versions) {
            if !out.contains(&v.group_version) {
                out.push(v.group_version.clone());
            }
        }
    }
    out
}

/// Each kind once: from the first version that has it.
fn once(mut kinds: Vec<KindInfo>) -> Vec<KindInfo> {
    let mut seen = HashSet::new();
    kinds.retain(|k| seen.insert((k.group.clone(), k.plural.clone())));
    kinds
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

    /// A group whose versions hold different kinds, as Prometheus's does:
    /// `scrapeconfigs` is in `v1alpha1` alone.
    #[test]
    fn a_kind_only_an_older_version_has_is_found_and_the_preferred_version_wins() {
        let groups: APIGroupList = serde_json::from_value(serde_json::json!({"groups": [
            {"name": "monitoring.coreos.com",
             "versions": [{"groupVersion": "monitoring.coreos.com/v1alpha1", "version": "v1alpha1"},
                          {"groupVersion": "monitoring.coreos.com/v1", "version": "v1"}],
             "preferredVersion": {"groupVersion": "monitoring.coreos.com/v1", "version": "v1"}},
            {"name": "apps", "versions": [{"groupVersion": "apps/v1", "version": "v1"}]}
        ]}))
        .unwrap();
        let versions = group_versions(&groups);
        assert_eq!(
            versions,
            ["monitoring.coreos.com/v1", "monitoring.coreos.com/v1alpha1", "apps/v1"]
        );

        let list = |names: &[&str]| -> APIResourceList {
            let resource = |n: &&str| {
                serde_json::json!({"name": n, "singularName": "", "namespaced": true,
                                   "kind": n, "verbs": ["list", "watch"]})
            };
            let resources: Vec<_> = names.iter().map(resource).collect();
            serde_json::from_value(serde_json::json!({"groupVersion": "", "resources": resources}))
                .unwrap()
        };
        let mut kinds = kinds_of("monitoring.coreos.com", "v1", &list(&["probes"]));
        let older = list(&["probes", "scrapeconfigs"]);
        kinds.extend(kinds_of("monitoring.coreos.com", "v1alpha1", &older));
        // The same plural in another group is another kind.
        kinds.extend(kinds_of("example.com", "v1", &list(&["probes"])));
        let found: Vec<_> =
            once(kinds).iter().map(|k| format!("{} {}", k.qualified(), k.version)).collect();
        assert_eq!(
            found,
            [
                "probes.monitoring.coreos.com v1",
                "scrapeconfigs.monitoring.coreos.com v1alpha1",
                "probes.example.com v1"
            ]
        );
    }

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
