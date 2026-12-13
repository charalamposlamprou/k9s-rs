//! The PVC browser's helper pod, on the cluster: where it can run, starting
//! it, waiting for it to run, and deleting it on every way out. Logs name
//! the pod and the PVC, never what is on the volume.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use k8s_openapi::api::core::v1::{PersistentVolumeClaim, Pod};
use kube::core::DynamicObject;
use tokio::sync::mpsc::UnboundedSender;
use tokio::sync::oneshot;

use super::{REQUEST_TIMEOUT, Status, server_message, typed};
use crate::app::{AppEvent, BrowseStart};
use crate::cluster::{Cluster, ClusterError};
use crate::model::pvc_browse::{HelperSpec, Placement, helper_pod, placement};
use crate::model::registry::{Registry, ResourceKind};

/// How long the helper pod has to be Running.
pub(super) const START_TIMEOUT: Duration = Duration::from_secs(60);
/// How often it is looked at meanwhile.
const START_POLL: Duration = Duration::from_secs(1);
/// The most quitting waits for helper pods to be deleted.
pub(super) const QUIT_BOUND: Duration = Duration::from_secs(2);
/// What deleting one helper pod may take otherwise.
const DELETE_TIMEOUT: Duration = Duration::from_secs(10);

/// Waiting reasons that won't clear by waiting: the start fails at once.
const FATAL: [&str; 8] = [
    "ErrImagePull",
    "ImagePullBackOff",
    "InvalidImageName",
    "ErrImageNeverPull",
    "CreateContainerConfigError",
    "CreateContainerError",
    "RunContainerError",
    "CrashLoopBackOff",
];

fn kind(name: &str) -> ResourceKind {
    Registry::builtin().lookup(name).expect("a built-in kind").clone()
}

/// Five random letters or digits for a helper pod's name: from the
/// process's random hash keys, the clock and a counter.
pub(super) fn suffix() -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(COUNT.fetch_add(1, Ordering::Relaxed));
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos());
    let mut n = h.finish();
    const DIGITS: &[u8; 36] = b"abcdefghijklmnopqrstuvwxyz0123456789";
    (0..5)
        .map(|_| {
            let c = DIGITS[(n % 36) as usize] as char;
            n /= 36;
            c
        })
        .collect()
}

/// Where a helper pod for `pvc` can run: the claim, then the pods of its
/// namespace. Reads only.
pub(super) async fn plan(cluster: &dyn Cluster, namespace: &str, pvc: &str) -> Result<Placement, String> {
    let claim = cluster.get(&kind("pvc"), Some(namespace), pvc).await.map_err(|e| format!("{pvc}: {e}"))?;
    let claim: PersistentVolumeClaim = typed(&claim)?;
    let pods = cluster.list(&kind("po"), Some(namespace), None, None).await.map_err(|e| e.to_string())?;
    let pods: Vec<Pod> = pods.iter().filter_map(|p| typed(p).ok()).collect();
    placement(&claim, &pods)
}

/// The spec `Effect::BrowsePvc` asks for, under the name the plan gave.
pub(super) fn spec(
    namespace: String,
    pvc: String,
    image: String,
    root: bool,
    placement: Placement,
    name: String,
) -> HelperSpec {
    HelperSpec { namespace, pvc, image, root, placement, name }
}

/// The helper pods alive, or being created, by name: each with its
/// cluster (a context switch doesn't lose it) and, while it starts, how to
/// cancel it.
#[derive(Clone, Default)]
pub(super) struct Helpers(Arc<Mutex<HashMap<String, Helper>>>);

struct Helper {
    cluster: Arc<dyn Cluster>,
    namespace: String,
    cancel: Option<oneshot::Sender<()>>,
    /// Its create may not have landed yet: a delete that finds nothing is
    /// tried again.
    creating: bool,
}

/// How the helper's use ended, for the message after its cleanup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Ended {
    /// The shell was left.
    Left,
    /// `esc` while it started.
    Cancelled,
    /// It didn't start, or the shell failed, or it wasn't opened: why.
    Failed(String),
}

/// How often quitting tries again to delete a helper whose create was in flight.
const CREATING_RETRY: Duration = Duration::from_millis(200);

