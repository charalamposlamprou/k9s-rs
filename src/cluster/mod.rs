//! The only door to Kubernetes. Views talk to a [`Cluster`], so they can be
//! tested against [`fake::FakeCluster`].

pub mod cache;
pub mod disconnected;
pub mod exec;
pub mod fake;
pub mod kube;
pub mod kubeconfig_edit;

use ::kube::core::DynamicObject;
use async_trait::async_trait;
use futures::stream::BoxStream;
use k8s_openapi::api::core::v1::Event;
use tokio::io::{AsyncRead, AsyncWrite};

use crate::model::access::{Answer, Check};
use crate::model::columns::PrinterColumn;
use crate::model::registry::ResourceKind;

/// What the header shows about the connection, taken from the kubeconfig.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterInfo {
    pub context: String,
    pub cluster: String,
    pub user: String,
    /// The context's namespace, or "default".
    pub namespace: String,
    pub server: String,
    /// Not a context of the kubeconfig: a cluster and the user of the same
    /// name that no context uses, paired in memory.
    pub paired: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum ClusterError {
    #[error("read-only mode: nothing in the cluster can be changed")]
    ReadOnly,
    #[error("{}", error_chain(.0))]
    Kube(#[from] ::kube::Error),
    /// An eviction a disruption budget refuses for now (HTTP 429).
    #[error("{0}")]
    Blocked(String),
    /// The object changed under a write (HTTP 409).
    #[error("{0}")]
    Conflict(String),
    /// What was asked for isn't there (HTTP 404).
    #[error("{0}")]
    NotFound(String),
    /// The cluster doesn't serve the metrics API (no metrics-server).
    #[error("metrics API not available")]
    MetricsNotServed,
    #[error("{0}")]
    Other(String),
}

impl ClusterError {
    /// Nothing answered: the connection itself failed (refused,
    /// unreachable, DNS, the TLS handshake), as when the server moved. Not
    /// an answer that says no (401, 403), and not a credential plugin that
    /// failed: those have their own handling.
    pub fn is_unreachable(&self) -> bool {
        if exec::describe(self, None).is_some() {
            return false;
        }
        let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(self);
        while let Some(e) = cause {
            if let Some(e) = e.downcast_ref::<hyper_util::client::legacy::Error>()
                && e.is_connect()
            {
                return true;
            }
            if let Some(e) = e.downcast_ref::<std::io::Error>() {
                use std::io::ErrorKind::*;
                if matches!(
                    e.kind(),
                    ConnectionRefused
                        | ConnectionReset
                        | ConnectionAborted
                        | NotConnected
                        | AddrNotAvailable
                        | HostUnreachable
                        | NetworkUnreachable
                ) {
                    return true;
                }
            }
            cause = e.source();
        }
        false
    }
}

/// What the kubeconfig says now of the context a cluster was connected
/// with, read again (never written).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KubeconfigNow {
    /// The same connection details (or the file couldn't be read).
    Unchanged,
    /// The server, CA, credentials or the cluster or user it names changed:
    /// to these (a fingerprint of the context's entries).
    Changed(u64),
    /// The context isn't in the kubeconfig any more.
    Gone,
}

/// An error with its causes, e.g. "ServiceError: client error (Connect):
/// tcp connect error: Connection refused (os error 61)". kube's own
/// messages often leave out the part that explains what went wrong. A
/// failed credential plugin is its own first error line instead: kube's
/// message dumps the whole command and its output.
pub fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    if let Some((message, _)) = exec::describe(err, None) {
        return message;
    }
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(e) = source {
        let msg = e.to_string();
        if !out.contains(&msg) {
            out.push_str(": ");
            out.push_str(&msg);
        }
        source = e.source();
    }
    out
}

/// `meta` without what can carry an object's content: its annotations
/// (`kubectl.kubernetes.io/last-applied-configuration`) and managed fields.
pub fn names_only(mut meta: ::kube::api::ObjectMeta) -> ::kube::api::ObjectMeta {
    meta.annotations = None;
    meta.managed_fields = None;
    meta
}

/// A plain shell: bash where the image has it, else sh.
pub const SHELL: &str = "command -v bash >/dev/null 2>&1 && exec bash || exec sh";

/// What a watch covers.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WatchParams {
    /// `None` is all namespaces (and is ignored for cluster-scoped kinds).
    pub namespace: Option<String>,
    pub label_selector: Option<String>,
    pub field_selector: Option<String>,
}

