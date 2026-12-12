//! Xray: how objects relate, as a tree. Down from a workload or an Argo CD
//! Application to its ReplicaSets, pods, containers and what they use; up
//! ("used by") from a Secret, ConfigMap, PersistentVolumeClaim or
//! ServiceAccount to the pods and workloads that use it. Built from objects
//! already fetched, matched in memory; nothing here talks to the cluster,
//! and a Secret is only ever a name read from a pod spec.

use std::collections::{BTreeSet, HashMap};

use kube::core::DynamicObject;
use serde_json::Value;

use super::argo::{app_summary, remote_cluster, rollout_summary};
use super::columns::ColumnSet;
use super::drift::ManagedRef;
use super::pod_status;
use super::registry::{ObjectRef, ResourceKind};
use super::revisions::{WorkloadKind, replicaset_roles};
use super::row::Health;

/// Past this many children, a node lists the first ones (problems first)
/// and `… and N more`.
const MAX_CHILDREN: usize = 200;
/// The users of the `default` ServiceAccount listed before `… and N more`.
const DEFAULT_SA_USERS: usize = 50;
/// The service account token volume the API server adds to every pod.
const TOKEN_VOLUME: &str = "kube-api-access-";
/// The ConfigMap the token volume reads in every namespace.
const ROOT_CA: &str = "kube-root-ca.crt";
const MIRROR: &str = "kubernetes.io/config.mirror";
/// How deep an app-of-apps is expanded from the data at hand.
const MAX_APP_DEPTH: usize = 5;
/// How many owners up a chain is followed.
const MAX_CHAIN: usize = 8;

/// The objects a tree is built from: each kind's list, by API group and kind.
#[derive(Debug, Clone, Default)]
pub struct Objects {
    pub by_kind: HashMap<(String, String), Vec<DynamicObject>>,
    /// The kinds as the cluster serves them, from [`Objects::add_list`].
    kinds: Vec<ResourceKind>,
}

impl Objects {
    /// Adds `items` to the `kind`'s (in `group`) list.
    pub fn add(&mut self, group: &str, kind: &str, items: impl IntoIterator<Item = DynamicObject>) {
        self.by_kind.entry((group.to_owned(), kind.to_owned())).or_default().extend(items);
    }

    /// Adds a fetched list of `kind`, keeping the kind for the nodes' refs.
    pub fn add_list(&mut self, kind: &ResourceKind, items: impl IntoIterator<Item = DynamicObject>) {
        if !self.kinds.iter().any(|k| k.group == kind.group && k.kind == kind.kind) {
            self.kinds.push(kind.clone());
        }
        self.add(&kind.group, &kind.kind, items);
    }

    pub fn with(mut self, group: &str, kind: &str, items: Vec<DynamicObject>) -> Self {
        self.add(group, kind, items);
        self
    }

    /// Adds what `other` has: an object it has too (same uid, else same
    /// namespace and name) is replaced by `other`'s.
    pub fn merge(&mut self, other: Objects) {
        for k in other.kinds {
            if !self.kinds.iter().any(|m| m.group == k.group && m.kind == k.kind) {
                self.kinds.push(k);
            }
        }
        let id = |o: &DynamicObject| {
            let m = &o.metadata;
            m.uid.clone().unwrap_or_else(|| {
                format!("{}/{}", m.namespace.as_deref().unwrap_or(""), m.name.as_deref().unwrap_or(""))
            })
        };
        for (key, items) in other.by_kind {
            let list = self.by_kind.entry(key).or_default();
            let mut at: HashMap<String, usize> = list.iter().enumerate().map(|(i, o)| (id(o), i)).collect();
            for o in items {
                match at.get(&id(&o)) {
                    Some(&i) => list[i] = o,
                    None => {
                        at.insert(id(&o), list.len());
                        list.push(o);
                    }
                }
            }
        }
    }

    pub fn list(&self, group: &str, kind: &str) -> &[DynamicObject] {
        self.by_kind.get(&(group.to_owned(), kind.to_owned())).map_or(&[], Vec::as_slice)
    }

    /// The kind as added with [`Objects::add_list`], else [`known_kind`].
    fn kind(&self, group: &str, kind: &str) -> ResourceKind {
        self.kinds
            .iter()
            .find(|k| k.group == group && k.kind == kind)
            .cloned()
            .unwrap_or_else(|| known_kind(group, kind))
    }
}

/// What a node is: an object, a pod's container, `… and N more`, or a note.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NodeKind {
    Object(ObjectRef),
    Container { pod: ObjectRef, name: String, init: bool },
    More(usize),
    Note(String),
}

/// One line of the tree and what's under it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    pub kind: NodeKind,
    /// `Deployment web`, `ReplicaSet web-6b7c (canary)`, `Container migrate (init)`.
    pub label: String,
    /// Ready counts, phase or reason; empty when there's nothing to say.
    pub state: String,
    pub health: Health,
    /// How it's used: `env`, `envFrom`, `volume`, `imagePullSecrets`, `serviceAccount`.
    pub how: Option<String>,
    pub collapsed: bool,
    pub children: Vec<Node>,
}

impl Node {
    /// A line that is no object: `can't list rollouts: forbidden`.
    pub fn note(label: impl Into<String>) -> Self {
        let label = label.into();
        Node {
            kind: NodeKind::Note(label.clone()),
            label,
            state: String::new(),
            health: Health::Ok,
            how: None,
            collapsed: false,
            children: Vec::new(),
        }
    }

    /// `… and N more`.
    pub fn more(n: usize) -> Self {
        Node { kind: NodeKind::More(n), ..Node::note(format!("… and {n} more")) }
    }

    fn object(r: ObjectRef, label: String) -> Self {
        Node { kind: NodeKind::Object(r), ..Node::note(label) }
    }
}

/// A shown line: its depth, whether it and each of its ancestors (outermost
/// first, itself last) is the last shown among its siblings (for the tree
/// lines), and the path of child indexes from the roots to its node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Flat {
    pub depth: usize,
    pub last: Vec<bool>,
    pub node_path: Vec<usize>,
}

/// (group, version, kind, plural) of the kinds xray shows.
const KNOWN: &[(&str, &str, &str, &str)] = &[
    ("", "v1", "Pod", "pods"),
    ("", "v1", "Service", "services"),
    ("", "v1", "ConfigMap", "configmaps"),
    ("", "v1", "Secret", "secrets"),
    ("", "v1", "ServiceAccount", "serviceaccounts"),
    ("", "v1", "PersistentVolumeClaim", "persistentvolumeclaims"),
    ("", "v1", "Namespace", "namespaces"),
    ("", "v1", "Node", "nodes"),
    ("apps", "v1", "Deployment", "deployments"),
    ("apps", "v1", "StatefulSet", "statefulsets"),
    ("apps", "v1", "DaemonSet", "daemonsets"),
    ("apps", "v1", "ReplicaSet", "replicasets"),
    ("batch", "v1", "Job", "jobs"),
    ("batch", "v1", "CronJob", "cronjobs"),
    ("argoproj.io", "v1alpha1", "Rollout", "rollouts"),
    ("argoproj.io", "v1alpha1", "Application", "applications"),
];

