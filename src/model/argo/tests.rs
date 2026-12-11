use super::*;
use crate::model::registry::Registry;
use crate::model::row::RowRef;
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
fn the_revision_column_shortens_only_a_full_commit() {
    let mut a = healthy();
    for (rev, shown) in [(SHA, "8088f4c"), ("20260101", "20260101"), ("deadbeef01", "deadbeef01"), ("v2", "v2")] {
        a.data["status"]["sync"]["revision"] = json!(rev);
        assert_eq!(app_summary(&a).revision, shown);
    }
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

/// The builtin kinds plus Argo CD's Application.
fn registry() -> Registry {
    let mut kinds = Registry::builtin().kinds().to_vec();
    kinds.push(crate::model::registry::ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: "Application".into(),
        plural: "applications".into(),
        singular: "application".into(),
        short_names: Vec::new(),
        namespaced: true,
        verbs: vec!["get".into(), "list".into(), "watch".into()],
    });
    Registry::new(kinds)
}

fn with_resources(resources: Value) -> DynamicObject {
    app(json!({"resources": resources, "sync": {"status": "OutOfSync"}}), json!({}))
}

/// Row by row: (kind cell, namespace, name, sync, health, message).
fn cells(rows: &[RowRef]) -> Vec<(String, String, String, String, String, String)> {
    rows.iter()
        .map(|r| {
            let c = |i: usize| r.cells[i].clone();
            (c(0), r.namespace.clone(), r.name.clone(), c(1), c(2), c(3))
        })
        .collect()
}

#[test]
fn managed_rows_list_problems_first_then_by_kind_and_name() {
    // The dev cluster's `sync-failed` and `degraded` resources, verbatim, in one app.
    let a = with_resources(json!([
        {"health":{"status":"Healthy"},"kind":"Service","name":"sync-failed-helm-guestbook","namespace":"sync-failed","status":"Synced","version":"v1"},
        {"group":"apps","health":{"status":"Missing"},"kind":"Deployment","name":"sync-failed-helm-guestbook","namespace":"sync-failed","status":"OutOfSync","version":"v1"},
        {"health":{"status":"Healthy"},"kind":"Service","name":"kustomize-guestbook-ui","namespace":"degraded","status":"Synced","version":"v1"},
        {"group":"apps","health":{"message":"Deployment \"kustomize-guestbook-ui\" exceeded its progress deadline","status":"Degraded"},"kind":"Deployment","name":"kustomize-guestbook-ui","namespace":"degraded","status":"Synced","version":"v1"},
        {"group":"apps","health":{"status":"Healthy"},"kind":"Deployment","name":"guestbook-ui","namespace":"out-of-sync","status":"OutOfSync","version":"v1"},
        {"kind":"ConfigMap","name":"settings","namespace":"degraded","status":"Synced","version":"v1"}
    ]));
    let rows = managed_rows(&a, &registry());
    let s = |x: &str| x.to_owned();
    assert_eq!(
        cells(&rows),
        [
            (s("Deployment"), s("out-of-sync"), s("guestbook-ui"), s("OutOfSync"), s("Healthy"), s("")),
            (
                s("Deployment"),
                s("degraded"),
                s("kustomize-guestbook-ui"),
                s("Synced"),
                s("Degraded"),
                s("Deployment \"kustomize-guestbook-ui\" exceeded its progress deadline")
            ),
            (s("Deployment"), s("sync-failed"), s("sync-failed-helm-guestbook"), s("OutOfSync"), s("Missing"), s("")),
            (s("ConfigMap"), s("degraded"), s("settings"), s("Synced"), s("-"), s("")),
            (s("Service"), s("degraded"), s("kustomize-guestbook-ui"), s("Synced"), s("Healthy"), s("")),
            (s("Service"), s("sync-failed"), s("sync-failed-helm-guestbook"), s("Synced"), s("Healthy"), s("")),
        ]
    );
    let health: Vec<Health> = rows.iter().map(|r| r.health).collect();
    assert_eq!(health, [Health::Warn, Health::Error, Health::Warn, Health::Ok, Health::Ok, Health::Ok]);
}

