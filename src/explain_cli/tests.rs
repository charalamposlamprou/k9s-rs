use super::*;
use crate::cluster::fake::FakeCluster;
use crate::model::explain::{Evidence, Group};
use kube::core::DynamicObject;
use serde_json::json;

fn obj(v: serde_json::Value) -> DynamicObject {
    serde_json::from_value(v).unwrap()
}

fn f(severity: Severity, group: Group, title: &str, detail: &str) -> Finding {
    Finding {
        severity,
        title: title.into(),
        detail: detail.into(),
        evidence: Evidence::None,
        group,
        restart: false,
        note: false,
    }
}

fn report() -> Vec<Finding> {
    vec![
        f(
            Severity::Error,
            Group::Containers,
            "app: crash loop",
            "exited with code 137 (Error), 27 restarts\nexit 137: killed by its liveness probe",
        ),
        f(Severity::Warn, Group::Containers, "init container wait still running for 12m; app waits for it", ""),
        f(Severity::Warn, Group::Other, "FailedMount ×2", "MountVolume.SetUp failed for volume \"cfg\""),
        f(Severity::Info, Group::Evidence, "18:56:51  BackOff (see above)", ""),
    ]
}

#[test]
fn a_target_is_kind_slash_name_with_any_name_of_the_kind_or_a_pods_name() {
    let r = Registry::builtin();
    let plural = |t: &str| parse_target(&r, t).map(|(k, n)| (k.plural, n));
    assert_eq!(plural("pod/web-1"), Ok(("pods".into(), "web-1".into())));
    assert_eq!(plural("deploy/web"), Ok(("deployments".into(), "web".into())));
    assert_eq!(plural("Deployment/web"), Ok(("deployments".into(), "web".into())));
    assert_eq!(plural("sts/db"), Ok(("statefulsets".into(), "db".into())));
    assert_eq!(plural("web-1"), Ok(("pods".into(), "web-1".into())), "a bare name is a pod");
    assert_eq!(plural("nope/x"), Err("unknown kind \"nope\"".into()));
    for bad in ["pod/", "/x", "a/b/c", ""] {
        assert!(plural(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn a_report_is_the_views_text_without_colour_or_wrapping() {
    let text =
        render("explain pod/web-1 · 3 findings", "Pod/web-1 is CrashLoopBackOff (0/1 ready)", &report(), None, false);
    assert_eq!(
        text,
        "\
explain pod/web-1 · 3 findings

Pod/web-1 is CrashLoopBackOff (0/1 ready)

Containers
✗ app: crash loop
  exited with code 137 (Error), 27 restarts
  exit 137: killed by its liveness probe
! init container wait still running for 12m; app waits for it
Other
! FailedMount ×2
  MountVolume.SetUp failed for volume \"cfg\"
Recent evidence
i 18:56:51  BackOff (see above)
"
    );
}

#[test]
fn a_report_for_a_terminal_wraps_details_to_its_width() {
    let text = render("t", "h", &report()[..1], Some(24), false);
    assert_eq!(
        text,
        "t\n\nh\n\nContainers\n✗ app: crash loop\n  exited with code 137\n  (Error), 27 restarts\n  exit 137: killed by\n  its liveness probe\n"
    );
}

#[test]
fn colour_marks_severities_and_never_means_none() {
    let plain = render("t", "h", &report(), None, false);
    assert!(!plain.contains('\x1b'), "{plain}");
    let coloured = render("t", "h", &report(), None, true);
    assert!(coloured.contains("\x1b[31m✗\x1b[0m"), "{coloured:?}");
    assert!(coloured.contains("\x1b[33m!\x1b[0m"), "{coloured:?}");
    assert_eq!(strip_ansi(&coloured), plain);
}

#[test]
fn colour_when_auto_follows_the_terminal_and_no_color() {
    assert!(use_colour(ColorWhen::Always, false, false));
    assert!(!use_colour(ColorWhen::Never, true, false));
    assert!(use_colour(ColorWhen::Auto, true, false));
    assert!(!use_colour(ColorWhen::Auto, false, false));
    assert!(!use_colour(ColorWhen::Auto, true, true), "NO_COLOR");
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c == 'm' {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn pod(name: &str, status: serde_json::Value) -> DynamicObject {
    obj(json!({"apiVersion": "v1", "kind": "Pod",
        "metadata": {"name": name, "namespace": "broken", "uid": format!("uid-{name}")},
        "spec": {"containers": [{"name": "app", "image": "x"}]}, "status": status}))
}

fn healthy() -> serde_json::Value {
    json!({"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}],
        "containerStatuses": [{"name": "app", "ready": true, "restartCount": 0, "image": "x", "imageID": "",
            "state": {"running": {"startedAt": "2026-12-09T17:00:00Z"}}}]})
}

fn bad_image() -> serde_json::Value {
    json!({"phase": "Pending", "containerStatuses": [{"name": "app", "ready": false, "restartCount": 0,
        "image": "x", "imageID": "", "state": {"waiting": {"reason": "ImagePullBackOff", "message": "no such image"}}}]})
}

fn cluster() -> FakeCluster {
    let c = FakeCluster::new();
    c.insert("pods", pod("healthy", healthy()));
    c.insert("pods", pod("imagepull", bad_image()));
    c
}

async fn explained(c: &FakeCluster, target: Option<&str>, all: bool) -> (Outcome, String) {
    let req = Request { target: target.map(Into::into), all, namespace: "broken".into() };
    let mut out = Vec::new();
    let outcome = run(c, &req, None, false, 1_800_000_000, &mut out).await;
    (outcome, String::from_utf8(out).unwrap())
}

#[tokio::test]
async fn a_healthy_pod_exits_clean_and_a_broken_one_with_findings() {
    let c = cluster();
    let (outcome, text) = explained(&c, Some("healthy"), false).await;
    assert_eq!(outcome.exit_code(), 0, "{text}");
    assert_eq!(
        text,
        "explain pod/healthy · no findings\n\nPod/healthy is Running (1/1 ready)\n\ni No problems found\n"
    );

    let (outcome, text) = explained(&c, Some("pod/imagepull"), false).await;
    assert_eq!(outcome.exit_code(), 1, "{text}");
    assert!(text.starts_with("explain pod/imagepull · 1 finding\n"), "{text}");
    assert!(text.contains("✗ app: image can't be pulled\n  no such image\n"), "{text}");
}

#[tokio::test]
async fn an_error_exits_2_and_says_why() {
    let c = cluster();
    let (outcome, text) = explained(&c, Some("pod/gone"), false).await;
    assert_eq!(outcome.exit_code(), 2);
    assert_eq!(outcome.errors, ["pod/gone not found in namespace broken"]);
    assert_eq!(text, "");
    let (outcome, _) = explained(&c, Some("nope/x"), false).await;
    assert_eq!(outcome.exit_code(), 2);
    assert!(outcome.errors[0].contains("unknown kind"), "{outcome:?}");
}

#[tokio::test]
async fn all_explains_every_pod_of_the_namespace_by_name() {
    let c = cluster();
    c.insert(
        "pods",
        obj(json!({"apiVersion": "v1", "kind": "Pod", "metadata": {"name": "elsewhere", "namespace": "other"}})),
    );
    let (outcome, text) = explained(&c, None, true).await;
    assert_eq!(outcome.exit_code(), 1, "{text}");
    let titles: Vec<&str> = text.lines().filter(|l| l.starts_with("explain ")).collect();
    assert_eq!(titles, ["explain pod/healthy · no findings", "explain pod/imagepull · 1 finding"]);
    assert!(text.contains("No problems found\n\nexplain pod/imagepull"), "separated by a blank line: {text}");
}

#[tokio::test]
async fn not_found_says_which_object_and_namespace() {
    let (outcome, _) = explained(&cluster(), Some("pod/nope"), false).await;
    assert_eq!(outcome.errors, ["pod/nope not found in namespace broken"]);
}

#[tokio::test]
async fn all_skips_a_pod_deleted_after_the_list() {
    let mut c = cluster();
    // Listed, but gone by the time it is explained.
    c.insert("pods", pod("vanishing", healthy()));
    c.get_gone = vec!["vanishing".into()];
    let (outcome, text) = explained(&c, None, true).await;
    assert_eq!(outcome.exit_code(), 1, "{outcome:?}");
    assert!(outcome.errors.is_empty(), "{outcome:?}");
    assert!(!text.contains("vanishing"), "{text}");
}

/// The dev cluster's `degraded` app, its Deployment and the pod whose image doesn't exist.
fn degraded_app_cluster() -> FakeCluster {
    degraded_app_cluster_with(serde_json::Value::Null)
}

/// The same, the app with `history` as its `status.history` (when not null).
fn degraded_app_cluster_with(history: serde_json::Value) -> FakeCluster {
    let mut c = FakeCluster::new();
    c.kinds.push(crate::model::registry::ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: "Application".into(),
        plural: "applications".into(),
        singular: "application".into(),
        short_names: vec!["app".into()],
        namespaced: true,
        verbs: vec!["get".into(), "list".into(), "watch".into()],
    });
    let mut app = obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": {"name": "degraded", "namespace": "argocd", "uid": "uid-degraded"},
            "spec": {"source": {"path": "kustomize-guestbook", "targetRevision": "HEAD",
                "repoURL": "https://github.com/argoproj/argocd-example-apps.git"},
                "syncPolicy": {"automated": {}}},
            "status": {"health": {"status": "Degraded"},
                "operationState": {"phase": "Succeeded", "message": "successfully synced (all tasks run)",
                    "startedAt": "2026-12-10T18:15:13Z", "finishedAt": "2026-12-10T18:15:16Z"},
                "resources": [
                    {"health": {"status": "Healthy"}, "kind": "Service", "name": "kustomize-guestbook-ui",
                     "namespace": "degraded", "status": "Synced", "version": "v1"},
                    {"group": "apps", "health": {"status": "Degraded",
                        "message": "Deployment \"kustomize-guestbook-ui\" exceeded its progress deadline"},
                     "kind": "Deployment", "name": "kustomize-guestbook-ui", "namespace": "degraded",
                     "status": "Synced", "version": "v1"}],
                "sync": {"revision": "8088f4c0d970abb09e250248cc97e35623447cb5", "status": "Synced"}}}));
    if !history.is_null() {
        app.data["status"]["history"] = history;
    }
    c.insert("applications", app);
    c.insert(
        "deployments",
        obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "kustomize-guestbook-ui", "namespace": "degraded", "uid": "uid-deploy"},
            "spec": {"replicas": 1, "selector": {"matchLabels": {"app": "guestbook-ui"}}},
            "status": {"replicas": 1, "unavailableReplicas": 1, "updatedReplicas": 1, "conditions": [
                {"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded",
                 "message": "ReplicaSet \"kustomize-guestbook-ui-58b45f7d66\" has timed out progressing."}]}})),
    );
    c.insert(
        "pods",
        obj(json!({"apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "kustomize-guestbook-ui-58b45f7d66-r89qf", "namespace": "degraded",
                "uid": "uid-pod", "labels": {"app": "guestbook-ui"}},
            "spec": {"containers": [{"name": "guestbook-ui", "image": "nginx:does-not-exist-k9srs"}]},
            "status": {"phase": "Pending", "containerStatuses": [{"name": "guestbook-ui", "ready": false,
                "restartCount": 0, "image": "nginx:does-not-exist-k9srs", "imageID": "",
                "state": {"waiting": {"reason": "ImagePullBackOff",
                    "message": "Back-off pulling image \"nginx:does-not-exist-k9srs\": not found"}}}]}})),
    );
    c
}

