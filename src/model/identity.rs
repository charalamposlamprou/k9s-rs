//! How a context is shown: a short alias, and a guess at its environment.

use crate::config::{BadgeColor, Settings};

/// The environment a context belongs to, which sets the pill's colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Env {
    Prod,
    Staging,
    Dev,
    Neutral,
    /// Chosen in the config with `badge_color`.
    Custom(BadgeColor),
}

/// What the header's context pill says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pill {
    pub tag: Option<String>,
    pub alias: String,
    pub env: Env,
}

/// A readable name for a long context name: the cluster name of an EKS
/// ARN or a GKE context, or a kind context without its prefix. Any other
/// name is returned unchanged.
pub fn short_name(name: &str) -> String {
    if let Some(rest) = name.strip_prefix("arn:aws:eks:") {
        let mut parts = rest.splitn(3, ':');
        if let (Some(_region), Some(_account), Some(resource)) = (parts.next(), parts.next(), parts.next())
            && let Some(cluster) = resource.strip_prefix("cluster/")
            && !cluster.is_empty()
        {
            return cluster.to_string();
        }
    }
    if let Some(rest) = name.strip_prefix("gke_") {
        let mut parts = rest.splitn(3, '_');
        if let (Some(_project), Some(_location), Some(cluster)) = (parts.next(), parts.next(), parts.next())
            && !cluster.is_empty()
        {
            return cluster.to_string();
        }
    }
    match name.strip_prefix("kind-") {
        Some(rest) if !rest.is_empty() => rest.to_string(),
        _ => name.to_string(),
    }
}

/// A guess at the environment from the whole words of a context name
/// (split on `-`, `_`, `.`, `/` and `:`, ignoring case). Prod beats
/// staging beats dev.
pub fn guess_env(name: &str) -> (Option<&'static str>, Env) {
    let lower = name.to_lowercase();
    let words: Vec<&str> = lower.split(['-', '_', '.', '/', ':']).collect();
    let has = |set: &[&str]| words.iter().any(|w| set.contains(w));
    if has(&["prod", "prd"]) {
        (Some("PROD"), Env::Prod)
    } else if has(&["stag", "stage", "staging", "stg"]) {
        (Some("STAGING"), Env::Staging)
    } else if has(&["dev", "local", "minikube"])
        || ["kind-", "k3d-", "docker-desktop"].iter().any(|p| lower.starts_with(p))
    {
        (None, Env::Dev)
    } else {
        (None, Env::Neutral)
    }
}

/// The pill for a context: the configured alias or the short name, and
/// the configured badge or else the guess. `badge = ""` turns the guess off.
pub fn pill(context: &str, settings: &Settings) -> Pill {
    let alias = settings.alias.clone().unwrap_or_else(|| short_name(context));
    let (tag, env) = match &settings.badge {
        Some((text, _)) if text.is_empty() => (None, Env::Neutral),
        Some((text, color)) => (Some(text.to_uppercase()), Env::Custom(*color)),
        None => {
            let (tag, env) = guess_env(context);
            (tag.map(str::to_string), env)
        }
    };
    Pill { tag, alias, env }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(toml: &str, ctx: &str) -> Settings {
        crate::config::parse(toml).unwrap().0.settings_for(ctx, false)
    }

    #[test]
    fn short_names() {
        assert_eq!(short_name("arn:aws:eks:eu-west-1:123456789012:cluster/payments-eu"), "payments-eu");
        assert_eq!(short_name("gke_my-proj_europe-west1_gke-main"), "gke-main");
        assert_eq!(short_name("kind-local-k8s-cluster"), "local-k8s-cluster");
        assert_eq!(short_name("team-a"), "team-a");
        assert_eq!(short_name("kind-"), "kind-");
        assert_eq!(short_name("arn:aws:eks:eu-west-1:1:cluster/"), "arn:aws:eks:eu-west-1:1:cluster/");
    }

    #[test]
    fn environment_guess() {
        let prod = (Some("PROD"), Env::Prod);
        assert_eq!(guess_env("prod-eu"), prod);
        assert_eq!(guess_env("eu-prd-1"), prod);
        assert_eq!(guess_env("product-catalog-dev"), (None, Env::Dev));
        assert_eq!(guess_env("stg"), (Some("STAGING"), Env::Staging));
        assert_eq!(guess_env("kind-x"), (None, Env::Dev));
        assert_eq!(guess_env("docker-desktop"), (None, Env::Dev));
        assert_eq!(guess_env("team-a"), (None, Env::Neutral));
        assert_eq!(guess_env("prod-dev-mix"), prod);
        assert_eq!(guess_env("a-staging-dev"), (Some("STAGING"), Env::Staging));
        assert_eq!(guess_env("arn:aws:eks:eu-west-1:1:cluster/PROD_x"), prod);
    }

    #[test]
    fn pill_uses_config() {
        let ctx = "arn:aws:eks:eu-west-1:1:cluster/prod-eu";
        let plain = pill(ctx, &Settings::default());
        assert_eq!(plain, Pill { tag: Some("PROD".into()), alias: "prod-eu".into(), env: Env::Prod });

        let s = settings("[[context]]\nmatch = \"arn:*\"\nalias = \"payments\"\n", ctx);
        assert_eq!(pill(ctx, &s).alias, "payments");

        let s = settings("[[context]]\nmatch = \"*\"\nbadge = \"qa\"\nbadge_color = \"blue\"\n", ctx);
        let p = pill(ctx, &s);
        assert_eq!((p.tag.as_deref(), p.env), (Some("QA"), Env::Custom(BadgeColor::Blue)));

        let s = settings("[[context]]\nmatch = \"*\"\nbadge = \"\"\n", ctx);
        let p = pill(ctx, &s);
        assert_eq!((p.tag, p.env), (None, Env::Neutral));
    }
}
