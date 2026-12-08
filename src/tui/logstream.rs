//! Feeds a log view: batches lines, and when a followed stream drops (a
//! kubelet restart, a proxy timeout) reopens it where it left off.

use std::sync::Arc;
use std::time::Duration;

use futures::StreamExt;
use tokio::sync::mpsc::UnboundedSender;

use crate::app::{AppEvent, LogEvent, LogView, ViewId};
use crate::cluster::{Cluster, LogOpts, LogTarget};
use crate::model::pod_status::{LastTermination, container_status};
use crate::model::registry::Registry;

const LOG_BATCH: Duration = Duration::from_millis(50);
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(10);
/// Attempts a second apart for a container that has never logged: about
/// 30 s, enough for a normal init phase. Past them (a forbidden or failing
/// API, an init container crash-looping ahead of it) the backoff grows.
const QUICK_TRIES: u32 = 30;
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
    /// Done logging; `how` the container exited, e.g. " (Completed, code
    /// 0)", or empty when the pod doesn't say.
    Finished {
        how: String,
    },
    /// The container exited and its pod will restart it: the reason (empty
    /// when the pod doesn't say) and exit code of its last run.
    Down {
        reason: String,
        code: Option<i32>,
    },
    Running,
}

/// " (Error, code 1)": how a container exited, for after "exited".
fn how(reason: &str, code: Option<i32>) -> String {
    match (reason, code) {
        ("", None) => String::new(),
        ("", Some(c)) => format!(" (code {c})"),
        (r, None) => format!(" ({r})"),
        (r, Some(c)) => format!(" ({r}, code {c})"),
    }
}

/// What a log view says while its container is down.
fn notice_text(reason: &str, code: Option<i32>) -> String {
    format!("container exited{}; waiting for restart", how(reason, code))
}

/// The reason and exit code of a terminated container (its last run, if
/// it is waiting to start again).
fn ended(status: &serde_json::Value) -> Option<(String, Option<i32>)> {
    let ended = status
        .pointer("/lastState/terminated")
        .filter(|_| status.pointer("/state/waiting").is_some())
        .or_else(|| status.pointer("/state/terminated"))?;
    Some((
        ended.get("reason").and_then(|r| r.as_str()).unwrap_or_default().to_owned(),
        ended.get("exitCode").and_then(|c| c.as_i64()).and_then(|c| i32::try_from(c).ok()),
    ))
}

/// How a finished container exited, as [`how`] says it.
fn finished(status: Option<&serde_json::Value>) -> PodState {
    let how = status.and_then(ended).map(|(r, c)| how(&r, c)).unwrap_or_default();
    PodState::Finished { how }
}