impl Helpers {
    /// Registers `name` before it is created, so that quitting at any
    /// point after deletes it; the receiver hears a cancel.
    pub(super) fn add(&self, name: &str, namespace: &str, cluster: Arc<dyn Cluster>) -> oneshot::Receiver<()> {
        let (tx, rx) = oneshot::channel();
        let helper = Helper { cluster, namespace: namespace.to_owned(), cancel: Some(tx), creating: true };
        self.lock().insert(name.to_owned(), helper);
        rx
    }

    /// `name`'s create went through.
    pub(super) fn created(&self, name: &str) {
        if let Some(h) = self.lock().get_mut(name) {
            h.creating = false;
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Helper>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    #[cfg(test)]
    pub(super) fn contains(&self, name: &str) -> bool {
        self.lock().contains_key(name)
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    /// The cluster and namespace of `name`: where its shell runs, and
    /// where it is deleted from.
    pub(super) fn cluster_of(&self, name: &str) -> Option<(Arc<dyn Cluster>, String)> {
        self.lock().get(name).map(|h| (h.cluster.clone(), h.namespace.clone()))
    }

    fn remove(&self, name: &str) {
        self.lock().remove(name);
    }

    /// Cancels the start of `name` (`esc`); nothing if it isn't starting.
    pub(super) fn cancel(&self, name: &str) {
        if let Some(tx) = self.lock().get_mut(name).and_then(|h| h.cancel.take()) {
            let _ = tx.send(());
        }
    }

    /// Cancels every start: the context is being left.
    pub(super) fn cancel_all(&self) {
        for h in self.lock().values_mut() {
            if let Some(tx) = h.cancel.take() {
                let _ = tx.send(());
            }
        }
    }

    /// Quitting: deletes every helper left, all at once, giving up after
    /// `within` (each stops by itself within the hour anyway). One whose
    /// create was still in flight is tried again until it lands.
    pub(super) async fn delete_all(&self, within: Duration) {
        let all: Vec<_> = self.lock().drain().map(|(name, h)| (name, h.cluster, h.namespace, h.creating)).collect();
        if all.is_empty() {
            return;
        }
        let deletes = all.iter().map(|(name, cluster, ns, creating)| async move {
            loop {
                match delete(&**cluster, ns, name, within).await {
                    Err(Gone) if *creating => tokio::time::sleep(CREATING_RETRY).await,
                    Ok(()) | Err(Gone) => {
                        tracing::info!(namespace = %ns, pod = %name, "browse: helper pod deleted on quit");
                        return;
                    }
                    Err(e) => {
                        tracing::warn!(namespace = %ns, pod = %name, "browse: deleting helper pod on quit: {e}");
                        return;
                    }
                }
            }
        });
        if tokio::time::timeout(within, futures::future::join_all(deletes)).await.is_err() {
            tracing::warn!("browse: gave up deleting helper pods on quit after {within:?}");
        }
    }
}

/// Why a helper delete didn't go through: it found nothing (`Gone`), or
/// another error.
#[derive(Debug)]
enum DeleteError {
    Gone,
    Failed(String),
}
use DeleteError::Gone;

impl std::fmt::Display for DeleteError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Gone => f.write_str("not found"),
            DeleteError::Failed(e) => f.write_str(e),
        }
    }
}

/// Deletes a helper pod, read-only mode or not.
async fn delete(cluster: &dyn Cluster, namespace: &str, name: &str, within: Duration) -> Result<(), DeleteError> {
    match tokio::time::timeout(within, cluster.delete_helper(namespace, name)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) if super::is_not_found(&e) => Err(Gone),
        Ok(Err(e)) => Err(DeleteError::Failed(e.to_string())),
        Err(_) => Err(DeleteError::Failed("timed out".into())),
    }
}

