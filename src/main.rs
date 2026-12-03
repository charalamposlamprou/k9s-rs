use std::io::{self, IsTerminal};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Parser;

use k9s_rs::app::App;
use k9s_rs::cli::{Args, Sub};
use k9s_rs::cluster::Cluster;
use k9s_rs::cluster::disconnected::Disconnected;
use k9s_rs::cluster::kube::{ConnectOpts, KubeCluster, Startup, load_contexts, startup};
use k9s_rs::{logging, tui};

fn main() -> Result<()> {
    let args = Args::parse();
    let log = logging::init(args.log_file.as_deref(), &args.log_level)?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), log = %log.path.display(), "starting");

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
    let (cluster, app): (Arc<dyn Cluster>, App) = match start {
        Startup::Connect(name) => {
            let cluster =
                rt.block_on(KubeCluster::connect(ConnectOpts { context: Some(name), ..opts })).context("connecting")?;
            let namespace = args.namespace.clone().unwrap_or_else(|| cluster.info().namespace.clone());
            let mut app = App::new(cluster.info().clone(), namespace, args.readonly);
            app.contexts = cluster.contexts();
            (Arc::new(cluster), app)
        }
        Startup::Pick { reason } => {
            let app = App::picker(contexts.all.clone(), args.readonly, reason);
            (Arc::new(Disconnected::new(contexts.all)), app)
        }
    };
    let res = tui::run(&rt, cluster, connector, app);
    // Don't wait on a hung API request on the way out.
    rt.shutdown_timeout(Duration::from_millis(200));
    tracing::info!("exiting");
    res
}