#[test]
fn managed_rows_carry_their_key_and_resolved_kind() {
    // The dev cluster's `root-apps`: its resources are Applications, which have no health.
    let a = with_resources(json!([
        {"group":"argoproj.io","kind":"Application","name":"example.guestbook","namespace":"argocd","status":"Synced","version":"v1alpha1"},
        {"group":"example.com","kind":"Widget","name":"w","namespace":"argocd","status":"OutOfSync","version":"v1"},
        {"group":"rbac.authorization.k8s.io","kind":"ClusterRole","name":"reader","status":"Synced","version":"v1"}
    ]));
    let rows = managed_rows(&a, &registry());
    let keys: Vec<&str> = rows.iter().map(|r| r.key.as_str()).collect();
    assert_eq!(
        keys,
        [
            "example.com/Widget/argocd/w",
            "argoproj.io/Application/argocd/example.guestbook",
            "rbac.authorization.k8s.io/ClusterRole//reader"
        ]
    );
    let kinds: Vec<Option<&str>> = rows.iter().map(|r| r.kind.as_deref().map(|k| k.plural.as_str())).collect();
    assert_eq!(kinds, [None, Some("applications"), None], "Widget and ClusterRole aren't served");
    assert_eq!(rows[1].cells[2], "-", "no health");
    assert_eq!(rows[2].namespace, "", "cluster-scoped");
    assert!(managed_rows(&app(json!({}), json!({})), &registry()).is_empty(), "no status yet");
}

#[test]
fn a_missing_resource_is_missing() {
    let a = with_resources(json!([
        {"group":"apps","health":{"status":"Missing"},"kind":"Deployment","name":"d","namespace":"n","status":"OutOfSync","version":"v1"},
        {"group":"apps","health":{"status":"Healthy"},"kind":"Deployment","name":"e","namespace":"n","status":"Synced","version":"v1"}
    ]));
    let rows = managed_rows(&a, &registry());
    assert_eq!(rows.iter().map(|r| is_missing(r)).collect::<Vec<_>>(), [true, false]);
}

#[test]
fn rank_puts_problems_first_then_kind_and_name() {
    let row = |kind: &str, name: &str, sync: &str, health: &str, h: Health| Row {
        name: name.into(),
        cells: vec![kind.into(), sync.into(), health.into(), String::new()].into(),
        health: h,
        ..Row::default()
    };
    let mut rows = vec![
        row("Service", "a", "Synced", "Healthy", Health::Ok),
        row("Application", "z", "Synced", "Degraded", Health::Error),
        row("Application", "b", "Synced", "Healthy", Health::Ok),
        row("Application", "c", "Synced", "Healthy", Health::Error),
    ];
    rank(&mut rows);
    let names: Vec<&str> = rows.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["c", "z", "b", "a"], "an Error row (a failed sync) is a problem too");
}

// ---- refresh, sync and terminate ---------------------------------------------

#[test]
fn refresh_patches_the_annotation() {
    assert_eq!(
        app_patch(AppAction::Refresh, &healthy()),
        json!({"metadata": {"annotations": {"argocd.argoproj.io/refresh": "normal"}}})
    );
    assert_eq!(
        app_patch(AppAction::HardRefresh, &healthy()),
        json!({"metadata": {"annotations": {"argocd.argoproj.io/refresh": "hard"}}})
    );
}

#[test]
fn sync_asks_for_the_target_revision_with_the_policys_prune_and_options() {
    let expected = json!({"operation": {
        "initiatedBy": {"username": "k9s-rs"},
        "sync": {"revision": "HEAD", "prune": false, "syncOptions": ["CreateNamespace=true"]}
    }});
    assert_eq!(healthy().data["spec"]["source"]["targetRevision"], "HEAD", "as given");
    assert_eq!(app_patch(AppAction::Sync, &healthy()), expected);
    let pruned = app(
        json!({}),
        json!({"source": {"targetRevision": "v1.2.0"},
               "syncPolicy": {"automated": {"prune": true}, "retry": {"limit": 5, "backoff": {"duration": "5s"}}}}),
    );
    let expected = json!({"operation": {
        "initiatedBy": {"username": "k9s-rs"},
        "sync": {"revision": "v1.2.0", "prune": true, "syncOptions": []},
        "retry": {"limit": 5, "backoff": {"duration": "5s"}}
    }});
    assert_eq!(app_patch(AppAction::Sync, &pruned), expected, "retry is kept");
}

