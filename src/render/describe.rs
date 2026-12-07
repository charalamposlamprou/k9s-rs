//! Our own `describe`: a summary of the object for a human, then its
//! events. Pods, deployments and nodes get dedicated sections; other kinds
//! show their spec and status as YAML.

use std::fmt::Write;

use k8s_openapi::api::apps::v1::Deployment;
use k8s_openapi::api::core::v1::{Event, Node, Pod, Secret};
use kube::core::DynamicObject;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::model::age::{self, AgeBuf};

const LABEL_W: usize = 16;

struct Out {
    s: String,
    now: i64,
}

impl Out {
    fn field(&mut self, indent: usize, label: &str, value: impl AsRef<str>) {
        let pad = LABEL_W.saturating_sub(indent);
        let _ = writeln!(self.s, "{:indent$}{:<pad$} {}", "", format!("{label}:"), value.as_ref());
    }

    fn heading(&mut self, indent: usize, label: &str) {
        let _ = writeln!(self.s, "{:indent$}{label}:", "");
    }

    fn line(&mut self, indent: usize, text: impl AsRef<str>) {
        let _ = writeln!(self.s, "{:indent$}{}", "", text.as_ref());
    }

    fn age(&self, t: i64) -> String {
        age::format(t, self.now, &mut AgeBuf::default()).to_owned()
    }
}

fn typed<K: DeserializeOwned>(obj: &DynamicObject) -> Option<K> {
    serde_json::to_value(obj).ok().and_then(|v| serde_json::from_value(v).ok())
}

fn map_lines(map: Option<&std::collections::BTreeMap<String, String>>) -> Vec<String> {
    let mut out: Vec<String> = map
        .into_iter()
        .flatten()
        // The last-applied annotation is a copy of the whole object.
        .filter(|(k, _)| k.as_str() != "kubectl.kubernetes.io/last-applied-configuration")
        .map(|(k, v)| {
            let v = if v.chars().count() > 80 {
                format!("{}…", v.chars().take(80).collect::<String>())
            } else {
                v.clone()
            };
            format!("{k}={v}")
        })
        .collect();
    if out.is_empty() {
        out.push("<none>".into());
    }
    out
}

pub fn render(obj: &DynamicObject, events: &[Event], now: i64) -> String {
    let mut o = Out { s: String::new(), now };
    let meta = &obj.metadata;
    let kind = obj.types.as_ref().map(|t| t.kind.as_str()).unwrap_or("");
    o.field(0, "Name", meta.name.as_deref().unwrap_or(""));
    if let Some(ns) = &meta.namespace {
        o.field(0, "Namespace", ns);
    }
    if let Some(t) = obj.types.as_ref() {
        o.field(0, "Kind", format!("{} ({})", t.kind, t.api_version));
    }
    for (label, lines) in
        [("Labels", map_lines(meta.labels.as_ref())), ("Annotations", map_lines(meta.annotations.as_ref()))]
    {
        for (i, l) in lines.iter().enumerate() {
            if i == 0 {
                o.field(0, label, l);
            } else {
                o.line(LABEL_W + 1, l);
            }
        }
    }
    if let Some(t) = &meta.creation_timestamp {
        o.field(0, "Created", format!("{} ({} ago)", t.0, o.age(t.0.as_second())));
    }
    if let Some(t) = &meta.deletion_timestamp {
        o.field(0, "Deleting since", t.0.to_string());
    }
    for r in meta.owner_references.iter().flatten() {
        o.field(0, "Controlled by", format!("{}/{}", r.kind, r.name));
    }
    o.line(0, "");

    match kind {
        "Pod" => pod(&mut o, obj),
        "Deployment" => deployment(&mut o, obj),
        "Node" => node(&mut o, obj),
        "Secret" => secret(&mut o, obj),
        _ => generic(&mut o, obj),
    }

    o.line(0, "");
    events_section(&mut o, events);
    o.s
}

