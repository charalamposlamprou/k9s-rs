//! An in-memory [`Cluster`] for tests.

use async_trait::async_trait;

use super::{Cluster, ClusterError, ClusterInfo};

pub struct FakeCluster {
    pub info: ClusterInfo,
    pub version: Result<String, String>,
}

impl FakeCluster {
    pub fn new() -> Self {
        Self { info: Self::info(), version: Ok("v1.35.0".into()) }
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
}

impl Default for FakeCluster {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Cluster for FakeCluster {
    fn info(&self) -> &ClusterInfo {
        &self.info
    }

    async fn server_version(&self) -> Result<String, ClusterError> {
        self.version.clone().map_err(ClusterError::Other)
    }
}
