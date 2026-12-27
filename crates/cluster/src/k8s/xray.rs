//! `x`: how objects relate, as a tree. Pure: the cluster lists each kind
//! once per namespace and this links them.
//!
//! Down from a workload, pod or Service: ReplicaSets, pods, containers and
//! what each uses. Up from a Secret, ConfigMap, claim or ServiceAccount:
//! every workload and pod that uses it. Secrets are never listed: what a pod
//! references is shown by name. An Argo CD Application goes down to what it
//! manages, by its status; its workloads as from their own rows.

use model::feed::{AppResource, XrayNode};
use model::health::{Classifier, Health};
use serde_json::Value;

use super::argo::{self, Custom};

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
    pub rollouts: Vec<Value>,
}

impl Lists {
    /// Adds another namespace's.
    pub fn extend(&mut self, other: Lists) {
        self.pods.extend(other.pods);
        self.replica_sets.extend(other.replica_sets);
        self.services.extend(other.services);
        self.deployments.extend(other.deployments);
        self.stateful_sets.extend(other.stateful_sets);
        self.daemon_sets.extend(other.daemon_sets);
        self.jobs.extend(other.jobs);
        self.cron_jobs.extend(other.cron_jobs);
        self.rollouts.extend(other.rollouts);
    }

    /// The workloads of a kind an app's resource expands as.
    fn workloads(&self, group: &str, kind: &str) -> Option<&[Value]> {
        Some(match (group, kind) {
            ("", "Pod") => &self.pods,
            ("apps", "ReplicaSet") => &self.replica_sets,
            ("apps", "Deployment") => &self.deployments,
            ("apps", "StatefulSet") => &self.stateful_sets,
            ("apps", "DaemonSet") => &self.daemon_sets,
            ("batch", "Job") => &self.jobs,
            ("batch", "CronJob") => &self.cron_jobs,
            ("argoproj.io", "Rollout") => &self.rollouts,
            _ => return None,
        })
    }
}

/// The namespaces whose objects an app's tree needs: where its workloads
/// are. None for an app on another cluster.
pub fn app_namespaces(app: &Value) -> Vec<String> {
    let managed = argo::resources(app);
    if managed.remote.is_some() {
        return Vec::new();
    }
    let lists = Lists::default();
    let workloads =
        managed.resources.into_iter().filter(|r| lists.workloads(&r.group, &r.kind).is_some());
    workloads.filter_map(|r| r.namespace).collect()
}

pub fn tree(root: &Value, lists: &Lists) -> Vec<XrayNode> {
    let mut out = Vec::new();
    match kind(root) {
        "Secret" | "ConfigMap" | "PersistentVolumeClaim" | "ServiceAccount" => {
            up(root, lists, &mut out)
        }
        "Application" => app(root, lists, &mut out),
        _ => down(root, lists, 0, &mut out),
    }
    out
}

// ----- an Argo CD Application -----

/// The app and each resource it manages: a workload here with its own tree,
/// anything else (a child app too) as Argo CD sees it.
fn app(o: &Value, lists: &Lists, out: &mut Vec<XrayNode>) {
    let mut root = node(o, 0, None);
    let managed = argo::resources(o);
    if let Some(cluster) = &managed.remote {
        root.info = format!("{} · on cluster {cluster}", root.info);
    }
    out.push(root);
    for r in &managed.resources {
        let live = lists.workloads(&r.group, &r.kind).into_iter().flatten().find(|w| {
            str_of(&w["metadata"], "name") == r.name
                && w["metadata"]["namespace"].as_str() == r.namespace.as_deref()
        });
        match live {
            Some(w) if managed.remote.is_none() => {
                let line = out.len();
                down(w, lists, 1, out);
                if r.sync == "OutOfSync" {
                    let n = &mut out[line];
                    n.info = format!("{}, OutOfSync", n.info);
                    if !n.health.is_fault() {
                        n.health = Health::Warn;
                    }
                }
            }
            _ => out.push(managed_node(r, managed.remote.clone())),
        }
    }
    if managed.resources.is_empty() {
        out.push(note(1, "manages no resources".into(), ""));
    }
}