#[test]
fn sync_with_no_target_revision_leaves_it_to_argo() {
    // `HEAD` is wrong for a Helm chart source: Argo CD picks the default itself.
    let a = app(json!({}), json!({"source": {"chart": "redis"}}));
    let sync = &app_patch(AppAction::Sync, &a)["operation"]["sync"];
    assert!(sync.get("revision").is_none(), "{sync}");
    assert_eq!(app_confirmation(AppAction::Sync, &a), "Sync a to HEAD? prune: off", "the dialog says what it means");
}

#[test]
fn a_multi_source_sync_sends_revisions_in_source_order() {
    // Review Focus 4.
    let a = app(
        json!({}),
        json!({"sources": [{"targetRevision": "main"}, {"chart": "redis"}, {"targetRevision": "18.1.0"}]}),
    );
    let sync = &app_patch(AppAction::Sync, &a)["operation"]["sync"];
    assert_eq!(sync["revisions"], json!(["main", "", "18.1.0"]), "an empty slot for a source with none");
    assert!(sync.get("revision").is_none(), "{sync}");
}

#[test]
fn terminate_marks_the_operation_terminating() {
    assert_eq!(
        app_patch(AppAction::Terminate, &healthy()),
        json!({"status": {"operationState": {"phase": "Terminating"}}})
    );
}

/// `healthy()` with an operation running: Argo CD keeps `operation` set
/// until it completes.
fn running() -> DynamicObject {
    let mut a = healthy();
    a.data["status"]["operationState"]["phase"] = json!("Running");
    a.data["operation"] = json!({"sync": {"revision": "HEAD"}});
    a
}

#[test]
fn each_action_is_confirmed_naming_the_app_and_what_happens() {
    assert_eq!(app_confirmation(AppAction::Refresh, &healthy()), "Refresh a?");
    assert_eq!(app_confirmation(AppAction::HardRefresh, &healthy()), "Hard refresh a?");
    assert_eq!(app_confirmation(AppAction::Sync, &healthy()), "Sync a to HEAD? prune: off");
    assert_eq!(app_confirmation(AppAction::Terminate, &running()), "Stop the running sync of a?");
    let multi = app(
        json!({}),
        json!({"sources": [{"targetRevision": "main"}, {"targetRevision": "18.1.0"}],
               "syncPolicy": {"automated": {"prune": true}}}),
    );
    assert_eq!(app_confirmation(AppAction::Sync, &multi), "Sync a to main, 18.1.0? prune: on");
}

#[test]
fn sync_while_running_and_terminate_while_idle_are_refused() {
    // Review Focus 3: refused before any patch.
    assert_eq!(app_refusal(AppAction::Sync, &running()).as_deref(), Some("an operation is already running on a"));
    assert_eq!(app_refusal(AppAction::Sync, &healthy()), None);
    assert_eq!(app_refusal(AppAction::Terminate, &healthy()).as_deref(), Some("no operation is running on a"));
    assert_eq!(app_refusal(AppAction::Terminate, &running()), None);
    for refresh in [AppAction::Refresh, AppAction::HardRefresh] {
        assert_eq!(app_refusal(refresh, &running()), None, "a refresh is fine while a sync runs");
    }
    let mut queued = healthy();
    queued.data["operation"] = json!({"sync": {"revision": "HEAD"}});
    assert!(app_refusal(AppAction::Sync, &queued).is_some(), "an operation is queued");
    // As `argocd app terminate-op`: an operation set and a phase not completed.
    assert!(app_refusal(AppAction::Terminate, &queued).is_some(), "queued, its phase is Succeeded");
    let mut done = running();
    done.data["operation"] = Value::Null;
    assert!(app_refusal(AppAction::Terminate, &done).is_some(), "no operation set");
    let mut terminating = running();
    terminating.data["status"]["operationState"]["phase"] = json!("Terminating");
    assert_eq!(app_refusal(AppAction::Terminate, &terminating), None);
}

#[test]
fn a_flash_says_what_was_requested() {
    assert_eq!(app_requested(AppAction::Refresh, "a"), "refresh of a requested");
    assert_eq!(app_requested(AppAction::HardRefresh, "a"), "hard refresh of a requested");
    assert_eq!(app_requested(AppAction::Sync, "a"), "sync of a requested");
    assert_eq!(app_requested(AppAction::Terminate, "a"), "stop of a's sync requested");
}