#[tokio::test]
async fn explain_an_application_follows_it_down_to_the_failing_pod() {
    let c = degraded_app_cluster();
    let req = Request { target: Some("application/degraded".into()), all: false, namespace: "argocd".into() };
    let mut out = Vec::new();
    let outcome = run(&c, &req, None, false, 1_800_000_000, &mut out).await;
    let text = String::from_utf8(out).unwrap();
    assert_eq!(outcome.exit_code(), 1, "{outcome:?} {text}");
    assert_eq!(
        text,
        "explain application/degraded · 1 finding\n\
         \n\
         Application/degraded is Synced and Degraded (revision 8088f4c)\n\
         \n\
         Owner / rollout\n\
         ✗ Deployment degraded/kustomize-guestbook-ui Degraded\n\
         \x20 Deployment \"kustomize-guestbook-ui\" exceeded its progress deadline\n\
         \x20   kustomize-guestbook-ui-58b45f7d66-r89qf: guestbook-ui: image can't be pulled\n\
         \x20     Back-off pulling image \"nginx:does-not-exist-k9srs\": not found\n"
    );
}

#[tokio::test]
async fn explain_an_application_names_its_last_deploy_and_the_one_before() {
    let c = degraded_app_cluster_with(json!([
        {"deployStartedAt": "2027-01-15T04:59:47Z", "deployedAt": "2027-01-15T05:00:00Z", "id": 0,
         "initiatedBy": {"automated": true}, "revision": "3b2c1d0e9f8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c",
         "source": {"path": "kustomize-guestbook", "targetRevision": "HEAD",
            "repoURL": "https://github.com/argoproj/argocd-example-apps.git"}},
        {"deployStartedAt": "2027-01-15T07:47:47Z", "deployedAt": "2027-01-15T07:48:00Z", "id": 1,
         "initiatedBy": {"automated": true}, "revision": "8088f4c0d970abb09e250248cc97e35623447cb5",
         "source": {"path": "kustomize-guestbook", "targetRevision": "HEAD",
            "repoURL": "https://github.com/argoproj/argocd-example-apps.git"}}]));
    let req = Request { target: Some("application/degraded".into()), all: false, namespace: "argocd".into() };
    let mut out = Vec::new();
    let outcome = run(&c, &req, None, false, 1_800_000_000, &mut out).await;
    let text = String::from_utf8(out).unwrap();
    assert_eq!(outcome.exit_code(), 1, "{outcome:?} {text}");
    assert_eq!(
        text,
        "explain application/degraded · 1 finding\n\
         \n\
         Application/degraded is Synced and Degraded (revision 8088f4c)\n\
         \n\
         Owner / rollout\n\
         ✗ Deployment degraded/kustomize-guestbook-ui Degraded\n\
         \x20 Deployment \"kustomize-guestbook-ui\" exceeded its progress deadline\n\
         \x20   kustomize-guestbook-ui-58b45f7d66-r89qf: guestbook-ui: image can't be pulled\n\
         \x20     Back-off pulling image \"nginx:does-not-exist-k9srs\": not found\n\
         i last deploy 12m ago at 8088f4c (before: 3b2c1d0, 3h ago)\n"
    );
}

