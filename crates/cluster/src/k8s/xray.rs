//! `x`: how objects relate, as a tree. Pure: the cluster lists each kind
//! once per namespace and this links them.
//!
//! Down from a workload, pod or Service: ReplicaSets, pods, containers and
//! what each uses. Up from a Secret, ConfigMap, claim or ServiceAccount:
//! every workload and pod that uses it. Secrets are never listed: what a pod
//! references is shown by name.

use model::feed::XrayNode;
use model::health::Health;
use serde_json::Value;

/// The namespace's objects, one list per kind.
#[derive(Debug, Default)]
pub struct Lists {
    pub pods: Vec<Value>,
    pub replica_sets: Vec<Value>,
    pub services: Vec<Value>,
    pub deployments: Vec<Value>,
    pub stateful_sets: Vec<Value>,
    pub daemon_sets: Vec<Value>,
    pub jobs: Vec<Value>,
    pub cron_jobs: Vec<Value>,
}

pub fn tree(root: &Value, lists: &Lists) -> Vec<XrayNode> {
    let mut out = Vec::new();
    match kind(root) {
        "Secret" | "ConfigMap" | "PersistentVolumeClaim" | "ServiceAccount" => {
            up(root, lists, &mut out)
        }
        _ => down(root, lists, 0, &mut out),
    }
    out
}

// ----- down -----

fn down(o: &Value, lists: &Lists, depth: usize, out: &mut Vec<XrayNode>) {
    out.push(node(o, depth, None));
    match kind(o) {
        "Deployment" => {
            services_for(o, lists, depth + 1, out);
            let current = revision(o);
            let mut sets: Vec<&Value> = owned(o, &lists.replica_sets).collect();
            sets.sort_by_key(|rs| std::cmp::Reverse(revision(rs)));
            let mut old_empty = 0;
            for rs in sets {
                let replicas = rs["status"]["replicas"].as_i64().unwrap_or(0);
                let is_current = revision(rs) == current;
                if !is_current && replicas == 0 {
                    old_empty += 1;
                    continue;
                }
                let mut n = node(rs, depth + 1, None);
                n.info = format!("{} ({})", n.info, if is_current { "current" } else { "old" });
                out.push(n);
                for pod in owned(rs, &lists.pods) {
                    pod_tree(pod, depth + 2, out);
                }
            }
            if old_empty > 0 {
                out.push(XrayNode {
                    depth: depth + 1,
                    kind: String::new(),
                    name: format!(
                        "{old_empty} old ReplicaSet{}",
                        if old_empty == 1 { "" } else { "s" }
                    ),
                    namespace: None,
                    info: "scaled to 0".into(),
                    health: Health::Done,
                    how: None,
                });
            }
        }
        "StatefulSet" | "DaemonSet" | "ReplicaSet" | "Job" => {
            services_for(o, lists, depth + 1, out);
            for pod in owned(o, &lists.pods) {
                pod_tree(pod, depth + 1, out);
            }
        }
        "CronJob" => {
            let mut jobs: Vec<&Value> = owned(o, &lists.jobs).collect();
            jobs.sort_by_key(|j| {
                std::cmp::Reverse(j["metadata"]["creationTimestamp"].as_str().map(String::from))
            });
            for job in jobs {
                out.push(node(job, depth + 1, None));
                for pod in owned(job, &lists.pods) {
                    pod_tree(pod, depth + 2, out);
                }
            }
        }
        "Pod" => {
            out.pop();
            pod_tree(o, depth, out);
        }
        "Service" => {
            let selector = o["spec"]["selector"].as_object();
            for pod in lists.pods.iter().filter(|p| {
                selector.is_some_and(|s| !s.is_empty() && matches(s, &p["metadata"]["labels"]))
            }) {
                pod_tree(pod, depth + 1, out);
            }
        }
        _ => {}
    }
}

/// Services selecting the workload's pods, by its pod template's labels.
fn services_for(o: &Value, lists: &Lists, depth: usize, out: &mut Vec<XrayNode>) {
    let labels = &o["spec"]["template"]["metadata"]["labels"];
    for svc in &lists.services {
        if let Some(selector) = svc["spec"]["selector"].as_object()
            && !selector.is_empty()
            && matches(selector, labels)
        {
            out.push(node(svc, depth, None));
        }
    }
}

