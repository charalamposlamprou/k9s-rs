use serde_json::{Value, json};

use super::*;
use crate::model::columns::ColKind;

const NOW: i64 = 1_800_000_000;
const DEPLOY: &str = "deployment.kubernetes.io/revision";
const ROLLOUT: &str = "rollout.argoproj.io/revision";

fn ts(offset: i64) -> String {
    k8s_openapi::jiff::Timestamp::from_second(NOW + offset).unwrap().to_string()
}

fn obj(v: Value) -> DynamicObject {
    serde_json::from_value(v).unwrap()
}

fn owner(kind: &str, api_version: &str, name: &str, uid: &str) -> Value {
    json!([{"apiVersion": api_version, "blockOwnerDeletion": true, "controller": true,
        "kind": kind, "name": name, "uid": uid}])
}

fn containers(images: &[&str]) -> Value {
    images.iter().enumerate().map(|(i, image)| json!({"name": format!("c{i}"), "image": image})).collect()
}

/// A ReplicaSet as the cluster has it: `annotations` (its revision), its
/// owner, its pod template's images (plus an init container), and `status`.
fn rs(name: &str, annotations: Value, owners: Value, at: i64, images: &[&str], status: Value) -> DynamicObject {
    let hash = name.rsplit('-').next().unwrap();
    obj(json!({"apiVersion": "apps/v1", "kind": "ReplicaSet",
        "metadata": {"name": name, "namespace": "shop", "uid": format!("uid-{name}"), "creationTimestamp": ts(at),
            "annotations": annotations,
            "labels": {"app": "web", "pod-template-hash": hash, "rollouts-pod-template-hash": hash},
            "ownerReferences": owners},
        "spec": {"replicas": status["replicas"].as_i64().unwrap_or(0), "template": {
            "metadata": {"labels": {"app": "web"}},
            "spec": {"initContainers": [{"name": "migrate", "image": "migrate:1"}], "containers": containers(images)}}},
        "status": status}))
}

fn deployment(revision: &str) -> DynamicObject {
    obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
        "metadata": {"name": "web", "namespace": "shop", "uid": "d-1", "annotations": {DEPLOY: revision}},
        "spec": {"replicas": 3}, "status": {}}))
}

fn deploy_rs(name: &str, revision: &str, at: i64, images: &[&str], status: Value) -> DynamicObject {
    rs(name, json!({DEPLOY: revision}), owner("Deployment", "apps/v1", "web", "d-1"), at, images, status)
}

fn deployment_sets() -> Vec<DynamicObject> {
    vec![
        deploy_rs("web-5d4f8b7c9", "1", -9000, &["nginx:1.27.1"], json!({"observedGeneration": 3, "replicas": 0})),
        deploy_rs("web-6b7c8d9f1", "3", -720, &["nginx:1.27.3"], json!({"replicas": 3, "readyReplicas": 2})),
        deploy_rs("web-7c8d9e0f2", "2", -7200, &["nginx:1.27.2", "envoy:1.30"], json!({})),
        // Another Deployment's, with the same labels: not this one's.
        rs(
            "web-8d9e0f1a3",
            json!({DEPLOY: "9"}),
            owner("Deployment", "apps/v1", "web", "d-2"),
            -60,
            &["evil:1"],
            json!({}),
        ),
        // Owned, but without a revision (made by hand, or by an old controller): skipped.
        rs("web-9e0f1a2b4", json!({}), owner("Deployment", "apps/v1", "web", "d-1"), -60, &["odd:1"], json!({})),
    ]
}

fn numbers(revisions: &[Revision]) -> Vec<i64> {
    revisions.iter().map(|r| r.revision).collect()
}

fn states(revisions: &[Revision]) -> Vec<(i64, &str, bool)> {
    revisions.iter().map(|r| (r.revision, r.state, r.current)).collect()
}

fn cells(row: &RowRef) -> Vec<&str> {
    row.cells.iter().map(String::as_str).collect()
}

#[test]
fn the_four_workload_kinds_and_what_holds_their_revisions() {
    assert_eq!(WorkloadKind::of("argoproj.io", "rollouts"), Some(WorkloadKind::Rollout));
    assert_eq!(WorkloadKind::of("apps", "deployments"), Some(WorkloadKind::Deployment));
    assert_eq!(WorkloadKind::of("apps", "statefulsets"), Some(WorkloadKind::StatefulSet));
    assert_eq!(WorkloadKind::of("apps", "daemonsets"), Some(WorkloadKind::DaemonSet));
    assert_eq!(WorkloadKind::of("apps", "replicasets"), None);
    assert_eq!(WorkloadKind::of("", "deployments"), None);
    assert_eq!(WorkloadKind::of("example.com", "rollouts"), None);
    assert_eq!(WorkloadKind::Rollout.owned_plural(), "replicasets");
    assert_eq!(WorkloadKind::Deployment.owned_plural(), "replicasets");
    assert_eq!(WorkloadKind::StatefulSet.owned_plural(), "controllerrevisions");
    assert_eq!(WorkloadKind::DaemonSet.owned_plural(), "controllerrevisions");
}

