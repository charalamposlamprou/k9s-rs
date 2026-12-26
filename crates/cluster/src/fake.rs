//! An in-memory cluster for tests and snapshots. Tables and logs are set up
//! front; tests push further watch and log events while streams are open.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use async_trait::async_trait;
use futures::StreamExt;
use futures::stream::{self, BoxStream};
use tokio::sync::broadcast;
use tokio_stream::wrappers::BroadcastStream;

use model::feed::{ClusterInfo, LogEvent, LogRequest, ObjectRef, Usage, WatchEvent};
use model::kinds::KindInfo;
use model::table::Row;

use crate::Cluster;

#[derive(Clone, Default)]
pub struct FakeCluster {
    state: Arc<Mutex<State>>,
}

#[derive(Default)]
struct State {
    info: ClusterInfo,
    kinds: Vec<KindInfo>,
    /// By qualified kind name.
    tables: HashMap<String, (Vec<String>, Vec<Row>)>,
    watchers: HashMap<String, broadcast::Sender<WatchEvent>>,
    texts: HashMap<ObjectRef, String>,
    yamls: HashMap<ObjectRef, String>,
    containers: HashMap<(String, String), Vec<String>>,
    /// By (namespace, pod, container).
    logs: HashMap<(String, String, String), Vec<String>>,
    log_senders: HashMap<(String, String, String), broadcast::Sender<LogEvent>>,
    usage: Option<Usage>,
    watch_calls: Vec<(String, Option<String>)>,
}

impl FakeCluster {
    pub fn new() -> Self {
        Self::default()
    }

    fn with(self, f: impl FnOnce(&mut State)) -> Self {
        f(&mut self.state.lock().unwrap());
        self
    }

    pub fn with_info(self, info: ClusterInfo) -> Self {
        self.with(|s| s.info = info)
    }

    pub fn with_kinds(self, kinds: Vec<KindInfo>) -> Self {
        self.with(|s| s.kinds = kinds)
    }

    pub fn with_table(self, kind: &str, columns: &[&str], rows: Vec<Row>) -> Self {
        let columns = columns.iter().map(|c| c.to_string()).collect();
        self.with(|s| {
            s.tables.insert(kind.to_string(), (columns, rows));
        })
    }

    pub fn with_describe(self, object: ObjectRef, text: &str) -> Self {
        self.with(|s| {
            s.texts.insert(object, text.to_string());
        })
    }

    pub fn with_yaml(self, object: ObjectRef, text: &str) -> Self {
        self.with(|s| {
            s.yamls.insert(object, text.to_string());
        })
    }

    pub fn with_containers(self, namespace: &str, pod: &str, containers: &[&str]) -> Self {
        let list = containers.iter().map(|c| c.to_string()).collect();
        self.with(|s| {
            s.containers.insert((namespace.into(), pod.into()), list);
        })
    }

    pub fn with_logs(self, namespace: &str, pod: &str, container: &str, lines: &[&str]) -> Self {
        let lines = lines.iter().map(|l| l.to_string()).collect();
        self.with(|s| {
            s.logs
                .insert((namespace.into(), pod.into(), container.into()), lines);
        })
    }

    pub fn with_usage(self, usage: Usage) -> Self {
        self.with(|s| s.usage = Some(usage))
    }

    /// Sends `event` to every open watch on `kind`.
    pub fn push(&self, kind: &str, event: WatchEvent) {
        if let Some(tx) = self.state.lock().unwrap().watchers.get(kind) {
            let _ = tx.send(event);
        }
    }

    /// Sends `event` to open log streams of a container.
    pub fn push_log(&self, namespace: &str, pod: &str, container: &str, event: LogEvent) {
        let key = (
            namespace.to_string(),
            pod.to_string(),
            container.to_string(),
        );
        if let Some(tx) = self.state.lock().unwrap().log_senders.get(&key) {
            let _ = tx.send(event);
        }
    }

    /// Every `watch` call so far, as (kind, namespace).
    pub fn watch_calls(&self) -> Vec<(String, Option<String>)> {
        self.state.lock().unwrap().watch_calls.clone()
    }
}

fn in_namespace(row: &Row, namespace: Option<&str>) -> bool {
    namespace.is_none_or(|ns| row.namespace.as_deref() == Some(ns))
}