/// Deletes `name` (one already gone counts) and forgets it, then says how
/// the cleanup went first, and what ended it.
async fn delete_after(helpers: &Helpers, name: &str, ended: Ended) -> Result<String, String> {
    let deleted = match helpers.cluster_of(name) {
        Some((cluster, ns)) => {
            let res = match delete(&*cluster, &ns, name, DELETE_TIMEOUT).await {
                Ok(()) | Err(Gone) => Ok(()),
                Err(DeleteError::Failed(e)) => Err(format!("browse: helper pod {ns}/{name} NOT deleted: {e}")),
            };
            match &res {
                Ok(()) => tracing::info!(namespace = %ns, pod = %name, "browse: helper pod deleted"),
                Err(e) => tracing::warn!(namespace = %ns, pod = %name, "{e}"),
            }
            helpers.remove(name);
            res
        }
        None => Ok(()),
    };
    match (deleted, ended) {
        (Ok(()), Ended::Left) => Ok("browse: helper pod deleted".into()),
        (Ok(()), Ended::Cancelled) => Ok("browse cancelled: helper pod deleted".into()),
        (Ok(()), Ended::Failed(why)) => Err(format!("browse failed (helper pod deleted): {why}")),
        (Err(e), ended) => {
            let then = match ended {
                Ended::Failed(why) => format!("; failed: {why}"),
                Ended::Left | Ended::Cancelled => String::new(),
            };
            Err(format!("{e} (it stops by itself within the hour){then}"))
        }
    }
}

/// Deletes the helper pod `name` once its use has `ended`, and says how
/// that went.
pub(super) async fn end(helpers: &Helpers, name: &str, ended: Ended) -> Result<String, String> {
    delete_after(helpers, name, ended).await
}

/// How waiting for the pod went.
enum Wait {
    Running,
    Failed(String),
}

/// Creates the helper pod for `spec` on `cluster`, waits for it to run
/// (saying so in `status`) and tells the app how that ended. One that
/// won't run, or is cancelled, is deleted.
pub(super) async fn start(
    cluster: Arc<dyn Cluster>,
    helpers: Helpers,
    spec: HelperSpec,
    status: Status,
    tx: UnboundedSender<AppEvent>,
    context: String,
) {
    let started = run_start(cluster, &helpers, &spec, &status).await;
    let HelperSpec { namespace, pvc, name, .. } = spec;
    let _ = tx.send(AppEvent::PvcBrowseStarted { context, namespace, pvc, name, start: started });
}

async fn run_start(cluster: Arc<dyn Cluster>, helpers: &Helpers, spec: &HelperSpec, status: &Status) -> BrowseStart {
    let (ns, name) = (spec.namespace.as_str(), spec.name.as_str());
    let mut cancel = helpers.add(name, ns, cluster.clone());
    let pod: DynamicObject = match serde_json::to_value(helper_pod(spec)).and_then(serde_json::from_value) {
        Ok(pod) => pod,
        Err(e) => {
            helpers.remove(name);
            return BrowseStart::Over(Err(format!("browse failed (nothing created): {e}")));
        }
    };
    tracing::info!(namespace = %ns, pvc = %spec.pvc, pod = %name, "browse: creating the helper pod");
    match tokio::time::timeout(REQUEST_TIMEOUT, cluster.create(&kind("po"), pod)).await {
        Ok(Ok(())) => helpers.created(name),
        Ok(Err(e)) => {
            // Refused: there is nothing to delete.
            helpers.remove(name);
            let why = server_message(e);
            tracing::warn!(namespace = %ns, pod = %name, "browse: creating the helper pod: {why}");
            return BrowseStart::Over(Err(format!("browse failed (nothing created): {why}")));
        }
        Err(_) => {
            // It may have landed all the same.
            let ended = Ended::Failed("creating the helper pod timed out".into());
            return BrowseStart::Over(delete_after(helpers, name, ended).await);
        }
    }
    let last = Mutex::new(None::<String>);
    let waited = tokio::select! {
        Ok(()) = &mut cancel => None,
        w = tokio::time::timeout(START_TIMEOUT, wait_running(&*cluster, ns, name, status, &last)) => Some(w),
    };
    let ended = match waited {
        None => {
            tracing::info!(namespace = %ns, pod = %name, "browse: start cancelled");
            Ended::Cancelled
        }
        Some(Ok(Wait::Running)) => {
            tracing::info!(namespace = %ns, pod = %name, "browse: helper pod running");
            return BrowseStart::Ready;
        }
        Some(Ok(Wait::Failed(why))) => Ended::Failed(why),
        Some(Err(_)) => {
            let seen = last.lock().unwrap_or_else(|e| e.into_inner()).clone();
            let why = match seen {
                Some(why) => why,
                None => last_warning(&*cluster, ns, name).await.unwrap_or_else(|| "no reason given".into()),
            };
            Ended::Failed(format!("not running after {}s: {why}", START_TIMEOUT.as_secs()))
        }
    };
    BrowseStart::Over(delete_after(helpers, name, ended).await)
}

