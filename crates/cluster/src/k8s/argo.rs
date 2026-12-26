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
    fn revisions_are_shortened_only_when_commits() {
        assert_eq!(short_revision("75e500a1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7"), "75e500a");
        assert_eq!(short_revision("v1.2.0"), "v1.2.0");
    }
}
