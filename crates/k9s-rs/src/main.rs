mod cache;
mod cli;
mod clipboard;
mod config;
mod explain;
mod keymap;
mod logging;
mod reload;
mod state;
mod term;
mod update;

use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use app::{App, Startup};
use clap::Parser;
use cluster::Cluster;
use cluster::k8s::{self, KubeCluster};
use runtime::{Connect, Runner};

use cli::{Cli, Command};

fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Some(Command::Completion { shell }) = cli.command {
        let mut out = std::io::stdout();
        cli::completion(shell, &mut out);
        return ExitCode::SUCCESS;
    }
    let log_file = cli.log_file.clone().or_else(logging::default_path);
    let _guard = log_file.and_then(|path| logging::init(&path, cli.log_level.as_deref()).ok());
    logging::log_panics();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");

    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            report(&e.to_string());
            return ExitCode::FAILURE;
        }
    };
    if let Some(Command::Explain { target, all, color }) = cli.command.clone() {
        let code = runtime.block_on(explain::run(&cli, target.as_deref(), all, color));
        runtime.shutdown_timeout(Duration::from_millis(200));
        return ExitCode::from(code);
    }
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

/// What to do about a failed credential plugin, when that is what failed.
fn credentials(e: &anyhow::Error) -> Option<String> {
    e.chain()
        .map(|c| c.to_string())
        .find(|m| m.starts_with("AWS credentials") || m.starts_with("credentials:"))
}

/// An error on stderr; never panics, even with stderr gone.
pub(crate) fn report(message: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "k9s-rs: {message}");
}

