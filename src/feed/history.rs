//! The history views' feeds: a workload's revisions, from the workload and
//! the ReplicaSets or ControllerRevisions it owns, and Helm's releases (or
//! one release's revisions), from the Secrets and ConfigMaps that hold its
//! records. Each reads its watches as they deliver and sends the rows it
//! makes as [`AppEvent::Rows`], at once when first listed, then at most
//! once per [`DEBOUNCE`](super::DEBOUNCE); it runs until its view goes.
//!
//! Helm's records hold the release's values: they are decoded only as far
//! as [`Releases`] keeps, and nothing of them is logged.

use std::collections::HashMap;
use std::sync::Arc;

use futures::StreamExt;
use futures::stream::BoxStream;
use kube::core::DynamicObject;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;

use super::{WatchHealth, changed, is_transport_failure, key};
use crate::app::{AppEvent, ViewId};
use crate::cluster::{Cluster, WatchEvent, WatchParams};
use crate::model::age;
use crate::model::helm::Releases;
use crate::model::registry::ResourceKind;
use crate::model::revisions::{WorkloadKind, revision_rows, workload_revisions};
use crate::model::row::RowRef;

/// What a history view reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistorySource {
    /// Workload `name`'s revisions: it (`workload`, for which revision is
    /// current), and the objects of `owned` it owns, picked by its selector.
    Workload { kind: WorkloadKind, workload: ResourceKind, owned: ResourceKind, namespace: String, name: String },
    /// Helm's records (`owner=helm`) in `namespace` (`None`: all): the
    /// releases, or with `release` that release's revisions.
    Helm { secrets: ResourceKind, configmaps: ResourceKind, namespace: Option<String>, release: Option<String> },
}

/// Reads `source` from `cluster` for `view` until the view goes.
pub async fn run(view: ViewId, source: HistorySource, cluster: Arc<dyn Cluster>, tx: UnboundedSender<AppEvent>) {
    match source {
        HistorySource::Workload { kind, workload, owned, namespace, name } => {
            let params = WatchParams {
                namespace: Some(namespace.clone()),
                label_selector: None,
                field_selector: Some(format!("metadata.name={name}")),
            };
            let events = cluster.watch(&workload, &params);
            let owned_watch = move |selector: &str| {
                let params = WatchParams {
                    namespace: Some(namespace.clone()),
                    label_selector: Some(selector.to_owned()),
                    field_selector: None,
                };
                cluster.watch(&owned, &params)
            };
            workload_history(view, kind, events, owned_watch, tx).await;
        }
        HistorySource::Helm { secrets, configmaps, namespace, release } => {
            let label_selector = Some(match &release {
                Some(name) => format!("owner=helm,name={name}"),
                None => "owner=helm".to_owned(),
            });
            let params = WatchParams { namespace: namespace.clone(), label_selector, field_selector: None };
            let (s, c) = (cluster.watch(&secrets, &params), cluster.watch(&configmaps, &params));
            let release = release.map(|name| (namespace.unwrap_or_default(), name));
            helm(view, release, s, c, tx).await;
        }
    }
}

/// Why one of a feed's watches isn't delivering, as its health says.
#[derive(Debug, Default)]
struct Healths {
    /// Each watch's, `None` while it delivers.
    parts: [Option<WatchHealth>; 2],
    /// The view's, as last sent.
    sent: Option<WatchHealth>,
}

impl Healths {
    /// What `event` says of watch `i`; whether the view is still there.
    fn on(&mut self, i: usize, event: &WatchEvent, tx: &UnboundedSender<AppEvent>, view: ViewId) -> bool {
        let part = &mut self.parts[i];
        match event {
            // Once per outage: the first error is the telling one.
            WatchEvent::Error(error) => {
                if !matches!(part, Some(WatchHealth::Reconnecting { .. })) {
                    let unreachable = is_transport_failure(error);
                    *part = Some(WatchHealth::Reconnecting { since: age::now(), error: error.clone(), unreachable });
                }
            }
            WatchEvent::Forbidden(message) => {
                if !matches!(part, Some(WatchHealth::Forbidden { .. })) {
                    *part = Some(WatchHealth::Forbidden { message: message.clone() });
                }
            }
            WatchEvent::Init => {}
            _ => *part = None,
        }
        self.send(tx, view)
    }

    /// Watch `i` stopped counting (it isn't read any more).
    fn clear(&mut self, i: usize, tx: &UnboundedSender<AppEvent>, view: ViewId) -> bool {
        self.parts[i] = None;
        self.send(tx, view)
    }