fn pod(o: &mut Out, obj: &DynamicObject) {
    let Some(p) = typed::<Pod>(obj) else { return generic(o, obj) };
    let s = crate::model::pod_status::summarize(obj);
    let spec = p.spec.unwrap_or_default();
    let status = p.status.unwrap_or_default();
    o.field(0, "Status", &s.status);
    o.field(0, "Ready", &s.ready);
    o.field(0, "Node", spec.node_name.as_deref().unwrap_or("<none>"));
    o.field(0, "IP", status.pod_ip.as_deref().unwrap_or("<none>"));
    o.field(0, "QoS", status.qos_class.as_deref().unwrap_or(""));
    o.field(0, "Service account", spec.service_account_name.as_deref().unwrap_or("default"));
    let statuses = status.container_statuses.unwrap_or_default();
    for (heading, containers) in
        [("Init containers", spec.init_containers.unwrap_or_default()), ("Containers", spec.containers)]
    {
        if containers.is_empty() {
            continue;
        }
        o.heading(0, heading);
        let init_statuses = status.init_container_statuses.clone().unwrap_or_default();
        for c in containers {
            o.heading(2, &c.name);
            o.field(4, "Image", c.image.as_deref().unwrap_or(""));
            if let Some(cmd) = &c.command {
                o.field(4, "Command", cmd.join(" "));
            }
            if let Some(args) = &c.args {
                o.field(4, "Args", args.join(" "));
            }
            let ports: Vec<String> = c
                .ports
                .iter()
                .flatten()
                .map(|p| format!("{}/{}", p.container_port, p.protocol.as_deref().unwrap_or("TCP")))
                .collect();
            if !ports.is_empty() {
                o.field(4, "Ports", ports.join(", "));
            }
            let cs = statuses.iter().chain(&init_statuses).find(|s| s.name == c.name);
            if let Some(cs) = cs {
                let state = cs.state.as_ref();
                let text = if let Some(r) = state.and_then(|s| s.running.as_ref()) {
                    let since = r.started_at.as_ref().map(|t| format!(", started {} ago", o.age(t.0.as_second())));
                    format!("Running{}", since.unwrap_or_default())
                } else if let Some(w) = state.and_then(|s| s.waiting.as_ref()) {
                    format!("Waiting ({})", w.reason.as_deref().unwrap_or(""))
                } else if let Some(t) = state.and_then(|s| s.terminated.as_ref()) {
                    format!("Terminated ({}, exit code {})", t.reason.as_deref().unwrap_or(""), t.exit_code)
                } else {
                    "Unknown".into()
                };
                o.field(4, "State", text);
                if let Some(t) = cs.last_state.as_ref().and_then(|s| s.terminated.as_ref()) {
                    o.field(
                        4,
                        "Last state",
                        format!("Terminated ({}, exit code {})", t.reason.as_deref().unwrap_or(""), t.exit_code),
                    );
                }
                o.field(4, "Ready", cs.ready.to_string());
                o.field(4, "Restarts", cs.restart_count.to_string());
            }
            if let Some(r) = &c.resources {
                let fmt = |m: &Option<
                    std::collections::BTreeMap<String, k8s_openapi::apimachinery::pkg::api::resource::Quantity>,
                >| {
                    m.iter().flatten().map(|(k, v)| format!("{k}={}", v.0)).collect::<Vec<_>>().join(", ")
                };
                if r.requests.is_some() {
                    o.field(4, "Requests", fmt(&r.requests));
                }
                if r.limits.is_some() {
                    o.field(4, "Limits", fmt(&r.limits));
                }
            }
            // Env var names only: values may be secrets.
            let env: Vec<&str> = c.env.iter().flatten().map(|e| e.name.as_str()).collect();
            if !env.is_empty() {
                o.field(4, "Env", env.join(", "));
            }
        }
    }
    let conditions = status.conditions.unwrap_or_default();
    if !conditions.is_empty() {
        o.heading(0, "Conditions");
        for c in conditions {
            o.line(2, format!("{:<28} {}", c.type_, c.status));
        }
    }
    let volumes = spec.volumes.unwrap_or_default();
    if !volumes.is_empty() {
        o.heading(0, "Volumes");
        for v in volumes {
            let source = if let Some(s) = &v.secret {
                format!("secret {}", s.secret_name.as_deref().unwrap_or(""))
            } else if let Some(c) = &v.config_map {
                format!("configmap {}", c.name)
            } else if let Some(p) = &v.persistent_volume_claim {
                format!("pvc {}", p.claim_name)
            } else if v.empty_dir.is_some() {
                "emptyDir".into()
            } else if v.projected.is_some() {
                "projected".into()
            } else if let Some(h) = &v.host_path {
                format!("hostPath {}", h.path)
            } else {
                "other".into()
            };
            o.line(2, format!("{:<28} {source}", v.name));
        }
    }
}

