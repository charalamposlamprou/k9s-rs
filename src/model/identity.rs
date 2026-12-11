//! How a context is shown: a short alias.

use crate::config::Settings;

/// A readable name for a long context name: the cluster name of an EKS
/// ARN or a GKE context, or a kind context without its prefix. Any other
/// name is returned unchanged.
pub fn short_name(name: &str) -> String {
    // arn:<partition>:eks:<region>:<account>:cluster/<name>
    let parts: Vec<&str> = name.splitn(6, ':').collect();
    if let [arn, partition, "eks", _region, _account, resource] = parts[..]
        && arn == "arn"
        && partition.starts_with("aws")
        && let Some(cluster) = resource.strip_prefix("cluster/")
        && !cluster.is_empty()
    {
        return cluster.to_string();
    }
    if let Some(rest) = name.strip_prefix("gke_") {
        let mut parts = rest.splitn(3, '_');
        if let (Some(_project), Some(_location), Some(cluster)) = (parts.next(), parts.next(), parts.next())
            && !cluster.is_empty()
        {
            return cluster.to_string();
        }
    }
    match name.get(..5) {
        Some(prefix) if prefix.eq_ignore_ascii_case("kind-") && name.len() > 5 => name[5..].to_string(),
        _ => name.to_string(),
    }
}

/// What the header's context pill and the `:ctx` picker call a context:
/// the configured alias, else its short name.
pub fn alias(context: &str, settings: &Settings) -> String {
    settings.alias.clone().unwrap_or_else(|| short_name(context))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_names() {
        assert_eq!(short_name("arn:aws:eks:eu-west-1:123456789012:cluster/payments-eu"), "payments-eu");
        assert_eq!(short_name("gke_my-proj_europe-west1_gke-main"), "gke-main");
        assert_eq!(short_name("kind-local-k8s-cluster"), "local-k8s-cluster");
        assert_eq!(short_name("arn:aws-cn:eks:cn-north-1:1:cluster/c1"), "c1");
        assert_eq!(short_name("arn:aws-us-gov:eks:us-gov-west-1:1:cluster/g1"), "g1");
        assert_eq!(short_name("Kind-x"), "x");
        assert_eq!(short_name("gke_p_l_my_cluster_2"), "my_cluster_2");
        assert_eq!(short_name("team-a"), "team-a");
        assert_eq!(short_name("kind-"), "kind-");
        assert_eq!(short_name("arn:aws:eks:eu-west-1:1:cluster/"), "arn:aws:eks:eu-west-1:1:cluster/");
    }

    #[test]
    fn alias_uses_config() {
        let ctx = "arn:aws:eks:eu-west-1:1:cluster/prod-eu";
        assert_eq!(alias(ctx, &Settings::default()), "prod-eu");
        let s = crate::config::parse("[[context]]\nmatch = \"arn:*\"\nalias = \"payments\"\n")
            .unwrap()
            .0
            .settings_for(ctx, false);
        assert_eq!(alias(ctx, &s), "payments");
    }
}
