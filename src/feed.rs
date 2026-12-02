//! Turns a watch into table snapshots, off the UI thread.
//!
//! Objects become [`Row`](crate::model::row::Row)s here, as they arrive, and
//! the full objects are dropped: a table of 5k pods holds 5k small rows, not
//! 5k pod specs. A burst of changes (a rollout, a big namespace deleted) is
//! collapsed into at most one snapshot per [`DEBOUNCE`].

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use futures::stream::BoxStream;
use kube::core::DynamicObject;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;

use crate::app::{AppEvent, ViewId};
use crate::cluster::WatchEvent;
use crate::model::columns::ColumnSet;
use crate::model::row::RowRef;

pub const DEBOUNCE: Duration = Duration::from_millis(100);

fn key(obj: &DynamicObject) -> String {
    let m = &obj.metadata;
    m.uid.clone().unwrap_or_else(|| {
        format!("{}/{}", m.namespace.as_deref().unwrap_or_default(), m.name.as_deref().unwrap_or_default())
    })
}

fn changed(deadline: &mut Option<Instant>, ready: bool) {
    if ready && deadline.is_none() {
        *deadline = Some(Instant::now() + DEBOUNCE);
    }
}

/// Runs until the stream ends or the UI goes away.
pub async fn run(
    view: ViewId,
    mut events: BoxStream<'static, WatchEvent>,
    columns: Arc<ColumnSet>,
    tx: UnboundedSender<AppEvent>,
) {
    // By object (uid); most objects make one row, a pod's containers several.
    let mut rows: HashMap<String, Vec<RowRef>> = HashMap::new();
    // Rows of a (re)list in progress; they replace `rows` on InitDone.
    let mut relist: Option<HashMap<String, Vec<RowRef>>> = None;
    let mut ready = false;
    // Set by the first change after a snapshot; everything that arrives
    // until then goes out together.
    let mut deadline: Option<Instant> = None;

    let project = |obj: &DynamicObject| columns.rows(obj).into_iter().map(Arc::new).collect::<Vec<RowRef>>();
    let send = |rows: &HashMap<String, Vec<RowRef>>| {
        let snapshot: Vec<RowRef> = rows.values().flatten().cloned().collect();
        tx.send(AppEvent::Rows { view, rows: snapshot }).is_ok()
    };

    loop {
        let flush_at = deadline.unwrap_or_else(Instant::now);
        tokio::select! {
            biased;
            event = events.next() => {
                let Some(event) = event else { break };
                match event {
                    WatchEvent::Init => relist = Some(HashMap::new()),
                    WatchEvent::InitApply(obj) => {
                        relist.get_or_insert_with(HashMap::new).insert(key(&obj), project(&obj));
                    }
                    WatchEvent::InitDone => {
                        rows = relist.take().unwrap_or_default();
                        ready = true;
                        deadline = None;
                        // The first screenful shouldn't wait for the debounce.
                        if !send(&rows) {
                            break;
                        }
                    }
                    WatchEvent::Apply(obj) => {
                        rows.insert(key(&obj), project(&obj));
                        changed(&mut deadline, ready);
                    }
                    WatchEvent::Delete(obj) => {
                        if rows.remove(&key(&obj)).is_some() {
                            changed(&mut deadline, ready);
                        }
                    }
                    WatchEvent::Error(error) => {
                        if tx.send(AppEvent::WatchError { view, error }).is_err() {
                            break;
                        }
                    }
                }
            }
            _ = tokio::time::sleep_until(flush_at), if deadline.is_some() => {
                deadline = None;
                if !send(&rows) {
                    break;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::registry::Registry;
    use futures::stream;
    use serde_json::json;
    use tokio::sync::mpsc;

    fn cm(name: &str) -> DynamicObject {
        serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "ServiceAccount",
            "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}")}
        }))
        .unwrap()
    }

    fn columns() -> Arc<ColumnSet> {
        Arc::new(ColumnSet::for_kind(Registry::builtin().lookup("sa").unwrap()))
    }

    fn names(ev: AppEvent) -> Vec<String> {
        let AppEvent::Rows { rows, .. } = ev else { panic!("expected rows, got {ev:?}") };
        let mut n: Vec<_> = rows.iter().map(|r| r.name.clone()).collect();
        n.sort();
        n
    }

    #[tokio::test(start_paused = true)]
    async fn initial_list_is_sent_at_once_then_bursts_are_batched() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (etx, erx) = mpsc::unbounded_channel();
        let events = stream::unfold(erx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) }).boxed();
        let task = tokio::spawn(run(1, events, columns(), tx));

        for e in
            [WatchEvent::Init, WatchEvent::InitApply(cm("a")), WatchEvent::InitApply(cm("b")), WatchEvent::InitDone]
        {
            etx.send(e).unwrap();
        }
        assert_eq!(names(rx.recv().await.unwrap()), vec!["a", "b"]);

        // 50 changes in a burst arrive as one snapshot.
        for i in 0..50 {
            etx.send(WatchEvent::Apply(cm(&format!("n{i:02}")))).unwrap();
        }
        etx.send(WatchEvent::Delete(cm("a"))).unwrap();
        let snap = names(rx.recv().await.unwrap());
        assert_eq!(snap.len(), 51);
        assert!(!snap.contains(&"a".to_string()));
        tokio::time::sleep(DEBOUNCE * 3).await;
        assert!(rx.try_recv().is_err(), "no further snapshot without changes");

        // A relist replaces everything.
        for e in [WatchEvent::Init, WatchEvent::InitApply(cm("z")), WatchEvent::InitDone] {
            etx.send(e).unwrap();
        }
        assert_eq!(names(rx.recv().await.unwrap()), vec!["z"]);

        etx.send(WatchEvent::Error("forbidden".into())).unwrap();
        assert!(matches!(rx.recv().await.unwrap(), AppEvent::WatchError { error, .. } if error == "forbidden"));
        drop(etx);
        task.await.unwrap();
    }
}
