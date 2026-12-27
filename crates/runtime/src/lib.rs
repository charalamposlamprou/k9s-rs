//! Carries out the app's effects against a [`Cluster`], feeding the results
//! back as events. The binary and the app tests share it.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use app::{App, Effect, Event, Id};
use cluster::{Cluster, Contexts, said};
use futures::StreamExt;
use futures::future::BoxFuture;
use model::kinds::KindInfo;
use tokio::sync::mpsc::UnboundedSender;
use tokio::task::AbortHandle;

/// How long a health check waits for the server.
/// How long the `:` prompt waits for how many there are of a kind.
const COUNT_TIMEOUT: Duration = Duration::from_secs(3);
const PING_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

/// Builds a cluster client for a kubeconfig context.
pub type Connect =
    Arc<dyn Fn(String) -> BoxFuture<'static, anyhow::Result<Arc<dyn Cluster>>> + Send + Sync>;

/// How long connecting to a cluster that moved may take, its credential
/// plugin included.
const MOVE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

pub struct Runner {
    cluster: Arc<RwLock<Arc<dyn Cluster>>>,
    connect: Connect,
    /// Where the contexts are listed, and deleted from.
    contexts: Option<Arc<dyn Contexts>>,
    events: UnboundedSender<Event>,
    /// Held while connecting to a cluster that moved.
    moving: Arc<tokio::sync::Mutex<()>>,
    /// Running watches and log streams, stopped when their view goes.
    streams: HashMap<Id, AbortHandle>,
}

impl Runner {
    pub fn new(
        cluster: Arc<dyn Cluster>,
        connect: Connect,
        events: UnboundedSender<Event>,
    ) -> Self {
        Runner {
            cluster: Arc::new(RwLock::new(cluster)),
            connect,
            contexts: None,
            events,
            moving: Arc::default(),
            streams: HashMap::new(),
        }
    }

    pub fn with_contexts(mut self, contexts: Arc<dyn Contexts>) -> Self {
        self.contexts = Some(contexts);
        self
    }

    /// Runs `ask` on the kubeconfig off the event loop: it reads files.
    fn ask_contexts(&self, ask: impl FnOnce(&dyn Contexts) -> Event + Send + 'static) {
        let Some(contexts) = self.contexts.clone() else { return };
        let tx = self.events.clone();
        tokio::task::spawn_blocking(move || {
            let _ = tx.send(ask(&*contexts));
        });
    }

    /// The cluster in use now; it changes with the context.
    pub fn cluster(&self) -> Arc<dyn Cluster> {
        self.cluster.read().expect("cluster lock").clone()
    }

    /// Tells the cluster in use whether `app` lets it be changed. Called after
    /// every event, before what that asks for is run.
    pub fn permit(&self, app: &App) {
        self.cluster().allow_changes(&app.info.context, app.changes_allowed());
    }

