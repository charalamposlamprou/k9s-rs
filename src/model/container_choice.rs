//! Which container `l` and `p` mean on a pod: the one that restarted, the
//! pod's default, or a pick in a useful order.

use kube::core::DynamicObject;

use super::pod_status::LastTermination;

/// The annotation `kubectl logs` and `kubectl exec` default to.
pub const DEFAULT_CONTAINER: &str = "kubectl.kubernetes.io/default-container";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerKind {
    Regular,
    /// An init container with `restartPolicy: Always`: runs alongside.
    Sidecar,
    Init,
}

/// What a pod row keeps of one container, for choosing whose logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerInfo {
    pub name: String,
    pub kind: ContainerKind,
    pub restarts: i32,
    /// How its previous run ended, if the kubelet still says.
    pub last: Option<LastTermination>,
}

/// A pod's containers, init containers (and sidecars) first, as the spec
/// lists them. Ephemeral (debug) containers are left out: `l` and `p` are
/// for the pod's own containers. Runs on every pod watch event, so it
/// borrows the JSON and allocates only the summaries.
pub fn summaries(obj: &DynamicObject) -> Box<[ContainerInfo]> {
    let pod = &obj.data;
    let list = |field: &str| pod["spec"][field].as_array().map(Vec::as_slice).unwrap_or_default();
    let statuses = |field: &str| pod["status"][field].as_array().map(Vec::as_slice).unwrap_or_default();
    let init = list("initContainers").iter().map(|c| {
        let kind = if c["restartPolicy"] == "Always" { ContainerKind::Sidecar } else { ContainerKind::Init };
        (c, kind, statuses("initContainerStatuses"))
    });
    let main = list("containers").iter().map(|c| (c, ContainerKind::Regular, statuses("containerStatuses")));
    init.chain(main)
        .filter_map(|(c, kind, statuses)| {
            let name = c["name"].as_str()?;
            let status = statuses.iter().find(|s| s["name"].as_str() == Some(name));
            let restarts = status.and_then(|s| s["restartCount"].as_i64()).unwrap_or(0) as i32;
            let last = status.and_then(LastTermination::from_status);
            Some(ContainerInfo { name: name.to_owned(), kind, restarts, last })
        })
        .collect()
}

/// The pod's `kubectl.kubernetes.io/default-container`, if set.
pub fn default_container(obj: &DynamicObject) -> Option<String> {
    obj.metadata.annotations.as_ref()?.get(DEFAULT_CONTAINER).filter(|s| !s.is_empty()).cloned()
}

/// The containers `l` offers, in order: the default container, regular
/// ones as the spec lists them, native sidecars, then init containers.
pub fn logs_order<'a>(containers: &'a [ContainerInfo], default: Option<&str>) -> Vec<&'a ContainerInfo> {
    let rank = |c: &ContainerInfo| {
        if Some(c.name.as_str()) == default {
            0
        } else {
            match c.kind {
                ContainerKind::Regular => 1,
                ContainerKind::Sidecar => 2,
                ContainerKind::Init => 3,
            }
        }
    };
    let mut out: Vec<&ContainerInfo> = containers.iter().collect();
    out.sort_by_key(|c| rank(c));
    out
}

/// The containers that have restarted, the one that ended most recently
/// first; those whose end isn't known come last.
pub fn restarted(containers: &[ContainerInfo]) -> Vec<&ContainerInfo> {
    let mut out: Vec<&ContainerInfo> = containers.iter().filter(|c| c.restarts > 0).collect();
    out.sort_by_key(|c| std::cmp::Reverse(c.last.as_ref().and_then(|l| l.finished_at)));
    out
}

/// "3 restarts · exited 1 Error", "1 restart · killed by signal 9", or the
/// count alone.
pub fn restart_label(c: &ContainerInfo) -> String {
    let n = c.restarts;
    let mut s = format!("{n} restart{}", if n == 1 { "" } else { "s" });
    if let Some(last) = &c.last {
        s.push_str(" · ");
        s.push_str(&last.cause());
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn info(name: &str, kind: ContainerKind) -> ContainerInfo {
        ContainerInfo { name: name.into(), kind, restarts: 0, last: None }
    }

    fn names(v: &[&ContainerInfo]) -> Vec<String> {
        v.iter().map(|c| c.name.clone()).collect()
    }

    #[test]
    fn summaries_tell_kinds_restarts_and_how_it_ended() {
        let obj: DynamicObject = serde_json::from_value(json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "p", "annotations": {DEFAULT_CONTAINER: "app"}},
            "spec": {"initContainers": [{"name": "setup"}, {"name": "proxy", "restartPolicy": "Always"}],
                     "containers": [{"name": "app"}]},
            "status": {
                "initContainerStatuses": [{"name": "setup", "restartCount": 2, "ready": false, "image": "", "imageID": "",
                    "lastState": {"terminated": {"exitCode": 1, "reason": "Error", "finishedAt": "2026-01-01T00:00:00Z"}}}],
                "containerStatuses": [{"name": "app", "restartCount": 0, "ready": true, "image": "", "imageID": ""}]}
        }))
        .unwrap();
        let s = summaries(&obj);
        let view: Vec<_> = s.iter().map(|c| (c.name.as_str(), c.kind, c.restarts)).collect();
        assert_eq!(
            view,
            [
                ("setup", ContainerKind::Init, 2),
                ("proxy", ContainerKind::Sidecar, 0),
                ("app", ContainerKind::Regular, 0)
            ]
        );
        assert_eq!(s[0].last.as_ref().unwrap().cause(), "exited 1 Error");
        assert_eq!(default_container(&obj).as_deref(), Some("app"));
    }

    #[test]
    fn logs_order_is_default_regular_sidecar_init() {
        let all = [
            info("setup", ContainerKind::Init),
            info("proxy", ContainerKind::Sidecar),
            info("web", ContainerKind::Regular),
            info("worker", ContainerKind::Regular),
        ];
        assert_eq!(names(&logs_order(&all, Some("worker"))), ["worker", "web", "proxy", "setup"]);
        assert_eq!(names(&logs_order(&all, None)), ["web", "worker", "proxy", "setup"]);
    }

    #[test]
    fn restart_label_says_how_it_ended() {
        let mut c = info("dex", ContainerKind::Regular);
        c.restarts = 1;
        assert_eq!(restart_label(&c), "1 restart");
        c.restarts = 3;
        c.last = Some(LastTermination { exit_code: 137, signal: Some(9), reason: None, finished_at: None });
        assert_eq!(restart_label(&c), "3 restarts · killed by signal 9");
    }
}
