use std::io::{self, IsTerminal};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{CommandFactory, Parser};

use k9s_rs::app::{App, ServerVersion, StartView, alias_warnings};
use k9s_rs::cli::{Args, ExplainArgs, Sub};
use k9s_rs::cluster::Cluster;
use k9s_rs::cluster::disconnected::Disconnected;
use k9s_rs::cluster::kube::{ConnectOpts, KubeCluster, Startup, connect_opts, load_contexts, startup};
use k9s_rs::config::{Settings, SharedConfig};
use k9s_rs::explain_cli::{self, Request, use_colour};
use k9s_rs::ui::theme::{self, Palette};
use k9s_rs::{config, logging, state, tui, update};

/// Where startup stands once the terminal has answered.
enum Begin {
    Connected(Box<KubeCluster>, Settings),
    /// The picker, with why, if it wasn't asked for.
    Pick(Option<String>),
}

fn main() -> Result<()> {
    let args = Args::parse();
    // Before logging and the kubeconfig: it needs neither.
    if let Some(Sub::Completion { shell }) = args.command {
        clap_complete::generate(shell, &mut Args::command(), "k9s-rs", &mut io::stdout());
        return Ok(());
    }
    // Never the TUI: its own exit status (0, 1, 2).
    if let Some(Sub::Explain(explain)) = &args.command {
        let code = explain_command(&args, explain).unwrap_or_else(|e| {
            eprintln!("k9s-rs: {e:#}");
            2
        });
        std::process::exit(code);
    }
    let log = logging::init(args.log_file.as_deref(), &args.log_level)?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), log = %log.path.display(), "starting");

    // A broken config is fatal; the TUI isn't up yet, so stderr is safe.
    let (config, mut warnings) = match config::load(args.config.as_deref()) {
        Ok(c) => c,
        Err(e) => {
            let path = config::config_path(args.config.as_deref()).unwrap_or_default();
            eprintln!("k9s-rs: config {}: {e}", path.display());
            std::process::exit(1);
        }
    };
    let aliases: Vec<_> = config.aliases.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    for w in alias_warnings(&aliases) {
        tracing::warn!("config: {w}");
        warnings.push(w);
    }
    // Shared with the connector: a config saved from `:config` replaces it.
    let shared: SharedConfig = Arc::new(std::sync::RwLock::new(config.clone()));
    let state_path = state::state_path();
    let state = match &state_path {
        Some(path) => state::load_state(path),
        None => {
            let w = "neither HOME nor XDG_STATE_HOME is set: namespaces won't be remembered".to_string();
            tracing::warn!("{w}");
            warnings.push(w);
            state::State::default()
        }
    };

    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let opts = ConnectOpts {
        kubeconfig: args.kubeconfig.clone(),
        context: args.context.clone(),
        readonly: args.readonly,
        cli_readonly: args.readonly,
    };
    let contexts = load_contexts(&opts).context("loading kubeconfig")?;
    let force_picker = args.command == Some(Sub::Ctx);
    let start = startup(&contexts, args.context.as_deref(), force_picker)?;
    // After the kubeconfig, so its problems are reported even without one.
    if !io::stdout().is_terminal() || !io::stdin().is_terminal() {
        bail!("k9s-rs needs an interactive terminal");
    }
    // Before the TUI, so the reply never reaches the key reader; once, as
    // the background doesn't change with the context. The kubeconfig is
    // read meanwhile; the credentials only after.
    let detect = || if config.may_use_auto_skin() { tui::background::detect() } else { None };
    let (start, dark_background) = match start {
        Startup::Connect(name) => {
            let (opts, settings) = connect_opts(&config, args.kubeconfig.clone(), &name, args.readonly);
            let (prepared, dark) = tui::prepare_while_detecting(&rt, KubeCluster::prepare(opts), detect);
            let _runtime = rt.enter();
            // The plugin runs quietly; if it fails, the TUI opens anyway,
            // shows why, and tries it again by itself. Never a login.
            let cluster = prepared.and_then(|p| p.connect_lenient()).context("connecting")?;
            (Begin::Connected(Box::new(cluster), settings), dark)
        }
        Startup::Pick { reason } => (Begin::Pick(reason), detect()),
    };
    let dark_background = dark_background.unwrap_or(true);

    // Each context gets its own settings; the cluster enforces the same
    // read-only mode the app shows.
    let connector = tui::kube_connector(shared.clone(), args.kubeconfig.clone(), args.readonly);
    let start_view = StartView {
        resource: args.resource.clone(),
        namespace: args.namespace.clone(),
        all_namespaces: args.all_namespaces,
    };
    let (cluster, mut app): (Arc<dyn Cluster>, App) = match start {
        Begin::Connected(cluster, settings) => {
            let remembered = state.contexts.get(&cluster.info().context).cloned().unwrap_or_default();
            let mut app = App::connected(cluster.info().clone(), settings, remembered, start_view);
            app.contexts = cluster.contexts();
            app.config = config.clone();
            app.cli_readonly = args.readonly;
            tui::startup_credentials(&mut app, &*cluster);
            (Arc::new(*cluster), app)
        }
        Begin::Pick(reason) => {
            let mut app = App::picker(contexts.all.clone(), args.readonly, reason, config.clone());
            app.start_view = start_view;
            // Nothing is connected, so no `●`; the cursor starts on the
            // kubeconfig's current context.
            if let Some(current) = &contexts.current {
                app.select_context(current);
            }
            (Arc::new(Disconnected::new(contexts.all)), app)
        }
    };
    // A picker start has no context yet: the top-level skin.
    let skin = if app.server_version == ServerVersion::NoContext {
        config.skin.unwrap_or_default()
    } else {
        app.settings.skin
    };
    theme::set(Palette::for_skin(skin, dark_background));
    app.config_path = config::config_path(args.config.as_deref());
    app.config_exists = app.config_path.as_ref().is_some_and(|p| p.exists());
    app.kept_edit = app.config_path.as_deref().map(config::failed_edit_path).filter(|p| p.exists());
    app.flash_config_warnings(&warnings);
    // A newer release already known shows at once; a check, if due, runs
    // in the background once the TUI is up.
    let now = k9s_rs::model::age::now();
    let update = update::Plan::at_startup(state_path.as_deref(), config.update_check, env!("CARGO_PKG_VERSION"), now);
    app.newer_release = update.cached.clone();
    // After an upgrade, once: the notice never blocks a key, nor hides a
    // config warning.
    // The version seen is recorded in the background, after the first
    // requests: the write's fsync is slow on macOS.
    let seen = k9s_rs::model::changelog::on_start(state_path.as_deref(), &state, env!("CARGO_PKG_VERSION"));
    if let Some(note) = seen.notice {
        app.flash_upgrade_notice(note);
    }
    let memory = tui::Memory { path: state_path, state, update: update.due(now), record_version: seen.record };
    let kubeconfig = k9s_rs::cluster::kubeconfig_edit::Source::from_env(args.kubeconfig.clone());
    let res = tui::run(&rt, cluster, connector, kubeconfig, app, memory, dark_background, shared);
    // Don't wait on a hung API request on the way out.
    rt.shutdown_timeout(Duration::from_millis(200));
    tracing::info!(code = res.as_ref().ok().copied().flatten(), "exiting");
    match res? {
        // A signal, or the terminal gone: the log is flushed first, as
        // `exit` skips its guard's drop.
        Some(code) => {
            drop(log);
            std::process::exit(code)
        }
        None => Ok(()),
    }
}