/// An init container (not a native sidecar) of the pod, by name.
fn is_init(pod: &serde_json::Value, container: Option<&str>) -> bool {
    let Some(name) = container else { return false };
    pod.pointer("/spec/initContainers").and_then(|c| c.as_array()).is_some_and(|list| {
        list.iter().any(|c| {
            c.get("name").and_then(|n| n.as_str()) == Some(name)
                && c.get("restartPolicy").and_then(|p| p.as_str()) != Some("Always")
        })
    })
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
/// An init container that completed is finished too: it never runs again.
fn classify(pod: &serde_json::Value, container: Option<&str>) -> PodState {
    let status = container_status(pod, container);
    if matches!(pod.pointer("/status/phase").and_then(|p| p.as_str()), Some("Succeeded" | "Failed")) {
        return finished(status);
    }
    let completed = status.and_then(|s| s.pointer("/state/terminated/exitCode")).and_then(|c| c.as_i64()) == Some(0);
    if completed && is_init(pod, container) {
        return finished(status);
    }
    if pod.pointer("/spec/restartPolicy").and_then(|p| p.as_str()).is_none_or(|p| p == "Always") {
        return down(status).unwrap_or(PodState::Running);
    }
    if status.is_some_and(|s| s.pointer("/state/terminated").is_some()) { finished(status) } else { PodState::Running }
}

/// A container that has run and exited, and waits to be started again: it is
/// terminated, or waiting (CrashLoopBackOff) with a last run on record. One
/// that is waiting for its first start isn't down.
fn down(status: Option<&serde_json::Value>) -> Option<PodState> {
    let (reason, code) = ended(status?)?;
    Some(PodState::Down { reason, code })
}

/// Where a stream's events go: a one-container view's own events, or, for
/// one container of an all-containers view, tagged with its index.
struct Sink {
    view: ViewId,
    source: Option<u8>,
    tx: UnboundedSender<AppEvent>,
}

impl Sink {
    /// False once the app is gone.
    fn send(&self, event: LogEvent) -> bool {
        let view = self.view;
        let event = match (self.source, event) {
            (Some(source), event) => AppEvent::ContainerLog { view, source, event },
            (None, LogEvent::Lines(lines)) => AppEvent::LogLines { view, lines },
            (None, LogEvent::Resumed) => AppEvent::LogResumed { view },
            (None, LogEvent::Notice(text)) => AppEvent::LogNotice { view, text },
            (None, LogEvent::Ended { error, .. }) => AppEvent::LogEnded { view, error },
        };
        self.tx.send(event).is_ok()
    }
}

/// Every container of `target`'s pod at once, `containers` in order, each
/// stream's events tagged with its container's index. One task: dropping
/// it stops them all.
pub async fn stream_all_logs(
    view: ViewId,
    cluster: Arc<dyn Cluster>,
    target: LogTarget,
    containers: Vec<String>,
    opts: LogOpts,
    tx: UnboundedSender<AppEvent>,
) {
    let streams = containers.into_iter().zip(0..=u8::MAX).map(|(container, source)| {
        let target = LogTarget { container: Some(container), ..target.clone() };
        let sink = Sink { view, source: Some(source), tx: tx.clone() };
        stream(sink, cluster.clone(), target, opts.clone())
    });
    futures::future::join_all(streams).await;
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
    stream(Sink { view, source: None, tx }, cluster, target, opts).await;
}

async fn stream(sink: Sink, cluster: Arc<dyn Cluster>, target: LogTarget, opts: LogOpts) {
    let view = sink.view;
    let resumable = opts.follow && !opts.previous;
    let mut last: Option<String> = None;
    let mut backoff = BACKOFF_START;
    let mut first = true;
    // Lines shown at the last timestamp: a replay may start anywhere in them.
    let mut at_last: Vec<String> = Vec::new();
    // Whether the view was told the container is down, in this down period.
    let mut told_down = false;
    // Whether any line came yet: until then a container that hasn't
    // started (PodInitializing) is asked again every second (the first
    // `QUICK_TRIES` times), and there is no gap to mark.
    let mut ever_delivered = false;
    let mut tries: u32 = 0;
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
        let mut marked = !reopened || !ever_delivered;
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
                            if !sink.send(LogEvent::Resumed) {
                                return;
                            }
                        }
                        delivered = true;
                        told_down = false;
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
                    if !sink.send(LogEvent::Lines(std::mem::take(&mut batch))) {
                        return;
                    }
                }
            }
        };
        if !batch.is_empty() && !sink.send(LogEvent::Lines(batch)) {
            return;
        }
        if !resumable || error.as_deref().is_some_and(is_not_found) {
            // Previous logs end with why that container ended, told before
            // the end so the view can jump to the cause knowing it.
            if opts.previous
                && error.is_none()
                && let Some(info) = last_termination(&*cluster, &target).await
                && sink.tx.send(AppEvent::LastTermination { view, info }).is_err()
            {
                return;
            }
            sink.send(LogEvent::Ended { error, how: String::new() });
            return;
        }
        if error.is_none() {
            // A clean end may be the pod finishing, not the stream dropping.
            match pod_state(&*cluster, &target).await {
                PodState::Gone(e) => {
                    sink.send(LogEvent::Ended { error: Some(e), how: String::new() });
                    return;
                }
                PodState::Finished { how } => {
                    sink.send(LogEvent::Ended { error: None, how });
                    return;
                }
                PodState::Down { reason, code } => {
                    if !std::mem::replace(&mut told_down, true)
                        && !sink.send(LogEvent::Notice(notice_text(&reason, code)))
                    {
                        return;
                    }
                }
                // The container is back, even if silent: the next time it is
                // down is a new period. (pod_state also says Running on an API
                // error or timeout, so a flaky API may repeat the notice.)
                PodState::Running => told_down = false,
            }
        }
        if let Some(e) = &error {
            tracing::debug!("log stream of {} dropped: {e}", target.pod);
        }
        if delivered {
            backoff = BACKOFF_START;
            ever_delivered = true;
        }
        tokio::time::sleep(backoff).await;
        tries = tries.saturating_add(1);
        let quick = !ever_delivered && tries < QUICK_TRIES;
        backoff = (backoff * 2).min(if quick { BACKOFF_START } else { BACKOFF_MAX });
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
                AppEvent::LogNotice { text, .. } => out.push(format!("NOTICE {text}")),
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
        let finished = |p: &serde_json::Value, c| matches!(classify(p, c), PodState::Finished { .. });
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
        let c = cluster(vec![vec![Ok(L1.into())], vec![], vec![], vec![Ok(L2.into())]]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let start = tokio::time::Instant::now();
        let handle = tokio::spawn(stream_logs(1, c, target(), follow(), tx));
        assert_eq!(collect(&mut rx, 3).await, ["one", "RESUMED", "two"]);
        handle.abort();
        // 1 s, then 2 s, then 4 s before the fourth attempt.
        assert_eq!(start.elapsed().as_secs(), 7);
    }

    const WAITING: &str = "container \"app\" in pod \"web\" is waiting to start: PodInitializing";

    #[tokio::test(start_paused = true)]
    async fn a_container_that_never_logs_is_retried_quickly_30_times_then_backs_off() {
        let c = cluster(vec![]);
        let (tx, _rx) = mpsc::unbounded_channel();
        let handle = tokio::spawn(stream_logs(1, c.clone(), target(), follow(), tx));
        let start = tokio::time::Instant::now();
        let mut seen = Vec::new();
        for at in [29.5, 31.5, 35.5, 43.5, 44.5] {
            tokio::time::sleep_until(start + Duration::from_secs_f64(at)).await;
            seen.push(c.log_calls.lock().unwrap().len());
        }
        handle.abort();
        // Attempts 1-31 a second apart (t = 0…30), then 2 s, 4 s, 8 s.
        assert_eq!(seen, [30, 31, 32, 33, 34]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_container_not_started_yet_is_retried_every_second_and_not_marked_resumed() {
        let c = cluster(vec![vec![Err(WAITING.into())], vec![], vec![Err(WAITING.into())], vec![Ok(L1.into())]]);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let start = tokio::time::Instant::now();
        let handle = tokio::spawn(stream_logs(1, c, target(), follow(), tx));
        assert_eq!(collect(&mut rx, 1).await, ["one"], "no reconnect marker before the first line");
        handle.abort();
        assert_eq!(start.elapsed().as_secs(), 3, "a second between attempts until it has started");
    }

    fn crashlooping_pod(last: serde_json::Value) -> kube::api::DynamicObject {
        let mut pod: kube::api::DynamicObject = serde_json::from_value(pod_json(
            "Always",
            serde_json::json!([{"name": "app", "state": {"waiting": {"reason": "CrashLoopBackOff"}}, "lastState": last}]),
        ))
        .unwrap();
        pod.metadata.name = Some("web".into());
        pod.metadata.namespace = Some("shop".into());
        pod
    }

    const EXITED: &str = "NOTICE container exited (Error, code 1); waiting for restart";

    fn exited_error() -> serde_json::Value {
        serde_json::json!({"terminated": {"exitCode": 1, "reason": "Error"}})
    }

    #[tokio::test(start_paused = true)]
    async fn a_down_container_is_noticed_once_and_lines_resume_after() {
        let c = scripted(vec![vec![Ok(L1.into())], vec![], vec![], vec![Ok(L2.into())]]);
        c.insert("pods", crashlooping_pod(exited_error()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = tokio::spawn(stream_logs(1, c.clone(), target(), follow(), tx));
        let got = collect(&mut rx, 4).await;
        handle.abort();
        assert_eq!(got, ["one", EXITED, "RESUMED", "two"], "one notice across the reconnect attempts");
        assert_eq!(c.log_calls.lock().unwrap().len(), 4);
    }

    #[tokio::test(start_paused = true)]
    async fn the_notice_comes_again_for_the_next_down_period() {
        let c = scripted(vec![vec![Ok(L1.into())], vec![Ok(L2.into())], vec![]]);
        c.insert("pods", crashlooping_pod(exited_error()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = tokio::spawn(stream_logs(1, c, target(), follow(), tx));
        let got = collect(&mut rx, 5).await;
        handle.abort();
        assert_eq!(got, ["one", EXITED, "RESUMED", "two", EXITED]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_restart_between_two_down_periods_earns_a_second_notice() {
        let c = scripted(vec![]);
        c.insert("pods", crashlooping_pod(exited_error()));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = tokio::spawn(stream_logs(1, c.clone(), target(), follow(), tx));
        assert_eq!(collect(&mut rx, 1).await, [EXITED]);
        // The container restarts and is seen running, with no line to show.
        c.replace("pods", pod_in_phase("Running"));
        tokio::time::sleep(Duration::from_secs(120)).await;
        c.replace("pods", crashlooping_pod(exited_error()));
        let again = tokio::time::timeout(Duration::from_secs(600), collect(&mut rx, 1)).await;
        handle.abort();
        assert_eq!(again.expect("a second notice"), [EXITED]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_running_container_gives_no_notice() {
        let c = scripted(vec![vec![Ok(L1.into())], vec![Ok(L2.into())]]);
        let mut pod = crashlooping_pod(exited_error());
        pod.data["status"]["containerStatuses"][0]["state"] = serde_json::json!({"running": {}});
        c.insert("pods", pod);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let handle = tokio::spawn(stream_logs(1, c, target(), follow(), tx));
        let got = collect(&mut rx, 3).await;
        handle.abort();
        assert_eq!(got, ["one", "RESUMED", "two"]);
    }

    #[test]
    fn down_is_a_waiting_or_terminated_container_that_has_ended_before() {
        let down = |p: &serde_json::Value| match classify(p, Some("app")) {
            PodState::Down { reason, code } => Some((reason, code)),
            _ => None,
        };
        let pod = |status: serde_json::Value| pod_json("Always", serde_json::json!([status]));
        let some = |r: &str, c| Some((r.to_owned(), c));
        // Terminated now, and no last state to go by.
        let now =
            pod(serde_json::json!({"name": "app", "state": {"terminated": {"exitCode": 137, "reason": "OOMKilled"}}}));
        assert_eq!(down(&now), some("OOMKilled", Some(137)));
        // No reason: the code alone; no code either: neither.
        let bare = pod(
            serde_json::json!({"name": "app", "state": {"waiting": {}}, "lastState": {"terminated": {"exitCode": 2}}}),
        );
        assert_eq!(down(&bare), some("", Some(2)));
        let none = pod(
            serde_json::json!({"name": "app", "state": {"waiting": {"reason": "CrashLoopBackOff"}}, "lastState": {"terminated": {}}}),
        );
        assert_eq!(down(&none), some("", None));
        // A first start that hasn't run yet is not down.
        let fresh = pod(serde_json::json!({"name": "app", "state": {"waiting": {"reason": "ContainerCreating"}}}));
        assert_eq!(down(&fresh), None);
        assert_eq!(down(&pod(serde_json::json!({"name": "app", "state": {"running": {}}}))), None);
    }

    #[test]
    fn the_notice_text_copes_with_a_missing_reason_or_code() {
        assert_eq!(notice_text("Error", Some(1)), "container exited (Error, code 1); waiting for restart");
        assert_eq!(notice_text("", Some(2)), "container exited (code 2); waiting for restart");
        assert_eq!(notice_text("OOMKilled", None), "container exited (OOMKilled); waiting for restart");
        assert_eq!(notice_text("", None), "container exited; waiting for restart");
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

    /// A running pod whose init container `install-otel` completed and
    /// whose `node-app` runs.
    fn otel_pod() -> kube::api::DynamicObject {
        serde_json::from_value(serde_json::json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "web", "namespace": "shop"},
            "spec": {"restartPolicy": "Always", "initContainers": [{"name": "install-otel"}], "containers": [{"name": "node-app"}]},
            "status": {
                "phase": "Running",
                "initContainerStatuses": [{"name": "install-otel", "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}}],
                "containerStatuses": [{"name": "node-app", "state": {"running": {}}}]
            }
        }))
        .unwrap()
    }

    fn sessions(c: &FakeCluster, container: &str, sessions: Vec<Vec<Result<String, String>>>) {
        c.log_sessions.lock().unwrap().insert(format!("shop/web/{container}"), sessions.into());
    }

    /// `ContainerLog` events as `source: what`.
    async fn collect_tagged(rx: &mut UnboundedReceiver<AppEvent>, until: usize) -> Vec<String> {
        let mut out = Vec::new();
        while out.len() < until {
            match rx.recv().await.expect("stream stopped early") {
                AppEvent::ContainerLog { source, event, .. } => match event {
                    LogEvent::Lines(lines) => {
                        out.extend(lines.iter().map(|l| format!("{source}: {}", LogView::message(l))));
                    }
                    LogEvent::Resumed => out.push(format!("{source}: RESUMED")),
                    LogEvent::Notice(t) => out.push(format!("{source}: NOTICE {t}")),
                    LogEvent::Ended { error, how } => out.push(format!("{source}: ENDED {error:?}{how}")),
                },
                e => panic!("untagged: {e:?}"),
            }
        }
        out
    }

    #[tokio::test(start_paused = true)]
    async fn all_containers_stream_at_once_each_tagged_and_a_completed_init_one_ends() {
        let c = FakeCluster::new();
        sessions(&c, "install-otel", vec![vec![Ok(L1.into())]]);
        sessions(&c, "node-app", vec![vec![Ok(L2.into())], vec![Ok(L3.into())]]);
        c.insert("pods", otel_pod());
        let c = Arc::new(c);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let target = LogTarget { container: None, ..target() };
        let containers = vec!["install-otel".to_owned(), "node-app".to_owned()];
        let handle = tokio::spawn(stream_all_logs(1, c.clone(), target, containers, follow(), tx));
        let mut got = collect_tagged(&mut rx, 5).await;
        handle.abort();
        got.sort();
        assert_eq!(got, ["0: ENDED None (Completed, code 0)", "0: one", "1: RESUMED", "1: three", "1: two"]);
        assert_eq!(c.log_calls.lock().unwrap().len(), 3, "two streams, and node-app's reopened");
    }

    #[tokio::test(start_paused = true)]
    async fn stopping_all_containers_stops_every_stream() {
        let c = FakeCluster::new();
        sessions(&c, "a", vec![vec![]; 1000]);
        sessions(&c, "b", vec![vec![]; 1000]);
        c.insert("pods", pod_in_phase("Running"));
        let c = Arc::new(c);
        let (tx, _rx) = mpsc::unbounded_channel();
        let target = LogTarget { container: None, ..target() };
        let handle = tokio::spawn(stream_all_logs(1, c.clone(), target, vec!["a".into(), "b".into()], follow(), tx));
        tokio::time::sleep(Duration::from_secs(5)).await;
        handle.abort();
        let _ = handle.await;
        let calls = c.log_calls.lock().unwrap().len();
        tokio::time::sleep(Duration::from_secs(60)).await;
        assert_eq!(c.log_calls.lock().unwrap().len(), calls, "nothing reopens after the view closes");
        assert!(calls >= 4, "both kept reopening until then: {calls}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_gone_pod_ends_every_container_with_the_error() {
        let c = FakeCluster::new();
        sessions(&c, "a", vec![vec![Ok(L1.into())]]);
        sessions(&c, "b", vec![vec![]]);
        let c = Arc::new(c);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let target = LogTarget { container: None, ..target() };
        stream_all_logs(1, c, target, vec!["a".into(), "b".into()], follow(), tx).await;
        let got = collect_tagged(&mut rx, 3).await;
        assert_eq!(got.iter().filter(|e| e.contains("ENDED Some(")).count(), 2, "{got:?}");
    }

    #[test]
    fn a_completed_init_container_is_finished_and_says_how() {
        let pod = otel_pod();
        match classify(&pod.data, Some("install-otel")) {
            PodState::Finished { how } => assert_eq!(how, " (Completed, code 0)"),
            _ => panic!("not finished"),
        }
        assert!(matches!(classify(&pod.data, Some("node-app")), PodState::Running));
        // One that failed is retried: down, not finished.
        let mut failed = pod.data.clone();
        failed["status"]["initContainerStatuses"][0]["state"]["terminated"] =
            serde_json::json!({"exitCode": 1, "reason": "Error"});
        assert!(matches!(classify(&failed, Some("install-otel")), PodState::Down { .. }));
        // A native sidecar isn't an init container that runs once.
        let mut sidecar = pod.data.clone();
        sidecar["spec"]["initContainers"][0]["restartPolicy"] = "Always".into();
        assert!(matches!(classify(&sidecar, Some("install-otel")), PodState::Down { .. }));
    }

    #[test]
    fn a_finished_pod_says_how_each_container_exited() {
        let pod = pod_json("Never", serde_json::json!([{"name": "app", "state": {"terminated": {"exitCode": 2}}}]));
        match classify(&pod, Some("app")) {
            PodState::Finished { how } => assert_eq!(how, " (code 2)"),
            _ => panic!("not finished"),
        }
    }
}
