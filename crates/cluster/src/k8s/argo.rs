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

/// An app's resources from its status, and where they are when the
/// destination isn't this cluster.
pub fn resources(app: &Value) -> model::feed::AppResources {
    let dest = &app["spec"]["destination"];
    let server = s(dest, &["server"]);
    let name = s(dest, &["name"]);
    let here = matches!(server, "" | "https://kubernetes.default.svc")
        && matches!(name, "" | "in-cluster");
    let remote =
        (!here).then(|| if name.is_empty() { server.to_string() } else { name.to_string() });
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
    model::feed::AppResources { resources, remote }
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
