//! Argo CD Applications and Argo Rollouts, read from their objects: no
//! call to Argo CD's API server or to git.

use serde_json::Value;

/// Kinds whose rows k9s-rs formats itself, from the whole object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Custom {
    Applications,
    Rollouts,
}

impl Custom {
    pub fn of(group: &str, plural: &str) -> Option<Custom> {
        match (group, plural) {
            ("argoproj.io", "applications") => Some(Custom::Applications),
            ("argoproj.io", "rollouts") => Some(Custom::Rollouts),
            _ => None,
        }
    }

    pub fn columns(self) -> &'static [&'static str] {
        match self {
            Custom::Applications => {
                &["NAME", "SYNC", "HEALTH", "REVISION", "AUTO-SYNC", "LAST SYNC", "MESSAGE", "AGE"]
            }
            Custom::Rollouts => {
                &["NAME", "STRATEGY", "STATUS", "STEP", "WEIGHT", "READY", "IMAGE", "AGE"]
            }
        }
    }

    /// The cells, AGE left empty (drawn from the creation time).
    pub fn cells(self, object: &Value) -> Vec<String> {
        match self {
            Custom::Applications => app_cells(object),
            Custom::Rollouts => rollout_cells(object),
        }
    }

    /// The namespace an app deploys into, when that is on this cluster.
    pub fn deploys_to(self, object: &Value) -> Option<String> {
        if self != Custom::Applications || remote(object).is_some() {
            return None;
        }
        Some(s(object, &["spec", "destination", "namespace"]).to_string()).filter(|n| !n.is_empty())
    }
}

fn s<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    path.iter().fold(v, |v, k| &v[*k]).as_str().unwrap_or("")
}

fn or_dash(s: &str) -> String {
    if s.is_empty() { "-".into() } else { s.to_string() }
}

/// A commit's first 7, a tag or chart version as is; a multi-source app's
/// first, then `+N`.
pub fn short_revision(rev: &str) -> String {
    let hex = rev.len() >= 40 && rev.chars().all(|c| c.is_ascii_hexdigit());
    if hex { rev[..7].to_string() } else { rev.to_string() }
}

fn app_revision(o: &Value) -> String {
    let sync = &o["status"]["sync"];
    if let Some(revs) = sync["revisions"].as_array().filter(|r| !r.is_empty()) {
        let first = short_revision(revs[0].as_str().unwrap_or_default());
        return if revs.len() > 1 { format!("{first} +{}", revs.len() - 1) } else { first };
    }
    or_dash(&short_revision(s(sync, &["revision"])))
}

/// `on`, `on+prune`, `on+prune+heal`, `on+heal` or `off`.
pub fn auto_sync(o: &Value) -> String {
    let auto = &o["spec"]["syncPolicy"]["automated"];
    if !auto.is_object() || auto["enabled"] == false {
        return "off".into();
    }
    let mut out = "on".to_string();
    if auto["prune"] == true {
        out.push_str("+prune");
    }
    if auto["selfHeal"] == true {
        out.push_str("+heal");
    }
    out
}

fn app_cells(o: &Value) -> Vec<String> {
    let status = &o["status"];
    let op = &status["operationState"];
    let message = if s(op, &["phase"]) == "Failed" || s(op, &["phase"]) == "Error" {
        s(op, &["message"]).to_string()
    } else {
        // The first condition says what is wrong, else the last sync's message.
        status["conditions"]
            .as_array()
            .and_then(|c| c.first())
            .map(|c| s(c, &["message"]).to_string())
            .unwrap_or_else(|| s(op, &["message"]).to_string())
    };
    vec![
        s(o, &["metadata", "name"]).to_string(),
        or_dash(s(status, &["sync", "status"])),
        or_dash(s(status, &["health", "status"])),
        app_revision(o),
        auto_sync(o),
        or_dash(s(op, &["phase"])),
        message.lines().next().unwrap_or_default().to_string(),
        String::new(),
    ]
}

/// The step a canary is at, as `n/total`, and its weight.
pub fn canary_progress(o: &Value) -> Option<(String, String)> {
    let steps = o["spec"]["strategy"]["canary"]["steps"].as_array()?;
    let index = o["status"]["currentStepIndex"].as_u64().unwrap_or(0) as usize;
    let weight = o["status"]["canary"]["weights"]["canary"]["weight"]
        .as_u64()
        .or_else(|| {
            // Without traffic routing: the weight of the last setWeight step reached.
            steps[..index.min(steps.len())].iter().rev().find_map(|s| s["setWeight"].as_u64())
        })
        .unwrap_or(if index >= steps.len() { 100 } else { 0 });
    Some((format!("{}/{}", index.min(steps.len()), steps.len()), format!("{weight}%")))
}