#[async_trait]
impl Cluster for FakeCluster {
    async fn info(&self) -> Result<ClusterInfo> {
        Ok(self.state.lock().unwrap().info.clone())
    }

    async fn discover(&self) -> Result<Vec<KindInfo>> {
        Ok(self.state.lock().unwrap().kinds.clone())
    }

    fn watch(&self, kind: &KindInfo, namespace: Option<&str>) -> BoxStream<'static, WatchEvent> {
        let key = kind.qualified();
        let mut s = self.state.lock().unwrap();
        s.watch_calls
            .push((key.clone(), namespace.map(String::from)));
        let (columns, rows) = s.tables.get(&key).cloned().unwrap_or_default();
        let rx = s
            .watchers
            .entry(key)
            .or_insert_with(|| broadcast::channel(256).0)
            .subscribe();
        let ns = namespace.map(String::from);
        let rows = rows
            .into_iter()
            .filter(|r| in_namespace(r, ns.as_deref()))
            .collect();
        let first = stream::iter([WatchEvent::Columns(columns), WatchEvent::Replace(rows)]);
        let rest = BroadcastStream::new(rx).filter_map(move |e| {
            let ns = ns.clone();
            async move {
                match e.ok()? {
                    WatchEvent::Replace(rows) => Some(WatchEvent::Replace(
                        rows.into_iter()
                            .filter(|r| in_namespace(r, ns.as_deref()))
                            .collect(),
                    )),
                    WatchEvent::Changes { upserts, deletes } => Some(WatchEvent::Changes {
                        upserts: upserts
                            .into_iter()
                            .filter(|r| in_namespace(r, ns.as_deref()))
                            .collect(),
                        deletes,
                    }),
                    other => Some(other),
                }
            }
        });
        first.chain(rest).boxed()
    }

    async fn describe(&self, object: &ObjectRef) -> Result<String> {
        let s = self.state.lock().unwrap();
        s.texts
            .get(object)
            .cloned()
            .ok_or_else(|| anyhow!("{} not found", object.name))
    }

    async fn yaml(&self, object: &ObjectRef, _decode: bool) -> Result<String> {
        let s = self.state.lock().unwrap();
        s.yamls
            .get(object)
            .cloned()
            .ok_or_else(|| anyhow!("{} not found", object.name))
    }

    async fn containers(&self, namespace: &str, pod: &str) -> Result<Vec<String>> {
        let s = self.state.lock().unwrap();
        Ok(s.containers
            .get(&(namespace.into(), pod.into()))
            .cloned()
            .unwrap_or_default())
    }

    fn logs(&self, request: LogRequest) -> BoxStream<'static, LogEvent> {
        let mut s = self.state.lock().unwrap();
        let container = request.container.clone().unwrap_or_default();
        let key = (request.namespace.clone(), request.pod.clone(), container);
        let mut lines = s.logs.get(&key).cloned().unwrap_or_default();
        if let Some(tail) = request.tail {
            let skip = lines.len().saturating_sub(tail.max(0) as usize);
            lines.drain(..skip);
        }
        let first = stream::iter([LogEvent::Lines(lines)]);
        if !request.follow {
            return first.chain(stream::iter([LogEvent::Ended])).boxed();
        }
        let rx = s
            .log_senders
            .entry(key)
            .or_insert_with(|| broadcast::channel(256).0)
            .subscribe();
        first
            .chain(BroadcastStream::new(rx).filter_map(|e| async move { e.ok() }))
            .boxed()
    }

    async fn usage(&self) -> Result<Option<Usage>> {
        Ok(self.state.lock().unwrap().usage)
    }
}

