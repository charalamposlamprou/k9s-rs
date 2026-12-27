//! Everything that talks to a cluster sits behind [`Cluster`], with a kube-rs
//! implementation and a fake for tests.

mod disconnected;
pub mod fake;
pub mod k8s;
mod session;

use anyhow::Result;
use async_trait::async_trait;
use futures::stream::BoxStream;
use model::feed::{
    Access, AccessCheck, AppResources, ArgoDeploy, ArgoOp, ClusterInfo, Explained, HelmDoc,
    HelmRelease, HelmRollback, ListedContext, LogEvent, LogPod, LogRequest, ManagedBy, Metric,
    MetricsOf, ObjectRef, Removal, Revision, Rollback, Scope, Usage, WatchEvent, XrayNode,
};
use model::kinds::KindInfo;

pub use disconnected::Disconnected;
pub use session::{Duplex, Session};

/// The contexts there are to connect to.
pub trait Contexts: Send + Sync {
    fn list(&self) -> Result<Vec<ListedContext>>;

    /// What goes with a context when it is deleted.
    fn removal(&self, name: &str) -> Result<Removal>;

    /// Deletes it, if `shown` is still what goes with it. Returns the copies
    /// made of what was there.
    fn remove(&self, name: &str, shown: &Removal) -> Result<Vec<std::path::PathBuf>>;
}

/// The error with its causes, for the user: a cause that says no more than
/// the one behind it (`ServiceError: x: x`) is left out.
pub fn said(e: &anyhow::Error) -> String {
    let all: Vec<String> = e.chain().map(|cause| cause.to_string()).collect();
    let new = |i: &usize| all.get(i + 1).is_none_or(|next| !all[*i].ends_with(next.as_str()));
    (0..all.len()).filter(new).map(|i| all[i].as_str()).collect::<Vec<_>>().join(": ")
}

#[async_trait]
pub trait Cluster: Send + Sync {
    /// Whether the cluster of `context` may be changed; another one stays as
    /// it was. Changes are refused until this first allows them.
    fn allow_changes(&self, context: &str, allowed: bool);

    async fn info(&self) -> Result<ClusterInfo>;

    /// The server the kubeconfig names for this context by now, when that
    /// isn't the one connected to: a kind cluster made again, say.
    fn moved(&self) -> Option<String> {
        None
    }

    /// Every resource kind the server offers, CRDs included.
    async fn discover(&self) -> Result<Vec<KindInfo>>;

    /// A live table of `kind` within `scope`. The stream retries on its own
    /// and reports `Stale` while it does.
    fn watch(&self, kind: &KindInfo, scope: &Scope) -> BoxStream<'static, WatchEvent>;

    /// How many objects of the kind there are in the namespace (everywhere
    /// with `None`), without reading them.
    async fn count(&self, kind: &KindInfo, namespace: Option<&str>) -> Result<usize>;

    async fn describe(&self, object: &ObjectRef, decode: bool) -> Result<String>;

    /// The object as YAML. A Secret's values are masked unless `decode`.
    async fn yaml(&self, object: &ObjectRef, decode: bool) -> Result<String>;

    /// The Argo CD app managing the object, if one does: one that tracks it
    /// (annotation or label) and lists it among its resources. At most a
    /// second; `None` when unsure.
    async fn managed_by(&self, object: &ObjectRef) -> Option<ManagedBy>;

    /// Asks Argo CD (an app) or Argo Rollouts (a rollout) to act; refused
    /// when it doesn't apply, checked again right before the change. The
    /// answer says what was requested.
    async fn argo_op(&self, object: &ObjectRef, op: ArgoOp) -> Result<String>;

    /// What changed outside git on one of an app's resources, as a document.
    async fn drift(&self, app: &ObjectRef, resource: &ObjectRef) -> Result<Vec<String>>;

    /// What an Argo CD Application deployed, newest first.
    async fn app_history(&self, app: &ObjectRef) -> Result<Vec<ArgoDeploy>>;

    /// The resources an Argo CD Application manages; a Rollout's progress
    /// goes before Argo CD's message.
    async fn app_resources(&self, app: &ObjectRef) -> Result<AppResources>;

    /// Asks the server what the user may do (access reviews: answered,
    /// not stored), each question at most 2 s.
    async fn can_i(&self, checks: &[AccessCheck]) -> Vec<Access>;

    /// The latest revision of each Helm release in the namespace (all with
    /// `None`), uninstalled ones hidden.
    async fn helm_releases(&self, namespace: Option<&str>) -> Result<Vec<HelmRelease>>;

    /// A Helm release's revisions, newest first.
    async fn helm_history(&self, namespace: &str, name: &str) -> Result<Vec<HelmRelease>>;

    /// A revision's manifest, notes or values; masked unless `reveal`.
    async fn helm_doc(
        &self,
        namespace: &str,
        name: &str,
        revision: i64,
        doc: HelmDoc,
        reveal: bool,
    ) -> Result<String>;