fn managed_node(r: &AppResource, remote: Option<String>) -> XrayNode {
    let words: Vec<&str> =
        [r.sync.as_str(), r.health.as_str()].into_iter().filter(|w| *w != "-").collect();
    XrayNode {
        depth: 1,
        kind: r.kind.clone(),
        name: r.name.clone(),
        namespace: r.namespace.clone(),
        info: words.join(" "),
        health: table_health(&["SYNC", "HEALTH"], &[r.sync.clone(), r.health.clone()]),
        how: None,
        group: Some(r.group.clone()),
        remote,
    }
}

/// The health the kind's own table gives these cells.
fn table_health(columns: &[&str], cells: &[String]) -> Health {
    let columns: Vec<String> = columns.iter().map(|c| c.to_string()).collect();
    Classifier::new(&columns).classify(cells)
}

/// A line that is no object.
fn note(depth: usize, name: String, info: &str) -> XrayNode {
    XrayNode {
        depth,
        kind: String::new(),
        name,
        namespace: None,
        info: info.into(),
        health: Health::Done,
        how: None,
        group: None,
        remote: None,
    }
}

// ----- down -----

fn down(o: &Value, lists: &Lists, depth: usize, out: &mut Vec<XrayNode>) {
    out.push(node(o, depth, None));
    match kind(o) {
        "Deployment" | "Rollout" => {
            services_for(o, lists, depth + 1, out);
            let mut sets: Vec<(Role, &Value)> =
                owned(o, &lists.replica_sets).map(|rs| (role(o, rs), rs)).collect();
            sets.sort_by_key(|(role, rs)| (*role, std::cmp::Reverse(revision(rs))));
            let mut old_empty = 0;
            for (role, rs) in sets {
                let replicas = rs["status"]["replicas"].as_i64().unwrap_or(0);
                if role == Role::Old && replicas == 0 {
                    old_empty += 1;
                    continue;
                }
                let mut n = node(rs, depth + 1, None);
                n.info = format!("{} ({})", n.info, role.word());
                out.push(n);
                services_of_set(rs, lists, depth + 2, out);
                for pod in owned(rs, &lists.pods) {
                    pod_tree(pod, depth + 2, out);
                }
            }
            if old_empty > 0 {
                out.push(note(
                    depth + 1,
                    format!("{old_empty} old ReplicaSet{}", if old_empty == 1 { "" } else { "s" }),
                    "scaled to 0",
                ));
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
                same_namespace(p, o)
                    && selector
                        .is_some_and(|s| !s.is_empty() && matches(s, &p["metadata"]["labels"]))
            }) {
                pod_tree(pod, depth + 1, out);
            }
        }
        _ => {}
    }
}

/// What a ReplicaSet is to its Deployment or Rollout, in the order shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Role {
    Current,
    Stable,
    Active,
    Canary,
    Preview,
    Old,
}

impl Role {
    fn word(self) -> &'static str {
        match self {
            Role::Current => "current",
            Role::Stable => "stable",
            Role::Active => "active",
            Role::Canary => "canary",
            Role::Preview => "preview",
            Role::Old => "old",
        }
    }
}

/// The label a Rollout tells its ReplicaSets apart by; its controller adds
/// it to the selectors of the canary, stable, active and preview Services.
pub(super) const ROLLOUT_HASH: &str = "rollouts-pod-template-hash";

/// What a Rollout's pod is to it, by the ReplicaSet label the pod carries.
pub fn pod_role(rollout: &Value, pod_labels: &Value) -> &'static str {
    role(rollout, &serde_json::json!({"metadata": {"labels": pod_labels}})).word()
}

