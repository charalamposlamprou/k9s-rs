//! Why no node takes a pod the scheduler couldn't place, in numbers and names.

use std::collections::BTreeMap;

use k8s_openapi::api::core::v1::{Node, NodeSelectorRequirement, NodeSelectorTerm, Pod, PodSpec, Taint, Toleration};
use k8s_openapi::apimachinery::pkg::api::resource::Quantity;

use crate::model::quantity;

/// Nodes named (taints, cordons) before `… and N more`.
const MAX_NODES: usize = 3;
/// The taint the node controller puts on a cordoned node; `cordoned` says it.
const CORDON_TAINT: &str = "node.kubernetes.io/unschedulable";
/// Other values of a nodeSelector key named before `… N more`.
const MAX_VALUES: usize = 5;

/// Lines that say why no node in `nodes` takes `pod`:
/// `requests cpu 64, memory 512Gi; largest node allows cpu 8, memory 7.6Gi`,
/// `nodeSelector disk=ssd: no node has this label`, `required node affinity
/// matches no node`, `node n1: taint k=v:NoSchedule not tolerated`, `node n2:
/// cordoned`. Empty without nodes, or when some node passes all of these
/// checks: then the scheduler's own message is the story (resources in use,
/// ports, pod affinity).
pub(super) fn reasons(pod: &Pod, nodes: &[Node]) -> Vec<String> {
    let Some(spec) = pod.spec.as_ref().filter(|_| !nodes.is_empty()) else { return Vec::new() };
    let selector = spec.node_selector.clone().unwrap_or_default();
    let terms = spec
        .affinity
        .as_ref()
        .and_then(|a| a.node_affinity.as_ref())
        .and_then(|a| a.required_during_scheduling_ignored_during_execution.as_ref())
        .map(|r| r.node_selector_terms.as_slice());
    let tolerations = spec.tolerations.as_deref().unwrap_or_default();
    let requests = requests(spec);

    let selected =
        |n: &Node| selector.iter().all(|(k, v)| label(n, k) == Some(v)) && terms.is_none_or(|t| affine(t, n));
    let untolerated = |n| untolerated(n, tolerations);
    let cordoned = |n| cordoned(n, tolerations);
    let open: Vec<&Node> = nodes.iter().filter(|n| !cordoned(n) && untolerated(n).is_empty()).collect();
    let fits = |n: &Node| requests.iter().all(|(r, want)| *want <= allocatable(n, r));
    if open.iter().any(|n| selected(n) && fits(n)) {
        return Vec::new();
    }

    let mut out = Vec::new();
    // Bigger than every node it could go to (those its selector picks, else
    // any open one), whatever runs there.
    let picked: Vec<&Node> = open.iter().copied().filter(|n| selected(n)).collect();
    let candidates = if picked.is_empty() { &open } else { &picked };
    let too_big: Vec<(String, String)> = requests
        .iter()
        .map(|(r, want)| (r.as_str(), *want, candidates.iter().map(|n| allocatable(n, r)).max().unwrap_or(0)))
        .filter(|(_, want, largest)| want > largest)
        .map(|(r, want, largest)| {
            let (w, l) = shown(r, want, largest);
            (format!("{r} {w}"), format!("{r} {l}"))
        })
        .collect();
    if !too_big.is_empty() && !open.is_empty() {
        let (wants, allows): (Vec<String>, Vec<String>) = too_big.into_iter().unzip();
        out.push(format!("requests {}; largest node allows {}", wants.join(", "), allows.join(", ")));
    }
    for (k, v) in &selector {
        if nodes.iter().any(|n| label(n, k) == Some(v)) {
            continue;
        }
        let mut others: Vec<&str> = nodes.iter().filter_map(|n| label(n, k)).map(String::as_str).collect();
        others.sort_unstable();
        others.dedup();
        if others.is_empty() {
            out.push(format!("nodeSelector {k}={v}: no node has this label"));
        } else {
            let more = others.len().saturating_sub(MAX_VALUES);
            let mut list = others.into_iter().take(MAX_VALUES).collect::<Vec<_>>().join(", ");
            if more > 0 {
                list.push_str(&format!(", … {more} more"));
            }
            out.push(format!("nodeSelector: no node has {k}={v} (nodes have: {list})"));
        }
    }
    if let Some(t) = terms
        && !nodes.iter().any(|n| affine(t, n))
    {
        out.push("required node affinity matches no node".to_owned());
    }
    let named: Vec<String> = nodes
        .iter()
        .filter(|n| selected(n))
        .filter_map(|n| {
            let name = n.metadata.name.as_deref().unwrap_or("?");
            if cordoned(n) {
                return Some(format!("node {name}: cordoned"));
            }
            let taints = untolerated(n);
            (!taints.is_empty()).then(|| {
                let list: Vec<String> = taints.iter().map(|t| show_taint(t)).collect();
                let s = if list.len() == 1 { "" } else { "s" };
                format!("node {name}: taint{s} {} not tolerated", list.join(", "))
            })
        })
        .collect();
    let more = named.len().saturating_sub(MAX_NODES);
    out.extend(named.into_iter().take(MAX_NODES));
    if more > 0 {
        out.push(format!("… and {more} more"));
    }
    out
}

