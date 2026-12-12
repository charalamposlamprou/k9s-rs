//! `:can-i`: what the current user may do, as the API server's access
//! reviews answer it.

use crate::model::registry::ResourceKind;

/// Whether `verb` can be an RBAC verb: any lowercase word (`use`, `bind`,
/// `escalate`, `impersonate`, a custom one), or `*`; not only the table's.
pub fn is_verb(verb: &str) -> bool {
    verb == "*" || (!verb.is_empty() && verb.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'))
}

/// The verbs `:can-i` shows for every kind, in this order.
const TABLE_VERBS: &[&str] = &["get", "list", "watch", "create", "update", "patch", "delete"];

/// One access review to ask: may the user `verb` `group`'s `resource`
/// (or its `subresource`), in `namespace` (`None`: cluster-wide, or every
/// namespace)?
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub verb: String,
    pub group: String,
    pub resource: String,
    pub subresource: Option<String>,
    pub namespace: Option<String>,
}

impl Check {
    /// "pods", "pods/exec".
    pub fn resource_name(&self) -> String {
        match &self.subresource {
            Some(s) => format!("{}/{s}", self.resource),
            None => self.resource.clone(),
        }
    }
}

/// The server's answer to a [`Check`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub allowed: bool,
    /// Why, when the server says (the RBAC authorizer usually doesn't).
    pub reason: String,
}

/// A check, and the answer or why there is none.
pub type Checked = (Check, Result<Answer, String>);

/// The subresources of `kind` the app uses, each with the verb it takes.
fn subresources(kind: &ResourceKind) -> &'static [(&'static str, &'static str)] {
    match (kind.group.as_str(), kind.plural.as_str()) {
        ("", "pods") => &[("exec", "create"), ("log", "get"), ("portforward", "create"), ("eviction", "create")],
        ("apps", "deployments" | "statefulsets" | "replicasets") => &[("scale", "patch")],
        ("argoproj.io", "rollouts") => &[("scale", "patch"), ("status", "patch")],
        _ => &[],
    }
}

/// The table for `kind` in `namespace`: the usual verbs, then each subresource
/// the app uses. A cluster-scoped kind is asked about cluster-wide.
pub fn checks(kind: &ResourceKind, namespace: Option<&str>) -> Vec<Check> {
    let namespace = if kind.namespaced { namespace.map(str::to_owned) } else { None };
    let check = |verb: &str, subresource: Option<&str>| Check {
        verb: verb.to_owned(),
        group: kind.group.clone(),
        resource: kind.plural.clone(),
        subresource: subresource.map(str::to_owned),
        namespace: namespace.clone(),
    };
    let verbs = TABLE_VERBS.iter().map(|v| check(v, None));
    verbs.chain(subresources(kind).iter().map(|(sub, verb)| check(verb, Some(sub)))).collect()
}

/// "pods in shop", "pods/exec in all namespaces", "nodes cluster-wide".
pub fn scope(kind: &ResourceKind, subresource: Option<&str>, namespace: Option<&str>) -> String {
    let name = match subresource {
        Some(s) => format!("{}/{s}", kind.plural),
        None => kind.plural.clone(),
    };
    match (kind.namespaced, namespace) {
        (false, _) => format!("{name} cluster-wide"),
        (true, Some(ns)) => format!("{name} in {ns}"),
        (true, None) => format!("{name} in all namespaces"),
    }
}

/// "delete pods in shop" as the answer to `:can-i delete pods shop`.
pub fn sentence(allowed: bool, verb: &str, scope: &str) -> String {
    if allowed { format!("yes: you can {verb} {scope}") } else { format!("no: you can't {verb} {scope}") }
}

