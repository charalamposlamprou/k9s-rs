//! An in-memory [`Cluster`] for tests: canned objects, plus live events
//! pushed with [`FakeCluster::push`].

use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use kube::core::DynamicObject;
use tokio::sync::broadcast;

use super::{Cluster, ClusterError, ClusterInfo, WatchEvent, WatchParams};
use crate::model::columns::PrinterColumn;
use crate::model::registry::{Registry, ResourceKind};

pub struct FakeCluster {
    pub info: ClusterInfo,
    pub version: Result<String, String>,
    pub kinds: Vec<ResourceKind>,
    /// By `plural.group`.
    pub printer_columns: HashMap<String, Vec<PrinterColumn>>,
    /// By plural.
    objects: Mutex<HashMap<String, Vec<DynamicObject>>>,
    live: broadcast::Sender<(String, WatchEvent)>,
}

impl FakeCluster {
    pub fn new() -> Self {
        Self {
            info: Self::info(),
            version: Ok("v1.35.0".into()),
            kinds: Registry::builtin().kinds().to_vec(),
            printer_columns: HashMap::new(),
            objects: Mutex::default(),
            live: broadcast::channel(1024).0,
        }
    }

    /// The connection info every test sees.
    pub fn info() -> ClusterInfo {
        ClusterInfo {
            context: "kind-dev".into(),
            cluster: "kind-dev".into(),
            user: "kind-dev".into(),
            namespace: "default".into(),
            server: "https://127.0.0.1:6443/".into(),
        }
    }

    /// Objects every new watch on `plural` lists first.
    pub fn insert(&self, plural: &str, obj: DynamicObject) {
        self.objects.lock().unwrap().entry(plural.into()).or_default().push(obj);
    }

    /// Sends an event to every running watch on `plural`.
    pub fn push(&self, plural: &str, event: WatchEvent) {
        let _ = self.live.send((plural.into(), event));
    }
}

impl Default for FakeCluster {
    fn default() -> Self {
        Self::new()
    }
}

fn in_scope(obj: &DynamicObject, params: &WatchParams) -> bool {
    params.namespace.as_ref().is_none_or(|ns| obj.metadata.namespace.as_ref().is_none_or(|o| o == ns))
}

#[async_trait]
impl Cluster for FakeCluster {
    fn info(&self) -> &ClusterInfo {
        &self.info
    }

    async fn server_version(&self) -> Result<String, ClusterError> {
        self.version.clone().map_err(ClusterError::Other)
    }

    async fn discover(&self) -> Result<Vec<ResourceKind>, ClusterError> {
        Ok(self.kinds.clone())
    }

    async fn printer_columns(&self, kind: &ResourceKind) -> Result<Option<Vec<PrinterColumn>>, ClusterError> {
        Ok(self.printer_columns.get(&kind.full_name()).cloned())
    }

    fn watch(&self, kind: &ResourceKind, params: &WatchParams) -> BoxStream<'static, WatchEvent> {
        let plural = kind.plural.clone();
        let params = params.clone();
        let listed: Vec<_> = self.objects.lock().unwrap().get(&plural).cloned().unwrap_or_default();
        let listed: Vec<_> = listed.into_iter().filter(|o| in_scope(o, &params)).map(WatchEvent::InitApply).collect();
        let init = std::iter::once(WatchEvent::Init).chain(listed).chain(std::iter::once(WatchEvent::InitDone));
        let rx = self.live.subscribe();
        let live = stream::unfold(rx, |mut rx| async move {
            loop {
                match rx.recv().await {
                    Ok(item) => return Some((item, rx)),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => return None,
                }
            }
        })
        .filter_map(move |(p, ev)| {
            let keep = p == plural
                && match &ev {
                    WatchEvent::Apply(o) | WatchEvent::Delete(o) | WatchEvent::InitApply(o) => in_scope(o, &params),
                    _ => true,
                };
            async move { keep.then_some(ev) }
        });
        stream::iter(init).chain(live).boxed()
    }
}