// ---- a Rollout's progress, laid over its managed row --------------------------

fn summary(spec: Value, status: Value) -> RolloutSummary {
    rollout_summary(&rollout(spec, status))
}

fn canary(index: u32, weight: Option<u32>) -> RolloutSummary {
    RolloutSummary { strategy: "Canary", step: Some((index, 3)), weight, ..summary(json!({}), json!({})) }
}

#[test]
fn a_canarys_progress_names_its_step_and_weight() {
    assert_eq!(rollout_progress(&canary(1, Some(50))).as_deref(), Some("canary step 1/3 · 50%"));
    assert_eq!(rollout_progress(&canary(1, None)).as_deref(), Some("canary step 1/3"));
    assert_eq!(rollout_progress(&canary(3, Some(100))).as_deref(), Some("canary step 3/3 · 100%"));
}

#[test]
fn a_blue_green_rollouts_progress_is_its_strategy() {
    let s = summary(json!({"strategy": {"blueGreen": {}}}), json!({"phase": "Healthy"}));
    assert_eq!(rollout_progress(&s).as_deref(), Some("blueGreen"));
    assert_eq!(rollout_progress(&summary(json!({}), json!({}))), None, "no strategy, nothing to say");
}

fn managed(kind_key: &str, ns: &str, name: &str, message: &str) -> RowRef {
    RowRef::new(Row {
        key: format!("{kind_key}/{ns}/{name}"),
        namespace: ns.into(),
        name: name.into(),
        cells: vec![kind_key.rsplit('/').next().unwrap().into(), "Synced".into(), "Suspended".into(), message.into()]
            .into(),
        health: Health::Warn,
        ..Row::default()
    })
}

fn rollouts(of: &[(&str, &str)]) -> Rollouts {
    of.iter().map(|(ns, n)| ((ns.to_string(), n.to_string()), canary(1, Some(50)))).collect()
}

#[test]
fn a_rollout_row_gets_its_progress_before_argos_message() {
    let rows = vec![
        managed("argoproj.io/Rollout", "rollouts", "a", "CanaryPauseStep"),
        managed("argoproj.io/Rollout", "rollouts", "b", ""),
    ];
    let out = with_rollouts(&rows, &rollouts(&[("rollouts", "a"), ("rollouts", "b")]));
    assert_eq!(out[0].cells[MESSAGE_CELL], "canary step 1/3 · 50% · CanaryPauseStep");
    assert_eq!(out[1].cells[MESSAGE_CELL], "canary step 1/3 · 50%");
    assert_eq!(rows[0].cells[MESSAGE_CELL], "CanaryPauseStep", "the input rows are untouched");
    assert_eq!((out[0].health, out[0].cells[HEALTH_CELL].as_str()), (Health::Warn, "Suspended"));
}

#[test]
fn only_the_apps_own_rollouts_are_overlaid() {
    let rows = vec![
        managed("argoproj.io/Rollout", "rollouts", "a", "m"),
        managed("argoproj.io/Rollout", "rollouts", "other", "m"),
        managed("apps/Deployment", "rollouts", "a", "m"),
    ];
    let out = with_rollouts(&rows, &rollouts(&[("elsewhere", "a"), ("rollouts", "a")]));
    assert_eq!(out[0].cells[MESSAGE_CELL], "canary step 1/3 · 50% · m");
    assert_eq!(out[1].cells[MESSAGE_CELL], "m", "not read: unchanged");
    assert_eq!(out[2].cells[MESSAGE_CELL], "m", "a Deployment of the same name is not a Rollout");
    let other_ns = with_rollouts(&rows[..1], &rollouts(&[("elsewhere", "a")]));
    assert_eq!(other_ns[0].cells[MESSAGE_CELL], "m");
}