/// The table, as the text view shows it: VERB, RESOURCE, ALLOWED, REASON.
pub fn render(results: &[Checked]) -> String {
    let rows: Vec<[String; 4]> = results
        .iter()
        .map(|(c, a)| match a {
            Ok(a) => [c.verb.clone(), c.resource_name(), if a.allowed { "yes" } else { "no" }.into(), a.reason.clone()],
            Err(e) => [c.verb.clone(), c.resource_name(), "unknown".into(), e.clone()],
        })
        .collect();
    let head = ["VERB", "RESOURCE", "ALLOWED", "REASON"].map(str::to_owned);
    let width = |i: usize| rows.iter().map(|r| r[i].chars().count()).chain([head[i].len()]).max().unwrap_or(0);
    let (w0, w1, w2) = (width(0), width(1), width(2));
    std::iter::once(&head)
        .chain(&rows)
        .map(|r| format!("{:<w0$}  {:<w1$}  {:<w2$}  {}", r[0], r[1], r[2], r[3]).trim_end().to_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::registry::Registry;

    fn kind(name: &str) -> ResourceKind {
        Registry::builtin().lookup(name).unwrap().clone()
    }

    fn rollouts() -> ResourceKind {
        ResourceKind {
            group: "argoproj.io".into(),
            version: "v1alpha1".into(),
            kind: "Rollout".into(),
            plural: "rollouts".into(),
            singular: "rollout".into(),
            short_names: vec!["ro".into()],
            namespaced: true,
            verbs: Vec::new(),
        }
    }

    fn names(kind: &ResourceKind, ns: Option<&str>) -> Vec<String> {
        checks(kind, ns).iter().map(|c| format!("{} {}", c.verb, c.resource_name())).collect()
    }

    #[test]
    fn pods_get_the_usual_verbs_and_exec_log_portforward_eviction() {
        let rows = names(&kind("po"), Some("shop"));
        assert_eq!(
            rows,
            [
                "get pods",
                "list pods",
                "watch pods",
                "create pods",
                "update pods",
                "patch pods",
                "delete pods",
                "create pods/exec",
                "get pods/log",
                "create pods/portforward",
                "create pods/eviction",
            ]
        );
        assert!(checks(&kind("po"), Some("shop")).iter().all(|c| c.namespace.as_deref() == Some("shop")));
    }

    #[test]
    fn workloads_get_scale_and_rollouts_also_status() {
        for name in ["deploy", "sts", "rs"] {
            let rows = names(&kind(name), None);
            assert_eq!(rows.len(), 8, "{rows:?}");
            assert!(rows[7].starts_with("patch ") && rows[7].ends_with("/scale"), "{rows:?}");
        }
        let rows = names(&rollouts(), None);
        assert_eq!(&rows[7..], ["patch rollouts/scale", "patch rollouts/status"]);
        assert_eq!(checks(&rollouts(), None)[0].group, "argoproj.io");
        assert_eq!(names(&kind("cm"), None).len(), 7, "no subresources for a ConfigMap");
    }

    #[test]
    fn a_cluster_scoped_kind_is_asked_cluster_wide() {
        let all = checks(&kind("no"), Some("shop"));
        assert_eq!(all.len(), 7);
        assert!(all.iter().all(|c| c.namespace.is_none()), "{all:?}");
        assert_eq!(scope(&kind("no"), None, Some("shop")), "nodes cluster-wide");
    }

    #[test]
    fn any_lowercase_rbac_verb_is_a_verb() {
        for v in
            ["get", "deletecollection", "use", "bind", "escalate", "impersonate", "approve", "sign", "my-verb", "*"]
        {
            assert!(is_verb(v), "{v}");
        }
        for v in ["", "Get", "del ete", "yeet!", "a/b"] {
            assert!(!is_verb(v), "{v:?}");
        }
    }

    #[test]
    fn the_one_liner_says_yes_no_and_where() {
        let pods = kind("po");
        assert_eq!(sentence(true, "delete", &scope(&pods, None, Some("shop"))), "yes: you can delete pods in shop");
        assert_eq!(
            sentence(false, "delete", &scope(&pods, Some("exec"), None)),
            "no: you can't delete pods/exec in all namespaces"
        );
        assert_eq!(sentence(true, "list", &scope(&kind("no"), None, None)), "yes: you can list nodes cluster-wide");
    }

    #[test]
    fn the_table_has_its_columns_and_shows_a_failed_review_as_unknown() {
        let pods = checks(&kind("po"), Some("shop"));
        let results: Vec<Checked> = pods
            .into_iter()
            .take(3)
            .enumerate()
            .map(|(i, c)| match i {
                0 => (c, Ok(Answer { allowed: true, reason: "RBAC: allowed by ClusterRoleBinding".into() })),
                1 => (c, Ok(Answer { allowed: false, reason: String::new() })),
                _ => (c, Err("timed out".into())),
            })
            .collect();
        let text = render(&results);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "VERB   RESOURCE  ALLOWED  REASON");
        assert_eq!(lines[1], "get    pods      yes      RBAC: allowed by ClusterRoleBinding");
        assert_eq!(lines[2], "list   pods      no");
        assert_eq!(lines[3], "watch  pods      unknown  timed out");
    }
}
