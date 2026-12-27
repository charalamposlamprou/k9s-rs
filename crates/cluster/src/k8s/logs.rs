//! Following a container's log. Lines come with the server's timestamps; when
//! the stream drops, it resumes from the last timestamp seen, skipping lines
//! already delivered, until the container has stopped.

use std::time::Duration;

use futures::AsyncBufReadExt;
use futures::stream::{BoxStream, StreamExt};
use k8s_openapi::api::core::v1::Pod;
use kube::Client;
use kube::api::{Api, LogParams};
use model::feed::{LogEvent, LogRequest};

const BATCH: usize = 512;
const MAX_BACKOFF: Duration = Duration::from_secs(30);

pub fn logs(client: Client, request: LogRequest) -> BoxStream<'static, LogEvent> {
    let pods: Api<Pod> = Api::namespaced(client, &request.namespace);
    async_stream::stream! {
        let mut last: Option<String> = None;
        let mut backoff = Duration::from_secs(1);
        // A break to mark once lines come again, and an exit already noted.
        let mut gap = false;
        let mut noted_exit = false;
        loop {
            let params = LogParams {
                container: request.container.clone(),
                follow: request.follow,
                previous: request.previous,
                timestamps: true,
                // Resuming: from the last second seen, minus what we have.
                since_time: last.as_deref().and_then(|t| t.parse().ok()),
                tail_lines: if last.is_none() && request.since_seconds.is_none() { request.tail } else { None },
                since_seconds: if last.is_none() { request.since_seconds } else { None },
                ..LogParams::default()
            };
            let reader = match pods.log_stream(&request.pod, &params).await {
                Ok(reader) => reader,
                Err(e) => {
                    let message = match &e {
                        kube::Error::Api(status) => status.message.clone(),
                        other => other.to_string(),
                    };
                    if !request.follow {
                        yield LogEvent::Stale(message);
                        yield LogEvent::Ended;
                        return;
                    }
                    yield LogEvent::Stale(message);
                    gap = true;
                    tokio::time::sleep(backoff).await;
                    backoff = (backoff * 2).min(MAX_BACKOFF);
                    continue;
                }
            };
            let mut batches = Box::pin(reader.lines().ready_chunks(BATCH));
            let mut broke = None;
            while let Some(batch) = batches.next().await {
                let mut lines = Vec::with_capacity(batch.len());
                for line in batch {
                    match line {
                        Ok(line) => {
                            if !is_new(&line, last.as_deref()) {
                                continue;
                            }
                            if let Some((ts, _)) = line.split_once(' ') {
                                last = Some(ts.to_string());
                            }
                            lines.push(line);
                        }
                        Err(e) => broke = Some(e.to_string()),
                    }
                }
                if !lines.is_empty() {
                    backoff = Duration::from_secs(1);
                    if std::mem::take(&mut gap) {
                        yield LogEvent::Note("reconnected".into());
                    }
                    noted_exit = false;
                    yield LogEvent::Lines(lines);
                }
                if broke.is_some() {
                    break;
                }
            }
            if !request.follow {
                yield LogEvent::Ended;
                return;
            }
            if let Some(reason) = broke {
                yield LogEvent::Stale(reason);
                gap = true;
            } else {
                match container_state(&pods, &request).await {
                    State::Done => {
                        yield LogEvent::Ended;
                        return;
                    }
                    State::Waiting(why) if !noted_exit => {
                        noted_exit = true;
                        yield LogEvent::Note(format!("container exited ({why}); waiting for restart"));
                    }
                    _ => {}
                }
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(MAX_BACKOFF);
        }
    }
    .boxed()
}

/// A resumed stream starts at the whole second of the last line; keep only
/// lines after it. RFC 3339 timestamps from one server compare as text.
fn is_new(line: &str, last: Option<&str>) -> bool {
    let Some(last) = last else { return true };
    match line.split_once(' ').map(|(ts, _)| ts).or(Some(line)) {
        Some(ts) => ts > last,
        None => true,
    }
}

enum State {
    Running,
    /// Not running and will not run again.
    Done,
    /// Stopped, to be restarted: how it ended.
    Waiting(String),
}

/// Where the container stands once its log stream ended.
async fn container_state(pods: &Api<Pod>, request: &LogRequest) -> State {
    let Ok(pod) = pods.get(&request.pod).await else { return State::Done };
    state_of(pod, request.container.as_deref())
}

fn state_of(pod: Pod, container: Option<&str>) -> State {
    // On its way out: what stopped isn't started again.
    let leaving = pod.metadata.deletion_timestamp.is_some();
    let status = pod.status.unwrap_or_default();
    let statuses = status
        .container_statuses
        .into_iter()
        .flatten()
        .chain(status.init_container_statuses.into_iter().flatten());
    for s in statuses {
        if Some(s.name.as_str()) == container {
            if s.state.as_ref().is_some_and(|st| st.running.is_some()) {
                return State::Running;
            }
            let restarts =
                pod.spec.as_ref().and_then(|sp| sp.restart_policy.as_deref()) != Some("Never");
            if !restarts || leaving {
                return State::Done;
            }
            // How the last run ended: `Error, code 1`.
            let ended = s
                .state
                .as_ref()
                .and_then(|st| st.terminated.as_ref())
                .or_else(|| s.last_state.as_ref().and_then(|st| st.terminated.as_ref()));
            let why = match ended {
                Some(t) => {
                    format!("{}, code {}", t.reason.as_deref().unwrap_or("Exited"), t.exit_code)
                }
                None => "not running".to_string(),
            };
            return State::Waiting(why);
        }
    }
    State::Done
}

/// Containers of a pod: init containers first, then the rest.
pub async fn containers(client: Client, namespace: &str, pod: &str) -> anyhow::Result<Vec<String>> {
    let pods: Api<Pod> = Api::namespaced(client, namespace);
    let pod = pods.get(pod).await?;
    let spec = pod.spec.unwrap_or_default();
    let init = spec.init_containers.into_iter().flatten().map(|c| c.name);
    Ok(init.chain(spec.containers.into_iter().map(|c| c.name)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stopped_container_waits_for_its_restart_unless_the_pod_is_going() {
        let pod = |deleted: Option<&str>| -> Pod {
            serde_json::from_value(serde_json::json!({
                "metadata": {"name": "web-1", "deletionTimestamp": deleted},
                "spec": {"containers": [{"name": "app"}]},
                "status": {"containerStatuses": [{"name": "app", "ready": false, "restartCount": 0,
                    "image": "i", "imageID": "",
                    "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}}]}
            }))
            .unwrap()
        };
        assert!(
            matches!(state_of(pod(None), Some("app")), State::Waiting(why) if why == "Completed, code 0")
        );
        assert!(matches!(state_of(pod(Some("2026-12-27T10:00:00Z")), Some("app")), State::Done));
    }

    #[test]
    fn resumed_lines_skip_what_was_seen() {
        let last = Some("2026-12-26T10:00:01.500000000Z");
        assert!(!is_new("2026-12-26T10:00:01.000000000Z old", last));
        assert!(!is_new("2026-12-26T10:00:01.500000000Z same", last));
        assert!(is_new("2026-12-26T10:00:01.700000000Z new", last));
        assert!(is_new("anything", None));
    }
}
