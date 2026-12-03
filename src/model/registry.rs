//! Every resource kind the cluster serves, and the names `:` accepts for
//! each: plural, singular, kind, short names, our aliases, and
//! `plural.group`, which always works.

use std::collections::BTreeMap;

use kube::core::ApiResource;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceKind {
    /// Empty for the core group.
    pub group: String,
    pub version: String,
    pub kind: String,
    pub plural: String,
    pub singular: String,
    pub short_names: Vec<String>,
    pub namespaced: bool,
    pub verbs: Vec<String>,
}

impl ResourceKind {
    pub fn api_version(&self) -> String {
        if self.group.is_empty() { self.version.clone() } else { format!("{}/{}", self.group, self.version) }
    }

    pub fn api_resource(&self) -> ApiResource {
        ApiResource {
            group: self.group.clone(),
            version: self.version.clone(),
            api_version: self.api_version(),
            kind: self.kind.clone(),
            plural: self.plural.clone(),
        }
    }

    /// "pods", or "certificates.cert-manager.io" outside the core group.
    pub fn full_name(&self) -> String {
        if self.group.is_empty() { self.plural.clone() } else { format!("{}.{}", self.plural, self.group) }
    }

    pub fn can(&self, verb: &str) -> bool {
        self.verbs.iter().any(|v| v == verb)
    }

    pub fn is(&self, group: &str, plural: &str) -> bool {
        self.group == group && self.plural == plural
    }
}

/// Our own short names, on top of what the API server advertises.
/// (alias, plural.group)
const ALIASES: &[(&str, &str)] = &[
    ("deploy", "deployments.apps"),
    ("dp", "deployments.apps"),
    ("sec", "secrets"),
    ("crd", "customresourcedefinitions.apiextensions.k8s.io"),
    ("crds", "customresourcedefinitions.apiextensions.k8s.io"),
    ("rb", "rolebindings.rbac.authorization.k8s.io"),
    ("crb", "clusterrolebindings.rbac.authorization.k8s.io"),
    ("cr", "clusterroles.rbac.authorization.k8s.io"),
    ("np", "networkpolicies.networking.k8s.io"),
    ("ep", "endpoints"),
    ("eps", "endpointslices.discovery.k8s.io"),
    ("event", "events"),
];

/// Groups whose names win when two kinds share a short name or plural.
const GROUP_RANK: &[&str] = &["", "apps", "batch", "networking.k8s.io", "rbac.authorization.k8s.io", "storage.k8s.io"];

#[derive(Debug, Clone, Default)]
pub struct Registry {
    kinds: Vec<ResourceKind>,
    names: BTreeMap<String, usize>,
}

impl Registry {
    /// Kinds only discoverable from the cluster can't be listed until it
    /// answers; these core ones work right away.
    pub fn builtin() -> Self {
        let all = ["create", "delete", "get", "list", "patch", "update", "watch"];
        let k = |group: &str, version: &str, kind: &str, plural: &str, short: &[&str], namespaced: bool| ResourceKind {
            group: group.into(),
            version: version.into(),
            kind: kind.into(),
            plural: plural.into(),
            singular: kind.to_lowercase(),
            short_names: short.iter().map(|s| s.to_string()).collect(),
            namespaced,
            verbs: all.iter().map(|s| s.to_string()).collect(),
        };
        Self::new(vec![
            k("", "v1", "Pod", "pods", &["po"], true),
            k("", "v1", "Service", "services", &["svc"], true),
            k("", "v1", "Namespace", "namespaces", &["ns"], false),
            k("", "v1", "Node", "nodes", &["no"], false),
            k("", "v1", "ConfigMap", "configmaps", &["cm"], true),
            k("", "v1", "Secret", "secrets", &[], true),
            k("", "v1", "ServiceAccount", "serviceaccounts", &["sa"], true),
            k("", "v1", "PersistentVolumeClaim", "persistentvolumeclaims", &["pvc"], true),
            k("", "v1", "PersistentVolume", "persistentvolumes", &["pv"], false),
            k("", "v1", "Event", "events", &["ev"], true),
            k("apps", "v1", "Deployment", "deployments", &["deploy"], true),
            k("apps", "v1", "StatefulSet", "statefulsets", &["sts"], true),
            k("apps", "v1", "DaemonSet", "daemonsets", &["ds"], true),
            k("apps", "v1", "ReplicaSet", "replicasets", &["rs"], true),
            k("batch", "v1", "Job", "jobs", &[], true),
            k("batch", "v1", "CronJob", "cronjobs", &["cj"], true),
            k("networking.k8s.io", "v1", "Ingress", "ingresses", &["ing"], true),
            k("apiextensions.k8s.io", "v1", "CustomResourceDefinition", "customresourcedefinitions", &["crd"], false),
        ])
    }

    /// Kinds that can't be listed and watched are left out.
    pub fn new(mut kinds: Vec<ResourceKind>) -> Self {
        kinds.retain(|k| k.can("list") && k.can("watch"));
        let rank = |g: &str| GROUP_RANK.iter().position(|r| *r == g).unwrap_or(GROUP_RANK.len());
        kinds.sort_by(|a, b| rank(&a.group).cmp(&rank(&b.group)).then_with(|| a.full_name().cmp(&b.full_name())));
        kinds.dedup_by(|a, b| a.full_name() == b.full_name());

        let mut names = BTreeMap::new();
        for (i, k) in kinds.iter().enumerate() {
            names.insert(k.full_name(), i);
        }
        for (i, k) in kinds.iter().enumerate() {
            let own = [k.plural.clone(), k.singular.clone(), k.kind.to_lowercase()];
            for name in own.into_iter().chain(k.short_names.iter().map(|s| s.to_lowercase())) {
                if !name.is_empty() {
                    names.entry(name).or_insert(i);
                }
            }
        }
        for (alias, target) in ALIASES {
            if let Some(&i) = names.get(*target) {
                names.entry(alias.to_string()).or_insert(i);
            }
        }
        Self { kinds, names }
    }

