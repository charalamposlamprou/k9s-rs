//! Which ports a pod or service offers to forward, and which pod a service reaches.

use k8s_openapi::api::core::v1::{Pod, Service};
use k8s_openapi::apimachinery::pkg::util::intstr::IntOrString;

/// A port offered for forwarding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PortChoice {
    pub label: String,
    /// The port on the pod (for a service: the service port, as shown to the user).
    pub remote: u16,
}

fn is_tcp(protocol: &Option<String>) -> bool {
    protocol.as_deref().is_none_or(|p| p == "TCP")
}

fn port(n: i32) -> Option<u16> {
    u16::try_from(n).ok().filter(|p| *p > 0)
}

/// Every TCP port the pod's containers declare, labelled `<container>/<name or number>/TCP`.
pub fn pod_ports(pod: &Pod) -> Vec<PortChoice> {
    let Some(spec) = &pod.spec else { return Vec::new() };
    spec.containers
        .iter()
        .flat_map(|c| {
            c.ports.iter().flatten().filter(|p| is_tcp(&p.protocol)).filter_map(move |p| {
                let remote = port(p.container_port)?;
                let what = p.name.clone().unwrap_or_else(|| remote.to_string());
                Some(PortChoice { label: format!("{}/{what}/TCP", c.name), remote })
            })
        })
        .collect()
}

/// Every TCP port of the service with its `targetPort` (the port number if unset), labelled
/// `<name or number>/TCP`, plus ` → <targetPort>` when that differs from the port.
pub fn service_ports(svc: &Service) -> Vec<(PortChoice, IntOrString)> {
    let Some(spec) = &svc.spec else { return Vec::new() };
    spec.ports
        .iter()
        .flatten()
        .filter(|p| is_tcp(&p.protocol))
        .filter_map(|p| {
            let remote = port(p.port)?;
            let target = p.target_port.clone().unwrap_or(IntOrString::Int(p.port));
            let what = p.name.clone().unwrap_or_else(|| remote.to_string());
            let mut label = format!("{what}/TCP");
            if target != IntOrString::Int(p.port) {
                label.push_str(&format!(" → {}", target_text(&target)));
            }
            Some((PortChoice { label, remote }, target))
        })
        .collect()
}

fn target_text(t: &IntOrString) -> String {
    match t {
        IntOrString::Int(n) => n.to_string(),
        IntOrString::String(s) => s.clone(),
    }
}

/// The local port to suggest: the remote one, or remote + 8000 below 1024 (privileged).
pub fn default_local(remote: u16) -> u16 {
    if remote < 1024 { remote + 8000 } else { remote }
}

fn is_ready(pod: &Pod) -> bool {
    pod.metadata.deletion_timestamp.is_none()
        && pod
            .status
            .as_ref()
            .and_then(|s| s.conditions.as_ref())
            .is_some_and(|cs| cs.iter().any(|c| c.type_ == "Ready" && c.status == "True"))
}

fn matches(pod: &Pod, selector: &std::collections::BTreeMap<String, String>) -> bool {
    let labels = pod.metadata.labels.as_ref();
    selector.iter().all(|(k, v)| labels.and_then(|l| l.get(k)) == Some(v))
}

/// The ready pod (first by name) behind the service, and the container port `target` means on it.
pub fn resolve_service(svc: &Service, target: &IntOrString, pods: &[Pod]) -> Result<(String, u16), String> {
    let selector = svc
        .spec
        .as_ref()
        .and_then(|s| s.selector.as_ref())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "service has no selector, so no pod to forward to".to_string())?;
    let pod = pods
        .iter()
        .filter(|p| matches(p, selector) && is_ready(p))
        .min_by_key(|p| p.metadata.name.clone())
        .ok_or_else(|| "no ready pod behind this service".to_string())?;
    let name = pod.metadata.name.clone().unwrap_or_default();
    let remote = match target {
        IntOrString::Int(n) => port(*n).ok_or_else(|| format!("invalid target port {n}"))?,
        IntOrString::String(want) => pod
            .spec
            .iter()
            .flat_map(|s| &s.containers)
            .flat_map(|c| c.ports.iter().flatten())
            .find(|p| is_tcp(&p.protocol) && p.name.as_deref() == Some(want))
            .and_then(|p| port(p.container_port))
            .ok_or_else(|| format!("pod {name} has no container port named \"{want}\""))?,
    };
    Ok((name, remote))
}