    /// Starts `effect`. Returns false for `Quit`.
    pub fn run(&mut self, effect: Effect) -> bool {
        let tx = self.events.clone();
        let cluster = self.cluster();
        match effect {
            Effect::Quit => return false,
            // The binary copies; there is nothing to do against a cluster.
            Effect::Copy(_)
            | Effect::Shell { .. }
            | Effect::Remember { .. }
            | Effect::Edit { .. }
            | Effect::Browse { .. }
            | Effect::EditConfig { .. } => {}
            Effect::Info => {
                tokio::spawn(async move {
                    let info = cluster.info().await.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::Info(info));
                });
            }
            Effect::Ping { context } => {
                let connect = self.connect.clone();
                let slot = self.cluster.clone();
                let moving = self.moving.clone();
                tokio::spawn(async move {
                    let answer = match tokio::time::timeout(PING_TIMEOUT, cluster.info()).await {
                        Ok(Ok(_)) => Ok(()),
                        Ok(Err(e)) => Err(format!("{e:#}")),
                        Err(_) => Err(format!("no answer in {}s", PING_TIMEOUT.as_secs())),
                    };
                    if answer.is_err()
                        && let Ok(_one) = moving.try_lock()
                        && let Some(server) = cluster.moved()
                    {
                        let connected = tokio::time::timeout(MOVE_TIMEOUT, connect(context)).await;
                        match connected.unwrap_or_else(|e| Err(e.into())) {
                            Ok(new) => {
                                let mut slot = slot.write().expect("cluster lock");
                                // Not over a context switched to meanwhile.
                                if Arc::ptr_eq(&*slot, &cluster) {
                                    *slot = new;
                                    let _ = tx.send(Event::Moved(server));
                                }
                                return;
                            }
                            // Not up yet: the next check tries again.
                            Err(e) => tracing::info!("the cluster moved to {server}: {e:#}"),
                        }
                    }
                    let _ = tx.send(Event::Pong(answer));
                });
            }
            Effect::Discover => {
                tokio::spawn(async move {
                    let kinds = cluster.discover().await.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::Discovered(kinds));
                });
            }
            Effect::Usage => {
                tokio::spawn(async move {
                    let usage = cluster.usage().await.unwrap_or_else(|e| {
                        tracing::debug!("metrics: {e:#}");
                        None
                    });
                    let _ = tx.send(Event::Usage(usage));
                });
            }
            Effect::Watch { id, kind, scope } => {
                let mut stream = cluster.watch(&kind, &scope);
                let task = tokio::spawn(async move {
                    while let Some(event) = stream.next().await {
                        if tx.send(Event::Watch(id, event)).is_err() {
                            break;
                        }
                    }
                });
                self.streams.insert(id, task.abort_handle());
            }
            Effect::Logs { id, request } => {
                let mut stream = cluster.logs(request);
                let task = tokio::spawn(async move {
                    while let Some(event) = stream.next().await {
                        if tx.send(Event::Log(id, event)).is_err() {
                            break;
                        }
                    }
                });
                self.streams.insert(id, task.abort_handle());
            }
            Effect::LogPods { id, object } => {
                let mut stream = cluster.log_pods(&object);
                let task = tokio::spawn(async move {
                    while let Some(pods) = stream.next().await {
                        if tx.send(Event::LogPods(id, pods)).is_err() {
                            break;
                        }
                    }
                });
                self.streams.insert(id, task.abort_handle());
            }
            Effect::Containers { id, namespace, pod } => {
                tokio::spawn(async move {
                    let list =
                        cluster.containers(&namespace, &pod).await.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::Containers(id, list));
                });
            }
            Effect::Delete { id, objects, now } => {
                tokio::spawn(async move {
                    let mut failed = Vec::new();
                    for object in &objects {
                        if let Err(e) = cluster.delete(object, now).await {
                            failed.push(format!("{}: {}", object.name, said(&e)));
                        }
                    }
                    let result = match (failed.as_slice(), objects.as_slice()) {
                        ([], [one]) if now => Ok(format!("Killed {}", one.name)),
                        ([], [one]) => Ok(format!("Deleted {}", one.name)),
                        ([], all) => Ok(format!("Deleted {} objects", all.len())),
                        ([one], _) => Err(format!("Delete failed: {one}")),
                        (many, all) => Err(format!(
                            "{} of {} deletes failed; first: {}",
                            many.len(),
                            all.len(),
                            many[0]
                        )),
                    };
                    let _ = tx.send(Event::Done(id, result));
                });
            }
            Effect::Cordon { id, node, on } => {
                tokio::spawn(async move {
                    let result = match cluster.cordon(&node, on).await {
                        Ok(()) => {
                            Ok(format!("{} {node}", if on { "Cordoned" } else { "Uncordoned" }))
                        }
                        Err(e) => Err(format!("Cordon failed: {}", said(&e))),
                    };
                    let _ = tx.send(Event::Done(id, result));
                });
            }
            Effect::HelmRollbackPlan { id, namespace, name, revision } => {
                tokio::spawn(async move {
                    let plan = cluster.helm_rollback_plan(&namespace, &name, revision).await;
                    let plan = plan.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::HelmRollbackPlan(id, plan));
                });
            }
            Effect::HelmRollback { id, namespace, name, plan } => {
                tokio::spawn(async move {
                    let result = match cluster.helm_rollback(&namespace, &name, &plan).await {
                        Ok(()) => Ok(format!("Rolled back {name} to revision {}", plan.revision)),
                        Err(e) => Err(format!("Rollback failed: {}", said(&e))),
                    };
                    let _ = tx.send(Event::Done(id, result));
                });
            }
            Effect::RollbackPlan { id, object } => {
                tokio::spawn(async move {
                    let plan = cluster.rollback_plan(&object).await.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::RollbackPlan(id, plan));
                });
            }
            Effect::Rollback { id, object, plan } => {
                tokio::spawn(async move {
                    let result = match cluster.rollback(&object, &plan).await {
                        Ok(()) => {
                            Ok(format!("Rolled back {} to revision {}", object.name, plan.revision))
                        }
                        Err(e) => Err(format!("Rollback failed: {}", said(&e))),
                    };
                    let _ = tx.send(Event::Done(id, result));
                });
            }
            Effect::ManagedBy { id, object } => {
                tokio::spawn(async move {
                    let managed = cluster.managed_by(&object).await;
                    let _ = tx.send(Event::ManagedBy(id, managed));
                });
            }
            Effect::ArgoOp { id, object, op } => {
                tokio::spawn(async move {
                    let result = cluster.argo_op(&object, op).await.map_err(|e| said(&e));
                    let _ = tx.send(Event::Done(id, result));
                });
            }
            Effect::Trigger { id, object } => {
                tokio::spawn(async move {
                    let result = match cluster.trigger(&object).await {
                        Ok(job) => Ok(format!("Started job {job}")),
                        Err(e) => Err(format!("Trigger failed: {}", said(&e))),
                    };
                    let _ = tx.send(Event::Done(id, result));
                });
            }
            Effect::Drain { id, node } => {
                tokio::spawn(async move {
                    let result =
                        cluster.drain(&node).await.map_err(|e| format!("Drain: {}", said(&e)));
                    let _ = tx.send(Event::Done(id, result));
                });
            }
            Effect::Restart { id, object } => {
                tokio::spawn(async move {
                    let result = match cluster.restart(&object).await {
                        Ok(()) => Ok(format!("Restarted {}", object.name)),
                        Err(e) => Err(format!("Restart failed: {}", said(&e))),
                    };
                    let _ = tx.send(Event::Done(id, result));
                });
            }
            Effect::Scale { id, object, replicas } => {
                tokio::spawn(async move {
                    let result = match cluster.scale(&object, replicas).await {
                        Ok(()) => Ok(format!("Scaled {} to {replicas}", object.name)),
                        Err(e) => Err(format!("Scale failed: {}", said(&e))),
                    };
                    let _ = tx.send(Event::Done(id, result));
                });
            }
            Effect::Metrics { id, of, namespace } => {
                tokio::spawn(async move {
                    let metrics =
                        cluster.metrics(of, namespace.as_deref()).await.unwrap_or_else(|e| {
                            tracing::debug!("metrics: {e:#}");
                            None
                        });
                    let _ = tx.send(Event::Metrics(id, metrics));
                });
            }
            Effect::Counts { id, kinds, namespace } => {
                tokio::spawn(async move {
                    let count = |kind: KindInfo| {
                        let (cluster, namespace) = (cluster.clone(), namespace.clone());
                        async move {
                            let count = cluster.count(&kind, namespace.as_deref());
                            // Without an answer, or the right to one: none.
                            let count = tokio::time::timeout(COUNT_TIMEOUT, count).await;
                            (kind.qualified(), count.ok().and_then(Result::ok))
                        }
                    };
                    let counts = futures::future::join_all(kinds.into_iter().map(count)).await;
                    let _ = tx.send(Event::Counts { id, namespace, counts });
                });
            }
            Effect::Selector { id, object } => {
                tokio::spawn(async move {
                    let selector = cluster.selector(&object).await.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::Selector(id, selector));
                });
            }
            Effect::Ports { id, namespace, pod, service } => {
                tokio::spawn(async move {
                    let ports = if service {
                        cluster.service_ports(&namespace, &pod).await
                    } else {
                        cluster.ports(&namespace, &pod).await
                    };
                    let ports = ports.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::Ports(id, ports));
                });
            }
            Effect::Forward { id, namespace, pod, service, local, remote } => {
                let target = Target { namespace, name: pod, service };
                let task = tokio::spawn(forward(cluster, tx, id, target, local, remote));
                self.streams.insert(id, task.abort_handle());
            }
            Effect::Stop(id) => {
                if let Some(task) = self.streams.remove(&id) {
                    task.abort();
                }
            }
            Effect::Drift { id, app, object } => {
                tokio::spawn(async move {
                    let lines = cluster.drift(&app, &object).await.map(|l| l.join("\n"));
                    let _ = tx.send(Event::Text(id, lines.map_err(|e| format!("{e:#}"))));
                });
            }
            Effect::AppHistory { id, app } => {
                tokio::spawn(async move {
                    let history = cluster.app_history(&app).await.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::AppHistory(id, history));
                });
            }
            Effect::AppResources { id, app } => {
                tokio::spawn(async move {
                    let resources = cluster.app_resources(&app).await.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::AppResources(id, resources));
                });
            }
            Effect::CanI { id, checks } => {
                tokio::spawn(async move {
                    let answers = cluster.can_i(&checks).await;
                    let _ = tx.send(Event::CanI(id, answers));
                });
            }
            Effect::HelmReleases { id, namespace } => {
                tokio::spawn(async move {
                    let releases = cluster.helm_releases(namespace.as_deref()).await;
                    let _ = tx.send(Event::Helm(id, releases.map_err(|e| format!("{e:#}"))));
                });
            }
            Effect::HelmHistory { id, namespace, name } => {
                tokio::spawn(async move {
                    let releases = cluster.helm_history(&namespace, &name).await;
                    let _ = tx.send(Event::Helm(id, releases.map_err(|e| format!("{e:#}"))));
                });
            }
            Effect::HelmDoc { id, helm } => {
                tokio::spawn(async move {
                    let text = cluster
                        .helm_doc(&helm.namespace, &helm.name, helm.revision, helm.doc, helm.reveal)
                        .await;
                    let _ = tx.send(Event::Text(id, text.map_err(|e| format!("{e:#}"))));
                });
            }
            Effect::Xray { id, kind, namespace, name } => {
                tokio::spawn(async move {
                    let tree = cluster.xray(&kind, namespace.as_deref(), name.as_deref()).await;
                    let _ = tx.send(Event::Xray(id, tree.map_err(|e| format!("{e:#}"))));
                });
            }
            Effect::History { id, object } => {
                tokio::spawn(async move {
                    let history = cluster.history(&object).await.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::History(id, history));
                });
            }
            Effect::Explain { id, object } => {
                tokio::spawn(async move {
                    let text = cluster.explain(&object).await.map(|e| e.lines.join("\n"));
                    let _ = tx.send(Event::Text(id, text.map_err(|e| format!("{e:#}"))));
                });
            }
            Effect::Describe { id, object, decode } => {
                tokio::spawn(async move {
                    let text =
                        cluster.describe(&object, decode).await.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::Text(id, text));
                });
            }
            Effect::Yaml { id, object, decode } => {
                tokio::spawn(async move {
                    let text = cluster.yaml(&object, decode).await.map_err(|e| format!("{e:#}"));
                    let _ = tx.send(Event::Text(id, text));
                });
            }
            Effect::Contexts => {
                self.ask_contexts(|c| Event::Contexts(c.list().map_err(|e| format!("{e:#}"))))
            }
            Effect::ContextRemoval { name } => self.ask_contexts(move |c| {
                let removal = c.removal(&name).map_err(|e| format!("{e:#}"));
                Event::ContextRemoval(name, removal)
            }),
            Effect::DeleteContext { name, removal } => self.ask_contexts(move |c| {
                let copies = c.remove(&name, &removal).map(|copies| {
                    let copies: Vec<_> = copies.iter().map(|p| p.display().to_string()).collect();
                    format!("Deleted {name} (copy: {})", copies.join(", "))
                });
                Event::ContextDeleted(copies.map_err(|e| format!("{e:#}")))
            }),
            Effect::SwitchContext(context) => {
                for (_, task) in self.streams.drain() {
                    task.abort();
                }
                let connect = self.connect.clone();
                let slot = self.cluster.clone();
                // Nothing more goes to the one that is left, also when the
                // other can't be connected; what runs there has its own hold.
                *slot.write().expect("cluster lock") = Arc::new(cluster::Disconnected);
                tokio::spawn(async move {
                    let result = match connect(context).await {
                        Ok(cluster) => {
                            *slot.write().expect("cluster lock") = cluster;
                            Ok(())
                        }
                        Err(e) => Err(format!("{e:#}")),
                    };
                    let _ = tx.send(Event::ContextSwitched(result));
                });
            }
        }
        true
    }

    /// Open streams, for tests.
    pub fn open_streams(&self) -> usize {
        self.streams.len()
    }
}

