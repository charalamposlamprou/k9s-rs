//! `X`: what is wrong with an object, worst first. Pure: the cluster
//! gathers the facts (the object, its pods, events, nodes, claims, the last
//! output of crashed containers) and this reads them.

use serde_json::Value;

use super::describe::EventLine;
use super::quantity;

/// Everything explain reads.
#[derive(Debug, Default)]
pub struct Facts {
    pub object: Value,
    /// A workload's or job's pods; a pod's own object.
    pub pods: Vec<Value>,
    /// Events about the object and what it is made of: (`kind/name`, event).
    pub events: Vec<(String, EventLine)>,
    /// All nodes, when a pod can't be scheduled.
    pub nodes: Vec<Value>,
    /// The claims the pods use.
    pub claims: Vec<Value>,
    /// A CronJob's jobs.
    pub jobs: Vec<Value>,
    /// The last lines of crashed or failed containers.
    pub output: Vec<Output>,
    /// A Rollout's AnalysisRuns.
    pub analysis: Vec<Value>,
    /// Findings worked out by reading more objects (an app's degraded
    /// resources, its drift), added as they are.
    pub extra: Vec<Finding>,
    pub now: i64,
}

#[derive(Debug, Clone)]
pub struct Output {
    pub pod: String,
    pub container: String,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    /// Context, not counted as a finding.
    Info,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Group {
    Containers,
    Scheduling,
    Rollout,
    Volumes,
    Node,
    Other,
}

impl Group {
    fn title(self) -> &'static str {
        match self {
            Group::Containers => "Containers",
            Group::Scheduling => "Scheduling",
            Group::Rollout => "Owner and rollout",
            Group::Volumes => "Volumes",
            Group::Node => "Node",
            Group::Other => "Other",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Finding {
    pub level: Level,
    pub group: Group,
    pub text: String,
    pub details: Vec<String>,
}

impl Finding {
    fn new(level: Level, group: Group, text: impl Into<String>) -> Finding {
        Finding { level, group, text: text.into(), details: vec![] }
    }

    /// Context that doesn't count as a finding.
    pub fn note(text: impl Into<String>) -> Finding {
        Finding::new(Level::Info, Group::Other, text)
    }

    /// The finding about one of several objects: its text after `prefix`.
    pub fn prefixed(mut self, prefix: &str) -> Finding {
        self.text = format!("{prefix}{}", self.text);
        self
    }

    fn with(mut self, details: impl IntoIterator<Item = String>) -> Finding {
        self.details.extend(details);
        self
    }
}

#[derive(Debug, Clone)]
pub struct Report {
    /// `pod/web-1`.
    pub target: String,
    pub headline: String,
    pub findings: Vec<Finding>,
    /// Warning events of the last hour, newest first.
    pub evidence: Vec<String>,
}

/// At most this many recent events are listed.
const EVIDENCE: usize = 20;
/// Of a workload's pods, this many with problems are explained.
const PODS: usize = 3;
/// A restart this recent is a finding; an older one is context.
const RECENT_RESTART: i64 = 600;

impl Report {
    /// Findings, info lines not counted.
    pub fn count(&self) -> usize {
        self.findings.iter().filter(|f| f.level != Level::Info).count()
    }

    /// The report as text: a title line with the count, the headline, the
    /// findings under their groups (`✗` error, `!` warning, `i` info),
    /// details indented, then the recent evidence.
    pub fn lines(&self) -> Vec<String> {
        let n = self.count();
        let mut out = vec![
            format!("explain {} · {n} finding{}", self.target, if n == 1 { "" } else { "s" }),
            self.headline.clone(),
        ];
        if self.findings.is_empty() {
            out.push(String::new());
            out.push("Nothing wrong found.".into());
        }
        let mut groups: Vec<Group> = self.findings.iter().map(|f| f.group).collect();
        groups.sort();
        groups.dedup();
        for group in groups {
            let in_group: Vec<&Finding> =
                self.findings.iter().filter(|f| f.group == group).collect();
            let counted = in_group.iter().filter(|f| f.level != Level::Info).count();
            out.push(String::new());
            out.push(format!("{} ({counted})", group.title()));
            for f in in_group {
                let mark = match f.level {
                    Level::Error => '✗',
                    Level::Warn => '!',
                    Level::Info => 'i',
                };
                out.push(format!("  {mark} {}", f.text));
                out.extend(f.details.iter().map(|d| format!("      {d}")));
            }
        }
        if !self.evidence.is_empty() {
            out.push(String::new());
            out.push("Recent evidence (warning events, last hour, UTC)".into());
            out.extend(self.evidence.iter().map(|e| format!("  {e}")));
        }
        out
    }
}

pub fn explain(facts: &Facts) -> Report {
    let o = &facts.object;
    let kind = str_at(o, &["kind"]);
    let name = str_at(o, &["metadata", "name"]);
    let target = format!("{}/{name}", kind.to_lowercase());
    let (headline, mut findings) = match kind {
        "Pod" => (pod_headline(o), pod_findings(o, facts, None)),
        "Deployment" | "StatefulSet" | "DaemonSet" | "ReplicaSet" => workload(o, facts),
        "Job" => job(o, facts),
        "CronJob" => cronjob(o, facts),
        "Application" => application(o, facts),
        "Rollout" => rollout(o, facts),
        "PersistentVolumeClaim" => claim(o, facts),
        "Node" => node(o),
        _ => (format!("{kind}/{name}"), other(facts)),
    };
    // Worst first, the group order kept within a level.
    findings.sort_by_key(|f| (f.group, f.level));
    let evidence = evidence(facts, &findings);
    Report { target, headline, findings, evidence }
}

// ----- pods -----

fn pod_headline(pod: &Value) -> String {
    let name = str_at(pod, &["metadata", "name"]);
    let status = pod_status(pod);
    let node = str_at(pod, &["spec", "nodeName"]);
    let node = if node.is_empty() { "no node".to_string() } else { format!("node {node}") };
    let ended = matches!(str_at(pod, &["status", "phase"]), "Succeeded" | "Failed");
    if ended {
        return format!("Pod/{name} is {status} on {node}");
    }
    let statuses = arr(pod, &["status", "containerStatuses"]);
    let ready = statuses.iter().filter(|c| c["ready"] == true).count();
    let total = arr(pod, &["spec", "containers"]).len();
    format!("Pod/{name} is {status} on {node}, {ready}/{total} ready")
}

/// The word kubectl shows: a container's waiting or terminated reason
/// before the phase.
fn pod_status(pod: &Value) -> String {
    if !pod["metadata"]["deletionTimestamp"].is_null() {
        return "Terminating".into();
    }
    let containers = arr(pod, &["status", "initContainerStatuses"])
        .iter()
        .chain(arr(pod, &["status", "containerStatuses"]).iter())
        .filter_map(|c| {
            let waiting = c["state"]["waiting"]["reason"].as_str();
            let terminated = c["state"]["terminated"]["reason"].as_str();
            waiting.or(terminated.filter(|r| *r != "Completed"))
        })
        .next()
        .map(String::from);
    let phase = str_at(pod, &["status", "phase"]);
    match phase {
        "Succeeded" => "Completed".into(),
        _ => containers.unwrap_or_else(|| phase.to_string()),
    }
}

fn pod_findings(pod: &Value, facts: &Facts, prefix: Option<&str>) -> Vec<Finding> {
    let mut out = Vec::new();
    let pod_name = str_at(pod, &["metadata", "name"]);
    let p = |text: String| match prefix {
        Some(prefix) => format!("{prefix}{text}"),
        None => text,
    };
    let phase = str_at(pod, &["status", "phase"]);
    let started = time(&pod["status"]["startTime"]);
    let age = started.map(|s| facts.now - s);

    // Scheduling.
    for c in arr(pod, &["status", "conditions"]) {
        if c["type"] == "PodScheduled" && c["status"] == "False" {
            let message = str_at(c, &["message"]);
            let mut f = Finding::new(
                Level::Error,
                Group::Scheduling,
                p(format!("can't be scheduled: {message}")),
            );
            f.details = unschedulable_details(pod, &facts.nodes);
            out.push(f);
        }
    }

    // Volumes: claims that aren't Bound.
    for v in arr(pod, &["spec", "volumes"]) {
        let Some(claim) = v["persistentVolumeClaim"]["claimName"].as_str() else { continue };
        let found = facts.claims.iter().find(|c| str_at(c, &["metadata", "name"]) == claim);
        match found {
            None if !facts.claims.is_empty() || phase == "Pending" => {
                out.push(Finding::new(
                    Level::Error,
                    Group::Volumes,
                    p(format!("claim {claim} doesn't exist")),
                ));
            }
            Some(c) if str_at(c, &["status", "phase"]) != "Bound" => {
                let state = str_at(c, &["status", "phase"]);
                let why = events_of(facts, &format!("persistentvolumeclaim/{claim}"))
                    .filter(|e| e.kind == "Warning")
                    .map(|e| format!("{}: {}", e.reason, e.message))
                    .last();
                out.push(
                    Finding::new(
                        Level::Error,
                        Group::Volumes,
                        p(format!("claim {claim} is {state}")),
                    )
                    .with(why),
                );
            }
            _ => {}
        }
    }

    let specs =
        |init: bool| arr(pod, &["spec", if init { "initContainers" } else { "containers" }]);
    let main = specs(false).first().map(|c| str_at(c, &["name"]).to_string()).unwrap_or_default();
    for (init, key) in [(true, "initContainerStatuses"), (false, "containerStatuses")] {
        for status in arr(pod, &["status", key]) {
            let name = str_at(status, &["name"]);
            let spec = specs(init)
                .iter()
                .find(|c| str_at(c, &["name"]) == name)
                .cloned()
                .unwrap_or_default();
            let what =
                if init { format!("init container {name}") } else { format!("container {name}") };
            let restarts = status["restartCount"].as_i64().unwrap_or(0);
            let output = || last_output(facts, pod_name, name);
            let waiting = &status["state"]["waiting"];
            let terminated = &status["state"]["terminated"];
            let last = &status["lastState"]["terminated"];
            if let Some(reason) = waiting["reason"].as_str() {
                let message = str_at(waiting, &["message"]);
                match reason {
                    "CrashLoopBackOff" => {
                        let (desc, details) = exit(last, &spec, facts, pod_name);
                        out.push(
                            Finding::new(
                                Level::Error,
                                Group::Containers,
                                p(format!("{what} is crash looping: {desc}, {restarts} restarts")),
                            )
                            .with(details)
                            .with(output()),
                        );
                    }
                    "ImagePullBackOff" | "ErrImagePull" | "InvalidImageName"
                    | "ErrImageNeverPull" => {
                        let image = str_at(&spec, &["image"]);
                        out.push(
                            Finding::new(
                                Level::Error,
                                Group::Containers,
                                p(format!("{what} can't pull image {image}")),
                            )
                            .with(nonempty(message)),
                        );
                    }
                    "CreateContainerConfigError" | "CreateContainerError" | "RunContainerError" => {
                        out.push(Finding::new(
                            Level::Error,
                            Group::Containers,
                            p(format!("{what} can't start: {message}")),
                        ));
                    }
                    "ContainerCreating" | "PodInitializing" => {
                        if age.is_some_and(|a| a > 120) {
                            let a = age.unwrap_or(0);
                            out.push(Finding::new(
                                Level::Warn,
                                Group::Containers,
                                p(format!("{what} still being created after {}", ago(a))),
                            ));
                        }
                    }
                    _ => out.push(Finding::new(
                        Level::Warn,
                        Group::Containers,
                        p(format!("{what} is waiting: {reason}{}", colon(message))),
                    )),
                }
                continue;
            }
            if terminated.is_object() {
                let code = terminated["exitCode"].as_i64().unwrap_or(0);
                if code != 0 {
                    let (desc, details) = exit(terminated, &spec, facts, pod_name);
                    out.push(
                        Finding::new(
                            Level::Error,
                            Group::Containers,
                            p(format!("{what} failed: {desc}")),
                        )
                        .with(details)
                        .with(output()),
                    );
                }
                continue;
            }
            // Running.
            if init {
                let since = time(&status["state"]["running"]["startedAt"]);
                if let Some(since) = since.filter(|s| facts.now - s > 30) {
                    // A native sidecar (restartPolicy Always) runs on purpose.
                    if spec["restartPolicy"] != "Always" {
                        out.push(Finding::new(
                            Level::Warn,
                            Group::Containers,
                            p(format!(
                                "{what} still running for {}; {main} waits for it",
                                ago(facts.now - since)
                            )),
                        ));
                    }
                }
                continue;
            }
            if restarts > 0 && last.is_object() {
                let finished = time(&last["finishedAt"]);
                let (desc, details) = exit(last, &spec, facts, pod_name);
                let when = finished.map(|f| ago(facts.now - f)).unwrap_or_else(|| "?".into());
                if finished.is_some_and(|f| facts.now - f <= RECENT_RESTART) {
                    out.push(
                        Finding::new(
                            Level::Warn,
                            Group::Containers,
                            p(format!("{what} restarted {when} ago ({desc}), {restarts} restarts")),
                        )
                        .with(details)
                        .with(output()),
                    );
                } else {
                    out.push(Finding::new(
                        Level::Info,
                        Group::Containers,
                        p(format!("{what} last restarted {when} ago ({desc})")),
                    ));
                }
            }
            if status["ready"] == false && phase == "Running" {
                let probe = &spec["readinessProbe"];
                let mut details = Vec::new();
                if probe.is_object() {
                    details.push(format!("checks: {}", probe_desc(probe)));
                }
                details.extend(
                    events_of(facts, &format!("pod/{pod_name}"))
                        .filter(|e| e.reason == "Unhealthy" && e.message.starts_with("Readiness"))
                        .map(|e| e.message.clone())
                        .last(),
                );
                out.push(
                    Finding::new(Level::Warn, Group::Containers, p(format!("{what} is not ready")))
                        .with(details),
                );
            }
        }
    }
    if phase == "Failed" && out.iter().all(|f| f.level == Level::Info) {
        let reason = str_at(pod, &["status", "reason"]);
        let message = str_at(pod, &["status", "message"]);
        out.push(Finding::new(
            Level::Error,
            Group::Other,
            p(format!("pod failed{}{}", colon(reason), colon(message))),
        ));
    }
    out
}

/// What an exit code means, and details that help.
fn exit(term: &Value, spec: &Value, facts: &Facts, pod: &str) -> (String, Vec<String>) {
    let code = term["exitCode"].as_i64().unwrap_or(0);
    let reason = str_at(term, &["reason"]);
    let limits = |key: &str| {
        let limit = str_at(spec, &["resources", "limits", key]);
        let request = str_at(spec, &["resources", "requests", key]);
        format!("{key} limit {}, request {}", or_none(limit), or_none(request))
    };
    if reason == "OOMKilled" {
        return (format!("out of memory (OOMKilled, exit code {code})"), vec![limits("memory")]);
    }
    match code {
        137 => {
            let liveness = &spec["livenessProbe"];
            let failing = events_of(facts, &format!("pod/{pod}"))
                .any(|e| e.reason == "Unhealthy" && e.message.starts_with("Liveness"));
            if liveness.is_object() && failing {
                (
                    "killed by its liveness probe (exit code 137)".into(),
                    vec![format!("checks: {}", probe_desc(liveness))],
                )
            } else {
                (
                    "killed (SIGKILL, exit code 137) — a failed liveness probe, the node out of memory, or a kill from inside"
                        .into(),
                    vec![],
                )
            }
        }
        143 => ("stopped (SIGTERM, exit code 143)".into(), vec![]),
        _ if reason.is_empty() => (format!("exit code {code}"), vec![]),
        _ => (format!("{reason}, exit code {code}"), vec![]),
    }
}

/// `GET :8080/healthz every 5s, fails after 3`.
fn probe_desc(probe: &Value) -> String {
    let port = |v: &Value| match &v["port"] {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        _ => "?".into(),
    };
    let what = if probe["httpGet"].is_object() {
        let h = &probe["httpGet"];
        format!("GET :{}{}", port(h), str_at(h, &["path"]))
    } else if probe["tcpSocket"].is_object() {
        format!("TCP :{}", port(&probe["tcpSocket"]))
    } else if probe["grpc"].is_object() {
        format!("gRPC :{}", port(&probe["grpc"]))
    } else if probe["exec"].is_object() {
        let words: Vec<&str> =
            arr(probe, &["exec", "command"]).iter().filter_map(Value::as_str).collect();
        format!("runs `{}`", words.join(" "))
    } else {
        "?".into()
    };
    let period = probe["periodSeconds"].as_i64().unwrap_or(10);
    let threshold = probe["failureThreshold"].as_i64().unwrap_or(3);
    format!("{what} every {period}s, fails after {threshold}")
}

/// Why no node takes the pod, in numbers and names.
fn unschedulable_details(pod: &Value, nodes: &[Value]) -> Vec<String> {
    let mut out = Vec::new();
    if nodes.is_empty() {
        return out;
    }
    // Requests against the largest node.
    let mut cpu = 0.0;
    let mut mem = 0.0;
    for c in arr(pod, &["spec", "containers"]) {
        cpu += quantity::cpu(str_at(c, &["resources", "requests", "cpu"])).unwrap_or(0.0);
        mem += quantity::bytes(str_at(c, &["resources", "requests", "memory"])).unwrap_or(0.0);
    }
    let alloc = |n: &Value, key: &str| str_at(n, &["status", "allocatable", key]).to_string();
    let max_cpu = nodes.iter().filter_map(|n| quantity::cpu(&alloc(n, "cpu"))).fold(0.0, f64::max);
    let max_mem =
        nodes.iter().filter_map(|n| quantity::bytes(&alloc(n, "memory"))).fold(0.0, f64::max);
    if cpu > max_cpu || mem > max_mem {
        let mut wants = Vec::new();
        let mut allows = Vec::new();
        if cpu > 0.0 {
            wants.push(format!("cpu {}", cores(cpu)));
            allows.push(format!("cpu {}", cores(max_cpu)));
        }
        if mem > 0.0 {
            wants.push(format!("memory {}", gib(mem)));
            allows.push(format!("memory {}", gib(max_mem)));
        }
        out.push(format!(
            "requests {}; largest node allows {}",
            wants.join(", "),
            allows.join(", ")
        ));
    }
    // A nodeSelector label no node has.
    if let Some(selector) = pod["spec"]["nodeSelector"].as_object() {
        for (key, value) in selector {
            let value = value.as_str().unwrap_or_default();
            let any = nodes.iter().any(|n| n["metadata"]["labels"][key].as_str() == Some(value));
            if !any {
                out.push(format!("nodeSelector {key}={value}: no node has this label"));
            }
        }
    }
    // Per node: cordoned, or a taint not tolerated.
    let tolerations = arr(pod, &["spec", "tolerations"]);
    for n in nodes.iter().take(5) {
        let name = str_at(n, &["metadata", "name"]);
        if n["spec"]["unschedulable"] == true {
            out.push(format!("node {name}: cordoned"));
            continue;
        }
        for t in arr(n, &["spec", "taints"]) {
            let effect = str_at(t, &["effect"]);
            if !matches!(effect, "NoSchedule" | "NoExecute") || tolerated(t, tolerations) {
                continue;
            }
            let key = str_at(t, &["key"]);
            let value = str_at(t, &["value"]);
            let kv = if value.is_empty() { key.to_string() } else { format!("{key}={value}") };
            out.push(format!("node {name}: taint {kv}:{effect} not tolerated"));
        }
    }
    out
}

fn tolerated(taint: &Value, tolerations: &[Value]) -> bool {
    tolerations.iter().any(|t| {
        let effect = str_at(t, &["effect"]);
        if !effect.is_empty() && effect != str_at(taint, &["effect"]) {
            return false;
        }
        let key = str_at(t, &["key"]);
        match str_at(t, &["operator"]) {
            "Exists" => key.is_empty() || key == str_at(taint, &["key"]),
            _ => {
                key == str_at(taint, &["key"]) && str_at(t, &["value"]) == str_at(taint, &["value"])
            }
        }
    })
}

fn last_output(facts: &Facts, pod: &str, container: &str) -> Vec<String> {
    let Some(o) = facts.output.iter().find(|o| o.pod == pod && o.container == container) else {
        return vec![];
    };
    if o.lines.is_empty() {
        return vec![];
    }
    let mut out = vec!["last output:".to_string()];
    out.extend(o.lines.iter().map(|l| format!("  {l}")));
    out
}

// ----- workloads -----

fn workload(o: &Value, facts: &Facts) -> (String, Vec<Finding>) {
    let kind = str_at(o, &["kind"]);
    let name = str_at(o, &["metadata", "name"]);
    let s = &o["status"];
    let n = |v: &Value| v.as_i64().unwrap_or(0);
    let (ready, desired) = if kind == "DaemonSet" {
        (n(&s["numberReady"]), n(&s["desiredNumberScheduled"]))
    } else {
        (n(&s["readyReplicas"]), o["spec"]["replicas"].as_i64().unwrap_or(1))
    };
    let headline = match kind {
        "Deployment" => format!(
            "Deployment/{name} {ready}/{desired} ready, {} up to date, {} available",
            n(&s["updatedReplicas"]),
            n(&s["availableReplicas"])
        ),
        _ => format!("{kind}/{name} {ready}/{desired} ready"),
    };
    let mut out = Vec::new();
    if o["spec"]["paused"] == true {
        out.push(Finding::new(
            Level::Warn,
            Group::Rollout,
            "paused: rollouts wait until it is resumed",
        ));
    }
    for c in arr(o, &["status", "conditions"]) {
        let message = str_at(c, &["message"]);
        match (str_at(c, &["type"]), str_at(c, &["status"])) {
            ("Progressing", "False") => out.push(Finding::new(
                Level::Error,
                Group::Rollout,
                format!("rollout stuck ({}){}", str_at(c, &["reason"]), colon(message)),
            )),
            ("ReplicaFailure", "True") => out.push(Finding::new(
                Level::Error,
                Group::Rollout,
                format!("can't create pods{}", colon(message)),
            )),
            _ => {}
        }
    }
    if kind == "DaemonSet" && desired == 0 {
        out.push(Finding::new(
            Level::Warn,
            Group::Rollout,
            "runs on no node: no node matches its node selector, affinity or tolerations",
        ));
    } else if desired == 0 {
        out.push(Finding::new(Level::Info, Group::Rollout, "scaled to 0"));
    } else if ready < desired {
        out.push(Finding::new(
            Level::Warn,
            Group::Rollout,
            format!("{} of {desired} not ready", desired - ready),
        ));
    }
    out.extend(pods_findings(facts));
    (headline, out)
}

/// The findings of the pods with problems, worst pods first, a few.
fn pods_findings(facts: &Facts) -> Vec<Finding> {
    let mut per_pod: Vec<Vec<Finding>> = facts
        .pods
        .iter()
        .map(|pod| {
            let name = str_at(pod, &["metadata", "name"]);
            pod_findings(pod, facts, Some(&format!("pod {name}: ")))
        })
        .filter(|f| !f.is_empty())
        .collect();
    per_pod.sort_by_key(|f| f.iter().map(|f| f.level).min());
    let more = per_pod.len().saturating_sub(PODS);
    let mut out: Vec<Finding> = per_pod.into_iter().take(PODS).flatten().collect();
    if more > 0 {
        out.push(Finding::new(
            Level::Info,
            Group::Containers,
            format!("… and {more} more pods with problems"),
        ));
    }
    out
}

fn job(o: &Value, facts: &Facts) -> (String, Vec<Finding>) {
    let name = str_at(o, &["metadata", "name"]);
    let s = &o["status"];
    let n = |v: &Value| v.as_i64().unwrap_or(0);
    let headline = format!(
        "Job/{name} {}/{} succeeded, {} failed, {} active",
        n(&s["succeeded"]),
        o["spec"]["completions"].as_i64().unwrap_or(1),
        n(&s["failed"]),
        n(&s["active"])
    );
    let mut out = job_conditions(o, "");
    if o["spec"]["suspend"] == true {
        out.push(Finding::new(Level::Info, Group::Rollout, "suspended"));
    }
    out.extend(pods_findings(facts));
    (headline, out)
}

fn job_conditions(job: &Value, prefix: &str) -> Vec<Finding> {
    arr(job, &["status", "conditions"])
        .iter()
        .filter(|c| c["type"] == "Failed" && c["status"] == "True")
        .map(|c| {
            Finding::new(
                Level::Error,
                Group::Rollout,
                format!(
                    "{prefix}failed: {}{}",
                    str_at(c, &["reason"]),
                    colon(str_at(c, &["message"]))
                ),
            )
        })
        .collect()
}

fn cronjob(o: &Value, facts: &Facts) -> (String, Vec<Finding>) {
    let name = str_at(o, &["metadata", "name"]);
    let last = time(&o["status"]["lastScheduleTime"]);
    let when = last
        .map(|t| format!("last run {} ago", ago(facts.now - t)))
        .unwrap_or_else(|| "never scheduled".into());
    let active = arr(o, &["status", "active"]).len();
    let headline =
        format!("CronJob/{name} \"{}\", {when}, {active} active", str_at(o, &["spec", "schedule"]));
    let mut out = Vec::new();
    if o["spec"]["suspend"] == true {
        out.push(Finding::new(Level::Warn, Group::Rollout, "suspended: no new runs are scheduled"));
    }
    let newest = facts.jobs.iter().max_by_key(|j| time(&j["metadata"]["creationTimestamp"]));
    if let Some(job) = newest {
        let job_name = str_at(job, &["metadata", "name"]);
        let failed = job_conditions(job, &format!("last run {job_name} "));
        if !failed.is_empty() {
            out.extend(failed);
            out.extend(pods_findings(facts));
        }
    }
    (headline, out)
}

// ----- Argo CD and Argo Rollouts -----

fn application(o: &Value, facts: &Facts) -> (String, Vec<Finding>) {
    let name = str_at(o, &["metadata", "name"]);
    let st = &o["status"];
    let sync = str_at(st, &["sync", "status"]);
    let health = str_at(st, &["health", "status"]);
    let auto = &o["spec"]["syncPolicy"]["automated"];
    let auto_on = auto.is_object() && auto["enabled"] != false;
    let heal = auto_on && auto["selfHeal"] == true;
    let auto_word = if heal {
        "auto-sync on, self-heal"
    } else if auto_on {
        "auto-sync on"
    } else {
        "auto-sync off"
    };
    let headline =
        format!("Application/{name} is {} and {}, {auto_word}", or_none(sync), or_none(health));
    let mut out = Vec::new();
    let op = &st["operationState"];
    if matches!(str_at(op, &["phase"]), "Failed" | "Error") {
        let rejected = arr(op, &["syncResult", "resources"])
            .iter()
            .filter(|r| {
                matches!(str_at(r, &["status"]), "SyncFailed")
                    || str_at(r, &["hookPhase"]) == "Failed"
            })
            .map(|r| {
                let ns = str_at(r, &["namespace"]);
                let path = if ns.is_empty() {
                    str_at(r, &["name"]).to_string()
                } else {
                    format!("{ns}/{}", str_at(r, &["name"]))
                };
                format!("{} {path}: {}", str_at(r, &["kind"]), str_at(r, &["message"]))
            });
        out.push(
            Finding::new(
                Level::Error,
                Group::Rollout,
                format!("last sync failed: {}", str_at(op, &["message"])),
            )
            .with(rejected),
        );
    }
    for c in arr(st, &["conditions"]) {
        let kind = str_at(c, &["type"]);
        if kind.ends_with("Error") || kind.ends_with("Warning") {
            let level = if kind.ends_with("Error") { Level::Error } else { Level::Warn };
            out.push(Finding::new(
                level,
                Group::Other,
                format!("{kind}: {}", str_at(c, &["message"])),
            ));
        }
    }
    let resources = arr(st, &["resources"]);
    let label = |r: &Value| {
        let ns = str_at(r, &["namespace"]);
        if ns.is_empty() {
            format!("{} {}", str_at(r, &["kind"]), str_at(r, &["name"]))
        } else {
            format!("{} {ns}/{}", str_at(r, &["kind"]), str_at(r, &["name"]))
        }
    };
    let out_of_sync: Vec<String> =
        resources.iter().filter(|r| str_at(r, &["status"]) == "OutOfSync").map(label).collect();
    if !out_of_sync.is_empty() {
        let mut details: Vec<String> = out_of_sync.iter().take(5).cloned().collect();
        if out_of_sync.len() > 5 {
            details.push(format!("… and {} more", out_of_sync.len() - 5));
        }
        details.push(if !auto_on {
            "auto-sync is off: it stays out of sync until someone syncs it".into()
        } else if !heal {
            "auto-sync is on without self-heal: changes made outside git stay".into()
        } else {
            "auto-sync with self-heal will bring them back".into()
        });
        let n = out_of_sync.len();
        out.push(
            Finding::new(
                Level::Warn,
                Group::Rollout,
                format!("{n} resource{} out of sync", if n == 1 { "" } else { "s" }),
            )
            .with(details),
        );
    }
    for r in resources {
        let h = str_at(r, &["health", "status"]);
        let message = str_at(r, &["health", "message"]);
        match (str_at(r, &["kind"]), h) {
            ("Application", "Healthy" | "") => {}
            ("Application", h) => out.push(Finding::new(
                Level::Warn,
                Group::Other,
                format!("child app {} is {h}", str_at(r, &["name"])),
            )),
            ("Rollout", "Suspended") => {}
            (_, "Degraded" | "Missing") => out.push(Finding::new(
                Level::Error,
                Group::Containers,
                format!("{} is {h}{}", label(r), colon(message)),
            )),
            _ => {}
        }
    }
    out.extend(facts.extra.iter().cloned());
    if sync != "Synced" || health != "Healthy" {
        let history = arr(st, &["history"]);
        let mut sorted: Vec<&Value> = history.iter().collect();
        sorted.sort_by_key(|h| std::cmp::Reverse(h["id"].as_i64()));
        if let Some(last) = sorted.first() {
            let rev = |h: &Value| super::argo::short_revision(str_at(h, &["revision"]));
            let mut text = match time(&last["deployedAt"]) {
                Some(t) => format!("last deploy {} ago at {}", ago(facts.now - t), rev(last)),
                None => format!("last deploy at {}", rev(last)),
            };
            if let Some(before) = sorted
                .iter()
                .skip(1)
                .find(|h| str_at(h, &["revision"]) != str_at(last, &["revision"]))
            {
                let when = time(&before["deployedAt"])
                    .map(|t| format!(", {} ago", ago(facts.now - t)))
                    .unwrap_or_default();
                text.push_str(&format!(" (before: {}{when})", rev(before)));
            }
            out.push(Finding::new(Level::Info, Group::Rollout, text));
        }
    }
    (headline, out)
}

fn rollout(o: &Value, facts: &Facts) -> (String, Vec<Finding>) {
    let name = str_at(o, &["metadata", "name"]);
    let st = &o["status"];
    let phase = match str_at(st, &["phase"]) {
        "" if st["abort"] == true => "Degraded",
        "" => "Progressing",
        p => p,
    };
    let want = o["spec"]["replicas"].as_i64().unwrap_or(1);
    let ready = st["readyReplicas"].as_i64().unwrap_or(0);
    let progress = super::argo::canary_progress(o);
    let where_ = progress
        .as_ref()
        .map(|(step, weight)| format!(", canary step {step} ({weight})"))
        .unwrap_or_default();
    let headline = format!("Rollout/{name} is {phase}{where_}, {ready}/{want} ready");
    let mut out = Vec::new();
    if st["abort"] == true {
        let mut f = Finding::new(
            Level::Error,
            Group::Rollout,
            format!("aborted{}", colon(str_at(st, &["message"]))),
        );
        for run in &facts.analysis {
            if str_at(run, &["status", "phase"]) != "Failed" {
                continue;
            }
            for m in arr(run, &["status", "metricResults"]) {
                if matches!(str_at(m, &["phase"]), "Failed" | "Error") {
                    let last = arr(m, &["measurements"]).last().cloned().unwrap_or_default();
                    let value = str_at(&last, &["value"]);
                    let message = [str_at(m, &["message"]), str_at(&last, &["message"])]
                        .into_iter()
                        .find(|s| !s.is_empty())
                        .unwrap_or("");
                    f.details.push(format!(
                        "analysis {}: metric {} {}{}{}",
                        str_at(run, &["metadata", "name"]),
                        str_at(m, &["name"]),
                        str_at(m, &["phase"]).to_lowercase(),
                        if value.is_empty() { String::new() } else { format!(" (value {value})") },
                        colon(message)
                    ));
                }
            }
        }
        f.details.push("retry it (r) or fix and roll out again".into());
        out.push(f);
    } else if o["spec"]["paused"] == true
        || !arr(st, &["pauseConditions"]).is_empty()
        || phase == "Paused"
    {
        let steps = arr(o, &["spec", "strategy", "canary", "steps"]);
        let index = st["currentStepIndex"].as_u64().unwrap_or(0) as usize;
        let until = match steps.get(index).map(|s| &s["pause"]) {
            Some(p) if p["duration"].is_null() => "until promoted".to_string(),
            Some(p) => format!(
                "for {}",
                p["duration"]
                    .as_str()
                    .map(String::from)
                    .unwrap_or_else(|| format!("{}s", p["duration"]))
            ),
            None if o["spec"]["paused"] == true => "paused by hand, until resumed".to_string(),
            None => "until promoted".to_string(),
        };
        let at = progress
            .map(|(step, weight)| format!(" at step {step} ({weight})"))
            .unwrap_or_default();
        out.push(Finding::new(Level::Warn, Group::Rollout, format!("paused{at}, {until}")));
    } else if phase == "Degraded" {
        out.push(Finding::new(
            Level::Error,
            Group::Rollout,
            format!("degraded{}", colon(str_at(st, &["message"]))),
        ));
    } else if phase == "Progressing" {
        out.push(Finding::new(
            Level::Info,
            Group::Rollout,
            format!("progressing{}", colon(str_at(st, &["message"]))),
        ));
    }
    out.extend(pods_findings(facts));
    (headline, out)
}

// ----- claims, nodes, the rest -----

fn claim(o: &Value, facts: &Facts) -> (String, Vec<Finding>) {
    let name = str_at(o, &["metadata", "name"]);
    let phase = str_at(o, &["status", "phase"]);
    let size = str_at(o, &["status", "capacity", "storage"]);
    let size = if size.is_empty() {
        str_at(o, &["spec", "resources", "requests", "storage"])
    } else {
        size
    };
    let class = str_at(o, &["spec", "storageClassName"]);
    let headline = format!(
        "PersistentVolumeClaim/{name} is {phase}, {size}, storage class {}",
        or_none(class)
    );
    let mut out = Vec::new();
    let what = format!("persistentvolumeclaim/{name}");
    let events: Vec<&EventLine> = events_of(facts, &what).collect();
    match phase {
        "Pending" => {
            let mut reasons: Vec<&EventLine> =
                events.iter().copied().filter(|e| e.kind == "Warning").collect();
            reasons.dedup_by(|a, b| a.reason == b.reason);
            for e in reasons {
                out.push(Finding::new(
                    Level::Error,
                    Group::Volumes,
                    format!("not bound: {}: {}", e.reason, e.message),
                ));
            }
            if out.is_empty() && events.iter().any(|e| e.reason == "WaitForFirstConsumer") {
                out.push(Finding::new(
                    Level::Info,
                    Group::Volumes,
                    "waits for a pod to use it (WaitForFirstConsumer): bound when one is scheduled",
                ));
            }
        }
        "Lost" => out.push(Finding::new(
            Level::Error,
            Group::Volumes,
            format!("lost its volume {}", str_at(o, &["spec", "volumeName"])),
        )),
        _ => {}
    }
    (headline, out)
}

fn node(o: &Value) -> (String, Vec<Finding>) {
    let name = str_at(o, &["metadata", "name"]);
    let conditions = arr(o, &["status", "conditions"]);
    let ready = conditions.iter().find(|c| c["type"] == "Ready");
    let ready_word = match ready.map(|c| str_at(c, &["status"])) {
        Some("True") => "Ready",
        Some("Unknown") => "Unknown",
        _ => "NotReady",
    };
    let headline = format!(
        "Node/{name} is {ready_word}, kubelet {}",
        str_at(o, &["status", "nodeInfo", "kubeletVersion"])
    );
    let mut out = Vec::new();
    for c in conditions {
        let (kind, status) = (str_at(c, &["type"]), str_at(c, &["status"]));
        let bad = match kind {
            "Ready" => status != "True",
            _ => status == "True",
        };
        if bad {
            out.push(Finding::new(
                Level::Error,
                Group::Node,
                format!(
                    "{kind} is {status}: {}{}",
                    str_at(c, &["reason"]),
                    colon(str_at(c, &["message"]))
                ),
            ));
        }
    }
    if o["spec"]["unschedulable"] == true {
        out.push(Finding::new(
            Level::Warn,
            Group::Node,
            "cordoned: no new pods are scheduled here",
        ));
    }
    for t in arr(o, &["spec", "taints"]) {
        let key = str_at(t, &["key"]);
        if key == "node.kubernetes.io/unschedulable" {
            continue;
        }
        let value = str_at(t, &["value"]);
        let kv = if value.is_empty() { key.to_string() } else { format!("{key}={value}") };
        out.push(Finding::new(
            Level::Info,
            Group::Node,
            format!("taint {kv}:{}", str_at(t, &["effect"])),
        ));
    }
    (headline, out)
}

/// Any other kind: its recent Warning events, one finding per reason.
fn other(facts: &Facts) -> Vec<Finding> {
    let mut seen = Vec::new();
    let mut out = Vec::new();
    for (_, e) in facts.events.iter().rev() {
        if e.kind != "Warning" || !recent(e, facts.now) || seen.contains(&e.reason) {
            continue;
        }
        seen.push(e.reason.clone());
        out.push(Finding::new(Level::Warn, Group::Other, format!("{}: {}", e.reason, e.message)));
    }
    out
}

/// The last hour's Warning events, newest first; one a finding already
/// quotes is cut to `(see above)`.
fn evidence(facts: &Facts, findings: &[Finding]) -> Vec<String> {
    let quoted = |message: &str| {
        !message.is_empty()
            && findings
                .iter()
                .any(|f| f.text.contains(message) || f.details.iter().any(|d| d.contains(message)))
    };
    let mut events: Vec<&(String, EventLine)> =
        facts.events.iter().filter(|(_, e)| e.kind == "Warning" && recent(e, facts.now)).collect();
    events.sort_by_key(|(_, e)| std::cmp::Reverse(e.last));
    let mut out: Vec<String> = events
        .iter()
        .take(EVIDENCE)
        .map(|(what, e)| {
            let count = if e.count > 1 { format!(" ×{}", e.count) } else { String::new() };
            let message =
                if quoted(&e.message) { "(see above)".to_string() } else { e.message.clone() };
            format!("{}  {}{count}  {what}  {message}", clock(e.last.unwrap_or(0)), e.reason)
        })
        .collect();
    if events.len() > EVIDENCE {
        out.push(format!("… {} more", events.len() - EVIDENCE));
    }
    out
}

// ----- helpers -----

fn events_of<'a>(facts: &'a Facts, what: &'a str) -> impl Iterator<Item = &'a EventLine> + 'a {
    facts.events.iter().filter(move |(w, _)| w == what).map(|(_, e)| e)
}

fn recent(e: &EventLine, now: i64) -> bool {
    e.last.is_some_and(|t| now - t <= 3600)
}

fn str_at<'a>(v: &'a Value, path: &[&str]) -> &'a str {
    path.iter().fold(v, |v, k| &v[*k]).as_str().unwrap_or("")
}