fn rollout_cells(o: &Value) -> Vec<String> {
    let status = &o["status"];
    let strategy =
        if o["spec"]["strategy"]["blueGreen"].is_object() { "BlueGreen" } else { "Canary" };
    let (step, weight) = canary_progress(o).unwrap_or_else(|| ("-".into(), "-".into()));
    let phase = match s(status, &["phase"]) {
        "" if status["abort"] == true => "Degraded",
        "" if o["spec"]["paused"] == true
            || status["pauseConditions"].as_array().is_some_and(|p| !p.is_empty()) =>
        {
            "Paused"
        }
        "" => "Progressing",
        p => p,
    };
    let phase = if status["abort"] == true && phase != "Degraded" { "Degraded" } else { phase };
    let want = o["spec"]["replicas"].as_i64().unwrap_or(1);
    let ready = status["readyReplicas"].as_i64().unwrap_or(0);
    let image = o["spec"]["template"]["spec"]["containers"]
        .as_array()
        .and_then(|c| c.first())
        .map(|c| s(c, &["image"]).to_string())
        .unwrap_or_default();
    vec![
        s(o, &["metadata", "name"]).to_string(),
        strategy.into(),
        phase.into(),
        step,
        weight,
        format!("{ready}/{want}"),
        image,
        String::new(),
    ]
}

/// The cluster an app deploys to, when it isn't this one.
fn remote(app: &Value) -> Option<String> {
    let dest = &app["spec"]["destination"];
    let server = s(dest, &["server"]);
    let name = s(dest, &["name"]);
    let here = matches!(server, "" | "https://kubernetes.default.svc")
        && matches!(name, "" | "in-cluster");
    (!here).then(|| if name.is_empty() { server.to_string() } else { name.to_string() })
}

/// An app's resources from its status, and where they are when the
/// destination isn't this cluster.
pub fn resources(app: &Value) -> model::feed::AppResources {
    let resources = app["status"]["resources"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| model::feed::AppResource {
            group: s(r, &["group"]).to_string(),
            kind: s(r, &["kind"]).to_string(),
            namespace: r["namespace"].as_str().filter(|n| !n.is_empty()).map(String::from),
            name: s(r, &["name"]).to_string(),
            sync: or_dash(s(r, &["status"])),
            health: or_dash(s(r, &["health", "status"])),
            message: s(r, &["health", "message"]).to_string(),
        })
        .collect();
    model::feed::AppResources { resources, remote: remote(app) }
}

/// What the app deployed, newest first, from `status.history`.
pub fn history(app: &Value) -> Vec<model::feed::ArgoDeploy> {
    let time =
        |v: &Value| v.as_str()?.parse::<k8s_openapi::jiff::Timestamp>().ok().map(|t| t.as_second());
    let synced_to = s(app, &["status", "sync", "revision"]).to_string();
    let mut out: Vec<model::feed::ArgoDeploy> = app["status"]["history"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|h| {
            let revisions: Vec<String> = match h["revisions"].as_array().filter(|r| !r.is_empty()) {
                Some(revs) => revs.iter().filter_map(|r| r.as_str().map(String::from)).collect(),
                None => vec![s(h, &["revision"]).to_string()],
            };
            let source = if h["source"].is_object() {
                h["source"].clone()
            } else {
                h["sources"].as_array().and_then(|s| s.first()).cloned().unwrap_or_default()
            };
            let what = [s(&source, &["path"]), s(&source, &["chart"])]
                .into_iter()
                .find(|w| !w.is_empty())
                .unwrap_or("");
            let target = s(&source, &["targetRevision"]);
            let by = &h["initiatedBy"];
            let by = if by["automated"] == true {
                "automated".to_string()
            } else {
                or_dash(s(by, &["username"]))
            };
            let deployed = time(&h["deployedAt"]);
            let took = deployed.zip(time(&h["deployStartedAt"])).map(|(end, start)| end - start);
            model::feed::ArgoDeploy {
                id: h["id"].as_i64().unwrap_or(0),
                revisions,
                deployed,
                by,
                took,
                source: format!("{} @ {}", or_dash(what), or_dash(target)),
                repo: s(&source, &["repoURL"]).to_string(),
                chart: !s(&source, &["chart"]).is_empty(),
                synced: false,
            }
        })
        .collect();
    out.sort_by_key(|d| std::cmp::Reverse(d.id));
    if let Some(newest) = out.first_mut()
        && newest.revisions.first() == Some(&synced_to)
    {
        newest.synced = true;
    }
    out
}