async fn run(cli: Cli) -> Result<()> {
    let config_path = cli.config.clone().or_else(config::default_path);
    let config_text = config_path.as_deref().map_or(Ok(None), config::read);
    let (config, mut notice) = match &config_path {
        Some(path) => config::load(path, &config_text),
        None => (config::Config::default(), None),
    };
    if let Err(e) = config.theme() {
        notice = Some(format!("config: {e:#}"));
    }
    let themes = config.themes();
    if let Some(notice) = &notice {
        tracing::warn!("{notice}");
    }
    let picking = cli.command == Some(Command::Ctx);
    let mut pick: Option<String> = None;
    let mut retry: Option<String> = None;
    let (cluster, contexts, context, default_namespace, connect) = if cli.demo {
        if picking {
            pick = Some("pick a context".into());
        }
        demo()
    } else {
        let kubeconfig = cli.kubeconfig.clone();
        let connect: Connect = Arc::new(move |context| {
            let kubeconfig = kubeconfig.clone();
            Box::pin(async move {
                let cluster = KubeCluster::connect(Some(&context), kubeconfig.as_deref()).await?;
                Ok(Arc::new(cluster) as Arc<dyn Cluster>)
            })
        });
        let (contexts, current) = k8s::contexts(cli.kubeconfig.as_deref()).unwrap_or_else(|e| {
            pick = Some(format!("{e:#}"));
            (Vec::new(), None)
        });
        let wanted = cli.context.clone().or(current);
        let unknown = |name: &str| format!("context {name:?} is not in the kubeconfig: pick one");
        let connected = if picking {
            pick = Some(match &cli.context {
                Some(name) if !contexts.contains(name) => unknown(name),
                _ => "pick a context".into(),
            });
            None
        } else {
            match KubeCluster::connect(cli.context.as_deref(), cli.kubeconfig.as_deref()).await {
                Ok(cluster) => Some(cluster),
                // Credentials: stay on the context and try again until they
                // work (k9s-rs never logs in). Anything else: the picker.
                Err(e) if credentials(&e).is_some() => {
                    tracing::warn!("{e:#}");
                    retry = credentials(&e);
                    None
                }
                // No usable context: start on the picker rather than fail.
                Err(e) => {
                    tracing::warn!("{e:#}");
                    pick.get_or_insert_with(|| format!("{e:#}; pick a context"));
                    None
                }
            }
        };
        match connected {
            Some(cluster) => {
                let context = cluster.context().to_string();
                let namespace = cluster.default_namespace().to_string();
                (Arc::new(cluster) as Arc<dyn Cluster>, contexts, context, namespace, connect)
            }
            None => {
                let cluster = Arc::new(cluster::Disconnected) as Arc<dyn Cluster>;
                let context = wanted.unwrap_or_default();
                let namespace = k8s::context_namespace(cli.kubeconfig.as_deref(), &context)
                    .unwrap_or_else(|| "default".into());
                (cluster, contexts, context, namespace, connect)
            }
        }
    };
    let cached = (pick.is_none() && !cli.demo)
        .then(|| cache::dir().and_then(|d| cache::load(&cache::path(&d, &context))))
        .flatten();
    let state_path = state::default_path();
    let remembered = state_path.as_deref().map(state::load).unwrap_or_default();
    let version = env!("CARGO_PKG_VERSION");
    if let Some(path) = state_path.as_deref() {
        let upgraded = state::last_version(path).is_some_and(|last| {
            app::docs::version_tuple(&last) < app::docs::version_tuple(version)
        });
        if upgraded {
            let update = format!("updated to v{version} — :whatsnew shows what changed");
            notice = Some(match notice {
                Some(n) => format!("{n}; {update}"),
                None => update,
            });
        }
        if let Err(e) = state::remember_version(path, version) {
            tracing::warn!("saving the version: {e}");
        }
    }
    let mut favourites: Vec<String> =
        remembered.get(&context).map(|r| r.favourites.clone()).unwrap_or_default();
    favourites.extend(config.favourites.iter().cloned());
    let settings = config.settings(config_path.as_deref(), cli.readonly, &contexts);
    let reload = config_path
        .as_deref()
        .map(|path| reload::Reload::new(path, config_text, cli.readonly, contexts.clone()));
    let startup = Startup {
        contexts,
        namespace: config.namespace(&cli, &context, remembered.get(&context), &default_namespace),
        context,
        cli_readonly: cli.readonly,
        readonly: settings.readonly,
        readonly_contexts: settings.readonly_contexts,
        aliases: settings.aliases,
        view: cli.resource.clone().or(settings.view).unwrap_or_else(|| "pods".into()),
        favourites,
        remembered: remembered.clone(),
        context_namespaces: settings.context_namespaces,
        context_labels: settings.context_labels,
        context_skins: settings.context_skins,
        guardrails: settings.guardrails,
        skin: settings.skin,
        config: settings.info,
        changelog: include_str!("../../../CHANGELOG.md").into(),
        notice,
        pick_context: pick,
        retry_connect: retry,
        version: env!("CARGO_PKG_VERSION").into(),
    };
    let (events_tx, events) = tokio::sync::mpsc::unbounded_channel();
    // The last discovery goes first, so the first view opens at once.
    if let Some(kinds) = cached {
        let _ = events_tx.send(app::Event::Discovered(Ok(kinds)));
    }
    // A newer release, looked for once a day, in the background.
    let check = config.update_check.unwrap_or(true)
        && std::env::var_os("K9SRS_NO_UPDATE_CHECK").is_none()
        && std::io::IsTerminal::is_terminal(&std::io::stdout())
        && !cli.demo;
    if let (true, Some(path)) = (check, update::path()) {
        update::spawn(env!("CARGO_PKG_VERSION"), path, events_tx.clone());
    }
    let mut runner = Runner::new(cluster, connect, events_tx.clone());
    if !cli.demo {
        runner = runner.with_contexts(Arc::new(k8s::KubeFile(cli.kubeconfig.clone())));
    }
    let (app, first) = App::new(startup);

    let mut terminal = ratatui::try_init()?;
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        term::restore();
        default_hook(info);
    }));
    let state = (state_path, remembered);
    let look = (themes, reload);
    let result =
        term::run(&mut terminal, app, runner, first, (events_tx, events), look, state).await;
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