/// A kind by group and kind, for the refs of the nodes: the kinds xray
/// shows as the API serves them; any other a guess (`v1`, `<kind>s`).
pub fn known_kind(group: &str, kind: &str) -> ResourceKind {
    let (version, plural) = KNOWN.iter().find(|(g, _, k, _)| *g == group && *k == kind).map_or_else(
        || ("v1".to_owned(), format!("{}s", kind.to_lowercase())),
        |(_, v, _, p)| (v.to_string(), p.to_string()),
    );
    let verbs = ["get", "list", "watch"];
    ResourceKind {
        group: group.to_owned(),
        version,
        kind: kind.to_owned(),
        plural,
        singular: kind.to_lowercase(),
        short_names: Vec::new(),
        namespaced: !matches!(kind, "Namespace" | "Node"),
        verbs: verbs.iter().map(|v| v.to_string()).collect(),
    }
}

/// The tree under `root` (a workload, pod or Service): what it runs and
/// what that uses. A Secret, ConfigMap, PersistentVolumeClaim or
/// ServiceAccount gets its users ([`up`]), an Argo CD Application its
/// resources ([`app`]).
pub fn down(root: &ObjectRef, objs: &Objects) -> Node {
    let ix = Index::new(objs);
    let ns = root.namespace.as_deref().unwrap_or_default();
    let (group, kind) = (root.kind.group.as_str(), root.kind.kind.as_str());
    if Target::of(group, kind).is_some() {
        return ix.up_ref(root, &ix.users_in(ns));
    }
    if (group, kind) == ("argoproj.io", "Application")
        && let Some(e) = ix.find(group, kind, ns, &root.name)
    {
        return ix.app_node(e.obj, &mut Vec::new());
    }
    ix.down_ref(root)
}

/// `target` (a Secret, ConfigMap, PersistentVolumeClaim or ServiceAccount)
/// and everything in its namespace that uses it: each workload whose pod
/// template does (scaled to 0 or suspended too) and each pod that does,
/// under its chain of owners.
pub fn up(target: &ObjectRef, objs: &Objects) -> Node {
    let ix = Index::new(objs);
    ix.up_ref(target, &ix.users_in(target.namespace.as_deref().unwrap_or_default()))
}

/// An Argo CD Application and the resources it manages (`status.resources`),
/// each workload expanded as by [`down`]; child apps folded.
pub fn app(app: &DynamicObject, objs: &Objects) -> Node {
    Index::new(objs).app_node(app, &mut Vec::new())
}

/// One tree for each object of `kind` in `ns` (`None`: every namespace),
/// by namespace and name.
pub fn forest(kind: &ResourceKind, ns: Option<&str>, objs: &Objects) -> Vec<Node> {
    let ix = Index::new(objs);
    let mut entries: Vec<Entry> = objs
        .list(&kind.group, &kind.kind)
        .iter()
        .map(|o| Entry { group: &kind.group, kind: &kind.kind, obj: o })
        .filter(|e| ns.is_none_or(|ns| e.ns() == ns))
        .collect();
    entries.sort_by(|a, b| (a.ns(), a.name()).cmp(&(b.ns(), b.name())));
    let mut users: HashMap<&str, Users> = HashMap::new();
    entries
        .into_iter()
        .map(|e| match Target::of(e.group, e.kind) {
            Some(_) => {
                let users = users.entry(e.ns()).or_insert_with(|| ix.users_in(e.ns()));
                ix.up_ref(&ix.object_ref(e), users)
            }
            None if (e.group, e.kind) == ("argoproj.io", "Application") => ix.app_node(e.obj, &mut Vec::new()),
            None => ix.down_entry(e),
        })
        .collect()
}

/// The lists (group, plural) a tree from an object of `root_kind` is built
/// from, in its namespace. Never Secrets: listing them brings their data.
pub fn needs(root_kind: &ResourceKind) -> Vec<(String, String)> {
    const PODS: [(&str, &str); 3] = [("", "pods"), ("", "services"), ("", "persistentvolumeclaims")];
    const USERS: [(&str, &str); 8] = [
        ("", "pods"),
        ("apps", "replicasets"),
        ("apps", "deployments"),
        ("apps", "statefulsets"),
        ("apps", "daemonsets"),
        ("batch", "jobs"),
        ("batch", "cronjobs"),
        ("argoproj.io", "rollouts"),
    ];
    let own = (root_kind.group.as_str(), root_kind.plural.as_str());
    let lists: Vec<(&str, &str)> = match own {
        ("apps", "deployments") | ("argoproj.io", "rollouts") => {
            PODS.into_iter().chain([own, ("apps", "replicasets")]).collect()
        }
        ("apps", "statefulsets" | "daemonsets" | "replicasets") | ("batch", "jobs") => {
            PODS.into_iter().chain([own]).collect()
        }
        ("batch", "cronjobs") => PODS.into_iter().chain([own, ("batch", "jobs")]).collect(),
        ("", "pods") => PODS.to_vec(),
        ("", "services") => vec![("", "pods"), own],
        ("", "secrets") => USERS.to_vec(),
        ("", "configmaps" | "serviceaccounts" | "persistentvolumeclaims") => USERS.into_iter().chain([own]).collect(),
        ("argoproj.io", "applications") => {
            USERS.into_iter().chain([own, ("", "services"), ("", "persistentvolumeclaims")]).collect()
        }
        _ => Vec::new(),
    };
    let mut out: Vec<(String, String)> = Vec::new();
    for (g, p) in lists {
        if !out.iter().any(|(og, op)| og == g && op == p) {
            out.push((g.to_owned(), p.to_owned()));
        }
    }
    out
}

// ---- flattening for display ----