fn arr<'a>(v: &'a Value, path: &[&str]) -> &'a [Value] {
    path.iter().fold(v, |v, k| &v[*k]).as_array().map_or(&[], Vec::as_slice)
}

fn time(v: &Value) -> Option<i64> {
    v.as_str()?.parse::<k8s_openapi::jiff::Timestamp>().ok().map(|t| t.as_second())
}

fn clock(unix: i64) -> String {
    let s = unix.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn ago(seconds: i64) -> String {
    model::table::format_age(seconds.max(0))
}

fn colon(s: &str) -> String {
    if s.is_empty() { String::new() } else { format!(": {s}") }
}

fn nonempty(s: &str) -> Option<String> {
    (!s.is_empty()).then(|| s.to_string())
}

fn or_none(s: &str) -> &str {
    if s.is_empty() { "none" } else { s }
}

fn cores(c: f64) -> String {
    let s = format!("{c:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn gib(b: f64) -> String {
    let g = b / (1024.0 * 1024.0 * 1024.0);
    if g >= 1.0 { format!("{}Gi", cores(g)) } else { format!("{}Mi", cores(b / (1024.0 * 1024.0))) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_800_000_000;

    fn at(offset: i64) -> String {
        k8s_openapi::jiff::Timestamp::from_second(NOW + offset).unwrap().to_string()
    }

    fn warning(reason: &str, message: &str, ago: i64) -> EventLine {
        EventLine {
            first: None,
            kind: "Warning".into(),
            reason: reason.into(),
            last: Some(NOW - ago),
            count: 3,
            message: message.into(),
        }
    }

    fn crashing_pod() -> Value {
        json!({
            "kind": "Pod",
            "metadata": {"name": "api-1", "namespace": "shop"},
            "spec": {"nodeName": "node-1", "containers": [{
                "name": "app", "image": "api:2",
                "resources": {"limits": {"memory": "128Mi"}, "requests": {"memory": "64Mi"}}
            }]},
            "status": {"phase": "Running", "startTime": at(-3600), "containerStatuses": [{
                "name": "app", "ready": false, "restartCount": 7,
                "state": {"waiting": {"reason": "CrashLoopBackOff"}},
                "lastState": {"terminated": {"exitCode": 137, "reason": "OOMKilled", "finishedAt": at(-30)}}
            }]}
        })
    }

    #[test]
    fn a_crash_loop_says_why_with_limits_and_output() {
        let facts = Facts {
            object: crashing_pod(),
            events: vec![(
                "pod/api-1".into(),
                warning("BackOff", "Back-off restarting failed container", 20),
            )],
            output: vec![Output {
                pod: "api-1".into(),
                container: "app".into(),
                lines: vec!["loading cache".into()],
            }],
            now: NOW,
            ..Facts::default()
        };
        let report = explain(&facts);
        assert_eq!(report.count(), 1);
        let lines = report.lines();
        assert_eq!(lines[0], "explain pod/api-1 · 1 finding");
        assert_eq!(lines[1], "Pod/api-1 is CrashLoopBackOff on node node-1, 0/1 ready");
        assert!(lines.contains(&"Containers (1)".to_string()), "{lines:#?}");
        assert!(lines.contains(
            &"  ✗ container app is crash looping: out of memory (OOMKilled, exit code 137), 7 restarts".to_string()
        ));
        assert!(lines.contains(&"      memory limit 128Mi, request 64Mi".to_string()));
        assert!(lines.contains(&"        loading cache".to_string()));
        assert!(
            lines
                .last()
                .unwrap()
                .contains("BackOff ×3  pod/api-1  Back-off restarting failed container")
        );
    }

    #[test]
    fn an_unschedulable_pod_names_the_numbers_and_taints() {
        let pod = json!({
            "kind": "Pod",
            "metadata": {"name": "big"},
            "spec": {
                "containers": [{"name": "c", "resources": {"requests": {"cpu": "64", "memory": "512Gi"}}}],
                "nodeSelector": {"disk": "ssd"}
            },
            "status": {"phase": "Pending", "conditions": [{
                "type": "PodScheduled", "status": "False", "message": "0/2 nodes are available"
            }]}
        });
        let nodes = vec![
            json!({"metadata": {"name": "a", "labels": {}}, "spec": {"unschedulable": true},
                   "status": {"allocatable": {"cpu": "8", "memory": "8Gi"}}}),
            json!({"metadata": {"name": "b", "labels": {}},
                   "spec": {"taints": [{"key": "gpu", "value": "yes", "effect": "NoSchedule"}]},
                   "status": {"allocatable": {"cpu": "4", "memory": "4Gi"}}}),
        ];
        let report = explain(&Facts { object: pod, nodes, now: NOW, ..Facts::default() });
        let f = &report.findings[0];
        assert_eq!(f.text, "can't be scheduled: 0/2 nodes are available");
        assert_eq!(
            f.details,
            [
                "requests cpu 64, memory 512Gi; largest node allows cpu 8, memory 8Gi",
                "nodeSelector disk=ssd: no node has this label",
                "node a: cordoned",
                "node b: taint gpu=yes:NoSchedule not tolerated",
            ]
        );
    }

    #[test]
    fn a_tolerated_taint_is_not_named() {
        let taint = json!({"key": "gpu", "value": "yes", "effect": "NoSchedule"});
        assert!(tolerated(&taint, &[json!({"key": "gpu", "operator": "Exists"})]));
        assert!(tolerated(&taint, &[json!({"operator": "Exists"})]));
        assert!(tolerated(&taint, &[json!({"key": "gpu", "value": "yes"})]));
        assert!(!tolerated(&taint, &[json!({"key": "gpu", "value": "no"})]));
        assert!(!tolerated(
            &taint,
            &[json!({"key": "gpu", "operator": "Exists", "effect": "NoExecute"})]
        ));
    }

    #[test]
    fn a_deployment_explains_its_worst_pods() {
        let deploy = json!({
            "kind": "Deployment",
            "metadata": {"name": "api"},
            "spec": {"replicas": 2},
            "status": {"readyReplicas": 1, "updatedReplicas": 2, "availableReplicas": 1, "conditions": [
                {"type": "Progressing", "status": "False", "reason": "ProgressDeadlineExceeded",
                 "message": "ReplicaSet \"api-2\" has timed out progressing."}
            ]}
        });
        let report = explain(&Facts {
            object: deploy,
            pods: vec![crashing_pod()],
            now: NOW,
            ..Facts::default()
        });
        let texts: Vec<&str> = report.findings.iter().map(|f| f.text.as_str()).collect();
        assert_eq!(report.headline, "Deployment/api 1/2 ready, 2 up to date, 1 available");
        assert_eq!(
            texts,
            [
                "pod api-1: container app is crash looping: out of memory (OOMKilled, exit code 137), 7 restarts",
                "rollout stuck (ProgressDeadlineExceeded): ReplicaSet \"api-2\" has timed out progressing.",
                "1 of 2 not ready",
            ]
        );
    }

    #[test]
    fn an_old_restart_is_context_and_a_recent_one_a_finding() {
        let mut pod = crashing_pod();
        pod["status"]["containerStatuses"][0]["state"] = json!({"running": {"startedAt": at(-60)}});
        pod["status"]["containerStatuses"][0]["ready"] = true.into();
        pod["status"]["containerStatuses"][0]["lastState"]["terminated"] =
            json!({"exitCode": 1, "reason": "Error", "finishedAt": at(-4320)});
        let report = explain(&Facts { object: pod.clone(), now: NOW, ..Facts::default() });
        assert_eq!(report.count(), 0);
        assert_eq!(
            report.findings[0].text,
            "container app last restarted 72m ago (Error, exit code 1)"
        );
        pod["status"]["containerStatuses"][0]["lastState"]["terminated"]["finishedAt"] =
            at(-120).into();
        let report = explain(&Facts { object: pod, now: NOW, ..Facts::default() });
        assert_eq!(report.count(), 1);
    }

    #[test]
    fn a_pending_claim_and_a_not_ready_node() {
        let pvc = json!({"kind": "PersistentVolumeClaim", "metadata": {"name": "data"},
            "spec": {"storageClassName": "fast", "resources": {"requests": {"storage": "1Gi"}}},
            "status": {"phase": "Pending"}});
        let events = vec![(
            "persistentvolumeclaim/data".to_string(),
            warning("ProvisioningFailed", "storageclass \"fast\" not found", 60),
        )];
        let report = explain(&Facts { object: pvc, events, now: NOW, ..Facts::default() });
        assert_eq!(
            report.headline,
            "PersistentVolumeClaim/data is Pending, 1Gi, storage class fast"
        );
        assert_eq!(
            report.findings[0].text,
            "not bound: ProvisioningFailed: storageclass \"fast\" not found"
        );
        assert!(report.evidence[0].ends_with("(see above)"), "{:?}", report.evidence);

        let node = json!({"kind": "Node", "metadata": {"name": "n1"}, "spec": {"unschedulable": true},
        "status": {"nodeInfo": {"kubeletVersion": "v1.33.1"}, "conditions": [
            {"type": "Ready", "status": "Unknown", "reason": "NodeStatusUnknown", "message": "Kubelet stopped posting node status."},
            {"type": "MemoryPressure", "status": "False"}
        ]}});
        let report = explain(&Facts { object: node, now: NOW, ..Facts::default() });
        assert_eq!(report.headline, "Node/n1 is Unknown, kubelet v1.33.1");
        assert_eq!(report.count(), 2);
    }

    #[test]
    fn a_healthy_object_says_so() {
        let cm = json!({"kind": "ConfigMap", "metadata": {"name": "c"}});
        let lines = explain(&Facts { object: cm, now: NOW, ..Facts::default() }).lines();
        assert_eq!(
            lines,
            ["explain configmap/c · 0 findings", "ConfigMap/c", "", "Nothing wrong found."]
        );
    }

    #[test]
    fn an_app_explains_its_failed_sync_out_of_sync_and_degraded_resources() {
        let app = json!({"kind": "Application", "metadata": {"name": "cart"},
        "spec": {"syncPolicy": {"automated": {"prune": true}}},
        "status": {
            "sync": {"status": "OutOfSync"}, "health": {"status": "Degraded"},
            "operationState": {"phase": "Failed", "message": "one or more objects failed to apply",
                "syncResult": {"resources": [{"kind": "Deployment", "namespace": "shop", "name": "cart",
                    "status": "SyncFailed", "message": "spec.replicas: Invalid value: -1"}]}},
            "resources": [
                {"kind": "Deployment", "namespace": "shop", "name": "cart", "status": "OutOfSync",
                 "health": {"status": "Degraded", "message": "exceeded its progress deadline"}},
                {"kind": "Application", "name": "child", "status": "Synced", "health": {"status": "Missing"}}
            ],
            "history": [{"id": 1, "revision": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "deployedAt": at(-600)}]
        }});
        let report = explain(&Facts { object: app, now: NOW, ..Facts::default() });
        assert_eq!(report.headline, "Application/cart is OutOfSync and Degraded, auto-sync on");
        let texts: Vec<&str> = report.findings.iter().map(|f| f.text.as_str()).collect();
        assert!(
            texts.contains(&"last sync failed: one or more objects failed to apply"),
            "{texts:#?}"
        );
        assert!(
            texts.contains(&"Deployment shop/cart is Degraded: exceeded its progress deadline")
        );
        assert!(texts.contains(&"child app child is Missing"));
        assert!(texts.contains(&"last deploy 10m ago at aaaaaaa"), "{texts:#?}");
        let sync = report.findings.iter().find(|f| f.text == "1 resource out of sync").unwrap();
        assert!(sync.details.contains(
            &"auto-sync is on without self-heal: changes made outside git stay".to_string()
        ));
        let failed =
            report.findings.iter().find(|f| f.text.starts_with("last sync failed")).unwrap();
        assert_eq!(failed.details, ["Deployment shop/cart: spec.replicas: Invalid value: -1"]);
    }

    #[test]
    fn a_rollout_says_where_it_is_paused_or_why_it_aborted() {
        let ro = json!({"kind": "Rollout", "metadata": {"name": "web"},
            "spec": {"replicas": 2, "strategy": {"canary": {"steps": [{"setWeight": 20}, {"pause": {}}, {"setWeight": 50}, {"pause": {"duration": "60s"}}]}}},
            "status": {"phase": "Paused", "currentStepIndex": 1, "readyReplicas": 2, "pauseConditions": [{"reason": "CanaryPauseStep"}]}});
        let report = explain(&Facts { object: ro.clone(), now: NOW, ..Facts::default() });
        assert_eq!(report.headline, "Rollout/web is Paused, canary step 1/4 (20%), 2/2 ready");
        assert_eq!(report.findings[0].text, "paused at step 1/4 (20%), until promoted");
        let mut later = ro.clone();
        later["status"]["currentStepIndex"] = 3.into();
        assert_eq!(
            explain(&Facts { object: later, now: NOW, ..Facts::default() }).findings[0].text,
            "paused at step 3/4 (50%), for 60s"
        );
        let mut aborted = ro;
        aborted["status"] = json!({"abort": true, "phase": "Degraded", "message": "RolloutAborted: metric \"errors\" assessed Failed"});
        let run = json!({"metadata": {"name": "web-5-2"}, "status": {"phase": "Failed", "metricResults": [
            {"name": "errors", "phase": "Failed", "measurements": [{"value": "[0.31]"}]}]}});
        let report =
            explain(&Facts { object: aborted, analysis: vec![run], now: NOW, ..Facts::default() });
        assert!(report.findings[0].text.starts_with("aborted: RolloutAborted"));
        assert_eq!(
            report.findings[0].details[0],
            "analysis web-5-2: metric errors failed (value [0.31])"
        );
    }

    #[test]
    fn probes_read_as_what_they_check() {
        let p = json!({"httpGet": {"port": 8080, "path": "/healthz"}, "periodSeconds": 5});
        assert_eq!(probe_desc(&p), "GET :8080/healthz every 5s, fails after 3");
        let p = json!({"exec": {"command": ["cat", "/tmp/ok"]}, "failureThreshold": 1});
        assert_eq!(probe_desc(&p), "runs `cat /tmp/ok` every 10s, fails after 1");
    }
}