/// `k9s-rs explain`: connects as the TUI would, read-only, and prints the
/// reports; the exit status says whether there were findings. A credential
/// plugin runs quietly, and never logs in: its failure is told as the TUI
/// tells it, with exit status 2.
fn explain_command(args: &Args, explain: &ExplainArgs) -> Result<i32> {
    if args.all_namespaces {
        bail!("explain works in one namespace: name it with -n");
    }
    let log = logging::init(args.log_file.as_deref(), &args.log_level)?;
    tracing::info!(version = env!("CARGO_PKG_VERSION"), log = %log.path.display(), "explain");
    let (config, _) = config::load(args.config.as_deref()).map_err(|e| {
        let path = config::config_path(args.config.as_deref()).unwrap_or_default();
        anyhow!("config {}: {e}", path.display())
    })?;
    let opts = ConnectOpts {
        kubeconfig: args.kubeconfig.clone(),
        context: args.context.clone(),
        readonly: true,
        cli_readonly: true,
    };
    let contexts = load_contexts(&opts).context("loading kubeconfig")?;
    let name = match startup(&contexts, args.context.as_deref(), false)? {
        Startup::Connect(name) => name,
        // No picker here: say what --context can name, or how to add one.
        Startup::Pick { reason } => {
            let why = reason.unwrap_or_else(|| "no context to connect to".into());
            let names: Vec<&str> = contexts.all.iter().map(|c| c.context.as_str()).collect();
            match names.is_empty() {
                true => bail!("{why}\nadd one with: {}", k9s_rs::cluster::kube::ADD_CONTEXT),
                false => bail!("{why}\npass --context with one of: {}", names.join(", ")),
            }
        }
    };
    // Read-only, whatever the config says: explain never writes.
    let (opts, _) = connect_opts(&config, args.kubeconfig.clone(), &name, true);
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build()?;
    let prepared = rt.block_on(KubeCluster::prepare(opts)).context("connecting")?;
    let tty = io::stdout().is_terminal();
    let connected = {
        let _runtime = rt.enter();
        prepared.connect()
    };
    let cluster = match connected {
        Ok(cluster) => cluster,
        Err(e) => match e.downcast_ref::<k9s_rs::cluster::exec::ExecFailure>() {
            Some(failed) => bail!("{}", failed.line),
            None => return Err(e.context("connecting")),
        },
    };
    let width = if tty { crossterm::terminal::size().ok().map(|(w, _)| usize::from(w)) } else { None };
    let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
    let req = Request {
        target: explain.target.clone(),
        all: explain.all,
        namespace: args.namespace.clone().unwrap_or_else(|| cluster.info().namespace.clone()),
    };
    let now = k9s_rs::model::age::now();
    let colour = use_colour(explain.color, tty, no_color);
    let outcome = rt.block_on(explain_cli::run(&cluster, &req, width, colour, now, &mut io::stdout().lock()));
    for e in &outcome.errors {
        eprintln!("k9s-rs: explain {e}");
    }
    rt.shutdown_timeout(Duration::from_millis(200));
    Ok(outcome.exit_code())
}
