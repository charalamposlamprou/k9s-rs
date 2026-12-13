use std::sync::Arc;
use std::time::Duration;

use kube::core::DynamicObject;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::*;
use crate::app::{AppEvent, BrowseStart, Effect};
use crate::cluster::fake::FakeCluster;
use crate::model::pvc_browse::{HelperSpec, Placement, helper_pod};
use crate::tui::tests::executor;

const NAME: &str = "k9s-rs-browse-data-0-abcde";

fn obj(value: Value) -> DynamicObject {
    serde_json::from_value(value).unwrap()
}

fn pvc(ns: &str, name: &str) -> DynamicObject {
    obj(json!({"apiVersion": "v1", "kind": "PersistentVolumeClaim",
        "metadata": {"name": name, "namespace": ns},
        "spec": {"accessModes": ["ReadWriteOnce"]}, "status": {"phase": "Bound"}}))
}

fn pod_using(ns: &str, name: &str, claim: &str, node: &str) -> DynamicObject {
    obj(json!({"apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": ns},
        "spec": {"nodeName": node, "containers": [{"name": "c", "image": "x"}],
            "volumes": [{"name": "v", "persistentVolumeClaim": {"claimName": claim}}]},
        "status": {"phase": "Running"}}))
}

fn waiting(reason: &str, message: &str) -> Value {
    json!({"phase": "Pending", "containerStatuses": [{"name": "browse", "image": "busybox:1.36", "imageID": "",
        "ready": false, "restartCount": 0, "state": {"waiting": {"reason": reason, "message": message}}}]})
}

fn running() -> Value {
    json!({"phase": "Running"})
}

fn browse_effect() -> Effect {
    Effect::BrowsePvc {
        namespace: "shop".into(),
        pvc: "data-0".into(),
        image: "busybox:1.36".into(),
        root: false,
        placement: Placement::Node("n1".into()),
        name: NAME.into(),
    }
}

/// The events up to the start's end: the progress texts and how it ended.
async fn until_started(rx: &mut mpsc::UnboundedReceiver<AppEvent>) -> (Vec<String>, BrowseStart) {
    let mut texts = Vec::new();
    loop {
        match rx.recv().await.expect("the start ends") {
            AppEvent::Progress { text, .. } => texts.push(text),
            AppEvent::PvcBrowseStarted { context, namespace, pvc, name, start } => {
                assert_eq!(
                    (context.as_str(), namespace.as_str(), pvc.as_str(), name.as_str()),
                    ("kind-dev", "shop", "data-0", NAME)
                );
                return (texts, start);
            }
            _ => {}
        }
    }
}

fn changes(fake: &FakeCluster) -> Vec<String> {
    fake.changes.lock().unwrap().clone()
}

fn created_and_deleted() -> Vec<String> {
    vec![format!("create pods shop/{NAME}"), format!("delete pods shop/{NAME}")]
}

#[tokio::test]
async fn a_plan_reads_the_pvc_and_the_namespaces_pods_and_names_the_helper() {
    let fake = Arc::new(FakeCluster::new());
    fake.insert("persistentvolumeclaims", pvc("shop", "data-0"));
    fake.insert("pods", pod_using("shop", "web-0", "data-0", "n1"));
    fake.insert("pods", pod_using("other", "web-0", "data-0", "n2"));
    let (mut exec, mut rx) = executor(fake.clone());
    exec.run(Effect::PreparePvcBrowse { namespace: "shop".into(), pvc: "data-0".into() });
    let Some(AppEvent::PvcBrowsePlan { context, namespace, pvc, placement, name }) = rx.recv().await else {
        panic!("a plan")
    };
    assert_eq!((context.as_str(), namespace.as_str(), pvc.as_str()), ("kind-dev", "shop", "data-0"));
    assert_eq!(placement, Ok(Placement::Node("n1".into())));
    let suffix = name.strip_prefix("k9s-rs-browse-data-0-").expect(&name);
    assert!(suffix.len() == 5 && suffix.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()), "{name}");
    assert_eq!(*fake.list_calls.lock().unwrap(), [("pods".to_owned(), Some("shop".to_owned()))]);
    assert!(changes(&fake).is_empty());
}

