use std::path::PathBuf;

use clap::Parser;

/// A fast, keyboard-driven terminal UI for Kubernetes.
#[derive(Debug, Parser)]
#[command(version, about)]
pub struct Args {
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
}