#[test]
fn a_deployments_revisions_are_its_own_annotated_replicasets_newest_first() {
    let revs = workload_revisions(WorkloadKind::Deployment, &deployment("3"), &deployment_sets());
    assert_eq!(numbers(&revs), [3, 2, 1], "another owner's and the unannotated one are left out");
    assert_eq!(states(&revs), [(3, "current", true), (2, "old", false), (1, "old", false)]);
    assert_eq!(revs[0].created, Some(NOW - 720));
    assert_eq!(revs[1].images, ["nginx:1.27.2", "envoy:1.30"], "containers only, not init containers");
    assert_eq!(revs[0].pods, Some((2, 3)));
    assert_eq!(revs[1].pods, Some((0, 0)), "a status without counts");
    assert_eq!(revs[2].pods, Some((0, 0)));
}

#[test]
fn replicaset_roles_name_each_set_with_its_history_state() {
    let roles = replicaset_roles(WorkloadKind::Deployment, &deployment("3"), &deployment_sets());
    assert_eq!(
        roles,
        [("web-6b7c8d9f1".to_owned(), "current"), ("web-7c8d9e0f2".into(), "old"), ("web-5d4f8b7c9".into(), "old")]
    );
}

#[test]
fn a_deployment_without_a_revision_has_its_highest_as_current() {
    let mut d = deployment("3");
    d.metadata.annotations = None;
    let revs = workload_revisions(WorkloadKind::Deployment, &d, &deployment_sets());
    assert_eq!(states(&revs), [(3, "current", true), (2, "old", false), (1, "old", false)]);
}

#[test]
fn a_rolled_back_deployment_is_ordered_by_revision_and_keeps_each_creation_time() {
    // `kubectl rollout undo` to revision 1: its ReplicaSet becomes revision 4, and stays as old as it was.
    let sets = vec![
        deploy_rs("web-5d4f8b7c9", "4", -9000, &["nginx:1.27.1"], json!({"replicas": 3, "readyReplicas": 3})),
        deploy_rs("web-7c8d9e0f2", "2", -7200, &["nginx:1.27.2"], json!({"replicas": 0})),
        deploy_rs("web-6b7c8d9f1", "3", -720, &["nginx:1.27.3"], json!({"replicas": 0})),
    ];
    let revs = workload_revisions(WorkloadKind::Deployment, &deployment("4"), &sets);
    assert_eq!(states(&revs), [(4, "current", true), (3, "old", false), (2, "old", false)]);
    assert_eq!(revs[0].created, Some(NOW - 9000), "older than the row below it: that's the truth");
    assert_eq!(
        last_change_line(&revs, NOW).as_deref(),
        Some("last change: revision 4 (nginx:1.27.1), rolled back; before: revision 3 (nginx:1.27.3)")
    );
}

fn rollout(name: &str, uid: &str, strategy: Value, status: Value) -> DynamicObject {
    obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": name, "namespace": "rollouts", "uid": uid, "annotations": {ROLLOUT: "2"}},
        "spec": {"replicas": 2, "selector": {"matchLabels": {"app": name}}, "strategy": strategy},
        "status": status}))
}

fn rollout_rs(name: &str, uid: &str, revision: &str, at: i64, image: &str, status: Value) -> DynamicObject {
    let owners = owner("Rollout", "argoproj.io/v1alpha1", name.rsplit_once('-').unwrap().0, uid);
    rs(name, json!({ROLLOUT: revision, "rollout.argoproj.io/desired-replicas": "2"}), owners, at, &[image], status)
}

