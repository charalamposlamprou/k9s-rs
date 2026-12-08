//! A pod's READY / STATUS / RESTARTS, worked out the way `kubectl get pods`
//! does, so the two tools agree.

use k8s_openapi::api::core::v1::ContainerStateTerminated;
use kube::core::DynamicObject;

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

fn terminated_reason(t: &serde_json::Value) -> String {
    match (t["reason"].as_str(), t["signal"].as_i64()) {
        (Some(r), _) if !r.is_empty() => r.to_owned(),
        (_, Some(sig)) if sig != 0 => format!("Signal:{sig}"),
        _ => format!("ExitCode:{}", t["exitCode"].as_i64().unwrap_or(0)),
    }
}

/// A container's status in a pod (as JSON), by name; `None` names the only
/// container there is. Init containers count too.
pub fn container_status<'a>(pod: &'a serde_json::Value, container: Option<&str>) -> Option<&'a serde_json::Value> {
    let statuses = || {
        ["/status/containerStatuses", "/status/initContainerStatuses"]
            .into_iter()
            .filter_map(|p| pod.pointer(p)?.as_array())
            .flatten()
    };
    match container {
        Some(name) => statuses().find(|s| s.get("name").and_then(|n| n.as_str()) == Some(name)),
        // A single-container pod: the only status there is.
        None => {
            let mut all = statuses();
            let first = all.next()?;
            all.next().is_none().then_some(first)
        }
    }
}

/// A restart this recent (seconds) warns: the pods table colours the row and
/// explain reports a finding, so the two agree.
pub const RECENT_RESTART: i64 = 10 * 60;

/// How a container's previous run ended: its `lastState.terminated`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LastTermination {
    pub exit_code: i32,
    /// Set when a signal ended it.
    pub signal: Option<i32>,
    pub reason: Option<String>,
    /// When it ended, in UTC.
    pub finished_at: Option<k8s_openapi::jiff::Timestamp>,
}

impl LastTermination {
    /// The container's last termination, from a pod as JSON.
    pub fn from_pod(pod: &serde_json::Value, container: Option<&str>) -> Option<Self> {
        Self::from_status(container_status(pod, container)?)
    }

    /// From one entry of a pod's `containerStatuses`.
    pub fn from_status(status: &serde_json::Value) -> Option<Self> {
        let t = status.pointer("/lastState/terminated")?;
        let t: ContainerStateTerminated = serde_json::from_value(t.clone()).ok()?;
        Some(Self {
            exit_code: t.exit_code,
            signal: t.signal.filter(|s| *s != 0),
            reason: t.reason.filter(|r| !r.is_empty()),
            finished_at: t.finished_at.map(|f| f.0),
        })
    }

    /// "exited 20 Error 07:18:23Z", "killed by signal 9 07:18:23Z"; with
    /// the date, "exited 20 Error 2026-12-04 07:18:23Z", unless it was
    /// today (UTC) as of `now`, Unix seconds. UTC, as kubelet stamps the
    /// log lines.
    pub fn summary(&self, now: i64) -> String {
        let mut s = self.cause();
        if let Some(at) = self.finished_at {
            let today = at.as_second().div_euclid(86_400) == now.div_euclid(86_400);
            s.push_str(&at.strftime(if today { " %H:%M:%SZ" } else { " %Y-%m-%d %H:%M:%SZ" }).to_string());
        }
        s
    }

    /// Ended well: exit 0, no signal.
    pub fn clean(&self) -> bool {
        self.exit_code == 0 && self.signal.is_none()
    }

    /// "exited 20 Error", "killed by signal 9": the summary without when.
    pub fn cause(&self) -> String {
        let mut s = match self.signal {
            Some(sig) => format!("killed by signal {sig}"),
            None => format!("exited {}", self.exit_code),
        };
        if let Some(r) = &self.reason {
            s.push(' ');
            s.push_str(r);
        }
        s
    }
}