#[tokio::test]
async fn a_plan_for_a_pvc_that_is_gone_or_unbound_says_so() {
    let fake = Arc::new(FakeCluster::new());
    let mut pending = pvc("shop", "data-1");
    pending.data["status"]["phase"] = json!("Pending");
    fake.insert("persistentvolumeclaims", pending);
    let (mut exec, mut rx) = executor(fake);
    exec.run(Effect::PreparePvcBrowse { namespace: "shop".into(), pvc: "data-0".into() });
    let Some(AppEvent::PvcBrowsePlan { placement, .. }) = rx.recv().await else { panic!() };
    let err = placement.unwrap_err();
    assert!(err.contains("data-0") && err.contains("not found"), "{err}");
    exec.run(Effect::PreparePvcBrowse { namespace: "shop".into(), pvc: "data-1".into() });
    let Some(AppEvent::PvcBrowsePlan { placement, .. }) = rx.recv().await else { panic!() };
    assert_eq!(placement, Err("data-1 is Pending, nothing to browse".into()));
}

#[test]
fn suffixes_are_five_lowercase_letters_or_digits_and_differ() {
    let all: Vec<String> = (0..50).map(|_| suffix()).collect();
    for s in &all {
        assert!(s.len() == 5 && s.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()), "{s}");
    }
    let distinct: std::collections::HashSet<_> = all.iter().collect();
    assert!(distinct.len() > 45, "{all:?}");
}

#[tokio::test(start_paused = true)]
async fn browse_creates_the_model_pod_waits_for_running_then_hands_over() {
    let fake = Arc::new(FakeCluster::new());
    fake.pod_statuses.lock().unwrap().extend([waiting("ContainerCreating", ""), running()]);
    let (mut exec, mut rx) = executor(fake.clone());
    exec.run(browse_effect());
    let (texts, start) = until_started(&mut rx).await;
    assert_eq!(start, BrowseStart::Ready);
    assert_eq!(texts[0], format!("browse: starting {NAME}… (esc cancels)"));
    let spec = HelperSpec {
        namespace: "shop".into(),
        pvc: "data-0".into(),
        image: "busybox:1.36".into(),
        root: false,
        placement: Placement::Node("n1".into()),
        suffix: "abcde".into(),
    };
    let created = fake.created.lock().unwrap().clone();
    assert_eq!(created.len(), 1);
    assert_eq!(serde_json::to_value(&created[0]).unwrap(), serde_json::to_value(helper_pod(&spec)).unwrap());
    // Nothing else is written; the pod stays for the shell.
    assert_eq!(changes(&fake), [format!("create pods shop/{NAME}")]);
    assert!(exec.helpers.contains(NAME));
}

#[tokio::test(start_paused = true)]
async fn the_status_line_says_what_the_pod_waits_on() {
    let fake = Arc::new(FakeCluster::new());
    fake.pod_statuses.lock().unwrap().extend([waiting("ContainerCreating", ""), waiting("ContainerCreating", "")]);
    fake.pod_statuses.lock().unwrap().push_back(running());
    let (mut exec, mut rx) = executor(fake);
    exec.run(browse_effect());
    let (texts, _) = until_started(&mut rx).await;
    assert!(texts.contains(&format!("browse: starting {NAME}… ContainerCreating (esc cancels)")), "{texts:?}");
}

#[tokio::test(start_paused = true)]
async fn a_helper_not_running_after_a_minute_is_deleted_with_the_reason() {
    let fake = Arc::new(FakeCluster::new());
    let unschedulable = json!({"phase": "Pending", "conditions": [{"type": "PodScheduled", "status": "False",
        "reason": "Unschedulable", "message": "0/3 nodes are available: 3 node(s) had untolerated taint."}]});
    fake.pod_statuses.lock().unwrap().push_back(unschedulable);
    let (mut exec, mut rx) = executor(fake.clone());
    let began = tokio::time::Instant::now();
    exec.run(browse_effect());
    let (_, start) = until_started(&mut rx).await;
    assert!(began.elapsed() >= Duration::from_secs(60), "{:?}", began.elapsed());
    assert_eq!(
        start,
        BrowseStart::Over(Err("browse: not running after 60s: 0/3 nodes are available: 3 node(s) had untolerated \
                               taint.; helper pod deleted"
            .into()))
    );
    assert_eq!(changes(&fake), created_and_deleted());
    assert!(!exec.helpers.contains(NAME));
}

#[tokio::test(start_paused = true)]
async fn with_nothing_else_to_go_on_a_timeout_names_the_last_warning_event() {
    let mut fake = FakeCluster::new();
    let event = |reason: &str, message: &str, kind: &str| -> k8s_openapi::api::core::v1::Event {
        serde_json::from_value(json!({"metadata": {"name": reason, "namespace": "shop"},
            "involvedObject": {"uid": format!("uid-{NAME}")}, "type": kind, "reason": reason, "message": message}))
        .unwrap()
    };
    fake.events = vec![
        event("FailedMount", "MountVolume.SetUp failed for volume \"pvc-1\"", "Warning"),
        event("Scheduled", "Successfully assigned", "Normal"),
    ];
    let fake = Arc::new(fake);
    fake.pod_statuses.lock().unwrap().push_back(json!({"phase": "Pending"}));
    let (mut exec, mut rx) = executor(fake.clone());
    exec.run(browse_effect());
    let (_, start) = until_started(&mut rx).await;
    assert_eq!(
        start,
        BrowseStart::Over(Err("browse: not running after 60s: FailedMount: MountVolume.SetUp failed for volume \
                               \"pvc-1\"; helper pod deleted"
            .into()))
    );
    assert_eq!(changes(&fake), created_and_deleted());
}