/// The dev cluster's `canary-paused`: at its pause step, half on the new version.
#[test]
fn a_rollout_mid_canary_has_its_stable_and_its_canary() {
    let ro = rollout(
        "canary-paused",
        "aea3ad26",
        json!({"canary": {"steps": [{"setWeight": 50}, {"pause": {}}]}}),
        json!({"HPAReplicas": 2, "availableReplicas": 2, "blueGreen": {}, "canary": {}, "controllerPause": true,
            "currentPodHash": "86d6ff55b9", "currentStepHash": "757f5f97b", "currentStepIndex": 1,
            "message": "CanaryPauseStep", "phase": "Paused", "readyReplicas": 2, "replicas": 2,
            "selector": "app=canary-paused", "stableRS": "78c8b78cf7", "updatedReplicas": 1}),
    );
    let ok = json!({"availableReplicas": 1, "fullyLabeledReplicas": 1, "readyReplicas": 1, "replicas": 1});
    let sets = vec![
        rollout_rs("canary-paused-78c8b78cf7", "aea3ad26", "1", -600, "nginx:1.27-alpine", ok.clone()),
        rollout_rs("canary-paused-86d6ff55b9", "aea3ad26", "2", -592, "nginx:1.27.2-alpine", ok),
        rollout_rs("canary-paused-0a1b2c3d4e", "aea3ad26", "0", -9000, "nginx:1.26", json!({"replicas": 0})),
    ];
    let revs = workload_revisions(WorkloadKind::Rollout, &ro, &sets);
    assert_eq!(states(&revs), [(2, "canary", false), (1, "stable", true), (0, "old", false)]);
    assert_eq!(revs[0].images, ["nginx:1.27.2-alpine"]);
    assert_eq!(revs[0].pods, Some((1, 1)));
}

/// The dev cluster's `canary-aborted`: its analysis failed, so the update was aborted.
#[test]
fn an_aborted_rollouts_canary_is_aborted() {
    let ro = rollout(
        "canary-aborted",
        "afc174f7",
        json!({"canary": {"steps": [{"setWeight": 50}, {"analysis": {}}, {"setWeight": 100}]}}),
        json!({"HPAReplicas": 2, "abort": true, "abortedAt": ts(-600), "availableReplicas": 2, "blueGreen": {},
            "currentPodHash": "c7496c9dd", "currentStepIndex": 0, "phase": "Degraded", "readyReplicas": 2,
            "replicas": 2, "selector": "app=canary-aborted", "stableRS": "564c84b75b"}),
    );
    let sets = vec![
        rollout_rs(
            "canary-aborted-564c84b75b",
            "afc174f7",
            "1",
            -615,
            "nginx:1.27-alpine",
            json!({"availableReplicas": 2, "fullyLabeledReplicas": 2, "observedGeneration": 4,
                "readyReplicas": 2, "replicas": 2}),
        ),
        rollout_rs(
            "canary-aborted-c7496c9dd",
            "afc174f7",
            "2",
            -614,
            "nginx:1.27.2-alpine",
            json!({"observedGeneration": 3, "replicas": 0}),
        ),
        // Its AnalysisRun, owned by it and with its revision: not a revision of its own.
        obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "AnalysisRun",
            "metadata": {"name": "canary-aborted-c7496c9dd-2-1", "namespace": "rollouts",
                "annotations": {ROLLOUT: "2"},
                "ownerReferences": owner("Rollout", "argoproj.io/v1alpha1", "canary-aborted", "afc174f7")},
            "spec": {}, "status": {"phase": "Failed"}})),
    ];
    let revs = workload_revisions(WorkloadKind::Rollout, &ro, &sets);
    assert_eq!(states(&revs), [(2, "aborted", false), (1, "stable", true)]);
    assert_eq!(revs[0].pods, Some((0, 0)));
}

fn blue_green(status: Value) -> DynamicObject {
    rollout("bg", "bg-1", json!({"blueGreen": {"activeService": "bg", "previewService": "bg-preview"}}), status)
}

fn blue_green_sets() -> Vec<DynamicObject> {
    let up = json!({"replicas": 2, "readyReplicas": 2});
    vec![
        rollout_rs("bg-7f8e9d0c1b", "bg-1", "1", -9000, "web:1", up.clone()),
        rollout_rs("bg-8a9b0c1d2e", "bg-1", "2", -3600, "web:2", up.clone()),
        rollout_rs("bg-9b0c1d2e3f", "bg-1", "3", -60, "web:3", up),
    ]
}

#[test]
fn a_blue_green_rollout_has_its_active_and_its_preview() {
    // Revision 1 was just replaced: still up within scaleDownDelaySeconds, but old.
    let ro = blue_green(json!({"blueGreen": {"activeSelector": "8a9b0c1d2e", "previewSelector": "9b0c1d2e3f"},
        "currentPodHash": "9b0c1d2e3f", "stableRS": "8a9b0c1d2e", "phase": "Paused"}));
    let revs = workload_revisions(WorkloadKind::Rollout, &ro, &blue_green_sets());
    assert_eq!(states(&revs), [(3, "preview", false), (2, "active", true), (1, "old", false)]);
    assert_eq!(revs[2].pods, Some((2, 2)), "PODS shows what an old one still runs");
}

