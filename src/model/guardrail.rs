//! Whether the config's guardrails let a write action go ahead.

use crate::config::{GuardAction, GuardRule, Guardrail, glob};

/// What the guardrails say about one action on one object.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Blocked, with the rule's reason.
    Deny(String),
    /// Allowed once the object's name is typed.
    TypeName,
}

/// Every rule that matches applies, and a deny beats a type-name. A
/// cluster-scoped object (`namespace` is `None`) is only matched by a rule
/// for any namespace: no `namespaces`, or `"*"` among them. `resource` is
/// every name of the object's kind (plural, singular, kind, short names): a
/// rule's `resources` match any of them, ignoring case, so `deploy` and
/// `Deployment` mean deployments. A rule for delete covers kill too (a
/// delete with a grace period of 0), and one for cordon covers drain (which
/// cordons first).
pub fn evaluate(
    rules: &[Guardrail],
    context: &str,
    namespace: Option<&str>,
    resource: &[&str],
    action: GuardAction,
) -> Verdict {
    let any = |globs: &[String], text: &str| globs.is_empty() || globs.iter().any(|g| glob(g, text));
    let names: Vec<String> = resource.iter().map(|n| n.to_lowercase()).collect();
    let any_name =
        |globs: &[String]| globs.is_empty() || globs.iter().any(|g| names.iter().any(|n| glob(&g.to_lowercase(), n)));
    let mut verdict = Verdict::Allow;
    for r in rules {
        let in_namespace = match namespace {
            Some(ns) => any(&r.namespaces, ns),
            None => r.namespaces.is_empty() || r.namespaces.iter().any(|g| g == "*"),
        };
        if !(any(&r.contexts, context)
            && in_namespace
            && any_name(&r.resources)
            && (r.actions.is_empty()
                || r.actions.contains(&action)
                || (action == GuardAction::Kill && r.actions.contains(&GuardAction::Delete))
                || (action == GuardAction::Drain && r.actions.contains(&GuardAction::Cordon))))
        {
            continue;
        }
        match r.rule {
            GuardRule::Deny => return Verdict::Deny(r.reason.clone().unwrap_or_else(|| "no reason given".into())),
            GuardRule::TypeName => verdict = Verdict::TypeName,
        }
    }
    verdict
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(rule: GuardRule) -> Guardrail {
        Guardrail {
            contexts: Vec::new(),
            namespaces: Vec::new(),
            resources: Vec::new(),
            actions: Vec::new(),
            rule,
            reason: Some("never delete in prod".into()),
        }
    }

    fn strings(globs: &[&str]) -> Vec<String> {
        globs.iter().map(|s| s.to_string()).collect()
    }

    fn deny() -> Verdict {
        Verdict::Deny("never delete in prod".into())
    }

    fn eval(rules: &[Guardrail], ctx: &str, ns: Option<&str>, res: &str, action: GuardAction) -> Verdict {
        evaluate(rules, ctx, ns, &[res], action)
    }

    /// Every name the built-in registry has for `plural`.
    fn names_of(plural: &str) -> Vec<String> {
        let registry = crate::model::registry::Registry::builtin();
        let kind = registry.kinds().iter().find(|k| k.plural == plural).unwrap();
        kind.names()
    }

    #[test]
    fn no_rules_allow_everything() {
        assert_eq!(eval(&[], "prod", Some("shop"), "pods", GuardAction::Delete), Verdict::Allow);
    }

    #[test]
    fn empty_lists_match_anything() {
        let rules = [rule(GuardRule::Deny)];
        assert_eq!(eval(&rules, "dev", Some("shop"), "pods", GuardAction::Edit), deny());
        assert_eq!(eval(&rules, "dev", None, "nodes", GuardAction::Drain), deny());
    }

    #[test]
    fn denies_by_context() {
        let rules = [Guardrail { contexts: strings(&["*prod*"]), ..rule(GuardRule::Deny) }];
        assert_eq!(eval(&rules, "eu-prod-1", Some("shop"), "pods", GuardAction::Delete), deny());
        assert_eq!(eval(&rules, "kind-dev", Some("shop"), "pods", GuardAction::Delete), Verdict::Allow);
    }

    #[test]
    fn denies_by_namespace() {
        let rules = [Guardrail { namespaces: strings(&["kube-*", "payments"]), ..rule(GuardRule::Deny) }];
        assert_eq!(eval(&rules, "dev", Some("kube-system"), "pods", GuardAction::Delete), deny());
        assert_eq!(eval(&rules, "dev", Some("payments"), "pods", GuardAction::Delete), deny());
        assert_eq!(eval(&rules, "dev", Some("shop"), "pods", GuardAction::Delete), Verdict::Allow);
    }

    #[test]
    fn denies_by_resource() {
        let rules = [Guardrail { resources: strings(&["deployments", "stateful*"]), ..rule(GuardRule::Deny) }];
        assert_eq!(eval(&rules, "dev", Some("shop"), "deployments", GuardAction::Scale), deny());
        assert_eq!(eval(&rules, "dev", Some("shop"), "statefulsets", GuardAction::Scale), deny());
        assert_eq!(eval(&rules, "dev", Some("shop"), "replicasets", GuardAction::Scale), Verdict::Allow);
    }

    #[test]
    fn resources_match_any_name_of_the_kind_in_any_case() {
        let names = names_of("deployments");
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        for written in ["deploy", "dp", "deployments.apps", "Deployments", "deployment", "Deployment", "DEPLOY*"] {
            let rules = [Guardrail { resources: strings(&[written]), ..rule(GuardRule::Deny) }];
            assert_eq!(evaluate(&rules, "dev", Some("shop"), &names, GuardAction::Delete), deny(), "{written}");
        }
        let pods = [Guardrail { resources: strings(&["pods"]), ..rule(GuardRule::Deny) }];
        assert_eq!(evaluate(&pods, "dev", Some("shop"), &names, GuardAction::Delete), Verdict::Allow);
        // `sec` is only our own short name: secrets have none in the API.
        let names = names_of("secrets");
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let sec = [Guardrail { resources: strings(&["sec"]), ..rule(GuardRule::Deny) }];
        assert_eq!(evaluate(&sec, "dev", Some("shop"), &names, GuardAction::Delete), deny());
    }

    #[test]
    fn a_cordon_rule_covers_drain_but_not_the_other_way_round() {
        let cordon = [Guardrail { actions: vec![GuardAction::Cordon], ..rule(GuardRule::Deny) }];
        assert_eq!(eval(&cordon, "dev", None, "nodes", GuardAction::Drain), deny());
        let drain = [Guardrail { actions: vec![GuardAction::Drain], ..rule(GuardRule::Deny) }];
        assert_eq!(eval(&drain, "dev", None, "nodes", GuardAction::Cordon), Verdict::Allow);
    }

    #[test]
    fn denies_by_action() {
        let rules = [Guardrail { actions: vec![GuardAction::Delete, GuardAction::Kill], ..rule(GuardRule::Deny) }];
        assert_eq!(eval(&rules, "dev", Some("shop"), "pods", GuardAction::Kill), deny());
        assert_eq!(eval(&rules, "dev", Some("shop"), "pods", GuardAction::Shell), Verdict::Allow);
    }

    #[test]
    fn a_delete_rule_covers_kill_but_not_the_other_way_round() {
        let delete = [Guardrail { actions: vec![GuardAction::Delete], ..rule(GuardRule::Deny) }];
        assert_eq!(eval(&delete, "dev", Some("shop"), "pods", GuardAction::Kill), deny());
        let kill = [Guardrail { actions: vec![GuardAction::Kill], ..rule(GuardRule::Deny) }];
        assert_eq!(eval(&kill, "dev", Some("shop"), "pods", GuardAction::Kill), deny());
        assert_eq!(eval(&kill, "dev", Some("shop"), "pods", GuardAction::Delete), Verdict::Allow);
    }

    #[test]
    fn deny_beats_type_name_in_either_order() {
        let confirm = rule(GuardRule::TypeName);
        let no = Guardrail { actions: vec![GuardAction::Delete], ..rule(GuardRule::Deny) };
        for rules in [[confirm.clone(), no.clone()], [no, confirm]] {
            assert_eq!(eval(&rules, "dev", Some("shop"), "pods", GuardAction::Delete), deny());
            assert_eq!(eval(&rules, "dev", Some("shop"), "pods", GuardAction::Edit), Verdict::TypeName);
        }
    }

    #[test]
    fn rules_that_do_not_match_are_ignored() {
        let rules = [
            Guardrail { contexts: strings(&["prod"]), ..rule(GuardRule::Deny) },
            Guardrail { resources: strings(&["secrets"]), ..rule(GuardRule::TypeName) },
        ];
        assert_eq!(eval(&rules, "dev", Some("shop"), "pods", GuardAction::Delete), Verdict::Allow);
    }

    #[test]
    fn a_cluster_scoped_object_needs_a_rule_for_any_namespace() {
        let some = [Guardrail { namespaces: strings(&["kube-*"]), ..rule(GuardRule::Deny) }];
        assert_eq!(eval(&some, "dev", None, "nodes", GuardAction::Drain), Verdict::Allow);
        let any = [Guardrail { namespaces: strings(&["kube-*", "*"]), ..rule(GuardRule::Deny) }];
        assert_eq!(eval(&any, "dev", None, "nodes", GuardAction::Drain), deny());
    }

    #[test]
    fn a_rule_without_a_reason_says_so() {
        let rules = [Guardrail { reason: None, ..rule(GuardRule::Deny) }];
        assert_eq!(
            eval(&rules, "dev", Some("shop"), "pods", GuardAction::Delete),
            Verdict::Deny("no reason given".into())
        );
    }
}