/// Kinds of a plain cluster, for tests.
pub fn builtin_kinds() -> Vec<KindInfo> {
    let all = [
        "get", "list", "watch", "create", "update", "patch", "delete",
    ];
    let k =
        |group: &str, version: &str, kind: &str, plural: &str, short: &[&str], namespaced: bool| {
            KindInfo {
                group: group.into(),
                version: version.into(),
                kind: kind.into(),
                plural: plural.into(),
                short_names: short.iter().map(|s| s.to_string()).collect(),
                namespaced,
                verbs: all.iter().map(|v| v.to_string()).collect(),
            }
        };
    vec![
        k("", "v1", "Pod", "pods", &["po"], true),
        k("", "v1", "Service", "services", &["svc"], true),
        k("", "v1", "ConfigMap", "configmaps", &["cm"], true),
        k("", "v1", "Secret", "secrets", &[], true),
        k("", "v1", "Event", "events", &["ev"], true),
        k("", "v1", "Namespace", "namespaces", &["ns"], false),
        k("", "v1", "Node", "nodes", &["no"], false),
        k("apps", "v1", "Deployment", "deployments", &["deploy"], true),
        k("apps", "v1", "StatefulSet", "statefulsets", &["sts"], true),
        k("batch", "v1", "Job", "jobs", &[], true),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pod(ns: &str, name: &str) -> Row {
        Row::new(
            format!("uid-{name}"),
            Some(ns.into()),
            name,
            vec![name.into(), "Running".into()],
        )
    }

    fn pods_kind() -> KindInfo {
        builtin_kinds()
            .into_iter()
            .find(|k| k.plural == "pods")
            .unwrap()
    }

    fn fake() -> FakeCluster {
        FakeCluster::new().with_kinds(builtin_kinds()).with_table(
            "pods",
            &["NAME", "STATUS"],
            vec![pod("shop", "web"), pod("kube-system", "dns")],
        )
    }

    #[tokio::test]
    async fn a_watch_sends_columns_then_the_list_in_its_namespace() {
        let f = fake();
        let mut w = f.watch(&pods_kind(), Some("shop"));
        assert_eq!(
            w.next().await,
            Some(WatchEvent::Columns(vec!["NAME".into(), "STATUS".into()]))
        );
        assert_eq!(
            w.next().await,
            Some(WatchEvent::Replace(vec![pod("shop", "web")]))
        );
        assert_eq!(
            f.watch_calls(),
            [("pods".to_string(), Some("shop".to_string()))]
        );
    }

    #[tokio::test]
    async fn pushed_changes_reach_open_watches_filtered_by_namespace() {
        let f = fake();
        let mut w = f.watch(&pods_kind(), Some("shop"));
        w.next().await;
        w.next().await;
        f.push(
            "pods",
            WatchEvent::Changes {
                upserts: vec![pod("shop", "api"), pod("other", "x")],
                deletes: vec![],
            },
        );
        f.push("pods", WatchEvent::Stale("connection reset".into()));
        assert_eq!(
            w.next().await,
            Some(WatchEvent::Changes {
                upserts: vec![pod("shop", "api")],
                deletes: vec![]
            })
        );
        assert_eq!(
            w.next().await,
            Some(WatchEvent::Stale("connection reset".into()))
        );
    }

    #[tokio::test]
    async fn logs_honour_tail_and_end_when_not_following() {
        let f = FakeCluster::new().with_logs("shop", "web", "app", &["a", "b", "c"]);
        let req = LogRequest {
            namespace: "shop".into(),
            pod: "web".into(),
            container: Some("app".into()),
            tail: Some(2),
            ..LogRequest::default()
        };
        let got: Vec<_> = f.logs(req).collect().await;
        assert_eq!(
            got,
            [
                LogEvent::Lines(vec!["b".into(), "c".into()]),
                LogEvent::Ended
            ]
        );
    }

    #[tokio::test]
    async fn followed_logs_get_pushed_lines() {
        let f = FakeCluster::new().with_logs("shop", "web", "app", &["a"]);
        let req = LogRequest {
            namespace: "shop".into(),
            pod: "web".into(),
            container: Some("app".into()),
            follow: true,
            ..LogRequest::default()
        };
        let mut s = f.logs(req);
        assert_eq!(s.next().await, Some(LogEvent::Lines(vec!["a".into()])));
        f.push_log("shop", "web", "app", LogEvent::Lines(vec!["b".into()]));
        assert_eq!(s.next().await, Some(LogEvent::Lines(vec!["b".into()])));
    }

    #[tokio::test]
    async fn missing_objects_are_errors() {
        let obj = ObjectRef {
            kind: "pods".into(),
            namespace: Some("shop".into()),
            name: "nope".into(),
        };
        assert!(fake().describe(&obj).await.is_err());
    }
}