#[test]
fn an_aborted_blue_green_rollouts_preview_is_aborted() {
    let ro = blue_green(json!({"abort": true, "blueGreen": {"activeSelector": "8a9b0c1d2e"},
        "currentPodHash": "9b0c1d2e3f", "stableRS": "8a9b0c1d2e", "phase": "Degraded"}));
    let revs = workload_revisions(WorkloadKind::Rollout, &ro, &blue_green_sets());
    assert_eq!(states(&revs), [(3, "aborted", false), (2, "active", true), (1, "old", false)]);
}

#[test]
fn a_promoted_blue_green_rollout_has_only_its_active() {
    let ro = blue_green(json!({"blueGreen": {"activeSelector": "9b0c1d2e3f", "previewSelector": "9b0c1d2e3f"},
        "currentPodHash": "9b0c1d2e3f", "stableRS": "9b0c1d2e3f", "phase": "Healthy"}));
    let revs = workload_revisions(WorkloadKind::Rollout, &ro, &blue_green_sets());
    assert_eq!(states(&revs), [(3, "active", true), (2, "old", false), (1, "old", false)]);
}

/// A ControllerRevision as the cluster has it: `data` is the pod template patch.
fn cr(name: &str, owner_kind: &str, owner_uid: &str, revision: i64, at: i64, data: Option<Value>) -> DynamicObject {
    let mut v = json!({"apiVersion": "apps/v1", "kind": "ControllerRevision",
        "metadata": {"name": name, "namespace": "kube-system", "uid": format!("uid-{name}"),
            "creationTimestamp": ts(at), "labels": {"controller-revision-hash": name.rsplit('-').next().unwrap()},
            "ownerReferences": owner(owner_kind, "apps/v1", "x", owner_uid)},
        "revision": revision});
    if let Some(data) = data {
        v["data"] = data;
    }
    obj(v)
}

fn template(images: &[&str]) -> Value {
    json!({"spec": {"template": {"$patch": "replace", "metadata": {"labels": {"app": "x"}},
        "spec": {"initContainers": [{"name": "init", "image": "busybox"}], "containers": containers(images)}}}})
}

#[test]
fn a_rolling_statefulset_has_both_its_current_and_its_update_revision_current() {
    let sts = obj(json!({"apiVersion": "apps/v1", "kind": "StatefulSet",
        "metadata": {"name": "db", "namespace": "kube-system", "uid": "s-1"},
        "spec": {"replicas": 3},
        "status": {"currentRevision": "db-6c7d8e9f0a", "updateRevision": "db-7d8e9f0a1b", "replicas": 3}}));
    let crs = vec![
        cr("db-5b6c7d8e9f", "StatefulSet", "s-1", 1, -9000, None),
        cr("db-7d8e9f0a1b", "StatefulSet", "s-1", 3, -60, Some(json!({"spec": {"template": "garbage"}}))),
        cr("db-6c7d8e9f0a", "StatefulSet", "s-1", 2, -3600, Some(template(&["postgres:16.4", "exporter:0.15"]))),
        cr("db-8e9f0a1b2c", "StatefulSet", "s-2", 7, -60, Some(template(&["evil:1"]))),
        cr("db-9f0a1b2c3d", "StatefulSet", "s-1", 4, -30, Some(json!("not json"))),
    ];
    let revs = workload_revisions(WorkloadKind::StatefulSet, &sts, &crs);
    assert_eq!(numbers(&revs), [4, 3, 2, 1], "another owner's is left out");
    assert_eq!(states(&revs), [(4, "old", false), (3, "current", true), (2, "current", true), (1, "old", false)]);
    assert_eq!(revs[2].images, ["postgres:16.4", "exporter:0.15"]);
    assert!(revs[0].images.is_empty() && revs[1].images.is_empty() && revs[3].images.is_empty());
    assert_eq!(revs[0].pods, None, "no pods of their own");
    let rows = revision_rows(WorkloadKind::StatefulSet, &revs);
    let image_cells: Vec<&str> = rows.iter().map(|r| r.cells[2].as_str()).collect();
    assert_eq!(image_cells, ["-", "-", "postgres:16.4 +1", "-"], "data without a pod template shows -");
    let mut bare = sts.clone();
    bare.data["status"] = json!({});
    let revs = workload_revisions(WorkloadKind::StatefulSet, &bare, &crs);
    assert_eq!(states(&revs)[..2], [(4, "current", true), (3, "old", false)], "no revisions in its status: the newest");
}