#[test]
fn rollout_namespaces_are_those_of_the_rollout_rows() {
    let rows = vec![
        managed("argoproj.io/Rollout", "b", "x", ""),
        managed("argoproj.io/Rollout", "a", "y", ""),
        managed("argoproj.io/Rollout", "a", "z", ""),
        managed("apps/Deployment", "c", "x", ""),
    ];
    assert_eq!(rollout_namespaces(&rows).into_iter().collect::<Vec<_>>(), ["a", "b"]);
    assert!(rollout_namespaces(&[managed("argoproj.io/Rollout", "", "x", "")]).is_empty(), "nowhere to look");
    assert!(rollout_namespaces(&rows[3..]).is_empty());
}

#[test]
fn a_canary_without_steps_says_its_weight_if_known() {
    let s = |weight| RolloutSummary { strategy: "Canary", step: None, weight, ..summary(json!({}), json!({})) };
    assert_eq!(rollout_progress(&s(Some(40))).as_deref(), Some("canary · 40%"));
    assert_eq!(rollout_progress(&s(None)).as_deref(), Some("canary"));
}

/// argoproj/rollouts-demo's `examples/canary` (8 steps) after an image bump,
/// at its indefinite pause step 1 with 20% of traffic, as the controller
/// reports it (shape of the dev cluster's `canary-paused`).
fn canary_demo() -> DynamicObject {
    object(json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "canary-demo", "namespace": "default", "resourceVersion": "4711"},
        "spec": {"replicas": 5, "revisionHistoryLimit": 2, "selector": {"matchLabels": {"app": "canary-demo"}},
            "strategy": {"canary": {"steps": [
                {"setWeight": 20}, {"pause": {}}, {"setWeight": 40}, {"pause": {"duration": 10}},
                {"setWeight": 60}, {"pause": {"duration": 10}}, {"setWeight": 80}, {"pause": {"duration": 10}}]}},
            "template": {"metadata": {"labels": {"app": "canary-demo"}},
                "spec": {"containers": [{"image": "argoproj/rollouts-demo:yellow", "name": "canary-demo"}]}}},
        "status": {"HPAReplicas": 5, "availableReplicas": 5, "blueGreen": {},
            "canary": {"weights": {"canary": {"podTemplateHash": "6c5d4b8f9", "weight": 20},
                                   "stable": {"podTemplateHash": "7bf84f9696", "weight": 80}}},
            "controllerPause": true, "currentPodHash": "6c5d4b8f9", "currentStepHash": "6c9fd4d8b4",
            "currentStepIndex": 1, "message": "CanaryPauseStep", "observedGeneration": "3",
            "pauseConditions": [{"reason": "CanaryPauseStep", "startTime": "2026-12-11T09:00:00Z"}],
            "phase": "Paused", "readyReplicas": 5, "replicas": 5, "selector": "app=canary-demo",
            "stableRS": "7bf84f9696", "updatedReplicas": 1}
    }))
}

/// `canary-demo` done: all steps through, the new version stable.
fn canary_demo_healthy() -> DynamicObject {
    let mut r = canary_demo();
    let s = &mut r.data["status"];
    s["currentStepIndex"] = json!(8);
    s["stableRS"] = json!("6c5d4b8f9");
    s["phase"] = json!("Healthy");
    s["message"] = json!("");
    s["canary"] = json!({});
    s.as_object_mut().unwrap().remove("pauseConditions");
    s.as_object_mut().unwrap().remove("controllerPause");
    r
}

/// The dev cluster's `canary-aborted` as `canary-demo`: its analysis failed.
fn canary_demo_aborted() -> DynamicObject {
    let mut r = canary_demo();
    let s = &mut r.data["status"];
    s["abort"] = json!(true);
    s["abortedAt"] = json!("2026-12-11T09:05:00Z");
    s["currentStepIndex"] = json!(0);
    s["phase"] = json!("Degraded");
    s["message"] = json!("RolloutAborted: Rollout aborted update to revision 2");
    s["canary"] = json!({});
    s.as_object_mut().unwrap().remove("pauseConditions");
    s.as_object_mut().unwrap().remove("controllerPause");
    r
}