/// The user's `canary-demo`: auto-sync without self-heal, its Rollout paused at its first pause step.
fn canary_demo_cluster() -> FakeCluster {
    let mut c = degraded_app_cluster();
    let argo = |kind: &str, plural: &str| crate::model::registry::ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: kind.into(),
        plural: plural.into(),
        singular: kind.to_lowercase(),
        short_names: vec![],
        namespaced: true,
        verbs: vec!["get".into(), "list".into(), "watch".into()],
    };
    c.kinds.push(argo("Rollout", "rollouts"));
    let paused_at = k8s_openapi::jiff::Timestamp::from_second(1_800_000_000 - 300).unwrap().to_string();
    c.insert(
        "applications",
        obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": {"name": "canary-demo", "namespace": "argocd", "uid": "uid-canary-demo"},
            "spec": {"source": {"path": "canary", "targetRevision": "HEAD", "repoURL": "https://example.com/r.git"},
                "destination": {"server": "https://kubernetes.default.svc", "namespace": "canary-demo"},
                "syncPolicy": {"automated": {"prune": true}}},
            "status": {"health": {"status": "Progressing"},
                "resources": [
                    {"group": "argoproj.io", "health": {"status": "Suspended", "message": "Rollout is paused"},
                     "kind": "Rollout", "name": "canary-demo", "namespace": "canary-demo",
                     "status": "OutOfSync", "version": "v1alpha1"}],
                "sync": {"revision": "4e8c8441d2b0a6c3f5e7d9b1a3c5e7f9a1b3c5d7", "status": "OutOfSync"}}})),
    );
    let steps: Vec<serde_json::Value> = (0..8)
        .map(|i| if i % 2 == 0 { json!({"setWeight": 20 * (i / 2 + 1)}) } else { json!({"pause": {}}) })
        .collect();
    let spec = json!({"replicas": 1, "strategy": {"canary": {"steps": steps}},
        "template": {"spec": {"containers": [{"name": "canary-demo", "image": "argoproj/rollouts-demo:yellow"}]}}});
    c.insert("rollouts", canary_demo_rollout(&spec, spec.clone(), &paused_at));
    c
}