/// The dev cluster's `kindnet` after an image change.
#[test]
fn a_daemonsets_highest_revision_is_current() {
    let ds = obj(json!({"apiVersion": "apps/v1", "kind": "DaemonSet",
        "metadata": {"name": "kindnet", "namespace": "kube-system", "uid": "d0dc2757"},
        "spec": {}, "status": {"desiredNumberScheduled": 1}}));
    let crs = vec![
        cr("kindnet-59795b597b", "DaemonSet", "d0dc2757", 1, -18000, Some(template(&["kindnetd:v20250512"]))),
        cr("kindnet-6a8a6c6a8c", "DaemonSet", "d0dc2757", 2, -120, Some(template(&["kindnetd:v20250601"]))),
    ];
    let revs = workload_revisions(WorkloadKind::DaemonSet, &ds, &crs);
    assert_eq!(states(&revs), [(2, "current", true), (1, "old", false)]);
    assert_eq!(revs[0].images, ["kindnetd:v20250601"]);
}

#[test]
fn rows_and_columns_per_kind() {
    let names = |c: ColumnSet| c.columns.iter().map(|c| (c.name.clone(), c.kind)).collect::<Vec<_>>();
    let n = |s: &str, k| (s.to_owned(), k);
    let with_pods = [
        n("REVISION", ColKind::Number),
        n("CREATED", ColKind::Age),
        n("IMAGES", ColKind::Text),
        n("PODS", ColKind::Text),
        n("STATE", ColKind::Text),
    ];
    assert_eq!(names(revision_columns(WorkloadKind::Rollout)), with_pods);
    assert_eq!(names(revision_columns(WorkloadKind::Deployment)), with_pods);
    let without = [
        n("REVISION", ColKind::Number),
        n("CREATED", ColKind::Age),
        n("IMAGES", ColKind::Text),
        n("STATE", ColKind::Text),
    ];
    assert_eq!(names(revision_columns(WorkloadKind::StatefulSet)), without);
    assert_eq!(names(revision_columns(WorkloadKind::DaemonSet)), without);

    let revs = workload_revisions(WorkloadKind::Deployment, &deployment("3"), &deployment_sets());
    let rows = revision_rows(WorkloadKind::Deployment, &revs);
    let (t3, t2, t1) = ((NOW - 720).to_string(), (NOW - 7200).to_string(), (NOW - 9000).to_string());
    assert_eq!(cells(&rows[0]), ["3", t3.as_str(), "nginx:1.27.3", "2/3", "current"]);
    assert_eq!(cells(&rows[1]), ["2", t2.as_str(), "nginx:1.27.2 +1", "0/0", "old"]);
    assert_eq!(cells(&rows[2]), ["1", t1.as_str(), "nginx:1.27.1", "0/0", "old"]);
    assert_eq!(rows.iter().map(|r| r.current).collect::<Vec<_>>(), [true, false, false], "● on the current one");
    assert_eq!((rows[0].key.as_str(), rows[0].name.as_str(), rows[0].created), ("3", "3", Some(NOW - 720)));
    assert_eq!(&*rows[1].images, ["nginx:1.27.2", "envoy:1.30"], "every image, for c");

    let sts = [Revision { revision: 2, created: None, images: vec![], pods: None, state: "current", current: true }];
    assert_eq!(cells(&revision_rows(WorkloadKind::StatefulSet, &sts)[0]), ["2", "", "-", "current"]);
}

fn rev(revision: i64, ago: Option<i64>, images: &[&str]) -> Revision {
    Revision {
        revision,
        created: ago.map(|a| NOW - a),
        images: images.iter().map(|s| s.to_string()).collect(),
        pods: None,
        state: "old",
        current: false,
    }
}

#[test]
fn the_last_change_names_the_newest_revision_and_the_one_before() {
    let two = [rev(5, Some(720), &["nginx:1.27.3"]), rev(4, Some(7200), &["nginx:1.27.2"])];
    assert_eq!(
        last_change_line(&two, NOW).as_deref(),
        Some("last change: revision 5 (nginx:1.27.3), 12m ago; before: revision 4 (nginx:1.27.2)")
    );
    assert_eq!(
        last_change_line(&two[..1], NOW).as_deref(),
        Some("last change: revision 5 (nginx:1.27.3), 12m ago"),
        "one revision: nothing before it"
    );
    assert_eq!(last_change_line(&[], NOW), None);
    let more = [rev(5, None, &["nginx:1.27.3", "envoy:1.30"]), rev(4, Some(7200), &[])];
    assert_eq!(
        last_change_line(&more, NOW).as_deref(),
        Some("last change: revision 5 (nginx:1.27.3 +1); before: revision 4"),
        "no creation time: no age; no images: none named"
    );
}
