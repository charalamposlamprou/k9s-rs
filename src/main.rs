use std::io::{self, IsTerminal};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser};

use k9s_rs::app::{App, StartView};
use k9s_rs::cli::{Args, Sub};
use k9s_rs::cluster::Cluster;
use k9s_rs::cluster::disconnected::Disconnected;
use k9s_rs::cluster::kube::{ConnectOpts, KubeCluster, Startup, load_contexts, startup};
use k9s_rs::{logging, tui};

fn main() -> Result<()> {
    let args = Args::parse();
    // Before logging and the kubeconfig: it needs neither.
    if let Some(Sub::Completion { shell }) = args.command {
        clap_complete::generate(shell, &mut Args::command(), "k9s-rs", &mut io::stdout());
        return Ok(());
    }
    let log = logging::init(args.log_file.as_deref(), &args.log_level)?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), log = %log.path.display(), "starting");

    // A broken config is fatal; the TUI isn't up yet, so stderr is safe.
    // Task 2 applies it; for now it is only validated.
    let _config = match k9s_rs::config::load(args.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("k9s-rs: config {}: {e}", k9s_rs::config::config_path(args.config.as_deref()).display());
            std::process::exit(1);
        }
    };

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let opts =
        ConnectOpts { kubeconfig: args.kubeconfig.clone(), context: args.context.clone(), readonly: args.readonly };
    let contexts = load_contexts(&opts).context("loading kubeconfig")?;
    let force_picker = args.command == Some(Sub::Ctx);
    let start = startup(&contexts, args.context.as_deref(), force_picker)?;
    // After the kubeconfig, so its problems are reported even without one.
    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        bail!("k9s-rs needs an interactive terminal");
    }

    let (kubeconfig, readonly) = (args.kubeconfig.clone(), args.readonly);
    let connector: tui::Connector = Arc::new(move |context| {
        let opts = ConnectOpts { kubeconfig: kubeconfig.clone(), context: Some(context), readonly };
        Box::pin(async move { Ok(Arc::new(KubeCluster::connect(opts).await?) as Arc<dyn Cluster>) })
    });
    let start_view = StartView {
        resource: args.resource.clone(),
        namespace: args.namespace.clone(),
        all_namespaces: args.all_namespaces,
    };
    let (cluster, app): (Arc<dyn Cluster>, App) = match start {
        Startup::Connect(name) => {
            let cluster =
                rt.block_on(KubeCluster::connect(ConnectOpts { context: Some(name), ..opts })).context("connecting")?;
            let namespace = args.namespace.clone().unwrap_or_else(|| cluster.info().namespace.clone());
            let mut app = App::new(cluster.info().clone(), namespace, args.readonly);
            app.contexts = cluster.contexts();
            app.start_view = start_view;
            (Arc::new(cluster), app)
        }
        Startup::Pick { reason } => {
            let mut app = App::picker(contexts.all.clone(), args.readonly, reason);
            app.start_view = start_view;
            (Arc::new(Disconnected::new(contexts.all)), app)
        }
    };
    let res = tui::run(&rt, cluster, connector, app);
    // Don't wait on a hung API request on the way out.
    rt.shutdown_timeout(Duration::from_millis(200));
    tracing::info!("exiting");
    res
}