/// A pod, its containers and what each uses, then what the pod uses.
fn pod_tree(pod: &Value, depth: usize, out: &mut Vec<XrayNode>) {
    out.push(node(pod, depth, None));
    let ns = namespace(pod);
    let spec = &pod["spec"];
    let statuses: Vec<&Value> = ["initContainerStatuses", "containerStatuses"]
        .iter()
        .flat_map(|k| pod["status"][*k].as_array().into_iter().flatten())
        .collect();
    for (init, key) in [(true, "initContainers"), (false, "containers")] {
        for c in arr(spec, key) {
            let name = str_of(c, "name");
            let status = statuses.iter().find(|s| str_of(s, "name") == name);
            let (state, health) = container_state(status.copied());
            let label = if init { "Init container" } else { "Container" };
            out.push(XrayNode {
                depth: depth + 1,
                kind: label.into(),
                name: name.into(),
                namespace: ns.clone(),
                info: state,
                health,
                how: None,
            });
            for (kind, name, how) in container_uses(c) {
                out.push(uses(depth + 2, kind, name, &ns, how));
            }
        }
    }
    let mut pod_uses: Vec<(&str, String, &str)> = Vec::new();
    for v in arr(spec, "volumes") {
        for (kind, name) in volume_refs(v) {
            pod_uses.push((kind, name, "volume"));
        }
    }
    let sa = spec["serviceAccountName"].as_str().unwrap_or("default");
    pod_uses.push(("ServiceAccount", sa.into(), "serviceAccount"));
    for s in arr(spec, "imagePullSecrets") {
        pod_uses.push(("Secret", str_of(s, "name").into(), "imagePullSecrets"));
    }
    for (kind, name, how) in pod_uses {
        out.push(uses(depth + 1, kind, name, &ns, how));
    }
}

