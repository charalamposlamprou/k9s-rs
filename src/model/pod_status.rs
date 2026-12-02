//! A pod's READY / STATUS / RESTARTS, worked out the way `kubectl get pods`
//! does, so the two tools agree.

use k8s_openapi::api::core::v1::{ContainerStateTerminated, ContainerStatus, Pod};

use super::row::Health;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PodSummary {
    pub ready: String,
    pub status: String,
    pub restarts: u32,
    /// When the most recent restart's container last terminated, Unix seconds.
    pub last_restart: Option<i64>,
    pub health: Health,
}

fn terminated_reason(t: &ContainerStateTerminated) -> String {
    match (&t.reason, t.signal) {
        (Some(r), _) if !r.is_empty() => r.clone(),
        (_, Some(sig)) if sig != 0 => format!("Signal:{sig}"),
        _ => format!("ExitCode:{}", t.exit_code),
    }
}

pub fn summarize(pod: &Pod) -> PodSummary {
    let spec = pod.spec.as_ref();
    let status = pod.status.as_ref();
    let containers = spec.map_or(0, |s| s.containers.len());
    let statuses: &[ContainerStatus] = status.and_then(|s| s.container_statuses.as_deref()).unwrap_or_default();
    let init_statuses: &[ContainerStatus] =
        status.and_then(|s| s.init_container_statuses.as_deref()).unwrap_or_default();
    let init_count = spec.and_then(|s| s.init_containers.as_ref()).map_or(0, Vec::len);

    let mut reason = status
        .and_then(|s| s.reason.clone().filter(|r| !r.is_empty()).or_else(|| s.phase.clone()))
        .unwrap_or_else(|| "Unknown".into());

    let mut restarts = 0;
    let mut last_restart = None;
    let mut note_restart = |cs: &ContainerStatus| {
        restarts += cs.restart_count.max(0) as u32;
        if let Some(t) = cs.last_state.as_ref().and_then(|s| s.terminated.as_ref()).and_then(|t| t.finished_at.as_ref())
        {
            let t = t.0.as_second();
            last_restart = Some(last_restart.map_or(t, |l: i64| l.max(t)));
        }
    };

    let mut initializing = false;
    for (i, cs) in init_statuses.iter().enumerate() {
        note_restart(cs);
        let state = cs.state.as_ref();
        if let Some(t) = state.and_then(|s| s.terminated.as_ref()) {
            if t.exit_code == 0 {
                continue;
            }
            reason = format!("Init:{}", terminated_reason(t));
        } else if let Some(w) = state.and_then(|s| s.waiting.as_ref())
            && let Some(r) = w.reason.as_ref().filter(|r| !r.is_empty() && *r != "PodInitializing")
        {
            reason = format!("Init:{r}");
        } else {
            reason = format!("Init:{i}/{init_count}");
        }
        initializing = true;
        break;
    }

    let mut ready = 0;
    let mut running = false;
    if !initializing {
        // As kubectl: the last container with something to say wins.
        for cs in statuses.iter().rev() {
            note_restart(cs);
            let state = cs.state.as_ref();
            if let Some(r) =
                state.and_then(|s| s.waiting.as_ref()).and_then(|w| w.reason.clone()).filter(|r| !r.is_empty())
            {
                reason = r;
            } else if let Some(t) = state.and_then(|s| s.terminated.as_ref()) {
                reason = terminated_reason(t);
            } else if state.and_then(|s| s.running.as_ref()).is_some() && cs.ready {
                running = true;
                ready += 1;
            }
        }
        if reason == "Completed" && running {
            let pod_ready = status
                .and_then(|s| s.conditions.as_ref())
                .is_some_and(|c| c.iter().any(|c| c.type_ == "Ready" && c.status == "True"));
            reason = if pod_ready { "Running".into() } else { "NotReady".into() };
        }
    } else {
        for cs in statuses {
            note_restart(cs);
        }
    }

    if pod.metadata.deletion_timestamp.is_some() {
        reason = if status.and_then(|s| s.reason.as_deref()) == Some("NodeLost") {
            "Unknown".into()
        } else {
            "Terminating".into()
        };
    }

    let health = match reason.as_str() {
        "Running" if ready == containers => Health::Ok,
        "Completed" | "Succeeded" => Health::Done,
        "Running" | "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating" | "NotReady" => Health::Warn,
        r if r.starts_with("Init:") && r[5..].contains('/') => Health::Warn,
        _ => Health::Error,
    };
    PodSummary { ready: format!("{ready}/{containers}"), status: reason, restarts, last_restart, health }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod(v: serde_json::Value) -> Pod {
        serde_json::from_value(v).unwrap()
    }

    fn two_containers(statuses: serde_json::Value) -> Pod {
        pod(json!({
            "metadata": {"name": "p"},
            "spec": {"containers": [{"name": "a"}, {"name": "b"}]},
            "status": {"phase": "Running", "containerStatuses": statuses}
        }))
    }

    fn running(name: &str, ready: bool, restarts: i32) -> serde_json::Value {
        json!({"name": name, "ready": ready, "restartCount": restarts, "image": "x", "imageID": "",
               "state": {"running": {"startedAt": "2026-01-01T00:00:00Z"}}})
    }

    #[test]
    fn healthy_pod() {
        let s = summarize(&two_containers(json!([running("a", true, 0), running("b", true, 1)])));
        assert_eq!((s.ready.as_str(), s.status.as_str(), s.restarts, s.health), ("2/2", "Running", 1, Health::Ok));
    }

    #[test]
    fn partly_ready_is_a_warning() {
        let s = summarize(&two_containers(json!([running("a", true, 0), running("b", false, 0)])));
        assert_eq!((s.ready.as_str(), s.health), ("1/2", Health::Warn));
    }

    #[test]
    fn crash_loop() {
        let s = summarize(&two_containers(json!([
            running("a", true, 0),
            {"name": "b", "ready": false, "restartCount": 7, "image": "x", "imageID": "",
             "state": {"waiting": {"reason": "CrashLoopBackOff"}},
             "lastState": {"terminated": {"exitCode": 1, "finishedAt": "2026-01-01T00:10:00Z"}}}
        ])));
        assert_eq!((s.status.as_str(), s.restarts, s.health), ("CrashLoopBackOff", 7, Health::Error));
        assert_eq!(s.last_restart, Some(1767226200));
    }

    #[test]
    fn pending_without_statuses() {
        let p = pod(json!({"metadata": {"name": "p"}, "spec": {"containers": [{"name": "a"}]},
                           "status": {"phase": "Pending"}}));
        let s = summarize(&p);
        assert_eq!((s.ready.as_str(), s.status.as_str(), s.health), ("0/1", "Pending", Health::Warn));
    }

    #[test]
    fn container_creating_and_image_pull() {
        let waiting = |r: &str| {
            json!([{"name": "a", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                    "state": {"waiting": {"reason": r}}}])
        };
        let p = |r| {
            pod(json!({"metadata": {"name": "p"}, "spec": {"containers": [{"name": "a"}]},
                       "status": {"phase": "Pending", "containerStatuses": waiting(r)}}))
        };
        assert_eq!(summarize(&p("ContainerCreating")).health, Health::Warn);
        let s = summarize(&p("ImagePullBackOff"));
        assert_eq!((s.status.as_str(), s.health), ("ImagePullBackOff", Health::Error));
    }

    #[test]
    fn init_containers() {
        let p = pod(json!({
            "metadata": {"name": "p"},
            "spec": {"initContainers": [{"name": "i1"}, {"name": "i2"}], "containers": [{"name": "a"}]},
            "status": {"phase": "Pending", "initContainerStatuses": [
                {"name": "i1", "ready": true, "restartCount": 0, "image": "x", "imageID": "",
                 "state": {"terminated": {"exitCode": 0}}},
                {"name": "i2", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                 "state": {"running": {}}}
            ]}
        }));
        let s = summarize(&p);
        assert_eq!((s.status.as_str(), s.health), ("Init:1/2", Health::Warn));

        let p = pod(json!({
            "metadata": {"name": "p"},
            "spec": {"initContainers": [{"name": "i1"}], "containers": [{"name": "a"}]},
            "status": {"phase": "Pending", "initContainerStatuses": [
                {"name": "i1", "ready": false, "restartCount": 3, "image": "x", "imageID": "",
                 "state": {"terminated": {"exitCode": 2}}}]}
        }));
        let s = summarize(&p);
        assert_eq!((s.status.as_str(), s.restarts, s.health), ("Init:ExitCode:2", 3, Health::Error));
    }

    #[test]
    fn completed_job_pod() {
        let p = pod(json!({
            "metadata": {"name": "p"},
            "spec": {"containers": [{"name": "a"}]},
            "status": {"phase": "Succeeded", "containerStatuses": [
                {"name": "a", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                 "state": {"terminated": {"exitCode": 0, "reason": "Completed"}}}]}
        }));
        let s = summarize(&p);
        assert_eq!((s.ready.as_str(), s.status.as_str(), s.health), ("0/1", "Completed", Health::Done));
    }

    #[test]
    fn terminating_and_evicted() {
        let mut p = two_containers(json!([running("a", true, 0), running("b", true, 0)]));
        p.metadata.deletion_timestamp =
            Some(k8s_openapi::apimachinery::pkg::apis::meta::v1::Time("2026-01-01T00:00:00Z".parse().unwrap()));
        assert_eq!(summarize(&p).status, "Terminating");
        let p = pod(json!({"metadata": {"name": "p"}, "spec": {"containers": [{"name": "a"}]},
                           "status": {"phase": "Failed", "reason": "Evicted"}}));
        let s = summarize(&p);
        assert_eq!((s.status.as_str(), s.health), ("Evicted", Health::Error));
    }

    #[test]
    fn signal_and_oom() {
        let s = summarize(&two_containers(json!([
            running("a", true, 0),
            {"name": "b", "ready": false, "restartCount": 1, "image": "x", "imageID": "",
             "state": {"terminated": {"exitCode": 137, "reason": "OOMKilled"}}}
        ])));
        assert_eq!((s.status.as_str(), s.health), ("OOMKilled", Health::Error));
        let s = summarize(&two_containers(json!([
            running("a", true, 0),
            {"name": "b", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
             "state": {"terminated": {"exitCode": 0, "signal": 9}}}
        ])));
        assert_eq!(s.status, "Signal:9");
    }
}
