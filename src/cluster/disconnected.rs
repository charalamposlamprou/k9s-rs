//! The [`Cluster`] before a context is picked: it knows the contexts, and
//! refuses everything else.

use ::kube::core::DynamicObject;
use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use k8s_openapi::api::core::v1::Event;

use super::{
    AsyncReadWrite, Cluster, ClusterError, ClusterInfo, LogOpts, LogTarget, Usage, UsageKind, WatchEvent, WatchParams,
};
use crate::model::access::{Answer, Check};
use crate::model::columns::PrinterColumn;
use crate::model::registry::ResourceKind;

pub struct Disconnected {
    info: ClusterInfo,
    contexts: Vec<ClusterInfo>,
}

impl Disconnected {
    pub fn new(contexts: Vec<ClusterInfo>) -> Self {
        Self { info: placeholder_info(), contexts }
    }
}

/// What the header shows while no context is selected.
pub fn placeholder_info() -> ClusterInfo {
    ClusterInfo {
        context: "—".into(),
        cluster: String::new(),
        user: String::new(),
        namespace: "default".into(),
        server: String::new(),
        paired: false,
    }
}

fn none<T>() -> Result<T, ClusterError> {
    Err(ClusterError::Other("no context selected".into()))
}

#[async_trait]
impl Cluster for Disconnected {
    fn info(&self) -> &ClusterInfo {
        &self.info
    }

    /// Nothing to write to: everything is refused anyway.
    fn set_readonly(&self, _on: bool) {}

    async fn server_version(&self) -> Result<String, ClusterError> {
        none()
    }

    async fn discover(&self) -> Result<Vec<ResourceKind>, ClusterError> {
        none()
    }

    fn contexts(&self) -> Vec<ClusterInfo> {
        self.contexts.clone()
    }

    async fn get(&self, _: &ResourceKind, _: Option<&str>, _: &str) -> Result<DynamicObject, ClusterError> {
        none()
    }

    async fn list(
        &self,
        _: &ResourceKind,
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<Vec<DynamicObject>, ClusterError> {
        none()
    }

    async fn list_metadata(&self, _: &ResourceKind, _: Option<&str>) -> Result<Vec<DynamicObject>, ClusterError> {
        none()
    }

    async fn usage(&self, _: UsageKind, _: Option<&str>, _: Option<&str>) -> Result<Vec<Usage>, ClusterError> {
        none()
    }

    async fn events_for(&self, _: Option<&str>, _: &str) -> Result<Vec<Event>, ClusterError> {
        none()
    }

    fn logs(&self, _: &LogTarget, _: LogOpts) -> BoxStream<'static, Result<String, String>> {
        stream::pending().boxed()
    }

    async fn delete(&self, _: &ResourceKind, _: Option<&str>, _: &str, _: bool) -> Result<(), ClusterError> {
        none()
    }

    async fn delete_helper(&self, _: &str, _: &str) -> Result<(), ClusterError> {
        none()
    }

    async fn replace(&self, _: &ResourceKind, _: DynamicObject) -> Result<(), ClusterError> {
        none()
    }

    async fn scale(&self, _: &ResourceKind, _: &str, _: &str, _: i32) -> Result<(), ClusterError> {
        none()
    }

    async fn restart(&self, _: &ResourceKind, _: &str, _: &str) -> Result<(), ClusterError> {
        none()
    }

    async fn create(&self, _: &ResourceKind, _: DynamicObject) -> Result<(), ClusterError> {
        none()
    }

    async fn patch_json(&self, _: &ResourceKind, _: &str, _: &str, _: serde_json::Value) -> Result<(), ClusterError> {
        none()
    }

    async fn patch_merge(
        &self,
        _: &ResourceKind,
        _: Option<&str>,
        _: &str,
        _: serde_json::Value,
    ) -> Result<(), ClusterError> {
        none()
    }

    async fn patch_status_merge(
        &self,
        _: &ResourceKind,
        _: Option<&str>,
        _: &str,
        _: serde_json::Value,
    ) -> Result<(), ClusterError> {
        none()
    }

    async fn cordon(&self, _: &str, _: bool) -> Result<(), ClusterError> {
        none()
    }

    async fn evict(&self, _: &str, _: &str) -> Result<(), ClusterError> {
        none()
    }

    async fn can_i(&self, _: &Check) -> Result<Answer, ClusterError> {
        none()
    }

    async fn shell(&self, _: &LogTarget, _: &str, _: (u16, u16)) -> Result<::kube::api::AttachedProcess, ClusterError> {
        none()
    }

    async fn port_forward(&self, _: &str, _: &str, _: u16) -> Result<Box<dyn AsyncReadWrite>, ClusterError> {
        none()
    }

    async fn printer_columns(&self, _: &ResourceKind) -> Result<Option<Vec<PrinterColumn>>, ClusterError> {
        none()
    }

    fn watch(&self, _: &ResourceKind, _: &WatchParams) -> BoxStream<'static, WatchEvent> {
        stream::pending().boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn refuses_everything_but_the_contexts() {
        let c = Disconnected::new(vec![placeholder_info()]);
        assert_eq!(c.contexts().len(), 1);
        assert_eq!(c.server_version().await.unwrap_err().to_string(), "no context selected");
        assert!(c.discover().await.is_err());
        assert!(c.usage(UsageKind::Nodes, None, None).await.is_err());
        let pods = crate::model::registry::Registry::builtin().lookup("po").unwrap().clone();
        assert!(c.list(&pods, None, None, None).await.is_err());
        assert!(c.patch_status_merge(&pods, Some("shop"), "x", serde_json::json!({})).await.is_err());
        let w =
            c.watch(&crate::model::registry::Registry::builtin().lookup("po").unwrap().clone(), &Default::default());
        let mut w = w;
        assert!(futures::poll!(w.next()).is_pending());
    }
}
