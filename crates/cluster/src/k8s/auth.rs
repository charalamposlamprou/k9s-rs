//! Credential plugins (`aws eks get-token`, kubelogin, gke-gcloud-auth-plugin)
//! never get the terminal: they run as if the kubeconfig said
//! `interactiveMode: Never`, their output captured. When one fails, this
//! says what to run. k9s-rs never logs in.

/// The plugin a context's user runs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plugin {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// What an AWS plugin prints when credentials are expired or missing.
const AWS_CREDENTIAL_TEXTS: [&str; 8] = [
    "error retrieving credentials",
    "Unable to locate credentials",
    "ExpiredToken",
    "Token has expired",
    "SSO session",
    "Error loading SSO Token",
    "The security token included in the request is expired",
    "Could not load credentials",
];

/// The error line to show for a failed plugin run: what to run for an
/// expired AWS SSO login, else the plugin's first line.
pub fn hint(
    plugin: &Plugin,
    output: &str,
    aws_config: Option<&str>,
    process_env: &dyn Fn(&str) -> Option<String>,
) -> String {
    let first = output.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("").to_string();
    let program = plugin.command.rsplit('/').next().unwrap_or(&plugin.command);
    if program != "aws" {
        return if first.is_empty() {
            "credentials: the plugin failed".into()
        } else {
            format!("credentials: {first}")
        };
    }
    let credential = first.is_empty() || AWS_CREDENTIAL_TEXTS.iter().any(|t| output.contains(t));
    if !credential {
        return format!("credentials: {first}");
    }
    let profile = profile(plugin, process_env);
    if aws_config.is_some_and(|c| is_sso(c, profile.as_deref())) {
        return match profile {
            Some(p) => {
                format!("AWS credentials expired or missing: run aws sso login --profile {p}")
            }
            None => "AWS credentials expired or missing: run aws sso login".into(),
        };
    }
    if first.is_empty() {
        "AWS credentials expired or missing".into()
    } else {
        format!("AWS credentials expired or missing: {first}")
    }
}

/// The plugin's `--profile`, else `AWS_PROFILE` (then `AWS_DEFAULT_PROFILE`)
/// in its env, else in ours; `None` is the default profile.
fn profile(plugin: &Plugin, process_env: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(i) = plugin.args.iter().position(|a| a == "--profile") {
        return plugin.args.get(i + 1).cloned();
    }
    if let Some(p) = plugin.args.iter().find_map(|a| a.strip_prefix("--profile=")) {
        return Some(p.to_string());
    }
    for key in ["AWS_PROFILE", "AWS_DEFAULT_PROFILE"] {
        if let Some((_, v)) = plugin.env.iter().find(|(k, _)| k == key) {
            return Some(v.clone()).filter(|v| v != "default");
        }
    }
    ["AWS_PROFILE", "AWS_DEFAULT_PROFILE"]
        .iter()
        .find_map(|k| process_env(k))
        .filter(|v| v != "default")
}

/// Whether the profile's section of `~/.aws/config` signs in through SSO.
fn is_sso(config: &str, profile: Option<&str>) -> bool {
    let wanted = match profile {
        Some(p) => format!("[profile {p}]"),
        None => "[default]".to_string(),
    };
    let mut inside = false;
    for line in config.lines().map(str::trim) {
        if line.starts_with('[') {
            inside = line == wanted;
            continue;
        }
        if inside {
            let key = line.split('=').next().unwrap_or("").trim();
            if key == "sso_start_url" || key == "sso_session" {
                return true;
            }
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "[default]\nregion = eu-west-1\n\n[profile work]\nsso_session = corp\nregion = eu-west-1\n\n[profile keys]\nregion = us-east-1\n";

    fn aws(args: &[&str]) -> Plugin {
        Plugin {
            command: "/usr/local/bin/aws".into(),
            args: args.iter().map(|a| a.to_string()).collect(),
            env: vec![],
        }
    }

    #[test]
    fn an_expired_sso_login_says_what_to_run() {
        let p = aws(&["eks", "get-token", "--cluster-name", "pay", "--profile", "work"]);
        let out = "\nError when retrieving token from sso: Token has expired and refresh failed\n";
        assert_eq!(
            hint(&p, out, Some(CONFIG), &|_| None),
            "AWS credentials expired or missing: run aws sso login --profile work"
        );
        let from_env = Plugin {
            env: vec![("AWS_PROFILE".into(), "work".into())],
            ..aws(&["eks", "get-token"])
        };
        assert_eq!(
            hint(&from_env, "", Some(CONFIG), &|_| None),
            "AWS credentials expired or missing: run aws sso login --profile work"
        );
        let ours = aws(&["eks", "get-token"]);
        assert_eq!(
            hint(&ours, "ExpiredToken", Some(CONFIG), &|k| (k == "AWS_PROFILE")
                .then(|| "work".into())),
            "AWS credentials expired or missing: run aws sso login --profile work"
        );
    }

    #[test]
    fn other_failures_quote_the_plugin() {
        let keys = aws(&["--profile", "keys"]);
        assert_eq!(
            hint(
                &keys,
                "Unable to locate credentials. You can configure credentials by running \"aws configure\".",
                Some(CONFIG),
                &|_| None
            ),
            "AWS credentials expired or missing: Unable to locate credentials. You can configure credentials by running \"aws configure\"."
        );
        assert_eq!(
            hint(&keys, "Could not connect to the endpoint URL", Some(CONFIG), &|_| None),
            "credentials: Could not connect to the endpoint URL"
        );
        let kubelogin = Plugin { command: "kubelogin".into(), ..Plugin::default() };
        assert_eq!(
            hint(&kubelogin, "error: token expired\nmore", None, &|_| None),
            "credentials: error: token expired"
        );
    }
}