/// A blue-green Rollout waiting before promotion, as in the explain tests.
fn blue_green_demo() -> DynamicObject {
    object(json!({
        "apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "canary-demo", "namespace": "default"},
        "spec": {"replicas": 2, "selector": {"matchLabels": {"app": "bg"}},
            "strategy": {"blueGreen": {"activeService": "bg-active", "previewService": "bg-preview",
                "autoPromotionEnabled": false}}},
        "status": {"phase": "Paused", "availableReplicas": 2, "replicas": 4, "currentPodHash": "7d9f8c6b5",
            "stableRS": "5c4b3a2f1", "message": "BlueGreenPause", "controllerPause": true,
            "pauseConditions": [{"reason": "BlueGreenPause", "startTime": "2026-12-11T09:00:00Z"}],
            "blueGreen": {"activeSelector": "5c4b3a2f1", "previewSelector": "7d9f8c6b5"}}
    }))
}

/// Paused by hand (`kubectl argo rollouts pause`) mid-update: `spec.paused`,
/// no pause condition.
fn paused_by_hand(mut r: DynamicObject) -> DynamicObject {
    r.data["spec"]["paused"] = json!(true);
    r.data["status"]["pauseConditions"] = json!([]);
    r
}

use RolloutAction::*;

#[test]
fn each_rollout_action_names_its_guardrail_and_verb() {
    let all = [Promote, PromoteFull, Abort, Retry];
    assert_eq!(all.map(|a| a.guardrail()), ["promote", "promote", "abort", "retry"]);
    assert_eq!(all.map(|a| a.verb()), ["promote", "full promote", "abort", "retry"]);
}

#[test]
fn promoting_a_canary_names_the_step_it_goes_past() {
    assert_eq!(rollout_confirm(Promote, &canary_demo()), "Promote canary-demo past step 1/8 (20%)?");
}

#[test]
fn promoting_a_canary_without_steps_or_past_the_last_names_only_it() {
    let mut no_steps = canary_demo();
    no_steps.data["spec"]["strategy"]["canary"] = json!({});
    assert_eq!(rollout_confirm(Promote, &no_steps), "Promote canary-demo?");
    let mut past_last = canary_demo();
    past_last.data["status"]["currentStepIndex"] = json!(8);
    assert_eq!(rollout_confirm(Promote, &past_last), "Promote canary-demo?");
}

#[test]
fn promoting_a_blue_green_switches_traffic() {
    assert_eq!(rollout_confirm(Promote, &blue_green_demo()), "Promote canary-demo: switch traffic to the new version?");
}

#[test]
fn promoting_a_rollout_paused_only_by_hand_resumes_it() {
    assert_eq!(rollout_confirm(Promote, &paused_by_hand(canary_demo())), "Resume canary-demo? (paused by hand)");
    assert_eq!(rollout_confirm(Promote, &paused_by_hand(blue_green_demo())), "Resume canary-demo? (paused by hand)");
    let mut both = canary_demo();
    both.data["spec"]["paused"] = json!(true);
    assert_eq!(rollout_confirm(Promote, &both), "Promote canary-demo past step 1/8 (20%)?", "the step names more");
}

#[test]
fn a_full_promote_counts_the_steps_it_skips() {
    // At step 1 of 8, steps 1 to 7 are still to run: 7.
    assert_eq!(
        rollout_confirm(PromoteFull, &canary_demo()),
        "Fully promote canary-demo? skips the remaining 7 steps; all traffic to the new version"
    );
    let mut last = canary_demo();
    last.data["status"]["currentStepIndex"] = json!(7);
    assert_eq!(
        rollout_confirm(PromoteFull, &last),
        "Fully promote canary-demo? skips the remaining 1 step; all traffic to the new version"
    );
}

#[test]
fn a_full_promote_with_no_steps_left_sends_all_traffic_now() {
    let now = "Fully promote canary-demo? all traffic to the new version now";
    assert_eq!(rollout_confirm(PromoteFull, &blue_green_demo()), now);
    let mut no_steps = canary_demo();
    no_steps.data["spec"]["strategy"]["canary"] = json!({});
    assert_eq!(rollout_confirm(PromoteFull, &no_steps), now);
    let mut past_last = canary_demo();
    past_last.data["status"]["currentStepIndex"] = json!(8);
    assert_eq!(rollout_confirm(PromoteFull, &past_last), now);
}

#[test]
fn abort_and_retry_say_what_happens() {
    assert_eq!(rollout_confirm(Abort, &canary_demo()), "Abort canary-demo? traffic goes back to the stable version");
    assert_eq!(
        rollout_confirm(Retry, &canary_demo_aborted()),
        "Retry canary-demo? starts the update again from the first step"
    );
}

