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

    /// Every name the kind goes by: plural, singular, kind, short names,
    /// our own short names for it (`dp`, `sec`) and the group-qualified
    /// name (`deployments.apps`).
    pub fn names(&self) -> Vec<String> {
        let full = self.full_name();
        let mut names = vec![self.plural.clone(), self.singular.clone(), self.kind.clone()];
        names.extend(self.short_names.iter().cloned());
        names.extend(ALIASES.iter().filter(|(_, target)| *target == full).map(|(alias, _)| alias.to_string()));
        names.push(full);
        names.retain(|n| !n.is_empty());
        names.dedup();
        names
    }
}

/// An object, as YAML and describe need it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectRef {
    pub kind: ResourceKind,
    pub namespace: Option<String>,
    pub name: String,
}

impl ObjectRef {
    /// "secret shop/db", "node kind-control-plane".
    pub fn label(&self) -> String {
        match &self.namespace {
            Some(ns) => format!("{} {ns}/{}", self.kind.singular, self.name),
            None => format!("{} {}", self.kind.singular, self.name),
        }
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

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Registry {
    kinds: Vec<ResourceKind>,
    names: BTreeMap<String, usize>,
    /// The config's aliases: name to command line.
    user: BTreeMap<String, String>,
    /// Whether the cluster serves the metrics.k8s.io API (metrics-server).
    metrics: bool,
    /// Whether the cluster serves `applications.argoproj.io` (Argo CD).
    applications: bool,
    /// Whether the cluster serves `rollouts.argoproj.io` (Argo Rollouts).
    rollouts: bool,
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
        // Metrics kinds can't be watched, so ask before they're dropped.
        let metrics = kinds.iter().any(|k| k.group == "metrics.k8s.io");
        let served = |group: &str, plural: &str| kinds.iter().any(|k| k.group == group && k.plural == plural);
        let applications = served("argoproj.io", "applications");
        let rollouts = served("argoproj.io", "rollouts");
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
        Self { kinds, names, user: BTreeMap::new(), metrics, applications, rollouts }
    }

    /// Adds the config's aliases (`name = "resource [args]"`). One that
    /// shadows a name we already know is dropped: the built-in wins.
    pub fn with_aliases(mut self, aliases: &[(String, String)]) -> Self {
        self.user = aliases
            .iter()
            .map(|(name, line)| (name.to_lowercase(), line.trim().to_owned()))
            .filter(|(name, line)| {
                !name.is_empty()
                    && !name.contains(char::is_whitespace)
                    && !line.is_empty()
                    && !self.names.contains_key(name)
            })
            .collect();
        self
    }

    /// The aliases [`Self::with_aliases`] would drop, except those that only
    /// repeat what the name already means (`dp = "deployments"`).
    pub fn shadowed(&self, aliases: &[(String, String)]) -> Vec<String> {
        aliases
            .iter()
            .filter(|(name, line)| {
                let Some(own) = self.lookup(name) else { return false };
                let mut words = line.split_whitespace();
                let same = words.next().and_then(|w| self.lookup(w)) == Some(own) && words.next().is_none();
                !same
            })
            .map(|(name, _)| name.clone())
            .collect()
    }

    /// The config's aliases: name and the command line it stands for.
    pub fn user_aliases(&self) -> impl Iterator<Item = (&str, &str)> {
        self.user.iter().map(|(n, l)| (n.as_str(), l.as_str()))
    }

    pub fn is_alias(&self, name: &str) -> bool {
        self.user.contains_key(&name.to_lowercase())
    }

    /// A command line starting with an alias, with the alias replaced by
    /// what it stands for; the rest of the line is kept after it.
    pub fn expand(&self, line: &str) -> Option<String> {
        let line = line.trim_start();
        let (first, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
        let target = self.user.get(&first.to_lowercase())?;
        let rest = rest.trim();
        Some(if rest.is_empty() { target.clone() } else { format!("{target} {rest}") })
    }

    /// Whether discovery found the metrics.k8s.io group.
    pub fn has_metrics(&self) -> bool {
        self.metrics
    }

    /// Whether discovery found Argo CD's `applications.argoproj.io`.
    pub fn has_applications(&self) -> bool {
        self.applications
    }

    /// Whether discovery found Argo Rollouts' `rollouts.argoproj.io`.
    pub fn has_rollouts(&self) -> bool {
        self.rollouts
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
        out.extend(
            self.user.range(prefix.clone()..).take_while(|(n, _)| n.starts_with(&prefix)).map(|(n, _)| n.as_str()),
        );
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
    fn has_metrics_follows_the_metrics_group() {
        assert!(!Registry::builtin().has_metrics());
        let mut pm = crd("metrics.k8s.io", "PodMetrics", "pods", &[]);
        pm.verbs = vec!["get".into(), "list".into()];
        let mut kinds = Registry::builtin().kinds().to_vec();
        kinds.push(pm);
        assert!(Registry::new(kinds).has_metrics());
    }

    #[test]
    fn argo_flags_follow_each_kind() {
        let r = Registry::builtin();
        assert!(!r.has_applications() && !r.has_rollouts());
        // Discovery decides before kinds that can't be watched are dropped.
        let mut app = crd("argoproj.io", "Application", "applications", &["app"]);
        app.verbs = vec!["get".into()];
        let mut kinds = r.kinds().to_vec();
        kinds.push(app);
        let r = Registry::new(kinds.clone());
        assert!(r.has_applications() && !r.has_rollouts());
        kinds.push(crd("argoproj.io", "Rollout", "rollouts", &["ro"]));
        let r = Registry::new(kinds);
        assert!(r.has_applications() && r.has_rollouts());
        // Another group's `applications` doesn't count.
        let mut kinds = Registry::builtin().kinds().to_vec();
        kinds.push(crd("example.com", "Application", "applications", &[]));
        assert!(!Registry::new(kinds).has_applications());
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

    fn aliases(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn user_aliases_expand_to_their_command_line() {
        let r = Registry::builtin().with_aliases(&aliases(&[("web", "pods shop app=web"), ("Mydp", "deployments")]));
        assert_eq!(r.expand("web").as_deref(), Some("pods shop app=web"));
        // What follows the alias is appended.
        assert_eq!(r.expand("  web /x ").as_deref(), Some("pods shop app=web /x"));
        assert_eq!(r.expand("MYDP kube-system").as_deref(), Some("deployments kube-system"));
        assert_eq!(r.expand("pods"), None);
        assert_eq!(r.expand(""), None);
        assert!(r.is_alias("web") && !r.is_alias("pods"));
        // Rebuilding from discovery keeps them only if they're applied again.
        assert_eq!(Registry::new(r.kinds().to_vec()).expand("web"), None);
    }

    #[test]
    fn built_in_names_win_over_user_aliases() {
        let r = Registry::builtin().with_aliases(&aliases(&[("po", "services"), ("dp", "deployments")]));
        assert_eq!(r.expand("po"), None);
        assert_eq!(r.expand("dp"), None);
        assert_eq!(r.lookup("po").unwrap().plural, "pods");
        assert_eq!(
            Registry::builtin().shadowed(&aliases(&[("po", "services"), ("dp", "deployments"), ("web", "pods")])),
            vec!["po".to_string()],
            "an alias that says what the built-in name already means is no conflict"
        );
    }

    #[test]
    fn user_aliases_complete() {
        let r = Registry::builtin().with_aliases(&aliases(&[("web", "pods shop app=web"), ("pw", "pods")]));
        assert_eq!(r.completions("w"), vec!["web"]);
        assert_eq!(r.completions("p")[..4], ["po", "pv", "pw", "pod"]);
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