/// The lines to show, depth first. A folded node's children are hidden.
/// With a `filter` (any case, in the label), only matches and their
/// ancestors; with `faults_only`, only nodes whose own health is Error or
/// Warn and their ancestors; either looks inside folded nodes too.
pub fn flatten(roots: &[Node], filter: &str, faults_only: bool) -> Vec<Flat> {
    struct Kept {
        index: usize,
        children: Vec<Kept>,
    }
    let filter = filter.to_lowercase();
    let narrowed = !filter.is_empty() || faults_only;
    let wanted = |n: &Node| {
        (filter.is_empty() || n.label.to_lowercase().contains(&filter))
            && (!faults_only || matches!(n.health, Health::Error | Health::Warn))
    };
    fn keep(nodes: &[Node], narrowed: bool, wanted: &dyn Fn(&Node) -> bool) -> Vec<Kept> {
        let mut out = Vec::new();
        for (index, n) in nodes.iter().enumerate() {
            let children = if narrowed || !n.collapsed { keep(&n.children, narrowed, wanted) } else { Vec::new() };
            if !narrowed || !children.is_empty() || wanted(n) {
                out.push(Kept { index, children });
            }
        }
        out
    }
    fn emit(kept: &[Kept], path: &mut Vec<usize>, last: &mut Vec<bool>, out: &mut Vec<Flat>) {
        for (i, k) in kept.iter().enumerate() {
            path.push(k.index);
            last.push(i + 1 == kept.len());
            out.push(Flat { depth: path.len() - 1, last: last.clone(), node_path: path.clone() });
            emit(&k.children, path, last, out);
            path.pop();
            last.pop();
        }
    }
    let kept = keep(roots, narrowed, &wanted);
    let mut out = Vec::new();
    emit(&kept, &mut Vec::new(), &mut Vec::new(), &mut out);
    out
}

/// Folds or unfolds the node at `path`; nothing if there's none.
pub fn toggle(roots: &mut [Node], path: &[usize]) {
    let Some((first, rest)) = path.split_first() else { return };
    let Some(mut n) = roots.get_mut(*first) else { return };
    for i in rest {
        let Some(child) = n.children.get_mut(*i) else { return };
        n = child;
    }
    n.collapsed = !n.collapsed;
}

/// The node at `path` (child indexes from the roots).
pub fn node<'a>(roots: &'a [Node], path: &[usize]) -> Option<&'a Node> {
    let (first, rest) = path.split_first()?;
    rest.iter().try_fold(roots.get(*first)?, |n, i| n.children.get(*i))
}

// ---- what a pod uses ----

/// A kind that can be used by a pod.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Target {
    Secret,
    ConfigMap,
    Claim,
    ServiceAccount,
}

impl Target {
    fn of(group: &str, kind: &str) -> Option<Self> {
        match (group, kind) {
            ("", "Secret") => Some(Self::Secret),
            ("", "ConfigMap") => Some(Self::ConfigMap),
            ("", "PersistentVolumeClaim") => Some(Self::Claim),
            ("", "ServiceAccount") => Some(Self::ServiceAccount),
            _ => None,
        }
    }

    fn kind(self) -> &'static str {
        match self {
            Self::Secret => "Secret",
            Self::ConfigMap => "ConfigMap",
            Self::Claim => "PersistentVolumeClaim",
            Self::ServiceAccount => "ServiceAccount",
        }
    }
}

/// How a pod uses something; the order they're listed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum How {
    Env,
    EnvFrom,
    Volume,
    ImagePullSecrets,
    ServiceAccount,
}

impl How {
    fn text(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::EnvFrom => "envFrom",
            Self::Volume => "volume",
            Self::ImagePullSecrets => "imagePullSecrets",
            Self::ServiceAccount => "serviceAccount",
        }
    }
}

fn how_text(how: &BTreeSet<How>) -> Option<String> {
    (!how.is_empty()).then(|| how.iter().map(|h| h.text()).collect::<Vec<_>>().join(", "))
}

/// Objects used, in the order first seen, each with every way it's used.
#[derive(Debug, Default)]
struct UseList(Vec<(Target, String, BTreeSet<How>)>);

impl UseList {
    fn add(&mut self, target: Target, name: &str, how: How) {
        if name.is_empty() {
            return;
        }
        match self.0.iter_mut().find(|(t, n, _)| *t == target && n == name) {
            Some((_, _, hows)) => {
                hows.insert(how);
            }
            None => self.0.push((target, name.to_owned(), BTreeSet::from([how]))),
        }
    }
}

/// What a pod spec uses: per container (init containers first), then the
/// pod's own (its ServiceAccount, `imagePullSecrets`, claims, volumes no
/// container mounts).
struct Uses {
    containers: Vec<(String, bool, UseList)>,
    pod: UseList,
}

fn text(v: &Value, ptr: &str) -> String {
    v.pointer(ptr).and_then(Value::as_str).unwrap_or_default().to_owned()
}

fn array<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