/// `canary step 1/4 · 20% · CanaryPauseStep`.
pub fn rollout_progress(rollout: &Value) -> String {
    let mut parts = Vec::new();
    if let Some((step, weight)) = canary_progress(rollout) {
        parts.push(format!("canary step {step}"));
        parts.push(weight);
    } else if rollout["spec"]["strategy"]["blueGreen"].is_object() {
        parts.push("blue-green".into());
    }
    let reason = rollout["status"]["pauseConditions"]
        .as_array()
        .and_then(|p| p.first())
        .map(|p| s(p, &["reason"]).to_string())
        .filter(|r| !r.is_empty())
        .or_else(|| {
            rollout["status"]["message"].as_str().map(String::from).filter(|m| !m.is_empty())
        });
    parts.extend(reason);
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_app_row_reads_its_status() {
        let app = json!({
            "metadata": {"name": "guestbook"},
            "spec": {"syncPolicy": {"automated": {"prune": true, "selfHeal": true}}},
            "status": {
                "sync": {"status": "OutOfSync", "revision": "75e500a1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7"},
                "health": {"status": "Degraded"},
                "operationState": {"phase": "Failed", "message": "one or more objects failed to apply\nmore"}
            }
        });
        assert_eq!(
            app_cells(&app),
            [
                "guestbook",
                "OutOfSync",
                "Degraded",
                "75e500a",
                "on+prune+heal",
                "Failed",
                "one or more objects failed to apply",
                ""
            ]
        );
        let bare = json!({"metadata": {"name": "x"}});
        assert_eq!(app_cells(&bare)[1..6], ["-", "-", "-", "off", "-"]);
    }

    #[test]
    fn a_rollout_row_reads_its_step_and_weight() {
        let ro = json!({
            "metadata": {"name": "web"},
            "spec": {"replicas": 4, "strategy": {"canary": {"steps": [{"setWeight": 20}, {"pause": {}}, {"setWeight": 50}, {"pause": {}}]}},
                     "template": {"spec": {"containers": [{"image": "web:2"}]}}},
            "status": {"phase": "Paused", "currentStepIndex": 1, "readyReplicas": 4}
        });
        assert_eq!(
            rollout_cells(&ro),
            ["web", "Canary", "Paused", "1/4", "20%", "4/4", "web:2", ""]
        );
        let mut aborted = ro.clone();
        aborted["status"]["abort"] = true.into();
        aborted["status"]["phase"] = "".into();
        assert_eq!(rollout_cells(&aborted)[2], "Degraded");
    }

    #[test]
    fn resources_come_from_the_status_and_say_where_they_are() {
        let app = json!({
            "spec": {"destination": {"server": "https://kubernetes.default.svc", "namespace": "shop"}},
            "status": {"resources": [
                {"kind": "Deployment", "group": "apps", "namespace": "shop", "name": "web", "status": "Synced", "health": {"status": "Healthy"}},
                {"kind": "ClusterRole", "group": "rbac.authorization.k8s.io", "name": "reader", "status": "OutOfSync"}
            ]}
        });
        let r = resources(&app);
        assert_eq!(r.remote, None);
        assert_eq!(
            (r.resources[0].kind.as_str(), r.resources[0].health.as_str()),
            ("Deployment", "Healthy")
        );
        assert_eq!((r.resources[1].namespace.clone(), r.resources[1].health.as_str()), (None, "-"));
        let remote = json!({"spec": {"destination": {"name": "prod-eu"}}});
        assert_eq!(resources(&remote).remote.as_deref(), Some("prod-eu"));
    }

    #[test]
    fn a_rollouts_progress_reads_as_its_step_weight_and_reason() {
        let ro = json!({
            "spec": {"strategy": {"canary": {"steps": [{"setWeight": 20}, {"pause": {}}, {"setWeight": 50}]}}},
            "status": {"currentStepIndex": 1, "pauseConditions": [{"reason": "CanaryPauseStep"}]}
        });
        assert_eq!(rollout_progress(&ro), "canary step 1/3 · 20% · CanaryPauseStep");
    }

    #[test]
    fn history_is_newest_first_with_who_and_how_long() {
        let app = json!({"status": {
            "sync": {"revision": "bbb"},
            "history": [
                {"id": 1, "revision": "aaa", "deployedAt": "2026-12-26T08:00:00Z", "deployStartedAt": "2026-12-26T07:59:40Z",
                 "initiatedBy": {"automated": true}, "source": {"repoURL": "r", "path": "apps/web", "targetRevision": "main"}},
                {"id": 2, "revision": "bbb", "deployedAt": "2026-12-26T10:00:00Z", "initiatedBy": {"username": "admin"},
                 "source": {"repoURL": "r", "chart": "web", "targetRevision": "1.2.0"}}
            ]
        }});
        let h = history(&app);
        assert_eq!((h[0].id, h[0].by.as_str(), h[0].synced, h[0].chart), (2, "admin", true, true));
        assert_eq!(h[0].source, "web @ 1.2.0");
        assert_eq!(
            (h[1].by.as_str(), h[1].took, h[1].source.as_str()),
            ("automated", Some(20), "apps/web @ main")
        );
    }

    #[test]
    fn revisions_are_shortened_only_when_commits() {
        assert_eq!(short_revision("75e500a1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7"), "75e500a");
        assert_eq!(short_revision("v1.2.0"), "v1.2.0");
    }
}