/// ConfigMaps and Secrets a container takes from `env` and `envFrom`.
fn container_uses(c: &Value) -> Vec<(&'static str, String, &'static str)> {
    let mut out = Vec::new();
    for e in arr(c, "env") {
        let from = &e["valueFrom"];
        if let Some(n) = from["secretKeyRef"]["name"].as_str() {
            out.push(("Secret", n.to_string(), "env"));
        }
        if let Some(n) = from["configMapKeyRef"]["name"].as_str() {
            out.push(("ConfigMap", n.to_string(), "env"));
        }
    }
    for e in arr(c, "envFrom") {
        if let Some(n) = e["secretRef"]["name"].as_str() {
            out.push(("Secret", n.to_string(), "envFrom"));
        }
        if let Some(n) = e["configMapRef"]["name"].as_str() {
            out.push(("ConfigMap", n.to_string(), "envFrom"));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// What a volume mounts: a ConfigMap, Secret or claim, projected ones too.
fn volume_refs(v: &Value) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    if let Some(n) = v["configMap"]["name"].as_str() {
        out.push(("ConfigMap", n.to_string()));
    }
    if let Some(n) = v["secret"]["secretName"].as_str() {
        out.push(("Secret", n.to_string()));
    }
    if let Some(n) = v["persistentVolumeClaim"]["claimName"].as_str() {
        out.push(("PersistentVolumeClaim", n.to_string()));
    }
    if let Some(n) = v["csi"]["nodePublishSecretRef"]["name"].as_str() {
        out.push(("Secret", n.to_string()));
    }
    for s in arr(&v["projected"], "sources") {
        if let Some(n) = s["configMap"]["name"].as_str() {
            out.push(("ConfigMap", n.to_string()));
        }
        if let Some(n) = s["secret"]["name"].as_str() {
            out.push(("Secret", n.to_string()));
        }
    }
    out
}

fn uses(depth: usize, kind: &str, name: String, ns: &Option<String>, how: &str) -> XrayNode {
    XrayNode {
        depth,
        kind: kind.into(),
        name,
        namespace: ns.clone(),
        info: String::new(),
        health: Health::Ok,
        how: Some(how.into()),
    }
}

// ----- up -----

/// Every workload whose pod template uses `o`, with its pods, then the
/// pods without such an owner.
fn up(o: &Value, lists: &Lists, out: &mut Vec<XrayNode>) {
    out.push(node(o, 0, None));
    let (k, name) = (kind(o), str_of(&o["metadata"], "name"));
    let how = |spec: &Value| uses_how(spec, k, name);
    let workloads = lists
        .deployments
        .iter()
        .chain(&lists.stateful_sets)
        .chain(&lists.daemon_sets)
        .chain(lists.jobs.iter().filter(|j| owner_kind(j) != Some("CronJob")))
        .chain(&lists.cron_jobs);
    let mut shown_pods: Vec<&str> = Vec::new();
    let mut any = false;
    for w in workloads {
        let template = if kind(w) == "CronJob" {
            &w["spec"]["jobTemplate"]["spec"]["template"]["spec"]
        } else {
            &w["spec"]["template"]["spec"]
        };
        let Some(how) = how(template) else { continue };
        any = true;
        let pods = pods_of_workload(w, lists);
        let mut n = node(w, 1, Some(how));
        if pods.is_empty() {
            n.info = match kind(w) {
                "CronJob" if w["spec"]["suspend"] == true => "suspended, 0 pods".into(),
                "Job" | "CronJob" => "0 pods".into(),
                _ => "0 pods (scaled to 0)".into(),
            };
        }
        out.push(n);
        for pod in pods {
            shown_pods.push(str_of(&pod["metadata"], "name"));
            let mut p = node(pod, 2, None);
            p.how = how_of_pod(pod, k, name);
            out.push(p);
        }
    }
    for pod in &lists.pods {
        let pod_name = str_of(&pod["metadata"], "name");
        if shown_pods.contains(&pod_name) {
            continue;
        }
        if let Some(how) = how_of_pod(pod, k, name) {
            any = true;
            out.push(node(pod, 1, Some(how)));
        }
    }
    if !any {
        out.push(XrayNode {
            depth: 1,
            kind: String::new(),
            name: format!("not used by any pod in {}", namespace(o).unwrap_or_default()),
            namespace: None,
            info: String::new(),
            health: Health::Done,
            how: None,
        });
    }
}

fn how_of_pod(pod: &Value, kind: &str, name: &str) -> Option<String> {
    uses_how(&pod["spec"], kind, name)
}

/// How a pod spec uses the object: `env`, `envFrom`, `volume`,
/// `imagePullSecrets`, `serviceAccount`, joined.
fn uses_how(spec: &Value, kind: &str, name: &str) -> Option<String> {
    let mut how: Vec<&str> = Vec::new();
    if kind == "ServiceAccount" {
        let sa = spec["serviceAccountName"].as_str().unwrap_or("default");
        if sa == name {
            how.push("serviceAccount");
        }
    }
    for key in ["initContainers", "containers"] {
        for c in arr(spec, key) {
            for (k, n, h) in container_uses(c) {
                if k == kind && n == name && !how.contains(&h) {
                    how.push(h);
                }
            }
        }
    }
    for v in arr(spec, "volumes") {
        if volume_refs(v).iter().any(|(k, n)| *k == kind && n == name) && !how.contains(&"volume") {
            how.push("volume");
        }
    }
    if kind == "Secret" && arr(spec, "imagePullSecrets").iter().any(|s| str_of(s, "name") == name) {
        how.push("imagePullSecrets");
    }
    (!how.is_empty()).then(|| how.join(", "))
}

/// A workload's pods: owned directly, through its ReplicaSets, or its
/// Jobs for a CronJob.
fn pods_of_workload<'a>(w: &Value, lists: &'a Lists) -> Vec<&'a Value> {
    match kind(w) {
        "Deployment" => {
            owned(w, &lists.replica_sets).flat_map(|rs| owned(rs, &lists.pods)).collect()
        }
        "CronJob" => owned(w, &lists.jobs).flat_map(|j| owned(j, &lists.pods)).collect(),
        _ => owned(w, &lists.pods).collect(),
    }
}

// ----- one line -----

