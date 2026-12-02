use std::io::{self, IsTerminal};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::Parser;

use k9s_rs::app::App;
use k9s_rs::cli::Args;
use k9s_rs::cluster::Cluster;
use k9s_rs::cluster::kube::{ConnectOpts, KubeCluster};
use k9s_rs::{logging, tui};

fn main() -> Result<()> {
    let args = Args::parse();
    let log = logging::init(args.log_file.as_deref(), &args.log_level)?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), log = %log.path.display(), "starting");

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let opts =
        ConnectOpts { kubeconfig: args.kubeconfig.clone(), context: args.context.clone(), readonly: args.readonly };
    let cluster = rt.block_on(KubeCluster::connect(opts)).context("loading kubeconfig")?;
    // After the kubeconfig, so its problems are reported even without one.
    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        bail!("k9s-rs needs an interactive terminal");
    }
    let namespace = args.namespace.clone().unwrap_or_else(|| cluster.info().namespace.clone());
    let mut app = App::new(cluster.info().clone(), namespace, args.readonly);
    app.contexts = cluster.contexts();

    let (kubeconfig, readonly) = (args.kubeconfig.clone(), args.readonly);
    let connector: tui::Connector = Arc::new(move |context| {
        let opts = ConnectOpts { kubeconfig: kubeconfig.clone(), context: Some(context), readonly };
        Box::pin(async move { Ok(Arc::new(KubeCluster::connect(opts).await?) as Arc<dyn Cluster>) })
    });
    let res = tui::run(&rt, Arc::new(cluster), connector, app);
    // Don't wait on a hung API request on the way out.
    rt.shutdown_timeout(Duration::from_millis(200));
    tracing::info!("exiting");
    res
}