#[tokio::test(start_paused = true)]
async fn an_image_pull_error_ends_the_start_at_once() {
    let fake = Arc::new(FakeCluster::new());
    fake.pod_statuses.lock().unwrap().push_back(waiting("ImagePullBackOff", "Back-off pulling image \"nope:1\""));
    let (mut exec, mut rx) = executor(fake.clone());
    let began = tokio::time::Instant::now();
    exec.run(browse_effect());
    let (_, start) = until_started(&mut rx).await;
    assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
    assert_eq!(
        start,
        BrowseStart::Over(
            Err("browse: ImagePullBackOff: Back-off pulling image \"nope:1\"; helper pod deleted".into())
        )
    );
    assert_eq!(changes(&fake), created_and_deleted());
}

#[tokio::test(start_paused = true)]
async fn a_pod_that_fails_ends_the_start_with_its_reason() {
    let fake = Arc::new(FakeCluster::new());
    let failed = json!({"phase": "Failed", "reason": "DeadlineExceeded",
        "message": "Pod was active on the node longer than the specified deadline"});
    fake.pod_statuses.lock().unwrap().push_back(failed);
    let (mut exec, mut rx) = executor(fake.clone());
    exec.run(browse_effect());
    let (_, start) = until_started(&mut rx).await;
    assert_eq!(
        start,
        BrowseStart::Over(Err("browse: DeadlineExceeded: Pod was active on the node longer than the specified \
                               deadline; helper pod deleted"
            .into()))
    );
    assert_eq!(changes(&fake), created_and_deleted());
}

#[tokio::test]
async fn a_rejected_create_is_surfaced_and_nothing_is_deleted() {
    let mut fake = FakeCluster::new();
    let refusal = "pods \"x\" is forbidden: violates PodSecurity \"restricted:latest\": runAsNonRoot != true";
    fake.create_forbidden = Some(refusal.into());
    let fake = Arc::new(fake);
    let (mut exec, mut rx) = executor(fake.clone());
    exec.run(browse_effect());
    let (_, start) = until_started(&mut rx).await;
    assert_eq!(start, BrowseStart::Over(Err(format!("browse: {refusal}"))));
    assert!(changes(&fake).is_empty(), "{:?}", changes(&fake));
    assert!(!exec.helpers.contains(NAME));
}

#[tokio::test(start_paused = true)]
async fn esc_during_the_start_deletes_the_helper() {
    let fake = Arc::new(FakeCluster::new());
    fake.pod_statuses.lock().unwrap().push_back(waiting("ContainerCreating", ""));
    let (mut exec, mut rx) = executor(fake.clone());
    exec.run(browse_effect());
    tokio::time::sleep(Duration::from_secs(3)).await;
    exec.run(Effect::CancelPvcBrowse { name: NAME.into() });
    let (_, start) = until_started(&mut rx).await;
    assert_eq!(start, BrowseStart::Over(Ok("browse cancelled: helper pod deleted".into())));
    assert_eq!(changes(&fake), created_and_deleted());
    assert!(!exec.helpers.contains(NAME));
}

#[tokio::test]
async fn leaving_the_shell_deletes_the_helper_and_says_so() {
    let fake = Arc::new(FakeCluster::new());
    let helpers = Helpers::default();
    helpers.add(NAME, "shop", fake.clone());
    let done = end(&helpers, NAME, Ok(format!("left the shell in shop/{NAME}"))).await;
    assert_eq!(done, Ok("browse: helper pod deleted".into()));
    assert_eq!(changes(&fake), [format!("delete pods shop/{NAME}")]);
    assert!(!helpers.contains(NAME));
}

#[tokio::test]
async fn a_shell_that_failed_still_deletes_the_helper() {
    let fake = Arc::new(FakeCluster::new());
    let helpers = Helpers::default();
    helpers.add(NAME, "shop", fake.clone());
    let done = end(&helpers, NAME, Err(format!("shell in shop/{NAME}: connection reset"))).await;
    assert_eq!(done, Err(format!("shell in shop/{NAME}: connection reset; helper pod deleted")));
    assert_eq!(changes(&fake), [format!("delete pods shop/{NAME}")]);
}