/// The Rollout `canary-demo` paused at its first pause step: `live` its
/// spec, `applied` what Argo CD last applied.
fn canary_demo_rollout(applied: &serde_json::Value, live: serde_json::Value, paused_at: &str) -> DynamicObject {
    let metadata = json!({"name": "canary-demo", "namespace": "canary-demo"});
    let record =
        json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout", "metadata": metadata, "spec": applied});
    obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
        "metadata": {"name": "canary-demo", "namespace": "canary-demo", "uid": "uid-rollout",
            "annotations": {"kubectl.kubernetes.io/last-applied-configuration": record.to_string()}},
        "spec": live,
        "status": {"phase": "Paused", "currentStepIndex": 1, "availableReplicas": 1,
            "pauseConditions": [{"reason": "CanaryPauseStep", "startTime": paused_at}]}}))
}

#[tokio::test]
async fn explain_an_application_sums_up_what_changed_outside_git() {
    let c = canary_demo_cluster();
    let paused_at = k8s_openapi::jiff::Timestamp::from_second(1_800_000_000 - 300).unwrap().to_string();
    let steps: Vec<serde_json::Value> = (0..8)
        .map(|i| if i % 2 == 0 { json!({"setWeight": 20 * (i / 2 + 1)}) } else { json!({"pause": {}}) })
        .collect();
    let applied = json!({"replicas": 1, "strategy": {"canary": {"steps": steps}},
        "template": {"spec": {"containers": [{"name": "canary-demo", "image": "argoproj/rollouts-demo:yellow"}]}}});
    let mut live = applied.clone();
    live["replicas"] = json!(2);
    live["template"]["spec"]["containers"][0]["image"] = json!("argoproj/rollouts-demo:blue");
    c.replace("rollouts", canary_demo_rollout(&applied, live, &paused_at));
    let req = Request { target: Some("application/canary-demo".into()), all: false, namespace: "argocd".into() };
    let mut out = Vec::new();
    let outcome = run(&c, &req, None, false, 1_800_000_000, &mut out).await;
    let text = String::from_utf8(out).unwrap();
    assert_eq!(outcome.exit_code(), 1, "{outcome:?} {text}");
    assert_eq!(
        text,
        "explain application/canary-demo · 2 findings\n\
         \n\
         Application/canary-demo is OutOfSync and Progressing (revision 4e8c844)\n\
         \n\
         Owner / rollout\n\
         ! 1 resource OutOfSync\n\
         \x20 Rollout canary-demo/canary-demo\n\
         \x20 auto-sync is on without self-heal: changes made outside git stay until the next git change\n\
         ! Rollout canary-demo/canary-demo paused at step 1/8 (20%), until promoted\n\
         \x20 paused 5m ago\n\
         i canary-demo: 2 fields changed outside git (replicas, image)\n"
    );
}

