//! Turns a watch into table snapshots, off the UI thread.
//!
//! Objects become [`Row`](crate::model::row::Row)s here, as they arrive, and
//! the full objects are dropped: a table of 5k pods holds 5k small rows, not
//! 5k pod specs. A burst of changes (a rollout, a big namespace deleted) is
//! collapsed into at most one snapshot per [`DEBOUNCE`].

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use kube::core::DynamicObject;
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::Instant;

pub mod history;

use crate::app::{AppEvent, ViewId};
use crate::cluster::{LIST_PAGE, WatchEvent};
use crate::model::age;
use crate::model::argo::{RolloutSummary, Rollouts, rollout_summary};
use crate::model::columns::ColumnSet;
use crate::model::row::RowRef;

/// Whether a watch is delivering. The table keeps its last rows while
/// reconnecting; the badge says they may be stale.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WatchHealth {
    Live,
    /// `unreachable`: a transport failure (nothing answered), as opposed to
    /// an answer that says no (forbidden, not found).
    Reconnecting {
        since: i64,
        error: String,
        unreachable: bool,
    },
    /// The server refused the list (HTTP 403): there's nothing to show,
    /// and nothing is wrong with the connection. `message` is the server's.
    Forbidden {
        message: String,
    },
}

/// Whether a watch error means nothing answered, rather than the server
/// refusing (a namespace-scoped user's `-A` is forbidden, not unreachable).
fn is_transport_failure(error: &str) -> bool {
    const ANSWERS: [&str; 4] = ["forbidden", "unauthorized", "notfound", "not found"];
    let lower = error.to_lowercase();
    // Status codes count only as whole numbers, not inside a port like :50403.
    let status = ["401", "403", "404"].iter().any(|code| {
        lower.match_indices(code).any(|(i, _)| {
            let before = lower[..i].chars().next_back();
            let after = lower[i + 3..].chars().next();
            let joined = |c: Option<char>| c.is_some_and(|c| c.is_ascii_digit() || c == '.' || c == ':');
            !joined(before) && !joined(after)
        })
    });
    !status && !ANSWERS.iter().any(|a| lower.contains(a))
}

/// Why a watch isn't delivering, as last sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Down {
    Failing,
    Forbidden,
}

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

/// `events`, pulled on a task of their own up to `ahead` events before they
/// are taken, so a list's next page is fetched while this one is projected
/// rather than after. With `ahead` a page, about two pages are held at once:
/// the one waiting here and the one the watch is decoding. Dropping the
/// stream stops the task, and the watch; a panic in the watch ends the
/// stream, and is logged.
pub fn read_ahead<T: Send + 'static>(mut events: BoxStream<'static, T>, ahead: usize) -> BoxStream<'static, T> {
    let (tx, rx) = tokio::sync::mpsc::channel(ahead);
    let pull = async move {
        while let Some(event) = events.next().await {
            if tx.send(event).await.is_err() {
                break;
            }
        }
    };
    let pull = tokio::spawn(async move {
        if let Err(panic) = std::panic::AssertUnwindSafe(pull).catch_unwind().await {
            let why = panic
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_default();
            tracing::error!("watch read-ahead stopped: {why}");
        }
    });
    let stop = AbortOnDrop(pull);
    futures::stream::unfold((rx, stop), |(mut rx, stop)| async move { rx.recv().await.map(|e| (e, (rx, stop))) })
        .boxed()
}

