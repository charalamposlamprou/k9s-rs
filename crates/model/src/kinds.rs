//! Resource kinds as discovery reports them, and turning what the user types
//! (`po`, `pods`, `pod`, `deploy`, `certificates.cert-manager.io`, an alias)
//! into one kind.

use std::collections::HashMap;

/// One API resource kind, as discovery reports it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub struct KindInfo {
    /// Empty for the core group.
    pub group: String,
    pub version: String,
    pub kind: String,
    pub plural: String,
    pub short_names: Vec<String>,
    pub namespaced: bool,
    pub verbs: Vec<String>,
    /// Subresources such as `scale`, `status`, `log`.
    pub subresources: Vec<String>,
}

impl KindInfo {
    pub fn can(&self, verb: &str) -> bool {
        self.verbs.iter().any(|v| v == verb)
    }

    /// Rolls out pods from a template: `rollout restart` works on it.
    pub fn restartable(&self) -> bool {
        self.group == "apps"
            && matches!(self.plural.as_str(), "deployments" | "statefulsets" | "daemonsets")
    }

    /// Is the built-in kind with this plural: a core or apps/batch kind, not
    /// a CRD that happens to share the name.
    pub fn group_matches(&self, plural: &str) -> bool {
        self.plural == plural && matches!(self.group.as_str(), "" | "apps" | "batch")
    }

    /// Has a `scale` subresource.
    pub fn scalable(&self) -> bool {
        self.subresources.iter().any(|s| s == "scale")
    }

    pub fn singular(&self) -> String {
        self.kind.to_lowercase()
    }

    /// `pods`, or `certificates.cert-manager.io` outside the core group.
    pub fn qualified(&self) -> String {
        if self.group.is_empty() {
            self.plural.clone()
        } else {
            format!("{}.{}", self.plural, self.group)
        }
    }

    /// What the table title says: `Pods`, `Deployments`.
    pub fn display(&self) -> String {
        let mut chars = self.plural.chars();
        chars.next().map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
    }

    /// Ties between kinds with the same name go to the core group, then to
    /// a kind that declares short names, then by group name.
    fn rank(&self) -> (bool, bool, &str) {
        (!self.group.is_empty(), self.short_names.is_empty(), &self.group)
    }

    fn named(&self, name: &str) -> bool {
        self.plural == name || self.singular() == name || self.short_names.iter().any(|s| s == name)
    }
}

/// A line of the `:` prompt's suggestion list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// What to type: `pods`, or the qualified name when the plural is taken.
    pub name: String,
    pub alias: Option<String>,
    pub kind: String,
    /// `apps/v1`; empty for what is not a kind.
    pub group: String,
}

#[derive(Debug, Clone, Default)]
pub struct Registry {
    /// Listable and watchable kinds, best-ranked first.
    kinds: Vec<KindInfo>,
    /// User aliases from the config: alias to anything `resolve` takes.
    aliases: HashMap<String, String>,
}

impl Registry {
    pub fn new(kinds: Vec<KindInfo>) -> Self {
        let mut kinds: Vec<KindInfo> =
            kinds.into_iter().filter(|k| k.can("list") && k.can("watch")).collect();
        kinds.sort_by(|a, b| a.rank().cmp(&b.rank()).then_with(|| a.plural.cmp(&b.plural)));
        Registry { kinds, aliases: HashMap::new() }
    }

    pub fn set_aliases(&mut self, aliases: impl IntoIterator<Item = (String, String)>) {
        self.aliases = aliases.into_iter().map(|(a, t)| (a.to_lowercase(), t)).collect();
    }

    /// The kind with this `Kind` name (`ReplicaSet`), preferring the core
    /// and built-in groups.
    pub fn by_kind(&self, kind: &str) -> Option<&KindInfo> {
        self.kinds.iter().find(|k| k.kind == kind)
    }

    pub fn kinds(&self) -> &[KindInfo] {
        &self.kinds
    }

    pub fn resolve(&self, input: &str) -> Option<&KindInfo> {
        let mut name = input.trim().to_lowercase();
        // Aliases may point at other aliases; a short chain, never a loop.
        for _ in 0..8 {
            match self.aliases.get(&name) {
                Some(target) => name = target.to_lowercase(),
                None => break,
            }
        }
        if let Some(k) = self.kinds.iter().find(|k| k.named(&name)) {
            return Some(k);
        }
        let (short, group) = name.split_once('.')?;
        self.kinds.iter().find(|k| k.group == group && k.named(short))
    }