fn unschedulable(n: &Node) -> bool {
    n.spec.as_ref().and_then(|s| s.unschedulable) == Some(true)
}

/// Cordoned for a pod with `tolerations`: a DaemonSet's pods tolerate the
/// cordon taint and may still go there.
fn cordoned(n: &Node, tolerations: &[Toleration]) -> bool {
    let cordon = Taint { key: CORDON_TAINT.into(), effect: "NoSchedule".into(), ..Taint::default() };
    unschedulable(n) && !tolerations.iter().any(|t| tolerates(t, &cordon))
}

/// `n`'s taints that keep a pod with `tolerations` off it (a cordoned node's own is `cordoned`).
fn untolerated<'a>(n: &'a Node, tolerations: &[Toleration]) -> Vec<&'a Taint> {
    let taints = n.spec.as_ref().and_then(|s| s.taints.as_deref()).unwrap_or_default();
    taints
        .iter()
        .filter(|t| matches!(t.effect.as_str(), "NoSchedule" | "NoExecute"))
        .filter(|t| !(unschedulable(n) && t.key == CORDON_TAINT))
        .filter(|t| !tolerations.iter().any(|tol| tolerates(tol, t)))
        .collect()
}

/// What the scheduler counts a pod as requesting, by resource: its
/// containers' requests summed (sidecar init containers too), or a regular
/// init container's (with the sidecars started before it) when that is
/// more; plus the pod's overhead. CPU in millicores, the rest in units.
fn requests(spec: &PodSpec) -> BTreeMap<String, u64> {
    let of = |r: Option<&BTreeMap<String, Quantity>>| -> BTreeMap<String, u64> {
        r.into_iter().flatten().filter_map(|(k, q)| Some((k.clone(), amount(k, &q.0)?))).collect()
    };
    let add = |into: &mut BTreeMap<String, u64>, from: &BTreeMap<String, u64>| {
        for (k, v) in from {
            *into.entry(k.clone()).or_default() += v;
        }
    };
    let mut total = BTreeMap::new();
    for c in &spec.containers {
        add(&mut total, &of(c.resources.as_ref().and_then(|r| r.requests.as_ref())));
    }
    let (mut sidecars, mut init_max) = (BTreeMap::new(), BTreeMap::<String, u64>::new());
    for c in spec.init_containers.iter().flatten() {
        let r = of(c.resources.as_ref().and_then(|r| r.requests.as_ref()));
        if c.restart_policy.as_deref() == Some("Always") {
            add(&mut sidecars, &r);
            continue;
        }
        let mut with = sidecars.clone();
        add(&mut with, &r);
        for (k, v) in with {
            let m = init_max.entry(k).or_default();
            *m = (*m).max(v);
        }
    }
    add(&mut total, &sidecars);
    for (k, v) in init_max {
        let t = total.entry(k).or_default();
        *t = (*t).max(v);
    }
    add(&mut total, &of(spec.overhead.as_ref()));
    total.retain(|_, v| *v > 0);
    total
}

