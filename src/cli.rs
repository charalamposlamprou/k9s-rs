use std::path::PathBuf;

use clap::Parser;

/// A fast, keyboard-driven terminal UI for Kubernetes.
#[derive(Debug, Parser)]
#[command(version, about, args_conflicts_with_subcommands = true)]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Sub>,

    /// Kubeconfig context to use (default: the current context)
    #[arg(long)]
    pub context: Option<String>,

    /// Namespace to start in (default: the context's namespace, or "default")
    #[arg(short, long)]
    pub namespace: Option<String>,

    /// Kubeconfig file (default: $KUBECONFIG, then ~/.kube/config)
    #[arg(long, value_name = "PATH")]
    pub kubeconfig: Option<PathBuf>,

    /// Disable every action that changes the cluster
    #[arg(long)]
    pub readonly: bool,

    /// Log file (default: $XDG_STATE_HOME/k9s-rs/k9s-rs.log)
    #[arg(long, value_name = "PATH")]
    pub log_file: Option<PathBuf>,

    /// Log filter, in tracing's env-filter syntax
    #[arg(long, env = "K9SRS_LOG", default_value = "info", value_name = "FILTER")]
    pub log_level: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::Subcommand)]
pub enum Sub {
    /// Pick a context, then connect
    Ctx,
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_is_well_formed() {
        Args::command().debug_assert();
    }

    #[test]
    fn parses_context_and_namespace() {
        let a = Args::try_parse_from(["k9s-rs", "--context", "kind-a", "-n", "shop", "--readonly"]).unwrap();
        assert_eq!(a.context.as_deref(), Some("kind-a"));
        assert_eq!(a.namespace.as_deref(), Some("shop"));
        assert!(a.readonly);
    }

    #[test]
    fn ctx_subcommand_asks_for_the_picker() {
        let a = Args::try_parse_from(["k9s-rs", "ctx"]).unwrap();
        assert_eq!(a.command, Some(Sub::Ctx));
        assert_eq!(Args::try_parse_from(["k9s-rs"]).unwrap().command, None);
    }
}
