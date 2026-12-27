//! The pods whose logs a workload's log view shows, followed: they come and
//! go, their containers start, and an Argo Rollout changes what they are to
//! it.

use std::collections::{BTreeMap, HashSet};
use std::time::Duration;

use futures::stream::{self, BoxStream, StreamExt};
use k8s_openapi::api::core::v1::Pod;
use kube::Client;
use kube::api::{Api, DynamicObject};
use kube::core::{ApiResource, GroupVersionKind};
use kube::runtime::WatchStreamExt;
use kube::runtime::watcher::{self, Event, watcher};
use model::feed::{LogPod, ObjectRef};
use model::kinds::KindInfo;
use serde_json::Value;

use super::{selector_of, xray};

/// Longer than the longest wait between two tries of a broken watch.
const QUIET: Duration = Duration::from_secs(45);

enum Change {
    Pod(Result<Box<Event<Pod>>, String>),
    Rollout(Value),
}

pub fn log_pods(
    client: Client,
    kind: KindInfo,
    object: ObjectRef,
) -> BoxStream<'static, Result<Vec<LogPod>, String>> {
    let gvk = GroupVersionKind::gvk(&kind.group, &kind.version, &kind.kind);
    let resource = ApiResource::from_gvk_with_plural(&gvk, &kind.plural);
    let namespace = object.namespace.clone().unwrap_or_default();
    let owners: Api<DynamicObject> = Api::namespaced_with(client.clone(), &namespace, &resource);
    let pods: Api<Pod> = Api::namespaced(client, &namespace);
    let is_rollout = kind.kind == "Rollout" && kind.group == "argoproj.io";
    async_stream::stream! {
        let owner = match owners.get(&object.name).await {
            Ok(owner) => serde_json::to_value(owner).unwrap_or_default(),
            Err(e) => {
                yield Err(message(&e));
                return;
            }
        };
        // Never watch without one: that would be every pod of the namespace.
        let Some(selector) = pods_selector(&owner) else {
            yield Err("it has no selector".into());
            return;
        };
        let pods = watcher(pods, watcher::Config::default().labels(&selector))
            .default_backoff()
            .map(|e| Change::Pod(e.map(Box::new).map_err(|e| e.to_string())));
        // Without the right to watch it, a Rollout's roles stay as they were.
        let rollout = if is_rollout {
            let one = format!("metadata.name={}", object.name);
            watcher(owners, watcher::Config::default().fields(&one))
                .default_backoff()
                .filter_map(|e| async move {
                    match e {
                        Ok(Event::Apply(o) | Event::InitApply(o)) => {
                            serde_json::to_value(o).ok().map(Change::Rollout)
                        }
                        _ => None,
                    }
                })
                .boxed()
        } else {
            stream::empty().boxed()
        };
        let mut lists = follow(stream::select(pods.boxed(), rollout).boxed(), owner, is_rollout);
        while let Some(list) = lists.next().await {
            yield list;
        }
    }
    .boxed()
}

/// The pods after each change that matters. A watch that broke says why; it
/// says nothing when it works again, so without another word for a while the
/// pods are told as they were.
fn follow(
    mut changes: BoxStream<'static, Change>,
    mut owner: Value,
    is_rollout: bool,
) -> BoxStream<'static, Result<Vec<LogPod>, String>> {
    async_stream::stream! {
        let mut found = Found::default();
        let mut last: Option<Result<Vec<LogPod>, String>> = None;
        loop {
            let broken = matches!(last, Some(Err(_))) && found.listed;
            let change = if broken {
                match tokio::time::timeout(QUIET, changes.next()).await {
                    Ok(change) => change.map(Some),
                    Err(_) => Some(None),
                }
            } else {
                changes.next().await.map(Some)
            };
            let Some(change) = change else { return };
            match change {
                Some(Change::Pod(Err(e))) => {
                    if last.as_ref() != Some(&Err(e.clone())) {
                        last = Some(Err(e.clone()));
                        yield Err(e);
                    }
                    continue;
                }
                Some(Change::Pod(Ok(event))) => found.apply(*event),
                Some(Change::Rollout(value)) => owner = value,
                None => {}
            }
            if !found.listed {
                continue;
            }
            let now = Ok(found.log_pods(is_rollout.then_some(&owner)));
            if last.as_ref() != Some(&now) {
                last = Some(now.clone());
                yield now;
            }
        }
    }
    .boxed()
}