    pub fn kinds(&self) -> &[ResourceKind] {
        &self.kinds
    }

    pub fn lookup(&self, name: &str) -> Option<&ResourceKind> {
        self.names.get(&name.to_lowercase()).map(|&i| &self.kinds[i])
    }

    /// The kind served for an object's `kind` and API group (`""` for core).
    pub fn lookup_kind(&self, group: &str, kind: &str) -> Option<&ResourceKind> {
        self.kinds.iter().find(|k| k.group == group && k.kind == kind)
    }

    /// Names starting with `prefix`: short ones first, then alphabetical;
    /// `plural.group` names only once the prefix has a dot or nothing else
    /// matches.
    pub fn completions(&self, prefix: &str) -> Vec<&str> {
        let prefix = prefix.to_lowercase();
        let matching = || self.names.range(prefix.clone()..).take_while(|(n, _)| n.starts_with(&prefix));
        let dotted = prefix.contains('.');
        let mut out: Vec<&str> =
            matching().filter(|(n, _)| dotted || !n.contains('.')).map(|(n, _)| n.as_str()).collect();
        if out.is_empty() {
            out = matching().map(|(n, _)| n.as_str()).collect();
        }
        out.sort_by_key(|n| (n.len(), *n));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn crd(group: &str, kind: &str, plural: &str, short: &[&str]) -> ResourceKind {
        ResourceKind {
            group: group.into(),
            version: "v1".into(),
            kind: kind.into(),
            plural: plural.into(),
            singular: kind.to_lowercase(),
            short_names: short.iter().map(|s| s.to_string()).collect(),
            namespaced: true,
            verbs: vec!["list".into(), "watch".into(), "get".into()],
        }
    }

    #[test]
    fn every_kind_of_name_resolves() {
        let r = Registry::builtin();
        for name in
            ["po", "pod", "pods", "Pod", "deploy", "dp", "deployment", "deployments.apps", "svc", "ns", "cm", "sec"]
        {
            assert!(r.lookup(name).is_some(), "{name}");
        }
        assert_eq!(r.lookup("dp").unwrap().kind, "Deployment");
        assert_eq!(r.lookup("crd").unwrap().group, "apiextensions.k8s.io");
        assert!(r.lookup("nope").is_none());
    }

    #[test]
    fn core_group_wins_a_shared_name() {
        let mut kinds = Registry::builtin().kinds().to_vec();
        kinds.push(crd("events.k8s.io", "Event", "events", &["ev"]));
        kinds.push(crd("example.com", "Pod", "pods", &["po"]));
        let r = Registry::new(kinds);
        assert_eq!(r.lookup("events").unwrap().group, "");
        assert_eq!(r.lookup("po").unwrap().group, "");
        assert_eq!(r.lookup("pods.example.com").unwrap().group, "example.com");
        assert_eq!(r.lookup("events.events.k8s.io").unwrap().group, "events.k8s.io");
    }

    #[test]
    fn crds_resolve_by_short_name() {
        let mut kinds = Registry::builtin().kinds().to_vec();
        kinds.push(crd("stable.example.com", "CronTab", "crontabs", &["ct"]));
        let r = Registry::new(kinds);
        assert_eq!(r.lookup("ct").unwrap().plural, "crontabs");
        assert_eq!(r.lookup("crontab").unwrap().plural, "crontabs");
    }

    #[test]
    fn kinds_that_cant_be_watched_are_dropped() {
        let mut k = crd("authorization.k8s.io", "SubjectAccessReview", "subjectaccessreviews", &[]);
        k.verbs = vec!["create".into()];
        let r = Registry::new(vec![k]);
        assert!(r.kinds().is_empty());
    }

    #[test]
    fn lookup_kind_is_by_group_and_kind() {
        let r = Registry::builtin();
        assert_eq!(r.lookup_kind("apps", "ReplicaSet").unwrap().plural, "replicasets");
        assert_eq!(r.lookup_kind("", "Pod").unwrap().plural, "pods");
        assert!(r.lookup_kind("", "ReplicaSet").is_none());
        assert!(r.lookup_kind("apps", "Nope").is_none());
    }

    #[test]
    fn completions_prefer_short_names() {
        let r = Registry::builtin();
        assert_eq!(r.completions("po"), vec!["po", "pod", "pods"]);
        assert_eq!(r.completions("de"), vec!["deploy", "deployment", "deployments"]);
        assert_eq!(r.completions("deployments.")[0], "deployments.apps");
        assert!(r.completions("zzz").is_empty());
    }

    #[test]
    fn dotted_names_complete_when_nothing_else_does() {
        let mut kinds = Registry::builtin().kinds().to_vec();
        kinds.push(crd("example.com", "Pod", "pods", &[]));
        let r = Registry::new(kinds);
        assert!(!r.completions("pods").contains(&"pods.example.com"));
        assert_eq!(r.completions("pods.e"), vec!["pods.example.com"]);
    }
}