    /// The view's health, when it changed: a refusal first, then a failure.
    fn send(&mut self, tx: &UnboundedSender<AppEvent>, view: ViewId) -> bool {
        let forbidden = self.parts.iter().flatten().find(|h| matches!(h, WatchHealth::Forbidden { .. }));
        let now = forbidden.or_else(|| self.parts.iter().flatten().next()).cloned();
        let same = std::mem::discriminant(&now.clone().unwrap_or(WatchHealth::Live))
            == std::mem::discriminant(&self.sent.clone().unwrap_or(WatchHealth::Live));
        if same {
            return true;
        }
        self.sent.clone_from(&now);
        tx.send(AppEvent::WatchHealth { view, health: now.unwrap_or(WatchHealth::Live) }).is_ok()
    }
}

/// When rows go out: at once once everything is listed, then debounced.
#[derive(Debug, Default)]
struct Sender {
    /// The first rows went out.
    sent: bool,
    deadline: Option<Instant>,
}

impl Sender {
    /// Something changed: rows go out now (the first time, once `ready`)
    /// or after the debounce. `Some(relist)`: send now.
    fn changed(&mut self, ready: bool) -> Option<bool> {
        if !ready {
            return None;
        }
        if !self.sent {
            self.sent = true;
            self.deadline = None;
            return Some(true);
        }
        changed(&mut self.deadline, true);
        None
    }

    fn flush_at(&self) -> Instant {
        self.deadline.unwrap_or_else(Instant::now)
    }
}

fn send_rows(tx: &UnboundedSender<AppEvent>, view: ViewId, rows: Vec<RowRef>, relist: bool) -> bool {
    tx.send(AppEvent::Rows { view, rows, relist, at: std::time::Instant::now() }).is_ok()
}

/// A watch's next event, or never when there's no watch.
async fn next(events: &mut Option<BoxStream<'static, WatchEvent>>) -> Option<WatchEvent> {
    match events {
        Some(e) => e.next().await,
        None => std::future::pending().await,
    }
}

/// An owned object as kept: without its managed fields, which nothing reads.
fn kept(mut obj: DynamicObject) -> DynamicObject {
    obj.metadata.managed_fields = None;
    obj
}

/// A workload's revisions, from `workload` (a watch of the workload alone)
/// and the watch `owned` opens with the workload's selector (opened again
/// if it changes; none without one, as an empty selector picks everything).
pub async fn workload_history<F>(
    view: ViewId,
    kind: WorkloadKind,
    mut workload: BoxStream<'static, WatchEvent>,
    owned: F,
    tx: UnboundedSender<AppEvent>,
) where
    F: Fn(&str) -> BoxStream<'static, WatchEvent>,
{
    let mut found: Option<DynamicObject> = None;
    let mut found_relist: Option<Option<DynamicObject>> = None;
    let mut found_ready = false;
    // The owned objects' watch, and the selector it was opened with.
    let mut held_events: Option<BoxStream<'static, WatchEvent>> = None;
    let mut selector: Option<String> = None;
    let mut held: HashMap<String, DynamicObject> = HashMap::new();
    let mut held_relist: Option<HashMap<String, DynamicObject>> = None;
    let mut held_ready = false;
    let mut healths = Healths::default();
    let mut sender = Sender::default();

    let rows = |found: &Option<DynamicObject>, held: &HashMap<String, DynamicObject>| match found {
        Some(w) => revision_rows(kind, &workload_revisions(kind, w, &held.values().cloned().collect::<Vec<_>>())),
        None => Vec::new(),
    };

    loop {
        let flush_at = sender.flush_at();
        // Which watch spoke, and what it said.
        let (from_workload, event) = tokio::select! {
            biased;
            event = workload.next() => match event {
                Some(e) => (true, e),
                None => break,
            },
            event = next(&mut held_events) => match event {
                Some(e) => (false, e),
                None => {
                    held_events = None;
                    continue;
                }
            },
            _ = tokio::time::sleep_until(flush_at), if sender.deadline.is_some() => {
                sender.deadline = None;
                if !send_rows(&tx, view, rows(&found, &held), false) {
                    break;
                }
                continue;
            }
        };
        if !healths.on(usize::from(!from_workload), &event, &tx, view) {
            break;
        }
        let mut touched = false;
        if from_workload {
            match event {
                WatchEvent::Init => found_relist = Some(None),
                WatchEvent::InitApply(obj) => found_relist = Some(Some(obj)),
                WatchEvent::InitDone => {
                    found = found_relist.take().flatten();
                    found_ready = true;
                    touched = true;
                }
                WatchEvent::Apply(obj) => {
                    found = Some(obj);
                    touched = true;
                }
                WatchEvent::Delete(_) => {
                    found = None;
                    touched = true;
                }
                WatchEvent::Error(_) | WatchEvent::Forbidden(_) => {}
            }
            // Its selector picks the owned objects: (re)opened when it changes.
            let wanted = found.as_ref().filter(|_| found_ready).and_then(crate::explain_gather::selector_of);
            if found_ready && wanted != selector {
                held.clear();
                held_relist = None;
                held_ready = wanted.is_none();
                held_events = wanted.as_deref().map(&owned);
                if held_events.is_none() && !healths.clear(1, &tx, view) {
                    break;
                }
                selector = wanted;
                touched = true;
            }
            // Nothing to own by: nothing to wait for.
            held_ready |= found_ready && selector.is_none();
        } else {
            match event {
                WatchEvent::Init => held_relist = Some(HashMap::new()),
                WatchEvent::InitApply(obj) => {
                    held_relist.get_or_insert_with(HashMap::new).insert(key(&obj), kept(obj));
                }
                WatchEvent::InitDone => {
                    held = held_relist.take().unwrap_or_default();
                    held_ready = true;
                    touched = true;
                }
                WatchEvent::Apply(obj) => {
                    held.insert(key(&obj), kept(obj));
                    touched = true;
                }
                WatchEvent::Delete(obj) => touched = held.remove(&key(&obj)).is_some(),
                WatchEvent::Error(_) | WatchEvent::Forbidden(_) => {}
            }
        }
        if touched
            && let Some(relist) = sender.changed(found_ready && held_ready)
            && !send_rows(&tx, view, rows(&found, &held), relist)
        {
            break;
        }
    }
}