/// The object as a line, with its state in a word or two.
fn node(o: &Value, depth: usize, how: Option<String>) -> XrayNode {
    let s = &o["status"];
    let n = |v: &Value| v.as_i64().unwrap_or(0);
    let (info, health) = match kind(o) {
        "Pod" => pod_state(o),
        "Deployment" | "StatefulSet" | "ReplicaSet" => {
            let want = o["spec"]["replicas"].as_i64().unwrap_or(1);
            let ready = n(&s["readyReplicas"]);
            (format!("{ready}/{want}"), if ready >= want { Health::Ok } else { Health::Warn })
        }
        "DaemonSet" => {
            let (ready, want) = (n(&s["numberReady"]), n(&s["desiredNumberScheduled"]));
            (format!("{ready}/{want}"), if ready >= want { Health::Ok } else { Health::Warn })
        }
        "Job" => {
            let failed =
                arr(s, "conditions").iter().any(|c| c["type"] == "Failed" && c["status"] == "True");
            let done = arr(s, "conditions")
                .iter()
                .any(|c| c["type"] == "Complete" && c["status"] == "True");
            let word = if failed {
                "Failed"
            } else if done {
                "Complete"
            } else {
                "Running"
            };
            let health = if failed {
                Health::Error
            } else if done {
                Health::Done
            } else {
                Health::Warn
            };
            (
                format!(
                    "{}/{} {word}",
                    n(&s["succeeded"]),
                    o["spec"]["completions"].as_i64().unwrap_or(1)
                ),
                health,
            )
        }
        "CronJob" => {
            let suspended = o["spec"]["suspend"] == true;
            (
                format!(
                    "\"{}\"{}",
                    str_of(&o["spec"], "schedule"),
                    if suspended { " suspended" } else { "" }
                ),
                Health::Ok,
            )
        }
        "Service" => (str_of(&o["spec"], "type").to_string(), Health::Ok),
        "PersistentVolumeClaim" => {
            let phase = str_of(s, "phase");
            (phase.to_string(), if phase == "Bound" { Health::Ok } else { Health::Error })
        }
        _ => (String::new(), Health::Ok),
    };
    XrayNode {
        depth,
        kind: kind(o).into(),
        name: str_of(&o["metadata"], "name").into(),
        namespace: namespace(o),
        info,
        health,
        how,
    }
}

fn pod_state(pod: &Value) -> (String, Health) {
    let statuses = arr(&pod["status"], "containerStatuses");
    let ready = statuses.iter().filter(|c| c["ready"] == true).count();
    let total = arr(&pod["spec"], "containers").len();
    let phase = str_of(&pod["status"], "phase");
    let reason =
        statuses.iter().chain(arr(&pod["status"], "initContainerStatuses")).find_map(|c| {
            c["state"]["waiting"]["reason"]
                .as_str()
                .or(c["state"]["terminated"]["reason"].as_str().filter(|r| *r != "Completed"))
        });
    let word = match phase {
        "Succeeded" => "Completed",
        _ => reason.unwrap_or(phase),
    };
    let health = match word {
        "Running" if ready == total => Health::Ok,
        "Completed" => Health::Done,
        "Running" | "Pending" | "ContainerCreating" | "PodInitializing" => Health::Warn,
        _ => Health::Error,
    };
    (format!("{ready}/{total} {word}"), health)
}

fn container_state(status: Option<&Value>) -> (String, Health) {
    let Some(s) = status else { return ("Waiting".into(), Health::Warn) };
    let state = &s["state"];
    if state["running"].is_object() {
        let health = if s["ready"] == true { Health::Ok } else { Health::Warn };
        return ("Running".into(), health);
    }
    if let Some(reason) = state["waiting"]["reason"].as_str() {
        let health = if matches!(reason, "ContainerCreating" | "PodInitializing") {
            Health::Warn
        } else {
            Health::Error
        };
        return (reason.into(), health);
    }
    if state["terminated"].is_object() {
        let code = state["terminated"]["exitCode"].as_i64().unwrap_or(0);
        let reason = str_of(&state["terminated"], "reason");
        let health = if code == 0 { Health::Done } else { Health::Error };
        return (format!("{reason} (exit code {code})"), health);
    }
    ("Waiting".into(), Health::Warn)
}

// ----- helpers -----

fn owned<'a>(owner: &Value, objects: &'a [Value]) -> impl Iterator<Item = &'a Value> + 'a {
    let uid = owner["metadata"]["uid"].clone();
    objects
        .iter()
        .filter(move |o| arr(&o["metadata"], "ownerReferences").iter().any(|r| r["uid"] == uid))
}

fn owner_kind(o: &Value) -> Option<&str> {
    arr(&o["metadata"], "ownerReferences").iter().find_map(|r| r["kind"].as_str())
}

fn matches(selector: &serde_json::Map<String, Value>, labels: &Value) -> bool {
    selector.iter().all(|(k, v)| labels[k] == *v)
}

fn revision(o: &Value) -> Option<i64> {
    o["metadata"]["annotations"]["deployment.kubernetes.io/revision"].as_str()?.parse().ok()
}

fn kind(o: &Value) -> &str {
    o["kind"].as_str().unwrap_or("")
}

fn namespace(o: &Value) -> Option<String> {
    o["metadata"]["namespace"].as_str().map(String::from)
}

fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