    /// Kinds whose names, short names or aliases start with `prefix`.
    pub fn suggest(&self, prefix: &str) -> Vec<Suggestion> {
        let prefix = prefix.trim().to_lowercase();
        let mut out: Vec<Suggestion> = Vec::new();
        for (i, k) in self.kinds.iter().enumerate() {
            let by_alias = self
                .aliases
                .iter()
                .any(|(a, _)| a.starts_with(&prefix) && self.resolve(a).is_some_and(|t| t == k));
            let by_name = k.plural.starts_with(&prefix)
                || k.singular().starts_with(&prefix)
                || k.short_names.iter().any(|s| s.starts_with(&prefix))
                || k.qualified().starts_with(&prefix);
            if !(by_alias || by_name) {
                continue;
            }
            let shadowed = self.kinds[..i].iter().any(|o| o.plural == k.plural);
            out.push(Suggestion {
                name: if shadowed { k.qualified() } else { k.plural.clone() },
                alias: k.short_names.first().cloned(),
                kind: k.kind.clone(),
                group: match k.group.as_str() {
                    "" => k.version.clone(),
                    group => format!("{group}/{}", k.version),
                },
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(group: &str, kind: &str, plural: &str, short: &[&str], namespaced: bool) -> KindInfo {
        KindInfo {
            group: group.into(),
            version: "v1".into(),
            kind: kind.into(),
            plural: plural.into(),
            short_names: short.iter().map(|s| s.to_string()).collect(),
            namespaced,
            verbs: vec!["list".into(), "watch".into(), "get".into(), "delete".into()],
            subresources: vec![],
        }
    }

    fn registry() -> Registry {
        let mut r = Registry::new(vec![
            kind("", "Pod", "pods", &["po"], true),
            kind("apps", "Deployment", "deployments", &["deploy"], true),
            kind("", "Service", "services", &["svc"], true),
            kind("", "Event", "events", &["ev"], true),
            kind("events.k8s.io", "Event", "events", &["ev"], true),
            kind("", "Namespace", "namespaces", &["ns"], false),
            kind("cert-manager.io", "Certificate", "certificates", &["cert", "certs"], true),
            kind("acme.example.com", "Certificate", "certificates", &[], true),
        ]);
        r.set_aliases([
            ("dp".to_string(), "deployments".to_string()),
            ("loop".to_string(), "po".to_string()),
        ]);
        r
    }

    fn resolved(r: &Registry, s: &str) -> Option<(String, String)> {
        r.resolve(s).map(|k| (k.group.clone(), k.plural.clone()))
    }

    #[test]
    fn plurals_singulars_short_names_and_kinds() {
        let r = registry();
        for s in ["pods", "pod", "po", "Pod", "PODS"] {
            assert_eq!(resolved(&r, s), Some(("".into(), "pods".into())), "{s}");
        }
        assert_eq!(resolved(&r, "deploy").unwrap().1, "deployments");
        assert_eq!(resolved(&r, "svc").unwrap().1, "services");
        assert_eq!(resolved(&r, "nope"), None);
    }

    #[test]
    fn the_core_group_wins_a_tie() {
        assert_eq!(resolved(&registry(), "events").unwrap().0, "");
        assert_eq!(resolved(&registry(), "ev").unwrap().0, "");
    }

    #[test]
    fn group_qualified_names_pick_the_group() {
        let r = registry();
        assert_eq!(resolved(&r, "events.events.k8s.io").unwrap().0, "events.k8s.io");
        assert_eq!(resolved(&r, "certificates.acme.example.com").unwrap().0, "acme.example.com");
        assert_eq!(resolved(&r, "certificate.cert-manager.io").unwrap().0, "cert-manager.io");
    }

    #[test]
    fn among_crds_the_one_with_the_short_name_wins() {
        assert_eq!(resolved(&registry(), "certificates").unwrap().0, "cert-manager.io");
    }

    #[test]
    fn aliases_resolve_through_other_names() {
        let r = registry();
        assert_eq!(resolved(&r, "dp").unwrap().1, "deployments");
        assert_eq!(resolved(&r, "loop").unwrap().1, "pods");
    }

    #[test]
    fn suggestions_match_prefixes_once_per_kind() {
        let r = registry();
        let s: Vec<_> = r.suggest("de").into_iter().map(|s| (s.name, s.alias)).collect();
        assert_eq!(s, [("deployments".to_string(), Some("deploy".to_string()))]);
        let s: Vec<_> = r.suggest("dp").into_iter().map(|s| s.name).collect();
        assert_eq!(s, ["deployments"]);
        let s: Vec<_> = r.suggest("cert").into_iter().map(|s| s.name).collect();
        assert_eq!(s, ["certificates", "certificates.acme.example.com"]);
    }

    #[test]
    fn display_names() {
        let r = registry();
        assert_eq!(r.resolve("po").unwrap().display(), "Pods");
        assert_eq!(r.resolve("deploy").unwrap().display(), "Deployments");
    }

    #[test]
    fn only_watchable_kinds_are_browsable() {
        let mut k = kind("", "Binding", "bindings", &[], true);
        k.verbs = vec!["create".into()];
        assert!(!k.can("watch"));
        assert!(Registry::new(vec![k]).resolve("bindings").is_none());
    }
}