/// Whose logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogTarget {
    pub namespace: String,
    pub pod: String,
    /// `None` for a single-container pod.
    pub container: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogOpts {
    pub follow: bool,
    pub tail_lines: Option<i64>,
    /// The previous (crashed) container's logs.
    pub previous: bool,
    /// Only lines from this instant on (RFC 3339, as kubelet stamps them);
    /// how a dropped stream is picked up again.
    pub since_time: Option<String>,
    /// Only lines from the last this many seconds: a time window. Ignored
    /// when `since_time` is set (the API takes one or the other).
    pub since_seconds: Option<i64>,
}

/// Objects per page of a watch's initial list. The feed reads a page ahead
/// ([`crate::feed::read_ahead`]), so the next page is fetched while this one
/// is projected.
pub const LIST_PAGE: u32 = 500;

/// kube's watcher events, minus its type parameter, plus errors (the
/// watcher retries those itself, with backoff).
#[derive(Debug, Clone)]
pub enum WatchEvent {
    /// A (re)list started; what follows until `InitDone` replaces everything.
    Init,
    InitApply(DynamicObject),
    InitDone,
    Apply(DynamicObject),
    Delete(DynamicObject),
    Error(String),
    /// The server refused to list (HTTP 403), with its message. Retried
    /// like any error, in case access is granted.
    Forbidden(String),
}

/// What `usage` measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageKind {
    Pods,
    Nodes,
}

/// Current use of one pod (all its containers summed) or node, from
/// metrics.k8s.io.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Usage {
    /// Empty for a node.
    pub namespace: String,
    pub name: String,
    pub cpu_milli: u64,
    pub mem_bytes: u64,
}

/// A byte stream to a port on a pod.
pub trait AsyncReadWrite: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> AsyncReadWrite for T {}

