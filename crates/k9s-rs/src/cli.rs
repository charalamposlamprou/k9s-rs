use clap::Parser;

/// A fast, keyboard-driven terminal UI for Kubernetes.
#[derive(Debug, Parser)]
#[command(name = "k9s-rs", version, about)]
pub struct Cli {
    /// Kubeconfig context to use instead of the current one.
    #[arg(long)]
    pub context: Option<String>,

    /// Namespace to start in.
    #[arg(short = 'n', long, conflicts_with = "all_namespaces")]
    pub namespace: Option<String>,

    /// Start in all namespaces.
    #[arg(short = 'A', long)]
    pub all_namespaces: bool,

    /// Disable everything that changes the cluster.
    #[arg(long)]
    pub readonly: bool,

    /// Run against a built-in demo cluster instead of the kubeconfig: for
    /// screenshots and the terminal tests.
    #[arg(long, hide = true)]
    pub demo: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flags_parse() {
        let cli = Cli::parse_from(["k9s-rs", "--context", "kind-dev", "-n", "shop", "--readonly"]);
        assert_eq!(cli.context.as_deref(), Some("kind-dev"));
        assert_eq!(cli.namespace.as_deref(), Some("shop"));
        assert!(cli.readonly && !cli.all_namespaces);
        assert!(Cli::parse_from(["k9s-rs", "-A"]).all_namespaces);
    }

    #[test]
    fn namespace_and_all_namespaces_conflict() {
        assert!(Cli::try_parse_from(["k9s-rs", "-A", "-n", "shop"]).is_err());
    }
}