/// Looks at the pod until it runs or can't; `last` keeps the latest
/// reason it gave for waiting, for a timeout to name.
async fn wait_running(
    cluster: &dyn Cluster,
    ns: &str,
    name: &str,
    status: &Status,
    last: &Mutex<Option<String>>,
) -> Wait {
    let pods = kind("po");
    loop {
        match cluster.get(&pods, Some(ns), name).await {
            Ok(obj) => {
                if let Ok(pod) = typed::<Pod>(&obj)
                    && let Some(done) = judge(&pod, name, status, last)
                {
                    return done;
                }
            }
            Err(ClusterError::NotFound(_)) => return Wait::Failed("the helper pod is gone".into()),
            Err(e) => tracing::debug!(pod = %name, "browse: looking at the helper pod: {e}"),
        }
        tokio::time::sleep(START_POLL).await;
    }
}

/// Running, failed for good, or (`None`) still waiting, with the status
/// line saying on what.
fn judge(pod: &Pod, name: &str, status: &Status, last: &Mutex<Option<String>>) -> Option<Wait> {
    let st = pod.status.as_ref();
    let phase = st.and_then(|s| s.phase.as_deref()).unwrap_or("Pending");
    let reason_of = |reason: Option<&str>, message: Option<&str>| match (reason, message) {
        (Some(r), Some(m)) if !m.is_empty() => format!("{r}: {m}"),
        (Some(r), _) => r.to_owned(),
        (None, Some(m)) => m.to_owned(),
        (None, None) => String::new(),
    };
    match phase {
        "Running" => return Some(Wait::Running),
        "Failed" | "Succeeded" => {
            let why = reason_of(st.and_then(|s| s.reason.as_deref()), st.and_then(|s| s.message.as_deref()));
            return Some(Wait::Failed(if why.is_empty() {
                format!("the helper pod {}", phase.to_lowercase())
            } else {
                why
            }));
        }
        _ => {}
    }
    let waiting = st
        .and_then(|s| s.container_statuses.as_ref())
        .into_iter()
        .flatten()
        .find_map(|c| c.state.as_ref().and_then(|s| s.waiting.as_ref()));
    if let Some(w) = waiting
        && let Some(reason) = w.reason.as_deref()
    {
        let why = reason_of(Some(reason), w.message.as_deref());
        if FATAL.contains(&reason) {
            return Some(Wait::Failed(why));
        }
        status.set(format!("browse: starting {name}… {reason} (esc cancels)"));
        *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
        return None;
    }
    let unscheduled = st
        .and_then(|s| s.conditions.as_ref())
        .into_iter()
        .flatten()
        .find(|c| c.type_ == "PodScheduled" && c.status == "False");
    if let Some(c) = unscheduled {
        let why = reason_of(None, c.message.as_deref().or(c.reason.as_deref()));
        if let Some(r) = c.reason.as_deref() {
            status.set(format!("browse: starting {name}… {r} (esc cancels)"));
        }
        *last.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
    }
    None
}

/// The pod's newest Warning event, as "reason: message".
async fn last_warning(cluster: &dyn Cluster, ns: &str, name: &str) -> Option<String> {
    let pod = tokio::time::timeout(REQUEST_TIMEOUT, cluster.get(&kind("po"), Some(ns), name)).await.ok()?.ok()?;
    let uid = pod.metadata.uid?;
    let events = tokio::time::timeout(REQUEST_TIMEOUT, cluster.events_for(Some(ns), &uid)).await.ok()?.ok()?;
    events
        .iter()
        .filter(|e| e.type_.as_deref() == Some("Warning"))
        .max_by_key(|e| e.last_timestamp.as_ref().map(|t| t.0).or(e.event_time.as_ref().map(|t| t.0)))
        .map(|e| {
            let (r, m) = (e.reason.as_deref().unwrap_or_default(), e.message.as_deref().unwrap_or_default());
            if r.is_empty() { m.to_owned() } else { format!("{r}: {m}") }
        })
}

#[cfg(test)]
mod tests;
