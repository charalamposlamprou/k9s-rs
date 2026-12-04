use std::path::PathBuf;

use clap::Parser;

/// A fast, keyboard-driven terminal UI for Kubernetes.
#[derive(Debug, Parser)]
#[command(version, about)]
pub struct Args {
    #[command(subcommand)]
    pub command: Option<Sub>,

    /// The view to open, any resource name or alias, e.g. `deploy`
    #[arg(value_name = "RESOURCE")]
    pub resource: Option<String>,

    /// Kubeconfig context to use (default: the current context)
    #[arg(long, global = true)]
    pub context: Option<String>,

    /// Namespace to start in (default: the context's namespace, or "default")
    #[arg(short, long, global = true)]
    pub namespace: Option<String>,

    /// Start in all namespaces
    #[arg(short = 'A', long, global = true, conflicts_with = "namespace")]
    pub all_namespaces: bool,

    /// Kubeconfig file (default: $KUBECONFIG, then ~/.kube/config)
    #[arg(long, value_name = "PATH", global = true)]
    pub kubeconfig: Option<PathBuf>,

    /// Disable every action that changes the cluster
    #[arg(long, global = true)]
    pub readonly: bool,

    /// Config file (default: $XDG_CONFIG_HOME/k9s-rs/config.toml, else ~/.config/k9s-rs/config.toml)
    #[arg(long, value_name = "PATH", global = true)]
    pub config: Option<PathBuf>,

    /// Log file (default: $XDG_STATE_HOME/k9s-rs/k9s-rs.log)
    #[arg(long, value_name = "PATH", global = true)]
    pub log_file: Option<PathBuf>,

    /// Log filter, in tracing's env-filter syntax
    #[arg(long, env = "K9SRS_LOG", default_value = "info", value_name = "FILTER", global = true)]
    pub log_level: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::Subcommand)]
pub enum Sub {
    /// Pick a context, then connect
    Ctx,
    /// Print a shell completion script
    Completion {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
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
    fn parses_config_path() {
        let a = Args::try_parse_from(["k9s-rs", "--config", "/x/c.toml"]).unwrap();
        assert_eq!(a.config.as_deref(), Some(std::path::Path::new("/x/c.toml")));
        assert_eq!(Args::try_parse_from(["k9s-rs"]).unwrap().config, None);
    }

    #[test]
    fn ctx_subcommand_asks_for_the_picker() {
        let a = Args::try_parse_from(["k9s-rs", "ctx"]).unwrap();
        assert_eq!(a.command, Some(Sub::Ctx));
        assert_eq!(Args::try_parse_from(["k9s-rs"]).unwrap().command, None);
    }

    #[test]
    fn parses_resource_and_all_namespaces() {
        let a = Args::try_parse_from(["k9s-rs", "deploy", "-A"]).unwrap();
        assert_eq!((a.resource.as_deref(), a.all_namespaces, a.command), (Some("deploy"), true, None));
        let a = Args::try_parse_from(["k9s-rs", "--all-namespaces", "ct", "--readonly"]).unwrap();
        assert_eq!((a.resource.as_deref(), a.all_namespaces), (Some("ct"), true));
        let a = Args::try_parse_from(["k9s-rs"]).unwrap();
        assert_eq!((a.resource, a.all_namespaces), (None, false));
    }

    #[test]
    fn ctx_is_still_the_subcommand_not_a_resource() {
        let a = Args::try_parse_from(["k9s-rs", "ctx"]).unwrap();
        assert_eq!((a.command, a.resource), (Some(Sub::Ctx), None));
    }

    #[test]
    fn all_namespaces_conflicts_with_namespace() {
        assert!(Args::try_parse_from(["k9s-rs", "-A", "-n", "shop"]).is_err());
        assert!(Args::try_parse_from(["k9s-rs", "pods", "--namespace", "shop", "--all-namespaces"]).is_err());
    }

    #[test]
    fn completion_subcommand() {
        let a = Args::try_parse_from(["k9s-rs", "completion", "zsh"]).unwrap();
        assert_eq!(a.command, Some(Sub::Completion { shell: clap_complete::Shell::Zsh }));
        assert!(Args::try_parse_from(["k9s-rs", "completion", "nope"]).is_err());
    }

    #[test]
    fn global_flags_work_on_either_side_of_ctx() {
        for argv in [
            ["k9s-rs", "ctx", "--kubeconfig", "/x", "--readonly"],
            ["k9s-rs", "--readonly", "--kubeconfig", "/x", "ctx"],
        ] {
            let a = Args::try_parse_from(argv).unwrap();
            assert_eq!(a.command, Some(Sub::Ctx));
            assert!(a.readonly);
            assert_eq!(a.kubeconfig.as_deref(), Some(std::path::Path::new("/x")));
        }
    }

    #[test]
    fn context_is_accepted_with_ctx() {
        let a = Args::try_parse_from(["k9s-rs", "ctx", "--context", "kind-a", "-n", "shop"]).unwrap();
        assert_eq!(
            (a.command, a.context.as_deref(), a.namespace.as_deref()),
            (Some(Sub::Ctx), Some("kind-a"), Some("shop"))
        );
    }
}