/// The app an object's tracking names: the `argocd.argoproj.io/tracking-id`
/// annotation (`app:group/Kind:ns/name`, `ns_app` for apps elsewhere), else
/// the `app.kubernetes.io/instance` label (which Helm sets too, so the app
/// must also list the object). Pods never are: their owners are.
pub fn tracked_app(object: &Value) -> Option<(Option<String>, String)> {
    if s(object, &["kind"]) == "Pod" {
        return None;
    }
    let meta = &object["metadata"];
    let name = meta["annotations"]["argocd.argoproj.io/tracking-id"]
        .as_str()
        .and_then(|t| t.split(':').next())
        .or_else(|| meta["labels"]["app.kubernetes.io/instance"].as_str())?;
    Some(match name.split_once('_') {
        Some((ns, app)) => (Some(ns.to_string()), app.to_string()),
        None => (None, name.to_string()),
    })
}

/// Whether `app` (in this cluster) lists the object among its resources,
/// and whether it self-heals.
pub fn manages(app: &Value, object: &Value) -> Option<model::feed::ManagedBy> {
    let list = resources(app);
    if list.remote.is_some() {
        return None;
    }
    let api = s(object, &["apiVersion"]);
    let group = api.split_once('/').map_or("", |(g, _)| g);
    let listed = list.resources.iter().any(|r| {
        r.kind == s(object, &["kind"])
            && r.group == group
            && r.name == s(object, &["metadata", "name"])
            && r.namespace.as_deref() == object["metadata"]["namespace"].as_str()
    });
    listed.then(|| model::feed::ManagedBy {
        app: s(app, &["metadata", "name"]).to_string(),
        self_heal: auto_sync(app).contains("heal"),
    })
}

/// The merge patch for an app operation, or why it doesn't apply.
pub fn app_patch(app: &Value, op: model::feed::ArgoOp) -> Result<Value, String> {
    use model::feed::ArgoOp;
    let name = s(app, &["metadata", "name"]);
    let running =
        app["operation"].is_object() || s(app, &["status", "operationState", "phase"]) == "Running";
    let version = app["metadata"]["resourceVersion"].clone();
    let refresh = |kind: &str| serde_json::json!({"metadata": {"resourceVersion": version, "annotations": {"argocd.argoproj.io/refresh": kind}}});
    match op {
        ArgoOp::Refresh => Ok(refresh("normal")),
        ArgoOp::HardRefresh => Ok(refresh("hard")),
        ArgoOp::Sync => {
            if running {
                return Err(format!("an operation is already running on {name}"));
            }
            let spec = &app["spec"];
            let mut sync = serde_json::json!({});
            if let Some(sources) = spec["sources"].as_array().filter(|s| !s.is_empty()) {
                // Each source's target, in order; one without is left to Argo CD's default.
                let revisions: Vec<Value> = sources
                    .iter()
                    .map(|src| Value::String(s(src, &["targetRevision"]).to_string()))
                    .collect();
                sync["revisions"] = revisions.into();
            } else if !s(spec, &["source", "targetRevision"]).is_empty() {
                sync["revision"] = s(spec, &["source", "targetRevision"]).into();
            }
            let policy = &spec["syncPolicy"];
            sync["prune"] = (policy["automated"]["prune"] == true).into();
            if policy["syncOptions"].is_array() {
                sync["syncOptions"] = policy["syncOptions"].clone();
            }
            let mut operation =
                serde_json::json!({"initiatedBy": {"username": "k9s-rs"}, "sync": sync});
            if policy["retry"].is_object() {
                operation["retry"] = policy["retry"].clone();
            }
            Ok(
                serde_json::json!({"metadata": {"resourceVersion": version}, "operation": operation}),
            )
        }
        ArgoOp::Terminate => {
            if !running {
                return Err(format!("no operation is running on {name}"));
            }
            Ok(
                serde_json::json!({"metadata": {"resourceVersion": version}, "status": {"operationState": {"phase": "Terminating"}}}),
            )
        }
        _ => Err("not an app operation".into()),
    }
}