/// The ConfigMaps, Secrets and claims a volume reads; the token volume none.
/// A generic ephemeral volume's claim is `<pod>-<volume>`, known for a pod only.
fn volume_refs(volume: &Value, pod: Option<&str>) -> Vec<(Target, String)> {
    let name = text(volume, "/name");
    if name.starts_with(TOKEN_VOLUME) {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut add = |t: Target, n: String| {
        if !n.is_empty() {
            out.push((t, n));
        }
    };
    add(Target::ConfigMap, text(volume, "/configMap/name"));
    add(Target::Secret, text(volume, "/secret/secretName"));
    add(Target::Claim, text(volume, "/persistentVolumeClaim/claimName"));
    for source in volume.pointer("/projected/sources").and_then(Value::as_array).into_iter().flatten() {
        add(Target::ConfigMap, text(source, "/configMap/name"));
        add(Target::Secret, text(source, "/secret/name"));
    }
    add(Target::Secret, text(volume, "/csi/nodePublishSecretRef/name"));
    if let (Some(pod), Some(_)) = (pod, volume.get("ephemeral")) {
        add(Target::Claim, format!("{pod}-{name}"));
    }
    out
}

fn uses(spec: &Value, pod: Option<&str>) -> Uses {
    let volumes: Vec<(String, Vec<(Target, String)>)> =
        array(spec, "volumes").map(|v| (text(v, "/name"), volume_refs(v, pod))).collect();
    let mut mounted: BTreeSet<&str> = BTreeSet::new();
    let init = array(spec, "initContainers").map(|c| (c, true));
    let main = array(spec, "containers").map(|c| (c, false));
    let containers = init
        .chain(main)
        .map(|(c, is_init)| {
            let mut list = UseList::default();
            for e in array(c, "env") {
                list.add(Target::ConfigMap, &text(e, "/valueFrom/configMapKeyRef/name"), How::Env);
                list.add(Target::Secret, &text(e, "/valueFrom/secretKeyRef/name"), How::Env);
            }
            for e in array(c, "envFrom") {
                list.add(Target::ConfigMap, &text(e, "/configMapRef/name"), How::EnvFrom);
                list.add(Target::Secret, &text(e, "/secretRef/name"), How::EnvFrom);
            }
            for m in array(c, "volumeMounts") {
                let Some((name, refs)) = volumes.iter().find(|(n, _)| *n == text(m, "/name")) else { continue };
                mounted.insert(name);
                for (t, n) in refs.iter().filter(|(t, _)| *t != Target::Claim) {
                    list.add(*t, n, How::Volume);
                }
            }
            (text(c, "/name"), is_init, list)
        })
        .collect();
    let mut own = UseList::default();
    let account = ["/serviceAccountName", "/serviceAccount"].iter().map(|p| text(spec, p)).find(|a| !a.is_empty());
    own.add(Target::ServiceAccount, account.as_deref().unwrap_or("default"), How::ServiceAccount);
    for s in array(spec, "imagePullSecrets") {
        own.add(Target::Secret, &text(s, "/name"), How::ImagePullSecrets);
    }
    let refs = volumes.iter().flat_map(|(name, refs)| refs.iter().map(move |r| (name, r)));
    for (_, (t, n)) in refs.clone().filter(|(_, (t, _))| *t == Target::Claim) {
        own.add(*t, n, How::Volume);
    }
    for (_, (t, n)) in refs.filter(|(name, (t, _))| *t != Target::Claim && !mounted.contains(name.as_str())) {
        own.add(*t, n, How::Volume);
    }
    Uses { containers, pod: own }
}

/// A workload's pod template's spec; a Rollout with a `workloadRef`, the
/// referenced Deployment's (or ReplicaSet's).
fn template_spec<'a>(ix: &Index<'a>, e: Entry<'a>) -> Option<&'a Value> {
    let d = &e.obj.data;
    match (e.group, e.kind) {
        ("batch", "CronJob") => d.pointer("/spec/jobTemplate/spec/template/spec"),
        ("argoproj.io", "Rollout") if d.pointer("/spec/template").is_none() => {
            let r = d.pointer("/spec/workloadRef")?;
            let group = text(r, "/apiVersion").rsplit_once('/').map(|(g, _)| g.to_owned()).unwrap_or_default();
            let target = ix.find(&group, &text(r, "/kind"), e.ns(), &text(r, "/name"))?;
            target.obj.data.pointer("/spec/template/spec")
        }
        _ => d.pointer("/spec/template/spec"),
    }
}

/// A ReplicaSet a Deployment or Rollout keeps from an earlier revision,
/// scaled to 0: its template isn't run (the owner's own template is).
fn is_old_revision(e: Entry) -> bool {
    let replicas = e.obj.data.pointer("/spec/replicas").and_then(Value::as_i64).unwrap_or(1);
    e.is("apps", "ReplicaSet") && e.owner().is_some() && replicas == 0
}

/// A StatefulSet's claim templates' names: its pods' claims are `<template>-<set>-<ordinal>`.
fn claim_templates(sts: &DynamicObject) -> Vec<String> {
    let templates = sts.data.pointer("/spec/volumeClaimTemplates").and_then(Value::as_array);
    templates.into_iter().flatten().map(|t| text(t, "/metadata/name")).filter(|n| !n.is_empty()).collect()
}

fn is_claim_of(claim: &str, template: &str, sts: &str) -> bool {
    let prefix = format!("{template}-{sts}-");
    claim.strip_prefix(&prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

// ---- state of each node ----

fn rank(h: Health) -> u8 {
    match h {
        Health::Error => 0,
        Health::Warn => 1,
        Health::Ok | Health::Done => 2,
    }
}

/// Problems first, then by label; the first `cap`, then `… and N more`.
fn finish(mut nodes: Vec<Node>, cap: usize) -> Vec<Node> {
    nodes.sort_by(|a, b| rank(a.health).cmp(&rank(b.health)).then_with(|| a.label.cmp(&b.label)));
    capped(nodes, cap)
}

fn capped(mut nodes: Vec<Node>, cap: usize) -> Vec<Node> {
    if nodes.len() > cap {
        let more = nodes.len() - cap;
        nodes.truncate(cap);
        nodes.push(Node::more(more));
    }
    nodes
}

const SCALED_DOWN: &str = "0 pods (scaled to 0)";

/// `2/3` when ready, `1/3 Progressing` when not, as the tables say.
fn replicas(ready: &str, desired: &str, status: &str) -> String {
    match status {
        "Scaled to 0" => SCALED_DOWN.to_owned(),
        "Ready" | "" => format!("{ready}/{desired}"),
        _ => format!("{ready}/{desired} {status}"),
    }
}

fn pod_state(obj: &DynamicObject) -> (String, Health) {
    let s = pod_status::summarize(obj);
    let mut state = format!("{} {}", s.ready, s.status);
    if s.restarts > 0 {
        state.push_str(&format!(", {} restarts", s.restarts));
    }
    (state, s.health)
}

/// An object's state and health, as its table row has them.
fn status(e: Entry) -> (String, Health) {
    let obj = e.obj;
    match (e.group, e.kind) {
        ("", "Pod") => return pod_state(obj),
        // Names only: a Secret's row would count its data.
        ("", "Secret" | "ConfigMap" | "ServiceAccount") => return (String::new(), Health::Ok),
        ("argoproj.io", "Rollout") => {
            let r = rollout_summary(obj);
            if r.desired == 0 {
                return (SCALED_DOWN.to_owned(), Health::Done);
            }
            let mut state = format!("{}/{}", r.available, r.desired);
            if !r.phase.is_empty() && r.phase != "Healthy" {
                state.push_str(&format!(" {}", r.phase));
                if let Some((i, n)) = r.step {
                    state.push_str(&format!(", step {i}/{n}"));
                }
                if let Some(w) = r.weight {
                    state.push_str(&format!(", {w}%"));
                }
            }
            return (state, r.health_kind);
        }
        ("argoproj.io", "Application") => {
            let a = app_summary(obj);
            return (format!("{} {}", a.sync, a.health), a.health_kind);
        }
        _ => {}
    }
    let row = ColumnSet::for_kind(&known_kind(e.group, e.kind)).project(obj);
    let c = |i: usize| row.cells.get(i).map(String::as_str).unwrap_or_default();
    let state = match (e.group, e.kind) {
        ("apps", "Deployment" | "StatefulSet") => {
            let (ready, desired) = c(0).split_once('/').unwrap_or(("0", "0"));
            replicas(ready, desired, c(1))
        }
        ("apps", "DaemonSet") => replicas(c(2), c(0), c(3)),
        ("apps", "ReplicaSet") if c(0) == "0" => "0 pods".to_owned(),
        ("apps", "ReplicaSet") => format!("{}/{}", c(2), c(0)),
        ("batch", "Job") => format!("{} {}", c(0), c(1)),
        ("batch", "CronJob") if c(1) == "true" => "suspended".to_owned(),
        ("batch", "CronJob") => match c(2) {
            "0" | "" => format!("schedule {}", c(0)),
            n => format!("schedule {}, {n} active", c(0)),
        },
        ("", "Service") => c(0).to_owned(),
        ("", "PersistentVolumeClaim") => format!("{} {}", c(0), c(2)).trim().to_owned(),
        _ => String::new(),
    };
    (state, row.health)
}

/// A container's state from its pod's status, as the containers table says.
fn container_state(pod: &Value, name: &str) -> (String, Health) {
    let Some(cs) = pod_status::container_status(pod, Some(name)) else { return ("Pending".to_owned(), Health::Warn) };
    let state = &cs["state"];
    let (mut text, health) = if state["running"].is_object() {
        match cs["ready"].as_bool() {
            Some(true) => ("Running".to_owned(), Health::Ok),
            _ => ("Running, not ready".to_owned(), Health::Warn),
        }
    } else if state["waiting"].is_object() {
        let reason = state["waiting"]["reason"].as_str().unwrap_or("Waiting").to_owned();
        let health = if matches!(reason.as_str(), "ContainerCreating" | "PodInitializing") {
            Health::Warn
        } else {
            Health::Error
        };
        (reason, health)
    } else if state["terminated"].is_object() {
        let t = &state["terminated"];
        let code = t["exitCode"].as_i64().unwrap_or(0);
        let reason = t["reason"].as_str().map_or_else(|| format!("ExitCode:{code}"), str::to_owned);
        (reason, if code == 0 { Health::Done } else { Health::Error })
    } else {
        ("Pending".to_owned(), Health::Warn)
    };
    let restarts = cs["restartCount"].as_i64().unwrap_or(0);
    if restarts > 0 {
        text.push_str(&format!(", {restarts} restarts"));
    }
    (text, health)
}

// ---- the index ----

/// An object with the kind of the list it came in (list items may lack theirs).
#[derive(Clone, Copy)]
struct Entry<'a> {
    group: &'a str,
    kind: &'a str,
    obj: &'a DynamicObject,
}

impl<'a> Entry<'a> {
    fn name(&self) -> &'a str {
        self.obj.metadata.name.as_deref().unwrap_or_default()
    }

    fn ns(&self) -> &'a str {
        self.obj.metadata.namespace.as_deref().unwrap_or_default()
    }

    fn uid(&self) -> Option<&'a str> {
        self.obj.metadata.uid.as_deref()
    }

    fn key(&self) -> String {
        self.uid().map_or_else(|| format!("{}/{}/{}/{}", self.group, self.kind, self.ns(), self.name()), str::to_owned)
    }

    fn is(&self, group: &str, kind: &str) -> bool {
        self.group == group && self.kind == kind
    }

    /// The owner that controls it, else its first.
    fn owner(&self) -> Option<&'a k8s_openapi::apimachinery::pkg::apis::meta::v1::OwnerReference> {
        let owners = self.obj.metadata.owner_references.as_deref().unwrap_or_default();
        owners.iter().find(|o| o.controller == Some(true)).or_else(|| owners.first())
    }

    /// A static pod's node: the kubelet's mirror of a manifest on that node.
    fn static_on(&self) -> Option<String> {
        let annotated = self.obj.metadata.annotations.as_ref().is_some_and(|a| a.contains_key(MIRROR));
        let owner = self.owner().filter(|o| o.kind == "Node");
        if !self.is("", "Pod") || (!annotated && owner.is_none()) {
            return None;
        }
        let node = text(&self.obj.data, "/spec/nodeName");
        Some(if node.is_empty() { owner.map(|o| o.name.clone()).unwrap_or_default() } else { node })
    }
}

