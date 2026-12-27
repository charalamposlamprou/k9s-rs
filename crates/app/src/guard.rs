//! Guardrails: config rules that refuse or slow down changes before any
//! dialog opens. Rules only add caution; read-only mode refuses first.

use model::kinds::KindInfo;

/// One `[[guardrail]]` section.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rule {
    /// Globs on the context's name; empty is any.
    pub contexts: Vec<String>,
    /// Globs on the object's namespace; empty is any. A cluster-wide object
    /// matches only `*` or none.
    pub namespaces: Vec<String>,
    /// Any name of the kind (`deploy`, `Deployment`, `deployments.apps`);
    /// empty is any.
    pub resources: Vec<String>,
    /// The actions: delete kill edit shell scale restart cordon drain
    /// trigger rollback refresh sync terminate promote abort retry browse
    /// port-forward.
    pub actions: Vec<String>,
    pub deny: bool,
    /// `confirm = "type-name"`: the object's name must be typed.
    pub type_name: bool,
    pub reason: Option<String>,
}

/// The actions a rule may name.
pub const ACTIONS: [&str; 20] = [
    "delete",
    "kill",
    "edit",
    "shell",
    "scale",
    "restart",
    "cordon",
    "drain",
    "trigger",
    "rollback",
    "refresh",
    "hardrefresh",
    "sync",
    "terminate",
    "promote",
    "fullpromote",
    "abort",
    "retry",
    "browse",
    "port-forward",
];

/// What the rules say about an action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// The reason, for `blocked by guardrail: <reason>`.
    Deny(String),
    /// The object's name (or the count) must be typed; the reason.
    TypeName(String),
}

/// Does a rule naming `named` cover `action`? A delete rule covers a kill,
/// cordon a drain, refresh a hard refresh, promote a full promote.
fn covers(named: &str, action: &str) -> bool {
    named == action
        || matches!(
            (named, action),
            ("delete", "kill")
                | ("cordon", "drain")
                | ("refresh", "hardrefresh")
                | ("promote", "fullpromote")
        )
}

fn names_kind(rule_resource: &str, kind: &KindInfo) -> bool {
    let r = rule_resource.to_lowercase();
    r == kind.plural
        || r == kind.kind.to_lowercase()
        || r == kind.singular()
        || r == kind.qualified()
        || kind.short_names.contains(&r)
}

/// `*` any run of characters, `?` one.
pub fn glob(pattern: &str, text: &str) -> bool {
    fn go(p: &[char], t: &[char]) -> bool {
        match (p.first(), t.first()) {
            (None, None) => true,
            (Some('*'), _) => go(&p[1..], t) || (!t.is_empty() && go(p, &t[1..])),
            (Some('?'), Some(_)) => go(&p[1..], &t[1..]),
            (Some(a), Some(b)) if a == b => go(&p[1..], &t[1..]),
            _ => false,
        }
    }
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    go(&p, &t)
}

/// Every matching rule applies; a deny wins over a typed confirmation.
/// `namespaces` are the objects' (`None` for cluster-wide ones); deleting a
/// namespace is matched by its own name too.
pub fn check(
    rules: &[Rule],
    action: &str,
    context: &str,
    kind: &KindInfo,
    namespaces: &[Option<String>],
) -> Verdict {
    let mut typed: Option<String> = None;
    for rule in rules {
        if !rule.actions.iter().any(|a| covers(&a.to_lowercase(), action)) {
            continue;
        }
        if !rule.contexts.is_empty() && !rule.contexts.iter().any(|g| glob(g, context)) {
            continue;
        }
        if !rule.resources.is_empty() && !rule.resources.iter().any(|r| names_kind(r, kind)) {
            continue;
        }
        let in_scope = |ns: &Option<String>| match ns {
            _ if rule.namespaces.is_empty() => true,
            None => rule.namespaces.iter().any(|g| g == "*"),
            Some(ns) => rule.namespaces.iter().any(|g| glob(g, ns)),
        };
        if !namespaces.iter().any(in_scope) {
            continue;
        }
        let reason = rule.reason.clone().unwrap_or_else(|| format!("{action} is guarded here"));
        if rule.deny {
            return Verdict::Deny(reason);
        }
        if rule.type_name && typed.is_none() {
            typed = Some(reason);
        }
    }
    typed.map_or(Verdict::Allow, Verdict::TypeName)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kind(plural: &str, kind: &str, group: &str, short: &[&str], namespaced: bool) -> KindInfo {
        KindInfo {
            group: group.into(),
            version: "v1".into(),
            kind: kind.into(),
            plural: plural.into(),
            short_names: short.iter().map(|s| s.to_string()).collect(),
            namespaced,
            verbs: vec![],
            subresources: vec![],
        }
    }

    fn rule(actions: &[&str], deny: bool) -> Rule {
        Rule {
            contexts: vec!["*prod*".into()],
            resources: vec!["deploy".into()],
            actions: actions.iter().map(|a| a.to_string()).collect(),
            deny,
            type_name: !deny,
            reason: Some("careful".into()),
            ..Rule::default()
        }
    }

    #[test]
    fn rules_match_context_kind_and_action_and_deny_wins() {
        let deploy = kind("deployments", "Deployment", "apps", &["deploy"], true);
        let shop = [Some("shop".to_string())];
        let rules = [rule(&["scale"], false), rule(&["delete"], true)];
        assert_eq!(
            check(&rules, "scale", "eu-prod", &deploy, &shop),
            Verdict::TypeName("careful".into())
        );
        assert_eq!(
            check(&rules, "kill", "eu-prod", &deploy, &shop),
            Verdict::Deny("careful".into()),
            "delete covers kill"
        );
        assert_eq!(check(&rules, "scale", "dev", &deploy, &shop), Verdict::Allow);
        let pods = kind("pods", "Pod", "", &["po"], true);
        assert_eq!(check(&rules, "delete", "eu-prod", &pods, &shop), Verdict::Allow);
        let both = [rule(&["scale"], false), rule(&["scale"], true)];
        assert_eq!(
            check(&both, "scale", "eu-prod", &deploy, &shop),
            Verdict::Deny("careful".into())
        );
    }

    #[test]
    fn namespaces_and_cluster_wide_objects() {
        let nodes = kind("nodes", "Node", "", &["no"], false);
        let mut r = Rule {
            actions: vec!["cordon".into()],
            deny: true,
            namespaces: vec!["shop".into()],
            ..Rule::default()
        };
        assert_eq!(
            check(&[r.clone()], "drain", "x", &nodes, &[None]),
            Verdict::Allow,
            "only * covers cluster-wide"
        );
        r.namespaces = vec!["*".into()];
        assert!(
            matches!(check(&[r], "drain", "x", &nodes, &[None]), Verdict::Deny(_)),
            "cordon covers drain"
        );
    }
}