fn role(owner: &Value, rs: &Value) -> Role {
    if kind(owner) == "Deployment" {
        return if revision(rs) == revision(owner) { Role::Current } else { Role::Old };
    }
    let status = &owner["status"];
    let hash = rs["metadata"]["labels"][ROLLOUT_HASH].as_str();
    let is = |v: &Value| hash.is_some() && v.as_str() == hash;
    let blue_green = owner["spec"]["strategy"]["blueGreen"].is_object();
    if blue_green && is(&status["blueGreen"]["activeSelector"]) {
        Role::Active
    } else if !blue_green && is(&status["stableRS"]) {
        Role::Stable
    } else if is(&status["currentPodHash"]) {
        if blue_green { Role::Preview } else { Role::Canary }
    } else {
        Role::Old
    }
}

/// Services a Rollout points at one of its ReplicaSets.
fn services_of_set(rs: &Value, lists: &Lists, depth: usize, out: &mut Vec<XrayNode>) {
    let labels = &rs["spec"]["template"]["metadata"]["labels"];
    for svc in lists.services.iter().filter(|s| same_namespace(s, rs)) {
        if let Some(selector) = svc["spec"]["selector"].as_object()
            && selector.contains_key(ROLLOUT_HASH)
            && matches(selector, labels)
        {
            out.push(node(svc, depth, None));
        }
    }
}

/// A workload's pod template: a CronJob's in its Job's, and that of the
/// Deployment or ReplicaSet a Rollout refers to instead of having its own.
fn template<'a>(o: &'a Value, lists: &'a Lists) -> &'a Value {
    let spec = &o["spec"];
    match kind(o) {
        "CronJob" => &spec["jobTemplate"]["spec"]["template"],
        "Rollout" if !spec["template"].is_object() => {
            let r = &spec["workloadRef"];
            lists
                .workloads("apps", str_of(r, "kind"))
                .into_iter()
                .flatten()
                .find(|w| same_namespace(w, o) && w["metadata"]["name"] == r["name"])
                .map_or(&Value::Null, |w| &w["spec"]["template"])
        }
        _ => &spec["template"],
    }
}