fn arr<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map_or(&[], Vec::as_slice)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lines(nodes: &[XrayNode]) -> Vec<String> {
        nodes
            .iter()
            .map(|n| {
                let how = n.how.as_deref().map(|h| format!("[{h}]"));
                let parts = [
                    Some(n.kind.as_str()),
                    Some(n.name.as_str()),
                    Some(n.info.as_str()),
                    how.as_deref(),
                ];
                let words: Vec<&str> =
                    parts.into_iter().flatten().filter(|w| !w.is_empty()).collect();
                format!("{}{}", "  ".repeat(n.depth), words.join(" "))
            })
            .collect()
    }

    fn owner(uid: &str) -> Value {
        json!([{"uid": uid, "kind": "x"}])
    }

    fn lists() -> Lists {
        Lists {
            deployments: vec![json!({"kind": "Deployment",
                "metadata": {"name": "web", "namespace": "shop", "uid": "d1",
                             "annotations": {"deployment.kubernetes.io/revision": "3"}},
                "spec": {"replicas": 1, "template": {"metadata": {"labels": {"app": "web"}},
                         "spec": {"containers": [{"name": "app", "envFrom": [{"secretRef": {"name": "db-creds"}}]}]}}},
                "status": {"readyReplicas": 1}})],
            replica_sets: vec![
                json!({"kind": "ReplicaSet", "metadata": {"name": "web-3", "namespace": "shop", "uid": "r3",
                    "ownerReferences": owner("d1"), "annotations": {"deployment.kubernetes.io/revision": "3"}},
                    "spec": {"replicas": 1}, "status": {"replicas": 1, "readyReplicas": 1}}),
                json!({"kind": "ReplicaSet", "metadata": {"name": "web-2", "namespace": "shop", "uid": "r2",
                    "ownerReferences": owner("d1"), "annotations": {"deployment.kubernetes.io/revision": "2"}},
                    "spec": {"replicas": 0}, "status": {"replicas": 0}}),
                json!({"kind": "ReplicaSet", "metadata": {"name": "web-1", "namespace": "shop", "uid": "r1",
                    "ownerReferences": owner("d1"), "annotations": {"deployment.kubernetes.io/revision": "1"}},
                    "spec": {"replicas": 0}, "status": {"replicas": 0}}),
            ],
            pods: vec![
                json!({"kind": "Pod", "metadata": {"name": "web-3-a", "namespace": "shop", "uid": "p1",
                "ownerReferences": owner("r3"), "labels": {"app": "web"}},
                "spec": {"containers": [{"name": "app", "envFrom": [{"secretRef": {"name": "db-creds"}}]}],
                         "volumes": [{"name": "data", "persistentVolumeClaim": {"claimName": "uploads"}}]},
                "status": {"phase": "Running", "containerStatuses": [{"name": "app", "ready": true, "state": {"running": {}}}]}}),
            ],
            services: vec![
                json!({"kind": "Service", "metadata": {"name": "web", "namespace": "shop"},
                "spec": {"type": "ClusterIP", "selector": {"app": "web"}}}),
            ],
            ..Lists::default()
        }
    }

    #[test]
    fn a_deployment_goes_down_to_what_its_containers_use() {
        let l = lists();
        assert_eq!(
            lines(&tree(&l.deployments[0], &l)),
            [
                "Deployment web 1/1",
                "  Service web ClusterIP",
                "  ReplicaSet web-3 1/1 (current)",
                "    Pod web-3-a 1/1 Running",
                "      Container app Running",
                "        Secret db-creds [envFrom]",
                "      PersistentVolumeClaim uploads [volume]",
                "      ServiceAccount default [serviceAccount]",
                "  2 old ReplicaSets scaled to 0",
            ]
        );
    }

    #[test]
    fn a_secret_goes_up_to_who_uses_it() {
        let l = lists();
        let secret =
            json!({"kind": "Secret", "metadata": {"name": "db-creds", "namespace": "shop"}});
        assert_eq!(
            lines(&tree(&secret, &l)),
            [
                "Secret db-creds",
                "  Deployment web 1/1 [envFrom]",
                "    Pod web-3-a 1/1 Running [envFrom]"
            ]
        );
        let unused =
            json!({"kind": "ConfigMap", "metadata": {"name": "nope", "namespace": "shop"}});
        assert_eq!(lines(&tree(&unused, &l)), ["ConfigMap nope", "  not used by any pod in shop"]);
    }

    #[test]
    fn a_service_lists_the_pods_it_selects() {
        let l = lists();
        let out = lines(&tree(&l.services[0], &l));
        assert_eq!(out[..2], ["Service web ClusterIP", "  Pod web-3-a 1/1 Running"]);
    }
}