fn deployment(o: &mut Out, obj: &DynamicObject) {
    let Some(d) = typed::<Deployment>(obj) else { return generic(o, obj) };
    let spec = d.spec.unwrap_or_default();
    let st = d.status.unwrap_or_default();
    o.field(
        0,
        "Replicas",
        format!(
            "{} desired | {} updated | {} total | {} available | {} unavailable",
            spec.replicas.unwrap_or(1),
            st.updated_replicas.unwrap_or(0),
            st.replicas.unwrap_or(0),
            st.available_replicas.unwrap_or(0),
            st.unavailable_replicas.unwrap_or(0)
        ),
    );
    let selector: Vec<String> = spec.selector.match_labels.iter().flatten().map(|(k, v)| format!("{k}={v}")).collect();
    o.field(0, "Selector", selector.join(","));
    o.field(0, "Strategy", spec.strategy.and_then(|s| s.type_).unwrap_or_else(|| "RollingUpdate".into()));
    if let Some(t) = spec.template.spec {
        o.heading(0, "Pod template");
        for c in t.containers {
            o.field(2, &c.name, c.image.unwrap_or_default());
        }
    }
    let conditions = st.conditions.unwrap_or_default();
    if !conditions.is_empty() {
        o.heading(0, "Conditions");
        for c in conditions {
            o.line(2, format!("{:<16} {:<6} {}", c.type_, c.status, c.reason.unwrap_or_default()));
        }
    }
}

fn node(o: &mut Out, obj: &DynamicObject) {
    let Some(n) = typed::<Node>(obj) else { return generic(o, obj) };
    let status = n.status.unwrap_or_default();
    if let Some(i) = &status.node_info {
        o.field(0, "Kubelet", &i.kubelet_version);
        o.field(0, "OS", format!("{} ({}, {})", i.os_image, i.operating_system, i.architecture));
        o.field(0, "Kernel", &i.kernel_version);
        o.field(0, "Runtime", &i.container_runtime_version);
    }
    o.field(0, "Unschedulable", n.spec.and_then(|s| s.unschedulable).unwrap_or(false).to_string());
    o.heading(0, "Addresses");
    for a in status.addresses.iter().flatten() {
        o.line(2, format!("{:<14} {}", a.type_, a.address));
    }
    for (label, m) in [("Capacity", &status.capacity), ("Allocatable", &status.allocatable)] {
        o.heading(0, label);
        for (k, v) in m.iter().flatten() {
            o.line(2, format!("{k:<20} {}", v.0));
        }
    }
    o.heading(0, "Conditions");
    for c in status.conditions.iter().flatten() {
        o.line(2, format!("{:<20} {:<8} {}", c.type_, c.status, c.reason.as_deref().unwrap_or("")));
    }
}

fn secret(o: &mut Out, obj: &DynamicObject) {
    let s = typed::<Secret>(obj).unwrap_or_default();
    o.field(0, "Type", s.type_.as_deref().unwrap_or("Opaque"));
    o.heading(0, "Data");
    // Sizes only, as kubectl does.
    for (k, v) in s.data.iter().flatten() {
        o.line(2, format!("{k}: {} bytes", v.0.len()));
    }
}

fn generic(o: &mut Out, obj: &DynamicObject) {
    for section in ["spec", "status", "data"] {
        let Some(v) = obj.data.get(section).filter(|v| !matches!(v, Value::Null)) else { continue };
        o.heading(0, &format!("{}{}", section[..1].to_uppercase(), &section[1..]));
        let text = serde_saphyr::to_string(v).unwrap_or_default();
        for l in text.lines() {
            o.line(2, l);
        }
    }
}