/// Aborts the task when dropped.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Runs until the stream ends or the UI goes away. Events are read ahead
/// ([`read_ahead`]) while rows are projected.
pub async fn run(
    view: ViewId,
    events: BoxStream<'static, WatchEvent>,
    columns: Arc<ColumnSet>,
    tx: UnboundedSender<AppEvent>,
) {
    let mut events = read_ahead(events, LIST_PAGE as usize);
    // By object (uid); most objects make one row, a pod's containers several.
    let mut rows: HashMap<String, Vec<RowRef>> = HashMap::new();
    // Rows of a (re)list in progress; they replace `rows` on InitDone.
    let mut relist: Option<HashMap<String, Vec<RowRef>>> = None;
    let mut ready = false;
    // Set by the first change after a snapshot; everything that arrives
    // until then goes out together.
    let mut deadline: Option<Instant> = None;
    // Starts live: nothing is sent until the first error. Health is sent
    // once per change of state, so a retrying watch isn't resent each time.
    let mut down: Option<Down> = None;

    let project = |obj: &DynamicObject| columns.rows(obj).into_iter().map(Arc::new).collect::<Vec<RowRef>>();
    // `relist`: a whole (re)list, as opposed to live changes since the last send.
    let send = |rows: &HashMap<String, Vec<RowRef>>, relist: bool| {
        let snapshot: Vec<RowRef> = rows.values().flatten().cloned().collect();
        tx.send(AppEvent::Rows { view, rows: snapshot, relist, at: std::time::Instant::now() }).is_ok()
    };

    let health = |health: WatchHealth| tx.send(AppEvent::WatchHealth { view, health }).is_ok();

    loop {
        let flush_at = deadline.unwrap_or_else(Instant::now);
        tokio::select! {
            biased;
            event = events.next() => {
                let Some(event) = event else { break };
                // Anything but an error means the watch is delivering again.
                if down.is_some() && !matches!(event, WatchEvent::Error(_) | WatchEvent::Forbidden(_) | WatchEvent::Init) {
                    down = None;
                    if !health(WatchHealth::Live) {
                        break;
                    }
                }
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
                        if !send(&rows, true) {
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
                        // Once per outage; the first error is the telling one.
                        if down != Some(Down::Failing) {
                            down = Some(Down::Failing);
                            let unreachable = is_transport_failure(&error);
                            if !health(WatchHealth::Reconnecting { since: age::now(), error, unreachable }) {
                                break;
                            }
                        }
                    }
                    WatchEvent::Forbidden(message) => {
                        if down != Some(Down::Forbidden) {
                            down = Some(Down::Forbidden);
                            if !health(WatchHealth::Forbidden { message }) {
                                break;
                            }
                        }
                    }
                }
            }
            _ = tokio::time::sleep_until(flush_at), if deadline.is_some() => {
                deadline = None;
                if !send(&rows, false) {
                    break;
                }
            }
        }
    }
}

/// How many pods are scheduled on each node, for `:nodes`' PODS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PodCounts {
    /// Until the pod list is in.
    Loading,
    /// By node name; a node with none isn't there.
    Counted(HashMap<String, usize>),
    /// The pod watch is refused: there's no knowing.
    Forbidden,
}

/// Where a pod counts: the node it is scheduled on, finished or not, as
/// `enter` on the node lists it.
fn counted_on(obj: &DynamicObject) -> Option<String> {
    obj.data.pointer("/spec/nodeName").and_then(|n| n.as_str()).filter(|n| !n.is_empty()).map(str::to_owned)
}

/// Records where `obj` counts; whether that changed anything.
fn place(on: &mut HashMap<String, String>, obj: &DynamicObject) -> bool {
    let k = key(obj);
    match counted_on(obj) {
        Some(node) => on.insert(k, node.clone()).as_ref() != Some(&node),
        None => on.remove(&k).is_some(),
    }
}

/// Counts the pods of a watch by node, sending [`AppEvent::PodCounts`] for
/// `view`: at once after a (re)list, then at most once per [`DEBOUNCE`].
/// Only a pod's key and node are kept, never the pod. Runs until the
/// stream ends or the UI goes away.
pub async fn count_pods(view: ViewId, mut events: BoxStream<'static, WatchEvent>, tx: UnboundedSender<AppEvent>) {
    // The node each counted pod is on, by key.
    let mut on: HashMap<String, String> = HashMap::new();
    let mut relist: Option<HashMap<String, String>> = None;
    let mut ready = false;
    let mut deadline: Option<Instant> = None;
    let mut forbidden = false;

    let send = |on: &HashMap<String, String>| {
        let mut counts: HashMap<String, usize> = HashMap::new();
        for node in on.values() {
            *counts.entry(node.clone()).or_default() += 1;
        }
        tx.send(AppEvent::PodCounts { view, counts: PodCounts::Counted(counts) }).is_ok()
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
                        place(relist.get_or_insert_with(HashMap::new), &obj);
                    }
                    WatchEvent::InitDone => {
                        on = relist.take().unwrap_or_default();
                        (ready, forbidden, deadline) = (true, false, None);
                        if !send(&on) {
                            break;
                        }
                    }
                    WatchEvent::Apply(obj) => {
                        // Delivering again after a refusal: the counts go out.
                        if place(&mut on, &obj) || std::mem::take(&mut forbidden) {
                            changed(&mut deadline, ready);
                        }
                    }
                    WatchEvent::Delete(obj) => {
                        if on.remove(&key(&obj)).is_some() || std::mem::take(&mut forbidden) {
                            changed(&mut deadline, ready);
                        }
                    }
                    // The watcher retries; the last counts stand meanwhile.
                    WatchEvent::Error(_) => {}
                    WatchEvent::Forbidden(_) => {
                        if !forbidden {
                            forbidden = true;
                            deadline = None;
                            if tx.send(AppEvent::PodCounts { view, counts: PodCounts::Forbidden }).is_err() {
                                break;
                            }
                        }
                    }
                }
            }
            _ = tokio::time::sleep_until(flush_at), if deadline.is_some() => {
                deadline = None;
                if !send(&on) {
                    break;
                }
            }
        }
    }
}