fn list(v: &serde_json::Value) -> std::slice::Iter<'_, serde_json::Value> {
    v.as_array().map(Vec::as_slice).unwrap_or_default().iter()
}

fn non_empty(v: &serde_json::Value) -> Option<&str> {
    v.as_str().filter(|s| !s.is_empty())
}

/// A pod's READY / STATUS / RESTARTS, read straight from the object's JSON
/// (this runs for every pod on every watch event, so nothing is converted
/// to typed structs). Matches kubectl's printer.
pub fn summarize(obj: &DynamicObject) -> PodSummary {
    let pod = &obj.data;
    let spec = &pod["spec"];
    let status = &pod["status"];
    let containers = spec["containers"].as_array().map_or(0, Vec::len);
    let init_count = spec["initContainers"].as_array().map_or(0, Vec::len);

    let mut reason: String =
        non_empty(&status["reason"]).or_else(|| status["phase"].as_str()).unwrap_or("Unknown").to_owned();

    let mut restarts = 0;
    let mut last_restart = None;
    let mut note_restart = |cs: &serde_json::Value| {
        restarts += cs["restartCount"].as_i64().unwrap_or(0).max(0) as u32;
        let finished = cs["lastState"]["terminated"]["finishedAt"].as_str();
        if let Some(t) = finished.and_then(|f| f.parse::<k8s_openapi::jiff::Timestamp>().ok()) {
            let t = t.as_second();
            last_restart = Some(last_restart.map_or(t, |l: i64| l.max(t)));
        }
    };

    let mut initializing = false;
    for (i, cs) in list(&status["initContainerStatuses"]).enumerate() {
        note_restart(cs);
        let state = &cs["state"];
        if state["terminated"].is_object() {
            if state["terminated"]["exitCode"].as_i64().unwrap_or(0) == 0 {
                continue;
            }
            reason = format!("Init:{}", terminated_reason(&state["terminated"]));
        } else if let Some(r) = non_empty(&state["waiting"]["reason"]).filter(|r| *r != "PodInitializing") {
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
        for cs in list(&status["containerStatuses"]).rev() {
            note_restart(cs);
            let state = &cs["state"];
            if let Some(r) = non_empty(&state["waiting"]["reason"]) {
                reason = r.to_owned();
            } else if state["terminated"].is_object() {
                reason = terminated_reason(&state["terminated"]);
            } else if state["running"].is_object() && cs["ready"].as_bool() == Some(true) {
                running = true;
                ready += 1;
            }
        }
        if reason == "Completed" && running {
            let pod_ready = list(&status["conditions"])
                .any(|c| c["type"].as_str() == Some("Ready") && c["status"].as_str() == Some("True"));
            reason = if pod_ready { "Running".into() } else { "NotReady".into() };
        }
    } else {
        for cs in list(&status["containerStatuses"]) {
            note_restart(cs);
        }
    }

    if obj.metadata.deletion_timestamp.is_some() {
        reason = if status["reason"].as_str() == Some("NodeLost") { "Unknown".into() } else { "Terminating".into() };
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
    use k8s_openapi::api::core::v1::{ContainerStatus, Pod};
    use serde_json::json;

    /// Both implementations, which must agree; every test below runs through this.
    fn summarize(pod: &Pod) -> PodSummary {
        let typed = summarize_typed(pod);
        let obj: DynamicObject = serde_json::from_value(serde_json::to_value(pod).unwrap()).unwrap();
        assert_eq!(super::summarize(&obj), typed);
        typed
    }

    /// The typed implementation this module used to ship, kept as the oracle.
    fn typed_terminated_reason(t: &ContainerStateTerminated) -> String {
        match (&t.reason, t.signal) {
            (Some(r), _) if !r.is_empty() => r.clone(),
            (_, Some(sig)) if sig != 0 => format!("Signal:{sig}"),
            _ => format!("ExitCode:{}", t.exit_code),
        }
    }

    fn summarize_typed(pod: &Pod) -> PodSummary {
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
            if let Some(t) =
                cs.last_state.as_ref().and_then(|s| s.terminated.as_ref()).and_then(|t| t.finished_at.as_ref())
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
                reason = format!("Init:{}", typed_terminated_reason(t));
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
                    reason = typed_terminated_reason(t);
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
            "Running" | "Pending" | "ContainerCreating" | "PodInitializing" | "Terminating" | "NotReady" => {
                Health::Warn
            }
            r if r.starts_with("Init:") && r[5..].contains('/') => Health::Warn,
            _ => Health::Error,
        };
        PodSummary { ready: format!("{ready}/{containers}"), status: reason, restarts, last_restart, health }
    }

    /// 2026-12-06T12:00:00Z.
    const DEC_6: i64 = 1_796_558_400;

    fn terminated(name: &str, terminated: serde_json::Value) -> serde_json::Value {
        json!({"name": name, "ready": false, "restartCount": 1, "image": "x", "imageID": "",
               "lastState": {"terminated": terminated}})
    }

    #[test]
    fn last_termination_says_exit_code_reason_and_time() {
        let p = json!({"status": {"containerStatuses": [
            terminated("dex", json!({"exitCode": 20, "reason": "Error", "finishedAt": "2026-12-06T07:18:23Z"})),
            running("other", true, 0),
        ]}});
        let t = LastTermination::from_pod(&p, Some("dex")).unwrap();
        assert_eq!(t.summary(DEC_6), "exited 20 Error 07:18:23Z");
        assert_eq!(LastTermination::from_pod(&p, Some("other")), None, "never restarted");
        assert_eq!(LastTermination::from_pod(&p, Some("missing")), None);
        assert_eq!(LastTermination::from_pod(&p, None), None, "which container is ambiguous");
    }

    #[test]
    fn last_termination_on_another_day_says_the_date() {
        let p = json!({"status": {"containerStatuses": [
            terminated("dex", json!({"exitCode": 20, "reason": "Error", "finishedAt": "2026-12-04T07:18:23Z"})),
        ]}});
        let t = LastTermination::from_pod(&p, None).unwrap();
        assert_eq!(t.summary(DEC_6), "exited 20 Error 2026-12-04 07:18:23Z");
        let just_before_midnight = DEC_6 - 12 * 3600 - 1;
        let day_of = LastTermination { finished_at: Some("2026-12-05T23:59:59Z".parse().unwrap()), ..t.clone() };
        assert_eq!(day_of.summary(just_before_midnight), "exited 20 Error 23:59:59Z");
        assert_eq!(day_of.summary(just_before_midnight + 1), "exited 20 Error 2026-12-05 23:59:59Z");
        assert!(!t.clean());
        assert!(LastTermination { exit_code: 0, ..t }.clean());
    }

    #[test]
    fn last_termination_by_a_signal() {
        let p = json!({"status": {"containerStatuses": [
            terminated("app", json!({"exitCode": 143, "signal": 15, "finishedAt": "2026-12-06T23:59:01Z"})),
        ]}});
        assert_eq!(LastTermination::from_pod(&p, None).unwrap().summary(DEC_6), "killed by signal 15 23:59:01Z");
    }

    #[test]
    fn last_termination_oom_killed() {
        let p = json!({"status": {"containerStatuses": [
            terminated("app", json!({"exitCode": 137, "reason": "OOMKilled", "finishedAt": "2026-12-06T01:02:03Z"})),
        ]}});
        assert_eq!(
            LastTermination::from_pod(&p, Some("app")).unwrap().summary(DEC_6),
            "exited 137 OOMKilled 01:02:03Z"
        );
    }

    #[test]
    fn last_termination_of_an_init_container() {
        let p = json!({"status": {
            "containerStatuses": [running("app", false, 0)],
            "initContainerStatuses": [terminated("migrate", json!({"exitCode": 1, "reason": "Error"}))],
        }});
        assert_eq!(LastTermination::from_pod(&p, Some("migrate")).unwrap().summary(DEC_6), "exited 1 Error");
    }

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

    #[test]
    fn odd_pods_agree_with_the_typed_path() {
        let c = |n: &str| json!({"name": n});
        let done = |n: &str| {
            json!({"name": n, "ready": false, "restartCount": 2, "image": "x", "imageID": "",
                   "state": {"terminated": {"exitCode": 0, "reason": "Completed"}},
                   "lastState": {"terminated": {"exitCode": 1, "finishedAt": "2026-12-06T07:18:23Z"}}})
        };
        let odd = [
            // No status at all.
            json!({"metadata": {"name": "p"}, "spec": {"containers": [c("a")]}}),
            // No spec, no status.
            json!({"metadata": {"name": "p"}}),
            // Init containers only, still waiting.
            json!({"metadata": {"name": "p"}, "spec": {"containers": [c("a")], "initContainers": [c("i"), c("j")]},
                   "status": {"phase": "Pending", "initContainerStatuses": [
                       {"name": "i", "ready": false, "restartCount": 0, "image": "x", "imageID": "",
                        "state": {"waiting": {"reason": "PodInitializing"}}}]}}),
            // Completed container beside a running one, and no Ready condition.
            json!({"metadata": {"name": "p"}, "spec": {"containers": [c("a"), c("b")]},
                   "status": {"phase": "Running", "containerStatuses": [done("a"), running("b", true, 0)]}}),
            // The same, with the Ready condition (and one that is False).
            json!({"metadata": {"name": "p"}, "spec": {"containers": [c("a"), c("b")]},
                   "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}],
                              "containerStatuses": [done("a"), running("b", true, 0)]}}),
            json!({"metadata": {"name": "p"}, "spec": {"containers": [c("a"), c("b")]},
                   "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "False"}],
                              "containerStatuses": [done("a"), running("b", true, 0)]}}),
            // Deleted, and deleted off a lost node.
            json!({"metadata": {"name": "p", "deletionTimestamp": "2026-12-06T07:18:23Z"},
                   "spec": {"containers": [c("a")]},
                   "status": {"phase": "Running", "containerStatuses": [running("a", true, 0)]}}),
            json!({"metadata": {"name": "p", "deletionTimestamp": "2026-12-06T07:18:23Z"},
                   "spec": {"containers": [c("a")]}, "status": {"phase": "Running", "reason": "NodeLost"}}),
            // An ephemeral container is not counted.
            json!({"metadata": {"name": "p"},
                   "spec": {"containers": [c("a")], "ephemeralContainers": [c("debug")]},
                   "status": {"phase": "Running", "containerStatuses": [running("a", true, 0)],
                              "ephemeralContainerStatuses": [running("debug", true, 0)]}}),
            // Evicted, a signal, an empty reason, a failed init container.
            json!({"metadata": {"name": "p"}, "spec": {"containers": [c("a")]},
                   "status": {"phase": "Failed", "reason": "Evicted"}}),
            json!({"metadata": {"name": "p"}, "spec": {"containers": [c("a")]},
                   "status": {"phase": "Running", "containerStatuses": [
                       {"name": "a", "ready": false, "restartCount": 1, "image": "x", "imageID": "",
                        "state": {"terminated": {"exitCode": 137, "signal": 9, "reason": ""}}}]}}),
            json!({"metadata": {"name": "p"}, "spec": {"containers": [c("a")], "initContainers": [c("i")]},
                   "status": {"phase": "Pending", "containerStatuses": [running("a", false, 3)],
                              "initContainerStatuses": [
                       {"name": "i", "ready": false, "restartCount": 4, "image": "x", "imageID": "",
                        "state": {"terminated": {"exitCode": 2}}}]}}),
        ];
        for v in odd {
            summarize(&pod(v));
        }
    }
}
