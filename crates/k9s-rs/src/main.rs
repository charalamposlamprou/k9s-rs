mod cli;
mod config;
mod keymap;
mod logging;
mod term;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use app::{App, Startup};
use clap::Parser;
use cluster::Cluster;
use cluster::k8s::{self, KubeCluster};
use runtime::{Connect, Runner};

use cli::Cli;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let _guard = logging::default_path().and_then(|path| logging::init(&path).ok());
    logging::log_panics();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");

    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("k9s-rs: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(run(cli));
    // Do not wait on watches or the input thread.
    runtime.shutdown_timeout(Duration::from_millis(200));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e:#}");
            eprintln!("k9s-rs: {e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn run(cli: Cli) -> Result<()> {
    let config = match config::default_path() {
        Some(path) => config::load(&path)?,
        None => config::Config::default(),
    };
    let theme = config.theme()?;
    let cluster = KubeCluster::connect(cli.context.as_deref()).await?;
    let (contexts, _) = k8s::contexts().unwrap_or_default();
    let context = cluster.context().to_string();
    let startup = Startup {
        contexts,
        namespace: config.namespace(&cli, &context, cluster.default_namespace()),
        context,
        readonly: cli.readonly || config.readonly,
        readonly_contexts: config.readonly_contexts(),
        aliases: config.aliases.clone().into_iter().collect(),
        view: config.view.clone().unwrap_or_else(|| "pods".into()),
        favourites: config.favourites.clone(),
    };
    let connect: Connect = Arc::new(|context| {
        Box::pin(async move {
            let cluster = KubeCluster::connect(Some(&context)).await?;
            Ok(Arc::new(cluster) as Arc<dyn Cluster>)
        })
    });
    let (events_tx, events) = tokio::sync::mpsc::unbounded_channel();
    let runner = Runner::new(Arc::new(cluster), connect, events_tx.clone());
    let (app, first) = App::new(startup);

    let mut terminal = ratatui::init();
    let result = term::run(&mut terminal, app, runner, first, events_tx, events, theme).await;
    ratatui::restore();
    result
}
