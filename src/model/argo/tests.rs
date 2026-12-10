use super::*;
use serde_json::json;

fn object(value: Value) -> DynamicObject {
    serde_json::from_value(value).unwrap()
}

fn app(status: Value, spec: Value) -> DynamicObject {
    object(json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": "a", "namespace": "argocd"},
        "spec": spec, "status": status
    }))
}

const SHA: &str = "8088f4c0d970abb09e250248cc97e35623447cb5";

/// Copied from the dev cluster's `ok-guestbook`.
fn healthy() -> DynamicObject {
    app(
        json!({
            "health": {"status": "Healthy"},
            "operationState": {"finishedAt": "2026-12-10T18:15:16Z", "startedAt": "2026-12-10T18:15:13Z",
                "message": "successfully synced (all tasks run)", "phase": "Succeeded"},
            "sync": {"revision": SHA, "status": "Synced"}
        }),
        json!({"source": {"path": "guestbook", "repoURL": "https://example.com/r.git", "targetRevision": "HEAD"},
               "syncPolicy": {"automated": {}, "syncOptions": ["CreateNamespace=true"]}}),
    )
}

#[test]
fn a_healthy_synced_app() {
    let s = app_summary(&healthy());
    assert_eq!((s.sync.as_str(), s.health.as_str(), s.revision.as_str()), ("Synced", "Healthy", "8088f4c"));
    assert_eq!(s.auto_sync, "on");
    assert_eq!(s.last_op, Some(("Succeeded".into(), 1_796_926_516)));
    assert_eq!((s.message.as_str(), s.operation_running, s.health_kind), ("", false, Health::Ok));
}

#[test]
fn a_failed_sync_is_an_error_with_its_message() {
    // The dev cluster's `sync-failed`: OutOfSync, Missing, SyncError condition.
    let a = app(
        json!({
            "conditions": [{"type": "SyncError", "message": "Failed sync attempt: invalid (retried 5 times)."}],
            "health": {"status": "Missing"},
            "operationState": {"finishedAt": "2026-12-10T18:20:26Z", "startedAt": "2026-12-10T18:15:13Z",
                "message": "one or more objects failed to apply", "phase": "Failed"},
            "sync": {"revision": SHA, "status": "OutOfSync"}
        }),
        json!({"source": {}, "syncPolicy": {"automated": {}}}),
    );
    let s = app_summary(&a);
    assert_eq!(s.health_kind, Health::Error);
    assert_eq!(s.message, "Failed sync attempt: invalid (retried 5 times).", "the condition comes first");
    assert_eq!(s.last_op.map(|o| o.0), Some("Failed".into()));
}

#[test]
fn a_failed_operation_without_a_condition_gives_its_message() {
    let a = app(
        json!({"health": {"status": "Healthy"}, "sync": {"status": "Synced"},
               "operationState": {"phase": "Error", "message": "boom\nsecond line", "startedAt": "2026-12-10T18:15:13Z"}}),
        json!({}),
    );
    let s = app_summary(&a);
    assert_eq!((s.message.as_str(), s.health_kind), ("boom second line", Health::Error));
    assert_eq!(s.last_op, Some(("Error".into(), 1_796_926_513)), "started, when it never finished");
}

#[test]
fn synced_and_healthy_with_the_latest_operation_failed_is_an_error() {
    let mut a = healthy();
    a.data["status"]["operationState"]["phase"] = json!("Failed");
    let s = app_summary(&a);
    assert_eq!((s.sync.as_str(), s.health.as_str()), ("Synced", "Healthy"));
    assert_eq!(s.health_kind, Health::Error);
}

#[test]
fn a_comparison_error_is_an_error() {
    // The dev cluster's `comparison-error`: Unknown sync, Healthy, no operation.
    let a = app(
        json!({"conditions": [{"type": "ComparisonError", "message": "app path does not exist"}],
               "health": {"status": "Healthy"}, "sync": {"status": "Unknown"}}),
        json!({}),
    );
    let s = app_summary(&a);
    assert_eq!((s.health_kind, s.message.as_str(), s.last_op), (Health::Error, "app path does not exist", None));
    assert_eq!(s.auto_sync, "off");
}

#[test]
fn row_health_by_status() {
    let with = |sync: &str, health: &str| {
        app_summary(&app(json!({"sync": {"status": sync}, "health": {"status": health}}), json!({}))).health_kind
    };
    assert_eq!(with("Synced", "Degraded"), Health::Error);
    assert_eq!(with("OutOfSync", "Healthy"), Health::Warn);
    assert_eq!(with("Synced", "Progressing"), Health::Warn);
    assert_eq!(with("Synced", "Missing"), Health::Warn);
    assert_eq!(with("Synced", "Suspended"), Health::Done);
    assert_eq!(with("Synced", "Healthy"), Health::Ok);
}

#[test]
fn a_new_app_has_unknown_status() {
    let s = app_summary(&object(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
        "metadata": {"name": "n"}})));
    assert_eq!((s.sync.as_str(), s.health.as_str(), s.revision.as_str()), ("Unknown", "Unknown", ""));
    assert_eq!(s.health_kind, Health::Ok);
}