/// The object's selector; a Rollout that refers to a Deployment has its only
/// in the status.
fn pods_selector(owner: &Value) -> Option<String> {
    selector_of(owner).or_else(|| {
        owner["status"]["selector"].as_str().filter(|s| !s.is_empty()).map(String::from)
    })
}

/// The pods listed and watched so far.
#[derive(Default)]
struct Found {
    pods: BTreeMap<String, Pod>,
    /// A list under way: it replaces the pods once complete.
    listing: BTreeMap<String, Pod>,
    listed: bool,
    /// The revisions a Rollout has told of, or had pods of from the start:
    /// a pod of another is of one it is about to start.
    revisions: HashSet<String>,
}

impl Found {
    fn apply(&mut self, event: Event<Pod>) {
        let name = |p: &Pod| p.metadata.name.clone().unwrap_or_default();
        match event {
            Event::Init => self.listing.clear(),
            Event::InitApply(pod) => {
                self.listing.insert(name(&pod), pod);
            }
            Event::InitDone => {
                self.pods = std::mem::take(&mut self.listing);
                if !self.listed {
                    self.revisions.extend(self.pods.values().filter_map(revision));
                }
                self.listed = true;
            }
            Event::Apply(pod) => {
                self.pods.insert(name(&pod), pod);
            }
            Event::Delete(pod) => {
                self.pods.remove(&name(&pod));
            }
        }
    }

    /// With the Rollout they belong to, their roles.
    fn log_pods(&mut self, rollout: Option<&Value>) -> Vec<LogPod> {
        if let Some(status) = rollout.map(|r| &r["status"]) {
            let told = [
                &status["stableRS"],
                &status["currentPodHash"],
                &status["blueGreen"]["activeSelector"],
            ];
            self.revisions.extend(told.iter().filter_map(|v| v.as_str()).map(String::from));
        }
        let known = |p: &Pod| revision(p).is_none_or(|r| self.revisions.contains(&r));
        self.pods.values().map(|p| log_pod(p, rollout.filter(|_| known(p)))).collect()
    }
}

/// The ReplicaSet of a Rollout the pod is of.
fn revision(pod: &Pod) -> Option<String> {
    pod.metadata.labels.as_ref()?.get(xray::ROLLOUT_HASH).cloned()
}

fn log_pod(pod: &Pod, rollout: Option<&Value>) -> LogPod {
    let spec = pod.spec.as_ref();
    let sidecars = spec
        .and_then(|s| s.init_containers.as_ref())
        .into_iter()
        .flatten()
        .filter(|c| c.restart_policy.as_deref() == Some("Always"));
    let containers: Vec<String> = spec
        .map(|s| s.containers.iter())
        .into_iter()
        .flatten()
        .chain(sidecars)
        .map(|c| c.name.clone())
        .collect();
    let status = pod.status.as_ref();
    let statuses = || {
        let regular = status.and_then(|s| s.container_statuses.as_ref());
        let init = status.and_then(|s| s.init_container_statuses.as_ref());
        regular.into_iter().flatten().chain(init.into_iter().flatten())
    };
    let started = containers.iter().filter(|name| {
        statuses().any(|s| {
            let state = s.state.as_ref();
            s.name == **name
                && (s.restart_count > 0
                    || state.is_some_and(|st| st.running.is_some() || st.terminated.is_some()))
        })
    });
    let waiting = statuses().find_map(|s| {
        let reason = s.state.as_ref()?.waiting.as_ref()?.reason.clone()?;
        (s.restart_count == 0 && !matches!(&*reason, "ContainerCreating" | "PodInitializing"))
            .then_some(reason)
    });
    let labels = serde_json::to_value(&pod.metadata.labels).unwrap_or_default();
    LogPod {
        uid: pod.metadata.uid.clone().unwrap_or_default(),
        name: pod.metadata.name.clone().unwrap_or_default(),
        role: rollout.map(|r| xray::pod_role(r, &labels).to_string()),
        created: pod.metadata.creation_timestamp.as_ref().map_or(0, |t| t.0.as_second()),
        started: started.cloned().collect(),
        containers,
        waiting,
    }
}