/// The merge patch for a Rollout operation (spec and status parts), or why
/// it doesn't apply.
pub fn rollout_patch(
    ro: &Value,
    op: model::feed::ArgoOp,
) -> Result<(Option<Value>, Value), String> {
    use model::feed::ArgoOp;
    let name = s(ro, &["metadata", "name"]);
    let st = &ro["status"];
    let aborted = st["abort"] == true;
    let paused_by_hand = ro["spec"]["paused"] == true;
    let paused = paused_by_hand
        || st["pauseConditions"].as_array().is_some_and(|p| !p.is_empty())
        || s(st, &["phase"]) == "Paused";
    let updating = paused
        || s(st, &["phase"]) == "Progressing"
        || st["currentStepIndex"].as_u64().is_some_and(|i| {
            ro["spec"]["strategy"]["canary"]["steps"]
                .as_array()
                .is_some_and(|steps| (i as usize) < steps.len())
        });
    match op {
        ArgoOp::Promote | ArgoOp::FullPromote if aborted => {
            Err(format!("{name} is aborted; retry it first"))
        }
        ArgoOp::Promote if !paused => Err(format!("{name} isn't paused")),
        ArgoOp::Promote => {
            let spec = paused_by_hand.then(|| serde_json::json!({"spec": {"paused": false}}));
            Ok((spec, serde_json::json!({"status": {"pauseConditions": null}})))
        }
        ArgoOp::FullPromote if !updating => Err(format!("{name} has no update to promote")),
        ArgoOp::FullPromote => Ok((None, serde_json::json!({"status": {"promoteFull": true}}))),
        ArgoOp::Abort if aborted => Err(format!("{name} is aborted already")),
        ArgoOp::Abort if !updating => Err(format!("{name} has no update to abort")),
        ArgoOp::Abort => Ok((None, serde_json::json!({"status": {"abort": true}}))),
        ArgoOp::Retry if !aborted => Err(format!("{name} isn't aborted")),
        ArgoOp::Retry => Ok((None, serde_json::json!({"status": {"abort": false}}))),
        _ => Err("not a rollout operation".into()),
    }
}

/// What the request reads as afterwards.
pub fn op_message(op: model::feed::ArgoOp, name: &str, ro: Option<&Value>) -> String {
    use model::feed::ArgoOp;
    match op {
        ArgoOp::Refresh => format!("Asked Argo CD to refresh {name}"),
        ArgoOp::HardRefresh => format!("Asked Argo CD to hard-refresh {name}"),
        ArgoOp::Sync => format!("Sync of {name} requested"),
        ArgoOp::Terminate => format!("Asked Argo CD to terminate the sync of {name}"),
        ArgoOp::Promote => match ro.and_then(canary_progress) {
            Some((step, weight)) => format!("Promoted {name} past step {step} ({weight})"),
            None => format!("Promoted {name}"),
        },
        ArgoOp::FullPromote => format!("Fully promoted {name}: all traffic to the new version"),
        ArgoOp::Abort => format!("Aborted {name}: traffic back to the stable version"),
        ArgoOp::Retry => format!("Retrying {name}"),
    }
}

/// One field Argo CD set whose live value differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    /// `spec.template.spec.containers[name=web].image`.
    pub path: String,
    pub applied: String,
    pub live: String,
}

const RECORD: &str = "kubectl.kubernetes.io/last-applied-configuration";