#[test]
fn a_paused_update_allows_promote_full_promote_and_abort_not_retry() {
    for r in [canary_demo(), blue_green_demo(), paused_by_hand(canary_demo())] {
        assert_eq!(rollout_refusal(Promote, &r), None);
        assert_eq!(rollout_refusal(PromoteFull, &r), None);
        assert_eq!(rollout_refusal(Abort, &r), None);
        assert_eq!(rollout_refusal(Retry, &r).as_deref(), Some("canary-demo isn't aborted"));
    }
}

#[test]
fn an_update_under_way_and_not_paused_cant_be_promoted_but_can_be_fully() {
    let mut moving = canary_demo();
    moving.data["status"]["currentStepIndex"] = json!(3);
    moving.data["status"]["phase"] = json!("Progressing");
    moving.data["status"]["pauseConditions"] = json!([]);
    assert_eq!(rollout_refusal(Promote, &moving).as_deref(), Some("canary-demo isn't paused"));
    assert_eq!(rollout_refusal(PromoteFull, &moving), None);
    assert_eq!(rollout_refusal(Abort, &moving), None);
}

#[test]
fn a_rollout_with_no_update_refuses_all_four() {
    let r = canary_demo_healthy();
    assert_eq!(rollout_refusal(Promote, &r).as_deref(), Some("canary-demo isn't paused"));
    assert_eq!(rollout_refusal(PromoteFull, &r).as_deref(), Some("canary-demo has no update to promote"));
    assert_eq!(rollout_refusal(Abort, &r).as_deref(), Some("canary-demo has no update to abort"));
    assert_eq!(rollout_refusal(Retry, &r).as_deref(), Some("canary-demo isn't aborted"));
}

#[test]
fn a_rollout_paused_by_hand_with_no_update_can_be_resumed_but_not_fully_promoted_or_aborted() {
    // As the plugin: an update is a pod hash that isn't the stable one; a pause isn't one.
    let r = paused_by_hand(canary_demo_healthy());
    assert_eq!(rollout_refusal(Promote, &r), None);
    assert_eq!(rollout_refusal(PromoteFull, &r).as_deref(), Some("canary-demo has no update to promote"));
    assert_eq!(rollout_refusal(Abort, &r).as_deref(), Some("canary-demo has no update to abort"));
}

#[test]
fn a_rollout_without_a_name_is_this_rollout() {
    let mut r = canary_demo_healthy();
    r.metadata.name = None;
    assert_eq!(rollout_refusal(Retry, &r).as_deref(), Some("this Rollout isn't aborted"));
    assert_eq!(rollout_confirm(Abort, &r), "Abort this Rollout? traffic goes back to the stable version");
}

#[test]
fn an_aborted_rollout_is_only_retried() {
    let r = canary_demo_aborted();
    let retry_first = Some("canary-demo is aborted; retry it first");
    assert_eq!(rollout_refusal(Promote, &r).as_deref(), retry_first);
    assert_eq!(rollout_refusal(PromoteFull, &r).as_deref(), retry_first);
    assert_eq!(rollout_refusal(Abort, &r).as_deref(), Some("canary-demo is already aborted"));
    assert_eq!(rollout_refusal(Retry, &r), None);
    // Paused as well: still aborted first.
    assert_eq!(rollout_refusal(Promote, &paused_by_hand(r)).as_deref(), retry_first);
}

fn bodies(patches: Vec<RolloutPatch>) -> Vec<(&'static str, Value)> {
    patches
        .into_iter()
        .map(|p| match p {
            RolloutPatch::Spec(v) => ("spec", v),
            RolloutPatch::Status(v) => ("status", v),
        })
        .collect()
}

#[test]
fn promote_at_a_step_clears_its_pause_conditions() {
    assert_eq!(
        bodies(rollout_patches(Promote, &canary_demo())),
        [("status", json!({"status": {"pauseConditions": null}}))]
    );
    assert_eq!(
        bodies(rollout_patches(Promote, &blue_green_demo())),
        [("status", json!({"status": {"pauseConditions": null}}))]
    );
}

