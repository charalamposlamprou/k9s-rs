use std::path::PathBuf;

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

    /// Kubeconfig file (default: $KUBECONFIG, then ~/.kube/config).
    #[arg(long, value_name = "PATH", global = true)]
    pub kubeconfig: Option<PathBuf>,

    /// Config file (default: $XDG_CONFIG_HOME/k9s-rs/config.toml, else
    /// ~/.config/k9s-rs/config.toml).
    #[arg(long, value_name = "PATH", global = true)]
    pub config: Option<PathBuf>,

    /// Log file (default: $XDG_STATE_HOME/k9s-rs/k9s-rs.log, else
    /// ~/.local/state/k9s-rs/k9s-rs.log).
    #[arg(long, value_name = "PATH", global = true)]
    pub log_file: Option<PathBuf>,

    /// Log filter, in tracing's env-filter syntax (default: info).
    #[arg(long, env = "K9SRS_LOG", value_name = "FILTER", global = true)]
    pub log_level: Option<String>,

    /// Run against a built-in demo cluster instead of the kubeconfig: for
    /// screenshots and the terminal tests.
    #[arg(long, hide = true)]
    pub demo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, clap::Subcommand)]
pub enum Command {
    /// Pick a context first, then connect.
    Ctx,
    /// Print what is wrong with an object (the `X` report) and exit: 0
    /// nothing found, 1 findings, 2 an error. Always read-only.
    Explain {
        /// `kind/name` with any resource name or short name (`deploy/web`,
        /// `no/worker-1`); a bare name is a pod.
        #[arg(required_unless_present = "all")]
        target: Option<String>,
        /// Every pod of the namespace, one report each.
        #[arg(long, conflicts_with = "target")]
        all: bool,
        /// Colour the report: on a terminal (auto, unless NO_COLOR is set),
        /// always or never.
        #[arg(long, value_enum, default_value_t = ColorWhen::Auto)]
        color: ColorWhen,
    },
    /// Print a shell completion script.
    Completion {
        #[arg(value_enum)]
        shell: clap_complete::Shell,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum ColorWhen {
    Auto,
    Always,
    Never,
}

/// Writes the completion script for `k9s-rs` in `shell` to `out`.
pub fn completion(shell: clap_complete::Shell, out: &mut impl std::io::Write) {
    use clap::CommandFactory;
    clap_complete::generate(shell, &mut Cli::command(), "k9s-rs", out);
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
    fn file_and_log_flags() {
        let cli = Cli::parse_from([
            "k9s-rs",
            "--kubeconfig",
            "/tmp/kc",
            "--config",
            "/tmp/c.toml",
            "--log-file",
            "/tmp/l.log",
            "--log-level",
            "debug",
        ]);
        assert_eq!(cli.kubeconfig.as_deref(), Some(std::path::Path::new("/tmp/kc")));
        assert_eq!(cli.config.as_deref(), Some(std::path::Path::new("/tmp/c.toml")));
        assert_eq!(cli.log_file.as_deref(), Some(std::path::Path::new("/tmp/l.log")));
        assert_eq!(cli.log_level.as_deref(), Some("debug"));
    }

    #[test]
    fn completion_scripts_name_k9s_rs() {
        let mut zsh = Vec::new();
        completion(clap_complete::Shell::Zsh, &mut zsh);
        let zsh = String::from_utf8(zsh).unwrap();
        assert!(zsh.contains("#compdef k9s-rs") && zsh.contains("--kubeconfig"), "{}", &zsh[..200]);
        let mut fish = Vec::new();
        completion(clap_complete::Shell::Fish, &mut fish);
        assert!(String::from_utf8(fish).unwrap().contains("complete -c k9s-rs"));
        let cli = Cli::parse_from(["k9s-rs", "completion", "bash"]);
        assert_eq!(cli.command, Some(Command::Completion { shell: clap_complete::Shell::Bash }));
    }

    #[test]
    fn cli_is_well_formed() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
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