/// What changed outside git: the fields in Argo CD's apply record whose
/// live value differs, skipping JSON pointers the app ignores. `Err` says
/// why there is nothing to compare.
pub fn drift(live: &Value, ignore: &[String]) -> Result<Vec<Change>, String> {
    let record = live["metadata"]["annotations"][RECORD]
        .as_str()
        .ok_or("no apply record on it (server-side apply or Replace): nothing to compare")?;
    let applied: Value =
        serde_json::from_str(record).map_err(|_| "its apply record doesn't parse".to_string())?;
    let mut out = Vec::new();
    walk(&applied, live, "", "", ignore, &mut out);
    Ok(out)
}

/// `path` is shown; `pointer` is the JSON pointer matched against ignores.
fn walk(
    applied: &Value,
    live: &Value,
    path: &str,
    pointer: &str,
    ignore: &[String],
    out: &mut Vec<Change>,
) {
    if ignore.iter().any(|i| pointer == i || pointer.starts_with(&format!("{i}/"))) {
        return;
    }
    match applied {
        Value::Object(map) => {
            for (k, v) in map {
                if path.is_empty() && matches!(k.as_str(), "status" | "apiVersion" | "kind") {
                    continue;
                }
                if path == "metadata" && k == "annotations" {
                    // Argo CD's own and the record itself aren't drift.
                    let mut v = v.clone();
                    if let Some(m) = v.as_object_mut() {
                        m.remove(RECORD);
                        m.remove("argocd.argoproj.io/tracking-id");
                    }
                    walk(
                        &v,
                        &live[k],
                        &join(path, k),
                        &format!("{pointer}/{}", escape(k)),
                        ignore,
                        out,
                    );
                    continue;
                }
                let child_path = join(path, k);
                walk(
                    v,
                    &live[k.as_str()],
                    &child_path,
                    &format!("{pointer}/{}", escape(k)),
                    ignore,
                    out,
                );
            }
        }
        Value::Array(items) if items.iter().all(|i| i["name"].is_string()) && !items.is_empty() => {
            // Lists of named things: matched by name, whatever their order.
            for item in items {
                let name = item["name"].as_str().unwrap_or_default();
                let (index, found) = live
                    .as_array()
                    .and_then(|l| {
                        l.iter().enumerate().find(|(_, x)| x["name"].as_str() == Some(name))
                    })
                    .map_or((0, &Value::Null), |(i, x)| (i, x));
                if found.is_null() {
                    out.push(Change {
                        path: format!("{path}[name={name}]"),
                        applied: show(item),
                        live: "(none)".into(),
                    });
                    continue;
                }
                walk(
                    item,
                    found,
                    &format!("{path}[name={name}]"),
                    &format!("{pointer}/{index}"),
                    ignore,
                    out,
                );
            }
        }
        _ => {
            if !same(applied, live, path) {
                out.push(Change {
                    path: path.to_string(),
                    applied: show(applied),
                    live: show(live),
                });
            }
        }
    }
}

/// Equal, or the same quantity (`500m` and `0.5`, `1Gi` and `1024Mi`).
fn same(applied: &Value, live: &Value, path: &str) -> bool {
    if applied == live {
        return true;
    }
    let (Some(a), Some(l)) = (scalar(applied), scalar(live)) else { return false };
    if a == l {
        return true;
    }
    if path.contains("resources.") {
        if let (Some(x), Some(y)) = (super::quantity::cpu(&a), super::quantity::cpu(&l)) {
            return (x - y).abs() < 1e-9;
        }
        if let (Some(x), Some(y)) = (super::quantity::bytes(&a), super::quantity::bytes(&l)) {
            return (x - y).abs() < 0.5;
        }
    }
    false
}