#[tokio::test]
async fn explain_an_application_says_where_its_rollout_is_paused() {
    let c = canary_demo_cluster();
    let req = Request { target: Some("application/canary-demo".into()), all: false, namespace: "argocd".into() };
    let mut out = Vec::new();
    let outcome = run(&c, &req, None, false, 1_800_000_000, &mut out).await;
    let text = String::from_utf8(out).unwrap();
    assert_eq!(outcome.exit_code(), 1, "{outcome:?} {text}");
    assert_eq!(
        text,
        "explain application/canary-demo · 2 findings\n\
         \n\
         Application/canary-demo is OutOfSync and Progressing (revision 4e8c844)\n\
         \n\
         Owner / rollout\n\
         ! 1 resource OutOfSync\n\
         \x20 Rollout canary-demo/canary-demo\n\
         \x20 auto-sync is on without self-heal: changes made outside git stay until the next git change\n\
         ! Rollout canary-demo/canary-demo paused at step 1/8 (20%), until promoted\n\
         \x20 paused 5m ago\n"
    );
}

#[tokio::test]
async fn explain_a_healthy_application_with_a_progressing_rollout_has_no_problems_and_a_note() {
    let c = canary_demo_cluster();
    let finished = k8s_openapi::jiff::Timestamp::from_second(1_800_000_000 - 300).unwrap().to_string();
    c.replace(
        "applications",
        obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": {"name": "canary-demo", "namespace": "argocd", "uid": "uid-canary-demo"},
            "spec": {"source": {"path": "canary", "targetRevision": "HEAD", "repoURL": "https://example.com/r.git"},
                "syncPolicy": {"automated": {"selfHeal": true}}},
            "status": {"health": {"status": "Healthy"},
                "operationState": {"phase": "Succeeded", "startedAt": finished, "finishedAt": finished},
                "resources": [
                    {"group": "argoproj.io", "health": {"status": "Progressing"},
                     "kind": "Rollout", "name": "canary-demo", "namespace": "canary-demo",
                     "status": "Synced", "version": "v1alpha1"}],
                "sync": {"revision": "4e8c8441d2b0a6c3f5e7d9b1a3c5e7f9a1b3c5d7", "status": "Synced"}}})),
    );
    let steps: Vec<serde_json::Value> = (0..8)
        .map(|i| if i % 2 == 0 { json!({"setWeight": 20 * (i / 2 + 1)}) } else { json!({"pause": {}}) })
        .collect();
    c.replace(
        "rollouts",
        obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Rollout",
            "metadata": {"name": "canary-demo", "namespace": "canary-demo", "uid": "uid-rollout"},
            "spec": {"replicas": 1, "strategy": {"canary": {"steps": steps}}},
            "status": {"phase": "Progressing", "currentStepIndex": 2}})),
    );
    let req = Request { target: Some("application/canary-demo".into()), all: false, namespace: "argocd".into() };
    let mut out = Vec::new();
    let outcome = run(&c, &req, None, false, 1_800_000_000, &mut out).await;
    let text = String::from_utf8(out).unwrap();
    assert_eq!(outcome.exit_code(), 0, "{outcome:?} {text}");
    assert_eq!(
        text,
        "explain application/canary-demo · no findings\n\
         \n\
         Application/canary-demo is Synced and Healthy (revision 4e8c844)\n\
         \n\
         i No problems found\n\
         i last sync Succeeded 5m ago at 4e8c844\n\
         Owner / rollout\n\
         i Rollout canary-demo/canary-demo at canary step 2/8 (20%)\n"
    );
}