#[tokio::test]
async fn a_helper_that_cant_be_deleted_says_it_stops_within_the_hour() {
    let mut fake = FakeCluster::new();
    fake.failing_deletes = vec![NAME.into()];
    let fake = Arc::new(fake);
    let helpers = Helpers::default();
    helpers.add(NAME, "shop", fake.clone());
    let done = end(&helpers, NAME, Ok(String::new())).await;
    assert_eq!(
        done,
        Err(format!(
            "browse: deleting helper pod shop/{NAME}: {NAME} is protected (it stops by itself within the hour)"
        ))
    );
    // An already deleted one is fine.
    let mut fake = FakeCluster::new();
    fake.delete_not_found = vec![NAME.into()];
    helpers.add(NAME, "shop", Arc::new(fake));
    assert_eq!(end(&helpers, NAME, Ok(String::new())).await, Ok("browse: helper pod deleted".into()));
}

#[tokio::test(start_paused = true)]
async fn quitting_deletes_every_live_helper_within_two_seconds() {
    let mut hanging = FakeCluster::new();
    hanging.delete_hanging = vec!["stuck".into()];
    let (hanging, fake) = (Arc::new(hanging), Arc::new(FakeCluster::new()));
    let helpers = Helpers::default();
    helpers.add("stuck", "shop", hanging);
    helpers.add(NAME, "shop", fake.clone());
    let began = tokio::time::Instant::now();
    helpers.delete_all(QUIT_BOUND).await;
    assert!(began.elapsed() <= QUIT_BOUND + Duration::from_millis(10), "{:?}", began.elapsed());
    assert_eq!(QUIT_BOUND, Duration::from_secs(2));
    assert_eq!(changes(&fake), [format!("delete pods shop/{NAME}")]);
}

#[tokio::test(start_paused = true)]
async fn quitting_during_the_start_deletes_the_helper() {
    let fake = Arc::new(FakeCluster::new());
    fake.pod_statuses.lock().unwrap().push_back(waiting("ContainerCreating", ""));
    let (mut exec, _rx) = executor(fake.clone());
    exec.run(browse_effect());
    tokio::time::sleep(Duration::from_secs(2)).await;
    exec.helpers.delete_all(QUIT_BOUND).await;
    assert_eq!(changes(&fake), created_and_deleted());
}

#[tokio::test(start_paused = true)]
async fn a_context_switch_cancels_a_start_and_deletes_a_helper_whose_shell_was_dropped() {
    let fake = Arc::new(FakeCluster::new());
    fake.pod_statuses.lock().unwrap().push_back(waiting("ContainerCreating", ""));
    let (mut exec, mut rx) = executor(fake.clone());
    exec.connector = Arc::new(|context| {
        Box::pin(async move {
            let mut cluster = FakeCluster::new();
            cluster.info.context = context;
            Ok((Arc::new(cluster) as Arc<dyn crate::cluster::Cluster>, crate::config::Settings::default()))
        })
    });
    exec.run(browse_effect());
    tokio::time::sleep(Duration::from_secs(2)).await;
    // A second helper, running, whose shell was asked for in the same batch as the switch.
    exec.helpers.add("ready-one", "shop", fake.clone());
    let start = crate::app::StartView::default();
    let mut app = crate::app::App::connected(
        FakeCluster::info(),
        crate::config::Settings::default(),
        crate::state::Remembered::default(),
        start,
    );
    exec.run(Effect::SwitchContext("prod".into()));
    let connected = loop {
        if let e @ AppEvent::Connected(_) = rx.recv().await.unwrap() {
            break e;
        }
    };
    exec.takeovers.push(Effect::PvcShell { namespace: "shop".into(), pvc: "data-0".into(), name: "ready-one".into() });
    exec.handle(&mut app, connected);
    assert!(exec.takeovers.is_empty());
    let mut flashed = Vec::new();
    while !(exec.helpers.is_empty() && flashed.len() == 1) {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv()).await {
            Ok(Some(AppEvent::Done(res))) => flashed.push(res),
            Ok(Some(_)) => {}
            _ => panic!("helpers left: {flashed:?}"),
        }
    }
    let mut changed = changes(&fake);
    changed.sort();
    assert_eq!(
        changed,
        [format!("create pods shop/{NAME}"), format!("delete pods shop/{NAME}"), "delete pods shop/ready-one".into()]
    );
    assert_eq!(flashed, [Err("browse: the context changed; helper pod deleted".to_owned())]);
}