#[test]
fn promote_paused_by_hand_unpauses_the_spec() {
    assert_eq!(
        bodies(rollout_patches(Promote, &paused_by_hand(canary_demo()))),
        [("spec", json!({"spec": {"paused": false}}))]
    );
}

#[test]
fn promote_paused_both_ways_unpauses_the_spec_then_clears_the_step() {
    let mut both = canary_demo();
    both.data["spec"]["paused"] = json!(true);
    assert_eq!(
        bodies(rollout_patches(Promote, &both)),
        [("spec", json!({"spec": {"paused": false}})), ("status", json!({"status": {"pauseConditions": null}}))]
    );
}

/// `canary-demo` paused at step 1 because its analysis was inconclusive.
fn inconclusive(reason: &str) -> DynamicObject {
    let mut r = canary_demo();
    r.data["status"]["pauseConditions"] = json!([{"reason": reason, "startTime": "2026-12-11T09:00:00Z"}]);
    r
}

#[test]
fn promoting_past_an_inconclusive_analysis_skips_it() {
    for reason in ["InconclusiveAnalysisRun", "AnalysisRunInconclusive"] {
        let r = inconclusive(reason);
        assert_eq!(
            rollout_confirm(Promote, &r),
            "Promote canary-demo past step 1/8 (20%) (skips the inconclusive analysis)?"
        );
        assert_eq!(
            bodies(rollout_patches(Promote, &r)),
            [("status", json!({"status": {"pauseConditions": null, "controllerPause": false, "currentStepIndex": 2}}))]
        );
    }
}

#[test]
fn full_promote_paused_by_hand_unpauses_the_spec_first() {
    assert_eq!(
        bodies(rollout_patches(PromoteFull, &paused_by_hand(canary_demo()))),
        [("spec", json!({"spec": {"paused": false}})), ("status", json!({"status": {"promoteFull": true}}))]
    );
}

#[test]
fn full_promote_abort_and_retry_patch_the_status() {
    assert_eq!(
        bodies(rollout_patches(PromoteFull, &canary_demo())),
        [("status", json!({"status": {"promoteFull": true}}))]
    );
    assert_eq!(bodies(rollout_patches(Abort, &canary_demo())), [("status", json!({"status": {"abort": true}}))]);
    assert_eq!(
        bodies(rollout_patches(Retry, &canary_demo_aborted())),
        [("status", json!({"status": {"abort": false}}))]
    );
}

#[test]
fn a_rollout_flash_says_what_was_requested_or_half_done() {
    assert_eq!(rollout_requested(Promote, "canary-demo"), "promote of canary-demo requested");
    assert_eq!(rollout_requested(PromoteFull, "canary-demo"), "full promote of canary-demo requested");
    assert_eq!(rollout_requested(Abort, "canary-demo"), "abort of canary-demo requested");
    assert_eq!(rollout_requested(Retry, "canary-demo"), "retry of canary-demo requested");
    assert_eq!(
        rollout_partial(Promote, "canary-demo", "boom"),
        "canary-demo resumed, but its pause step wasn't cleared: boom"
    );
    assert_eq!(
        rollout_partial(PromoteFull, "canary-demo", "boom"),
        "canary-demo resumed, but its full promote wasn't requested: boom"
    );
}

#[test]
fn a_rollouts_refusals_and_forbidden_answers_are_warnings() {
    for refusal in [
        rollout_refusal(Promote, &canary_demo_healthy()).unwrap(),
        rollout_refusal(Retry, &canary_demo()).unwrap(),
        rollout_refusal(Abort, &canary_demo_aborted()).unwrap(),
        rollout_refusal(PromoteFull, &canary_demo_aborted()).unwrap(),
        rollout_refusal(PromoteFull, &canary_demo_healthy()).unwrap(),
        changed_since_confirmed("canary-demo"),
        kept_changing("canary-demo"),
        "rollouts.argoproj.io \"canary-demo\" is forbidden: User \"dev\" cannot patch resource \"rollouts/status\""
            .to_owned(),
    ] {
        assert!(is_refusal(&refusal), "{refusal}");
    }
    assert!(!is_refusal("ApiError: pods \"web\" is forbidden: User \"dev\" cannot delete"), "not a Rollout's");
    assert!(!is_refusal("connection refused"));
}