/// A workload's ReplicaSet: its place and role in the history, and its pods.
type Set<'a> = (Entry<'a>, Option<(usize, &'static str)>, Vec<Entry<'a>>);

/// Users of objects in a namespace: by what they use, each user (a pod or
/// a workload by its template) with how.
type Users<'a> = HashMap<(Target, String), Vec<(Entry<'a>, BTreeSet<How>)>>;

/// The fetched objects, indexed once per tree so matching is by lookup.
struct Index<'a> {
    objs: &'a Objects,
    by_uid: HashMap<&'a str, Entry<'a>>,
    /// By owner uid.
    owned: HashMap<&'a str, Vec<Entry<'a>>>,
    by_name: HashMap<(&'a str, &'a str, &'a str, &'a str), Entry<'a>>,
    pods: HashMap<&'a str, Vec<Entry<'a>>>,
    /// By namespace.
    services: HashMap<&'a str, Vec<Entry<'a>>>,
}

impl<'a> Index<'a> {
    fn new(objs: &'a Objects) -> Self {
        let mut ix = Index {
            objs,
            by_uid: HashMap::new(),
            owned: HashMap::new(),
            by_name: HashMap::new(),
            pods: HashMap::new(),
            services: HashMap::new(),
        };
        for ((group, kind), list) in &objs.by_kind {
            for obj in list {
                let e = Entry { group, kind, obj };
                if let Some(uid) = e.uid() {
                    ix.by_uid.insert(uid, e);
                }
                for o in obj.metadata.owner_references.iter().flatten() {
                    ix.owned.entry(o.uid.as_str()).or_default().push(e);
                }
                ix.by_name.insert((group, kind, e.ns(), e.name()), e);
                if e.is("", "Pod") {
                    ix.pods.entry(e.ns()).or_default().push(e);
                } else if e.is("", "Service") {
                    ix.services.entry(e.ns()).or_default().push(e);
                }
            }
        }
        ix
    }