/// Listens on localhost:`local`; each connection gets its own stream to the
/// pod. Stopping the task drops the connections with it.
/// What a port-forward reaches: a pod, or a service through one of its pods.
#[derive(Clone)]
struct Target {
    namespace: String,
    name: String,
    service: bool,
}

async fn forward(
    cluster: Arc<dyn Cluster>,
    tx: UnboundedSender<Event>,
    id: Id,
    target: Target,
    local: u16,
    remote: u16,
) {
    let listener = match tokio::net::TcpListener::bind(("127.0.0.1", local)).await {
        Ok(listener) => listener,
        Err(e) => {
            let _ = tx.send(Event::Forwarding(id, Err(format!("localhost:{local}: {e}"))));
            return;
        }
    };
    let _ = tx.send(Event::Forwarding(id, Ok(())));
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => {
                let Ok((mut socket, _)) = accepted else { continue };
                let (cluster, target) = (cluster.clone(), target.clone());
                connections.spawn(async move {
                    let stream = if target.service {
                        cluster.connect_service(&target.namespace, &target.name, remote).await
                    } else {
                        cluster.connect(&target.namespace, &target.name, remote).await
                    };
                    match stream {
                        Ok(mut stream) => {
                            let _ = tokio::io::copy_bidirectional(&mut socket, &mut stream).await;
                        }
                        Err(e) => tracing::warn!("port-forward to {}:{remote}: {e:#}", target.name),
                    }
                });
            }
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
        }
    }
}

impl Drop for Runner {
    fn drop(&mut self) {
        for (_, task) in self.streams.drain() {
            task.abort();
        }
    }
}