fn message(e: &kube::Error) -> String {
    match e {
        kube::Error::Api(status) => status.message.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pod(name: &str, hash: &str, statuses: Value) -> Pod {
        serde_json::from_value(json!({
            "metadata": {"name": name, "creationTimestamp": "2026-12-27T10:00:00Z",
                         "labels": {"app": "web", "rollouts-pod-template-hash": hash}},
            "spec": {"initContainers": [{"name": "migrate"}, {"name": "proxy", "restartPolicy": "Always"}],
                     "containers": [{"name": "app"}]},
            "status": statuses
        }))
        .unwrap()
    }

    fn running(name: &str) -> Value {
        json!({"name": name, "ready": true, "restartCount": 0, "image": "i", "imageID": "",
               "state": {"running": {}}})
    }

    fn waiting(name: &str, reason: &str) -> Value {
        json!({"name": name, "ready": false, "restartCount": 0, "image": "i", "imageID": "",
               "state": {"waiting": {"reason": reason}}})
    }

    #[test]
    fn a_pod_has_its_containers_and_sidecars_and_those_that_started() {
        let status = json!({"containerStatuses": [waiting("app", "ContainerCreating")],
                            "initContainerStatuses": [running("migrate"), running("proxy")]});
        let p = log_pod(&pod("web-1", "aaa", status), None);
        assert_eq!(
            (p.containers, p.started),
            (vec!["app".into(), "proxy".into()], vec!["proxy".into()])
        );
        assert_eq!((p.role, p.waiting), (None, None), "creating is a matter of time");
        assert_eq!(p.created, 1_798_365_600);

        let status = json!({"containerStatuses": [waiting("app", "ImagePullBackOff")]});
        let p = log_pod(&pod("web-1", "aaa", status), None);
        assert_eq!((p.started.len(), p.waiting.as_deref()), (0, Some("ImagePullBackOff")));
    }

    #[test]
    fn a_rollouts_pods_have_roles_that_follow_it() {
        let role = |rollout: &Value, hash| {
            log_pod(&pod("web-1", hash, json!({})), Some(rollout)).role.unwrap()
        };
        let canary = json!({"kind": "Rollout", "spec": {"strategy": {"canary": {}}},
                            "status": {"stableRS": "aaa", "currentPodHash": "bbb"}});
        assert_eq!(
            [role(&canary, "aaa"), role(&canary, "bbb"), role(&canary, "ccc")],
            ["stable", "canary", "old"]
        );
        let promoted = json!({"kind": "Rollout", "spec": {"strategy": {"canary": {}}},
                              "status": {"stableRS": "bbb", "currentPodHash": "bbb"}});
        assert_eq!([role(&promoted, "aaa"), role(&promoted, "bbb")], ["old", "stable"]);
        let blue_green = json!({"kind": "Rollout", "spec": {"strategy": {"blueGreen": {}}},
                                "status": {"blueGreen": {"activeSelector": "aaa"}, "currentPodHash": "bbb"}});
        assert_eq!([role(&blue_green, "aaa"), role(&blue_green, "bbb")], ["active", "preview"]);
    }

    #[test]
    fn a_revision_the_rollout_has_not_told_of_yet_has_no_role() {
        let rollout = |current: &str| {
            json!({"kind": "Rollout", "spec": {"strategy": {"canary": {}}},
                   "status": {"stableRS": "aaa", "currentPodHash": current}})
        };
        let p = |name: &str, hash: &str| pod(name, hash, json!({}));
        let roles = |f: &mut Found, r: &Value| -> Vec<Option<String>> {
            f.log_pods(Some(r)).into_iter().map(|p| p.role).collect()
        };
        let some = |r: &str| Some(r.to_string());
        let mut found = Found::default();
        // One of a revision before those the Rollout names is an old one.
        for e in [
            Event::Init,
            Event::InitApply(p("a", "aaa")),
            Event::InitApply(p("b", "zzz")),
            Event::InitDone,
        ] {
            found.apply(e);
        }
        assert_eq!(roles(&mut found, &rollout("aaa")), [some("stable"), some("old")]);
        found.apply(Event::Apply(p("c", "bbb")));
        assert_eq!(roles(&mut found, &rollout("aaa")), [some("stable"), some("old"), None]);
        assert_eq!(
            roles(&mut found, &rollout("bbb")),
            [some("stable"), some("old"), some("canary")]
        );
        // And once told of, it is old when it is replaced.
        assert_eq!(roles(&mut found, &rollout("ccc"))[2], some("old"));
    }

    #[test]
    fn a_list_replaces_the_pods_once_it_is_complete() {
        let p = |name: &str| pod(name, "aaa", json!({}));
        let names = |f: &Found| f.pods.keys().cloned().collect::<Vec<_>>();
        let mut found = Found::default();
        for e in [Event::Init, Event::InitApply(p("a")), Event::InitApply(p("b"))] {
            found.apply(e);
        }
        assert!(!found.listed);
        found.apply(Event::InitDone);
        found.apply(Event::Apply(p("c")));
        found.apply(Event::Delete(p("a")));
        assert_eq!(names(&found), ["b", "c"]);
        // Listed again after a break: what went meanwhile goes only then.
        found.apply(Event::Init);
        found.apply(Event::InitApply(p("c")));
        assert_eq!(names(&found), ["b", "c"]);
        found.apply(Event::InitDone);
        assert_eq!(names(&found), ["c"]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_watch_that_works_again_without_a_word_is_told_of() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let changes = stream::unfold(rx, |mut rx| async { rx.recv().await.map(|c| (c, rx)) });
        let mut lists = follow(changes.boxed(), json!({}), false);
        let event = |e| Change::Pod(Ok(Box::new(e)));
        for e in [Event::Init, Event::InitApply(pod("a", "aaa", json!({}))), Event::InitDone] {
            tx.send(event(e)).ok().unwrap();
        }
        assert_eq!(lists.next().await.unwrap().unwrap().len(), 1);
        for _ in 0..2 {
            tx.send(Change::Pod(Err("refused".into()))).ok().unwrap();
        }
        assert_eq!(lists.next().await, Some(Err("refused".into())), "once");
        // It is tried again meanwhile and nothing changed.
        let began = tokio::time::Instant::now();
        assert_eq!(lists.next().await.unwrap().unwrap().len(), 1);
        assert!(began.elapsed() >= QUIET);
        let more = tokio::time::timeout(QUIET * 3, lists.next()).await;
        assert!(more.is_err(), "nor again while it works");
    }

    #[test]
    fn an_object_without_a_selector_selects_nothing() {
        assert_eq!(pods_selector(&json!({"kind": "Service", "spec": {}})), None);
        assert_eq!(
            pods_selector(&json!({"spec": {"selector": {}}, "status": {"selector": ""}})),
            None
        );
        let by_reference =
            json!({"spec": {"workloadRef": {"name": "web"}}, "status": {"selector": "app=web"}});
        assert_eq!(pods_selector(&by_reference).as_deref(), Some("app=web"));
    }
}