/// The dev cluster's broken Deployment, after an image change: two ReplicaSets.
#[tokio::test]
async fn explain_a_broken_deployment_names_its_last_change_and_the_one_before() {
    let c = degraded_app_cluster();
    let at = |ago: i64| k8s_openapi::jiff::Timestamp::from_second(1_800_000_000 - ago).unwrap().to_string();
    for (hash, revision, ago, image) in
        [("7d9c5b8f4", "1", 3 * 3600, "nginx:1.27.2"), ("58b45f7d66", "2", 720, "nginx:does-not-exist-k9srs")]
    {
        c.insert(
            "replicasets",
            obj(json!({"apiVersion": "apps/v1", "kind": "ReplicaSet",
                "metadata": {"name": format!("kustomize-guestbook-ui-{hash}"), "namespace": "degraded",
                    "uid": format!("uid-rs-{hash}"), "creationTimestamp": at(ago),
                    "labels": {"app": "guestbook-ui", "pod-template-hash": hash},
                    "annotations": {"deployment.kubernetes.io/revision": revision},
                    "ownerReferences": [{"apiVersion": "apps/v1", "kind": "Deployment",
                        "name": "kustomize-guestbook-ui", "uid": "uid-deploy", "controller": true}]},
                "spec": {"replicas": 1, "template": {"spec": {"containers": [
                    {"name": "guestbook-ui", "image": image}]}}},
                "status": {"replicas": 1}})),
        );
    }
    let req =
        Request { target: Some("deploy/kustomize-guestbook-ui".into()), all: false, namespace: "degraded".into() };
    let mut out = Vec::new();
    let outcome = run(&c, &req, None, false, 1_800_000_000, &mut out).await;
    let text = String::from_utf8(out).unwrap();
    assert_eq!(outcome.exit_code(), 1, "{outcome:?} {text}");
    assert_eq!(
        text,
        "explain deployment/kustomize-guestbook-ui · 3 findings\n\
         \n\
         Deployment/kustomize-guestbook-ui is Stalled (0/1)\n\
         \n\
         Containers\n\
         ✗ kustomize-guestbook-ui-58b45f7d66-r89qf: guestbook-ui: image can't be pulled\n\
         \x20 Back-off pulling image \"nginx:does-not-exist-k9srs\": not found\n\
         Owner / rollout\n\
         ✗ rollout stuck\n\
         \x20 ReplicaSet \"kustomize-guestbook-ui-58b45f7d66\" has timed out progressing.\n\
         ! 1 of 1 replicas unavailable\n\
         i last change: revision 2 (nginx:does-not-exist-k9srs), 12m ago; before: revision 1 (nginx:1.27.2)\n"
    );
}