#[test]
fn multi_source_shows_the_first_revision_and_a_count() {
    let a = app(
        json!({"sync": {"status": "Synced", "revisions": ["75e500a1111111111111111111111111111111aa", "main", "v1"]}}),
        json!({"sources": [{}, {}, {}]}),
    );
    assert_eq!(app_summary(&a).revision, "75e500a +2");
    let two = app(
        json!({"sync": {"status": "Synced", "revisions": ["75e500a1111111111111111111111111111111aa", "v1"]}}),
        json!({"sources": [{}, {}]}),
    );
    assert_eq!(app_summary(&two).revision, "75e500a +1");
}

#[test]
fn a_branch_or_tag_revision_is_not_shortened() {
    let a = app(json!({"sync": {"status": "Synced", "revision": "release-1.2.3"}}), json!({}));
    assert_eq!(app_summary(&a).revision, "release-1.2.3");
}

#[test]
fn auto_sync_names_what_it_does() {
    let with = |auto: Value| {
        let spec = if auto.is_null() { json!({}) } else { json!({"syncPolicy": {"automated": auto}}) };
        app_summary(&app(json!({}), spec)).auto_sync
    };
    assert_eq!(with(Value::Null), "off");
    assert_eq!(with(json!({})), "on");
    assert_eq!(with(json!({"prune": true})), "on+prune");
    assert_eq!(with(json!({"prune": true, "selfHeal": true})), "on+prune+heal");
    assert_eq!(with(json!({"prune": false, "selfHeal": true})), "on+heal");
}

#[test]
fn a_running_or_queued_operation_is_running() {
    let mut a = healthy();
    a.data["status"]["operationState"]["phase"] = json!("Running");
    assert!(app_summary(&a).operation_running);
    let mut b = healthy();
    b.data["operation"] = json!({"sync": {}});
    assert!(app_summary(&b).operation_running);
    assert!(!app_summary(&healthy()).operation_running);
}

fn rollout(spec: Value, status: Value) -> DynamicObject {
    object(json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "r", "namespace": "rollouts"}, "spec": spec, "status": status
    }))
}

#[test]
fn a_paused_canary() {
    // The dev cluster's `canary-paused`.
    let r = rollout(
        json!({"replicas": 2, "strategy": {"canary": {"steps": [{"setWeight": 50}, {"pause": {}}]}}}),
        json!({"availableReplicas": 2, "currentStepIndex": 1, "message": "CanaryPauseStep", "phase": "Paused",
               "replicas": 2, "updatedReplicas": 1}),
    );
    let s = rollout_summary(&r);
    assert_eq!((s.desired, s.current, s.up_to_date, s.available), (2, 2, 1, 2));
    assert_eq!((s.strategy, s.step, s.weight), ("Canary", Some((1, 2)), Some(50)));
    assert_eq!((s.phase.as_str(), s.message.as_str(), s.health_kind), ("Paused", "CanaryPauseStep", Health::Warn));
}

#[test]
fn an_aborted_canary_is_an_error() {
    // The dev cluster's `canary-aborted`.
    let r = rollout(
        json!({"replicas": 2, "strategy": {"canary": {"steps": [
            {"setWeight": 50}, {"analysis": {}}, {"setWeight": 100}]}}}),
        json!({"abort": true, "availableReplicas": 2, "currentStepIndex": 0, "phase": "Degraded", "replicas": 2,
               "message": "RolloutAborted: metric failed"}),
    );
    let s = rollout_summary(&r);
    assert_eq!((s.step, s.weight, s.health_kind), (Some((0, 3)), Some(0), Health::Error));
    let mut aborted_only = r.clone();
    aborted_only.data["status"]["phase"] = json!("Paused");
    assert_eq!(rollout_summary(&aborted_only).health_kind, Health::Error, "abort alone");
}

#[test]
fn a_finished_canary_is_at_full_weight_and_a_reported_weight_wins() {
    let spec = json!({"strategy": {"canary": {"steps": [{"setWeight": 20}, {"pause": {}}]}}});
    let done = rollout(spec.clone(), json!({"currentStepIndex": 2, "phase": "Healthy"}));
    let s = rollout_summary(&done);
    assert_eq!((s.weight, s.health_kind, s.desired), (Some(100), Health::Ok, 1));
    let mid =
        rollout(spec, json!({"currentStepIndex": 1, "status": "x", "canary": {"weights": {"canary": {"weight": 20}}}}));
    assert_eq!(rollout_summary(&mid).weight, Some(20));
}

#[test]
fn blue_green_has_no_step_or_weight() {
    let r = rollout(json!({"strategy": {"blueGreen": {}}}), json!({"phase": "Progressing"}));
    let s = rollout_summary(&r);
    assert_eq!((s.strategy, s.step, s.weight, s.health_kind), ("BlueGreen", None, None, Health::Warn));
}

#[test]
fn an_error_condition_without_a_message_gives_the_failed_operations() {
    let a = app(
        json!({"conditions": [{"type": "SyncError"}], "health": {"status": "Healthy"}, "sync": {"status": "Synced"},
               "operationState": {"phase": "Failed", "message": "one or more objects failed to apply",
                                  "finishedAt": "2026-12-10T18:20:26Z"}}),
        json!({}),
    );
    let s = app_summary(&a);
    assert_eq!((s.message.as_str(), s.health_kind), ("one or more objects failed to apply", Health::Error));
}