/// Helm's releases from its records' watches, `secrets` and `configmaps`;
/// with `release` (namespace, name), that release's revisions. ConfigMaps
/// are read when allowed: a refusal is no error (Secrets are Helm's
/// default), and that watch is dropped. Secrets refused, the view says so.
pub async fn helm(
    view: ViewId,
    release: Option<(String, String)>,
    mut secrets: BoxStream<'static, WatchEvent>,
    configmaps: BoxStream<'static, WatchEvent>,
    tx: UnboundedSender<AppEvent>,
) {
    let mut configmaps = Some(configmaps);
    let mut store = Releases::new(release.is_some());
    let (mut secrets_ready, mut configmaps_ready) = (false, false);
    let mut healths = Healths::default();
    let mut sender = Sender::default();
    let rows = |store: &Releases| match &release {
        Some((ns, name)) => store.history_rows(ns, name),
        None => store.rows(),
    };

    loop {
        let flush_at = sender.flush_at();
        let (from_secrets, event) = tokio::select! {
            biased;
            event = secrets.next() => match event {
                Some(e) => (true, e),
                None => break,
            },
            event = next(&mut configmaps) => match event {
                Some(e) => (false, e),
                None => {
                    configmaps = None;
                    configmaps_ready = true;
                    continue;
                }
            },
            _ = tokio::time::sleep_until(flush_at), if sender.deadline.is_some() => {
                sender.deadline = None;
                if !send_rows(&tx, view, rows(&store), false) {
                    break;
                }
                continue;
            }
        };
        // Only the Secrets' watch makes the view's health.
        if from_secrets && !healths.on(0, &event, &tx, view) {
            break;
        }
        let mut touched = true;
        match event {
            WatchEvent::Init => {
                store.relist(from_secrets);
                touched = false;
            }
            WatchEvent::InitApply(obj) => {
                store.apply(&obj);
                touched = false;
            }
            WatchEvent::InitDone => {
                store.relisted(from_secrets);
                if from_secrets {
                    secrets_ready = true;
                } else {
                    configmaps_ready = true;
                }
            }
            WatchEvent::Apply(obj) => store.apply(&obj),
            WatchEvent::Delete(obj) => store.delete(&obj),
            WatchEvent::Error(_) if from_secrets => touched = false,
            // A failing ConfigMaps watch retries on its own; the Secrets don't wait for it.
            WatchEvent::Error(_) => configmaps_ready = true,
            WatchEvent::Forbidden(_) if from_secrets => {
                store.forget(true);
                touched = false;
            }
            // Not allowed to read ConfigMaps: Helm's are Secrets, as by default.
            WatchEvent::Forbidden(_) => {
                tracing::debug!(view, "helm: configmaps not readable, reading secrets only");
                store.forget(false);
                configmaps = None;
                configmaps_ready = true;
            }
        }
        if touched
            && let Some(relist) = sender.changed(secrets_ready && configmaps_ready)
            && !send_rows(&tx, view, rows(&store), relist)
        {
            break;
        }
    }
}