#[async_trait]
pub trait Cluster: Send + Sync + 'static {
    fn info(&self) -> &ClusterInfo;

    /// Refuse every change (`on`) or allow them again, in place: a config
    /// reload changes it without a new client. `--readonly` is a floor that
    /// this can't lower.
    fn set_readonly(&self, on: bool);

    /// The API server's version, e.g. "v1.35.0".
    async fn server_version(&self) -> Result<String, ClusterError>;

    /// The credential plugin's failure (on connect or on a token
    /// refresh), while its requests fail with it: the TUI shows its line
    /// and connects anew until the plugin works. Only a real cluster has a
    /// plugin.
    fn exec_failure(&self) -> Option<exec::ExecFailure> {
        None
    }

    /// The plugin works again (the TUI connected anew): what still uses
    /// this client (port-forwards) runs it again on its next request.
    fn reset_exec_failure(&self) {}

    /// Reads the kubeconfig again (the same source) and compares this
    /// context's connection details with the ones connected with. Only a
    /// real cluster has a kubeconfig.
    async fn kubeconfig_now(&self) -> KubeconfigNow {
        KubeconfigNow::Unchanged
    }

    /// Every resource kind the server serves, CRDs included.
    async fn discover(&self) -> Result<Vec<ResourceKind>, ClusterError>;

    /// The kubeconfig's contexts; `server` may be empty.
    fn contexts(&self) -> Vec<ClusterInfo>;

    /// A fresh copy of one object.
    async fn get(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
    ) -> Result<DynamicObject, ClusterError>;

    /// The objects of `kind` matching the selectors (`None` is all of them);
    /// `namespace` is ignored for cluster-scoped kinds.
    async fn list(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        label_selector: Option<&str>,
        field_selector: Option<&str>,
    ) -> Result<Vec<DynamicObject>, ClusterError>;

    /// The objects of `kind` with their metadata only (names, labels,
    /// owners): no data comes, so a Secret's values never do. Annotations
    /// and managed fields are dropped too ([`names_only`]): a Secret's
    /// `last-applied-configuration` holds its values.
    async fn list_metadata(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
    ) -> Result<Vec<DynamicObject>, ClusterError>;

    /// Current CPU and memory use from metrics.k8s.io; `namespace`
    /// and `label_selector` are ignored for nodes. [`ClusterError::MetricsNotServed`]
    /// if the cluster has no metrics API.
    async fn usage(
        &self,
        kind: UsageKind,
        namespace: Option<&str>,
        label_selector: Option<&str>,
    ) -> Result<Vec<Usage>, ClusterError>;

    /// Events about the object with this uid.
    async fn events_for(&self, namespace: Option<&str>, uid: &str) -> Result<Vec<Event>, ClusterError>;

    /// Log lines (with RFC 3339 timestamps in front), ending with an error
    /// if the stream fails.
    fn logs(&self, target: &LogTarget, opts: LogOpts) -> BoxStream<'static, Result<String, String>>;

    /// Deletes an object (dependents are deleted in the background). `force`
    /// is a kill: a grace period of 0.
    async fn delete(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
        force: bool,
    ) -> Result<(), ClusterError>;

    /// Deletes a PVC browser helper pod k9s-rs created, with a normal grace
    /// period. Unlike [`Cluster::delete`] it is allowed in read-only mode:
    /// the context may have turned read-only after the pod was made, and
    /// cleaning up must never be refused. Used only by that cleanup. A pod
    /// that isn't there is [`ClusterError::NotFound`].
    async fn delete_helper(&self, namespace: &str, name: &str) -> Result<(), ClusterError>;

    /// Replaces an object with an edited copy; its resourceVersion makes a
    /// concurrent change fail instead of being overwritten.
    async fn replace(&self, kind: &ResourceKind, obj: DynamicObject) -> Result<(), ClusterError>;

    /// Sets replicas through the scale subresource.
    async fn scale(&self, kind: &ResourceKind, namespace: &str, name: &str, replicas: i32) -> Result<(), ClusterError>;

    /// Rolls a workload's pods, as `kubectl rollout restart` does.
    async fn restart(&self, kind: &ResourceKind, namespace: &str, name: &str) -> Result<(), ClusterError>;

    /// Creates an object.
    async fn create(&self, kind: &ResourceKind, obj: DynamicObject) -> Result<(), ClusterError>;

    /// Applies a JSON Patch (RFC 6902: a list of operations) to an object.
    async fn patch_json(
        &self,
        kind: &ResourceKind,
        namespace: &str,
        name: &str,
        patch: serde_json::Value,
    ) -> Result<(), ClusterError>;

    /// Applies a JSON merge patch (RFC 7386) to an object. `namespace` is
    /// `None` for a cluster-scoped kind. An HTTP 409 is
    /// [`ClusterError::Conflict`].
    async fn patch_merge(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
        patch: serde_json::Value,
    ) -> Result<(), ClusterError>;

    /// Applies a JSON merge patch to an object's `status` subresource. The
    /// patch is the whole body (`{"status": {...}}`, optionally pinning
    /// `metadata.resourceVersion`); `namespace` is `None` for a
    /// cluster-scoped kind. An HTTP 409 is [`ClusterError::Conflict`].
    async fn patch_status_merge(
        &self,
        kind: &ResourceKind,
        namespace: Option<&str>,
        name: &str,
        patch: serde_json::Value,
    ) -> Result<(), ClusterError>;

    /// Marks a node unschedulable (`on`) or schedulable again.
    async fn cordon(&self, node: &str, on: bool) -> Result<(), ClusterError>;

    /// Evicts a pod through the eviction API, which honors disruption
    /// budgets; a refusal for now is [`ClusterError::Blocked`]. A pod that is
    /// already gone counts as evicted.
    async fn evict(&self, namespace: &str, pod: &str) -> Result<(), ClusterError>;

    /// An interactive shell in a container running `command` (with `sh
    /// -c`; [`SHELL`] for a plain one), with a terminal of `size`
    /// (columns, rows).
    async fn shell(
        &self,
        target: &LogTarget,
        command: &str,
        size: (u16, u16),
    ) -> Result<::kube::api::AttachedProcess, ClusterError>;

    /// A byte stream to `port` on a pod, one per connection. Not a change to
    /// the cluster, so read-only mode allows it.
    async fn port_forward(
        &self,
        namespace: &str,
        pod: &str,
        port: u16,
    ) -> Result<Box<dyn AsyncReadWrite>, ClusterError>;

    /// Asks the API server whether the current user may do `check`
    /// (a SelfSubjectAccessReview). The review is created and answered, never
    /// stored, so it is not a change to the cluster: read-only mode allows it.
    async fn can_i(&self, check: &Check) -> Result<Answer, ClusterError>;

    /// The printer columns of `kind`'s CRD at its version; `None` if it
    /// isn't a CRD.
    async fn printer_columns(&self, kind: &ResourceKind) -> Result<Option<Vec<PrinterColumn>>, ClusterError>;

    /// A never-ending stream of changes to the objects of `kind`.
    fn watch(&self, kind: &ResourceKind, params: &WatchParams) -> BoxStream<'static, WatchEvent>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    #[error("outer")]
    struct Outer(#[source] std::io::Error);

    #[test]
    fn error_chain_includes_causes_once() {
        let err = Outer(std::io::Error::other("connection refused"));
        assert_eq!(error_chain(&err), "outer: connection refused");
    }
}
