use clap::Parser;

/// A fast, keyboard-driven terminal UI for Kubernetes.
#[derive(Debug, Parser)]
#[command(name = "k9s-rs", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,

    /// The view to open first: any resource name, short name or alias, e.g.
    /// `deploy` (default: the config's `view`, else pods).
    #[arg(value_name = "RESOURCE")]
    pub resource: Option<String>,

    /// Kubeconfig context to use instead of the current one.
    #[arg(long, global = true)]
    pub context: Option<String>,

    /// Namespace to start in.
    #[arg(short = 'n', long, global = true, conflicts_with = "all_namespaces")]
    pub namespace: Option<String>,

    /// Start in all namespaces.
    #[arg(short = 'A', long, global = true)]
    pub all_namespaces: bool,

    /// Disable everything that changes the cluster.
    #[arg(long, global = true)]
    pub readonly: bool,

    /// Run against a built-in demo cluster instead of the kubeconfig: for
    /// screenshots and the terminal tests.
    #[arg(long, hide = true)]
    pub demo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, clap::Subcommand)]
pub enum Command {
    /// Pick a context first, then connect.
    Ctx,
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
    fn ctx_starts_on_the_picker_and_takes_the_flags() {
        let cli = Cli::parse_from(["k9s-rs", "ctx", "--readonly"]);
        assert_eq!(cli.command, Some(Command::Ctx));
        assert!(cli.readonly);
    }

    #[test]
    fn a_resource_opens_first() {
        let cli = Cli::parse_from(["k9s-rs", "deploy", "-A"]);
        assert_eq!((cli.resource.as_deref(), cli.all_namespaces), (Some("deploy"), true));
        assert_eq!(cli.command, None);
        assert_eq!(Cli::parse_from(["k9s-rs", "ctx"]).resource, None, "ctx is the subcommand");
    }

    #[test]
    fn namespace_and_all_namespaces_conflict() {
        assert!(Cli::try_parse_from(["k9s-rs", "-A", "-n", "shop"]).is_err());
    }
}