/// How long a failing Rollouts watch keeps what it read: about twice the
/// watcher's longest wait between retries. Past it, the progress shown
/// might be stale, so it goes, and the watch starts over.
pub const ROLLOUTS_GRACE: Duration = Duration::from_secs(10);

/// Reads the Rollouts in `namespace` for an app's resources view, from
/// the streams `watch` opens, sending [`AppEvent::Rollouts`] for `view`:
/// once listed, then at most once per [`DEBOUNCE`]. Only their summaries
/// are kept. Never a stale step: a refused watch drops what it read at
/// once, a failing one after [`ROLLOUTS_GRACE`] without delivering, and
/// the rows keep Argo CD's message. Either way the watch is opened again
/// once the grace is up (no sooner, so a refusal costs one list per grace),
/// so it lists afresh: a watcher that resumed would never resend a Rollout
/// that hasn't changed. Runs until the UI goes away.
pub async fn read_rollouts<W>(view: ViewId, namespace: String, watch: W, tx: UnboundedSender<AppEvent>)
where
    W: Fn() -> BoxStream<'static, WatchEvent>,
{
    // By object (uid): where it is, and what was read of it.
    type Read = HashMap<String, ((String, String), RolloutSummary)>;
    let mut events = watch();
    let mut read = Read::new();
    let mut relist: Option<Read> = None;
    let mut ready = false;
    let mut deadline: Option<Instant> = None;
    // While failing or refused: when what was read goes and the watch
    // starts over. Only delivering clears it; a (re)list starting doesn't,
    // as it may fail again.
    let mut grace: Option<Instant> = None;
    let entry = |obj: &DynamicObject| {
        let m = &obj.metadata;
        let at = (m.namespace.clone().unwrap_or_default(), m.name.clone().unwrap_or_default());
        (key(obj), (at, rollout_summary(obj)))
    };
    let send = |read: &Read| {
        let rollouts: Rollouts = read.values().cloned().collect();
        tx.send(AppEvent::Rollouts { view, namespace: namespace.clone(), rollouts }).is_ok()
    };
    // Drops what was read; whether the UI is still there.
    let drop_read = |read: &mut Read, deadline: &mut Option<Instant>| {
        let pending = deadline.take().is_some();
        let had = !read.is_empty();
        read.clear();
        !(had || pending) || send(read)
    };

    loop {
        let flush_at = deadline.unwrap_or_else(Instant::now);
        let expire_at = grace.unwrap_or_else(Instant::now);
        tokio::select! {
            biased;
            event = events.next() => {
                let Some(event) = event else { break };
                match event {
                    WatchEvent::Init => relist = Some(Read::new()),
                    WatchEvent::InitApply(obj) => {
                        let (k, v) = entry(&obj);
                        relist.get_or_insert_with(Read::new).insert(k, v);
                    }
                    WatchEvent::InitDone => {
                        read = relist.take().unwrap_or_default();
                        (ready, deadline, grace) = (true, None, None);
                        if !send(&read) {
                            break;
                        }
                    }
                    WatchEvent::Apply(obj) => {
                        grace = None;
                        let (k, v) = entry(&obj);
                        if read.insert(k, v.clone()) != Some(v) {
                            changed(&mut deadline, ready);
                        }
                    }
                    WatchEvent::Delete(obj) => {
                        grace = None;
                        if read.remove(&key(&obj)).is_some() {
                            changed(&mut deadline, ready);
                        }
                    }
                    WatchEvent::Error(_) => {
                        grace.get_or_insert_with(|| Instant::now() + ROLLOUTS_GRACE);
                    }
                    WatchEvent::Forbidden(_) => {
                        grace.get_or_insert_with(|| Instant::now() + ROLLOUTS_GRACE);
                        if !drop_read(&mut read, &mut deadline) {
                            break;
                        }
                    }
                }
            }
            _ = tokio::time::sleep_until(expire_at), if grace.is_some() => {
                grace = None;
                if !drop_read(&mut read, &mut deadline) {
                    break;
                }
                (events, relist) = (watch(), None);
            }
            _ = tokio::time::sleep_until(flush_at), if deadline.is_some() => {
                deadline = None;
                if !send(&read) {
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
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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

    /// The names in a snapshot, and whether it was a (re)list.
    fn listed(ev: AppEvent) -> (Vec<String>, bool) {
        let AppEvent::Rows { relist, .. } = &ev else { panic!("expected rows, got {ev:?}") };
        let relist = *relist;
        (names(ev), relist)
    }

    /// A source that counts what was pulled from it, and says when dropped.
    fn counted(n: usize) -> (BoxStream<'static, usize>, Arc<AtomicUsize>, Arc<AtomicBool>) {
        struct Dropped(Arc<AtomicBool>);
        impl Drop for Dropped {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let pulled = Arc::new(AtomicUsize::new(0));
        let dropped = Arc::new(AtomicBool::new(false));
        let (p, guard) = (pulled.clone(), Dropped(dropped.clone()));
        let source = stream::iter(0..n)
            .map(move |i| {
                let _ = &guard;
                p.fetch_add(1, Ordering::SeqCst);
                i
            })
            .chain(stream::pending())
            .boxed();
        (source, pulled, dropped)
    }

    #[tokio::test]
    async fn the_next_events_are_pulled_before_they_are_taken() {
        let (source, pulled, _) = counted(10);
        let mut events = read_ahead(source, 4);
        // Nothing taken yet; the task fills what it holds, plus the one it waits to hand over.
        while pulled.load(Ordering::SeqCst) < 5 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(pulled.load(Ordering::SeqCst), 5);
        // In order, and the rest follows as they are taken.
        let got: Vec<usize> = events.by_ref().take(10).collect().await;
        assert_eq!(got, (0..10).collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn dropping_the_read_ahead_stops_the_watch() {
        let (source, _, dropped) = counted(1);
        let mut events = read_ahead(source, 4);
        assert_eq!(events.next().await, Some(0));
        // The source now waits forever, as an idle watch does.
        drop(events);
        for _ in 0..100 {
            if dropped.load(Ordering::SeqCst) {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("the source outlived its reader");
    }

    #[tokio::test]
    async fn a_panicking_watch_ends_the_read_ahead() {
        let source = stream::iter([1, 2]).map(|i| if i == 2 { panic!("watch bug") } else { i }).boxed();
        let got: Vec<i32> = read_ahead(source, 4).collect().await;
        assert_eq!(got, [1]);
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
        assert_eq!(listed(rx.recv().await.unwrap()), (vec!["a".into(), "b".into()], true), "the list is a relist");

        // 50 changes in a burst arrive as one snapshot.
        for i in 0..50 {
            etx.send(WatchEvent::Apply(cm(&format!("n{i:02}")))).unwrap();
        }
        etx.send(WatchEvent::Delete(cm("a"))).unwrap();
        let (snap, relist) = listed(rx.recv().await.unwrap());
        assert!(!relist, "live changes are not a relist, so they highlight");
        assert_eq!(snap.len(), 51);
        assert!(!snap.contains(&"a".to_string()));
        tokio::time::sleep(DEBOUNCE * 3).await;
        assert!(rx.try_recv().is_err(), "no further snapshot without changes");

        // A relist replaces everything.
        for e in [WatchEvent::Init, WatchEvent::InitApply(cm("z")), WatchEvent::InitDone] {
            etx.send(e).unwrap();
        }
        assert_eq!(listed(rx.recv().await.unwrap()), (vec!["z".into()], true), "a relist never highlights");

        drop(etx);
        task.await.unwrap();
    }

    fn health_of(ev: AppEvent) -> WatchHealth {
        let AppEvent::WatchHealth { health, .. } = ev else { panic!("expected health, got {ev:?}") };
        health
    }

    #[test]
    fn only_transport_failures_are_unreachable() {
        assert!(is_transport_failure("connection refused"));
        assert!(is_transport_failure("timed out"));
        for e in ["pods is forbidden: User \"x\" cannot list", "Unauthorized", "ApiError: 404", "NotFound", "403"] {
            assert!(!is_transport_failure(e), "{e}");
        }
    }

    #[test]
    fn a_port_number_is_not_a_status_code() {
        assert!(is_transport_failure("tcp connect error: 10.0.0.1:50403: connection refused"));
        assert!(is_transport_failure("dial 127.0.0.1:4040 refused"));
        for e in ["took 1.404s", "v10.403.1 down", "127.0.0.1:50403 refused", "host:403 refused", "dial 1:403"] {
            assert!(is_transport_failure(e), "{e}");
        }
        for e in ["forbidden (403).", "code 403,", "ApiError: 404", "status=401"] {
            assert!(!is_transport_failure(e), "{e}");
        }
        assert!(!is_transport_failure("HTTP status 403"));
        assert!(!is_transport_failure("ApiError: 404, reason"));
    }

    #[tokio::test(start_paused = true)]
    async fn a_forbidden_watch_says_no_access_and_recovers() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (etx, erx) = mpsc::unbounded_channel();
        let events = stream::unfold(erx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) }).boxed();
        let task = tokio::spawn(run(1, events, columns(), tx));

        etx.send(WatchEvent::Forbidden("pods is forbidden: User \"x\" cannot list".into())).unwrap();
        etx.send(WatchEvent::Forbidden("pods is forbidden: again".into())).unwrap();
        assert_eq!(
            health_of(rx.recv().await.unwrap()),
            WatchHealth::Forbidden { message: "pods is forbidden: User \"x\" cannot list".into() }
        );
        // Then the network goes too: that's a different state.
        etx.send(WatchEvent::Error("connection refused".into())).unwrap();
        assert!(matches!(health_of(rx.recv().await.unwrap()), WatchHealth::Reconnecting { unreachable: true, .. }));
        // Access granted: the list comes through and the table is live.
        for e in [WatchEvent::Init, WatchEvent::InitApply(cm("a")), WatchEvent::InitDone] {
            etx.send(e).unwrap();
        }
        assert_eq!(health_of(rx.recv().await.unwrap()), WatchHealth::Live);
        assert_eq!(names(rx.recv().await.unwrap()), vec!["a"]);

        drop(etx);
        task.await.unwrap();
        assert!(rx.try_recv().is_err(), "the second refusal was not resent");
    }

    #[tokio::test(start_paused = true)]
    async fn health_flips_on_error_and_back() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (etx, erx) = mpsc::unbounded_channel();
        let events = stream::unfold(erx, |mut rx| async move { rx.recv().await.map(|e| (e, rx)) }).boxed();
        let task = tokio::spawn(run(1, events, columns(), tx));

        for e in [WatchEvent::Init, WatchEvent::InitApply(cm("a")), WatchEvent::InitDone] {
            etx.send(e).unwrap();
        }
        // Live is implicit: the first message is rows, not health.
        assert_eq!(names(rx.recv().await.unwrap()), vec!["a"]);

        etx.send(WatchEvent::Error("connection refused".into())).unwrap();
        etx.send(WatchEvent::Error("connection refused".into())).unwrap();
        assert!(matches!(
            health_of(rx.recv().await.unwrap()),
            WatchHealth::Reconnecting { error, unreachable: true, .. } if error == "connection refused"
        ));

        // The retry's relist, then back to live.
        for e in [WatchEvent::Init, WatchEvent::InitApply(cm("b")), WatchEvent::InitDone] {
            etx.send(e).unwrap();
        }
        assert_eq!(health_of(rx.recv().await.unwrap()), WatchHealth::Live);
        assert_eq!(names(rx.recv().await.unwrap()), vec!["b"]);

        // A bare Apply after an error is enough too.
        etx.send(WatchEvent::Error("reset".into())).unwrap();
        assert!(matches!(health_of(rx.recv().await.unwrap()), WatchHealth::Reconnecting { .. }));
        etx.send(WatchEvent::Apply(cm("c"))).unwrap();
        assert_eq!(health_of(rx.recv().await.unwrap()), WatchHealth::Live);
        assert_eq!(names(rx.recv().await.unwrap()), vec!["b", "c"]);

        drop(etx);
        task.await.unwrap();
        assert!(rx.try_recv().is_err(), "the second error was not resent");
    }
}