fn events_section(o: &mut Out, events: &[Event]) {
    if events.is_empty() {
        o.field(0, "Events", "<none>");
        return;
    }
    o.heading(0, "Events");
    let when = |e: &Event| {
        e.last_timestamp
            .as_ref()
            .map(|t| t.0.as_second())
            .or_else(|| e.event_time.as_ref().map(|t| t.0.as_second()))
            .or_else(|| e.metadata.creation_timestamp.as_ref().map(|t| t.0.as_second()))
    };
    let mut events: Vec<&Event> = events.iter().collect();
    events.sort_by_key(|e| when(e));
    o.line(2, format!("{:<8} {:<22} {:>6}  {:<5} {:<24} MESSAGE", "TYPE", "REASON", "AGE", "COUNT", "FROM"));
    for e in events {
        let age = when(e).map(|t| o.age(t)).unwrap_or_default();
        let from = e.source.as_ref().and_then(|s| s.component.clone()).or_else(|| e.reporting_component.clone());
        o.line(
            2,
            format!(
                "{:<8} {:<22} {:>6}  {:<5} {:<24} {}",
                e.type_.as_deref().unwrap_or(""),
                e.reason.as_deref().unwrap_or(""),
                age,
                e.count.unwrap_or(1),
                from.unwrap_or_default(),
                e.message.as_deref().unwrap_or("").trim().replace('\n', " ")
            ),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const NOW: i64 = 1_767_225_600 + 3600;

    fn obj(v: Value) -> DynamicObject {
        serde_json::from_value(v).unwrap()
    }

    fn event(reason: &str, msg: &str) -> Event {
        serde_json::from_value(json!({
            "metadata": {"name": "e"}, "involvedObject": {"kind": "Pod", "name": "p"},
            "type": "Warning", "reason": reason, "message": msg, "count": 3,
            "lastTimestamp": "2026-01-01T00:30:00Z", "source": {"component": "kubelet"}
        }))
        .unwrap()
    }

    #[test]
    fn pod_summary_and_events() {
        let p = obj(json!({
            "apiVersion": "v1", "kind": "Pod",
            "metadata": {"name": "web-1", "namespace": "shop", "creationTimestamp": "2026-01-01T00:00:00Z",
                         "labels": {"app": "web"},
                         "annotations": {"kubectl.kubernetes.io/last-applied-configuration": "{...}"},
                         "ownerReferences": [{"apiVersion": "apps/v1", "kind": "ReplicaSet", "name": "web-7d", "uid": "u"}]},
            "spec": {"nodeName": "node-a", "containers": [{"name": "app", "image": "nginx:1.27",
                     "ports": [{"containerPort": 80}], "env": [{"name": "DB_PASSWORD", "value": "hunter2"}]}]},
            "status": {"phase": "Running", "podIP": "10.0.0.7", "containerStatuses": [
                {"name": "app", "ready": true, "restartCount": 1, "image": "nginx", "imageID": "",
                 "state": {"running": {"startedAt": "2026-01-01T00:00:00Z"}}}]}
        }));
        let d = render(&p, &[event("BackOff", "Back-off restarting")], NOW);
        for want in [
            "Name:            web-1",
            "Namespace:       shop",
            "Labels:          app=web",
            "Annotations:     <none>",
            "Created:         2026-01-01T00:00:00Z (60m ago)",
            "Controlled by:   ReplicaSet/web-7d",
            "Status:          Running",
            "Node:            node-a",
            "  app:",
            "    Image:       nginx:1.27",
            "    Ports:       80/TCP",
            "    State:       Running, started 60m ago",
            "    Restarts:    1",
            "    Env:         DB_PASSWORD",
            "Warning  BackOff",
            "Back-off restarting",
        ] {
            assert!(d.contains(want), "missing {want:?} in\n{d}");
        }
        assert!(!d.contains("hunter2"), "env values never shown");
    }

    #[test]
    fn secret_shows_sizes_only() {
        let s = obj(json!({"apiVersion": "v1", "kind": "Secret", "metadata": {"name": "db"},
                           "data": {"password": "aHVudGVyMg=="}}));
        let d = render(&s, &[], NOW);
        assert!(d.contains("password: 7 bytes"), "{d}");
        assert!(!d.contains("aHVudGVyMg") && !d.contains("hunter2"));
        assert!(d.contains("Events:          <none>"), "{d}");
    }

    #[test]
    fn generic_kinds_show_spec_and_status() {
        let c = obj(json!({"apiVersion": "stable.example.com/v1", "kind": "CronTab", "metadata": {"name": "c"},
                           "spec": {"cronSpec": "0 1 * * *"}, "status": {"ok": true}}));
        let d = render(&c, &[], NOW);
        assert!(d.contains("Spec:\n  cronSpec: 0 1 * * *"), "{d}");
        assert!(d.contains("Status:\n  ok: true"), "{d}");
    }
}
