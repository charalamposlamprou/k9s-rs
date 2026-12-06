//! Feeds a log view: batches lines, and when a followed stream drops (a
//! kubelet restart, a proxy timeout) reopens it where it left off.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::mpsc::UnboundedSender;

use crate::app::{AppEvent, LogView, ViewId};
use crate::cluster::{Cluster, LogOpts, LogTarget};
use crate::model::pod_status::{LastTermination, container_status};
use crate::model::registry::Registry;

const LOG_BATCH: Duration = Duration::from_millis(50);
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(10);
/// A pod lookup that hangs mustn't stall the resume loop.
const POD_STATE_TIMEOUT: Duration = Duration::from_secs(10);
/// The end of previous logs waits on how the container ended, but not for
/// long: it only adds to the title.
const LAST_TERMINATION_TIMEOUT: Duration = Duration::from_secs(3);

/// The timestamp kubelet put in front of a line, if it did.
pub fn line_timestamp(line: &str) -> Option<&str> {
    LogView::timestamp(line)
}

/// Whether a line from a reopened stream was already shown: older than the
/// last shown line, or the very same line (the resume point is inclusive).
pub fn already_shown(line: &str, last: Option<&str>) -> bool {
    let (Some(last), Some(ts)) = (last, line_timestamp(line)) else {
        return false;
    };
    let Some(last_ts) = line_timestamp(last) else {
        return false;
    };
    match (ts.parse::<k8s_openapi::jiff::Timestamp>(), last_ts.parse::<k8s_openapi::jiff::Timestamp>()) {
        (Ok(a), Ok(b)) => a < b || (a == b && line == last),
        _ => false,
    }
}

fn is_not_found(error: &str) -> bool {
    let e = error.to_lowercase();
    e.contains("notfound") || e.contains("not found")
}

enum PodState {
    Gone(String),
    Finished,
    Running,
}

/// Whether the pod is still there and may log more. When it can't be
/// asked (or doesn't answer in time), assume it is.
async fn pod_state(cluster: &dyn Cluster, target: &LogTarget) -> PodState {
    let pods = Registry::builtin().lookup("pods").cloned().expect("builtin");
    let got = tokio::time::timeout(POD_STATE_TIMEOUT, cluster.get(&pods, Some(&target.namespace), &target.pod)).await;
    match got {
        Ok(Ok(pod)) => classify(&pod.data, target.container.as_deref()),
        Ok(Err(e)) if is_not_found(&e.to_string()) => PodState::Gone(e.to_string()),
        Ok(Err(_)) | Err(_) => PodState::Running,
    }
}

/// How the container whose previous logs these are ended, if the pod says.
async fn last_termination(cluster: &dyn Cluster, target: &LogTarget) -> Option<LastTermination> {
    let pods = Registry::builtin().lookup("pods").cloned().expect("builtin");
    let got =
        tokio::time::timeout(LAST_TERMINATION_TIMEOUT, cluster.get(&pods, Some(&target.namespace), &target.pod)).await;
    match got {
        Ok(Ok(pod)) => LastTermination::from_pod(&pod.data, target.container.as_deref()),
        Ok(Err(e)) => {
            tracing::debug!("last termination of {}: {e}", target.pod);
            None
        }
        Err(_) => None,
    }
}

/// A finished pod, or a finished container of a pod that won't restart it
/// (a Job's container beside a sidecar that keeps the pod running).
fn classify(pod: &serde_json::Value, container: Option<&str>) -> PodState {
    if matches!(pod.pointer("/status/phase").and_then(|p| p.as_str()), Some("Succeeded" | "Failed")) {
        return PodState::Finished;
    }
    if pod.pointer("/spec/restartPolicy").and_then(|p| p.as_str()).is_none_or(|p| p == "Always") {
        return PodState::Running;
    }
    let status = container_status(pod, container);
    if status.is_some_and(|s| s.pointer("/state/terminated").is_some()) {
        PodState::Finished
    } else {
        PodState::Running
    }
}