/// Services selecting the workload's pods, by its pod template's labels.
fn services_for(o: &Value, lists: &Lists, depth: usize, out: &mut Vec<XrayNode>) {
    let labels = &template(o, lists)["metadata"]["labels"];
    for svc in lists.services.iter().filter(|s| same_namespace(s, o)) {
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
                group: None,
                remote: None,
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
        group: None,
        remote: None,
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
        .chain(&lists.rollouts)
        .chain(lists.jobs.iter().filter(|j| owner_kind(j) != Some("CronJob")))
        .chain(&lists.cron_jobs)
        .filter(|w| same_namespace(w, o));
    let mut shown_pods: Vec<&str> = Vec::new();
    let mut any = false;
    for w in workloads {
        let Some(how) = how(&template(w, lists)["spec"]) else { continue };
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
    for pod in lists.pods.iter().filter(|p| same_namespace(p, o)) {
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
        out.push(note(
            1,
            format!("not used by any pod in {}", namespace(o).unwrap_or_default()),
            "",
        ));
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
        "Deployment" | "Rollout" => {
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
        "Rollout" => rollout_state(o),
        "Application" => {
            let cells = Custom::Applications.cells(o);
            let health = table_health(Custom::Applications.columns(), &cells);
            (format!("{} {}", cells[1], cells[2]), health)
        }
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
        group: matches!(kind(o), "Rollout" | "Application").then(|| "argoproj.io".into()),
        remote: None,
    }
}

/// `2/2`, then what it is doing unless that is nothing: `2/2 Paused, step
/// 1/4, 20%`.
fn rollout_state(o: &Value) -> (String, Health) {
    let cells = Custom::Rollouts.cells(o);
    let health = table_health(Custom::Rollouts.columns(), &cells);
    let [_, _, phase, step, weight, ready, ..] = cells.as_slice() else {
        return (String::new(), health);
    };
    let mut info = ready.clone();
    if phase != "Healthy" {
        info.push_str(&format!(" {phase}"));
        if step != "-" {
            info.push_str(&format!(", step {step}, {weight}"));
        }
    }
    (info, health)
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

fn same_namespace(a: &Value, b: &Value) -> bool {
    a["metadata"]["namespace"] == b["metadata"]["namespace"]
}

fn revision(o: &Value) -> Option<i64> {
    let notes = &o["metadata"]["annotations"];
    ["deployment.kubernetes.io/revision", "rollout.argoproj.io/revision"]
        .iter()
        .find_map(|key| notes[*key].as_str())?
        .parse()
        .ok()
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

    fn rollout(strategy: Value, status: Value) -> Lists {
        let set = |hash: &str, n: i64, replicas: i64| {
            json!({"kind": "ReplicaSet", "metadata": {"name": format!("web-{hash}"), "namespace": "shop",
                "uid": hash, "ownerReferences": owner("ro"), "labels": {ROLLOUT_HASH: hash},
                "annotations": {"rollout.argoproj.io/revision": n.to_string()}},
                "spec": {"replicas": replicas, "template": {"metadata": {"labels": {"app": "web", ROLLOUT_HASH: hash}}}},
                "status": {"replicas": replicas, "readyReplicas": replicas}})
        };
        let svc = |name: &str, selector: Value| {
            json!({"kind": "Service", "metadata": {"name": name, "namespace": "shop"},
                "spec": {"type": "ClusterIP", "selector": selector}})
        };
        Lists {
            rollouts: vec![json!({"kind": "Rollout",
                "metadata": {"name": "web", "namespace": "shop", "uid": "ro"},
                "spec": {"replicas": 2, "strategy": strategy, "template": {"metadata": {"labels": {"app": "web"}},
                    "spec": {"containers": [{"name": "app", "envFrom": [{"secretRef": {"name": "db-creds"}}]}]}}},
                "status": status})],
            replica_sets: vec![set("ccc", 1, 0), set("bbb", 3, 1), set("aaa", 2, 1)],
            services: vec![
                svc("web", json!({"app": "web"})),
                svc("web-canary", json!({"app": "web", ROLLOUT_HASH: "bbb"})),
            ],
            ..Lists::default()
        }
    }

    #[test]
    fn a_rollout_names_its_replica_sets_and_their_services() {
        let l = rollout(
            json!({"canary": {"steps": [{"setWeight": 20}, {"pause": {}}]}}),
            json!({"phase": "Paused", "readyReplicas": 2, "currentStepIndex": 1, "stableRS": "aaa", "currentPodHash": "bbb"}),
        );
        let out = tree(&l.rollouts[0], &l);
        assert_eq!(
            lines(&out),
            [
                "Rollout web 2/2 Paused, step 1/2, 20%",
                "  Service web ClusterIP",
                "  ReplicaSet web-aaa 1/1 (stable)",
                "  ReplicaSet web-bbb 1/1 (canary)",
                "    Service web-canary ClusterIP",
                "  1 old ReplicaSet scaled to 0",
            ]
        );
        assert_eq!((out[0].health, out[0].group.as_deref()), (Health::Warn, Some("argoproj.io")));

        let l = rollout(
            json!({"blueGreen": {}}),
            json!({"phase": "Healthy", "readyReplicas": 2, "blueGreen": {"activeSelector": "aaa"}, "currentPodHash": "bbb"}),
        );
        let out = lines(&tree(&l.rollouts[0], &l));
        assert_eq!(out[0], "Rollout web 2/2");
        assert_eq!(
            out[2..4],
            ["  ReplicaSet web-aaa 1/1 (active)", "  ReplicaSet web-bbb 1/1 (preview)"]
        );
    }

    #[test]
    fn a_secret_is_used_by_a_rollout_and_by_one_that_refers_to_a_deployment() {
        let mut l = rollout(json!({"canary": {}}), json!({"phase": "Healthy"}));
        l.deployments = lists().deployments;
        l.rollouts.push(json!({"kind": "Rollout",
            "metadata": {"name": "refers", "namespace": "shop", "uid": "ro2"},
            "spec": {"replicas": 0, "workloadRef": {"apiVersion": "apps/v1", "kind": "Deployment", "name": "web"}},
            "status": {"phase": "Healthy"}}));
        let secret =
            json!({"kind": "Secret", "metadata": {"name": "db-creds", "namespace": "shop"}});
        let out = lines(&tree(&secret, &l));
        assert!(out.contains(&"  Rollout web 0 pods (scaled to 0) [envFrom]".into()), "{out:?}");
        assert!(out.contains(&"  Rollout refers 0 pods (scaled to 0) [envFrom]".into()), "{out:?}");
    }

    #[test]
    fn objects_of_another_namespace_are_not_linked() {
        let mut l = lists();
        for o in l.services.iter_mut().chain(&mut l.pods).chain(&mut l.deployments) {
            let mut other = o.clone();
            other["metadata"]["namespace"] = "other".into();
            other["metadata"]["uid"] = "other".into();
            *o = other;
        }
        let here = lists();
        let deploy = tree(&here.deployments[0], &l);
        assert!(deploy.iter().all(|n| n.kind != "Service"));
        assert_eq!(tree(&here.services[0], &l).len(), 1);
        let secret =
            json!({"kind": "Secret", "metadata": {"name": "db-creds", "namespace": "shop"}});
        assert_eq!(lines(&tree(&secret, &l))[1..], ["  not used by any pod in shop"]);
    }

    fn application(destination: Value) -> Value {
        json!({"kind": "Application", "metadata": {"name": "shop", "namespace": "argocd"},
        "spec": {"destination": destination},
        "status": {"sync": {"status": "OutOfSync"}, "health": {"status": "Healthy"}, "resources": [
            {"group": "apps", "kind": "Deployment", "namespace": "shop", "name": "web", "status": "OutOfSync", "health": {"status": "Healthy"}},
            {"kind": "Service", "namespace": "shop", "name": "web", "status": "Synced", "health": {"status": "Healthy"}},
            {"kind": "ConfigMap", "namespace": "conf", "name": "settings", "status": "OutOfSync", "health": {"status": "Missing"}},
            {"group": "argoproj.io", "kind": "Application", "namespace": "argocd", "name": "child", "status": "Synced"},
            {"group": "rbac.authorization.k8s.io", "kind": "ClusterRole", "name": "reader", "status": "Synced"}
        ]}})
    }

    #[test]
    fn an_app_goes_down_to_what_it_manages_and_its_workloads_to_theirs() {
        let l = lists();
        let app = application(json!({"server": "https://kubernetes.default.svc"}));
        assert_eq!(app_namespaces(&app), ["shop"], "only where its workloads are");
        let out = tree(&app, &l);
        let text = lines(&out);
        assert_eq!(text[0], "Application shop OutOfSync Healthy");
        assert_eq!(text[1], "  Deployment web 1/1, OutOfSync");
        assert_eq!(out[1].health, Health::Warn);
        assert_eq!(text[4], "      Pod web-3-a 1/1 Running");
        assert_eq!(
            text[10..],
            [
                "  Service web Synced Healthy",
                "  ConfigMap settings OutOfSync Missing",
                "  Application child Synced",
                "  ClusterRole reader Synced",
            ]
        );
        assert!(out.iter().all(|n| n.remote.is_none()));
    }

    #[test]
    fn an_app_on_another_cluster_never_shows_this_ones_objects() {
        let app = application(json!({"name": "prod-eu"}));
        assert!(app_namespaces(&app).is_empty());
        let out = tree(&app, &lists());
        assert_eq!(lines(&out)[0], "Application shop OutOfSync Healthy · on cluster prod-eu");
        assert_eq!(lines(&out)[1], "  Deployment web OutOfSync Healthy");
        assert_eq!(out.len(), 6);
        assert!(out[0].remote.is_none(), "the app itself is here");
        assert!(out[1..].iter().all(|n| n.remote.as_deref() == Some("prod-eu")));
    }
}