fn scalar(v: &Value) -> Option<String> {
    match v {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn show(v: &Value) -> String {
    match v {
        Value::Null => "(none)".into(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn join(path: &str, key: &str) -> String {
    if path.is_empty() { key.to_string() } else { format!("{path}.{key}") }
}

fn escape(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

/// The JSON pointers an app's `ignoreDifferences` leave out for an object.
pub fn ignored(
    app: &Value,
    group: &str,
    kind: &str,
    namespace: Option<&str>,
    name: &str,
) -> Vec<String> {
    app["spec"]["ignoreDifferences"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| {
            s(d, &["group"]) == group
                && s(d, &["kind"]) == kind
                && (s(d, &["name"]).is_empty() || s(d, &["name"]) == name)
                && (s(d, &["namespace"]).is_empty() || Some(s(d, &["namespace"])) == namespace)
        })
        .flat_map(|d| d["jsonPointers"].as_array().cloned().unwrap_or_default())
        .filter_map(|p| p.as_str().map(String::from))
        .collect()
}

/// The drift document: a title with the count, then each field with what
/// Argo CD applied and what it is now. A Secret's values are never shown.
pub fn drift_lines(what: &str, secret: bool, result: Result<Vec<Change>, String>) -> Vec<String> {
    let changes = match result {
        Ok(changes) => changes,
        Err(why) => return vec![format!("drift: {what}"), String::new(), why],
    };
    let n = changes.len();
    let mut out = vec![format!(
        "drift: {what} · {n} field{} changed outside git",
        if n == 1 { "" } else { "s" }
    )];
    if changes.is_empty() {
        out.push(String::new());
        out.push("Nothing changed outside git: every field Argo CD set is as applied.".into());
    }
    for c in changes {
        out.push(String::new());
        out.push(c.path);
        if secret {
            out.push("   (a Secret: the values aren't shown)".into());
        } else {
            out.push(format!("-  {}      (what Argo CD applied)", c.applied));
            out.push(format!("+  {}      (live now)", c.live));
        }
    }
    out
}

#[cfg(test)]
mod managed_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_object_is_managed_when_tracked_and_listed() {
        let deploy = json!({"apiVersion": "apps/v1", "kind": "Deployment",
            "metadata": {"name": "web", "namespace": "shop", "annotations": {"argocd.argoproj.io/tracking-id": "shop-web:apps/Deployment:shop/web"}}});
        assert_eq!(tracked_app(&deploy), Some((None, "shop-web".into())));
        let app = json!({"metadata": {"name": "shop-web"}, "spec": {"syncPolicy": {"automated": {"selfHeal": true}}},
            "status": {"resources": [{"kind": "Deployment", "group": "apps", "namespace": "shop", "name": "web"}]}});
        let m = manages(&app, &deploy).unwrap();
        assert!(m.self_heal);
        assert_eq!(m.warning(false), "Argo CD app shop-web (self-heal) will undo this.");
        let other = json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "cart", "namespace": "shop",
            "labels": {"app.kubernetes.io/instance": "shop-web"}}});
        assert!(manages(&app, &other).is_none(), "the label alone says nothing");
        let pod = json!({"kind": "Pod", "metadata": {"labels": {"app.kubernetes.io/instance": "shop-web"}}});
        assert_eq!(tracked_app(&pod), None);
        let elsewhere = json!({"kind": "Service", "metadata": {"annotations": {"argocd.argoproj.io/tracking-id": "team_api:/Service:shop/api"}}});
        assert_eq!(tracked_app(&elsewhere), Some((Some("team".into()), "api".into())));
    }
}

#[cfg(test)]
mod op_tests {
    use super::*;
    use model::feed::ArgoOp;
    use serde_json::json;

    #[test]
    fn sync_targets_each_source_prunes_as_auto_sync_does_and_waits_for_running_ones() {
        let app = json!({"metadata": {"name": "web", "resourceVersion": "7"},
            "spec": {"source": {"targetRevision": "main"}, "syncPolicy": {"syncOptions": ["CreateNamespace=true"]}}});
        let p = app_patch(&app, ArgoOp::Sync).unwrap();
        assert_eq!(
            p["operation"]["sync"],
            json!({"revision": "main", "prune": false, "syncOptions": ["CreateNamespace=true"]})
        );
        assert_eq!(p["metadata"]["resourceVersion"], "7");
        let mut busy = app.clone();
        busy["status"] = json!({"operationState": {"phase": "Running"}});
        assert_eq!(
            app_patch(&busy, ArgoOp::Sync).unwrap_err(),
            "an operation is already running on web"
        );
        assert!(app_patch(&busy, ArgoOp::Terminate).is_ok());
        assert_eq!(
            app_patch(&app, ArgoOp::Terminate).unwrap_err(),
            "no operation is running on web"
        );
        assert_eq!(
            app_patch(&app, ArgoOp::HardRefresh).unwrap()["metadata"]["annotations"]["argocd.argoproj.io/refresh"],
            "hard"
        );
    }

    #[test]
    fn rollout_operations_are_refused_when_they_dont_apply() {
        let paused = json!({"metadata": {"name": "web"}, "spec": {"strategy": {"canary": {"steps": [{"pause": {}}]}}},
            "status": {"phase": "Paused", "currentStepIndex": 0, "pauseConditions": [{"reason": "CanaryPauseStep"}]}});
        assert_eq!(
            rollout_patch(&paused, ArgoOp::Promote).unwrap().1,
            json!({"status": {"pauseConditions": null}})
        );
        assert_eq!(rollout_patch(&paused, ArgoOp::Retry).unwrap_err(), "web isn't aborted");
        let healthy = json!({"metadata": {"name": "web"}, "status": {"phase": "Healthy"}});
        assert_eq!(rollout_patch(&healthy, ArgoOp::Promote).unwrap_err(), "web isn't paused");
        assert_eq!(
            rollout_patch(&healthy, ArgoOp::Abort).unwrap_err(),
            "web has no update to abort"
        );
        let aborted =
            json!({"metadata": {"name": "web"}, "status": {"abort": true, "phase": "Degraded"}});
        assert_eq!(
            rollout_patch(&aborted, ArgoOp::Promote).unwrap_err(),
            "web is aborted; retry it first"
        );
        assert_eq!(
            rollout_patch(&aborted, ArgoOp::Retry).unwrap().1,
            json!({"status": {"abort": false}})
        );
        let by_hand = json!({"metadata": {"name": "web"}, "spec": {"paused": true}, "status": {"phase": "Paused"}});
        assert_eq!(
            rollout_patch(&by_hand, ArgoOp::Promote).unwrap().0,
            Some(json!({"spec": {"paused": false}}))
        );
    }
}

#[cfg(test)]
mod drift_tests {
    use super::*;
    use serde_json::json;

    fn live(applied: Value, live_spec: Value) -> Value {
        json!({
            "metadata": {"name": "web", "annotations": {RECORD: applied.to_string(), "deployment.kubernetes.io/revision": "3"}},
            "spec": live_spec
        })
    }

    #[test]
    fn only_fields_argo_set_count_and_containers_match_by_name() {
        let applied = json!({"apiVersion": "apps/v1", "kind": "Deployment", "metadata": {"name": "web"},
        "spec": {"replicas": 2, "template": {"spec": {"containers": [
            {"name": "web", "image": "web:1", "resources": {"requests": {"cpu": "500m", "memory": "1Gi"}}},
            {"name": "side", "image": "side:1"}
        ]}}}});
        let now = live(
            applied,
            json!({"replicas": 5, "revisionHistoryLimit": 10, "template": {"spec": {"containers": [
                {"name": "side", "image": "side:1"},
                {"name": "web", "image": "nginx:1.27", "imagePullPolicy": "IfNotPresent", "resources": {"requests": {"cpu": "0.5", "memory": "1024Mi"}}}
            ]}}}),
        );
        let changes = drift(&now, &[]).unwrap();
        let paths: Vec<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        assert_eq!(paths, ["spec.replicas", "spec.template.spec.containers[name=web].image"]);
        assert_eq!(
            (changes[1].applied.as_str(), changes[1].live.as_str()),
            ("web:1", "nginx:1.27")
        );
        let ignoring = drift(&now, &["/spec/replicas".to_string()]).unwrap();
        assert_eq!(ignoring.len(), 1, "ignoreDifferences leaves replicas out");
    }

    #[test]
    fn without_a_record_there_is_nothing_to_compare() {
        assert!(drift(&json!({"metadata": {}}), &[]).unwrap_err().contains("nothing to compare"));
    }

    #[test]
    fn secret_values_are_never_shown() {
        let c = vec![Change {
            path: "data.password".into(),
            applied: "aHVudGVy".into(),
            live: "b3RoZXI=".into(),
        }];
        let lines = drift_lines("Secret shop/db", true, Ok(c));
        assert_eq!(lines[0], "drift: Secret shop/db · 1 field changed outside git");
        assert!(!lines.iter().any(|l| l.contains("aHVudGVy") || l.contains("b3RoZXI=")));
    }

    #[test]
    fn ignore_differences_are_matched_by_kind_and_name() {
        let app = json!({"spec": {"ignoreDifferences": [
            {"group": "apps", "kind": "Deployment", "jsonPointers": ["/spec/replicas"]},
            {"group": "", "kind": "ConfigMap", "name": "other", "jsonPointers": ["/data"]}
        ]}});
        assert_eq!(ignored(&app, "apps", "Deployment", Some("shop"), "web"), ["/spec/replicas"]);
        assert!(ignored(&app, "", "ConfigMap", Some("shop"), "web").is_empty());
    }
}
