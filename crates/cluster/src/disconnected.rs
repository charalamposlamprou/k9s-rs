//! The cluster before a context is picked: everything fails, saying so.

use anyhow::{Result, bail};
use async_trait::async_trait;
use futures::stream::{self, BoxStream, StreamExt};
use model::feed::{
    Access, AccessCheck, AppResources, ArgoDeploy, ArgoOp, ClusterInfo, Explained, HelmDoc,
    HelmRelease, HelmRollback, LogEvent, LogPod, LogRequest, ManagedBy, Metric, MetricsOf,
    ObjectRef, Revision, Rollback, Scope, Usage, WatchEvent, XrayNode,
};
use model::kinds::KindInfo;

use crate::{Cluster, Duplex, Session};

const WHY: &str = "not connected: pick a context";

pub struct Disconnected;

#[async_trait]
impl Cluster for Disconnected {
    fn allow_changes(&self, _context: &str, _allowed: bool) {}

    async fn info(&self) -> Result<ClusterInfo> {
        bail!(WHY)
    }

    async fn discover(&self) -> Result<Vec<KindInfo>> {
        bail!(WHY)
    }

    fn watch(&self, _kind: &KindInfo, _scope: &Scope) -> BoxStream<'static, WatchEvent> {
        stream::iter([WatchEvent::Stale(WHY.into())]).boxed()
    }

    async fn count(&self, _kind: &KindInfo, _namespace: Option<&str>) -> Result<usize> {
        bail!(WHY)
    }

    async fn describe(&self, _object: &ObjectRef, _decode: bool) -> Result<String> {
        bail!(WHY)
    }

    async fn yaml(&self, _object: &ObjectRef, _decode: bool) -> Result<String> {
        bail!(WHY)
    }

    async fn managed_by(&self, _object: &ObjectRef) -> Option<ManagedBy> {
        None
    }

    async fn argo_op(&self, _object: &ObjectRef, _op: ArgoOp) -> Result<String> {
        bail!(WHY)
    }

    async fn drift(&self, _app: &ObjectRef, _resource: &ObjectRef) -> Result<Vec<String>> {
        bail!(WHY)
    }

    async fn app_history(&self, _app: &ObjectRef) -> Result<Vec<ArgoDeploy>> {
        bail!(WHY)
    }

    async fn app_resources(&self, _app: &ObjectRef) -> Result<AppResources> {
        bail!(WHY)
    }

    async fn can_i(&self, checks: &[AccessCheck]) -> Vec<Access> {
        checks.iter().map(|_| Access { allowed: None, reason: WHY.into() }).collect()
    }

    async fn helm_releases(&self, _namespace: Option<&str>) -> Result<Vec<HelmRelease>> {
        bail!(WHY)
    }

    async fn helm_history(&self, _namespace: &str, _name: &str) -> Result<Vec<HelmRelease>> {
        bail!(WHY)
    }

    async fn helm_doc(
        &self,
        _namespace: &str,
        _name: &str,
        _revision: i64,
        _doc: HelmDoc,
        _reveal: bool,
    ) -> Result<String> {
        bail!(WHY)
    }

    async fn xray(
        &self,
        _kind: &str,
        _namespace: Option<&str>,
        _name: Option<&str>,
    ) -> Result<Vec<XrayNode>> {
        bail!(WHY)
    }

    async fn history(&self, _workload: &ObjectRef) -> Result<Vec<Revision>> {
        bail!(WHY)
    }

    async fn explain(&self, _object: &ObjectRef) -> Result<Explained> {
        bail!(WHY)
    }

    async fn edit_source(&self, _object: &ObjectRef) -> Result<String> {
        bail!(WHY)
    }

    async fn replace(&self, _object: &ObjectRef, _yaml: &str) -> Result<()> {
        bail!(WHY)
    }

    async fn containers(&self, _namespace: &str, _pod: &str) -> Result<Vec<String>> {
        bail!(WHY)
    }

    fn logs(&self, _request: LogRequest) -> BoxStream<'static, LogEvent> {
        stream::iter([LogEvent::Stale(WHY.into()), LogEvent::Ended]).boxed()
    }

    fn log_pods(&self, _object: &ObjectRef) -> BoxStream<'static, Result<Vec<LogPod>, String>> {
        stream::iter([Err(WHY.into())]).boxed()
    }

    async fn usage(&self) -> Result<Option<Usage>> {
        Ok(None)
    }

    async fn metrics(
        &self,
        _of: MetricsOf,
        _namespace: Option<&str>,
    ) -> Result<Option<Vec<Metric>>> {
        Ok(None)
    }

    async fn delete(&self, _object: &ObjectRef, _now: bool) -> Result<()> {
        bail!(WHY)
    }

    async fn restart(&self, _object: &ObjectRef) -> Result<()> {
        bail!(WHY)
    }

    async fn shell(&self, _namespace: &str, _pod: &str, _container: &str) -> Result<Session> {
        bail!(WHY)
    }

    async fn selector(&self, _object: &ObjectRef) -> Result<Option<String>> {
        bail!(WHY)
    }

    async fn ports(&self, _namespace: &str, _pod: &str) -> Result<Vec<u16>> {
        bail!(WHY)
    }

    async fn browse_pod(&self, _namespace: &str, _pvc: &str) -> Result<(String, bool)> {
        bail!(WHY)
    }

    async fn service_ports(&self, _namespace: &str, _service: &str) -> Result<Vec<u16>> {
        bail!(WHY)
    }

    async fn connect_service(
        &self,
        _namespace: &str,
        _service: &str,
        _port: u16,
    ) -> Result<Box<dyn Duplex>> {
        bail!(WHY)
    }

    async fn connect(&self, _namespace: &str, _pod: &str, _port: u16) -> Result<Box<dyn Duplex>> {
        bail!(WHY)
    }

    async fn trigger(&self, _cronjob: &ObjectRef) -> Result<String> {
        bail!(WHY)
    }

    async fn rollback_plan(&self, _deployment: &ObjectRef) -> Result<Rollback> {
        bail!(WHY)
    }

    async fn rollback(&self, _deployment: &ObjectRef, _plan: &Rollback) -> Result<()> {
        bail!(WHY)
    }

    async fn helm_rollback_plan(&self, _: &str, _: &str, _: i64) -> Result<HelmRollback> {
        bail!(WHY)
    }

    async fn helm_rollback(&self, _: &str, _: &str, _: &HelmRollback) -> Result<()> {
        bail!(WHY)
    }

    async fn cordon(&self, _node: &str, _on: bool) -> Result<()> {
        bail!(WHY)
    }

    async fn drain(&self, _node: &str) -> Result<String> {
        bail!(WHY)
    }

    async fn scale(&self, _object: &ObjectRef, _replicas: u32) -> Result<()> {
        bail!(WHY)
    }
}