fn amount(resource: &str, q: &str) -> Option<u64> {
    if resource == "cpu" { quantity::cpu_milli(q) } else { quantity::bytes(q) }
}

fn show(resource: &str, amount: u64) -> String {
    match resource {
        "cpu" => quantity::spec_cpu(amount),
        "memory" | "ephemeral-storage" => quantity::spec_mem(amount),
        r if r.starts_with("hugepages-") => quantity::spec_mem(amount),
        _ => amount.to_string(),
    }
}

/// A request and an allowance as shown, in the finer unit (`8040m`,
/// `8200Mi`) when the usual one would make them read the same.
fn shown(resource: &str, want: u64, largest: u64) -> (String, String) {
    let (w, l) = (show(resource, want), show(resource, largest));
    if w != l {
        return (w, l);
    }
    match resource {
        "cpu" => (format!("{want}m"), format!("{largest}m")),
        // The request rounded up and the allowance down: they still differ.
        _ if w.ends_with('i') => (format!("{}Mi", want.div_ceil(1 << 20)), format!("{}Mi", largest >> 20)),
        _ => (w, l),
    }
}

fn allocatable(n: &Node, resource: &str) -> u64 {
    let q = n.status.as_ref().and_then(|s| s.allocatable.as_ref()).and_then(|a| a.get(resource));
    q.and_then(|q| amount(resource, &q.0)).unwrap_or(0)
}

fn label<'a>(n: &'a Node, key: &str) -> Option<&'a String> {
    n.metadata.labels.as_ref()?.get(key)
}

/// Whether `n` satisfies one of the required node affinity terms.
fn affine(terms: &[NodeSelectorTerm], n: &Node) -> bool {
    terms.iter().any(|t| {
        let exprs = t.match_expressions.as_deref().unwrap_or_default();
        let fields = t.match_fields.as_deref().unwrap_or_default();
        // An empty term matches no node.
        (!exprs.is_empty() || !fields.is_empty())
            && exprs.iter().all(|r| satisfies(r, label(n, &r.key).map(String::as_str)))
            && fields.iter().all(|r| satisfies(r, n.metadata.name.as_deref().filter(|_| r.key == "metadata.name")))
    })
}

fn satisfies(r: &NodeSelectorRequirement, value: Option<&str>) -> bool {
    let values = r.values.as_deref().unwrap_or_default();
    let number = |s: &str| s.parse::<i64>().ok();
    match r.operator.as_str() {
        "In" => value.is_some_and(|v| values.iter().any(|x| x == v)),
        "NotIn" => value.is_none_or(|v| !values.iter().any(|x| x == v)),
        "Exists" => value.is_some(),
        "DoesNotExist" => value.is_none(),
        "Gt" => matches!((value.and_then(number), values.first().and_then(|x| number(x))), (Some(v), Some(x)) if v > x),
        "Lt" => matches!((value.and_then(number), values.first().and_then(|x| number(x))), (Some(v), Some(x)) if v < x),
        _ => false,
    }
}

fn tolerates(tol: &Toleration, taint: &Taint) -> bool {
    if tol.effect.as_deref().is_some_and(|e| !e.is_empty() && e != taint.effect) {
        return false;
    }
    match tol.operator.as_deref() {
        Some("Exists") => tol.key.as_deref().is_none_or(|k| k.is_empty() || k == taint.key),
        _ => {
            tol.key.as_deref() == Some(taint.key.as_str())
                && tol.value.as_deref().unwrap_or_default() == taint.value.as_deref().unwrap_or_default()
        }
    }
}

/// `key[=value]:effect`
fn show_taint(t: &Taint) -> String {
    match t.value.as_deref().filter(|v| !v.is_empty()) {
        Some(v) => format!("{}={v}:{}", t.key, t.effect),
        None => format!("{}:{}", t.key, t.effect),
    }
}