    /// Xray trees: the object's (`name`), or one per object of the kind in
    /// the namespace (all namespaces with `None`).
    async fn xray(
        &self,
        kind: &str,
        namespace: Option<&str>,
        name: Option<&str>,
    ) -> Result<Vec<XrayNode>>;

    /// A Deployment's, StatefulSet's or DaemonSet's revisions, newest first.
    async fn history(&self, workload: &ObjectRef) -> Result<Vec<Revision>>;

    /// What is wrong with the object, worst first (`X`).
    async fn explain(&self, object: &ObjectRef) -> Result<Explained>;

    /// The object as YAML to edit: everything but managed fields, nothing
    /// hidden (it goes to the user's own editor, as with `kubectl edit`).
    async fn edit_source(&self, object: &ObjectRef) -> Result<String>;

    /// Replaces the object with `yaml`; the server's refusal is the error.
    async fn replace(&self, object: &ObjectRef, yaml: &str) -> Result<()>;

    /// Containers of a pod, init containers included.
    async fn containers(&self, namespace: &str, pod: &str) -> Result<Vec<String>>;

    fn logs(&self, request: LogRequest) -> BoxStream<'static, LogEvent>;

    /// The pods of a workload or Service, all of them each time one of them
    /// changes what its logs need. The stream retries on its own, saying why.
    fn log_pods(&self, object: &ObjectRef) -> BoxStream<'static, Result<Vec<LogPod>, String>>;

    /// `None` when metrics-server is not installed.
    async fn usage(&self) -> Result<Option<Usage>>;

    /// Each pod's (in `namespace`, or all) or node's use now; `None` without
    /// metrics-server.
    async fn metrics(&self, of: MetricsOf, namespace: Option<&str>) -> Result<Option<Vec<Metric>>>;

    /// Deletes the object, letting its dependents go in the background as
    /// kubectl does; `now` skips the grace period (a pod's kill).
    async fn delete(&self, object: &ObjectRef, now: bool) -> Result<()>;

    /// `kubectl rollout restart`: stamps the pod template so its pods are
    /// replaced.
    async fn restart(&self, object: &ObjectRef) -> Result<()>;

    /// An interactive shell in a container, on a terminal: bash where there
    /// is one, else sh.
    async fn shell(&self, namespace: &str, pod: &str, container: &str) -> Result<Session>;

    /// The label selector of a workload or service, as `a=b,c in (d)`, or
    /// `None` when it selects nothing.
    async fn selector(&self, object: &ObjectRef) -> Result<Option<String>>;

    /// The ports the pod's containers declare.
    async fn ports(&self, namespace: &str, pod: &str) -> Result<Vec<u16>>;

    /// Starts a helper pod with the claim mounted read-only at /data (on the
    /// node of a running pod already using it), waits until it runs, and
    /// returns its name, and whether it runs as nobody because the namespace
    /// refuses root. The caller deletes it.
    async fn browse_pod(&self, namespace: &str, pvc: &str) -> Result<(String, bool)>;

    /// The ports a service exposes.
    async fn service_ports(&self, namespace: &str, service: &str) -> Result<Vec<u16>>;

    /// One connection to a service's `port`: through a running pod it
    /// selects, on the matching target port.
    async fn connect_service(
        &self,
        namespace: &str,
        service: &str,
        port: u16,
    ) -> Result<Box<dyn Duplex>>;

    /// One connection to `port` on the pod, for a port-forward.
    async fn connect(&self, namespace: &str, pod: &str, port: u16) -> Result<Box<dyn Duplex>>;

    /// Runs a CronJob now: a Job from its template, named
    /// `<cronjob>-manual-<time>` and owned by it. Returns the Job's name.
    async fn trigger(&self, cronjob: &ObjectRef) -> Result<String>;

    /// The revision a Deployment would roll back to; an error when paused
    /// or there is none.
    async fn rollback_plan(&self, deployment: &ObjectRef) -> Result<Rollback>;

    /// Rolls back to `plan`'s revision, refusing if another rollout landed
    /// since it was worked out.
    async fn rollback(&self, deployment: &ObjectRef, plan: &Rollback) -> Result<()>;

    /// What rolling a Helm release back to `revision` would change; an error
    /// when it can't be done from here.
    async fn helm_rollback_plan(
        &self,
        namespace: &str,
        name: &str,
        revision: i64,
    ) -> Result<HelmRollback>;

    /// Rolls it back with `helm`, unless it has a newer revision than `plan`
    /// knows.
    async fn helm_rollback(&self, namespace: &str, name: &str, plan: &HelmRollback) -> Result<()>;

    /// Marks a node unschedulable (`on`), or schedulable again.
    async fn cordon(&self, node: &str, on: bool) -> Result<()>;

    /// `kubectl drain`: cordon, then evict every pod on the node except
    /// DaemonSet and static ones, and delete finished pods. Pods that could
    /// not go (a disruption budget, say) are named in the error.
    async fn drain(&self, node: &str) -> Result<String>;

    /// Sets the replicas through the `scale` subresource.
    async fn scale(&self, object: &ObjectRef, replicas: u32) -> Result<()>;
}
