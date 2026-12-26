mod cli;
mod clipboard;
mod config;
mod keymap;
mod logging;
mod state;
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
            report(&e.to_string());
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
            report(&format!("{e:#}"));
            ExitCode::FAILURE
        }
    }
}

/// An error on stderr; never panics, even with stderr gone.
fn report(message: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "k9s-rs: {message}");
}

async fn run(cli: Cli) -> Result<()> {
    let (config, mut notice) = match config::default_path() {
        Some(path) => config::load(&path),
        None => (config::Config::default(), None),
    };
    let theme = config.theme().unwrap_or_else(|e| {
        notice = Some(format!("config: {e:#}"));
        ui::Theme::default()
    });
    if let Some(notice) = &notice {
        tracing::warn!("{notice}");
    }
    let (cluster, contexts, context, default_namespace, connect) = if cli.demo {
        demo()
    } else {
        let cluster = KubeCluster::connect(cli.context.as_deref()).await?;
        let (contexts, _) = k8s::contexts().unwrap_or_default();
        let context = cluster.context().to_string();
        let namespace = cluster.default_namespace().to_string();
        let connect: Connect = Arc::new(|context| {
            Box::pin(async move {
                let cluster = KubeCluster::connect(Some(&context)).await?;
                Ok(Arc::new(cluster) as Arc<dyn Cluster>)
            })
        });
        (Arc::new(cluster) as Arc<dyn Cluster>, contexts, context, namespace, connect)
    };
    let state_path = state::default_path();
    let remembered = state_path.as_deref().map(state::load).unwrap_or_default();
    let mut favourites: Vec<String> =
        remembered.get(&context).map(|r| r.favourites.clone()).unwrap_or_default();
    favourites.extend(config.favourites.iter().cloned());
    let startup = Startup {
        contexts,
        namespace: config.namespace(&cli, &context, remembered.get(&context), &default_namespace),
        context,
        readonly: cli.readonly || config.readonly,
        readonly_contexts: config.readonly_contexts(),
        aliases: config.aliases.clone().into_iter().collect(),
        view: config.view.clone().unwrap_or_else(|| "pods".into()),
        favourites,
        remembered: remembered.clone(),
        context_namespaces: config.context_namespaces(),
        notice,
        version: env!("CARGO_PKG_VERSION").into(),
    };
    let (events_tx, events) = tokio::sync::mpsc::unbounded_channel();
    let runner = Runner::new(cluster, connect, events_tx.clone());
    let (app, first) = App::new(startup);

    let mut terminal = ratatui::try_init()?;
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        term::restore();
        default_hook(info);
    }));
    let state = (state_path, remembered);
    let result =
        term::run(&mut terminal, app, runner, first, (events_tx, events), theme, state).await;
    term::restore();
    // Dropping the terminal would show the cursor again and `eprintln!` when
    // that fails, which panics once the terminal is gone. restore() already
    // showed it.
    std::mem::forget(terminal);
    result
}

/// The built-in demo cluster, standing in for every context.
fn demo() -> (Arc<dyn Cluster>, Vec<String>, String, String, Connect) {
    let connect: Connect =
        Arc::new(|_| Box::pin(async { Ok(Arc::new(cluster::fake::demo()) as Arc<dyn Cluster>) }));
    let contexts = vec!["kind-dev".to_string(), "prod-eu".to_string()];
    (Arc::new(cluster::fake::demo()), contexts, "kind-dev".into(), "shop".into(), connect)
}