/// A cluster serving Argo CD, with Deployment `shop/web` tracked as `instance` and the
/// self-healing app `guestbook` managing `shop/web`.
fn tracked_web_cluster(instance: &str) -> FakeCluster {
    let mut c = FakeCluster::new();
    c.kinds.push(crate::model::registry::ResourceKind {
        group: "argoproj.io".into(),
        version: "v1alpha1".into(),
        kind: "Application".into(),
        plural: "applications".into(),
        singular: "application".into(),
        short_names: vec!["app".into()],
        namespaced: true,
        verbs: vec!["get".into(), "list".into(), "watch".into()],
    });
    c.insert(
        "applications",
        obj(json!({"apiVersion": "argoproj.io/v1alpha1", "kind": "Application",
            "metadata": {"name": "guestbook", "namespace": "argocd"},
            "spec": {"syncPolicy": {"automated": {"prune": true, "selfHeal": true}}},
            "status": {"resources": [{"group": "apps", "version": "v1", "kind": "Deployment",
                "namespace": "shop", "name": "web"}]}})),
    );
    c.insert(
        "deployments",
        obj(json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop", "uid": "uid-web",
                "labels": {"app.kubernetes.io/instance": instance}},
            "spec": {"replicas": 0, "selector": {"matchLabels": {"app": "web"}}},
            "status": {}})),
    );
    c
}

#[tokio::test]
async fn explain_a_deployment_argo_cd_manages_says_so() {
    let c = tracked_web_cluster("guestbook");
    let req = Request { target: Some("deploy/web".into()), all: false, namespace: "shop".into() };
    let mut out = Vec::new();
    let outcome = run(&c, &req, None, false, 1_800_000_000, &mut out).await;
    let text = String::from_utf8(out).unwrap();
    assert_eq!(outcome.exit_code(), 0, "a note doesn't count: {text}");
    assert!(
        text.contains("i managed by Argo CD app guestbook (self-heal on): changes made here are undone within seconds"),
        "{text}"
    );
    // Review focus 1: a Helm release of the same label, no app listing it.
    let c = tracked_web_cluster("podinfo");
    let mut out = Vec::new();
    run(&c, &req, None, false, 1_800_000_000, &mut out).await;
    let text = String::from_utf8(out).unwrap();
    assert!(!text.contains("Argo CD"), "{text}");
}