/// Forwards log lines in batches, so a chatty pod costs a redraw per batch,
/// not per line. A followed stream that drops is reopened after a backoff,
/// from the last line seen, with a marker where the gap is.
pub async fn stream_logs(
    view: ViewId,
    cluster: Arc<dyn Cluster>,
    target: LogTarget,
    opts: LogOpts,
    tx: UnboundedSender<AppEvent>,
) {
    let resumable = opts.follow && !opts.previous;
    let mut last: Option<String> = None;
    let mut backoff = BACKOFF_START;
    let mut first = true;
    // Lines shown at the last timestamp: a replay may start anywhere in them.
    let mut at_last: Vec<String> = Vec::new();
    loop {
        let mut session_opts = opts.clone();
        if let Some(ts) = last.as_deref().and_then(line_timestamp) {
            session_opts.tail_lines = None;
            session_opts.since_time = Some(ts.to_owned());
            // The window applied to the first open; a resume picks up from
            // the last line instead.
            session_opts.since_seconds = None;
        }
        let mut lines = cluster.logs(&target, session_opts);
        let reopened = !first;
        first = false;
        let mut marked = !reopened;
        let mut replaying = reopened;
        let mut delivered = false;
        let mut batch: Vec<String> = Vec::new();
        let mut deadline: Option<tokio::time::Instant> = None;
        let error = loop {
            let flush_at = deadline.unwrap_or_else(tokio::time::Instant::now);
            tokio::select! {
                biased;
                line = lines.next() => match line {
                    Some(Ok(l)) => {
                        if replaying {
                            let ts = line_timestamp(&l);
                            let same_ts = ts.is_some() && ts == last.as_deref().and_then(line_timestamp);
                            if already_shown(&l, last.as_deref()) || (same_ts && at_last.contains(&l)) {
                                continue;
                            }
                            replaying = false;
                        }
                        if !marked {
                            marked = true;
                            if tx.send(AppEvent::LogResumed { view }).is_err() {
                                return;
                            }
                        }
                        delivered = true;
                        if let Some(ts) = line_timestamp(&l) {
                            if last.as_deref().and_then(line_timestamp) != Some(ts) {
                                at_last.clear();
                            }
                            at_last.push(l.clone());
                            last = Some(l.clone());
                        }
                        batch.push(l);
                        deadline.get_or_insert_with(|| tokio::time::Instant::now() + LOG_BATCH);
                    }
                    Some(Err(e)) => break Some(e),
                    None => break None,
                },
                _ = tokio::time::sleep_until(flush_at), if deadline.is_some() => {
                    deadline = None;
                    if tx.send(AppEvent::LogLines { view, lines: std::mem::take(&mut batch) }).is_err() {
                        return;
                    }
                }
            }
        };
        if !batch.is_empty() && tx.send(AppEvent::LogLines { view, lines: batch }).is_err() {
            return;
        }
        if !resumable || error.as_deref().is_some_and(is_not_found) {
            // Previous logs end with why that container ended, told before
            // the end so the view can jump to the cause knowing it.
            if opts.previous
                && error.is_none()
                && let Some(info) = last_termination(&*cluster, &target).await
                && tx.send(AppEvent::LastTermination { view, info }).is_err()
            {
                return;
            }
            let _ = tx.send(AppEvent::LogEnded { view, error });
            return;
        }
        if error.is_none() {
            // A clean end may be the pod finishing, not the stream dropping.
            match pod_state(&*cluster, &target).await {
                PodState::Gone(e) => {
                    let _ = tx.send(AppEvent::LogEnded { view, error: Some(e) });
                    return;
                }
                PodState::Finished => {
                    let _ = tx.send(AppEvent::LogEnded { view, error: None });
                    return;
                }
                PodState::Running => {}
            }
        }
        if let Some(e) = &error {
            tracing::debug!("log stream of {} dropped: {e}", target.pod);
        }
        if delivered {
            backoff = BACKOFF_START;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(BACKOFF_MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cluster::fake::FakeCluster;
    use tokio::sync::mpsc::{self, UnboundedReceiver};

    const L1: &str = "2026-01-01T00:00:01.000000000Z one";
    const L2: &str = "2026-01-01T00:00:02.000000000Z two";
    const L3: &str = "2026-01-01T00:00:03.000000000Z three";

    #[test]
    fn already_shown_skips_earlier_timestamps() {
        assert!(already_shown(L1, Some(L2)));
    }

    #[test]
    fn already_shown_skips_the_same_line() {
        assert!(already_shown(L2, Some(L2)));
    }

    #[test]
    fn already_shown_keeps_a_new_line_with_the_same_timestamp() {
        assert!(!already_shown("2026-01-01T00:00:02.000000000Z other", Some(L2)));
        assert!(!already_shown(L3, Some(L2)));
    }

    #[test]
    fn already_shown_never_skips_without_a_timestamp() {
        assert!(!already_shown("no timestamp", Some(L2)));
        assert!(!already_shown(L1, None));
        assert!(!already_shown(L1, Some("no timestamp")));
    }

    fn target() -> LogTarget {
        LogTarget { namespace: "shop".into(), pod: "web".into(), container: Some("app".into()) }
    }

    fn follow() -> LogOpts {
        LogOpts { follow: true, tail_lines: Some(100), previous: false, since_time: None, since_seconds: None }
    }

    /// Scripted sessions, and a pod that is still running.
    fn cluster(sessions: Vec<Vec<Result<String, String>>>) -> Arc<FakeCluster> {
        let c = scripted(sessions);
        c.insert("pods", pod_in_phase("Running"));
        c
    }

    fn scripted(sessions: Vec<Vec<Result<String, String>>>) -> Arc<FakeCluster> {
        let c = FakeCluster::new();
        c.log_sessions.lock().unwrap().insert("shop/web/app".into(), sessions.into());
        Arc::new(c)
    }

    /// Events as short strings: line messages, markers, ends.
    async fn collect(rx: &mut UnboundedReceiver<AppEvent>, until: usize) -> Vec<String> {
        let mut out = Vec::new();
        while out.len() < until {
            match rx.recv().await.expect("stream stopped early") {
                AppEvent::LogLines { lines, .. } => {
                    out.extend(lines.iter().map(|l| LogView::message(l).to_owned()));
                }
                AppEvent::LogResumed { .. } => out.push("RESUMED".into()),
                AppEvent::LogEnded { error, .. } => out.push(format!("ENDED {error:?}")),
                _ => {}
            }
        }
        out
    }

    #[tokio::test(start_paused = true)]
    async fn stream_logs_resumes_after_end() {
        let c = cluster(vec![vec![Ok(L1.into()), Ok(L2.into())], vec![Ok(L2.into()), Ok(L3.into())]]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = tokio::spawn(stream_logs(1, c.clone(), target(), follow(), tx));
        let got = collect(&mut rx, 4).await;
        handle.abort();
        assert_eq!(got, vec!["one", "two", "RESUMED", "three"]);
        let calls = c.log_calls.lock().unwrap();
        assert_eq!(calls[0], follow());
        assert_eq!(calls[1].since_time.as_deref(), Some("2026-01-01T00:00:02.000000000Z"));
        assert_eq!(calls[1].tail_lines, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_windowed_stream_resumes_from_the_last_line_not_the_window() {
        let c = cluster(vec![vec![Ok(L1.into())], vec![Ok(L2.into())]]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let opts = LogOpts { tail_lines: None, since_seconds: Some(300), ..follow() };
        let handle = tokio::spawn(stream_logs(1, c.clone(), target(), opts.clone(), tx));
        collect(&mut rx, 3).await;
        handle.abort();
        let calls = c.log_calls.lock().unwrap();
        assert_eq!(calls[0], opts);
        assert_eq!(calls[1].since_seconds, None);
        assert_eq!(calls[1].since_time.as_deref(), Some("2026-01-01T00:00:01.000000000Z"));
    }

    const L2B: &str = "2026-01-01T00:00:02.000000000Z two b";

    #[tokio::test(start_paused = true)]
    async fn stream_logs_does_not_repeat_lines_sharing_a_timestamp() {
        let c = cluster(vec![
            vec![Ok(L1.into()), Ok(L2.into()), Ok(L2B.into())],
            vec![Ok(L2.into()), Ok(L2B.into()), Ok(L3.into())],
        ]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = tokio::spawn(stream_logs(1, c, target(), follow(), tx));
        let got = collect(&mut rx, 5).await;
        handle.abort();
        assert_eq!(got, ["one", "two", "two b", "RESUMED", "three"]);
    }

    fn pod_in_phase(phase: &str) -> kube::api::DynamicObject {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "web", "namespace": "shop"},
            "status": {"phase": phase}
        }))
        .unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn stream_logs_ends_when_the_pod_has_finished() {
        let c = scripted(vec![vec![Ok(L1.into())], vec![Ok(L2.into())]]);
        c.insert("pods", pod_in_phase("Succeeded"));
        let (tx, mut rx) = mpsc::unbounded_channel();
        stream_logs(1, c.clone(), target(), follow(), tx).await;
        assert_eq!(collect(&mut rx, 2).await, ["one", "ENDED None"]);
        assert_eq!(c.log_calls.lock().unwrap().len(), 1);
    }

    fn pod_json(restart: &str, statuses: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "spec": {"restartPolicy": restart},
            "status": {"phase": "Running", "containerStatuses": statuses}
        })
    }

    #[test]
    fn a_terminated_container_is_finished_unless_the_pod_restarts_it() {
        let done = serde_json::json!([
            {"name": "app", "state": {"terminated": {"exitCode": 0}}},
            {"name": "sidecar", "state": {"running": {}}},
        ]);
        let finished = |p: &serde_json::Value, c| matches!(classify(p, c), PodState::Finished);
        assert!(finished(&pod_json("Never", done.clone()), Some("app")));
        assert!(finished(&pod_json("OnFailure", done.clone()), Some("app")));
        assert!(!finished(&pod_json("Always", done.clone()), Some("app")));
        assert!(!finished(&pod_json("Never", done.clone()), Some("sidecar")));
        // A container named nothing we know of, or no name among several.
        assert!(!finished(&pod_json("Never", done), None));
        let single = serde_json::json!([{"name": "app", "state": {"terminated": {}}}]);
        assert!(finished(&pod_json("Never", single), None));
    }

    #[tokio::test(start_paused = true)]
    async fn stream_logs_ends_when_the_container_finished_in_a_running_pod() {
        let c = scripted(vec![vec![Ok(L1.into())], vec![Ok(L2.into())]]);
        let pod = serde_json::from_value(pod_json(
            "Never",
            serde_json::json!([
                {"name": "app", "state": {"terminated": {"exitCode": 0}}},
                {"name": "sidecar", "state": {"running": {}}},
            ]),
        ))
        .unwrap();
        let mut pod: kube::api::DynamicObject = pod;
        pod.metadata.name = Some("web".into());
        pod.metadata.namespace = Some("shop".into());
        c.insert("pods", pod);
        let (tx, mut rx) = mpsc::unbounded_channel();
        stream_logs(1, c.clone(), target(), follow(), tx).await;
        assert_eq!(collect(&mut rx, 2).await, ["one", "ENDED None"]);
        assert_eq!(c.log_calls.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn stream_logs_ends_with_an_error_when_the_pod_is_gone() {
        let c = scripted(vec![vec![Ok(L1.into())], vec![Ok(L2.into())]]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        stream_logs(1, c.clone(), target(), follow(), tx).await;
        let got = collect(&mut rx, 2).await;
        assert!(got[1].starts_with("ENDED Some("), "{got:?}");
        assert_eq!(c.log_calls.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn stream_logs_stops_on_not_found() {
        let c = cluster(vec![
            vec![Ok(L1.into()), Err("ApiError: pods \"web\" not found: NotFound (404)".into())],
            vec![Ok(L2.into())],
        ]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        stream_logs(1, c.clone(), target(), follow(), tx).await;
        let got = collect(&mut rx, 2).await;
        assert_eq!(got[0], "one");
        assert!(got[1].starts_with("ENDED Some("));
        assert_eq!(c.log_calls.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn stream_logs_never_resumes_previous_or_unfollowed() {
        for opts in [
            LogOpts { follow: false, ..follow() },
            LogOpts { previous: true, follow: false, ..follow() },
            LogOpts { previous: true, ..follow() },
        ] {
            let c = cluster(vec![vec![Ok(L1.into())], vec![Ok(L2.into())]]);
            let (tx, mut rx) = mpsc::unbounded_channel();
            stream_logs(1, c.clone(), target(), opts, tx).await;
            assert_eq!(collect(&mut rx, 2).await, ["one", "ENDED None"]);
            assert_eq!(c.log_calls.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn stream_logs_backs_off_between_attempts() {
        let c = cluster(vec![vec![], vec![], vec![], vec![Ok(L1.into())]]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let start = tokio::time::Instant::now();
        let handle = tokio::spawn(stream_logs(1, c, target(), follow(), tx));
        collect(&mut rx, 1).await;
        handle.abort();
        // 1 s, then 2 s, then 4 s before the fourth attempt.
        assert_eq!(start.elapsed().as_secs(), 7);
    }

    #[tokio::test(start_paused = true)]
    async fn previous_logs_tell_how_the_container_ended_before_the_end() {
        let c = scripted(vec![vec![Ok(L1.into())]]);
        let mut pod: kube::api::DynamicObject = serde_json::from_value(pod_json(
            "Always",
            serde_json::json!([{"name": "app", "state": {"running": {}},
                "lastState": {"terminated": {"exitCode": 20, "reason": "Error", "finishedAt": "2026-12-06T07:18:23Z"}}}]),
        ))
        .unwrap();
        pod.metadata.name = Some("web".into());
        pod.metadata.namespace = Some("shop".into());
        c.insert("pods", pod);
        let (tx, mut rx) = mpsc::unbounded_channel();
        stream_logs(1, c, target(), LogOpts { previous: true, follow: false, ..follow() }, tx).await;
        let mut got = Vec::new();
        while let Ok(e) = rx.try_recv() {
            got.push(match e {
                AppEvent::LogLines { .. } => "lines".to_owned(),
                AppEvent::LastTermination { info, .. } => info.summary(1_796_558_400),
                AppEvent::LogEnded { .. } => "ended".to_owned(),
                e => format!("{e:?}"),
            });
        }
        assert_eq!(got, ["lines", "exited 20 Error 07:18:23Z", "ended"]);
    }

    #[tokio::test(start_paused = true)]
    async fn previous_logs_of_an_unknown_pod_just_end() {
        let c = scripted(vec![vec![Ok(L1.into())]]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        stream_logs(1, c, target(), LogOpts { previous: true, follow: false, ..follow() }, tx).await;
        assert_eq!(collect(&mut rx, 2).await, ["one", "ENDED None"]);
        assert!(rx.try_recv().is_err());
    }
}
