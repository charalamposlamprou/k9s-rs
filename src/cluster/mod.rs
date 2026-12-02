//! The only door to Kubernetes. Views talk to a [`Cluster`], so they can be
//! tested against [`fake::FakeCluster`].

pub mod fake;
pub mod kube;

use async_trait::async_trait;

/// What the header shows about the connection, taken from the kubeconfig.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClusterInfo {
    pub context: String,
    pub cluster: String,
    pub user: String,
    /// The context's namespace, or "default".
    pub namespace: String,
    pub server: String,
}

#[derive(Debug, thiserror::Error)]
pub enum ClusterError {
    #[error("{}", error_chain(.0))]
    Kube(#[from] ::kube::Error),
    #[error("{0}")]
    Other(String),
}

/// An error with its causes, e.g. "ServiceError: client error (Connect):
/// tcp connect error: Connection refused (os error 61)". kube's own
/// messages often leave out the part that explains what went wrong.
pub fn error_chain(err: &dyn std::error::Error) -> String {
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

#[async_trait]
pub trait Cluster: Send + Sync + 'static {
    fn info(&self) -> &ClusterInfo;

    /// The API server's version, e.g. "v1.35.0".
    async fn server_version(&self) -> Result<String, ClusterError>;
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