    fn find(&self, group: &str, kind: &str, ns: &str, name: &str) -> Option<Entry<'a>> {
        self.by_name.get(&(group, kind, ns, name)).copied()
    }

    fn owned_by(&self, e: Entry, group: &str, kind: &str) -> Vec<Entry<'a>> {
        let owned = e.uid().and_then(|uid| self.owned.get(uid));
        let mut out: Vec<Entry> = owned.into_iter().flatten().filter(|o| o.is(group, kind)).copied().collect();
        out.sort_by_key(|o| o.name());
        out
    }

    fn pods_in(&self, ns: &str) -> &[Entry<'a>] {
        self.pods.get(ns).map_or(&[], Vec::as_slice)
    }

    fn object_ref(&self, e: Entry) -> ObjectRef {
        let ns = e.ns();
        ObjectRef {
            kind: self.objs.kind(e.group, e.kind),
            namespace: (!ns.is_empty()).then(|| ns.to_owned()),
            name: e.name().to_owned(),
        }
    }

    /// A node for `e`, labelled `<Kind> <name>` and `suffix`, with its state.
    fn object_node(&self, e: Entry, suffix: &str) -> Node {
        let (state, health) = status(e);
        Node { state, health, ..Node::object(self.object_ref(e), format!("{} {}{suffix}", e.kind, e.name())) }
    }

    /// A node for something used, from the object when it was fetched.
    fn use_node(&self, ns: &str, target: Target, name: &str, how: &BTreeSet<How>) -> Node {
        let r = ObjectRef {
            kind: self.objs.kind("", target.kind()),
            namespace: (!ns.is_empty()).then(|| ns.to_owned()),
            name: name.to_owned(),
        };
        let (state, health) = self.find("", target.kind(), ns, name).map(status).unwrap_or_default();
        Node { state, health, how: how_text(how), ..Node::object(r, format!("{} {name}", target.kind())) }
    }

    // ---- down ----

    fn down_ref(&self, root: &ObjectRef) -> Node {
        let ns = root.namespace.as_deref().unwrap_or_default();
        match self.find(&root.kind.group, &root.kind.kind, ns, &root.name) {
            Some(e) => self.down_entry(e),
            None => {
                let mut n = Node::object(root.clone(), format!("{} {}", root.kind.kind, root.name));
                n.children.push(Node::note(format!("not found in {ns}")));
                n
            }
        }
    }

    fn down_entry(&self, e: Entry) -> Node {
        let mut n = self.object_node(e, "");
        n.children = match (e.group, e.kind) {
            ("apps", "Deployment") => self.with_sets(e, WorkloadKind::Deployment),
            ("argoproj.io", "Rollout") => self.with_sets(e, WorkloadKind::Rollout),
            ("batch", "CronJob") => {
                let mut jobs = self.owned_by(e, "batch", "Job");
                jobs.sort_by(|a, b| b.obj.metadata.creation_timestamp.cmp(&a.obj.metadata.creation_timestamp));
                capped(jobs.into_iter().map(|j| self.down_entry(j)).collect(), MAX_CHILDREN)
            }
            ("apps", "StatefulSet" | "DaemonSet" | "ReplicaSet") | ("batch", "Job") => {
                let pods = self.owned_by(e, "", "Pod");
                let (mut out, _) = self.services(e.ns(), &[&pods]);
                let claims = self.orphan_claims(e, &pods);
                out.extend(self.pod_nodes(pods));
                out.extend(claims);
                out
            }
            ("", "Pod") => {
                let (mut out, _) = self.services(e.ns(), &[&[e]]);
                out.extend(self.pod_children(e));
                out
            }
            ("", "Service") => {
                let selector = service_selector(e.obj);
                let pods = self.pods_in(e.ns()).iter().filter(|p| selects(&selector, p.obj)).copied().collect();
                if selector.is_empty() { Vec::new() } else { self.pod_nodes(pods) }
            }
            _ => Vec::new(),
        };
        n
    }

    /// A Deployment's or Rollout's ReplicaSets, by role, each with its pods;
    /// old empty ones folded together; Services where they select.
    fn with_sets(&self, e: Entry, kind: WorkloadKind) -> Vec<Node> {
        let sets = self.owned_by(e, "apps", "ReplicaSet");
        let roles = replicaset_roles(kind, e.obj, sets.iter().map(|s| s.obj));
        let order = |role: Option<&str>| match role {
            Some("stable" | "active" | "current") => 0,
            Some("canary" | "preview") => 1,
            Some("aborted") => 2,
            Some(_) => 3,
            None => 4,
        };
        let role = |s: &Entry| roles.iter().position(|(n, _)| n == s.name()).map(|i| (i, roles[i].1));
        let mut sets: Vec<Set> = sets.into_iter().map(|s| (s, role(&s), self.owned_by(s, "", "Pod"))).collect();
        sets.sort_by_key(|(s, r, _)| (order(r.map(|r| r.1)), r.map_or(usize::MAX, |r| r.0), s.name()));
        let empty_old = |(s, r, pods): &Set| {
            let desired = s.obj.data.pointer("/spec/replicas").and_then(Value::as_i64).unwrap_or(0);
            pods.is_empty() && desired == 0 && r.is_none_or(|r| r.1 == "old")
        };
        let (old, live): (Vec<_>, Vec<_>) = sets.into_iter().partition(empty_old);
        let groups: Vec<&[Entry]> = live.iter().map(|(_, _, pods)| pods.as_slice()).collect();
        let (mut out, mut per_set) = self.services(e.ns(), &groups);
        let set_node = |s: Entry, r: Option<(usize, &'static str)>| {
            self.object_node(s, &r.map_or(String::new(), |r| format!(" ({})", r.1)))
        };
        for ((s, r, pods), services) in live.into_iter().zip(per_set.iter_mut()) {
            let mut n = set_node(s, r);
            n.children = std::mem::take(services);
            n.children.extend(self.pod_nodes(pods));
            out.push(n);
        }
        if !old.is_empty() {
            let count = old.len();
            let mut group = Node::note(format!("{count} old ReplicaSet{}", if count == 1 { "" } else { "s" }));
            group.collapsed = true;
            group.children = capped(old.into_iter().map(|(s, r, _)| set_node(s, r)).collect(), MAX_CHILDREN);
            out.push(group);
        }
        out
    }

    /// The Services in `ns` selecting any pod of `groups` (a workload's pods,
    /// one group per ReplicaSet): those selecting only one group's pods, of
    /// several groups with pods, go with that group; the rest with the
    /// workload. Empty selectors and ExternalName Services are skipped.
    fn services(&self, ns: &str, groups: &[&[Entry]]) -> (Vec<Node>, Vec<Vec<Node>>) {
        let mut workload = Vec::new();
        let mut per_group: Vec<Vec<Node>> = vec![Vec::new(); groups.len()];
        let with_pods = groups.iter().filter(|g| !g.is_empty()).count();
        for svc in self.services.get(ns).into_iter().flatten().map(|e| e.obj) {
            if svc.data.pointer("/spec/type").and_then(Value::as_str) == Some("ExternalName") {
                continue;
            }
            let selector = service_selector(svc);
            if selector.is_empty() {
                continue;
            }
            let matched: Vec<usize> =
                (0..groups.len()).filter(|&g| groups[g].iter().any(|p| selects(&selector, p.obj))).collect();
            let node = self.object_node(Entry { group: "", kind: "Service", obj: svc }, "");
            match matched.as_slice() {
                [] => {}
                [only] if with_pods > 1 => per_group[*only].push(node),
                _ => workload.push(node),
            }
        }
        workload.sort_by(|a, b| a.label.cmp(&b.label));
        per_group.iter_mut().for_each(|g| g.sort_by(|a, b| a.label.cmp(&b.label)));
        (workload, per_group)
    }

    /// Claims of a StatefulSet's templates that none of its pods mounts
    /// (their pods were scaled away).
    fn orphan_claims(&self, e: Entry, pods: &[Entry]) -> Vec<Node> {
        if !e.is("apps", "StatefulSet") {
            return Vec::new();
        }
        let templates = claim_templates(e.obj);
        let mounted: BTreeSet<String> = pods
            .iter()
            .flat_map(|p| array(&p.obj.data["spec"], "volumes").map(|v| text(v, "/persistentVolumeClaim/claimName")))
            .collect();
        let mut claims: Vec<Node> = self
            .objs
            .list("", "PersistentVolumeClaim")
            .iter()
            .map(|o| Entry { group: "", kind: "PersistentVolumeClaim", obj: o })
            .filter(|c| c.ns() == e.ns() && !mounted.contains(c.name()))
            .filter(|c| templates.iter().any(|t| is_claim_of(c.name(), t, e.name())))
            .map(|c| self.object_node(c, ""))
            .collect();
        claims.sort_by(|a, b| a.label.cmp(&b.label));
        claims
    }

    /// Pods, problems first then by name, capped, each with its containers.
    fn pod_nodes(&self, pods: Vec<Entry>) -> Vec<Node> {
        let mut shown: Vec<(Node, Entry)> = pods.into_iter().map(|p| (self.object_node(p, ""), p)).collect();
        shown.sort_by(|(a, _), (b, _)| rank(a.health).cmp(&rank(b.health)).then_with(|| a.label.cmp(&b.label)));
        let more = shown.len().saturating_sub(MAX_CHILDREN);
        shown.truncate(MAX_CHILDREN);
        let mut out: Vec<Node> = shown
            .into_iter()
            .map(|(mut n, p)| {
                n.children = self.pod_children(p);
                n
            })
            .collect();
        if more > 0 {
            out.push(Node::more(more));
        }
        out
    }

    /// A pod's containers (init first) with what each uses, then what the pod uses.
    fn pod_children(&self, pod: Entry) -> Vec<Node> {
        let mut out = Vec::new();
        if let Some(node) = pod.static_on() {
            out.push(Node::note(format!("static pod on {node}")));
        }
        let ns = pod.ns();
        let u = uses(&pod.obj.data["spec"], Some(pod.name()));
        let pod_ref = self.object_ref(pod);
        for (name, init, list) in u.containers {
            let (state, health) = container_state(&pod.obj.data, &name);
            let label = format!("Container {name}{}", if init { " (init)" } else { "" });
            out.push(Node {
                kind: NodeKind::Container { pod: pod_ref.clone(), name, init },
                state,
                health,
                children: list.0.iter().map(|(t, n, how)| self.use_node(ns, *t, n, how)).collect(),
                ..Node::note(label)
            });
        }
        out.extend(u.pod.0.iter().map(|(t, n, how)| self.use_node(ns, *t, n, how)));
        out
    }

    // ---- up ----

    /// Every use in `ns`: each pod's, and each workload template's.
    fn users_in(&self, ns: &str) -> Users<'a> {
        const TEMPLATES: [(&str, &str); 7] = [
            ("apps", "Deployment"),
            ("apps", "ReplicaSet"),
            ("apps", "StatefulSet"),
            ("apps", "DaemonSet"),
            ("argoproj.io", "Rollout"),
            ("batch", "Job"),
            ("batch", "CronJob"),
        ];
        let mut users: Users = HashMap::new();
        let mut note = |e: Entry<'a>, u: Uses| {
            let all = u.containers.into_iter().flat_map(|(_, _, l)| l.0).chain(u.pod.0);
            let mut merged = UseList::default();
            for (t, n, hows) in all {
                for h in hows {
                    merged.add(t, &n, h);
                }
            }
            for (t, n, hows) in merged.0 {
                users.entry((t, n)).or_default().push((e, hows));
            }
        };
        for p in self.pods_in(ns) {
            note(*p, uses(&p.obj.data["spec"], Some(p.name())));
        }
        for (group, kind) in TEMPLATES {
            for o in self.objs.list(group, kind) {
                let e = Entry { group, kind, obj: o };
                if e.ns() != ns || is_old_revision(e) {
                    continue;
                }
                if let Some(spec) = template_spec(self, e) {
                    note(e, uses(spec, None));
                }
            }
        }
        users
    }

    /// `target` and its users, each under its chain of owners.
    fn up_ref(&self, target: &ObjectRef, users: &Users<'a>) -> Node {
        let ns = target.namespace.as_deref().unwrap_or_default();
        let (group, kind) = (target.kind.group.as_str(), target.kind.kind.as_str());
        let mut root = match self.find(group, kind, ns, &target.name) {
            Some(e) => self.object_node(e, ""),
            None => Node::object(target.clone(), format!("{kind} {}", target.name)),
        };
        let Some(t) = Target::of(group, kind) else { return root };
        let mut found: Vec<(Entry, BTreeSet<How>)> = users.get(&(t, target.name.clone())).cloned().unwrap_or_default();
        if t == Target::Claim {
            for o in self.objs.list("apps", "StatefulSet") {
                let e = Entry { group: "apps", kind: "StatefulSet", obj: o };
                if e.ns() == ns && claim_templates(o).iter().any(|tpl| is_claim_of(&target.name, tpl, e.name())) {
                    found.push((e, BTreeSet::from([How::Volume])));
                }
            }
        }
        let mut tree = Level::default();
        for (e, how) in found {
            tree.insert(&self.chain_up(e), &how);
        }
        if tree.branches.is_empty() {
            let note = match (t, target.name.as_str()) {
                (Target::ConfigMap, ROOT_CA) => "used by every pod's service account token".to_owned(),
                _ => format!("not used by any pod in {ns}"),
            };
            root.children.push(Node::note(note));
            return root;
        }
        let default_account = t == Target::ServiceAccount && target.name == "default";
        let nodes = tree.branches.into_iter().map(|b| self.branch_node(b)).collect();
        root.children = finish(nodes, if default_account { DEFAULT_SA_USERS } else { MAX_CHILDREN });
        if default_account {
            root.children.iter_mut().filter(|n| !n.children.is_empty()).for_each(|n| n.collapsed = true);
        }
        root
    }

    /// `e` and its owners, top first: up through the owners fetched; an
    /// owner that wasn't (another kind, or a list not fetched) ends it as
    /// `<Kind>/<name>`, a static pod as `static pod on <node>`.
    fn chain_up(&self, e: Entry<'a>) -> Vec<Link<'a>> {
        let mut chain = vec![Link::Object(e)];
        let mut at = e;
        for _ in 0..MAX_CHAIN {
            if let Some(node) = at.static_on() {
                chain.push(Link::Note(format!("static pod on {node}")));
                break;
            }
            let Some(owner) = at.owner() else { break };
            match self.by_uid.get(owner.uid.as_str()).filter(|o| o.kind == owner.kind) {
                Some(o) => {
                    chain.push(Link::Object(*o));
                    at = *o;
                }
                None => {
                    chain.push(Link::Note(format!("{}/{}", owner.kind, owner.name)));
                    break;
                }
            }
        }
        chain.reverse();
        chain
    }

    fn branch_node(&self, b: Branch<'a>) -> Node {
        let mut n = match b.link {
            Link::Object(e) => Node { how: how_text(&b.how), ..self.object_node(e, "") },
            Link::Note(label) => Node::note(label),
        };
        n.children = finish(b.children.branches.into_iter().map(|c| self.branch_node(c)).collect(), MAX_CHILDREN);
        n
    }

    // ---- Argo CD ----

    fn app_node(&self, app: &DynamicObject, above: &mut Vec<String>) -> Node {
        let e = Entry { group: "argoproj.io", kind: "Application", obj: app };
        above.push(e.key());
        let mut root = self.object_node(e, "");
        let remote = remote_cluster(app).is_some();
        let resources = app.data.pointer("/status/resources").and_then(Value::as_array);
        let children = resources.into_iter().flatten().map(|r| self.managed_node(r, remote, above)).collect();
        root.children = finish(children, MAX_CHILDREN);
        above.pop();
        root
    }

    /// One of an app's resources: Argo CD's view of it, or, for a workload
    /// here, its own tree. Child apps folded; cluster-scoped resources and a
    /// remote app's not expanded.
    fn managed_node(&self, r: &Value, remote: bool, above: &mut Vec<String>) -> Node {
        let m = ManagedRef::from_status(r);
        let health_text = text(r, "/health/status");
        let sync = text(r, "/status");
        let health = match health_text.as_str() {
            "Degraded" => Health::Error,
            "Missing" | "Progressing" => Health::Warn,
            _ if m.out_of_sync => Health::Warn,
            "Suspended" => Health::Done,
            _ => Health::Ok,
        };
        let mut kind = self.objs.kind(&m.group, &m.kind);
        kind.namespaced = !m.namespace.is_empty();
        let label = match m.namespace.is_empty() {
            true => format!("{} {}", m.kind, m.name),
            false => format!("{} {}/{}", m.kind, m.namespace, m.name),
        };
        let state = [sync.as_str(), health_text.as_str()]
            .iter()
            .filter(|s| !s.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
        let r =
            ObjectRef { kind, namespace: (!m.namespace.is_empty()).then(|| m.namespace.clone()), name: m.name.clone() };
        let mut n = Node { state, health, ..Node::object(r, label) };
        let is_app = (m.group.as_str(), m.kind.as_str()) == ("argoproj.io", "Application");
        n.collapsed = is_app;
        if remote || m.namespace.is_empty() {
            return n;
        }
        let Some(live) = self.find(&m.group, &m.kind, &m.namespace, &m.name) else { return n };
        let sub = if is_app {
            if above.contains(&live.key()) || above.len() >= MAX_APP_DEPTH {
                return n;
            }
            self.app_node(live.obj, above)
        } else if WORKLOADS.contains(&(live.group, live.kind)) {
            self.down_entry(live)
        } else {
            return n;
        };
        n.children = sub.children;
        n.health = if m.out_of_sync && rank(sub.health) > rank(Health::Warn) { Health::Warn } else { sub.health };
        n.state = if m.out_of_sync { format!("OutOfSync, {}", sub.state) } else { sub.state };
        n
    }
}

/// Kinds an app's resource expands as from its own row.
const WORKLOADS: [(&str, &str); 8] = [
    ("apps", "Deployment"),
    ("apps", "StatefulSet"),
    ("apps", "DaemonSet"),
    ("apps", "ReplicaSet"),
    ("argoproj.io", "Rollout"),
    ("batch", "Job"),
    ("batch", "CronJob"),
    ("", "Pod"),
];

fn service_selector(svc: &DynamicObject) -> Vec<(&str, &str)> {
    let map = svc.data.pointer("/spec/selector").and_then(Value::as_object);
    map.into_iter().flatten().filter_map(|(k, v)| Some((k.as_str(), v.as_str()?))).collect()
}

/// A Service's selector (non-empty) picks the pod: every label matches.
fn selects(selector: &[(&str, &str)], pod: &DynamicObject) -> bool {
    let labels = pod.metadata.labels.as_ref();
    !selector.is_empty() && selector.iter().all(|(k, v)| labels.and_then(|l| l.get(*k)).is_some_and(|l| l == v))
}

// ---- "used by" chains, merged into a tree ----

enum Link<'a> {
    Object(Entry<'a>),
    Note(String),
}

impl Link<'_> {
    fn key(&self) -> String {
        match self {
            Link::Object(e) => e.key(),
            Link::Note(n) => format!("note:{n}"),
        }
    }
}

struct Branch<'a> {
    link: Link<'a>,
    how: BTreeSet<How>,
    children: Level<'a>,
}

/// Branches side by side, found by their link's key.
#[derive(Default)]
struct Level<'a> {
    branches: Vec<Branch<'a>>,
    at: HashMap<String, usize>,
}

impl<'a> Level<'a> {
    /// Adds a chain (top first), sharing the levels it has; each level
    /// notes the uses below it.
    fn insert(&mut self, chain: &[Link<'a>], how: &BTreeSet<How>) {
        let Some((first, rest)) = chain.split_first() else { return };
        let branches = &mut self.branches;
        let i = *self.at.entry(first.key()).or_insert_with(|| {
            let link = match first {
                Link::Object(e) => Link::Object(*e),
                Link::Note(n) => Link::Note(n.clone()),
            };
            branches.push(Branch { link, how: BTreeSet::new(), children: Level::default() });
            branches.len() - 1
        });
        let b = &mut self.branches[i];
        b.how.extend(how);
        b.children.insert(rest, how);
    }
}

/// Fixtures shared with the view's tests.
#[cfg(test)]
pub(crate) mod tests;