/// What a running forward reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForwardInfo {
    pub id: u64,
    /// What it reaches, e.g. "pod shop/web-1".
    pub target: String,
    /// The object it was started on, to find its rows.
    pub kind: ForwardTarget,
    pub local: u16,
    pub remote: u16,
    /// Connections open right now.
    pub connections: u64,
    pub state: ForwardState,
}

/// The object a forward was started on: a pod, or a service (pinned to
/// one of its pods, which the label names).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardTarget {
    Pod { namespace: String, name: String },
    Service { namespace: String, name: String },
}

impl ForwardTarget {
    /// Whether this is the pod (`service` false) or the service named
    /// `namespace`/`name`.
    pub fn is(&self, service: bool, namespace: &str, name: &str) -> bool {
        match self {
            Self::Pod { namespace: ns, name: n } => !service && ns == namespace && n == name,
            Self::Service { namespace: ns, name: n } => service && ns == namespace && n == name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardState {
    Listening,
    /// The last connection couldn't reach the pod; still listening.
    Error(String),
}

#[cfg(test)]
mod tests {
    use super::*;
    use k8s_openapi::api::core::v1::{
        Container, ContainerPort, PodCondition, PodSpec, PodStatus, ServicePort, ServiceSpec,
    };
    use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, Time};
    use std::collections::BTreeMap;

    fn cport(name: Option<&str>, n: i32, proto: Option<&str>) -> ContainerPort {
        ContainerPort {
            name: name.map(String::from),
            container_port: n,
            protocol: proto.map(String::from),
            ..Default::default()
        }
    }

    fn pod(name: &str, app: &str, ready: &str, ports: Vec<ContainerPort>) -> Pod {
        Pod {
            metadata: ObjectMeta {
                name: Some(name.into()),
                labels: Some(BTreeMap::from([("app".to_string(), app.to_string())])),
                ..Default::default()
            },
            spec: Some(PodSpec {
                containers: vec![Container { name: "main".into(), ports: Some(ports), ..Default::default() }],
                ..Default::default()
            }),
            status: Some(PodStatus {
                conditions: Some(vec![PodCondition {
                    type_: "Ready".into(),
                    status: ready.into(),
                    ..Default::default()
                }]),
                ..Default::default()
            }),
        }
    }

    fn sport(name: Option<&str>, port: i32, target: Option<IntOrString>, proto: Option<&str>) -> ServicePort {
        ServicePort {
            name: name.map(String::from),
            port,
            target_port: target,
            protocol: proto.map(String::from),
            ..Default::default()
        }
    }

    fn svc(selector: Option<&[(&str, &str)]>, ports: Vec<ServicePort>) -> Service {
        Service {
            spec: Some(ServiceSpec {
                selector: selector.map(|s| s.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()),
                ports: Some(ports),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn pod_ports_label_name_or_number_and_skip_udp() {
        let p = pod(
            "a",
            "web",
            "True",
            vec![cport(Some("http"), 8080, Some("TCP")), cport(None, 9090, None), cport(Some("dns"), 53, Some("UDP"))],
        );
        let got = pod_ports(&p);
        assert_eq!(
            got,
            vec![
                PortChoice { label: "main/http/TCP".into(), remote: 8080 },
                PortChoice { label: "main/9090/TCP".into(), remote: 9090 },
            ]
        );
    }

    #[test]
    fn pod_ports_empty_without_spec() {
        assert!(pod_ports(&Pod::default()).is_empty());
    }

    #[test]
    fn service_ports_labels_and_targets() {
        let s = svc(
            Some(&[("app", "web")]),
            vec![
                sport(Some("http"), 80, Some(IntOrString::Int(8080)), None),
                sport(None, 5432, None, Some("TCP")),
                sport(Some("admin"), 9000, Some(IntOrString::String("adm".into())), None),
                sport(Some("dns"), 53, None, Some("UDP")),
            ],
        );
        let got = service_ports(&s);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].0, PortChoice { label: "http/TCP → 8080".into(), remote: 80 });
        assert_eq!(got[0].1, IntOrString::Int(8080));
        assert_eq!(got[1].0, PortChoice { label: "5432/TCP".into(), remote: 5432 });
        assert_eq!(got[1].1, IntOrString::Int(5432));
        assert_eq!(got[2].0.label, "admin/TCP → adm");
        assert_eq!(got[2].1, IntOrString::String("adm".into()));
    }

    #[test]
    fn default_local_shifts_privileged_ports() {
        assert_eq!(default_local(80), 8080);
        assert_eq!(default_local(1023), 9023);
        assert_eq!(default_local(1024), 1024);
        assert_eq!(default_local(5432), 5432);
    }

    #[test]
    fn resolves_numeric_target_to_first_ready_pod_by_name() {
        let s = svc(Some(&[("app", "web")]), vec![]);
        let pods = vec![
            pod("web-b", "web", "True", vec![]),
            pod("web-a", "web", "True", vec![]),
            pod("web-0", "web", "False", vec![]),
            pod("other", "db", "True", vec![]),
        ];
        assert_eq!(resolve_service(&s, &IntOrString::Int(8080), &pods), Ok(("web-a".into(), 8080)));
    }

    #[test]
    fn resolves_named_target_against_the_chosen_pod() {
        let s = svc(Some(&[("app", "web")]), vec![]);
        let pods = vec![pod("web-a", "web", "True", vec![cport(Some("http"), 8080, None)])];
        assert_eq!(resolve_service(&s, &IntOrString::String("http".into()), &pods), Ok(("web-a".into(), 8080)));
    }

    #[test]
    fn named_target_without_matching_container_port_errors_naming_it() {
        let s = svc(Some(&[("app", "web")]), vec![]);
        let pods =
            vec![pod("web-a", "web", "True", vec![cport(None, 8080, None), cport(Some("http"), 53, Some("UDP"))])];
        let err = resolve_service(&s, &IntOrString::String("http".into()), &pods).unwrap_err();
        assert!(err.contains("\"http\""), "{err}");
    }

    #[test]
    fn no_ready_pod_errors() {
        let s = svc(Some(&[("app", "web")]), vec![]);
        let mut terminating = pod("web-b", "web", "True", vec![]);
        terminating.metadata.deletion_timestamp = Some(Time(k8s_openapi::jiff::Timestamp::UNIX_EPOCH));
        let pods = vec![pod("web-a", "web", "False", vec![]), terminating, pod("db", "db", "True", vec![])];
        let err = resolve_service(&s, &IntOrString::Int(80), &pods).unwrap_err();
        assert!(err.contains("no ready pod"), "{err}");
        assert!(resolve_service(&s, &IntOrString::Int(80), &[]).is_err());
    }

    #[test]
    fn service_without_selector_errors() {
        let pods = vec![pod("web-a", "web", "True", vec![])];
        assert!(resolve_service(&svc(None, vec![]), &IntOrString::Int(80), &pods).unwrap_err().contains("selector"));
        assert!(resolve_service(&svc(Some(&[]), vec![]), &IntOrString::Int(80), &pods).is_err());
    }

    #[test]
    fn every_selector_label_must_match() {
        let s = svc(Some(&[("app", "web"), ("tier", "fe")]), vec![]);
        let pods = vec![pod("web-a", "web", "True", vec![])];
        assert!(resolve_service(&s, &IntOrString::Int(80), &pods).is_err());
    }
}
